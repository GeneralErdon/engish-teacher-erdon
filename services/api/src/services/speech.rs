//! The speech choices saved from the UI (defaults from `VT_STT_*`, `VT_TTS_*` and
//! `VT_MAX_TURN_S`), and the choice each conversation uses (`services/speech.py`).
//!
//! The learner chooses one model on each *track*: speech recognition on Speaches, speech
//! recognition on whisper.cpp (GPU), and the voice; `stt_engine` says which recognition engine
//! to use. Any other OpenAI-compatible server keeps working, with read-only lists.
//!
//! In local mode (the all-in-one app) there are two tracks: whisper.cpp, the only recognition
//! engine, and Kokoro on the llama.cpp router. Both are managed with the models folder, which
//! alone says what is installed; no Speaches exists to ask, or to stand in when whisper.cpp
//! fails.
//!
//! On the phone (`SpeechMode::Device`) the api runs both models itself. They come with the app, so
//! there is one of each, always there, and nothing to choose, download or remove.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use tokio::sync::watch;
use tokio::task::AbortHandle;
use vt_contracts::audio::OUTPUT_SAMPLE_RATE_HZ;
use vt_contracts::learner::Source;
use vt_contracts::python::{points, string_repr};
use vt_contracts::speech::{
    ModelState, SpeechEngineState, SpeechKind, SpeechMode, SpeechModel, SpeechModels,
    SpeechSettings, SpeechSettingsView, SpeechStatus, SttEngine, Voice, VoicePreview,
};

use crate::domain::audio::to_wav;
use crate::domain::llm::ProviderError;
use crate::domain::speech::{
    CatalogEntry, GpuProblem, Recognition, SessionSpeech, SpeechError, SpeechSettingsError,
    VoiceChoice, catalog, entry_for, transcription_timeout_s,
};
use crate::ports::StorageError;
use crate::ports::speech::{
    DownloadFailure, GpuSpeechToText, ModelFiles, SpeechModelServer, SpeechSettingsRepository,
    SpeechToText, TextToSpeech,
};
use crate::services::downloads;

/// Seconds from a fixed start, as Python's `time.perf_counter`.
pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;

/// Local mode's engines, told when a model is installed, removed or chosen, so they serve it
/// without a restart of the app.
pub type ModelsChanged = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

/// What a voice preview says.
pub const PREVIEW_TEXT: &str = "Hi! I'm your English tutor. Shall we practise together?";

/// Who holds the models folder while a voice model downloads.
const DOWNLOAD_OWNER: &str = "Settings → Voice";
const NOT_SEEN_BY_SPEACHES: &str = "Downloaded, but Speaches does not see it: VT_SPEECH_MODELS_DIR \
                                    must be the folder Speaches reads (see docs/configuration.md)";
const NOT_RUNNING_SPEACHES: &str = "Speaches is not running: start it with `just voice`.";
const NOT_RUNNING_GPU: &str = "whisper.cpp (GPU) is not running: start it with `just voice gpu` \
                               (Linux, AMD or Intel GPU).";
const NO_SPEACHES_HERE: &str =
    "Speech recognition runs on whisper.cpp in this app: there is no Speaches to switch to.";
const COMES_WITH_THE_APP: &str = "This phone's speech models come with the app.";
const GPU_NEEDS_FILES: &str = "whisper.cpp (GPU) needs VT_SPEECH_MODELS_DIR, the models folder \
                               it shares with the api (see docs/configuration.md).";

/// Why the service could not answer.
#[derive(Debug, thiserror::Error)]
pub enum SpeechServiceError {
    /// A refused choice or request, with the status the route answers.
    #[error(transparent)]
    Settings(#[from] SpeechSettingsError),
    /// The settings store failed (500).
    #[error(transparent)]
    Storage(#[from] StorageError),
    /// A speech server failed where Python let its `ProviderError` through.
    #[error("{}", .0.message)]
    Provider(ProviderError),
}

/// A list of models the learner chooses one from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Track {
    /// Speech recognition on Speaches.
    Speaches,
    /// Speech recognition on whisper.cpp (GPU).
    Gpu,
    Voice,
}

impl Track {
    const fn kind(self) -> SpeechKind {
        match self {
            Self::Speaches | Self::Gpu => SpeechKind::Recognition,
            Self::Voice => SpeechKind::Voice,
        }
    }

    const fn engine(self) -> SttEngine {
        match self {
            Self::Gpu => SttEngine::Whispercpp,
            Self::Speaches | Self::Voice => SttEngine::Openai,
        }
    }

    /// The track a catalog entry is on.
    const fn of(entry: &CatalogEntry) -> Self {
        match (entry.kind, entry.engine) {
            (SpeechKind::Voice, _) => Self::Voice,
            (SpeechKind::Recognition, SttEngine::Whispercpp) => Self::Gpu,
            (SpeechKind::Recognition, SttEngine::Openai) => Self::Speaches,
        }
    }

    /// The setting a model of the track is chosen in.
    fn model_mut(self, settings: &mut SpeechSettings) -> &mut String {
        match self {
            Self::Speaches => &mut settings.stt_model,
            Self::Gpu => &mut settings.stt_gpu_model,
            Self::Voice => &mut settings.tts_model,
        }
    }

    /// How messages name the track's models: "Models for …".
    const fn models_of(self) -> &'static str {
        match self {
            Self::Speaches => "speech recognition",
            Self::Gpu => "whisper.cpp (GPU)",
            Self::Voice => "voice",
        }
    }

    /// The 409 for a track whose models cannot be managed here.
    fn unmanageable(self) -> SpeechSettingsError {
        let place = if self == Self::Gpu {
            "only with"
        } else {
            "only on Speaches, with"
        };
        SpeechSettingsError {
            status: 409,
            message: format!(
                "Models for {} can be downloaded and uninstalled {place} VT_SPEECH_MODELS_DIR set \
                 (see docs/configuration.md).",
                self.models_of()
            ),
        }
    }

    /// The recognition track of `engine`.
    const fn recognition(engine: SttEngine) -> Self {
        match engine {
            SttEngine::Openai => Self::Speaches,
            SttEngine::Whispercpp => Self::Gpu,
        }
    }

    /// The setting that holds the track's model: each engine keeps its own choice.
    fn model(self, settings: &SpeechSettings) -> &str {
        match self {
            Self::Speaches => &settings.stt_model,
            Self::Gpu => &settings.stt_gpu_model,
            Self::Voice => &settings.tts_model,
        }
    }

