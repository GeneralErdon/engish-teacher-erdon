//! The learner profile saved from the UI.

use std::sync::Arc;

use async_trait::async_trait;
use rusqlite::types::Value;
use rusqlite::{OptionalExtension, TransactionBehavior};
use vt_contracts::learner::{CefrLevel, ExplanationLanguage, LearnerProfile};
use vt_contracts::validate::Literal;

use super::database::{Database, write_single_row};
use crate::ports::StorageError;
use crate::ports::learner::LearnerProfileRepository;

pub struct SqlLearnerProfileRepository {
    database: Arc<Database>,
}

impl SqlLearnerProfileRepository {
    #[must_use]
    pub fn new(database: Arc<Database>) -> Self {
        Self { database }
    }
}

/// A profile from the row's values, if they are a level and a language this version knows.
fn readable(level: &Value, explanations: &Value) -> Option<LearnerProfile> {
    let (Value::Text(level), Value::Text(explanations)) = (level, explanations) else {
        return None;
    };
    Some(LearnerProfile {
        level: CefrLevel::parse(level)?,
        explanations: ExplanationLanguage::parse(explanations)?,
    })
}

#[async_trait]
impl LearnerProfileRepository for SqlLearnerProfileRepository {
    async fn load(&self) -> Result<Option<LearnerProfile>, StorageError> {
        let row = self
            .database
            .run(|connection| {
                connection
                    .query_row(
                        "SELECT level, explanations FROM learner_profile WHERE id = 1",
                        [],
                        |row| Ok((row.get::<_, Value>(0)?, row.get::<_, Value>(1)?)),
                    )
                    .optional()
            })
            .await?;
        let Some((level, explanations)) = row else {
            return Ok(None);
        };
        let profile = readable(&level, &explanations);
        if profile.is_none() {
            tracing::warn!("Ignoring an unreadable saved learner profile");
        }
        Ok(profile)
    }

    async fn save(&self, profile: &LearnerProfile) -> Result<(), StorageError> {
        let level = profile.level.as_str();
        let explanations = profile.explanations.as_str();
        self.database
            .run(move |connection| {
                let transaction =
                    connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
                write_single_row(
                    &transaction,
                    "learner_profile",
                    &[("level", &level), ("explanations", &explanations)],
                )?;
                transaction.commit()
            })
            .await
    }
}
