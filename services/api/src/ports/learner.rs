//! Port for the learner profile saved from the UI.

use async_trait::async_trait;
use vt_contracts::learner::LearnerProfile;

use super::StorageError;

#[async_trait]
pub trait LearnerProfileRepository: Send + Sync {
    /// The saved profile, or `None` when nothing usable is saved (the environment's apply).
    async fn load(&self) -> Result<Option<LearnerProfile>, StorageError>;

    async fn save(&self, profile: &LearnerProfile) -> Result<(), StorageError>;
}
