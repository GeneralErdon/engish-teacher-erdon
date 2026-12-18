//! The note-taker's doubles (milestone 3, Tasks 14 to 16), as `test_notebook_worker.py` and
//! `test_notebook_check_job.py` build them:
//! - [`KindModel`]: one model name that answers each kind of prompt (Notes, check, plan,
//!   exercises, guide) from its script, records every call with its output budget, and runs a
//!   hook in a call of a kind before it answers, which can hold the answer until released;
//! - [`WatchedGate`]: the real provider gate behind `ProviderWait`, logging each wait;
//! - [`SavedLlm`]: the saved LLM settings, which a test can change (moving a task mid-wait) or
//!   make fail;
//! - [`HoldsAfter`]: a store double that writes as asked, then holds the caller until released
//!   (Python's `HeldAfterWrite`);
//! - [`Labs`] and [`Lab`]: learning folders in one temporary directory, each with a worker
//!   running over it, its own models, gate and settings.
//!
//! The worker runs on the test's runtime from the moment a lab is made; stopping it is the
//! api's shutdown (`NotebookService::close`). It is spawned with the test's current subscriber,
//! so a test whose body runs under `support::capture_into` sees what the worker logs.
//!
//! A test target that uses these declares `mod notebook_support;` and then
//! `#[path = "notebook_support/worker.rs"] mod worker;`: only the note-taker's targets compile
//! this file, so the other targets of `notebook_support` build before the worker exists.

#![allow(dead_code, reason = "each test target uses part of the doubles")]

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, FixedOffset, TimeZone as _};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream, StreamExt as _};
use tempfile::TempDir;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::instrument::WithSubscriber as _;
use vt_api::adapters::local_folder::LocalFolderStore;
use vt_api::domain::llm::{
    ChatMessage, LlmConfig, ProviderConfig, ProviderError, ProviderErrorReason, RegisteredProvider,
    Role, SavedLlmSettings, TaskAssignment, environment_config,
};
use vt_api::domain::notebook::paths::{RelPath, STATE_FILE};
use vt_api::domain::notebook::state::{NotebookState, parse_state};
use vt_api::ports::StorageError;
use vt_api::ports::learner::LearnerProfileRepository;
use vt_api::ports::llm::{ChatModel, ChatModelFactory, LlmConfigRepository};
use vt_api::ports::notebook::{FolderError, FolderStore, FolderStoreFactory, ProviderWait};
use vt_api::pydatetime::{LocalZone, local_zone};
use vt_api::secret::Secret;
use vt_api::services::folder_cache::FolderCache;
use vt_api::services::learner::LearnerService;
use vt_api::services::llm::{LlmDeps, LlmService};
use vt_api::services::notebook::NoteTaker as _;
use vt_api::services::notebook_worker::{NotebookWorker, WorkerDeps};
use vt_api::services::provider_gate::ProviderGate;
use vt_api::teacher::prompts;
use vt_contracts::learner::{CefrLevel, ExplanationLanguage, LearnerProfile};
use vt_contracts::library::Verdict;
use vt_contracts::llm::{ENVIRONMENT_PROVIDER_ID, LlmTask, ProviderKind};

use crate::notebook_support::{
    Behaviour, Call, Double, FailingStore, RecordingStore, put, text_on_disk,
};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().expect("a double's lock")
}

/// Long enough never to fire on a working worker; a broken one fails instead of hanging.
pub const TIMEOUT: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------- providers and models

/// The environment's provider: Notes and Material run on it unless a test moves Notes.
pub const ENV: &str = ENVIRONMENT_PROVIDER_ID;
/// An `anthropic` provider: output budgets are sent there.
pub const CLOUD: &str = "cloud";
/// A local server with no key.
pub const LOCAL: &str = "local";
pub const CONVERSATION_MODEL: &str = "gemma-3-4b-it-q4";
pub const NOTES_MODEL: &str = "notes-model";
pub const MATERIAL_MODEL: &str = "material-model";
pub const OTHER_NOTES_MODEL: &str = "other-notes-model";

/// The environment provider's key. Built, not a literal: secret scanners flag key-like
/// literals.
pub fn env_key() -> String {
    "fake".repeat(3) + "3456"
}

/// The `cloud` provider's key.
pub fn cloud_key() -> String {
    "fake".repeat(3) + "7890"
}

/// `VT_LLM_*`: Ollama Cloud, the conversation on `gemma-3-4b-it-q4`.
pub fn environment() -> LlmConfig {
    environment_config(
        ProviderKind::OllamaCloud,
        "https://ollama.com",
        CONVERSATION_MODEL,
        Secret::new(env_key()),
        None,
    )
}

