//! The learning folder in the app's tests (milestone 3, Task 20): the notebook, its note-taker and
//! the library wired as `container.rs`'s `_notebook` wires them, the container that carries them,
//! a fake OpenAI-compatible chat server for the production wiring's real clients, and the session
//! notes as the tests read them back.
//!
//! - [`Learning`]: one gate, one `state.json` lock and one read cache, shared by the service, the
//!   note-taker and the library (Python's `_notebook` of `test_ws_api.py`). The note-taker is not
//!   running until [`Learning::start`], as Python's ran only where a test started it. Its gate is
//!   watched: [`Learning::held_back`] is set once it waited for an open conversation (Python's
//!   `WatchedGate`).
//! - [`container`]: the one place a test builds a `Container` (its fields as Task 19 made them).
//! - [`FakeLlm`]: Python's `FakeLlm` of `test_app.py`, on threads of its own (so a test process
//!   and the api's own runtime both reach it): an answer per call from its system prompt, or the
//!   call held until its client hangs up.
//! - [`notes`], [`front_matter`] and [`pending_note`]: session notes on disk.

#![allow(dead_code, reason = "each test target uses part of the support")]

use std::fmt::Write as _;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, FixedOffset, Local, TimeDelta, TimeZone as _};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use serde_json::{Value as Json, json};
use tokio::sync::watch;
use vt_api::adapters::local_folder::LocalFolderStore;
use vt_api::adapters::sql::database::Database;
use vt_api::adapters::sql::notebook_settings::SqlNotebookSettingsRepository;
use vt_api::container::Container;
use vt_api::domain::notebook::frontmatter::split_front_matter;
use vt_api::domain::notebook::paths::session_path;
use vt_api::domain::notebook::session::{SessionRecord, render_session_note};
use vt_api::ports::StorageError;
use vt_api::ports::notebook::{
    FolderStore, FolderStoreFactory, Homes, NotebookSettingsRepository, ProviderWait,
};
use vt_api::pydatetime::system_zone;
use vt_api::pyyaml::Value;
use vt_api::services::folder_cache::FolderCache;
use vt_api::services::learner::LearnerService;
use vt_api::services::library::{LibraryService, LibraryWorker};
use vt_api::services::llm::LlmService;
use vt_api::services::notebook::{NoteTaker, NotebookDeps, NotebookService, Running};
use vt_api::services::notebook_worker::{NotebookWorker, WorkerDeps};
use vt_api::services::provider_gate::ProviderGate;
use vt_api::services::speech::SpeechService;
use vt_api::teacher::prompts;
use vt_contracts::learner::CefrLevel;
use vt_contracts::ws::InputSource;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How the Notes pass's system prompt starts ("You take notes").
pub fn notes_prompt() -> &'static str {
    prompts::NOTES
        .split(" for an English learner")
        .next()
        .unwrap_or(prompts::NOTES)
}

/// In the corrections task's system prompt, never in the reply's.
pub const CORRECTION_MARKER: &str = "corrections as JSON";

// ---------------------------------------------------------------- the learning folder

/// Set once, from any thread; awaited or waited for.
#[derive(Clone)]
pub struct Flag(watch::Sender<bool>);

impl Default for Flag {
    fn default() -> Self {
        Self(watch::Sender::new(false))
    }
}

impl Flag {
    pub fn set(&self) {
        self.0.send_replace(true);
    }

    pub fn is_set(&self) -> bool {
        *self.0.borrow()
    }

    pub async fn wait(&self) {
        let mut set = self.0.subscribe();
        let _ = set.wait_for(|set| *set).await;
    }
}

/// The real gate behind the note-taker's `ProviderWait`, raising `held_back` when the note-taker
/// has to wait for an open conversation (Python's `WatchedGate`).
struct WatchedWait {
    gate: Arc<ProviderGate>,
    held_back: Flag,
}

#[async_trait]
impl ProviderWait for WatchedWait {
    fn busy(&self, provider_id: &str) -> bool {
        self.gate.busy(provider_id)
    }

