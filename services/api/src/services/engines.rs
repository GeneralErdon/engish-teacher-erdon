//! The engines of local mode, started and watched by the api.
//!
//! Two engines run on loopback ports chosen once, when the api starts:
//! - **the router**, `llama-server` in router mode: the tutor's voice (Kokoro) and any local chat
//!   model, listed in `run_dir/models.ini`. Its key is new for every api start and reaches it,
//!   and the model instances it spawns, through the environment;
//! - **recognition**, `whisper-server`, when a speech recognition model is installed.
//!
//! An engine that crashes, or does not answer its health check in time, is started again after
//! 1, 2, 4, 8, 16 then 30 s. Five failures within ten minutes give it up (`failed`), until a
//! request that needs it (`ensure`) tries once more. Starts, stops and restarts asked for by the
//! api itself (new models) are not failures. `close()` stops everything: no engine outlives the
//! api.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use bytes::Bytes;
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};
use futures::{FutureExt as _, StreamExt as _};
use rand::Rng as _;
use tokio::sync::{OwnedMutexGuard, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::task::TaskTracker;
use tracing::instrument::WithSubscriber as _;
use vt_contracts::local::{EngineName, EngineState, EngineStatus};
use vt_contracts::speech::ModelStatus;

use crate::domain::engines::{
    EngineBinary, FailureWindow, RouterModel, START_TIMEOUT_S, backoff_s, executable, llama_argv,
    llama_env, router_preset, whisper_argv,
};
use crate::domain::llm::{ProviderError, ProviderErrorReason};
use crate::domain::local_models::LOCAL_CHAT;
use crate::domain::speech::{
    KOKORO_ALIAS, KOKORO_MMPROJ_FILE, KOKORO_MODEL_FILE, LOCAL_VOICE, SpeechError, VoiceChoice,
};
use crate::ports::StorageError;
use crate::ports::engines::{EngineProcess, Engines, HealthProbe, ProcessLauncher};
use crate::ports::speech::{GpuSpeechToText, ModelFiles, SpeechToText, TextToSpeech};

/// The router's preset file, in `run_dir`.
pub const PRESET_FILE: &str = "models.ini";
/// How often a starting engine's health route is asked.
pub const HEALTH_POLL_S: f64 = 0.25;
/// How long a terminated engine may take to exit before it is killed.
pub const STOP_GRACE_S: f64 = 5.0;
/// The chat and voice models the router keeps loaded at once.
pub const MODELS_MAX: u32 = 2;
const NO_MODEL: &str = "The recognition engine has no model: install a speech recognition model.";

/// What the engines should serve now.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EngineModels {
    /// Kokoro first, then the installed local chat models.
    pub router: Vec<RouterModel>,
    /// The selected whisper.cpp file, when it is installed.
    pub recognition: Option<PathBuf>,
}

/// Why the models could not be read.
#[derive(Debug)]
pub enum ModelsError {
    Storage(StorageError),
    /// The speech service is already gone: the api is closing.
    Closing,
}

/// Reads what the engines should serve.
pub type ModelsSource =
    Arc<dyn Fn() -> BoxFuture<'static, Result<EngineModels, ModelsError>> + Send + Sync>;

pub struct SupervisorDeps {
    pub engines_dir: PathBuf,
    pub run_dir: PathBuf,
    pub log_dir: PathBuf,
    pub models: ModelsSource,
    pub launcher: Arc<dyn ProcessLauncher>,
    pub probe: Arc<dyn HealthProbe>,
    pub port: Arc<dyn Fn() -> io::Result<u16> + Send + Sync>,
    pub new_key: Arc<dyn Fn() -> String + Send + Sync>,
    pub windows: bool,
    /// The models folder: whisper-server runs there and is given its model's path relative to
    /// it, which is ASCII.
    pub recognition_root: Option<PathBuf>,
}

