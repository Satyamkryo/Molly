//! Central HTTP place for every provider (Architecture section 7.4):
//! one `reqwest` client factory (rustls only), the reconnect helper for
//! idempotent requests, secret masking, and the plain-language error
//! templates. Raw transport detail, URLs and response bodies never
//! reach the user or a model from here; callers add only a plain
//! sentence of their own.

use std::time::Duration;

use reqwest::StatusCode;

/// Builds the shared HTTP client. TLS is rustls only (the `rustls-tls`
/// feature); no native TLS is compiled in. Redirects are followed
/// (bounded), except an HTTPS→HTTP downgrade hop, which is refused:
/// a credential attached to the first request must never be sent
/// over plaintext on a later hop.
pub fn build_client(
    connect_timeout: Duration,
    request_timeout: Duration,
) -> Result<reqwest::Client, String> {
    build_client_with_policy(
        connect_timeout,
        request_timeout,
        credential_redirect_policy(),
    )
}

/// Like [`build_client`], with an explicit redirect policy (the
/// service-protocol submission uses `Policy::none()` so a redirect
/// can never replay the buffered job body to a new target).
pub fn build_client_with_policy(
    connect_timeout: Duration,
    request_timeout: Duration,
    redirect: reqwest::redirect::Policy,
) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(connect_timeout)
        .timeout(request_timeout)
        .redirect(redirect)
        .build()
        .map_err(|_| "I couldn't set up the connection just now.".to_string())
}

/// Redirect policy for credential-bearing flows: follow at most 10
/// hops, never downgrade HTTPS to HTTP.
pub fn credential_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        let downgrade = attempt
            .previous()
            .last()
            .is_some_and(|url| url.scheme() == "https")
            && attempt.url().scheme() == "http";
        if downgrade {
            attempt.error("refusing an HTTPS to HTTP redirect")
        } else if attempt.previous().len() > 10 {
            attempt.stop()
        } else {
            attempt.follow()
        }
    })
}

/// Whether a URL host is loopback (localhost, 127.0.0.0/8, ::1).
fn host_is_loopback(url: &reqwest::Url) -> bool {
    match url.host_str() {
        Some("localhost") => true,
        Some(host) => {
            if let Ok(ip) = host.parse::<std::net::Ipv4Addr>() {
                ip.octets()[0] == 127
            } else {
                host == "::1" || host == "[::1]"
            }
        }
        None => false,
    }
}

