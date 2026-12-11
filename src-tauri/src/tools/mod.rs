//! Tool system (Architecture section 6): every capability that creates
//! or changes an asset is a tool with a manifest, run through the job
//! engine under a lease, taking an immutable asset version in and
//! producing a new asset version out. Nothing is overwritten.
//!
//! Built-ins registered at start: `generate` (behind a pluggable
//! async [`GenerationProvider`]; the deterministic stub serves
//! tests, the protocol and adapter providers serve the app) and
//! `export`.

pub mod export;
pub mod stub;

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use crate::clock::system_now_ms;
use crate::inspector::inspect_glb_bytes;
use crate::jobs::{Job, JobEngine};
use crate::store::{Asset, AssetVersion, NewVersion, Store};

pub use stub::{
    build_cube_glb, stub_bytes_for_prompt, GenerationError, GenerationProgress, GenerationProvider,
    GenerationRequest, ProgressCallback, StubGenerationProvider,
};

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
#[derive(Clone)]
pub struct ToolContext {
    pub job_id: String,
    pub lease_token: String,
    pub cancelled: Arc<AtomicBool>,
    pub scratch_dir: PathBuf,
    /// Receives provider progress (plain stage, real percent only).
    pub progress: ProgressCallback,
}

impl std::fmt::Debug for ToolContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolContext")
            .field("job_id", &self.job_id)
            .field("scratch_dir", &self.scratch_dir)
            .finish_non_exhaustive()
    }
}