/// "Anthropic at work".
pub fn cloud_provider() -> RegisteredProvider {
    provider(
        CLOUD,
        "Anthropic at work",
        ProviderKind::Anthropic,
        "https://api.anthropic.com",
        &cloud_key(),
    )
}

/// "Ollama at home", with no key.
pub fn local_provider() -> RegisteredProvider {
    provider(
        LOCAL,
        "Ollama at home",
        ProviderKind::Ollama,
        "http://localhost:11434",
        "",
    )
}

/// A provider registered from the UI.
pub fn provider(
    id: &str,
    name: &str,
    kind: ProviderKind,
    base_url: &str,
    key: &str,
) -> RegisteredProvider {
    RegisteredProvider {
        id: id.to_owned(),
        name: name.to_owned(),
        kind,
        base_url: base_url.to_owned(),
        api_key: Secret::new(key.to_owned()),
        from_environment: false,
    }
}

/// `_settings`: Notes and Material on their own models; Material always on the environment's
/// provider.
pub fn settings(notes_provider: &str, notes_model: &str) -> SavedLlmSettings {
    settings_with(
        vec![cloud_provider(), local_provider()],
        notes_provider,
        notes_model,
    )
}

/// [`settings`] with these providers registered.
pub fn settings_with(
    providers: Vec<RegisteredProvider>,
    notes_provider: &str,
    notes_model: &str,
) -> SavedLlmSettings {
    let assigned = |provider_id: &str, model: &str| TaskAssignment {
        provider_id: provider_id.to_owned(),
        model: model.to_owned(),
    };
    SavedLlmSettings {
        providers,
        tasks: [
            (LlmTask::Notes, assigned(notes_provider, notes_model)),
            (LlmTask::Material, assigned(ENV, MATERIAL_MODEL)),
        ]
        .into(),
    }
}

/// The environment's profile (the learner never saved one): B1, explanations in the native
/// language, Spanish.
pub fn profile() -> LearnerProfile {
    LearnerProfile {
        level: CefrLevel::B1,
        explanations: ExplanationLanguage::Native,
    }
}

pub const NATIVE_LANGUAGE: &str = "es";

/// UTC-3.
pub fn buenos_aires() -> FixedOffset {
    FixedOffset::west_opt(3 * 3600).expect("an offset")
}

/// The fixed clock: 2026-12-01 16:00 at UTC-3.
pub fn now() -> DateTime<FixedOffset> {
    buenos_aires()
        .with_ymd_and_hms(2026, 12, 1, 16, 0, 0)
        .single()
        .expect("a time")
}

/// The api's local zone: UTC-3.
pub fn zone() -> LocalZone {
    local_zone(|_| Some(buenos_aires()))
}

// ---------------------------------------------------------------- events

/// What happened, in order, across the gate and the models: `("wait", provider_id)` and
/// `("call", model name)`.
#[derive(Clone, Default)]
pub struct Events(Arc<Mutex<Vec<(String, String)>>>);

impl Events {
    pub fn push(&self, what: &str, who: &str) {
        lock(&self.0).push((what.to_owned(), who.to_owned()));
    }

    pub fn all(&self) -> Vec<(String, String)> {
        lock(&self.0).clone()
    }

    /// The index of the first `(what, who)`, if any.
    pub fn index(&self, what: &str, who: &str) -> Option<usize> {
        lock(&self.0)
            .iter()
            .position(|(was, by)| was == what && by == who)
    }

    pub fn contains(&self, what: &str, who: &str) -> bool {
        self.index(what, who).is_some()
    }
}

/// `asyncio.Event`.
#[derive(Clone)]
pub struct Event(watch::Sender<bool>);

impl Default for Event {
    fn default() -> Self {
        Self(watch::Sender::new(false))
    }
}

impl Event {
    pub fn set(&self) {
        self.0.send_replace(true);
    }

    pub fn is_set(&self) -> bool {
        *self.0.borrow()
    }

    /// Returns once set (at once if it is).
    pub async fn wait(&self) {
        let mut set = self.0.subscribe();
        // The sender lives as long as `self`.
        let _ = set.wait_for(|set| *set).await;
    }
}

// ---------------------------------------------------------------- the models

/// The kind of a note-taker prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Notes,
    Check,
    Plan,
    Exercises,
    Guide,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Notes => "notes",
            Self::Check => "check",
            Self::Plan => "plan",
            Self::Exercises => "exercises",
            Self::Guide => "guide",
        }
    }
}

/// `_start`: how a prompt starts, up to " for an English learner".
fn start(template: &str) -> &str {
    template
        .split(" for an English learner")
        .next()
        .unwrap_or(template)
}

