//! Downloads-folder lookup through the Windows known-folder API.
//!
//! Users can move their Downloads folder, so the path is never assumed
//! from `%USERPROFILE%`. Callers may override the result with an explicit
//! setting or the `MOLLY_EXPORT_DIR` environment variable (resolved by
//! the export tool, not here).

use std::path::PathBuf;

/// The user's Downloads folder, resolved through the operating system.
pub fn downloads_folder() -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        windows_downloads_folder()
    }
    #[cfg(not(windows))]
    {
        Err("Downloads folder lookup is only implemented on Windows".to_string())
    }
}

#[cfg(windows)]
fn windows_downloads_folder() -> Result<PathBuf, String> {
    use std::ptr;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{FOLDERID_Downloads, SHGetKnownFolderPath};
    use windows_sys::core::PWSTR;

    let mut path_ptr: PWSTR = ptr::null_mut();
    let hr = unsafe {
        SHGetKnownFolderPath(
            &FOLDERID_Downloads,
            0,
            ptr::null_mut(),
            &mut path_ptr,
        )
    };
    if hr < 0 {
        return Err(format!(
            "could not locate the Downloads folder (HRESULT {hr:#010x})"
        ));
    }
    if path_ptr.is_null() {
        return Err("the Downloads folder lookup returned no path".to_string());
    }
    // PWSTR is NUL-terminated UTF-16 owned by the caller (freed below).
    let mut len = 0usize;
    while unsafe { *path_ptr.add(len) } != 0 {
        len += 1;
    }
    let slice = unsafe { std::slice::from_raw_parts(path_ptr, len) };
    let text = String::from_utf16(slice)
        .map_err(|e| format!("Downloads folder path was not valid UTF-16: {e}"))?;
    unsafe { CoTaskMemFree(path_ptr as *const std::ffi::c_void) };
    if text.trim().is_empty() {
        return Err("the Downloads folder lookup returned an empty path".to_string());
    }
    Ok(PathBuf::from(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downloads_folder_resolves_on_windows() {
        #[cfg(windows)]
        {
            let folder = downloads_folder().expect("resolve Downloads");
            assert!(folder.is_absolute(), "not absolute: {}", folder.display());
            assert!(
                folder.ends_with("Downloads"),
                "unexpected folder: {}",
                folder.display()
            );
        }
        #[cfg(not(windows))]
        {
            assert!(downloads_folder().is_err());
        }
    }
}
