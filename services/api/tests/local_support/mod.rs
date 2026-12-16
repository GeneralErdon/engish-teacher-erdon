//! Fakes shared by the engine supervisor tests (`engine_supervisor`, `engine_requests`).
//!
//! They stand in for the fakes of Python's `tests/unit/test_engine_supervisor.py` and
//! `test_local_wiring.py`:
//! - [`FakeLauncher`] is a `ProcessLauncher` whose processes the test controls: one runs until
//!   the test ends it ([`FakeProcess::exit`]), exits at once with a code, ignores `terminate`,
//!   or cannot start at all ([`Launch::Fails`]). A launch can also be held at a [`Gate`];
//! - [`FakeProbe`] is a `HealthProbe` that answers "healthy" once an engine's latest process is
//!   alive and has been asked more than its plan's `ready_after` times, or never;
//! - [`FakeModels`] is what the engines should serve, which a test changes, holds or fails;
//! - [`FakePorts`] and [`FakeKeys`] give the ports and the router's key, and count what they
//!   gave;
//! - [`FolderFiles`] is a `ModelFiles` over complete models at the paths of a Hugging Face
//!   cache, and [`InnerStt`] and [`InnerTts`] are the speech adapters the ensured ones wrap.
//!
//! **Time is tokio's.** Python injected a clock and a sleep; here the tests run on a paused
//! clock (`#[tokio::test(start_paused = true)]`), which moves only when every task waits:
//! - [`eventually`] waits for a condition while time passes, as far as it must;
//! - [`pass`] lets a given time pass, with everything due in it;
//! - [`turns`] lets tasks run without moving the clock.
//!
//! Every fake records the moment of what happened to it (`tokio::time::Instant`), so a test
//! reads a backoff as the gap between a failure and the next launch.

#![allow(dead_code, reason = "each test target uses part of the fakes")]

use std::collections::{BTreeSet, VecDeque};
use std::ffi::OsString;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::FutureExt as _;
use futures::stream::{self, BoxStream, StreamExt as _};
use tokio::sync::watch;
use tokio::time::Instant;
use vt_api::domain::engines::RouterModel;
use vt_api::domain::speech::{SpeechError, SpeechSettingsError, VoiceChoice, split_model_id};
use vt_api::ports::StorageError;
use vt_api::ports::engines::{EngineProcess, HealthProbe, LaunchError, ProcessLauncher};
use vt_api::ports::speech::{
    DownloadFailure, GpuSpeechToText, ModelFiles, SpeechToText, TextToSpeech,
};
use vt_api::services::engines::{
    EngineModels, EngineSupervisor, ModelsError, ModelsSource, PRESET_FILE, SupervisorDeps,
};
use vt_contracts::local::{EngineName, EngineState, EngineStatus};
use vt_contracts::speech::{DownloadProgress, ModelStatus};

/// In the order `status()` lists them.
pub const ENGINES: [EngineName; 2] = [EngineName::Router, EngineName::Recognition];

/// A guard against a hang, in the paused clock's time: no call of these tests takes this long.
pub const LIMIT: Duration = Duration::from_hours(2);

/// How often [`eventually`] looks again.
const STEP: Duration = Duration::from_millis(10);

/// What a binary of another system answers (`ENOEXEC`), as the launcher words it.
pub const EXEC_FORMAT: &str = "Exec format error (os error 8)";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().expect("a fake's lock")
}

#[must_use]
pub fn secs(seconds: f64) -> Duration {
    Duration::from_secs_f64(seconds)
}

// ---------------------------------------------------------------- what the engines serve

/// A data folder with spaces and accents: it travels as it is, one argv element.
#[must_use]
pub fn models_dir() -> PathBuf {
    PathBuf::from("/home/José Pérez/.local/share/voice tutor/models")
}

#[must_use]
pub fn kokoro() -> RouterModel {
    RouterModel {
        alias: "kokoro".to_owned(),
        model: models_dir().join("Kokoro-82M-F32.gguf"),
        mmproj: Some(models_dir().join("mmproj-Kokoro-82M-F16.gguf")),
        ctx_size: None,
    }
}

#[must_use]
pub fn chat() -> RouterModel {
    RouterModel {
        alias: "chat-medium".to_owned(),
        model: models_dir().join("gemma-3-4b-it-Q4_K_M.gguf"),
        mmproj: None,
        ctx_size: None,
    }
}

/// A chat model in a folder the preset cannot name (`;` cuts a value).
#[must_use]
pub fn unwritable_chat() -> RouterModel {
    RouterModel {
        alias: "chat-medium".to_owned(),
        model: PathBuf::from("/home/a;b/models/gemma-3-4b-it.gguf"),
        mmproj: None,
        ctx_size: None,
    }
}

#[must_use]
pub fn small_en() -> PathBuf {
    models_dir().join("ggml-small.en-q8_0.bin")
}

#[must_use]
pub fn base_en() -> PathBuf {
    models_dir().join("ggml-base.en-q8_0.bin")
}

#[must_use]
pub fn serving(router: &[RouterModel], recognition: Option<PathBuf>) -> EngineModels {
    EngineModels {
        router: router.to_vec(),
        recognition,
    }
}

/// Kokoro, a chat model and a recognition model.
#[must_use]
pub fn everything() -> EngineModels {
    serving(&[kokoro(), chat()], Some(small_en()))
}