/// `_kind`: the prompt's kind. Any other system prompt is the check prompt: one that started
/// like the Notes prompt would be taken for a Notes pass, and find no check answer scripted.
pub fn kind_of(messages: &[ChatMessage]) -> Kind {
    let first = messages.first().expect("a system message first");
    assert_eq!(first.role, Role::System, "{first:?}");
    [
        (Kind::Notes, prompts::NOTES),
        (Kind::Plan, prompts::MATERIAL_PLAN),
        (Kind::Exercises, prompts::EXERCISES),
        (Kind::Guide, prompts::GUIDE),
    ]
    .into_iter()
    .find(|(_, template)| first.content.starts_with(start(template)))
    .map_or(Kind::Check, |(kind, _)| kind)
}

/// Everything the model reads, system and user alike (`_text`).
pub fn text_of(messages: &[ChatMessage]) -> String {
    messages
        .iter()
        .map(|message| message.content.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// One scripted answer: a text, or a provider error raised instead.
#[derive(Debug, Clone)]
pub enum Answer {
    Text(String),
    Fails(ProviderError),
}

impl From<&str> for Answer {
    fn from(text: &str) -> Self {
        Self::Text(text.to_owned())
    }
}

impl From<String> for Answer {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

impl From<ProviderError> for Answer {
    fn from(error: ProviderError) -> Self {
        Self::Fails(error)
    }
}

/// `ProviderError("unavailable", message)`.
pub fn unavailable(message: &str) -> ProviderError {
    ProviderError {
        reason: ProviderErrorReason::Unavailable,
        message: message.to_owned(),
    }
}

/// What a call of a kind does before it answers (`during[kind]`).
enum Hook {
    /// In the next call only.
    Once(Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>),
    /// In every call, until replaced.
    Every(Arc<dyn Fn() + Send + Sync>),
}

#[derive(Default)]
struct Script {
    queued: HashMap<Kind, Vec<Answer>>,
    always: HashMap<Kind, Answer>,
    hooks: HashMap<Kind, Hook>,
}

struct ModelState {
    name: String,
    events: Events,
    script: Mutex<Script>,
    calls: Mutex<Vec<(Kind, Vec<ChatMessage>)>>,
    budgets: Mutex<Vec<(Kind, Option<u32>)>>,
    called: Event,
}

impl ModelState {
    /// The hook set for `kind`, taken out of the script (an `Every` hook stays), run with no
    /// lock held: it may script the model again.
    fn hook(&self, kind: Kind) -> Option<BoxFuture<'static, ()>> {
        let hook = {
            let mut script = lock(&self.script);
            let hook = script.hooks.remove(&kind)?;
            if let Hook::Every(every) = &hook {
                script.hooks.insert(kind, Hook::Every(Arc::clone(every)));
            }
            hook
        };
        match hook {
            Hook::Once(hook) => Some(hook()),
            Hook::Every(hook) => {
                hook();
                None
            }
        }
    }

    fn next_answer(&self, kind: Kind) -> Option<Answer> {
        let mut script = lock(&self.script);
        if let Some(queued) = script.queued.get_mut(&kind)
            && !queued.is_empty()
        {
            return Some(queued.remove(0));
        }
        script.always.get(&kind).cloned()
    }
}

/// Python's `ScriptedModel`: one model name. It answers each kind of prompt from its script, in
/// order, then with its `always` answer; an answer that is a provider error is raised. An
/// unscripted call fails as a provider would. Every call is recorded with the output budget it
/// asked for, and logged in the events as `("call", name)`. A hook set for a kind runs in the
/// next call of that kind (or every one) before it answers: what the learner, or the api, does
/// while the model writes.
#[derive(Clone)]
pub struct KindModel(Arc<ModelState>);

impl KindModel {
    pub fn new(name: &str, events: &Events) -> Self {
        Self(Arc::new(ModelState {
            name: name.to_owned(),
            events: events.clone(),
            script: Mutex::default(),
            calls: Mutex::default(),
            budgets: Mutex::default(),
            called: Event::default(),
        }))
    }

    pub fn name(&self) -> &str {
        &self.0.name
    }

    /// Queues these answers for calls of `kind`, in order.
    pub fn answer<A: Into<Answer>>(&self, kind: Kind, answers: impl IntoIterator<Item = A>) {
        lock(&self.0.script)
            .queued
            .entry(kind)
            .or_default()
            .extend(answers.into_iter().map(Into::into));
    }

    /// The answer to every call of `kind` once its queue is empty.
    pub fn always(&self, kind: Kind, answer: impl Into<Answer>) {
        lock(&self.0.script).always.insert(kind, answer.into());
    }

    /// `during[kind] = hook`: awaited in the next call of `kind`, before it answers.
    pub fn during<F>(&self, kind: Kind, hook: impl FnOnce() -> F + Send + 'static)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let hook: Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send> =
            Box::new(move || hook().boxed());
        lock(&self.0.script).hooks.insert(kind, Hook::Once(hook));
    }

    /// `during[kind] = _meanwhile(action)`: `action` runs in the next call of `kind`, before it
    /// answers.
    pub fn meanwhile(&self, kind: Kind, action: impl FnOnce() + Send + 'static) {
        self.during(kind, move || {
            action();
            async {}
        });
    }

    /// `action` runs in every call of `kind`, before it answers (a hook that sets itself
    /// again).
    pub fn meanwhile_every(&self, kind: Kind, action: impl Fn() + Send + Sync + 'static) {
        lock(&self.0.script)
            .hooks
            .insert(kind, Hook::Every(Arc::new(action)));
    }

    /// The next call of `kind` is asked and holds its answer until released: the model is
    /// still writing.
    pub fn hold(&self, kind: Kind) -> Held {
        let held = Held::default();
        let (asked, released) = (held.asked.clone(), held.released.clone());
        self.during(kind, move || async move {
            asked.set();
            released.wait().await;
        });
        held
    }

    /// Every call, in order.
    pub fn calls(&self) -> Vec<(Kind, Vec<ChatMessage>)> {
        lock(&self.0.calls).clone()
    }

    /// The messages of every call of `kind`, in order.
    pub fn seen(&self, kind: Kind) -> Vec<Vec<ChatMessage>> {
        lock(&self.0.calls)
            .iter()
            .filter(|(called, _)| *called == kind)
            .map(|(_, messages)| messages.clone())
            .collect()
    }

    /// `max_tokens` of every call, in order.
    pub fn budgets(&self) -> Vec<(Kind, Option<u32>)> {
        lock(&self.0.budgets).clone()
    }

    /// Returns once the model was called.
    pub async fn called(&self) {
        self.0.called.wait().await;
    }
}

/// A call held by [`KindModel::hold`].
#[derive(Clone, Default)]
pub struct Held {
    asked: Event,
    released: Event,
}

impl Held {
    /// Returns once the held call was made.
    pub async fn asked(&self) {
        self.asked.wait().await;
    }

    pub fn was_asked(&self) -> bool {
        self.asked.is_set()
    }

    /// Lets the held call answer.
    pub fn release(&self) {
        self.released.set();
    }
}

#[async_trait]
impl ChatModel for KindModel {
    fn stream(
        &self,
        messages: Vec<ChatMessage>,
        max_tokens: Option<u32>,
    ) -> BoxStream<'static, Result<String, ProviderError>> {
        let model = Arc::clone(&self.0);
        stream::once(async move {
            let kind = kind_of(&messages);
            lock(&model.calls).push((kind, messages));
            lock(&model.budgets).push((kind, max_tokens));
            model.events.push("call", &model.name);
            model.called.set();
            // A provider answers later: the rest of the api runs meanwhile.
            tokio::task::yield_now().await;
            if let Some(meanwhile) = model.hook(kind) {
                meanwhile.await;
            }
            let answer = match model.next_answer(kind) {
                None => Err(unavailable(&format!(
                    "{} has nothing scripted for {}.",
                    model.name,
                    kind.as_str()
                ))),
                Some(Answer::Fails(error)) => Err(error),
                Some(Answer::Text(text)) => Ok(text),
            };
            match answer {
                Err(error) => stream::iter(vec![Err(error)]).boxed(),
                Ok(text) => {
                    // In two chunks: the worker joins them.
                    let middle = text.chars().count() / 2;
                    let first: String = text.chars().take(middle).collect();
                    let second: String = text.chars().skip(middle).collect();
                    stream::iter(vec![Ok(first), Ok(second)]).boxed()
                }
            }
        })
        .flatten()
        .boxed()
    }

    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        Ok(vec![self.0.name.clone()])
    }
}

