//! First adapter: a ComfyUI server (Architecture section 7.2).
//!
//! Translates Molly's generation request onto ComfyUI's HTTP API:
//! submit a rendered workflow template to `POST /prompt`, poll
//! `GET /history/{prompt_id}`, then fetch the first `.glb` output
//! file via `GET /view`. Cancellation posts to `POST /interrupt`
//! (best effort) and stops polling.
//!
//! The workflow is a JSON template file with two placeholders:
//! `{{prompt}}` inside a JSON string (the text node) and `{{seed}}`
//! unquoted (a number). The user needs a workflow that (1) takes the
//! description in a text-bearing node, (2) runs a generator node
//! that consumes that text, and (3) writes a `.glb` file into the
//! outputs. Node class names in the bundled example
//! (`comfyui_workflow.example.json`) are placeholders to replace
//! with the class names from the user's own installed workflow.
//! This adapter is **not accepted** until a real generation through
//! a real workflow is verified (see `deploy/comfyui-adapter.md`).

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;

use crate::net;
use crate::service_protocol::ServiceCapabilities;
use crate::tools::stub::{
    GenerationError, GenerationProgress, GenerationProvider, GenerationRequest, ProgressCallback,
};

/// Bundled example workflow template (placeholder node classes).
pub const EXAMPLE_WORKFLOW_TEMPLATE: &str = include_str!("comfyui_workflow.example.json");

const MAX_POLL_FAILURES: u32 = 5;

/// Renders `{{prompt}}` (JSON-escaped for a string context) and
/// `{{seed}}` (a bare number) placeholders in a workflow template.
/// Substitution is a single pass over the template itself: text
/// inserted from the prompt is never rescanned, so placeholder-like
/// text in the description (a literal `{{seed}}`, say) survives
/// untouched instead of being replaced.
pub fn render_workflow_template(template: &str, prompt: &str, seed: u64) -> String {
    let escaped = serde_json::to_string(prompt).unwrap_or_else(|_| "\"\"".to_string());
    let inner = &escaped[1..escaped.len().saturating_sub(1)];
    let seed_text = seed.to_string();
    let tokens: [(&str, &str); 4] = [
        ("{{prompt}}", inner),
        ("{{ prompt }}", inner),
        ("{{seed}}", &seed_text),
        ("{{ seed }}", &seed_text),
    ];
    let mut out = String::with_capacity(template.len() + inner.len());
    let mut rest = template;
    loop {
        // Earliest token occurrence in the remaining template.
        let mut earliest: Option<(usize, &str, &str)> = None;
        for (token, replacement) in tokens {
            if let Some(pos) = rest.find(token) {
                if earliest.is_none_or(|(at, _, _)| pos < at) {
                    earliest = Some((pos, token, replacement));
                }
            }
        }
        let Some((pos, token, replacement)) = earliest else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..pos]);
        out.push_str(replacement);
        rest = &rest[pos + token.len()..];
    }
    out
}

/// Deterministic seed from the client-chosen job id, so a retried
/// submission of the same job renders the identical workflow.
pub fn seed_for_job(external_job_id: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in external_job_id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash % 1_000_000_000
}

/// Picks the GLB file to fetch out of a history payload: the first
/// output file whose name ends in `.glb`. Returns
/// `(filename, subfolder, type)`.
pub fn extract_glb_file(history: &Value, prompt_id: &str) -> Option<(String, String, String)> {
    let entry = history.get(prompt_id)?;
    let outputs = entry.get("outputs")?.as_object()?;
    for output in outputs.values() {
        let Some(files) = output.get("files").and_then(Value::as_array) else {
            continue;
        };
        for file in files {
            let Some(filename) = file.get("filename").and_then(Value::as_str) else {
                continue;
            };
            if filename.to_lowercase().ends_with(".glb") {
                let subfolder = file
                    .get("subfolder")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let file_type = file
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("output")
                    .to_string();
                return Some((filename.to_string(), subfolder, file_type));
            }
        }
    }
    None
}