/// Kokoro, and no recognition model.
#[must_use]
pub fn router_only() -> EngineModels {
    serving(&[kokoro()], None)
}

/// What a request for recognition is told while no recognition model is installed.
pub const NO_MODEL: &str =
    "The recognition engine has no model: install a speech recognition model.";

#[must_use]
pub fn status(engine: EngineName, state: EngineState) -> EngineStatus {
    EngineStatus {
        engine,
        state,
        message: None,
    }
}

#[must_use]
pub fn failed(engine: EngineName, message: String) -> EngineStatus {
    EngineStatus {
        engine,
        state: EngineState::Failed,
        message: Some(message),
    }
}

/// The only item of `items`.
#[track_caller]
pub fn only<T: Clone + std::fmt::Debug>(items: &[T]) -> T {
    assert_eq!(items.len(), 1, "expected one: {items:?}");
    items[0].clone()
}

// ---------------------------------------------------------------- a gate

/// Open unless a test closes it: what passes waits while it is closed.
pub struct Gate(watch::Sender<bool>);

impl Default for Gate {
    fn default() -> Self {
        Self(watch::Sender::new(true))
    }
}

impl Gate {
    pub fn close(&self) {
        self.0.send_replace(false);
    }

    pub fn open(&self) {
        self.0.send_replace(true);
    }

    pub async fn passed(&self) {
        let mut open = self.0.subscribe();
        let _ = open.wait_for(|open| *open).await;
    }
}

/// What happened, in order, across the fakes that share it.
#[derive(Clone, Default)]
pub struct Events(Arc<Mutex<Vec<String>>>);

impl Events {
    pub fn push(&self, event: impl Into<String>) {
        lock(&self.0).push(event.into());
    }

    #[must_use]
    pub fn all(&self) -> Vec<String> {
        lock(&self.0).clone()
    }

    #[must_use]
    pub fn count(&self, event: &str) -> usize {
        lock(&self.0).iter().filter(|e| *e == event).count()
    }

    /// Where `event` first happened.
    #[must_use]
    pub fn index(&self, event: &str) -> usize {
        let all = self.all();
        all.iter()
            .position(|e| e == event)
            .unwrap_or_else(|| panic!("{event:?} never happened: {all:?}"))
    }

    #[must_use]
    pub fn contains(&self, event: &str) -> bool {
        self.count(event) > 0
    }
}

// ---------------------------------------------------------------- the processes

/// How one launch of an engine behaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plan {
    /// Probe calls answered "not yet" before the process is healthy; `None`: never healthy.
    pub ready_after: Option<u32>,
    /// The process ends as soon as it starts, with this code (a missing `libgomp`: 127).
    pub exits_at_once: Option<i64>,
    pub ignores_terminate: bool,
}

impl Plan {
    /// Healthy at the first question.
    #[must_use]
    pub const fn ready() -> Self {
        Self::ready_after(0)
    }

    #[must_use]
    pub const fn ready_after(calls: u32) -> Self {
        Self {
            ready_after: Some(calls),
            exits_at_once: None,
            ignores_terminate: false,
        }
    }

    /// It runs, and never answers its health check.
    #[must_use]
    pub const fn never_ready() -> Self {
        Self {
            ready_after: None,
            exits_at_once: None,
            ignores_terminate: false,
        }
    }

    #[must_use]
    pub const fn exits(code: i64) -> Self {
        Self {
            ready_after: Some(0),
            exits_at_once: Some(code),
            ignores_terminate: false,
        }
    }

    #[must_use]
    pub const fn ignoring_terminate(mut self) -> Self {
        self.ignores_terminate = true;
        self
    }
}

/// A launch's plan, or the error `start` answers instead (the binary cannot start).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launch {
    Runs(Plan),
    Fails(String),
}

impl Launch {
    #[must_use]
    pub fn fails(error: &str) -> Self {
        Self::Fails(error.to_owned())
    }
}

impl From<Plan> for Launch {
    fn from(plan: Plan) -> Self {
        Self::Runs(plan)
    }
}

#[derive(Default)]
struct Moments {
    health_calls: u32,
    terminated_at: Option<Instant>,
    killed_at: Option<Instant>,
    exited_at: Option<Instant>,
    dropped_alive: bool,
}

/// A started engine, as the test sees it. The supervisor holds a handle to it; dropping the
/// last handle kills it, as dropping a real engine's does.
pub struct FakeProcess {
    pub engine: EngineName,
    pub pid: u32,
    pub plan: Plan,
    moments: Mutex<Moments>,
    code: watch::Sender<Option<i64>>,
}

impl FakeProcess {
    fn new(engine: EngineName, pid: u32, plan: Plan) -> Self {
        Self {
            engine,
            pid,
            plan,
            moments: Mutex::default(),
            code: watch::Sender::new(None),
        }
    }

    #[must_use]
    pub fn alive(&self) -> bool {
        self.code.borrow().is_none()
    }

    #[must_use]
    pub fn code(&self) -> Option<i64> {
        *self.code.borrow()
    }

    /// The process ends: a crash, when a test calls it.
    pub fn exit(&self, code: i64) {
        let mut moments = lock(&self.moments);
        if self.code.borrow().is_none() {
            moments.exited_at = Some(Instant::now());
            self.code.send_replace(Some(code));
        }
    }

    /// When `terminate` was first called.
    #[must_use]
    pub fn terminated_at(&self) -> Option<Instant> {
        lock(&self.moments).terminated_at
    }

