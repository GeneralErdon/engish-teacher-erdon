//! Fakes shared by the tests of local mode's services (`local_models_service`, `setup_service`):
//! the models folder, the engines, the hardware probe, and the real `LlmService` and
//! `SpeechService` of local mode over in-memory settings.
//!
//! They stand in for Python's `tests/local_fakes.py`:
//! - [`FakeFiles`] is `FakeFiles`, the models folder as `HfModelFiles` with `resume` behaves
//!   where the services can tell;
//! - [`FakeEngines`] is `FakeSupervisor`: `models_changed()` and `status()`;
//! - [`FakeProbe`] is `FakeProbe`;
//! - [`local_llm`] and [`local_speech`] build the real services, with the fakes of `support`
//!   and `speech_service_support` behind them.
//!
//! **One list of events.** The folder and the engines write to the same [`Events`], so a test
//! reads the order of what happened: `download <id>`, `done <id>`, `delete <id>` and
//! `models_changed`.
//!
//! **Nothing waits on the clock.** [`eventually`] looks again every few milliseconds until a
//! condition holds, and gives up after [`LIMIT`], which only guards against a hang.

#![allow(dead_code, reason = "each test target uses part of the fakes")]

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::watch;
use vt_api::domain::llm::{SavedLlmSettings, environment_config, resolve_task};
use vt_api::domain::local_models::{LOCAL_CHAT, LocalChatEntry};
use vt_api::domain::speech::{SpeechSettingsError, entry_for};
use vt_api::ports::StorageError;
use vt_api::ports::engines::Engines;
use vt_api::ports::llm::LlmConfigRepository;
use vt_api::ports::speech::{DownloadFailure, ModelFiles};
use vt_api::ports::system::SystemProbe;
use vt_api::secret::Secret;
use vt_api::services::llm::{LlmDeps, LlmService};
use vt_api::services::speech::SpeechService;
use vt_contracts::llm::{
    ENVIRONMENT_PROVIDER_ID, LlmTask, ProviderCreate, ProviderKind, TaskInput,
};
use vt_contracts::local::{EngineName, EngineState, EngineStatus, GpuInfo, LocalTier};
use vt_contracts::speech::DownloadProgress;

use crate::speech_service_support::{Fakes, MemorySpeechRepository};
use crate::support::{MemoryRepository, ScriptedFactory, sequential_ids};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().expect("a fake's lock")
}

// ---------------------------------------------------------------- waiting

/// How long a test waits for something the services should do at once before calling it hung.
pub const LIMIT: Duration = Duration::from_secs(10);

/// `future`, or a panic naming `what` once [`LIMIT`] has passed.
pub async fn within<F: Future>(what: &str, future: F) -> F::Output {
    tokio::time::timeout(LIMIT, future)
        .await
        .unwrap_or_else(|_| panic!("{what} did not happen within {LIMIT:?}"))
}

/// Returns once `done` is true, looking every few milliseconds, or panics naming `what` once
/// [`LIMIT`] has passed.
pub async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    within(what, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
}

/// Lets anything still pending happen (a download nobody asked for, say), before a test checks
/// that it did not.
pub async fn turns() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    tokio::time::sleep(Duration::from_millis(20)).await;
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

// ---------------------------------------------------------------- the models

/// The recognition default of local mode.
pub const SMALL_Q8: &str = "ggerganov/whisper.cpp/ggml-small.en-q8_0.bin";
pub const SMALL_Q8_KEY: &str = "whispercpp-small-en-q8";
pub const SMALL_Q8_MB: i64 = 264;
/// Offered only in local mode.
pub const BASE_Q8: &str = "ggerganov/whisper.cpp/ggml-base.en-q8_0.bin";
pub const BASE_Q8_KEY: &str = "whispercpp-base-en-q8";
pub const BASE_Q8_MB: i64 = 78;
/// Another recognition model of the catalog, 148 MB.
pub const BASE_EN: &str = "ggerganov/whisper.cpp/ggml-base.en.bin";
pub const BASE_EN_KEY: &str = "whispercpp-base-en";
/// The voice: a whole repository.
pub const KOKORO: &str = "ggml-org/Kokoro-82M-GGUF";
pub const KOKORO_KEY: &str = "kokoro";
pub const KOKORO_MB: i64 = 258;

