//! Fakes shared by the service tests (`llm_service`, `learner_service`): in-memory
//! repositories (the speech and notebook settings' too, for the HTTP tests' containers), a
//! scripted chat model
//! and the factory that builds it, the warm-ups local mode asks for, a store that always fails,
//! and the logs an async call writes.
//!
//! They stand in for the Python tests' `MemoryRepository`, `YieldingRepository`, `ScriptedModel`,
//! `ScriptedFactory` and `WarmUps` (`tests/unit/test_llm_service.py`), with the same defaults.

#![allow(dead_code, reason = "each test target uses part of the fakes")]

use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use futures::FutureExt as _;
use futures::stream::{self, BoxStream, StreamExt as _};
use tracing::instrument::WithSubscriber as _;
use vt_api::domain::llm::{ChatMessage, ProviderConfig, ProviderError, SavedLlmSettings};
use vt_api::ports::StorageError;
use vt_api::ports::learner::LearnerProfileRepository;
use vt_api::ports::llm::{ChatModel, ChatModelFactory, LlmConfigRepository};
use vt_api::ports::notebook::NotebookSettingsRepository;
use vt_api::ports::speech::SpeechSettingsRepository;
use vt_api::services::llm::WarmUp;
use vt_contracts::learner::LearnerProfile;
use vt_contracts::notebook::NotebookSettings;
use vt_contracts::speech::SpeechSettings;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().expect("a fake's lock")
}

// ---------------------------------------------------------------- ids

/// `p1`, `p2`, ...: the ids the LLM service gives new providers, in a known order.
pub fn sequential_ids() -> Arc<dyn Fn() -> String + Send + Sync> {
    let counter = AtomicUsize::new(1);
    Arc::new(move || format!("p{}", counter.fetch_add(1, Ordering::SeqCst)))
}

// ---------------------------------------------------------------- the LLM settings store

/// How a [`MemoryRepository`] lets other work run between reading the settings and saving them,
/// as a real database does (each call goes to a worker thread).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pace {
    /// Returns at once.
    AtOnce,
    /// Yields to the runtime once after reading and once before writing (Python's
    /// `YieldingRepository`, `asyncio.sleep(0)`).
    Yielding,
    /// Sleeps this long after reading and before writing, so changes on other threads overlap.
    Pausing(Duration),
}

impl Pace {
    async fn wait(self) {
        match self {
            Pace::AtOnce => {}
            Pace::Yielding => tokio::task::yield_now().await,
            Pace::Pausing(duration) => tokio::time::sleep(duration).await,
        }
    }
}

/// The LLM settings in memory: `saved()` is what the last `save` stored, `None` after `clear`.
pub struct MemoryRepository {
    saved: Mutex<Option<SavedLlmSettings>>,
    pace: Pace,
    saves: AtomicUsize,
    failing_saves: bool,
}

impl MemoryRepository {
    pub fn new() -> Arc<Self> {
        Self::paced(Pace::AtOnce)
    }

    pub fn paced(pace: Pace) -> Arc<Self> {
        Arc::new(Self {
            saved: Mutex::new(None),
            pace,
            saves: AtomicUsize::new(0),
            failing_saves: false,
        })
    }

    /// Loads what `saved` holds, but every `save` and `clear` fails.
    pub fn failing_saves(saved: Option<SavedLlmSettings>) -> Arc<Self> {
        Arc::new(Self {
            saved: Mutex::new(saved),
            pace: Pace::AtOnce,
            saves: AtomicUsize::new(0),
            failing_saves: true,
        })
    }

    pub fn saved(&self) -> Option<SavedLlmSettings> {
        lock(&self.saved).clone()
    }

    /// Stores `settings` past the service, as another window or a hand-edited database would.
    pub fn put(&self, settings: Option<SavedLlmSettings>) {
        *lock(&self.saved) = settings;
    }

