//! Central HTTP place for every provider (Architecture section 7.4):
//! one `reqwest` client factory (rustls only), the reconnect helper for
//! idempotent requests, secret masking, and the plain-language error
//! templates. Raw transport detail, URLs and response bodies never
//! reach the user or a model from here; callers add only a plain
//! sentence of their own.

use std::time::Duration;

use reqwest::StatusCode;

/// Builds the shared HTTP client. TLS is rustls only (the `rustls-tls`
/// feature); no native TLS is compiled in.
pub fn build_client(
    connect_timeout: Duration,
    request_timeout: Duration,
) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(connect_timeout)
        .timeout(request_timeout)
        .build()
        .map_err(|_| "I couldn't set up the connection just now.".to_string())
}

/// Replaces every occurrence of each non-empty secret with the mask,
/// and also redacts `Bearer <value>` shapes, which may echo a key the
/// caller did not know to pass in.
pub fn mask_secrets(text: &str, secrets: &[&str]) -> String {
    let mut out = text.to_string();
    for secret in secrets {
        if !secret.is_empty() {
            out = out.replace(secret, "•••");
        }
    }
    // Redact "Bearer xyz" / "bearer xyz" tokens without a regex.
    let bytes = out.as_bytes();
    let mut result = String::with_capacity(out.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let rest = &out[i..];
        let lower: String = rest.chars().take(7).collect::<String>().to_lowercase();
        if lower == "bearer " {
            result.push_str(&rest[..7]);
            result.push_str("•••");
            let mut j = i + 7;
            while j < bytes.len() && !(bytes[j] as char).is_whitespace() {
                j += 1;
            }
            i = j;
        } else {
            let ch_len = rest.chars().next().map(|c| c.len_utf8()).unwrap_or(1);
            result.push_str(&rest[..ch_len]);
            i += ch_len;
        }
    }
    result
}

/// Plain-language message for a non-success HTTP status. No body text,
/// address or credential is included.
pub fn plain_status_error(status: StatusCode) -> String {
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            "That service didn't accept the key. Check the key in Settings → Models \
             and try the connection test again."
                .to_string()
        }
        StatusCode::NOT_FOUND => {
            "That address didn't answer the way Molly expected. Check the address \
             in Settings → Models."
                .to_string()
        }
        StatusCode::TOO_MANY_REQUESTS => {
            "That service is asking Molly to slow down. Wait a moment and try again.".to_string()
        }
        s if s.is_server_error() => {
            "That service is having trouble just now. Nothing was sent twice; \
             please try again in a little while."
                .to_string()
        }
        s if s.is_client_error() => {
            format!(
                "That service couldn't use the request (it replied {s}). \
                 Check the connection and model choice in Settings → Models."
            )
        }
        _ => "Something went wrong while talking to that service.".to_string(),
    }
}

/// Plain-language message for a transport failure (DNS, connection
/// refused/reset, TLS). Exhaustive by kind so no raw detail leaks.
pub fn plain_transport_error(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        "That service took too long to reply. Check that it is running and reachable, \
         then try again."
            .to_string()
    } else if error.is_connect() {
        "Molly couldn't reach that service. Check the address in Settings → Models \
         and that the service is running."
            .to_string()
    } else {
        "Molly couldn't reach that service just now. Check the address in \
         Settings → Models and try again."
            .to_string()
    }
}

/// Runs an idempotent request factory with reconnects: transport
/// errors and 5xx replies are retried up to `max_retries` times with
/// exponential backoff. The factory must build a fresh request each
/// call. Non-retryable statuses fail immediately. This helper is for
/// safe (GET-style) calls only; job submission has its own
/// resolve-by-id flow in the service protocol client and must never
/// be retried through here.
pub async fn retry_idempotent<F, Fut>(
    mut make_request: F,
    max_retries: u32,
) -> Result<reqwest::Response, String>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<reqwest::Response, reqwest::Error>>,
{
    let mut attempt: u32 = 0;
    loop {
        match make_request().await {
            Ok(response) => {
                if response.status().is_server_error() && attempt < max_retries {
                    let _ = response.bytes().await;
                    attempt += 1;
                    tokio::time::sleep(Duration::from_millis(200u64 << attempt.min(4))).await;
                    continue;
                }
                return Ok(response);
            }
            Err(error) => {
                if attempt < max_retries {
                    attempt += 1;
                    tokio::time::sleep(Duration::from_millis(200u64 << attempt.min(4))).await;
                    continue;
                }
                return Err(plain_transport_error(&error));
            }
        }
    }
}

/// Joins a configured base URL with a path, tolerating a trailing
/// slash on the base and a leading slash on the path.
pub fn join_url(base: &str, path: &str) -> String {
    let base = base.trim().trim_end_matches('/');
    let path = path.trim();
    let path = path.strip_prefix('/').unwrap_or(path);
    if base.is_empty() {
        format!("/{path}")
    } else if path.is_empty() {
        base.to_string()
    } else {
        format!("{base}/{path}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masking_removes_known_secret_and_bearer_tokens() {
        let out = mask_secrets("key abc123 failed; Bearer xyz789 echoed", &["abc123"]);
        assert!(!out.contains("abc123"), "secret leaked: {out}");
        assert!(!out.contains("xyz789"), "bearer token leaked: {out}");
        assert!(out.contains("•••"));
    }

    #[test]
    fn masking_ignores_empty_secret() {
        assert_eq!(mask_secrets("hello", &[""]), "hello");
    }

    #[test]
    fn join_url_handles_slashes() {
        assert_eq!(join_url("http://x/v1/", "/models"), "http://x/v1/models");
        assert_eq!(
            join_url("http://x/v1", "chat/completions"),
            "http://x/v1/chat/completions"
        );
        assert_eq!(join_url("", "/models"), "/models");
    }

    #[test]
    fn plain_errors_carry_no_status_body_detail() {
        let msg = plain_status_error(StatusCode::UNAUTHORIZED);
        assert!(msg.contains("Settings"));
        assert!(!msg.contains("401"));
    }
}
