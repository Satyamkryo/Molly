//! Molly service protocol v1 client (Architecture section 7.2).
//!
//! | Call | Purpose |
//! |---|---|
//! | `GET /molly/v1/capabilities` | inputs, outputs, edit support, progress reporting |
//! | `POST /molly/v1/jobs` | submit with a client-chosen job id |
//! | `GET /molly/v1/jobs/{id}` | state, stage, real progress |
//! | `DELETE /molly/v1/jobs/{id}` | cancel |
//! | `GET /molly/v1/jobs/{id}/result` | fetch the result file |
//!
//! Submission uses a client-chosen id, so an unknown submission
//! outcome is resolved by asking for that id — the job is never
//! resubmitted. Reconnection to the same job by id is attempted up
//! to five times and never counts as a new generation attempt.
//! Capabilities drive routing: a text-taking service receives the
//! prompt directly; an image-only service receives the approved
//! reference image and Molly says so plainly when none is available.

pub mod provider;

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::net;
use crate::tools::stub::GenerationProgress;

/// Protocol version string a conforming service reports.
pub const PROTOCOL_VERSION: &str = "molly/v1";

/// Maximum reconnects to the same remote job before giving up
/// (Product Spec section 8). Reconnects are not new attempts.
pub const MAX_RECONNECTS: u32 = 5;

/// Lease watchdog for polling: called each poll round; renews the
/// caller's job lease and returns false once this worker no longer
/// owns the job. Polling stops (and the remote job is cancelled)
/// then — a worker whose lease lapsed must not wait for a result it
/// can no longer commit.
pub type LeaseCheck<'a> = &'a (dyn Fn() -> bool + Send + Sync);

fn lease_lost_message() -> String {
    "Molly stopped waiting for that service because this device no \
     longer owns the job. Nothing was saved over your earlier work."
        .to_string()
}

fn lease_lost(check: Option<LeaseCheck<'_>>) -> bool {
    matches!(check, Some(check) if !check())
}

/// What a generation service says it can do.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ServiceCapabilities {
    pub protocol: String,
    /// Input kinds, lowercase (`"text"`, `"image"`).
    pub inputs: Vec<String>,
    /// Output kinds (`"glb"`, `"image"`, ...).
    pub outputs: Vec<String>,
    pub supports_edit: bool,
    pub supports_region_edit: bool,
    pub supports_multi_view: bool,
    pub supports_texturing: bool,
    /// True when the service reports real progress percentages.
    pub reports_progress: bool,
    pub max_images: Option<u32>,
    /// Model ids the service advertises, when it lists any
    /// (optional protocol extension; empty when it does not).
    pub models: Vec<String>,
}

impl Default for ServiceCapabilities {
    fn default() -> Self {
        ServiceCapabilities {
            protocol: PROTOCOL_VERSION.to_string(),
            inputs: Vec::new(),
            outputs: Vec::new(),
            supports_edit: false,
            supports_region_edit: false,
            supports_multi_view: false,
            supports_texturing: false,
            reports_progress: false,
            max_images: None,
            models: Vec::new(),
        }
    }
}

impl ServiceCapabilities {
    pub fn takes_text(&self) -> bool {
        self.inputs.iter().any(|i| i.eq_ignore_ascii_case("text"))
    }
    pub fn takes_image(&self) -> bool {
        self.inputs.iter().any(|i| i.eq_ignore_ascii_case("image"))
    }
    pub fn outputs_glb(&self) -> bool {
        self.outputs
            .iter()
            .any(|o| o.eq_ignore_ascii_case("glb") || o.eq_ignore_ascii_case("model/gltf-binary"))
    }
}

/// Remote job lifecycle as reported by a service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteJobStatus {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

impl RemoteJobStatus {
    /// Strict parse: `None` for anything unrecognized (callers route
    /// that through their bounded retry path instead of treating an
    /// unreadable status as a healthy running job).
    pub fn parse_strict(text: &str) -> Option<Self> {
        match text.trim().to_lowercase().as_str() {
            "queued" | "pending" => Some(RemoteJobStatus::Queued),
            "running" => Some(RemoteJobStatus::Running),
            "succeeded" | "success" | "completed" | "done" | "finished" => {
                Some(RemoteJobStatus::Succeeded)
            }
            "failed" | "error" => Some(RemoteJobStatus::Failed),
            "cancelled" | "canceled" => Some(RemoteJobStatus::Cancelled),
            _ => None,
        }
    }

    pub fn parse(text: &str) -> Self {
        match text.trim().to_lowercase().as_str() {
            "queued" | "pending" => RemoteJobStatus::Queued,
            "succeeded" | "success" | "completed" | "done" | "finished" => {
                RemoteJobStatus::Succeeded
            }
            "failed" | "error" => RemoteJobStatus::Failed,
            "cancelled" | "canceled" => RemoteJobStatus::Cancelled,
            _ => RemoteJobStatus::Running,
        }
    }
}

/// One remote job's reported state.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteJob {
    pub id: String,
    pub status: RemoteJobStatus,
    pub stage: Option<String>,
    pub progress: Option<u8>,
    pub error: Option<String>,
}