/// True when a history entry is terminal and successful. An absent
/// or unfinished entry is neither success nor error: keep polling.
pub fn history_succeeded(history: &Value, prompt_id: &str) -> bool {
    history
        .get(prompt_id)
        .and_then(|entry| entry.get("status"))
        .and_then(|status| status.get("status_str"))
        .and_then(Value::as_str)
        == Some("success")
}

/// True when a history entry reports a failed execution.
pub fn history_reports_error(history: &Value, prompt_id: &str) -> bool {
    history
        .get(prompt_id)
        .and_then(|entry| entry.get("status"))
        .and_then(|status| status.get("status_str"))
        .and_then(Value::as_str)
        == Some("error")
}

/// A generation provider backed by one ComfyUI server.
pub struct ComfyUiGenerationProvider {
    base_url: String,
    template: String,
    http: reqwest::Client,
    poll_interval: Duration,
}

impl fmt::Debug for ComfyUiGenerationProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ComfyUiGenerationProvider")
            .field("base_url", &self.base_url)
            .field("poll_interval", &self.poll_interval)
            .finish_non_exhaustive()
    }
}

impl ComfyUiGenerationProvider {
    pub fn new(base_url: &str, template: String) -> Result<Self, String> {
        Ok(ComfyUiGenerationProvider {
            base_url: base_url.trim().trim_end_matches('/').to_string(),
            template,
            http: net::build_client(Duration::from_secs(10), Duration::from_secs(120))?,
            poll_interval: Duration::from_millis(500),
        })
    }

    /// Builds from a workflow template file on disk.
    pub fn from_template_file(base_url: &str, path: &str) -> Result<Self, String> {
        let template = std::fs::read_to_string(path).map_err(|_| {
            "Molly couldn't read the workflow file for that service. \
             Check the path in Settings → Models."
                .to_string()
        })?;
        Self::new(base_url, template)
    }