    /// When `kill` was first called.
    #[must_use]
    pub fn killed_at(&self) -> Option<Instant> {
        lock(&self.moments).killed_at
    }

    #[must_use]
    pub fn exited_at(&self) -> Option<Instant> {
        lock(&self.moments).exited_at
    }

    /// Whether its last handle was dropped while it ran, which killed it.
    #[must_use]
    pub fn dropped_alive(&self) -> bool {
        lock(&self.moments).dropped_alive
    }

    fn asked(&self) -> u32 {
        let mut moments = lock(&self.moments);
        moments.health_calls += 1;
        moments.health_calls
    }
}

/// What the supervisor holds.
struct Handle(Arc<FakeProcess>);

#[async_trait]
impl EngineProcess for Handle {
    fn pid(&self) -> u32 {
        self.0.pid
    }

    async fn wait(&self) -> i64 {
        let mut code = self.0.code.subscribe();
        let code = code
            .wait_for(Option::is_some)
            .await
            .expect("the process keeps its own sender");
        code.expect("just checked")
    }

    fn terminate(&self) {
        lock(&self.0.moments)
            .terminated_at
            .get_or_insert_with(Instant::now);
        if !self.0.plan.ignores_terminate {
            self.0.exit(-15);
        }
    }

    fn kill(&self) {
        lock(&self.0.moments)
            .killed_at
            .get_or_insert_with(Instant::now);
        self.0.exit(-9);
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if self.0.alive() {
            lock(&self.0.moments).dropped_alive = true;
            self.0.exit(-9);
        }
    }
}

// ---------------------------------------------------------------- the launcher

/// What a test runs in the middle of a fake's answer: on several threads, another thread could
/// act right there.
type Hook = Arc<dyn Fn() + Send + Sync>;

/// One call to `ProcessLauncher::start`, including those that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attempt {
    pub engine: EngineName,
    pub argv: Vec<OsString>,
    pub env: Vec<(String, String)>,
    pub log_file: PathBuf,
    pub at: Instant,
    /// For the router: the preset file's text when it was launched.
    pub preset: Option<String>,
    /// The working folder it was started in; `None`: the api's.
    pub cwd: Option<PathBuf>,
}

impl Attempt {
    /// The argument after `flag`.
    #[must_use]
    pub fn value_of(&self, flag: &str) -> &OsString {
        let at = self
            .argv
            .iter()
            .position(|argument| argument == flag)
            .unwrap_or_else(|| panic!("no {flag} in {:?}", self.argv));
        &self.argv[at + 1]
    }
}

fn engine_of(argv: &[OsString]) -> EngineName {
    let name = Path::new(&argv[0])
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if name.starts_with("llama-server") {
        EngineName::Router
    } else {
        assert!(name.starts_with("whisper-server"), "{argv:?}");
        EngineName::Recognition
    }
}

fn preset_of(argv: &[OsString], cwd: Option<&Path>) -> Option<String> {
    let at = argv
        .iter()
        .position(|argument| argument == "--models-preset")?;
    let path = PathBuf::from(argv.get(at + 1)?);
    let path = cwd.map_or_else(|| path.clone(), |cwd| cwd.join(&path));
    std::fs::read_to_string(path).ok()
}

struct Plans {
    next: VecDeque<Launch>,
    default: Launch,
}

impl Default for Plans {
    fn default() -> Self {
        Self {
            next: VecDeque::new(),
            default: Launch::Runs(Plan::ready()),
        }
    }
}

#[derive(Default)]
pub struct FakeLauncher {
    router: Mutex<Plans>,
    recognition: Mutex<Plans>,
    attempts: Mutex<Vec<Attempt>>,
    processes: Mutex<Vec<Arc<FakeProcess>>>,
    overlaps: Mutex<Vec<EngineName>>,
    /// While closed, a launch waits before its process exists (a slow start).
    pub gate: Gate,
    /// `launch <engine>` for each launch, among what the other fakes record.
    pub events: Events,
    pids: AtomicU32,
    launched: Mutex<Option<Hook>>,
}

impl FakeLauncher {
    fn plans(&self, engine: EngineName) -> MutexGuard<'_, Plans> {
        lock(match engine {
            EngineName::Router => &self.router,
            EngineName::Recognition => &self.recognition,
        })
    }

    /// The next launches of `engine`, in order; after them, its default applies.
    pub fn plan<L: Into<Launch>>(&self, engine: EngineName, next: impl IntoIterator<Item = L>) {
        self.plans(engine).next = next.into_iter().map(Into::into).collect();
    }

    /// Every launch of `engine` that has no plan of its own.
    pub fn default_to(&self, engine: EngineName, launch: impl Into<Launch>) {
        self.plans(engine).default = launch.into();
    }

    /// Runs `hook` each time a process has just been made, before `start` answers with it: the
    /// moment another thread could act between a launch and what the supervisor does next.
    pub fn on_launched(&self, hook: impl Fn() + Send + Sync + 'static) {
        *lock(&self.launched) = Some(Arc::new(hook));
    }

    #[must_use]
    pub fn attempts(&self) -> Vec<Attempt> {
        lock(&self.attempts).clone()
    }

    #[must_use]
    pub fn attempts_of(&self, engine: EngineName) -> Vec<Attempt> {
        lock(&self.attempts)
            .iter()
            .filter(|attempt| attempt.engine == engine)
            .cloned()
            .collect()
    }

    #[must_use]
    pub fn processes(&self) -> Vec<Arc<FakeProcess>> {
        lock(&self.processes).clone()
    }

    #[must_use]
    pub fn launched(&self, engine: EngineName) -> Vec<Arc<FakeProcess>> {
        lock(&self.processes)
            .iter()
            .filter(|process| process.engine == engine)
            .cloned()
            .collect()
    }

    /// The last process of `engine`.
    #[must_use]
    pub fn latest(&self, engine: EngineName) -> Arc<FakeProcess> {
        self.launched(engine)
            .pop()
            .unwrap_or_else(|| panic!("{engine} was never launched"))
    }

    /// The pids of the processes that still run.
    #[must_use]
    pub fn alive(&self) -> Vec<u32> {
        lock(&self.processes)
            .iter()
            .filter(|process| process.alive())
            .map(|process| process.pid)
            .collect()
    }

    /// Engines launched while a process of the same engine still ran (a port clash).
    #[must_use]
    pub fn overlaps(&self) -> Vec<EngineName> {
        lock(&self.overlaps).clone()
    }
}

