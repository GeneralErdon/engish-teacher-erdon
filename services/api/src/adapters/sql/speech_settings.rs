//! The speech settings saved from the UI.

use std::sync::Arc;

use async_trait::async_trait;
use rusqlite::types::Value;
use rusqlite::{OptionalExtension, TransactionBehavior};
use vt_contracts::speech::SpeechSettings;
use vt_contracts::validate::FromJson;

use super::database::{Database, write_single_row};
use crate::ports::StorageError;
use crate::ports::speech::SpeechSettingsRepository;

pub struct SqlSpeechSettingsRepository {
    database: Arc<Database>,
}

impl SqlSpeechSettingsRepository {
    #[must_use]
    pub fn new(database: Arc<Database>) -> Self {
        Self { database }
    }
}

/// The columns, in `SpeechSettings`' order (`model_dump()`'s).
const COLUMNS: [&str; 7] = [
    "stt_model",
    "stt_engine",
    "stt_gpu_model",
    "tts_model",
    "tts_voice",
    "tts_speed",
    "max_turn_s",
];

/// A column's value as pydantic was handed it: text, a number, `None`, or bytes, which its lax
/// mode reads as their UTF-8 text in a `str`, `int` or `float` field but never as a `Literal`.
/// `None` when no field could take it (bytes that are not UTF-8, or bytes for `stt_engine`).
fn as_json(column: &str, value: Value) -> Option<serde_json::Value> {
    Some(match value {
        Value::Null => serde_json::Value::Null,
        Value::Integer(int) => serde_json::Value::from(int),
        Value::Real(float) => serde_json::Value::from(float),
        Value::Text(text) => serde_json::Value::String(text),
        Value::Blob(_) if column == "stt_engine" => return None,
        Value::Blob(bytes) => serde_json::Value::String(String::from_utf8(bytes).ok()?),
    })
}

/// The settings a row holds, if pydantic would have read them (`model_validate` in lax mode).
fn readable(row: Vec<Value>) -> Option<SpeechSettings> {
    let mut object = serde_json::Map::new();
    for (column, value) in COLUMNS.into_iter().zip(row) {
        object.insert(column.to_owned(), as_json(column, value)?);
    }
    SpeechSettings::from_json(&serde_json::Value::Object(object)).ok()
}

#[async_trait]
impl SpeechSettingsRepository for SqlSpeechSettingsRepository {
    async fn load(&self) -> Result<Option<SpeechSettings>, StorageError> {
        let row = self
            .database
            .run(|connection| {
                connection
                    .query_row(
                        &format!(
                            "SELECT {} FROM speech_settings WHERE id = 1",
                            COLUMNS.join(", ")
                        ),
                        [],
                        |row| {
                            (0..COLUMNS.len())
                                .map(|at| row.get::<_, Value>(at))
                                .collect()
                        },
                    )
                    .optional()
            })
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let settings = readable(row);
        if settings.is_none() {
            tracing::warn!("Ignoring unreadable saved speech settings");
        }
        Ok(settings)
    }

    async fn save(&self, settings: &SpeechSettings) -> Result<(), StorageError> {
        let settings = settings.clone();
        self.database
            .run(move |connection| {
                let transaction =
                    connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
                write_single_row(
                    &transaction,
                    "speech_settings",
                    &[
                        ("stt_model", &settings.stt_model),
                        ("stt_engine", &settings.stt_engine.as_str()),
                        ("stt_gpu_model", &settings.stt_gpu_model),
                        ("tts_model", &settings.tts_model),
                        ("tts_voice", &settings.tts_voice),
                        ("tts_speed", &settings.tts_speed),
                        ("max_turn_s", &settings.max_turn_s),
                    ],
                )?;
                transaction.commit()
            })
            .await
    }
}
