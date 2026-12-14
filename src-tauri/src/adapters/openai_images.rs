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
async fn wait_for_cancel(cancelled: &AtomicBool) {
    while !cancelled.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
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
                    crate::diag::log("picture", &format!("image request failed to send: {error}"));
                    return Err(net::plain_transport_error(&error));
                }
            };
            if !response.status().is_success() {
                let status = response.status();
                // The chat gets the plain sentence; the local log
                // gets the service's own words so the cause can be
                // found (bounded, redacted, never the address).
                let detail = read_limited_body(response, 16 * 1024, cancelled)
                    .await
                    .map(|bytes| crate::diag::body_excerpt(&bytes))
                    .unwrap_or_else(|_| "(reply unreadable)".to_string());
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
                            crate::diag::body_excerpt(&body_bytes)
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
                        crate::diag::body_excerpt(&body_bytes)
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
