//! Ports: what the services need from the outside world, as traits. The adapters implement
//! them; Android plugs in its own where the desktop's do not fit.

pub mod engines;
pub mod learner;
pub mod llm;
pub mod notebook;
pub mod speech;
pub mod system;

/// The settings store failed. Its message names what failed, never a stored value.
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    /// The database refused the operation (locked, full, damaged, a constraint).
    #[error("the settings database failed: {0}")]
    Database(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The database was closed (the api is shutting down).
    #[error("the settings database is closed")]
    Closed,
    /// The operation's thread stopped before it finished.
    #[error("a settings database operation stopped: {0}")]
    Interrupted(String),
}
