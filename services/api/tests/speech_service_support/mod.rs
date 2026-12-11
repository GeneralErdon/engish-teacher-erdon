//! Fakes shared by the speech service tests (`speech_service`, and `speech_service_models` for the
//! models, downloads, voices and preview): in-memory stand-ins for every port `SpeechService`
//! takes, the clock it measures transcriptions with, and a `models_changed` that records its runs.
//!
//! They are the Python fakes of `tests/unit/test_speech_service.py`, with the same defaults:
//! - [`FakeServer`] is `FakeServer` (one kind's Speaches) or, built with [`FakeServer::router`],
//!   local mode's `Router` (the llama.cpp router, which lists voices and is never asked what is
//!   installed);
//! - [`FakeFiles`] is `FakeFiles`: the models folder, whose downloads run until the test lets
//!   them end;
//! - [`FakeGpu`] is `FakeGpu` (whisper.cpp);
//! - [`FakeStt`] and [`FakeTts`] stand in for Python's `create_autospec` mocks of
//!   `OpenAISpeechToText` and `OpenAITextToSpeech`;
//! - [`FakeClock`] is `Clock` (`time.perf_counter`, reading the next of its readings, else 0.0);
//! - [`MemorySpeechRepository`] stands in for the SQL repository, which Python's fixture used;
//!   it can also take its time, or fail;
//! - [`RecordingModelsChanged`] counts the runs of `models_changed` and can hold them.
//!
//! [`Fakes`] holds one of each, wired as Python's `build` fixture wires them: Speaches lists
//! the folder `installed`, which the models folder shares, and holds the two defaults.

#![allow(dead_code, reason = "each test target uses part of the fakes")]

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::FutureExt as _;
use futures::stream::{self, BoxStream, StreamExt as _};
use tokio::sync::watch;
use vt_api::domain::llm::{ProviderError, ProviderErrorReason};
use vt_api::domain::speech::{
    DEFAULT_GPU_MODEL, Recognition, SpeechError, SpeechSettingsError, VoiceChoice,
};
use vt_api::ports::StorageError;
use vt_api::ports::speech::{
    DownloadFailure, GpuSpeechToText, ModelFiles, SpeechModelServer, SpeechSettingsRepository,
    SpeechToText, TextToSpeech,
};
use vt_api::services::speech::{Clock, ModelsChanged, SpeechDeps, SpeechService};
use vt_contracts::speech::{
    Accent, DownloadProgress, Gender, ModelStatus, SpeechMode, SpeechSettings, SttEngine, Voice,
};

/// How long a test waits for something the service should do at once before calling it hung.
pub const LIMIT: Duration = Duration::from_secs(10);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().expect("a fake's lock")
}

/// `future`, or a panic naming `what` once [`LIMIT`] has passed.
pub async fn within<F: Future>(what: &str, future: F) -> F::Output {
    tokio::time::timeout(LIMIT, future)
        .await
        .unwrap_or_else(|_| panic!("{what} did not happen within {LIMIT:?}"))
}

/// Returns once `done` is true, checking every few milliseconds, or panics naming `what` once
/// [`LIMIT`] has passed.
pub async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    within(what, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
}

// ---------------------------------------------------------------- models

/// The Speaches recognition default.
pub const WHISPER: &str = "Systran/faster-distil-whisper-small.en";
pub const SMALL: &str = "Systran/faster-whisper-small.en";
pub const TINY: &str = "Systran/faster-whisper-tiny.en";
/// The voice default.
pub const KOKORO: &str = "speaches-ai/Kokoro-82M-v1.0-ONNX";
pub const KOKORO_INT8: &str = "speaches-ai/Kokoro-82M-v1.0-ONNX-int8";
pub const ALBA: &str = "speaches-ai/piper-en_GB-alba-medium";
/// The GPU default (`DEFAULT_GPU_MODEL`).
pub const SMALL_Q8: &str = "ggerganov/whisper.cpp/ggml-small.en-q8_0.bin";
pub const MEDIUM_Q5: &str = "ggerganov/whisper.cpp/ggml-medium.en-q5_0.bin";
pub const TURBO_Q5: &str = "ggerganov/whisper.cpp/ggml-large-v3-turbo-q5_0.bin";
pub const BASE_EN: &str = "ggerganov/whisper.cpp/ggml-base.en.bin";
/// Offered only in local mode (`LOCAL_BASE_Q8`).
pub const BASE_Q8: &str = "ggerganov/whisper.cpp/ggml-base.en-q8_0.bin";
pub const LOCAL_BASE_Q8_KEY: &str = "whispercpp-base-en-q8";
/// Kokoro on the router, local mode's voice (`LOCAL_VOICE`): a whole repository, `org/name`.
pub const LOCAL_KOKORO: &str = "ggml-org/Kokoro-82M-GGUF";
/// Where [`FakeFiles`] has the GPU default.
pub const SMALL_Q8_PATH: &str = "snapshots/ggerganov/whisper.cpp/ggml-small.en-q8_0.bin";

/// The base URLs of the fakes' statuses: Speaches' recognition, its voice, and whisper.cpp.
pub const STT_URL: &str = "http://localhost:8000/v1";
pub const TTS_URL: &str = "http://localhost:8001/v1";
pub const GPU_URL: &str = "http://localhost:8002/v1";

