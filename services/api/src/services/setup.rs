//! The first run of the all-in-one app.
//!
//! The state is derived from the models folder and the settings, never stored:
//! - **voice ready:** the selected whisper.cpp file and Kokoro are in the models folder;
//! - **chat ready:** the conversation resolves to "This computer" and its model's file is
//!   there, or to a saved provider.
//!
//! `start` queues what is missing, one model at a time: the recognition model, Kokoro, then the
//! chat tier. The engines are told after each download. A failed download stops the queue with
//! its error and keeps its partial file, so "Try again" continues it. Only the learner's
//! `cancel` removes a partial file; closing the app keeps it for the next launch.

use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use vt_contracts::llm::{ENVIRONMENT_PROVIDER_ID, LlmTask, TaskInput};
use vt_contracts::local::{ChatChoice, SetupChoice, SetupItem, SetupItemState, SetupState};

use crate::domain::llm::resolve_task;
use crate::domain::local_models::{LOCAL_CHAT, LocalChatEntry};
use crate::domain::speech::{LOCAL_VOICE, SpeechSettingsError, entry_for};
use crate::ports::StorageError;
use crate::ports::engines::Engines;
use crate::ports::speech::{DownloadFailure, ModelFiles};
use crate::services::background::Background;
use crate::services::downloads;
use crate::services::llm::LlmService;
use crate::services::speech::{SpeechService, SpeechServiceError};
use crate::services::system::SystemService;

/// Who holds the models folder while the queue runs.
const OWNER: &str = "the first-run queue";
/// Room to spare on the disk beyond the models' size, as each download asks too.
const SPARE: f64 = 1.1;
const ANOTHER_DOWNLOAD: &str = "Another model is downloading: wait for it, or cancel it first.";

#[derive(Debug)]
pub enum SetupError {
    /// Refused, with the HTTP status that says why (409, 422, 507).
    Refused(SpeechSettingsError),
    Storage(StorageError),
    Disk(io::Error),
}

impl From<SpeechSettingsError> for SetupError {
    fn from(error: SpeechSettingsError) -> Self {
        Self::Refused(error)
    }
}

impl From<StorageError> for SetupError {
    fn from(error: StorageError) -> Self {
        Self::Storage(error)
    }
}

impl From<SpeechServiceError> for SetupError {
    fn from(error: SpeechServiceError) -> Self {
        match error {
            SpeechServiceError::Settings(refused) => Self::Refused(refused),
            SpeechServiceError::Storage(failed) => Self::Storage(failed),
            SpeechServiceError::Provider(failed) => {
                Self::Refused(SpeechSettingsError::new(502, failed.message))
            }
        }
    }
}

/// One model the queue downloads.
#[derive(Debug, Clone)]
struct Item {
    key: String,
    model_id: String,
    label: String,
    approx_mb: i64,
    state: SetupItemState,
    error: Option<String>,
}

impl Item {
    fn new(key: &str, model_id: &str, label: &str, approx_mb: i64) -> Self {
        Self {
            key: key.to_owned(),
            model_id: model_id.to_owned(),
            label: label.to_owned(),
            approx_mb,
            state: SetupItemState::Waiting,
            error: None,
        }
    }

    fn of_tier(tier: &LocalChatEntry) -> Self {
        Self::new(tier.key, tier.model_id, tier.label, tier.approx_mb)
    }
}

struct Queue {
    items: Vec<Item>,
    /// The tier the conversation moves to once everything is in.
    tier: Option<&'static LocalChatEntry>,
    /// `None` until `start` has read the state it answers: the queue counts as running.
    task: Option<Background>,
}

impl Queue {
    fn running(&self) -> bool {
        self.task.as_ref().is_none_or(Background::running)
    }

    /// The queue stopped: nothing waits for it any more.
    fn stop_waiting(&mut self) {
        for item in &mut self.items {
            if matches!(
                item.state,
                SetupItemState::Waiting | SetupItemState::Downloading
            ) {
                item.state = SetupItemState::Needed;
            }
        }
    }
}

