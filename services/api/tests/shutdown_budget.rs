//! One deadline per shutdown (milestone 5, Task 2): `RunningApi::shutdown_by(deadline)` ends by
//! its deadline, everything included, so that the lifeline's shutdown fits the desktop app's 15 s
//! `STOP_GRACE` (`LIFELINE_SHUTDOWN`, 14 s, the runtime's own 1 s close after it) and a signal's
//! fits Docker's 20 s (`SIGNAL_SHUTDOWN`, 19 s).
//!
//! The api is `server::start_with`'s, in local mode, in this process, through `Overrides`:
//! - the engines: `wiring_support`'s `FakeLauncher` (the router an HTTP server of this process),
//!   wrapped so that the router's terminate and kill are recorded, and its terminate ignored when
//!   it is deaf ([`Watched`]); every engine healthy (`FakeProbe`), this computer `FakeSystem`;
//! - the models folder: `LayingOut`'s, whose downloads run until they are stopped
//!   ([`HeldDownloads`]): a local model's download, which the tail's local-models close stops;
//! - the learning folder: the local disk's, its session notes' writes held until the test opens
//!   them ([`NoteGate`]): a slow folder;
//! - the conversation's provider: a chat server on threads of its own that holds every correction
//!   until the api lets go of it ([`HeldCorrections`]), saved and given the conversation's tasks
//!   as the app does in local mode;
//! - the database: the real file, its write lock held by another connection where a test needs
//!   the database's close to wait.
//!
//! On a paused clock, kept from moving by itself (the runtime never parks: [`Spinner`]); the test
//! moves it [`STEP`] at a time while the shutdown runs ([`drive`]), and timestamps what it sees
//! at each step ([`Seen`]): every bound is on that clock, but the database's busy timeout, which
//! SQLite waits on the system's. Waits for the fakes are bounded in real time. The tests run one
//! at a time ([`SERIAL`]): the notes still being written are counted process-wide
//! (`notes_written`), and one test's held note would hold another's shutdown.
//!
//! What they pin, from the brief's "Produces":
//! - the conversations close within `min(now + GRACEFUL_SHUTDOWN, deadline)`
//!   (`conversations_keep_their_12_s`);
//! - the tail gets what is left: the notes of the conversations cut short first, then the
//!   notebook's, speech's, setup's and local models' close together; the engines are terminated
//!   as it begins (`the_tail_gets_what_is_left_notes_first`);
//! - the engines are killed at `STOP_GRACE_S` or at the deadline, whichever comes first
//!   (`engines_are_terminated_then_killed_by_the_deadline`);
//! - the database's close (`Resources`' drop) ends by the deadline too
//!   (`the_database_close_counts_inside_the_deadline`).

mod process_support;
mod support;
mod wiring_support;
mod ws_support;

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant as RealInstant};

use async_trait::async_trait;
use process_support::{CONVERSATION_TASKS, assign_tasks, save_provider, send_json};
use serde_json::json;
use tempfile::TempDir;
use tokio::sync::{oneshot, watch};
use tokio::time::Instant;
use vt_api::adapters::local_folder::LocalFolderStore;
use vt_api::config::Settings;
use vt_api::container::{Overrides, StartError};
use vt_api::domain::local_models::local_chat_entry;
use vt_api::domain::notebook::paths::RelPath;
use vt_api::domain::speech::SpeechSettingsError;
use vt_api::lifeline::LIFELINE_SHUTDOWN;
use vt_api::ports::engines::{EngineProcess, LaunchError, ProcessLauncher};
use vt_api::ports::notebook::{
    Entry, Expected, FileText, FolderError, FolderStore, FolderStoreFactory,
};
use vt_api::ports::speech::{DownloadFailure, ModelFiles};
use vt_api::realtime::session::CLOSE_GRACE;
use vt_api::server::{self, GRACEFUL_SHUTDOWN, RUNTIME_CLOSE, RunningApi};
use vt_api::services::engines::STOP_GRACE_S;
use vt_contracts::local::EngineName;
use vt_contracts::speech::DownloadProgress;
use wiring_support::{
    FakeLauncher, FakeProbe, FakeSystem, LayingOut, RouterState, local_settings, models_dir,
    nobody, notes_under,
};

