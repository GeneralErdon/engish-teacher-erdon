//! The learner's level and how corrections are explained: saved from the UI, defaults from
//! `VT_LEARNER_*`.

use std::sync::Arc;

use vt_contracts::learner::{LearnerProfile, LearnerProfileView, Source};

use crate::ports::StorageError;
use crate::ports::learner::LearnerProfileRepository;

pub struct LearnerService {
    repository: Arc<dyn LearnerProfileRepository>,
    environment: LearnerProfile,
    native_language: String,
}

impl LearnerService {
    /// `environment`: the profile from `VT_LEARNER_LEVEL` and `VT_LEARNER_EXPLANATIONS`.
    #[must_use]
    pub fn new(
        repository: Arc<dyn LearnerProfileRepository>,
        environment: LearnerProfile,
        native_language: String,
    ) -> Self {
        Self {
            repository,
            environment,
            native_language,
        }
    }

    /// `VT_LEARNER_L1`.
    #[must_use]
    pub fn native_language(&self) -> &str {
        &self.native_language
    }

    /// The saved profile, else the environment's.
    ///
    /// # Errors
    /// The settings store failed.
    pub async fn profile(&self) -> Result<LearnerProfile, StorageError> {
        Ok(self
            .repository
            .load()
            .await?
            .unwrap_or_else(|| self.environment.clone()))
    }

    /// The profile as the UI shows it, with where it comes from.
    ///
    /// # Errors
    /// The settings store failed.
    pub async fn view(&self) -> Result<LearnerProfileView, StorageError> {
        Ok(match self.repository.load().await? {
            Some(saved) => self.view_of(&saved, Source::Saved),
            None => self.view_of(&self.environment, Source::Environment),
        })
    }

    /// Saves `profile` and returns its view.
    ///
    /// # Errors
    /// The settings store failed.
    pub async fn save(&self, profile: LearnerProfile) -> Result<LearnerProfileView, StorageError> {
        self.repository.save(&profile).await?;
        Ok(self.view_of(&profile, Source::Saved))
    }

    fn view_of(&self, profile: &LearnerProfile, source: Source) -> LearnerProfileView {
        LearnerProfileView {
            level: profile.level,
            explanations: profile.explanations,
            native_language: self.native_language.clone(),
            source,
        }
    }
}
