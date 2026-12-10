//! The use cases behind the `/v1/llm/*` API: the registry of providers, which provider and model
//! each task uses, model lists and connection tests; and the chat models a conversation runs on.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;
use vt_contracts::llm::{
    ConnectionTestResult, ENVIRONMENT_PROVIDER_ID, LlmSettingsView, LlmTask, ProviderConnection,
    ProviderCreate, ProviderInfo, ProviderUpdate, TaskInput, TaskTestRequest,
};
use vt_contracts::validate::python_strip;

use super::ServiceError;
use crate::domain::llm::{
    ChatMessage, LlmConfig, ProviderError, ResolvedTask, Role, SavedLlmSettings, SettingsError,
    add_provider, assign_task, listing_connection, merge_saved, presets, provider_config,
    remove_provider, resolve_task, to_view, update_provider,
};
use crate::ports::StorageError;
use crate::ports::llm::{ChatModel, ChatModelFactory, LlmConfigRepository};

/// What a connection test asks for.
pub const TEST_PROMPT: &str = "Say hello to an English learner in one short sentence.";

/// Reasoning models can think for a while before the first word; past this, a test fails.
pub const TEST_TIMEOUT: Duration = Duration::from_secs(60);

/// The longest reply a connection test shows, in characters.
pub const MAX_REPLY_CHARS: usize = 300;

/// Loads a local model ahead of the conversation (local mode); `Err` is the reason it could not.
pub type WarmUp = Arc<dyn Fn(String) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

/// A new provider id: 32 lower-case hex digits, as Python's `uuid4().hex`.
#[must_use]
pub fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// What [`LlmService`] is built from.
pub struct LlmDeps {
    pub repository: Arc<dyn LlmConfigRepository>,
    pub chat_models: Arc<dyn ChatModelFactory>,
    /// The `VT_LLM_*` variables as a config ([`crate::domain::llm::environment_config`]).
    pub environment: LlmConfig,
    /// [`new_id`] outside tests.
    pub new_id: Arc<dyn Fn() -> String + Send + Sync>,
    /// Local mode loads the conversation's local model when a conversation starts, so the first
    /// reply is not slowed by loading.
    pub warm_up: Option<WarmUp>,
}

/// The chat models a conversation runs on, one per task, resolved when it starts.
#[derive(Clone)]
pub struct SessionModels {
    pub conversation: Arc<dyn ChatModel>,
    pub conversation_task: ResolvedTask,
    pub corrections: Arc<dyn ChatModel>,
    pub corrections_task: ResolvedTask,
    /// Corrections run on another provider or model than the replies.
    pub corrections_differs: bool,
}

impl std::fmt::Debug for SessionModels {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionModels")
            .field("conversation_task", &self.conversation_task)
            .field("corrections_task", &self.corrections_task)
            .field("corrections_differs", &self.corrections_differs)
            .finish_non_exhaustive()
    }
}

/// The chat model an AI task runs on now, and the provider and model it resolved to.
#[derive(Clone)]
pub struct TaskModel {
    pub model: Arc<dyn ChatModel>,
    pub task: ResolvedTask,
}

impl std::fmt::Debug for TaskModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskModel")
            .field("task", &self.task)
            .finish_non_exhaustive()
    }
}

pub struct LlmService {
    deps: LlmDeps,
    /// One change at a time: each reads the settings, changes them and saves them whole, so two
    /// at once would lose one.
    changes: tokio::sync::Mutex<()>,
}

impl LlmService {
    #[must_use]
    pub fn new(deps: LlmDeps) -> Self {
        Self {
            deps,
            changes: tokio::sync::Mutex::new(()),
        }
    }

    /// The provider presets, in order.
    #[must_use]
    pub fn presets() -> Vec<ProviderInfo> {
        presets().to_vec()
    }