/// The paused clock moves this much at a time; the bounds below allow one step.
const STEP: Duration = Duration::from_millis(100);

/// A guard against a hang, in real time.
const REAL_WAIT: Duration = Duration::from_secs(20);

/// How long a shutdown may run on the paused clock before the test gives up on it.
const VIRTUAL_LIMIT: Duration = Duration::from_secs(40);

/// SQLite's busy timeout (`database.rs`' `BUSY_TIMEOUT`, as Python's sqlite3 waited), on the
/// system's clock.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// In the corrections task's system prompt, never in the reply's.
const CORRECTION_MARKER: &str = "corrections as JSON";

/// One test at a time: see the module's documentation.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The lifeline's deadline from stdin's close, as `main` gives it: 14 s in all, the runtime's
/// own close after it.
fn lifeline_deadline() -> Duration {
    LIFELINE_SHUTDOWN.saturating_sub(RUNTIME_CLOSE)
}

/// How long a terminated engine gets before it is killed, at most.
fn stop_grace() -> Duration {
    Duration::from_secs_f64(STOP_GRACE_S)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------- the paused clock

/// Keeps the runtime busy, so the paused clock moves only when the test moves it: the runtime
/// never parks, and polls the sockets on each of its yields.
struct Spinner(tokio::task::JoinHandle<()>);

impl Spinner {
    fn start() -> Self {
        Self(tokio::spawn(async {
            loop {
                tokio::task::yield_now().await;
            }
        }))
    }
}

impl Drop for Spinner {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Lets every other task run for a while, the clock still.
async fn settle() {
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
}

/// Fires once `within` of real time has passed, whatever the paused clock does: a thread of its
/// own, which no runtime waits for.
fn real_timer(within: Duration) -> oneshot::Receiver<()> {
    let (fire, timer) = oneshot::channel();
    thread::spawn(move || {
        thread::sleep(within);
        let _ = fire.send(());
    });
    timer
}

/// `future`'s output, or a panic naming `what` after [`REAL_WAIT`] of real time.
async fn real_timeout<F: Future>(what: &str, future: F) -> F::Output {
    tokio::select! {
        output = future => output,
        _ = real_timer(REAL_WAIT) => panic!("{what}: not within {REAL_WAIT:?} of real time"),
    }
}

/// `work` on a thread of its own (a blocking call to the api, which serves on this runtime).
async fn off_the_runtime<T: Send + 'static>(
    what: &str,
    work: impl FnOnce() -> T + Send + 'static,
) -> T {
    let (done, result) = oneshot::channel();
    thread::spawn(move || {
        let _ = done.send(work());
    });
    real_timeout(what, result)
        .await
        .unwrap_or_else(|_| panic!("{what}: it panicked"))
}

/// Lets the api run, the clock still, until `condition` holds or [`REAL_WAIT`] of real time has
/// passed: whether it held.
async fn real_wait(mut condition: impl FnMut() -> bool) -> bool {
    let deadline = RealInstant::now() + REAL_WAIT;
    loop {
        if condition() {
            return true;
        }
        if RealInstant::now() >= deadline {
            return false;
        }
        settle().await;
    }
}

/// Lets the api run for `time` of real time, the clock still.
async fn real_pause(time: Duration) {
    let until = RealInstant::now() + time;
    while RealInstant::now() < until {
        settle().await;
    }
}

/// When each thing was first seen, on the paused clock, since the shutdown began.
#[derive(Debug, Default)]
struct Seen(BTreeMap<&'static str, Duration>);

impl Seen {
    fn mark(&mut self, what: &'static str, now: Duration, happened: bool) {
        if happened {
            self.0.entry(what).or_insert(now);
        }
    }

    fn get(&self, what: &str) -> Option<Duration> {
        self.0.get(what).copied()
    }

    fn at(&self, what: &str) -> Duration {
        self.get(what)
            .unwrap_or_else(|| panic!("never seen: {what}; seen {:?}", self.0))
    }
}

/// `api.shutdown_by(now + deadline)` on a task of its own, the paused clock moved [`STEP`] at a
/// time and the api let run between steps. `each` gets the time since the shutdown began at every
/// step, before the shutdown's end is looked for. The shutdown's result, and when its end was
/// seen.
async fn drive(
    api: RunningApi,
    deadline: Duration,
    mut each: impl FnMut(Duration),
) -> (Result<(), StartError>, Duration) {
    let began = Instant::now();
    let shutting_down = tokio::spawn(api.shutdown_by(began + deadline));
    loop {
        settle().await;
        let now = began.elapsed();
        each(now);
        if shutting_down.is_finished() {
            let shut = shutting_down.await.expect("the shutdown ran");
            return (shut, now);
        }
        assert!(
            now < VIRTUAL_LIMIT,
            "the shutdown still runs {now:?} on, its deadline {deadline:?}"
        );
        tokio::time::advance(STEP).await;
    }
}

// ---------------------------------------------------------------- the router, watched

/// What the router went through, on the paused clock.
#[derive(Default)]
struct RouterBook {
    terminated: Vec<Instant>,
    killed: Option<Instant>,
}

/// The fake launcher, its router's terminate and kill recorded; a deaf router ignores its
/// terminate, and runs on until it is killed.
struct Watched {
    launcher: Arc<FakeLauncher>,
    deaf: bool,
    book: Arc<Mutex<RouterBook>>,
}

#[async_trait]
impl ProcessLauncher for Watched {
    async fn start(
        &self,
        argv: &[std::ffi::OsString],
        log_file: &Path,
        env: &[(String, String)],
        cwd: Option<&Path>,
    ) -> Result<Arc<dyn EngineProcess>, LaunchError> {
        let process = self.launcher.start(argv, log_file, env, cwd).await?;
        let router = Path::new(&argv[0])
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("llama-server"));
        if !router {
            return Ok(process);
        }
        Ok(Arc::new(WatchedRouter {
            process,
            deaf: self.deaf,
            book: Arc::clone(&self.book),
        }))
    }
}

struct WatchedRouter {
    process: Arc<dyn EngineProcess>,
    deaf: bool,
    book: Arc<Mutex<RouterBook>>,
}

#[async_trait]
impl EngineProcess for WatchedRouter {
    fn pid(&self) -> u32 {
        self.process.pid()
    }

    async fn wait(&self) -> i64 {
        self.process.wait().await
    }

    fn terminate(&self) {
        lock(&self.book).terminated.push(Instant::now());
        if !self.deaf {
            self.process.terminate();
        }
    }

    fn kill(&self) {
        lock(&self.book).killed.get_or_insert_with(Instant::now);
        self.process.kill();
    }
}

// ---------------------------------------------------------------- a slow folder

/// The session notes' writes, held until [`NoteGate::open`]: a learning folder that answers
/// slowly. It works on any runtime: a note cut short is written on a thread of its own.
struct NoteGate {
    open: watch::Sender<bool>,
    written: AtomicUsize,
}

impl NoteGate {
    fn new(open: bool) -> Arc<Self> {
        Arc::new(Self {
            open: watch::Sender::new(open),
            written: AtomicUsize::new(0),
        })
    }

    fn open(&self) {
        self.open.send_replace(true);
    }

    /// The session notes written so far.
    fn written(&self) -> usize {
        self.written.load(Ordering::SeqCst)
    }

    /// The local disk's stores, their session notes held by this gate.
    fn factory(self: &Arc<Self>) -> FolderStoreFactory {
        let gate = Arc::clone(self);
        Arc::new(move |root: &Path| -> Arc<dyn FolderStore> {
            Arc::new(GatedStore {
                inner: LocalFolderStore::new(root.to_path_buf()),
                gate: Arc::clone(&gate),
            })
        })
    }
}

struct GatedStore {
    inner: LocalFolderStore,
    gate: Arc<NoteGate>,
}

#[async_trait]
impl FolderStore for GatedStore {
    fn root(&self) -> &Path {
        self.inner.root()
    }

    async fn ensure(&self) -> Result<(), FolderError> {
        self.inner.ensure().await
    }

    async fn read(&self, path: &RelPath) -> Result<Option<FileText>, FolderError> {
        self.inner.read(path).await
    }

    async fn write(&self, path: &RelPath, text: &str) -> Result<(), FolderError> {
        self.inner.write(path, text).await
    }

    async fn write_if_unchanged(
        &self,
        path: &RelPath,
        text: &str,
        expected: Expected,
    ) -> Result<bool, FolderError> {
        if !path.to_string().starts_with("sessions/") {
            return self.inner.write_if_unchanged(path, text, expected).await;
        }
        let mut open = self.gate.open.subscribe();
        let _ = open.wait_for(|open| *open).await;
        let written = self.inner.write_if_unchanged(path, text, expected).await;
        if matches!(written, Ok(true)) {
            self.gate.written.fetch_add(1, Ordering::SeqCst);
        }
        written
    }

    async fn list(
        &self,
        directory: &RelPath,
        recursive: bool,
    ) -> Result<Vec<RelPath>, FolderError> {
        self.inner.list(directory, recursive).await
    }

    async fn scan(&self, directory: &RelPath, recursive: bool) -> Result<Vec<Entry>, FolderError> {
        self.inner.scan(directory, recursive).await
    }

    async fn make_folder(&self, path: &RelPath) -> Result<(), FolderError> {
        self.inner.make_folder(path).await
    }

    async fn move_entry(&self, source: &RelPath, target: &RelPath) -> Result<(), FolderError> {
        self.inner.move_entry(source, target).await
    }

    async fn trash(&self, path: &RelPath) -> Result<RelPath, FolderError> {
        self.inner.trash(path).await
    }
}

// ---------------------------------------------------------------- a download in progress

/// Local mode's models folder (`LayingOut`'s), whose downloads run until they are stopped: the
/// download's future is dropped then, which [`HeldDownloads::stopped`] tells.
struct HeldDownloads {
    inner: LayingOut,
    started: AtomicUsize,
    stopped: Arc<AtomicBool>,
}

impl HeldDownloads {
    fn new(models_dir: &Path) -> Self {
        Self {
            inner: LayingOut::new(models_dir),
            started: AtomicUsize::new(0),
            stopped: Arc::default(),
        }
    }

    fn started(&self) -> usize {
        self.started.load(Ordering::SeqCst)
    }

    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }
}