/// `chat_models`: the model named in the config.
pub struct Models(HashMap<String, KindModel>);

impl Models {
    pub fn of(models: &[&KindModel]) -> Self {
        Self(
            models
                .iter()
                .map(|model| (model.name().to_owned(), (*model).clone()))
                .collect(),
        )
    }
}

impl ChatModelFactory for Models {
    fn create(&self, provider: &ProviderConfig) -> Arc<dyn ChatModel> {
        let model = self
            .0
            .get(&provider.model)
            .unwrap_or_else(|| panic!("no scripted model named {:?}", provider.model));
        Arc::new(model.clone())
    }
}

// ---------------------------------------------------------------- the gate

/// Python's `WatchedGate`: the real gate, logging each `wait_free` in the events as `("wait",
/// provider_id)`, with the time it started; `waiting` is set when one has to wait.
pub struct WatchedGate {
    gate: ProviderGate,
    events: Events,
    waiting: Event,
    waits: Mutex<Vec<(String, Instant)>>,
}

impl WatchedGate {
    pub fn new(events: &Events) -> Self {
        Self {
            gate: ProviderGate::new(),
            events: events.clone(),
            waiting: Event::default(),
            waits: Mutex::default(),
        }
    }

    /// A conversation opened on `provider_id`.
    pub fn opened(&self, provider_id: &str) {
        self.gate.opened(provider_id);
    }