#[async_trait]
impl ProcessLauncher for FakeLauncher {
    async fn start(
        &self,
        argv: &[OsString],
        log_file: &Path,
        env: &[(String, String)],
        cwd: Option<&Path>,
    ) -> Result<Arc<dyn EngineProcess>, LaunchError> {
        tokio::task::yield_now().await; // a real start awaits the OS
        let engine = engine_of(argv);
        lock(&self.attempts).push(Attempt {
            engine,
            argv: argv.to_vec(),
            env: env.to_vec(),
            log_file: log_file.to_owned(),
            at: Instant::now(),
            preset: preset_of(argv, cwd),
            cwd: cwd.map(Path::to_owned),
        });
        self.events.push(format!("launch {engine}"));
        self.gate.passed().await;
        // From here to the end nothing awaits: a launch dropped at the gate made no process.
        let launch = {
            let mut plans = self.plans(engine);
            plans
                .next
                .pop_front()
                .unwrap_or_else(|| plans.default.clone())
        };
        let plan = match launch {
            Launch::Fails(error) => return Err(LaunchError(error)),
            Launch::Runs(plan) => plan,
        };
        let process = {
            let mut processes = lock(&self.processes);
            if processes
                .iter()
                .any(|process| process.engine == engine && process.alive())
            {
                lock(&self.overlaps).push(engine);
            }
            let pid = 4_100 + self.pids.fetch_add(1, Ordering::SeqCst);
            let process = Arc::new(FakeProcess::new(engine, pid, plan));
            if let Some(code) = plan.exits_at_once {
                process.exit(code);
            }
            processes.push(Arc::clone(&process));
            process
        };
        let hook = lock(&self.launched).clone();
        if let Some(hook) = hook {
            hook();
        }
        Ok(Arc::new(Handle(process)))
    }
}

// ---------------------------------------------------------------- the probe

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeCall {
    pub engine: Option<EngineName>,
    pub url: String,
    pub key: Option<String>,
    /// The engine's state in `status()` while it was being probed.
    pub state: Option<EngineState>,
}

/// Healthy once the engine's latest process is alive and has been asked more than its plan's
/// `ready_after` times, unless the test turned every answer down.
pub struct FakeProbe {
    launcher: Arc<FakeLauncher>,
    supervisor: OnceLock<Weak<EngineSupervisor>>,
    calls: Mutex<Vec<ProbeCall>>,
    down: AtomicBool,
    asked: Mutex<Option<Hook>>,
}

impl FakeProbe {
    #[must_use]
    pub fn new(launcher: Arc<FakeLauncher>) -> Self {
        Self {
            launcher,
            supervisor: OnceLock::new(),
            calls: Mutex::default(),
            down: AtomicBool::new(false),
            asked: Mutex::default(),
        }
    }

    /// The supervisor whose engines it answers for.
    pub fn watch(&self, supervisor: &Arc<EngineSupervisor>) {
        let _ = self.supervisor.set(Arc::downgrade(supervisor));
    }

    /// While down, no engine answers its health check, whatever its plan.
    pub fn set_down(&self, down: bool) {
        self.down.store(down, Ordering::SeqCst);
    }

    /// Runs `hook` each time an answer is ready, before `healthy` gives it: the moment another
    /// thread could act between a health check and what the supervisor does with it.
    pub fn on_asked(&self, hook: impl Fn() + Send + Sync + 'static) {
        *lock(&self.asked) = Some(Arc::new(hook));
    }

    #[must_use]
    pub fn calls(&self) -> Vec<ProbeCall> {
        lock(&self.calls).clone()
    }

    #[must_use]
    pub fn calls_of(&self, engine: EngineName) -> Vec<ProbeCall> {
        lock(&self.calls)
            .iter()
            .filter(|call| call.engine == Some(engine))
            .cloned()
            .collect()
    }

    #[must_use]
    pub fn count_of(&self, engine: EngineName) -> usize {
        lock(&self.calls)
            .iter()
            .filter(|call| call.engine == Some(engine))
            .count()
    }
}