/// Python's `secrets.token_urlsafe(32)`: 32 random bytes in URL-safe base64 without padding.
#[must_use]
pub fn new_router_key() -> String {
    let mut bytes = [0_u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn secs(seconds: f64) -> Duration {
    Duration::from_secs_f64(seconds)
}

fn unavailable(message: impl Into<String>) -> ProviderError {
    ProviderError {
        reason: ProviderErrorReason::Unavailable,
        message: message.into(),
    }
}

fn closing(engine: EngineName) -> String {
    format!("The {engine} engine is stopped: the api is closing.")
}

/// The slot of `engine` in the supervisor's arrays, in `status()`'s order.
const fn slot(engine: EngineName) -> usize {
    match engine {
        EngineName::Router => 0,
        EngineName::Recognition => 1,
    }
}

const ENGINES: [EngineName; 2] = [EngineName::Router, EngineName::Recognition];

/// What an engine runs. Its environment holds the router's key: never `Debug`.
#[derive(PartialEq, Eq)]
struct Launch {
    binary: PathBuf,
    argv: Vec<OsString>,
    env: Vec<(String, String)>,
    cwd: Option<PathBuf>,
}

/// What does not change in an engine for the api's life.
struct Engine {
    port: u16,
    log_file: PathBuf,
    /// Taken by a request that starts the engine and by a model change: one at a time.
    lock: Arc<tokio::sync::Mutex<()>>,
}

/// One life of an engine's runner.
struct Runner {
    life: u64,
    task: JoinHandle<()>,
}

/// An engine's state, under the supervisor's lock.
struct Life {
    state: EngineState,
    message: Option<String>,
    /// `None` when there is nothing to run (no recognition model, or a blocked router).
    launch: Option<Arc<Launch>>,
    /// Why it cannot run at all (a model path the preset cannot hold).
    blocked: Option<String>,
    /// Kept until it has exited: every stop waits for the same exit.
    process: Option<Arc<dyn EngineProcess>>,
    runner: Option<Runner>,
    /// Failures since the last healthy start: the backoff step.
    failures: u32,
    window: FailureWindow,
    last_error: Option<String>,
    backing_off: bool,
    /// A request cuts the backoff short.
    woken: bool,
    /// Attempts ended, whatever their outcome.
    finished: u64,
    /// Bumped by every stop on purpose: a waiting request follows the engine's next life.
    generation: u64,
}

impl Life {
    fn new() -> Self {
        Self {
            state: EngineState::Stopped,
            message: None,
            launch: None,
            blocked: None,
            process: None,
            runner: None,
            failures: 0,
            window: FailureWindow::default(),
            last_error: None,
            backing_off: false,
            woken: false,
            finished: 0,
            generation: 0,
        }
    }

    fn runs(&self, life: u64) -> bool {
        self.runner
            .as_ref()
            .is_some_and(|runner| runner.life == life)
    }
}

struct Shared {
    /// Checked, with the action it guards, under this one lock, which `close` takes too.
    closed: bool,
    /// `abort` ran: a process launched from now on is killed at once.
    aborted: bool,
    preset_text: Option<String>,
    lives: u64,
    engines: [Life; 2],
}

/// Why an attempt did not bring the engine up.
enum Failure {
    /// The api is closing: not the engine's failure.
    Closing,
    /// What the engine's status shows.
    Failed(String),
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

/// How a runner's attempt ended.
enum Tried {
    Healthy(Arc<dyn EngineProcess>),
    /// Restart after the backoff.
    Failed,
    /// Given up, or stopped.
    Ends,
}

/// What a request finds when it looks at an engine.
enum Next {
    Running,
    /// A runner is bringing it up: follow its next attempt, from the life and the attempts
    /// seen in the same look.
    Follow {
        generation: u64,
        finished: u64,
    },
    Start,
}

pub struct EngineSupervisor {
    me: Weak<Self>,
    engines_dir: PathBuf,
    run_dir: PathBuf,
    models: ModelsSource,
    launcher: Arc<dyn ProcessLauncher>,
    probe: Arc<dyn HealthProbe>,
    windows: bool,
    recognition_root: Option<PathBuf>,
    engines: [Engine; 2],
    key: String,
    /// The failure window's clock.
    epoch: Instant,
    shared: Mutex<Shared>,
    /// Sent whenever an attempt ends, a stop ends, a new life starts or a request wakes a
    /// backoff: whoever waits looks again.
    changed: watch::Sender<()>,
    /// The stops of requests that went away: `close` waits for them.
    stops: TaskTracker,
    /// One model change at a time, from its read of the models to its restarts, and `start`:
    /// the engines serve what was read last.
    changes: tokio::sync::Mutex<()>,
}

impl EngineSupervisor {
    /// Chooses both ports and the key, once for the api's life.
    ///
    /// # Errors
    /// A port cannot be found.
    pub fn new(deps: SupervisorDeps) -> io::Result<Arc<Self>> {
        let engine = |engine: EngineName| -> io::Result<Engine> {
            Ok(Engine {
                port: (deps.port)()?,
                log_file: deps.log_dir.join(format!("{engine}.log")),
                lock: Arc::default(),
            })
        };
        let router = engine(EngineName::Router)?;
        let mut recognition = engine(EngineName::Recognition)?;
        // Each port is free when it is chosen, not held: the second one can be the first again.
        for _ in 0..PORT_PICKS {
            if recognition.port != router.port {
                break;
            }
            recognition.port = (deps.port)()?;
        }
        if recognition.port == router.port {
            return Err(io::Error::other(format!(
                "no second free port for the engines (port {} again)",
                router.port
            )));
        }
        let engines = [router, recognition];
        let key = (deps.new_key)();
        let SupervisorDeps {
            engines_dir,
            run_dir,
            models,
            launcher,
            probe,
            windows,
            recognition_root,
            ..
        } = deps;
        Ok(Arc::new_cyclic(|me| Self {
            me: me.clone(),
            engines_dir,
            run_dir,
            models,
            launcher,
            probe,
            windows,
            recognition_root,
            engines,
            key,
            epoch: Instant::now(),
            shared: Mutex::new(Shared {
                closed: false,
                aborted: false,
                preset_text: None,
                lives: 0,
                engines: [Life::new(), Life::new()],
            }),
            changed: watch::Sender::new(()),
            stops: TaskTracker::new(),
            changes: tokio::sync::Mutex::new(()),
        }))
    }

    /// `http://127.0.0.1:<port>`, with no trailing slash.
    #[must_use]
    pub fn base_url(&self, engine: EngineName) -> String {
        format!("http://127.0.0.1:{}", self.engine(engine).port)
    }

    #[must_use]
    pub fn router_key(&self) -> &str {
        &self.key
    }

    /// Start the router, and recognition when a model is installed. Returns at once: the
    /// engines come up in the background, and `ensure` waits for one.
    ///
    /// # Errors
    /// The models cannot be read, or the preset cannot be written: the api does not start.
    pub async fn start(&self) -> Result<(), String> {
        let _changes = self.changes.lock().await;
        let models = match (self.models)().await {
            Ok(models) => models,
            Err(ModelsError::Closing) => return Ok(()),
            Err(ModelsError::Storage(error)) => {
                return Err(format!("The engines' models cannot be read: {error}"));
            }
        };
        self.set_router(&models)?;
        let mut shared = self.lock();
        self.set_recognition(&mut shared, &models);
        if shared.closed {
            return Ok(());
        }
        if shared.engines[slot(EngineName::Router)].blocked.is_some() {
            block(&mut shared, EngineName::Router);
        } else {
            self.spawn(&mut shared, EngineName::Router, None);
        }
        if shared.engines[slot(EngineName::Recognition)]
            .launch
            .is_some()
        {
            self.spawn(&mut shared, EngineName::Recognition, None);
        }
        Ok(())
    }

    /// Return once `engine` runs. A stopped or given-up engine gets one more try now.
    ///
    /// # Errors
    /// The engine cannot run (`ProviderErrorReason::Unavailable`).
    pub async fn ensure(&self, engine: EngineName) -> Result<(), ProviderError> {
        match self.look(engine)? {
            Next::Running => return Ok(()),
            Next::Follow {
                generation,
                finished,
            } => return self.next_attempt(engine, generation, finished).await,
            Next::Start => {}
        }
        let lock = Arc::clone(&self.engine(engine).lock).lock_owned().await;
        let before = match self.look(engine)? {
            Next::Running => return Ok(()),
            // Followed with the lock held, as Python did.
            Next::Follow {
                generation,
                finished,
            } => return self.next_attempt(engine, generation, finished).await,
            Next::Start => {
                let shared = self.lock();
                let life = &shared.engines[slot(engine)];
                (life.state, life.message.clone())
            }
        };
        let request = Request {
            supervisor: self.me.clone(),
            engine,
            before: Some(before),
            lock: Some(lock),
        };
        let attempt = Attempt::new(self, engine);
        let result = match self.attempt(engine).await {
            Err(Failure::Closing) => attempt.finish(|shared| {
                let life = &mut shared.engines[slot(engine)];
                if life.blocked.is_none() {
                    life.state = EngineState::Stopped;
                    life.message = None;
                }
                Err(unavailable(closing(engine)))
            }),
            Err(Failure::Failed(message)) => attempt.finish(|shared| {
                let life = &mut shared.engines[slot(engine)];
                life.state = EngineState::Failed;
                life.message = Some(message.clone());
                life.last_error = Some(message.clone());
                Err(unavailable(message))
            }),
            Ok(process) => {
                let started = attempt.finish(|shared| {
                    if shared.closed {
                        return false;
                    }
                    shared.engines[slot(engine)].state = EngineState::Running;
                    self.spawn(shared, engine, Some(process));
                    true
                });
                if started {
                    Ok(())
                } else {
                    self.stop_process(engine).await;
                    Err(unavailable(closing(engine)))
                }
            }
        };
        request.done();
        result
    }

    /// The installed or selected models changed: restart what serves them, only if it must.
    /// Returns once each engine it restarted has made its first attempt.
    pub async fn models_changed(&self) {
        let _changes = self.changes.lock().await;
        if self.lock().closed {
            return;
        }
        let models = match (self.models)().await {
            Ok(models) => models,
            Err(ModelsError::Closing) => return,
            Err(ModelsError::Storage(error)) => {
                tracing::warn!("The engines keep their models: {error}");
                return;
            }
        };
        let mut spawned = Vec::new();
        {
            let _router = self.engine(EngineName::Router).lock.lock().await;
            match self.set_router(&models) {
                Err(reason) => tracing::warn!("The router keeps its models: {reason}"),
                Ok(changed) => {
                    let closed = self.lock().closed;
                    if changed && !closed {
                        self.stop(EngineName::Router).await;
                        let mut shared = self.lock();
                        if shared.closed {
                            return;
                        }
                        let router = &shared.engines[slot(EngineName::Router)];
                        if router.blocked.is_some() {
                            block(&mut shared, EngineName::Router);
                        } else {
                            spawned.push((EngineName::Router, router.finished));
                            self.spawn(&mut shared, EngineName::Router, None);
                        }
                    }
                }
            }
        }
        {
            let _recognition = self.engine(EngineName::Recognition).lock.lock().await;
            let (changed, runnable, stopped) = {
                let mut shared = self.lock();
                let changed = self.set_recognition(&mut shared, &models);
                if shared.closed {
                    return;
                }
                let recognition = &shared.engines[slot(EngineName::Recognition)];
                (
                    changed,
                    recognition.launch.is_some(),
                    recognition.state == EngineState::Stopped,
                )
            };
            if !runnable {
                self.stop(EngineName::Recognition).await;
            } else if changed || stopped {
                self.stop(EngineName::Recognition).await;
                let mut shared = self.lock();
                if !shared.closed {
                    let finished = shared.engines[slot(EngineName::Recognition)].finished;
                    spawned.push((EngineName::Recognition, finished));
                    self.spawn(&mut shared, EngineName::Recognition, None);
                }
            }
        }
        // What was downloaded is served once this returns.
        for (engine, finished) in spawned {
            self.first_attempt(engine, finished).await;
        }
    }

    /// The router, then recognition.
    #[must_use]
    pub fn status(&self) -> Vec<EngineStatus> {
        ENGINES
            .into_iter()
            .map(|engine| self.engine_status(engine))
            .collect()
    }

    #[must_use]
    pub fn engine_status(&self, engine: EngineName) -> EngineStatus {
        let shared = self.lock();
        let life = &shared.engines[slot(engine)];
        EngineStatus {
            engine,
            state: life.state,
            message: (life.state == EngineState::Failed)
                .then(|| life.message.clone())
                .flatten(),
        }
    }

    /// In words for the learner: why `engine` does not answer now.
    #[must_use]
    pub fn why_not_running(&self, engine: EngineName) -> String {
        why(&self.lock().engines[slot(engine)], engine)
    }

    /// Why `engine` does not answer, or `None` while it runs: one look at its state.
    fn not_running(&self, engine: EngineName) -> Option<String> {
        let shared = self.lock();
        let life = &shared.engines[slot(engine)];
        (life.state != EngineState::Running).then(|| why(life, engine))
    }

    /// Never start again, then stop both engines (terminate, then kill after 5 s), and the
    /// processes of requests that went away.
    pub async fn close(&self) {
        self.lock().closed = true;
        futures::join!(
            self.stop(EngineName::Router),
            self.stop(EngineName::Recognition)
        );
        self.stops.close();
        self.stops.wait().await;
    }

    /// For `Drop`: abort every runner and kill every process, at once.
    pub fn abort(&self) {
        let mut shared = self.lock();
        shared.closed = true;
        shared.aborted = true;
        for life in &mut shared.engines {
            if let Some(runner) = life.runner.take() {
                runner.task.abort();
            }
            if let Some(process) = life.process.take() {
                process.kill();
            }
            life.generation += 1;
            if life.blocked.is_none() {
                life.state = EngineState::Stopped;
                life.message = None;
            }
        }
        drop(shared);
        self.notify();
    }

    // ------------------------------------------------------------------ what each engine runs

    fn engine(&self, engine: EngineName) -> &Engine {
        &self.engines[slot(engine)]
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn notify(&self) {
        self.changed.send_replace(());
    }

    /// Writes the preset if it changed. Returns whether the router must restart.
    fn set_router(&self, models: &EngineModels) -> Result<bool, String> {
        let text = match router_preset(&models.router) {
            Ok(text) => text,
            Err(error) => {
                let reason = error.to_string();
                let mut shared = self.lock();
                let router = &mut shared.engines[slot(EngineName::Router)];
                let changed = router.blocked.as_deref() != Some(reason.as_str());
                router.blocked = Some(reason);
                router.launch = None;
                return Ok(changed);
            }
        };
        let preset = self.run_dir.join(PRESET_FILE);
        let changed = {
            let shared = self.lock();
            shared.preset_text.as_deref() != Some(text.as_str())
                || shared.engines[slot(EngineName::Router)].blocked.is_some()
        };
        if changed && let Err(error) = write_whole(&self.run_dir, &preset, &text) {
            // Whatever the file holds now, the next change writes it again.
            self.lock().preset_text = None;
            return Err(format!(
                "{} could not be written ({error})",
                preset.display()
            ));
        }
        let binary = executable(&self.engines_dir, EngineBinary::Llama, self.windows);
        let launch = Launch {
            argv: llama_argv(
                &binary,
                self.engine(EngineName::Router).port,
                &preset,
                MODELS_MAX,
            ),
            env: llama_env(&self.key),
            cwd: None,
            binary,
        };
        let mut shared = self.lock();
        if changed {
            shared.preset_text = Some(text);
        }
        let router = &mut shared.engines[slot(EngineName::Router)];
        router.blocked = None;
        router.launch = Some(Arc::new(launch));
        Ok(changed)
    }

    /// Returns whether recognition's model changed.
    fn set_recognition(&self, shared: &mut Shared, models: &EngineModels) -> bool {
        let launch = models.recognition.as_deref().map(|model| {
            let binary = executable(&self.engines_dir, EngineBinary::Whisper, self.windows);
            let rooted = self.recognition_root.as_deref().and_then(|root| {
                model
                    .strip_prefix(root)
                    .ok()
                    .map(|relative| (relative, root))
            });
            let (model, cwd) = match rooted {
                Some((relative, root)) => (relative, Some(root.to_owned())),
                None => (model, None),
            };
            Launch {
                argv: whisper_argv(&binary, self.engine(EngineName::Recognition).port, model),
                env: Vec::new(),
                cwd,
                binary,
            }
        });
        let recognition = &mut shared.engines[slot(EngineName::Recognition)];
        let changed = launch.as_ref() != recognition.launch.as_deref();
        recognition.launch = launch.map(Arc::new);
        changed
    }

    // ------------------------------------------------------------------ running

    /// Start a runner for the engine. Without `healthy`, a new life the api asked for, not a
    /// failure; with it, the process a request has just brought up. The caller checked
    /// `closed` under the same lock.
    fn spawn(
        &self,
        shared: &mut Shared,
        engine: EngineName,
        healthy: Option<Arc<dyn EngineProcess>>,
    ) {
        let Some(me) = self.me.upgrade() else { return };
        shared.lives += 1;
        let life = shared.lives;
        let state = &mut shared.engines[slot(engine)];
        state.failures = 0;
        state.backing_off = false;
        state.woken = false;
        if healthy.is_none() {
            state.window.reset();
            state.state = EngineState::Starting;
            state.message = None;
        }
        let task = tokio::spawn(me.run(engine, life, healthy).with_current_subscriber());
        state.runner = Some(Runner { life, task });
        self.notify();
    }

    /// Run, watch and restart one engine until it is stopped or given up.
    async fn run(
        self: Arc<Self>,
        engine: EngineName,
        life: u64,
        mut healthy: Option<Arc<dyn EngineProcess>>,
    ) {
        loop {
            let process = if let Some(process) = healthy.take() {
                process
            } else {
                match self.try_once(engine, life).await {
                    Tried::Healthy(process) => process,
                    Tried::Failed => {
                        self.backoff(engine).await;
                        continue;
                    }
                    Tried::Ends => return,
                }
            };
            let code = process.wait().await;
            let launch = self.lock().engines[slot(engine)].launch.clone();
            let binary = launch.map_or_else(
                || engine.to_string(),
                |launch| launch.binary.display().to_string(),
            );
            let message = format!(
                "{engine} exited with status {code} ({binary}). See {}.",
                self.engine(engine).log_file.display()
            );
            let gave_up = {
                let mut shared = self.lock();
                forget(&mut shared, engine, &process);
                self.record_failure(&mut shared, engine, life, message)
            };
            self.notify();
            if gave_up {
                return;
            }
            self.backoff(engine).await;
        }
    }

    /// One attempt of the runner's `life`, its outcome recorded as it ends.
    async fn try_once(&self, engine: EngineName, life: u64) -> Tried {
        let attempt = Attempt::new(self, engine);
        let outcome = self.attempt(engine).await;
        attempt.finish(|shared| match outcome {
            Ok(process) => {
                let state = &mut shared.engines[slot(engine)];
                if !state.runs(life) {
                    // Stopped meanwhile: the stop stops its process.
                    return Tried::Ends;
                }
                state.state = EngineState::Running;
                state.failures = 0;
                Tried::Healthy(process)
            }
            Err(Failure::Closing) => Tried::Ends,
            Err(Failure::Failed(message)) => {
                if self.record_failure(shared, engine, life, message) {
                    Tried::Ends
                } else {
                    Tried::Failed
                }
            }
        })
    }

    /// Launch the engine and wait for its health check. A failure is the message its status
    /// shows.
    async fn attempt(&self, engine: EngineName) -> Result<Arc<dyn EngineProcess>, Failure> {
        let log_file = &self.engine(engine).log_file;
        let launch = {
            let mut shared = self.lock();
            if shared.closed {
                return Err(Failure::Closing);
            }
            let life = &mut shared.engines[slot(engine)];
            life.state = EngineState::Starting;
            life.message = None;
            life.launch.clone()
        };
        let Some(launch) = launch else {
            return Err(NO_MODEL.to_owned().into());
        };
        let process = self
            .launcher
            .start(&launch.argv, log_file, &launch.env, launch.cwd.as_deref())
            .await
            .map_err(|error| {
                format!(
                    "{engine} could not start ({}): {error}. See {}.",
                    launch.binary.display(),
                    log_file.display()
                )
            })?;
        let closed = {
            let mut shared = self.lock();
            if shared.aborted {
                // `abort` ran while it was launched: killed at once, never kept.
                process.kill();
                return Err(Failure::Closing);
            }
            shared.engines[slot(engine)].process = Some(Arc::clone(&process));
            shared.closed
        };
        if closed {
            // `close` ran while it was launched.
            self.stop_process(engine).await;
            return Err(Failure::Closing);
        }
        self.wait_healthy(engine, &launch, &process).await?;
        Ok(process)
    }

    async fn wait_healthy(
        &self,
        engine: EngineName,
        launch: &Launch,
        process: &Arc<dyn EngineProcess>,
    ) -> Result<(), String> {
        let log_file = &self.engine(engine).log_file;
        let path = match engine {
            EngineName::Router => "/health",
            EngineName::Recognition => "/v1/health",
        };
        let url = format!("{}{path}", self.base_url(engine));
        let key = (engine == EngineName::Router).then_some(self.key.as_str());
        let deadline = Instant::now() + secs(START_TIMEOUT_S);
        while !self.probe.healthy(&url, key).await {
            if let Some(code) = process.wait().now_or_never() {
                forget(&mut self.lock(), engine, process);
                return Err(format!(
                    "{engine} exited with status {code} before it answered ({}). See {}.",
                    launch.binary.display(),
                    log_file.display()
                ));
            }
            if Instant::now() >= deadline {
                self.stop_process(engine).await;
                return Err(format!(
                    "{engine} did not answer within {START_TIMEOUT_S:.0} s ({}). See {}.",
                    launch.binary.display(),
                    log_file.display()
                ));
            }
            tokio::time::sleep(secs(HEALTH_POLL_S)).await;
        }
        Ok(())
    }

    /// Count a failure of the runner's `life`, and set the backoff in the same step. Returns
    /// whether the runner ends: the engine is given up, or the runner was stopped.
    fn record_failure(
        &self,
        shared: &mut Shared,
        engine: EngineName,
        life: u64,
        message: String,
    ) -> bool {
        let now = self.epoch.elapsed().as_secs_f64();
        let state = &mut shared.engines[slot(engine)];
        if !state.runs(life) {
            return true;
        }
        state.window.record(now);
        state.failures += 1;
        state.last_error = Some(message.clone());
        if state.window.given_up(now) {
            tracing::warn!("Gave up the {engine} engine after repeated failures: {message}");
            state.state = EngineState::Failed;
            state.message = Some(message);
            state.runner = None;
            return true;
        }
        tracing::warn!(
            "{} Restarting it in {:.0} s.",
            message.trim_end_matches('.'),
            backoff_s(state.failures)
        );
        state.state = EngineState::Starting;
        state.message = None;
        state.backing_off = true;
        false
    }

    /// Waits the backoff, unless a request wakes the engine first.
    async fn backoff(&self, engine: EngineName) {
        let seconds = backoff_s(self.lock().engines[slot(engine)].failures);
        let mut changes = self.changed.subscribe();
        let woken = async {
            while !self.lock().engines[slot(engine)].woken {
                // The sender lives as long as the supervisor.
                let _ = changes.changed().await;
            }
        };
        tokio::select! {
            () = tokio::time::sleep(secs(seconds)) => {}
            () = woken => {}
        }
        let mut shared = self.lock();
        let state = &mut shared.engines[slot(engine)];
        state.backing_off = false;
        state.woken = false;
    }

    /// What a request does next, or why the engine cannot run.
    fn look(&self, engine: EngineName) -> Result<Next, ProviderError> {
        let shared = self.lock();
        let life = &shared.engines[slot(engine)];
        if life.state == EngineState::Running {
            return Ok(Next::Running);
        }
        if shared.closed {
            return Err(unavailable(closing(engine)));
        }
        if let Some(blocked) = &life.blocked {
            return Err(unavailable(blocked.as_str()));
        }
        if life.launch.is_none() {
            return Err(unavailable(NO_MODEL));
        }
        Ok(if life.runner.is_some() {
            Next::Follow {
                generation: life.generation,
                finished: life.finished,
            }
        } else {
            Next::Start
        })
    }

    /// Wait until the engine's new life has made its first attempt (or stopped).
    async fn first_attempt(&self, engine: EngineName, finished: u64) {
        let mut changes = self.changed.subscribe();
        loop {
            {
                let shared = self.lock();
                let life = &shared.engines[slot(engine)];
                if life.finished != finished || shared.closed || life.runner.is_none() {
                    return;
                }
            }
            let _ = changes.changed().await;
        }
    }

    /// Wait for the start in progress (a backoff cut short); its failure is the request's. An
    /// engine restarted on purpose meanwhile (new models) is followed into its new life.
    async fn next_attempt(
        &self,
        engine: EngineName,
        mut generation: u64,
        mut finished: u64,
    ) -> Result<(), ProviderError> {
        let mut changes = self.changed.subscribe();
        {
            let mut shared = self.lock();
            let life = &mut shared.engines[slot(engine)];
            if life.backing_off && life.generation == generation {
                life.woken = true;
                self.notify();
            }
        }
        loop {
            {
                let shared = self.lock();
                let life = &shared.engines[slot(engine)];
                if life.state == EngineState::Running {
                    return Ok(());
                }
                if shared.closed || life.launch.is_none() {
                    break;
                }
                if life.generation != generation {
                    if life.runner.is_some() {
                        // Its new life began.
                        (generation, finished) = (life.generation, life.finished);
                    }
                } else if life.finished > finished || life.runner.is_none() {
                    // An attempt of this life ended and it does not run, or it was given up.
                    break;
                }
            }
            let _ = changes.changed().await;
        }
        let last_error = self.lock().engines[slot(engine)].last_error.clone();
        Err(unavailable(last_error.unwrap_or_else(|| {
            format!("The {engine} engine is not running.")
        })))
    }

    // ------------------------------------------------------------------ stopping

    /// Stop the engine on purpose: its runner first, so the exit is not a failure.
    async fn stop(&self, engine: EngineName) {
        let runner = {
            let mut shared = self.lock();
            let life = &mut shared.engines[slot(engine)];
            life.generation += 1;
            if life.blocked.is_none() {
                // From now on no request may use it.
                life.state = EngineState::Stopped;
                life.message = None;
            }
            life.runner.take()
        };
        if let Some(Runner { task, .. }) = runner {
            task.abort();
            let _ = task.await;
        }
        self.stop_process(engine).await;
        {
            let mut shared = self.lock();
            let life = &mut shared.engines[slot(engine)];
            if life.blocked.is_none() {
                life.state = EngineState::Stopped;
                life.message = None;
            }
            life.backing_off = false;
            life.woken = false;
        }
        self.notify();
    }

    /// Terminate the engine's process, kill it after the grace, and wait for its exit. Every
    /// caller waits for the same exit.
    async fn stop_process(&self, engine: EngineName) {
        let Some(process) = self.lock().engines[slot(engine)].process.clone() else {
            return;
        };
        if process.wait().now_or_never().is_none() {
            process.terminate();
            if tokio::time::timeout(secs(STOP_GRACE_S), process.wait())
                .await
                .is_err()
            {
                process.kill();
            }
        }
        process.wait().await;
        forget(&mut self.lock(), engine, &process);
    }

    /// A request that went away leaves the engine as it found it.
    fn put_back(&self, engine: EngineName, (state, message): (EngineState, Option<String>)) {
        {
            let mut shared = self.lock();
            let life = &mut shared.engines[slot(engine)];
            life.state = state;
            life.message = message;
        }
        self.notify();
    }
}

/// In words for the learner: why the engine of `life` does not answer now.
fn why(life: &Life, engine: EngineName) -> String {
    if life.state == EngineState::Failed
        && let Some(message) = life
            .message
            .as_deref()
            .filter(|message| !message.is_empty())
    {
        return message.to_owned();
    }
    if life.launch.is_none() && life.blocked.is_none() && engine == EngineName::Recognition {
        return NO_MODEL.to_owned();
    }
    if life.state == EngineState::Starting
        && let Some(error) = life.last_error.as_deref().filter(|error| !error.is_empty())
    {
        return format!("{error} Starting it again.");
    }
    let name = match engine {
        EngineName::Recognition => "Speech recognition",
        EngineName::Router => "The tutor's voice",
    };
    format!("{name} is {} on this computer.", life.state)
}

/// How many times recognition's port is chosen again while it is the router's.
const PORT_PICKS: usize = 8;

/// Writes `text` to `path` whole or not at all: beside it first, then renamed over it, so a
/// failed write (a full disk) leaves the file as it was.
fn write_whole(dir: &Path, path: &Path, text: &str) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let written = path.with_extension("ini.tmp");
    let result = std::fs::write(&written, text).and_then(|()| std::fs::rename(&written, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&written);
    }
    result
}

/// The process has exited: the engine no longer holds it.
fn forget(shared: &mut Shared, engine: EngineName, process: &Arc<dyn EngineProcess>) {
    let life = &mut shared.engines[slot(engine)];
    if life
        .process
        .as_ref()
        .is_some_and(|held| Arc::ptr_eq(held, process))
    {
        life.process = None;
    }
}

fn block(shared: &mut Shared, engine: EngineName) {
    let life = &mut shared.engines[slot(engine)];
    life.state = EngineState::Failed;
    life.message.clone_from(&life.blocked);
    life.last_error.clone_from(&life.blocked);
    if let Some(blocked) = &life.blocked {
        tracing::warn!("The {engine} engine cannot start: {blocked}");
    }
}

/// One attempt to bring an engine up. However it ends, aborted included, it counts as
/// finished and the waiters look again.
struct Attempt<'a> {
    supervisor: &'a EngineSupervisor,
    engine: EngineName,
    open: bool,
}

impl<'a> Attempt<'a> {
    fn new(supervisor: &'a EngineSupervisor, engine: EngineName) -> Self {
        Self {
            supervisor,
            engine,
            open: true,
        }
    }

    /// Records how it ended, in the same step as counting it finished.
    fn finish<T>(mut self, record: impl FnOnce(&mut Shared) -> T) -> T {
        self.open = false;
        let ended = {
            let mut shared = self.supervisor.lock();
            let ended = record(&mut shared);
            shared.engines[slot(self.engine)].finished += 1;
            ended
        };
        self.supervisor.notify();
        ended
    }
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        if self.open {
            self.supervisor.lock().engines[slot(self.engine)].finished += 1;
            self.supervisor.notify();
        }
    }
}

/// A request's own try. If the request goes away, the process it launched is stopped and the
/// engine's state put back, holding the engine's lock until then: the next request waits for
/// it. With no runtime to stop it on, the process is killed at once.
struct Request {
    supervisor: Weak<EngineSupervisor>,
    engine: EngineName,
    before: Option<(EngineState, Option<String>)>,
    lock: Option<OwnedMutexGuard<()>>,
}

impl Request {
    fn done(mut self) {
        self.before = None;
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        let Some(before) = self.before.take() else {
            return;
        };
        let Some(supervisor) = self.supervisor.upgrade() else {
            return;
        };
        let (engine, lock) = (self.engine, self.lock.take());
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let stops = supervisor.stops.clone();
            let stopping = async move {
                let _lock = lock;
                supervisor.stop_process(engine).await;
                supervisor.put_back(engine, before);
            };
            stops.spawn_on(stopping.with_current_subscriber(), &runtime);
        } else {
            let process = supervisor.lock().engines[slot(engine)].process.take();
            if let Some(process) = process {
                process.kill();
            }
            supervisor.put_back(engine, before);
        }
    }
}