/// What [`FakeGpu`] and [`FakeStt`] transcribe by default.
pub const GPU_TEXT: &str = "Hello from the GPU";
pub const STT_TEXT: &str = "Hello";

// ---------------------------------------------------------------- the service's messages

pub const GPU_STOPPED: &str = "whisper.cpp (GPU) is not running: start it with `just voice gpu` \
                               (Linux, AMD or Intel GPU).";
pub const SPEACHES_STOPPED: &str = "Speaches is not running: start it with `just voice`.";
pub const GPU_NEEDS_FILES: &str = "whisper.cpp (GPU) needs VT_SPEECH_MODELS_DIR, the models \
                                   folder it shares with the api (see docs/configuration.md).";
pub const NO_SPEACHES_HERE: &str = "Speech recognition runs on whisper.cpp in this app: there is \
                                    no Speaches to switch to.";

// ---------------------------------------------------------------- values

/// A Speaches that does not answer (Python's `UNREACHABLE`).
pub fn unreachable() -> SpeechError {
    SpeechError::Provider(ProviderError {
        reason: ProviderErrorReason::Connection,
        message: "Could not connect to http://localhost:8000.".to_owned(),
    })
}

/// A GPU model that did not load: the server exited and dropped the connection (Python's
/// `LOAD_FAILED`, which the Rust adapter reports as `EngineUnreachable`).
pub fn load_failed() -> SpeechError {
    SpeechError::EngineUnreachable {
        base_url: GPU_URL.to_owned(),
    }
}

pub fn heart() -> Voice {
    voice_of("af_heart", "Heart", Accent::American)
}

pub fn emma() -> Voice {
    voice_of("bf_emma", "Emma", Accent::British)
}

pub fn alba_voice() -> Voice {
    voice_of("alba", "Alba", Accent::British)
}

fn voice_of(id: &str, name: &str, accent: Accent) -> Voice {
    Voice {
        id: id.to_owned(),
        name: name.to_owned(),
        accent: Some(accent),
        gender: Some(Gender::Female),
    }
}

/// The speech settings when nothing is saved: the defaults of `VT_STT_MODEL`, `VT_STT_BACKEND`,
/// `VT_STT_GPU_MODEL`, `VT_TTS_*` and `VT_MAX_TURN_S` (Python's `speech_defaults` fixture).
pub fn speech_defaults() -> SpeechSettings {
    SpeechSettings {
        stt_model: WHISPER.to_owned(),
        stt_engine: SttEngine::Openai,
        stt_gpu_model: DEFAULT_GPU_MODEL.to_owned(),
        tts_model: KOKORO.to_owned(),
        tts_voice: "af_heart".to_owned(),
        tts_speed: 0.95,
        max_turn_s: 120,
    }
}

/// What the all-in-one app starts with: whisper.cpp on this computer, small.en q8, and Kokoro on
/// the router with `af_heart` (Python's `local_defaults` fixture).
pub fn local_defaults() -> SpeechSettings {
    SpeechSettings {
        stt_engine: SttEngine::Whispercpp,
        stt_gpu_model: SMALL_Q8.to_owned(),
        tts_model: LOCAL_KOKORO.to_owned(),
        tts_voice: "af_heart".to_owned(),
        ..speech_defaults()
    }
}

/// `settings` with `change` made (Python's `model_copy(update=...)`).
pub fn with(settings: &SpeechSettings, change: impl FnOnce(&mut SpeechSettings)) -> SpeechSettings {
    let mut changed = settings.clone();
    change(&mut changed);
    changed
}

/// Speech recognition on Speaches with `model`.
pub fn on_speaches(model: &str) -> Recognition {
    Recognition {
        engine: SttEngine::Openai,
        model: model.to_owned(),
        server_model: model.to_owned(),
    }
}

/// Speech recognition on whisper.cpp with `model`, at the path [`FakeFiles`] gives it.
pub fn on_the_gpu(model: &str) -> Recognition {
    Recognition {
        engine: SttEngine::Whispercpp,
        model: model.to_owned(),
        server_model: format!("snapshots/{model}"),
    }
}

pub fn voice_choice(model: &str, voice: &str, speed: f64, rate: Option<u32>) -> VoiceChoice {
    VoiceChoice {
        model: model.to_owned(),
        voice: voice.to_owned(),
        speed,
        sample_rate_hz: rate,
    }
}

/// A status that is reachable and ready, as the OpenAI-compatible fakes answer.
pub fn ready(base_url: &str, model: &str) -> ModelStatus {
    ModelStatus {
        base_url: base_url.to_owned(),
        model: model.to_owned(),
        reachable: true,
        model_ready: true,
        detail: None,
    }
}

// ---------------------------------------------------------------- shared state

/// What the fakes were asked to change, in order (Python's `calls` fixture): `unload <id>` and
/// `delete <id>`.
#[derive(Default)]
pub struct Journal(Mutex<Vec<String>>);

impl Journal {
    pub fn push(&self, entry: String) {
        lock(&self.0).push(entry);
    }

    pub fn entries(&self) -> Vec<String> {
        lock(&self.0).clone()
    }
}

/// A folder of model ids, shared by the fakes that read it (Python's `installed` fixture): the
/// folder Speaches lists, which the models folder shares.
#[derive(Clone, Default)]
pub struct Folder(Arc<Mutex<BTreeSet<String>>>);

