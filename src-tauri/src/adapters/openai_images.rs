//! OpenAI-compatible image generation adapter: speaks
//! `POST {base}/images/generations` (and `GET {base}/models` for
//! connection tests) the way OpenAI-compatible image services do,
//! behind the same seams as the Molly protocol image flow. All
//! HTTP goes through [`crate::net`]: rustls, credential-destination
//! validation, no-redirect client, plain-language errors with no
//! response body, address or key ever included. A `url` result is
//! downloaded only from the same host the request went to, and
//! redirects are never followed.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use base64::Engine as _;

use crate::agents::openai::{OpenAiCompatibleProvider, OpenAiConfig, RawModel};
use crate::net;

/// Client for one OpenAI-compatible images endpoint. The model
/// chosen on the profile rides along in every request; when none
/// is chosen the field is omitted entirely.
pub struct OpenAiImageClient {
    base_url: String,
    api_key: Option<String>,
    model: Option<String>,
    config: OpenAiConfig,
}

impl fmt::Debug for OpenAiImageClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiImageClient")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field(
                "api_key",
                &self.api_key.as_ref().map(|_| crate::secrets::masked("key")),
            )
            .field("config", &self.config)
            .finish()
    }
}

const READ_ERROR: &str =
    "That service answered, but Molly couldn't read its picture. Check the service \
     in Settings → Models.";

/// The base to probe for a model list (`GET …/models`) from an
/// image profile address: an address already ending at the
/// generations endpoint has that suffix removed (query kept), so
/// the probe targets `/v1/models` instead of appending `/models`
/// to `/v1/images/generations`. Addresses ending at `/v1` (or
/// anywhere else) pass through unchanged.
pub fn models_probe_base_url(base_url: &str) -> String {
    let (head, query) = match base_url.split_once('?') {
        Some((head, query)) => (head, Some(query)),
        None => (base_url, None),
    };
    let head = head.trim().trim_end_matches('/');
    let stripped = head
        .strip_suffix("/images/generations")
        .unwrap_or(head)
        .trim_end_matches('/');
    match query {
        Some(query) if !query.is_empty() => format!("{stripped}?{query}"),
        _ => stripped.to_string(),
    }
}

/// Validates generated image bytes by actually decoding them
/// (bounded dimensions/allocation, PNG/JPEG/GIF/WebP only) so
/// invalid bytes never reach the store as a ready card.
fn validate_image_bytes(bytes: &[u8]) -> Result<(), String> {
    const MAX_PIXELS: u64 = 64 * 1024 * 1024;
    use std::io::Cursor;
    let reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| READ_ERROR.to_string())?;
    match reader.format() {
        Some(
            image::ImageFormat::Png
            | image::ImageFormat::Jpeg
            | image::ImageFormat::Gif
            | image::ImageFormat::WebP,
        ) => {}
        _ => return Err(READ_ERROR.to_string()),
    }
    let (width, height) = reader
        .into_dimensions()
        .map_err(|_| READ_ERROR.to_string())?;
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(READ_ERROR.to_string());
    }
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| READ_ERROR.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(width);
    limits.max_image_height = Some(height);
    limits.max_alloc = Some(
        u64::from(width)
            .saturating_mul(u64::from(height))
            .saturating_mul(8)
            .saturating_add(16 * 1024 * 1024),
    );
    reader.limits(limits);
    reader.decode().map_err(|_| READ_ERROR.to_string())?;
    Ok(())
}