    /// The saved settings on top of the environment's provider, or the environment's alone. A
    /// saved task whose provider is gone is logged and follows the defaults.
    ///
    /// # Errors
    /// The settings store failed.
    pub async fn config(&self) -> Result<LlmConfig, StorageError> {
        let saved = self.deps.repository.load().await?;
        let Some(saved) = saved.filter(|saved| !is_empty(saved)) else {
            return Ok(self.deps.environment.clone());
        };
        let (config, dropped) = merge_saved(&self.deps.environment, &saved);
        for task in dropped {
            tracing::warn!(
                "The saved {task} task used a provider that no longer exists: it follows the \
                 defaults until you choose another"
            );
        }
        Ok(config)
    }

    /// # Errors
    /// The settings store failed.
    pub async fn view(&self) -> Result<LlmSettingsView, StorageError> {
        Ok(to_view(&self.config().await?))
    }

    /// Reads, changes and saves the settings whole, one change at a time.
    async fn change(
        &self,
        change: impl FnOnce(&LlmConfig) -> Result<LlmConfig, SettingsError>,
    ) -> Result<LlmSettingsView, ServiceError> {
        let guard = self.changes.lock().await;
        let stored = self.to_store(&change(&self.config().await?)?);
        self.deps.repository.save(&stored).await?;
        drop(guard);
        Ok(to_view(&self.as_loaded(&stored)))
    }

    /// What to save. A conversation still on the environment's own assignment is left out, so it
    /// keeps following `VT_LLM_MODEL` (and the rest of `VT_LLM_*`) after other changes.
    fn to_store(&self, config: &LlmConfig) -> SavedLlmSettings {
        let mut saved = config.saved();
        let conversation = saved.tasks.get(&LlmTask::Conversation);
        if conversation == self.deps.environment.tasks().get(&LlmTask::Conversation) {
            saved.tasks.remove(&LlmTask::Conversation);
        }
        saved
    }

    /// The settings as the next read will see them ([`LlmService::config`]).
    fn as_loaded(&self, saved: &SavedLlmSettings) -> LlmConfig {
        if is_empty(saved) {
            return self.deps.environment.clone();
        }
        merge_saved(&self.deps.environment, saved).0
    }

    /// # Errors
    /// Settings that cannot be saved, or the store failed.
    pub async fn add_provider(
        &self,
        create: &ProviderCreate,
    ) -> Result<LlmSettingsView, ServiceError> {
        self.change(|config| add_provider(config, create, &(self.deps.new_id)()))
            .await
    }

    /// # Errors
    /// An unknown provider, settings that cannot be saved, or the store failed.
    pub async fn update_provider(
        &self,
        provider_id: &str,
        update: &ProviderUpdate,
    ) -> Result<LlmSettingsView, ServiceError> {
        self.change(|config| update_provider(config, provider_id, update))
            .await
    }

    /// # Errors
    /// An unknown provider, one in use, the environment's, or the store failed.
    pub async fn remove_provider(
        &self,
        provider_id: &str,
    ) -> Result<LlmSettingsView, ServiceError> {
        self.change(|config| remove_provider(config, provider_id))
            .await
    }

    /// # Errors
    /// An unknown provider, settings that cannot be saved, or the store failed.
    pub async fn assign_task(
        &self,
        task: LlmTask,
        update: &TaskInput,
    ) -> Result<LlmSettingsView, ServiceError> {
        self.change(|config| assign_task(config, task, update))
            .await
    }

    /// Forgets everything saved from the UI, keys included: the environment applies again.
    ///
    /// # Errors
    /// The settings store failed.
    pub async fn reset(&self) -> Result<LlmSettingsView, StorageError> {
        let guard = self.changes.lock().await;
        self.deps.repository.clear().await?;
        drop(guard);
        Ok(to_view(&self.deps.environment))
    }

    /// Models of a connection that may not be saved yet.
    ///
    /// # Errors
    /// The provider call or the settings store failed.
    pub async fn list_models(
        &self,
        connection: &ProviderConnection,
    ) -> Result<Vec<String>, ServiceError> {
        let provider = listing_connection(&self.config().await?, connection);
        Ok(self
            .deps
            .chat_models
            .create(&provider)
            .list_models()
            .await?)
    }