#[derive(Default)]
struct State {
    queue: Option<Queue>,
    /// The engines' restart after a download: it finishes even when the queue is stopped.
    restart: Option<Background>,
}

pub struct SetupService {
    files: Arc<dyn ModelFiles>,
    llm: Arc<LlmService>,
    speech: Arc<SpeechService>,
    engines: Arc<dyn Engines>,
    system: Arc<SystemService>,
    state: Mutex<State>,
}

impl SetupService {
    #[must_use]
    pub fn new(
        files: Arc<dyn ModelFiles>,
        llm: Arc<LlmService>,
        speech: Arc<SpeechService>,
        engines: Arc<dyn Engines>,
        system: Arc<SystemService>,
    ) -> Arc<Self> {
        Arc::new(Self {
            files,
            llm,
            speech,
            engines,
            system,
            state: Mutex::default(),
        })
    }

    /// Derived from the models folder and the settings, never stored.
    ///
    /// # Errors
    /// The settings cannot be read.
    pub async fn state(&self) -> Result<SetupState, SetupError> {
        let recognition = self.recognition_model().await?;
        let voice = [recognition.clone(), LOCAL_VOICE.model_id.clone()];
        let present = self.files.present(&voice).await;
        let voice_ready = voice.iter().all(|id| present.contains(id));
        let chat_ready = self.chat_ready().await?;
        let progress = self.files.progress();
        let state = self.lock();
        let (running, items) = match &state.queue {
            Some(queue) => (
                queue.running(),
                queue
                    .items
                    .iter()
                    .map(|item| {
                        let mut shown = shown(item);
                        if let Some((_, progress)) = progress.as_ref().filter(|(id, _)| {
                            item.state == SetupItemState::Downloading && *id == item.model_id
                        }) {
                            shown.done_bytes = progress.done_bytes;
                            shown.total_bytes = progress.total_bytes;
                        }
                        shown
                    })
                    .collect(),
            ),
            None => (
                false,
                voice_items(&recognition)
                    .iter()
                    .filter(|item| !present.contains(&item.model_id))
                    .map(|item| SetupItem {
                        state: SetupItemState::Needed,
                        ..shown(item)
                    })
                    .collect(),
            ),
        };
        Ok(SetupState {
            voice_ready,
            chat_ready,
            ready: voice_ready && chat_ready,
            running,
            items,
        })
    }

    /// Start the first-run downloads for `choice`, and answer the state.
    ///
    /// # Errors
    /// Refused: 422 for a local choice without a tier, 409 while the queue or any download
    /// runs, 507 when the missing models do not fit on the disk; or the settings or the disk
    /// cannot be read.
    pub async fn start(self: &Arc<Self>, choice: SetupChoice) -> Result<SetupState, SetupError> {
        let local = choice.chat == ChatChoice::Local;
        if local && choice.tier.is_none() {
            return Err(
                SpeechSettingsError::new(422, "Choose the size of the local chat model.").into(),
            );
        }
        if self.running() {
            return Err(busy("The first-run downloads are running already."));
        }
        // Held from this look on: a download that starts elsewhere meanwhile is refused.
        let Some(folder) = downloads::take(&self.files, OWNER) else {
            return Err(busy(ANOTHER_DOWNLOAD));
        };
        let tier = local
            .then(|| {
                LOCAL_CHAT
                    .iter()
                    .find(|entry| Some(entry.tier) == choice.tier)
            })
            .flatten();
        let mut wanted = voice_items(&self.recognition_model().await?);
        wanted.extend(tier.map(Item::of_tier));
        let ids: Vec<String> = wanted.iter().map(|item| item.model_id.clone()).collect();
        let present = self.files.present(&ids).await;
        wanted.retain(|item| !present.contains(&item.model_id));
        self.check_space(&wanted).await?;
        let mut hold = {
            let mut state = self.lock();
            if state.queue.as_ref().is_some_and(Queue::running) {
                return Err(busy(ANOTHER_DOWNLOAD));
            }
            let previous = state.queue.replace(Queue {
                items: wanted,
                tier,
                task: None,
            });
            Hold {
                service: Arc::clone(self),
                previous,
                running: false,
                _folder: folder,
            }
        };
        // A download that began before the folder was held, still running.
        if self.files.progress().is_some() {
            return Err(busy(ANOTHER_DOWNLOAD));
        }
        // Answered before the queue's first download can end.
        let started = self.state().await?;
        let mut state = self.lock();
        hold.running = true;
        let service = Arc::clone(self);
        let task = Background::spawn(async move {
            let _hold = hold;
            service.download_all().await;
        });
        if let Some(queue) = state.queue.as_mut() {
            queue.task = Some(task);
        }
        Ok(started)
    }

