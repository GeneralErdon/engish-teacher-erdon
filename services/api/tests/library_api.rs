//! `/v1/library` end to end, translating `tests/integration/test_library_api.py` (spec: "API",
//! "The tree", "Security"; plan: Task 4's routes table and Review Focus 3): the app on a real port
//! over the learning folder as `build_container` wires it (`http_support::learning`: one read
//! cache, the library service sharing the note-taker's `state.json` lock), on a temporary folder
//! whose `notes/` stands for `VT_NOTES_DIR` (not created beforehand), the settings in the real SQL
//! store.
//!
//! The note-taker runs as the api runs it (`NotebookService::start`). Its chat provider is a local
//! port nothing listens on, so a check it is handed fails at once and nothing leaves the machine.
//!
//! Every JSON answer is checked against the committed `OpenAPI` document when the app is dropped.
//! The answers the document does not describe on purpose (the races' 404 and 409) are sent
//! unrecorded.
//!
//! Python's behaviour pinned here that its tests leave out, checked by running Python 3.14.10:
//! - the exact answers: each refusal's `detail` (Linux's system reasons where the system gives
//!   one), validation problems as `{"loc", "msg", "type"}` without the input, a link leading out
//!   that is renamed or trashed as a 404 (the library does not see it), and the front matter's
//!   `NaN` and infinities as `null`;
//! - the queries as Starlette reads them: a missing `path` or `q` (or one in another case) is a
//!   422 at `["query", <name>]`; `path=` and a bare `path` are `""` ("The path is empty."), a
//!   blank `q` finds nothing; the last value wins; the name is decoded too; `+` is a space and
//!   `%2B` a plus; `%XX` is UTF-8 and a bad byte U+FFFD; empty pairs are skipped and `;` is no
//!   separator;
//! - a settings database that fails is a bare 500 on every route;
//! - (ruling) `Folder(Exists)` and `Folder(Missing)` reaching a route are 409 and 404, with the
//!   error's text, where Python answered 500.
//!
//! The plan adds `a_folder_moved_into_itself_is_422`.

mod http_support;
mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};

use chrono::{DateTime, FixedOffset, Local, TimeDelta, TimeZone as _};
use http_support::{
    GivenHome, LearningSetup, NATIVE_LANGUAGE, OPENAPI, RacingStore, Reply, TestApp,
    broken_container, container_with, learner_environment, learning, local_disk, quiet_speech,
    serve_on, spawn_app, test_master_key,
};
use serde_json::{Value, json};
use support::{MemoryLearnerRepository, MemorySpeechRepository, sequential_ids};
use tempfile::TempDir;
use vt_api::adapters::chat_factory::HttpChatModelFactory;
use vt_api::adapters::http_client;
use vt_api::adapters::sql::database::{Database, open_database};
use vt_api::adapters::sql::llm_config::SqlLlmConfigRepository;
use vt_api::adapters::sql::notebook_settings::SqlNotebookSettingsRepository;
use vt_api::app::router;
use vt_api::config::Settings;
use vt_api::domain::library::paths::PROTECTED_REASON;
use vt_api::domain::llm::environment_config;
use vt_api::domain::notebook::exercises::{ExerciseItem, ExerciseSet, append_set};
use vt_api::domain::notebook::paths::RelPath;
use vt_api::domain::notebook::state::{NotebookState, dump_state, parse_state};
use vt_api::ports::notebook::{FolderError, FolderStoreFactory};
use vt_api::secret::Secret;
use vt_api::services::learner::LearnerService;
use vt_api::services::llm::{LlmDeps, LlmService};
use vt_api::services::notebook::Running;
use vt_api::services::notebook_worker::NotebookWorker;
use vt_api::services::provider_gate::ProviderGate;
use vt_contracts::library::{
    Dashboard, EntryKind, ExerciseStats, LibraryConflict, LibraryFile, LibraryTree, NoteKind,
    Protection, SearchResults, Verdict,
};
use vt_contracts::llm::ProviderKind;

/// Long enough never to fire on a working note-taker; a broken one fails instead of hanging.
const TIMEOUT: Duration = Duration::from_secs(30);

const STATE: &str = ".tutor/state.json";
const EXERCISES: &str = "exercises/past-simple-irregular.md";
const RENAME_KEEPS_FOLDER: &str = "Rename keeps an entry in its folder.";
#[cfg(unix)]
const CANNOT_READ: &str = "The learning folder could not be read: Permission denied.";
#[cfg(unix)]
const CANNOT_WRITE: &str = "The learning folder could not be written: Permission denied.";

fn protected() -> Protection {
    Protection {
        rename: Some(PROTECTED_REASON.to_owned()),
        delete: Some(PROTECTED_REASON.to_owned()),
    }
}

fn free() -> Protection {
    Protection {
        rename: None,
        delete: None,
    }
}

/// A line of a learner's note: accented, so folding has work to do.
const PROSE: &str = "La guía de entrevistas: practicá el pasado simple. Ayer fui al cine y comí \
                     pochoclo. Yesterday I went to the cinema and ate popcorn.\n";
/// A big library: 120 notes of 8 KB, about a million characters (the final review measured 1 s
/// for 365 notes in Python). A search over it takes far longer than a tick.
const BIG_NOTES: usize = 120;
const BIG_NOTE_CHARS: usize = 8_000;
/// As in a real library, few notes hold the word searched for: one in 20.
const HOLDING_EVERY: usize = 20;
/// How often a request beside the search is sent.
const TICK: Duration = Duration::from_millis(5);
/// How long that request may wait for its answer while a search runs. It may wait longer on a
/// machine so busy that the search itself took over 4 times as long (see the test).
const HELD_MAX: Duration = Duration::from_millis(100);

// ---------------------------------------------------------------- the api

/// A local URL nothing listens on: a provider call there fails at once, and nothing leaves.
fn closed_port_url() -> String {
    let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
    let port = probe.local_addr().expect("its address").port();
    format!("http://127.0.0.1:{port}/v1")
}

/// The api over the learning folder, with the note-taker running.
struct LibraryApi {
    app: TestApp,
    worker: Arc<NotebookWorker>,
    /// `VT_NOTES_DIR`: the folder in use. Not created beforehand.
    folder: PathBuf,
    _running: Running,
    _database: Arc<Database>,
    /// Python's `tmp_path`.
    tmp: TempDir,
}

impl LibraryApi {
    async fn new() -> Self {
        Self::built(TempDir::new().expect("a temporary folder"), 2, local_disk()).await
    }

    /// The api in `tmp` (`tmp/notes` is `VT_NOTES_DIR`), served on `workers` worker threads, its
    /// folders made by `folders`.
    async fn built(tmp: TempDir, workers: usize, folders: FolderStoreFactory) -> Self {
        let url = format!("sqlite:///{}", tmp.path().join("voice-tutor.db").display());
        let database = open_database(&url, &test_master_key()).expect("a fresh database");
        let llm = Arc::new(LlmService::new(LlmDeps {
            repository: Arc::new(SqlLlmConfigRepository::new(Arc::clone(&database))),
            chat_models: Arc::new(HttpChatModelFactory::new(http_client::client(false), None)),
            environment: environment_config(
                ProviderKind::OpenaiCompatible,
                &closed_port_url(),
                "m",
                Secret::default(),
                None,
            ),
            new_id: sequential_ids(),
            warm_up: None,
        }));
        let learner = Arc::new(LearnerService::new(
            MemoryLearnerRepository::new(),
            learner_environment(),
            NATIVE_LANGUAGE.to_owned(),
        ));
        let gate = Arc::new(ProviderGate::new());
        let folder = tmp.path().join("notes");
        let learning = learning(
            &llm,
            &learner,
            &gate,
            LearningSetup {
                notes_dir: folder.clone(),
                settings: Arc::new(SqlNotebookSettingsRepository::new(Arc::clone(&database))),
                browser: None,
                // Never the developer's own.
                homes: Arc::new(GivenHome(Some(tmp.path().join("home")))),
                cwd: tmp.path().to_path_buf(),
                keep: None,
                folders,
            },
        );
        let container = container_with(
            llm,
            learner,
            quiet_speech(MemorySpeechRepository::new()),
            gate,
            &learning,
        );
        let app = serve_on(
            router(&Settings::defaults(), Arc::new(container), None),
            workers,
        );
        let running = learning.notebook.start().await;
        Self {
            app,
            worker: learning.worker,
            folder,
            _running: running,
            _database: database,
            tmp,
        }
    }

    fn tmp(&self) -> &Path {
        self.tmp.path()
    }

    async fn drain(&self) {
        tokio::time::timeout(TIMEOUT, self.worker.drain())
            .await
            .unwrap_or_else(|_| panic!("the note-taker is idle within {TIMEOUT:?}"));
    }

    async fn get_file(&self, path: &str) -> Reply {
        self.app
            .get(&format!("/v1/library/file?path={}", query(path)))
            .await
    }

    async fn put_file(&self, path: &str, text: &str, version: Option<&str>) -> Reply {
        self.app
            .put(
                "/v1/library/file",
                &json!({"path": path, "text": text, "version": version}),
            )
            .await
    }

    async fn move_entry(&self, source: &str, target: &str) -> Reply {
        self.app
            .post(
                "/v1/library/move",
                &json!({"source": source, "target": target}),
            )
            .await
    }

    async fn delete(&self, path: &str) -> Reply {
        self.app
            .delete(&format!("/v1/library/entries?path={}", query(path)))
            .await
    }

    async fn search(&self, text: &str) -> Reply {
        self.app
            .get(&format!("/v1/library/search?q={}", query(text)))
            .await
    }

