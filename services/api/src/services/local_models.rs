//! Settings → Language model → Local models: the chat tiers "This computer" can serve,
//! downloaded and uninstalled from the app. A change reaches the router through
//! `models_changed`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use vt_contracts::llm::{ENVIRONMENT_PROVIDER_ID, LLM_TASKS, LlmTask};
use vt_contracts::local::{LocalChatModel, LocalChatModels};
use vt_contracts::python::{points, string_repr};
use vt_contracts::speech::ModelState;

use crate::domain::llm::resolve_task;
use crate::domain::local_models::{LOCAL_CHAT, LocalChatEntry, local_chat_entry};
use crate::domain::speech::SpeechSettingsError;
use crate::ports::StorageError;
use crate::ports::engines::Engines;
use crate::ports::speech::{DownloadFailure, ModelFiles};
use crate::services::background::Background;
use crate::services::downloads;
use crate::services::llm::LlmService;

/// Who holds the models folder while a tier downloads.
const OWNER: &str = "Local models";
const ANOTHER_DOWNLOAD: &str = "Another model is downloading: wait for it, or cancel it first.";

/// Why a request about a local chat model was not carried out.
#[derive(Debug)]
pub enum LocalModelsError {
    /// Refused, with the HTTP status that says why (404, 409).
    Refused(SpeechSettingsError),
    Storage(StorageError),
}

impl From<StorageError> for LocalModelsError {
    fn from(error: StorageError) -> Self {
        Self::Storage(error)
    }
}

impl From<SpeechSettingsError> for LocalModelsError {
    fn from(error: SpeechSettingsError) -> Self {
        Self::Refused(error)
    }
}

/// The tier being downloaded. Its task also waits for the engines to serve it.
struct Download {
    entry: &'static LocalChatEntry,
    task: Background,
}

#[derive(Default)]
struct State {
    download: Option<Download>,
    last_error: Option<String>,
}

pub struct LocalModelsService {
    files: Arc<dyn ModelFiles>,
    llm: Arc<LlmService>,
    engines: Arc<dyn Engines>,
    state: Mutex<State>,
}

impl LocalModelsService {
    #[must_use]
    pub fn new(
        files: Arc<dyn ModelFiles>,
        llm: Arc<LlmService>,
        engines: Arc<dyn Engines>,
    ) -> Arc<Self> {
        Arc::new(Self {
            files,
            llm,
            engines,
            state: Mutex::default(),
        })
    }

    /// Each tier's state, the tasks that use it, and the last download's error.
    ///
    /// # Errors
    /// The settings cannot be read.
    pub async fn view(&self) -> Result<LocalChatModels, StorageError> {
        let ids: Vec<String> = LOCAL_CHAT
            .iter()
            .map(|entry| entry.model_id.to_owned())
            .collect();
        let present = self.files.present(&ids).await;
        let mut users = self.users().await?;
        let progress = self.files.progress();
        let (downloading, last_error) = {
            let state = self.state();
            (downloading(&state), state.last_error.clone())
        };
        let models = LOCAL_CHAT
            .iter()
            .map(|entry| {
                let mut model = LocalChatModel {
                    key: entry.key.to_owned(),
                    tier: entry.tier,
                    label: entry.label.to_owned(),
                    alias: entry.alias.to_owned(),
                    approx_mb: entry.approx_mb,
                    state: ModelState::Available,
                    done_bytes: None,
                    total_bytes: None,
                    in_use_by: users.remove(entry.alias).unwrap_or_default(),
                };
                if downloading == Some(entry.key) {
                    model.state = ModelState::Downloading;
                    if let Some((_, progress)) =
                        progress.as_ref().filter(|(id, _)| id == entry.model_id)
                    {
                        model.done_bytes = Some(progress.done_bytes);
                        model.total_bytes = progress.total_bytes;
                    }
                } else if present.contains(entry.model_id) {
                    model.state = ModelState::Installed;
                }
                model
            })
            .collect();
        Ok(LocalChatModels { models, last_error })
    }