    /// What a model of the track is: "… is not `one_of`."
    const fn one_of(self) -> &'static str {
        match self {
            Self::Speaches => "a speech recognition model",
            Self::Gpu => "a speech recognition model for whisper.cpp",
            Self::Voice => "a voice model",
        }
    }
}

/// Transcriptions by one model since the api started.
#[derive(Debug, Default)]
struct Measured {
    audio_s: f64,
    ms: f64,
}

/// What `on_the_gpu` found: the GPU recognition, or why whisper.cpp, the chosen engine, cannot
/// transcribe. Neither when Speaches is the chosen engine.
#[derive(Default)]
struct OnTheGpu {
    recognition: Option<Recognition>,
    problem: Option<GpuProblem>,
    /// With `LoadFailed`: the model that did not load.
    model_label: Option<String>,
}

impl OnTheGpu {
    fn problem(problem: GpuProblem) -> Self {
        Self {
            problem: Some(problem),
            ..Self::default()
        }
    }
}

/// The one download in progress. It is over once its task has ended, however it ended.
struct Running {
    entry: CatalogEntry,
    /// Make the model the active choice when the download ends.
    activate: AtomicBool,
    /// Its files are being fetched: `files.download` has not returned.
    fetching: AtomicBool,
    /// Who stops it first: [`DOWNLOADING`], [`CANCELLED`] or [`CLOSED`].
    stopping: AtomicU8,
    files: Arc<dyn ModelFiles>,
    /// `true` once the task has ended.
    ended: watch::Receiver<bool>,
    task: OnceLock<AbortHandle>,
}

/// A download nobody stopped yet.
const DOWNLOADING: u8 = 0;
/// The learner's Cancel: its files go, even those kept for a resume, and a close waits for that.
const CANCELLED: u8 = 1;
/// The api's close: the task is aborted, and a resumable partial stays for the next launch.
const CLOSED: u8 = 2;

impl Running {
    fn ended(&self) -> bool {
        *self.ended.borrow()
    }

    /// Who stops it, `by` unless someone came first.
    fn stopped_by(&self, by: u8) -> u8 {
        self.stopping
            .compare_exchange(DOWNLOADING, by, Ordering::SeqCst, Ordering::SeqCst)
            .map_or_else(|first| first, |_| by)
    }

    fn abort(&self) {
        if let Some(task) = self.task.get() {
            // It may be telling the engines: they hear it out on their own task.
            task.abort();
        }
    }

    async fn wait(&self) {
        let mut ended = self.ended.clone();
        let _ = ended.wait_for(|ended| *ended).await;
    }
}

/// Tells the waiters a download's task has ended, as it ends or is dropped, once it has let
/// the models folder go.
struct Ended {
    signal: watch::Sender<bool>,
    folder: Option<downloads::Held>,
}

impl Drop for Ended {
    fn drop(&mut self) {
        drop(self.folder.take());
        self.signal.send_replace(true);
    }
}

/// One track's catalog, with each model's state.
struct TrackModels {
    rows: Vec<SpeechModel>,
    /// Its models can be downloaded and uninstalled: `files_for` gives the files.
    manageable: bool,
    /// Its server said what is installed: Speaches is running. Always, on the GPU track, whose
    /// files the api reads itself; whether its server runs is `gpu_running`.
    answered: bool,
}

/// Why a download's end went wrong.
enum RunError {
    /// A refusal or a speech server's failure: its message is the learner's.
    Said(String),
    /// Anything else (the settings store).
    Other(String),
}

/// What the service is built from.
pub struct SpeechDeps {
    pub repository: Arc<dyn SpeechSettingsRepository>,
    /// Speaches, or any OpenAI-compatible server.
    pub stt: Arc<dyn SpeechToText>,
    pub tts: Arc<dyn TextToSpeech>,
    pub recognition_server: Arc<dyn SpeechModelServer>,
    pub voice_server: Arc<dyn SpeechModelServer>,
    /// The models folder (`VT_SPEECH_MODELS_DIR`), when there is one.
    pub files: Option<Arc<dyn ModelFiles>>,
    pub defaults: SpeechSettings,
    pub gpu_stt: Option<Arc<dyn GpuSpeechToText>>,
    pub clock: Clock,
    pub mode: SpeechMode,
    pub models_changed: Option<ModelsChanged>,
}