#[async_trait]
impl HealthProbe for FakeProbe {
    async fn healthy(&self, url: &str, key: Option<&str>) -> bool {
        tokio::task::yield_now().await; // a real probe awaits the network
        let supervisor = self.supervisor.get().and_then(Weak::upgrade);
        let (engine, state) = supervisor.as_ref().map_or((None, None), |supervisor| {
            let engine = ENGINES
                .into_iter()
                .find(|engine| url.starts_with(&format!("{}/", supervisor.base_url(*engine))));
            let state = engine.map(|engine| supervisor.engine_status(engine).state);
            (engine, state)
        });
        drop(supervisor);
        lock(&self.calls).push(ProbeCall {
            engine,
            url: url.to_owned(),
            key: key.map(str::to_owned),
            state,
        });
        let Some(engine) = engine else { return false };
        let Some(process) = self.launcher.launched(engine).pop() else {
            return false;
        };
        if !process.alive() {
            return false;
        }
        let asked = process.asked();
        let healthy = !self.down.load(Ordering::SeqCst)
            && process
                .plan
                .ready_after
                .is_some_and(|ready_after| asked > ready_after);
        let hook = lock(&self.asked).clone();
        if let Some(hook) = hook {
            hook();
        }
        healthy
    }
}

// ---------------------------------------------------------------- models, ports and keys

enum Answer {
    Models(EngineModels),
    Closing,
    Storage,
}

/// What the engines should serve: `everything()` until a test says otherwise.
pub struct FakeModels {
    current: Mutex<Answer>,
    slow: Mutex<VecDeque<(EngineModels, Arc<Gate>)>>,
    calls: AtomicUsize,
    /// While closed, reading the models waits (a slow database).
    pub gate: Gate,
}

impl Default for FakeModels {
    fn default() -> Self {
        Self {
            current: Mutex::new(Answer::Models(everything())),
            slow: Mutex::default(),
            calls: AtomicUsize::new(0),
            gate: Gate::default(),
        }
    }
}

impl FakeModels {
    pub fn set(&self, models: EngineModels) {
        *lock(&self.current) = Answer::Models(models);
    }

    /// The next read is a slow one: it saw `models`, and answers them once the gate it returns
    /// opens, whatever the models have become meanwhile.
    #[must_use]
    pub fn slow_read(&self, models: EngineModels) -> Arc<Gate> {
        let gate = Arc::new(Gate::default());
        gate.close();
        lock(&self.slow).push_back((models, Arc::clone(&gate)));
        gate
    }

    /// The speech service is already gone.
    pub fn fail_closing(&self) {
        *lock(&self.current) = Answer::Closing;
    }

    /// The settings database fails.
    pub fn fail_storage(&self) {
        *lock(&self.current) = Answer::Storage;
    }

    /// How many times the models were read.
    #[must_use]
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    #[must_use]
    pub fn source(self: &Arc<Self>) -> ModelsSource {
        let models = Arc::clone(self);
        Arc::new(move || {
            let models = Arc::clone(&models);
            async move {
                models.calls.fetch_add(1, Ordering::SeqCst);
                let slow = lock(&models.slow).pop_front();
                if let Some((seen, gate)) = slow {
                    gate.passed().await;
                    return Ok(seen);
                }
                tokio::task::yield_now().await;
                models.gate.passed().await;
                match &*lock(&models.current) {
                    Answer::Models(models) => Ok(models.clone()),
                    Answer::Closing => Err(ModelsError::Closing),
                    Answer::Storage => Err(ModelsError::Storage(StorageError::Interrupted(
                        "the disk went away".to_owned(),
                    ))),
                }
            }
            .boxed()
        })
    }
}

/// Ports from 40001 on, one per call; with `same_port_twice`, the second call answers the first
/// port again.
#[derive(Default)]
pub struct FakePorts {
    given: Mutex<Vec<u16>>,
    none_left: AtomicBool,
    same_port_twice: AtomicBool,
}

impl FakePorts {
    #[must_use]
    pub fn given(&self) -> Vec<u16> {
        lock(&self.given).clone()
    }

    fn next(&self) -> io::Result<u16> {
        if self.none_left.load(Ordering::SeqCst) {
            return Err(io::Error::other("no free port"));
        }
        let mut given = lock(&self.given);
        let port = match given.as_slice() {
            [first] if self.same_port_twice.load(Ordering::SeqCst) => *first,
            _ => 40_001 + u16::try_from(given.len()).expect("a few ports"),
        };
        given.push(port);
        Ok(port)
    }
}

/// `router-key-1`, then `router-key-2`: a second key would show.
#[derive(Default)]
pub struct FakeKeys {
    given: Mutex<Vec<String>>,
}

impl FakeKeys {
    #[must_use]
    pub fn given(&self) -> Vec<String> {
        lock(&self.given).clone()
    }

    fn next(&self) -> String {
        let mut given = lock(&self.given);
        let key = format!("router-key-{}", given.len() + 1);
        given.push(key.clone());
        key
    }
}

// ---------------------------------------------------------------- waiting

/// `future`, or a panic naming `what` once [`LIMIT`] of the paused clock has passed.
pub async fn within<F: Future>(what: &str, future: F) -> F::Output {
    tokio::time::timeout(LIMIT, future)
        .await
        .unwrap_or_else(|_| panic!("{what} did not end"))
}

/// Lets the other tasks run `count` times, without moving the paused clock.
pub async fn turns(count: usize) {
    for _ in 0..count {
        tokio::task::yield_now().await;
    }
}

/// Lets `time` pass on the paused clock, with everything due in it.
pub async fn pass(time: Duration) {
    turns(100).await;
    tokio::time::sleep(time).await;
    turns(100).await;
}

