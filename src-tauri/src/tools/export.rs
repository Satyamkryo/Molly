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
use crate::inspector::{inspect_glb_bytes, AssetTraits};
use crate::platform::downloads::downloads_folder;
use crate::store::{hash_bytes, ExportRecord, Store};

/// Store key for the user-chosen export folder (Architecture 10.3:
/// Downloads by default, with a setting to change it).
pub const EXPORT_DIR_SETTING: &str = "export_dir";

/// Resolves where exports go from already-gathered candidates, in
/// precedence order: explicit argument, then the stored setting,
/// then the `MOLLY_EXPORT_DIR` value, then the system's Downloads
/// folder from the known-folder lookup. Pure so the precedence can
/// be unit tested.
/// Absolutizes a chosen export directory against the current
/// working directory (so the path written, recorded and returned
/// to the UI is absolute even for a relative `MOLLY_EXPORT_DIR`)
/// and rejects a path that already exists as a file.
fn absolutize_export_dir(candidate: &Path) -> std::result::Result<PathBuf, String> {
    let absolute = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("could not find the current folder: {e}"))?
            .join(candidate)
    };
    if absolute.is_file() {
        return Err(format!(
            "{} is a file, not a folder. Choose a folder for exports.",
            absolute.display()
        ));
    }
    Ok(absolute)
}

pub fn resolve_export_dir_with(
    explicit: Option<&Path>,
    setting: Option<&Path>,
    env_dir: Option<&str>,
) -> std::result::Result<PathBuf, String> {
    if let Some(dir) = explicit {
        return absolutize_export_dir(dir);
    }
    if let Some(dir) = setting {
        return absolutize_export_dir(dir);
    }
    if let Some(env_dir) = env_dir {
        if !env_dir.trim().is_empty() {
            return absolutize_export_dir(Path::new(env_dir.trim()));
        }
    }
    downloads_folder()
}

/// Resolves where exports go: explicit override first, then the
/// `MOLLY_EXPORT_DIR` environment setting, then the system's
/// Downloads folder.
pub fn resolve_export_dir(explicit: Option<&Path>) -> std::result::Result<PathBuf, String> {
    let env_dir = std::env::var("MOLLY_EXPORT_DIR").ok();
    resolve_export_dir_with(explicit, None, env_dir.as_deref())
}

/// The folder stored in the user's export-folder setting, if any.
pub fn stored_export_dir(store: &Store) -> Option<PathBuf> {
    match store.get_setting(EXPORT_DIR_SETTING) {
        Ok(Some(text)) if !text.trim().is_empty() => Some(PathBuf::from(text.trim())),
        _ => None,
    }
}

/// Validates bytes re-read from a written export file against the
/// version they came from (Architecture 10.3): the bytes must hash
/// to the source blob, match its length, parse as a GLB, and carry
/// the same inspector traits (triangle/vertex counts and texture,
/// UV, rig and named-part presence). A truncated or corrupted copy
/// fails here and the caller deletes the file.
pub fn validate_exported_bytes(
    written: &[u8],
    expected_hash: &str,
    expected_len: i64,
    expected: &AssetTraits,
) -> std::result::Result<(), String> {
    if expected_len >= 0 && written.len() as i64 != expected_len {
        return Err("the exported file is not the full size of the model it came from".to_string());
    }
    if hash_bytes(written) != expected_hash {
        return Err("the exported file does not match the model it came from".to_string());
    }
    let traits = inspect_glb_bytes(written)
        .map_err(|e| format!("the exported file could not be checked: {e}"))?;
    if traits.triangle_count != expected.triangle_count
        || traits.vertex_count != expected.vertex_count
        || traits.has_texture != expected.has_texture
        || traits.has_uv != expected.has_uv
        || traits.has_rig_or_skin != expected.has_rig_or_skin
        || traits.has_named_parts != expected.has_named_parts
    {
        return Err("the exported file's model does not match the selected version".to_string());
    }
    Ok(())
}

