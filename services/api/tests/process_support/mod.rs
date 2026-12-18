//! The process tests' helpers (`logs`, `lifeline`, `entrypoint`, `lifeline_process`): the `vt-api`
//! binary run in a folder of its own, a plain HTTP/1.1 client over a socket (it knows its own
//! address, for the access lines), a fake chat provider that answers when told or never, the
//! settings of an in-process server, and child roles: a test binary run again as another process,
//! so that the code under test has a real stdin of the test's choosing.

#![allow(dead_code, reason = "each test target uses part of the helpers")]

/// `vt-fake-engine`'s side, for local mode's engines ([`ApiSetup::engines`]).
#[path = "../fake_engine/mod.rs"]
pub mod fake_engine;

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use vt_api::config::Settings;

/// The api's binary, built by Cargo for the integration tests.
pub const BINARY: &str = env!("CARGO_BIN_EXE_vt-api");

/// How long the api may take to answer `/healthz` once started.
pub const STARTUP: Duration = Duration::from_secs(30);

/// What the desktop app waits after closing the api's stdin, before it kills the process tree
/// (the Rust side of the app holds it: no api constant).
pub const APP_EXIT: Duration = Duration::from_secs(15);

/// What the api logs once it serves, after `http://`, uvicorn's words: `Uvicorn running on
/// http://127.0.0.1:8080 (Press CTRL+C to quit)`. The word before (`Uvicorn`) is the api's to
/// choose.
pub fn running_on(address: SocketAddr) -> String {
    format!("running on http://{address} (Press CTRL+C to quit)")
}

/// uvicorn's last line, once the shutdown is complete.
pub fn finished(pid: u32) -> String {
    format!("Finished server process [{pid}]")
}

/// uvicorn's first line of a shutdown.
pub const SHUTTING_DOWN: &str = "Shutting down";

/// In uvicorn's line when the graceful shutdown gave up on the open requests: `Cancel 1 running
/// task(s), timeout graceful shutdown exceeded`.
pub const GRACEFUL_TIMEOUT: &str = "timeout graceful shutdown exceeded";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A port nobody listened on a moment ago.
pub fn free_port() -> u16 {
    let probe = TcpListener::bind("127.0.0.1:0").expect("a free port");
    probe.local_addr().expect("the probe's address").port()
}