/// The local chat model of `tier`.
pub fn chat(tier: LocalTier) -> &'static LocalChatEntry {
    LOCAL_CHAT
        .iter()
        .find(|entry| entry.tier == tier)
        .expect("a chat model of each tier")
}

/// What the folder reports as a download's total: the model's catalog size.
pub fn total_bytes(model_id: &str) -> i64 {
    let approx_mb = LOCAL_CHAT
        .iter()
        .find(|entry| entry.model_id == model_id)
        .map(|entry| entry.approx_mb)
        .or_else(|| entry_for(model_id).map(|entry| i64::from(entry.approx_mb)))
        .unwrap_or(1);
    approx_mb * 1_000_000
}

// ---------------------------------------------------------------- the events

/// What the folder and the engines did, in order.
#[derive(Clone, Default)]
pub struct Events(Arc<Mutex<Vec<String>>>);

impl Events {
    pub fn push(&self, event: impl Into<String>) {
        lock(&self.0).push(event.into());
    }

    pub fn all(&self) -> Vec<String> {
        lock(&self.0).clone()
    }

    pub fn contains(&self, event: &str) -> bool {
        lock(&self.0).iter().any(|seen| seen == event)
    }

    pub fn clear(&self) {
        lock(&self.0).clear();
    }
}

// ---------------------------------------------------------------- the models folder

#[derive(Clone)]
struct Running {
    model_id: String,
    progress: DownloadProgress,
    at_gate: bool,
}

#[derive(Default)]
struct Folder {
    /// Complete in the folder.
    models: BTreeSet<String>,
    /// What an unfinished download left, kept to resume from.
    partial: BTreeSet<String>,
    hold: bool,
    fail: BTreeMap<String, SpeechSettingsError>,
    downloads: Vec<String>,
    cancels: usize,
    interrupted: Vec<String>,
    deleted: Vec<String>,
    elsewhere: Option<(String, DownloadProgress)>,
    overlaps: Vec<String>,
}

/// The models folder, as `HfModelFiles` with `resume` behaves where the services can tell:
/// - one download at a time, which `progress()` reports with its bytes, and `present()` never
///   counts a model while it is being written;
/// - `cancel()`, the learner's Cancel, stops the download, which answers
///   `DownloadFailure::Cancelled`, and removes its partial file;
/// - a download that fails, or whose future is dropped (a task aborted: the app closing), keeps
///   its partial file.
///
/// With [`FakeFiles::hold`], every download stops half-way, at a gate, until the test calls
/// [`FakeFiles::release`].
pub struct FakeFiles {
    events: Events,
    folder: Mutex<Folder>,
    running: watch::Sender<Option<Running>>,
    released: watch::Sender<bool>,
    cancelling: watch::Sender<bool>,
}

/// Leaves the folder with no download running, however `download` ends; one that ends without
/// an answer was dropped.
struct Leave<'a> {
    files: &'a FakeFiles,
    model_id: &'a str,
    answered: bool,
}

impl Drop for Leave<'_> {
    fn drop(&mut self) {
        if !self.answered {
            lock(&self.files.folder)
                .interrupted
                .push(self.model_id.to_owned());
        }
        self.files.running.send_replace(None);
    }
}

impl FakeFiles {
    pub fn new(events: &Events) -> Arc<Self> {
        Arc::new(Self {
            events: events.clone(),
            folder: Mutex::new(Folder::default()),
            running: watch::Sender::new(None),
            released: watch::Sender::new(false),
            cancelling: watch::Sender::new(false),
        })
    }

