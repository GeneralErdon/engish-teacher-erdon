//! The use cases: what the HTTP routes call. They hold the rules' order and the ports, not the
//! wire formats.

pub mod downloads;
pub mod exercise_checks;
pub mod folder_cache;
pub mod learner;
pub mod library;
pub mod llm;
pub mod notebook;
pub mod notebook_worker;
pub mod provider_gate;
pub mod session_notebook;
pub mod speech;

use crate::domain::llm::{ProviderError, SettingsError};
use crate::ports::StorageError;

/// A use case failed: settings the user cannot save, a provider call, or the settings store.
#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    #[error(transparent)]
    Settings(#[from] SettingsError),
    #[error(transparent)]
    Provider(#[from] ProviderError),
    #[error(transparent)]
    Storage(#[from] StorageError),
}