/// Polls `condition` until it holds (true) or `within` has passed (false).
pub fn wait_for(within: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if condition() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// A file's text, or `""` when it does not exist (yet).
pub fn read_text(path: &Path) -> String {
    fs::read(path)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default()
}

/// The write-ahead log SQLite keeps next to `database` while a connection is open. The last
/// connection's close folds it back into the database and deletes it: its absence after a
/// shutdown says the api closed its database.
pub fn wal_of(database: &Path) -> PathBuf {
    let mut name = database.as_os_str().to_owned();
    name.push("-wal");
    PathBuf::from(name)
}

/// Removes the inherited variables that would change what the api does: every `VT_*` (in any
/// letter case), the proxies, and `RUST_LOG`.
pub fn clean_environment(command: &mut Command) {
    for (name, _) in std::env::vars_os() {
        let upper = name.to_string_lossy().to_ascii_uppercase();
        if upper.starts_with("VT_") || upper.ends_with("_PROXY") || upper == "RUST_LOG" {
            command.env_remove(&name);
        }
    }
}

// ---------------------------------------------------------------- the api as a process

/// Output files of the processes started from one setup are numbered.
static RUNS: AtomicUsize = AtomicUsize::new(0);

/// The paths and environment of one `vt-api` process: everything it writes in `dir` (database,
/// key file, notes, logs, its output), run in `cwd` (empty: no `.env`), serving on `port`.
pub struct ApiSetup {
    pub dir: PathBuf,
    pub cwd: PathBuf,
    pub port: u16,
    pub log_dir: PathBuf,
    env: BTreeMap<String, String>,
    /// Local mode: the engines folder, the fake serving as both engines.
    engines: Option<fake_engine::FakeEngines>,
}

impl ApiSetup {
    /// Local mode or not; `VT_LOG_DIR` is `dir/logs`. Local mode is as the desktop app starts it:
    /// - `VT_SPEECH_MODELS_DIR` is `dir/data/models` (empty), so `run/` is `dir/data/run`;
    /// - `VT_LOCAL_ENGINES_DIR` holds `vt-fake-engine` as both engines, serving
    ///   ([`fake_engine::SERVING`]): the api starts the router at once, and stops it at its end.
    pub fn new(dir: &Path, local: bool) -> Self {
        let cwd = dir.join("cwd");
        fs::create_dir_all(&cwd).expect("the api's working folder");
        let port = free_port();
        let log_dir = dir.join("logs");
        let mut setup = Self {
            dir: dir.to_owned(),
            cwd,
            port,
            log_dir: log_dir.clone(),
            env: BTreeMap::new(),
            engines: None,
        };
        let database_url = format!("sqlite:///{}", setup.database().display());
        let key_file = setup.key_file().display().to_string();
        setup
            .set("VT_HOST", "127.0.0.1")
            .set("VT_PORT", port.to_string())
            .set("VT_DATABASE_URL", database_url)
            .set("VT_SECRET_KEY_FILE", key_file)
            .set("VT_NOTES_DIR", dir.join("notes").display().to_string())
            .set("VT_KEYRING", "false")
            .set("VT_LOG_DIR", log_dir.display().to_string());
        if local {
            let models = setup.models_dir();
            fs::create_dir_all(&models).expect("the models folder");
            let engines = fake_engine::FakeEngines::new(None);
            let (mode, serving) = fake_engine::SERVING;
            setup
                .set("VT_LOCAL_ENGINES_DIR", engines.path().display().to_string())
                .set("VT_SPEECH_MODELS_DIR", models.display().to_string())
                .set(mode, serving);
            setup.engines = Some(engines);
        }
        setup
    }

    /// Local mode's models folder, `dir/data/models`.
    pub fn models_dir(&self) -> PathBuf {
        self.dir.join("data").join("models")
    }

    /// Local mode's engines, and what they recorded.
    ///
    /// # Panics
    /// Not in local mode.
    pub fn engines(&self) -> &fake_engine::FakeEngines {
        self.engines
            .as_ref()
            .expect("local mode's engines: ApiSetup::new(_, true)")
    }

    pub fn set(&mut self, name: &str, value: impl Into<String>) -> &mut Self {
        self.env.insert(name.to_owned(), value.into());
        self
    }

    pub fn unset(&mut self, name: &str) -> &mut Self {
        self.env.remove(name);
        self
    }

    /// The `VT_*` variables the api is given.
    pub fn env(&self) -> &BTreeMap<String, String> {
        &self.env
    }

    pub fn address(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], self.port))
    }

    pub fn database(&self) -> PathBuf {
        self.dir.join("voice-tutor.db")
    }

    pub fn key_file(&self) -> PathBuf {
        self.dir.join("secret.key")
    }

    pub fn api_log_path(&self) -> PathBuf {
        self.log_dir.join("api.log")
    }

    /// `api.log`, or `""`.
    pub fn api_log(&self) -> String {
        read_text(&self.api_log_path())
    }

    /// `vt-api args`, configured by [`ApiSetup::env`] alone, in [`ApiSetup::cwd`].
    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(BINARY);
        command.args(args).current_dir(&self.cwd);
        clean_environment(&mut command);
        command.envs(&self.env);
        command
    }

    /// Starts `vt-api` (serving) with `stdin`; its stdout and stderr go to files.
    pub fn spawn(&self, stdin: Stdio) -> ApiProcess {
        self.spawn_command(self.command(&[]), stdin)
    }

    /// Starts `command` (from [`ApiSetup::command`], or one that runs the api in the end) with
    /// `stdin`; its stdout and stderr go to files.
    pub fn spawn_command(&self, mut command: Command, stdin: Stdio) -> ApiProcess {
        let run = RUNS.fetch_add(1, Ordering::SeqCst);
        let stdout = self.dir.join(format!("stdout-{run}.txt"));
        let stderr = self.dir.join(format!("stderr-{run}.txt"));
        let child = command
            .stdin(stdin)
            .stdout(File::create(&stdout).expect("the api's stdout file"))
            .stderr(File::create(&stderr).expect("the api's stderr file"))
            .spawn()
            .expect("vt-api starts");
        ApiProcess {
            child,
            address: self.address(),
            stdout,
            stderr,
            api_log: self.api_log_path(),
        }
    }

    /// Runs `vt-api args` to its end, stdin empty: its status, stdout and stderr. Panics if it
    /// still runs after [`STARTUP`].
    pub fn run(&self, args: &[&str]) -> Finished {
        let mut process = self.spawn_command(self.command(args), Stdio::null());
        let status = process.exits_within(STARTUP);
        Finished {
            status,
            stdout: fs::read(&process.stdout).unwrap_or_default(),
            stderr: process.stderr(),
        }
    }
}