#[async_trait]
impl Engines for EngineSupervisor {
    async fn models_changed(&self) {
        Self::models_changed(self).await;
    }

    fn status(&self) -> Vec<EngineStatus> {
        Self::status(self)
    }
}

// ---------------------------------------------------------------- what local mode serves

/// What the engines serve, from what the models folder holds now: Kokoro first (its snapshot
/// folder's model and `mmproj`), then each installed local chat model in `LOCAL_CHAT` order, and
/// the selected whisper.cpp file when present.
pub async fn local_engine_models(
    files: &dyn ModelFiles,
    models_dir: &Path,
    recognition_model: &str,
) -> EngineModels {
    let voice = LOCAL_VOICE.model_id.as_str();
    let mut wanted = vec![voice.to_owned(), recognition_model.to_owned()];
    wanted.extend(LOCAL_CHAT.iter().map(|entry| entry.model_id.to_owned()));
    let present = files.present(&wanted).await;
    let mut router = Vec::new();
    if present.contains(voice)
        && let Some(snapshot) = files.snapshot_dir(voice).await
    {
        let folder = models_dir.join(snapshot);
        router.push(RouterModel {
            alias: KOKORO_ALIAS.to_owned(),
            model: folder.join(KOKORO_MODEL_FILE),
            mmproj: Some(folder.join(KOKORO_MMPROJ_FILE)),
            ctx_size: None,
        });
    }
    for entry in &LOCAL_CHAT {
        if present.contains(entry.model_id)
            && let Some(path) = files.snapshot_path(entry.model_id).await
        {
            router.push(RouterModel {
                alias: entry.alias.to_owned(),
                model: models_dir.join(path),
                mmproj: None,
                ctx_size: None,
            });
        }
    }
    let recognition = if present.contains(recognition_model) {
        files
            .snapshot_path(recognition_model)
            .await
            .map(|path| models_dir.join(path))
    } else {
        None
    };
    EngineModels {
        router,
        recognition,
    }
}