    /// How many times `save` was called (successful or not).
    pub fn saves(&self) -> usize {
        self.saves.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl LlmConfigRepository for MemoryRepository {
    async fn load(&self) -> Result<Option<SavedLlmSettings>, StorageError> {
        let saved = self.saved();
        self.pace.wait().await;
        Ok(saved)
    }

    async fn save(&self, settings: &SavedLlmSettings) -> Result<(), StorageError> {
        self.saves.fetch_add(1, Ordering::SeqCst);
        self.pace.wait().await;
        if self.failing_saves {
            return Err(StorageError::Closed);
        }
        *lock(&self.saved) = Some(settings.clone());
        Ok(())
    }

    async fn clear(&self) -> Result<(), StorageError> {
        self.pace.wait().await;
        if self.failing_saves {
            return Err(StorageError::Closed);
        }
        *lock(&self.saved) = None;
        Ok(())
    }
}

// ---------------------------------------------------------------- the learner profile store

/// The learner profile in memory.
#[derive(Default)]
pub struct MemoryLearnerRepository {
    saved: Mutex<Option<LearnerProfile>>,
}

impl MemoryLearnerRepository {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn saved(&self) -> Option<LearnerProfile> {
        lock(&self.saved).clone()
    }
}

#[async_trait]
impl LearnerProfileRepository for MemoryLearnerRepository {
    async fn load(&self) -> Result<Option<LearnerProfile>, StorageError> {
        Ok(self.saved())
    }

    async fn save(&self, profile: &LearnerProfile) -> Result<(), StorageError> {
        *lock(&self.saved) = Some(profile.clone());
        Ok(())
    }
}

// ---------------------------------------------------------------- the speech settings store

/// The speech settings in memory: `None` until a save.
#[derive(Default)]
pub struct MemorySpeechRepository {
    saved: Mutex<Option<SpeechSettings>>,
}

impl MemorySpeechRepository {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn saved(&self) -> Option<SpeechSettings> {
        lock(&self.saved).clone()
    }
}

#[async_trait]
impl SpeechSettingsRepository for MemorySpeechRepository {
    async fn load(&self) -> Result<Option<SpeechSettings>, StorageError> {
        Ok(self.saved())
    }

    async fn save(&self, settings: &SpeechSettings) -> Result<(), StorageError> {
        *lock(&self.saved) = Some(settings.clone());
        Ok(())
    }
}

// ---------------------------------------------------------------- the notebook settings store

/// The notebook settings in memory: `None` until a save (`VT_NOTES_DIR`, the switch off).
#[derive(Default)]
pub struct MemoryNotebookSettings {
    saved: Mutex<Option<NotebookSettings>>,
}

impl MemoryNotebookSettings {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn saved(&self) -> Option<NotebookSettings> {
        lock(&self.saved).clone()
    }

    /// Saved by hand, as another run of the api would have.
    pub fn set(&self, settings: Option<NotebookSettings>) {
        *lock(&self.saved) = settings;
    }
}

#[async_trait]
impl NotebookSettingsRepository for MemoryNotebookSettings {
    async fn load(&self) -> Result<Option<NotebookSettings>, StorageError> {
        Ok(self.saved())
    }

    async fn save(&self, settings: &NotebookSettings) -> Result<(), StorageError> {
        *lock(&self.saved) = Some(settings.clone());
        Ok(())
    }
}

// ---------------------------------------------------------------- a store that fails

/// The settings database is gone (the api is shutting down): every operation fails.
pub struct BrokenStore;

/// The message [`BrokenStore`] fails with.
pub const BROKEN_STORE: &str = "the settings database is closed";

#[async_trait]
impl LlmConfigRepository for BrokenStore {
    async fn load(&self) -> Result<Option<SavedLlmSettings>, StorageError> {
        Err(StorageError::Closed)
    }

    async fn save(&self, _settings: &SavedLlmSettings) -> Result<(), StorageError> {
        Err(StorageError::Closed)
    }

    async fn clear(&self) -> Result<(), StorageError> {
        Err(StorageError::Closed)
    }
}

#[async_trait]
impl LearnerProfileRepository for BrokenStore {
    async fn load(&self) -> Result<Option<LearnerProfile>, StorageError> {
        Err(StorageError::Closed)
    }

    async fn save(&self, _profile: &LearnerProfile) -> Result<(), StorageError> {
        Err(StorageError::Closed)
    }
}

#[async_trait]
impl SpeechSettingsRepository for BrokenStore {
    async fn load(&self) -> Result<Option<SpeechSettings>, StorageError> {
        Err(StorageError::Closed)
    }

    async fn save(&self, _settings: &SpeechSettings) -> Result<(), StorageError> {
        Err(StorageError::Closed)
    }
}

#[async_trait]
impl NotebookSettingsRepository for BrokenStore {
    async fn load(&self) -> Result<Option<NotebookSettings>, StorageError> {
        Err(StorageError::Closed)
    }

    async fn save(&self, _settings: &NotebookSettings) -> Result<(), StorageError> {
        Err(StorageError::Closed)
    }
}

// ---------------------------------------------------------------- chat models

/// What a stream does once its chunks are out.
#[derive(Debug, Clone)]
pub enum After {
    /// Ends.
    Finish,
    /// Never ends (a server that stops sending without closing).
    Hang,
    /// Fails, as a connection dropped midway would.
    Fail(ProviderError),
}

/// What a [`ScriptedModel`] does. The defaults are the Python `ScriptedModel`'s.
#[derive(Debug, Clone)]
pub struct Script {
    pub chunks: Vec<String>,
    /// Raised before the first chunk (after `delay`), and by `list_models`.
    pub error: Option<ProviderError>,
    /// Waited (on the runtime's clock) before the first chunk.
    pub delay: Duration,
    /// Moves the paused clock forward this much before the first chunk, to the nanosecond
    /// (`tokio::time::advance`; only on a paused clock).
    pub advance: Duration,
    /// What `list_models` offers, unsorted.
    pub models: Vec<String>,
    pub after: After,
}

impl Default for Script {
    fn default() -> Self {
        Self {
            chunks: vec!["Hello".to_owned(), " there! ".to_owned()],
            error: None,
            delay: Duration::ZERO,
            advance: Duration::ZERO,
            models: vec!["b".to_owned(), "a".to_owned()],
            after: After::Finish,
        }
    }
}

/// One stream call: the messages and the token limit it was given.
pub type StreamCall = (Vec<ChatMessage>, Option<u32>);

/// A chat model that plays its [`Script`] and records what it was asked.
pub struct ScriptedModel {
    script: Script,
    streams: Mutex<Vec<StreamCall>>,
}

impl ScriptedModel {
    pub fn new(script: Script) -> Self {
        Self {
            script,
            streams: Mutex::new(Vec::new()),
        }
    }

    pub fn streams(&self) -> Vec<StreamCall> {
        lock(&self.streams).clone()
    }
}

#[async_trait]
impl ChatModel for ScriptedModel {
    fn stream(
        &self,
        messages: Vec<ChatMessage>,
        max_tokens: Option<u32>,
    ) -> BoxStream<'static, Result<String, ProviderError>> {
        lock(&self.streams).push((messages, max_tokens));
        let script = self.script.clone();
        stream::once(async move {
            if !script.delay.is_zero() {
                tokio::time::sleep(script.delay).await;
            }
            if !script.advance.is_zero() {
                tokio::time::advance(script.advance).await;
            }
            if let Some(error) = script.error {
                return stream::iter(vec![Err(error)]).boxed();
            }
            let chunks = stream::iter(script.chunks.into_iter().map(Ok).collect::<Vec<_>>());
            match script.after {
                After::Finish => chunks.boxed(),
                After::Hang => chunks.chain(stream::pending()).boxed(),
                After::Fail(error) => chunks.chain(stream::iter(vec![Err(error)])).boxed(),
            }
        })
        .flatten()
        .boxed()
    }

    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        if let Some(error) = &self.script.error {
            return Err(error.clone());
        }
        let mut models = self.script.models.clone();
        models.sort();
        Ok(models)
    }
}

