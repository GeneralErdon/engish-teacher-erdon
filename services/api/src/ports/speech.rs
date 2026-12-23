//! Ports for speech: the learner's voice to text, the tutor's text to voice, the saved speech
//! settings, the server that holds the speech models, and the folder their files live in.

use std::collections::BTreeSet;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::stream::BoxStream;
use vt_contracts::speech::{DownloadProgress, ModelStatus, SpeechSettings, Voice};

use super::StorageError;
use crate::domain::speech::{SpeechError, SpeechSettingsError, VoiceChoice};

#[async_trait]
pub trait SpeechToText: Send + Sync {
    /// The English text spoken in `wav`, within `timeout`.
    async fn transcribe(
        &self,
        wav: Vec<u8>,
        model: &str,
        timeout: Duration,
    ) -> Result<String, SpeechError>;

    /// Whether the server answers and has `model`; never fails.
    async fn status(&self, model: &str) -> ModelStatus;
}

/// Speech recognition on a GPU server that holds one model at a time (whisper.cpp). `model` is
/// always the file's path relative to the shared models folder, in `transcribe` too.
#[async_trait]
pub trait GpuSpeechToText: SpeechToText {
    /// Whether the server answers its health check (also while it loads a model); never fails.
    async fn running(&self) -> bool;

    /// Make the server load `model`, always: no route says which model it holds, and a restart
    /// brings back its startup model. `SpeechError::EngineUnreachable` when the server is not
    /// running or drops the connection (a model that does not load makes it exit).
    async fn load(&self, model: &str) -> Result<(), SpeechError>;
}

#[async_trait]
pub trait TextToSpeech: Send + Sync {
    /// `text` spoken as PCM16 little-endian mono at `OUTPUT_SAMPLE_RATE_HZ`, streamed as it is
    /// produced, in chunks of whole samples.
    fn synthesize(
        &self,
        text: &str,
        voice: &VoiceChoice,
    ) -> BoxStream<'static, Result<Bytes, SpeechError>>;

    /// Whether the server answers and has the model; never fails.
    async fn status(&self, model: &str) -> ModelStatus;
}

/// How long each of the phone's models took to load.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoadTimes {
    pub voice: Duration,
    pub recognition: Duration,
}

/// The phone's models, for the speed check.
#[async_trait]
pub trait SpeechMeasure: Send + Sync {
    /// Free both models, so the next load is a real one.
    fn unload(&self);

    /// Load both models, with what `voice` needs to speak.
    async fn load(&self, voice: &str) -> Result<LoadTimes, SpeechError>;

    /// PCM16 as the voice speaks it (`OUTPUT_SAMPLE_RATE_HZ`), at the rate the recognizer hears
    /// (`INPUT_SAMPLE_RATE_HZ`).
    fn for_hearing(&self, spoken: &[u8]) -> Vec<u8>;
}

#[async_trait]
pub trait SpeechSettingsRepository: Send + Sync {
    /// The saved settings, or `None` when nothing usable is saved.
    async fn load(&self) -> Result<Option<SpeechSettings>, StorageError>;

    async fn save(&self, settings: &SpeechSettings) -> Result<(), StorageError>;
}

/// The server that holds the speech models (Speaches).
#[async_trait]
pub trait SpeechModelServer: Send + Sync {
    /// Whether the server is Speaches, which can list and unload models; never fails.
    async fn is_speaches(&self) -> bool;

    /// The ids of the models downloaded on the server.
    async fn installed(&self) -> Result<BTreeSet<String>, SpeechError>;

    /// The English voices of `model_id`; empty for an unknown model.
    async fn voices(&self, model_id: &str) -> Result<Vec<Voice>, SpeechError>;

    /// Free `model_id` from memory; fine if it was not loaded.
    async fn unload(&self, model_id: &str) -> Result<(), SpeechError>;
}

/// Why a download of [`ModelFiles`] did not finish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadFailure {
    /// 507 before starting when the disk is too small, 502 when the download fails.
    Settings(SpeechSettingsError),
    /// Stopped by `cancel` (or the api shutting down).
    Cancelled,
}

/// The Hugging Face cache folder the speech server reads its models from.
#[async_trait]
pub trait ModelFiles: Send + Sync {
    /// The model being downloaded and its bytes so far, or `None`.
    fn progress(&self) -> Option<(String, DownloadProgress)>;

    /// Download a model that is not installed; returns once its files are complete. A failed or
    /// cancelled download leaves no files behind (but the partial files kept for a resume).
    async fn download(&self, model_id: &str) -> Result<(), DownloadFailure>;

    /// Stop the running download, if any, and return once its files are cleaned up. A second
    /// call waits for the same end.
    async fn cancel(&self);

    /// Remove the model's files; fine if there are none. 500 when they cannot be removed.
    async fn delete(&self, model_id: &str) -> Result<(), SpeechSettingsError>;

    /// The models whose files are half-written: a download that has not finished, or one an api
    /// killed mid-download left. The server may list them, but they are not installed.
    async fn incomplete(&self) -> BTreeSet<String>;

    /// The ids among `model_ids` that are complete in the folder: a single file
    /// (`org/name/file`), or a whole repository (`org/name`) whose snapshot holds its files.
    async fn present(&self, model_ids: &[String]) -> BTreeSet<String>;

    /// The complete file's POSIX path relative to the folder, or `None`.
    async fn snapshot_path(&self, model_id: &str) -> Option<String>;

    /// A complete whole repository's snapshot folder, POSIX, relative to the folder; `None`
    /// otherwise (and for a single-file id).
    async fn snapshot_dir(&self, model_id: &str) -> Option<String>;

    /// Remove the half-written models an api killed mid-download left behind, once nothing has
    /// written to them for a while, so the server never lists them.
    fn cleanup(&self);
}
