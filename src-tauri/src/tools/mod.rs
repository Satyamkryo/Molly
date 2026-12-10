//! Tool system (Architecture section 6): every capability that creates
//! or changes an asset is a tool with a manifest, run through the job
//! engine under a lease, taking an immutable asset version in and
//! producing a new asset version out. Nothing is overwritten.
//!
//! Built-ins registered at start: `generate` (stub provider in
//! Milestone 1; real adapters arrive in Milestone 2) and `export`.

pub mod export;
pub mod stub;

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde_json::Value;

use crate::clock::system_now_ms;
use crate::inspector::inspect_glb_bytes;
use crate::jobs::{Job, JobEngine};
use crate::store::{Asset, AssetVersion, NewVersion, Store};

pub use stub::{build_cube_glb, GenerationProvider, StubGenerationProvider};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    Builtin,
    Worker,
    Endpoint,
}

impl ToolKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ToolKind::Builtin => "builtin",
            ToolKind::Worker => "worker",
            ToolKind::Endpoint => "endpoint",
        }
    }
}

/// Plain-language tool description. `label` and `user_summary` are the
/// only wording users (and Molly) ever see; `internal` tools are hidden
/// from her capability descriptions (Architecture section 8.5).
#[derive(Debug, Clone)]
pub struct ToolManifest {
    pub id: String,
    pub label: String,
    pub user_summary: String,
    pub internal: bool,
    pub version: String,
    pub kind: ToolKind,
    /// Accepted input asset kind (e.g. `"glb"`), where relevant.
    pub input_kind: Option<String>,
    /// Traits the input version must carry (e.g. `"has_uv"`).
    pub required_traits: Vec<String>,
    /// Produced asset kind, where the tool creates a version.
    pub output_kind: Option<String>,
    /// Traits the output is expected to carry.
    pub output_traits: Vec<String>,
    pub cancellable: bool,
}

/// Run context handed to a tool: job identity, lease token, a
/// cancellation flag, and a scratch folder that is swept afterwards.
#[derive(Debug, Clone)]
pub struct ToolContext {
    pub job_id: String,
    pub lease_token: String,
    pub cancelled: Arc<AtomicBool>,
    pub scratch_dir: PathBuf,
}

impl ToolContext {
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

/// Tool input: an optional immutable asset version (absent when a tool
/// creates something from nothing, like `generate`) plus parameters.
#[derive(Debug, Clone)]
pub struct ToolInput {
    pub version: Option<AssetVersion>,
    pub params: Value,
}

/// Tool output: either new blob bytes (which become a new asset
/// version) or an exported file path (the `export` tool).
#[derive(Debug, Clone)]
pub struct ToolOutput {
    pub blob_bytes: Option<Vec<u8>>,
    pub blob_kind: String,
    pub blob_mime: String,
    pub exported_path: Option<PathBuf>,
}

impl ToolOutput {
    pub fn blob(bytes: Vec<u8>) -> Self {
        ToolOutput {
            blob_bytes: Some(bytes),
            blob_kind: "glb".to_string(),
            blob_mime: "model/gltf-binary".to_string(),
            exported_path: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolError {
    Message(String),
    Cancelled,
    NoSuchTool(String),
    Job(String),
    Store(String),
}

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ToolError::Message(msg) => write!(f, "{msg}"),
            ToolError::Cancelled => write!(f, "the job was cancelled"),
            ToolError::NoSuchTool(id) => write!(f, "no tool is registered as {id}"),
            ToolError::Job(detail) => write!(f, "job problem: {detail}"),
            ToolError::Store(detail) => write!(f, "store problem: {detail}"),
        }
    }
}

impl std::error::Error for ToolError {}

impl From<crate::jobs::JobError> for ToolError {
    fn from(error: crate::jobs::JobError) -> Self {
        ToolError::Job(error.to_string())
    }
}

impl From<crate::store::StoreError> for ToolError {
    fn from(error: crate::store::StoreError) -> Self {
        ToolError::Store(error.to_string())
    }
}

pub type Result<T> = std::result::Result<T, ToolError>;

/// The run contract (Architecture section 6.3): receive input versions,
/// parameters and a context; finish with new-version bytes or an error;
/// stop when cancelled.
pub trait Tool: Send + Sync {
    fn manifest(&self) -> ToolManifest;
    fn run(&self, ctx: &ToolContext, input: &ToolInput) -> Result<ToolOutput>;
}

/// Registered tools by id. Built-ins are registered at start; optional
/// add-ons register later without changing callers.
#[derive(Clone, Default)]
pub struct Registry {
    tools: HashMap<String, Arc<dyn Tool>>,
}

impl Registry {
    pub fn new() -> Self {
        Registry {
            tools: HashMap::new(),
        }
    }