/// Builds a new [`ScriptedModel`] from the current script on each call, and records the config
/// of each call and the model it built.
#[derive(Default)]
pub struct ScriptedFactory {
    script: Mutex<Script>,
    calls: Mutex<Vec<ProviderConfig>>,
    built: Mutex<Vec<Arc<ScriptedModel>>>,
}

impl ScriptedFactory {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Changes the script the next models play.
    pub fn script(&self, change: impl FnOnce(&mut Script)) {
        change(&mut lock(&self.script));
    }

    pub fn calls(&self) -> Vec<ProviderConfig> {
        lock(&self.calls).clone()
    }

    pub fn built(&self) -> Vec<Arc<ScriptedModel>> {
        lock(&self.built).clone()
    }

    /// The one model built for `model_name`.
    pub fn built_for(&self, model_name: &str) -> Arc<ScriptedModel> {
        let calls = self.calls();
        let built = self.built();
        let matching: Vec<_> = calls
            .iter()
            .zip(&built)
            .filter(|(config, _)| config.model == model_name)
            .map(|(_, model)| Arc::clone(model))
            .collect();
        assert_eq!(
            matching.len(),
            1,
            "one model built for {model_name:?}, in {:?}",
            calls.iter().map(|c| &c.model).collect::<Vec<_>>()
        );
        matching.into_iter().next().expect("one model")
    }
}