    /// The folder as the services hold it. Every clone is the same folder to
    /// `downloads::{reserve, busy}`.
    pub fn shared(self: &Arc<Self>) -> Arc<dyn ModelFiles> {
        Arc::clone(self) as Arc<dyn ModelFiles>
    }

    // what the folder holds

    /// These models are complete in the folder.
    pub fn add(&self, model_ids: &[&str]) {
        let mut folder = lock(&self.folder);
        for id in model_ids {
            folder.models.insert((*id).to_owned());
        }
    }

    pub fn has(&self, model_id: &str) -> bool {
        lock(&self.folder).models.contains(model_id)
    }

    /// An earlier, unfinished download left these.
    pub fn add_partial(&self, model_ids: &[&str]) {
        let mut folder = lock(&self.folder);
        for id in model_ids {
            folder.partial.insert((*id).to_owned());
        }
    }

    pub fn has_partial(&self, model_id: &str) -> bool {
        lock(&self.folder).partial.contains(model_id)
    }

    // the test's controls

    /// Every download waits half-way for [`FakeFiles::release`].
    pub fn hold(&self) {
        lock(&self.folder).hold = true;
    }

    /// The next download of `model_id` fails once, half-way, with `error`.
    pub fn fail(&self, model_id: &str, error: SpeechSettingsError) {
        lock(&self.folder).fail.insert(model_id.to_owned(), error);
    }

    /// The model whose download waits for [`FakeFiles::release`], once one does.
    pub async fn at_gate(&self) -> String {
        let mut running = self.running.subscribe();
        within("a download reaching the gate", async {
            running
                .wait_for(|running| running.as_ref().is_some_and(|running| running.at_gate))
                .await
                .expect("the fake's channel")
                .as_ref()
                .expect("a running download")
                .model_id
                .clone()
        })
        .await
    }

    /// Lets the download at the gate go on.
    pub fn release(&self) {
        self.running.send_modify(|running| {
            let running = running.as_mut().expect("a running download");
            assert!(running.at_gate, "{} is not at the gate", running.model_id);
            running.at_gate = false;
        });
        self.released.send_replace(true);
    }

    /// Stops holding: the download at the gate, if any, goes on, and so do the next ones.
    pub fn release_all(&self) {
        let mut folder = lock(&self.folder);
        folder.hold = false;
        let at_gate = self
            .running
            .borrow()
            .as_ref()
            .is_some_and(|running| running.at_gate);
        if at_gate {
            self.release();
        }
    }

    /// A download begins that the folder reports but nobody here runs, as another process of
    /// the same folder would show.
    pub fn begin_elsewhere(&self, model_id: &str) {
        lock(&self.folder).elsewhere = Some((
            model_id.to_owned(),
            DownloadProgress {
                done_bytes: 0,
                total_bytes: Some(total_bytes(model_id)),
            },
        ));
    }

    pub fn end_elsewhere(&self) {
        lock(&self.folder).elsewhere = None;
    }

    // what happened

    /// The model whose download runs now.
    pub fn downloading(&self) -> Option<String> {
        self.running
            .borrow()
            .as_ref()
            .map(|running| running.model_id.clone())
    }

    /// Every download asked for, in order. Panics if two ever ran at once.
    pub fn downloads(&self) -> Vec<String> {
        let folder = lock(&self.folder);
        assert_eq!(
            folder.overlaps,
            Vec::<String>::new(),
            "the folder downloads one model at a time"
        );
        folder.downloads.clone()
    }

    /// `cancel()` calls that stopped a download: the learner's Cancel.
    pub fn cancels(&self) -> usize {
        lock(&self.folder).cancels
    }

    /// Downloads dropped before they answered: a task aborted, as the app closing does.
    pub fn interrupted(&self) -> Vec<String> {
        lock(&self.folder).interrupted.clone()
    }

    pub fn deleted(&self) -> Vec<String> {
        lock(&self.folder).deleted.clone()
    }

    fn written(&self) -> Option<String> {
        self.downloading()
    }