/// Plain refusal for sending credentials to an unsafe destination:
/// HTTPS anywhere, or HTTP to a loopback address (the documented
/// local-server exception). Non-loopback HTTP is refused. Callers
/// with no key never need this check.
pub fn validate_credential_destination(url: &str) -> Result<(), String> {
    let parsed = reqwest::Url::parse(url).map_err(|_| {
        "That address doesn't look right. Check it in Settings → Models.".to_string()
    })?;
    let ok = parsed.scheme() == "https" || (parsed.scheme() == "http" && host_is_loopback(&parsed));
    if ok {
        Ok(())
    } else {
        Err(
            "That address isn't secure enough for a key: Molly only sends \
             keys over HTTPS, or to a local server on this computer. \
             Check the address in Settings → Models."
                .to_string(),
        )
    }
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
    // All offsets come from char_indices, so scanning never stops
    // inside a multi-byte character (a byte-wise scan misreads
    // continuation bytes such as 0x85 as whitespace).
    let mut result = String::with_capacity(out.len());
    let mut indices = out.char_indices().peekable();
    while let Some((byte_index, ch)) = indices.next() {
        let rest = &out[byte_index..];
        let starts_bearer = rest
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("bearer "));
        if starts_bearer {
            result.push_str(&rest[..7]);
            result.push_str("•••");
            // Advance past the remaining "earer " of the prefix
            // (the iterator has only consumed 'B' so far), then
            // skip the token's characters wholesale.
            for _ in 0..6 {
                indices.next();
            }
            while let Some(&(next_index, next_ch)) = indices.peek() {
                if next_ch.is_whitespace() {
                    break;
                }
                let _ = next_index;
                indices.next();
            }
        } else {
            result.push(ch);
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
                    // Discard unread: buffering a whole error body
                    // just to throw it away wastes time and memory
                    // (the connection need not be reused here).
                    drop(response);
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

/// Query-parameter names that look like they carry a credential,
/// after percent-decoding and lowercasing — `api%5Fkey`,
/// `API_KEY`, and `api_key` are the same name to this check.
const CREDENTIAL_QUERY_KEYS: &[&str] = &[
    "key",
    "apikey",
    "api_key",
    "token",
    "access_token",
    "secret",
    "password",
    "passwd",
    "auth",
    "authorization",
    "signature",
    "sig",
];

/// Decodes `%XX` escapes and `+` (space) in one raw query part.
fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut decoded: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                decoded.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = |b: u8| -> Option<u8> {
                    match b {
                        b'0'..=b'9' => Some(b - b'0'),
                        b'a'..=b'f' => Some(b - b'a' + 10),
                        b'A'..=b'F' => Some(b - b'A' + 10),
                        _ => None,
                    }
                };
                match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                    (Some(hi), Some(lo)) => {
                        decoded.push((hi << 4) | lo);
                        i += 3;
                    }
                    _ => {
                        decoded.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            b => {
                decoded.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// Decodes one raw query-parameter name (`%XX` escapes and `+`
/// for space) and reports whether it names a credential.
pub fn query_key_is_credential(raw_key: &str) -> bool {
    let name = percent_decode(raw_key).trim().to_lowercase();
    CREDENTIAL_QUERY_KEYS.contains(&name.as_str())
}

/// The values of credential-named query parameters in `url`, both
/// as written and decoded, so a service that echoes the key back
/// (without the address around it) can still be masked by value.
pub fn credential_query_values(url: &str) -> Vec<String> {
    let Some((_, query)) = url.split_once('?') else {
        return Vec::new();
    };
    let query = query.split('#').next().unwrap_or(query);
    let mut values = Vec::new();
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        if !query_key_is_credential(key) {
            continue;
        }
        for candidate in [value.to_string(), percent_decode(value)] {
            let candidate = candidate.trim().to_string();
            if !candidate.is_empty() && !values.contains(&candidate) {
                values.push(candidate);
            }
        }
    }
    values
}

/// True when the URL's query string carries a credential-named
/// parameter (percent-encoded spellings included). Ordinary
/// non-secret parameters do not match.
pub fn url_has_credential_query(url: &str) -> bool {
    let Some((_, query)) = url.split_once('?') else {
        return false;
    };
    let query = query.split('#').next().unwrap_or(query);
    query
        .split('&')
        .any(|pair| query_key_is_credential(pair.split('=').next().unwrap_or("")))
}

/// Normalizes a configured base address: trims surrounding
/// whitespace and trailing slashes from the part **before** any
/// `?` query delimiter only, so a slash that is part of a query
/// value (`?path=a/`) survives untouched.
pub fn normalize_base_url(base: &str) -> String {
    let base = base.trim();
    match base.split_once('?') {
        Some((head, query)) => format!("{}?{}", head.trim_end_matches('/'), query),
        None => base.trim_end_matches('/').to_string(),
    }
}

/// Joins a configured base URL with a path, tolerating a trailing
/// slash on the base and a leading slash on the path. A query string
/// on the base stays last: the endpoint path is inserted before it
/// (`http://h/v1?key=x` + `/jobs` becomes `http://h/v1/jobs?key=x`),
/// never appended after the query.
pub fn join_url(base: &str, path: &str) -> String {
    let base = base.trim();
    let path = path.trim();
    let path = path.strip_prefix('/').unwrap_or(path);
    let (head, query) = match base.split_once('?') {
        Some((head, query)) => (head.trim_end_matches('/'), Some(query)),
        None => (base.trim_end_matches('/'), None),
    };
    let joined = if head.is_empty() {
        format!("/{path}")
    } else if path.is_empty() {
        head.to_string()
    } else {
        format!("{head}/{path}")
    };
    match query {
        Some(query) if !query.is_empty() => format!("{joined}?{query}"),
        _ => joined,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_query_values_are_found_as_written_and_decoded() {
        assert_eq!(
            credential_query_values("https://h/v1?mode=fast&KEY=a%2Fb&token=t1"),
            vec!["a%2Fb".to_string(), "a/b".to_string(), "t1".to_string()]
        );
        assert!(credential_query_values("https://h/v1?mode=fast").is_empty());
        assert!(credential_query_values("https://h/v1").is_empty());
    }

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
    fn normalize_base_url_trims_path_slashes_but_preserves_query_slashes() {
        assert_eq!(normalize_base_url("  http://x/v1//  "), "http://x/v1");
        assert_eq!(
            normalize_base_url("http://x/v1/?path=a/"),
            "http://x/v1?path=a/"
        );
        assert_eq!(
            normalize_base_url("http://x/v1?path=a/"),
            "http://x/v1?path=a/"
        );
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
    fn join_url_keeps_query_parameters_last() {
        assert_eq!(
            join_url("http://x/v1?key=abc", "/molly/v1/capabilities"),
            "http://x/v1/molly/v1/capabilities?key=abc"
        );
        assert_eq!(
            join_url("http://x/v1/?key=abc&mode=fast", "jobs"),
            "http://x/v1/jobs?key=abc&mode=fast"
        );
        assert_eq!(join_url("http://x/v1?", "/jobs"), "http://x/v1/jobs");
    }

    #[test]
    fn credential_destinations_require_https_or_loopback() {
        assert!(validate_credential_destination("https://api.example.com/v1").is_ok());
        assert!(validate_credential_destination("http://localhost:1234/v1").is_ok());
        assert!(validate_credential_destination("http://127.0.0.1:11434/v1").is_ok());
        assert!(validate_credential_destination("http://127.9.9.9:8080/v1").is_ok());
        assert!(validate_credential_destination("http://[::1]:8080/v1").is_ok());
        let remote_http = validate_credential_destination("http://api.example.com/v1")
            .expect_err("remote plaintext must be refused");
        assert!(remote_http.contains("HTTPS"), "{remote_http}");
        assert!(validate_credential_destination("http://192.168.1.20:8080/v1").is_err());
        assert!(validate_credential_destination("not a url").is_err());
        assert!(validate_credential_destination("ftp://127.0.0.1/x").is_err());
    }

    #[test]
    fn masking_handles_unicode_without_stopping_mid_character() {
        // ą is 0xC4 0x85: byte-wise scanning sees 0x85 as whitespace
        // and would slice inside the character on the next step.
        let shown = mask_secrets("leak Bearer ąbcdef rest Bearer plain", &[]);
        assert!(shown.contains("Bearer •••"), "shown: {shown}");
        assert!(!shown.contains("ąbcdef"), "token leaked: {shown}");
        assert!(!shown.contains("plain"), "second token leaked: {shown}");
        assert!(shown.contains("rest"), "shown: {shown}");
        // Secret replacement itself is str-based and Unicode-safe.
        let shown = mask_secrets("kéy ą value", &["kéy ą"]);
        assert_eq!(shown, "••• value");
    }

    #[test]
    fn plain_errors_carry_no_status_body_detail() {
        let msg = plain_status_error(StatusCode::UNAUTHORIZED);
        assert!(msg.contains("Settings"));
        assert!(!msg.contains("401"));
    }
}