// ---------------------------------------------------------------- engines started on demand

/// What a health question answers while the engine does not run: its state, at once, without
/// starting it (a given-up binary is tried again only by a request that needs it).
fn not_running(
    supervisor: &EngineSupervisor,
    engine: EngineName,
    model: &str,
) -> Option<ModelStatus> {
    supervisor.not_running(engine).map(|detail| ModelStatus {
        base_url: format!("{}/v1", supervisor.base_url(engine)),
        model: model.to_owned(),
        reachable: false,
        model_ready: false,
        detail: Some(detail),
    })
}

/// whisper.cpp in local mode: a request (load, transcribe) first makes sure recognition runs.
/// Health and status questions answer from the engine's state at once.
pub struct EnsuredGpuSpeechToText {
    inner: Arc<dyn GpuSpeechToText>,
    supervisor: Arc<EngineSupervisor>,
}

impl EnsuredGpuSpeechToText {
    #[must_use]
    pub fn new(inner: Arc<dyn GpuSpeechToText>, supervisor: Arc<EngineSupervisor>) -> Self {
        Self { inner, supervisor }
    }
}

#[async_trait]
impl SpeechToText for EnsuredGpuSpeechToText {
    async fn transcribe(
        &self,
        wav: Vec<u8>,
        model: &str,
        timeout: Duration,
    ) -> Result<String, SpeechError> {
        self.supervisor
            .ensure(EngineName::Recognition)
            .await
            .map_err(SpeechError::Provider)?;
        self.inner.transcribe(wav, model, timeout).await
    }