    fn complete(&self, model_id: &str) -> bool {
        self.has(model_id) && self.written().as_deref() != Some(model_id)
    }
}

#[async_trait]
impl ModelFiles for FakeFiles {
    fn progress(&self) -> Option<(String, DownloadProgress)> {
        let running = self.running.borrow().clone();
        running
            .map(|running| (running.model_id, running.progress))
            .or_else(|| lock(&self.folder).elsewhere.clone())
    }

    async fn download(&self, model_id: &str) -> Result<(), DownloadFailure> {
        let total = total_bytes(model_id);
        {
            let mut folder = lock(&self.folder);
            let other = self.downloading();
            if let Some(other) = other {
                let overlap = format!("{model_id} asked while {other} downloads");
                folder.overlaps.push(overlap.clone());
                drop(folder);
                panic!("{overlap}");
            }
            folder.downloads.push(model_id.to_owned());
            self.released.send_replace(false);
            self.cancelling.send_replace(false);
            self.running.send_replace(Some(Running {
                model_id: model_id.to_owned(),
                progress: DownloadProgress {
                    done_bytes: 0,
                    total_bytes: Some(total),
                },
                at_gate: false,
            }));
        }
        self.events.push(format!("download {model_id}"));
        let mut leave = Leave {
            files: self,
            model_id,
            answered: false,
        };

        tokio::task::yield_now().await;
        let mut cancelled = *self.cancelling.borrow();
        // Whether it waits is settled with the folder locked, as `release_all` looks: a
        // download is either let through or seen at the gate, on any number of threads.
        let hold = {
            let mut folder = lock(&self.folder);
            folder.partial.insert(model_id.to_owned());
            let hold = folder.hold && !cancelled;
            self.running.send_modify(|running| {
                if let Some(running) = running {
                    running.progress.done_bytes = total / 2;
                    running.at_gate = hold;
                }
            });
            hold
        };
        if hold {
            let mut released = self.released.subscribe();
            let mut cancelling = self.cancelling.subscribe();
            cancelled = tokio::select! {
                _ = released.wait_for(|released| *released) => false,
                _ = cancelling.wait_for(|cancelling| *cancelling) => true,
            };
        }

        let outcome = {
            let mut folder = lock(&self.folder);
            if cancelled {
                folder.partial.remove(model_id);
                Err(DownloadFailure::Cancelled)
            } else if let Some(error) = folder.fail.remove(model_id) {
                Err(DownloadFailure::Settings(error))
            } else {
                folder.partial.remove(model_id);
                folder.models.insert(model_id.to_owned());
                self.events.push(format!("done {model_id}"));
                Ok(())
            }
        };
        leave.answered = true;
        drop(leave);
        outcome
    }

    async fn cancel(&self) {
        if self.downloading().is_none() {
            return;
        }
        lock(&self.folder).cancels += 1;
        self.cancelling.send_replace(true);
        let mut running = self.running.subscribe();
        let _ = running.wait_for(Option::is_none).await;
    }

    async fn delete(&self, model_id: &str) -> Result<(), SpeechSettingsError> {
        let mut folder = lock(&self.folder);
        folder.deleted.push(model_id.to_owned());
        folder.models.remove(model_id);
        folder.partial.remove(model_id);
        self.events.push(format!("delete {model_id}"));
        Ok(())
    }

    async fn incomplete(&self) -> BTreeSet<String> {
        lock(&self.folder).partial.clone()
    }

    async fn present(&self, model_ids: &[String]) -> BTreeSet<String> {
        model_ids
            .iter()
            .filter(|id| self.complete(id))
            .cloned()
            .collect()
    }

    async fn snapshot_path(&self, model_id: &str) -> Option<String> {
        let single_file = model_id.matches('/').count() == 2;
        (single_file && self.complete(model_id)).then(|| format!("snapshots/{model_id}"))
    }

    async fn snapshot_dir(&self, model_id: &str) -> Option<String> {
        let whole = model_id.matches('/').count() == 1;
        (whole && self.complete(model_id)).then(|| format!("snapshots/{model_id}"))
    }