/// Sets its flag when dropped: the download's future went.
struct Stopped(Arc<AtomicBool>);

impl Drop for Stopped {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[async_trait]
impl ModelFiles for HeldDownloads {
    fn progress(&self) -> Option<(String, DownloadProgress)> {
        self.inner.progress()
    }

    async fn download(&self, _model_id: &str) -> Result<(), DownloadFailure> {
        self.started.fetch_add(1, Ordering::SeqCst);
        let _stopped = Stopped(Arc::clone(&self.stopped));
        std::future::pending().await
    }

    async fn cancel(&self) {
        self.inner.cancel().await;
    }

    async fn delete(&self, model_id: &str) -> Result<(), SpeechSettingsError> {
        self.inner.delete(model_id).await
    }

    async fn incomplete(&self) -> BTreeSet<String> {
        self.inner.incomplete().await
    }

    async fn present(&self, model_ids: &[String]) -> BTreeSet<String> {
        self.inner.present(model_ids).await
    }

    async fn snapshot_path(&self, model_id: &str) -> Option<String> {
        self.inner.snapshot_path(model_id).await
    }

    async fn snapshot_dir(&self, model_id: &str) -> Option<String> {
        self.inner.snapshot_dir(model_id).await
    }

    fn cleanup(&self) {
        self.inner.cleanup();
    }
}

// ---------------------------------------------------------------- the conversation's provider

/// An OpenAI-compatible chat server on threads of its own: every chat answered at once with a
/// streamed reply ("Nice! What did you do?"), but a correction (a request whose prompt asks for
/// corrections as JSON), held until the api lets go of it.
struct HeldCorrections {
    /// `http://127.0.0.1:<port>/v1`.
    base_url: String,
    held: Arc<AtomicUsize>,
    let_go: Arc<AtomicUsize>,
}

impl HeldCorrections {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port for the provider");
        let address = listener.local_addr().expect("the provider's address");
        let held = Arc::new(AtomicUsize::new(0));
        let let_go = Arc::new(AtomicUsize::new(0));
        let (counted, ended) = (Arc::clone(&held), Arc::clone(&let_go));
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (counted, ended) = (Arc::clone(&counted), Arc::clone(&ended));
                thread::spawn(move || answer_or_hold(stream, &counted, &ended));
            }
        });
        Self {
            base_url: format!("http://{address}/v1"),
            held,
            let_go,
        }
    }

    /// The corrections that reached it.
    fn held(&self) -> usize {
        self.held.load(Ordering::SeqCst)
    }

    /// The corrections the api let go of.
    fn let_go(&self) -> usize {
        self.let_go.load(Ordering::SeqCst)
    }
}

