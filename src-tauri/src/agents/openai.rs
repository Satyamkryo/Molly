//! OpenAI-compatible chat provider (Architecture section 7.1):
//! streaming chat completions over SSE, image input, function
//! calling, and model-list fetching for the catalog. One
//! implementation covers every service that follows the format.
//!
//! All HTTP goes through the shared client factory and error
//! templates in [`crate::net`]. Errors returned from here are plain
//! sentences: no status body, address, or key ever appears (the key
//! is masked from this struct's `Debug` output too). Reconnects
//! happen only before the first token, so a dropped stream can never
//! replay text the user already saw.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::timeout;

use super::chat_stream::{ChatMessage, ChatStreamProvider, ToolCall, ToolDefinition};
use crate::models::{reported_3d_output, reported_image_output, reported_vision};
use crate::net;

/// Raw model entry as a provider reported it, before catalog rules.
#[derive(Debug, Clone, PartialEq)]
pub struct RawModel {
    pub id: String,
    /// `Some(true/false)` when the provider reported input types,
    /// `None` when it did not (the catalog then consults the
    /// built-in known-vision list).
    pub vision: Option<bool>,
    /// `Some(true/false)` when the provider reported output types
    /// including images, `None` when it did not.
    pub image_output: Option<bool>,
    /// `Some(true/false)` when the provider reported 3D/GLB
    /// outputs, `None` when it did not.
    pub model3d_output: Option<bool>,
}

/// Tuning for an [`OpenAiCompatibleProvider`]. Defaults: 10 s to
/// connect, 30 s without a streamed chunk before the reply is
/// declared timed out, up to 2 reconnects before the first token.
#[derive(Debug, Clone)]
pub struct OpenAiConfig {
    pub connect_timeout: Duration,
    pub idle_timeout: Duration,
    pub max_connect_retries: u32,
}

impl Default for OpenAiConfig {
    fn default() -> Self {
        OpenAiConfig {
            connect_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(30),
            max_connect_retries: 2,
        }
    }
}

/// A chat provider for one OpenAI-compatible base URL and model.
pub struct OpenAiCompatibleProvider {
    base_url: String,
    model: String,
    api_key: Option<String>,
    config: OpenAiConfig,
}

impl fmt::Debug for OpenAiCompatibleProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiCompatibleProvider")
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

impl OpenAiCompatibleProvider {
    pub fn new(base_url: &str, model: &str, api_key: Option<String>) -> Self {
        OpenAiCompatibleProvider {
            base_url: crate::net::normalize_base_url(base_url),
            model: model.trim().to_string(),
            api_key: api_key.filter(|k| !k.trim().is_empty()),
            config: OpenAiConfig::default(),
        }
    }