    pub fn register(&mut self, tool: Arc<dyn Tool>) -> Result<()> {
        let manifest = tool.manifest();
        if self.tools.contains_key(&manifest.id) {
            return Err(ToolError::Message(format!(
                "tool {} is already registered",
                manifest.id
            )));
        }
        self.tools.insert(manifest.id.clone(), tool);
        Ok(())
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(id).cloned()
    }

    pub fn manifests(&self) -> Vec<ToolManifest> {
        let mut manifests: Vec<ToolManifest> =
            self.tools.values().map(|tool| tool.manifest()).collect();
        manifests.sort_by(|a, b| a.id.cmp(&b.id));
        manifests
    }

    /// Manifests Molly may mention: internal tools stay hidden.
    pub fn user_visible_manifests(&self) -> Vec<ToolManifest> {
        self.manifests()
            .into_iter()
            .filter(|manifest| !manifest.internal)
            .collect()
    }
}

/// The built-in tool set for Milestone 1: `generate` behind the stub
/// provider, and `export`.
pub fn builtin_registry(store: Store) -> Result<Registry> {
    let mut registry = Registry::new();
    registry.register(Arc::new(stub::GenerateTool::new(Arc::new(
        StubGenerationProvider,
    ))))?;
    registry.register(Arc::new(export::ExportTool::new(store, None)))?;
    Ok(registry)
}

/// One tool-job execution request.
#[derive(Debug, Clone)]
pub struct RunJobRequest {
    pub workspace_id: String,
    pub tool_id: String,
    pub params: Value,
    pub input_version_id: Option<String>,
    /// Reuse this asset (new version of it); `None` creates a new asset
    /// when the tool produces a blob and no input version was given.
    pub asset_id: Option<String>,
    pub asset_name: Option<String>,
    pub lease_ms: i64,
}

#[derive(Debug, Clone)]
pub struct ToolRunOutcome {
    pub job: Job,
    /// The new version, when the tool produced one.
    pub version: Option<AssetVersion>,
    pub asset: Option<Asset>,
    pub exported_path: Option<PathBuf>,
}

/// Runs one tool through the job engine: submit → claim (lease) → run →
/// inspect and persist any blob as a new immutable version → complete
/// with the lease token. A stale or expired token means the result is
/// not accepted.
pub fn run_tool_job(
    store: &Store,
    engine: &JobEngine,
    registry: &Registry,
    request: &RunJobRequest,
) -> Result<ToolRunOutcome> {
    let tool = registry
        .get(&request.tool_id)
        .ok_or_else(|| ToolError::NoSuchTool(request.tool_id.clone()))?;
    let manifest = tool.manifest();

    let input_version = match &request.input_version_id {
        Some(id) => Some(
            store
                .get_version(id)?
                .ok_or_else(|| ToolError::Message(format!("asset version {id} not found")))?,
        ),
        None => None,
    };

    if let Some(version) = &input_version {
        if version.workspace_id != request.workspace_id {
            return Err(ToolError::Message(
                "the input version belongs to a different workspace".to_string(),
            ));
        }
        if let Some(kind) = &manifest.input_kind {
            if &version.kind != kind {
                return Err(ToolError::Message(format!(
                    "tool {} needs a {kind} input, got {}",
                    manifest.id, version.kind
                )));
            }
        }
        for required in &manifest.required_traits {
            if !version.traits.has_trait(required) {
                return Err(ToolError::Message(format!(
                    "tool {} needs an input with trait {required}",
                    manifest.id
                )));
            }
        }
    }

    let params_json = request.params.to_string();
    let job = engine.submit(
        &request.workspace_id,
        &request.tool_id,
        &params_json,
        request.input_version_id.as_deref(),
    )?;
    let claim = engine
        .claim(&job.id, request.lease_ms)?
        .ok_or_else(|| ToolError::Message("the job could not be claimed".to_string()))?;

    let scratch_dir = store.root().join("tmp").join("jobs").join(&claim.job.id);
    let _ = std::fs::create_dir_all(&scratch_dir);
    let ctx = ToolContext {
        job_id: claim.job.id.clone(),
        lease_token: claim.lease_token.clone(),
        cancelled: Arc::new(AtomicBool::new(false)),
        scratch_dir: scratch_dir.clone(),
    };
    let input = ToolInput {
        version: input_version.clone(),
        params: request.params.clone(),
    };

    let output = match tool.run(&ctx, &input) {
        Ok(output) => output,
        Err(error) => {
            let _ = engine.fail(&claim.job.id, &claim.lease_token, &error.to_string(), false);
            let _ = std::fs::remove_dir_all(&scratch_dir);
            return Err(error);
        }
    };
    let _ = std::fs::remove_dir_all(&scratch_dir);

    let mut outcome = ToolRunOutcome {
        job: claim.job.clone(),
        version: None,
        asset: None,
        exported_path: output.exported_path.clone(),
    };

    if let Some(bytes) = &output.blob_bytes {
        let traits = inspect_glb_bytes(bytes).map_err(|e| {
            ToolError::Message(format!("the tool produced an unreadable model: {e}"))
        })?;

        let asset = resolve_asset(store, request, input_version.as_ref())?;
        let hash = store.store_blob(bytes)?;
        let new_version = NewVersion {
            id: uuid::Uuid::new_v4().to_string(),
            asset_id: asset.id.clone(),
            workspace_id: request.workspace_id.clone(),
            parent_version_id: input_version.as_ref().map(|v| v.id.clone()),
            blob_hash: hash,
            kind: output.blob_kind.clone(),
            mime: output.blob_mime.clone(),
            tool_id: request.tool_id.clone(),
            job_id: Some(claim.job.id.clone()),
            params_json,
            traits,
            byte_len: bytes.len() as i64,
            created_at_ms: system_now_ms(),
        };
        let version = store.create_version(new_version)?;
        store.record_usage(
            Some(&request.workspace_id),
            Some(&claim.job.id),
            Some(&request.tool_id),
            "produced_bytes",
            bytes.len() as i64,
            "bytes",
        )?;
        outcome.job = engine.complete(&claim.job.id, &claim.lease_token, Some(&version.id))?;
        outcome.asset = Some(asset);
        outcome.version = Some(version);
        return Ok(outcome);
    }

    if let Some(path) = &output.exported_path {
        let result_version = input_version.as_ref().map(|v| v.id.as_str());
        outcome.job = engine.complete(&claim.job.id, &claim.lease_token, result_version)?;
        outcome.exported_path = Some(path.clone());
        return Ok(outcome);
    }

    let _ = engine.fail(
        &claim.job.id,
        &claim.lease_token,
        "tool produced neither a new version nor an exported file",
        false,
    );
    Err(ToolError::Message(
        "tool produced neither a new version nor an exported file".to_string(),
    ))
}

fn resolve_asset(
    store: &Store,
    request: &RunJobRequest,
    input_version: Option<&AssetVersion>,
) -> Result<Asset> {
    if let Some(asset_id) = &request.asset_id {
        let asset = store
            .get_asset(asset_id)?
            .ok_or_else(|| ToolError::Message(format!("asset {asset_id} not found")))?;
        if asset.workspace_id != request.workspace_id {
            return Err(ToolError::Message(
                "the asset belongs to a different workspace".to_string(),
            ));
        }
        return Ok(asset);
    }
    if let Some(version) = input_version {
        let asset = store
            .get_asset(&version.asset_id)?
            .ok_or_else(|| ToolError::Store("input version lost its asset".to_string()))?;
        return Ok(asset);
    }
    let name = request
        .asset_name
        .clone()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| "Model".to_string());
    Ok(store.create_asset(&request.workspace_id, &name)?)
}