/// A request's body, read whole after its head; `None` if the connection ends first.
fn read_request(reader: &mut BufReader<TcpStream>) -> Option<Vec<u8>> {
    let mut length = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return None;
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
    reader.read_exact(&mut body).ok()?;
    Some(body)
}

fn answer_or_hold(stream: TcpStream, held: &AtomicUsize, let_go: &AtomicUsize) {
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let Some(body) = read_request(&mut reader) else {
        return;
    };
    if String::from_utf8_lossy(&body).contains(CORRECTION_MARKER) {
        held.fetch_add(1, Ordering::SeqCst);
        let mut rest = [0_u8; 64];
        while matches!(reader.read(&mut rest), Ok(read) if read > 0) {}
        let_go.fetch_add(1, Ordering::SeqCst);
        return;
    }
    let chunk = |text: &str| {
        let delta = json!({"choices": [{"index": 0, "delta": {"content": text}}]});
        format!("data: {delta}\n\n")
    };
    let reply = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{}{}data: \
         [DONE]\n\n",
        chunk("Nice"),
        chunk("! What did you do?"),
    );
    let _ = writer.write_all(reply.as_bytes());
    let _ = writer.flush();
}

// ---------------------------------------------------------------- the api in local mode

/// The api in local mode on the fakes, and what they saw.
struct Local {
    _folder: TempDir,
    /// `VT_NOTES_DIR`.
    notes_dir: PathBuf,
    /// The settings database's file.
    database: PathBuf,
    launcher: Arc<FakeLauncher>,
    router: Arc<Mutex<RouterBook>>,
    notes: Arc<NoteGate>,
    downloads: Arc<HeldDownloads>,
}