    pub fn with_config(mut self, config: OpenAiConfig) -> Self {
        self.config = config;
        self
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    fn endpoint(&self, suffix: &str) -> String {
        // Compare the parsed path, not the whole URL string: a
        // query string after the endpoint must not defeat the
        // already-at-the-endpoint check (and is preserved).
        if let Ok(url) = reqwest::Url::parse(&self.base_url) {
            let path = url.path().trim_end_matches('/');
            if (suffix == "chat/completions" && path.ends_with("/chat/completions"))
                || (suffix == "models" && path.ends_with("/models"))
            {
                return self.base_url.clone();
            }
        } else if (self.base_url.ends_with("/chat/completions") && suffix == "chat/completions")
            || (self.base_url.ends_with("/models") && suffix == "models")
        {
            return self.base_url.clone();
        }
        net::join_url(&self.base_url, suffix)
    }

    fn client(&self) -> Result<reqwest::Client, String> {
        // The request timeout is generous here; the streaming loop
        // enforces the idle timeout chunk by chunk. Connection
        // timeout bounds the first byte.
        net::build_client(self.config.connect_timeout, Duration::from_secs(300))
    }

    /// Fetches the provider's model list and reports, per model,
    /// whether the provider itself said it accepts image input.
    /// Used by the catalog and by connection tests. Retries are for
    /// this safe GET only.
    pub async fn list_models(&self) -> Result<Vec<RawModel>, String> {
        let client = self.client()?;
        let url = self.endpoint("models");
        // Credentials only ever go to HTTPS (or loopback HTTP):
        // a credential-bearing query counts as a credential even
        // with no bearer key configured.
        if self.api_key.is_some() || net::url_has_credential_query(&url) {
            net::validate_credential_destination(&url)?;
        }
        let api_key = self.api_key.clone();
        let max_retries = self.config.max_connect_retries;
        let response = net::retry_idempotent(
            || {
                let mut req = client.get(&url);
                if let Some(key) = &api_key {
                    req = req.bearer_auth(key);
                }
                req.send()
            },
            max_retries,
        )
        .await?;
        if !response.status().is_success() {
            return Err(net::plain_status_error(response.status()));
        }
        let body: Value = response.json().await.map_err(|_| {
            "That service answered, but Molly couldn't read its model list.".to_string()
        })?;
        // Dev-only diagnosis for unrecognized modality spellings:
        // records keys and whitelisted capability fields per model
        // (never headers or credentials). Off unless explicitly set.
        if std::env::var("MOLLY_DEBUG_MODEL_SHAPES").is_ok_and(|v| v == "1") {
            eprintln!("{}", crate::models::model_list_shape_summary(&body));
        }
        Ok(parse_model_list(&body))
    }

    /// Cheap connectivity probe: the model list endpoint. Returns a
    /// plain sentence either way.
    pub async fn test_connectivity(&self) -> Result<usize, String> {
        self.list_models().await.map(|models| models.len())
    }

    fn request_body(&self, messages: &[ChatMessage], tools: &[ToolDefinition]) -> Value {
        let mut body = serde_json::json!({
            "model": self.model,
            "messages": messages.iter().map(serialize_message).collect::<Vec<_>>(),
            "stream": true,
        });
        if !tools.is_empty() {
            body["tools"] = Value::Array(
                tools
                    .iter()
                    .map(|tool| {
                        serde_json::json!({
                            "type": "function",
                            "function": {
                                "name": tool.name,
                                "description": tool.description,
                                "parameters": tool.parameters,
                            }
                        })
                    })
                    .collect(),
            );
        }
        body
    }
}

/// Serializes one message the way OpenAI-compatible APIs expect:
/// plain content as a string, and content parts (text + image URLs)
/// when images are attached.
pub fn serialize_message(message: &ChatMessage) -> Value {
    let mut parts: Vec<Value> = Vec::new();
    if !message.content.is_empty() || message.images.is_empty() {
        parts.push(serde_json::json!({"type": "text", "text": message.content}));
    }
    for image in &message.images {
        parts.push(serde_json::json!({
            "type": "image_url",
            "image_url": {"url": image},
        }));
    }
    let content: Value = if message.images.is_empty() {
        Value::String(message.content.clone())
    } else {
        Value::Array(parts)
    };
    let mut out = serde_json::json!({
        "role": message.role,
        "content": content,
    });
    if let Some(id) = &message.tool_call_id {
        out["tool_call_id"] = Value::String(id.clone());
    }
    if let Some(name) = &message.name {
        out["name"] = Value::String(name.clone());
    }
    if !message.tool_calls.is_empty() {
        out["tool_calls"] = Value::Array(
            message
                .tool_calls
                .iter()
                .map(|call| {
                    serde_json::json!({
                        "id": call.id,
                        "type": "function",
                        "function": {"name": call.name, "arguments": call.arguments},
                    })
                })
                .collect(),
        );
    }
    out
}

/// Parses a model-list payload (`{"data": [...]}`) into raw entries.
pub fn parse_model_list(body: &Value) -> Vec<RawModel> {
    let mut out = Vec::new();
    let Some(entries) = body.get("data").and_then(Value::as_array) else {
        return out;
    };
    for entry in entries {
        let Some(id) = entry.get("id").and_then(Value::as_str) else {
            continue;
        };
        out.push(RawModel {
            id: id.to_string(),
            vision: reported_vision(entry),
            image_output: reported_image_output(entry),
            model3d_output: reported_3d_output(entry),
        });
    }
    out
}

/// One parsed SSE payload from a chat stream.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SseDelta {
    pub content: String,
    /// (index, id, name, arguments-fragment) per tool-call delta.
    pub tool_calls: Vec<(usize, String, String, String)>,
}