/// Convenience wrapper for the `generate` tool with the stub backend:
/// creates the job, runs it, and returns the new asset and version with
/// traits inspected and stored.
pub fn run_generate(
    store: &Store,
    engine: &JobEngine,
    registry: &Registry,
    workspace_id: &str,
    prompt: &str,
    asset_name: Option<&str>,
) -> Result<ToolRunOutcome> {
    run_tool_job(
        store,
        engine,
        registry,
        &RunJobRequest {
            workspace_id: workspace_id.to_string(),
            tool_id: "generate".to_string(),
            params: serde_json::json!({ "prompt": prompt }),
            input_version_id: None,
            asset_id: None,
            asset_name: Some(
                asset_name
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or("Model")
                    .to_string(),
            ),
            lease_ms: 300_000,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::{Clock, FakeClock};
    use std::sync::Arc as StdArc;

    fn setup() -> (Store, JobEngine, Registry, String, PathBuf) {
        let root = std::env::temp_dir().join(format!("molly-tools-{}", uuid::Uuid::new_v4()));
        let store = Store::open(root.clone()).expect("open store");
        let workspace = store.create_workspace("Tools").expect("workspace");
        let engine = JobEngine::new(
            store.clone(),
            StdArc::new(FakeClock::new(1_000)) as StdArc<dyn Clock>,
        );
        let registry = builtin_registry(store.clone()).expect("registry");
        (store, engine, registry, workspace.id, root)
    }

    #[test]
    fn builtin_manifests_carry_plain_language_summaries() {
        let (_store, _engine, registry, _ws, root) = setup();
        let manifests = registry.manifests();
        assert_eq!(manifests.len(), 2);
        for manifest in &manifests {
            assert!(!manifest.user_summary.is_empty());
            assert!(!manifest.label.is_empty());
        }
        assert!(registry.get("generate").is_some());
        assert!(registry.get("export").is_some());
        assert!(registry
            .user_visible_manifests()
            .iter()
            .all(|m| !m.internal));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn generate_creates_version_with_traits_and_completed_job() {
        let (store, engine, registry, workspace_id, root) = setup();
        let outcome = run_generate(
            &store,
            &engine,
            &registry,
            &workspace_id,
            "a sturdy wooden chest",
            Some("Chest"),
        )
        .expect("run generate");
        let version = outcome.version.expect("new version");
        assert_eq!(version.version_number, 1);
        assert_eq!(version.tool_id, "generate");
        assert_eq!(version.traits.triangle_count, 12);
        assert!(version.traits.has_named_parts);
        assert!(!version.traits.has_uv);
        assert_eq!(outcome.job.status.as_str(), "succeeded");
        assert_eq!(
            outcome.job.result_version_id.as_deref(),
            Some(version.id.as_str())
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn generate_is_deterministic_for_the_same_prompt() {
        let (store, engine, registry, workspace_id, root) = setup();
        let first = run_generate(
            &store,
            &engine,
            &registry,
            &workspace_id,
            "a cup",
            Some("Cup"),
        )
        .expect("first");
        let second = run_generate(
            &store,
            &engine,
            &registry,
            &workspace_id,
            "a cup",
            Some("Cup"),
        )
        .expect("second");
        let v1 = first.version.expect("v1");
        let v2 = second.version.expect("v2");
        assert_eq!(
            v1.blob_hash, v2.blob_hash,
            "same prompt must give the same bytes"
        );
        assert_ne!(v1.id, v2.id, "each run is still a distinct version row");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn unknown_tool_is_rejected_before_any_job() {
        let (store, engine, registry, workspace_id, root) = setup();
        let result = run_tool_job(
            &store,
            &engine,
            &registry,
            &RunJobRequest {
                workspace_id: workspace_id.clone(),
                tool_id: "nope".to_string(),
                params: serde_json::json!({}),
                input_version_id: None,
                asset_id: None,
                asset_name: None,
                lease_ms: 1_000,
            },
        );
        assert!(matches!(result, Err(ToolError::NoSuchTool(_))));
        let _ = std::fs::remove_dir_all(&root);
    }
}
