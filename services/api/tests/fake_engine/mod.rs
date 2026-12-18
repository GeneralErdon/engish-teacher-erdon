//! The tests' side of `vt-fake-engine` (`fake_engine.rs`, beside this file): where it is, how to
//! start it in a mode, how to place it as `llama-server`, local mode's engines folder with the
//! fake serving as both engines ([`FakeEngines`]), the stand-in api as a child process, and
//! whether a process still runs (`/proc` on Linux, sysinfo on Windows).

#![allow(dead_code, reason = "each test target uses part of the helpers")]

use std::ffi::OsString;
use std::fs;
use std::io::{BufRead as _, BufReader, Read as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use tempfile::TempDir;

/// The fake engine, built by Cargo for the integration tests.
pub const FAKE: &str = env!("CARGO_BIN_EXE_vt-fake-engine");
/// The variable that chooses what the fake does.
pub const MODE: &str = "VT_FAKE_ENGINE";
/// How long a test waits for a process to answer or to end before it fails.
pub const WAIT: Duration = Duration::from_secs(10);
/// How long an engine may outlive its crashed api (Python's `DIE_WITHIN_S`).
pub const DIE_WITHIN: Duration = Duration::from_secs(3);
/// How often a test looks again.
const POLL: Duration = Duration::from_millis(20);

/// A folder of the test's own, on the file system of the build: the fake is placed in it by a
/// hard link, never by a copy. (A program a thread has just written cannot be started while
/// another thread's forked child still holds it open for writing: `ETXTBSY`.)
pub fn folder() -> TempDir {
    tempfile::Builder::new()
        .prefix("vt-local-")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .expect("a folder of the test's own")
}

/// The fake's command line with the engine's `arguments`.
pub fn fake(arguments: &[&str]) -> Vec<OsString> {
    program(Path::new(FAKE), arguments)
}

/// `binary`'s command line with `arguments`.
pub fn program(binary: &Path, arguments: &[&str]) -> Vec<OsString> {
    std::iter::once(binary.as_os_str().to_owned())
        .chain(arguments.iter().map(OsString::from))
        .collect()
}

/// The environment that puts the fake in `mode`, for `ProcessLauncher::start`'s `env`.
pub fn mode(mode: &str) -> Vec<(String, String)> {
    vec![(MODE.to_owned(), mode.to_owned())]
}

/// The fake under another name, in `folder` (created): `<folder>/<name>` plus `.exe` on
/// Windows. A hard link where it can be: never change its mode, which is the fake's own.
pub fn place(folder: &Path, name: &str) -> PathBuf {
    fs::create_dir_all(folder).expect("the fake's folder");
    let placed = folder.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    if cfg!(windows) || fs::hard_link(FAKE, &placed).is_err() {
        fs::copy(FAKE, &placed).expect("the fake, copied");
    }
    placed
}

// ---------------------------------------------------------------- llama-server

/// The fake as `llama-server` in `folder`, which prints the recorded b12556 output for
/// `--verbose --list-devices` only; or, with a `config`, what `fake_engine.rs`'s `llama_server`
/// documents (`stdout`, `verbose_stderr`, `exit_code`, `sleep_s`, ...).
pub fn llama_server(folder: &Path, config: Option<&Value>) -> PathBuf {
    let binary = place(folder, "llama-server");
    if let Some(config) = config {
        fs::write(folder.join("fake.json"), config.to_string()).expect("fake.json");
    }
    binary
}

/// The arguments the fake `llama-server` in `folder` was last run with.
pub fn llama_server_argv(folder: &Path) -> Vec<String> {
    let text = fs::read_to_string(folder.join("argv.txt")).expect("argv.txt: llama-server ran");
    text.lines().map(str::to_owned).collect()
}

/// The environment the fake `llama-server` in `folder` was last run with.
pub fn llama_server_environment(folder: &Path) -> serde_json::Map<String, Value> {
    let text = fs::read_to_string(folder.join("env.json")).expect("env.json: llama-server ran");
    serde_json::from_str(&text).expect("env.json is an object")
}

// ---------------------------------------------------------------- the engines, serving

/// The variable, and its value, that make the fake serve as the engine the api starts it as
/// (`fake_engine.rs`'s `serve_engine`). An api in the test's own process cannot be given it: an
/// `engine.json` beside the fake does the same.
pub const SERVING: (&str, &str) = (MODE, "router");

/// Local mode's engines folder (`VT_LOCAL_ENGINES_DIR`), the fake standing in for both engines
/// where the api looks for them: `llama/llama-server` and `whisper/whisper-server`. Each records
/// beside itself what `fake_engine.rs`'s `serve_engine` says; this reads it back. Removed when
/// dropped.
pub struct FakeEngines {
    folder: TempDir,
}

impl FakeEngines {
    /// Both engines placed; with a `config`, each gets it as its `engine.json` (which also turns
    /// serving on), else they serve only under [`SERVING`].
    pub fn new(config: Option<&Value>) -> Self {
        let engines = Self { folder: folder() };
        for engine in [Engine::Router, Engine::Recognition] {
            place(&engines.here(engine), engine.program());
            if let Some(config) = config {
                engines.configure(engine, config);
            }
        }
        engines
    }

    /// `VT_LOCAL_ENGINES_DIR`.
    pub fn path(&self) -> &Path {
        self.folder.path()
    }

    /// The folder `engine`'s program is in, where it records what it does.
    pub fn here(&self, engine: Engine) -> PathBuf {
        self.path().join(engine.folder())
    }

    /// Writes `engine`'s `engine.json`: read at its next start.
    pub fn configure(&self, engine: Engine, config: &Value) {
        fs::write(self.here(engine).join("engine.json"), config.to_string()).expect("engine.json");
    }

    /// The pid of each start of `engine`, once it listened, in order.
    pub fn pids(&self, engine: Engine) -> Vec<u32> {
        complete_lines(&self.here(engine).join("pids.txt"))
            .iter()
            .filter_map(|line| line.trim().parse().ok())
            .collect()
    }

    /// The last start's pid, once `engine` listens (within [`WAIT`]).
    pub fn running_pid(&self, engine: Engine) -> Option<u32> {
        let mut pid = None;
        eventually(WAIT, || {
            pid = self
                .pids(engine)
                .last()
                .copied()
                .filter(|pid| running(*pid));
            pid.is_some()
        });
        pid
    }

    /// Each request `engine` got (its health checks aside): `route`, `authorized`, `model`,
    /// `corrections`.
    pub fn requests(&self, engine: Engine) -> Vec<Value> {
        json_lines(&self.here(engine).join("requests.jsonl"))
    }

    /// One entry per SIGTERM `engine` got: `notes` (the notes there were then) and `at_ms`.
    pub fn terminations(&self, engine: Engine) -> Vec<Value> {
        json_lines(&self.here(engine).join("terminated.jsonl"))
    }

    /// Whether `bytes` hold the router's key, compared through its fingerprint: the key itself is
    /// never written, read or shown. `false` when the router has not started.
    pub fn holds_the_router_key(&self, bytes: &[u8]) -> bool {
        use std::hash::Hasher as _;
        let Ok(text) = fs::read_to_string(self.here(Engine::Router).join("key.json")) else {
            return false;
        };
        let Ok(fingerprint) = serde_json::from_str::<Value>(&text) else {
            return false;
        };
        let (Some(len), Some(hash)) = (fingerprint["len"].as_u64(), fingerprint["hash"].as_u64())
        else {
            return false;
        };
        let Ok(len) = usize::try_from(len) else {
            return false;
        };
        len > 0
            && bytes.windows(len).any(|window| {
                let mut hasher = std::hash::DefaultHasher::new();
                hasher.write(window);
                hasher.finish() == hash
            })
    }

    /// Whether the router has started once, and so written its key's fingerprint.
    pub fn router_key_known(&self) -> bool {
        self.here(Engine::Router).join("key.json").exists()
    }
}

/// An engine of [`FakeEngines`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Router,
    Recognition,
}