/// Parses one `data:` payload line (without the prefix). Returns
/// `None` for `[DONE]` and unparsable lines.
pub fn parse_sse_payload(payload: &str) -> Option<SseDelta> {
    if payload.trim() == "[DONE]" {
        return None;
    }
    let value: Value = serde_json::from_str(payload).ok()?;
    let delta = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("delta"))?;
    let content = delta
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut tool_calls = Vec::new();
    if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
        for (position, call) in calls.iter().enumerate() {
            let index = call
                .get("index")
                .and_then(Value::as_u64)
                .unwrap_or(position as u64) as usize;
            let id = call
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let function = call.get("function");
            let name = function
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let arguments = function
                .and_then(|f| f.get("arguments"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            tool_calls.push((index, id, name, arguments));
        }
    }
    if content.is_empty() && tool_calls.is_empty() {
        return None;
    }
    Some(SseDelta {
        content,
        tool_calls,
    })
}

/// Folds tool-call deltas into completed calls, in first-seen order.
pub fn fold_tool_calls(deltas: &[(usize, String, String, String)]) -> Vec<ToolCall> {
    let mut by_index: BTreeMap<usize, ToolCall> = BTreeMap::new();
    let mut order: Vec<usize> = Vec::new();
    for (index, id, name, fragment) in deltas {
        if !by_index.contains_key(index) {
            order.push(*index);
            by_index.insert(
                *index,
                ToolCall {
                    id: id.clone(),
                    name: String::new(),
                    arguments: String::new(),
                },
            );
        }
        let call = by_index.get_mut(index).expect("just inserted");
        if !id.is_empty() {
            call.id = id.clone();
        }
        if !name.is_empty() {
            call.name.push_str(name);
        }
        call.arguments.push_str(fragment);
    }
    order
        .into_iter()
        .filter_map(|index| by_index.remove(&index))
        .collect()
}

#[async_trait]
impl ChatStreamProvider for OpenAiCompatibleProvider {
    async fn stream_reply(
        &self,
        messages: &[ChatMessage],
        tx: mpsc::Sender<String>,
    ) -> Result<(), String> {
        self.stream_reply_with_tools(messages, &[], tx).await?;
        Ok(())
    }