/// Waits until `done()`, letting the paused clock move as far as it must. It first lets the
/// other tasks run without moving the clock, so what needs no time takes none.
pub async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..100 {
        if done() {
            return;
        }
        tokio::task::yield_now().await;
    }
    let deadline = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "never happened: {what}");
        tokio::time::sleep(STEP).await;
    }
}

/// Asserts that `gap` is `at_least` seconds, and at most `slack` seconds more.
#[track_caller]
pub fn assert_gap(what: &str, gap: Duration, at_least: f64, slack: f64) {
    let gap = gap.as_secs_f64();
    assert!(
        (at_least - 1e-3..=at_least + slack + 1e-3).contains(&gap),
        "{what}: {gap} s, expected {at_least} s (at most {slack} s more)"
    );
}

// ---------------------------------------------------------------- the harness

/// How the supervisor under test is built.
#[derive(Debug, Clone, Default)]
pub struct Options {
    pub windows: bool,
    pub recognition_root: Option<PathBuf>,
    /// Where the preset is written, in place of the root's `run`.
    pub run_dir: Option<PathBuf>,
    /// No port can be found.
    pub no_port: bool,
    /// The port source answers its first port twice (`free_port` lets each port go, so the
    /// system may hand the same one out again).
    pub same_port_twice: bool,
}

pub struct Harness {
    pub root: tempfile::TempDir,
    pub options: Options,
    pub launcher: Arc<FakeLauncher>,
    pub probe: Arc<FakeProbe>,
    pub ports: Arc<FakePorts>,
    pub keys: Arc<FakeKeys>,
    pub models: Arc<FakeModels>,
    pub supervisor: Arc<EngineSupervisor>,
}

impl Harness {
    /// A supervisor over the fakes, serving `everything()`, not started yet.
    #[must_use]
    pub fn new() -> Self {
        Self::with(Options::default())
    }

    #[must_use]
    pub fn with(options: Options) -> Self {
        Self::build(options).expect("the supervisor")
    }

    /// A supervisor whose recognition runs in the models folder.
    #[must_use]
    pub fn rooted() -> Self {
        Self::with(Options {
            recognition_root: Some(models_dir()),
            ..Options::default()
        })
    }

    /// # Errors
    /// What `EngineSupervisor::new` answered.
    pub fn build(options: Options) -> io::Result<Self> {
        let root = tempfile::tempdir().expect("a folder for the test");
        for folder in ["engines", "run", "logs"] {
            std::fs::create_dir(root.path().join(folder)).expect("the test's folders");
        }
        let launcher = Arc::new(FakeLauncher::default());
        let probe = Arc::new(FakeProbe::new(Arc::clone(&launcher)));
        let ports = Arc::new(FakePorts::default());
        ports.none_left.store(options.no_port, Ordering::SeqCst);
        ports
            .same_port_twice
            .store(options.same_port_twice, Ordering::SeqCst);
        let keys = Arc::new(FakeKeys::default());
        let models = Arc::new(FakeModels::default());
        let (port, new_key) = (Arc::clone(&ports), Arc::clone(&keys));
        let supervisor = EngineSupervisor::new(SupervisorDeps {
            engines_dir: root.path().join("engines"),
            run_dir: options
                .run_dir
                .clone()
                .unwrap_or_else(|| root.path().join("run")),
            log_dir: root.path().join("logs"),
            models: models.source(),
            launcher: Arc::clone(&launcher) as Arc<dyn ProcessLauncher>,
            probe: Arc::clone(&probe) as Arc<dyn HealthProbe>,
            port: Arc::new(move || port.next()),
            new_key: Arc::new(move || new_key.next()),
            windows: options.windows,
            recognition_root: options.recognition_root.clone(),
        })?;
        probe.watch(&supervisor);
        Ok(Self {
            root,
            options,
            launcher,
            probe,
            ports,
            keys,
            models,
            supervisor,
        })
    }

    #[must_use]
    pub fn engines_dir(&self) -> PathBuf {
        self.root.path().join("engines")
    }

    #[must_use]
    pub fn run_dir(&self) -> PathBuf {
        self.options
            .run_dir
            .clone()
            .unwrap_or_else(|| self.root.path().join("run"))
    }

    #[must_use]
    pub fn preset_file(&self) -> PathBuf {
        self.run_dir().join(PRESET_FILE)
    }

    /// The preset file's text now.
    #[must_use]
    pub fn preset(&self) -> String {
        std::fs::read_to_string(self.preset_file()).expect("the preset file")
    }

    /// Each engine in its own folder, `.exe` on Windows.
    #[must_use]
    pub fn binary(&self, engine: EngineName) -> PathBuf {
        let kind = match engine {
            EngineName::Router => "llama",
            EngineName::Recognition => "whisper",
        };
        let exe = if self.options.windows { ".exe" } else { "" };
        self.engines_dir()
            .join(kind)
            .join(format!("{kind}-server{exe}"))
    }

    #[must_use]
    pub fn log_file(&self, engine: EngineName) -> PathBuf {
        self.root.path().join("logs").join(format!("{engine}.log"))
    }

    /// The port in the engine's base URL.
    #[must_use]
    pub fn port(&self, engine: EngineName) -> u16 {
        let url = self.supervisor.base_url(engine);
        let (_, port) = url.rsplit_once(':').expect("a port in the base URL");
        port.parse().expect("a port number")
    }