    /// A conversation on `provider_id` closed.
    pub fn closed(&self, provider_id: &str) {
        self.gate.closed(provider_id);
    }

    pub fn is_busy(&self, provider_id: &str) -> bool {
        self.gate.busy(provider_id)
    }

    /// Returns once a `wait_free` had to wait.
    pub async fn waiting(&self) {
        self.waiting.wait().await;
    }

    /// Every `wait_free`: the provider and when it started (on the runtime's clock).
    pub fn waits(&self) -> Vec<(String, Instant)> {
        lock(&self.waits).clone()
    }
}

#[async_trait]
impl ProviderWait for WatchedGate {
    fn busy(&self, provider_id: &str) -> bool {
        self.gate.busy(provider_id)
    }

    async fn wait_free(&self, provider_id: &str) {
        self.events.push("wait", provider_id);
        lock(&self.waits).push((provider_id.to_owned(), Instant::now()));
        if self.gate.busy(provider_id) {
            self.waiting.set();
        }
        self.gate.wait_free(provider_id).await;
    }
}

// ---------------------------------------------------------------- settings

/// The saved LLM settings (`LlmConfigRepository`): a test can change them past the service, as
/// another window would, or make every call fail as a closed database does.
pub struct SavedLlm {
    saved: Mutex<Option<SavedLlmSettings>>,
    failing: AtomicBool,
}

impl SavedLlm {
    pub fn new(saved: Option<SavedLlmSettings>) -> Self {
        Self {
            saved: Mutex::new(saved),
            failing: AtomicBool::new(false),
        }
    }

    pub fn saved(&self) -> Option<SavedLlmSettings> {
        lock(&self.saved).clone()
    }

    /// Replaces what is saved (the learner moving a task in Settings).
    pub fn put(&self, settings: Option<SavedLlmSettings>) {
        *lock(&self.saved) = settings;
    }

    /// From now on every call fails with `StorageError::Closed` (`true`), or works again.
    pub fn fail(&self, failing: bool) {
        self.failing.store(failing, Ordering::SeqCst);
    }

    fn check(&self) -> Result<(), StorageError> {
        if self.failing.load(Ordering::SeqCst) {
            Err(StorageError::Closed)
        } else {
            Ok(())
        }
    }
}

#[async_trait]
impl LlmConfigRepository for SavedLlm {
    async fn load(&self) -> Result<Option<SavedLlmSettings>, StorageError> {
        self.check()?;
        Ok(self.saved())
    }

    async fn save(&self, settings: &SavedLlmSettings) -> Result<(), StorageError> {
        self.check()?;
        self.put(Some(settings.clone()));
        Ok(())
    }

    async fn clear(&self) -> Result<(), StorageError> {
        self.check()?;
        self.put(None);
        Ok(())
    }
}

/// The learner never saved a profile: the environment's applies.
pub struct NoSavedProfile;

#[async_trait]
impl LearnerProfileRepository for NoSavedProfile {
    async fn load(&self) -> Result<Option<LearnerProfile>, StorageError> {
        Ok(None)
    }

    async fn save(&self, _profile: &LearnerProfile) -> Result<(), StorageError> {
        panic!("the worker never saves the profile");
    }
}

/// How the worker reads the Automatic-material switch (`WorkerDeps::auto_material`).
pub type AutoMaterial =
    Arc<dyn Fn() -> BoxFuture<'static, Result<bool, StorageError>> + Send + Sync>;

/// Automatic material, as the service reads it from the settings (`Switch`).
#[derive(Clone)]
pub struct Switch(Arc<AtomicBool>);

impl Switch {
    pub fn new(on: bool) -> Self {
        Self(Arc::new(AtomicBool::new(on)))
    }

    pub fn set(&self, on: bool) {
        self.0.store(on, Ordering::SeqCst);
    }