impl Engine {
    fn folder(self) -> &'static str {
        match self {
            Self::Router => "llama",
            Self::Recognition => "whisper",
        }
    }

    fn program(self) -> &'static str {
        match self {
            Self::Router => "llama-server",
            Self::Recognition => "whisper-server",
        }
    }
}

/// The lines of `path` that a newline ended: a line still being written is left out.
fn complete_lines(path: &Path) -> Vec<String> {
    let text = fs::read_to_string(path).unwrap_or_default();
    let mut lines: Vec<String> = text.split('\n').map(str::to_owned).collect();
    lines.pop(); // after the last newline: empty, or a line still being written
    lines
}

fn json_lines(path: &Path) -> Vec<Value> {
    complete_lines(path)
        .iter()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

// ---------------------------------------------------------------- processes

/// Whether `pid` is a live process. A zombie (dead, not yet reaped) is not.
#[cfg(not(windows))]
pub fn running(pid: u32) -> bool {
    let Ok(stat) = fs::read(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let stat = String::from_utf8_lossy(&stat);
    let state = stat
        .rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().next());
    !matches!(state, None | Some("Z" | "X"))
}

/// Whether `pid` is a live process.
#[cfg(windows)]
pub fn running(pid: u32) -> bool {
    let pid = sysinfo::Pid::from_u32(pid);
    let mut system = sysinfo::System::new();
    system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    system.process(pid).is_some()
}

/// The live processes started as `program` (their `argv[0]`), zombies aside.
#[cfg(not(windows))]
pub fn running_as(program: &Path) -> Vec<u32> {
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| {
            fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|line| {
                line.split(|byte| *byte == 0).next() == Some(program.as_os_str().as_encoded_bytes())
            })
        })
        .filter(|pid| running(*pid))
        .collect()
}

