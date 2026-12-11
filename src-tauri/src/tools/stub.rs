//! The `generate` tool: a pluggable **async** provider trait with a
//! deterministic stub implementation (kept for tests) and the real
//! protocol/adapter implementations in Milestone 2 behind the same
//! trait.
//!
//! The stub builds a small cube GLB from scratch (its own writer, no
//! outside code) whose size is a deterministic function of the prompt,
//! so tests can assert byte-for-byte reproducibility.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use async_trait::async_trait;

use super::{Result, Tool, ToolContext, ToolError, ToolInput, ToolKind, ToolManifest, ToolOutput};
use crate::jobs::JobEngine;

/// One generation request handed to a [`GenerationProvider`].
#[derive(Debug, Clone)]
pub struct GenerationRequest {
    /// Written description, when the run has one.
    pub prompt: Option<String>,
    /// Base64-encoded reference images, when the run has any.
    pub image_base64: Vec<String>,
    /// Client-chosen remote job id. For protocol services this is
    /// the local job id, so a job can be found again by identity.
    pub external_job_id: String,
    /// Extra validated parameters from the tool call.
    pub params: serde_json::Value,
}

impl GenerationRequest {
    pub fn text(prompt: &str, external_job_id: &str) -> Self {
        GenerationRequest {
            prompt: Some(prompt.to_string()),
            image_base64: Vec::new(),
            external_job_id: external_job_id.to_string(),
            params: serde_json::json!({}),
        }
    }
}

/// Progress reported by a long-running provider: a plain stage
/// sentence and, only when the service reports real progress, a
/// percentage. Molly never invents percentages.
#[derive(Debug, Clone, PartialEq)]
pub struct GenerationProgress {
    pub stage: String,
    pub percent: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GenerationError {
    /// Already a plain-language sentence safe to show the user.
    Message(String),
    Cancelled,
}

impl std::fmt::Display for GenerationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GenerationError::Message(msg) => write!(f, "{msg}"),
            GenerationError::Cancelled => write!(f, "the job was cancelled"),
        }
    }
}

impl std::error::Error for GenerationError {}

impl From<String> for GenerationError {
    fn from(message: String) -> Self {
        GenerationError::Message(message)
    }
}

pub type ProgressCallback = Arc<dyn Fn(GenerationProgress) + Send + Sync>;