    pub fn with_poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval;
        self
    }

    /// Capabilities this adapter offers: the bundled example
    /// workflow takes text and writes GLB. Reported honestly as
    /// no-progress (history polling gives a stage, not a percent).
    pub fn capabilities(&self) -> ServiceCapabilities {
        ServiceCapabilities {
            inputs: vec!["text".to_string()],
            outputs: vec!["glb".to_string()],
            reports_progress: false,
            ..Default::default()
        }
    }

    async fn interrupt_quietly(&self) {
        let url = net::join_url(&self.base_url, "/interrupt");
        let _ = self
            .http
            .post(&url)
            .json(&serde_json::json!({}))
            .send()
            .await;
    }

    async fn submit_prompt(
        &self,
        prompt: &str,
        seed: u64,
        client_id: &str,
        on_submission_unknown: &Arc<dyn Fn() + Send + Sync>,
    ) -> Result<String, GenerationError> {
        let rendered = render_workflow_template(&self.template, prompt, seed);
        let workflow: Value = serde_json::from_str(&rendered).map_err(|_| {
            GenerationError::Message(
                "The workflow for that service couldn't be read. Check the \
                 workflow file in Settings → Models."
                    .to_string(),
            )
        })?;
        let url = net::join_url(&self.base_url, "/prompt");
        let body = serde_json::json!({
            "prompt": workflow,
            "client_id": client_id,
        });
        let response = match self.http.post(&url).json(&body).send().await {
            Ok(response) => response,
            Err(_) => {
                // The prompt may have been accepted before the
                // connection failed: record the outcome as unknown
                // (never an automatic resubmission).
                on_submission_unknown();
                return Err(GenerationError::Message(
                    "Molly couldn't reach that service. Check the address in \
                     Settings → Models and that the service is running."
                        .to_string(),
                ));
            }
        };
        if !response.status().is_success() {
            // A definite answer: the service rejected the prompt.
            // Confirmed rejections are not unknown submissions.
            let status = response.status();
            let _ = response.bytes().await;
            return Err(GenerationError::Message(net::plain_status_error(status)));
        }
        let value: Value = match response.json().await {
            Ok(value) => value,
            Err(_) => {
                on_submission_unknown();
                return Err(GenerationError::Message(
                    "That service answered in a way Molly couldn't read.".to_string(),
                ));
            }
        };
        value
            .get("prompt_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                on_submission_unknown();
                GenerationError::Message(
                    "That service didn't confirm the job. Please try again.".to_string(),
                )
            })
    }

    async fn poll_history(
        &self,
        prompt_id: &str,
        cancelled: &AtomicBool,
        progress: &ProgressCallback,
    ) -> Result<(String, String, String), GenerationError> {
        let url = net::join_url(&self.base_url, &format!("/history/{prompt_id}"));
        let mut failures: u32 = 0;
        loop {
            if cancelled.load(Ordering::SeqCst) {
                self.interrupt_quietly().await;
                return Err(GenerationError::Cancelled);
            }
            match self.http.get(&url).send().await {
                Ok(response) if response.status().is_success() => {
                    failures = 0;
                    let history: Value = response.json().await.map_err(|_| {
                        GenerationError::Message(
                            "That service's reply couldn't be read.".to_string(),
                        )
                    })?;
                    if history_reports_error(&history, prompt_id) {
                        return Err(GenerationError::Message(
                            "That service couldn't finish this model. \
                             Nothing was saved over your earlier work."
                                .to_string(),
                        ));
                    }
                    if let Some(file) = extract_glb_file(&history, prompt_id) {
                        return Ok(file);
                    }
                    if history_succeeded(&history, prompt_id) {
                        // Terminal and successful, yet no GLB output:
                        // waiting longer cannot produce one.
                        return Err(GenerationError::Message(
                            "That service finished without making a model Molly \
                             could use. Nothing was saved over your earlier work."
                                .to_string(),
                        ));
                    }
                    progress(GenerationProgress {
                        stage: "Creating your model…".to_string(),
                        percent: None,
                    });
                }
                Ok(response) => {
                    let _ = response.bytes().await;
                    failures += 1;
                }
                Err(_) => {
                    failures += 1;
                }
            }
            if failures > MAX_POLL_FAILURES {
                return Err(GenerationError::Message(
                    "Molly lost touch with that service and reconnected as \
                     many times as it safely could. Your prompt and earlier \
                     models are saved here — check the service is running, \
                     then try again."
                        .to_string(),
                ));
            }
            tokio::time::sleep(self.poll_interval).await;
        }
    }

    async fn fetch_output(
        &self,
        filename: &str,
        subfolder: &str,
        file_type: &str,
    ) -> Result<Vec<u8>, GenerationError> {
        let url = net::join_url(&self.base_url, "/view");
        let response = self
            .http
            .get(&url)
            .query(&[
                ("filename", filename),
                ("subfolder", subfolder),
                ("type", file_type),
            ])
            .send()
            .await
            .map_err(|error| GenerationError::Message(net::plain_transport_error(&error)))?;
        if !response.status().is_success() {
            let status = response.status();
            let _ = response.bytes().await;
            return Err(GenerationError::Message(net::plain_status_error(status)));
        }
        response
            .bytes()
            .await
            .map(|b| b.to_vec())
            .map_err(|e| GenerationError::Message(net::plain_transport_error(&e)))
    }

    /// Connectivity probe for Settings: `GET /queue`.
    pub async fn test_connectivity(&self) -> Result<(), String> {
        let url = net::join_url(&self.base_url, "/queue");
        let response = net::retry_idempotent(|| self.http.get(&url).send(), 1).await?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(net::plain_status_error(response.status()))
        }
    }
}

