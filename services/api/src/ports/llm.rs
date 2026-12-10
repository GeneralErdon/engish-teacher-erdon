//! Ports for storing the chat model settings (the chat models themselves arrive in Task 6).

use async_trait::async_trait;

use super::StorageError;
use crate::domain::llm::SavedLlmSettings;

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