/// Resolves when the cancellation flag flips (polled, like the
/// send races elsewhere in this adapter).
pub(crate) async fn wait_for_cancel(cancelled: &AtomicBool) {
    while !cancelled.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// How long a failed reply's body may take to arrive for the log
/// before the plain error is returned without it.
const DIAGNOSTIC_READ_TIMEOUT: Duration = Duration::from_secs(3);
/// How much of a failed reply's body is kept for the log.
const DIAGNOSTIC_PREFIX_BYTES: usize = 16 * 1024;

/// Reads only the start of a failed reply, for the log: stops at
/// `limit` and keeps what it already has (a large or endless body
/// still yields its opening words), gives up after `deadline`, and
/// stops on cancellation. Never fails — an empty prefix just logs
/// as an empty reply. When the capture stops before the end of the
/// body (limit, deadline, read error or cancellation), see
/// [`clean_cut_capture`]: known keys are masked whole first, then
/// whatever may be the start of a cut-off key is removed.
async fn read_error_prefix(
    mut response: reqwest::Response,
    limit: usize,
    deadline: Duration,
    cancelled: &AtomicBool,
    secrets: &[String],
) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut complete = false;
    let read = async {
        loop {
            tokio::select! {
                biased;
                _ = wait_for_cancel(cancelled) => return,
                chunk = response.chunk() => match chunk {
                    Ok(Some(bytes)) => {
                        let room = limit.saturating_sub(buf.len());
                        buf.extend_from_slice(&bytes[..bytes.len().min(room)]);
                        if buf.len() >= limit {
                            return;
                        }
                    }
                    Ok(None) => {
                        complete = true;
                        return;
                    }
                    Err(_) => return,
                },
            }
        }
    };
    let _ = tokio::time::timeout(deadline, read).await;
    if complete {
        return buf;
    }
    clean_cut_capture(&buf, secrets).into_bytes()
}

/// Makes a capture that stopped part-way safe to log, in this order:
/// 1. every known key that arrived whole is masked, so trimming can
///    never turn it into an unrecognisable piece;
/// 2. an ending that is the start of a known key is removed;
/// 3. the last word is removed (anything up to the last space,
///    quote or bracket), since it may be the start of a key Molly
///    does not know.
fn clean_cut_capture(bytes: &[u8], secrets: &[String]) -> String {
    let refs: Vec<&str> = secrets.iter().map(String::as_str).collect();
    let mut text = net::mask_secrets(&String::from_utf8_lossy(bytes), &refs);
    for secret in secrets {
        let longest = secret
            .char_indices()
            .map(|(i, c)| i + c.len_utf8())
            .rev()
            .find(|&end| text.ends_with(&secret[..end]));
        if let Some(end) = longest {
            text.truncate(text.len() - end);
        }
    }
    let is_break = |c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | ',' | ':' | ';' | '{' | '}' | '[' | ']' | '(' | ')' | '<' | '>'
            )
    };
    while text.chars().last().is_some_and(|c| !is_break(c)) {
        text.pop();
    }
    text
}

/// Bounded body read: stops when `limit` is crossed instead of
/// buffering an unbounded body first, so a malicious service
/// cannot OOM the app. Cancellation stays active while reading.
async fn read_limited_body(
    mut response: reqwest::Response,
    limit: usize,
    cancelled: &AtomicBool,
) -> Result<Vec<u8>, String> {
    if let Some(len) = response.content_length() {
        if len > (limit + 1) as u64 {
            return Err(READ_ERROR.to_string());
        }
    }
    let mut buf = Vec::new();
    loop {
        tokio::select! {
            biased;
            _ = wait_for_cancel(cancelled) => {
                return Err("cancelled".to_string());
            }
            chunk = response.chunk() => {
                match chunk {
                    Ok(Some(bytes)) => {
                        buf.extend_from_slice(&bytes);
                        if buf.len() > limit {
                            return Err(READ_ERROR.to_string());
                        }
                    }
                    Ok(None) => break,
                    Err(_) => return Err(READ_ERROR.to_string()),
                }
            }
        }
        if cancelled.load(Ordering::SeqCst) {
            return Err("cancelled".to_string());
        }
    }
    if buf.len() > limit {
        return Err(READ_ERROR.to_string());
    }
    Ok(buf)
}

impl OpenAiImageClient {
    pub fn new(base_url: &str, api_key: Option<String>, model: Option<String>) -> Self {
        OpenAiImageClient {
            base_url: net::normalize_base_url(base_url),
            api_key: api_key.filter(|k| !k.trim().is_empty()),
            model: model.filter(|m| !m.trim().is_empty()),
            config: OpenAiConfig::default(),
        }
    }