/// A job submission. `id` is chosen by Molly (it is the local job
/// id), which is what makes resolve-by-id possible.
#[derive(Debug, Clone)]
pub struct SubmitJobRequest {
    pub id: String,
    pub prompt: Option<String>,
    /// Base64-encoded reference images.
    pub images: Vec<String>,
    pub params: Value,
    /// The model selected on the generation profile, when one is
    /// set. Sent as the optional top-level `model` field; falls
    /// back to the client's configured model, and omitted entirely
    /// when neither is set so older services keep working.
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ProtocolError {
    /// A plain-language message safe to show the user.
    Message(String),
    Cancelled,
    /// The submission outcome is unknown; the caller must resolve
    /// by id, never resubmit.
    SubmissionUnknown(String),
    /// The remote job does not exist (404).
    NotFound(String),
    /// A transport/server failure worth reconnecting to the same
    /// job for.
    Transport(String),
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProtocolError::Message(msg)
            | ProtocolError::SubmissionUnknown(msg)
            | ProtocolError::NotFound(msg)
            | ProtocolError::Transport(msg) => write!(f, "{msg}"),
            ProtocolError::Cancelled => write!(f, "the job was cancelled"),
        }
    }
}

impl std::error::Error for ProtocolError {}

/// Which inputs a generation will use, decided from capabilities.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Text,
    Image,
}

/// Capability-driven routing. Text is preferred when the service
/// takes text and a prompt is available; an image is used when the
/// service takes images and one was supplied. Anything else is a
/// plain explanation of what is missing — capabilities are read
/// from the service, never inferred.
pub fn route_for(
    capabilities: &ServiceCapabilities,
    has_text: bool,
    has_image: bool,
) -> Result<Route, ProtocolError> {
    if has_text && capabilities.takes_text() {
        return Ok(Route::Text);
    }
    if has_image && capabilities.takes_image() {
        return Ok(Route::Image);
    }
    if !capabilities.takes_text() && !capabilities.takes_image() {
        return Err(ProtocolError::Message(
            "That service doesn't say whether it takes a description or a \
             picture, so Molly can't use it yet. Check the service, or choose \
             a different one in Settings → Models."
                .to_string(),
        ));
    }
    if capabilities.takes_image() && !capabilities.takes_text() {
        return Err(ProtocolError::Message(
            "That service needs a reference picture before it can make a model. \
             Add or approve a picture first, then try again."
                .to_string(),
        ));
    }
    if capabilities.takes_text() && !capabilities.takes_image() && has_image && !has_text {
        return Err(ProtocolError::Message(
            "That service takes a written description, not a picture on its \
             own. Describe the model in words and try again."
                .to_string(),
        ));
    }
    Err(ProtocolError::Message(
        "Molly doesn't have what that service needs for this model yet. \
         Describe it, or add a reference picture, and try again."
            .to_string(),
    ))
}

/// Client for one service speaking protocol v1.
pub struct MollyServiceClient {
    base_url: String,
    http: reqwest::Client,
    /// Submission-only client that never follows redirects, so a
    /// redirecting endpoint can never replay the buffered job body.
    http_submit: reqwest::Client,
    api_key: Option<String>,
    /// Model selected on the profile this client was built for;
    /// sent on submissions when set (see `SubmitJobRequest.model`).
    model: Option<String>,
    poll_interval: Duration,
}

impl fmt::Debug for MollyServiceClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MollyServiceClient")
            .field("base_url", &self.base_url)
            .field(
                "api_key",
                &self.api_key.as_ref().map(|_| crate::secrets::masked("key")),
            )
            .field("model", &self.model)
            .field("poll_interval", &self.poll_interval)
            .finish()
    }
}

impl MollyServiceClient {
    pub fn new(base_url: &str, api_key: Option<String>) -> Result<Self, String> {
        let base_url = net::normalize_base_url(base_url);
        let api_key = api_key.filter(|k| !k.trim().is_empty());
        // A key only ever goes to HTTPS (or loopback HTTP) — and
        // the same check applies when the credential rides in the
        // address's own query string, even with no separate key.
        if api_key.is_some() || net::url_has_credential_query(&base_url) {
            net::validate_credential_destination(&base_url)?;
        }
        let http = net::build_client(Duration::from_secs(10), Duration::from_secs(120))?;
        let http_submit = net::build_client_with_policy(
            Duration::from_secs(10),
            Duration::from_secs(120),
            reqwest::redirect::Policy::none(),
        )?;
        Ok(Self {
            base_url,
            http,
            http_submit,
            api_key,
            model: None,
            poll_interval: Duration::from_millis(500),
        })
    }

    /// Sets the model selected on the profile this client serves.
    /// Blank counts as unset. Submissions carry it as the optional
    /// top-level `model` field.
    pub fn with_model(mut self, model: Option<String>) -> Self {
        self.model = model.filter(|m| !m.trim().is_empty());
        self
    }