    async fn tree(&self) -> LibraryTree {
        let reply = self.app.get("/v1/library/tree").await;
        assert_eq!(reply.status, 200, "{}", reply.text());
        reply.parse()
    }
}

// ---------------------------------------------------------------- helpers

fn put(folder: &Path, path: &str, text: &str) -> PathBuf {
    let target = folder.join(path);
    fs::create_dir_all(target.parent().expect("a parent")).expect("the folders");
    fs::write(&target, text).expect("written");
    target
}

fn text(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn file(reply: &Reply, status: u16) -> LibraryFile {
    assert_eq!(reply.status, status, "{}", reply.text());
    reply.parse()
}

/// The `detail` of a `{"detail": "..."}` answer.
fn problem(reply: &Reply, status: u16) -> String {
    assert_eq!(reply.status, status, "{}", reply.text());
    let body = reply.json();
    let keys: Vec<&String> = body.as_object().expect("an object").keys().collect();
    assert_eq!(keys, ["detail"], "{body}");
    let detail = body["detail"].as_str().expect("a text detail").to_owned();
    assert_ne!(detail, "");
    detail
}

/// A malformed request: 422 with where and why, as a list.
fn validation(reply: &Reply) -> Vec<Value> {
    assert_eq!(reply.status, 422, "{}", reply.text());
    let issues = reply.json()["detail"]
        .as_array()
        .expect("a list of issues")
        .clone();
    assert_ne!(issues.len(), 0);
    issues
}

fn issue(loc: &[&str], msg: &str, kind: &str) -> Value {
    json!({"loc": loc, "msg": msg, "type": kind})
}

/// `value` as httpx's `params=` writes it in a query (`+` for a space).
fn query(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

/// Python's `quote(value, safe="")`: every byte but `A-Za-z0-9_.-~` as `%XX`.
fn quote(value: &str) -> String {
    value
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"_.-~".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

/// The aware local time `started` as Python's `isoformat()` writes it.
fn isoformat(time: DateTime<FixedOffset>) -> String {
    time.format("%Y-%m-%dT%H:%M:%S%:z").to_string()
}

/// Today at 00:01, local time.
fn this_morning() -> DateTime<FixedOffset> {
    let morning = Local::now()
        .date_naive()
        .and_hms_opt(0, 1, 0)
        .expect("a time");
    Local
        .from_local_datetime(&morning)
        .earliest()
        .expect("a local time")
        .fixed_offset()
}

fn session(started: DateTime<FixedOffset>, minutes: i64, title: &str) -> String {
    format!(
        "---\n\
         type: session\n\
         started: '{}'\n\
         ended: '{}'\n\
         level: B1\n\
         notes: done\n\
         notes_attempts: 0\n\
         title: {title}\n\
         mistakes:\n\
         - key: past-simple-irregular\n  \
         label: Irregular past simple\n  \
         examples: []\n\
         ---\n\n## Conversation\n\n**You:** Yesterday I goed to an interview.\n",
        isoformat(started),
        isoformat(started + TimeDelta::minutes(minutes)),
    )
}

/// The agent's exercise file and its records; item 1 answered exactly ("Went"), item 2 answered
/// wrong ("maked"), the rest blank.
fn exercises(folder: &Path) -> PathBuf {
    let set = ExerciseSet {
        title: "Irregular past simple".to_owned(),
        items: [
            ("Yesterday I ____ to the cinema.", "went"),
            ("She ____ a cake last week.", "made"),
            ("We ____ the film twice.", "saw"),
            ("They ____ home late.", "came"),
            ("He ____ his keys.", "lost"),
        ]
        .into_iter()
        .map(|(prompt, answer)| ExerciseItem {
            prompt: prompt.to_owned(),
            answers: vec![answer.to_owned()],
            hint: None,
        })
        .collect(),
    };
    let (written, records) = append_set(
        None,
        "past-simple-irregular",
        &set,
        1,
        Local::now().date_naive(),
    );
    let written = written
        .replace(
            "1. Yesterday I ____ to the cinema.",
            "1. Yesterday I Went to the cinema.",
        )
        .replace(
            "2. She ____ a cake last week.",
            "2. She maked a cake last week.",
        );
    put(
        folder,
        STATE,
        &dump_state(&NotebookState {
            items: records,
            ..NotebookState::default()
        }),
    );
    put(folder, EXERCISES, &written)
}

/// Every file under `folder` (links to files read through, linked folders not walked), by `/`
/// path, with its text.
fn snapshot(folder: &Path) -> BTreeMap<String, String> {
    fn walk(base: &Path, folder: &Path, found: &mut BTreeMap<String, String>) {
        let Ok(entries) = fs::read_dir(folder) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                walk(base, &path, found);
            } else if path.is_file() {
                let relative = path
                    .strip_prefix(base)
                    .expect("inside")
                    .components()
                    .map(|part| part.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                found.insert(relative, text(&path));
            }
        }
    }
    let mut found = BTreeMap::new();
    walk(folder, folder, &mut found);
    found
}

fn mtime_ns(path: &Path) -> u128 {
    fs::metadata(path)
        .expect("the file")
        .modified()
        .expect("a modification time")
        .duration_since(UNIX_EPOCH)
        .expect("after 1970")
        .as_nanos()
}

#[cfg(unix)]
fn link(target: &Path, at: &Path) {
    std::os::unix::fs::symlink(target, at).expect("a link");
}

// ---------------------------------------------------------------- permissions

/// `path` with `mode` until dropped, then its mode before (Python's `_mode`).
#[cfg(unix)]
struct Mode {
    path: PathBuf,
    before: u32,
}

#[cfg(unix)]
impl Mode {
    fn set(path: &Path, mode: u32) -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        let before = fs::metadata(path).expect("the entry").permissions().mode();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod");
        Self {
            path: path.to_path_buf(),
            before,
        }
    }
}

#[cfg(unix)]
impl Drop for Mode {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(self.before));
    }
}

/// Whether permissions stop this process (they do not stop root: Python's `_NOT_AS_ROOT`).
#[cfg(unix)]
fn permissions_apply() -> bool {
    let probe = TempDir::new().expect("a temporary folder");
    let locked = probe.path().join("locked");
    fs::create_dir(&locked).expect("made");
    let applies = {
        let _mode = Mode::set(&locked, 0o000);
        fs::read_dir(&locked).is_err()
    };
    if !applies {
        eprintln!("skipped: permissions do not apply to this user (root)");
    }
    applies
}