impl Folder {
    pub fn of(ids: &[&str]) -> Self {
        let folder = Self::default();
        folder.set(ids);
        folder
    }

    pub fn add(&self, id: &str) {
        lock(&self.0).insert(id.to_owned());
    }

    pub fn remove(&self, id: &str) {
        lock(&self.0).remove(id);
    }

    /// Holds exactly `ids`.
    pub fn set(&self, ids: &[&str]) {
        *lock(&self.0) = ids.iter().map(|id| (*id).to_owned()).collect();
    }

    pub fn contains(&self, id: &str) -> bool {
        lock(&self.0).contains(id)
    }

    pub fn ids(&self) -> BTreeSet<String> {
        lock(&self.0).clone()
    }
}

/// An open or closed gate that futures wait at.
pub struct Gate(watch::Sender<bool>);

impl Gate {
    pub fn new(open: bool) -> Self {
        Self(watch::Sender::new(open))
    }

    pub fn open(&self) {
        self.0.send_replace(true);
    }

    pub fn close(&self) {
        self.0.send_replace(false);
    }

    pub fn is_open(&self) -> bool {
        *self.0.borrow()
    }

    /// Returns once the gate is open (at once if it is).
    pub async fn passed(&self) {
        let mut open = self.0.subscribe();
        let _ = open.wait_for(|open| *open).await;
    }
}

/// A count that tests can wait on.
pub struct Counter(watch::Sender<usize>);

impl Default for Counter {
    fn default() -> Self {
        Self(watch::Sender::new(0))
    }
}

impl Counter {
    pub fn bump(&self) {
        self.0.send_modify(|count| *count += 1);
    }

    pub fn get(&self) -> usize {
        *self.0.borrow()
    }

    /// Returns once the count is at least `count`, or panics after [`LIMIT`].
    pub async fn reached(&self, count: usize, what: &str) {
        let mut seen = self.0.subscribe();
        within(what, async {
            let _ = seen.wait_for(|seen| *seen >= count).await;
        })
        .await;
    }
}

// ---------------------------------------------------------------- the settings store

/// The speech settings in memory, `None` until a save. Each call is written to the journal
/// (`load`, `save`), and with `yielding` it lets other work run once inside each call, as a real
/// database does (each call goes to a worker thread).
pub struct MemorySpeechRepository {
    saved: Mutex<Option<SpeechSettings>>,
    journal: Mutex<Vec<&'static str>>,
    pause: Option<Duration>,
    fail_loads: AtomicBool,
    fail_saves: AtomicBool,
}

impl MemorySpeechRepository {
    pub fn new() -> Arc<Self> {
        Self::paused(None)
    }

    /// Each call sleeps `pause` (`Duration::ZERO`: yields once) before it reads or writes.
    pub fn pausing(pause: Duration) -> Arc<Self> {
        Self::paused(Some(pause))
    }

    fn paused(pause: Option<Duration>) -> Arc<Self> {
        Arc::new(Self {
            saved: Mutex::new(None),
            journal: Mutex::new(Vec::new()),
            pause,
            fail_loads: AtomicBool::new(false),
            fail_saves: AtomicBool::new(false),
        })
    }

    pub fn saved(&self) -> Option<SpeechSettings> {
        lock(&self.saved).clone()
    }

    /// Stores `settings` past the service, as an older api or a hand-edited database would.
    pub fn put(&self, settings: Option<SpeechSettings>) {
        *lock(&self.saved) = settings;
    }

    /// The calls so far, in order: `load` and `save`.
    pub fn journal(&self) -> Vec<&'static str> {
        lock(&self.journal).clone()
    }

    /// Every `load` fails, as a closed database does.
    pub fn fail_loads(&self, fail: bool) {
        self.fail_loads.store(fail, Ordering::SeqCst);
    }

    /// Every `save` fails, as a closed database does.
    pub fn fail_saves(&self, fail: bool) {
        self.fail_saves.store(fail, Ordering::SeqCst);
    }

    async fn pause(&self) {
        match self.pause {
            None => {}
            Some(Duration::ZERO) => tokio::task::yield_now().await,
            Some(pause) => tokio::time::sleep(pause).await,
        }
    }
}

#[async_trait]
impl SpeechSettingsRepository for MemorySpeechRepository {
    async fn load(&self) -> Result<Option<SpeechSettings>, StorageError> {
        lock(&self.journal).push("load");
        self.pause().await;
        if self.fail_loads.load(Ordering::SeqCst) {
            return Err(StorageError::Closed);
        }
        Ok(self.saved())
    }

    async fn save(&self, settings: &SpeechSettings) -> Result<(), StorageError> {
        lock(&self.journal).push("save");
        self.pause().await;
        if self.fail_saves.load(Ordering::SeqCst) {
            return Err(StorageError::Closed);
        }
        *lock(&self.saved) = Some(settings.clone());
        Ok(())
    }
}

// ---------------------------------------------------------------- the model servers

/// One kind's Speaches, or local mode's router. Speaches lists `models`, the folder it reads;
/// the router lists nothing, is not Speaches, and records each time it is asked.
pub struct FakeServer {
    pub models: Folder,
    calls: Arc<Journal>,
    router: bool,
    voices_of: Mutex<BTreeMap<String, Vec<Voice>>>,
    speaches: AtomicBool,
    error: Mutex<Option<SpeechError>>,
    unload_error: Mutex<Option<SpeechError>>,
    asked: Mutex<Vec<String>>,
    held: Mutex<Option<String>>,
    /// Set once `voices` is asked for the held model.
    pub held_asked: Gate,
    /// Lets the held `voices` call answer.
    pub answer_held: Gate,
    /// Closed: `installed` waits until it opens, like a slow HTTP call.
    installed_gate: Gate,
}

