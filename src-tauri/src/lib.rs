//! Molly core entry point.
//!
//! Tauri command layer over the foundation modules: `clock` (time
//! seam), `store` (SQLite + blobs), `secrets` (credential store),
//! `jobs` (durable job engine with leases), `tools` (tool registry,
//! `generate` and `export`), `inspector` (GLB traits, Architecture
//! section 6.1), `render` (GLB loader + offscreen renderer),
//! `platform` (Windows-specific calls), `net` (the one HTTP place:
//! rustls client, reconnects, masking, plain errors), `models`
//! (connection profiles, model catalog, residency seam), `agents`
//! (chat providers and Molly's persona instructions),
//! `service_protocol` (Molly service protocol v1 client and its
//! generate provider) and `adapters` (the workflow adapter).
//! `testsupport` holds the test-only mock servers.
//!
//! The web view never talks to providers directly: every network
//! call goes through commands in this Rust core.

pub mod adapters;
pub mod agents;
pub mod clock;
pub mod diag;
pub mod inspector;
pub mod jobs;
pub mod models;
pub mod net;
pub mod platform;
pub mod render;
pub mod secrets;
pub mod service_protocol;
pub mod store;
#[cfg(test)]
pub mod testsupport;
pub mod tools;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The data-folder lock this process holds for its whole run (see
/// `Store::claim_instance_lock`).
static INSTANCE_LOCK: std::sync::OnceLock<std::fs::File> = std::sync::OnceLock::new();

/// Marks picture cards left "creating" before `before_ms` as
/// interrupted (see `Store::fail_interrupted_image_cards`).
fn recover_interrupted_pictures(store: &Store, before_ms: i64) {
    match store.fail_interrupted_image_cards(before_ms, clock::system_now_ms()) {
        Ok(0) => {}
        Ok(count) => eprintln!("picture recovery: {count} interrupted picture card(s)"),
        Err(error) => eprintln!("picture recovery failed: {error}"),
    }
}

use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;
use tauri::Manager;
use tokio::sync::mpsc;

use agents::brief::Brief;
use agents::chat_stream::{ChatMessage, ChatStreamProvider};
use agents::conversation::{
    BriefUpdate, ConfirmOutcome, ConversationCore, DeliverySink, ModelBackend,
    ProtocolModelBackend, Region, StageCallback, StartedGeneration, TokenSink,
    CANCELLED_GENERATION_MESSAGE, SETTINGS_ACTION,
};
use agents::delivery::{DeliveryEvent, DeliveryKind};
use agents::openai::OpenAiCompatibleProvider;
use agents::scheduler::{LlmScheduler, TokenBudget};
use jobs::JobEngine;
use secrets::SecretStore;
use store::{
    AssetWithVersions, CatalogModel, ConnectionProfile, ExportRecord, ImageCard, Message, Store,
    Workspace,
};
use tauri::Emitter;
use tools::Registry;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatStreamEvent {
    pub token: String,
    pub first_token_ms: Option<u64>,
    pub elapsed_ms: u64,
    /// True on the one event that says the reply's words are
    /// finished (the turn may still be doing follow-up work).
    #[serde(default)]
    pub done: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatStreamResult {
    pub first_token_ms: u64,
    pub total_ms: u64,
    pub token_count: usize,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GlbInfo {
    pub triangles: usize,
    pub vertices: usize,
    pub min: [f32; 3],
    pub max: [f32; 3],
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderResult {
    pub png_base64: String,
    pub elapsed_ms: u64,
    pub peak_working_set_mb: f64,
    pub triangles: usize,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobDto {
    pub id: String,
    pub workspace_id: String,
    pub tool_id: String,
    pub status: String,
    pub attempt: i64,
    pub result_version_id: Option<String>,
    pub last_error: Option<String>,
    /// When the job was created, so a reopened chat can show its card
    /// where it happened.
    pub created_at_ms: i64,
}

impl From<&jobs::Job> for JobDto {
    fn from(job: &jobs::Job) -> Self {
        JobDto {
            id: job.id.clone(),
            workspace_id: job.workspace_id.clone(),
            tool_id: job.tool_id.clone(),
            status: job.status.as_str().to_string(),
            attempt: job.attempt,
            result_version_id: job.result_version_id.clone(),
            last_error: job.last_error.clone(),
            created_at_ms: job.created_at_ms,
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportOutcome {
    pub record: ExportRecord,
    pub file_name: String,
}

/// Where exports go right now: the folder exports will use, and
/// whether that folder came from the user's setting (false means the
/// system Downloads folder or the environment override).
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportDirOutcome {
    pub path: String,
    pub is_custom: bool,
}

/// A connection profile as the UI sees it. The API key is never in
/// this shape: only whether one is saved.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileDto {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub base_url: String,
    pub model_id: Option<String>,
    pub adapter: String,
    pub options_json: String,
    pub has_key: bool,
    /// True only for the chat profile the app chats with (the
    /// persisted `chat_profile_id` choice), so the UI can name the
    /// connection actually in use.
    pub active_chat: bool,
    /// True for the connection the app would use to make reference
    /// pictures right now (the saved picture choice, else fallback).
    pub active_image: bool,
    /// True for the connection the app would use to make 3D models.
    pub active_model: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl ProfileDto {
    fn from_profile(
        profile: &ConnectionProfile,
        has_key: bool,
        active_chat: bool,
        active_image: bool,
        active_model: bool,
    ) -> Self {
        ProfileDto {
            id: profile.id.clone(),
            label: profile.label.clone(),
            kind: profile.kind.clone(),
            base_url: profile.base_url.clone(),
            model_id: profile.model_id.clone(),
            adapter: profile.adapter.clone(),
            options_json: profile.options_json.clone(),
            has_key,
            active_chat,
            active_image,
            active_model,
            created_at_ms: profile.created_at_ms,
            updated_at_ms: profile.updated_at_ms,
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveProfileRequest {
    pub id: Option<String>,
    pub label: String,
    pub kind: String,
    pub base_url: String,
    pub model_id: Option<String>,
    /// Explicitly clear the stored model on update (distinct from
    /// omitting `model_id`, which preserves it).
    #[serde(default)]
    pub clear_model: bool,
    pub adapter: Option<String>,
    pub options_json: Option<String>,
    /// Empty or absent on update keeps the saved key.
    pub api_key: Option<String>,
}

/// Outcome of testing a connection. `models`, `listed_count` and
/// `unfiltered` are the single source of truth for what the
/// picker shows and what the status line says: for chat, `models`
/// is the picker list (filtered to picture-capable, or the
/// unfiltered fallback), `listed_count` how many models the
/// service listed in total, and `unfiltered` marks the fallback
/// where the service reported nothing about any model.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionTestResult {
    pub ok: bool,
    pub message: String,
    pub models: Vec<CatalogModel>,
    /// Every model the service listed (for the picker's
    /// “show all models” view; generation cards only).
    pub all_models: Vec<CatalogModel>,
    pub listed_count: usize,
    pub unfiltered: bool,
}

impl ConnectionTestResult {
    fn failure(message: String) -> Self {
        ConnectionTestResult {
            ok: false,
            message,
            models: Vec::new(),
            all_models: Vec::new(),
            listed_count: 0,
            unfiltered: false,
        }
    }
}

/// Result of a model-list fetch: the picker models, every listed
/// model (for “show all”), the listed total, and whether the
/// picker list is the unfiltered fallback.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogFetchResult {
    pub models: Vec<CatalogModel>,
    pub all_models: Vec<CatalogModel>,
    pub listed_count: usize,
    pub unfiltered: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelOutcome {
    pub message: String,
}

/// One consented app-control action for the UI to finish after a
/// chat turn. No secret or address can ever appear here: the
/// action kinds are a fixed allowlist and the only payloads are a
/// theme name, a generation model name, and a profile id (plus
/// the card slot for a newly added connection).
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppActionDto {
    pub action: String,
    pub value: Option<String>,
    pub profile_id: Option<String>,
}

impl From<&agents::conversation::ResolvedAppAction> for AppActionDto {
    fn from(action: &agents::conversation::ResolvedAppAction) -> Self {
        use agents::conversation::ResolvedAppAction as R;
        match action {
            R::SwitchImageModel {
                profile_id,
                model_id,
            }
            | R::Switch3dModel {
                profile_id,
                model_id,
            } => AppActionDto {
                action: action.name().to_string(),
                value: Some(model_id.clone()),
                profile_id: Some(profile_id.clone()),
            },
            R::AddConnection {
                profile_id, card, ..
            } => AppActionDto {
                action: action.name().to_string(),
                value: Some(card.clone()),
                profile_id: Some(profile_id.clone()),
            },
            R::SetTheme(theme) => AppActionDto {
                action: action.name().to_string(),
                value: Some(theme.clone()),
                profile_id: None,
            },
            other => AppActionDto {
                action: other.name().to_string(),
                value: None,
                profile_id: None,
            },
        }
    }
}

/// Result of one `send_message` turn, as the UI sees it.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnDto {
    pub reply: String,
    /// 1-based turn number within this chat; matches the `turn` on
    /// the `molly-brief` event for this turn.
    pub turn: u64,
    pub secret_removed: bool,
    pub stopped: bool,
    pub tokens: i64,
    /// True when a background brief/app-action proposal will follow;
    /// false for small talk, which is answered straight.
    pub proposal_pending: bool,
}

/// The background proposal for one turn, emitted on the
/// `molly-brief` window event once the second Main Chat call
/// finishes (after the reply's words are already on screen).
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BriefUpdateDto {
    pub workspace_id: String,
    pub turn: u64,
    pub brief: Option<Brief>,
    pub brief_rejected: bool,
    pub refused_tool_request: Option<String>,
    pub app_action: Option<AppActionDto>,
    pub app_action_notice: Option<String>,
    /// The questions the reply asked, each with suggested answers,
    /// when any (answered on one question card, one step each).
    pub choices: Option<Vec<agents::roles::QuestionChoices>>,
}

impl From<BriefUpdate> for BriefUpdateDto {
    fn from(update: BriefUpdate) -> Self {
        BriefUpdateDto {
            workspace_id: update.workspace_id,
            turn: update.turn,
            brief: update.brief,
            brief_rejected: update.brief_rejected,
            refused_tool_request: update.refused_tool_request,
            app_action: update.app_action.as_ref().map(AppActionDto::from),
            app_action_notice: update.app_action_notice,
            choices: update.choices,
        }
    }
}

/// Outcome of the explicit Make-it confirmation. `started` means a
/// background generation is running (its events arrive through the
/// delivery queue); every other outcome preserves the brief and
/// starts nothing.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmDto {
    pub outcome: String,
    pub message: Option<String>,
    pub settings_action: Option<String>,
    pub path: Option<String>,
}

/// A marked rectangle on a reference image, as fractions 0..1.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegionInput {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Workflow-adapter backend behind the conversation core's
/// `ModelBackend` seam: the adapter's GLB provider, unchanged.
struct WorkflowModelBackend {
    provider: adapters::comfyui::ComfyUiGenerationProvider,
}

#[async_trait::async_trait]
impl ModelBackend for WorkflowModelBackend {
    async fn generate_model(
        &self,
        prompt: Option<String>,
        image_base64: Option<String>,
        external_id: &str,
        params: serde_json::Value,
        cancelled: &AtomicBool,
        progress: &tools::ProgressCallback,
        on_submission_unknown: &Arc<dyn Fn() + Send + Sync>,
        lease_check: &Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Result<Vec<u8>, String> {
        let request = tools::GenerationRequest {
            prompt,
            image_base64: image_base64.map(|i| vec![i]).unwrap_or_default(),
            external_job_id: external_id.to_string(),
            params,
        };
        use tools::GenerationProvider as _;
        self.provider
            .generate_glb(
                &request,
                cancelled,
                progress,
                on_submission_unknown,
                lease_check,
            )
            .await
            .map_err(|e| e.to_string())
    }
}

/// Delivery sink that forwards released events to the window. The
/// delivery queue in the core decides when an event may be shown;
/// this only carries what it releases.
fn delivery_sink(app: tauri::AppHandle) -> DeliverySink {
    Arc::new(move |event: DeliveryEvent| {
        let _ = app.emit("molly-delivery", event);
    })
}

/// Resolves the generation backend and its reported capabilities for
/// one profile. Capability failures are plain messages — never a
/// placeholder presented as a working service.
async fn generation_backend(
    state: &AppState,
    profile: &ConnectionProfile,
) -> Result<(Arc<dyn ModelBackend>, service_protocol::ServiceCapabilities), String> {
    let key = models::profiles::profile_key(state.secrets.as_ref(), &profile.id);
    if profile.adapter == models::profiles::ADAPTER_OPENAI {
        return Err(
            "That service makes pictures, not 3D models. Connect a 3D service \
             in Settings → Models."
                .to_string(),
        );
    }
    if profile.adapter == models::profiles::ADAPTER_WORKFLOW {
        let provider = adapters::comfyui::ComfyUiGenerationProvider::new(
            &profile.base_url,
            workflow_template_for(profile),
        )?;
        let caps = provider.capabilities();
        return Ok((Arc::new(WorkflowModelBackend { provider }), caps));
    }
    let client = service_protocol::MollyServiceClient::new(&profile.base_url, key)?
        .with_model(profile.model_id.clone());
    let cache_key = caps_cache_key(profile);
    if let Ok(cache) = state.caps_cache.lock() {
        if let Some((caps, at)) = cache.get(&cache_key) {
            if at.elapsed() < CAPS_CACHE_TTL {
                return Ok((Arc::new(ProtocolModelBackend { client }), caps.clone()));
            }
        }
    }
    let caps = client.capabilities().await.map_err(|e| e.to_string())?;
    // Shared with the provider's own pre-submit check: a service
    // that explicitly advertises no GLB output is rejected here,
    // at confirmation, instead of after a job starts. An omitted
    // output list is not an explicit inability and proceeds.
    if !caps.outputs.is_empty()
        && !caps.outputs.iter().any(|o| {
            o.trim().eq_ignore_ascii_case("glb")
                || o.trim().eq_ignore_ascii_case("model/gltf-binary")
        })
    {
        return Err("That service doesn't make 3D models Molly can use. \
             Connect a service that makes GLB models in Settings → Models."
            .to_string());
    }
    if let Ok(mut cache) = state.caps_cache.lock() {
        cache.insert(cache_key, (caps.clone(), Instant::now()));
    }
    Ok((Arc::new(ProtocolModelBackend { client }), caps))
}

/// Application state shared by commands: one store (single writer
/// thread inside), the built-in tool registry, the job engine, the
/// credential store, and the in-flight cancellation flags by job id.
#[derive(Clone)]
struct AppState {
    store: Store,
    registry: Registry,
    engine: JobEngine,
    secrets: Arc<dyn SecretStore>,
    cancel_flags: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
    /// Last known capabilities of each generation profile (keyed by
    /// id + base URL + model), so repeated Make-it runs skip the
    /// probe while the entry is fresh.
    caps_cache: Arc<Mutex<HashMap<String, (service_protocol::ServiceCapabilities, Instant)>>>,
    /// Milestone 3 conversation core: brief, roles, scheduler and
    /// the delivery queue shared by chat and background jobs.
    core: Arc<ConversationCore>,
}

/// How long a cached capability answer is trusted before the service
/// is asked again.
const CAPS_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(300);

fn caps_cache_key(profile: &ConnectionProfile) -> String {
    format!(
        "{}|{}|{}",
        profile.id,
        profile.base_url,
        profile.model_id.as_deref().unwrap_or("")
    )
}

const RENDER_WIDTH: u32 = 512;
const RENDER_HEIGHT: u32 = 512;

/// Plain message shown when no chat model is connected yet. The
/// app itself says this (Product Spec section 8): with the model
/// offline there is nobody to phrase it for us.
const NO_CHAT_MODEL_MESSAGE: &str =
    "Connect a model in Settings → Models, and then I can chat with you here.";

/// Picks the chat profile to use: the persisted active choice
/// (`chat_profile_id`, set by saving a chat profile with a model
/// in Settings — the only place the chat model is chosen) wins;
/// otherwise the first saved chat connection that names a model.
fn pick_chat_profile<'a>(
    profiles: &'a [ConnectionProfile],
    preferred_id: Option<&str>,
) -> Option<&'a ConnectionProfile> {
    let usable = |p: &ConnectionProfile| {
        p.kind == models::profiles::KIND_CHAT
            && p.model_id.as_deref().is_some_and(|m| !m.trim().is_empty())
    };
    profiles
        .iter()
        .find(|p| usable(p) && preferred_id == Some(p.id.as_str()))
        .or_else(|| profiles.iter().find(|p| usable(p)))
}

/// The chat profile to use (see [`pick_chat_profile`]). Its key is
/// read from the credential store here and nowhere else.
fn resolve_chat_provider(
    store: &Store,
    secrets: &dyn SecretStore,
) -> Result<Option<OpenAiCompatibleProvider>, String> {
    let profiles = store.list_profiles().map_err(|e| e.to_string())?;
    let preferred = store
        .get_setting("chat_profile_id")
        .map_err(|e| e.to_string())?;
    let Some(profile) = pick_chat_profile(&profiles, preferred.as_deref()) else {
        return Ok(None);
    };
    let model_id = profile.model_id.clone().expect("checked above");
    let key = models::profiles::profile_key(secrets, &profile.id);
    Ok(Some(OpenAiCompatibleProvider::new(
        &profile.base_url,
        &model_id,
        key,
    )))
}

/// Streams one chat reply from the Rust core to the UI, token by token,
/// through a Tauri channel. With a chat profile saved, the reply
/// comes from the real OpenAI-compatible provider speaking as Molly
/// (see [`agents::persona`]); without one, the app shows the plain
/// connect-a-model message. Dropping the channel stops the reply.
#[tauri::command]
async fn chat_stream(
    state: tauri::State<'_, AppState>,
    prompt: String,
    on_token: Channel<ChatStreamEvent>,
) -> Result<ChatStreamResult, String> {
    let started = Instant::now();
    let provider = resolve_chat_provider(&state.store, state.secrets.as_ref())?;

    let (tx, mut rx) = mpsc::channel::<String>(32);
    let provider_task = match provider {
        Some(provider) => {
            let mut messages = vec![agents::persona::system_message()];
            messages.push(ChatMessage::user(&prompt));
            tokio::spawn(async move { provider.stream_reply(&messages, tx).await })
        }
        None => {
            let words: Vec<String> = NO_CHAT_MODEL_MESSAGE
                .split_inclusive(' ')
                .map(str::to_string)
                .collect();
            tokio::spawn(async move {
                for word in words {
                    if tx.send(word).await.is_err() {
                        return Err("the reply was stopped".to_string());
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                Ok(())
            })
        }
    };

    let mut first_token_ms: Option<u64> = None;
    let mut token_count: usize = 0;
    while let Some(token) = rx.recv().await {
        let elapsed = started.elapsed().as_millis() as u64;
        if first_token_ms.is_none() {
            first_token_ms = Some(elapsed);
        }
        token_count += 1;
        let _ = on_token.send(ChatStreamEvent {
            token,
            first_token_ms,
            elapsed_ms: elapsed,
            done: false,
        });
    }

    provider_task
        .await
        .map_err(|_| "the chat reply stopped unexpectedly".to_string())??;

    let total_ms = started.elapsed().as_millis() as u64;
    let first = first_token_ms.unwrap_or(total_ms);
    Ok(ChatStreamResult {
        first_token_ms: first,
        total_ms,
        token_count,
    })
}

/// Counts triangles and bounds for a GLB on disk (Rust-side inspection).
#[tauri::command]
fn inspect_glb(path: String) -> Result<GlbInfo, String> {
    let mesh = render::glb::load_glb_mesh(Path::new(&path))?;
    Ok(GlbInfo {
        triangles: mesh.triangle_count(),
        vertices: mesh.vertex_count(),
        min: mesh.min,
        max: mesh.max,
    })
}

fn test_glb_candidate() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("generated")
        .join("big-test-glb")
        .join("test-1m.glb")
}

/// Absolute path of the generated 1M+ triangle test GLB.
#[tauri::command]
fn test_glb_path() -> Result<String, String> {
    let candidate = test_glb_candidate();
    if candidate.exists() {
        Ok(candidate
            .canonicalize()
            .map_err(|e| format!("could not resolve {}: {e}", candidate.display()))?
            .to_string_lossy()
            .into_owned())
    } else {
        Err(format!(
            "generated test GLB not found at {}. Run: py scripts/generate_test_glb.py",
            candidate.display()
        ))
    }
}

/// Renders one fixed-camera PNG of a GLB in the Rust core and returns it
/// base64-encoded together with timing and peak-memory measurements.
#[tauri::command]
async fn render_offscreen(path: String) -> Result<RenderResult, String> {
    let started = Instant::now();
    let mesh = render::glb::load_glb_mesh(Path::new(&path))?;
    let triangles = mesh.triangle_count();
    let png = render::offscreen::render_mesh_to_png(&mesh, RENDER_WIDTH, RENDER_HEIGHT)
        .await
        .map_err(|e| e.to_string())?;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let peak_mb = platform::memory::peak_working_set_mb();

    eprintln!(
        "M0_MEASURE offscreen_render_ms={} offscreen_triangles={} offscreen_peak_working_set_mb={:.1}",
        elapsed_ms, triangles, peak_mb
    );

    use base64::Engine;
    let png_base64 = base64::engine::general_purpose::STANDARD.encode(&png);
    Ok(RenderResult {
        png_base64,
        elapsed_ms,
        peak_working_set_mb: peak_mb,
        triangles,
        width: RENDER_WIDTH,
        height: RENDER_HEIGHT,
    })
}

/// Measurement mode is opt-in via the environment (the M0 script
/// sets `MOLLY_MEASURE=1` for the app process it launches) or the
/// `?measure` URL flag the frontend already honours for its HUD.
#[tauri::command]
fn measure_enabled() -> bool {
    std::env::var("MOLLY_MEASURE").is_ok_and(|v| v == "1")
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeasureSeed {
    pub version_id: String,
    pub asset_id: String,
}

/// Seeds the generated 1M-triangle test GLB as a normal stored asset
/// version in the workspace, so the measurement mode can run it
/// through the real viewer rendering flow and report its triangles.
#[tauri::command]
fn measure_seed_test_glb(
    state: tauri::State<'_, AppState>,
    workspace_id: String,
) -> Result<MeasureSeed, String> {
    let path = test_glb_path()?;
    let bytes = std::fs::read(&path).map_err(|e| format!("could not read {path}: {e}"))?;
    let traits = crate::inspector::inspect_glb_bytes(&bytes).map_err(|e| e.to_string())?;
    let byte_len = bytes.len() as i64;
    let hash = state.store.store_blob(&bytes).map_err(|e| e.to_string())?;
    let asset = state
        .store
        .create_asset(&workspace_id, "Measure model (1M triangles)")
        .map_err(|e| e.to_string())?;
    let version = state
        .store
        .create_version(store::NewVersion {
            id: uuid::Uuid::new_v4().to_string(),
            asset_id: asset.id.clone(),
            workspace_id: workspace_id.clone(),
            parent_version_id: None,
            blob_hash: hash,
            kind: "glb".to_string(),
            mime: "model/gltf-binary".to_string(),
            tool_id: "measure".to_string(),
            job_id: None,
            params_json: "{}".to_string(),
            traits,
            byte_len,
            created_at_ms: crate::clock::system_now_ms(),
        })
        .map_err(|e| e.to_string())?;
    Ok(MeasureSeed {
        version_id: version.id,
        asset_id: asset.id,
    })
}

/// Measurement breadcrumb from the UI to stdout (kept from Milestone 0
/// so the measurement script keeps working).
#[tauri::command]
fn spike_measure(label: String, value: f64, triangles: Option<u32>) {
    match triangles {
        Some(n) => eprintln!("M0_MEASURE {}={} triangles={}", label, value, n),
        None => eprintln!("M0_MEASURE {}={}", label, value),
    }
}

// -- Milestone 1 commands -------------------------------------------------

#[tauri::command]
async fn list_workspaces(state: tauri::State<'_, AppState>) -> Result<Vec<Workspace>, String> {
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || store.list_workspaces())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn create_workspace(
    state: tauri::State<'_, AppState>,
    title: String,
) -> Result<Workspace, String> {
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || store.create_workspace(&title))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn rename_workspace(
    state: tauri::State<'_, AppState>,
    workspace_id: String,
    title: String,
) -> Result<Workspace, String> {
    let title = title.trim().to_string();
    if title.is_empty() {
        return Err("Give this chat a name first.".to_string());
    }
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || store.rename_workspace(&workspace_id, &title))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

/// Deletes one chat and everything in it: its messages, brief,
/// picture cards and approvals, jobs, exports, assets and versions,
/// and the blobs no other chat still uses. Any job still running for
/// the chat is cancelled first, so nothing late can land in it.
#[tauri::command]
async fn delete_workspace(
    state: tauri::State<'_, AppState>,
    workspace_id: String,
) -> Result<bool, String> {
    if let Ok(jobs) = state.store.list_jobs_by_workspace(&workspace_id) {
        for job in jobs {
            if job.status == "running" || job.status == "pending" {
                if let Ok(flags) = state.cancel_flags.lock() {
                    if let Some(flag) = flags.get(&job.id) {
                        flag.store(true, Ordering::SeqCst);
                    }
                }
                let _ = state.engine.cancel(&job.id);
            }
        }
    }
    // Pictures too: a late one must not write into a deleted chat.
    let _ = state.core.cancel_workspace_pictures(&workspace_id);
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || store.delete_workspace(&workspace_id))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

/// Everything the Gallery shows, from the one store: every asset
/// with its versions and every reference-image card, across all
/// workspaces.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GalleryDto {
    pub assets: Vec<AssetWithVersions>,
    pub image_cards: Vec<ImageCard>,
}

#[tauri::command]
async fn list_gallery(state: tauri::State<'_, AppState>) -> Result<GalleryDto, String> {
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || {
        Ok::<GalleryDto, String>(GalleryDto {
            assets: store
                .list_all_assets_with_versions()
                .map_err(|e| e.to_string())?,
            image_cards: store.list_all_image_cards().map_err(|e| e.to_string())?,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Jobs recorded for one workspace. The UI shows the still-running
/// ones as job cards when the workspace is reopened.
#[tauri::command]
fn list_jobs(
    state: tauri::State<'_, AppState>,
    workspace_id: String,
) -> Result<Vec<JobDto>, String> {
    let jobs = state
        .store
        .list_jobs_by_workspace(&workspace_id)
        .map_err(|e| e.to_string())?;
    Ok(jobs
        .iter()
        .map(|job| JobDto {
            id: job.id.clone(),
            workspace_id: job.workspace_id.clone(),
            tool_id: job.tool_id.clone(),
            status: job.status.clone(),
            attempt: job.attempt,
            result_version_id: job.result_version_id.clone(),
            last_error: job.last_error.clone(),
            created_at_ms: job.created_at_ms,
        })
        .collect())
}

/// The saved colour theme id, if the user picked one in Settings →
/// Appearance. The UI also caches it locally so the right theme is
/// applied before the first render; this stored copy is the one
/// that survives a fresh WebView profile.
#[tauri::command]
fn get_theme(state: tauri::State<'_, AppState>) -> Result<Option<String>, String> {
    state.store.get_setting("theme").map_err(|e| e.to_string())
}

#[tauri::command]
fn set_theme(state: tauri::State<'_, AppState>, theme: String) -> Result<(), String> {
    const THEMES: [&str; 10] = [
        "charcoal-teal",
        "charcoal-orange",
        "charcoal-violet",
        "midnight-mint",
        "plum-apricot",
        "navy-sky",
        "espresso-gold",
        "ivory-orange",
        "ember-dark",
        "ember-light",
    ];
    if !THEMES.contains(&theme.as_str()) {
        return Err(
            "That theme isn't one Molly knows. Pick one in Settings → Appearance.".to_string(),
        );
    }
    state
        .store
        .set_setting("theme", &theme)
        .map_err(|e| e.to_string())
}

/// Validates imported picture bytes by actually decoding them:
/// PNG/JPEG/GIF/WebP only, dimensions within the same pixel cap
/// as texture decoding, and a bounded allocation for the decode.
/// Returns the sniffed MIME type on success.
fn validate_picture_bytes(bytes: &[u8]) -> Result<&'static str, String> {
    const NOT_A_PICTURE: &str =
        "That file doesn't look like a picture. Choose a PNG, JPEG, GIF or WebP file.";
    const MAX_PIXELS: u64 = 64 * 1024 * 1024;
    use std::io::Cursor;
    let reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| NOT_A_PICTURE.to_string())?;
    let format = reader.format().ok_or_else(|| NOT_A_PICTURE.to_string())?;
    let mime = match format {
        image::ImageFormat::Png => "image/png",
        image::ImageFormat::Jpeg => "image/jpeg",
        image::ImageFormat::Gif => "image/gif",
        image::ImageFormat::WebP => "image/webp",
        _ => return Err(NOT_A_PICTURE.to_string()),
    };
    let (width, height) = reader
        .into_dimensions()
        .map_err(|_| NOT_A_PICTURE.to_string())?;
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err("That picture is too large. Choose a smaller picture.".to_string());
    }
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| NOT_A_PICTURE.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(width);
    limits.max_image_height = Some(height);
    limits.max_alloc = Some(
        u64::from(width)
            .saturating_mul(u64::from(height))
            .saturating_mul(8)
            .saturating_add(16 * 1024 * 1024),
    );
    reader.limits(limits);
    reader.decode().map_err(|_| NOT_A_PICTURE.to_string())?;
    Ok(mime)
}

/// Imports a picture the user picked (the composer's + button) as
/// a ready reference-image card in this workspace: the bytes are
/// stored as a new image version and the card points at it, so the
/// usual comment/approve flow applies. Accepts either a file path
/// (the desktop picker) or base64 image data (the browser fallback).
#[tauri::command]
async fn import_reference_image(
    state: tauri::State<'_, AppState>,
    workspace_id: String,
    path: Option<String>,
    data_base64: Option<String>,
    file_name: Option<String>,
) -> Result<ImageCard, String> {
    const MAX_BYTES: usize = 25 * 1024 * 1024;
    let bytes = if let Some(path) = path.filter(|p| !p.trim().is_empty()) {
        // Read at most one byte past the limit, then reject: an
        // oversized file is never loaded whole into memory first.
        let read = tauri::async_runtime::spawn_blocking(move || -> std::io::Result<Vec<u8>> {
            use std::io::Read;
            let mut buf = Vec::new();
            std::fs::File::open(&path)?
                .take((MAX_BYTES + 1) as u64)
                .read_to_end(&mut buf)?;
            Ok(buf)
        })
        .await
        .map_err(|e| e.to_string())?;
        read.map_err(|e| format!("That picture couldn't be read: {e}"))?
    } else if let Some(data) = data_base64.filter(|d| !d.trim().is_empty()) {
        // Bound the encoded input before decoding (at most four
        // base64 chars per three bytes, plus one byte past the
        // limit), so an oversized payload is refused up front.
        let max_encoded = (MAX_BYTES + 1).div_ceil(3) * 4;
        if data.trim().len() > max_encoded {
            return Err("That picture is too large. Choose one under 25 MB.".to_string());
        }
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD
            .decode(data.trim())
            .map_err(|_| "That picture couldn't be read. Try a PNG or JPEG file.".to_string())?
    } else {
        return Err("Choose a picture first.".to_string());
    };
    if bytes.len() > MAX_BYTES {
        return Err("That picture is too large. Choose one under 25 MB.".to_string());
    }
    // Real decoding validation (not just magic bytes): the file
    // must decode as a PNG/JPEG/GIF/WebP within dimension and
    // allocation limits before anything is stored.
    let mime = validate_picture_bytes(&bytes)?;
    let store = state.store.clone();
    let workspace_id = workspace_id.clone();
    let name = file_name
        .as_deref()
        .map(|n| {
            Path::new(n)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "Reference picture".to_string())
        })
        .unwrap_or_else(|| "Reference picture".to_string());
    tauri::async_runtime::spawn_blocking(move || -> Result<ImageCard, String> {
        let hash = store.store_blob(&bytes).map_err(|e| e.to_string())?;
        let asset = store
            .create_asset(&workspace_id, &name)
            .map_err(|e| e.to_string())?;
        let now = crate::clock::system_now_ms();
        let version = store
            .create_version(store::NewVersion {
                id: uuid::Uuid::new_v4().to_string(),
                asset_id: asset.id.clone(),
                workspace_id: workspace_id.clone(),
                parent_version_id: None,
                blob_hash: hash,
                kind: "image".to_string(),
                mime: mime.to_string(),
                tool_id: "import".to_string(),
                job_id: None,
                params_json: serde_json::json!({ "imported": true }).to_string(),
                traits: Default::default(),
                byte_len: bytes.len() as i64,
                created_at_ms: now,
            })
            .map_err(|e| e.to_string())?;
        let card = ImageCard {
            id: uuid::Uuid::new_v4().to_string(),
            workspace_id: workspace_id.clone(),
            asset_id: Some(asset.id.clone()),
            version_id: Some(version.id.clone()),
            state: "ready".to_string(),
            stage: "Reference image ready".to_string(),
            progress_percent: None,
            prompt: String::new(),
            error: None,
            created_at_ms: now,
            updated_at_ms: now,
        };
        store.upsert_image_card(&card).map_err(|e| e.to_string())?;
        Ok(card)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn list_assets(
    state: tauri::State<'_, AppState>,
    workspace_id: String,
) -> Result<Vec<AssetWithVersions>, String> {
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || store.list_assets_with_versions(&workspace_id))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

/// Builds the `generate` provider for the selected generation
/// profile: the protocol client for a direct service, the workflow
/// Workflow template for a profile: the file named by
/// `options_json.workflowPath` when set and readable, otherwise the
/// bundled example template.
fn workflow_template_for(profile: &ConnectionProfile) -> String {
    let options: serde_json::Value =
        serde_json::from_str(&profile.options_json).unwrap_or(serde_json::Value::Null);
    if let Some(path) = options.get("workflowPath").and_then(|v| v.as_str()) {
        if let Ok(text) = std::fs::read_to_string(path) {
            return text;
        }
    }
    adapters::comfyui::EXAMPLE_WORKFLOW_TEMPLATE.to_string()
}

/// Exports the chosen asset version. This command is the only export
/// path, and it runs only when the user clicks Export in the UI.
/// With `exact_original`, the asset's first version — the untouched
/// generator file — is exported instead of the selected one.
#[tauri::command]
async fn export_asset_version(
    state: tauri::State<'_, AppState>,
    version_id: String,
    exact_original: Option<bool>,
) -> Result<ExportOutcome, String> {
    let store = state.store.clone();
    let engine = state.engine.clone();
    let registry = state.registry.clone();
    let target_id = if exact_original.unwrap_or(false) {
        tools::export::resolve_original_version_id(&store, &version_id)?
    } else {
        version_id.clone()
    };
    // Go through the job engine and the registered export tool so
    // the export is a durable, recorded job like every other tool.
    let version = store
        .get_version(&target_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("asset version {target_id} not found"))?;
    let outcome = tools::run_tool_job(
        &store,
        &engine,
        &registry,
        &tools::RunJobRequest {
            workspace_id: version.workspace_id.clone(),
            tool_id: "export".to_string(),
            params: serde_json::json!({}),
            input_version_id: Some(target_id.clone()),
            asset_id: None,
            asset_name: None,
            lease_ms: 300_000,
            cancel_flag: None,
            cancel_registry: None,
        },
    )
    .await
    .map_err(|e| e.to_string())?;
    let exported = outcome
        .exported_path
        .ok_or_else(|| "the export did not produce a file".to_string())?;
    let file_name = exported
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let records = store.list_exports(&target_id).map_err(|e| e.to_string())?;
    let record = records
        .into_iter()
        .rev()
        .find(|r| r.path == exported.to_string_lossy())
        .ok_or_else(|| "the export was not recorded".to_string())?;
    Ok(ExportOutcome { record, file_name })
}

/// The folder exports currently go to (Downloads unless the user
/// changed the setting).
#[tauri::command]
fn get_export_dir(state: tauri::State<'_, AppState>) -> Result<ExportDirOutcome, String> {
    let stored = tools::export::stored_export_dir(&state.store);
    let env_dir = std::env::var("MOLLY_EXPORT_DIR").ok();
    let resolved =
        tools::export::resolve_export_dir_with(None, stored.as_deref(), env_dir.as_deref())?;
    Ok(ExportDirOutcome {
        path: resolved.to_string_lossy().into_owned(),
        is_custom: stored.is_some(),
    })
}

/// Changes where exports go. An empty path clears the setting and
/// exports return to the system Downloads folder.
#[tauri::command]
fn set_export_dir(
    state: tauri::State<'_, AppState>,
    path: String,
) -> Result<ExportDirOutcome, String> {
    let trimmed = path.trim();
    // Validate before saving: the path itself or its nearest
    // existing ancestor must be a directory (a file, or a file as
    // an ancestor, can never be the export folder). An empty path
    // clears the setting; a path to a not-yet-created directory
    // is allowed. Rejecting leaves the existing setting unchanged.
    if !trimmed.is_empty() {
        let candidate = std::path::Path::new(trimmed);
        if candidate.is_file() {
            return Err(format!(
                "{trimmed} is a file, not a folder. Choose a folder for exports."
            ));
        }
        let mut ancestor = candidate;
        loop {
            if ancestor.exists() {
                if !ancestor.is_dir() {
                    return Err(format!(
                        "{trimmed} is inside a file, not a folder. Choose a folder for exports."
                    ));
                }
                break;
            }
            match ancestor.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => ancestor = parent,
                _ => break,
            }
        }
    }
    state
        .store
        .set_setting(tools::export::EXPORT_DIR_SETTING, trimmed)
        .map_err(|e| e.to_string())?;
    get_export_dir(state)
}

/// Opens Explorer with an exported file selected ("Show in folder").
/// The core validates the path; the UI cannot start anything else.
#[tauri::command]
fn show_in_folder(path: String) -> Result<(), String> {
    platform::folder::show_in_folder(std::path::Path::new(&path))
}

// -- Milestone 2 commands: profiles, catalog, connectivity, cancel ----

/// The chat profile id the resolver would actually pick for this
/// list (persisted preference among usable profiles, else the
/// first usable one) — the same selection `resolve_chat_provider`
/// makes, so DTOs and the resolver always agree.
fn resolved_active_chat_id(state: &AppState, profiles: &[ConnectionProfile]) -> Option<String> {
    let preferred = state.store.get_setting("chat_profile_id").ok().flatten();
    pick_chat_profile(profiles, preferred.as_deref()).map(|p| p.id.clone())
}

fn profile_dto(
    state: &AppState,
    profile: &ConnectionProfile,
    active_chat: bool,
    active_image: bool,
    active_model: bool,
) -> ProfileDto {
    ProfileDto::from_profile(
        profile,
        models::profiles::profile_has_key(state.secrets.as_ref(), &profile.id),
        active_chat,
        active_image,
        active_model,
    )
}

/// The generation profile ids the resolvers would actually pick right
/// now, so the Settings cards can show the connection in use.
fn resolved_active_generation_ids(state: &AppState) -> (Option<String>, Option<String>) {
    let image = models::profiles::resolve_image_profile(&state.store)
        .ok()
        .flatten()
        .map(|p| p.id);
    let model = models::profiles::resolve_model_profile(&state.store)
        .ok()
        .flatten()
        .map(|p| p.id);
    (image, model)
}

#[tauri::command]
fn list_profiles(state: tauri::State<'_, AppState>) -> Result<Vec<ProfileDto>, String> {
    let profiles = state.store.list_profiles().map_err(|e| e.to_string())?;
    let active_id = resolved_active_chat_id(&state, &profiles);
    let (active_image, active_model) = resolved_active_generation_ids(&state);
    Ok(profiles
        .iter()
        .map(|p| {
            profile_dto(
                &state,
                p,
                active_id.as_deref() == Some(p.id.as_str()),
                active_image.as_deref() == Some(p.id.as_str()),
                active_model.as_deref() == Some(p.id.as_str()),
            )
        })
        .collect())
}

#[tauri::command]
fn save_profile(
    state: tauri::State<'_, AppState>,
    input: SaveProfileRequest,
) -> Result<ProfileDto, String> {
    let saved = models::profiles::save_profile(
        &state.store,
        state.secrets.as_ref(),
        &models::profiles::SaveProfileInput {
            id: input.id,
            label: input.label,
            kind: input.kind,
            base_url: input.base_url,
            model_id: input.model_id,
            clear_model: input.clear_model,
            adapter: input.adapter,
            options_json: input.options_json,
            api_key: input.api_key,
        },
    )?;
    // Saving a chat connection with a model chosen makes it the
    // active one to chat with, so Settings and the resolver agree.
    if saved.kind == models::profiles::KIND_CHAT
        && saved
            .model_id
            .as_deref()
            .is_some_and(|m| !m.trim().is_empty())
    {
        state
            .store
            .set_setting("chat_profile_id", &saved.id)
            .map_err(|e| e.to_string())?;
    }
    // Saving a generation connection makes it the active one for the
    // card it belongs to, so choosing another connection in Settings
    // actually switches Molly to it (the resolvers read these keys).
    if saved.kind == models::profiles::KIND_GENERATION {
        match models::profiles::profile_role(&saved).as_deref() {
            Some("image") => {
                state
                    .store
                    .set_setting(models::profiles::IMAGE_PROFILE_SETTING, &saved.id)
                    .map_err(|e| e.to_string())?;
            }
            Some("model") => {
                state
                    .store
                    .set_setting(models::profiles::MODEL_PROFILE_SETTING, &saved.id)
                    .map_err(|e| e.to_string())?;
            }
            Some("both") => {
                state
                    .store
                    .set_setting(models::profiles::IMAGE_PROFILE_SETTING, &saved.id)
                    .map_err(|e| e.to_string())?;
                state
                    .store
                    .set_setting(models::profiles::MODEL_PROFILE_SETTING, &saved.id)
                    .map_err(|e| e.to_string())?;
            }
            _ => {
                // Legacy profile with no role answers for both, except
                // a workflow profile, which only makes 3D models.
                if saved.adapter == models::profiles::ADAPTER_WORKFLOW {
                    state
                        .store
                        .set_setting(models::profiles::MODEL_PROFILE_SETTING, &saved.id)
                        .map_err(|e| e.to_string())?;
                } else {
                    state
                        .store
                        .set_setting(models::profiles::IMAGE_PROFILE_SETTING, &saved.id)
                        .map_err(|e| e.to_string())?;
                    state
                        .store
                        .set_setting(models::profiles::MODEL_PROFILE_SETTING, &saved.id)
                        .map_err(|e| e.to_string())?;
                }
            }
        }
    }
    let profiles = state.store.list_profiles().map_err(|e| e.to_string())?;
    let active_id = resolved_active_chat_id(&state, &profiles);
    let (active_image, active_model) = resolved_active_generation_ids(&state);
    Ok(profile_dto(
        &state,
        &saved,
        active_id.as_deref() == Some(saved.id.as_str()),
        active_image.as_deref() == Some(saved.id.as_str()),
        active_model.as_deref() == Some(saved.id.as_str()),
    ))
}

#[tauri::command]
fn delete_profile(state: tauri::State<'_, AppState>, profile_id: String) -> Result<(), String> {
    models::profiles::delete_profile(&state.store, state.secrets.as_ref(), &profile_id)
}

fn load_profile(state: &AppState, profile_id: &str) -> Result<ConnectionProfile, String> {
    state
        .store
        .get_profile(profile_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "That connection no longer exists.".to_string())
}

/// Fetches one chat service's model list and applies the catalog
/// rules (filtered, or the unfiltered fallback when the service
/// reported nothing about any model). `key` is used in memory
/// only; nothing here persists it.
async fn chat_catalog_for(
    base_url: &str,
    key: Option<String>,
) -> Result<models::CatalogSelection, String> {
    let provider = OpenAiCompatibleProvider::new(base_url, "probe", key);
    let raw = provider.list_models().await?;
    Ok(models::catalog_from_raw(
        raw.iter().map(|m| (m.id.as_str(), m.vision)),
    ))
}

/// One generation-service model as listed, with whatever output
/// reporting the service gave (protocol capabilities advertise
/// bare ids; an OpenAI-compatible `/models` list may report
/// output modalities per model).
struct GenerationRawModel {
    id: String,
    image_output: Option<bool>,
    model3d_output: Option<bool>,
}

/// Fetches a generation service's models: first any models the
/// service advertises in its Molly protocol capabilities, then an
/// OpenAI-compatible `/models` list as a fallback. Services with
/// no list endpoint answer with a plain "type the name" error.
async fn generation_raw_models(
    base_url: &str,
    key: Option<String>,
) -> Result<Vec<GenerationRawModel>, String> {
    let mut raw: Vec<GenerationRawModel> = Vec::new();
    let mut caps_reachable = false;
    if let Ok(client) = service_protocol::MollyServiceClient::new(base_url, key.clone()) {
        if let Ok(caps) = client.capabilities().await {
            caps_reachable = true;
            raw = models::dedupe_model_ids(caps.models.iter().map(|m| m.as_str()))
                .into_iter()
                .map(|id| GenerationRawModel {
                    id,
                    image_output: None,
                    model3d_output: None,
                })
                .collect();
        }
    }
    if raw.is_empty() {
        let provider = OpenAiCompatibleProvider::new(base_url, "probe", key);
        match provider.list_models().await {
            Ok(listed) => {
                raw = listed
                    .into_iter()
                    .map(|m| GenerationRawModel {
                        id: m.id,
                        image_output: m.image_output,
                        model3d_output: m.model3d_output,
                    })
                    .collect();
            }
            Err(error) => {
                if caps_reachable {
                    return Err("That service didn't list any models. Type the model name \
                         exactly as the service knows it."
                        .to_string());
                }
                return Err(format!(
                    "Molly couldn't fetch that service's model list: {error}"
                ));
            }
        }
    }
    if raw.is_empty() {
        return Err("That service didn't list any models. Type the model name \
             exactly as the service knows it."
            .to_string());
    }
    Ok(raw)
}

/// The catalog entries (id, kind-relevant reported flag) for one
/// generation list under `kind`.
fn generation_entries(
    raw: &[GenerationRawModel],
    kind: models::CatalogKind,
) -> Vec<(&str, Option<bool>)> {
    raw.iter()
        .map(|m| {
            (
                m.id.as_str(),
                match kind {
                    models::CatalogKind::Image => m.image_output,
                    models::CatalogKind::Model3d => m.model3d_output,
                    _ => None,
                },
            )
        })
        .collect()
}

/// The catalog kind a saved generation profile lists models for:
/// its card role (picture profiles list image models, 3D profiles
/// list 3D models); legacy/shared profiles list everything.
fn kind_for_generation_profile(profile: &ConnectionProfile) -> models::CatalogKind {
    match models::profiles::profile_role(profile).as_deref() {
        Some("image") => models::CatalogKind::Image,
        Some("model") => models::CatalogKind::Model3d,
        _ => models::CatalogKind::Any,
    }
}

/// Picker models + the full listed set (for “show all”) from one
/// selection, stamped for `profile_id`.
fn catalog_models_from(
    selection: &models::CatalogSelection,
    profile_id: &str,
) -> (Vec<CatalogModel>, Vec<CatalogModel>) {
    let models: Vec<CatalogModel> = selection
        .candidates
        .iter()
        .cloned()
        .map(|c| c.into_catalog_model(profile_id))
        .collect();
    let all_models: Vec<CatalogModel> = selection
        .all_ids
        .iter()
        .map(|model_id| CatalogModel {
            profile_id: profile_id.to_string(),
            model_id: model_id.clone(),
            vision_capable: false,
            source: "provider".to_string(),
        })
        .collect();
    (models, all_models)
}

/// The key a test should use: a key typed into the form wins
/// (in memory only, never persisted by a test); otherwise the
/// saved key for an existing profile — but only when the caller
/// has confirmed the tested service is still that saved profile's
/// own service (`reuse_saved`). A saved credential is never sent
/// to a different address the form now points at; with the address
/// edited and no key typed, the test runs without one.
fn effective_profile_key(
    secrets: &dyn SecretStore,
    profile_id: Option<&str>,
    typed_key: Option<&str>,
    reuse_saved: bool,
) -> Option<String> {
    if let Some(key) = typed_key.map(str::trim).filter(|k| !k.is_empty()) {
        return Some(key.to_string());
    }
    if reuse_saved {
        profile_id.and_then(|id| models::profiles::profile_key(secrets, id))
    } else {
        None
    }
}

/// Runs one connection test against `base_url` with `key` (in
/// memory only) and, on success, also fetches the model list so
/// the picker fills in the same step. `profile_id` stamps the
/// returned catalog models (empty for a never-saved form). The
/// counts in `message` come from the same selection the picker
/// receives, so the words and the list can never disagree.
async fn run_connection_test(
    kind: models::CatalogKind,
    adapter: &str,
    base_url: &str,
    key: Option<String>,
    profile_id: &str,
) -> ConnectionTestResult {
    if kind == models::CatalogKind::Chat {
        return match chat_catalog_for(base_url, key).await {
            Ok(selection) => {
                let (models, all_models) = catalog_models_from(&selection, profile_id);
                let message = format!(
                    "Connected. {}",
                    models::short_catalog_status(models::CatalogKind::Chat, &selection)
                );
                ConnectionTestResult {
                    ok: true,
                    message,
                    models,
                    all_models,
                    listed_count: selection.listed_count,
                    unfiltered: selection.unfiltered,
                }
            }
            Err(message) => ConnectionTestResult::failure(message),
        };
    }
    if adapter == models::profiles::ADAPTER_WORKFLOW {
        let provider = match adapters::comfyui::ComfyUiGenerationProvider::new(
            base_url,
            adapters::comfyui::EXAMPLE_WORKFLOW_TEMPLATE.to_string(),
        ) {
            Ok(provider) => provider,
            Err(error) => return ConnectionTestResult::failure(error),
        };
        return match provider.test_connectivity().await {
            Ok(()) => ConnectionTestResult {
                ok: true,
                message: "Connected. That service answered.".to_string(),
                models: Vec::new(),
                all_models: Vec::new(),
                listed_count: 0,
                unfiltered: false,
            },
            Err(message) => ConnectionTestResult::failure(message),
        };
    }
    if adapter == models::profiles::ADAPTER_OPENAI {
        // OpenAI-compatible image endpoint: the test is the model
        // list (GET /models) with the typed or stored key. The
        // address is normalized first so one ending at
        // /images/generations probes /models on the parent base.
        let provider = OpenAiCompatibleProvider::new(
            &adapters::openai_images::models_probe_base_url(base_url),
            "probe",
            key,
        );
        return match provider.list_models().await {
            Ok(raw) => {
                let entries: Vec<(&str, Option<bool>)> = raw
                    .iter()
                    .map(|m| {
                        (
                            m.id.as_str(),
                            match kind {
                                models::CatalogKind::Image => m.image_output,
                                models::CatalogKind::Model3d => m.model3d_output,
                                _ => None,
                            },
                        )
                    })
                    .collect();
                let selection = models::catalog_from_raw_kind(kind, entries);
                let (models, all_models) = catalog_models_from(&selection, profile_id);
                ConnectionTestResult {
                    ok: true,
                    message: format!(
                        "Connected. {}",
                        models::short_catalog_status(kind, &selection)
                    ),
                    models,
                    all_models,
                    listed_count: selection.listed_count,
                    unfiltered: selection.unfiltered,
                }
            }
            Err(message) => ConnectionTestResult::failure(message),
        };
    }
    let client = match service_protocol::MollyServiceClient::new(base_url, key.clone()) {
        Ok(client) => client,
        Err(error) => return ConnectionTestResult::failure(error),
    };
    match client.capabilities().await {
        Ok(caps) => {
            let what = match (caps.takes_text(), caps.takes_image()) {
                (true, true) => "takes a description or a reference picture",
                (true, false) => "takes a written description",
                (false, true) => "needs a reference picture first",
                (false, false) => "doesn't say what it takes yet",
            };
            let base = format!("Connected. That service {what}.");
            match generation_raw_models(base_url, key).await {
                Ok(raw) => {
                    let entries = generation_entries(&raw, kind);
                    let selection = models::catalog_from_raw_kind(kind, entries);
                    let (models, all_models) = catalog_models_from(&selection, profile_id);
                    ConnectionTestResult {
                        ok: true,
                        message: format!(
                            "{base} {}",
                            models::short_catalog_status(kind, &selection)
                        ),
                        models,
                        all_models,
                        listed_count: selection.listed_count,
                        unfiltered: selection.unfiltered,
                    }
                }
                Err(_) => ConnectionTestResult {
                    ok: true,
                    message: format!("{base} It didn't list models."),
                    models: Vec::new(),
                    all_models: Vec::new(),
                    listed_count: 0,
                    unfiltered: false,
                },
            }
        }
        Err(error) => ConnectionTestResult::failure(error.to_string()),
    }
}

/// Tests a connection — saved profile or a form that has not been
/// saved yet — and fetches its models in the same step. A typed
/// (unsaved) key is used in memory only: it is never written to
/// the credential store here; only Save persists a key. When the
/// profile already exists, models came back, and the tested
/// connection still matches the saved one, the fetched catalog
/// is stored for it (the key still is not); against an edited
/// address the models are returned to the form only.
async fn connection_test_for(
    store: &Store,
    secrets: &dyn SecretStore,
    profile_id: Option<&str>,
    typed_key: Option<&str>,
    base_url: Option<&str>,
    kind: &str,
    adapter: &str,
) -> Result<ConnectionTestResult, String> {
    // `kind` from the UI names the card slot ("chat", "image",
    // "model3d", or legacy "generation"); a saved profile's own
    // kind/role wins when the slot param is empty or generic.
    let slot_kind = |profile: Option<&ConnectionProfile>| -> Result<models::CatalogKind, String> {
        if let Some(profile) = profile {
            if profile.kind == models::profiles::KIND_CHAT {
                return Ok(models::CatalogKind::Chat);
            }
        }
        match kind.trim() {
            "chat" => Ok(models::CatalogKind::Chat),
            "image" => Ok(models::CatalogKind::Image),
            "model3d" | "model" => Ok(models::CatalogKind::Model3d),
            "generation" => {
                Ok(profile.map_or(models::CatalogKind::Any, kind_for_generation_profile))
            }
            "" => match profile {
                Some(p) if p.kind == models::profiles::KIND_CHAT => Ok(models::CatalogKind::Chat),
                Some(p) => Ok(kind_for_generation_profile(p)),
                None => Err(
                    "Choose whether this is a chat or a generation connection first.".to_string(),
                ),
            },
            _ => Err("Choose whether this is a chat or a generation connection first.".to_string()),
        }
    };
    let (resolved_base, resolved_adapter, saved_id, catalog_kind, saved_base, saved_adapter) =
        match profile_id.map(str::trim).filter(|id| !id.is_empty()) {
            Some(id) => {
                let profile = store
                    .get_profile(id)
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| "That connection no longer exists.".to_string())?;
                let catalog_kind = slot_kind(Some(&profile))?;
                (
                    base_url
                        .map(str::trim)
                        .filter(|u| !u.is_empty())
                        .map(str::to_string)
                        .unwrap_or(profile.base_url.clone()),
                    if adapter.trim().is_empty() {
                        profile.adapter.clone()
                    } else {
                        adapter.trim().to_string()
                    },
                    Some(profile.id.clone()),
                    catalog_kind,
                    Some(profile.base_url.clone()),
                    Some(profile.adapter.clone()),
                )
            }
            None => {
                let url = base_url
                    .map(str::trim)
                    .filter(|u| !u.is_empty())
                    .ok_or_else(|| {
                        "Add the service address first, then test the connection.".to_string()
                    })?
                    .to_string();
                let catalog_kind = slot_kind(None)?;
                (
                    url,
                    adapter.trim().to_string(),
                    None,
                    catalog_kind,
                    None,
                    None,
                )
            }
        };
    // The tested connection is the saved one only when the form
    // still points at the saved address (modulo a trailing slash)
    // with the saved adapter. Only then may the saved key be
    // reused, and only then may a successful test replace the
    // saved profile's catalog — a test against an edited address
    // returns its models to the form without touching the saved
    // profile's catalog.
    let saved_matches = saved_id.is_some()
        && saved_base.as_deref().is_some_and(|saved| {
            net::normalize_base_url(saved) == net::normalize_base_url(&resolved_base)
        })
        && saved_adapter.as_deref() == Some(resolved_adapter.as_str());
    let key = effective_profile_key(secrets, saved_id.as_deref(), typed_key, saved_matches);
    let result = run_connection_test(
        catalog_kind,
        &resolved_adapter,
        &resolved_base,
        key,
        saved_id.as_deref().unwrap_or(""),
    )
    .await;
    // Recheck after the network call: the saved profile may have
    // changed (address, adapter, or deletion) while the test was
    // in flight. Never overwrite the saved catalog from a stale
    // match; the test result still returns to the form.
    if result.ok && !result.models.is_empty() {
        if let Some(id) = &saved_id {
            let still_matches = store
                .get_profile(id)
                .map_err(|e| e.to_string())?
                .is_some_and(|current| {
                    net::normalize_base_url(&current.base_url)
                        == net::normalize_base_url(&resolved_base)
                        && current.adapter == resolved_adapter
                });
            if still_matches {
                store
                    .replace_catalog(id, result.models.clone())
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(result)
}

/// Tests a connection: the chat model list for chat connections,
/// protocol capabilities (plus its model list) for a direct
/// generation service, the queue endpoint for the workflow
/// adapter. With no saved profile yet, the form's address, kind
/// and typed key are used in memory only. The reply is a plain
/// sentence either way; nothing about keys or addresses leaks.
#[tauri::command]
async fn test_profile(
    state: tauri::State<'_, AppState>,
    profile_id: Option<String>,
    api_key: Option<String>,
    base_url: Option<String>,
    kind: Option<String>,
    adapter: Option<String>,
) -> Result<ConnectionTestResult, String> {
    connection_test_for(
        &state.store,
        state.secrets.as_ref(),
        profile_id.as_deref(),
        api_key.as_deref(),
        base_url.as_deref(),
        kind.as_deref().unwrap_or(""),
        adapter.as_deref().unwrap_or(""),
    )
    .await
}

/// Fetches a chat profile's model list, applies the catalog rules
/// (filtered to picture-capable, or the unfiltered fallback when
/// the service reports nothing), stores the catalog, and returns
/// it for the picker.
#[tauri::command]
async fn fetch_model_catalog(
    state: tauri::State<'_, AppState>,
    profile_id: String,
) -> Result<CatalogFetchResult, String> {
    let profile = load_profile(&state, &profile_id)?;
    if profile.kind != models::profiles::KIND_CHAT {
        return Err("Model lists are for chat connections.".to_string());
    }
    // Bind the write to this connection revision: an edit (address,
    // adapter, or any save) during the network call must not let a
    // late response replace the successor endpoint's catalog.
    let revision_base = profile.base_url.clone();
    let revision_adapter = profile.adapter.clone();
    let revision_updated = profile.updated_at_ms;
    let key = models::profiles::profile_key(state.secrets.as_ref(), &profile.id);
    let selection = chat_catalog_for(&profile.base_url, key).await?;
    let (models, all_models) = catalog_models_from(&selection, &profile.id);
    // Re-read after the network: only the same revision still
    // pointing at the same endpoint may have its catalog replaced.
    // A stale response still returns to the form, but never
    // overwrites the successor's catalog (which authorizes the
    // model-switch writer).
    let current = load_profile(&state, &profile_id)?;
    if current.base_url == revision_base
        && current.adapter == revision_adapter
        && current.updated_at_ms == revision_updated
    {
        state
            .store
            .replace_catalog(&profile.id, models.clone())
            .map_err(|e| e.to_string())?;
    }
    Ok(CatalogFetchResult {
        models,
        all_models,
        listed_count: selection.listed_count,
        unfiltered: selection.unfiltered,
    })
}

/// Fetches a generation profile's model list (see
/// [`generation_model_ids`]), stores the list as the profile
/// catalog (not vision-flagged), and returns it for the picker.
#[tauri::command]
async fn fetch_generation_models(
    state: tauri::State<'_, AppState>,
    profile_id: String,
) -> Result<CatalogFetchResult, String> {
    let profile = load_profile(&state, &profile_id)?;
    if profile.kind != models::profiles::KIND_GENERATION {
        return Err("Model lists are for generation connections.".to_string());
    }
    // Same revision binding as the chat fetch: a late response for
    // a previous endpoint revision must not replace the successor's
    // catalog.
    let revision_base = profile.base_url.clone();
    let revision_adapter = profile.adapter.clone();
    let revision_updated = profile.updated_at_ms;
    let key = models::profiles::profile_key(state.secrets.as_ref(), &profile.id);
    let kind = kind_for_generation_profile(&profile);
    let raw = if profile.adapter == models::profiles::ADAPTER_OPENAI {
        let provider = OpenAiCompatibleProvider::new(
            &adapters::openai_images::models_probe_base_url(&profile.base_url),
            "probe",
            key,
        );
        provider
            .list_models()
            .await?
            .into_iter()
            .map(|m| GenerationRawModel {
                id: m.id,
                image_output: m.image_output,
                model3d_output: m.model3d_output,
            })
            .collect()
    } else {
        generation_raw_models(&profile.base_url, key).await?
    };
    let entries = generation_entries(&raw, kind);
    let selection = models::catalog_from_raw_kind(kind, entries);
    let (models, all_models) = catalog_models_from(&selection, &profile.id);
    let current = load_profile(&state, &profile_id)?;
    if current.base_url == revision_base
        && current.adapter == revision_adapter
        && current.updated_at_ms == revision_updated
    {
        state
            .store
            .replace_catalog(&profile.id, models.clone())
            .map_err(|e| e.to_string())?;
    }
    Ok(CatalogFetchResult {
        models,
        all_models,
        listed_count: selection.listed_count,
        unfiltered: selection.unfiltered,
    })
}

#[tauri::command]
fn list_model_catalog(
    state: tauri::State<'_, AppState>,
    profile_id: String,
) -> Result<Vec<CatalogModel>, String> {
    state
        .store
        .list_catalog(&profile_id)
        .map_err(|e| e.to_string())
}

/// Adds a model by hand to a chat profile's catalog. The user's own
/// word is the capability claim here; it is marked as manual.
#[tauri::command]
fn add_manual_model(
    state: tauri::State<'_, AppState>,
    profile_id: String,
    model_id: String,
) -> Result<CatalogModel, String> {
    let profile = load_profile(&state, &profile_id)?;
    let model_id = model_id.trim().to_string();
    if model_id.is_empty() {
        return Err("Type the model's name exactly as the service knows it.".to_string());
    }
    let model = CatalogModel {
        profile_id: profile.id.clone(),
        model_id,
        vision_capable: true,
        source: "manual".to_string(),
    };
    state
        .store
        .upsert_catalog_model(model.clone())
        .map_err(|e| e.to_string())?;
    Ok(model)
}

/// Reads one generation profile's reported capabilities, for the
/// "which service receives what" detail in Settings.
#[tauri::command]
async fn service_capabilities(
    state: tauri::State<'_, AppState>,
    profile_id: String,
) -> Result<service_protocol::ServiceCapabilities, String> {
    let profile = load_profile(&state, &profile_id)?;
    if profile.kind != models::profiles::KIND_GENERATION {
        return Err("Capabilities are for generation services.".to_string());
    }
    if profile.adapter == models::profiles::ADAPTER_WORKFLOW {
        let provider = adapters::comfyui::ComfyUiGenerationProvider::new(
            &profile.base_url,
            adapters::comfyui::EXAMPLE_WORKFLOW_TEMPLATE.to_string(),
        )?;
        return Ok(provider.capabilities());
    }
    if profile.adapter == models::profiles::ADAPTER_OPENAI {
        return Ok(service_protocol::ServiceCapabilities {
            protocol: "openai-images".to_string(),
            inputs: vec!["text".to_string()],
            outputs: vec!["image".to_string()],
            models: profile
                .model_id
                .clone()
                .filter(|m| !m.trim().is_empty())
                .into_iter()
                .collect(),
            ..Default::default()
        });
    }
    let key = models::profiles::profile_key(state.secrets.as_ref(), &profile.id);
    let client = service_protocol::MollyServiceClient::new(&profile.base_url, key)?;
    let caps = client.capabilities().await.map_err(|e| e.to_string())?;
    // A fresh answer from the service also refreshes what Make-it
    // trusts for the next few minutes.
    if let Ok(mut cache) = state.caps_cache.lock() {
        cache.insert(caps_cache_key(&profile), (caps.clone(), Instant::now()));
    }
    Ok(caps)
}

/// Cancels a running job: flips its cancellation flag (the running
/// provider then deletes the remote job), voids the local lease so
/// a late result can never be accepted, and best-effort tells the
/// generation service directly. Stop-reply (chat) stays separate.
#[tauri::command]
async fn cancel_job(
    state: tauri::State<'_, AppState>,
    job_id: String,
) -> Result<CancelOutcome, String> {
    if let Ok(flags) = state.cancel_flags.lock() {
        if let Some(flag) = flags.get(&job_id) {
            flag.store(true, Ordering::SeqCst);
        }
    }
    state.engine.cancel(&job_id).map_err(|e| e.to_string())?;
    // Best effort: the remote job id is the local job id.
    if let Ok(Some(profile)) = models::profiles::resolve_generation_profile(&state.store, None) {
        if profile.adapter != models::profiles::ADAPTER_WORKFLOW {
            let key = models::profiles::profile_key(state.secrets.as_ref(), &profile.id);
            if let Ok(client) = service_protocol::MollyServiceClient::new(&profile.base_url, key) {
                let _ = client.cancel_job(&job_id).await;
            }
        }
    }
    Ok(CancelOutcome {
        message: "Cancelling that job now. Nothing from it will appear later.".to_string(),
    })
}

// -- Milestone 3 commands: conversation, brief, delivery -------------

/// One chat turn through the conversation core. Tokens stream on the
/// channel (already output-filtered); released job events arrive on
/// the `molly-delivery` window event. Ordinary chat never starts a
/// generation — see `confirm_generation`.
#[tauri::command]
async fn send_message(
    state: tauri::State<'_, AppState>,
    app: tauri::AppHandle,
    workspace_id: String,
    text: String,
    on_token: Channel<ChatStreamEvent>,
) -> Result<TurnDto, String> {
    let sink = delivery_sink(app);
    let started = Instant::now();
    let channel = Arc::new(on_token);
    let on_token_sink: TokenSink = Arc::new(move |token: String| {
        let done = token == agents::conversation::REPLY_DONE_MARKER;
        let _ = channel.send(ChatStreamEvent {
            token,
            first_token_ms: None,
            elapsed_ms: started.elapsed().as_millis() as u64,
            done,
        });
    });
    let outcome = state
        .core
        .turn(&workspace_id, &text, &on_token_sink, &sink)
        .await?;
    Ok(TurnDto {
        reply: outcome.reply_text,
        turn: outcome.turn,
        secret_removed: outcome.secret_removed,
        stopped: outcome.stopped,
        tokens: outcome.tokens,
        proposal_pending: outcome.proposal_pending,
    })
}

/// A polished chat name from the user's first message (redacted
/// before the model sees it), or the plain first-message title when
/// no model is available or the suggestion is unusable.
#[tauri::command]
async fn suggest_chat_title(
    state: tauri::State<'_, AppState>,
    workspace_id: String,
) -> Result<String, String> {
    state.core.suggest_title(&workspace_id).await
}

/// Stops the streaming reply only. Running generations continue.
#[tauri::command]
fn stop_reply(state: tauri::State<'_, AppState>, workspace_id: String) {
    state.core.stop_reply(&workspace_id);
}

#[tauri::command]
fn get_brief(
    state: tauri::State<'_, AppState>,
    workspace_id: String,
) -> Result<Option<Brief>, String> {
    agents::brief::load_brief(&state.store, &workspace_id)
}

/// Persists a user-edited brief (validated in the core before it is
/// stored). Running jobs keep the frozen copies they started with.
#[tauri::command]
fn update_brief(
    state: tauri::State<'_, AppState>,
    workspace_id: String,
    brief: Brief,
) -> Result<Brief, String> {
    agents::brief::save_brief(&state.store, &workspace_id, &brief)
}

/// Maps a refused confirmation to the UI's DTO (the brief is
/// preserved in every case and nothing is started).
fn refusal_dto(outcome: ConfirmOutcome) -> ConfirmDto {
    let outcome_name = match &outcome {
        ConfirmOutcome::Started(_) | ConfirmOutcome::Prepared(_) => "started",
        ConfirmOutcome::MissingService { .. } => "missingService",
        ConfirmOutcome::MissingBrief { .. } => "missingBrief",
        ConfirmOutcome::NeedsReferenceImage { .. } => "needsReferenceImage",
        ConfirmOutcome::NeedsApproval { .. } => "needsApproval",
        ConfirmOutcome::AlreadyRunning { .. } => "alreadyRunning",
    };
    ConfirmDto {
        outcome: outcome_name.to_string(),
        message: outcome.message().map(str::to_string),
        settings_action: match &outcome {
            ConfirmOutcome::MissingService { .. } => Some(SETTINGS_ACTION.to_string()),
            _ => None,
        },
        path: None,
    }
}

/// Keeps a job's cancel flag registered for the whole background run
/// (preparation and execution) and removes it when the task ends.
struct CancelFlagGuard {
    registry: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
    job_id: String,
}

impl Drop for CancelFlagGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = self.registry.lock() {
            map.remove(&self.job_id);
        }
    }
}

/// Runs a generation whose job row and "Preparing your model" card
/// already exist: probes the service, asks Creator for the prompt,
/// then runs the job. Any failure before the first attempt settles
/// the job and reaches its card as one plain error sentence.
#[allow(clippy::too_many_arguments)]
async fn run_started_generation(
    state: &AppState,
    profile: &ConnectionProfile,
    core: Arc<ConversationCore>,
    engine: JobEngine,
    started: StartedGeneration,
    cancelled: Arc<AtomicBool>,
    sink: DeliverySink,
) {
    let fail = |message: &str| {
        core.fail_started_generation(&started, &engine, message, &sink);
    };
    // Stage updates for the job card ("Curating the prompt",
    // "Refining the prompt", "Sending to your 3D service") update the
    // existing card in place, like the service's own progress.
    let on_stage: StageCallback = {
        let core = core.clone();
        let sink = sink.clone();
        let workspace_id = started.workspace_id.clone();
        let job_id = started.job_id.clone();
        Arc::new(move |stage: &str| {
            core.deliver_event(
                DeliveryEvent::for_job(
                    &workspace_id,
                    &job_id,
                    DeliveryKind::Progress {
                        stage: stage.to_string(),
                        percent: None,
                    },
                ),
                &sink,
            );
        })
    };
    if cancelled.load(Ordering::SeqCst) {
        fail(CANCELLED_GENERATION_MESSAGE);
        return;
    }
    // Connected but not answering: Molly says so in plain words (the
    // raw error stays out of the conversation).
    let (backend, caps) = match generation_backend(state, profile).await {
        Ok(pair) => pair,
        Err(_message) => {
            fail(agents::conversation::UNREACHABLE_3D_SERVICE_MESSAGE);
            return;
        }
    };
    if cancelled.load(Ordering::SeqCst) {
        fail(CANCELLED_GENERATION_MESSAGE);
        return;
    }
    let prepared = match core.prepare_started(&started, &caps, &on_stage).await {
        Ok(ConfirmOutcome::Prepared(prepared)) => prepared,
        Ok(other) => {
            let message = other
                .message()
                .unwrap_or(agents::conversation::UNREACHABLE_3D_SERVICE_MESSAGE);
            fail(message);
            return;
        }
        Err(message) => {
            fail(&message);
            return;
        }
    };
    if cancelled.load(Ordering::SeqCst) {
        fail(CANCELLED_GENERATION_MESSAGE);
        return;
    }
    on_stage("Sending to your 3D service");
    // Errors reach the user as delivery events; the spawn result
    // itself has nowhere useful to go. With a chat model configured,
    // Creator reviews each candidate (Milestone 4); without one, the
    // single-attempt path runs and the delivered model is honestly
    // unchecked.
    let reviewer = core.available_reviewer();
    let renderer: Option<Arc<dyn agents::review::ViewRenderer>> =
        Some(Arc::new(agents::review::WgpuViewRenderer::default()));
    let _ = core
        .run_generation_reviewed(
            &prepared,
            &engine,
            &started.job_id,
            &started.lease_token,
            backend.as_ref(),
            &cancelled,
            &sink,
            reviewer,
            renderer,
        )
        .await;
}

/// How long "Make it" may wait to learn what the 3D service takes
/// before the job card is shown anyway.
const CONFIRM_PROBE_LIMIT: Duration = Duration::from_secs(2);

/// The explicit confirmation action - the only chat path that can
/// start a generation. Local checks run here (brief present, approved
/// picture valid, and a short look at what the service takes); then
/// the durable job is created and its card appears. The Creator prompt
/// and the run itself continue in the background, feeding the delivery queue. A missing
/// service (or a missing approved picture) preserves the brief,
/// starts nothing, and offers the relevant Settings action.
#[tauri::command]
async fn confirm_generation(
    state: tauri::State<'_, AppState>,
    app: tauri::AppHandle,
    workspace_id: String,
    profile_id: Option<String>,
    approved_image_version_id: Option<String>,
) -> Result<ConfirmDto, String> {
    let profile =
        models::profiles::resolve_generation_profile(&state.store, profile_id.as_deref())?;
    let Some(profile) = profile else {
        return Ok(ConfirmDto {
            outcome: "missingService".to_string(),
            message: Some(agents::conversation::MISSING_3D_SERVICE_MESSAGE.to_string()),
            settings_action: Some(SETTINGS_ACTION.to_string()),
            path: None,
        });
    };
    // A reachable service that cannot start from this confirmation
    // (an image-only service with no approved picture) is refused
    // here, before a job card ever appears — never as a failed job.
    // An unreachable or slow service keeps the old path: the job
    // starts and its card carries the outcome, so pressing Make it
    // never sits waiting on the network.
    if let Ok(Ok((_, caps))) =
        tokio::time::timeout(CONFIRM_PROBE_LIMIT, generation_backend(&state, &profile)).await
    {
        if let Err(message) =
            agents::roles::select_generation_path(&caps, approved_image_version_id.is_some())
        {
            let outcome = if message.contains("reference picture") {
                ConfirmOutcome::NeedsReferenceImage { message }
            } else {
                ConfirmOutcome::MissingService { message }
            };
            return Ok(refusal_dto(outcome));
        }
    }
    let started = match state.core.begin_generation(
        &workspace_id,
        approved_image_version_id.as_deref(),
        &state.engine,
    )? {
        ConfirmOutcome::Started(started) => *started,
        other => return Ok(refusal_dto(other)),
    };
    let sink = delivery_sink(app);
    let cancelled = Arc::new(AtomicBool::new(false));
    if let Ok(mut flags) = state.cancel_flags.lock() {
        flags.insert(started.job_id.clone(), cancelled.clone());
    }
    let guard = CancelFlagGuard {
        registry: state.cancel_flags.clone(),
        job_id: started.job_id.clone(),
    };
    // The card is on screen before any network call or model call:
    // everything slow runs behind it.
    state.core.deliver_event(
        DeliveryEvent::for_job(
            &workspace_id,
            &started.job_id,
            DeliveryKind::JobStarted {
                stage: "Thinking about your idea".to_string(),
            },
        ),
        &sink,
    );
    let app_state = state.inner().clone();
    let core = state.core.clone();
    let engine = state.engine.clone();
    tokio::spawn(async move {
        let _guard = guard;
        run_started_generation(&app_state, &profile, core, engine, started, cancelled, sink).await;
    });
    Ok(ConfirmDto {
        outcome: "started".to_string(),
        message: None,
        settings_action: None,
        path: None,
    })
}

/// Builds the reference-picture service for one profile: the
/// OpenAI-compatible images adapter, or the Molly service protocol
/// client. The profile's chosen model rides along either way.
fn image_service_for(
    profile: &ConnectionProfile,
    key: Option<String>,
) -> Result<Arc<dyn agents::conversation::ImageService>, String> {
    if profile.adapter == models::profiles::ADAPTER_OPENAI {
        return Ok(Arc::new(adapters::openai_images::OpenAiImageClient::new(
            &profile.base_url,
            key,
            profile.model_id.clone(),
        )));
    }
    Ok(Arc::new(
        service_protocol::MollyServiceClient::new(&profile.base_url, key)
            .map_err(|_| agents::conversation::UNREACHABLE_IMAGE_SERVICE_MESSAGE.to_string())?
            .with_model(profile.model_id.clone()),
    ))
}

/// Starts one reference picture: the card appears as soon as the
/// Artist starts, the image service runs in the background, and the
/// same card is moved (one `card_moved` event) when it lands.
#[tauri::command]
async fn start_reference_image(
    state: tauri::State<'_, AppState>,
    app: tauri::AppHandle,
    workspace_id: String,
) -> Result<ImageCard, String> {
    let profile = models::profiles::resolve_image_profile(&state.store)?
        .ok_or_else(|| agents::conversation::MISSING_IMAGE_SERVICE_MESSAGE.to_string())?;
    if profile.adapter == models::profiles::ADAPTER_WORKFLOW {
        return Err(
            "I can chat with you, but that connected service makes 3D models, not \
             reference pictures. Your brief is saved — connect a picture service in \
             Settings → Models, or describe the model in words instead."
                .to_string(),
        );
    }
    let key = models::profiles::profile_key(state.secrets.as_ref(), &profile.id);
    let service = image_service_for(&profile, key)?;
    let brief_text = agents::brief::load_brief(&state.store, &workspace_id)?
        .map(|b| agents::roles::prompt_from_brief(&b))
        .unwrap_or_else(|| "a reference picture for this workspace".to_string());
    let card = state
        .core
        .begin_image_card(&workspace_id, "Thinking about your idea")?;
    let sink = delivery_sink(app);
    state.core.deliver_event(
        DeliveryEvent::for_card(
            &workspace_id,
            &card.id,
            DeliveryKind::CardStarted {
                stage: "Thinking about your idea".to_string(),
                percent: None,
            },
        ),
        &sink,
    );
    let core = state.core.clone();
    let card_for_task = card.clone();
    tokio::spawn(async move {
        let _ = core
            .complete_reference_image(&card_for_task, &brief_text, service.as_ref(), &sink)
            .await;
    });
    Ok(card)
}

/// Sends a comment on a marked region of an exact image version to
/// the Artist role (through the core). A localized edit is used
/// when the service supports it; otherwise the core explains that
/// other details may change. The new version is not approved by
/// this request, and the previous version stays available.
#[tauri::command]
async fn comment_on_image(
    state: tauri::State<'_, AppState>,
    app: tauri::AppHandle,
    workspace_id: String,
    card_id: String,
    parent_version_id: String,
    region: RegionInput,
    comment: String,
) -> Result<ImageCard, String> {
    let region = Region {
        x: region.x,
        y: region.y,
        width: region.width,
        height: region.height,
    }
    .validated()?;
    if comment.trim().is_empty() {
        return Err("Write what you would like changed first.".to_string());
    }
    let card = state
        .store
        .get_image_card(&card_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "that picture card no longer exists".to_string())?;
    if card.workspace_id != workspace_id {
        return Err("that picture belongs to a different workspace".to_string());
    }
    let profile = models::profiles::resolve_image_profile(&state.store)?.ok_or_else(|| {
        "I can chat with you, but I don't have a picture service connected yet, \
             so I can't revise that picture. Connect a picture service in \
             Settings → Models."
            .to_string()
    })?;
    if profile.adapter == models::profiles::ADAPTER_WORKFLOW {
        return Err(
            "I can chat with you, but that connected service makes 3D models, not \
             reference pictures, so I can't revise that picture with it. Connect a \
             picture service in Settings → Models."
                .to_string(),
        );
    }
    let key = models::profiles::profile_key(state.secrets.as_ref(), &profile.id);
    let service = image_service_for(&profile, key)?;
    let sink = delivery_sink(app);
    let stage = "Thinking about your change";
    // Persisted first, then announced: see `begin_image_revision`.
    let card = state.core.begin_image_revision(&card, stage)?;
    state.core.deliver_event(
        DeliveryEvent::for_card(
            &workspace_id,
            &card.id,
            DeliveryKind::CardStarted {
                stage: stage.to_string(),
                percent: None,
            },
        ),
        &sink,
    );
    let core = state.core.clone();
    let card_for_task = card.clone();
    tokio::spawn(async move {
        let _ = core
            .complete_image_edit(
                &card_for_task,
                &parent_version_id,
                region,
                &comment,
                service.as_ref(),
                &sink,
            )
            .await;
    });
    Ok(card)
}

/// Stops a picture (or a change to one) that is still being made and
/// returns the card as it now stands. A cancelled change goes back to
/// the earlier picture; nothing late can appear afterwards.
#[tauri::command]
async fn cancel_reference_image(
    state: tauri::State<'_, AppState>,
    workspace_id: String,
    card_id: String,
) -> Result<ImageCard, String> {
    let core = state.core.clone();
    tauri::async_runtime::spawn_blocking(move || core.cancel_image_card(&workspace_id, &card_id))
        .await
        .map_err(|e| e.to_string())?
}

/// Approves one exact image version for Creator to receive.
#[tauri::command]
fn approve_image(
    state: tauri::State<'_, AppState>,
    workspace_id: String,
    version_id: String,
) -> Result<(), String> {
    state.core.approve_image(&workspace_id, &version_id)
}

/// The image bytes of one version as a data URL (avatars and card
/// pictures never travel as raw model text).
#[tauri::command]
fn get_image_data(state: tauri::State<'_, AppState>, version_id: String) -> Result<String, String> {
    use base64::Engine as _;
    let version = state
        .store
        .get_version(&version_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "that picture version no longer exists".to_string())?;
    let bytes = state
        .store
        .read_blob(&version.blob_hash)
        .map_err(|e| e.to_string())?;
    Ok(format!(
        "data:{};base64,{}",
        version.mime,
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

/// A stored image card plus its approved version (if any), so a
/// reload restores approval instead of marking every picture
/// unapproved. Approval lives in its own table, not on the card.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageCardDto {
    #[serde(flatten)]
    card: ImageCard,
    approved_version_id: Option<String>,
}

#[tauri::command]
fn list_image_cards(
    state: tauri::State<'_, AppState>,
    workspace_id: String,
) -> Result<Vec<ImageCardDto>, String> {
    state.core.save_pending_card_failures();
    let cards = state
        .store
        .list_image_cards(&workspace_id)
        .map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(cards.len());
    for card in cards {
        let approved_version_id = card.asset_id.as_ref().and_then(|asset_id| {
            let versions = state.store.list_versions(asset_id).ok()?;
            let approved: Vec<&str> = versions
                .iter()
                .filter(|version| state.store.is_image_approved(&version.id).unwrap_or(false))
                .map(|version| version.id.as_str())
                .collect();
            match &card.version_id {
                Some(current) if approved.contains(&current.as_str()) => Some(current.clone()),
                _ => approved.first().map(|id| id.to_string()),
            }
        });
        out.push(ImageCardDto {
            card,
            approved_version_id,
        });
    }
    Ok(out)
}

/// Every image version id of one card's asset, oldest first, so
/// the UI can label "Version N of M" honestly after a reload.
#[tauri::command]
fn list_image_card_versions(
    state: tauri::State<'_, AppState>,
    card_id: String,
) -> Result<Vec<String>, String> {
    let card = state
        .store
        .get_image_card(&card_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "that picture card no longer exists".to_string())?;
    let Some(asset_id) = card.asset_id else {
        return Ok(match card.version_id {
            Some(version_id) => vec![version_id],
            None => Vec::new(),
        });
    };
    let versions = state
        .store
        .list_versions(&asset_id)
        .map_err(|e| e.to_string())?;
    Ok(versions
        .into_iter()
        .filter(|v| v.kind == "image")
        .map(|v| v.id)
        .collect())
}

#[tauri::command]
fn list_messages(
    state: tauri::State<'_, AppState>,
    workspace_id: String,
) -> Result<Vec<Message>, String> {
    state
        .store
        .list_messages(&workspace_id)
        .map_err(|e| e.to_string())
}

/// One read of everything the open chat shows: messages, brief,
/// assets, picture cards (with each card's version ids) and jobs.
/// Opening a chat and the background resync each use one call, so a
/// refresh is one IPC round trip and one consistent store pass
/// instead of a chain of separate reads that can interleave.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceSnapshotDto {
    pub messages: Vec<Message>,
    pub brief: Option<Brief>,
    pub assets: Vec<AssetWithVersions>,
    pub image_cards: Vec<ImageCardDto>,
    /// Version ids per card id, oldest first.
    pub card_versions: HashMap<String, Vec<String>>,
    pub jobs: Vec<JobDto>,
}

#[tauri::command]
async fn workspace_snapshot(
    state: tauri::State<'_, AppState>,
    workspace_id: String,
) -> Result<WorkspaceSnapshotDto, String> {
    state.core.save_pending_card_failures();
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<WorkspaceSnapshotDto, String> {
        let messages = store
            .list_messages(&workspace_id)
            .map_err(|e| e.to_string())?;
        let brief = agents::brief::load_brief(&store, &workspace_id)?;
        let assets = store
            .list_assets_with_versions(&workspace_id)
            .map_err(|e| e.to_string())?;
        let cards = store
            .list_image_cards(&workspace_id)
            .map_err(|e| e.to_string())?;
        let mut image_cards = Vec::with_capacity(cards.len());
        let mut card_versions = HashMap::new();
        for card in cards {
            let versions = match &card.asset_id {
                Some(asset_id) => store.list_versions(asset_id).map_err(|e| e.to_string())?,
                None => Vec::new(),
            };
            let approved_version_id = card.asset_id.as_ref().and_then(|_| {
                let approved: Vec<&str> = versions
                    .iter()
                    .filter(|version| {
                        version.kind == "image"
                            && store.is_image_approved(&version.id).unwrap_or(false)
                    })
                    .map(|version| version.id.as_str())
                    .collect();
                match &card.version_id {
                    Some(current) if approved.contains(&current.as_str()) => Some(current.clone()),
                    _ => approved.first().map(|id| id.to_string()),
                }
            });
            let version_ids: Vec<String> = if versions.is_empty() {
                card.version_id.clone().into_iter().collect()
            } else {
                versions
                    .into_iter()
                    .filter(|v| v.kind == "image")
                    .map(|v| v.id)
                    .collect()
            };
            card_versions.insert(card.id.clone(), version_ids);
            image_cards.push(ImageCardDto {
                card,
                approved_version_id,
            });
        }
        let jobs = store
            .list_jobs_by_workspace(&workspace_id)
            .map_err(|e| e.to_string())?
            .iter()
            .map(|job| JobDto {
                id: job.id.clone(),
                workspace_id: job.workspace_id.clone(),
                tool_id: job.tool_id.clone(),
                status: job.status.clone(),
                attempt: job.attempt,
                result_version_id: job.result_version_id.clone(),
                last_error: job.last_error.clone(),
                created_at_ms: job.created_at_ms,
            })
            .collect();
        Ok(WorkspaceSnapshotDto {
            messages,
            brief,
            assets,
            image_cards,
            card_versions,
            jobs,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Sets the per-conversation LLM token budget (0 clears it). The
/// scheduler stops and explains before it would be exceeded.
#[tauri::command]
fn set_llm_token_budget(
    state: tauri::State<'_, AppState>,
    budget_tokens: i64,
) -> Result<(), String> {
    let budget = if budget_tokens > 0 {
        Some(budget_tokens)
    } else {
        None
    };
    state.core.scheduler().set_budget(TokenBudget {
        per_conversation: budget,
        per_job: None,
    });
    state
        .store
        .set_setting("llm_token_budget", &budget_tokens.to_string())
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn get_llm_token_budget(state: tauri::State<'_, AppState>) -> Option<i64> {
    state.core.scheduler().budget().per_conversation
}

pub fn run() {
    tauri::Builder::default()
        // One copy of Molly at a time: opening it again brings the
        // running window forward instead of starting a second copy
        // that would share (and race on) the same local store. Must
        // be the first plugin registered.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            use tauri::Manager as _;
            if let Some(window) = app.webview_windows().values().next() {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let store = Store::open_default().expect("could not open Molly's local store");
            diag::init(store.root().join("logs"));
            // The static asset scope in tauri.conf.json covers the
            // default `$HOME/.molly/**` root; when MOLLY_HOME points
            // the store elsewhere, grant exactly that resolved
            // store's assets directory (no wider) so file URLs the
            // viewer builds for stored versions stay loadable.
            {
                let assets_dir = store.root().join("assets");
                let _ = std::fs::create_dir_all(&assets_dir);
                if let Err(error) = app
                    .asset_protocol_scope()
                    .allow_directory(&assets_dir, true)
                {
                    eprintln!(
                        "asset scope: could not allow {}: {error}",
                        assets_dir.display()
                    );
                }
            }
            let registry =
                tools::builtin_registry(store.clone()).expect("built-in tool registration failed");
            let engine = JobEngine::with_system_clock(store.clone());
            let recovered = engine
                .recover_on_startup()
                .expect("job recovery on startup failed");
            if !recovered.is_empty() {
                eprintln!(
                    "job recovery: {} interrupted job(s) marked for recovery",
                    recovered.len()
                );
            }
            // A picture card still "creating" at launch lost its
            // worker when the app closed: mark it failed so it does
            // not show a placeholder forever. Only when this copy is
            // the only one running: another copy's pictures are live.
            let started_ms = clock::system_now_ms();
            match store.claim_instance_lock() {
                Ok(Some(lock)) => {
                    let _ = INSTANCE_LOCK.set(lock);
                    recover_interrupted_pictures(&store, started_ms);
                }
                Ok(None) => {
                    // Another copy holds the folder (only possible past
                    // the single-instance check, e.g. a different build
                    // sharing it). Its pictures are live: wait for it
                    // to close, then recover only what was left before
                    // this copy started, never this copy's own work.
                    eprintln!("picture recovery waits: another copy of Molly is running");
                    let store = store.clone();
                    std::thread::spawn(move || loop {
                        std::thread::sleep(std::time::Duration::from_secs(30));
                        match store.claim_instance_lock() {
                            Ok(Some(lock)) => {
                                let _ = INSTANCE_LOCK.set(lock);
                                recover_interrupted_pictures(&store, started_ms);
                                return;
                            }
                            Ok(None) => continue,
                            Err(error) => {
                                eprintln!("picture recovery skipped: {error}");
                                return;
                            }
                        }
                    });
                }
                Err(error) => eprintln!("picture recovery skipped: {error}"),
            }
            // Crash recovery for review images: sweep any temporary
            // six-view pictures left by an interrupted run. Real
            // asset blobs live elsewhere and are untouched.
            match agents::review::sweep_review_temp(store.root()) {
                Ok(0) => {}
                Ok(count) => {
                    eprintln!("review cleanup: swept {count} leftover temporary picture folder(s)")
                }
                Err(error) => eprintln!("review cleanup failed: {error}"),
            }
            let secrets: Arc<dyn SecretStore> = Arc::new(secrets::KeyringSecretStore::default());
            // One-time split of legacy shared ("both") generation
            // profiles into per-card profiles. Best-effort: a
            // failure leaves the shared profile working as before
            // and retries next startup. Keys are copied through
            // the credential store, never printed.
            let _ = models::profiles::split_shared_generation_profiles(&store, secrets.as_ref());
            let budget = store
                .get_setting("llm_token_budget")
                .ok()
                .flatten()
                .and_then(|v| v.parse::<i64>().ok())
                .filter(|v| *v > 0);
            let scheduler = Arc::new(LlmScheduler::new(TokenBudget {
                per_conversation: budget,
                per_job: None,
            }));
            let store_for_factory = store.clone();
            let secrets_for_factory = secrets.clone();
            let provider_factory: agents::conversation::ProviderFactory = Arc::new(move || {
                resolve_chat_provider(&store_for_factory, secrets_for_factory.as_ref())
                    .ok()
                    .flatten()
                    .map(|provider| {
                        let name = provider.model().to_string();
                        (Arc::new(provider) as Arc<dyn ChatStreamProvider>, name)
                    })
            });
            let core = ConversationCore::new(
                store.clone(),
                scheduler,
                provider_factory,
                registry.manifests(),
                Arc::new(clock::SystemClock),
            );
            // Molly may describe the user's own connections from
            // this redacted view only (names/choices; the view type
            // has no secret fields at all).
            let store_for_status = store.clone();
            let secrets_for_status = secrets.clone();
            core.set_connection_status_provider(Arc::new(move || {
                models::profiles::redacted_connections(
                    &store_for_status,
                    secrets_for_status.as_ref(),
                )
            }));
            // The background brief update and app actions for each
            // turn reach the UI on their own event, after the reply's
            // words are already on screen.
            let app_for_brief = app.handle().clone();
            core.set_proposal_sink(Arc::new(move |update: BriefUpdate| {
                let _ = app_for_brief.emit("molly-brief", BriefUpdateDto::from(update));
            }));
            let core = Arc::new(core);
            app.manage(AppState {
                store,
                registry,
                engine,
                secrets,
                cancel_flags: Arc::new(Mutex::new(HashMap::new())),
                caps_cache: Arc::new(Mutex::new(HashMap::new())),
                core,
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            chat_stream,
            inspect_glb,
            test_glb_path,
            render_offscreen,
            spike_measure,
            measure_enabled,
            measure_seed_test_glb,
            list_workspaces,
            create_workspace,
            rename_workspace,
            delete_workspace,
            suggest_chat_title,
            list_gallery,
            list_jobs,
            get_theme,
            set_theme,
            import_reference_image,
            list_assets,
            export_asset_version,
            get_export_dir,
            set_export_dir,
            show_in_folder,
            list_profiles,
            save_profile,
            delete_profile,
            test_profile,
            fetch_model_catalog,
            fetch_generation_models,
            list_model_catalog,
            add_manual_model,
            service_capabilities,
            cancel_job,
            send_message,
            suggest_chat_title,
            stop_reply,
            get_brief,
            update_brief,
            confirm_generation,
            start_reference_image,
            comment_on_image,
            cancel_reference_image,
            approve_image,
            get_image_data,
            list_image_cards,
            list_image_card_versions,
            list_messages,
            workspace_snapshot,
            set_llm_token_budget,
            get_llm_token_budget
        ])
        .run(tauri::generate_context!())
        .expect("error while running Molly");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::{Clock, FakeClock};
    use std::sync::Arc as StdArc;

    #[test]
    fn validate_picture_bytes_accepts_gif_and_webp_fixtures() {
        use base64::Engine as _;
        // Minimal 1x1 transparent GIF.
        let gif = base64::engine::general_purpose::STANDARD
            .decode("R0lGODlhAQABAIAAAP///////yH5BAEKAAEALAAAAAABAAEAAAICTAEAOw==")
            .expect("gif fixture");
        assert_eq!(
            validate_picture_bytes(&gif).expect("gif validates"),
            "image/gif"
        );
        // Minimal 1x1 WebP (lossless).
        let webp = base64::engine::general_purpose::STANDARD
            .decode("UklGRiIAAABXRUJQVlA4IBYAAAAwAQCdASoBAAEADsD+JaQAA3AAAAAA")
            .expect("webp fixture");
        assert_eq!(
            validate_picture_bytes(&webp).expect("webp validates"),
            "image/webp"
        );
    }

    #[test]
    fn pick_chat_profile_prefers_the_persisted_active_choice() {
        let profile = |id: &str, kind: &str, model: Option<&str>| ConnectionProfile {
            id: id.to_string(),
            label: id.to_string(),
            kind: kind.to_string(),
            base_url: "http://localhost:1234/v1".to_string(),
            model_id: model.map(str::to_string),
            adapter: "protocol".to_string(),
            options_json: "{}".to_string(),
            created_at_ms: 0,
            updated_at_ms: 0,
        };
        let profiles = vec![
            profile("first", "chat", Some("model-a")),
            profile("second", "chat", Some("model-b")),
            profile("blank", "chat", None),
            profile("gen", "generation", Some("model-c")),
        ];
        // The active choice wins over list order.
        assert_eq!(
            pick_chat_profile(&profiles, Some("second"))
                .expect("pick")
                .id,
            "second"
        );
        // No (or stale) choice: first chat profile naming a model.
        assert_eq!(
            pick_chat_profile(&profiles, None).expect("pick").id,
            "first"
        );
        assert_eq!(
            pick_chat_profile(&profiles, Some("blank"))
                .expect("pick")
                .id,
            "first",
            "a preferred profile without a model cannot be picked"
        );
        assert_eq!(
            pick_chat_profile(&profiles, Some("missing"))
                .expect("pick")
                .id,
            "first"
        );
        assert!(pick_chat_profile(&[], Some("second")).is_none());
    }

    /// Bug 3: testing with a typed-but-unsaved key uses that key
    /// in memory, returns the models in the same step, and does
    /// not persist the key. With a provider that reports no
    /// modality info at all, the models come back unfiltered
    /// (chat-like only, flagged unreported) and the message
    /// counts agree with the list.
    #[tokio::test]
    async fn test_with_unsaved_key_returns_unfiltered_models_without_persisting_key() {
        use crate::secrets::MemorySecretStore;
        use crate::testsupport::{MockMollyServer, MockOpenAiServer, MollyMode, OpenAiMode};

        let server = MockOpenAiServer::start(OpenAiMode::ModelsWithoutModalities).await;
        let root =
            std::env::temp_dir().join(format!("molly-test-unsaved-{}", uuid::Uuid::new_v4()));
        let store = Store::open(root.clone()).expect("store");
        let secrets = MemorySecretStore::default();
        // A saved chat profile with NO key yet.
        let profile = models::profiles::save_profile(
            &store,
            &secrets,
            &models::profiles::SaveProfileInput {
                label: "Typed key chat".to_string(),
                kind: models::profiles::KIND_CHAT.to_string(),
                base_url: server.base_url(),
                ..Default::default()
            },
        )
        .expect("save profile without key");
        assert!(!models::profiles::profile_has_key(&secrets, &profile.id));

        let result = connection_test_for(
            &store,
            &secrets,
            Some(&profile.id),
            Some("unsaved-test-key"),
            None,
            "",
            "",
        )
        .await
        .expect("test runs");

        assert!(result.ok, "message: {}", result.message);
        assert!(result.unfiltered, "no modality info anywhere: unfiltered");
        assert_eq!(result.listed_count, 5);
        let ids: Vec<&str> = result.models.iter().map(|m| m.model_id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "muse-ember-1.1",
                "muse-spark-1.3",
                "muse-wonder-1.0",
                "example-chat-model"
            ]
        );
        assert!(result
            .models
            .iter()
            .all(|m| m.source == "unreported" && !m.vision_capable));
        // The message count is the listed count, never a claim
        // that all listed models can see pictures.
        assert_eq!(
            result.message, "Connected. Listed 5; 4 look like chat models.",
            "{:?}",
            result.message
        );
        // The typed key reached the service for the model list…
        let auth = server.last_authorization().await.expect("models auth");
        assert_eq!(auth, "Bearer unsaved-test-key");
        // …but was not persisted: no saved key, and the credential
        // store has nothing under this profile's name.
        assert!(
            !models::profiles::profile_has_key(&secrets, &profile.id),
            "unsaved typed key must not be persisted by a test"
        );
        assert_eq!(
            secrets
                .get_secret(&models::profiles::secret_name(&profile.id))
                .expect("get secret"),
            None
        );
        // The fetched catalog is stored for the existing profile.
        let catalog = store.list_catalog(&profile.id).expect("catalog");
        assert_eq!(catalog.len(), result.models.len());
        assert!(catalog.iter().all(|m| m.source == "unreported"));

        // Generation flavour: capabilities-advertised models also
        // come back in the same test step, key still unsaved.
        let molly = MockMollyServer::start(MollyMode::WithModels).await;
        let gen = models::profiles::save_profile(
            &store,
            &secrets,
            &models::profiles::SaveProfileInput {
                label: "Typed key gen".to_string(),
                kind: models::profiles::KIND_GENERATION.to_string(),
                base_url: molly.base_url(),
                ..Default::default()
            },
        )
        .expect("save generation profile without key");
        let gen_result = connection_test_for(
            &store,
            &secrets,
            Some(&gen.id),
            Some("unsaved-gen-key"),
            None,
            "",
            "",
        )
        .await
        .expect("generation test runs");
        assert!(gen_result.ok, "message: {}", gen_result.message);
        assert_eq!(gen_result.models.len(), 2);
        assert_eq!(gen_result.listed_count, 2);
        assert!(
            gen_result.message.contains("2 models."),
            "{:?}",
            gen_result.message
        );
        assert!(
            !models::profiles::profile_has_key(&secrets, &gen.id),
            "unsaved typed key must not be persisted by a test"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Editing the address in the form and testing must not send
    /// the saved key to the new service, and must not replace the
    /// saved profile's catalog with the new service's models (the
    /// models still come back to the form). Testing the saved
    /// address itself reuses the saved key and persists the catalog.
    #[tokio::test]
    async fn test_with_edited_address_neither_sends_saved_key_nor_replaces_catalog() {
        use crate::secrets::MemorySecretStore;
        use crate::testsupport::{MockOpenAiServer, OpenAiMode};

        let server_a = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let server_b = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let root =
            std::env::temp_dir().join(format!("molly-test-edited-addr-{}", uuid::Uuid::new_v4()));
        let store = Store::open(root.clone()).expect("store");
        let secrets = MemorySecretStore::default();
        let profile = models::profiles::save_profile(
            &store,
            &secrets,
            &models::profiles::SaveProfileInput {
                label: "Saved service".to_string(),
                kind: models::profiles::KIND_CHAT.to_string(),
                base_url: server_a.base_url(),
                api_key: Some("saved-key-a".to_string()),
                ..Default::default()
            },
        )
        .expect("save profile");
        store
            .replace_catalog(
                &profile.id,
                vec![crate::store::CatalogModel {
                    profile_id: profile.id.clone(),
                    model_id: "saved-catalog-model".to_string(),
                    vision_capable: false,
                    source: "provider".to_string(),
                }],
            )
            .expect("seed catalog");

        // Edited address, blank key field: no saved key is sent,
        // the returned models are for the form only, and the saved
        // catalog is untouched.
        let edited = connection_test_for(
            &store,
            &secrets,
            Some(&profile.id),
            None,
            Some(&server_b.base_url()),
            "",
            "",
        )
        .await
        .expect("edited-address test runs");
        assert!(edited.ok, "message: {}", edited.message);
        assert!(!edited.models.is_empty(), "models still return to the form");
        assert_eq!(
            server_b.last_authorization().await,
            None,
            "the saved key must not be sent to the edited address"
        );
        let catalog = store.list_catalog(&profile.id).expect("catalog");
        assert_eq!(catalog.len(), 1);
        assert_eq!(catalog[0].model_id, "saved-catalog-model");

        // The saved address itself: the saved key is reused and the
        // fetched catalog replaces the saved one.
        let saved = connection_test_for(&store, &secrets, Some(&profile.id), None, None, "", "")
            .await
            .expect("saved-address test runs");
        assert!(saved.ok, "message: {}", saved.message);
        assert_eq!(
            server_a.last_authorization().await.as_deref(),
            Some("Bearer saved-key-a")
        );
        let catalog = store.list_catalog(&profile.id).expect("catalog");
        assert_eq!(catalog.len(), saved.models.len());
        assert!(catalog.iter().all(|m| m.model_id != "saved-catalog-model"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Filtered flavour: when the provider does report modalities,
    /// the test message counts (listed vs picture-capable) match
    /// the returned picker list exactly.
    #[tokio::test]
    async fn test_with_reported_modalities_counts_match_the_picker_list() {
        use crate::secrets::MemorySecretStore;
        use crate::testsupport::{MockOpenAiServer, OpenAiMode};

        let server = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let provider = OpenAiCompatibleProvider::new(&server.base_url(), "probe", None);
        let raw = provider.list_models().await.expect("list models");
        let selection = models::catalog_from_raw(raw.iter().map(|m| (m.id.as_str(), m.vision)));
        assert!(!selection.unfiltered);
        assert_eq!(selection.listed_count, 3);
        // vision-a (reported) + gpt-4o (known list); text-only-b out.
        assert_eq!(selection.candidates.len(), 2);

        let root =
            std::env::temp_dir().join(format!("molly-test-filtered-{}", uuid::Uuid::new_v4()));
        let store = Store::open(root.clone()).expect("store");
        let secrets = MemorySecretStore::default();
        let result = connection_test_for(
            &store,
            &secrets,
            None,
            Some("typed-key"),
            Some(&server.base_url()),
            models::profiles::KIND_CHAT,
            models::profiles::ADAPTER_PROTOCOL,
        )
        .await
        .expect("unsaved-form test runs without a profile");
        assert!(result.ok, "message: {}", result.message);
        assert!(!result.unfiltered);
        assert_eq!(result.listed_count, 3);
        assert_eq!(result.models.len(), 2);
        assert_eq!(
            result.message, "Connected. Listed 3; 2 support image input.",
            "{:?}",
            result.message
        );
        assert!(store.list_profiles().expect("profiles").is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Milestone 1 acceptance: create a workspace, run `generate`
    /// through the job engine and registry, close and reopen the store
    /// from disk, see the same assets/versions, export to a temporary
    /// Downloads folder, re-read and validate the exported file, and
    /// confirm a second export does not overwrite the first.
    #[tokio::test]
    async fn acceptance_workspace_generate_reopen_export() {
        let root = std::env::temp_dir().join(format!("molly-m1-acc-{}", uuid::Uuid::new_v4()));
        let downloads = std::env::temp_dir().join(format!("molly-m1-dl-{}", uuid::Uuid::new_v4()));

        let (workspace_id, version_id, blob_hash) = {
            let store = Store::open(root.clone()).expect("open store");
            let workspace = store.create_workspace("Acceptance").expect("workspace");
            let engine = JobEngine::new(
                store.clone(),
                StdArc::new(FakeClock::new(42_000)) as StdArc<dyn Clock>,
            );
            let registry = tools::builtin_registry(store.clone()).expect("registry");
            let outcome = tools::run_generate(
                &store,
                &engine,
                &registry,
                &workspace.id,
                "a brass key",
                Some("Key"),
            )
            .await
            .expect("run generate");
            let version = outcome.version.expect("generated version");
            assert_eq!(outcome.job.status.as_str(), "succeeded");
            (
                workspace.id.clone(),
                version.id.clone(),
                version.blob_hash.clone(),
            )
            // store, engine and registry drop here: the store closes.
        };

        // Reopen from disk and verify everything persisted.
        let store = Store::open(root.clone()).expect("reopen store");
        let bundles = store
            .list_assets_with_versions(&workspace_id)
            .expect("list after reopen");
        assert_eq!(bundles.len(), 1);
        assert_eq!(bundles[0].asset.name, "Key");
        assert_eq!(bundles[0].versions.len(), 1);
        let persisted = &bundles[0].versions[0];
        assert_eq!(persisted.id, version_id);
        assert_eq!(persisted.blob_hash, blob_hash);
        assert_eq!(persisted.traits.triangle_count, 12);

        // Export twice into the temporary Downloads folder.
        let first = tools::export::export_version(&store, &version_id, Some(downloads.clone()))
            .expect("first export");
        let first_path = PathBuf::from(&first.path);
        let first_bytes = std::fs::read(&first_path).expect("read first export");
        assert_eq!(store::hash_bytes(&first_bytes), blob_hash);
        let traits = crate::inspector::inspect_glb_bytes(&first_bytes).expect("inspect export");
        assert_eq!(traits.triangle_count, persisted.traits.triangle_count);

        let second = tools::export::export_version(&store, &version_id, Some(downloads.clone()))
            .expect("second export");
        let second_path = PathBuf::from(&second.path);
        assert_ne!(first_path, second_path, "second export must not overwrite");
        assert_eq!(
            std::fs::read(&first_path).expect("reread first"),
            first_bytes,
            "first export must be byte-identical afterwards"
        );
        assert_eq!(store.list_exports(&version_id).expect("exports").len(), 2);

        drop(store);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&downloads);
    }

    /// Manual screenshot/performance seed (not a CI test): builds a
    /// workspace at `$MOLLY_HOME` holding one asset whose newest
    /// version is the GLB at `$MOLLY_SEED_GLB` (the generated
    /// 1M-triangle fixture), so the app can be launched against it
    /// with `MOLLY_HOME` set and the podium measured. Ignored by
    /// default; run with `--ignored` and both env vars set.
    #[test]
    #[ignore = "manual seed: needs MOLLY_HOME and MOLLY_SEED_GLB"]
    fn seed_large_model_workspace() {
        let home = std::env::var("MOLLY_HOME").expect("MOLLY_HOME must be set");
        let glb_path = std::env::var("MOLLY_SEED_GLB").expect("MOLLY_SEED_GLB must be set");
        let big_bytes = std::fs::read(&glb_path).expect("read seed GLB");
        let store = Store::open(PathBuf::from(&home)).expect("open seed store");
        let workspace = store
            .create_workspace("Large model measure")
            .expect("seed workspace");
        let asset = store
            .create_asset(&workspace.id, "Large test model")
            .expect("seed asset");
        let make_version = |bytes: &[u8], parent: Option<String>, now: i64| {
            let hash = store.store_blob(bytes).expect("store seed blob");
            store
                .create_version(store::NewVersion {
                    id: uuid::Uuid::new_v4().to_string(),
                    asset_id: asset.id.clone(),
                    workspace_id: workspace.id.clone(),
                    parent_version_id: parent,
                    blob_hash: hash,
                    kind: "glb".to_string(),
                    mime: "model/gltf-binary".to_string(),
                    tool_id: "generate".to_string(),
                    job_id: None,
                    params_json: "{}".to_string(),
                    traits: crate::inspector::inspect_glb_bytes(bytes).expect("inspect seed"),
                    byte_len: bytes.len() as i64,
                    created_at_ms: now,
                })
                .expect("create seed version")
        };
        let first = make_version(&tools::stub::build_cube_glb(1.0), None, 1_000);
        let big = make_version(&big_bytes, Some(first.id.clone()), 2_000);
        assert_eq!(big.version_number, 2);
        eprintln!(
            "seeded workspace {} asset {} v2 triangles {}",
            workspace.id, asset.id, big.traits.triangle_count
        );
    }

    /// Manual showcase seed (not a CI test): builds a store at
    /// `$MOLLY_HOME` holding a chest workspace (messages, brief,
    /// reference-image card with two versions, a two-version GLB
    /// asset and one still-pending job), a second robot workspace,
    /// and saved chat/image/model profiles, so the rebuilt UI can
    /// be screenshotted against real stored data. The GLB and PNG
    /// bytes come from `$MOLLY_SEED_GLB` / `$MOLLY_SEED_IMAGE_V1` /
    /// `$MOLLY_SEED_IMAGE_V2`. Run with `--ignored` and env vars set.
    #[test]
    #[ignore = "manual seed: needs MOLLY_HOME, MOLLY_SEED_GLB and seed images"]
    fn seed_m5b_showcase() {
        let home = std::env::var("MOLLY_HOME").expect("MOLLY_HOME must be set");
        let glb_path = std::env::var("MOLLY_SEED_GLB").expect("MOLLY_SEED_GLB must be set");
        let img_v1 = std::env::var("MOLLY_SEED_IMAGE_V1").expect("MOLLY_SEED_IMAGE_V1 must be set");
        let img_v2 = std::env::var("MOLLY_SEED_IMAGE_V2").expect("MOLLY_SEED_IMAGE_V2 must be set");
        let glb_bytes = std::fs::read(&glb_path).expect("read seed GLB");
        let png1 = std::fs::read(&img_v1).expect("read seed image v1");
        let png2 = std::fs::read(&img_v2).expect("read seed image v2");
        let store = Store::open(PathBuf::from(&home)).expect("open seed store");
        let now = crate::clock::system_now_ms();

        let chest_ws = store.create_workspace("Worn treasure chest").expect("ws");
        store
            .insert_message(
                &chest_ws.id,
                "user",
                "Yes, the lid should move independently",
            )
            .expect("user message");
        store
            .insert_message(
                &chest_ws.id,
                "assistant",
                "Got it. A lid that opens on its own hinge, worn wood, iron bands, \
                 a brass lock, light enough for a phone. Here is what I will build. \
                 Tell me if anything is off before I start.",
            )
            .expect("assistant message");
        let brief = agents::brief::Brief {
            title: "Worn treasure chest".to_string(),
            intended_use: "Mobile game prop".to_string(),
            must_haves: vec!["Lid opens on a hinge".to_string()],
            preferences: vec!["Light enough for a phone".to_string()],
            style: "Worn wood, iron bands, brass lock".to_string(),
            materials: vec!["wood".to_string(), "iron".to_string(), "brass".to_string()],
            polygon_target: None,
        };
        agents::brief::save_brief(&store, &chest_ws.id, &brief).expect("save brief");

        // Reference picture card with two image versions.
        let img_asset = store
            .create_asset(&chest_ws.id, "Reference picture")
            .expect("image asset");
        let make_image = |bytes: &[u8], parent: Option<String>, created: i64| {
            let hash = store.store_blob(bytes).expect("store image blob");
            store
                .create_version(store::NewVersion {
                    id: uuid::Uuid::new_v4().to_string(),
                    asset_id: img_asset.id.clone(),
                    workspace_id: chest_ws.id.clone(),
                    parent_version_id: parent,
                    blob_hash: hash,
                    kind: "image".to_string(),
                    mime: "image/png".to_string(),
                    tool_id: "reference_image".to_string(),
                    job_id: None,
                    params_json: "{}".to_string(),
                    traits: Default::default(),
                    byte_len: bytes.len() as i64,
                    created_at_ms: created,
                })
                .expect("image version")
        };
        let iv1 = make_image(&png1, None, now - 3_000);
        let iv2 = make_image(&png2, Some(iv1.id.clone()), now - 2_000);
        store
            .upsert_image_card(&ImageCard {
                id: uuid::Uuid::new_v4().to_string(),
                workspace_id: chest_ws.id.clone(),
                asset_id: Some(img_asset.id.clone()),
                version_id: Some(iv2.id.clone()),
                state: "ready".to_string(),
                stage: "Reference image ready".to_string(),
                progress_percent: None,
                prompt: "Worn wooden treasure chest with iron bands".to_string(),
                error: None,
                created_at_ms: now - 3_000,
                updated_at_ms: now - 2_000,
            })
            .expect("image card");

        // Two-version GLB asset (stub cube first, chest second).
        let asset = store
            .create_asset(&chest_ws.id, "Worn treasure chest")
            .expect("asset");
        let make_glb = |bytes: &[u8], parent: Option<String>, created: i64| {
            let hash = store.store_blob(bytes).expect("store glb blob");
            store
                .create_version(store::NewVersion {
                    id: uuid::Uuid::new_v4().to_string(),
                    asset_id: asset.id.clone(),
                    workspace_id: chest_ws.id.clone(),
                    parent_version_id: parent,
                    blob_hash: hash,
                    kind: "glb".to_string(),
                    mime: "model/gltf-binary".to_string(),
                    tool_id: "generate".to_string(),
                    job_id: None,
                    params_json: "{}".to_string(),
                    traits: crate::inspector::inspect_glb_bytes(bytes).expect("inspect seed"),
                    byte_len: bytes.len() as i64,
                    created_at_ms: created,
                })
                .expect("glb version")
        };
        let gv1 = make_glb(&tools::stub::build_cube_glb(1.0), None, now - 3_000);
        let _gv2 = make_glb(&glb_bytes, Some(gv1.id.clone()), now - 2_000);

        // One still-pending job, shown as a running job card.
        store
            .insert_job(store::JobRow {
                id: uuid::Uuid::new_v4().to_string(),
                workspace_id: chest_ws.id.clone(),
                tool_id: "generate".to_string(),
                status: "pending".to_string(),
                lease_token: None,
                lease_expires_at: None,
                input_version_id: None,
                result_version_id: None,
                submission_unknown: false,
                external_job_id: None,
                attempt: 1,
                max_attempts: 3,
                next_retry_at: None,
                last_error: None,
                params_json: "{}".to_string(),
                created_at_ms: now - 1_000,
                updated_at_ms: now - 1_000,
                revision: 0,
            })
            .expect("pending job");

        // A second workspace with one asset, for the sidebar/Gallery.
        let robot_ws = store.create_workspace("Homepage robot").expect("robot ws");
        let robot_asset = store
            .create_asset(&robot_ws.id, "Homepage robot")
            .expect("robot asset");
        let hash = store
            .store_blob(&tools::stub::build_cube_glb(0.7))
            .expect("robot blob");
        store
            .create_version(store::NewVersion {
                id: uuid::Uuid::new_v4().to_string(),
                asset_id: robot_asset.id.clone(),
                workspace_id: robot_ws.id.clone(),
                parent_version_id: None,
                blob_hash: hash,
                kind: "glb".to_string(),
                mime: "model/gltf-binary".to_string(),
                tool_id: "generate".to_string(),
                job_id: None,
                params_json: "{}".to_string(),
                traits: crate::inspector::inspect_glb_bytes(&tools::stub::build_cube_glb(0.7))
                    .expect("inspect robot"),
                byte_len: tools::stub::build_cube_glb(0.7).len() as i64,
                created_at_ms: now - 5_000,
            })
            .expect("robot version");

        // Saved profiles for Settings -> Models and the composer menu.
        let save = |label: &str,
                    kind: &str,
                    base_url: &str,
                    model: Option<&str>,
                    adapter: &str,
                    options_json: &str| {
            store
                .upsert_profile(ConnectionProfile {
                    id: uuid::Uuid::new_v4().to_string(),
                    label: label.to_string(),
                    kind: kind.to_string(),
                    base_url: base_url.to_string(),
                    model_id: model.map(str::to_string),
                    adapter: adapter.to_string(),
                    options_json: options_json.to_string(),
                    created_at_ms: now,
                    updated_at_ms: now,
                })
                .expect("profile")
        };
        let chat = save(
            "Local chat model",
            "chat",
            "http://localhost:1234/v1",
            Some("local-vision-model"),
            "protocol",
            "",
        );
        store
            .upsert_catalog_model(CatalogModel {
                profile_id: chat.id.clone(),
                model_id: "local-vision-model".to_string(),
                vision_capable: true,
                source: "manual".to_string(),
            })
            .expect("catalog 1");
        store
            .upsert_catalog_model(CatalogModel {
                profile_id: chat.id.clone(),
                model_id: "local-vision-mini".to_string(),
                vision_capable: true,
                source: "manual".to_string(),
            })
            .expect("catalog 2");
        save(
            "Picture service",
            "generation",
            "http://localhost:8000",
            Some("picture-model"),
            "protocol",
            "{\"role\":\"image\"}",
        );
        save(
            "Model service",
            "generation",
            "http://localhost:8000",
            Some("model-generator"),
            "protocol",
            "{\"role\":\"model\"}",
        );
        eprintln!("seeded showcase workspace {}", chest_ws.id);
    }

    /// Manual end-to-end seed (not a CI test): points the three
    /// connection cards at the local mock stack
    /// (`scripts/mock_openai_server.py` and `deploy/reference_server.py`
    /// with `MOLLY_DEMO_CUBE=1`) so the real app can run the whole
    /// workflow without any live service or API key. Ignored by
    /// default; run with `--ignored` and the env vars set (see
    /// `scripts/run-mock-e2e.ps1`).
    #[test]
    #[ignore = "manual seed: needs MOLLY_HOME, MOLLY_MOCK_OPENAI_URL and MOLLY_MOCK_3D_URL"]
    fn seed_mock_stack_profiles() {
        let home = std::env::var("MOLLY_HOME").expect("MOLLY_HOME must be set");
        let openai_url =
            std::env::var("MOLLY_MOCK_OPENAI_URL").expect("MOLLY_MOCK_OPENAI_URL must be set");
        let three_d_url =
            std::env::var("MOLLY_MOCK_3D_URL").expect("MOLLY_MOCK_3D_URL must be set");
        let store = Store::open(PathBuf::from(&home)).expect("open seed store");
        let now = crate::clock::system_now_ms();
        let save = |label: &str,
                    kind: &str,
                    base_url: &str,
                    model: Option<&str>,
                    adapter: &str,
                    options_json: &str| {
            store
                .upsert_profile(ConnectionProfile {
                    id: uuid::Uuid::new_v4().to_string(),
                    label: label.to_string(),
                    kind: kind.to_string(),
                    base_url: base_url.to_string(),
                    model_id: model.map(str::to_string),
                    adapter: adapter.to_string(),
                    options_json: options_json.to_string(),
                    created_at_ms: now,
                    updated_at_ms: now,
                })
                .expect("profile")
        };
        let chat = save(
            "Mock chat",
            "chat",
            &openai_url,
            Some("vision-a"),
            "protocol",
            "{\"connectionType\":\"openai-compatible\"}",
        );
        store
            .upsert_catalog_model(CatalogModel {
                profile_id: chat.id.clone(),
                model_id: "vision-a".to_string(),
                vision_capable: true,
                source: "manual".to_string(),
            })
            .expect("chat catalog");
        save(
            "Mock pictures",
            "generation",
            &openai_url,
            Some("muse-image-1.0"),
            "openai",
            "{\"role\":\"image\",\"connectionType\":\"openai\"}",
        );
        save(
            "Mock 3D",
            "generation",
            &three_d_url,
            Some("demo-cube"),
            "protocol",
            "{\"role\":\"model\",\"connectionType\":\"protocol\"}",
        );
        eprintln!(
            "seeded mock-stack profiles at {} (chat+pictures {openai_url}, 3D {three_d_url})",
            home
        );
    }
}