/// A `vt-api` run that ended.
pub struct Finished {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

/// A running `vt-api`, killed when dropped if it still runs.
pub struct ApiProcess {
    pub child: Child,
    pub address: SocketAddr,
    stdout: PathBuf,
    stderr: PathBuf,
    api_log: PathBuf,
}

impl ApiProcess {
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn stderr(&self) -> String {
        read_text(&self.stderr)
    }

    pub fn stdout(&self) -> String {
        read_text(&self.stdout)
    }

    /// `api.log`, or `""`.
    pub fn api_log(&self) -> String {
        read_text(&self.api_log)
    }

    /// What it printed and logged so far, for failure messages.
    pub fn report(&self) -> String {
        format!(
            "--- stderr:\n{}\n--- api.log:\n{}",
            self.stderr(),
            self.api_log()
        )
    }

    /// The desktop app closes its end of the lifeline (or dies).
    pub fn close_stdin(&mut self) {
        drop(self.child.stdin.take());
    }

    pub fn write_stdin(&mut self, bytes: &[u8]) {
        self.child
            .stdin
            .as_mut()
            .expect("a piped stdin")
            .write_all(bytes)
            .expect("the api reads its stdin");
    }

    pub fn running(&mut self) -> bool {
        self.child
            .try_wait()
            .expect("the api's status can be read")
            .is_none()
    }

    /// Polls `/healthz` until it answers 200; panics if the api exits first or takes longer than
    /// [`STARTUP`].
    pub fn wait_until_up(&mut self) {
        let deadline = Instant::now() + STARTUP;
        loop {
            if let Some(status) = self.child.try_wait().expect("the api's status") {
                panic!(
                    "the api exited ({status}) before it answered:\n{}",
                    self.report()
                );
            }
            let answer = request(
                self.address,
                "GET",
                "/healthz",
                &[],
                None,
                Duration::from_secs(1),
            );
            if answer.is_ok_and(|reply| reply.status == 200) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "the api did not answer in {STARTUP:?}:\n{}",
                self.report()
            );
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Its status once it exits, if it does within `within`.
    pub fn wait_exit(&mut self, within: Duration) -> Option<ExitStatus> {
        let mut status = None;
        wait_for(within, || {
            status = self.child.try_wait().expect("the api's status");
            status.is_some()
        });
        status
    }

    /// Its status; panics with what it logged if it still runs after `within`.
    pub fn exits_within(&mut self, within: Duration) -> ExitStatus {
        match self.wait_exit(within) {
            Some(status) => status,
            None => panic!("the api still runs {within:?} on:\n{}", self.report()),
        }
    }

    /// Sends it the signal `name` (`TERM`, `INT`), as `docker stop` or Ctrl-C would.
    #[cfg(unix)]
    pub fn signal(&self, name: &str) {
        let sent = Command::new("kill")
            .arg(format!("-{name}"))
            .arg(self.pid().to_string())
            .status()
            .expect("kill runs");
        assert!(sent.success(), "kill -{name} {}", self.pid());
    }

    pub fn get(&self, path: &str) -> Reply {
        get(self.address, path)
    }

    pub fn post_json(&self, path: &str, body: &Value) -> Reply {
        send_json(self.address, "POST", path, body)
    }
}

impl Drop for ApiProcess {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

/// A child process killed when dropped if it still runs (a failed test leaves none behind).
pub struct KillOnDrop(pub Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

// ---------------------------------------------------------------- HTTP/1.1 over a socket

/// An answer, read whole, and the client's own address (what the access line names).
#[derive(Debug, Clone)]
pub struct Reply {
    pub status: u16,
    /// Names in lower case.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub client: SocketAddr,
}

impl Reply {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|error| {
            panic!(
                "a {} answer that is not JSON ({error}): {}",
                self.status,
                self.text()
            )
        })
    }

