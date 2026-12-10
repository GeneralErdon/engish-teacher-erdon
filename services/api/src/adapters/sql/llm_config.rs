//! Registered chat model providers and the task assignments, saved from the UI. Each API key is
//! sealed in its own column, bound to its provider's id and URL. The environment's provider
//! (`VT_LLM_*`) is never stored: tasks may point at it.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use rusqlite::TransactionBehavior;
use rusqlite::types::Value;
use vt_contracts::llm::{LlmTask, ProviderKind};
use vt_contracts::validate::Literal;

use super::database::Database;
use crate::domain::llm::{RegisteredProvider, SavedLlmSettings, TaskAssignment};
use crate::ports::StorageError;
use crate::ports::llm::LlmConfigRepository;
use crate::secret::Secret;

/// What a sealed key is bound to: moved to another provider or URL, it does not open.
#[must_use]
pub fn key_context(provider_id: &str, base_url: &str) -> String {
    format!("llm_providers.api_key|{provider_id}|{base_url}")
}

pub struct SqlLlmConfigRepository {
    database: Arc<Database>,
}

impl SqlLlmConfigRepository {
    #[must_use]
    pub fn new(database: Arc<Database>) -> Self {
        Self { database }
    }

    /// The key a row holds, or none when it has none or it cannot be opened (logged once,
    /// naming the provider, never the key).
    fn api_key(&self, row: &ProviderRow) -> Secret {
        let sealed: &[u8] = match &row.api_key {
            Value::Null => return Secret::default(),
            Value::Blob(bytes) => bytes,
            Value::Text(text) => text.as_bytes(),
            Value::Integer(_) | Value::Real(_) => &[],
        };
        let opened = self
            .database
            .secrets()
            .open(sealed, &key_context(&row.id, &row.base_url));
        if let Ok(key) = opened {
            Secret::new(key)
        } else {
            tracing::error!(
                "The saved API key for {} cannot be decrypted: enter it again",
                row.name
            );
            Secret::default()
        }
    }
}

/// The text a column holds, if it holds text.
fn as_text(value: &Value) -> Option<&str> {
    match value {
        Value::Text(text) => Some(text),
        _ => None,
    }
}

/// A stored value for a log line, as Python's `repr` shows it: `'text'`, `b'bytes'`, a number.
fn shown(value: &Value) -> String {
    match value {
        Value::Null => "None".to_owned(),
        Value::Integer(number) => number.to_string(),
        Value::Real(number) => number.to_string(),
        Value::Text(text) => format!("'{text}'"),
        Value::Blob(bytes) => format!("b'{}'", bytes.escape_ascii()),
    }
}

/// A provider as stored.
struct ProviderRow {
    id: String,
    name: String,
    /// Read as stored: a value that is not text is no kind this version knows.
    kind: Value,
    base_url: String,
    api_key: Value,
}

/// A task assignment as stored.
struct TaskRow {
    /// Read as stored: a value that is not text is no task this version knows.
    task: Value,
    provider_id: String,
    model: String,
}

/// A provider ready to store: its key sealed already.
struct NewProviderRow {
    id: String,
    name: String,
    kind: &'static str,
    base_url: String,
    api_key: Option<Vec<u8>>,
}

#[async_trait]
impl LlmConfigRepository for SqlLlmConfigRepository {
    async fn load(&self) -> Result<Option<SavedLlmSettings>, StorageError> {
        // One read transaction: a save another connection commits in between cannot mix in.
        let (provider_rows, task_rows) = self
            .database
            .run(|connection| {
                let transaction = connection.transaction()?;
                let providers = transaction
                    .prepare(
                        "SELECT id, name, kind, base_url, api_key FROM llm_providers \
                         ORDER BY position",
                    )?
                    .query_map([], |row| {
                        Ok(ProviderRow {
                            id: row.get(0)?,
                            name: row.get(1)?,
                            kind: row.get(2)?,
                            base_url: row.get(3)?,
                            api_key: row.get(4)?,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let tasks = transaction
                    .prepare("SELECT task, provider_id, model FROM llm_tasks")?
                    .query_map([], |row| {
                        Ok(TaskRow {
                            task: row.get(0)?,
                            provider_id: row.get(1)?,
                            model: row.get(2)?,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                transaction.commit()?;
                Ok((providers, tasks))
            })
            .await?;
        if provider_rows.is_empty() && task_rows.is_empty() {
            return Ok(None);
        }

        let mut providers = Vec::with_capacity(provider_rows.len());
        for row in &provider_rows {
            let Some(kind) = as_text(&row.kind).and_then(ProviderKind::parse) else {
                tracing::warn!(
                    "Ignoring the saved provider '{}': unknown kind {}",
                    row.name,
                    shown(&row.kind)
                );
                continue;
            };
            providers.push(RegisteredProvider {
                id: row.id.clone(),
                name: row.name.clone(),
                kind,
                base_url: row.base_url.clone(),
                api_key: self.api_key(row),
                from_environment: false,
            });
        }
        let mut tasks = BTreeMap::new();
        for row in task_rows {
            let Some(task) = as_text(&row.task).and_then(LlmTask::parse) else {
                tracing::warn!(
                    "Ignoring the saved settings of unknown task {}",
                    shown(&row.task)
                );
                continue;
            };
            tasks.insert(
                task,
                TaskAssignment {
                    provider_id: row.provider_id,
                    model: row.model,
                },
            );
        }
        Ok(Some(SavedLlmSettings { providers, tasks }))
    }

    async fn save(&self, settings: &SavedLlmSettings) -> Result<(), StorageError> {
        let secrets = self.database.secrets();
        let providers: Vec<NewProviderRow> = settings
            .providers
            .iter()
            .map(|provider| NewProviderRow {
                id: provider.id.clone(),
                name: provider.name.clone(),
                kind: provider.kind.as_str(),
                base_url: provider.base_url.clone(),
                api_key: (!provider.api_key.is_empty()).then(|| {
                    secrets.seal(
                        provider.api_key.expose(),
                        &key_context(&provider.id, &provider.base_url),
                    )
                }),
            })
            .collect();
        let tasks: Vec<(&'static str, String, String)> = settings
            .tasks
            .iter()
            .map(|(task, assignment)| {
                (
                    task.as_str(),
                    assignment.provider_id.clone(),
                    assignment.model.clone(),
                )
            })
            .collect();
        self.database
            .run(move |connection| {
                let transaction =
                    connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
                transaction.execute("DELETE FROM llm_tasks", [])?;
                transaction.execute("DELETE FROM llm_providers", [])?;
                for (position, provider) in (0_i64..).zip(&providers) {
                    transaction.execute(
                        "INSERT INTO llm_providers (id, position, name, kind, base_url, api_key) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        rusqlite::params![
                            provider.id,
                            position,
                            provider.name,
                            provider.kind,
                            provider.base_url,
                            provider.api_key
                        ],
                    )?;
                }
                for (task, provider_id, model) in &tasks {
                    transaction.execute(
                        "INSERT INTO llm_tasks (task, provider_id, model) VALUES (?1, ?2, ?3)",
                        rusqlite::params![task, provider_id, model],
                    )?;
                }
                transaction.commit()
            })
            .await
    }

    async fn clear(&self) -> Result<(), StorageError> {
        self.database
            .run(|connection| {
                let transaction =
                    connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
                transaction.execute("DELETE FROM llm_tasks", [])?;
                transaction.execute("DELETE FROM llm_providers", [])?;
                transaction.commit()
            })
            .await
    }
}
