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

impl OpenAiImageClient {
    pub fn new(base_url: &str, api_key: Option<String>, model: Option<String>) -> Self {
        OpenAiImageClient {
            base_url: base_url.trim().trim_end_matches('/').to_string(),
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
        if self.base_url.ends_with("/images/generations") && suffix == "images/generations" {
            return self.base_url.clone();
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
        OpenAiCompatibleProvider::new(&self.base_url, "probe", self.api_key.clone())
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
        if self.api_key.is_some() {
            net::validate_credential_destination(&url)?;
        }
        let mut body = serde_json::json!({
            "prompt": prompt,
            "n": 1,
            "size": "1024x1024",
            "response_format": "b64_json",
        });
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
                _ = async {
                    while !cancelled.load(Ordering::SeqCst) {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                } => {
                    return Err("cancelled".to_string());
                }
                result = request.send() => result,
            };
            let response = match send {
                Ok(response) => response,
                Err(error) => {
                    if (error.is_connect() || error.is_timeout())
                        && attempt < self.config.max_connect_retries
                    {
                        attempt += 1;
                        tokio::time::sleep(Duration::from_millis(200u64 << attempt.min(4))).await;
                        continue;
                    }
                    return Err(net::plain_transport_error(&error));
                }
            };
            if !response.status().is_success() {
                let status = response.status();
                drop(response);
                return Err(net::plain_status_error(status));
            }
            let value: serde_json::Value = match response.json().await {
                Ok(value) => value,
                Err(_) => return Err(READ_ERROR.to_string()),
            };
            let first = value
                .get("data")
                .and_then(serde_json::Value::as_array)
                .and_then(|items| items.first());
            let Some(first) = first else {
                return Err(READ_ERROR.to_string());
            };
            if let Some(b64) = first.get("b64_json").and_then(serde_json::Value::as_str) {
                return base64::engine::general_purpose::STANDARD
                    .decode(b64.trim())
                    .map_err(|_| READ_ERROR.to_string());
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
        if cancelled.load(Ordering::SeqCst) {
            return Err("cancelled".to_string());
        }
        let client = self.client()?;
        let response = tokio::select! {
            biased;
            _ = async {
                while !cancelled.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            } => {
                return Err("cancelled".to_string());
            }
            result = client.get(target).send() => result,
        };
        let response = response.map_err(|error| net::plain_transport_error(&error))?;
        if !response.status().is_success() {
            return Err(net::plain_status_error(response.status()));
        }
        response
            .bytes()
            .await
            .map(|b| b.to_vec())
            .map_err(|_| READ_ERROR.to_string())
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