    async fn wait_free(&self, provider_id: &str) {
        if self.gate.busy(provider_id) {
            self.held_back.set();
        }
        self.gate.wait_free(provider_id).await;
    }
}

/// The local folder, for every folder asked for.
pub fn local_folders() -> FolderStoreFactory {
    Arc::new(|root: &Path| -> Arc<dyn FolderStore> {
        Arc::new(LocalFolderStore::new(root.to_path_buf()))
    })
}

/// No home folder at all (`~` cannot be read).
struct NoHomes;

impl Homes for NoHomes {
    fn home(&self) -> Option<PathBuf> {
        None
    }

    fn user_home(&self, _name: &str) -> Option<PathBuf> {
        None
    }
}

/// The notebook, its note-taker and the library, as `container.rs` wires them.
pub struct Learning {
    pub notebook: Arc<NotebookService>,
    pub library: Arc<LibraryService>,
    pub worker: Arc<NotebookWorker>,
    /// The gate the service opens and closes for conversations and the note-taker waits on.
    pub gate: Arc<ProviderGate>,
    /// Set once the note-taker waited for an open conversation to release its provider.
    pub held_back: Flag,
    /// `VT_NOTES_DIR`: where conversations are saved until another folder is.
    pub notes_dir: PathBuf,
    running: Mutex<Option<Running>>,
}

impl Learning {
    /// `notebook.start()`: the recovery and the note-taker run until [`Learning::stop`] (or the
    /// learning folder is dropped).
    pub async fn start(&self) {
        let running = self.notebook.start().await;
        *lock(&self.running) = Some(running);
    }

    /// `notebook.close()`.
    pub async fn stop(&self) {
        self.notebook.close().await;
        lock(&self.running).take();
    }

    /// Waits until the note-taker has done everything queued, and what that queued.
    pub async fn drain(&self, within: Duration) {
        tokio::time::timeout(within, self.worker.drain())
            .await
            .unwrap_or_else(|_| panic!("the note-taker is idle within {within:?}"));
    }
}

/// The learning folder over `database` (the notebook settings), `llm` and `learner`, saving in
/// `notes_dir`, every folder through `folders`.
pub fn learning(
    database: &Arc<Database>,
    llm: Arc<LlmService>,
    learner: Arc<LearnerService>,
    notes_dir: &Path,
    folders: FolderStoreFactory,
) -> Learning {
    let repository: Arc<dyn NotebookSettingsRepository> =
        Arc::new(SqlNotebookSettingsRepository::new(Arc::clone(database)));
    let gate = Arc::new(ProviderGate::new());
    let held_back = Flag::default();
    let state_lock = Arc::new(tokio::sync::Mutex::new(()));
    let cache = Arc::new(FolderCache::new(system_zone()));
    let now: Arc<dyn Fn() -> DateTime<FixedOffset> + Send + Sync> =
        Arc::new(|| Local::now().fixed_offset());
    let ids = Arc::new(AtomicUsize::new(1));
    let switch = Arc::clone(&repository);
    let worker = NotebookWorker::new(WorkerDeps {
        llm,
        learner,
        folders: Arc::clone(&folders),
        gate: Arc::new(WatchedWait {
            gate: Arc::clone(&gate),
            held_back: held_back.clone(),
        }),
        auto_material: Arc::new(move || -> BoxFuture<'static, Result<bool, StorageError>> {
            let switch = Arc::clone(&switch);
            async move {
                Ok(switch
                    .load()
                    .await?
                    .is_some_and(|saved| saved.auto_material))
            }
            .boxed()
        }),
        now: Arc::clone(&now),
        new_id: {
            let ids = Arc::clone(&ids);
            Arc::new(move || format!("w{}", ids.fetch_add(1, Ordering::SeqCst)))
        },
        state_lock: Arc::clone(&state_lock),
        cache: Arc::clone(&cache),
    });
    let notebook = NotebookService::new(NotebookDeps {
        repository,
        folders,
        default_folder: notes_dir.to_path_buf(),
        worker: Arc::clone(&worker) as Arc<dyn NoteTaker>,
        gate: Arc::clone(&gate),
        now: Arc::clone(&now),
        new_id: Arc::new(move || format!("s{}", ids.fetch_add(1, Ordering::SeqCst))),
        state_lock,
        cache: Arc::clone(&cache),
        browser: None,
        homes: Arc::new(NoHomes),
        cwd: notes_dir.to_path_buf(),
    });
    let library = LibraryService::new(
        Arc::clone(&notebook),
        Arc::clone(&worker) as Arc<dyn LibraryWorker>,
        cache,
        now,
    );
    Learning {
        notebook,
        library,
        worker,
        gate,
        held_back,
        notes_dir: notes_dir.to_path_buf(),
        running: Mutex::new(None),
    }
}