/// Backend that turns a prompt (and optional reference images) into
/// GLB bytes. Implementations poll their service, honour
/// `cancelled`, report real progress through `progress`, and invoke
/// `on_submission_unknown` the moment a remote submission's outcome
/// becomes unknown. `lease_check` renews/validates the caller's job
/// lease while polling and returns false once the worker no longer
/// owns the job: polling providers stop (and cancel remotely) then,
/// instead of waiting for a result nobody can commit.
#[async_trait]
pub trait GenerationProvider: Send + Sync {
    async fn generate_glb(
        &self,
        request: &GenerationRequest,
        cancelled: &AtomicBool,
        progress: &ProgressCallback,
        on_submission_unknown: &Arc<dyn Fn() + Send + Sync>,
        lease_check: &Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> std::result::Result<Vec<u8>, GenerationError>;
}

/// Deterministic stand-in backend used by tests. The app's generate
/// command does not use it silently: with no generation service
/// configured it explains the missing connection instead of
/// presenting a placeholder as a real generation.
#[derive(Debug, Default, Clone, Copy)]
pub struct StubGenerationProvider;

#[async_trait]
impl GenerationProvider for StubGenerationProvider {
    async fn generate_glb(
        &self,
        request: &GenerationRequest,
        _cancelled: &AtomicBool,
        _progress: &ProgressCallback,
        _on_submission_unknown: &Arc<dyn Fn() + Send + Sync>,
        _lease_check: &Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> std::result::Result<Vec<u8>, GenerationError> {
        let prompt = request.prompt.as_deref().unwrap_or_default();
        Ok(build_cube_glb(scale_for_prompt(prompt)))
    }
}

/// Synchronous convenience for the stub bytes (tests, fixtures).
pub fn stub_bytes_for_prompt(prompt: &str) -> Vec<u8> {
    build_cube_glb(scale_for_prompt(prompt))
}

/// FNV-1a based deterministic scale in [0.8, 1.2].
fn scale_for_prompt(prompt: &str) -> f32 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in prompt.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let milli = (hash % 401) as f32;
    0.8 + milli / 1000.0
}

/// Builds a one-cube GLB (24 vertices, 12 triangles, named mesh/node,
/// no texture, no UVs, no rig) with half-size `scale`.
pub fn build_cube_glb(scale: f32) -> Vec<u8> {
    // (normal, corners[4]) per face, wound so triangles face outward.
    let faces: [([f32; 3], [[f32; 3]; 4]); 6] = [
        (
            [1.0, 0.0, 0.0],
            [
                [1.0, -1.0, -1.0],
                [1.0, 1.0, -1.0],
                [1.0, 1.0, 1.0],
                [1.0, -1.0, 1.0],
            ],
        ),
        (
            [-1.0, 0.0, 0.0],
            [
                [-1.0, -1.0, 1.0],
                [-1.0, 1.0, 1.0],
                [-1.0, 1.0, -1.0],
                [-1.0, -1.0, -1.0],
            ],
        ),
        (
            [0.0, 1.0, 0.0],
            [
                [-1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, -1.0],
                [-1.0, 1.0, -1.0],
            ],
        ),
        (
            [0.0, -1.0, 0.0],
            [
                [-1.0, -1.0, -1.0],
                [1.0, -1.0, -1.0],
                [1.0, -1.0, 1.0],
                [-1.0, -1.0, 1.0],
            ],
        ),
        (
            [0.0, 0.0, 1.0],
            [
                [-1.0, -1.0, 1.0],
                [1.0, -1.0, 1.0],
                [1.0, 1.0, 1.0],
                [-1.0, 1.0, 1.0],
            ],
        ),
        (
            [0.0, 0.0, -1.0],
            [
                [1.0, -1.0, -1.0],
                [-1.0, -1.0, -1.0],
                [-1.0, 1.0, -1.0],
                [1.0, 1.0, -1.0],
            ],
        ),
    ];

    let mut positions: Vec<[f32; 3]> = Vec::with_capacity(24);
    let mut normals: Vec<[f32; 3]> = Vec::with_capacity(24);
    let mut indices: Vec<u32> = Vec::with_capacity(36);
    for (normal, corners) in &faces {
        let base = positions.len() as u32;
        for corner in corners {
            positions.push([corner[0] * scale, corner[1] * scale, corner[2] * scale]);
            normals.push(*normal);
        }
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }

    let mut bin: Vec<u8> = Vec::new();
    for vertex in &positions {
        for component in vertex {
            bin.extend_from_slice(&component.to_le_bytes());
        }
    }
    for normal in &normals {
        for component in normal {
            bin.extend_from_slice(&component.to_le_bytes());
        }
    }
    let index_offset = bin.len();
    for index in &indices {
        bin.extend_from_slice(&index.to_le_bytes());
    }
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }

    let pos_len = positions.len() * 12;
    let norm_len = normals.len() * 12;
    let index_len = indices.len() * 4;
    let lo = -scale;
    let hi = scale;
    let json = serde_json::to_string(&serde_json::json!({
        "asset": {"version": "2.0", "generator": "Molly stub provider"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0, "name": "Model"}],
        "meshes": [{"name": "Model", "primitives": [{
            "attributes": {"POSITION": 0, "NORMAL": 1},
            "indices": 2,
            "mode": 4,
        }]}],
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": positions.len(), "type": "VEC3",
             "min": [lo, lo, lo], "max": [hi, hi, hi]},
            {"bufferView": 1, "componentType": 5126, "count": normals.len(), "type": "VEC3"},
            {"bufferView": 2, "componentType": 5125, "count": indices.len(), "type": "SCALAR"},
        ],
        "bufferViews": [
            {"buffer": 0, "byteOffset": 0, "byteLength": pos_len},
            {"buffer": 0, "byteOffset": pos_len, "byteLength": norm_len},
            {"buffer": 0, "byteOffset": index_offset, "byteLength": index_len},
        ],
        "buffers": [{"byteLength": bin.len()}],
    }))
    .expect("serialize cube glb json");

    let mut json_padded = json.into_bytes();
    while !json_padded.len().is_multiple_of(4) {
        json_padded.push(b' ');
    }
    let total_len = 12 + 8 + json_padded.len() + 8 + bin.len();
    let mut glb: Vec<u8> = Vec::with_capacity(total_len);
    glb.extend_from_slice(b"glTF");
    glb.extend_from_slice(&2u32.to_le_bytes());
    glb.extend_from_slice(&(total_len as u32).to_le_bytes());
    glb.extend_from_slice(&(json_padded.len() as u32).to_le_bytes());
    glb.extend_from_slice(b"JSON");
    glb.extend_from_slice(&json_padded);
    glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    glb.extend_from_slice(b"BIN\0");
    glb.extend_from_slice(&bin);
    glb
}

/// The `generate` built-in tool.
/// Extra generation parameters with the already-extracted request
/// fields removed: `prompt`, `imageBase64` and
/// `referenceImageBase64` travel as the request's own fields, never
/// duplicated inside the service params object. Unrelated settings
/// are preserved untouched.
pub fn generation_extra_params(params: &serde_json::Value) -> serde_json::Value {
    let mut extra = params.clone();
    if let Some(object) = extra.as_object_mut() {
        for key in ["prompt", "imageBase64", "referenceImageBase64"] {
            object.remove(key);
        }
    }
    extra
}

pub struct GenerateTool {
    provider: Arc<dyn GenerationProvider>,
    /// When set, an unknown remote submission is recorded on the
    /// local job (with its lease token) so crash recovery takes the
    /// resolve-by-id path instead of ever resubmitting.
    engine: Option<JobEngine>,
}

impl GenerateTool {
    pub fn new(provider: Arc<dyn GenerationProvider>) -> Self {
        GenerateTool {
            provider,
            engine: None,
        }
    }

    pub fn with_engine(provider: Arc<dyn GenerationProvider>, engine: JobEngine) -> Self {
        GenerateTool {
            provider,
            engine: Some(engine),
        }
    }
}

#[async_trait]
impl Tool for GenerateTool {
    fn manifest(&self) -> ToolManifest {
        ToolManifest {
            id: "generate".to_string(),
            label: "Make a model".to_string(),
            user_summary: "Create a new 3D model from a description.".to_string(),
            internal: false,
            version: "1".to_string(),
            kind: ToolKind::Builtin,
            input_kind: None,
            required_traits: Vec::new(),
            output_kind: Some("glb".to_string()),
            output_traits: vec!["mesh".to_string(), "has_named_parts".to_string()],
            cancellable: true,
        }
    }