#[async_trait]
impl GenerationProvider for ComfyUiGenerationProvider {
    async fn generate_glb(
        &self,
        request: &GenerationRequest,
        cancelled: &AtomicBool,
        progress: &ProgressCallback,
        on_submission_unknown: &Arc<dyn Fn() + Send + Sync>,
        _lease_check: &Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Result<Vec<u8>, GenerationError> {
        if cancelled.load(Ordering::SeqCst) {
            return Err(GenerationError::Cancelled);
        }
        let prompt = request
            .prompt
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .ok_or_else(|| {
                GenerationError::Message(
                    "Describe the model you would like to make first.".to_string(),
                )
            })?
            .to_string();
        let seed = request
            .params
            .get("seed")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| seed_for_job(&request.external_job_id));
        progress(GenerationProgress {
            stage: "Sending your description to the service…".to_string(),
            percent: None,
        });
        let prompt_id = self
            .submit_prompt(
                &prompt,
                seed,
                &request.external_job_id,
                on_submission_unknown,
            )
            .await?;
        let (filename, subfolder, file_type) =
            self.poll_history(&prompt_id, cancelled, progress).await?;
        if cancelled.load(Ordering::SeqCst) {
            self.interrupt_quietly().await;
            return Err(GenerationError::Cancelled);
        }
        progress(GenerationProgress {
            stage: "Fetching your finished model…".to_string(),
            percent: None,
        });
        self.fetch_output(&filename, &subfolder, &file_type).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testsupport::{ComfyMode, MockComfyServer};
    use crate::tools::stub::GenerationRequest;

    fn test_template() -> String {
        serde_json::json!({
            "1": {"class_type": "Text", "inputs": {"text": "{{prompt}}"}},
            "2": {"class_type": "Gen", "inputs": {"text": ["1", 0], "seed": "{{seed}}"}},
            "3": {"class_type": "Save", "inputs": {"model": ["2", 0]}}
        })
        .to_string()
    }

    #[test]
    fn template_rendering_escapes_prompt_and_fills_seed() {
        let rendered = render_workflow_template(&test_template(), "a \"wooden\" cup\nnow", 42);
        let parsed: Value = serde_json::from_str(&rendered).expect("valid json");
        assert_eq!(parsed["1"]["inputs"]["text"], "a \"wooden\" cup\nnow");
        assert_eq!(parsed["2"]["inputs"]["seed"], "42");
    }

    #[test]
    fn example_template_renders_to_valid_json() {
        let rendered = render_workflow_template(EXAMPLE_WORKFLOW_TEMPLATE, "a cup", 7);
        let parsed: Value = serde_json::from_str(&rendered).expect("example renders");
        assert!(parsed["1"]["inputs"]["text"] == "a cup");
        assert_eq!(parsed["2"]["inputs"]["seed"], 7);
    }

    #[test]
    fn glb_file_selection_skips_other_outputs() {
        let history = serde_json::json!({
            "p1": {"outputs": {
                "9": {"files": [
                    {"filename": "preview.png", "subfolder": "", "type": "output"},
                    {"filename": "Model.GLB", "subfolder": "molly", "type": "output"}
                ]}
            }}
        });
        let found = extract_glb_file(&history, "p1").expect("glb found");
        assert_eq!(
            found,
            (
                "Model.GLB".to_string(),
                "molly".to_string(),
                "output".to_string()
            )
        );
        assert!(extract_glb_file(&serde_json::json!({}), "p1").is_none());
    }

    #[tokio::test]
    async fn generates_glb_through_mocked_comfy_api() {
        let server = MockComfyServer::start(ComfyMode::Normal).await;
        let provider = ComfyUiGenerationProvider::new(&server.base_url(), test_template())
            .expect("provider")
            .with_poll_interval(Duration::from_millis(10));
        let request = GenerationRequest::text("a little house", "job-comfy-1");
        let cancelled = AtomicBool::new(false);
        let progress: ProgressCallback = Arc::new(|_| {});
        let hook: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let lease: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(|| true);
        let bytes = provider
            .generate_glb(&request, &cancelled, &progress, &hook, &lease)
            .await
            .expect("glb bytes");
        assert!(bytes.starts_with(b"glTF"));
        let submitted = server.last_prompt_body().await.expect("submitted prompt");
        assert_eq!(submitted["prompt"]["1"]["inputs"]["text"], "a little house");
        assert_eq!(server.view_filename().await.as_deref(), Some("model.glb"));
    }

    #[tokio::test]
    async fn cancel_interrupts_the_comfy_job() {
        let server = MockComfyServer::start(ComfyMode::NeverFinishes).await;
        let provider = ComfyUiGenerationProvider::new(&server.base_url(), test_template())
            .expect("provider")
            .with_poll_interval(Duration::from_millis(10));
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = cancelled.clone();
        let request = GenerationRequest::text("a slow house", "job-comfy-2");
        let progress: ProgressCallback = Arc::new(|_| {});
        let hook: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let lease: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(|| true);
        let handle = tokio::spawn(async move {
            provider
                .generate_glb(&request, &flag, &progress, &hook, &lease)
                .await
        });
        for _ in 0..100 {
            if server.last_prompt_body().await.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        cancelled.store(true, Ordering::SeqCst);
        let error = tokio::time::timeout(Duration::from_secs(3), handle)
            .await
            .expect("cancel stops polling")
            .expect("task")
            .expect_err("cancelled expected");
        assert!(matches!(error, GenerationError::Cancelled));
        assert!(server.interrupt_count().await >= 1, "POST /interrupt sent");
    }

    #[test]
    fn template_substitution_never_rewrites_inserted_prompt_text() {
        let rendered =
            render_workflow_template(&test_template(), "a {{seed}} and {{ prompt }} in words", 42);
        let parsed: Value = serde_json::from_str(&rendered).expect("valid json");
        assert_eq!(
            parsed["1"]["inputs"]["text"], "a {{seed}} and {{ prompt }} in words",
            "placeholder-like description text is preserved verbatim"
        );
        assert_eq!(parsed["2"]["inputs"]["seed"], "42");
    }

    #[tokio::test]
    async fn terminal_success_without_glb_is_a_plain_error_not_endless_polling() {
        let server = MockComfyServer::start(ComfyMode::SuccessWithoutGlb).await;
        let provider = ComfyUiGenerationProvider::new(&server.base_url(), test_template())
            .expect("provider")
            .with_poll_interval(Duration::from_millis(10));
        let request = GenerationRequest::text("a house", "job-comfy-noglb");
        let cancelled = AtomicBool::new(false);
        let progress: ProgressCallback = Arc::new(|_| {});
        let hook: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let lease: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(|| true);
        let error = tokio::time::timeout(
            Duration::from_secs(5),
            provider.generate_glb(&request, &cancelled, &progress, &hook, &lease),
        )
        .await
        .expect("must not poll forever")
        .expect_err("no GLB in a finished entry");
        let message = error.to_string();
        assert!(
            message.contains("without making a model"),
            "message: {message}"
        );
    }

    #[tokio::test]
    async fn unreadable_prompt_reply_records_submission_unknown() {
        let server = MockComfyServer::start(ComfyMode::GarbagePromptReply).await;
        let provider = ComfyUiGenerationProvider::new(&server.base_url(), test_template())
            .expect("provider")
            .with_poll_interval(Duration::from_millis(10));
        let unknown = Arc::new(AtomicBool::new(false));
        let hook = {
            let unknown = unknown.clone();
            Arc::new(move || unknown.store(true, Ordering::SeqCst)) as Arc<dyn Fn() + Send + Sync>
        };
        let lease: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(|| true);
        let request = GenerationRequest::text("a house", "job-comfy-garbage");
        let cancelled = AtomicBool::new(false);
        let progress: ProgressCallback = Arc::new(|_| {});
        let error = provider
            .generate_glb(&request, &cancelled, &progress, &hook, &lease)
            .await
            .expect_err("garbage reply fails");
        assert!(
            error.to_string().contains("couldn't read"),
            "error: {error}"
        );
        assert!(
            unknown.load(Ordering::SeqCst),
            "an unreadable accepted reply is recorded unknown"
        );
    }

    #[tokio::test]
    async fn unreachable_prompt_send_records_submission_unknown() {
        let provider = ComfyUiGenerationProvider::new("http://127.0.0.1:1", test_template())
            .expect("provider")
            .with_poll_interval(Duration::from_millis(10));
        let unknown = Arc::new(AtomicBool::new(false));
        let hook = {
            let unknown = unknown.clone();
            Arc::new(move || unknown.store(true, Ordering::SeqCst)) as Arc<dyn Fn() + Send + Sync>
        };
        let lease: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(|| true);
        let request = GenerationRequest::text("a house", "job-comfy-dead");
        let cancelled = AtomicBool::new(false);
        let progress: ProgressCallback = Arc::new(|_| {});
        let _ = provider
            .generate_glb(&request, &cancelled, &progress, &hook, &lease)
            .await
            .expect_err("dead service fails");
        assert!(
            unknown.load(Ordering::SeqCst),
            "a failed send may have been accepted: recorded unknown"
        );
    }
}