/// The container of `llm`, `learner`, `speech` and the learning folder: the one place a test
/// builds one. Without local mode's services, as outside local mode.
pub fn container(
    llm: Arc<LlmService>,
    learner: Arc<LearnerService>,
    speech: Arc<SpeechService>,
    learning: &Learning,
) -> Container {
    Container {
        llm,
        learner,
        speech,
        gate: Arc::clone(&learning.gate),
        notebook: Arc::clone(&learning.notebook),
        library: Arc::clone(&learning.library),
        engines: None,
        system: None,
        setup: None,
        local_models: None,
        speech_check: None,
    }
}

// ---------------------------------------------------------------- session notes

/// A YAML value as JSON: scalars other than text, numbers, booleans and null as their text.
pub fn json_of(value: &Value) -> Json {
    match value {
        Value::Null => Json::Null,
        Value::Bool(flag) => json!(flag),
        Value::Int(digits) => digits
            .parse::<i64>()
            .map_or_else(|_| json!(digits), |number| json!(number)),
        Value::Str(text) => json!(text),
        Value::Seq(items) => Json::Array(items.iter().map(json_of).collect()),
        Value::Map(pairs) => Json::Object(
            pairs
                .iter()
                .map(|(key, value)| (key.py_str(), json_of(value)))
                .collect(),
        ),
        other => json!(other.py_str()),
    }
}

/// A note's front matter as JSON, and its body.
pub fn read_note(path: &Path) -> (Json, String) {
    let text =
        std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let (meta, body) =
        split_front_matter(&text).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let meta = Json::Object(
        meta.iter()
            .map(|(key, value)| (key.clone(), json_of(value)))
            .collect(),
    );
    (meta, body.to_owned())
}

/// A note's front matter as JSON (`_front_matter`).
pub fn front_matter(path: &Path) -> Json {
    read_note(path).0
}

/// The session notes in `folder/sessions`, oldest first: their paths.
pub fn note_paths(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder.join("sessions")) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "md"))
        .collect();
    paths.sort();
    paths
}

/// The session notes in `folder/sessions`, oldest first: their front matter and body (`_notes`).
pub fn notes(folder: &Path) -> Vec<(Json, String)> {
    note_paths(folder)
        .iter()
        .map(|path| read_note(path))
        .collect()
}

