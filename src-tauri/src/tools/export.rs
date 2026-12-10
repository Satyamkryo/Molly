//! The `export` built-in tool (Architecture section 10.3).
//!
//! Exports happen only when the user explicitly clicks Export (the
//! Tauri command is the only caller in the app). The file goes to the
//! Downloads folder found through the Windows known-folder API, unless
//! overridden by an explicit setting/`MOLLY_EXPORT_DIR`. Existing files
//! are never overwritten (a numbered suffix is added), the written file
//! is re-read and validated against the source blob, and the export is
//! recorded in the store.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use super::{Result, Tool, ToolContext, ToolError, ToolInput, ToolKind, ToolManifest, ToolOutput};
use crate::inspector::inspect_glb_bytes;
use crate::platform::downloads::downloads_folder;
use crate::store::{hash_bytes, ExportRecord, Store};

/// Resolves where exports go: explicit override first, then the
/// `MOLLY_EXPORT_DIR` setting, then the system's Downloads folder.
pub fn resolve_export_dir(explicit: Option<&Path>) -> std::result::Result<PathBuf, String> {
    if let Some(dir) = explicit {
        return Ok(dir.to_path_buf());
    }
    if let Ok(env_dir) = std::env::var("MOLLY_EXPORT_DIR") {
        if !env_dir.trim().is_empty() {
            return Ok(PathBuf::from(env_dir));
        }
    }
    downloads_folder()
}

/// Keeps `[A-Za-z0-9_-]` and turns everything else into `-`, collapsing
/// repeats and trimming the ends. Empty results become `molly-model`.
pub fn sanitize_stem(name: &str) -> String {
    let mut out = String::new();
    let mut last_was_dash = true; // also trims leading dashes
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
            last_was_dash = false;
        } else if !last_was_dash {
            out.push('-');
            last_was_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "molly-model".to_string()
    } else {
        out
    }
}

fn choose_and_create(
    dest_dir: &Path,
    stem: &str,
    ext: &str,
) -> std::result::Result<(PathBuf, std::fs::File), String> {
    for attempt in 0..10_000u32 {
        let file_name = if attempt == 0 {
            format!("{stem}.{ext}")
        } else {
            format!("{stem}-{attempt}.{ext}")
        };
        let candidate = dest_dir.join(&file_name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("could not create {}: {e}", candidate.display())),
        }
    }
    Err(format!(
        "could not find a free file name for {stem}.{ext} in {}",
        dest_dir.display()
    ))
}

/// Exports one asset version's blob to the export folder, validates the
/// written file by re-reading it, and records the export. Never
/// overwrites an existing file.
pub fn export_version(
    store: &Store,
    version_id: &str,
    dest_override: Option<PathBuf>,
) -> std::result::Result<ExportRecord, String> {
    let version = store
        .get_version(version_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("asset version {version_id} not found"))?;
    let asset = store
        .get_asset(&version.asset_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("asset {} not found", version.asset_id))?;
    let bytes = store
        .read_blob(&version.blob_hash)
        .map_err(|e| e.to_string())?;

    let dest_dir = resolve_export_dir(dest_override.as_deref())?;
    std::fs::create_dir_all(&dest_dir)
        .map_err(|e| format!("could not open {}: {e}", dest_dir.display()))?;

    let base = sanitize_stem(&asset.name);
    let stem = if version.version_number > 1 {
        format!("{base}-v{}", version.version_number)
    } else {
        base
    };
    let ext = if version.kind == "glb" {
        "glb".to_string()
    } else {
        sanitize_stem(&version.kind)
    };

    let (path, mut file) = choose_and_create(&dest_dir, &stem, &ext)?;
    if let Err(e) = file.write_all(&bytes) {
        let _ = std::fs::remove_file(&path);
        return Err(format!("could not write {}: {e}", path.display()));
    }
    drop(file);

    // Validate the file that actually landed on disk, not the source.
    let written = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) => return Err(format!("could not re-read the exported file: {e}")),
    };
    if hash_bytes(&written) != version.blob_hash {
        let _ = std::fs::remove_file(&path);
        return Err("the exported file does not match the model it came from".to_string());
    }
    match inspect_glb_bytes(&written) {
        Ok(traits) => {
            if traits.triangle_count != version.traits.triangle_count {
                let _ = std::fs::remove_file(&path);
                return Err(
                    "the exported file's model does not match the selected version".to_string(),
                );
            }
        }
        Err(e) => {
            let _ = std::fs::remove_file(&path);
            return Err(format!("the exported file could not be checked: {e}"));
        }
    }

    let record = store
        .record_export(version_id, &path, written.len() as i64)
        .map_err(|e| e.to_string())?;
    let _ = store.record_usage(
        Some(&version.workspace_id),
        None,
        Some("export"),
        "exported_bytes",
        written.len() as i64,
        "bytes",
    );
    Ok(record)
}

/// The `export` built-in tool. Runs only from the explicit Export
/// command path; nothing exports automatically.
pub struct ExportTool {
    store: Store,
    dest_override: Option<PathBuf>,
}

