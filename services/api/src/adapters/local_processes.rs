//! Engines as child processes that never outlive the api.
//!
//! - **Linux:** each engine gets `PR_SET_PDEATHSIG` = `SIGKILL` (`vt_os::DieWithParent`), so the
//!   kernel kills it when the api dies, however it dies. The signal fires when the *thread* that
//!   forked the child ends, so every engine is forked by one long-lived thread: the `Spawner`.
//! - **Windows:** each engine joins a kill-on-close job object, and no console window opens.
//!
//! Engines read nothing from stdin, write their output to a log file, and get the api's
//! environment without any `LLAMA_*` variable.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use async_trait::async_trait;
use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
use tokio::process::Command;
use tokio::sync::{mpsc as signals, oneshot, watch};
use tokio::task::JoinHandle;

use crate::ports::engines::{EngineProcess, HealthProbe, LaunchError, ProcessLauncher};

/// The timeout of each health request, in seconds.
pub const HEALTH_TIMEOUT_S: f64 = 2.0;
/// An engine's log larger than this becomes `<name>.1` when the engine starts.
pub const ENGINE_LOG_MAX_BYTES: u64 = 5 * 1024 * 1024;

/// A loopback port nothing listens on right now.
///
/// # Errors
/// No port could be bound.
pub fn free_port() -> io::Result<u16> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    Ok(listener.local_addr()?.port())
}

type Spawned = io::Result<Box<dyn ChildWrapper>>;

/// One long-lived thread that forks every engine and probe. It ends when the `Spawner` is
/// dropped, which on Linux kills what it forked: hold it as long as the engines.
pub struct Spawner {
    jobs: mpsc::Sender<(CommandWrap, oneshot::Sender<Spawned>)>,
}

impl std::fmt::Debug for Spawner {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Spawner").finish_non_exhaustive()
    }
}

impl Spawner {
    /// # Panics
    /// The system cannot start a thread.
    #[must_use]
    pub fn new(handle: tokio::runtime::Handle) -> Arc<Self> {
        let (jobs, queue) = mpsc::channel::<(CommandWrap, oneshot::Sender<Spawned>)>();
        std::thread::Builder::new()
            .name("engine-spawner".to_owned())
            .spawn(move || {
                // tokio's `Command::spawn` registers the child with the runtime it is in.
                let _runtime = handle.enter();
                for (mut command, reply) in queue {
                    // A caller that gave up drops the child, which kills it (`KillOnDrop`).
                    let _ = reply.send(command.spawn());
                }
            })
            .expect("the engine spawner's thread starts");
        Arc::new(Self { jobs })
    }

    /// Forks `command` on the spawner's thread.
    ///
    /// # Errors
    /// The command cannot start, or the spawner's thread is gone.
    pub async fn spawn(&self, command: CommandWrap) -> Spawned {
        let (reply, spawned) = oneshot::channel();
        self.jobs
            .send((command, reply))
            .map_err(|_| io::Error::other("the engine spawner's thread has ended"))?;
        spawned
            .await
            .map_err(|_| io::Error::other("the engine spawner's thread has ended"))?
    }
}

/// A command with what binds an engine or a probe to the api's life: the death signal on Linux,
/// a kill-on-close job and no console window on Windows, and a kill when its handle is dropped.
/// It gets no stdin, and no process group of its own, so the desktop app's group kill reaches
/// it too.
pub(crate) fn bound_command(program: &OsStr, configure: impl FnOnce(&mut Command)) -> CommandWrap {
    let mut command = CommandWrap::with_new(program, |command| {
        command.stdin(Stdio::null());
        configure(command);
    });
    #[cfg(unix)]
    command.wrap(vt_os::DieWithParent::default());
    #[cfg(windows)]
    {
        use process_wrap::tokio::{CreationFlags, JobObject};
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;
        command.wrap(CreationFlags(CREATE_NO_WINDOW));
        command.wrap(JobObject);
    }
    command.wrap(KillOnDrop);
    command
}

/// The api's environment without any `LLAMA_*` variable: a developer's or a user's llama.cpp
/// settings never leak into an engine.
pub(crate) fn without_llama(
    environment: impl IntoIterator<Item = (OsString, OsString)>,
) -> impl Iterator<Item = (OsString, OsString)> {
    environment
        .into_iter()
        .filter(|(name, _)| !name.to_string_lossy().to_uppercase().starts_with("LLAMA_"))
}