pub struct SpeechService {
    /// Itself, for the download task it starts.
    me: Weak<Self>,
    repository: Arc<dyn SpeechSettingsRepository>,
    stt: Arc<dyn SpeechToText>,
    tts: Arc<dyn TextToSpeech>,
    recognition_server: Arc<dyn SpeechModelServer>,
    voice_server: Arc<dyn SpeechModelServer>,
    files: Option<Arc<dyn ModelFiles>>,
    defaults: SpeechSettings,
    gpu_stt: Option<Arc<dyn GpuSpeechToText>>,
    clock: Clock,
    mode: SpeechMode,
    /// On the phone, the models that come with the app; empty elsewhere.
    shipped: Vec<CatalogEntry>,
    tracks: &'static [Track],
    models_changed: Option<ModelsChanged>,
    /// Held across each read-modify-write of the saved settings, so none overwrites another.
    settings_lock: tokio::sync::Mutex<()>,
    measured: Mutex<HashMap<String, Measured>>,
    download: Mutex<Option<Arc<Running>>>,
    last_error: Mutex<Option<String>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SpeechService {
    #[must_use]
    pub fn new(deps: SpeechDeps) -> Arc<Self> {
        Self::with_shipped(deps, Vec::new())
    }

    /// The phone's: `deps` in `SpeechMode::Device`, with the models that come with the app.
    #[must_use]
    pub fn with_shipped(deps: SpeechDeps, shipped: Vec<CatalogEntry>) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            me: me.clone(),
            repository: deps.repository,
            stt: deps.stt,
            tts: deps.tts,
            recognition_server: deps.recognition_server,
            voice_server: deps.voice_server,
            files: deps.files,
            defaults: deps.defaults,
            gpu_stt: deps.gpu_stt,
            clock: deps.clock,
            mode: deps.mode,
            shipped,
            tracks: match deps.mode {
                SpeechMode::Local => &[Track::Gpu, Track::Voice],
                SpeechMode::Device => &[Track::Speaches, Track::Voice],
                SpeechMode::Services => &[Track::Speaches, Track::Gpu, Track::Voice],
            },
            models_changed: deps.models_changed,
            settings_lock: tokio::sync::Mutex::new(()),
            measured: Mutex::new(HashMap::new()),
            download: Mutex::new(None),
            last_error: Mutex::new(None),
        })
    }

    /// The longest turn before a conversation has started and read its settings.
    #[must_use]
    pub const fn default_max_turn_s(&self) -> i64 {
        self.defaults.max_turn_s
    }

    /// # Errors
    /// The settings store failed.
    pub async fn view(&self) -> Result<SpeechSettingsView, SpeechServiceError> {
        let saved = self.saved().await?;
        let is_saved = saved.is_some();
        let settings = saved.unwrap_or_else(|| self.defaults.clone());
        let missing = self.session(&settings, false).await?.missing;
        Ok(self.view_of(settings, is_saved, missing))
    }

    /// Checks only what changed, so a saved model that went missing, or a server that does not
    /// answer, never blocks the speed or the turn length.
    ///
    /// # Errors
    /// `Settings`: 409 when switching to an engine that is not running, 422 for a model that is
    /// not installed or a voice the model does not have, 502 when the server cannot tell what is
    /// installed. `Storage` when the settings store fails.
    pub async fn save(
        &self,
        settings: SpeechSettings,
    ) -> Result<SpeechSettingsView, SpeechServiceError> {
        let current = {
            let _lock = self.settings_lock.lock().await;
            let current = self.settings().await?;
            for &track in self.tracks {
                let chosen = track.model(&settings);
                if chosen != track.model(&current) {
                    self.check_installed(track, chosen).await?;
                }
            }
            if settings.stt_engine != current.stt_engine {
                self.check_engine(settings.stt_engine).await?;
            }
            if (&settings.tts_model, &settings.tts_voice)
                != (&current.tts_model, &current.tts_voice)
            {
                let voices = self.voices(&settings.tts_model).await;
                if !voices.is_empty() && !voices.iter().any(|voice| voice.id == settings.tts_voice)
                {
                    return Err(SpeechSettingsError {
                        status: 422,
                        message: format!(
                            "{} has no voice {}.",
                            settings.tts_model,
                            string_repr(&points(&settings.tts_voice))
                        ),
                    }
                    .into());
                }
            }
            self.store(&settings, &current).await?;
            current
        };
        if settings.stt_gpu_model != current.stt_gpu_model {
            self.tell_engines().await;
        }
        let missing = self.session(&settings, false).await?.missing;
        Ok(self.view_of(settings, true, missing))
    }

    /// The whisper.cpp model a conversation would use now: the saved one when its file is
    /// there, else the default. Local mode starts whisper.cpp on it.
    ///
    /// # Errors
    /// The settings store failed.
    pub async fn recognition_model(&self) -> Result<String, SpeechServiceError> {
        let settings = self.settings().await?;
        let saved = settings.stt_gpu_model;
        let default = self.default(Track::Gpu).to_owned();
        let present = match &self.files {
            Some(files) => files.present(&both(&saved, &default)).await,
            None => BTreeSet::new(),
        };
        Ok(if present.contains(&saved) {
            saved
        } else {
            default
        })
    }

    /// Every model of each track, with its state, and the engines.
    ///
    /// # Errors
    /// The settings store failed.
    pub async fn models(&self) -> Result<SpeechModels, SpeechServiceError> {
        let settings = self.settings().await?;
        if self.mode == SpeechMode::Device {
            let (recognition, voice) = futures::join!(
                self.track_models(Track::Speaches, &settings.stt_model),
                self.track_models(Track::Voice, &settings.tts_model),
            );
            return Ok(SpeechModels {
                models: [recognition.rows, voice.rows].concat(),
                recognition_manageable: false,
                voice_manageable: false,
                engines: Vec::new(),
                last_error: None,
                mode: SpeechMode::Device,
            });
        }
        if self.mode == SpeechMode::Local {
            let (gpu, voice, gpu_running) = futures::join!(
                self.track_models(Track::Gpu, &settings.stt_gpu_model),
                self.track_models(Track::Voice, &settings.tts_model),
                self.gpu_running(),
            );
            return Ok(SpeechModels {
                recognition_manageable: gpu.manageable,
                voice_manageable: voice.manageable,
                engines: vec![SpeechEngineState {
                    engine: SttEngine::Whispercpp,
                    running: gpu_running,
                    manageable: gpu.manageable,
                }],
                models: [gpu.rows, voice.rows].concat(),
                last_error: self.last_error(),
                mode: SpeechMode::Local,
            });
        }
        let (speaches, gpu, voice, gpu_running) = futures::join!(
            self.track_models(Track::Speaches, &settings.stt_model),
            self.track_models(Track::Gpu, &settings.stt_gpu_model),
            self.track_models(Track::Voice, &settings.tts_model),
            self.gpu_running(),
        );
        Ok(SpeechModels {
            recognition_manageable: speaches.manageable,
            voice_manageable: voice.manageable,
            engines: vec![
                SpeechEngineState {
                    engine: SttEngine::Openai,
                    running: speaches.answered,
                    manageable: speaches.manageable,
                },
                SpeechEngineState {
                    engine: SttEngine::Whispercpp,
                    running: gpu_running,
                    manageable: gpu.manageable,
                },
            ],
            models: [speaches.rows, gpu.rows, voice.rows].concat(),
            last_error: self.last_error(),
            mode: SpeechMode::Services,
        })
    }

    /// Start downloading `key` in the background; with `activate`, it becomes the active choice
    /// when the download ends. An installed model is selected at once instead.
    ///
    /// # Errors
    /// `Settings`: 404 for an unknown key, 409 while another model downloads or when this
    /// kind's models cannot be managed here. `Storage` when the settings store fails.
    pub async fn download(
        &self,
        key: &str,
        activate: bool,
    ) -> Result<SpeechModels, SpeechServiceError> {
        self.check_manageable()?;
        let entry = self.entry(key)?;
        let track = Track::of(&entry);
        let installed = self.is_installed(&entry, track).await;
        let files = self.files_for(track).await;
        // One lock from this check until the task exists, so two requests never both start one.
        let select = {
            let mut slot = locked(&self.download);
            let running = slot.as_ref().filter(|running| !running.ended()).cloned();
            match running {
                Some(running) if running.entry == entry => {
                    running.activate.store(activate, Ordering::SeqCst);
                    false
                }
                _ if installed => activate,
                Some(running) => {
                    return Err(SpeechSettingsError {
                        status: 409,
                        message: format!(
                            "{} is downloading: wait for it, or cancel it first.",
                            running.entry.label
                        ),
                    }
                    .into());
                }
                None => {
                    let Some(files) = files else {
                        return Err(track.unmanageable().into());
                    };
                    // The first run or Local models, in the same folder.
                    let Some(folder) = downloads::take(&files, DOWNLOAD_OWNER) else {
                        return Err(SpeechSettingsError {
                            status: 409,
                            message: "Another model is downloading: wait for it, or cancel it \
                                      first."
                                .to_owned(),
                        }
                        .into());
                    };
                    *slot = Some(self.start(entry.clone(), activate, files, folder));
                    *locked(&self.last_error) = None;
                    false
                }
            }
        };
        if select {
            self.select(&entry, None).await?;
            self.tell_engines().await;
        }
        self.models().await
    }

    /// Stop the download of `key`, if it is still running; its activation goes with it.
    ///
    /// # Errors
    /// `Settings`: 404 for an unknown key, 409 while another model downloads.
    pub async fn cancel_download(&self, key: &str) -> Result<(), SpeechServiceError> {
        self.check_manageable()?;
        let entry = self.entry(key)?;
        if let Some(running) = self.running()
            && running.entry != entry
        {
            return Err(SpeechSettingsError {
                status: 409,
                message: format!(
                    "{} is downloading, not {}.",
                    running.entry.label, entry.label
                ),
            }
            .into());
        }
        self.stop().await;
        Ok(())
    }

    /// Remove a model's files.
    ///
    /// # Errors
    /// `Settings`: 404 for an unknown key; 409 for the default, the selected or the downloading
    /// model, or one that cannot be managed here; 500 when its files cannot be removed.
    /// `Storage` when the settings store fails.
    pub async fn uninstall(&self, key: &str) -> Result<(), SpeechServiceError> {
        self.check_manageable()?;
        let entry = self.entry(key)?;
        let track = Track::of(&entry);
        let refused = |message: String| -> SpeechServiceError {
            SpeechSettingsError {
                status: 409,
                message,
            }
            .into()
        };
        if entry.model_id == self.default(track) {
            return Err(refused(format!(
                "{} is the default and stays installed.",
                entry.label
            )));
        }
        if entry.model_id == track.model(&self.settings().await?) {
            return Err(refused(format!(
                "{} is in use: choose another model first.",
                entry.label
            )));
        }
        if self.running().is_some_and(|running| running.entry == entry) {
            return Err(refused(format!(
                "{} is downloading: cancel the download first.",
                entry.label
            )));
        }
        let Some(files) = self.files_for(track).await else {
            return Err(track.unmanageable().into());
        };
        // The GPU server keeps no file loaded.
        if track != Track::Gpu
            && self.mode != SpeechMode::Local
            && let Err(error) = self.server(entry.kind).unload(&entry.model_id).await
        {
            // Not fatal: the files still go.
            tracing::warn!(
                "Could not unload {}: {}",
                entry.model_id,
                error.provider_error().message
            );
        }
        files.delete(&entry.model_id).await?;
        self.tell_engines().await;
        Ok(())
    }

    /// `PREVIEW_TEXT` in the requested voice, as a WAV the browser can play.
    ///
    /// # Errors
    /// `Settings` 502 when the voice server fails.
    pub async fn preview(&self, request: &VoicePreview) -> Result<Vec<u8>, SpeechServiceError> {
        let voice = voice_choice(&request.model, &request.voice, request.speed);
        let mut chunks = self.tts.synthesize(PREVIEW_TEXT, &voice);
        let mut pcm = Vec::new();
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk.map_err(|error| SpeechSettingsError {
                status: 502,
                message: error.provider_error().message,
            })?;
            pcm.extend_from_slice(&chunk);
        }
        #[allow(clippy::cast_possible_truncation, reason = "24 000 Hz")]
        Ok(to_wav(&pcm, OUTPUT_SAMPLE_RATE_HZ as u32))
    }

    /// Stop the download in progress, so it does not outlive the api; returns once it has
    /// ended. Its partial stays, so the next launch resumes it (a resumable models folder); a
    /// learner's Cancel already removing its files is waited for, not cut short.
    pub async fn close(&self) {
        let Some(running) = self.running() else {
            return;
        };
        if running.stopped_by(CLOSED) == CLOSED {
            running.abort();
        }
        running.wait().await;
    }

    /// Abort the download's task at once, for an api dropped without its shutdown: the task is
    /// dropped on the runtime, and its files' drop guard removes what it wrote.
    pub fn abort_download(&self) {
        if let Some(task) = self
            .running()
            .and_then(|running| running.task.get().cloned())
        {
            task.abort();
        }
    }

    /// The English voices of a voice model; none when the server does not say.
    pub async fn voices(&self, model_id: &str) -> Vec<Voice> {
        self.voice_server.voices(model_id).await.unwrap_or_default()
    }

    /// The choice for a conversation that starts now. On whisper.cpp (GPU), the server loads
    /// the model now, so a model that does not load shows before the learner speaks.
    ///
    /// # Errors
    /// The settings store failed.
    pub async fn for_session(&self) -> Result<SessionSpeech, SpeechServiceError> {
        let settings = self.settings().await?;
        self.session(&settings, true).await
    }

    /// The text spoken in `wav`. Records how long `recognition.model` took, for the turn-length
    /// estimate.
    ///
    /// # Errors
    /// The recognizer failed; `EngineUnreachable` when the GPU server is gone.
    pub async fn transcribe(
        &self,
        wav: Vec<u8>,
        audio_s: f64,
        recognition: &Recognition,
    ) -> Result<String, SpeechError> {
        let started = (self.clock)();
        let timeout =
            Duration::try_from_secs_f64(transcription_timeout_s(audio_s)).unwrap_or(Duration::MAX);
        let text = self
            .recognizer(recognition.engine)
            .transcribe(wav, &recognition.server_model, timeout)
            .await?;
        let ms = ((self.clock)() - started) * 1000.0;
        let mut measured = self.measured.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = measured.entry(recognition.model.clone()).or_default();
        entry.audio_s += audio_s;
        entry.ms += ms;
        Ok(text)
    }

    pub fn synthesize(
        &self,
        text: &str,
        voice: &VoiceChoice,
    ) -> BoxStream<'static, Result<Bytes, SpeechError>> {
        self.tts.synthesize(text, voice)
    }

    /// Whether the models a conversation would use now are ready on their servers: a saved
    /// model that is not installed gives way to its default, and an engine that cannot
    /// transcribe to Speaches, as in `for_session` (which alone loads the GPU model).
    ///
    /// # Errors
    /// The settings store failed.
    pub async fn status(&self) -> Result<SpeechStatus, SpeechServiceError> {
        let settings = self.settings().await?;
        let session = self.session(&settings, false).await?;
        let used = session.recognition;
        let recognizer = self.recognizer(used.engine);
        let (recognition, synthesis) = futures::join!(
            recognizer.status(&used.model),
            self.tts.status(&session.voice.model)
        );
        Ok(SpeechStatus {
            recognition,
            recognition_engine: used.engine,
            synthesis,
        })
    }

    async fn settings(&self) -> Result<SpeechSettings, StorageError> {
        Ok(self.saved().await?.unwrap_or_else(|| self.defaults.clone()))
    }

    /// The saved settings, read only here. A row saved before the GPU engine has no GPU model
    /// chosen (`""`): the configured one stands in, so neither the UI nor a conversation ever
    /// sees `""`.
    async fn saved(&self) -> Result<Option<SpeechSettings>, StorageError> {
        let Some(mut saved) = self.repository.load().await? else {
            return Ok(None);
        };
        if saved.stt_gpu_model.is_empty() {
            saved.stt_gpu_model.clone_from(&self.defaults.stt_gpu_model);
        }
        if self.mode == SpeechMode::Device {
            self.with_the_apps_models(&mut saved).await;
        }
        Ok(Some(saved))
    }

    /// On the phone only the app's own models are in use, whatever an earlier version saved: the
    /// learner never chose those. A voice Kokoro lacks goes with them.
    async fn with_the_apps_models(&self, saved: &mut SpeechSettings) {
        let defaults = &self.defaults;
        saved.stt_engine = defaults.stt_engine;
        saved.stt_model.clone_from(&defaults.stt_model);
        saved.stt_gpu_model.clone_from(&defaults.stt_gpu_model);
        saved.tts_model.clone_from(&defaults.tts_model);
        let voices = self.voices(&defaults.tts_model).await;
        if !voices.iter().any(|voice| voice.id == saved.tts_voice) {
            saved.tts_voice.clone_from(&defaults.tts_voice);
        }
    }

    /// Refuses (409) to download or remove models on the phone.
    fn check_manageable(&self) -> Result<(), SpeechSettingsError> {
        if self.mode == SpeechMode::Device {
            return Err(SpeechSettingsError {
                status: 409,
                message: COMES_WITH_THE_APP.to_owned(),
            });
        }
        Ok(())
    }

    fn view_of(
        &self,
        settings: SpeechSettings,
        saved: bool,
        missing: Vec<SpeechKind>,
    ) -> SpeechSettingsView {
        let pending = self
            .running()
            .filter(|running| running.activate.load(Ordering::SeqCst))
            .map(|running| vec![running.entry.model_id.clone()])
            .unwrap_or_default();
        SpeechSettingsView {
            stt_model: settings.stt_model,
            stt_engine: settings.stt_engine,
            stt_gpu_model: settings.stt_gpu_model,
            tts_model: settings.tts_model,
            tts_voice: settings.tts_voice,
            tts_speed: settings.tts_speed,
            max_turn_s: settings.max_turn_s,
            source: if saved {
                Source::Saved
            } else {
                Source::Environment
            },
            missing,
            pending,
        }
    }

    /// A saved model that is no longer installed gives way to its track's default.
    ///
    /// With `stt_engine` whisper.cpp, the GPU transcribes when it can (see `on_the_gpu`), with
    /// Speaches as the fallback; when it cannot, Speaches does, and `gpu_problem` says why.
    /// `load` is for a conversation that starts: only it makes the GPU server load a model.
    async fn session(
        &self,
        settings: &SpeechSettings,
        load: bool,
    ) -> Result<SessionSpeech, SpeechServiceError> {
        if self.mode == SpeechMode::Local {
            return self.local_session(settings, load).await;
        }
        let (stt_model, tts_model, on_the_gpu) = futures::join!(
            self.installed_or_default(Track::Speaches, &settings.stt_model),
            self.installed_or_default(Track::Voice, &settings.tts_model),
            self.on_the_gpu(settings, load),
        );
        let speaches = Recognition {
            engine: SttEngine::Openai,
            model: stt_model.clone(),
            server_model: stt_model,
        };
        let on_gpu = on_the_gpu.recognition.is_some();
        let recognition = on_the_gpu.recognition.unwrap_or_else(|| speaches.clone());
        let mut missing = Vec::new();
        // Each engine keeps its own model: compare with the saved one of the engine in use.
        if recognition.model != Track::recognition(recognition.engine).model(settings) {
            missing.push(SpeechKind::Recognition);
        }
        if tts_model != settings.tts_model {
            missing.push(SpeechKind::Voice);
        }
        let voice = self.voice_of(settings, &tts_model);
        Ok(SessionSpeech {
            recognition,
            voice: voice_choice(&tts_model, voice, settings.tts_speed),
            max_turn_s: turn_length(settings),
            missing,
            fallback: on_gpu.then_some(speaches),
            gpu_problem: on_the_gpu.problem,
            gpu_model_label: on_the_gpu.model_label,
        })
    }

    /// Local mode: whisper.cpp transcribes, whatever happens to it. A stopped engine is started
    /// by the next request that needs it, and a model that does not load fails each turn with
    /// its own error: nothing stands in.
    async fn local_session(
        &self,
        settings: &SpeechSettings,
        load: bool,
    ) -> Result<SessionSpeech, SpeechServiceError> {
        let (model, tts_model) = futures::join!(
            self.recognition_model(),
            self.installed_or_default(Track::Voice, &settings.tts_model)
        );
        let model = model?;
        let path = match &self.files {
            Some(files) => files.snapshot_path(&model).await,
            None => None,
        };
        if load
            && let (Some(gpu), Some(path)) = (self.gpu(), &path)
            && let Err(error) = gpu.load(path).await
        {
            tracing::warn!(
                "whisper.cpp could not load {model}: {}",
                error.provider_error().message
            );
        }
        let mut missing = Vec::new();
        if model != settings.stt_gpu_model {
            missing.push(SpeechKind::Recognition);
        }
        if tts_model != settings.tts_model {
            missing.push(SpeechKind::Voice);
        }
        let voice = self.voice_of(settings, &tts_model);
        Ok(SessionSpeech {
            recognition: Recognition {
                engine: SttEngine::Whispercpp,
                model,
                server_model: path.unwrap_or_default(),
            },
            voice: voice_choice(&tts_model, voice, settings.tts_speed),
            max_turn_s: turn_length(settings),
            missing,
            fallback: None,
            gpu_problem: None,
            gpu_model_label: None,
        })
    }

    /// The saved voice while its model is in use; the default voice with the default model.
    fn voice_of<'a>(&'a self, settings: &'a SpeechSettings, tts_model: &str) -> &'a str {
        if tts_model == settings.tts_model {
            &settings.tts_voice
        } else {
            &self.defaults.tts_voice
        }
    }

    /// With `stt_engine` whisper.cpp, the GPU recognition when it can transcribe: the engine is
    /// usable (see `gpu`), its server runs, and the models folder has the saved model, or else
    /// the GPU default. With `load`, the server loads it now: a failure there (the file did not
    /// load, and the server exited; or it timed out) is `LoadFailed`. Each conversation start
    /// tries again: a model too big for the GPU fails each time, and the warning says so.
    async fn on_the_gpu(&self, settings: &SpeechSettings, load: bool) -> OnTheGpu {
        if settings.stt_engine != SttEngine::Whispercpp {
            return OnTheGpu::default();
        }
        let Some(files) = &self.files else {
            return OnTheGpu::problem(GpuProblem::NoModelsDir);
        };
        let Some(gpu) = self.gpu() else {
            return OnTheGpu::problem(GpuProblem::Stopped);
        };
        if !gpu.running().await {
            return OnTheGpu::problem(GpuProblem::Stopped);
        }
        let saved = &settings.stt_gpu_model;
        let default = self.default(Track::Gpu);
        let present = files.present(&both(saved, default)).await;
        let model = [saved.as_str(), default]
            .into_iter()
            .find(|choice| present.contains(*choice));
        let path = match model {
            Some(model) => files.snapshot_path(model).await,
            None => None,
        };
        // `path`: the file went since `present` saw it.
        let (Some(model), Some(path)) = (model, path) else {
            return OnTheGpu::problem(GpuProblem::NoModel);
        };
        if load && let Err(error) = gpu.load(&path).await {
            tracing::warn!(
                "whisper.cpp (GPU) could not load {model}: {}",
                error.provider_error().message
            );
            return OnTheGpu {
                problem: Some(GpuProblem::LoadFailed),
                model_label: Some(entry_for(model).map_or_else(|| model.to_owned(), |e| e.label)),
                ..OnTheGpu::default()
            };
        }
        OnTheGpu {
            recognition: Some(Recognition {
                engine: SttEngine::Whispercpp,
                model: model.to_owned(),
                server_model: path,
            }),
            ..OnTheGpu::default()
        }
    }

    /// `model_id`, unless the server says it is not installed (when it does not answer, a voice
    /// turn reports that itself).
    async fn installed_or_default(&self, track: Track, model_id: &str) -> String {
        let default = self.default(track);
        if model_id == default {
            return model_id.to_owned();
        }
        match self.installed(track).await {
            Ok(installed) if !installed.contains(model_id) => default.to_owned(),
            _ => model_id.to_owned(),
        }
    }

    async fn check_installed(
        &self,
        track: Track,
        model_id: &str,
    ) -> Result<(), SpeechSettingsError> {
        // Always installed: Speaches preloads its defaults, and `just voice gpu` downloads the
        // GPU default before the server starts.
        if model_id == self.default(track) {
            return Ok(());
        }
        if !self
            .catalog(track)
            .iter()
            .any(|entry| entry.model_id == model_id)
        {
            return Err(SpeechSettingsError {
                status: 422,
                message: format!("{model_id} is not {}.", track.one_of()),
            });
        }
        if track == Track::Gpu && self.files.is_none() {
            // It cannot be downloaded either.
            return Err(SpeechSettingsError {
                status: 422,
                message: GPU_NEEDS_FILES.to_owned(),
            });
        }
        let installed = self
            .installed(track)
            .await
            .map_err(|error| SpeechSettingsError {
                status: 502,
                message: format!(
                    "Could not check that {model_id} is installed: {}",
                    error.provider_error().message
                ),
            })?;
        if !installed.contains(model_id) {
            return Err(SpeechSettingsError {
                status: 422,
                message: format!("{model_id} is not installed: download it first."),
            });
        }
        Ok(())
    }

    /// Refuses (409) an `engine` that cannot transcribe now, with how to start it.
    async fn check_engine(&self, engine: SttEngine) -> Result<(), SpeechSettingsError> {
        let refused = |message: &str| SpeechSettingsError {
            status: 409,
            message: message.to_owned(),
        };
        if self.mode == SpeechMode::Device {
            return Err(refused(COMES_WITH_THE_APP));
        }
        if self.mode == SpeechMode::Local {
            if engine != SttEngine::Whispercpp {
                return Err(refused(NO_SPEACHES_HERE));
            }
            return Ok(());
        }
        if engine == SttEngine::Whispercpp && self.files.is_none() {
            return Err(refused(GPU_NEEDS_FILES));
        }
        if !self.engine_running(engine).await {
            return Err(refused(match engine {
                SttEngine::Openai => NOT_RUNNING_SPEACHES,
                SttEngine::Whispercpp => NOT_RUNNING_GPU,
            }));
        }
        Ok(())
    }

    /// Whether the engine's server answers: Speaches lists its models, and whisper.cpp answers
    /// its health check.
    async fn engine_running(&self, engine: SttEngine) -> bool {
        match engine {
            SttEngine::Whispercpp => self.gpu_running().await,
            SttEngine::Openai => self.recognition_server.installed().await.is_ok(),
        }
    }

    /// The GPU engine when it is usable: it needs the models folder to find its files.
    fn gpu(&self) -> Option<&Arc<dyn GpuSpeechToText>> {
        self.gpu_stt.as_ref().filter(|_| self.files.is_some())
    }

    /// The adapter of `engine`. `session` picks whisper.cpp only when it is usable.
    fn recognizer(&self, engine: SttEngine) -> &dyn SpeechToText {
        match self.gpu() {
            Some(gpu) if engine == SttEngine::Whispercpp => gpu.as_ref(),
            _ => self.stt.as_ref(),
        }
    }

    async fn gpu_running(&self) -> bool {
        match self.gpu() {
            Some(gpu) => gpu.running().await,
            None => false,
        }
    }

    /// Save `chosen`, under `settings_lock`.
    /// Changing a track's model drops the activation of that track's download: the latest
    /// choice wins.
    async fn store(
        &self,
        chosen: &SpeechSettings,
        current: &SpeechSettings,
    ) -> Result<(), StorageError> {
        if let Some(running) = self.running() {
            let track = Track::of(&running.entry);
            if track.model(chosen) != track.model(current) {
                running.activate.store(false, Ordering::SeqCst);
            }
        }
        self.repository.save(chosen).await
    }

    /// Local mode: the engines serve what the models folder and the settings say now. Never cut
    /// short by a cancel, which would leave an engine stopped mid-restart (`asyncio.shield`).
    async fn tell_engines(&self) {
        if let Some(models_changed) = &self.models_changed {
            let _ = tokio::spawn(models_changed()).await;
        }
    }

    /// The track's installed models.
    ///
    /// On Speaches, the models the server lists, less those an api killed mid-download left
    /// half-written (the server may list their folders). On the GPU, and in local mode, the
    /// catalog's files that are complete in the models folder, and none without it.
    async fn installed(&self, track: Track) -> Result<BTreeSet<String>, SpeechError> {
        let listed = self.listed(track).await?;
        Ok(less_the_download(listed, self.running().as_deref()))
    }

    /// The track's models that are there, the one downloading included.
    async fn listed(&self, track: Track) -> Result<BTreeSet<String>, SpeechError> {
        if track.engine() == SttEngine::Whispercpp || self.mode == SpeechMode::Local {
            let ids: Vec<String> = self
                .catalog(track)
                .into_iter()
                .map(|entry| entry.model_id)
                .collect();
            let present = match &self.files {
                Some(files) => files.present(&ids).await,
                None => BTreeSet::new(),
            };
            return Ok(present);
        }
        let mut installed = self.server(track.kind()).installed().await?;
        if let Some(files) = &self.files {
            let incomplete = files.incomplete().await;
            installed.retain(|model_id| !incomplete.contains(model_id));
        }
        Ok(installed)
    }

    /// The download whose task has not ended.
    fn running(&self) -> Option<Arc<Running>> {
        locked(&self.download)
            .as_ref()
            .filter(|running| !running.ended())
            .cloned()
    }

    fn last_error(&self) -> Option<String> {
        locked(&self.last_error).clone()
    }

    /// The download's task, started. Called under the `download` lock: nothing awaits.
    fn start(
        &self,
        entry: CatalogEntry,
        activate: bool,
        files: Arc<dyn ModelFiles>,
        folder: downloads::Held,
    ) -> Arc<Running> {
        let (ended, waiting) = watch::channel(false);
        let running = Arc::new(Running {
            entry,
            activate: AtomicBool::new(activate),
            fetching: AtomicBool::new(true),
            stopping: AtomicU8::new(DOWNLOADING),
            files,
            ended: waiting,
            task: OnceLock::new(),
        });
        let me = self.me.upgrade();
        let task = tokio::spawn({
            let running = Arc::clone(&running);
            let ended = Ended {
                signal: ended,
                folder: Some(folder),
            };
            async move {
                let _ended = ended;
                if let Some(me) = me {
                    me.run(&running).await;
                }
            }
        });
        let _ = running.task.set(task.abort_handle());
        running
    }

    /// The background download. A failure ends up in `last_error`; a cancel ends it quietly.
    async fn run(&self, running: &Running) {
        let model_id = &running.entry.model_id;
        let failure = match self.fetch(running).await {
            Ok(()) => return,
            Err(RunError::Said(message)) => {
                tracing::warn!("Downloading {model_id} failed: {message}");
                message
            }
            Err(RunError::Other(error)) => {
                tracing::error!("Downloading {model_id} failed: {error}");
                format!("Downloading {model_id} failed: {error}")
            }
        };
        *locked(&self.last_error) = Some(failure);
    }

    async fn fetch(&self, running: &Running) -> Result<(), RunError> {
        let entry = &running.entry;
        let fetched = running.files.download(&entry.model_id).await;
        running.fetching.store(false, Ordering::SeqCst);
        match fetched {
            Ok(()) => {}
            Err(DownloadFailure::Cancelled) => return Ok(()),
            Err(DownloadFailure::Settings(error)) => return Err(RunError::Said(error.message)),
        }
        // The server itself, not `installed()`: that leaves out the model still downloading.
        // The GPU server never lists its files: they are found in the models folder.
        let track = Track::of(entry);
        if self.mode != SpeechMode::Local && track != Track::Gpu {
            let listed = self
                .server(entry.kind)
                .installed()
                .await
                .map_err(|error| RunError::Said(error.provider_error().message))?;
            if !listed.contains(&entry.model_id) {
                *locked(&self.last_error) = Some(NOT_SEEN_BY_SPEACHES.to_owned());
                // Nothing can use the files, so they would only take space.
                if let Err(error) = running.files.delete(&entry.model_id).await {
                    // The error above says more.
                    tracing::warn!("Could not remove {}: {}", entry.model_id, error.message);
                }
                self.tell_engines().await;
                return Ok(());
            }
        }
        if running.activate.load(Ordering::SeqCst) {
            self.select(entry, Some(running))
                .await
                .map_err(|error| RunError::Other(error.to_string()))?;
        }
        self.tell_engines().await;
        Ok(())
    }

    /// Make an installed model the active one; for `download`, only if it still has its
    /// activate intent, since a choice saved meanwhile wins. A voice model keeps the current
    /// voice if it has it, else takes its first English voice (or keeps it when none is listed).
    async fn select(
        &self,
        entry: &CatalogEntry,
        download: Option<&Running>,
    ) -> Result<(), StorageError> {
        let voices: Vec<String> = if entry.kind == SpeechKind::Voice {
            self.voices(&entry.model_id)
                .await
                .into_iter()
                .map(|voice| voice.id)
                .collect()
        } else {
            Vec::new()
        };
        // The settings as they are now, not before the voices.
        let _lock = self.settings_lock.lock().await;
        if download.is_some_and(|download| !download.activate.load(Ordering::SeqCst)) {
            return Ok(());
        }
        let current = self.settings().await?;
        let mut chosen = current.clone();
        entry
            .model_id
            .clone_into(Track::of(entry).model_mut(&mut chosen));
        if let Some(first) = voices.first()
            && !voices.contains(&current.tts_voice)
        {
            chosen.tts_voice.clone_from(first);
        }
        self.store(&chosen, &current).await
    }

    /// Cancel our download, and return once its task has ended and its files are cleaned up.
    /// A second call waits for the same end, never cutting the first one's cleanup short.
    /// The learner's Cancel: the download's files go, even those kept for a resume, then its
    /// task. After a close it only waits for the end.
    async fn stop(&self) {
        let Some(running) = self.running() else {
            return;
        };
        if running.stopped_by(CANCELLED) == CANCELLED {
            if running.fetching.load(Ordering::SeqCst) {
                running.files.cancel().await;
            }
            running.abort();
        }
        running.wait().await;
    }

    /// The track's catalog with each model's state. A server that does not answer has nothing
    /// installed and cannot be managed.
    ///
    /// The download is read once, before the lists: a download that ends meanwhile shows as
    /// downloading this time and installed the next, never available in between.
    async fn track_models(&self, track: Track, selected: &str) -> TrackModels {
        let running = self.running();
        let (installed, manageable, answered) = match self.listed(track).await {
            Ok(listed) => (
                less_the_download(listed, running.as_deref()),
                self.files_for(track).await.is_some(),
                true,
            ),
            Err(_) => (BTreeSet::new(), false, false),
        };
        let rows = self
            .catalog(track)
            .into_iter()
            .map(|entry| self.model_row(entry, track, &installed, selected, running.as_deref()))
            .collect();
        TrackModels {
            rows,
            manageable,
            answered,
        }
    }

    /// `download` stays `None` until the files report bytes, and once they are complete.
    fn model_row(
        &self,
        entry: CatalogEntry,
        track: Track,
        installed: &BTreeSet<String>,
        selected: &str,
        running: Option<&Running>,
    ) -> SpeechModel {
        let downloading = running.is_some_and(|running| running.entry == entry);
        let progress = match &self.files {
            Some(files) if downloading => files.progress().map(|(_, progress)| progress),
            _ => None,
        };
        let ms_per_audio_s = locked(&self.measured)
            .get(&entry.model_id)
            .filter(|measured| measured.audio_s > 0.0)
            .map(|measured| round_to_tenths(measured.ms / measured.audio_s));
        let state = if downloading {
            ModelState::Downloading
        } else if installed.contains(&entry.model_id) {
            ModelState::Installed
        } else {
            ModelState::Available
        };
        SpeechModel {
            default: entry.model_id == self.default(track),
            selected: entry.model_id == selected,
            from_configuration: self.mode != SpeechMode::Device
                && entry_for(&entry.model_id).is_none(),
            key: entry.key,
            kind: entry.kind,
            engine: entry.engine,
            model_id: entry.model_id,
            label: entry.label,
            hint: entry.hint,
            approx_mb: i64::from(entry.approx_mb),
            english_only: entry.english_only,
            state,
            download: progress,
            ms_per_audio_s,
        }
    }

    async fn is_installed(&self, entry: &CatalogEntry, track: Track) -> bool {
        self.installed(track)
            .await
            .is_ok_and(|installed| installed.contains(&entry.model_id))
    }

    /// The model files when the track is manageable: with `VT_SPEECH_MODELS_DIR`, on Speaches
    /// and on the GPU engine (whose server need not be running).
    async fn files_for(&self, track: Track) -> Option<Arc<dyn ModelFiles>> {
        if self.mode == SpeechMode::Local {
            return self.files.clone();
        }
        if track == Track::Gpu {
            return self.gpu().and(self.files.clone());
        }
        match &self.files {
            Some(files) if self.server(track.kind()).is_speaches().await => Some(Arc::clone(files)),
            _ => None,
        }
    }

    /// The catalog entry for `key`, the configured defaults included.
    fn entry(&self, key: &str) -> Result<CatalogEntry, SpeechSettingsError> {
        self.tracks
            .iter()
            .flat_map(|&track| self.catalog(track))
            .find(|entry| entry.key == key)
            .ok_or_else(|| SpeechSettingsError {
                status: 404,
                message: format!("There is no speech model {}.", string_repr(&points(key))),
            })
    }

    fn server(&self, kind: SpeechKind) -> &dyn SpeechModelServer {
        match kind {
            SpeechKind::Recognition => self.recognition_server.as_ref(),
            SpeechKind::Voice => self.voice_server.as_ref(),
        }
    }

    fn catalog(&self, track: Track) -> Vec<CatalogEntry> {
        if self.mode == SpeechMode::Device {
            let of_the_track = |entry: &&CatalogEntry| Track::of(entry) == track;
            return self.shipped.iter().filter(of_the_track).cloned().collect();
        }
        catalog(
            track.kind(),
            self.default(track),
            track.engine(),
            self.mode == SpeechMode::Local,
        )
    }

    fn default(&self, track: Track) -> &str {
        track.model(&self.defaults)
    }
}

/// `installed` less the model still downloading.
fn less_the_download(
    mut installed: BTreeSet<String>,
    running: Option<&Running>,
) -> BTreeSet<String> {
    if let Some(running) = running {
        installed.remove(&running.entry.model_id);
    }
    installed
}

/// Python's `round(x, 1)`: the nearest tenth of the exact value, ties to even.
fn round_to_tenths(value: f64) -> f64 {
    format!("{value:.1}").parse().unwrap_or(value)
}

/// `{saved, default}`: one id when they are the same.
fn both(saved: &str, default: &str) -> Vec<String> {
    if saved == default {
        vec![saved.to_owned()]
    } else {
        vec![saved.to_owned(), default.to_owned()]
    }
}

fn turn_length(settings: &SpeechSettings) -> u32 {
    u32::try_from(settings.max_turn_s).unwrap_or_default()
}

/// Piper models ask Speaches for the player's sample rate (the catalog knows which).
fn voice_choice(model: &str, voice: &str, speed: f64) -> VoiceChoice {
    VoiceChoice {
        model: model.to_owned(),
        voice: voice.to_owned(),
        speed,
        sample_rate_hz: entry_for(model).and_then(|entry| entry.sample_rate_hz),
    }
}