    pub fn with_config(mut self, config: OpenAiConfig) -> Self {
        self.config = config;
        self
    }

    fn endpoint(&self, suffix: &str) -> String {
        // Compare the parsed path, not the whole URL string: a
        // query string after the endpoint must not defeat the
        // already-at-the-endpoint check (and is preserved).
        if suffix == "images/generations" {
            if let Ok(url) = reqwest::Url::parse(&self.base_url) {
                if url
                    .path()
                    .trim_end_matches('/')
                    .ends_with("/images/generations")
                {
                    return self.base_url.clone();
                }
            }
        }
        net::join_url(&self.base_url, suffix)
    }

    fn client(&self) -> Result<reqwest::Client, String> {
        // No redirects, ever: a generation POST must never be
        // replayed to another target, and a picture URL is only
        // fetched when it points back at this same host (checked
        // below before any download).
        net::build_client_with_policy(
            self.config.connect_timeout,
            Duration::from_secs(300),
            reqwest::redirect::Policy::none(),
        )
    }

    /// Connection test for this adapter: the model list endpoint
    /// with the configured (typed or stored) key.
    pub async fn test_connectivity(&self) -> Result<Vec<RawModel>, String> {
        OpenAiCompatibleProvider::new(
            &models_probe_base_url(&self.base_url),
            "probe",
            self.api_key.clone(),
        )
        .list_models()
        .await
    }

    /// One picture from `prompt`: POSTs the generations body with
    /// the chosen model, then decodes `b64_json` or downloads a
    /// same-host `url`. Transport connect failures retry briefly
    /// (nothing reached the service); statuses never retry and
    /// never echo a body. Cancellation is honoured before, during
    /// and between attempts.
    /// Values that must never reach the log: the configured key and
    /// any credential carried in the address's query (`?key=…`),
    /// both as written and decoded.
    fn secret_values(&self) -> Vec<String> {
        let mut values: Vec<String> = self.api_key.iter().cloned().collect();
        values.extend(net::credential_query_values(&self.base_url));
        values
    }

    /// [`Self::secret_values`] scrubbed from `text`.
    fn scrub(&self, text: &str) -> String {
        let secrets = self.secret_values();
        let refs: Vec<&str> = secrets.iter().map(String::as_str).collect();
        crate::diag::scrub(text, &refs)
    }

    /// A reply excerpt for the log, with the configured key masked
    /// by value *before* it is cut short (so a cut can never leave
    /// a recognisable piece of it behind) and then scrubbed.
    fn log_excerpt(&self, bytes: &[u8]) -> String {
        let text = String::from_utf8_lossy(bytes);
        let masked = self.scrub(&text);
        crate::diag::body_excerpt(masked.as_bytes())
    }