    /// `llama-server` in router mode, as Python's `llama_argv` writes it: the key is not here.
    #[must_use]
    pub fn router_argv(&self) -> Vec<OsString> {
        vec![
            self.binary(EngineName::Router).into_os_string(),
            "--host".into(),
            "127.0.0.1".into(),
            "--port".into(),
            self.port(EngineName::Router).to_string().into(),
            "--models-preset".into(),
            self.preset_file().into_os_string(),
            "--models-max".into(),
            "2".into(),
        ]
    }

    /// The router's environment: its key, and nothing else.
    #[must_use]
    pub fn router_env(&self) -> Vec<(String, String)> {
        vec![(
            "LLAMA_API_KEY".to_owned(),
            self.supervisor.router_key().to_owned(),
        )]
    }

    /// `whisper-server` on `model`, as Python's `whisper_argv` writes it.
    #[must_use]
    pub fn whisper_argv(&self, model: &Path) -> Vec<OsString> {
        vec![
            self.binary(EngineName::Recognition).into_os_string(),
            "--host".into(),
            "127.0.0.1".into(),
            "--port".into(),
            self.port(EngineName::Recognition).to_string().into(),
            "--request-path".into(),
            "/v1".into(),
            "--inference-path".into(),
            "/audio/transcriptions".into(),
            "-m".into(),
            model.as_os_str().to_owned(),
        ]
    }

    #[must_use]
    pub fn status_of(&self, engine: EngineName) -> EngineStatus {
        self.supervisor
            .status()
            .into_iter()
            .find(|status| status.engine == engine)
            .unwrap_or_else(|| panic!("no status for {engine}"))
    }

    #[must_use]
    pub fn state(&self, engine: EngineName) -> EngineState {
        self.status_of(engine).state
    }

    /// The router's state, then recognition's.
    #[must_use]
    pub fn states(&self) -> Vec<EngineState> {
        self.supervisor
            .status()
            .into_iter()
            .map(|status| status.state)
            .collect()
    }

    /// The failed engine's message.
    #[must_use]
    pub fn message(&self, engine: EngineName) -> String {
        self.status_of(engine)
            .message
            .unwrap_or_else(|| panic!("{engine} has no message"))
    }

    #[must_use]
    pub fn attempts(&self, engine: EngineName) -> Vec<Attempt> {
        self.launcher.attempts_of(engine)
    }

    /// How many times the router, then recognition, were launched (or tried).
    #[must_use]
    pub fn launches(&self) -> (usize, usize) {
        (
            self.attempts(EngineName::Router).len(),
            self.attempts(EngineName::Recognition).len(),
        )
    }

    // The messages an engine's status shows, word for word.

    /// The binary cannot start: the launcher's error is `error`.
    #[must_use]
    pub fn could_not_start(&self, engine: EngineName, error: &str) -> String {
        format!(
            "{engine} could not start ({}): {error}. See {}.",
            self.binary(engine).display(),
            self.log_file(engine).display()
        )
    }

    /// It exited before its health check answered.
    #[must_use]
    pub fn exited_before_answering(&self, engine: EngineName, code: i64) -> String {
        format!(
            "{engine} exited with status {code} before it answered ({}). See {}.",
            self.binary(engine).display(),
            self.log_file(engine).display()
        )
    }

    /// It ran, then exited.
    #[must_use]
    pub fn exited(&self, engine: EngineName, code: i64) -> String {
        format!(
            "{engine} exited with status {code} ({}). See {}.",
            self.binary(engine).display(),
            self.log_file(engine).display()
        )
    }

    /// Its health check never answered.
    #[must_use]
    pub fn did_not_answer(&self, engine: EngineName) -> String {
        format!(
            "{engine} did not answer within 120 s ({}). See {}.",
            self.binary(engine).display(),
            self.log_file(engine).display()
        )
    }

    /// `start()`, which must succeed.
    pub async fn start(&self) {
        within("start", self.supervisor.start())
            .await
            .expect("the engines start");
    }

    pub async fn running(&self, engines: &[EngineName]) {
        eventually(&format!("{engines:?} running"), || {
            engines
                .iter()
                .all(|engine| self.state(*engine) == EngineState::Running)
        })
        .await;
    }

    pub async fn failed(&self, engine: EngineName) {
        eventually(&format!("{engine} failed"), || {
            self.state(engine) == EngineState::Failed
        })
        .await;
    }

    /// Waits until `engine` was launched `launches` times and runs.
    pub async fn relaunched(&self, engine: EngineName, launches: usize) {
        eventually(
            &format!("{engine} launched {launches} times and running"),
            || {
                self.attempts(engine).len() == launches
                    && self.state(engine) == EngineState::Running
            },
        )
        .await;
    }

    /// The engine's process crashes with `code`; returns when it did.
    pub fn crash(&self, engine: EngineName, code: i64) -> Instant {
        let process = self.launcher.latest(engine);
        process.exit(code);
        process.exited_at().expect("it just exited")
    }

    /// `close()`, then what must hold the moment it returns, whatever the supervisor was doing
    /// and however long a stop it had begun still takes: no process left.
    pub async fn close_now(&self) {
        within("close", self.supervisor.close()).await;
        self.assert_nothing_runs();
    }

    /// `close()`, then what must hold after it, now and later: no process left, no engine
    /// launched while it still ran, nothing launched afterwards, and no task left behind.
    pub async fn close(&self) {
        self.close_now().await;
        let launched = self.launcher.attempts().len();
        pass(Duration::from_mins(5)).await;
        assert_eq!(
            self.launcher.attempts().len(),
            launched,
            "an engine was launched after close"
        );
        self.assert_nothing_runs();
    }