/// The exit status as Python's `returncode`: the code; minus the signal number on Unix; the
/// unsigned `DWORD` on Windows.
pub(crate) fn return_code(status: ExitStatus) -> i64 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return -i64::from(signal);
        }
    }
    match status.code() {
        #[cfg(windows)]
        Some(code) => i64::from(code.cast_unsigned()),
        #[cfg(not(windows))]
        Some(code) => i64::from(code),
        None => -1,
    }
}

/// Waits for the child itself. On Windows, process-wrap's job wrapper would also wait for every
/// process in the job: a router whose model instances live on would never be seen to exit.
async fn exited(child: &mut dyn ChildWrapper) -> io::Result<ExitStatus> {
    #[cfg(windows)]
    let child = child.inner_mut();
    child.wait().await
}

#[derive(Debug, Clone, Copy)]
enum Stop {
    Terminate,
    Kill,
}

fn stop(child: &mut dyn ChildWrapper, how: Stop) {
    // The child may have exited meanwhile: nothing to stop then.
    let _ = match how {
        #[cfg(unix)]
        Stop::Terminate => child.signal(nix::sys::signal::Signal::SIGTERM as i32),
        // On Windows both end the engine's whole job.
        #[cfg(not(unix))]
        Stop::Terminate => child.start_kill(),
        Stop::Kill => child.start_kill(),
    };
}

/// An engine. A task owns the child and publishes its exit status; dropping the engine aborts
/// the task, which drops the child and so kills it.
struct Process {
    pid: u32,
    status: watch::Receiver<Option<i64>>,
    stops: signals::UnboundedSender<Stop>,
    waiter: JoinHandle<()>,
}

impl Process {
    fn watch(pid: u32, mut child: Box<dyn ChildWrapper>) -> Self {
        let (published, status) = watch::channel(None);
        let (stops, mut asked) = signals::unbounded_channel();
        let waiter = tokio::spawn(async move {
            loop {
                tokio::select! {
                    ended = exited(child.as_mut()) => {
                        published.send_replace(Some(ended.map_or(-1, return_code)));
                        break;
                    }
                    Some(how) = asked.recv() => stop(child.as_mut(), how),
                }
            }
            // The child is kept until the handle goes: dropping it closes its job on Windows,
            // which ends what the engine started and left running (a router's model instances).
            // Terminate and kill still reach them meanwhile.
            while let Some(how) = asked.recv().await {
                stop(child.as_mut(), how);
            }
        });
        Self {
            pid,
            status,
            stops,
            waiter,
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.waiter.abort();
    }
}

#[async_trait]
impl EngineProcess for Process {
    fn pid(&self) -> u32 {
        self.pid
    }

    async fn wait(&self) -> i64 {
        let mut status = self.status.clone();
        // The waiter lives as long as `self`: it only goes unanswered when the runtime ends.
        status
            .wait_for(Option::is_some)
            .await
            .ok()
            .and_then(|code| *code)
            .unwrap_or(-1)
    }

    fn terminate(&self) {
        let _ = self.stops.send(Stop::Terminate);
    }

    fn kill(&self) {
        let _ = self.stops.send(Stop::Kill);
    }
}

/// Starts engines bound to the api's life. `home` holds the engines' own state: llama.cpp's
/// cache and config folders point there instead of the user's.
pub struct SubprocessLauncher {
    spawner: Arc<Spawner>,
    home: Option<PathBuf>,
    environment: Option<Vec<(OsString, OsString)>>,
}

impl SubprocessLauncher {
    #[must_use]
    pub fn new(spawner: Arc<Spawner>, home: Option<PathBuf>) -> Self {
        Self {
            spawner,
            home,
            environment: None,
        }
    }

    /// For tests: `environment` stands for the api's own.
    #[must_use]
    pub fn with_environment(
        spawner: Arc<Spawner>,
        home: Option<PathBuf>,
        environment: Vec<(OsString, OsString)>,
    ) -> Self {
        Self {
            spawner,
            home,
            environment: Some(environment),
        }
    }

