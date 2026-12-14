//! Local diagnostic log: `<store root>/logs/molly.log`.
//!
//! The chat shows plain-language errors only. When a service fails,
//! the detail needed to fix it (the HTTP status and the start of the
//! service's own reply) is written here instead, on this computer,
//! for the user to read or share. Nothing is sent anywhere.
//!
//! Every line is passed through the secret redactor first, lines are
//! bounded, and the file rolls over to `molly.log.1` past 1 MB. The
//! log is a no-op until [`init`] names its folder (tests never do,
//! unless they call [`init_for_test`]).

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

const FILE_NAME: &str = "molly.log";
const MAX_BYTES: u64 = 1024 * 1024;
const MAX_LINE_CHARS: usize = 2000;

static DIR: OnceLock<PathBuf> = OnceLock::new();
static WRITE: Mutex<()> = Mutex::new(());

/// Names the log folder (once, at startup).
pub fn init(dir: PathBuf) {
    let _ = std::fs::create_dir_all(&dir);
    let _ = DIR.set(dir);
}

/// Path of the current log file, once initialised.
pub fn log_path() -> Option<PathBuf> {
    DIR.get().map(|dir| dir.join(FILE_NAME))
}

/// Appends one timestamped line for `area`. Best effort: a failed
/// write is ignored, never surfaced to the user.
pub fn log(area: &str, message: &str) {
    let Some(path) = log_path() else {
        return;
    };
    let line = format_line(crate::clock::system_now_ms(), area, message);
    let _guard = WRITE.lock().unwrap_or_else(|p| p.into_inner());
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > MAX_BYTES {
            let _ = std::fs::rename(&path, path.with_extension("log.1"));
        }
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = file.write_all(line.as_bytes());
    }
}

/// One redacted, bounded, single-line entry.
pub fn format_line(now_ms: i64, area: &str, message: &str) -> String {
    let (clean, _) = crate::agents::persona::redact_secrets(message);
    let flat: String = clean
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .take(MAX_LINE_CHARS)
        .collect();
    format!("{now_ms} [{area}] {flat}\n")
}

/// Short, redacted excerpt of a service reply body for the log.
pub fn body_excerpt(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let trimmed: String = text.trim().chars().take(600).collect();
    if trimmed.is_empty() {
        "(empty reply)".to_string()
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_single_line_bounded_and_redacted() {
        let line = format_line(
            7,
            "picture",
            "bad request\nkey sk-abcdefghijklmnopqrstuvwxyz0123456789 was sent",
        );
        assert!(line.starts_with("7 [picture] bad request key "), "{line}");
        assert!(
            !line.contains("sk-abcdefghijklmnopqrstuvwxyz0123456789"),
            "{line}"
        );
        assert_eq!(line.matches('\n').count(), 1);
        let long = format_line(1, "x", &"a".repeat(10_000));
        assert!(long.len() < MAX_LINE_CHARS + 32);
    }

    #[test]
    fn body_excerpt_is_bounded() {
        assert_eq!(body_excerpt(b"  "), "(empty reply)");
        assert_eq!(body_excerpt(&vec![b'z'; 5000]).len(), 600);
    }
}
