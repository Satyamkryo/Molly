//! "Show in folder" for a finished export (Architecture 10.3).
//!
//! The argument construction is a pure function so it can be unit
//! tested without opening Explorer. The spawn itself validates the
//! path first: it must be absolute, exist, and be a file — the UI
//! can only ever ask Explorer to select an exported file, nothing
//! else.

use std::path::{Path, PathBuf};

/// Builds the Explorer invocation that opens the folder with `path`
/// selected: `explorer.exe /select,<path>`.
pub fn show_in_folder_args(path: &Path) -> (String, Vec<String>) {
    (
        "explorer.exe".to_string(),
        vec![format!("/select,{}", path.display())],
    )
}

/// Checks a candidate path is an existing absolute file path.
pub fn validate_show_in_folder_path(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err(format!(
            "that file path is not absolute: {}",
            path.display()
        ));
    }
    if !path.is_file() {
        return Err(format!(
            "that exported file no longer exists: {}",
            path.display()
        ));
    }
    Ok(path.to_path_buf())
}

/// Opens Explorer with the exported file selected.
pub fn show_in_folder(path: &Path) -> Result<(), String> {
    let path = validate_show_in_folder_path(path)?;
    #[cfg(windows)]
    {
        let (program, args) = show_in_folder_args(&path);
        std::process::Command::new(program)
            .args(&args)
            .spawn()
            .map_err(|e| format!("could not open the folder: {e}"))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err("opening the folder is only available on Windows".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explorer_args_select_the_exact_file() {
        let path = PathBuf::from(r"C:\Users\sam\Downloads\Wooden-Chest-v2.glb");
        let (program, args) = show_in_folder_args(&path);
        assert_eq!(program, "explorer.exe");
        assert_eq!(
            args,
            vec![r"/select,C:\Users\sam\Downloads\Wooden-Chest-v2.glb".to_string()]
        );
    }

    #[test]
    fn explorer_args_keep_paths_with_spaces_as_one_argument() {
        let path = PathBuf::from(r"C:\Users\sam Smith\My Downloads\chest.glb");
        let (_program, args) = show_in_folder_args(&path);
        assert_eq!(args.len(), 1);
        assert_eq!(
            args[0],
            r"/select,C:\Users\sam Smith\My Downloads\chest.glb"
        );
    }

    #[test]
    fn relative_and_missing_paths_are_rejected() {
        assert!(validate_show_in_folder_path(Path::new("chest.glb")).is_err());
        let missing =
            std::env::temp_dir().join(format!("molly-missing-export-{}.glb", uuid::Uuid::new_v4()));
        assert!(validate_show_in_folder_path(&missing).is_err());
    }

    #[test]
    fn existing_file_passes_validation() {
        let file =
            std::env::temp_dir().join(format!("molly-showtest-{}.glb", uuid::Uuid::new_v4()));
        std::fs::write(&file, b"glTF").expect("write temp file");
        assert_eq!(validate_show_in_folder_path(&file).expect("valid"), file);
        let _ = std::fs::remove_file(&file);
    }
}