    /// What the worker reads it through.
    pub fn reader(&self) -> AutoMaterial {
        let on = Arc::clone(&self.0);
        Arc::new(move || {
            let on = on.load(Ordering::SeqCst);
            async move { Ok(on) }.boxed()
        })
    }
}

// ---------------------------------------------------------------- held after a write

struct HoldState {
    picks: Box<dyn Fn(&Call) -> bool + Send + Sync>,
    reached: Event,
    released: Event,
}

/// Python's `HeldAfterWrite`: the calls it picks reach the folder as asked, then hold the
/// caller until released: the moment the api's shutdown stops the worker in the middle of its
/// writes. One handle serves every store made from it.
#[derive(Clone)]
pub struct HoldsAfter(Arc<HoldState>);

impl HoldsAfter {
    /// Holds after each guarded write of `path`.
    pub fn guarded_write_of(path: &str) -> Self {
        let path = path.to_owned();
        Self(Arc::new(HoldState {
            picks: Box::new(move |call| call.is_guarded_write_of(&path)),
            reached: Event::default(),
            released: Event::default(),
        }))
    }

    /// Holds after each write of `path`, guarded or not (`state.json`'s, say).
    pub fn writes_of(path: &str) -> Self {
        let path = path.to_owned();
        Self(Arc::new(HoldState {
            picks: Box::new(move |call| match call {
                Call::Write(written) | Call::WriteIfUnchanged(written, _) => {
                    written.as_str() == path
                }
                _ => false,
            }),
            reached: Event::default(),
            released: Event::default(),
        }))
    }

    /// The local folder at `root`, held after the picked calls.
    pub fn store(&self, root: &Path) -> Arc<dyn FolderStore> {
        Arc::new(Double::over(
            Arc::new(LocalFolderStore::new(root.to_path_buf())),
            self.clone(),
        ))
    }

    /// What a lab makes its stores with.
    pub fn stores(&self) -> StoreMaker {
        let holds = self.clone();
        Arc::new(move |root: &Path| holds.store(root))
    }

    /// Returns once a picked call reached the folder and is held.
    pub async fn reached(&self) {
        self.0.reached.wait().await;
    }

    pub fn was_reached(&self) -> bool {
        self.0.reached.is_set()
    }

    /// Lets the held calls, and every later one, return.
    pub fn release(&self) {
        self.0.released.set();
    }
}

#[async_trait]
impl Behaviour for HoldsAfter {
    async fn before(&self, _call: &Call) -> Result<(), FolderError> {
        Ok(())
    }

    async fn after(&self, call: &Call) {
        if (self.0.picks)(call) {
            self.0.reached.set();
            self.0.released.wait().await;
        }
    }
}

// ---------------------------------------------------------------- labs

/// Makes the store a lab uses for a folder.
pub type StoreMaker = Arc<dyn Fn(&Path) -> Arc<dyn FolderStore> + Send + Sync>;

/// The local folder.
pub fn local_stores() -> StoreMaker {
    Arc::new(|root: &Path| Arc::new(LocalFolderStore::new(root.to_path_buf())))
}

/// The local folder at each root, recorded, with `hook(root, call)` run right before each call
/// reaches it (on the caller's task, so it may touch the disk directly).
pub fn hooked_stores(hook: impl Fn(&Path, &Call) + Send + Sync + 'static) -> StoreMaker {
    let hook = Arc::new(hook);
    Arc::new(move |root: &Path| {
        let store = RecordingStore::new(root);
        let (hook, root) = (Arc::clone(&hook), root.to_path_buf());
        store.set_before(move |call| hook(&root, call));
        Arc::new(store)
    })
}

/// Python's `AlwaysSaving`: the learner's editor (or a sync tool that rewrites what it syncs)
/// saves the files `watched` picks again, a line break longer, right before every guarded write
/// of them: the worker never finds one as it read it.
pub fn always_saving(watched: impl Fn(&RelPath) -> bool + Send + Sync + 'static) -> StoreMaker {
    hooked_stores(move |root, call| {
        if let Call::WriteIfUnchanged(path, _) = call
            && watched(path)
        {
            let file = root.join(path.as_str());
            if let Ok(text) = fs::read_to_string(&file) {
                fs::write(&file, text + "\n").expect("saved again");
            }
        }
    })
}

