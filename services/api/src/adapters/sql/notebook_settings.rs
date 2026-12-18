//! The notebook settings saved from the UI, as `notebook_settings.py` keeps them.

use std::sync::Arc;

use async_trait::async_trait;
use rusqlite::types::Value;
use rusqlite::{OptionalExtension as _, TransactionBehavior};
use vt_contracts::notebook::NotebookSettings;
use vt_contracts::validate::FromJson as _;

use super::database::{Database, write_single_row};
use crate::ports::StorageError;
use crate::ports::notebook::NotebookSettingsRepository;

pub struct SqlNotebookSettingsRepository {
    database: Arc<Database>,
}

impl SqlNotebookSettingsRepository {
    #[must_use]
    pub fn new(database: Arc<Database>) -> Self {
        Self { database }
    }
}

/// `bool(row.auto_material)`: Python's truth of what SQLite holds after the column's NUMERIC
/// affinity (`'0'` is 0, `'false'` stays text, so true).
fn truth(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Integer(int) => *int != 0,
        Value::Real(float) => *float != 0.0,
        Value::Text(text) => !text.is_empty(),
        Value::Blob(bytes) => !bytes.is_empty(),
    }
}

/// The folder as pydantic was handed it: text, `None`, or bytes, read as their UTF-8 text;
/// `None` when no field could take it (bytes that are not UTF-8).
fn folder(value: Value) -> Option<serde_json::Value> {
    Some(match value {
        Value::Null => serde_json::Value::Null,
        Value::Integer(int) => serde_json::Value::from(int),
        Value::Real(float) => serde_json::Value::from(float),
        Value::Text(text) => serde_json::Value::String(text),
        Value::Blob(bytes) => serde_json::Value::String(String::from_utf8(bytes).ok()?),
    })
}

/// The settings a row holds, if pydantic would have read them.
fn readable(folder_value: Value, auto_material: &Value) -> Option<NotebookSettings> {
    let mut object = serde_json::Map::new();
    object.insert("folder".to_owned(), folder(folder_value)?);
    object.insert(
        "auto_material".to_owned(),
        serde_json::Value::Bool(truth(auto_material)),
    );
    NotebookSettings::from_json(&serde_json::Value::Object(object)).ok()
}

#[async_trait]
impl NotebookSettingsRepository for SqlNotebookSettingsRepository {
    async fn load(&self) -> Result<Option<NotebookSettings>, StorageError> {
        let row = self
            .database
            .run(|connection| {
                connection
                    .query_row(
                        "SELECT folder, auto_material FROM notebook_settings WHERE id = 1",
                        [],
                        |row| Ok((row.get::<_, Value>(0)?, row.get::<_, Value>(1)?)),
                    )
                    .optional()
            })
            .await?;
        let Some((folder_value, auto_material)) = row else {
            return Ok(None);
        };
        let settings = readable(folder_value, &auto_material);
        if settings.is_none() {
            tracing::warn!("Ignoring unreadable saved notebook settings");
        }
        Ok(settings)
    }

    async fn save(&self, settings: &NotebookSettings) -> Result<(), StorageError> {
        let settings = settings.clone();
        self.database
            .run(move |connection| {
                let transaction =
                    connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
                write_single_row(
                    &transaction,
                    "notebook_settings",
                    &[
                        ("folder", &settings.folder),
                        ("auto_material", &settings.auto_material),
                    ],
                )?;
                transaction.commit()
            })
            .await
    }
}