    #[track_caller]
    pub fn assert_nothing_runs(&self) {
        assert_eq!(self.launcher.alive(), [0_u32; 0], "a process outlived it");
        assert_eq!(
            self.launcher.overlaps(),
            [],
            "an engine was launched while it still ran"
        );
    }

    /// [`Harness::close`], then no task of the supervisor is left on the runtime. The test's
    /// own spawned tasks must have ended.
    pub async fn finish(&self) {
        self.close().await;
        let metrics = tokio::runtime::Handle::current().metrics();
        eventually("every task ended", || metrics.num_alive_tasks() == 0).await;
    }
}

// ---------------------------------------------------------------- the models folder

/// The snapshot every model of [`FolderFiles`] sits in.
pub const COMMIT: &str = "5359861c739e955e79d9a303bcbc70fb988958b1";

#[must_use]
pub fn repo_folder(repo: &str) -> String {
    format!("models--{}", repo.replace('/', "--"))
}

/// `ModelFiles` over complete models, at the paths of a Hugging Face cache.
#[derive(Default)]
pub struct FolderFiles {
    models: Mutex<BTreeSet<String>>,
}

impl FolderFiles {
    #[must_use]
    pub fn holding<'a>(models: impl IntoIterator<Item = &'a str>) -> Self {
        Self {
            models: Mutex::new(models.into_iter().map(str::to_owned).collect()),
        }
    }

    pub fn add(&self, model_id: &str) {
        lock(&self.models).insert(model_id.to_owned());
    }

    fn holds(&self, model_id: &str) -> bool {
        lock(&self.models).contains(model_id)
    }
}

#[async_trait]
impl ModelFiles for FolderFiles {
    fn progress(&self) -> Option<(String, DownloadProgress)> {
        None
    }

    async fn download(&self, model_id: &str) -> Result<(), DownloadFailure> {
        unreachable!("the engines download nothing ({model_id})")
    }

    async fn cancel(&self) {
        unreachable!("the engines cancel nothing")
    }

    async fn delete(&self, model_id: &str) -> Result<(), SpeechSettingsError> {
        unreachable!("the engines delete nothing ({model_id})")
    }

    async fn incomplete(&self) -> BTreeSet<String> {
        BTreeSet::new()
    }

    async fn present(&self, model_ids: &[String]) -> BTreeSet<String> {
        tokio::task::yield_now().await;
        model_ids
            .iter()
            .filter(|model_id| self.holds(model_id))
            .cloned()
            .collect()
    }

    async fn snapshot_path(&self, model_id: &str) -> Option<String> {
        let (repo, file) = split_model_id(model_id).ok()?;
        let file = file.filter(|_| self.holds(model_id))?;
        Some(format!("{}/snapshots/{COMMIT}/{file}", repo_folder(&repo)))
    }

    async fn snapshot_dir(&self, model_id: &str) -> Option<String> {
        let (repo, file) = split_model_id(model_id).ok()?;
        if file.is_some() || !self.holds(model_id) {
            return None;
        }
        Some(format!("{}/snapshots/{COMMIT}", repo_folder(&repo)))
    }

    fn cleanup(&self) {
        unreachable!("the engines clean nothing up")
    }
}

// ---------------------------------------------------------------- the speech adapters inside

/// The status an engine that runs answers.
#[must_use]
pub fn ready(base_url: &str, model: &str) -> ModelStatus {
    ModelStatus {
        base_url: base_url.to_owned(),
        model: model.to_owned(),
        reachable: true,
        model_ready: true,
        detail: None,
    }
}

/// whisper.cpp's adapter: records each call in `events`.
pub struct InnerStt(pub Events);

#[async_trait]
impl SpeechToText for InnerStt {
    async fn transcribe(
        &self,
        _wav: Vec<u8>,
        model: &str,
        _timeout: Duration,
    ) -> Result<String, SpeechError> {
        self.0.push(format!("transcribe {model}"));
        Ok("hello".to_owned())
    }

    async fn status(&self, model: &str) -> ModelStatus {
        self.0.push(format!("status {model}"));
        ready("http://127.0.0.1:47002/v1", model)
    }
}

#[async_trait]
impl GpuSpeechToText for InnerStt {
    async fn running(&self) -> bool {
        self.0.push("running");
        true
    }

    async fn load(&self, model: &str) -> Result<(), SpeechError> {
        self.0.push(format!("load {model}"));
        Ok(())
    }
}

/// The router's voice adapter: records each sentence in `events` when its audio is first asked
/// for, as Python's generator did.
pub struct InnerTts(pub Events);

#[async_trait]
impl TextToSpeech for InnerTts {
    fn synthesize(
        &self,
        text: &str,
        _voice: &VoiceChoice,
    ) -> BoxStream<'static, Result<Bytes, SpeechError>> {
        let (events, text) = (self.0.clone(), text.to_owned());
        stream::once(async move {
            events.push(format!("synthesize {text}"));
            Ok(Bytes::from_static(b"\x01\x00"))
        })
        .boxed()
    }

    async fn status(&self, model: &str) -> ModelStatus {
        self.0.push(format!("status {model}"));
        ready("http://127.0.0.1:47001/v1", model)
    }
}