/// Python's `EditOnFirstWrite`: the learner saves `edit(text)` to `path` right before the
/// worker's first guarded write of it, so the write finds the file changed since it was read.
/// `edited` is set once that happened.
pub fn edit_on_first_write(
    path: &str,
    edit: impl Fn(&str) -> String + Send + Sync + 'static,
    edited: Arc<AtomicBool>,
) -> StoreMaker {
    let path = path.to_owned();
    hooked_stores(move |root, call| {
        if call.is_guarded_write_of(&path) && !edited.swap(true, Ordering::SeqCst) {
            let file = root.join(&path);
            let current = fs::read_to_string(&file).expect("the file, to edit");
            fs::write(&file, edit(&current)).expect("edited");
        }
    })
}

/// Python's `GoneOnFirstRead`: the learner deletes `path` in the instant between the worker
/// listing the folder and reading the file.
pub fn gone_on_first_read(path: &str) -> StoreMaker {
    let path = path.to_owned();
    hooked_stores(move |root, call| {
        if call.is_read_of(&path) {
            let _ = fs::remove_file(root.join(&path));
        }
    })
}

/// Python's `Unreadable`, for the folders named `name`: every read fails as a drive gone away
/// does ("Input/output error"); the other folders are the local folder.
pub fn unreadable_folders_named(name: &str) -> StoreMaker {
    let name = name.to_owned();
    Arc::new(move |root: &Path| -> Arc<dyn FolderStore> {
        if root.file_name().is_some_and(|file| file == name.as_str()) {
            Arc::new(FailingStore::when(root, |call| {
                matches!(call, Call::Read(_)).then(|| FolderError::Unavailable {
                    message: "The learning folder could not be read: Input/output error."
                        .to_owned(),
                    reason: "Input/output error".to_owned(),
                })
            }))
        } else {
            Arc::new(LocalFolderStore::new(root.to_path_buf()))
        }
    })
}

/// How a lab is made (`make_lab`'s keywords).
#[derive(Clone)]
pub struct Options {
    /// The provider the Notes task is assigned to.
    pub notes_provider: String,
    /// Automatic material.
    pub auto: bool,
    /// The store for each folder (`store=` or `wrap=`).
    pub stores: StoreMaker,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            notes_provider: ENV.to_owned(),
            auto: false,
            stores: local_stores(),
        }
    }
}

/// Learning folders side by side in one temporary directory (Python's `tmp_path`).
pub struct Labs {
    temp: TempDir,
}

impl Labs {
    pub fn new() -> Self {
        Self {
            temp: TempDir::new().expect("a temporary folder"),
        }
    }

    /// The folder `name` in the temporary directory (not created).
    pub fn root(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }

    /// `make_lab(name)`.
    pub fn make(&self, name: &str) -> Lab {
        self.make_with(name, &Options::default())
    }

    /// `make_lab(name, ...)`: the folder with `sessions/` in it, and a worker running over it.
    pub fn make_with(&self, name: &str, options: &Options) -> Lab {
        let root = self.root(name);
        fs::create_dir_all(root.join("sessions")).expect("the folder");
        let events = Events::default();
        let notes = KindModel::new(NOTES_MODEL, &events);
        let material = KindModel::new(MATERIAL_MODEL, &events);
        let other = KindModel::new(OTHER_NOTES_MODEL, &events);
        let saved = Arc::new(SavedLlm::new(Some(settings(
            &options.notes_provider,
            NOTES_MODEL,
        ))));
        let provider_ids = AtomicUsize::new(1);
        let llm = Arc::new(LlmService::new(LlmDeps {
            repository: Arc::clone(&saved) as Arc<dyn LlmConfigRepository>,
            chat_models: Arc::new(Models::of(&[&notes, &material, &other])),
            environment: environment(),
            new_id: Arc::new(move || format!("p{}", provider_ids.fetch_add(1, Ordering::SeqCst))),
            warm_up: None,
        }));
        let learner = Arc::new(LearnerService::new(
            Arc::new(NoSavedProfile),
            profile(),
            NATIVE_LANGUAGE.to_owned(),
        ));
        let stores = Stores::default();
        let folders: FolderStoreFactory = {
            let stores = stores.clone();
            let make = Arc::clone(&options.stores);
            Arc::new(move |folder: &Path| stores.get_or_make(folder, &make))
        };
        let gate = Arc::new(WatchedGate::new(&events));
        let switch = Switch::new(options.auto);
        let state_lock = Arc::new(tokio::sync::Mutex::new(()));
        let cache = Arc::new(FolderCache::new(zone()));
        let ids = AtomicUsize::new(1);
        let worker = NotebookWorker::new(WorkerDeps {
            llm: Arc::clone(&llm),
            learner,
            folders,
            gate: Arc::clone(&gate) as Arc<dyn ProviderWait>,
            auto_material: switch.reader(),
            now: Arc::new(now),
            new_id: Arc::new(move || format!("id-{}", ids.fetch_add(1, Ordering::SeqCst))),
            state_lock: Arc::clone(&state_lock),
            cache: Arc::clone(&cache),
        });
        let stop = CancellationToken::new();
        let task = tokio::spawn(
            Arc::clone(&worker)
                .run(stop.clone())
                .with_current_subscriber(),
        );
        Lab {
            root,
            worker,
            gate,
            llm,
            saved,
            switch,
            state_lock,
            cache,
            events,
            notes,
            material,
            other,
            stores,
            stop,
            task: Mutex::new(Some(task)),
        }
    }
}