/// The session notes in `folder`, once there are `count` (polled; panics after `within`).
pub async fn notes_within(folder: &Path, count: usize, within: Duration) -> Vec<(Json, String)> {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        if note_paths(folder).len() >= count {
            return notes(folder);
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{} note(s) in {} after {within:?}, {count} expected",
            note_paths(folder).len(),
            folder.display()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// `datetime(2026, 12, 1, 15, 30, 12).astimezone()`.
pub fn local_start() -> DateTime<FixedOffset> {
    Local
        .with_ymd_and_hms(2026, 12, 1, 15, 30, 12)
        .earliest()
        .expect("a local time")
        .fixed_offset()
}

/// `_pending_note`: a conversation an earlier run saved but could not take notes on.
pub fn pending_note(notes_dir: &Path) -> PathBuf {
    let started = local_start();
    let mut record = SessionRecord::new(started, CefrLevel::B1, "Ollama · gemma".to_owned());
    record.learner("t1", "Yesterday I goed to an interview.", InputSource::Text);
    record.tutor("t1", "That sounds exciting! How did it go?", false);
    let path = notes_dir.join(session_path(started, &std::collections::HashSet::new()).as_str());
    std::fs::create_dir_all(path.parent().expect("sessions/")).expect("the sessions folder");
    std::fs::write(
        &path,
        render_session_note(&record, started + TimeDelta::minutes(20)),
    )
    .expect("the note");
    path
}

// ---------------------------------------------------------------- a fake chat provider

/// What [`FakeLlm`] does with one call, from its system prompt.
#[derive(Debug, Clone)]
pub enum Reply {
    /// Streamed, one SSE chunk per text.
    Texts(Vec<String>),
    /// Held until the client hangs up.
    Hold,
    /// Held until [`FakeLlm::release`], then streamed (or until the client hangs up).
    Later(Vec<String>),
}

type Replier = Arc<dyn Fn(&str) -> Reply + Send + Sync>;

#[derive(Default)]
struct Seen {
    /// The system prompt of every call, in order.
    asked: Vec<String>,
    held: usize,
    hung_up: usize,
    released: bool,
}

/// Python's `FakeLlm`: an OpenAI-compatible chat server on a local port, for the production
/// wiring's real HTTP clients (`VT_LLM_BASE_URL`), on threads of its own.
pub struct FakeLlm {
    /// `http://127.0.0.1:<port>/v1`.
    pub url: String,
    seen: Arc<(Mutex<Seen>, Condvar)>,
}

impl FakeLlm {
    pub fn start(reply: impl Fn(&str) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port for the fake provider");
        let address = listener.local_addr().expect("its address");
        let seen: Arc<(Mutex<Seen>, Condvar)> = Arc::default();
        let replier: Replier = Arc::new(reply);
        let shared = Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (seen, replier) = (Arc::clone(&shared), Arc::clone(&replier));
                std::thread::spawn(move || serve(stream, &seen, &replier));
            }
        });
        Self {
            url: format!("http://{address}/v1"),
            seen,
        }
    }

    fn seen(&self) -> MutexGuard<'_, Seen> {
        lock(&self.seen.0)
    }

    /// The system prompt of every call so far, in order.
    pub fn asked(&self) -> Vec<String> {
        self.seen().asked.clone()
    }

    /// How many calls asked with a system prompt starting like the Notes pass's.
    pub fn notes_calls(&self) -> usize {
        self.asked()
            .iter()
            .filter(|system| system.starts_with(notes_prompt()))
            .count()
    }

    /// Lets the held [`Reply::Later`] calls, and every later one, answer.
    pub fn release(&self) {
        self.seen().released = true;
        self.seen.1.notify_all();
    }

    /// Whether `count` calls were held within `within` (blocking).
    pub fn holds(&self, count: usize, within: Duration) -> bool {
        self.until(within, |seen| seen.held >= count)
    }

    /// Whether `count` held calls' clients hung up within `within` (blocking).
    pub fn hung_up(&self, count: usize, within: Duration) -> bool {
        self.until(within, |seen| seen.hung_up >= count)
    }

    /// Whether `count` calls were made within `within` (blocking).
    pub fn calls(&self, count: usize, within: Duration) -> bool {
        self.until(within, |seen| seen.asked.len() >= count)
    }

    fn until(&self, within: Duration, done: impl Fn(&Seen) -> bool) -> bool {
        let (seen, changed) = &*self.seen;
        let guard = lock(seen);
        let (guard, _) = changed
            .wait_timeout_while(guard, within, |seen| !done(seen))
            .unwrap_or_else(PoisonError::into_inner);
        done(&guard)
    }

    /// [`FakeLlm::holds`], from async code.
    pub async fn held_within(&self, count: usize, within: Duration) -> bool {
        self.polled(within, |fake| fake.seen().held >= count).await
    }

    /// [`FakeLlm::hung_up`], from async code.
    pub async fn hung_up_within(&self, count: usize, within: Duration) -> bool {
        self.polled(within, |fake| fake.seen().hung_up >= count)
            .await
    }

    async fn polled(&self, within: Duration, done: impl Fn(&Self) -> bool) -> bool {
        let deadline = tokio::time::Instant::now() + within;
        while !done(self) {
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        true
    }
}