    async fn stream_reply_with_tools(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
        tx: mpsc::Sender<String>,
    ) -> Result<Vec<ToolCall>, String> {
        let client = self.client()?;
        let url = self.endpoint("chat/completions");
        if self.api_key.is_some() || net::url_has_credential_query(&url) {
            net::validate_credential_destination(&url)?;
        }
        let body = self.request_body(messages, tools);
        let mut attempt: u32 = 0;
        let mut sent_any_token = false;
        let mut tool_deltas: Vec<(usize, String, String, String)> = Vec::new();

        'attempts: loop {
            let mut request = client.post(&url).json(&body);
            if let Some(key) = &self.api_key {
                request = request.bearer_auth(key);
            }
            // Receiver closure stops the work even while the
            // request is still in flight, not only once a response
            // (or its timeout) arrives.
            let send_result = tokio::select! {
                biased;
                _ = tx.closed() => {
                    return Err("the reply was stopped".to_string());
                }
                result = timeout(self.config.connect_timeout, request.send()) => result,
            };
            let response = match send_result {
                Ok(Ok(response)) => response,
                Ok(Err(error)) => {
                    if !sent_any_token
                        && error.is_connect()
                        && attempt < self.config.max_connect_retries
                    {
                        attempt += 1;
                        let backoff = Duration::from_millis(200u64 << attempt.min(4));
                        tokio::select! {
                            biased;
                            _ = tx.closed() => {
                                return Err("the reply was stopped".to_string());
                            }
                            _ = tokio::time::sleep(backoff) => {}
                        }
                        continue 'attempts;
                    }
                    return Err(net::plain_transport_error(&error));
                }
                Err(_) => {
                    return Err("That service took too long to reply. Check that it is \
                         running and reachable, then try again."
                        .to_string());
                }
            };

            if !response.status().is_success() {
                let status = response.status();
                // Drop the error response unread (bodies can echo
                // keys, and a stalled 5xx body must not delay Stop):
                // the status alone decides retry vs. plain error.
                drop(response);
                if status.is_server_error()
                    && !sent_any_token
                    && attempt < self.config.max_connect_retries
                {
                    attempt += 1;
                    let backoff = Duration::from_millis(200u64 << attempt.min(4));
                    tokio::select! {
                        biased;
                        _ = tx.closed() => {
                            return Err("the reply was stopped".to_string());
                        }
                        _ = tokio::time::sleep(backoff) => {}
                    }
                    continue 'attempts;
                }
                return Err(net::plain_status_error(status));
            }

            let mut response = response;
            let mut buffer: Vec<u8> = Vec::new();
            let mut saw_done = false;
            loop {
                if tx.is_closed() {
                    // The user stopped the reply (receiver dropped).
                    return Err("the reply was stopped".to_string());
                }
                // Also wake the moment the receiver closes — while
                // still waiting on a chunk that may never arrive —
                // instead of only noticing at the idle timeout.
                let chunk_result = tokio::select! {
                    biased;
                    _ = tx.closed() => {
                        return Err("the reply was stopped".to_string());
                    }
                    result = timeout(self.config.idle_timeout, response.chunk()) => result,
                };
                let chunk = match chunk_result {
                    Ok(Ok(maybe_bytes)) => maybe_bytes,
                    Ok(Err(_)) => {
                        return Err(sent_or_plain(sent_any_token));
                    }
                    Err(_) => {
                        return Err("That service took too long to reply. Check that it is \
                             running and reachable, then try again."
                            .to_string());
                    }
                };
                let Some(bytes) = chunk else {
                    // HTTP EOF: success only if the protocol
                    // terminator arrived; otherwise the reply was cut.
                    if saw_done {
                        break;
                    }
                    return Err(sent_or_plain(sent_any_token));
                };
                if bytes.is_empty() {
                    if saw_done {
                        break;
                    }
                    return Err(sent_or_plain(sent_any_token));
                }
                buffer.extend_from_slice(&bytes);
                // Process complete lines; keep any partial tail.
                let mut start = 0usize;
                let mut lines: Vec<String> = Vec::new();
                for idx in 0..buffer.len() {
                    if buffer[idx] == b'\n' {
                        lines.push(
                            String::from_utf8_lossy(&buffer[start..idx])
                                .trim_end_matches('\r')
                                .to_string(),
                        );
                        start = idx + 1;
                    }
                }
                buffer.drain(..start);
                for line in lines {
                    let Some(payload) = line.strip_prefix("data:") else {
                        continue;
                    };
                    if payload.trim() == "[DONE]" {
                        // Protocol complete: finish now, without
                        // waiting for HTTP EOF or the idle timeout.
                        saw_done = true;
                        break;
                    }
                    let Some(delta) = parse_sse_payload(payload.trim()) else {
                        continue;
                    };
                    tool_deltas.extend(delta.tool_calls);
                    if !delta.content.is_empty() {
                        sent_any_token = true;
                        if tx.send(delta.content).await.is_err() {
                            return Err("the reply was stopped".to_string());
                        }
                    }
                }
                if saw_done {
                    break;
                }
            }
            break 'attempts;
        }
        Ok(fold_tool_calls(&tool_deltas))
    }
}