/// The store the worker uses for each folder, once it used it.
#[derive(Clone, Default)]
pub struct Stores(Arc<Mutex<HashMap<PathBuf, Arc<dyn FolderStore>>>>);

impl Stores {
    fn get_or_make(&self, folder: &Path, make: &StoreMaker) -> Arc<dyn FolderStore> {
        Arc::clone(
            lock(&self.0)
                .entry(folder.to_path_buf())
                .or_insert_with(|| make(folder)),
        )
    }

    /// The store made for `folder`, if the worker asked for one.
    pub fn get(&self, folder: &Path) -> Option<Arc<dyn FolderStore>> {
        lock(&self.0).get(folder).cloned()
    }
}

/// One learning folder and a running worker over it (Python's `Lab`).
pub struct Lab {
    pub root: PathBuf,
    pub worker: Arc<NotebookWorker>,
    pub gate: Arc<WatchedGate>,
    pub llm: Arc<LlmService>,
    pub saved: Arc<SavedLlm>,
    pub switch: Switch,
    pub state_lock: Arc<tokio::sync::Mutex<()>>,
    pub cache: Arc<FolderCache>,
    pub events: Events,
    pub notes: KindModel,
    pub material: KindModel,
    pub other: KindModel,
    pub stores: Stores,
    /// Cancelling it is the api shutting down (`NotebookService::close`).
    pub stop: CancellationToken,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for Lab {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Lab {
    /// `drain()`, within [`TIMEOUT`].
    pub async fn drain(&self) {
        tokio::time::timeout(TIMEOUT, self.worker.drain())
            .await
            .unwrap_or_else(|_| panic!("the worker is idle within {TIMEOUT:?}"));
    }

    /// Queues a check of `path` and waits until it is done.
    pub async fn check(&self, path: &str) {
        self.worker.enqueue_check(&self.root, RelPath::new(path));
        self.drain().await;
    }

    /// Queues the Notes pass for `path` and waits until everything it led to is done.
    pub async fn pass_for(&self, path: &str) {
        self.worker.enqueue_notes(&self.root, RelPath::new(path));
        self.drain().await;
    }

    /// The running `run()`, to await once stopped.
    pub fn take_task(&self) -> JoinHandle<()> {
        lock(&self.task).take().expect("the worker's task, once")
    }

    /// `run()` has returned.
    pub fn has_stopped(&self) -> bool {
        lock(&self.task)
            .as_ref()
            .is_none_or(JoinHandle::is_finished)
    }

    /// Stops the worker and waits, within [`TIMEOUT`], for `run()` to return.
    pub async fn shut_down(&self) {
        self.stop.cancel();
        tokio::time::timeout(TIMEOUT, self.take_task())
            .await
            .unwrap_or_else(|_| panic!("run() returns within {TIMEOUT:?} of the stop"))
            .expect("run() ends without a panic");
    }

    /// A file the learner (or an earlier run) left in the folder.
    pub fn put(&self, path: &str, text: &str) {
        put(&self.root, path, text);
    }

    pub fn text(&self, path: &str) -> String {
        text_on_disk(&self.root.join(path))
    }

    pub fn exists(&self, path: &str) -> bool {
        self.root.join(path).exists()
    }

    /// The learner deletes the file.
    pub fn remove(&self, path: &str) {
        let file = self.root.join(path);
        fs::remove_file(&file).unwrap_or_else(|error| panic!("{}: {error}", file.display()));
    }

    /// `state.json`, which must parse.
    pub fn state(&self) -> NotebookState {
        parse_state(&self.text(STATE_FILE)).unwrap_or_else(|error| panic!("state.json: {error}"))
    }

    /// The verdicts `state.json` records for the items of `path`, in order.
    pub fn verdicts(&self, path: &str) -> Vec<Option<Verdict>> {
        self.state()
            .items
            .iter()
            .filter(|item| item.path == path)
            .map(|item| item.verdict)
            .collect()
    }
}

/// `frozenset(paths)`.
pub fn paths(paths: &[&str]) -> HashSet<RelPath> {
    paths.iter().map(|path| RelPath::new(path)).collect()
}