    /// The learner cancels: the running download stops and its partial file goes.
    ///
    /// # Errors
    /// The settings cannot be read.
    pub async fn cancel(&self) -> Result<SetupState, SetupError> {
        let (task, downloading) = match self.lock().queue.as_ref() {
            Some(queue) => (
                queue.task.clone().filter(Background::running),
                queue
                    .items
                    .iter()
                    .any(|item| item.state == SetupItemState::Downloading),
            ),
            None => (None, false),
        };
        if let Some(task) = task {
            if downloading {
                self.files.cancel().await;
            }
            task.stop().await;
        }
        self.restart_settled().await;
        self.state().await
    }

    /// The app is closing: the queue ends and its partial file is kept for the next launch.
    pub async fn close(&self) {
        let task = self
            .lock()
            .queue
            .as_ref()
            .and_then(|queue| queue.task.clone())
            .filter(Background::running);
        if let Some(task) = task {
            task.stop().await;
        }
        self.restart_settled().await;
    }

    /// The api dropped without its close: the queue is aborted at once, its partial file kept
    /// for the next launch.
    pub fn abort(&self) {
        if let Some(task) = self
            .lock()
            .queue
            .as_ref()
            .and_then(|queue| queue.task.as_ref())
        {
            task.abort();
        }
    }

    // ------------------------------------------------------------------ the queue

    async fn download_all(&self) {
        let mut next = 0;
        loop {
            let model_id = {
                let mut state = self.lock();
                let Some(item) = state
                    .queue
                    .as_mut()
                    .and_then(|queue| queue.items.get_mut(next))
                else {
                    break;
                };
                item.state = SetupItemState::Downloading;
                item.model_id.clone()
            };
            let outcome = self.files.download(&model_id).await;
            if !self.record(next, &model_id, outcome) {
                return;
            }
            self.serve_the_change().await;
            next += 1;
        }
        let tier = self.lock().queue.as_ref().and_then(|queue| queue.tier);
        if let Some(tier) = tier {
            let assignment = TaskInput {
                provider_id: Some(ENVIRONMENT_PROVIDER_ID.to_owned()),
                model: Some(tier.alias.to_owned()),
                same_as_conversation: false,
            };
            if let Err(error) = self
                .llm
                .assign_task(LlmTask::Conversation, &assignment)
                .await
            {
                tracing::warn!("The conversation could not move to {}: {error}", tier.alias);
            }
        }
    }

    /// Notes how item `index` ended. Returns whether the queue goes on.
    fn record(&self, index: usize, model_id: &str, outcome: Result<(), DownloadFailure>) -> bool {
        let mut state = self.lock();
        let Some(queue) = state.queue.as_mut() else {
            return false;
        };
        match outcome {
            Ok(()) => {
                queue.items[index].state = SetupItemState::Done;
                true
            }
            Err(DownloadFailure::Cancelled) => false,
            Err(DownloadFailure::Settings(error)) => {
                tracing::warn!("First-run download of {model_id} failed: {}", error.message);
                let item = &mut queue.items[index];
                item.state = SetupItemState::Failed;
                item.error = Some(error.message);
                false
            }
        }
    }