    pub fn header(&self, name: &str) -> Option<String> {
        let name = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(known, _)| *known == name)
            .map(|(_, value)| value.clone())
    }
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// One request on a connection of its own (`Connection: close`). `Host` is `address` unless
/// `headers` name one; a body gets its `Content-Length`.
///
/// # Errors
/// No connection, no answer (the connection closed first), or a broken one.
pub fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    timeout: Duration,
) -> io::Result<Reply> {
    let mut stream = TcpStream::connect_timeout(&address, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let client = stream.local_addr()?;
    let mut head = vec![format!("{method} {path} HTTP/1.1")];
    if !headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("host"))
    {
        head.push(format!("Host: {address}"));
    }
    head.extend(
        headers
            .iter()
            .map(|(name, value)| format!("{name}: {value}")),
    );
    head.push("Connection: close".to_owned());
    if let Some(body) = body {
        head.push(format!("Content-Length: {}", body.len()));
    }
    let mut bytes = (head.join("\r\n") + "\r\n\r\n").into_bytes();
    bytes.extend_from_slice(body.unwrap_or_default());
    stream.write_all(&bytes)?;
    read_reply(stream, client, method == "HEAD")
}

/// Reads one answer from `stream` (whole, by its length or chunks, or to the end).
///
/// # Errors
/// The connection closed first, or a broken answer.
pub fn read_reply(stream: TcpStream, client: SocketAddr, head_only: bool) -> io::Result<Reply> {
    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    if reader.read_line(&mut status_line)? == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "the connection closed without an answer",
        ));
    }
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| invalid(format!("not a status line: {status_line:?}")))?;
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Err(invalid("the headers broke off".to_owned()));
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
        }
    }
    let header = |name: &str| {
        headers
            .iter()
            .find(|(known, _)| known == name)
            .map(|(_, value)| value.clone())
    };
    let mut body = Vec::new();
    if head_only || status == 204 || status == 304 {
        // no body
    } else if header("transfer-encoding").is_some_and(|value| value.eq_ignore_ascii_case("chunked"))
    {
        loop {
            let mut size = String::new();
            reader.read_line(&mut size)?;
            let digits = size.trim().split(';').next().unwrap_or_default();
            let size = usize::from_str_radix(digits, 16)
                .map_err(|_| invalid(format!("not a chunk size: {size:?}")))?;
            if size == 0 {
                break;
            }
            let mut chunk = vec![0; size];
            reader.read_exact(&mut chunk)?;
            body.extend_from_slice(&chunk);
            let mut end = [0; 2];
            reader.read_exact(&mut end)?;
        }
    } else if let Some(length) = header("content-length") {
        let length: usize = length
            .parse()
            .map_err(|_| invalid(format!("not a length: {length:?}")))?;
        body.resize(length, 0);
        reader.read_exact(&mut body)?;
    } else {
        reader.read_to_end(&mut body)?;
    }
    Ok(Reply {
        status,
        headers,
        body,
        client,
    })
}

/// `GET path`; panics when there is no answer.
pub fn get(address: SocketAddr, path: &str) -> Reply {
    request(address, "GET", path, &[], None, Duration::from_secs(30))
        .unwrap_or_else(|error| panic!("GET {path}: no answer: {error}"))
}

/// `method path` with a JSON body; panics when there is no answer.
pub fn send_json(address: SocketAddr, method: &str, path: &str, body: &Value) -> Reply {
    send_raw_json(address, method, path, body.to_string().as_bytes())
}

/// `method path` with `body` as `application/json`, whatever it holds; panics when there is no
/// answer.
pub fn send_raw_json(address: SocketAddr, method: &str, path: &str, body: &[u8]) -> Reply {
    request(
        address,
        method,
        path,
        &[("Content-Type", "application/json")],
        Some(body),
        Duration::from_secs(90),
    )
    .unwrap_or_else(|error| panic!("{method} {path}: no answer: {error}"))
}

// ---------------------------------------------------------------- a fake chat provider

/// An OpenAI-compatible chat server on a port of its own. Each request is read whole, counted,
/// and then waits for [`FakeProvider::release`] (forever if it never comes) before it gets a
/// streamed reply, [`FakeProvider::REPLY`].
pub struct FakeProvider {
    /// `http://127.0.0.1:<port>/v1`: `VT_LLM_BASE_URL`, or a provider's `base_url`.
    pub base_url: String,
    released: Arc<(Mutex<bool>, Condvar)>,
    received: Arc<(Mutex<usize>, Condvar)>,
}

