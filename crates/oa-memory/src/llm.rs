//! What memory needs from the outside world, as traits the app (or a test) supplies, plus
//! adapters over `oa-llm`.

use std::{future::Future, pin::Pin, sync::Arc};

use oa_llm::{
    ChatMessage, ChatModel, ChatRequest, ContentPart, ModelConfig, ModelProfile, StopReason, ThinkingLevel,
};
use tokio_util::sync::CancellationToken;

use crate::{model::Millis, store_aux::Cursor};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A finished completion. `truncated` means the model ran out of room before answering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    pub text: String,
    pub truncated: bool,
}

/// The chat model used for extraction, topic adjudication and consolidation. Calls are
/// classification jobs: temperature 0, no thinking, JSON out.
pub trait MemoryChat: Send + Sync {
    fn complete<'a>(
        &'a self,
        system: &'a str,
        user: &'a str,
        max_tokens: u32,
    ) -> BoxFuture<'a, Result<Completion, String>>;
}

/// Text embeddings for semantic recall. Vectors from different models are never compared.
pub trait Embedder: Send + Sync {
    fn model_id(&self) -> &str;
    fn embed<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Result<Vec<f32>, String>>;
}

/// One message of a conversation, as stored by the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptMessage {
    pub id: String,
    /// Only the user's own messages are ever distilled.
    pub from_user: bool,
    pub content: String,
    pub at: Millis,
}

/// Read access to the app's conversation store.
pub trait Transcript: Send + Sync {
    /// Messages of both roles strictly after `after` (by time, then id), oldest first.
    ///
    /// # Errors
    /// A description of why the store could not be read; the run is retried later.
    fn messages_after(
        &self,
        session: &str,
        after: Option<&Cursor>,
        limit: usize,
    ) -> Result<Vec<TranscriptMessage>, String>;

    /// The user's messages strictly before `at`, oldest first (the newest `limit`).
    ///
    /// # Errors
    /// As [`messages_after`](Self::messages_after).
    fn user_messages_before(
        &self,
        session: &str,
        at: Millis,
        limit: usize,
    ) -> Result<Vec<TranscriptMessage>, String>;
}

pub trait Clock: Send + Sync {
    fn now(&self) -> Millis;
}

/// Wall-clock time.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Millis {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        i64::try_from(now.as_millis()).unwrap_or(i64::MAX)
    }
}

/// [`MemoryChat`] over the user's selected model.
pub struct ProfileChat(pub Arc<ModelProfile>);

impl MemoryChat for ProfileChat {
    fn complete<'a>(
        &'a self,
        system: &'a str,
        user: &'a str,
        max_tokens: u32,
    ) -> BoxFuture<'a, Result<Completion, String>> {
        Box::pin(async move {
            let mut config = self.0.config().clone();
            // A reasoning model spends the whole budget thinking and returns nothing.
            config.thinking = ThinkingLevel::Off;
            let client = oa_llm::client(config).map_err(|e| e.to_string())?;
            let request = ChatRequest {
                messages: vec![
                    ChatMessage::System(system.to_owned()),
                    ChatMessage::User(vec![ContentPart::Text(user.to_owned())]),
                ],
                tools: Vec::new(),
                temperature: Some(0.0),
                max_tokens: Some(max_tokens),
            };
            let stream = client
                .stream(request, CancellationToken::new())
                .await
                .map_err(|e| e.to_string())?;
            let response = oa_llm::collect(stream, |_| {}).await.map_err(|e| e.to_string())?;
            let truncated = response.stop == Some(StopReason::MaxTokens) || response.text.trim().is_empty();
            Ok(Completion {
                text: response.text,
                truncated,
            })
        })
    }
}

/// [`Embedder`] over an OpenAI-compatible `/embeddings` profile (`kb.embedding_profile`).
pub struct ProfileEmbedder(pub ModelConfig);

impl Embedder for ProfileEmbedder {
    fn model_id(&self) -> &str {
        &self.0.model
    }

    fn embed<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Result<Vec<f32>, String>> {
        Box::pin(async move {
            let vectors = oa_llm::embeddings::embed(&self.0, &[text.to_owned()])
                .await
                .map_err(|e| e.to_string())?;
            vectors
                .into_iter()
                .next()
                .ok_or_else(|| "no vector returned".to_owned())
        })
    }
}