    /// What an engine sees: the api's environment without `LLAMA_*`, then the engines' own
    /// folders, then `extra`.
    fn environment(&self, extra: &[(String, String)]) -> Vec<(OsString, OsString)> {
        let mut environment: Vec<(OsString, OsString)> = match &self.environment {
            Some(given) => without_llama(given.iter().cloned()).collect(),
            None => without_llama(std::env::vars_os()).collect(),
        };
        if let Some(home) = &self.home {
            let config = home.join("config");
            environment.push(("LLAMA_CACHE".into(), home.join("llama-cache").into()));
            environment.push(("XDG_CONFIG_HOME".into(), config.clone().into()));
            // Where llama.cpp reads config.ini on Windows.
            #[cfg(windows)]
            environment.push(("APPDATA".into(), config.into()));
        }
        environment.extend(
            extra
                .iter()
                .map(|(name, value)| (name.into(), value.into())),
        );
        environment
    }
}

/// The disk work before a start: the log's folder, its rotation, the engines' own folders.
/// Returns the log, opened to append.
fn prepare(log_file: &Path, home: Option<&Path>, cwd: Option<&Path>) -> Result<File, LaunchError> {
    let failed =
        |path: &Path, error: &io::Error| LaunchError(format!("{error}: {}", path.display()));
    if let Some(folder) = log_file.parent() {
        fs::create_dir_all(folder).map_err(|error| failed(folder, &error))?;
    }
    if fs::metadata(log_file).is_ok_and(|log| log.len() > ENGINE_LOG_MAX_BYTES) {
        let mut rotated = log_file.as_os_str().to_owned();
        rotated.push(".1");
        fs::rename(log_file, &rotated).map_err(|error| failed(log_file, &error))?;
    }
    if let Some(home) = home {
        for folder in [home.join("llama-cache"), home.join("config")] {
            fs::create_dir_all(&folder).map_err(|error| failed(&folder, &error))?;
        }
    }
    if let Some(cwd) = cwd {
        // The spawn would blame the program for a working folder that is not there.
        fs::read_dir(cwd).map_err(|error| failed(cwd, &error))?;
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_file)
        .map_err(|error| failed(log_file, &error))
}

#[async_trait]
impl ProcessLauncher for SubprocessLauncher {
    async fn start(
        &self,
        argv: &[OsString],
        log_file: &Path,
        env: &[(String, String)],
        cwd: Option<&Path>,
    ) -> Result<Arc<dyn EngineProcess>, LaunchError> {
        let Some((program, arguments)) = argv.split_first() else {
            return Err(LaunchError("no program to start".to_owned()));
        };
        let prepared = {
            let (log_file, home) = (log_file.to_owned(), self.home.clone());
            let cwd = cwd.map(Path::to_owned);
            tokio::task::spawn_blocking(move || prepare(&log_file, home.as_deref(), cwd.as_deref()))
        };
        let log = prepared.await.map_err(|error| {
            LaunchError(format!("the engine's start was interrupted: {error}"))
        })??;
        let named =
            |error: io::Error| LaunchError(format!("{error}: {}", Path::new(program).display()));
        let errors = log.try_clone().map_err(named)?;
        let command = bound_command(program, |command| {
            command
                .args(arguments)
                .stdout(log)
                .stderr(errors)
                .env_clear()
                .envs(self.environment(env));
            if let Some(cwd) = cwd {
                command.current_dir(cwd);
            }
        });
        // Forked by the spawner's thread, never a blocking one: see the module's note.
        let child = self.spawner.spawn(command).await.map_err(named)?;
        let pid = child
            .id()
            .ok_or_else(|| named(io::Error::other("the engine exited as it started")))?;
        Ok(Arc::new(Process::watch(pid, child)))
    }
}

pub struct HttpHealthProbe {
    client: reqwest::Client,
}

impl HttpHealthProbe {
    #[must_use]
    pub fn new(client: reqwest::Client) -> Self {
        Self { client }
    }
}

#[async_trait]
impl HealthProbe for HttpHealthProbe {
    async fn healthy(&self, url: &str, key: Option<&str>) -> bool {
        let mut request = self
            .client
            .get(url)
            .timeout(Duration::from_secs_f64(HEALTH_TIMEOUT_S));
        if let Some(key) = key {
            request = request.bearer_auth(key);
        }
        request
            .send()
            .await
            .is_ok_and(|answer| answer.status() == reqwest::StatusCode::OK)
    }
}