impl ChatModelFactory for ScriptedFactory {
    fn create(&self, provider: &ProviderConfig) -> Arc<dyn ChatModel> {
        let model = Arc::new(ScriptedModel::new(lock(&self.script).clone()));
        lock(&self.calls).push(provider.clone());
        lock(&self.built).push(Arc::clone(&model));
        model
    }
}

/// `model` is the very object `built` (Python's `is`).
pub fn is_same(model: &Arc<dyn ChatModel>, built: &Arc<ScriptedModel>) -> bool {
    std::ptr::addr_eq(Arc::as_ptr(model), Arc::as_ptr(built))
}

/// Two handles on one model.
pub fn are_same(first: &Arc<dyn ChatModel>, second: &Arc<dyn ChatModel>) -> bool {
    std::ptr::addr_eq(Arc::as_ptr(first), Arc::as_ptr(second))
}

/// The whole reply of `model` to `messages`, or the first error.
pub async fn reply(
    model: &Arc<dyn ChatModel>,
    messages: Vec<ChatMessage>,
) -> Result<String, ProviderError> {
    let mut stream = model.stream(messages, None);
    let mut text = String::new();
    while let Some(chunk) = stream.next().await {
        text.push_str(&chunk?);
    }
    Ok(text)
}

// ---------------------------------------------------------------- local mode's warm-ups

/// The local models each conversation's start asked the router to load; `fail_with` makes the
/// warm-up fail as the router would.
#[derive(Default)]
pub struct WarmUps {
    models: Mutex<Vec<String>>,
    error: Mutex<Option<String>>,
    watched: Mutex<Option<Arc<ScriptedFactory>>>,
    built_before: Mutex<Vec<Vec<String>>>,
}

impl WarmUps {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn models(&self) -> Vec<String> {
        lock(&self.models).clone()
    }

    pub fn fail_with(&self, reason: &str) {
        *lock(&self.error) = Some(reason.to_owned());
    }

    /// From now on, each warm-up notes the models `factory` had built when it started.
    pub fn watch(&self, factory: &Arc<ScriptedFactory>) {
        *lock(&self.watched) = Some(Arc::clone(factory));
    }

    /// For each warm-up since `watch`, the models built before it started, in order.
    pub fn built_before(&self) -> Vec<Vec<String>> {
        lock(&self.built_before).clone()
    }