/// The live processes whose executable is `program`.
#[cfg(windows)]
pub fn running_as(program: &Path) -> Vec<u32> {
    let mut system = sysinfo::System::new();
    system.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
    system
        .processes()
        .values()
        .filter(|process| process.exe() == Some(program))
        .map(|process| process.pid().as_u32())
        .collect()
}

/// `pid`'s parent, where it can be read.
#[cfg(not(windows))]
pub fn parent_of(pid: u32) -> Option<u32> {
    let stat = fs::read(format!("/proc/{pid}/stat")).ok()?;
    let stat = String::from_utf8_lossy(&stat);
    let (_, rest) = stat.rsplit_once(')')?;
    rest.split_whitespace().nth(1)?.parse().ok()
}

/// `pid`'s parent, where it can be read.
#[cfg(windows)]
pub fn parent_of(pid: u32) -> Option<u32> {
    let pid = sysinfo::Pid::from_u32(pid);
    let mut system = sysinfo::System::new();
    system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    Some(system.process(pid)?.parent()?.as_u32())
}

/// Looks every 20 ms until `check` holds; `false` if it does not `within` that time. For tests
/// with no runtime (it blocks the thread).
pub fn eventually(within: Duration, mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if check() {
            return true;
        }
        if Instant::now() > deadline {
            return false;
        }
        thread::sleep(POLL);
    }
}