impl FakeServer {
    /// Speaches, listing `models`; Kokoro, Kokoro int8 and Piper Alba have voices.
    pub fn speaches(models: Folder, calls: Arc<Journal>) -> Arc<Self> {
        Arc::new(Self::new(
            models,
            calls,
            false,
            [
                (KOKORO, vec![heart(), emma()]),
                (KOKORO_INT8, vec![emma(), heart()]),
                (ALBA, vec![alba_voice()]),
            ],
        ))
    }

    /// The llama.cpp router: local Kokoro has voices.
    pub fn router(calls: Arc<Journal>) -> Arc<Self> {
        Arc::new(Self::new(
            Folder::default(),
            calls,
            true,
            [(LOCAL_KOKORO, vec![heart(), emma()])],
        ))
    }

    fn new<const N: usize>(
        models: Folder,
        calls: Arc<Journal>,
        router: bool,
        voices: [(&str, Vec<Voice>); N],
    ) -> Self {
        Self {
            models,
            calls,
            router,
            voices_of: Mutex::new(
                voices
                    .into_iter()
                    .map(|(model, voices)| (model.to_owned(), voices))
                    .collect(),
            ),
            speaches: AtomicBool::new(!router),
            error: Mutex::new(None),
            unload_error: Mutex::new(None),
            asked: Mutex::new(Vec::new()),
            held: Mutex::new(None),
            held_asked: Gate::new(false),
            answer_held: Gate::new(false),
            installed_gate: Gate::new(true),
        }
    }

    /// Every call but `unload` fails with `error`: the server does not answer.
    pub fn set_error(&self, error: Option<SpeechError>) {
        *lock(&self.error) = error;
    }

    pub fn set_unload_error(&self, error: Option<SpeechError>) {
        *lock(&self.unload_error) = error;
    }

    /// Whether the server says it is Speaches (when it answers).
    pub fn set_speaches(&self, speaches: bool) {
        self.speaches.store(speaches, Ordering::SeqCst);
    }

    pub fn set_voices(&self, model: &str, voices: Vec<Voice>) {
        lock(&self.voices_of).insert(model.to_owned(), voices);
    }

    /// `voices` of `model` waits for [`FakeServer::answer_held`], like a slow HTTP call.
    pub fn hold_voices(&self, model: &str) {
        *lock(&self.held) = Some(model.to_owned());
    }

    /// `installed` waits for [`FakeServer::answer_installed`], like a slow HTTP call.
    pub fn hold_installed(&self) {
        self.installed_gate.close();
    }

    /// Lets the held `installed` calls answer, and the next ones at once.
    pub fn answer_installed(&self) {
        self.installed_gate.open();
    }

    /// The questions about installed models so far: `is_speaches` and `installed`.
    pub fn asked(&self) -> Vec<String> {
        lock(&self.asked).clone()
    }

    fn answer(&self) -> Result<(), SpeechError> {
        lock(&self.error).clone().map_or(Ok(()), Err)
    }
}

#[async_trait]
impl SpeechModelServer for FakeServer {
    async fn is_speaches(&self) -> bool {
        lock(&self.asked).push("is_speaches".to_owned());
        tokio::task::yield_now().await; // an HTTP call: other requests run meanwhile
        self.speaches.load(Ordering::SeqCst) && lock(&self.error).is_none()
    }

    async fn installed(&self) -> Result<BTreeSet<String>, SpeechError> {
        lock(&self.asked).push("installed".to_owned());
        tokio::task::yield_now().await;
        self.installed_gate.passed().await;
        if self.router {
            return Ok(BTreeSet::new());
        }
        self.answer()?;
        Ok(self.models.ids())
    }

    async fn voices(&self, model_id: &str) -> Result<Vec<Voice>, SpeechError> {
        if self.router {
            tokio::task::yield_now().await;
        } else {
            self.answer()?;
        }
        let held = lock(&self.held).as_deref() == Some(model_id);
        if held {
            self.held_asked.open();
            self.answer_held.passed().await;
        }
        Ok(lock(&self.voices_of)
            .get(model_id)
            .cloned()
            .unwrap_or_default())
    }

    async fn unload(&self, model_id: &str) -> Result<(), SpeechError> {
        self.calls.push(format!("unload {model_id}"));
        lock(&self.unload_error).clone().map_or(Ok(()), Err)
    }
}

// ---------------------------------------------------------------- the models folder

