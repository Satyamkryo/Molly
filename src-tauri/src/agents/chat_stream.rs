//! Chat streaming behind a provider trait.
//!
//! [`FakeChatProvider`] is a deterministic stand-in that streams a
//! canned reply token by token (kept for tests and for offline use).
//! [`crate::agents::openai::OpenAiCompatibleProvider`] implements the
//! same trait against any OpenAI-compatible streaming endpoint.

use async_trait::async_trait;
use tokio::sync::mpsc;
use tokio::time::{sleep, Duration};

/// One function/tool a model may call. `parameters` is a JSON Schema
/// object, exactly as provider APIs expect it.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
}

/// A tool call produced by a model: an id to answer by, the tool
/// name, and its JSON arguments as text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// One message in a chat exchange, shaped like provider APIs expect.
/// `content` stays the plain text; image URLs (data URLs included)
/// ride alongside and are serialized as content parts by a provider
/// that supports them. A reply to a tool call carries `tool_call_id`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
    /// Image URLs attached to this message (may be `data:` URLs).
    pub images: Vec<String>,
    /// Tool calls made by the assistant in this message, if any.
    pub tool_calls: Vec<ToolCall>,
    /// Set on a tool-result message: the call it answers.
    pub tool_call_id: Option<String>,
    /// Set on a tool-result message: the tool that produced the result.
    pub name: Option<String>,
}

impl ChatMessage {
    pub fn system(content: &str) -> Self {
        ChatMessage {
            role: "system".to_string(),
            content: content.to_string(),
            ..Default::default()
        }
    }

    pub fn user(content: &str) -> Self {
        ChatMessage {
            role: "user".to_string(),
            content: content.to_string(),
            ..Default::default()
        }
    }

    pub fn user_with_image(content: &str, image_url: &str) -> Self {
        ChatMessage {
            role: "user".to_string(),
            content: content.to_string(),
            images: vec![image_url.to_string()],
            ..Default::default()
        }
    }

    pub fn tool_result(tool_call_id: &str, name: &str, content: &str) -> Self {
        ChatMessage {
            role: "tool".to_string(),
            content: content.to_string(),
            tool_call_id: Some(tool_call_id.to_string()),
            name: Some(name.to_string()),
            ..Default::default()
        }
    }
}

/// A source of streamed chat tokens.
///
/// Implementations send one token per channel message and return when the
/// reply is complete. The channel is bounded so a fast provider cannot run
/// arbitrarily far ahead of the UI.
#[async_trait]
pub trait ChatStreamProvider: Send + Sync {
    async fn stream_reply(
        &self,
        messages: &[ChatMessage],
        tx: mpsc::Sender<String>,
    ) -> Result<(), String>;

    /// Streams a reply for a model that may call `tools`. Text tokens
    /// go down the channel exactly like [`Self::stream_reply`]; any
    /// tool calls the model produced are returned once the stream
    /// ends. The default implementation ignores tools. Cancellation
    /// is by dropping the receiver: a closed channel stops the stream.
    async fn stream_reply_with_tools(
        &self,
        messages: &[ChatMessage],
        _tools: &[ToolDefinition],
        tx: mpsc::Sender<String>,
    ) -> Result<Vec<ToolCall>, String> {
        self.stream_reply(messages, tx).await?;
        Ok(Vec::new())
    }
}

/// Deterministic fake provider for the spike and for tests.
///
/// Builds a short reply in Molly's voice from the last user message and
/// streams it word by word with a pause before the first token.
#[derive(Debug, Clone)]
pub struct FakeChatProvider {
    pub first_token_delay_ms: u64,
    pub token_delay_ms: u64,
}

impl Default for FakeChatProvider {
    fn default() -> Self {
        Self {
            first_token_delay_ms: 100,
            token_delay_ms: 35,
        }
    }
}

impl FakeChatProvider {
    /// The full canned reply text for a conversation. Kept pure so tests
    /// can assert on it without timing involved.
    pub fn reply_text(messages: &[ChatMessage]) -> String {
        let ask = messages
            .iter()
            .rev()
            .find(|m| m.role == "user")
            .map(|m| m.content.trim().to_string())
            .unwrap_or_default();
        let topic: String = ask
            .chars()
            .filter(|c| *c != '"' && *c != '\n' && *c != '\r')
            .take(80)
            .collect();
        if topic.is_empty() {
            "I'm Molly. Tell me what you would like to make, and we will shape it together."
                .to_string()
        } else {
            format!(
                "I'm Molly. I would love to help with \"{topic}\". \
                 Tell me a little more about how you plan to use it, and we will shape it together."
            )
        }
    }

    /// Splits text into word tokens that keep their trailing space, so
    /// concatenating the tokens reproduces the input exactly.
    pub fn tokenize(text: &str) -> Vec<String> {
        text.split_inclusive(' ').map(|s| s.to_string()).collect()
    }
}

#[async_trait]
impl ChatStreamProvider for FakeChatProvider {
    async fn stream_reply(
        &self,
        messages: &[ChatMessage],
        tx: mpsc::Sender<String>,
    ) -> Result<(), String> {
        sleep(Duration::from_millis(self.first_token_delay_ms)).await;
        let tokens = Self::tokenize(&Self::reply_text(messages));
        let last = tokens.len().saturating_sub(1);
        for (index, token) in tokens.into_iter().enumerate() {
            tx.send(token)
                .await
                .map_err(|_| "chat stream receiver closed".to_string())?;
            if index < last {
                sleep(Duration::from_millis(self.token_delay_ms)).await;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn collect(provider: &FakeChatProvider, messages: &[ChatMessage]) -> Vec<String> {
        let (tx, mut rx) = mpsc::channel::<String>(32);
        let owned = messages.to_vec();
        let provider = provider.clone();
        let task = tokio::spawn(async move { provider.stream_reply(&owned, tx).await });
        let mut tokens = Vec::new();
        while let Some(token) = rx.recv().await {
            tokens.push(token);
        }
        task.await
            .expect("provider task panicked")
            .expect("stream failed");
        tokens
    }

    #[test]
    fn tokenize_round_trips() {
        let text = "I'm Molly. Let us make something.  ";
        assert_eq!(FakeChatProvider::tokenize(text).concat(), text);
    }

    #[tokio::test]
    async fn fake_provider_streams_the_full_reply_in_order() {
        let provider = FakeChatProvider {
            first_token_delay_ms: 0,
            token_delay_ms: 0,
        };
        let messages = vec![ChatMessage::user("make a treasure chest")];
        let tokens = collect(&provider, &messages).await;
        let joined = tokens.concat();
        assert_eq!(joined, FakeChatProvider::reply_text(&messages));
        assert!(tokens.len() > 5, "expected word tokens, got {tokens:?}");
        assert!(joined.contains("Molly"));
        assert!(joined.contains("treasure chest"));
    }

    #[tokio::test]
    async fn fake_provider_handles_empty_prompt() {
        let provider = FakeChatProvider {
            first_token_delay_ms: 0,
            token_delay_ms: 0,
        };
        let tokens = collect(&provider, &[]).await;
        assert!(tokens.concat().starts_with("I'm Molly."));
    }
}