    /// The configured model, if any.
    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    pub fn with_poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval;
        self
    }

    fn authed(&self, mut request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        request
    }

    fn mask(&self, text: &str) -> String {
        match &self.api_key {
            Some(key) => net::mask_secrets(text, &[key]),
            None => text.to_string(),
        }
    }

    /// `GET /molly/v1/capabilities`.
    pub async fn capabilities(&self) -> Result<ServiceCapabilities, ProtocolError> {
        // Credential-bearing query URLs are checked before they
        // are sent (the constructor enforces this too; ordinary
        // non-secret parameters and the loopback exception pass).
        if net::url_has_credential_query(&self.base_url) {
            net::validate_credential_destination(&self.base_url).map_err(ProtocolError::Message)?;
        }
        let url = net::join_url(&self.base_url, "/molly/v1/capabilities");
        let response = net::retry_idempotent(|| self.authed(self.http.get(&url)).send(), 2)
            .await
            .map_err(ProtocolError::Message)?;
        if !response.status().is_success() {
            return Err(ProtocolError::Message(net::plain_status_error(
                response.status(),
            )));
        }
        let caps: ServiceCapabilities =
            response.json::<ServiceCapabilities>().await.map_err(|_| {
                ProtocolError::Message(
                    "That service answered, but Molly couldn't read what it can do. \
                 Check the service in Settings → Models."
                        .to_string(),
                )
            })?;
        Ok(caps)
    }

    /// `POST /molly/v1/jobs` with a client-chosen id. Transport
    /// failures, timeouts and 5xx replies are
    /// [`ProtocolError::SubmissionUnknown`]: the server may have
    /// accepted the job, so the caller resolves by id instead of
    /// resubmitting.
    pub async fn submit_job(&self, request: &SubmitJobRequest) -> Result<RemoteJob, ProtocolError> {
        let url = net::join_url(&self.base_url, "/molly/v1/jobs");
        let mut body = serde_json::json!({
            "id": request.id,
            "prompt": request.prompt,
            "images": request.images,
            "params": request.params,
        });
        // Optional top-level model: the request's own selection
        // wins, then the client's configured model. Omitted when
        // neither is set so older services see the original body.
        let model = request
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .or(self.model.as_deref());
        if let Some(model) = model {
            body["model"] = Value::String(model.to_string());
        }
        // No-redirect client: a 3xx answer is a definite response
        // from this endpoint (handled below), never a replay of the
        // buffered body to another target.
        let sent = self
            .authed(self.http_submit.post(&url).json(&body))
            .send()
            .await;
        let response = match sent {
            Ok(response) => response,
            Err(_) => {
                return Err(ProtocolError::SubmissionUnknown(
                    "Molly couldn't confirm whether that service received the \
                     job, so it checked by the job's identity instead of \
                     sending it again."
                        .to_string(),
                ));
            }
        };
        let status = response.status();
        if status.is_success() {
            let value: Value = response.json().await.map_err(|_| {
                ProtocolError::SubmissionUnknown(
                    "That service answered in a way Molly couldn't read, so it \
                     will check on the job by identity rather than sending \
                     it again."
                        .to_string(),
                )
            })?;
            parse_remote_job_strict(&value, &request.id).map_err(|_| {
                ProtocolError::SubmissionUnknown(
                    "That service answered in a way Molly couldn't read, so it \
                     will check on the job by identity rather than sending \
                     it again."
                        .to_string(),
                )
            })
        } else if status.is_server_error() {
            // Status-determined: drop the response unread so the
            // resolve-by-id lookup proceeds immediately.
            Err(ProtocolError::SubmissionUnknown(
                "That service had trouble just now, so Molly couldn't confirm \
                 the job landed. It will check on the job by identity \
                 instead of sending it again."
                    .to_string(),
            ))
        } else if status.is_redirection() {
            // The no-redirect client surfaces 3xx here instead of
            // replaying the buffered body. A redirecting proxy may
            // already have accepted the job, so the outcome is
            // uncertain: resolve by id (bounded GETs only), never
            // resubmit.
            Err(ProtocolError::SubmissionUnknown(
                "That service answered with a redirect, so Molly couldn't \
                 confirm whether it received the job. It will check on \
                 the job by identity instead of sending it again."
                    .to_string(),
            ))
        } else {
            Err(ProtocolError::Message(net::plain_status_error(status)))
        }
    }

    /// `GET /molly/v1/jobs/{id}`.
    pub async fn get_job(&self, id: &str) -> Result<RemoteJob, ProtocolError> {
        let url = net::join_url(&self.base_url, &format!("/molly/v1/jobs/{id}"));
        let sent = self.authed(self.http.get(&url)).send().await;
        let response = match sent {
            Ok(r) => r,
            Err(e) => return Err(ProtocolError::Transport(net::plain_transport_error(&e))),
        };
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(ProtocolError::NotFound(
                "That service has no record of this job yet.".to_string(),
            ));
        }
        if !response.status().is_success() {
            let status = response.status();
            return Err(ProtocolError::Transport(net::plain_status_error(status)));
        }
        let value: Value = response.json().await.map_err(|_| {
            ProtocolError::Transport("That service's reply couldn't be read.".to_string())
        })?;
        parse_remote_job_strict(&value, id)
    }

    /// `DELETE /molly/v1/jobs/{id}`. A 404 (already gone) is success.
    pub async fn cancel_job(&self, id: &str) -> Result<(), ProtocolError> {
        let url = net::join_url(&self.base_url, &format!("/molly/v1/jobs/{id}"));
        let sent = self.authed(self.http.delete(&url)).send().await;
        match sent {
            Ok(response) => {
                if response.status().is_success()
                    || response.status() == reqwest::StatusCode::NOT_FOUND
                {
                    Ok(())
                } else {
                    Err(ProtocolError::Transport(net::plain_status_error(
                        response.status(),
                    )))
                }
            }
            Err(e) => Err(ProtocolError::Transport(net::plain_transport_error(&e))),
        }
    }

    /// `GET /molly/v1/jobs/{id}/result` — the GLB bytes.
    pub async fn fetch_result(&self, id: &str) -> Result<Vec<u8>, ProtocolError> {
        let url = net::join_url(&self.base_url, &format!("/molly/v1/jobs/{id}/result"));
        let sent = self.authed(self.http.get(&url)).send().await;
        let response = match sent {
            Ok(r) => r,
            Err(e) => return Err(ProtocolError::Transport(net::plain_transport_error(&e))),
        };
        if response.status().is_success() {
            response
                .bytes()
                .await
                .map(|b| b.to_vec())
                .map_err(|e| ProtocolError::Transport(net::plain_transport_error(&e)))
        } else if response.status() == reqwest::StatusCode::NOT_FOUND {
            Err(ProtocolError::NotFound(
                "That service doesn't have the finished model ready yet.".to_string(),
            ))
        } else {
            let status = response.status();
            Err(ProtocolError::Transport(net::plain_status_error(status)))
        }
    }

    /// Submits a job and waits for its result. An unknown submission
    /// outcome is resolved by querying the client-chosen id — never
    /// by resubmitting. `on_submission_unknown`, when given, fires
    /// at the moment the outcome becomes unknown (the job engine
    /// records it so a crash cannot cause a resubmit either).
    pub async fn submit_and_wait(
        &self,
        request: &SubmitJobRequest,
        cancelled: &AtomicBool,
        progress: &Arc<dyn Fn(GenerationProgress) + Send + Sync>,
        on_submission_unknown: Option<&(dyn Fn() + Send + Sync)>,
        lease_check: Option<LeaseCheck<'_>>,
    ) -> Result<Vec<u8>, ProtocolError> {
        if cancelled.load(Ordering::SeqCst) {
            return Err(ProtocolError::Cancelled);
        }
        match self.submit_job(request).await {
            Ok(_) => {
                let outcome = self
                    .wait_for_result(&request.id, cancelled, progress, lease_check)
                    .await;
                // Polling lost touch after acceptance: same unresolved
                // ownership as a submit-time unknown — fire the hook so
                // the caller keeps its recovery marker.
                if matches!(outcome, Err(ProtocolError::SubmissionUnknown(_))) {
                    if let Some(hook) = on_submission_unknown {
                        hook();
                    }
                }
                outcome
            }
            Err(ProtocolError::SubmissionUnknown(_)) => {
                if let Some(hook) = on_submission_unknown {
                    hook();
                }
                progress(GenerationProgress {
                    stage: "Checking the service received your model request…".to_string(),
                    percent: None,
                });
                // Bounded same-id lookup retries ([`MAX_RECONNECTS`]
                // failures, like the poll loop): a transient first
                // failure never settles the outcome, and the POST is
                // never reissued — only GETs by the original id.
                let mut attempts: u32 = 0;
                loop {
                    // Checked before the initial lookup and before
                    // every retry: cancellation proceeds straight
                    // to the bounded DELETE instead of waiting out
                    // another (possibly stalled) GET round-trip.
                    if cancelled.load(Ordering::SeqCst) {
                        let _ = self.cancel_job(&request.id).await;
                        return Err(ProtocolError::Cancelled);
                    }
                    match self.get_job(&request.id).await {
                        Ok(_) => {
                            return self
                                .wait_for_result(&request.id, cancelled, progress, lease_check)
                                .await;
                        }
                        Err(_) => {
                            attempts += 1;
                            if attempts > MAX_RECONNECTS {
                                // A cancel landing during the final
                                // failed lookup still wins over the
                                // unknown-submission outcome.
                                if cancelled.load(Ordering::SeqCst) {
                                    let _ = self.cancel_job(&request.id).await;
                                    return Err(ProtocolError::Cancelled);
                                }
                                return Err(ProtocolError::SubmissionUnknown(
                                    "Molly couldn't confirm that the service received this \
                                     model request, and it won't send it again in case it \
                                     did. Check the service, then try once more when ready."
                                        .to_string(),
                                ));
                            }
                            tokio::time::sleep(self.poll_interval).await;
                        }
                    }
                }
            }
            Err(other) => Err(other),
        }
    }

    /// Polls one job by id until it succeeds (result bytes), fails
    /// (plain message), is cancelled, or the reconnect budget runs
    /// out. Transport failures reconnect to the same id up to
    /// [`MAX_RECONNECTS`] consecutive times; that never resubmits
    /// and never counts as a new attempt.
    pub async fn wait_for_result(
        &self,
        id: &str,
        cancelled: &AtomicBool,
        progress: &Arc<dyn Fn(GenerationProgress) + Send + Sync>,
        lease_check: Option<LeaseCheck<'_>>,
    ) -> Result<Vec<u8>, ProtocolError> {
        let mut consecutive_failures: u32 = 0;
        loop {
            if cancelled.load(Ordering::SeqCst) {
                let _ = self.cancel_job(id).await;
                return Err(ProtocolError::Cancelled);
            }
            if lease_lost(lease_check) {
                let _ = self.cancel_job(id).await;
                return Err(ProtocolError::Message(lease_lost_message()));
            }
            match self.get_job(id).await {
                Ok(job) => {
                    consecutive_failures = 0;
                    match job.status {
                        RemoteJobStatus::Succeeded => {
                            return self
                                .fetch_result_reconnecting(id, cancelled, lease_check)
                                .await;
                        }
                        RemoteJobStatus::Failed => {
                            let detail = job
                                .error
                                .as_deref()
                                .map(str::trim)
                                .filter(|d| !d.is_empty())
                                .map(|d| self.mask(d));
                            return Err(ProtocolError::Message(match detail {
                                Some(d) => format!(
                                    "That service couldn't finish this model: {d} \
                                     Nothing was saved over your earlier work."
                                ),
                                None => "That service couldn't finish this model. \
                                     Nothing was saved over your earlier work."
                                    .to_string(),
                            }));
                        }
                        RemoteJobStatus::Cancelled => return Err(ProtocolError::Cancelled),
                        RemoteJobStatus::Queued | RemoteJobStatus::Running => {
                            let stage = job
                                .stage
                                .clone()
                                .filter(|s| !s.trim().is_empty())
                                .unwrap_or_else(|| "Creating your model…".to_string());
                            progress(GenerationProgress {
                                stage: self.mask(&stage),
                                percent: job.progress,
                            });
                        }
                    }
                }
                Err(ProtocolError::NotFound(_)) => {
                    consecutive_failures += 1;
                    if consecutive_failures > MAX_RECONNECTS {
                        // The service accepted the job but polling lost
                        // touch: ownership is unresolved, so this stays
                        // unknown (recoverable) rather than a terminal
                        // failure. The caller keeps the marker and leaves
                        // recovery to the operator.
                        return Err(ProtocolError::SubmissionUnknown(reconnect_exhausted()));
                    }
                }
                Err(ProtocolError::Transport(_)) => {
                    consecutive_failures += 1;
                    if consecutive_failures > MAX_RECONNECTS {
                        return Err(ProtocolError::SubmissionUnknown(reconnect_exhausted()));
                    }
                }
                Err(other) => return Err(other),
            }
            tokio::time::sleep(self.poll_interval).await;
        }
    }

    async fn fetch_result_reconnecting(
        &self,
        id: &str,
        cancelled: &AtomicBool,
        lease_check: Option<LeaseCheck<'_>>,
    ) -> Result<Vec<u8>, ProtocolError> {
        let mut failures: u32 = 0;
        loop {
            if cancelled.load(Ordering::SeqCst) {
                return Err(ProtocolError::Cancelled);
            }
            if lease_lost(lease_check) {
                let _ = self.cancel_job(id).await;
                return Err(ProtocolError::Message(lease_lost_message()));
            }
            let fetched = self.fetch_result(id).await;
            // The flag may have flipped during the download: a
            // cancelled run reports cancelled whatever the download
            // settled to — success bytes, a retryable failure, or
            // any other error alike.
            if cancelled.load(Ordering::SeqCst) {
                return Err(ProtocolError::Cancelled);
            }
            match fetched {
                Ok(bytes) => {
                    if lease_lost(lease_check) {
                        return Err(ProtocolError::Message(lease_lost_message()));
                    }
                    return Ok(bytes);
                }
                Err(ProtocolError::Transport(_)) | Err(ProtocolError::NotFound(_)) => {
                    failures += 1;
                    if failures > MAX_RECONNECTS {
                        // Same unresolved-ownership rule as polling:
                        // the result may still arrive remotely.
                        return Err(ProtocolError::SubmissionUnknown(reconnect_exhausted()));
                    }
                    tokio::time::sleep(self.poll_interval).await;
                }
                Err(other) => return Err(other),
            }
        }
    }
}