impl Local {
    /// The api started, its router running (deaf to terminate if `deaf_router`), the session
    /// notes' writes open or held.
    async fn start(deaf_router: bool, notes_open: bool) -> (Self, RunningApi) {
        let folder = TempDir::new().expect("a temporary folder");
        let tmp = folder.path();
        let settings = Settings {
            host: "127.0.0.1".to_owned(),
            port: 0,
            ..local_settings(tmp, &nobody())
        };
        let router_state = Arc::new(RouterState::default());
        let launcher = Arc::new(FakeLauncher::default().with_router(&router_state));
        let router = Arc::new(Mutex::new(RouterBook::default()));
        let watched = Arc::new(Watched {
            launcher: Arc::clone(&launcher),
            deaf: deaf_router,
            book: Arc::clone(&router),
        });
        let notes = NoteGate::new(notes_open);
        let downloads = Arc::new(HeldDownloads::new(&models_dir(tmp)));
        let overrides = Overrides {
            launcher: Some(watched as Arc<dyn ProcessLauncher>),
            probe: Some(Arc::new(FakeProbe)),
            system: Some(Arc::new(FakeSystem::default())),
            files: Some(Arc::clone(&downloads) as Arc<dyn ModelFiles>),
            folders: Some(notes.factory()),
            ..Overrides::default()
        };
        let api = real_timeout("the api's start", server::start_with(settings, overrides))
            .await
            .unwrap_or_else(|error| panic!("the api does not start: {error}"));
        let local = Self {
            notes_dir: tmp.join("notes"),
            database: tmp.join("voice-tutor.db"),
            _folder: folder,
            launcher,
            router,
            notes,
            downloads,
        };
        // Local mode starts the router at once.
        assert!(
            real_wait(|| local.router_alive()).await,
            "the router never ran"
        );
        (local, api)
    }