    /// Start downloading the tier `key` in the background, and answer the view. A failure (507
    /// for the disk, 502) shows in `last_error`.
    ///
    /// # Errors
    /// No such tier (404), another download runs (409), or the settings cannot be read.
    pub async fn download(
        self: &Arc<Self>,
        key: &str,
    ) -> Result<LocalChatModels, LocalModelsError> {
        let entry = known(key)?;
        {
            let mut state = self.state();
            // Held from here until the task ends, the engines' restart included.
            let Some(held) = downloads::take(&self.files, OWNER) else {
                return Err(SpeechSettingsError::new(409, ANOTHER_DOWNLOAD).into());
            };
            state.last_error = None;
            let service = Arc::clone(self);
            state.download = Some(Download {
                entry,
                task: Background::spawn(async move {
                    let _held = held;
                    service.fetch(entry).await;
                }),
            });
        }
        Ok(self.view().await?)
    }

    /// The learner's Cancel, through the models folder so the partial file goes: only while
    /// this tier is the download in progress.
    ///
    /// # Errors
    /// No such tier (404).
    pub async fn cancel(&self, key: &str) -> Result<(), LocalModelsError> {
        let entry = known(key)?;
        let ours = downloading(&self.state()) == Some(entry.key);
        let fetching = self
            .files
            .progress()
            .is_some_and(|(id, _)| id == entry.model_id);
        if ours && fetching {
            self.files.cancel().await;
        }
        Ok(())
    }

    /// Remove the tier's file.
    ///
    /// # Errors
    /// No such tier (404), a task uses it or it is downloading (409), or storage failed.
    pub async fn uninstall(&self, key: &str) -> Result<(), LocalModelsError> {
        let entry = known(key)?;
        if let Some(tasks) = self.users().await?.remove(entry.alias) {
            let them = if tasks.len() > 1 { "them" } else { "it" };
            let names: Vec<&str> = tasks.iter().map(|task| task.as_str()).collect();
            return Err(SpeechSettingsError::new(
                409,
                format!(
                    "{} is in use by {}: choose another model for {them} first.",
                    entry.label,
                    names.join(", ")
                ),
            )
            .into());
        }
        if downloading(&self.state()) == Some(entry.key) {
            return Err(SpeechSettingsError::new(
                409,
                format!("{} is downloading: cancel it first.", entry.label),
            )
            .into());
        }
        self.files.delete(entry.model_id).await?;
        self.serve_the_change().await;
        Ok(())
    }

    /// The app is closing: abort a running download, keeping its partial file.
    pub async fn close(&self) {
        let task = self
            .state()
            .download
            .as_ref()
            .map(|download| download.task.clone());
        if let Some(task) = task {
            task.stop().await;
        }
    }

    /// The api dropped without its close: a running download is aborted at once, its partial
    /// file kept.
    pub fn abort(&self) {
        if let Some(download) = &self.state().download {
            download.task.abort();
        }
    }

    async fn fetch(&self, entry: &LocalChatEntry) {
        match self.files.download(entry.model_id).await {
            Ok(()) => self.serve_the_change().await,
            Err(DownloadFailure::Cancelled) => {}
            Err(DownloadFailure::Settings(error)) => {
                tracing::warn!("Downloading {} failed: {}", entry.model_id, error.message);
                self.state().last_error = Some(error.message);
            }
        }
    }

    /// The engines restart in a task of their own: a request that goes away meanwhile never
    /// leaves the router stopped halfway.
    async fn serve_the_change(&self) {
        let engines = Arc::clone(&self.engines);
        Background::spawn(async move { engines.models_changed().await })
            .ended()
            .await;
    }

    /// The tasks that run on "This computer", by model alias, in `LLM_TASKS` order.
    async fn users(&self) -> Result<HashMap<String, Vec<LlmTask>>, StorageError> {
        let config = self.llm.config().await?;
        let mut users: HashMap<String, Vec<LlmTask>> = HashMap::new();
        for task in LLM_TASKS {
            let resolved = resolve_task(&config, task);
            if resolved.provider_id == ENVIRONMENT_PROVIDER_ID {
                users.entry(resolved.config.model).or_default().push(task);
            }
        }
        Ok(users)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The key of the tier whose download task still runs.
fn downloading(state: &State) -> Option<&'static str> {
    state
        .download
        .as_ref()
        .filter(|download| download.task.running())
        .map(|download| download.entry.key)
}

fn known(key: &str) -> Result<&'static LocalChatEntry, SpeechSettingsError> {
    local_chat_entry(key).ok_or_else(|| {
        SpeechSettingsError::new(
            404,
            format!(
                "There is no local chat model {}.",
                string_repr(&points(key))
            ),
        )
    })
}