impl ExportTool {
    pub fn new(store: Store, dest_override: Option<PathBuf>) -> Self {
        ExportTool {
            store,
            dest_override,
        }
    }
}

#[async_trait::async_trait]
impl Tool for ExportTool {
    fn manifest(&self) -> ToolManifest {
        ToolManifest {
            id: "export".to_string(),
            label: "Export model".to_string(),
            user_summary: "Save a finished model as a file you can use elsewhere.".to_string(),
            internal: false,
            version: "1".to_string(),
            kind: ToolKind::Builtin,
            input_kind: Some("glb".to_string()),
            required_traits: vec!["mesh".to_string()],
            output_kind: None,
            output_traits: Vec::new(),
            cancellable: false,
        }
    }

    async fn run(&self, ctx: &ToolContext, input: &ToolInput) -> Result<ToolOutput> {
        if ctx.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        let version = input
            .version
            .as_ref()
            .ok_or_else(|| ToolError::Message("choose a model version to export".to_string()))?;
        let record = export_version(&self.store, &version.id, self.dest_override.clone())
            .map_err(ToolError::Message)?;
        Ok(ToolOutput {
            blob_bytes: None,
            blob_kind: "glb".to_string(),
            blob_mime: "model/gltf-binary".to_string(),
            exported_path: Some(PathBuf::from(record.path)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::{Clock, FakeClock};
    use crate::jobs::JobEngine;
    use crate::store::Store;
    use crate::tools::{builtin_registry, run_generate};
    use std::sync::Arc;

    fn setup() -> (Store, JobEngine, crate::tools::Registry, String, PathBuf) {
        let root = std::env::temp_dir().join(format!("molly-export-{}", uuid::Uuid::new_v4()));
        let store = Store::open(root.clone()).expect("open store");
        let workspace = store.create_workspace("Export").expect("workspace");
        let engine = JobEngine::new(
            store.clone(),
            Arc::new(FakeClock::new(5_000)) as Arc<dyn Clock>,
        );
        let registry = builtin_registry(store.clone()).expect("registry");
        (store, engine, registry, workspace.id, root)
    }

    fn temp_downloads(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("molly-downloads-{tag}-{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn sanitize_keeps_names_file_safe() {
        assert_eq!(sanitize_stem("Wooden Chest!"), "Wooden-Chest");
        assert_eq!(sanitize_stem("../../etc"), "etc");
        assert_eq!(sanitize_stem("   "), "molly-model");
        assert_eq!(sanitize_stem("my_model-2"), "my_model-2");
    }

    #[tokio::test]
    async fn export_validates_and_never_overwrites() {
        let (store, engine, registry, workspace_id, root) = setup();
        let downloads = temp_downloads("a");
        let outcome = run_generate(
            &store,
            &engine,
            &registry,
            &workspace_id,
            "a small boat",
            Some("Boat"),
        )
        .await
        .expect("generate");
        let version = outcome.version.expect("version");

        let first =
            export_version(&store, &version.id, Some(downloads.clone())).expect("first export");
        let first_path = PathBuf::from(&first.path);
        assert!(first_path.exists());
        let first_bytes = std::fs::read(&first_path).expect("read first");
        assert_eq!(hash_bytes(&first_bytes), version.blob_hash);

        // The second export picks a suffixed name instead of overwriting.
        let second =
            export_version(&store, &version.id, Some(downloads.clone())).expect("second export");
        let second_path = PathBuf::from(&second.path);
        assert_ne!(first_path, second_path);
        assert_eq!(std::fs::read(&first_path).expect("reread"), first_bytes);

        let exports = store.list_exports(&version.id).expect("list exports");
        assert_eq!(exports.len(), 2);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&downloads);
    }

    #[tokio::test]
    async fn export_through_job_engine_records_outcome() {
        let (store, engine, registry, workspace_id, root) = setup();
        let downloads = temp_downloads("b");
        // Export tool configured with an explicit folder via a fresh
        // registry, as the app would with its setting.
        let mut registry2 = crate::tools::Registry::new();
        registry2
            .register(Arc::new(ExportTool::new(
                store.clone(),
                Some(downloads.clone()),
            )))
            .expect("register export");
        let generated = run_generate(
            &store,
            &engine,
            &registry,
            &workspace_id,
            "a tall lamp",
            Some("Lamp"),
        )
        .await
        .expect("generate");
        let version = generated.version.expect("version");
        let outcome = crate::tools::run_tool_job(
            &store,
            &engine,
            &registry2,
            &crate::tools::RunJobRequest {
                workspace_id: workspace_id.clone(),
                tool_id: "export".to_string(),
                params: serde_json::json!({}),
                input_version_id: Some(version.id.clone()),
                asset_id: None,
                asset_name: None,
                lease_ms: 60_000,
                cancel_flag: None,
                cancel_registry: None,
            },
        )
        .await
        .expect("run export tool");
        assert!(outcome.exported_path.expect("exported").exists());
        assert_eq!(outcome.job.status.as_str(), "succeeded");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&downloads);
    }
}