/// The models folder. A finished download lands in `models`, the folder the servers read, unless
/// `shared` is off. Downloads run until the test lets them end ([`FakeFiles::release`]), or
/// until `cancel()` stops them.
pub struct FakeFiles {
    pub models: Folder,
    calls: Arc<Journal>,
    shared: AtomicBool,
    partial: Mutex<BTreeSet<String>>,
    pathless: Mutex<BTreeSet<String>>,
    error: Mutex<Option<SpeechSettingsError>>,
    delete_error: Mutex<Option<SpeechSettingsError>>,
    progress: Mutex<Option<(String, DownloadProgress)>>,
    elsewhere: Mutex<Option<(String, DownloadProgress)>>,
    /// The model whose download is running, if any.
    inside: watch::Sender<Option<String>>,
    release: watch::Sender<bool>,
    cancelling: watch::Sender<bool>,
    downloads: Mutex<Vec<String>>,
    /// How many downloads have ended, however they ended (dropped included).
    pub ended: Counter,
    /// How many times `cancel()` was called.
    pub cancels: Counter,
    /// Cleanups begun by a download that `cancel()` stopped: it removes its files, which takes
    /// as long as [`FakeFiles::hold_cleanup`] says. A dropped download cleans up at once, as the
    /// real adapter's drop guard does, and counts in neither.
    pub cleanups: Counter,
    /// Those cleanups that ran to their end.
    pub cleaned: Counter,
    cleanup_gate: Gate,
    /// Calls of `download`, counted as they arrive, before [`FakeFiles::hold_start`]'s gate.
    pub arrived: Counter,
    start_gate: Gate,
}

/// Leaves the download's state as no download, however `download` ends (Python's `finally`).
struct Leave<'a>(&'a FakeFiles);

impl Drop for Leave<'_> {
    fn drop(&mut self) {
        *lock(&self.0.progress) = None;
        self.0.inside.send_replace(None);
        self.0.ended.bump();
    }
}

impl FakeFiles {
    pub fn new(models: Folder, calls: Arc<Journal>) -> Arc<Self> {
        Arc::new(Self {
            models,
            calls,
            shared: AtomicBool::new(true),
            partial: Mutex::new(BTreeSet::new()),
            pathless: Mutex::new(BTreeSet::new()),
            error: Mutex::new(None),
            delete_error: Mutex::new(None),
            progress: Mutex::new(None),
            elsewhere: Mutex::new(None),
            inside: watch::Sender::new(None),
            release: watch::Sender::new(false),
            cancelling: watch::Sender::new(false),
            downloads: Mutex::new(Vec::new()),
            ended: Counter::default(),
            cancels: Counter::default(),
            cleanups: Counter::default(),
            cleaned: Counter::default(),
            cleanup_gate: Gate::new(true),
            arrived: Counter::default(),
            start_gate: Gate::new(true),
        })
    }

    /// Off: a finished download does not land in the folder the servers read.
    pub fn set_shared(&self, shared: bool) {
        self.shared.store(shared, Ordering::SeqCst);
    }

    /// Half-written models, as an api killed mid-download leaves them (`incomplete()`).
    pub fn set_partial(&self, ids: &[&str]) {
        *lock(&self.partial) = ids.iter().map(|id| (*id).to_owned()).collect();
    }

    /// Models `present` still finds, but whose file has gone by the time `snapshot_path` looks.
    pub fn set_pathless(&self, ids: &[&str]) {
        *lock(&self.pathless) = ids.iter().map(|id| (*id).to_owned()).collect();
    }

    /// What the next downloads fail with once released.
    pub fn set_error(&self, error: Option<SpeechSettingsError>) {
        *lock(&self.error) = error;
    }

    pub fn set_delete_error(&self, error: Option<SpeechSettingsError>) {
        *lock(&self.delete_error) = error;
    }

    /// A download another service runs through the same folder (local mode: the setup queue,
    /// Local models), which `progress()` reports as well.
    pub fn set_elsewhere(&self, progress: Option<(String, DownloadProgress)>) {
        *lock(&self.elsewhere) = progress;
    }

    /// The models whose download started, in order.
    pub fn downloads(&self) -> Vec<String> {
        lock(&self.downloads).clone()
    }

    /// The model whose download is running now.
    pub fn running(&self) -> Option<String> {
        self.inside.borrow().clone()
    }

    /// The running download's model, once one is inside `download()`.
    pub async fn started(&self) -> String {
        let mut inside = self.inside.subscribe();
        within("a download's start", async {
            inside
                .wait_for(Option::is_some)
                .await
                .expect("the fake's channel")
                .clone()
                .expect("a running download")
        })
        .await
    }

    /// Lets the running download end.
    pub fn release(&self) {
        self.release.send_replace(true);
    }

    /// Returns once no download is running (the fake's `download` has returned or was dropped;
    /// the service may still be acting on its end).
    pub async fn stopped(&self) {
        let mut inside = self.inside.subscribe();
        within("a download's end", async {
            let _ = inside.wait_for(Option::is_none).await;
        })
        .await;
    }

    /// A download that arrives waits for [`FakeFiles::let_start`] before the folder takes it on:
    /// until then it is not running, `cancel()` finds nothing to stop, and `downloads()` leaves it
    /// out.
    pub fn hold_start(&self) {
        self.start_gate.close();
    }

    /// Lets the downloads that arrived start, and the next ones at once.
    pub fn let_start(&self) {
        self.start_gate.open();
    }

    /// The cleanup of a download that `cancel()` stops waits for [`FakeFiles::end_cleanup`].
    pub fn hold_cleanup(&self) {
        self.cleanup_gate.close();
    }

    /// Lets held cleanups end, and the next ones at once.
    pub fn end_cleanup(&self) {
        self.cleanup_gate.open();
    }

    /// Lets the running download end, once it has started, and waits until it has.
    pub async fn finish(&self) -> String {
        let model = self.started().await;
        self.release();
        self.stopped().await;
        model
    }
}