    fn router_alive(&self) -> bool {
        self.launcher
            .processes()
            .iter()
            .any(|process| process.engine == EngineName::Router && process.alive())
    }

    /// When the router was terminated and killed, since `began`.
    fn router_since(&self, began: Instant) -> (Vec<Duration>, Option<Duration>) {
        let book = lock(&self.router);
        (
            book.terminated
                .iter()
                .map(|at| at.duration_since(began))
                .collect(),
            book.killed.map(|at| at.duration_since(began)),
        )
    }

    fn terminated(&self) -> bool {
        !lock(&self.router).terminated.is_empty()
    }

    /// A local model's download (Settings → Language model), running when this returns.
    async fn download(&self, address: SocketAddr) {
        let key = local_chat_entry("chat-medium")
            .expect("the medium tier")
            .key;
        let started = off_the_runtime("the download's start", move || {
            send_json(
                address,
                "POST",
                &format!("/v1/llm/local-models/{key}/download"),
                &json!({}),
            )
        })
        .await;
        assert!(
            started.status < 300,
            "{}: {}",
            started.status,
            started.text()
        );
        assert!(
            real_wait(|| self.downloads.started() >= 1).await,
            "the download never began"
        );
    }
}

/// A request of `method` with a JSON `body` on a connection of its own, its answer never read:
/// the connection stays open until dropped.
fn send_unread(
    address: SocketAddr,
    method: &str,
    target: &str,
    body: &serde_json::Value,
) -> TcpStream {
    let body = body.to_string();
    let mut stream = TcpStream::connect(address).expect("a connection to the api");
    write!(
        stream,
        "{method} {target} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Type: \
         application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .expect("the request is sent");
    stream
}

/// A conversation of one typed turn, open, its correction held at the provider (the learner's,
/// given the conversation's tasks): the provider and the client's socket.
async fn converse(address: SocketAddr) -> (HeldCorrections, ws_support::Socket) {
    let chat = HeldCorrections::start();
    let base_url = chat.base_url.clone();
    off_the_runtime("the provider's setup", move || {
        let id = save_provider(address, "Elsewhere", &base_url);
        assign_tasks(address, &id, &CONVERSATION_TASKS);
    })
    .await;
    let socket = real_timeout("the conversation's start", async {
        let mut socket = ws_support::open(&format!("ws://{address}/ws/session"), &[]).await;
        let ready = socket.start().await;
        assert_eq!(ready.tag(), "session.ready", "{ready:?}");
        socket.text_turn("I have went to the beach").await;
        socket
    })
    .await;
    assert!(
        real_wait(|| chat.held() >= 1).await,
        "the correction never reached the provider"
    );
    (chat, socket)
}

// ---------------------------------------------------------------- the tests

#[tokio::test(start_paused = true)]
async fn conversations_keep_their_12_s() {
    let _serial = SERIAL.lock().await;
    let _spinner = Spinner::start();

    // Under the lifeline's deadline (13 s), a conversation still closing at 11.5 s is not cut:
    // its correction gets its 10 s grace, its note (held by a slow folder until 11.5 s) is written
    // by its own close, and only then does the tail begin.
    let (local, api) = Local::start(false, false).await;
    let (chat, _socket) = converse(api.local_addr()).await;
    let released = GRACEFUL_SHUTDOWN.saturating_sub(Duration::from_millis(500));
    let mut seen = Seen::default();

    let (shut, took) = drive(api, lifeline_deadline(), |now| {
        if now >= released {
            local.notes.open();
        }
        seen.mark("the correction let go", now, chat.let_go() >= 1);
        seen.mark("the note written", now, local.notes.written() >= 1);
        seen.mark("the router terminated", now, local.terminated());
    })
    .await;

    assert!(shut.is_ok(), "{shut:?}");
    let let_go = seen.at("the correction let go");
    assert!(
        let_go >= CLOSE_GRACE.saturating_sub(STEP)
            && let_go <= CLOSE_GRACE + Duration::from_secs(1),
        "the correction was let go {let_go:?} into the shutdown, not at the end of its \
         {CLOSE_GRACE:?} grace"
    );
    let written = seen.at("the note written");
    assert!(
        written >= released && written < GRACEFUL_SHUTDOWN,
        "the note was written {written:?} in, released at {released:?}"
    );
    let terminated = seen.at("the router terminated");
    assert!(
        terminated >= written,
        "the tail began {terminated:?} in, before the conversation's note ({written:?}): the \
         conversation was cut short of its {GRACEFUL_SHUTDOWN:?}"
    );
    assert!(
        took <= lifeline_deadline() + STEP,
        "the shutdown took {took:?}, its deadline {:?}",
        lifeline_deadline()
    );
    assert_eq!(notes_under(&local.notes_dir).len(), 1, "one note");

    // A deadline sooner than 12 s ends the conversations at it: the correction is let go then,
    // not at the end of its grace, and the shutdown ends by the deadline. (Whether the note of a
    // conversation cut short at the deadline is still written is not pinned: no time is left
    // for it.)
    let (_local, api) = Local::start(false, true).await;
    let (chat, _socket) = converse(api.local_addr()).await;
    let deadline = Duration::from_secs(6);
    let mut seen = Seen::default();

    let (shut, took) = drive(api, deadline, |now| {
        seen.mark("the correction let go", now, chat.let_go() >= 1);
    })
    .await;

    assert!(shut.is_ok(), "{shut:?}");
    let let_go = seen.get("the correction let go").unwrap_or(took);
    assert!(
        let_go <= deadline + Duration::from_secs(1),
        "the correction was let go {let_go:?} into the shutdown: the conversation kept its \
         {CLOSE_GRACE:?} grace past a {deadline:?} deadline"
    );
    assert!(
        took <= deadline + STEP,
        "the shutdown took {took:?}, its deadline {deadline:?}"
    );
    assert!(
        real_wait(|| chat.let_go() >= 1).await,
        "the correction is still held after the shutdown"
    );
}

#[tokio::test(start_paused = true)]
async fn the_tail_gets_what_is_left_notes_first() {
    let _serial = SERIAL.lock().await;
    let _spinner = Spinner::start();

    // A local model downloading, and a conversation whose note a slow folder holds past the
    // conversations' 12 s: the conversation is cut short at 12 s, and its note is let through
    // half a second later, within the lifeline's deadline (13 s). The tail waits for the note
    // before the closes (the download is stopped after it); the engines are terminated as the
    // tail begins, without waiting for it.
    let (local, api) = Local::start(false, false).await;
    let address = api.local_addr();
    local.download(address).await;
    let (chat, _socket) = converse(address).await;
    let released = GRACEFUL_SHUTDOWN + Duration::from_millis(500);
    let mut seen = Seen::default();

    let (shut, took) = drive(api, lifeline_deadline(), |now| {
        if now >= released {
            local.notes.open();
        }
        seen.mark("the correction let go", now, chat.let_go() >= 1);
        seen.mark("the note written", now, local.notes.written() >= 1);
        seen.mark("the download stopped", now, local.downloads.stopped());
        seen.mark("the router terminated", now, local.terminated());
    })
    .await;

    assert!(shut.is_ok(), "{shut:?}");
    let written = seen.at("the note written");
    let stopped = seen.at("the download stopped");
    assert!(
        stopped >= written,
        "the download was stopped {stopped:?} into the shutdown, before the note of the \
         conversation cut short was written ({written:?}): the closes did not wait for the notes"
    );
    assert!(
        written >= released,
        "the note was written {written:?} in, before its release at {released:?}"
    );
    let terminated = seen.at("the router terminated");
    assert!(
        terminated >= GRACEFUL_SHUTDOWN.saturating_sub(STEP) && terminated < written,
        "the router was terminated {terminated:?} in: not as the tail began \
         ({GRACEFUL_SHUTDOWN:?}), beside the notes (the note at {written:?})"
    );
    assert!(
        took <= lifeline_deadline() + STEP,
        "the shutdown took {took:?}, its deadline {:?}",
        lifeline_deadline()
    );
    assert_eq!(notes_under(&local.notes_dir).len(), 1, "one note");
}

#[tokio::test(start_paused = true)]
async fn engines_are_terminated_then_killed_by_the_deadline() {
    let _serial = SERIAL.lock().await;
    let _spinner = Spinner::start();

    // A router deaf to terminate, nothing else open: the tail begins at once. With a deadline
    // sooner than the router's grace, it is killed at the deadline, and the shutdown ends by it.
    let (local, api) = Local::start(true, true).await;
    let deadline = Duration::from_secs(3);
    let began = Instant::now();

    let (shut, took) = drive(api, deadline, |_| {}).await;

    assert!(shut.is_ok(), "{shut:?}");
    let (terminated, killed) = local.router_since(began);
    assert_eq!(
        terminated.len(),
        1,
        "terminated {terminated:?}: once, as the tail began"
    );
    assert!(
        terminated[0] <= STEP,
        "terminated {:?} in, with nothing to wait for",
        terminated[0]
    );
    let killed = killed.expect("the deaf router was never killed");
    assert!(
        killed >= deadline.saturating_sub(STEP) && killed <= deadline + STEP,
        "killed {killed:?} in, its deadline {deadline:?} (its grace {:?})",
        stop_grace()
    );
    assert!(
        took <= deadline + STEP,
        "the shutdown took {took:?}, its deadline {deadline:?}"
    );
    assert!(
        real_wait(|| !local.router_alive()).await,
        "the router still runs"
    );

    // With the lifeline's deadline, later than the router's grace: killed at the end of its grace.
    let (local, api) = Local::start(true, true).await;
    let began = Instant::now();

    let (shut, took) = drive(api, lifeline_deadline(), |_| {}).await;

    assert!(shut.is_ok(), "{shut:?}");
    let (terminated, killed) = local.router_since(began);
    assert_eq!(terminated.len(), 1, "terminated {terminated:?}");
    let killed = killed.expect("the deaf router was never killed");
    let grace = killed.saturating_sub(terminated[0]);
    assert!(
        grace >= stop_grace().saturating_sub(STEP) && grace <= stop_grace() + STEP,
        "killed {grace:?} after its terminate, its grace {:?}",
        stop_grace()
    );
    assert!(
        took <= stop_grace() + Duration::from_secs(1),
        "the shutdown took {took:?}, with nothing to wait for but the router's grace"
    );
    assert!(
        real_wait(|| !local.router_alive()).await,
        "the router still runs"
    );
}

#[tokio::test(start_paused = true)]
async fn the_database_close_counts_inside_the_deadline() {
    let _serial = SERIAL.lock().await;
    let _spinner = Spinner::start();

    // Another program holds the settings database's write lock, and a save of the learner's
    // profile waits on it, holding the api's one connection for up to SQLite's 5 s busy timeout
    // (on the system's clock). The shutdown cancels the save at its deadline (2 s); the
    // database's close, which waits for the operation in progress, must end by the deadline too,
    // not when the busy timeout runs out.
    let (local, api) = Local::start(false, true).await;
    let address = api.local_addr();
    let holder = rusqlite::Connection::open(&local.database).expect("another connection");
    holder
        .execute_batch("BEGIN IMMEDIATE")
        .expect("the database's write lock");
    let save = send_unread(
        address,
        "PUT",
        "/v1/learner",
        &json!({"level": "B2", "explanations": "english"}),
    );
    let waiting_since = RealInstant::now();
    // Its write waits on the lock by now.
    real_pause(Duration::from_millis(500)).await;
    let deadline = Duration::from_secs(2);

    let (shut, took) = drive(api, deadline, |_| {}).await;
    let real = waiting_since.elapsed();

    assert!(
        real < BUSY_TIMEOUT.saturating_sub(Duration::from_secs(2)),
        "the shutdown ended {real:?} after the save began waiting on the database's lock: the \
         database's close waited out SQLite's {BUSY_TIMEOUT:?} busy timeout, past the {deadline:?} \
         deadline"
    );
    assert!(shut.is_ok(), "{shut:?}");
    assert!(
        took <= deadline + STEP,
        "the shutdown took {took:?}, its deadline {deadline:?}"
    );
    drop((save, holder));
}
