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

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use vt_contracts::learner::Source;
use vt_contracts::python::{points, string_repr};
use vt_contracts::speech::{
    SpeechKind, SpeechMode, SpeechSettings, SpeechSettingsView, SpeechStatus, SttEngine, Voice,
};

use crate::domain::llm::ProviderError;
use crate::domain::speech::{
    CatalogEntry, GpuProblem, Recognition, SessionSpeech, SpeechError, SpeechSettingsError,
    VoiceChoice, catalog, entry_for, transcription_timeout_s,
};
use crate::ports::StorageError;
use crate::ports::speech::{
    GpuSpeechToText, ModelFiles, SpeechModelServer, SpeechSettingsRepository, SpeechToText,
    TextToSpeech,
};

/// Seconds from a fixed start, as Python's `time.perf_counter`.
pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;

/// Local mode's engines, told when a model is installed, removed or chosen, so they serve it
/// without a restart of the app.
pub type ModelsChanged = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

const NOT_RUNNING_SPEACHES: &str = "Speaches is not running: start it with `just voice`.";
const NOT_RUNNING_GPU: &str = "whisper.cpp (GPU) is not running: start it with `just voice gpu` \
                               (Linux, AMD or Intel GPU).";
const NO_SPEACHES_HERE: &str =
    "Speech recognition runs on whisper.cpp in this app: there is no Speaches to switch to.";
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
    repository: Arc<dyn SpeechSettingsRepository>,
    stt: Arc<dyn SpeechToText>,
    tts: Arc<dyn TextToSpeech>,
    recognition_server: Arc<dyn SpeechModelServer>,
    voice_server: Arc<dyn SpeechModelServer>,
    files: Option<Arc<dyn ModelFiles>>,
    defaults: SpeechSettings,
    gpu_stt: Option<Arc<dyn GpuSpeechToText>>,
    clock: Clock,
    local: bool,
    tracks: &'static [Track],
    models_changed: Option<ModelsChanged>,
    /// Held across each read-modify-write of the saved settings, so none overwrites another.
    settings_lock: tokio::sync::Mutex<()>,
    measured: Mutex<HashMap<String, Measured>>,
}

impl SpeechService {
    #[must_use]
    pub fn new(deps: SpeechDeps) -> Arc<Self> {
        let local = deps.mode == SpeechMode::Local;
        Arc::new(Self {
            repository: deps.repository,
            stt: deps.stt,
            tts: deps.tts,
            recognition_server: deps.recognition_server,
            voice_server: deps.voice_server,
            files: deps.files,
            defaults: deps.defaults,
            gpu_stt: deps.gpu_stt,
            clock: deps.clock,
            local,
            tracks: if local {
                &[Track::Gpu, Track::Voice]
            } else {
                &[Track::Speaches, Track::Gpu, Track::Voice]
            },
            models_changed: deps.models_changed,
            settings_lock: tokio::sync::Mutex::new(()),
            measured: Mutex::new(HashMap::new()),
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
            self.store(&settings).await?;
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
        Ok(self.repository.load().await?.map(|mut saved| {
            if saved.stt_gpu_model.is_empty() {
                saved.stt_gpu_model.clone_from(&self.defaults.stt_gpu_model);
            }
            saved
        }))
    }

    fn view_of(
        &self,
        settings: SpeechSettings,
        saved: bool,
        missing: Vec<SpeechKind>,
    ) -> SpeechSettingsView {
        let _ = self;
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
            pending: Vec::new(),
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
        if self.local {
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
        if self.local {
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
    async fn store(&self, chosen: &SpeechSettings) -> Result<(), StorageError> {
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
        if track.engine() == SttEngine::Whispercpp || self.local {
            let ids: Vec<String> = self
                .catalog(track)
                .into_iter()
                .map(|entry| entry.model_id)
                .collect();
            return Ok(match &self.files {
                Some(files) => files.present(&ids).await,
                None => BTreeSet::new(),
            });
        }
        let mut installed = self.server(track.kind()).installed().await?;
        if let Some(files) = &self.files {
            let incomplete = files.incomplete().await;
            installed.retain(|model_id| !incomplete.contains(model_id));
        }
        Ok(installed)
    }

    fn server(&self, kind: SpeechKind) -> &dyn SpeechModelServer {
        match kind {
            SpeechKind::Recognition => self.recognition_server.as_ref(),
            SpeechKind::Voice => self.voice_server.as_ref(),
        }
    }

    fn catalog(&self, track: Track) -> Vec<CatalogEntry> {
        catalog(
            track.kind(),
            self.default(track),
            track.engine(),
            self.local,
        )
    }

    fn default(&self, track: Track) -> &str {
        track.model(&self.defaults)
    }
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
