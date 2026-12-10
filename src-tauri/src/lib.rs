//! Molly core entry point (Milestone 0 spike).
//!
//! Thin Tauri command layer over three module seams:
//! `agents::chat_stream` (token streaming), `render::glb` (GLB loading and
//! inspection) and `render::offscreen` (wgpu PNG renders). Milestone 1
//! replaces this spike wiring with the store, job engine and tool registry.

pub mod agents;
pub mod platform;
pub mod render;

use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::Serialize;
use tauri::ipc::Channel;
use tokio::sync::mpsc;

use agents::chat_stream::{ChatMessage, ChatStreamProvider, FakeChatProvider};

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
    // Debug builds keep a console, so measurement runs can scrape stdout.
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
    // Repo layout: <root>/src-tauri is the crate, <root>/generated holds the
    // big generated fixture (git-ignored). Dev and debug builds run from
    // this checkout, so the manifest dir anchors the path reliably.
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

/// Measurement breadcrumb from the UI (viewer FPS etc.) to stdout, so the
/// measurement script can scrape `M0_MEASURE` lines from a debug build.
/// Spike-only instrumentation; remove with the rest of the spike wiring.
#[tauri::command]
fn spike_measure(label: String, value: f64, triangles: Option<u32>) {
    match triangles {
        Some(n) => eprintln!("M0_MEASURE {}={} triangles={}", label, value, n),
        None => eprintln!("M0_MEASURE {}={}", label, value),
    }
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            chat_stream,
            inspect_glb,
            test_glb_path,
            render_offscreen,
            spike_measure
        ])
        .run(tauri::generate_context!())
        .expect("error while running Molly");
}