    pub async fn generate_image_bytes(
        &self,
        prompt: &str,
        cancelled: &AtomicBool,
    ) -> Result<Vec<u8>, String> {
        if cancelled.load(Ordering::SeqCst) {
            return Err("cancelled".to_string());
        }
        let client = self.client()?;
        let url = self.endpoint("images/generations");
        if self.api_key.is_some() || net::url_has_credential_query(&url) {
            net::validate_credential_destination(&url)?;
        }
        let mut body = serde_json::json!({
            "prompt": prompt,
            "n": 1,
            "size": "1024x1024",
        });
        // GPT Image models return base64 by default and reject
        // `response_format`; omit it for them. Every other
        // compatible service keeps the explicit field.
        let gpt_image_model = self
            .model
            .as_deref()
            .map(|m| m.trim().to_lowercase().starts_with("gpt-image"))
            .unwrap_or(false);
        if !gpt_image_model {
            body["response_format"] = serde_json::Value::String("b64_json".to_string());
        }
        if let Some(model) = &self.model {
            body["model"] = serde_json::Value::String(model.clone());
        }
        let api_key = self.api_key.clone();
        let mut attempt: u32 = 0;
        loop {
            if cancelled.load(Ordering::SeqCst) {
                return Err("cancelled".to_string());
            }
            let mut request = client.post(&url).json(&body);
            if let Some(key) = &api_key {
                request = request.bearer_auth(key);
            }
            let send = tokio::select! {
                biased;
                _ = wait_for_cancel(cancelled) => {
                    return Err("cancelled".to_string());
                }
                result = request.send() => result,
            };
            let response = match send {
                Ok(response) => response,
                Err(error) => {
                    // Retry only failures known to happen before
                    // submission (connect errors: nothing was sent).
                    // A timeout is ambiguous — the POST may already
                    // have been accepted — and there is no
                    // idempotency key to safely resend with, so it
                    // is reported as an unknown outcome, never
                    // resent.
                    if error.is_connect() && attempt < self.config.max_connect_retries {
                        attempt += 1;
                        tokio::time::sleep(Duration::from_millis(200u64 << attempt.min(4))).await;
                        continue;
                    }
                    if error.is_timeout() {
                        return Err("That service took too long to reply, so Molly couldn't \
                             confirm whether it received the picture request. It \
                             didn't send the request again in case it had already \
                             received it — check the service, then try once more \
                             when ready."
                            .to_string());
                    }
                    crate::diag::log(
                        "picture",
                        &self.scrub(&format!("image request failed to send: {error}")),
                    );
                    return Err(net::plain_transport_error(&error));
                }
            };
            if !response.status().is_success() {
                let status = response.status();
                // The chat gets the plain sentence; the local log
                // gets the service's own words so the cause can be
                // found (bounded, redacted, never the address).
                let prefix = read_error_prefix(
                    response,
                    DIAGNOSTIC_PREFIX_BYTES,
                    DIAGNOSTIC_READ_TIMEOUT,
                    cancelled,
                    &self.secret_values(),
                )
                .await;
                let detail = self.log_excerpt(&prefix);
                crate::diag::log(
                    "picture",
                    &format!(
                        "image service replied {status} (model: {}): {detail}",
                        self.model.as_deref().unwrap_or("none chosen")
                    ),
                );
                return Err(net::plain_status_error(status));
            }
            // Bounded JSON read (stops when the limit is crossed
            // rather than buffering an unbounded body): the reply
            // is at most a b64 picture plus JSON framing.
            // Cancellation stays active while it reads.
            const MAX_JSON_BYTES: usize = 25 * 1024 * 1024;
            let body_bytes = read_limited_body(response, MAX_JSON_BYTES, cancelled).await?;
            if cancelled.load(Ordering::SeqCst) {
                return Err("cancelled".to_string());
            }
            let value: serde_json::Value = match serde_json::from_slice(&body_bytes) {
                Ok(value) => value,
                Err(_) => {
                    crate::diag::log(
                        "picture",
                        &format!(
                            "image service reply was not JSON: {}",
                            self.log_excerpt(&body_bytes)
                        ),
                    );
                    return Err(READ_ERROR.to_string());
                }
            };
            let first = value
                .get("data")
                .and_then(serde_json::Value::as_array)
                .and_then(|items| items.first());
            let Some(first) = first else {
                crate::diag::log(
                    "picture",
                    &format!(
                        "image service reply had no picture in `data`: {}",
                        self.log_excerpt(&body_bytes)
                    ),
                );
                return Err(READ_ERROR.to_string());
            };
            if let Some(b64) = first.get("b64_json").and_then(serde_json::Value::as_str) {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(b64.trim())
                    .map_err(|_| READ_ERROR.to_string())?;
                validate_image_bytes(&bytes)?;
                return Ok(bytes);
            }
            if let Some(url) = first.get("url").and_then(serde_json::Value::as_str) {
                return self.download_same_host(url, cancelled).await;
            }
            return Err(READ_ERROR.to_string());
        }
    }

