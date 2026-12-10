//! Molly core entry point.
//!
//! Tauri command layer over the foundation modules: `clock` (time
//! seam), `store` (SQLite + blobs), `secrets` (credential store),
//! `jobs` (durable job engine with leases), `tools` (tool registry,
//! `generate` and `export`), `inspector` (GLB traits, Architecture
//! section 6.1), `render` (Milestone 0 GLB loader + offscreen renderer)
//! and `platform` (Windows-specific calls) plus the Milestone 0
//! `agents::chat_stream` spike provider, kept for compatibility.

pub mod agents;
pub mod clock;
pub mod inspector;
pub mod jobs;
pub mod platform;
pub mod render;
pub mod secrets;
pub mod store;
pub mod tools;

use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::Serialize;
use tauri::ipc::Channel;
use tauri::Manager;
use tokio::sync::mpsc;

use agents::chat_stream::{ChatMessage, ChatStreamProvider, FakeChatProvider};
use jobs::JobEngine;
use store::{Asset, AssetVersion, AssetWithVersions, ExportRecord, Store, Workspace};
use tools::Registry;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatStreamEvent {
    pub token: String,
    pub first_token_ms: Option<u64>,
    pub elapsed_ms: u64,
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
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerateOutcome {
    pub job: JobDto,
    pub asset: Asset,
    pub version: AssetVersion,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportOutcome {
    pub record: ExportRecord,
    pub file_name: String,
}

/// Application state shared by commands: one store (single writer
/// thread inside), the built-in tool registry, and the job engine.
#[derive(Clone)]
struct AppState {
    store: Store,
    registry: Registry,
    engine: JobEngine,
}

const RENDER_WIDTH: u32 = 512;
const RENDER_HEIGHT: u32 = 512;

/// Streams one chat reply from the Rust core to the UI, token by token,
/// through a Tauri channel. The provider is behind
/// [`ChatStreamProvider`]; Milestone 2 swaps the fake for a real
/// OpenAI-compatible streaming provider without touching this command.
#[tauri::command]
async fn chat_stream(
    prompt: String,
    on_token: Channel<ChatStreamEvent>,
) -> Result<ChatStreamResult, String> {
    let started = Instant::now();
    let provider = FakeChatProvider::default();
    let messages = vec![ChatMessage::user(&prompt)];

    let (tx, mut rx) = mpsc::channel::<String>(32);
    let provider_task = tokio::spawn(async move { provider.stream_reply(&messages, tx).await });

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
        });
    }

    provider_task
        .await
        .map_err(|e| format!("chat provider task failed: {e}"))??;

    let total_ms = started.elapsed().as_millis() as u64;
    let first = first_token_ms.unwrap_or(total_ms);
    eprintln!(
        "M0_MEASURE chat_first_token_ms={} chat_total_ms={} chat_tokens={}",
        first, total_ms, token_count
    );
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

/// Runs the `generate` tool (Milestone 1 stub backend) as a durable job
/// and returns the new asset and version with inspected traits.
#[tauri::command]
async fn run_generate(
    state: tauri::State<'_, AppState>,
    workspace_id: String,
    prompt: String,
    name: Option<String>,
) -> Result<GenerateOutcome, String> {
    let store = state.store.clone();
    let engine = state.engine.clone();
    let registry = state.registry.clone();
    tauri::async_runtime::spawn_blocking(move || {
        tools::run_generate(
            &store,
            &engine,
            &registry,
            &workspace_id,
            &prompt,
            name.as_deref(),
        )
        .map(|outcome| -> std::result::Result<GenerateOutcome, String> {
            let asset = outcome
                .asset
                .ok_or_else(|| "generate did not report its asset".to_string())?;
            let version = outcome
                .version
                .ok_or_else(|| "generate did not produce a new version".to_string())?;
            Ok(GenerateOutcome {
                job: JobDto::from(&outcome.job),
                asset,
                version,
            })
        })
        .map_err(|e| e.to_string())?
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Exports the chosen asset version. This command is the only export
/// path, and it runs only when the user clicks Export in the UI.
#[tauri::command]
async fn export_asset_version(
    state: tauri::State<'_, AppState>,
    version_id: String,
) -> Result<ExportOutcome, String> {
    let store = state.store.clone();
    let engine = state.engine.clone();
    let registry = state.registry.clone();
    tauri::async_runtime::spawn_blocking(move || {
        // Go through the job engine and the registered export tool so
        // the export is a durable, recorded job like every other tool.
        let version = store
            .get_version(&version_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("asset version {version_id} not found"))?;
        let outcome = tools::run_tool_job(
            &store,
            &engine,
            &registry,
            &tools::RunJobRequest {
                workspace_id: version.workspace_id.clone(),
                tool_id: "export".to_string(),
                params: serde_json::json!({}),
                input_version_id: Some(version_id.clone()),
                asset_id: None,
                asset_name: None,
                lease_ms: 300_000,
            },
        )
        .map_err(|e| e.to_string())?;
        let exported = outcome
            .exported_path
            .ok_or_else(|| "the export did not produce a file".to_string())?;
        let file_name = exported
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let records = store.list_exports(&version_id).map_err(|e| e.to_string())?;
        let record = records
            .into_iter()
            .rev()
            .find(|r| r.path == exported.to_string_lossy())
            .ok_or_else(|| "the export was not recorded".to_string())?;
        Ok(ExportOutcome { record, file_name })
    })
    .await
    .map_err(|e| e.to_string())?
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let store = Store::open_default().expect("could not open Molly's local store");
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
            app.manage(AppState {
                store,
                registry,
                engine,
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            chat_stream,
            inspect_glb,
            test_glb_path,
            render_offscreen,
            spike_measure,
            list_workspaces,
            create_workspace,
            list_assets,
            run_generate,
            export_asset_version
        ])
        .run(tauri::generate_context!())
        .expect("error while running Molly");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::{Clock, FakeClock};
    use std::sync::Arc as StdArc;

    /// Milestone 1 acceptance: create a workspace, run `generate`
    /// through the job engine and registry, close and reopen the store
    /// from disk, see the same assets/versions, export to a temporary
    /// Downloads folder, re-read and validate the exported file, and
    /// confirm a second export does not overwrite the first.
    #[test]
    fn acceptance_workspace_generate_reopen_export() {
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
}