    async fn run(&self, ctx: &ToolContext, input: &ToolInput) -> Result<ToolOutput> {
        if ctx.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        let prompt = input
            .params
            .get("prompt")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string);
        let image_base64: Vec<String> = ["imageBase64", "referenceImageBase64"]
            .iter()
            .filter_map(|key| input.params.get(*key))
            .filter_map(|value| value.as_str())
            .filter(|text| !text.trim().is_empty())
            .map(str::to_string)
            .collect();
        if prompt.is_none() && image_base64.is_empty() {
            return Err(ToolError::Message(
                "describe the model you would like to make, or add a reference picture".to_string(),
            ));
        }
        let request = GenerationRequest {
            prompt,
            image_base64,
            external_job_id: ctx.job_id.clone(),
            params: generation_extra_params(&input.params),
        };
        let engine = self.engine.clone();
        let job_id = ctx.job_id.clone();
        let lease_token = ctx.lease_token.clone();
        let lease_engine = engine.clone();
        let lease_job_id = job_id.clone();
        let lease_token_for_check = lease_token.clone();
        let clear_engine = engine.clone();
        let clear_job_id = job_id.clone();
        let clear_lease_token = lease_token.clone();
        // Persist the remote id + submission-in-progress marker
        // BEFORE the POST: a crash after sending but before any
        // reply must recover as NeedsRecovery, never blindly
        // resubmit as Pending. If the marker write fails, do not
        // send at all.
        if let Some(engine) = &engine {
            engine
                .mark_submission_unknown(&job_id, &lease_token, Some(&job_id))
                .map_err(|e| {
                    ToolError::Message(format!(
                        "Molly couldn't record the service request before sending it: {e}"
                    ))
                })?;
        }
        let unknown_fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let unknown_fired_in_hook = unknown_fired.clone();
        let on_unknown: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            unknown_fired_in_hook.store(true, std::sync::atomic::Ordering::SeqCst);
            if let Some(engine) = &engine {
                let _ = engine.mark_submission_unknown(&job_id, &lease_token, Some(&job_id));
            }
        });
        let lease_check: Arc<dyn Fn() -> bool + Send + Sync> =
            Arc::new(move || match &lease_engine {
                Some(engine) => engine.heartbeat(&lease_job_id, &lease_token_for_check, 1_800_000),
                None => true,
            });
        let outcome = self
            .provider
            .generate_glb(
                &request,
                &ctx.cancelled,
                &ctx.progress,
                &on_unknown,
                &lease_check,
            )
            .await;
        let bytes = match outcome {
            Ok(bytes) => bytes,
            Err(error) => {
                // A known outcome (no unknown hook fired): clear the
                // pre-submission marker so recovery may requeue.
                // An unknown outcome keeps the marker (NeedsRecovery).
                if !unknown_fired.load(std::sync::atomic::Ordering::SeqCst) {
                    if let Some(engine) = &clear_engine {
                        let _ = engine.clear_submission_unknown(&clear_job_id, &clear_lease_token);
                    }
                }
                return Err(match error {
                    GenerationError::Cancelled => ToolError::Cancelled,
                    GenerationError::Message(msg) => ToolError::Message(msg),
                });
            }
        };
        if ctx.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        Ok(ToolOutput::blob(bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inspector::inspect_glb_bytes;

    #[test]
    fn cube_glb_inspects_as_expected() {
        let traits = inspect_glb_bytes(&build_cube_glb(1.0)).expect("inspect cube");
        assert_eq!(traits.triangle_count, 12);
        assert_eq!(traits.vertex_count, 24);
        assert!(traits.has_named_parts);
        assert!(!traits.has_texture);
        assert!(!traits.has_uv);
        assert!(!traits.has_rig_or_skin);
        assert_eq!(traits.bounds_min, [-1.0, -1.0, -1.0]);
        assert_eq!(traits.bounds_max, [1.0, 1.0, 1.0]);
    }

    #[tokio::test]
    async fn stub_provider_is_deterministic() {
        let provider = StubGenerationProvider;
        let cancelled = AtomicBool::new(false);
        let progress: ProgressCallback = Arc::new(|_| {});
        let hook: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let lease: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(|| true);
        let request = GenerationRequest::text("a little house", "job-1");
        let a = provider
            .generate_glb(&request, &cancelled, &progress, &hook, &lease)
            .await
            .expect("gen a");
        let b = provider
            .generate_glb(&request, &cancelled, &progress, &hook, &lease)
            .await
            .expect("gen b");
        assert_eq!(a, b);
        assert_eq!(a, stub_bytes_for_prompt("a little house"));
    }
}
