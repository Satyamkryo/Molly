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

/// One redacted, bounded, single-line entry. Web addresses are
/// replaced with "(address)" and secret-looking tokens are removed
/// even when glued to JSON punctuation (`"error":"sk-…"`).
pub fn format_line(now_ms: i64, area: &str, message: &str) -> String {
    let clean = scrub(message, &[]);
    let flat: String = clean
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .take(MAX_LINE_CHARS)
        .collect();
    format!("{now_ms} [{area}] {flat}\n")
}

/// Removes what must never reach the log: every `secrets` value (the
/// configured key, matched by value), web addresses, and anything
/// the shared redactor recognises as a secret — checked word by word
/// *and* run by run, so a key inside JSON quotes is caught too.
pub fn scrub(text: &str, secrets: &[&str]) -> String {
    let masked = crate::net::mask_secrets(text, secrets);
    let no_urls = strip_urls(&masked);
    let (redacted, _) = crate::agents::persona::redact_secrets(&no_urls);
    redact_runs(&redacted)
}

/// Replaces `http://…` and `https://…` up to the next space, quote
/// or bracket with "(address)". One forward pass: the text is
/// lowercased once (ASCII lowercasing keeps byte offsets) and the
/// search moves on from where the last address ended.
fn strip_urls(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    while pos < text.len() {
        let Some(found) = lower[pos..].find("http") else {
            break;
        };
        let start = pos + found;
        let after = &lower[start + 4..];
        let scheme_len = if after.starts_with("://") {
            7
        } else if after.starts_with("s://") {
            8
        } else {
            out.push_str(&text[pos..start + 4]);
            pos = start + 4;
            continue;
        };
        out.push_str(&text[pos..start]);
        let tail = &text[start + scheme_len..];
        let end = tail
            .char_indices()
            .find(|(_, c)| {
                c.is_whitespace() || matches!(c, '"' | '\'' | ')' | ']' | '}' | '<' | '>')
            })
            .map(|(i, _)| i)
            .unwrap_or(tail.len());
        out.push_str("(address)");
        pos = start + scheme_len + end;
    }
    if pos < text.len() {
        out.push_str(&text[pos..]);
    }
    out
}

/// Runs the shared redactor over each run of token characters on its
/// own, so punctuation around a key (`:"sk-…"`) cannot hide it.
fn redact_runs(text: &str) -> String {
    let is_token =
        |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+' | '/' | '=');
    let mut out = String::with_capacity(text.len());
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        if !run.is_empty() {
            let (clean, _) = crate::agents::persona::redact_secrets(run);
            out.push_str(&clean);
            run.clear();
        }
    };
    for c in text.chars() {
        if is_token(c) {
            run.push(c);
        } else {
            flush(&mut run, &mut out);
            out.push(c);
        }
    }
    flush(&mut run, &mut out);
    out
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
    fn keys_inside_json_addresses_and_configured_values_are_removed() {
        let echoed = r#"{"error":"sk-abcdefghijklmnopqrstuvwxyz0123456789"}"#;
        let line = format_line(1, "picture", echoed);
        assert!(
            !line.contains("sk-abcdefghijklmnopqrstuvwxyz0123456789"),
            "{line}"
        );
        assert!(line.contains("error"), "{line}");

        let line = format_line(
            1,
            "picture",
            "error sending request for url (https://images.example.test/v1/images?x=1): reset",
        );
        assert!(!line.contains("images.example.test"), "{line}");
        assert!(line.contains("(address)"), "{line}");

        let odd_key = "plainlowercasekeyvalue";
        let scrubbed = scrub(&format!("{{\"detail\":\"{odd_key}\"}}"), &[odd_key]);
        assert!(!scrubbed.contains(odd_key), "{scrubbed}");
    }

    #[test]
    fn many_addresses_are_stripped_in_one_pass() {
        assert_eq!(
            strip_urls("see HTTPS://A.test/x and http://b.test, httpd stays"),
            "see (address) and (address) httpd stays"
        );
        assert_eq!(strip_urls("ends with http"), "ends with http");
        let body = "\"http://a \"".repeat(200_000);
        let started = std::time::Instant::now();
        let out = strip_urls(&body);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert_eq!(out.matches("(address)").count(), 200_000);
    }

    #[test]
    fn body_excerpt_is_bounded() {
        assert_eq!(body_excerpt(b"  "), "(empty reply)");
        assert_eq!(body_excerpt(&vec![b'z'; 5000]).len(), 600);
    }
}