#[async_trait]
impl ModelFiles for FakeFiles {
    fn progress(&self) -> Option<(String, DownloadProgress)> {
        lock(&self.progress)
            .clone()
            .or_else(|| lock(&self.elsewhere).clone())
    }

    async fn download(&self, model_id: &str) -> Result<(), DownloadFailure> {
        self.arrived.bump();
        self.start_gate.passed().await;
        self.release.send_replace(false);
        self.cancelling.send_replace(false);
        lock(&self.downloads).push(model_id.to_owned());
        *lock(&self.progress) = Some((
            model_id.to_owned(),
            DownloadProgress {
                done_bytes: 50,
                total_bytes: Some(200),
            },
        ));
        let leave = Leave(self);
        self.inside.send_replace(Some(model_id.to_owned()));
        let mut release = self.release.subscribe();
        let mut cancelling = self.cancelling.subscribe();
        let cancelled = tokio::select! {
            _ = release.wait_for(|released| *released) => false,
            _ = cancelling.wait_for(|cancelling| *cancelling) => true,
        };
        if cancelled {
            self.cleanups.bump();
            self.cleanup_gate.passed().await;
            self.cleaned.bump();
        }
        let error = lock(&self.error).clone();
        let outcome = if cancelled {
            Err(DownloadFailure::Cancelled)
        } else if let Some(error) = error {
            Err(DownloadFailure::Settings(error))
        } else {
            lock(&self.partial).remove(model_id);
            if self.shared.load(Ordering::SeqCst) {
                self.models.add(model_id);
            }
            Ok(())
        };
        // The files are in place before anyone sees the download end.
        drop(leave);
        outcome
    }

    async fn cancel(&self) {
        self.cancels.bump();
        self.cancelling.send_replace(true);
        let mut inside = self.inside.subscribe();
        let _ = inside.wait_for(Option::is_none).await;
    }

    async fn delete(&self, model_id: &str) -> Result<(), SpeechSettingsError> {
        self.calls.push(format!("delete {model_id}"));
        lock(&self.delete_error).clone().map_or(Ok(()), Err)
    }

    async fn incomplete(&self) -> BTreeSet<String> {
        lock(&self.partial).clone()
    }

    async fn present(&self, model_ids: &[String]) -> BTreeSet<String> {
        model_ids
            .iter()
            .filter(|id| self.models.contains(id))
            .cloned()
            .collect()
    }

    async fn snapshot_path(&self, model_id: &str) -> Option<String> {
        let found = self.models.contains(model_id) && !lock(&self.pathless).contains(model_id);
        found.then(|| format!("snapshots/{model_id}"))
    }

    /// Whole repositories (`org/name`) only, as `HfModelFiles` answers.
    async fn snapshot_dir(&self, model_id: &str) -> Option<String> {
        let whole = model_id.matches('/').count() == 1;
        (whole && self.models.contains(model_id)).then(|| format!("snapshots/{model_id}"))
    }

    fn cleanup(&self) {
        panic!("the adapter runs it when it is built, never the service");
    }
}

// ---------------------------------------------------------------- recognition and voice

/// One transcription asked of a recognizer.
#[derive(Debug, Clone, PartialEq)]
pub struct Transcription {
    pub wav: Vec<u8>,
    pub model: String,
    pub timeout: Duration,
}

/// The whisper.cpp server; `up` is whether it answers.
pub struct FakeGpu {
    up: AtomicBool,
    loaded: Mutex<Vec<String>>,
    load_error: Mutex<Option<SpeechError>>,
    text: Mutex<String>,
    error: Mutex<Option<SpeechError>>,
    asked: Mutex<Vec<Transcription>>,
    statuses: Mutex<Vec<String>>,
}

impl FakeGpu {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            up: AtomicBool::new(true),
            loaded: Mutex::new(Vec::new()),
            load_error: Mutex::new(None),
            text: Mutex::new(GPU_TEXT.to_owned()),
            error: Mutex::new(None),
            asked: Mutex::new(Vec::new()),
            statuses: Mutex::new(Vec::new()),
        })
    }

    pub fn set_up(&self, up: bool) {
        self.up.store(up, Ordering::SeqCst);
    }

    /// What `load` fails with: the file did not load (the server exits, dropping the
    /// connection), or it timed out.
    pub fn set_load_error(&self, error: Option<SpeechError>) {
        *lock(&self.load_error) = error;
    }

    pub fn set_text(&self, text: &str) {
        text.clone_into(&mut lock(&self.text));
    }

    /// What `transcribe` fails with.
    pub fn set_error(&self, error: Option<SpeechError>) {
        *lock(&self.error) = error;
    }

    /// The model paths `load` was asked for, in order.
    pub fn loaded(&self) -> Vec<String> {
        lock(&self.loaded).clone()
    }

    /// Each transcription asked.
    pub fn asked(&self) -> Vec<Transcription> {
        lock(&self.asked).clone()
    }

    /// The models `status` was asked about.
    pub fn statuses(&self) -> Vec<String> {
        lock(&self.statuses).clone()
    }
}

#[async_trait]
impl SpeechToText for FakeGpu {
    async fn transcribe(
        &self,
        wav: Vec<u8>,
        model: &str,
        timeout: Duration,
    ) -> Result<String, SpeechError> {
        lock(&self.asked).push(Transcription {
            wav,
            model: model.to_owned(),
            timeout,
        });
        if let Some(error) = lock(&self.error).clone() {
            return Err(error);
        }
        Ok(lock(&self.text).clone())
    }