/// Resolves "download the exact original": the version id of the
/// first *delivered* version (lowest version number) of the same
/// asset — the untouched file the user was actually given, whatever
/// version is currently shown. A rejected earlier candidate was never
/// published, so it is never the original.
pub fn resolve_original_version_id(
    store: &Store,
    version_id: &str,
) -> std::result::Result<String, String> {
    let version = store
        .get_version(version_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("asset version {version_id} not found"))?;
    let mut versions = store
        .list_versions(&version.asset_id)
        .map_err(|e| e.to_string())?;
    versions.retain(|v| v.delivered);
    versions.sort_by_key(|v| v.version_number);
    versions
        .first()
        .map(|v| v.id.clone())
        .ok_or_else(|| "that model has no original version".to_string())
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

/// Final export file name for one collision attempt, truncated so
/// the component stays within the 255-character limit after the
/// extension and any `-{attempt}` collision suffix. The stem here
/// already carries any `-v{n}` version suffix, so it is reserved
/// first-class rather than appended after truncation.
pub fn export_file_name(stem: &str, ext: &str, attempt: u32) -> String {
    let suffix = if attempt == 0 {
        String::new()
    } else {
        format!("-{attempt}")
    };
    // A trailing `-v{n}` version suffix is part of the name, not
    // expendable stem text: reserve it first-class (with the
    // collision suffix and extension) and truncate only the base
    // name, so the exported filename always retains the complete
    // `-v12.glb`-style ending.
    let (base, version_suffix) = match stem.rfind("-v") {
        Some(pos)
            if pos > 0
                && !stem[pos + 2..].is_empty()
                && stem[pos + 2..].chars().all(|c| c.is_ascii_digit()) =>
        {
            (&stem[..pos], &stem[pos..])
        }
        _ => (stem, ""),
    };
    let reserved =
        suffix.chars().count() + version_suffix.chars().count() + 1 + ext.chars().count();
    let budget = 255usize.saturating_sub(reserved);
    let truncated: String = base.chars().take(budget).collect();
    format!("{truncated}{version_suffix}{suffix}.{ext}")
}

fn choose_and_create(
    dest_dir: &Path,
    stem: &str,
    ext: &str,
) -> std::result::Result<(PathBuf, std::fs::File), String> {
    for attempt in 0..10_000u32 {
        let file_name = export_file_name(stem, ext, attempt);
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
    if !version.delivered {
        return Err("that version was never delivered, so it can't be exported".to_string());
    }
    let asset = store
        .get_asset(&version.asset_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("asset {} not found", version.asset_id))?;
    let bytes = store
        .read_blob(&version.blob_hash)
        .map_err(|e| e.to_string())?;

    let env_dir = std::env::var("MOLLY_EXPORT_DIR").ok();
    let dest_dir = resolve_export_dir_with(
        dest_override.as_deref(),
        stored_export_dir(store).as_deref(),
        env_dir.as_deref(),
    )?;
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
        Err(e) => {
            // Same cleanup as a validation failure: this attempt's
            // file must not linger unrecorded.
            return Err(match std::fs::remove_file(&path) {
                Ok(()) => format!("could not re-read the exported file: {e}"),
                Err(cleanup) => format!(
                    "could not re-read the exported file: {e}; \
                     the copy at {} could not be removed: {cleanup}",
                    path.display()
                ),
            });
        }
    };
    if let Err(error) = validate_exported_bytes(
        &written,
        &version.blob_hash,
        version.byte_len,
        &version.traits,
    ) {
        let _ = std::fs::remove_file(&path);
        return Err(error);
    }

    // Recording is atomic (row + change-log in one transaction), so
    // a failure means no row was committed and this attempt's file
    // can be removed safely. If removal fails, report the saved
    // path so the file is never silently orphaned.
    let record = match store.record_export(version_id, &path, written.len() as i64) {
        Ok(record) => record,
        Err(e) => {
            return Err(match std::fs::remove_file(&path) {
                Ok(()) => e.to_string(),
                Err(cleanup) => format!(
                    "{e}; the exported file was saved at {} but could not \
                     be removed after the recording failure: {cleanup}",
                    path.display()
                ),
            });
        }
    };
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
    fn export_file_names_stay_within_255_chars() {
        let long_stem = "x".repeat(400);
        for attempt in [0u32, 1, 9, 99, 9999] {
            let name = export_file_name(&long_stem, "glb", attempt);
            assert!(
                name.chars().count() <= 255,
                "attempt {attempt}: {} chars",
                name.chars().count()
            );
            assert!(name.ends_with(".glb"), "name: {name}");
        }
        // Short names are untouched, collision suffix appended.
        assert_eq!(export_file_name("boat", "glb", 0), "boat.glb");
        assert_eq!(export_file_name("boat", "glb", 3), "boat-3.glb");
        // A version-suffixed stem keeps its complete suffix within
        // budget: only the base name is truncated.
        let versioned = format!("{}-v12", "y".repeat(300));
        let name = export_file_name(&versioned, "glb", 0);
        assert_eq!(name.chars().count(), 255);
        assert!(name.ends_with("-v12.glb"), "version suffix lost: {name}");
        let collided = export_file_name(&versioned, "glb", 3);
        assert!(collided.ends_with("-v12-3.glb"), "name: {collided}");
        assert!(collided.chars().count() <= 255);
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

    #[test]
    fn validation_catches_truncated_and_corrupted_copies() {
        let bytes = crate::tools::stub::build_cube_glb(1.0);
        let traits = inspect_glb_bytes(&bytes).expect("inspect source");
        let hash = hash_bytes(&bytes);

        // The intact copy passes.
        validate_exported_bytes(&bytes, &hash, bytes.len() as i64, &traits)
            .expect("intact copy validates");

        // Truncated copy: length and hash both fail.
        let truncated = &bytes[..bytes.len() / 2];
        let error = validate_exported_bytes(truncated, &hash, bytes.len() as i64, &traits)
            .expect_err("truncated copy must fail");
        assert!(error.contains("full size"), "truncated error: {error}");

        // One flipped byte: same size, hash no longer matches.
        let mut corrupted = bytes.clone();
        corrupted[bytes.len() - 1] ^= 0xFF;
        let error = validate_exported_bytes(&corrupted, &hash, bytes.len() as i64, &traits)
            .expect_err("corrupted copy must fail");
        assert!(error.contains("does not match"), "corrupted error: {error}");
    }

    #[test]
    fn validation_catches_trait_mismatch() {
        let bytes = crate::tools::stub::build_cube_glb(1.0);
        let mut wrong = inspect_glb_bytes(&bytes).expect("inspect source");
        wrong.has_texture = true;
        wrong.triangle_count += 12;
        let error =
            validate_exported_bytes(&bytes, &hash_bytes(&bytes), bytes.len() as i64, &wrong)
                .expect_err("trait mismatch must fail");
        assert!(error.contains("does not match"), "mismatch error: {error}");
    }

    #[test]
    fn export_dir_precedence_is_explicit_then_setting_then_env() {
        // Absolute on the platform under test: `C:\...` on Windows,
        // `/...` elsewhere (a drive-letter path is relative on Linux
        // and macOS, so it would be joined onto the working directory).
        let abs = |name: &str| {
            if cfg!(windows) {
                PathBuf::from(format!(r"C:\{name}"))
            } else {
                PathBuf::from(format!("/{name}"))
            }
        };
        let explicit = abs("explicit");
        let setting = abs("setting");
        let env = abs("env");
        let env_text = env.to_str().expect("utf-8 path");
        assert_eq!(
            resolve_export_dir_with(Some(&explicit), Some(&setting), Some(env_text))
                .expect("resolve"),
            explicit
        );
        assert_eq!(
            resolve_export_dir_with(None, Some(&setting), Some(env_text)).expect("resolve"),
            setting
        );
        assert_eq!(
            resolve_export_dir_with(None, None, Some(env_text)).expect("resolve"),
            env
        );
        // Blank env is ignored and falls through to Downloads —
        // compared with the platform lookup itself rather than a
        // literal "Downloads" suffix, so relocated/renamed
        // Downloads folders pass. Platforms without a Downloads
        // resolution error instead (handled separately).
        match crate::platform::downloads::downloads_folder() {
            Ok(expected) => {
                let resolved = resolve_export_dir_with(None, None, Some("  ")).expect("resolve");
                assert_eq!(resolved, expected);
            }
            Err(_) => {
                assert!(resolve_export_dir_with(None, None, Some("  ")).is_err());
            }
        }
    }

    #[tokio::test]
    async fn changed_export_dir_setting_redirects_exports() {
        let (store, engine, registry, workspace_id, root) = setup();
        let downloads = temp_downloads("setting");
        let generated = run_generate(
            &store,
            &engine,
            &registry,
            &workspace_id,
            "a small stool",
            Some("Stool"),
        )
        .await
        .expect("generate");
        let version = generated.version.expect("version");

        // No explicit folder: the stored setting wins.
        store
            .set_setting(EXPORT_DIR_SETTING, &downloads.to_string_lossy())
            .expect("set export dir");
        let record = export_version(&store, &version.id, None).expect("export via setting");
        let path = PathBuf::from(&record.path);
        assert!(
            path.starts_with(&downloads),
            "export went to {} not {}",
            path.display(),
            downloads.display()
        );
        assert!(path.exists());
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&downloads);
    }

    #[test]
    fn exact_original_resolves_to_first_version_and_hashes_match() {
        let (store, _engine, _registry, workspace_id, root) = setup();
        let asset = store.create_asset(&workspace_id, "Chest").expect("asset");
        let first_bytes = crate::tools::stub::build_cube_glb(1.0);
        let second_bytes = crate::tools::stub::build_cube_glb(1.25);
        let make_version = |bytes: &[u8], parent: Option<String>, now: i64| {
            let hash = store.store_blob(bytes).expect("store blob");
            store
                .create_version(crate::store::NewVersion {
                    id: uuid::Uuid::new_v4().to_string(),
                    asset_id: asset.id.clone(),
                    workspace_id: workspace_id.clone(),
                    parent_version_id: parent,
                    blob_hash: hash,
                    kind: "glb".to_string(),
                    mime: "model/gltf-binary".to_string(),
                    tool_id: "generate".to_string(),
                    job_id: None,
                    params_json: "{}".to_string(),
                    traits: inspect_glb_bytes(bytes).expect("inspect"),
                    byte_len: bytes.len() as i64,
                    created_at_ms: now,
                })
                .expect("create version")
        };
        let first = make_version(&first_bytes, None, 1_000);
        let second = make_version(&second_bytes, Some(first.id.clone()), 2_000);
        assert_eq!(first.version_number, 1);
        assert_eq!(second.version_number, 2);

        // Whichever version is selected, the exact original is v1.
        assert_eq!(
            resolve_original_version_id(&store, &second.id).expect("resolve original"),
            first.id
        );
        assert_eq!(
            resolve_original_version_id(&store, &first.id).expect("resolve original"),
            first.id
        );

        // Exporting the original yields the untouched v1 bytes.
        let downloads = temp_downloads("original");
        let record =
            export_version(&store, &first.id, Some(downloads.clone())).expect("export original");
        let written = std::fs::read(&record.path).expect("read export");
        assert_eq!(hash_bytes(&written), first.blob_hash);
        assert_eq!(written, first_bytes);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&downloads);
    }

    #[test]
    fn undelivered_candidates_are_never_the_original_or_exportable() {
        let (store, _engine, _registry, workspace_id, root) = setup();
        let asset = store.create_asset(&workspace_id, "Chest").expect("asset");
        let make_version = |bytes: &[u8], parent: Option<String>, job: Option<&str>, now: i64| {
            let hash = store.store_blob(bytes).expect("store blob");
            store
                .create_version(crate::store::NewVersion {
                    id: uuid::Uuid::new_v4().to_string(),
                    asset_id: asset.id.clone(),
                    workspace_id: workspace_id.clone(),
                    parent_version_id: parent,
                    blob_hash: hash,
                    kind: "glb".to_string(),
                    mime: "model/gltf-binary".to_string(),
                    tool_id: "generate".to_string(),
                    job_id: job.map(str::to_string),
                    params_json: "{}".to_string(),
                    traits: inspect_glb_bytes(bytes).expect("inspect"),
                    byte_len: bytes.len() as i64,
                    created_at_ms: now,
                })
                .expect("create version")
        };
        // v1 is a rejected candidate of a job that never delivered it;
        // v2 is the version the user was actually given.
        let rejected = make_version(
            &crate::tools::stub::build_cube_glb(1.0),
            None,
            Some("never-delivered"),
            1_000,
        );
        let delivered = make_version(
            &crate::tools::stub::build_cube_glb(1.25),
            Some(rejected.id.clone()),
            None,
            2_000,
        );
        assert!(!store.get_version(&rejected.id).unwrap().unwrap().delivered);
        assert_eq!(
            resolve_original_version_id(&store, &delivered.id).expect("resolve"),
            delivered.id,
            "the original is the first delivered version"
        );
        let downloads = temp_downloads("undelivered");
        let error = export_version(&store, &rejected.id, Some(downloads.clone()))
            .expect_err("a rejected candidate must not export");
        assert!(error.contains("never delivered"), "error: {error}");
        export_version(&store, &delivered.id, Some(downloads.clone())).expect("delivered exports");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&downloads);
    }
}