    fn cleanup(&self) {}
}

// ---------------------------------------------------------------- the engines

/// What the services ask of the engine supervisor: `models_changed()` and `status()`.
///
/// With [`FakeEngines::hold`], `models_changed()` stops the router and waits for
/// [`FakeEngines::release`] before starting it again, as a restart with a new preset does: a
/// call dropped meanwhile leaves the router stopped, and counts as interrupted.
pub struct FakeEngines {
    events: Events,
    router: Mutex<EngineState>,
    recognition: Mutex<EngineStatus>,
    hold: AtomicBool,
    released: watch::Sender<bool>,
    entered: AtomicUsize,
    completed: AtomicUsize,
    interrupted: AtomicUsize,
}

/// Counts a `models_changed()` that was dropped before its end.
struct Restart<'a> {
    engines: &'a FakeEngines,
    ended: bool,
}

impl Drop for Restart<'_> {
    fn drop(&mut self) {
        if !self.ended {
            self.engines.interrupted.fetch_add(1, Ordering::SeqCst);
        }
    }
}

impl FakeEngines {
    pub fn new(events: &Events) -> Arc<Self> {
        Arc::new(Self {
            events: events.clone(),
            router: Mutex::new(EngineState::Running),
            recognition: Mutex::new(EngineStatus {
                engine: EngineName::Recognition,
                state: EngineState::Running,
                message: None,
            }),
            hold: AtomicBool::new(false),
            released: watch::Sender::new(false),
            entered: AtomicUsize::new(0),
            completed: AtomicUsize::new(0),
            interrupted: AtomicUsize::new(0),
        })
    }

    pub fn shared(self: &Arc<Self>) -> Arc<dyn Engines> {
        Arc::clone(self) as Arc<dyn Engines>
    }

    /// From now on a `models_changed()` waits, the router stopped, for [`FakeEngines::release`].
    pub fn hold(&self) {
        self.hold.store(true, Ordering::SeqCst);
    }

    /// Lets the held calls end, and the next ones at once.
    pub fn release(&self) {
        self.released.send_replace(true);
    }

    /// The router's state now.
    pub fn router(&self) -> EngineState {
        *lock(&self.router)
    }

    /// What `status()` says of recognition from now on.
    pub fn set_recognition(&self, state: EngineState, message: Option<&str>) {
        *lock(&self.recognition) = EngineStatus {
            engine: EngineName::Recognition,
            state,
            message: message.map(str::to_owned),
        };
    }

    pub fn entered(&self) -> usize {
        self.entered.load(Ordering::SeqCst)
    }

    pub fn completed(&self) -> usize {
        self.completed.load(Ordering::SeqCst)
    }

    /// Calls dropped half-way: each left the router stopped.
    pub fn interrupted(&self) -> usize {
        self.interrupted.load(Ordering::SeqCst)
    }

    /// No `models_changed()` is in progress.
    pub fn settled(&self) -> bool {
        self.entered() == self.completed() + self.interrupted()
    }
}

#[async_trait]
impl Engines for FakeEngines {
    async fn models_changed(&self) {
        self.entered.fetch_add(1, Ordering::SeqCst);
        if self.hold.load(Ordering::SeqCst) {
            *lock(&self.router) = EngineState::Stopped;
            let mut restart = Restart {
                engines: self,
                ended: false,
            };
            let mut released = self.released.subscribe();
            let _ = released.wait_for(|released| *released).await;
            restart.ended = true;
            *lock(&self.router) = EngineState::Running;
        }
        self.completed.fetch_add(1, Ordering::SeqCst);
        self.events.push("models_changed");
    }

    fn status(&self) -> Vec<EngineStatus> {
        vec![
            EngineStatus {
                engine: EngineName::Router,
                state: self.router(),
                message: None,
            },
            lock(&self.recognition).clone(),
        ]
    }
}

// ---------------------------------------------------------------- the hardware