    async fn status(&self, model: &str) -> ModelStatus {
        lock(&self.statuses).push(model.to_owned());
        let up = self.up.load(Ordering::SeqCst);
        ModelStatus {
            base_url: GPU_URL.to_owned(),
            model: model.to_owned(),
            reachable: up,
            model_ready: up,
            detail: None,
        }
    }
}

#[async_trait]
impl GpuSpeechToText for FakeGpu {
    async fn running(&self) -> bool {
        tokio::task::yield_now().await; // an HTTP call: other requests run meanwhile
        self.up.load(Ordering::SeqCst)
    }

    async fn load(&self, model: &str) -> Result<(), SpeechError> {
        lock(&self.loaded).push(model.to_owned());
        lock(&self.load_error).clone().map_or(Ok(()), Err)
    }
}

/// Speech recognition on Speaches (the OpenAI-compatible adapter). Its status is reachable and
/// ready, at [`STT_URL`].
pub struct FakeStt {
    text: Mutex<String>,
    error: Mutex<Option<SpeechError>>,
    asked: Mutex<Vec<Transcription>>,
    statuses: Mutex<Vec<String>>,
}

impl FakeStt {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            text: Mutex::new(STT_TEXT.to_owned()),
            error: Mutex::new(None),
            asked: Mutex::new(Vec::new()),
            statuses: Mutex::new(Vec::new()),
        })
    }

    pub fn set_text(&self, text: &str) {
        text.clone_into(&mut lock(&self.text));
    }

    pub fn set_error(&self, error: Option<SpeechError>) {
        *lock(&self.error) = error;
    }

    pub fn asked(&self) -> Vec<Transcription> {
        lock(&self.asked).clone()
    }

    pub fn statuses(&self) -> Vec<String> {
        lock(&self.statuses).clone()
    }

    /// Every call, of either method (Python's `stt.mock_calls`).
    pub fn calls(&self) -> usize {
        lock(&self.asked).len() + lock(&self.statuses).len()
    }
}

#[async_trait]
impl SpeechToText for FakeStt {
    async fn transcribe(
        &self,
        wav: Vec<u8>,
        model: &str,
        timeout: Duration,
    ) -> Result<String, SpeechError> {
        lock(&self.asked).push(Transcription {
            wav,
            model: model.to_owned(),
            timeout,
        });
        if let Some(error) = lock(&self.error).clone() {
            return Err(error);
        }
        Ok(lock(&self.text).clone())
    }

    async fn status(&self, model: &str) -> ModelStatus {
        lock(&self.statuses).push(model.to_owned());
        ready(STT_URL, model)
    }
}

/// The voice (the OpenAI-compatible adapter): each `synthesize` streams `chunks`. Its status is
/// reachable and ready, at [`TTS_URL`].
pub struct FakeTts {
    chunks: Mutex<Vec<Result<Bytes, SpeechError>>>,
    asked: Mutex<Vec<(String, VoiceChoice)>>,
    statuses: Mutex<Vec<String>>,
}

impl FakeTts {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            chunks: Mutex::new(Vec::new()),
            asked: Mutex::new(Vec::new()),
            statuses: Mutex::new(Vec::new()),
        })
    }

    /// What each `synthesize` streams, in order; an `Err` is the server failing there.
    pub fn set_chunks(&self, chunks: Vec<Result<Bytes, SpeechError>>) {
        *lock(&self.chunks) = chunks;
    }

    /// Each `synthesize` call: the text and the voice.
    pub fn asked(&self) -> Vec<(String, VoiceChoice)> {
        lock(&self.asked).clone()
    }

    pub fn statuses(&self) -> Vec<String> {
        lock(&self.statuses).clone()
    }
}

#[async_trait]
impl TextToSpeech for FakeTts {
    fn synthesize(
        &self,
        text: &str,
        voice: &VoiceChoice,
    ) -> BoxStream<'static, Result<Bytes, SpeechError>> {
        lock(&self.asked).push((text.to_owned(), voice.clone()));
        stream::iter(lock(&self.chunks).clone()).boxed()
    }

    async fn status(&self, model: &str) -> ModelStatus {
        lock(&self.statuses).push(model.to_owned());
        ready(TTS_URL, model)
    }
}

// ---------------------------------------------------------------- the clock

/// `time.perf_counter` for the service: the next of its readings, then 0.0 (Python's `Clock`).
#[derive(Default)]
pub struct FakeClock {
    readings: Mutex<VecDeque<f64>>,
    reads: AtomicUsize,
}

impl FakeClock {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn set_readings(&self, readings: &[f64]) {
        *lock(&self.readings) = readings.iter().copied().collect();
    }

    /// How many times the service read the clock.
    pub fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }

    pub fn clock(self: &Arc<Self>) -> Clock {
        let clock = Arc::clone(self);
        Arc::new(move || {
            clock.reads.fetch_add(1, Ordering::SeqCst);
            lock(&clock.readings).pop_front().unwrap_or(0.0)
        })
    }
}

// ---------------------------------------------------------------- models_changed