impl FakeProvider {
    pub const REPLY: &str = "Hello there!";

    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port for the fake provider");
        let address = listener.local_addr().expect("the fake provider's address");
        let released = Arc::new((Mutex::new(false), Condvar::new()));
        let received = Arc::new((Mutex::new(0), Condvar::new()));
        let (on_release, on_receive) = (Arc::clone(&released), Arc::clone(&received));
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (released, received) = (Arc::clone(&on_release), Arc::clone(&on_receive));
                thread::spawn(move || answer_when_released(stream, &released, &received));
            }
        });
        Self {
            base_url: format!("http://{address}/v1"),
            released,
            received,
        }
    }

    /// Whether `count` requests have arrived within `within`.
    pub fn wait_for_requests(&self, count: usize, within: Duration) -> bool {
        let (requests, arrived) = &*self.received;
        let guard = lock(requests);
        let (guard, _) = arrived
            .wait_timeout_while(guard, within, |seen| *seen < count)
            .unwrap_or_else(PoisonError::into_inner);
        *guard >= count
    }

    /// Every request waiting, and every later one, gets its reply.
    pub fn release(&self) {
        let (flag, changed) = &*self.released;
        *lock(flag) = true;
        changed.notify_all();
    }
}

fn answer_when_released(
    stream: TcpStream,
    released: &(Mutex<bool>, Condvar),
    received: &(Mutex<usize>, Condvar),
) {
    let Ok(writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let mut length = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0; length];
    if reader.read_exact(&mut body).is_err() {
        return;
    }
    {
        let (requests, arrived) = received;
        *lock(requests) += 1;
        arrived.notify_all();
    }
    {
        let (flag, changed) = released;
        let guard = lock(flag);
        let _released = changed
            .wait_while(guard, |released| !*released)
            .unwrap_or_else(PoisonError::into_inner);
    }
    let chunk = |text: &str| {
        let delta = serde_json::json!({"choices": [{"index": 0, "delta": {"content": text}}]});
        format!("data: {delta}\n\n")
    };
    let reply = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{}{}data: [DONE]\n\n",
        chunk("Hello"),
        chunk(" there!"),
    );
    let mut writer = writer;
    let _ = writer.write_all(reply.as_bytes());
    let _ = writer.flush();
}

// ---------------------------------------------------------------- the api in-process

/// The production wiring's settings with everything it writes in `dir` (`voice-tutor.db`,
/// `secret.key`, `notes`), on `127.0.0.1`, port 0 (the system picks one). No `VT_SECRET_KEY`, and
/// never the OS keyring.
pub fn settings_in(dir: &Path) -> Settings {
    Settings {
        host: "127.0.0.1".to_owned(),
        port: 0,
        database_url: format!("sqlite:///{}", dir.join("voice-tutor.db").display()),
        secret_key: None,
        secret_key_file: dir.join("secret.key"),
        keyring: false,
        notes_dir: dir.join("notes"),
        ..Settings::defaults()
    }
}

// ---------------------------------------------------------------- child roles

/// The variable naming the role a test binary run again plays.
const ROLE: &str = "LIFELINE_TEST_ROLE";
/// The variable naming the file a child records its steps in.
const RECORD: &str = "LIFELINE_TEST_RECORD";

/// The role this process plays when a test ran its own binary again ([`rerun`]); `None` in the
/// test itself.
pub fn child_role() -> Option<String> {
    std::env::var(ROLE).ok()
}