    /// The warm-up to give the service. Like an HTTP call, it yields before it is done.
    pub fn warm_up(self: &Arc<Self>) -> WarmUp {
        let warm_ups = Arc::clone(self);
        Arc::new(move |model: String| {
            let warm_ups = Arc::clone(&warm_ups);
            let watched = lock(&warm_ups.watched).clone();
            if let Some(factory) = watched {
                let built = factory.calls().into_iter().map(|c| c.model).collect();
                lock(&warm_ups.built_before).push(built);
            }
            async move {
                tokio::task::yield_now().await;
                lock(&warm_ups.models).push(model);
                match lock(&warm_ups.error).clone() {
                    Some(reason) => Err(reason),
                    None => Ok(()),
                }
            }
            .boxed()
        })
    }
}

// ---------------------------------------------------------------- logs

/// What the code under test logged while a future ran, as `tracing-subscriber` formats it: one
/// line per event, `LEVEL target: message fields`.
#[derive(Clone, Default)]
pub struct Logs(Arc<Mutex<Vec<u8>>>);

/// One event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub level: String,
    pub target: String,
    /// The message and any fields after it.
    pub text: String,
}

impl Logs {
    pub fn lines(&self) -> Vec<Line> {
        String::from_utf8_lossy(&lock(&self.0))
            .lines()
            .filter_map(|line| {
                let (level, rest) = line.trim_start().split_once(' ')?;
                let (target, text) = rest.split_once(": ")?;
                Some(Line {
                    level: level.to_owned(),
                    target: target.to_owned(),
                    text: text.to_owned(),
                })
            })
            .collect()
    }

    /// Events at `WARN` or above (Python's `levelno >= logging.WARNING`), from any target.
    pub fn warnings(&self) -> Vec<Line> {
        self.lines()
            .into_iter()
            .filter(|line| line.level == "WARN" || line.level == "ERROR")
            .collect()
    }

    /// Events at `WARN` or above from `target` (Python's `record.name == ...`).
    pub fn warnings_from(&self, target: &str) -> Vec<Line> {
        self.warnings()
            .into_iter()
            .filter(|line| line.target == target)
            .collect()
    }

    /// Forgets what was logged so far (Python's `caplog.clear()`).
    pub fn clear(&self) {
        lock(&self.0).clear();
    }
}

struct LogWriter(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        lock(&self.0).extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A subscriber that wants every callsite `sometimes` (so each event asks the thread's own
/// default) and records nothing.
struct Interested;

impl tracing::Subscriber for Interested {
    fn register_callsite(
        &self,
        _: &'static tracing::Metadata<'static>,
    ) -> tracing::subscriber::Interest {
        tracing::subscriber::Interest::sometimes()
    }

    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        false
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, _: &tracing::Event<'_>) {}

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

/// Two [`Interested`] dispatchers that live as long as the process.
///
/// `tracing` caches whether a callsite is wanted when it is first reached. While a single
/// dispatcher has been made, it asks only the default of the thread that reached it
/// (`tracing-core`'s `Rebuilder::JustOne`): a test with no subscriber, on another thread, would
/// cache `never`, and a capture running at that moment would miss the callsite's events
/// (`tests/log_capture.rs`). With two made, every dispatcher alive is asked, and these answer
/// `sometimes`.
static INTERESTED: LazyLock<[tracing::Dispatch; 2]> = LazyLock::new(|| {
    [
        tracing::Dispatch::new(Interested),
        tracing::Dispatch::new(Interested),
    ]
});

/// Call before making a dispatcher to capture logs with (see [`INTERESTED`]).
pub fn keep_callsites_interested() {
    LazyLock::force(&INTERESTED);
}

/// Runs `future` with every event it emits, `TRACE` included, written to `logs`.
pub async fn capture_into<F: Future>(logs: &Logs, future: F) -> F::Output {
    keep_callsites_interested();
    let buffer = Arc::clone(&logs.0);
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || LogWriter(Arc::clone(&buffer)))
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .without_time()
        .with_target(true)
        .finish();
    future.with_subscriber(subscriber).await
}

/// Runs `future` and returns what it logged.
pub async fn capture<F: Future>(future: F) -> (F::Output, Logs) {
    let logs = Logs::default();
    let output = capture_into(&logs, future).await;
    (output, logs)
}