/// One SSE stream of `texts` (Python's `_sse`).
fn sse(texts: &[String]) -> String {
    let mut body = String::new();
    for text in texts {
        let chunk = json!({
            "id": "c",
            "object": "chat.completion.chunk",
            "created": 0,
            "model": "m",
            "choices": [{"index": 0, "delta": {"content": text}, "finish_reason": null}],
        });
        let _ = write!(body, "data: {chunk}\n\n");
    }
    body + "data: [DONE]\n\n"
}

/// One call after another on a kept-alive connection.
fn serve(stream: TcpStream, seen: &(Mutex<Seen>, Condvar), replier: &Replier) {
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    loop {
        let mut length = 0;
        let mut started = false;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            let line = line.trim_end();
            if line.is_empty() {
                if started {
                    break;
                }
                continue;
            }
            started = true;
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
        let request: Json = serde_json::from_slice(&body).unwrap_or(Json::Null);
        let system = request["messages"][0]["content"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let (state, changed) = seen;
        lock(state).asked.push(system.clone());
        changed.notify_all();
        let texts = match replier(&system) {
            Reply::Texts(texts) => texts,
            Reply::Hold => {
                hold(&mut reader, seen);
                return;
            }
            Reply::Later(texts) => {
                lock(state).held += 1;
                changed.notify_all();
                let guard = lock(state);
                let _released = changed
                    .wait_while(guard, |state| !state.released)
                    .unwrap_or_else(PoisonError::into_inner);
                texts
            }
        };
        let payload = sse(&texts);
        let head = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n",
            payload.len()
        );
        if writer
            .write_all(head.as_bytes())
            .and_then(|()| writer.write_all(payload.as_bytes()))
            .and_then(|()| writer.flush())
            .is_err()
        {
            return;
        }
    }
}

/// Holds the call until its client hangs up.
fn hold(reader: &mut BufReader<TcpStream>, seen: &(Mutex<Seen>, Condvar)) {
    let (state, changed) = seen;
    lock(state).held += 1;
    changed.notify_all();
    let mut rest = [0_u8; 256];
    while matches!(reader.read(&mut rest), Ok(read) if read > 0) {}
    lock(state).hung_up += 1;
    changed.notify_all();
}

/// The Notes model's answer of `test_app.py`: a mistake, and a request the learner made in the
/// conversation.
pub const REQUESTED: &str = "phrasal verbs exercises";

pub fn notes_answer() -> String {
    json!({
        "title": "An interview",
        "summary": "Habló de una entrevista de trabajo.",
        "topic": "Job interview",
        "mistakes": [{
            "key": "past-simple-irregular",
            "label": "Pasado simple irregular",
            "examples": ["I goed → I went"],
        }],
        "vocabulary": [],
        "progress": {},
        "verdicts": [],
        "requests": [REQUESTED],
    })
    .to_string()
}

/// The correction of "Yesterday I goed to an interview." (`test_app.py`).
pub fn interview_correction() -> String {
    json!({
        "corrected": "Yesterday I went to an interview.",
        "items": [{
            "original": "goed",
            "suggestion": "went",
            "kind": "grammar",
            "explanation": "Pasado simple irregular.",
        }],
    })
    .to_string()
}

/// A local URL nothing listens on: a call there fails at once (`_closed_port_url`).
pub fn closed_port_url() -> String {
    let probe = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let port = probe.local_addr().expect("its address").port();
    drop(probe);
    format!("http://127.0.0.1:{port}/v1")
}