    async fn status(&self, model: &str) -> ModelStatus {
        match not_running(&self.supervisor, EngineName::Recognition, model) {
            Some(status) => status,
            None => self.inner.status(model).await,
        }
    }
}

#[async_trait]
impl GpuSpeechToText for EnsuredGpuSpeechToText {
    async fn running(&self) -> bool {
        self.supervisor.engine_status(EngineName::Recognition).state == EngineState::Running
            && self.inner.running().await
    }

    async fn load(&self, model: &str) -> Result<(), SpeechError> {
        self.supervisor
            .ensure(EngineName::Recognition)
            .await
            .map_err(SpeechError::Provider)?;
        self.inner.load(model).await
    }
}

/// The voice in local mode: the router is made sure to run before each sentence.
pub struct EnsuredTextToSpeech {
    inner: Arc<dyn TextToSpeech>,
    supervisor: Arc<EngineSupervisor>,
}

impl EnsuredTextToSpeech {
    #[must_use]
    pub fn new(inner: Arc<dyn TextToSpeech>, supervisor: Arc<EngineSupervisor>) -> Self {
        Self { inner, supervisor }
    }
}

#[async_trait]
impl TextToSpeech for EnsuredTextToSpeech {
    fn synthesize(
        &self,
        text: &str,
        voice: &VoiceChoice,
    ) -> BoxStream<'static, Result<Bytes, SpeechError>> {
        let (inner, supervisor) = (Arc::clone(&self.inner), Arc::clone(&self.supervisor));
        let (text, voice) = (text.to_owned(), voice.clone());
        stream::once(async move {
            match supervisor.ensure(EngineName::Router).await {
                Ok(()) => inner.synthesize(&text, &voice),
                Err(error) => stream::once(async { Err(SpeechError::Provider(error)) }).boxed(),
            }
        })
        .flatten()
        .boxed()
    }

    async fn status(&self, model: &str) -> ModelStatus {
        match not_running(&self.supervisor, EngineName::Router, model) {
            Some(status) => status,
            None => self.inner.status(model).await,
        }
    }
}