    async fn download_same_host(
        &self,
        raw_url: &str,
        cancelled: &AtomicBool,
    ) -> Result<Vec<u8>, String> {
        let target = reqwest::Url::parse(raw_url).map_err(|_| READ_ERROR.to_string())?;
        let base = reqwest::Url::parse(&self.base_url).map_err(|_| READ_ERROR.to_string())?;
        let same_host = target.scheme() == base.scheme()
            && target.host_str() == base.host_str()
            && target.port_or_known_default() == base.port_or_known_default();
        if !same_host {
            return Err(
                "That service pointed Molly somewhere else for the picture, so she \
                 didn't follow it."
                    .to_string(),
            );
        }
        // A credential-bearing picture URL counts as a credential
        // destination even with no bearer key configured.
        if net::url_has_credential_query(raw_url) {
            net::validate_credential_destination(raw_url).map_err(|_| READ_ERROR.to_string())?;
        }
        if cancelled.load(Ordering::SeqCst) {
            return Err("cancelled".to_string());
        }
        let client = self.client()?;
        let response = tokio::select! {
            biased;
            _ = wait_for_cancel(cancelled) => {
                return Err("cancelled".to_string());
            }
            result = client.get(target).send() => result,
        };
        let response = response.map_err(|error| net::plain_transport_error(&error))?;
        if !response.status().is_success() {
            return Err(net::plain_status_error(response.status()));
        }
        // Bounded download (same 25 MB limit as imports): stops
        // when the limit is crossed instead of buffering an
        // unbounded body. Decoded-pixel limits still apply below.
        const MAX_IMAGE_BYTES: usize = 25 * 1024 * 1024;
        let bytes = read_limited_body(response, MAX_IMAGE_BYTES, cancelled).await?;
        if cancelled.load(Ordering::SeqCst) {
            return Err("cancelled".to_string());
        }
        validate_image_bytes(&bytes)?;
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testsupport::{fixture_png_1x1, MockOpenAiServer, OpenAiMode};

    fn fast_config() -> OpenAiConfig {
        OpenAiConfig {
            connect_timeout: Duration::from_secs(2),
            idle_timeout: Duration::from_millis(250),
            max_connect_retries: 2,
        }
    }

    /// A service that sends error headers, the start of a body far
    /// larger than the diagnostic limit, then stalls.
    async fn stalling_error_server(prefix: &str) -> String {
        let prefix = prefix.to_string();
        use tokio::io::AsyncWriteExt as _;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut scratch = [0u8; 4096];
                let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut scratch).await;
                let head = "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: 200000\r\n\r\n";
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(prefix.as_bytes()).await;
                let _ = socket.flush().await;
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        });
        format!("http://{addr}/")
    }

    #[tokio::test]
    async fn error_prefix_is_kept_and_a_stalled_body_does_not_hold_the_error() {
        let url = stalling_error_server("{\"error\":\"model not allowed for images\"").await;
        let response = reqwest::Client::new().get(&url).send().await.expect("send");
        let cancelled = AtomicBool::new(false);
        let started = std::time::Instant::now();
        let prefix =
            read_error_prefix(response, 16, Duration::from_millis(300), &cancelled, &[]).await;
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "deadline honoured"
        );
        // Oversized declared length: the opening bytes are still kept,
        // cut at the limit.
        assert_eq!(prefix, b"{\"error\":\"model ".to_vec());

        // A key cut by the limit is dropped, not logged in part.
        let body = format!("{}lowercaseplainkeyvalue1", " ".repeat(40));
        let url = stalling_error_server(&body).await;
        let response = reqwest::Client::new().get(&url).send().await.expect("send");
        let prefix =
            read_error_prefix(response, 60, Duration::from_millis(300), &cancelled, &[]).await;
        assert!(!String::from_utf8_lossy(&prefix).contains("lowercaseplain"));
        assert_eq!(prefix, vec![b' '; 40]);

        let url = stalling_error_server("{\"error\":\"x\"").await;
        let response = reqwest::Client::new().get(&url).send().await.expect("send");
        let started = std::time::Instant::now();
        let prefix =
            read_error_prefix(response, 1024, Duration::from_millis(300), &cancelled, &[]).await;
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "stall cut short"
        );
        assert_eq!(prefix, b"{\"error\":\"x\"".to_vec());
    }

    #[test]
    fn a_cut_capture_masks_whole_keys_before_trimming() {
        let key = "lowercaseplainkeyvalue~1".to_string();
        // Whole key, then the capture stalls: masked, never trimmed
        // into a piece that masking could no longer match.
        let out = clean_cut_capture(
            br#"{"error":"bad key lowercaseplainkeyvalue~1"#,
            std::slice::from_ref(&key),
        );
        assert!(!out.contains("lowercaseplain"), "{out}");
        assert!(out.contains("bad key"), "{out}");
        // Key cut at any point, including after the `~`: removed.
        for cut in [5, 22, 23] {
            let body = format!("{{\"error\":\"bad key {}", &key[..cut]);
            let out = clean_cut_capture(body.as_bytes(), std::slice::from_ref(&key));
            assert!(!out.contains(&key[..cut]), "{cut}: {out}");
            assert!(out.contains("bad key"), "{out}");
        }
        // Unknown key cut short: the last word goes.
        let out = clean_cut_capture(b"error: unknown sk~abc~de", &[]);
        assert_eq!(out, "error: unknown ");
    }

    #[test]
    fn log_excerpt_masks_the_configured_key_by_value() {
        let client = OpenAiImageClient::new(
            "http://127.0.0.1:9/v1",
            Some("lowercaseplainkeyvalue1".to_string()),
            None,
        );
        let excerpt = client.log_excerpt(br#"{"error":"bad key lowercaseplainkeyvalue1"}"#);
        assert!(!excerpt.contains("lowercaseplainkeyvalue1"), "{excerpt}");
        assert!(excerpt.contains("bad key"), "{excerpt}");

        // Address-only credentials are masked too, as written and decoded.
        let client = OpenAiImageClient::new(
            "https://service.example/v1?key=lowercase%2Fplainkey&mode=fast",
            None,
            None,
        );
        let excerpt =
            client.log_excerpt(br#"{"error":"lowercase/plainkey or lowercase%2Fplainkey"}"#);
        assert!(!excerpt.contains("plainkey"), "{excerpt}");
        assert!(excerpt.contains("error"), "{excerpt}");
    }

    #[tokio::test]
    async fn generates_from_b64_and_sends_the_chosen_model() {
        let server = MockOpenAiServer::start(OpenAiMode::ImagesB64).await;
        let client = OpenAiImageClient::new(
            &server.base_url(),
            Some("fake-key".to_string()),
            Some("muse-image-1.0".to_string()),
        )
        .with_config(fast_config());
        let cancelled = AtomicBool::new(false);
        let bytes = client
            .generate_image_bytes("a worn treasure chest", &cancelled)
            .await
            .expect("image bytes");
        assert_eq!(bytes, fixture_png_1x1());
        let body = server.last_images_body().await.expect("images body");
        assert_eq!(body["model"], "muse-image-1.0");
        assert_eq!(body["prompt"], "a worn treasure chest");
        assert_eq!(body["n"], 1);
        assert_eq!(body["size"], "1024x1024");
        assert_eq!(body["response_format"], "b64_json");
        let auth = server.last_authorization().await.expect("auth");
        assert_eq!(auth, "Bearer fake-key");
        assert_eq!(server.images_request_count().await, 1);
    }

    #[tokio::test]
    async fn gpt_image_models_omit_response_format() {
        let server = MockOpenAiServer::start(OpenAiMode::ImagesB64).await;
        let client =
            OpenAiImageClient::new(&server.base_url(), None, Some("gpt-image-1".to_string()))
                .with_config(fast_config());
        let cancelled = AtomicBool::new(false);
        client
            .generate_image_bytes("a cup", &cancelled)
            .await
            .expect("image bytes");
        let body = server.last_images_body().await.expect("images body");
        assert_eq!(body["model"], "gpt-image-1");
        assert!(
            body.get("response_format").is_none(),
            "GPT Image models must not get response_format: {body}"
        );
    }

    #[tokio::test]
    async fn model_field_is_omitted_when_none_chosen() {
        let server = MockOpenAiServer::start(OpenAiMode::ImagesB64).await;
        let client =
            OpenAiImageClient::new(&server.base_url(), None, None).with_config(fast_config());
        let cancelled = AtomicBool::new(false);
        client
            .generate_image_bytes("a cup", &cancelled)
            .await
            .expect("image bytes");
        let body = server.last_images_body().await.expect("images body");
        assert!(body.get("model").is_none(), "model field leaked in: {body}");
    }

    #[tokio::test]
    async fn downloads_same_host_url_but_refuses_other_hosts() {
        let server = MockOpenAiServer::start(OpenAiMode::ImagesUrl).await;
        let client =
            OpenAiImageClient::new(&server.base_url(), None, None).with_config(fast_config());
        let cancelled = AtomicBool::new(false);
        let bytes = client
            .generate_image_bytes("a cup", &cancelled)
            .await
            .expect("same-host download");
        assert_eq!(bytes, fixture_png_1x1());

        let other = MockOpenAiServer::start(OpenAiMode::ImagesOtherHost).await;
        let client =
            OpenAiImageClient::new(&other.base_url(), None, None).with_config(fast_config());
        let err = client
            .generate_image_bytes("a cup", &cancelled)
            .await
            .expect_err("other host refused");
        assert!(err.contains("somewhere else"), "err: {err}");
    }

    #[tokio::test]
    async fn status_errors_are_plain_and_never_echo_the_key() {
        for (mode, needle) in [
            (OpenAiMode::ImagesAuthFail, "didn't accept the key"),
            (OpenAiMode::ImagesRateLimit, "slow down"),
            (OpenAiMode::ImagesServerError, "having trouble"),
        ] {
            let server = MockOpenAiServer::start(mode).await;
            let client = OpenAiImageClient::new(
                &server.base_url(),
                Some("super-secret-key".to_string()),
                Some("muse-image-1.0".to_string()),
            )
            .with_config(fast_config());
            let cancelled = AtomicBool::new(false);
            let err = client
                .generate_image_bytes("a cup", &cancelled)
                .await
                .expect_err("status failure");
            assert!(err.contains(needle), "{needle} in: {err}");
            assert!(!err.contains("super-secret-key"), "key leaked: {err}");
        }
    }

    #[tokio::test]
    async fn cancelled_generation_sends_nothing() {
        let server = MockOpenAiServer::start(OpenAiMode::ImagesB64).await;
        let client =
            OpenAiImageClient::new(&server.base_url(), None, None).with_config(fast_config());
        let cancelled = AtomicBool::new(true);
        let err = client
            .generate_image_bytes("a cup", &cancelled)
            .await
            .expect_err("cancelled");
        assert!(err.contains("cancelled"), "err: {err}");
        assert_eq!(server.images_request_count().await, 0);
    }

    #[test]
    fn endpoint_check_uses_the_parsed_path_and_preserves_the_query() {
        let client =
            OpenAiImageClient::new("http://127.0.0.1:9/v1/images/generations?key=x", None, None);
        assert_eq!(
            client.endpoint("images/generations"),
            "http://127.0.0.1:9/v1/images/generations?key=x"
        );
        let plain = OpenAiImageClient::new("http://127.0.0.1:9/v1?key=x", None, None);
        assert_eq!(
            plain.endpoint("images/generations"),
            "http://127.0.0.1:9/v1/images/generations?key=x"
        );
    }

    #[test]
    fn models_probe_strips_the_generations_suffix() {
        assert_eq!(
            models_probe_base_url("http://h/v1/images/generations"),
            "http://h/v1"
        );
        assert_eq!(
            models_probe_base_url("http://h/v1/images/generations?key=x"),
            "http://h/v1?key=x"
        );
        assert_eq!(models_probe_base_url("http://h/v1"), "http://h/v1");
        assert_eq!(models_probe_base_url("http://h/v1/"), "http://h/v1");
    }

    #[tokio::test]
    async fn debug_output_masks_the_key() {
        let client = OpenAiImageClient::new(
            "http://127.0.0.1:9/v1",
            Some("do-not-print".to_string()),
            None,
        );
        let rendered = format!("{client:?}");
        assert!(!rendered.contains("do-not-print"), "leaked: {rendered}");
    }
}
