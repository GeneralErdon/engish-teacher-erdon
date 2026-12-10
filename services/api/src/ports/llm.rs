//! Ports for chat models and for storing the provider settings.

use std::sync::Arc;

use async_trait::async_trait;
use futures::stream::BoxStream;

use super::StorageError;
use crate::domain::llm::{ChatMessage, ProviderConfig, ProviderError, SavedLlmSettings};

/// Registered providers and task assignments saved from the UI. Keys are stored here, so the
/// store must not be world-readable. The environment's provider is never stored.
#[async_trait]
pub trait LlmConfigRepository: Send + Sync {
    /// The saved settings, or `None` if nothing is saved (no provider and no task).
    async fn load(&self) -> Result<Option<SavedLlmSettings>, StorageError>;

    /// Replaces everything saved with `settings`.
    async fn save(&self, settings: &SavedLlmSettings) -> Result<(), StorageError>;

    /// Removes every provider and task assignment.
    async fn clear(&self) -> Result<(), StorageError>;
}

/// One provider and model. Every call fails with a [`ProviderError`] a user can act on.
#[async_trait]
pub trait ChatModel: Send + Sync {
    /// The reply as text chunks, as the provider produces them. `max_tokens = None` leaves the
    /// limit to the provider where the protocol allows it.
    fn stream(
        &self,
        messages: Vec<ChatMessage>,
        max_tokens: Option<u32>,
    ) -> BoxStream<'static, Result<String, ProviderError>>;

    /// The model ids the provider offers, sorted.
    async fn list_models(&self) -> Result<Vec<String>, ProviderError>;
}

/// Builds the chat model for a provider's wire protocol.
pub trait ChatModelFactory: Send + Sync {
    fn create(&self, provider: &ProviderConfig) -> Arc<dyn ChatModel>;
}
