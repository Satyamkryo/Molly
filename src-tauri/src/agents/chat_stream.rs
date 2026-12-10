//! Chat streaming behind a provider trait.
//!
//! Milestone 0 ships [`FakeChatProvider`], a deterministic stand-in that
//! streams a canned reply token by token. In Milestone 2 an
//! OpenAI-compatible streaming provider implements the same
//! [`ChatStreamProvider`] trait and nothing above this module changes:
//! the Tauri command only forwards tokens from the channel to the UI.

use async_trait::async_trait;
use tokio::sync::mpsc;
use tokio::time::{sleep, Duration};

/// One message in a chat exchange, shaped like provider APIs expect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

impl ChatMessage {
    pub fn user(content: &str) -> Self {
        Self {
            role: "user".to_string(),
            content: content.to_string(),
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