/// As [`eventually`], for async tests: the runtime keeps running meanwhile.
pub async fn eventually_async(within: Duration, mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if check() {
            return true;
        }
        if Instant::now() > deadline {
            return false;
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Whether `pid` ends `within` that time (no runtime).
pub fn gone_within(pid: u32, within: Duration) -> bool {
    eventually(within, || !running(pid))
}

/// Whether `pid` ends `within` that time.
pub async fn gone_within_async(pid: u32, within: Duration) -> bool {
    eventually_async(within, || !running(pid)).await
}

/// Whether `pid` runs for all of `time`, looked at every 20 ms.
pub async fn runs_for(pid: u32, time: Duration) -> bool {
    !eventually_async(time, || !running(pid)).await
}

/// Ends the processes a failed test could leave behind.
pub fn stop_strays(program: &Path) {
    for pid in running_as(program) {
        stop(pid);
    }
}

/// Kills `pid`, whoever started it.
#[cfg(unix)]
pub fn stop(pid: u32) {
    if let Ok(pid) = i32::try_from(pid) {
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(pid),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
}

/// Kills `pid`, whoever started it.
#[cfg(windows)]
pub fn stop(pid: u32) {
    let pid = sysinfo::Pid::from_u32(pid);
    let mut system = sysinfo::System::new();
    system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    if let Some(process) = system.process(pid) {
        process.kill();
    }
}

// ---------------------------------------------------------------- the stand-in api

/// The fake as a stand-in api (`api` or `api-probe`), a child of the test. Its stdin is a pipe
/// the test holds, as the desktop app holds the api's lifeline. Dropped, it is killed.
pub struct StandIn {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
    stderr: Arc<Mutex<String>>,
}

impl StandIn {
    /// Starts it in `mode` with `arguments`, and `environment` added to the test's own.
    pub fn start(mode: &str, arguments: &[OsString], environment: &[(&str, &str)]) -> Self {
        let mut child = Command::new(FAKE)
            .args(arguments)
            .env(MODE, mode)
            .envs(environment.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the stand-in api");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("the stand-in's stdout");
        let mut errors = child.stderr.take().expect("the stand-in's stderr");
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let stderr = Arc::new(Mutex::new(String::new()));
        let collected = Arc::clone(&stderr);
        thread::spawn(move || {
            let mut chunk = [0_u8; 4096];
            while let Ok(read @ 1..) = errors.read(&mut chunk) {
                collected
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push_str(&String::from_utf8_lossy(&chunk[..read]));
            }
        });
        Self {
            child,
            stdin,
            lines,
            stderr,
        }
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Its next line of output, or `None` if none comes `within` that time (or it has ended).
    pub fn line(&self, within: Duration) -> Option<String> {
        self.lines.recv_timeout(within).ok()
    }

    /// The pid it prints once it has started its engine.
    ///
    /// # Panics
    /// It started none: the message carries what it wrote to stderr.
    pub fn engine_pid(&mut self) -> u32 {
        let Some(line) = self.line(WAIT) else {
            let status = self.ended(Duration::from_secs(1));
            panic!(
                "the stand-in api started no engine ({status:?}):\n{}",
                self.stderr()
            );
        };
        line.trim().parse().expect("the engine's pid")
    }

    /// What it wrote to stderr so far.
    pub fn stderr(&self) -> String {
        self.stderr
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Writes to its stdin, which stays open.
    pub fn write(&mut self, bytes: &[u8]) {
        use std::io::Write as _;
        let stdin = self.stdin.as_mut().expect("its stdin is still open");
        stdin.write_all(bytes).expect("a write to its stdin");
        stdin.flush().expect("a flush of its stdin");
    }

    /// Closes its stdin: it exits at once, without stopping anything it started.
    pub fn close_stdin(&mut self) {
        self.stdin = None;
    }

    /// Whether it has ended already.
    pub fn has_ended(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }

    /// Kills it outright, as a crash or the task manager would.
    pub fn kill(&mut self) {
        let _ = self.child.kill();
    }

    /// Its exit status, if it ends `within` that time. It is reaped.
    pub fn ended(&mut self, within: Duration) -> Option<ExitStatus> {
        let mut status = None;
        eventually(within, || {
            status = self.child.try_wait().ok().flatten();
            status.is_some()
        });
        status
    }
}

impl Drop for StandIn {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