/// The hardware. It records the folders asked about, and can fail to read the disk.
pub struct FakeProbe {
    gpus: Vec<GpuInfo>,
    ram: (i64, i64),
    free_mb: AtomicI64,
    disk_error: Mutex<Option<String>>,
    disk_paths: Mutex<Vec<PathBuf>>,
    on_disk_read: Mutex<Option<Box<dyn Fn() + Send>>>,
}

impl FakeProbe {
    /// No GPU, 32 GiB of memory with 20 000 MiB available, and 100 000 MiB free on the disk.
    pub fn new() -> Arc<Self> {
        Self::with(Vec::new(), (32768, 20000), 100_000)
    }

    pub fn with(gpus: Vec<GpuInfo>, ram: (i64, i64), free_mb: i64) -> Arc<Self> {
        Arc::new(Self {
            gpus,
            ram,
            free_mb: AtomicI64::new(free_mb),
            disk_error: Mutex::new(None),
            disk_paths: Mutex::new(Vec::new()),
            on_disk_read: Mutex::new(None),
        })
    }

    pub fn shared(self: &Arc<Self>) -> Arc<dyn SystemProbe> {
        Arc::clone(self) as Arc<dyn SystemProbe>
    }

    pub fn set_free_mb(&self, free_mb: i64) {
        self.free_mb.store(free_mb, Ordering::SeqCst);
    }

    /// Reading the disk fails with `message` from now on.
    pub fn fail_disk(&self, message: &str) {
        *lock(&self.disk_error) = Some(message.to_owned());
    }

    /// `then` runs each time the disk is read, before the answer.
    pub fn on_disk_read(&self, then: impl Fn() + Send + 'static) {
        *lock(&self.on_disk_read) = Some(Box::new(then));
    }

    /// The folders asked about, in order.
    pub fn disk_paths(&self) -> Vec<PathBuf> {
        lock(&self.disk_paths).clone()
    }
}

#[async_trait]
impl SystemProbe for FakeProbe {
    async fn gpus(&self) -> Vec<GpuInfo> {
        self.gpus.clone()
    }

    fn ram_mb(&self) -> (i64, i64) {
        self.ram
    }

    fn disk_free_mb(&self, path: &Path) -> io::Result<i64> {
        lock(&self.disk_paths).push(path.to_owned());
        if let Some(then) = lock(&self.on_disk_read).as_ref() {
            then();
        }
        match lock(&self.disk_error).as_ref() {
            Some(message) => Err(io::Error::other(message.clone())),
            None => Ok(self.free_mb.load(Ordering::SeqCst)),
        }
    }
}

// ---------------------------------------------------------------- the chat models

pub const ROUTER_URL: &str = "http://127.0.0.1:40001/v1";
pub const ANTHROPIC_URL: &str = "https://api.anthropic.com";
/// The model the saved API provider runs the conversation on.
pub const API_MODEL: &str = "claude-opus-5-5";

/// The LLM settings in memory, which can stop answering: every call fails while
/// [`FlakyLlmStore::fail`] is on.
pub struct FlakyLlmStore {
    inner: Arc<MemoryRepository>,
    failing: AtomicBool,
    open: watch::Sender<bool>,
    waiting: AtomicUsize,
}

impl FlakyLlmStore {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: MemoryRepository::new(),
            failing: AtomicBool::new(false),
            open: watch::Sender::new(true),
            waiting: AtomicUsize::new(0),
        })
    }

    /// From now on a `load` waits for [`FlakyLlmStore::release`], as a slow database does.
    pub fn hold(&self) {
        self.open.send_replace(false);
    }

    pub fn release(&self) {
        self.open.send_replace(true);
    }

    /// How many `load` calls have arrived at a held store.
    pub fn waiting(&self) -> usize {
        self.waiting.load(Ordering::SeqCst)
    }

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
impl LlmConfigRepository for FlakyLlmStore {
    async fn load(&self) -> Result<Option<SavedLlmSettings>, StorageError> {
        self.check()?;
        if !*self.open.borrow() {
            self.waiting.fetch_add(1, Ordering::SeqCst);
            let mut open = self.open.subscribe();
            let _ = open.wait_for(|open| *open).await;
        }
        self.inner.load().await
    }