// ---------------------------------------------------------------- GET /v1/library/tree

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_tree() {
    let api = LibraryApi::new().await;
    put(&api.folder, "sessions/2026-12-01-1530.md", "# Session\n");
    put(&api.folder, "progress.md", "---\ntype: progress\n---\n");
    put(&api.folder, "notes/a.md", "# A\n");
    put(&api.folder, "notes/b.txt", "not a note");
    put(&api.folder, "data.json", "{}");
    put(&api.folder, STATE, &dump_state(&NotebookState::default()));
    put(&api.folder, ".trash/old.md", "# Old\n");

    let tree = api.tree().await;

    let entries: BTreeMap<String, (EntryKind, Protection)> = tree
        .entries
        .into_iter()
        .map(|entry| (entry.path, (entry.kind, entry.protection)))
        .collect();
    let expected: BTreeMap<String, (EntryKind, Protection)> = [
        ("sessions", (EntryKind::Folder, protected())),
        ("sessions/2026-12-01-1530.md", (EntryKind::File, free())),
        ("progress.md", (EntryKind::File, protected())),
        ("notes", (EntryKind::Folder, free())),
        ("notes/a.md", (EntryKind::File, free())),
    ]
    .into_iter()
    .map(|(path, entry)| (path.to_owned(), entry))
    .collect();
    assert_eq!(entries, expected);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_tree_of_a_folder_that_does_not_exist_yet() {
    let api = LibraryApi::new().await;

    let response = api.app.get("/v1/library/tree").await;

    assert_eq!(response.status_and_json(), (200, json!({"entries": []})));
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_tree_of_a_folder_that_cannot_be_read_is_422() {
    if !permissions_apply() {
        return;
    }
    let api = LibraryApi::new().await;
    put(&api.folder, "notes/a.md", "# A\n");

    let response = {
        let _mode = Mode::set(&api.folder, 0o000);
        api.app.get("/v1/library/tree").await
    };

    assert_eq!(problem(&response, 422), CANNOT_READ);
}

// ---------------------------------------------------------------- GET /v1/library/file

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_file() {
    let api = LibraryApi::new().await;
    let note = put(
        &api.folder,
        "notes/a.md",
        "---\ntitle: Ideas\ncreated: 2026-12-01\n---\nText.\n",
    );

    let view = file(&api.get_file("notes/a.md").await, 200);

    let size = fs::metadata(&note).expect("the note").len();
    assert_eq!(view.path, "notes/a.md");
    assert_eq!(view.text, text(&note));
    assert_eq!(view.version, format!("{}-{size}", mtime_ns(&note)));
    assert_eq!((view.title.as_str(), view.kind), ("Ideas", NoteKind::Note));
    assert_eq!(
        Value::from(view.properties.expect("properties")),
        json!({"title": "Ideas", "created": "2026-12-01"})
    );
    assert_eq!(view.protection, free());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_file_that_does_not_exist_is_404() {
    let api = LibraryApi::new().await;
    put(&api.folder, "notes/a.md", "# A\n");

    let response = api.get_file("notes/missing.md").await;

    assert_eq!(problem(&response, 404), "notes/missing.md does not exist.");
}

// ---------------------------------------------------------------- PUT /v1/library/file

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn put_file_creates_then_replaces_with_the_version_read() {
    let api = LibraryApi::new().await;

    let created = file(&api.put_file("notes/new.md", "# New\n", None).await, 200);
    let replaced = file(
        &api.put_file("notes/new.md", "# New\n\nMore.\n", Some(&created.version))
            .await,
        200,
    );

    let note = api.folder.join("notes/new.md");
    assert_eq!(text(&note), "# New\n\nMore.\n");
    assert_eq!(
        (created.title.as_str(), replaced.text.as_str()),
        ("New", "# New\n\nMore.\n")
    );
    assert_ne!(replaced.version, created.version);
    assert_eq!(file(&api.get_file("notes/new.md").await, 200), replaced);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn put_file_over_a_newer_version_is_409_with_the_current_file() {
    let api = LibraryApi::new().await;
    let note = put(&api.folder, "notes/a.md", "# A\n");
    let read = file(&api.get_file("notes/a.md").await, 200);
    fs::write(&note, "# A\n\nThe note-taker wrote here meanwhile.\n").expect("written");

    let response = api
        .put_file("notes/a.md", "# Mine\n", Some(&read.version))
        .await;

    assert_eq!(response.status, 409, "{}", response.text());
    let conflict: LibraryConflict = response.parse();
    let current = conflict.current.expect("the file as it is now");
    assert_eq!(
        current.text,
        "# A\n\nThe note-taker wrote here meanwhile.\n"
    );
    assert_eq!(text(&note), "# A\n\nThe note-taker wrote here meanwhile.\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn put_file_creating_one_that_exists_is_409() {
    let api = LibraryApi::new().await;
    put(&api.folder, "notes/a.md", "# Already here\n");

    let response = api.put_file("notes/a.md", "# New\n", None).await;

    assert_eq!(response.status, 409, "{}", response.text());
    let conflict: LibraryConflict = response.parse();
    assert_eq!(
        conflict.current.expect("the file as it is now").text,
        "# Already here\n"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn put_file_that_was_deleted_is_409_without_a_current_file() {
    let api = LibraryApi::new().await;
    let note = put(&api.folder, "notes/a.md", "# A\n");
    let read = file(&api.get_file("notes/a.md").await, 200);
    fs::remove_file(&note).expect("deleted");

    let response = api
        .put_file("notes/a.md", "# Mine\n", Some(&read.version))
        .await;

    assert_eq!(response.status_and_json(), (409, json!({"current": null})));
    assert!(!note.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn put_file_malformed_body_is_a_validation_problem() {
    let cases = [
        (
            json!({"path": "notes/a.md", "text": "x".repeat(1_000_001), "version": null}),
            issue(
                &["body", "text"],
                "String should have at most 1000000 characters",
                "string_too_long",
            ),
        ),
        (
            json!({"path": "notes/a.md", "text": "x", "version": null, "extra": true}),
            issue(
                &["body", "extra"],
                "Extra inputs are not permitted",
                "extra_forbidden",
            ),
        ),
        (
            json!({"path": "", "text": "x", "version": null}),
            issue(
                &["body", "path"],
                "String should have at least 1 character",
                "string_too_short",
            ),
        ),
        (
            json!({"path": "notes/a.md", "text": "x"}),
            issue(&["body", "version"], "Field required", "missing"),
        ),
    ];
    let api = LibraryApi::new().await;
    for (body, expected) in cases {
        let response = api.app.put("/v1/library/file", &body).await;

        assert_eq!(validation(&response), [expected]);
        assert!(!response.text().contains(&"x".repeat(100))); // the body is never echoed back
        assert!(!api.folder.join("notes/a.md").exists());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn put_file_that_is_not_a_note_is_422() {
    let api = LibraryApi::new().await;

    let response = api.put_file("notes/a.txt", "x", None).await;

    assert_eq!(
        problem(&response, 422),
        "'notes/a.txt' is not a Markdown note (.md)."
    );
    assert!(!api.folder.join("notes/a.txt").exists());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn put_file_into_a_folder_that_cannot_be_written_is_422() {
    if !permissions_apply() {
        return;
    }
    let api = LibraryApi::new().await;
    fs::create_dir_all(api.folder.join("notes")).expect("a folder");

    let response = {
        let _mode = Mode::set(&api.folder.join("notes"), 0o555);
        api.put_file("notes/a.md", "# A\n", None).await
    };

    assert_eq!(problem(&response, 422), CANNOT_WRITE);
}

// ---------------------------------------------------------------- POST /v1/library/folders

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn post_folders() {
    let api = LibraryApi::new().await;

    let created = api
        .app
        .post("/v1/library/folders", &json!({"path": "notes/Mis guías"}))
        .await;
    let again = api
        .app
        .post("/v1/library/folders", &json!({"path": "notes/Mis guías"}))
        .await;
    let hidden = api
        .app
        .post("/v1/library/folders", &json!({"path": "notes/.git"}))
        .await;
    let extra = api
        .app
        .post(
            "/v1/library/folders",
            &json!({"path": "x", "parents": true}),
        )
        .await;

    assert_eq!(created.status_and_json(), (201, Value::Null));
    assert_eq!(created.content_type(), "application/json");
    assert!(api.folder.join("notes/Mis guías").is_dir());
    assert_eq!(problem(&again, 409), "notes/Mis guías already exists.");
    assert_eq!(
        problem(&hidden, 422),
        "'notes/.git' names a hidden entry; names cannot start with a dot."
    );
    assert!(!api.folder.join("notes/.git").exists());
    assert_eq!(
        validation(&extra),
        [issue(
            &["body", "parents"],
            "Extra inputs are not permitted",
            "extra_forbidden",
        )]
    );
}

// ---------------------------------------------------------------- POST /v1/library/move

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn post_move() {
    let api = LibraryApi::new().await;
    put(&api.folder, "notes/a.md", "# A\n");

    let response = api.move_entry("notes/a.md", "notes/b.md").await;

    assert_eq!(
        response.status_and_json(),
        (200, json!({"path": "notes/b.md"}))
    );
    assert_eq!(text(&api.folder.join("notes/b.md")), "# A\n");
    assert!(!api.folder.join("notes/a.md").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn post_move_status_codes() {
    let api = LibraryApi::new().await;
    put(&api.folder, "notes/a.md", "# A\n");
    put(&api.folder, "notes/b.md", "# B\n");
    put(&api.folder, "progress.md", "---\ntype: progress\n---\n");
    fs::create_dir(api.folder.join("other")).expect("a folder");

    assert_eq!(
        problem(&api.move_entry("notes/missing.md", "notes/c.md").await, 404),
        "notes/missing.md does not exist."
    );
    assert_eq!(
        problem(&api.move_entry("notes/a.md", "notes/b.md").await, 409),
        "notes/b.md already exists."
    );
    assert_eq!(
        problem(&api.move_entry("progress.md", "goals.md").await, 409),
        PROTECTED_REASON
    );
    assert_eq!(
        problem(&api.move_entry("notes/a.md", "other/a.md").await, 422),
        RENAME_KEEPS_FOLDER
    );
    let renamed_fields = api
        .app
        .post(
            "/v1/library/move",
            &json!({"from": "notes/a.md", "to": "notes/c.md"}),
        )
        .await;
    assert_eq!(
        validation(&renamed_fields),
        [
            issue(&["body", "source"], "Field required", "missing"),
            issue(&["body", "target"], "Field required", "missing"),
            issue(
                &["body", "from"],
                "Extra inputs are not permitted",
                "extra_forbidden"
            ),
            issue(
                &["body", "to"],
                "Extra inputs are not permitted",
                "extra_forbidden"
            ),
        ]
    );
    assert_eq!(text(&api.folder.join("notes/a.md")), "# A\n");
    assert_eq!(text(&api.folder.join("notes/b.md")), "# B\n");
    assert!(api.folder.join("progress.md").exists());
}

/// The plan's addition: a folder renamed into itself is refused before anything is made: a rename
/// keeps an entry in its folder, so the store's own "A folder cannot be moved into itself." is
/// never reached through the route.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_folder_moved_into_itself_is_422() {
    let api = LibraryApi::new().await;
    put(&api.folder, "notes/trip/day 1.md", "# Day 1\n");
    let before = snapshot(&api.folder);

    let response = api.move_entry("notes/trip", "notes/trip/inner").await;

    assert_eq!(
        response.status_and_json(),
        (422, json!({"detail": RENAME_KEEPS_FOLDER}))
    );
    assert!(!api.folder.join("notes/trip/inner").exists());
    assert_eq!(snapshot(&api.folder), before);
}

// ---------------------------------------------------------------- DELETE /v1/library/entries

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delete_entries() {
    let api = LibraryApi::new().await;
    put(&api.folder, "notes/a.md", "# A\n");
    put(&api.folder, "progress.md", "---\ntype: progress\n---\n");
    fs::create_dir(api.folder.join("sessions")).expect("a folder");

    let trashed = api.delete("notes/a.md").await;
    let missing = api.delete("notes/a.md").await;
    let progress = api.delete("progress.md").await;
    let sessions = api.delete("sessions").await;

    assert_eq!(
        trashed.status_and_json(),
        (200, json!({"trashed_to": ".trash/notes/a.md"}))
    );
    assert_eq!(text(&api.folder.join(".trash/notes/a.md")), "# A\n");
    assert_eq!(problem(&missing, 404), "notes/a.md does not exist.");
    assert_eq!(problem(&progress, 409), PROTECTED_REASON);
    assert_eq!(problem(&sessions, 409), PROTECTED_REASON);
    assert!(api.folder.join("progress.md").exists());
    assert!(api.folder.join("sessions").is_dir());
}

// ---------------------------------------------------------------- GET /v1/library/search

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_search() {
    let api = LibraryApi::new().await;
    put(
        &api.folder,
        "notes/phrasal.md",
        "---\ntitle: Phrasal verbs\n---\nGet up early.\n",
    );
    put(&api.folder, "notes/get.md", "# Get together\n");
    put(
        &api.folder,
        STATE,
        &dump_state(&NotebookState {
            agent_focus: Some("get it".to_owned()),
            ..NotebookState::default()
        }),
    );

    let response = api.search("get").await;
    let short = api.search("g").await;

    assert_eq!(response.status, 200, "{}", response.text());
    let results = response.parse::<SearchResults>().results;
    let found: Vec<(&str, &str, bool)> = results
        .iter()
        .map(|result| {
            (
                result.path.as_str(),
                result.title.as_str(),
                result.name_match,
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            ("notes/get.md", "Get together", true),
            ("notes/phrasal.md", "Phrasal verbs", false),
        ]
    );
    let matches: Vec<&str> = results[1]
        .snippets
        .iter()
        .map(|snippet| snippet.match_.as_str())
        .collect();
    assert_eq!(matches, ["Get"]);
    assert_eq!(short.status_and_json(), (200, json!({"results": []})));
}

/// `BIG_NOTES` notes of `BIG_NOTE_CHARS` of prose; one in `HOLDING_EVERY` ends with `word`. The
/// paths of those, in order.
fn big_library(folder: &Path, word: &str) -> Vec<String> {
    let body = PROSE.repeat(BIG_NOTE_CHARS / PROSE.chars().count());
    let mut holding = Vec::new();
    for number in 0..BIG_NOTES {
        let path = format!("guides/long-{number:03}.md");
        let ending = if number % HOLDING_EVERY == 0 {
            format!("Palabra: {word}.\n")
        } else {
            String::new()
        };
        put(
            folder,
            &path,
            &format!("# Long guide {number}\n\n{body}{ending}"),
        );
        if !ending.is_empty() {
            holding.push(path);
        }
    }
    holding
}

/// Final review: search folded every note in pure Python on the api's event loop, so while it ran
/// nothing else did (1 s for 365 notes). Here the api runs on one worker thread: over a big
/// library, a request sent beside the search every `TICK` never waits `HELD_MAX` for its answer,
/// while the search itself takes several times that. On a machine busy enough to slow everything
/// down, it may wait up to a quarter of the search's own time: a search holding the worker holds
/// it for nearly all of it.
///
/// The api's first request pays one-off costs, so a search over the still empty folder comes
/// first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_search_leaves_the_api_free_to_answer() {
    let api = LibraryApi::built(TempDir::new().expect("a temporary folder"), 1, local_disk()).await;
    let warm = api.search("zanahoria").await;
    assert_eq!(warm.status_and_json(), (200, json!({"results": []})));
    let holding = big_library(&api.folder, "zanahoria");
    let stop = Arc::new(AtomicBool::new(false));
    let beside = {
        let stop = Arc::clone(&stop);
        let client = api.app.client.clone();
        let url = api.app.url("/healthz");
        tokio::spawn(async move {
            let mut longest = Duration::ZERO;
            while !stop.load(Ordering::SeqCst) {
                tokio::time::sleep(TICK).await;
                let sent = Instant::now();
                let answer = client.get(&url).send().await.expect("an answer");
                assert_eq!(answer.status(), 200);
                longest = longest.max(sent.elapsed());
            }
            longest
        })
    };
    tokio::time::sleep(TICK).await; // running before the search starts

    let began = Instant::now();
    let response = api.search("Zanahoria").await;
    let took = began.elapsed();
    stop.store(true, Ordering::SeqCst);
    let held = beside.await.expect("the requests beside the search");

    assert_eq!(response.status, 200, "{}", response.text());
    let results = response.parse::<SearchResults>().results;
    let mut found: Vec<String> = results.iter().map(|result| result.path.clone()).collect();
    found.sort();
    assert_eq!(found, holding);
    let matches: BTreeSet<&str> = results
        .iter()
        .flat_map(|result| result.snippets.iter())
        .map(|snippet| snippet.match_.as_str())
        .collect();
    assert_eq!(matches, BTreeSet::from(["zanahoria"]));
    assert!(
        held < HELD_MAX.max(took / 4),
        "a search of {took:?} held the api for {held:?}"
    );
}

// ---------------------------------------------------------------- GET /v1/library/dashboard

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_dashboard_of_a_folder_that_does_not_exist_yet() {
    let api = LibraryApi::new().await;

    let response = api.app.get("/v1/library/dashboard").await;

    assert_eq!(response.status, 200, "{}", response.text());
    assert_eq!(
        response.parse::<Dashboard>(),
        Dashboard {
            streak_days: 0,
            practised_today: false,
            week_sessions: 0,
            week_minutes: 0,
            exercises: ExerciseStats {
                judged: 0,
                right: 0,
                to_do: 0,
            },
            goals: Vec::new(),
            goals_error: None,
            mistakes: Vec::new(),
            recent: Vec::new(),
        }
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_dashboard() {
    let api = LibraryApi::new().await;
    put(
        &api.folder,
        "sessions/today.md",
        &session(this_morning(), 20, "At the bakery"),
    );
    put(&api.folder, "progress.md", "---\ngoals: [unclosed\n---\n");

    let response = api.app.get("/v1/library/dashboard").await;

    assert_eq!(response.status, 200, "{}", response.text());
    let dashboard: Dashboard = response.parse();
    assert_eq!(
        (dashboard.streak_days, dashboard.practised_today),
        (1, true)
    );
    assert_eq!((dashboard.week_sessions, dashboard.week_minutes), (1, 20));
    assert_eq!(dashboard.goals, Vec::new());
    assert!(dashboard.goals_error.is_some());
    let mistakes: Vec<(&str, i64)> = dashboard
        .mistakes
        .iter()
        .map(|mistake| (mistake.key.as_str(), mistake.sessions))
        .collect();
    assert_eq!(mistakes, [("past-simple-irregular", 1)]);
    let recent: Vec<(&str, NoteKind, &str)> = dashboard
        .recent
        .iter()
        .map(|note| (note.path.as_str(), note.kind, note.title.as_str()))
        .collect();
    assert_eq!(
        recent,
        [("sessions/today.md", NoteKind::Session, "At the bakery")]
    );
}

// ---------------------------------------------------------------- POST /v1/library/check

fn verdicts_in_state(folder: &Path) -> Vec<Option<Verdict>> {
    parse_state(&text(&folder.join(STATE)))
        .expect("the state")
        .items
        .iter()
        .map(|item| item.verdict)
        .collect()
}

/// Exact answers are graded at once (202 with the file as it is now); the rest go to the
/// note-taker, whose provider is unreachable here: the check fails, and the file says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn post_check() {
    let api = LibraryApi::new().await;
    let note = exercises(&api.folder);

    let view = file(
        &api.app
            .post("/v1/library/check", &json!({"path": EXERCISES}))
            .await,
        202,
    );

    assert!(
        text(&note).contains("1. Yesterday I Went to the cinema.\n   ✓\n"),
        "{}",
        text(&note)
    );
    assert_eq!(view.text, text(&note));
    let graded = vec![Some(Verdict::Right), None, None, None, None];
    let verdicts: Vec<Option<Verdict>> = view.items.iter().map(|item| item.verdict).collect();
    assert_eq!(verdicts, graded);
    assert_eq!(verdicts_in_state(&api.folder), graded);

    api.drain().await;

    let after = file(&api.get_file(EXERCISES).await, 200);
    assert!(!after.checking);
    assert!(after.check_error.is_some());
    assert_eq!(after.checkable, 1);
    assert!(!after.text.contains('✗'));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn post_check_status_codes() {
    let api = LibraryApi::new().await;
    put(&api.folder, STATE, &dump_state(&NotebookState::default()));

    let missing = api
        .app
        .post("/v1/library/check", &json!({"path": EXERCISES}))
        .await;
    let extra = api
        .app
        .post(
            "/v1/library/check",
            &json!({"path": EXERCISES, "all": true}),
        )
        .await;

    assert_eq!(
        problem(&missing, 404),
        "exercises/past-simple-irregular.md does not exist."
    );
    assert_eq!(
        validation(&extra),
        [issue(
            &["body", "all"],
            "Extra inputs are not permitted",
            "extra_forbidden",
        )]
    );
}

// ---------------------------------------------------------------- Review Focus 3

#[cfg(unix)]
const ODD_FOLDER: &str = "Mis guías #1 100%?";
#[cfg(unix)]
const ODD_NAME: &str = "Guía #2 100%?.md";
#[cfg(unix)]
const ODD_RENAMED: &str = "Guía #3 ¿100%?.md";

/// Created, read, found, renamed and deleted through the routes, with the path in the body or
/// URL-encoded in the query string. (Not on Windows, whose names cannot hold `?`.)
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn names_with_spaces_accents_hash_percent_and_question_marks() {
    let api = LibraryApi::new().await;
    let path = format!("{ODD_FOLDER}/{ODD_NAME}");
    let renamed = format!("{ODD_FOLDER}/{ODD_RENAMED}");

    let made = api
        .app
        .post("/v1/library/folders", &json!({"path": ODD_FOLDER}))
        .await;
    let written = file(&api.put_file(&path, "# Guía\n", None).await, 200);
    let by_params = file(&api.get_file(&path).await, 200);
    let by_url = file(
        &api.app
            .get(&format!("/v1/library/file?path={}", quote(&path)))
            .await,
        200,
    );
    let tree = api.tree().await;
    let found = api
        .app
        .get(&format!("/v1/library/search?q={}", quote("guia #2 100%?")))
        .await
        .parse::<SearchResults>();

    assert_eq!(made.status, 201, "{}", made.text());
    assert_eq!(
        text(&api.folder.join(ODD_FOLDER).join(ODD_NAME)),
        "# Guía\n"
    );
    assert_eq!(written.path, path);
    assert_eq!(by_params, by_url);
    assert_eq!(
        (
            by_params.path.as_str(),
            by_params.text.as_str(),
            by_params.version.as_str()
        ),
        (path.as_str(), "# Guía\n", written.version.as_str())
    );
    let paths: BTreeSet<String> = tree.entries.into_iter().map(|entry| entry.path).collect();
    assert!(
        paths.contains(ODD_FOLDER) && paths.contains(&path),
        "{paths:?}"
    );
    let hits: Vec<(&str, bool)> = found
        .results
        .iter()
        .map(|result| (result.path.as_str(), result.name_match))
        .collect();
    assert_eq!(hits, [(path.as_str(), true)]);

    let moved = api.move_entry(&path, &renamed).await;
    let gone = api
        .app
        .get(&format!("/v1/library/file?path={}", quote(&path)))
        .await;
    let read_renamed = file(
        &api.app
            .get(&format!("/v1/library/file?path={}", quote(&renamed)))
            .await,
        200,
    );

    assert_eq!(moved.status_and_json(), (200, json!({"path": renamed})));
    assert_eq!(problem(&gone, 404), format!("{path} does not exist."));
    assert_eq!(read_renamed.text, "# Guía\n");

    let trashed = api
        .app
        .delete(&format!("/v1/library/entries?path={}", quote(&renamed)))
        .await;
    let trashed_folder = api.delete(ODD_FOLDER).await;

    assert_eq!(
        trashed.status_and_json(),
        (200, json!({"trashed_to": format!(".trash/{renamed}")}))
    );
    // `.trash/<folder>` now holds the trashed note: the folder goes beside it, numbered.
    assert_eq!(
        trashed_folder.status_and_json(),
        (200, json!({"trashed_to": format!(".trash/{ODD_FOLDER} 2")}))
    );
    assert_eq!(
        text(&api.folder.join(".trash").join(ODD_FOLDER).join(ODD_RENAMED)),
        "# Guía\n"
    );
    assert!(
        api.folder
            .join(".trash")
            .join(format!("{ODD_FOLDER} 2"))
            .is_dir()
    );
    assert!(!api.folder.join(ODD_FOLDER).exists());
}

// ---------------------------------------------------------------- nothing outside the folder

/// `.tutor/state.json`, the trash, any dot-entry and anything outside the folder answer 422 with
/// a reason, and nothing is read, written, moved or created there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines, reason = "one case per path")]
async fn dot_paths_are_unreachable() {
    const HIDDEN: &str = "names a hidden entry; names cannot start with a dot.";
    const OUT: &str = "leads out of the learning folder.";
    let cases: Vec<(&str, String, Option<Value>, String)> = vec![
        (
            "GET",
            "/v1/library/file?path=.tutor/state.json".to_owned(),
            None,
            format!("'.tutor/state.json' {HIDDEN}"),
        ),
        (
            "GET",
            format!("/v1/library/file?path={}", quote(".tutor/state.json")),
            None,
            format!("'.tutor/state.json' {HIDDEN}"),
        ),
        (
            "GET",
            "/v1/library/file?path=.trash/notes/a.md".to_owned(),
            None,
            format!("'.trash/notes/a.md' {HIDDEN}"),
        ),
        (
            "GET",
            "/v1/library/file?path=notes/.hidden.md".to_owned(),
            None,
            format!("'notes/.hidden.md' {HIDDEN}"),
        ),
        (
            "GET",
            format!("/v1/library/file?path={}", quote("../secret.md")),
            None,
            format!("'../secret.md' {OUT}"),
        ),
        (
            "GET",
            format!("/v1/library/file?path={}", quote("notes/../../secret.md")),
            None,
            format!("'notes/../../secret.md' {OUT}"),
        ),
        (
            "GET",
            format!("/v1/library/file?path={}", quote("/etc/passwd")),
            None,
            "'/etc/passwd' must be relative to the learning folder.".to_owned(),
        ),
        (
            "PUT",
            "/v1/library/file".to_owned(),
            Some(json!({"path": ".tutor/state.md", "text": "{}", "version": null})),
            format!("'.tutor/state.md' {HIDDEN}"),
        ),
        (
            "PUT",
            "/v1/library/file".to_owned(),
            Some(json!({"path": "../secret.md", "text": "mine", "version": null})),
            format!("'../secret.md' {OUT}"),
        ),
        (
            "POST",
            "/v1/library/folders".to_owned(),
            Some(json!({"path": ".tutor/x"})),
            format!("'.tutor/x' {HIDDEN}"),
        ),
        (
            "POST",
            "/v1/library/move".to_owned(),
            Some(json!({"source": STATE, "target": ".tutor/other.json"})),
            format!("'.tutor/state.json' {HIDDEN}"),
        ),
        (
            "POST",
            "/v1/library/move".to_owned(),
            Some(json!({"source": "notes/a.md", "target": "notes/.a.md"})),
            format!("'notes/.a.md' {HIDDEN}"),
        ),
        (
            "DELETE",
            "/v1/library/entries?path=.tutor".to_owned(),
            None,
            format!("'.tutor' {HIDDEN}"),
        ),
        (
            "DELETE",
            "/v1/library/entries?path=.trash".to_owned(),
            None,
            format!("'.trash' {HIDDEN}"),
        ),
        (
            "DELETE",
            format!("/v1/library/entries?path={}", quote("../secret.md")),
            None,
            format!("'../secret.md' {OUT}"),
        ),
        (
            "POST",
            "/v1/library/check".to_owned(),
            Some(json!({"path": STATE})),
            format!("'.tutor/state.json' {HIDDEN}"),
        ),
    ];
    for (method, url, body, detail) in cases {
        let api = LibraryApi::new().await;
        let state = put(
            &api.folder,
            STATE,
            &dump_state(&NotebookState {
                agent_focus: Some("private".to_owned()),
                ..NotebookState::default()
            }),
        );
        put(&api.folder, ".trash/notes/a.md", "# Trashed\n");
        put(&api.folder, "notes/a.md", "# A\n");
        put(&api.folder, "notes/.hidden.md", "# Hidden\n");
        let secret = put(api.tmp(), "secret.md", "# Secret\n");
        let before = text(&state);

        let response = api.app.request(method, &url, body.as_ref()).await;

        assert_eq!(problem(&response, 422), detail, "{method} {url}");
        assert!(!response.text().contains("private"));
        assert!(!response.text().contains("Secret"));
        assert_eq!(text(&state), before);
        let tutor: Vec<String> = fs::read_dir(api.folder.join(".tutor"))
            .expect("the agent's folder")
            .map(|entry| {
                entry
                    .expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(tutor, ["state.json"], "{method} {url}");
        assert_eq!(text(&secret), "# Secret\n");
        assert!(api.folder.join(".trash/notes/a.md").exists());
        assert!(api.folder.join("notes/a.md").exists());
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn links_leading_out_are_unreachable() {
    let api = LibraryApi::new().await;
    let secret = put(api.tmp(), "outside/secret.md", "# Secret\n");
    fs::create_dir_all(api.folder.join("notes")).expect("a folder");
    link(&secret, &api.folder.join("notes/link.md"));
    link(
        secret.parent().expect("outside"),
        &api.folder.join("linked"),
    );

    let read = api.get_file("notes/link.md").await;
    let write = api.put_file("notes/link.md", "mine", None).await;
    let write_through = api.put_file("linked/new.md", "mine", None).await;
    let tree = api.tree().await;
    let found = api.search("secret").await;

    assert_eq!(
        problem(&read, 422),
        "notes/link.md leads outside the learning folder."
    );
    assert!(!read.text().contains("# Secret"));
    assert_eq!(
        problem(&write, 422),
        "notes/link.md leads outside the learning folder."
    );
    assert_eq!(
        problem(&write_through, 422),
        "linked/new.md leads outside the learning folder."
    );
    assert!(!write.text().contains("# Secret"));
    assert_eq!(text(&secret), "# Secret\n");
    assert!(!secret.parent().expect("outside").join("new.md").exists());
    let paths: Vec<String> = tree.entries.into_iter().map(|entry| entry.path).collect();
    assert_eq!(paths, ["notes"]);
    assert_eq!(found.status_and_json(), (200, json!({"results": []})));
}

// ---------------------------------------------------------------- OpenAPI

/// `test_openapi_lists_library_routes`, on the committed document the api serves as it is.
#[test]
#[allow(
    clippy::too_many_lines,
    reason = "the Python test, assertion by assertion"
)]
fn the_document_lists_the_library_routes() {
    let paths = OPENAPI["paths"].as_object().expect("paths");
    let operations: BTreeSet<(String, String)> = paths
        .iter()
        .filter(|(path, _)| path.starts_with("/v1/library"))
        .flat_map(|(path, item)| {
            item.as_object()
                .expect("operations")
                .keys()
                .map(move |method| (path.clone(), method.clone()))
        })
        .collect();
    let expected: BTreeSet<(String, String)> = [
        ("/v1/library/tree", "get"),
        ("/v1/library/file", "get"),
        ("/v1/library/file", "put"),
        ("/v1/library/folders", "post"),
        ("/v1/library/move", "post"),
        ("/v1/library/entries", "delete"),
        ("/v1/library/search", "get"),
        ("/v1/library/dashboard", "get"),
        ("/v1/library/check", "post"),
    ]
    .into_iter()
    .map(|(path, method)| (path.to_owned(), method.to_owned()))
    .collect();
    assert_eq!(operations, expected);
    for (path, method) in &operations {
        assert_eq!(
            paths[path][method]["tags"],
            json!(["library"]),
            "{path} {method}"
        );
    }

    let responses = |path: &str, method: &str| paths[path][method]["responses"].clone();
    let refs = |path: &str, method: &str, status: &str| -> BTreeSet<String> {
        let schema =
            &paths[path][method]["responses"][status]["content"]["application/json"]["schema"];
        schema
            .get("anyOf")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_else(|| vec![schema.clone()])
            .iter()
            .map(|option| option["$ref"].as_str().expect("a $ref").to_owned())
            .collect()
    };
    let schema = |name: &str| BTreeSet::from([format!("#/components/schemas/{name}")]);
    let problem_ref = "#/components/schemas/ProblemDetail".to_owned();
    assert_eq!(
        refs("/v1/library/tree", "get", "200"),
        schema("LibraryTree")
    );
    assert_eq!(
        refs("/v1/library/file", "get", "200"),
        schema("LibraryFile")
    );
    assert_eq!(
        refs("/v1/library/file", "put", "200"),
        schema("LibraryFile")
    );
    assert_eq!(
        refs("/v1/library/move", "post", "200"),
        schema("MoveResult")
    );
    assert_eq!(
        refs("/v1/library/entries", "delete", "200"),
        schema("TrashResult")
    );
    assert_eq!(
        refs("/v1/library/search", "get", "200"),
        schema("SearchResults")
    );
    assert_eq!(
        refs("/v1/library/dashboard", "get", "200"),
        schema("Dashboard")
    );
    assert_eq!(
        refs("/v1/library/check", "post", "202"),
        schema("LibraryFile")
    );
    assert!(responses("/v1/library/check", "post").get("200").is_none());
    assert!(
        responses("/v1/library/folders", "post")
            .get("201")
            .is_some()
    );
    assert!(
        responses("/v1/library/folders", "post")
            .get("200")
            .is_none()
    );
    // The editor's conflict carries the file as it is now, typed for the UI.
    assert_eq!(
        refs("/v1/library/file", "put", "409"),
        schema("LibraryConflict")
    );
    for (path, method) in [
        ("/v1/library/file", "get"),
        ("/v1/library/move", "post"),
        ("/v1/library/entries", "delete"),
        ("/v1/library/check", "post"),
    ] {
        assert_eq!(
            refs(path, method, "404"),
            BTreeSet::from([problem_ref.clone()]),
            "{path} {method}"
        );
    }
    for (path, method) in [
        ("/v1/library/folders", "post"),
        ("/v1/library/move", "post"),
        ("/v1/library/entries", "delete"),
    ] {
        assert_eq!(
            refs(path, method, "409"),
            BTreeSet::from([problem_ref.clone()]),
            "{path} {method}"
        );
    }
    for (path, method) in [
        ("/v1/library/file", "get"),
        ("/v1/library/file", "put"),
        ("/v1/library/folders", "post"),
        ("/v1/library/move", "post"),
        ("/v1/library/entries", "delete"),
        ("/v1/library/check", "post"),
    ] {
        assert!(
            refs(path, method, "422").contains(&problem_ref),
            "{path} {method}"
        );
    }
    let request_body = |path: &str, method: &str| {
        paths[path][method]["requestBody"]["content"]["application/json"]["schema"]["$ref"]
            .as_str()
            .expect("a $ref")
            .to_owned()
    };
    assert_eq!(
        [
            request_body("/v1/library/file", "put"),
            request_body("/v1/library/folders", "post"),
            request_body("/v1/library/move", "post"),
            request_body("/v1/library/check", "post"),
        ],
        [
            "#/components/schemas/FileWrite",
            "#/components/schemas/NewFolder",
            "#/components/schemas/MoveRequest",
            "#/components/schemas/CheckRequest",
        ]
    );
}

// ---------------------------------------------------------------- audit: links leading out

/// A folder beside the learning folder, with a note and a session note in it: what a link planted
/// in the learning folder (a sync tool, a hand) could lead to.
#[cfg(unix)]
fn outside(tmp: &Path) -> PathBuf {
    put(tmp, "outside/secret.md", "# Secret\n");
    put(
        tmp,
        "outside/session.md",
        &session(this_morning(), 20, "Not mine"),
    );
    tmp.join("outside")
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_move_onto_a_link_leading_out_is_422() {
    let api = LibraryApi::new().await;
    let outside = outside(api.tmp());
    put(&api.folder, "notes/a.md", "# A\n");
    link(
        &outside.join("secret.md"),
        &api.folder.join("notes/link.md"),
    );
    let before = snapshot(&outside);

    let response = api.move_entry("notes/a.md", "notes/link.md").await;

    assert_eq!(
        problem(&response, 422),
        "notes/link.md leads outside the learning folder."
    );
    assert!(!response.text().contains("# Secret"));
    assert_eq!(snapshot(&outside), before);
    assert_eq!(text(&api.folder.join("notes/a.md")), "# A\n");
    assert!(
        fs::symlink_metadata(api.folder.join("notes/link.md"))
            .expect("the link")
            .is_symlink()
    );
}

/// The library does not see such a link (the tree leaves it out), so it cannot rename or trash it
/// either: refused as missing, and nothing outside is touched.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_leading_out_is_never_renamed_or_trashed() {
    for method in ["move", "delete"] {
        for (link_path, target) in [("notes/link.md", "notes/renamed.md"), ("linked", "renamed")] {
            let api = LibraryApi::new().await;
            let outside = outside(api.tmp());
            fs::create_dir_all(api.folder.join("notes")).expect("a folder");
            link(
                &outside.join("secret.md"),
                &api.folder.join("notes/link.md"),
            );
            link(&outside, &api.folder.join("linked"));
            let before = snapshot(&outside);

            let response = if method == "move" {
                api.move_entry(link_path, target).await
            } else {
                api.delete(link_path).await
            };

            assert_eq!(
                problem(&response, 404),
                format!("{link_path} does not exist."),
                "{method} {link_path}"
            );
            assert!(!response.text().contains("# Secret"));
            assert_eq!(snapshot(&outside), before);
            assert!(
                fs::symlink_metadata(api.folder.join(link_path))
                    .expect("the link")
                    .is_symlink()
            );
            assert!(!api.folder.join(".trash").exists());
        }
    }
}

/// A `.trash` that is a link out of the folder would carry the learner's note away: the delete is
/// refused and the note stays where it is.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trashing_through_a_trash_folder_leading_out_is_422() {
    let api = LibraryApi::new().await;
    let outside = outside(api.tmp());
    put(&api.folder, "notes/a.md", "# A\n");
    link(&outside, &api.folder.join(".trash"));
    let before = snapshot(&outside);

    let response = api.delete("notes/a.md").await;

    assert_eq!(
        problem(&response, 422),
        ".trash/notes leads outside the learning folder."
    );
    assert_eq!(text(&api.folder.join("notes/a.md")), "# A\n");
    assert_eq!(snapshot(&outside), before);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_folder_through_a_link_leading_out_is_422() {
    let api = LibraryApi::new().await;
    let outside = outside(api.tmp());
    fs::create_dir(&api.folder).expect("the learning folder");
    link(&outside, &api.folder.join("linked"));

    let response = api
        .app
        .post("/v1/library/folders", &json!({"path": "linked/new"}))
        .await;

    assert_eq!(
        problem(&response, 422),
        "linked/new leads outside the learning folder."
    );
    assert!(!outside.join("new").exists());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn checking_a_link_leading_out_is_422() {
    let api = LibraryApi::new().await;
    let outside = outside(api.tmp());
    fs::create_dir_all(api.folder.join("exercises")).expect("a folder");
    put(&outside, "past.md", "1. Yesterday I Went to the cinema.\n");
    link(&outside.join("past.md"), &api.folder.join(EXERCISES));
    let before = snapshot(&outside);

    let response = api
        .app
        .post("/v1/library/check", &json!({"path": EXERCISES}))
        .await;

    assert_eq!(
        problem(&response, 422),
        "exercises/past-simple-irregular.md leads outside the learning folder."
    );
    assert!(!response.text().contains("cinema"));
    assert_eq!(snapshot(&outside), before);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_panel_never_counts_or_shows_notes_behind_a_link_out() {
    let api = LibraryApi::new().await;
    let outside = outside(api.tmp());
    fs::create_dir_all(api.folder.join("sessions")).expect("a folder");
    fs::create_dir(api.folder.join("notes")).expect("a folder");
    link(
        &outside.join("session.md"),
        &api.folder.join("sessions/linked.md"),
    );
    link(
        &outside.join("secret.md"),
        &api.folder.join("notes/link.md"),
    );
    link(&outside, &api.folder.join("elsewhere"));

    let response = api.app.get("/v1/library/dashboard").await;

    assert_eq!(response.status, 200, "{}", response.text());
    let dashboard: Dashboard = response.parse();
    assert_eq!(
        (
            dashboard.streak_days,
            dashboard.week_sessions,
            dashboard.mistakes.len()
        ),
        (0, 0, 0)
    );
    assert_eq!(dashboard.recent, Vec::new());
    assert!(!response.text().contains("Not mine"));
}

// ---------------------------------------------------------------- audit: versions

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn put_file_with_a_version_no_file_can_have_is_409_with_the_current_file() {
    for version in ["", "garbage", "12", "1-2-3", "x-y"] {
        let api = LibraryApi::new().await;
        let note = put(&api.folder, "notes/a.md", "# A\n");

        let response = api.put_file("notes/a.md", "# Mine\n", Some(version)).await;
        let missing = api.put_file("notes/new.md", "# New\n", Some(version)).await;

        assert_eq!(response.status, 409, "{version:?}: {}", response.text());
        let conflict: LibraryConflict = response.parse();
        assert_eq!(conflict.current.expect("the note").text, "# A\n");
        assert_eq!(text(&note), "# A\n");
        assert_eq!(
            missing.status_and_json(),
            (409, json!({"current": null})),
            "{version:?}"
        );
        assert!(!api.folder.join("notes/new.md").exists());
    }
}

// ---------------------------------------------------------------- audit: an unreadable folder

/// The panel, search and every operation answer 422 with the reason (as the tree does), and
/// nothing changes.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_route_on_a_folder_that_cannot_be_read_is_422() {
    if !permissions_apply() {
        return;
    }
    let calls: [(&str, &str, Option<Value>, &str); 8] = [
        ("GET", "/v1/library/search?q=note", None, CANNOT_READ),
        ("GET", "/v1/library/dashboard", None, CANNOT_READ),
        ("GET", "/v1/library/file?path=notes/a.md", None, CANNOT_READ),
        (
            "PUT",
            "/v1/library/file",
            Some(json!({"path": "notes/a.md", "text": "# Mine\n", "version": null})),
            CANNOT_READ,
        ),
        (
            "POST",
            "/v1/library/folders",
            Some(json!({"path": "notes/new"})),
            CANNOT_WRITE,
        ),
        (
            "POST",
            "/v1/library/move",
            Some(json!({"source": "notes/a.md", "target": "notes/b.md"})),
            CANNOT_READ,
        ),
        (
            "DELETE",
            "/v1/library/entries?path=notes/a.md",
            None,
            CANNOT_READ,
        ),
        (
            "POST",
            "/v1/library/check",
            Some(json!({"path": EXERCISES})),
            CANNOT_READ,
        ),
    ];
    let api = LibraryApi::new().await;
    put(&api.folder, "notes/a.md", "# A note\n");
    exercises(&api.folder);
    let before = snapshot(&api.folder);

    for (method, url, body, detail) in calls {
        let response = {
            let _mode = Mode::set(&api.folder, 0o000);
            api.app.request(method, url, body.as_ref()).await
        };

        assert_eq!(problem(&response, 422), detail, "{method} {url}");
        assert_eq!(snapshot(&api.folder), before, "{method} {url}");
    }
}

// ---------------------------------------------------------------- audit: odd front matter

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_file_with_nan_and_infinity_in_its_front_matter_is_strict_json() {
    let api = LibraryApi::new().await;
    put(
        &api.folder,
        "notes/odd.md",
        "---\nscore: .nan\nlimit: .inf\nfloor: -.inf\n---\nText.\n",
    );

    let response = api.get_file("notes/odd.md").await;

    assert_eq!(response.status, 200, "{}", response.text());
    // serde_json, like Python's `parse_constant` refusing, reads no `NaN` or `Infinity`.
    let body: Value = serde_json::from_slice(&response.bytes).expect("strict JSON");
    assert_eq!(
        body["properties"],
        json!({"score": null, "limit": null, "floor": null})
    );
}

/// The 409 carries the note as it is now, properties included, as strict JSON.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn put_file_conflict_on_a_note_with_nan_in_its_front_matter_is_409() {
    let api = LibraryApi::new().await;
    let written = "---\nscore: .nan\nlimit: .inf\n---\nText.\n";
    put(&api.folder, "notes/odd.md", written);

    let response = api.put_file("notes/odd.md", "# Mine\n", Some("0-0")).await;

    assert_eq!(response.status, 409, "{}", response.text());
    let body: Value = serde_json::from_slice(&response.bytes).expect("strict JSON");
    assert_eq!(body["current"]["text"], written);
    assert_eq!(
        body["current"]["properties"],
        json!({"score": null, "limit": null})
    );
}

// ---------------------------------------------------------------- the queries

/// A missing required query, or one named in another case, is a 422 at `["query", <name>]`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_query_is_a_422_at_its_name() {
    let api = LibraryApi::new().await;
    put(&api.folder, "notes/a.md", "# A\n");

    for (method, url, name) in [
        ("GET", "/v1/library/file", "path"),
        ("GET", "/v1/library/file?PATH=notes/a.md", "path"),
        ("DELETE", "/v1/library/entries", "path"),
        ("GET", "/v1/library/search", "q"),
    ] {
        let response = api.app.request(method, url, None).await;

        assert_eq!(
            response.status_and_json(),
            (
                422,
                json!({"detail": [issue(&["query", name], "Field required", "missing")]})
            ),
            "{method} {url}"
        );
    }
    assert!(api.folder.join("notes/a.md").exists());
}

/// `path` as Starlette reads it, checked against `FastAPI`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_path_query_is_read_as_starlette_reads_it() {
    let api = LibraryApi::new().await;
    put(&api.folder, "notes/a.md", "# A\n");
    put(&api.folder, "notes/guía 1.md", "# Guía\n");
    put(&api.folder, "notes/a+b.md", "# plus\n");
    let empty = json!({"detail": "The path is empty."});

    for (url, expected) in [
        ("/v1/library/file?path=", (422, empty.clone())),
        ("/v1/library/file?path", (422, empty.clone())),
        (
            "/v1/library/file?path=notes/a.md;x=1",
            (
                422,
                json!({"detail": "'notes/a.md;x=1' is not a Markdown note (.md)."}),
            ),
        ),
        (
            "/v1/library/file?path=notes/a.md&path=notes/missing.md",
            (404, json!({"detail": "notes/missing.md does not exist."})),
        ),
        (
            "/v1/library/file?path=notes/%FF.md",
            (404, json!({"detail": "notes/\u{FFFD}.md does not exist."})),
        ),
    ] {
        let response = api.app.get(url).await;

        assert_eq!(response.status_and_json(), expected, "{url}");
    }
    for (url, path, written) in [
        (
            "/v1/library/file?path=notes/missing.md&path=notes/a.md",
            "notes/a.md",
            "# A\n",
        ),
        ("/v1/library/file?p%61th=notes/a.md", "notes/a.md", "# A\n"),
        ("/v1/library/file?&&path=notes/a.md&", "notes/a.md", "# A\n"),
        (
            "/v1/library/file?path=notes/gu%C3%ADa+1.md",
            "notes/guía 1.md",
            "# Guía\n",
        ),
        (
            "/v1/library/file?path=notes/a%2Bb.md",
            "notes/a+b.md",
            "# plus\n",
        ),
    ] {
        let view = file(&api.app.get(url).await, 200);

        assert_eq!(
            (view.path.as_str(), view.text.as_str()),
            (path, written),
            "{url}"
        );
    }
    for url in ["/v1/library/entries?path=", "/v1/library/entries?path"] {
        let response = api.app.delete(url).await;

        assert_eq!(response.status_and_json(), (422, empty.clone()), "{url}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_search_query_is_read_as_starlette_reads_it() {
    let api = LibraryApi::new().await;
    put(&api.folder, "notes/get together.md", "# Get together\n");

    for url in ["/v1/library/search?q=", "/v1/library/search?q"] {
        let response = api.app.get(url).await;

        assert_eq!(
            response.status_and_json(),
            (200, json!({"results": []})),
            "{url}"
        );
    }
    let response = api.app.get("/v1/library/search?q=get+together").await;
    assert_eq!(
        response.status_and_json(),
        (
            200,
            json!({"results": [{
                "path": "notes/get together.md",
                "title": "Get together",
                "name_match": true,
                "snippets": [{"before": "# ", "match": "Get together", "after": "\n"}],
            }]})
        )
    );
}

// ---------------------------------------------------------------- what Python left to a 500

/// A settings database that fails (closed while the api stops) is a bare 500 on every route, as
/// Python's unhandled exception was.
#[tokio::test]
async fn a_settings_database_that_fails_is_a_bare_500() {
    let app = spawn_app(&Settings::defaults(), broken_container());
    let calls: [(&str, &str, Option<Value>); 9] = [
        ("GET", "/v1/library/tree", None),
        ("GET", "/v1/library/file?path=notes/a.md", None),
        (
            "PUT",
            "/v1/library/file",
            Some(json!({"path": "notes/a.md", "text": "# A\n", "version": null})),
        ),
        (
            "POST",
            "/v1/library/folders",
            Some(json!({"path": "notes/new"})),
        ),
        (
            "POST",
            "/v1/library/move",
            Some(json!({"source": "notes/a.md", "target": "notes/b.md"})),
        ),
        ("DELETE", "/v1/library/entries?path=notes/a.md", None),
        ("GET", "/v1/library/search?q=note", None),
        ("GET", "/v1/library/dashboard", None),
        (
            "POST",
            "/v1/library/check",
            Some(json!({"path": EXERCISES})),
        ),
    ];

    for (method, path, body) in calls {
        let response = app.request(method, path, body.as_ref()).await;

        assert_eq!(
            (response.status, response.text()),
            (500, "Internal Server Error".to_owned()),
            "{method} {path}"
        );
    }
}

/// A race: the read and the write that fail, the call, and the status and detail it is answered
/// with.
type Race = (
    Option<(&'static str, FolderError)>,
    Option<(&'static str, FolderError)>,
    &'static str,
    &'static str,
    Option<Value>,
    u16,
    &'static str,
);

/// Ruling: another app makes or removes the very entry in the instant between the library's look
/// and its step. Python let `FolderExistsError` and `FolderMissingError` escape (500); the routes
/// answer 409 and 404 with the error's text.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_entry_made_or_removed_in_a_race_is_409_or_404() {
    let exists = |path: &str| FolderError::Exists(RelPath::new(path));
    let missing = |path: &str| FolderError::Missing(RelPath::new(path));
    let note_body = json!({"path": "notes/a.md", "text": "# Mine\n", "version": null});
    let cases: Vec<Race> = vec![
        (
            Some(("notes/a.md", missing("notes/a.md"))),
            None,
            "GET",
            "/v1/library/file?path=notes/a.md",
            None,
            404,
            "notes/a.md does not exist.",
        ),
        (
            Some(("notes/a.md", exists("notes/a.md"))),
            None,
            "GET",
            "/v1/library/file?path=notes/a.md",
            None,
            409,
            "notes/a.md already exists.",
        ),
        (
            None,
            Some(("notes/a.md", exists("notes/a.md"))),
            "PUT",
            "/v1/library/file",
            Some(note_body.clone()),
            409,
            "notes/a.md already exists.",
        ),
        (
            None,
            Some(("notes/a.md", missing("notes/a.md"))),
            "PUT",
            "/v1/library/file",
            Some(note_body),
            404,
            "notes/a.md does not exist.",
        ),
        (
            None,
            Some(("notes/a.md", exists("notes/a.md"))),
            "DELETE",
            "/v1/library/entries?path=notes/a.md",
            None,
            409,
            "notes/a.md already exists.",
        ),
        (
            None,
            Some(("notes/new", missing("notes/new"))),
            "POST",
            "/v1/library/folders",
            Some(json!({"path": "notes/new"})),
            404,
            "notes/new does not exist.",
        ),
    ];
    for (read, write, method, url, body, status, detail) in cases {
        let tmp = TempDir::new().expect("a temporary folder");
        put(&tmp.path().join("notes"), "notes/b.md", "# B\n");
        if method == "DELETE" {
            put(&tmp.path().join("notes"), "notes/a.md", "# A\n");
        }
        let api = LibraryApi::built(tmp, 2, RacingStore::factory(read, write)).await;

        let response = api.app.request_unrecorded(method, url, body.as_ref()).await;

        assert_eq!(
            response.status_and_json(),
            (status, json!({ "detail": detail })),
            "{method} {url}"
        );
    }
}

// ---------------------------------------------------------------- audit of the routes

/// Audit: the 409 of `PUT /v1/library/file` is Python's `JSONResponse(conflict.model_dump(mode=
/// "json"))`, which `json.dumps` writes: a float's `repr()`, its exponent at least two digits
/// (`1e-07`), where the routes' own answers (`pydantic-core`) write `1e-7`. Checked with Python
/// 3.14.10 and `FastAPI` 0.154.0: the same note reads `"small":1e-7` in the 200 and
/// `"small":1e-07` in the 409.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_conflict_writes_its_numbers_as_json_dumps_does() {
    let api = LibraryApi::new().await;
    put(
        &api.folder,
        "notes/f.md",
        "---\nbig: 1.0e+16\nsmall: 1.0e-7\ntenth: 0.1\nwhole: 2.0\n---\nText.\n",
    );

    let read = api.get_file("notes/f.md").await;
    let conflict = api.put_file("notes/f.md", "x", Some("0-0")).await;

    assert_eq!(read.status, 200, "{}", read.text());
    assert!(
        read.text()
            .contains(r#""properties":{"big":1e+16,"small":1e-7,"tenth":0.1,"whole":2.0}"#),
        "{}",
        read.text()
    );
    assert_eq!(conflict.status, 409, "{}", conflict.text());
    assert!(
        conflict
            .text()
            .contains(r#""properties":{"big":1e+16,"small":1e-07,"tenth":0.1,"whole":2.0}"#),
        "{}",
        conflict.text()
    );
}

/// Audit: where `serde_json` (ryu) writes a float without an exponent, Python's `repr()` may
/// still write one: from 1e-5 up to 1e-4, ryu writes `0.00001` and `0.0000435`, `repr()` writes
/// `1e-05` and `4.35e-05`. The 200 is `pydantic-core`'s (plain, as ryu); the 409 is
/// `json.dumps`' (`repr()`). Checked with Python 3.14.10 and `FastAPI` 0.154.0. `0.0001` is
/// plain in both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_conflict_writes_small_numbers_with_an_exponent_as_repr_does() {
    let api = LibraryApi::new().await;
    put(
        &api.folder,
        "notes/f.md",
        "---\ntiny: 1.0e-5\nnear: 4.35e-5\nedge: 9.999999999999999e-5\nfloor: 0.0001\n---\n\
         Text.\n",
    );

    let read = api.get_file("notes/f.md").await;
    let conflict = api.put_file("notes/f.md", "x", Some("0-0")).await;

    assert_eq!(read.status, 200, "{}", read.text());
    assert!(
        read.text().contains(
            r#""properties":{"tiny":0.00001,"near":0.0000435,"edge":0.00009999999999999999,"floor":0.0001}"#
        ),
        "{}",
        read.text()
    );
    assert_eq!(conflict.status, 409, "{}", conflict.text());
    assert!(
        conflict.text().contains(
            r#""properties":{"tiny":1e-05,"near":4.35e-05,"edge":9.999999999999999e-05,"floor":0.0001}"#
        ),
        "{}",
        conflict.text()
    );
}

/// Audit: floats whose exact value lies halfway between two shortest digit strings. Python's
/// `repr()` takes the even one (`2^-25`, exactly `2.98023223876953125e-8`, is
/// `2.9802322387695312e-08`), where Rust's `{:e}` takes the one above (`…313e-8`). Ties in
/// `repr()`'s exponent form, in its plain form (`0.00010156631469726562`, exactly
/// `0.000101566314697265625`), and where ryu writes plainly what `repr()` writes with an exponent
/// (`1.0251998901367188e-05`, exactly `0.0000102519989013671875`). Checked with Python 3.14.10 and
/// `FastAPI` 0.154.0: the 200 (`pydantic-core`) writes `2.9802322387695312e-8`,
/// `0.00010156631469726562` and `0.000010251998901367188`; the 409 (`json.dumps`) as below.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_conflict_writes_halfway_numbers_as_repr_does() {
    let api = LibraryApi::new().await;
    put(
        &api.folder,
        "notes/f.md",
        "---\ntie_exponent: 2.9802322387695312e-08\ntie_plain: 0.00010156631469726562\n\
         tie_between: 1.0251998901367188e-05\n---\nText.\n",
    );

    let read = api.get_file("notes/f.md").await;
    let conflict = api.put_file("notes/f.md", "x", Some("0-0")).await;

    assert_eq!(read.status, 200, "{}", read.text());
    assert!(
        read.text().contains(concat!(
            r#""properties":{"tie_exponent":2.9802322387695312e-8,"#,
            r#""tie_plain":0.00010156631469726562,"tie_between":0.000010251998901367188}"#
        )),
        "{}",
        read.text()
    );
    assert_eq!(conflict.status, 409, "{}", conflict.text());
    assert!(
        conflict.text().contains(concat!(
            r#""properties":{"tie_exponent":2.9802322387695312e-08,"#,
            r#""tie_plain":0.00010156631469726562,"tie_between":1.0251998901367188e-05}"#
        )),
        "{}",
        conflict.text()
    );
}

/// The status line and the body of the answer to `request`, sent as these very bytes.
fn raw_exchange(app: &TestApp, request: &[u8]) -> (String, String) {
    use std::io::{Read as _, Write as _};
    let mut stream = std::net::TcpStream::connect(app.address).expect("connected");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("a timeout");
    stream.write_all(request).expect("sent");
    let mut answer = Vec::new();
    let _ = stream.read_to_end(&mut answer);
    let answer = String::from_utf8_lossy(&answer).into_owned();
    let (head, body) = answer.split_once("\r\n\r\n").unwrap_or((&answer, ""));
    let status = head.lines().next().unwrap_or_default().to_owned();
    (status, body.to_owned())
}

/// Audit: the plan reads the query's raw bytes as latin-1, as Starlette does. But uvicorn (with
/// `httptools`, as the api runs) never lets a byte past ASCII reach Starlette: a request target
/// holding one is refused before any route, `400 Bad Request` with "Invalid HTTP request
/// received." (`text/plain; charset=utf-8`). Checked against the Python api run by `vt-api` on
/// a port, raw bytes over a socket. The Rust api reads the UTF-8 bytes `é` as `Ã©` and answers
/// the route's 404.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_target_with_a_byte_past_ascii_is_refused_as_uvicorn_refuses_it() {
    let api = LibraryApi::new().await;
    put(&api.folder, "notes/a.md", "# A\n");

    for target in [
        &b"/v1/library/file?path=notes/\xc3\xa9.md"[..],
        &b"/v1/library/search?q=\xc3\xa9"[..],
        &b"/v1/notebook/folders?path=\xc3\xa9"[..],
    ] {
        let mut request = b"GET ".to_vec();
        request.extend_from_slice(target);
        request.extend_from_slice(b" HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");

        let (status, body) = raw_exchange(&api.app, &request);

        assert_eq!(
            (status.as_str(), body.as_str()),
            ("HTTP/1.1 400 Bad Request", "Invalid HTTP request received."),
            "{}",
            String::from_utf8_lossy(target)
        );
    }
}