    /// Models of a registered provider.
    ///
    /// # Errors
    /// An unknown provider, or the provider call or the settings store failed.
    pub async fn provider_models(&self, provider_id: &str) -> Result<Vec<String>, ServiceError> {
        let provider = provider_config(&self.config().await?, provider_id, "")?;
        Ok(self
            .deps
            .chat_models
            .create(&provider)
            .list_models()
            .await?)
    }

    /// Asks for a one-sentence reply and times it. Provider failures and timeouts are results.
    ///
    /// # Errors
    /// An unknown provider, or the settings store failed.
    pub async fn test(
        &self,
        request: &TaskTestRequest,
    ) -> Result<ConnectionTestResult, ServiceError> {
        let provider =
            provider_config(&self.config().await?, &request.provider_id, &request.model)?;
        let model = self.deps.chat_models.create(&provider);
        let started = tokio::time::Instant::now();
        let whole_reply = async {
            let prompt = vec![ChatMessage {
                role: Role::User,
                content: TEST_PROMPT.to_owned(),
            }];
            let mut chunks = model.stream(prompt, None);
            let mut reply = String::new();
            while let Some(chunk) = chunks.next().await {
                reply.push_str(&chunk?);
            }
            Ok::<String, ProviderError>(reply)
        };
        let failed = |error: String| ConnectionTestResult {
            ok: false,
            latency_ms: None,
            reply: None,
            error: Some(error),
        };
        Ok(
            match tokio::time::timeout(TEST_TIMEOUT, whole_reply).await {
                Err(_) => failed(format!(
                    "No complete reply within {} s.",
                    TEST_TIMEOUT.as_secs()
                )),
                Ok(Err(error)) => failed(error.message),
                Ok(Ok(reply)) => ConnectionTestResult {
                    ok: true,
                    latency_ms: Some(rounded_ms(started.elapsed())),
                    reply: Some(python_strip(&reply).chars().take(MAX_REPLY_CHARS).collect()),
                    error: None,
                },
            },
        )
    }

    /// The model `task` uses right now, following the conversation where it does.
    ///
    /// # Errors
    /// The settings store failed.
    pub async fn task_model(&self, task: LlmTask) -> Result<TaskModel, StorageError> {
        let resolved = resolve_task(&self.config().await?, task);
        Ok(TaskModel {
            model: self.deps.chat_models.create(&resolved.config),
            task: resolved,
        })
    }

    /// The models a conversation that starts now uses: changes apply from the next one. In
    /// local mode the conversation's model is loaded first (a failure is only logged).
    ///
    /// # Errors
    /// The settings store failed.
    pub async fn session_models(&self) -> Result<SessionModels, StorageError> {
        let config = self.config().await?;
        let conversation = resolve_task(&config, LlmTask::Conversation);
        let corrections = resolve_task(&config, LlmTask::Corrections);
        let differs = (&corrections.provider_id, &corrections.config.model)
            != (&conversation.provider_id, &conversation.config.model);
        let conversation_model = self.deps.chat_models.create(&conversation.config);
        if let Some(warm_up) = &self.deps.warm_up
            && conversation.provider_id == ENVIRONMENT_PROVIDER_ID
        {
            warm(warm_up, &conversation.config.model).await;
        }
        let corrections_model = if differs {
            self.deps.chat_models.create(&corrections.config)
        } else {
            Arc::clone(&conversation_model)
        };
        Ok(SessionModels {
            conversation: conversation_model,
            conversation_task: conversation,
            corrections: corrections_model,
            corrections_task: corrections,
            corrections_differs: differs,
        })
    }
}

/// Nothing saved: no provider and no task.
fn is_empty(saved: &SavedLlmSettings) -> bool {
    saved.providers.is_empty() && saved.tasks.is_empty()
}

/// Never in the conversation's way: a model that does not load shows in its reply.
async fn warm(warm_up: &WarmUp, model: &str) {
    if let Err(reason) = warm_up(model.to_owned()).await {
        tracing::warn!(
            "Could not load the local model {model} ahead of the conversation: {reason}"
        );
    }
}

/// Milliseconds, rounded to the nearest.
fn rounded_ms(elapsed: Duration) -> i64 {
    i64::try_from((elapsed.as_micros() + 500) / 1000).unwrap_or(i64::MAX)
}