/// This test binary, run again for the one test `name`, as a child playing `role` that records
/// its steps in `record` ([`record`], [`steps`]).
pub fn rerun(name: &str, role: &str, record: &Path) -> Command {
    let mut command = Command::new(std::env::current_exe().expect("the test binary"));
    command
        .args([name, "--exact", "--test-threads", "1"])
        .env(ROLE, role)
        .env(RECORD, record)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

/// In a child: appends `step` to its record file.
pub fn record(step: &str) {
    let path = std::env::var_os(RECORD).expect("a child knows its record file");
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .expect("the record file opens");
    // One write per line: a child's threads record steps at the same moment.
    file.write_all(format!("{step}\n").as_bytes())
        .expect("the record file takes a step");
}

/// The steps recorded in `record` so far.
pub fn steps(record: &Path) -> Vec<String> {
    read_text(record).lines().map(str::to_owned).collect()
}

/// Waits until `record` holds `step`; panics if `child` exits first or `within` passes.
pub fn wait_for_step(child: &mut Child, record: &Path, step: &str, within: Duration) {
    let deadline = Instant::now() + within;
    while !steps(record).iter().any(|seen| seen == step) {
        if let Some(status) = child.try_wait().expect("the child's status") {
            panic!(
                "the child exited ({status}) before {step:?}; steps {:?}",
                steps(record)
            );
        }
        assert!(
            Instant::now() < deadline,
            "no {step:?} in {within:?}; steps {:?}",
            steps(record)
        );
        thread::sleep(Duration::from_millis(20));
    }
}

// ---------------------------------------------------------------- more exchanges

/// The `POST /v1/llm/test` body that asks the environment's provider (`VT_LLM_BASE_URL`).
pub const TEST_ENVIRONMENT: &[u8] = br#"{"provider_id": "environment", "model": "m"}"#;

/// Sends [`TEST_ENVIRONMENT`] on a thread; the channel gets its answer (or error) and when.
pub fn test_the_provider_in_the_background(
    address: SocketAddr,
) -> mpsc::Receiver<(io::Result<Reply>, Instant)> {
    test_in_the_background(address, TEST_ENVIRONMENT.to_vec())
}

/// `POST /v1/llm/test` for the saved provider `id`, model `m`, on a thread; the channel gets its
/// answer (or error) and when. In local mode the environment's provider is the router: a fake
/// provider is reached as a saved one ([`save_provider`]).
pub fn test_a_provider_in_the_background(
    address: SocketAddr,
    id: &str,
) -> mpsc::Receiver<(io::Result<Reply>, Instant)> {
    let body = serde_json::json!({"provider_id": id, "model": "m"});
    test_in_the_background(address, body.to_string().into_bytes())
}

fn test_in_the_background(
    address: SocketAddr,
    body: Vec<u8>,
) -> mpsc::Receiver<(io::Result<Reply>, Instant)> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let answer = request(
            address,
            "POST",
            "/v1/llm/test",
            &[("Content-Type", "application/json")],
            Some(&body),
            Duration::from_secs(90),
        );
        let _ = sender.send((answer, Instant::now()));
    });
    receiver
}

/// Saves an OpenAI-compatible provider named `name` at `base_url`, with no key
/// (`POST /v1/llm/providers`): its id.
///
/// # Panics
/// It is not saved.
pub fn save_provider(address: SocketAddr, name: &str, base_url: &str) -> String {
    let saved = send_json(
        address,
        "POST",
        "/v1/llm/providers",
        &serde_json::json!({"name": name, "kind": "openai_compatible", "base_url": base_url}),
    );
    assert_eq!(saved.status, 200, "{}", saved.text());
    let view = saved.json();
    view["providers"]
        .as_array()
        .and_then(|providers| providers.iter().find(|provider| provider["name"] == name))
        .and_then(|provider| provider["id"].as_str())
        .unwrap_or_else(|| panic!("no provider {name:?} in {view}"))
        .to_owned()
}

/// Gives each of `tasks` (`conversation`, `corrections`, `notes`, `material`) to the saved
/// provider `id`, model `m` (`PUT /v1/llm/tasks/{task}`).
///
/// # Panics
/// One is refused.
pub fn assign_tasks(address: SocketAddr, id: &str, tasks: &[&str]) {
    for task in tasks {
        let assigned = send_json(
            address,
            "PUT",
            &format!("/v1/llm/tasks/{task}"),
            &serde_json::json!({"provider_id": id, "model": "m"}),
        );
        assert_eq!(assigned.status, 200, "{task}: {}", assigned.text());
    }
}

/// Every chat task of a conversation: the reply, its corrections and the Notes pass after it.
pub const CONVERSATION_TASKS: [&str; 3] = ["conversation", "corrections", "notes"];

/// Sends `bytes` as they are on a connection of its own and reads until the server closes it:
/// the client's address and everything that came back.
pub fn raw_exchange(address: SocketAddr, bytes: &[u8]) -> (SocketAddr, Vec<u8>) {
    let mut stream =
        TcpStream::connect_timeout(&address, Duration::from_secs(5)).expect("a connection");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("a read timeout");
    let client = stream.local_addr().expect("the client's address");
    stream.write_all(bytes).expect("the request is sent");
    let mut answer = Vec::new();
    stream
        .read_to_end(&mut answer)
        .expect("the server closes the connection");
    (client, answer)
}

/// `child`'s status once it exits, if it does within `within`.
pub fn wait_child(child: &mut Child, within: Duration) -> Option<ExitStatus> {
    let mut status = None;
    wait_for(within, || {
        status = child.try_wait().expect("the child's status");
        status.is_some()
    });
    status
}