impl ToolContext {
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn new(job_id: &str, lease_token: &str, scratch_dir: PathBuf) -> Self {
        ToolContext {
            job_id: job_id.to_string(),
            lease_token: lease_token.to_string(),
            cancelled: Arc::new(AtomicBool::new(false)),
            scratch_dir,
            progress: Arc::new(|_| {}),
        }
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
#[async_trait]
pub trait Tool: Send + Sync {
    fn manifest(&self) -> ToolManifest;
    async fn run(&self, ctx: &ToolContext, input: &ToolInput) -> Result<ToolOutput>;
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

/// The built-in tool set with the stub generate provider (tests and
/// offline fixtures), and `export`.
pub fn builtin_registry(store: Store) -> Result<Registry> {
    registry_with_generate_provider(store, None, Arc::new(StubGenerationProvider))
}

/// Built-ins with a caller-chosen generate provider: the app passes
/// the protocol or adapter provider resolved from the selected
/// generation profile, plus the job engine so an unknown remote
/// submission is recorded on the local job.
pub fn registry_with_generate_provider(
    store: Store,
    engine: Option<JobEngine>,
    provider: Arc<dyn GenerationProvider>,
) -> Result<Registry> {
    let mut registry = Registry::new();
    let generate_tool = match engine {
        Some(engine) => stub::GenerateTool::with_engine(provider, engine),
        None => stub::GenerateTool::new(provider),
    };
    registry.register(Arc::new(generate_tool))?;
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
    /// Shared cancellation flag. When set, the caller (the app's
    /// cancel command) flips it and the running provider stops and
    /// cancels its remote job. `None` creates a private flag.
    pub cancel_flag: Option<Arc<AtomicBool>>,
    /// When set, the run's flag is published here under the job id
    /// for the duration of the run, so a cancel command can find it.
    pub cancel_registry: Option<CancelRegistry>,
}

/// Shared map from running job id to its cancellation flag.
pub type CancelRegistry = Arc<std::sync::Mutex<HashMap<String, Arc<AtomicBool>>>>;

/// Removes a cancellation-flag registration when the run ends.
struct CancelRegistration {
    registry: CancelRegistry,
    job_id: String,
}

impl Drop for CancelRegistration {
    fn drop(&mut self) {
        if let Ok(mut map) = self.registry.lock() {
            map.remove(&self.job_id);
        }
    }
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
pub async fn run_tool_job(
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
        cancelled: request
            .cancel_flag
            .clone()
            .unwrap_or_else(|| Arc::new(AtomicBool::new(false))),
        scratch_dir: scratch_dir.clone(),
        progress: Arc::new(|progress: GenerationProgress| match progress.percent {
            Some(percent) => {
                eprintln!("generate progress {} ({}%)", progress.stage, percent)
            }
            None => eprintln!("generate progress {}", progress.stage),
        }),
    };
    let input = ToolInput {
        version: input_version.clone(),
        params: request.params.clone(),
    };

    // Publish the cancel flag under the job id while running.
    let _cancel_registration = request.cancel_registry.as_ref().map(|registry| {
        if let Ok(mut map) = registry.lock() {
            map.insert(claim.job.id.clone(), ctx.cancelled.clone());
        }
        CancelRegistration {
            registry: registry.clone(),
            job_id: claim.job.id.clone(),
        }
    });

    let output = match tool.run(&ctx, &input).await {
        Ok(output) => output,
        Err(error) => {
            let _ = engine.fail(&claim.job.id, &claim.lease_token, &error.to_string(), false);
            let _ = std::fs::remove_dir_all(&scratch_dir);
            return Err(error);
        }
    };
    let _ = std::fs::remove_dir_all(&scratch_dir);

    // Stale-lease guard before anything is persisted: if the job
    // was cancelled or its lease superseded while the tool ran, the
    // result must not become a version. (The completion below still
    // validates the token; this check keeps a rejected late result
    // from leaving an orphan version behind.)
    if output.blob_bytes.is_some()
        && !engine.heartbeat(&claim.job.id, &claim.lease_token, request.lease_ms)
    {
        return Err(crate::jobs::JobError::StaleToken(claim.job.id.clone()).into());
    }

    let mut outcome = ToolRunOutcome {
        job: claim.job.clone(),
        version: None,
        asset: None,
        exported_path: output.exported_path.clone(),
    };

    if let Some(bytes) = &output.blob_bytes {
        // Validation/persistence failures before publication fail
        // the job through the lease-aware path (never leaving it
        // Running); the publication itself is one transaction —
        // lease check + version insert + succeeded row — so a
        // failure there writes nothing and is likewise failed
        // lease-aware. Usage accounting is nonessential and runs
        // after publication, outside the transaction.
        let publish = (|| -> Result<(Asset, crate::store::AssetVersion, crate::jobs::Job)> {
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
                params_json: params_json.clone(),
                traits,
                byte_len: bytes.len() as i64,
                created_at_ms: system_now_ms(),
            };
            let (version, job) = engine.publish_version(&new_version, &claim.lease_token)?;
            Ok((asset, version, job))
        })();
        match publish {
            Ok((asset, version, job)) => {
                let _ = store.record_usage(
                    Some(&request.workspace_id),
                    Some(&claim.job.id),
                    Some(&request.tool_id),
                    "produced_bytes",
                    bytes.len() as i64,
                    "bytes",
                );
                outcome.job = job;
                outcome.asset = Some(asset);
                outcome.version = Some(version);
                return Ok(outcome);
            }
            Err(error) => {
                // Nothing was published (the transaction rolled
                // back / never started): fail lease-aware, exactly
                // like a tool-run failure.
                let _ = engine.fail(&claim.job.id, &claim.lease_token, &error.to_string(), false);
                return Err(error);
            }
        }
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

/// Convenience wrapper for the `generate` tool: creates the job,
/// runs it, and returns the new asset and version with traits
/// inspected and stored.
pub async fn run_generate(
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
            cancel_flag: None,
            cancel_registry: None,
        },
    )
    .await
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

    #[tokio::test]
    async fn generate_creates_version_with_traits_and_completed_job() {
        let (store, engine, registry, workspace_id, root) = setup();
        let outcome = run_generate(
            &store,
            &engine,
            &registry,
            &workspace_id,
            "a sturdy wooden chest",
            Some("Chest"),
        )
        .await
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

    #[tokio::test]
    async fn generate_is_deterministic_for_the_same_prompt() {
        let (store, engine, registry, workspace_id, root) = setup();
        let first = run_generate(
            &store,
            &engine,
            &registry,
            &workspace_id,
            "a cup",
            Some("Cup"),
        )
        .await
        .expect("first");
        let second = run_generate(
            &store,
            &engine,
            &registry,
            &workspace_id,
            "a cup",
            Some("Cup"),
        )
        .await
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

    #[tokio::test]
    async fn unknown_tool_is_rejected_before_any_job() {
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
                cancel_flag: None,
                cancel_registry: None,
            },
        )
        .await;
        assert!(matches!(result, Err(ToolError::NoSuchTool(_))));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn protocol_generate_cancel_through_engine_leaves_no_version() {
        use crate::service_protocol::provider::ProtocolGenerationProvider;
        use crate::service_protocol::MollyServiceClient;
        use crate::testsupport::{MockMollyServer, MollyMode};
        use std::time::Duration;

        let (store, engine, _registry, workspace_id, root) = setup();
        let server = MockMollyServer::start(MollyMode::SlowRunning).await;
        let client = MollyServiceClient::new(&server.base_url(), None)
            .expect("client")
            .with_poll_interval(Duration::from_millis(10));
        let registry = registry_with_generate_provider(
            store.clone(),
            Some(engine.clone()),
            Arc::new(ProtocolGenerationProvider::new(client)),
        )
        .expect("registry");

        // Start the run, then cancel it through the engine (and the
        // shared cancel flag, as the app's cancel command does)
        // while the remote job is still running: the provider must
        // stop, DELETE the remote job, and save no version.
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let store2 = store.clone();
        let engine2 = engine.clone();
        let registry2 = registry.clone();
        let workspace2 = workspace_id.clone();
        let flag2 = cancel_flag.clone();
        let run = tokio::spawn(async move {
            run_tool_job(
                &store2,
                &engine2,
                &registry2,
                &RunJobRequest {
                    workspace_id: workspace2,
                    tool_id: "generate".to_string(),
                    params: serde_json::json!({ "prompt": "a slow model" }),
                    input_version_id: None,
                    asset_id: None,
                    asset_name: Some("Slow".to_string()),
                    lease_ms: 300_000,
                    cancel_flag: Some(flag2),
                    cancel_registry: None,
                },
            )
            .await
        });
        for _ in 0..200 {
            if server.submission_count().await >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // The remote job id is the local job id; find it in the store.
        let remote = server.last_submission().await.expect("remote submission");
        let job_id = remote["id"].as_str().expect("id").to_string();
        engine.cancel(&job_id).expect("cancel job");
        cancel_flag.store(true, Ordering::SeqCst);

        let outcome = tokio::time::timeout(Duration::from_secs(5), run)
            .await
            .expect("run finishes")
            .expect("task ok");
        // Either the provider saw the cancellation, or it finished
        // and the engine rejected its stale-token completion. Both
        // are correct; neither may leave a version or a success.
        if let Ok(finished) = &outcome {
            assert_ne!(finished.job.status.as_str(), "succeeded");
        }
        let bundles = store
            .list_assets_with_versions(&workspace_id)
            .expect("list assets");
        assert!(
            bundles.iter().all(|b| b.versions.is_empty()),
            "a cancelled job must not produce a version: {bundles:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