/// Local mode's engines, told when a model is installed, removed or chosen. Each run counts as
/// `started` when it begins and as `finished` when it ends; while [`hold`] is in force, runs
/// wait for [`release`] in between.
///
/// [`hold`]: RecordingModelsChanged::hold
/// [`release`]: RecordingModelsChanged::release
pub struct RecordingModelsChanged {
    pub started: Counter,
    pub finished: Counter,
    gate: Gate,
}

impl RecordingModelsChanged {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            started: Counter::default(),
            finished: Counter::default(),
            gate: Gate::new(true),
        })
    }

    pub fn hold(&self) {
        self.gate.close();
    }

    pub fn release(&self) {
        self.gate.open();
    }

    /// The hook to give the service.
    pub fn hook(self: &Arc<Self>) -> ModelsChanged {
        let recorder = Arc::clone(self);
        Arc::new(move || {
            let recorder = Arc::clone(&recorder);
            async move {
                recorder.started.bump();
                recorder.gate.passed().await;
                recorder.finished.bump();
            }
            .boxed()
        })
    }
}

// ---------------------------------------------------------------- the fixture

/// One of each fake, wired as Python's `build` fixture wires them.
pub struct Fakes {
    pub calls: Arc<Journal>,
    /// The folder Speaches reads, which the models folder shares: the two defaults, as
    /// `just voice` preloads them.
    pub installed: Folder,
    pub repository: Arc<MemorySpeechRepository>,
    pub recognition: Arc<FakeServer>,
    pub voice_server: Arc<FakeServer>,
    /// Local mode's voice server, which [`Fakes::local_deps`] gives as both servers.
    pub router: Arc<FakeServer>,
    pub files: Arc<FakeFiles>,
    pub gpu: Arc<FakeGpu>,
    pub stt: Arc<FakeStt>,
    pub tts: Arc<FakeTts>,
    pub clock: Arc<FakeClock>,
    pub models_changed: Arc<RecordingModelsChanged>,
}

impl Default for Fakes {
    fn default() -> Self {
        Self::new()
    }
}

impl Fakes {
    pub fn new() -> Self {
        Self::with_repository(MemorySpeechRepository::new())
    }

    pub fn with_repository(repository: Arc<MemorySpeechRepository>) -> Self {
        let calls = Arc::new(Journal::default());
        let installed = Folder::of(&[WHISPER, KOKORO]);
        Self {
            recognition: FakeServer::speaches(installed.clone(), Arc::clone(&calls)),
            voice_server: FakeServer::speaches(installed.clone(), Arc::clone(&calls)),
            router: FakeServer::router(Arc::clone(&calls)),
            files: FakeFiles::new(installed.clone(), Arc::clone(&calls)),
            gpu: FakeGpu::new(),
            stt: FakeStt::new(),
            tts: FakeTts::new(),
            clock: FakeClock::new(),
            models_changed: RecordingModelsChanged::new(),
            repository,
            installed,
            calls,
        }
    }

    /// The service's arguments in services mode: Speaches, the models folder and whisper.cpp,
    /// without `models_changed` (Python's `build()`).
    pub fn deps(&self) -> SpeechDeps {
        SpeechDeps {
            repository: Arc::clone(&self.repository) as Arc<dyn SpeechSettingsRepository>,
            stt: Arc::clone(&self.stt) as Arc<dyn SpeechToText>,
            tts: Arc::clone(&self.tts) as Arc<dyn TextToSpeech>,
            recognition_server: Arc::clone(&self.recognition) as Arc<dyn SpeechModelServer>,
            voice_server: Arc::clone(&self.voice_server) as Arc<dyn SpeechModelServer>,
            files: Some(Arc::clone(&self.files) as Arc<dyn ModelFiles>),
            defaults: speech_defaults(),
            gpu_stt: Some(Arc::clone(&self.gpu) as Arc<dyn GpuSpeechToText>),
            clock: self.clock.clock(),
            mode: SpeechMode::Services,
            models_changed: None,
        }
    }

    /// The service as local mode wires it: whisper.cpp, and Kokoro on the router (both servers).
    /// `stt`, the Speaches adapter, stays in place, but nothing may call it.
    pub fn local_deps(&self) -> SpeechDeps {
        SpeechDeps {
            mode: SpeechMode::Local,
            defaults: local_defaults(),
            recognition_server: Arc::clone(&self.router) as Arc<dyn SpeechModelServer>,
            voice_server: Arc::clone(&self.router) as Arc<dyn SpeechModelServer>,
            ..self.deps()
        }
    }

    /// Python's `service` fixture.
    pub fn service(&self) -> Arc<SpeechService> {
        SpeechService::new(self.deps())
    }

    /// Python's `build(**changes)`.
    pub fn build(&self, change: impl FnOnce(&mut SpeechDeps)) -> Arc<SpeechService> {
        let mut deps = self.deps();
        change(&mut deps);
        SpeechService::new(deps)
    }

    /// Python's `local` fixture: local mode after the first run downloaded its two defaults.
    pub fn local(&self) -> Arc<SpeechService> {
        self.local_with(|_| {})
    }

    /// [`Fakes::local`] with `change` made to its arguments.
    pub fn local_with(&self, change: impl FnOnce(&mut SpeechDeps)) -> Arc<SpeechService> {
        self.installed.set(&[SMALL_Q8, LOCAL_KOKORO]);
        let mut deps = self.local_deps();
        change(&mut deps);
        SpeechService::new(deps)
    }
}