fn reconnect_exhausted() -> String {
    "Molly lost touch with that service and reconnected as many times as it \
     safely could. Your prompt and earlier models are saved here — check \
     the service is running, then try again."
        .to_string()
}

/// Strict job-status parse: a missing, non-string, or unrecognized
/// `status` is an error the caller routes through its bounded
/// retry path — never a silent "running" that resets failure counts.
pub fn parse_remote_job_strict(
    value: &Value,
    fallback_id: &str,
) -> Result<RemoteJob, ProtocolError> {
    let status_text = value.get("status").and_then(Value::as_str).ok_or_else(|| {
        ProtocolError::Transport("That service's reply had no readable job status.".to_string())
    })?;
    let status = RemoteJobStatus::parse_strict(status_text).ok_or_else(|| {
        ProtocolError::Transport(
            "That service's reply had a job status Molly couldn't read.".to_string(),
        )
    })?;
    let mut job = parse_remote_job(value, fallback_id);
    job.status = status;
    Ok(job)
}

/// Parses one job-status payload, tolerating the `id` it was asked
/// about when the payload omits its own.
pub fn parse_remote_job(value: &Value, fallback_id: &str) -> RemoteJob {
    let id = value
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or(fallback_id)
        .to_string();
    let status = RemoteJobStatus::parse(
        value
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("running"),
    );
    let stage = value
        .get("stage")
        .and_then(Value::as_str)
        .map(str::to_string);
    let progress = value
        .get("progress")
        .and_then(Value::as_u64)
        .map(|p| p.min(100) as u8);
    let error = value
        .get("error")
        .and_then(Value::as_str)
        .map(str::to_string);
    RemoteJob {
        id,
        status,
        stage,
        progress,
        error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testsupport::{MockMollyServer, MollyMode};
    use std::sync::atomic::AtomicBool;

    type ProgressLog = Arc<std::sync::Mutex<Vec<GenerationProgress>>>;

    fn progress_sink() -> (crate::tools::stub::ProgressCallback, ProgressLog) {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = seen.clone();
        (
            Arc::new(move |p: GenerationProgress| captured.lock().expect("lock").push(p)),
            seen,
        )
    }

    fn client(base: &str) -> MollyServiceClient {
        MollyServiceClient::new(base, None)
            .expect("client")
            .with_poll_interval(Duration::from_millis(10))
    }

    fn request(id: &str) -> SubmitJobRequest {
        SubmitJobRequest {
            id: id.to_string(),
            prompt: Some("a wooden cup".to_string()),
            images: Vec::new(),
            params: serde_json::json!({}),
            model: None,
        }
    }

    #[tokio::test]
    async fn happy_path_submit_poll_result() {
        let server = MockMollyServer::start(MollyMode::Normal).await;
        let client = client(&server.base_url());
        let (progress, seen) = progress_sink();
        let cancelled = AtomicBool::new(false);
        let bytes = client
            .submit_and_wait(&request("job-1"), &cancelled, &progress, None, None)
            .await
            .expect("result bytes");
        assert!(bytes.starts_with(b"glTF"), "expected GLB bytes");
        assert_eq!(server.submission_count().await, 1);
        assert!(
            seen.lock()
                .expect("lock")
                .iter()
                .any(|p| p.percent == Some(50)),
            "progress stages reported: {:?}",
            seen.lock().expect("lock")
        );
    }

    #[tokio::test]
    async fn submit_body_includes_the_selected_model_when_set() {
        let server = MockMollyServer::start(MollyMode::Normal).await;
        let client = client(&server.base_url()).with_model(Some("chosen-3d".to_string()));
        let (progress, _seen) = progress_sink();
        let cancelled = AtomicBool::new(false);
        client
            .submit_and_wait(&request("job-model"), &cancelled, &progress, None, None)
            .await
            .expect("result bytes");
        let submitted = server.last_submission().await.expect("submission");
        assert_eq!(
            submitted["model"].as_str(),
            Some("chosen-3d"),
            "client model sent to the service: {submitted}"
        );

        // A per-request model wins over the client's configured one.
        let mut override_request = request("job-model-override");
        override_request.model = Some("request-model".to_string());
        client
            .submit_and_wait(&override_request, &cancelled, &progress, None, None)
            .await
            .expect("result bytes");
        let submitted = server.last_submission().await.expect("submission");
        assert_eq!(submitted["model"].as_str(), Some("request-model"));
    }

    #[tokio::test]
    async fn submit_body_omits_model_when_none_is_selected() {
        let server = MockMollyServer::start(MollyMode::Normal).await;
        let (progress, _seen) = progress_sink();
        let cancelled = AtomicBool::new(false);

        // No client model: the field is absent entirely, so older
        // services see the original submission body.
        client(&server.base_url())
            .submit_and_wait(&request("job-nomodel"), &cancelled, &progress, None, None)
            .await
            .expect("result bytes");
        let submitted = server.last_submission().await.expect("submission");
        assert!(
            submitted.get("model").is_none(),
            "no model key when none selected: {submitted}"
        );

        // A blank client model counts as unset too.
        client(&server.base_url())
            .with_model(Some("   ".to_string()))
            .submit_and_wait(&request("job-blank"), &cancelled, &progress, None, None)
            .await
            .expect("result bytes");
        let submitted = server.last_submission().await.expect("submission");
        assert!(
            submitted.get("model").is_none(),
            "blank model omitted: {submitted}"
        );
    }

    #[tokio::test]
    async fn unknown_submission_resolves_by_id_without_resubmitting() {
        let server = MockMollyServer::start(MollyMode::UnknownSubmission).await;
        let client = client(&server.base_url());
        let (progress, _seen) = progress_sink();
        let cancelled = AtomicBool::new(false);
        let unknown_hook = Arc::new(AtomicBool::new(false));
        let hook_flag = unknown_hook.clone();
        let hook: Arc<dyn Fn() + Send + Sync> =
            Arc::new(move || hook_flag.store(true, Ordering::SeqCst));
        let bytes = client
            .submit_and_wait(
                &request("job-2"),
                &cancelled,
                &progress,
                Some(hook.as_ref()),
                None,
            )
            .await
            .expect("resolved by id");
        assert!(bytes.starts_with(b"glTF"));
        assert_eq!(
            server.submission_count().await,
            1,
            "exactly one POST must be sent"
        );
        assert!(unknown_hook.load(Ordering::SeqCst), "hook fired");
    }

    #[tokio::test]
    async fn reconnect_limit_is_five_and_never_resubmits() {
        let server = MockMollyServer::start(MollyMode::AlwaysFailGet).await;
        let client = client(&server.base_url());
        let (progress, _seen) = progress_sink();
        let cancelled = AtomicBool::new(false);
        let error = client
            .submit_and_wait(&request("job-3"), &cancelled, &progress, None, None)
            .await
            .expect_err("must exhaust reconnects");
        assert!(
            error.to_string().contains("reconnected as many times"),
            "error: {error}"
        );
        assert_eq!(server.submission_count().await, 1, "no resubmission");
        assert_eq!(
            server.get_job_count().await,
            (MAX_RECONNECTS + 1) as usize,
            "initial poll plus five reconnects"
        );
    }

    #[tokio::test]
    async fn cancel_deletes_the_remote_job() {
        let server = MockMollyServer::start(MollyMode::SlowRunning).await;
        let (progress, _seen) = progress_sink();
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = cancelled.clone();
        let req = request("job-4");
        let task_client_base = server.base_url();
        let handle = tokio::spawn(async move {
            let c = MollyServiceClient::new(&task_client_base, None)
                .expect("client")
                .with_poll_interval(Duration::from_millis(10));
            c.submit_and_wait(&req, &flag, &progress, None, None).await
        });
        // Wait until the server has the job, then cancel locally.
        for _ in 0..100 {
            if server.submission_count().await >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        cancelled.store(true, Ordering::SeqCst);
        let error = tokio::time::timeout(Duration::from_secs(3), handle)
            .await
            .expect("cancel must stop polling")
            .expect("task")
            .expect_err("cancelled expected");
        assert!(matches!(error, ProtocolError::Cancelled));
        assert_eq!(server.delete_count().await, 1, "DELETE must be sent");
    }

    #[tokio::test]
    async fn cancel_during_result_download_returns_cancelled_not_bytes() {
        let server = MockMollyServer::start(MollyMode::SlowResult).await;
        let client = MollyServiceClient::new(&server.base_url(), None)
            .expect("client")
            .with_poll_interval(Duration::from_millis(10));
        let (progress, _seen) = progress_sink();
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = cancelled.clone();
        let req = request("job-slow-result");
        let handle = tokio::spawn(async move {
            client
                .submit_and_wait(&req, &flag, &progress, None, None)
                .await
        });
        // Wait until submitted, then cancel while the (300 ms) result
        // download is in flight.
        for _ in 0..100 {
            if server.submission_count().await >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
        cancelled.store(true, Ordering::SeqCst);
        let error = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("download path must answer")
            .expect("task")
            .expect_err("cancelled during download must not succeed");
        assert!(matches!(error, ProtocolError::Cancelled), "error: {error}");
    }

    #[tokio::test]
    async fn cancel_during_unknown_submission_lookup_cancels_and_reports_cancelled() {
        let server = MockMollyServer::start(MollyMode::UnknownSubmissionUnreachableGet).await;
        let client = MollyServiceClient::new(&server.base_url(), None)
            .expect("client")
            .with_poll_interval(Duration::from_millis(10));
        let (progress, _seen) = progress_sink();
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = cancelled.clone();
        let hook: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            flag.store(true, Ordering::SeqCst);
        });
        let error = client
            .submit_and_wait(
                &request("job-unknown-cancel"),
                &cancelled,
                &progress,
                Some(hook.as_ref()),
                None,
            )
            .await
            .expect_err("cancelled lookup must not report unknown");
        assert!(matches!(error, ProtocolError::Cancelled), "error: {error}");
        assert_eq!(server.delete_count().await, 1, "one bounded DELETE sent");
    }

    #[tokio::test]
    async fn lost_lease_stops_polling_and_cancels_remote_job() {
        let server = MockMollyServer::start(MollyMode::SlowRunning).await;
        let client = MollyServiceClient::new(&server.base_url(), None)
            .expect("client")
            .with_poll_interval(Duration::from_millis(10));
        let (progress, _seen) = progress_sink();
        let cancelled = AtomicBool::new(false);
        let lease_check: &(dyn Fn() -> bool + Send + Sync) = &|| false;
        let error = tokio::time::timeout(
            Duration::from_secs(5),
            client.submit_and_wait(
                &request("job-lease-lost"),
                &cancelled,
                &progress,
                None,
                Some(lease_check),
            ),
        )
        .await
        .expect("lease loss must stop polling")
        .expect_err("lease loss is an error");
        let message = error.to_string();
        assert!(
            message.contains("no longer owns the job"),
            "error: {message}"
        );
        assert_eq!(
            server.delete_count().await,
            1,
            "remote job cancelled on lease loss"
        );
    }

    #[tokio::test]
    async fn garbage_status_exhausts_reconnects_without_resubmitting() {
        let server = MockMollyServer::start(MollyMode::GarbageStatus).await;
        let client = MollyServiceClient::new(&server.base_url(), None)
            .expect("client")
            .with_poll_interval(Duration::from_millis(10));
        let (progress, _seen) = progress_sink();
        let cancelled = AtomicBool::new(false);
        let error = client
            .submit_and_wait(&request("job-garbage"), &cancelled, &progress, None, None)
            .await
            .expect_err("garbage status must exhaust the reconnect budget");
        assert!(
            error.to_string().contains("reconnected as many times"),
            "error: {error}"
        );
        assert_eq!(server.submission_count().await, 1, "never resubmitted");
    }

    #[tokio::test]
    async fn submission_redirect_is_not_followed_or_replayed() {
        let server = MockMollyServer::start(MollyMode::RedirectSubmit).await;
        let client = MollyServiceClient::new(&server.base_url(), None)
            .expect("client")
            .with_poll_interval(Duration::from_millis(10));
        // The 307 is treated as an uncertain submission: the
        // client never follows or replays the POST, and instead
        // resolves the same job id by lookup — the mock accepted
        // the job before redirecting, so the wait completes.
        let (progress, _seen) = progress_sink();
        let cancelled = AtomicBool::new(false);
        let bytes = client
            .submit_and_wait(&request("job-redirect"), &cancelled, &progress, None, None)
            .await
            .expect("redirect resolves by id without resubmitting");
        assert!(bytes.starts_with(b"glTF"), "result bytes: {bytes:?}");
        assert_eq!(
            server.submission_count().await,
            1,
            "the buffered body must never be replayed to the redirect target"
        );
        assert!(
            server.get_job_count().await >= 1,
            "the redirect outcome is resolved by a same-id lookup"
        );
    }

    #[tokio::test]
    async fn unknown_lookup_retries_same_id_before_giving_up() {
        let server = MockMollyServer::start(MollyMode::UnknownSubmissionUnreachableGet).await;
        let client = MollyServiceClient::new(&server.base_url(), None)
            .expect("client")
            .with_poll_interval(Duration::from_millis(10));
        let (progress, _seen) = progress_sink();
        let cancelled = AtomicBool::new(false);
        let error = client
            .submit_and_wait(
                &request("job-unknown-retry"),
                &cancelled,
                &progress,
                None,
                None,
            )
            .await
            .expect_err("unreachable lookup stays unknown after retries");
        assert!(
            matches!(error, ProtocolError::SubmissionUnknown(_)),
            "error: {error}"
        );
        assert_eq!(server.submission_count().await, 1, "no second POST");
        assert!(
            server.get_job_count().await > MAX_RECONNECTS as usize,
            "lookup used the reconnect budget: {}",
            server.get_job_count().await
        );
    }

    #[test]
    fn strict_status_parse_keeps_documented_aliases() {
        for (text, expected) in [
            ("queued", RemoteJobStatus::Queued),
            ("pending", RemoteJobStatus::Queued),
            ("running", RemoteJobStatus::Running),
            ("success", RemoteJobStatus::Succeeded),
            ("completed", RemoteJobStatus::Succeeded),
            ("done", RemoteJobStatus::Succeeded),
            ("error", RemoteJobStatus::Failed),
            ("canceled", RemoteJobStatus::Cancelled),
        ] {
            assert_eq!(
                RemoteJobStatus::parse_strict(text),
                Some(expected),
                "{text}"
            );
        }
        assert_eq!(RemoteJobStatus::parse_strict("banana"), None);
        let missing = serde_json::json!({"id": "j"});
        assert!(parse_remote_job_strict(&missing, "j").is_err());
        let non_string = serde_json::json!({"id": "j", "status": 42});
        assert!(parse_remote_job_strict(&non_string, "j").is_err());
    }

    #[tokio::test]
    async fn failed_remote_job_maps_to_plain_message_without_key() {
        let server = MockMollyServer::start(MollyMode::JobFails).await;
        let client = MollyServiceClient::new(&server.base_url(), Some("sekrit".to_string()))
            .expect("client")
            .with_poll_interval(Duration::from_millis(10));
        let (progress, _seen) = progress_sink();
        let cancelled = AtomicBool::new(false);
        let error = client
            .submit_and_wait(&request("job-5"), &cancelled, &progress, None, None)
            .await
            .expect_err("job failure expected");
        assert!(!error.to_string().contains("sekrit"), "key leaked: {error}");
        assert!(
            error.to_string().contains("couldn't finish"),
            "error: {error}"
        );
    }

    #[test]
    fn capability_routing_text_image_and_missing() {
        let text_caps = ServiceCapabilities {
            inputs: vec!["text".to_string()],
            outputs: vec!["glb".to_string()],
            ..Default::default()
        };
        assert_eq!(route_for(&text_caps, true, false), Ok(Route::Text));
        let err = route_for(&text_caps, false, true).expect_err("image-only input to text service");
        assert!(err.to_string().contains("written description"));

        let image_caps = ServiceCapabilities {
            inputs: vec!["image".to_string()],
            outputs: vec!["glb".to_string()],
            ..Default::default()
        };
        assert_eq!(route_for(&image_caps, false, true), Ok(Route::Image));
        let err =
            route_for(&image_caps, true, false).expect_err("text-only input to image service");
        assert!(err.to_string().contains("reference picture"));

        let unknown = ServiceCapabilities::default();
        let err = route_for(&unknown, true, true).expect_err("unknown capabilities");
        assert!(err.to_string().contains("doesn't say whether"));
    }

    #[test]
    fn capabilities_parse_optional_advertised_models() {
        let caps: ServiceCapabilities = serde_json::from_str(
            r#"{"protocol":"molly/v1","inputs":["text"],"outputs":["glb"],"models":["demo-a","demo-b"]}"#,
        )
        .expect("caps with models");
        assert_eq!(
            caps.models,
            vec!["demo-a".to_string(), "demo-b".to_string()]
        );
        let bare: ServiceCapabilities =
            serde_json::from_str(r#"{"protocol":"molly/v1","inputs":["text"]}"#)
                .expect("caps without models");
        assert!(bare.models.is_empty());
        // Missing outputs and an explicit empty array both parse
        // to an empty list (separate cases, both covered).
        assert!(bare.outputs.is_empty());
        let explicit_empty: ServiceCapabilities =
            serde_json::from_str(r#"{"protocol":"molly/v1","inputs":["text"],"outputs":[]}"#)
                .expect("caps with explicit empty outputs");
        assert!(explicit_empty.outputs.is_empty());
    }

    #[tokio::test]
    async fn capabilities_are_read_from_the_service() {
        let server = MockMollyServer::start(MollyMode::ImageOnly).await;
        let caps = client(&server.base_url())
            .capabilities()
            .await
            .expect("caps");
        assert!(caps.takes_image() && !caps.takes_text());
        assert!(caps.outputs_glb());
    }
}