    async fn save(&self, settings: &SavedLlmSettings) -> Result<(), StorageError> {
        self.check()?;
        self.inner.save(settings).await
    }

    async fn clear(&self) -> Result<(), StorageError> {
        self.check()?;
        self.inner.clear().await
    }
}

/// The real service, with "This computer" as its environment provider: the router, on the
/// medium tier until the learner picks another.
pub fn local_llm(repository: Arc<dyn LlmConfigRepository>) -> Arc<LlmService> {
    // Built, not a literal: secret scanners flag key-like literals.
    let router_key = "rout".repeat(4);
    Arc::new(LlmService::new(LlmDeps {
        repository,
        chat_models: ScriptedFactory::new(),
        environment: environment_config(
            ProviderKind::OpenaiCompatible,
            ROUTER_URL,
            chat(LocalTier::Medium).alias,
            Secret::new(router_key),
            None,
        ),
        new_id: sequential_ids(),
        warm_up: None,
    }))
}

/// `task` on "This computer", with `tier`'s model.
pub async fn assign_local(llm: &LlmService, task: LlmTask, tier: LocalTier) {
    assign_local_model(llm, task, chat(tier).alias).await;
}

/// `task` on "This computer", with the model named `model`.
pub async fn assign_local_model(llm: &LlmService, task: LlmTask, model: &str) {
    llm.assign_task(
        task,
        &TaskInput {
            provider_id: Some(ENVIRONMENT_PROVIDER_ID.to_owned()),
            model: Some(model.to_owned()),
            same_as_conversation: false,
        },
    )
    .await
    .expect("a task assigned to This computer");
}

/// What the first-run screen's "An API" path does through the existing routes: save a provider
/// and give it the conversation. Returns the provider's id.
pub async fn save_api_for_the_conversation(llm: &LlmService) -> String {
    let api_key = format!("{}3456", "fake".repeat(3));
    let view = llm
        .add_provider(&ProviderCreate {
            name: "Anthropic".to_owned(),
            kind: ProviderKind::Anthropic,
            base_url: ANTHROPIC_URL.to_owned(),
            api_key: Some(api_key),
        })
        .await
        .expect("a saved provider");
    let provider_id = view
        .providers
        .iter()
        .find(|provider| !provider.from_environment)
        .expect("the saved provider")
        .id
        .clone();
    llm.assign_task(
        LlmTask::Conversation,
        &TaskInput {
            provider_id: Some(provider_id.clone()),
            model: Some(API_MODEL.to_owned()),
            same_as_conversation: false,
        },
    )
    .await
    .expect("the conversation on the saved provider");
    provider_id
}

/// The provider id and model `task` resolves to now.
pub async fn task_on(llm: &LlmService, task: LlmTask) -> (String, String) {
    let config = llm.config().await.expect("the LLM settings");
    let resolved = resolve_task(&config, task);
    (resolved.provider_id, resolved.config.model)
}

/// What the conversation resolves to on "This computer" with `tier`'s model.
pub fn this_computer(tier: LocalTier) -> (String, String) {
    (
        ENVIRONMENT_PROVIDER_ID.to_owned(),
        chat(tier).alias.to_owned(),
    )
}

// ---------------------------------------------------------------- speech

/// The real service in local mode, over `files` (shared with the setup) and `repository`:
/// whisper.cpp small.en q8 and Kokoro by default, the recognition engine stopped.
pub fn local_speech(
    files: &Arc<FakeFiles>,
    repository: Arc<MemorySpeechRepository>,
) -> Arc<SpeechService> {
    let fakes = Fakes::with_repository(repository);
    fakes.gpu.set_up(false);
    fakes.local_with(|deps| deps.files = Some(files.shared()))
}