    /// The engines restart in a task of their own: stopping the queue never leaves the router
    /// stopped halfway through a restart.
    async fn serve_the_change(&self) {
        let engines = Arc::clone(&self.engines);
        let restart = Background::spawn(async move { engines.models_changed().await });
        self.lock().restart = Some(restart.clone());
        restart.ended().await;
    }

    async fn restart_settled(&self) {
        let restart = self.lock().restart.clone();
        if let Some(restart) = restart {
            restart.ended().await;
        }
    }

    fn running(&self) -> bool {
        self.lock().queue.as_ref().is_some_and(Queue::running)
    }

    // ------------------------------------------------------------------ the state

    async fn recognition_model(&self) -> Result<String, SetupError> {
        Ok(self.speech.view().await?.stt_gpu_model)
    }

    async fn chat_ready(&self) -> Result<bool, StorageError> {
        let resolved = resolve_task(&self.llm.config().await?, LlmTask::Conversation);
        if resolved.provider_id != ENVIRONMENT_PROVIDER_ID {
            return Ok(true);
        }
        let Some(tier) = LOCAL_CHAT
            .iter()
            .find(|entry| entry.alias == resolved.config.model)
        else {
            return Ok(false);
        };
        let wanted = [tier.model_id.to_owned()];
        Ok(!self.files.present(&wanted).await.is_empty())
    }

    /// A model with a kept partial checks its own missing bytes when its download starts:
    /// asking here for its whole size would refuse a resume.
    async fn check_space(&self, missing: &[Item]) -> Result<(), SetupError> {
        let partial = self.files.incomplete().await;
        let counted: Vec<&Item> = missing
            .iter()
            .filter(|item| !partial.contains(&item.model_id))
            .collect();
        if counted.is_empty() {
            return Ok(());
        }
        #[allow(clippy::cast_precision_loss, reason = "megabytes of a few models")]
        let size = counted.iter().map(|item| item.approx_mb).sum::<i64>() as f64;
        #[allow(
            clippy::cast_possible_truncation,
            reason = "a rounded number of megabytes"
        )]
        let needed = (size * SPARE).round_ties_even() as i64;
        let free = self.system.disk_free_mb().await.map_err(SetupError::Disk)?;
        if free < needed {
            return Err(SpeechSettingsError::new(
                507,
                format!(
                    "Not enough disk space: the models need about {needed} MB and {free} MB are free."
                ),
            )
            .into());
        }
        Ok(())
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The queue's hold on the models folder, from the moment `start` sets it up until it ends
/// however it ends: an abort before its first step, or a `start` that goes away before it runs.
struct Hold {
    service: Arc<SetupService>,
    /// The queue this one replaced, shown again if `start` gives up before it runs.
    previous: Option<Queue>,
    /// Moved into the queue's task.
    running: bool,
    _folder: downloads::Held,
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut state = self.service.lock();
        if self.running {
            if let Some(queue) = state.queue.as_mut() {
                queue.stop_waiting();
            }
        } else {
            state.queue = self.previous.take();
        }
    }
}

fn busy(message: &str) -> SetupError {
    SpeechSettingsError::new(409, message).into()
}

/// The recognition model a conversation would use, then Kokoro.
fn voice_items(recognition: &str) -> Vec<Item> {
    let entry = entry_for(recognition);
    let recognition = match &entry {
        Some(entry) => Item::new(
            &entry.key,
            recognition,
            &entry.label,
            entry.approx_mb.into(),
        ),
        None => Item::new(recognition, recognition, recognition, 0),
    };
    let voice = &*LOCAL_VOICE;
    vec![
        recognition,
        Item::new(
            &voice.key,
            &voice.model_id,
            &voice.label,
            voice.approx_mb.into(),
        ),
    ]
}

fn shown(item: &Item) -> SetupItem {
    SetupItem {
        key: item.key.clone(),
        label: item.label.clone(),
        approx_mb: item.approx_mb,
        state: item.state,
        done_bytes: 0,
        total_bytes: None,
        error: item.error.clone(),
    }
}