fn sent_or_plain(sent_any_token: bool) -> String {
    if sent_any_token {
        "The reply was interrupted. The part you have is shown above; please \
         send your message again to continue."
            .to_string()
    } else {
        "Molly couldn't reach that service just now. Check the address in \
         Settings → Models and try again."
            .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::chat_stream::ChatMessage;
    use crate::models::is_known_vision_model;
    use crate::testsupport::{MockOpenAiServer, OpenAiMode};

    fn fast_config() -> OpenAiConfig {
        OpenAiConfig {
            connect_timeout: Duration::from_secs(2),
            idle_timeout: Duration::from_millis(250),
            max_connect_retries: 2,
        }
    }

    async fn collect(
        provider: OpenAiCompatibleProvider,
        messages: &[ChatMessage],
    ) -> (Vec<String>, Result<Vec<ToolCall>, String>) {
        let (tx, mut rx) = mpsc::channel::<String>(32);
        let owned = messages.to_vec();
        let task =
            tokio::spawn(async move { provider.stream_reply_with_tools(&owned, &[], tx).await });
        let mut tokens = Vec::new();
        while let Some(token) = rx.recv().await {
            tokens.push(token);
        }
        let result = task.await.expect("provider task panicked");
        (tokens, result)
    }

    #[test]
    fn serialize_message_variants() {
        let plain = serialize_message(&ChatMessage::user("hello"));
        assert_eq!(plain["content"], Value::String("hello".to_string()));

        let with_image = serialize_message(&ChatMessage::user_with_image(
            "what is this?",
            "data:image/png;base64,AAAA",
        ));
        let parts = with_image["content"].as_array().expect("parts array");
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[1]["type"], "image_url");

        let tool = serialize_message(&ChatMessage::tool_result("call_1", "look", "a chair"));
        assert_eq!(tool["role"], "tool");
        assert_eq!(tool["tool_call_id"], "call_1");
    }

    #[test]
    fn parse_sse_and_fold_tool_calls() {
        let delta = parse_sse_payload(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"make","arguments":"{\"a\""}}]}}]}"#,
        )
        .expect("delta");
        assert_eq!(fold_tool_calls(&delta.tool_calls)[0].name, "make");
        assert!(parse_sse_payload("[DONE]").is_none());
        assert!(parse_sse_payload("not json").is_none());
    }

    #[test]
    fn known_vision_list_matches_ids_not_brands() {
        assert!(is_known_vision_model("gpt-4o"));
        assert!(is_known_vision_model("someone/gpt-4o"));
        assert!(!is_known_vision_model("gpt-3.5-turbo"));
        assert!(!is_known_vision_model("mystery-text-model"));
    }

    #[tokio::test]
    async fn streams_tokens_in_order_and_sends_key_and_images() {
        let server = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let provider = OpenAiCompatibleProvider::new(
            &server.base_url(),
            "vision-a",
            Some("test-key-123".to_string()),
        )
        .with_config(fast_config());
        let messages = vec![ChatMessage::user_with_image(
            "describe this",
            "data:image/png;base64,AAAA",
        )];
        let (tokens, result) = collect(provider, &messages).await;
        let calls = result.expect("stream ok");
        assert!(calls.is_empty());
        assert_eq!(tokens.concat(), "Hello from Molly. All good.");
        let auth = server.last_authorization().await.expect("auth header");
        assert_eq!(auth, "Bearer test-key-123");
        let body = server.last_request_body().await.expect("body");
        assert_eq!(body["model"], "vision-a");
        let parts = body["messages"][0]["content"].as_array().expect("parts");
        assert_eq!(parts[1]["type"], "image_url");
    }

    #[tokio::test]
    async fn tool_calls_are_returned_from_the_stream() {
        let server = MockOpenAiServer::start(OpenAiMode::ToolCall).await;
        let provider = OpenAiCompatibleProvider::new(&server.base_url(), "vision-a", None)
            .with_config(fast_config());
        let tools = vec![ToolDefinition {
            name: "make".to_string(),
            description: "Make a model".to_string(),
            parameters: serde_json::json!({"type": "object"}),
        }];
        let (tx, mut rx) = mpsc::channel::<String>(32);
        let messages = vec![ChatMessage::user("make a cup")];
        let task_provider = OpenAiCompatibleProvider::new(&server.base_url(), "vision-a", None)
            .with_config(fast_config());
        let result = {
            let task = tokio::spawn(async move {
                task_provider
                    .stream_reply_with_tools(&messages, &tools, tx)
                    .await
            });
            while rx.recv().await.is_some() {}
            task.await.expect("task")
        };
        let _ = provider;
        let calls = result.expect("ok");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "make_model");
        assert!(calls[0].arguments.contains("cup"));
        assert!(server.last_request_body().await.expect("body")["tools"].is_array());
    }

    #[tokio::test]
    async fn cancellation_midstream_stops_promptly() {
        let server = MockOpenAiServer::start(OpenAiMode::DripSlow).await;
        let provider = OpenAiCompatibleProvider::new(&server.base_url(), "vision-a", None)
            .with_config(fast_config());
        let (tx, mut rx) = mpsc::channel::<String>(32);
        let messages = vec![ChatMessage::user("hello")];
        let task = tokio::spawn(async move { provider.stream_reply(&messages, tx).await });
        let first = rx.recv().await.expect("first token");
        assert!(!first.is_empty());
        drop(rx);
        let result = tokio::time::timeout(Duration::from_secs(3), task)
            .await
            .expect("provider must stop after receiver drop")
            .expect("task ok");
        assert!(result.is_err(), "expected stopped error, got {result:?}");
    }

    #[tokio::test]
    async fn receiver_drop_before_first_chunk_stops_promptly() {
        // The first chunk hangs far beyond the idle timeout; dropping
        // the receiver must still stop with the stopped error, not
        // the timeout wording.
        let server = MockOpenAiServer::start(OpenAiMode::HangFirst).await;
        let provider = OpenAiCompatibleProvider::new(&server.base_url(), "vision-a", None)
            .with_config(fast_config());
        let (tx, rx) = mpsc::channel::<String>(32);
        let messages = vec![ChatMessage::user("hello")];
        let task = tokio::spawn(async move { provider.stream_reply(&messages, tx).await });
        drop(rx);
        let result = tokio::time::timeout(Duration::from_secs(3), task)
            .await
            .expect("provider must stop after receiver drop")
            .expect("task ok");
        let error = result.expect_err("stopped expected");
        assert!(error.contains("stopped"), "error: {error}");
    }

    #[tokio::test]
    async fn eof_without_done_marker_is_interrupted_not_success() {
        let server = MockOpenAiServer::start(OpenAiMode::EofWithoutDone).await;
        let provider = OpenAiCompatibleProvider::new(&server.base_url(), "vision-a", None)
            .with_config(fast_config());
        let (tokens, result) = collect(provider, &[ChatMessage::user("hi")]).await;
        assert!(!tokens.is_empty(), "tokens streamed before the cut");
        let error = result.expect_err("EOF without [DONE] must fail");
        assert!(error.contains("interrupted"), "error: {error}");
    }

    #[tokio::test]
    async fn credentials_refuse_remote_plaintext_but_allow_keyless_local() {
        // Remote http:// with a key: refused before anything sends.
        let remote =
            OpenAiCompatibleProvider::new("http://api.example.com/v1", "m", Some("k".into()));
        let list_error = remote.list_models().await.expect_err("remote http refused");
        assert!(list_error.contains("HTTPS"), "{list_error}");
        let (tx, _rx) = mpsc::channel::<String>(4);
        let stream_error = remote
            .stream_reply(&[ChatMessage::user("hi")], tx)
            .await
            .expect_err("stream refuses remote http with key");
        assert!(stream_error.contains("HTTPS"), "{stream_error}");
        // Keyless loopback still works (the documented local path).
        let server = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let local = OpenAiCompatibleProvider::new(&server.base_url(), "vision-a", None);
        assert!(!local
            .list_models()
            .await
            .expect("local keyless lists")
            .is_empty());
    }

    #[tokio::test]
    async fn idle_timeout_is_reported_plainly() {
        let server = MockOpenAiServer::start(OpenAiMode::HangFirst).await;
        let provider = OpenAiCompatibleProvider::new(&server.base_url(), "vision-a", None)
            .with_config(fast_config());
        let (_tokens, result) = collect(provider, &[ChatMessage::user("hi")]).await;
        let error = result.expect_err("timeout expected");
        assert!(error.contains("took too long"), "error: {error}");
    }

    #[tokio::test]
    async fn auth_error_never_echoes_the_key() {
        let server = MockOpenAiServer::start(OpenAiMode::UnauthorizedEchoKey).await;
        let provider = OpenAiCompatibleProvider::new(
            &server.base_url(),
            "vision-a",
            Some("super-secret-key".to_string()),
        )
        .with_config(fast_config());
        let (_tokens, result) = collect(provider, &[ChatMessage::user("hi")]).await;
        let error = result.expect_err("401 expected");
        assert!(!error.contains("super-secret-key"), "key leaked: {error}");
        assert!(error.contains("didn't accept the key"), "error: {error}");
    }

    #[tokio::test]
    async fn reconnects_before_first_token_without_replaying() {
        let server = MockOpenAiServer::start(OpenAiMode::FailFirst500).await;
        let provider = OpenAiCompatibleProvider::new(&server.base_url(), "vision-a", None)
            .with_config(fast_config());
        let (tokens, result) = collect(provider, &[ChatMessage::user("hi")]).await;
        result.expect("second attempt succeeds");
        assert_eq!(tokens.concat(), "Hello from Molly. All good.");
        assert_eq!(server.chat_request_count().await, 2);
    }

    #[tokio::test]
    async fn debug_output_masks_the_key() {
        let provider = OpenAiCompatibleProvider::new(
            "http://example.invalid/v1",
            "vision-a",
            Some("do-not-print".to_string()),
        );
        let rendered = format!("{provider:?}");
        assert!(!rendered.contains("do-not-print"), "leaked: {rendered}");
    }

    /// Follow-up A: five differently shaped `/models` lists (plus
    /// a boolean-switch shape) must all end with a picker list
    /// that agrees with the listed count — never empty while
    /// models were found, whatever spelling the provider uses.
    #[test]
    fn five_model_list_shapes_never_empty_the_picker_when_models_exist() {
        use crate::models::catalog_from_raw;

        fn run(body: serde_json::Value) -> crate::models::CatalogSelection {
            let raw = parse_model_list(&body);
            catalog_from_raw(raw.iter().map(|m| (m.id.as_str(), m.vision)))
        }
        fn ids(selection: &crate::models::CatalogSelection) -> Vec<&str> {
            selection
                .candidates
                .iter()
                .map(|c| c.model_id.as_str())
                .collect()
        }

        // 1. Modalities as string arrays.
        let s1 = run(serde_json::json!({"data": [
            {"id": "vision-a", "input_modalities": ["text", "image"]},
            {"id": "text-only-b", "input_modalities": ["text"]},
            {"id": "gpt-4o", "input_modalities": ["text", "image"]},
        ]}));
        assert!(!s1.unfiltered);
        assert_eq!(s1.listed_count, 3);
        assert_eq!(ids(&s1), vec!["vision-a", "gpt-4o"]);
        assert!(!s1.candidates.is_empty());

        // 2. Modalities as objects.
        let s2 = run(serde_json::json!({"data": [
            {"id": "vision-a", "modalities": [{"type": "image"}, {"type": "text"}]},
            {"id": "text-only-b", "modalities": [{"modality": "text"}]},
            {"id": "vision-c", "input": [{"name": "image"}]},
        ]}));
        assert!(!s2.unfiltered);
        assert_eq!(s2.listed_count, 3);
        assert_eq!(ids(&s2), vec!["vision-a", "vision-c"]);

        // 3. A capabilities object (booleans + nested input list).
        let s3 = run(serde_json::json!({"data": [
            {"id": "vision-a", "capabilities": {"vision": true}},
            {"id": "text-only-b", "capabilities": {"vision": false}},
            {"id": "vision-c", "capabilities": {"input": ["text", "image"]}},
        ]}));
        assert!(!s3.unfiltered);
        assert_eq!(s3.listed_count, 3);
        assert_eq!(ids(&s3), vec!["vision-a", "vision-c"]);

        // 4. No modality info at all, with non-chat ids mixed in:
        // the unfiltered fallback offers the chat-like ones.
        let s4 = run(serde_json::json!({"data": [
            {"id": "chat-a"},
            {"id": "someone/chat-b"},
            {"id": "example-embedding-model"},
            {"id": "example-tts-voice"},
            {"id": "example-text-to-image"},
            {"id": "example-moderation"},
            {"id": "example-reranker"},
        ]}));
        assert!(s4.unfiltered);
        assert_eq!(s4.listed_count, 7);
        assert_eq!(ids(&s4), vec!["chat-a", "someone/chat-b"]);
        assert!(s4.candidates.iter().all(|c| c.source == "unreported"));

        // 5. Explicit text-only mixed with unknowns: filtered
        // rule — known-list unknowns in, mystery unknowns out.
        let s5 = run(serde_json::json!({"data": [
            {"id": "text-only-b", "input_modalities": ["text"]},
            {"id": "muse-ember-1.1"},
            {"id": "mystery-model"},
            {"id": "vision-a", "supported_input_types": ["image", "text"]},
        ]}));
        assert!(!s5.unfiltered);
        assert_eq!(s5.listed_count, 4);
        assert_eq!(ids(&s5), vec!["muse-ember-1.1", "vision-a"]);

        // 6. Boolean switches and an architecture string modality.
        let s6 = run(serde_json::json!({"data": [
            {"id": "vision-a", "supports_vision": true},
            {"id": "vision-b", "image_input": true},
            {"id": "text-only-b", "supports_vision": false},
            {"id": "vision-c", "architecture": {"modality": "text+image"}},
        ]}));
        assert!(!s6.unfiltered);
        assert_eq!(s6.listed_count, 4);
        assert_eq!(ids(&s6), vec!["vision-a", "vision-b", "vision-c"]);

        // Known-vision ids are a bonus, never the only path: the
        // no-info shape above filled the picker with ids that are
        // in no built-in list at all.
        assert!(!crate::models::is_known_vision_model("chat-a"));
        assert!(!s4.candidates.is_empty());
    }

    #[tokio::test]
    async fn model_list_reports_input_types() {
        let server = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let provider = OpenAiCompatibleProvider::new(&server.base_url(), "vision-a", None)
            .with_config(fast_config());
        let models = provider.list_models().await.expect("list models");
        let by_id: BTreeMap<&str, Option<bool>> =
            models.iter().map(|m| (m.id.as_str(), m.vision)).collect();
        assert_eq!(by_id.get("vision-a"), Some(&Some(true)));
        assert_eq!(by_id.get("text-only-b"), Some(&Some(false)));
        assert_eq!(by_id.get("gpt-4o"), Some(&None));
    }
}
