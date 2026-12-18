//! The notebook service (`vt_api::services::notebook`), as `vt_api/services/notebook.py` keeps
//! the learning folder: the folder setting, the note a conversation leaves when it ends (into
//! `VT_NOTES_DIR` when the saved folder cannot be written), the tutor's memory, the learner's
//! material requests, the status Settings shows, the worker's start and stop, and Settings'
//! folder browser.
//!
//! The tests translate `6f457fd:services/api/tests/unit/test_notebook_service.py` and keep its
//! names (without `test_`); a parametrized test becomes a loop, or one test per case. Python's
//! in-memory `MemoryFolder` is the real local folder in a temporary directory, through
//! `notebook_support::folders::Folders`: one recorded store per root, failing as `MemoryFolder` did
//! when its folder is made unwritable or unreadable. `AppearingFolder` and `CrowdedFolder` are
//! hooks on those stores (another app writing a file right after the listing, or under each name
//! right before it is written). `DEFAULT` (`VT_NOTES_DIR`) and `SAVED` are folders in the temporary
//! directory; `~` is a fake home there (`FakeHomes`), and the api's working folder a folder there
//! too (`NotebookDeps::cwd`). The worker is `FakeNoteTaker`.
//!
//! Not translated: `test_a_job_that_cannot_be_queued_never_raises_and_keeps_the_note` (ruling:
//! enqueuing cannot fail), and `test_the_default_clock_and_ids` (the service is always handed
//! its clock and ids; the api's own are Task 20's wiring).
//!
//! Python's behaviours pinned here that its tests leave out, each checked by running the Python
//! service (3.14.10):
//! - Every status sentence and warning of a note not saved where it belongs, word for word; with
//!   the settings unreadable and `VT_NOTES_DIR` unwritable too, the status quotes the folder's
//!   whole message ("A conversation could not be saved: The learning folder could not be
//!   written: No space left on device.") and an ERROR is logged.
//! - Exactly 20 names are tried, each once and only where no file is, then "A conversation could
//!   not be saved: No free name for the note."
//! - A recovery that fails is reported as "Pending notes could not be queued at start: …",
//!   before the worker's own error and after a folder that cannot be read; the start waits for
//!   the recovery at most `RECOVERY_WAIT` (a paused clock), and `close` aborts one still going.
//! - The memory's last session: the newest done note by `started`, and on a tie the first one in
//!   the folder's order, as Python's `max`; "The tutor starts without the learning folder's
//!   memory: {error}" when it gives up.
//! - Paths are spelled as `pathlib` spells them: `Path(folder).expanduser()` for `save` and
//!   `view` (a trailing or repeated `/` and `.` parts dropped, `..` and a leading `//` kept), and
//!   `.absolute()` from the api's working folder for the browser; `~name` with no such user is
//!   "Could not determine home directory.".
//! - The browser-less refusal names the path as `Path` spells it ("/srv is not a folder that can
//!   be read (Browsing folders is not available).").
//!
//! And the Task 12 ruling: a session note whose front matter made Python raise is left out of
//! the session notes, so it no longer empties the tutor's memory.

mod notebook_support;
mod support;

#[path = "notebook_support/note_taker.rs"]
mod note_taker;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use chrono::{DateTime, FixedOffset, TimeDelta, TimeZone as _, Timelike as _};
use note_taker::FakeNoteTaker;
use notebook_support::folders::{
    FakeHomes, FaultyStore, Folders, MemorySettings, RecordingBrowser, files_under, local_folders,
    locked, saved_folder, unavailable,
};
use notebook_support::{Call, put, rel};
use support::{Line, Logs};
use tempfile::TempDir;
use vt_api::domain::notebook::frontmatter::join_front_matter;
use vt_api::domain::notebook::memory::MEMORY_MAX_CHARS;
use vt_api::domain::notebook::paths::RelPath;
use vt_api::domain::notebook::session::{
    NoteStatus, SessionRecord, read_session_meta, render_session_note,
};
use vt_api::domain::notebook::state::{
    CreatedFile, FailedRequest, MaterialKind, NotebookState, QueuedRequest, RequestSource,
    dump_state, parse_state,
};
use vt_api::ports::notebook::{Expected, FolderBrowser, FolderStore, Homes, SessionNotebook};
use vt_api::pydatetime::{LocalZone, local_zone};
use vt_api::pyyaml::Value;
use vt_api::services::folder_cache::FolderCache;
use vt_api::services::notebook::{
    NotebookDeps, NotebookError, NotebookService, RECOVERY_WAIT, Running, load_state, read_state,
    sentence,
};
use vt_api::services::provider_gate::ProviderGate;
use vt_contracts::learner::CefrLevel;
use vt_contracts::notebook::{FailedRequestView, FolderSource, NotebookSettings, NotebookView};
use vt_contracts::ws::InputSource;

const MODEL: &str = "Anthropic · claude-sonnet-4-5";

const NOTE: &str = "sessions/2026-12-01-1530.md";
const NOTE_2: &str = "sessions/2026-12-01-1530-2.md";
const STATE: &str = ".tutor/state.json";
const PROGRESS: &str = "progress.md";

const RELATIVE: &str = "The folder must be an absolute path.";
const HEADER: &str = "What you know about this learner from their learning folder:";
const INTERVIEW: &str = "Hold a job interview in English";
const FOCUS: &str = "Irregular past forms when telling stories.";
const MISTAKES_LINE: &str = "- Recurring mistakes: Irregular past simple (3 sessions)";
const NOTES_FAILED: &str = "The Notes task failed: the provider timed out.";

/// What `~name` with no such user says (Python's `RuntimeError`).
const NO_HOME: &str = "Could not determine home directory.";

/// The service's log target.
const TARGET: &str = "vt_api::services::notebook";

/// How long a step that must end may take.
const LIMIT: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------- time and notes

fn buenos_aires() -> FixedOffset {
    FixedOffset::west_opt(3 * 3600).expect("an offset")
}

fn at(day: u32, hour: u32, minute: u32, second: u32) -> DateTime<FixedOffset> {
    buenos_aires()
        .with_ymd_and_hms(2026, 12, day, hour, minute, second)
        .single()
        .expect("a time")
}

/// `STARTED`: when the conversations here start.
fn started() -> DateTime<FixedOffset> {
    at(1, 15, 30, 12)
}

/// `NOW`: the fixed clock, when every conversation here ends.
fn now() -> DateTime<FixedOffset> {
    at(1, 15, 52, 40)
}

/// The api's local zone: UTC-3. The notes here carry their own offset.
fn zone() -> LocalZone {
    local_zone(|_| FixedOffset::west_opt(3 * 3600))
}

/// `_record`: one turn, typed.
fn record_of(started: DateTime<FixedOffset>, said: &str) -> SessionRecord {
    let mut record = SessionRecord::new(started, CefrLevel::B1, MODEL.to_owned());
    record.learner("t1", said, InputSource::Text);
    record.tutor("t1", "That sounds exciting! How did it go?", false);
    record
}

fn record() -> SessionRecord {
    record_of(started(), "Yesterday I goed to an interview.")
}

fn rendered(record: &SessionRecord) -> String {
    render_session_note(record, now())
}

/// Python's `datetime.isoformat()` of a time with whole seconds.
fn isoformat(at: DateTime<FixedOffset>) -> String {
    at.format("%Y-%m-%dT%H:%M:%S%:z").to_string()
}

fn text(value: &str) -> Value {
    Value::Str(value.to_owned())
}

fn pair(key: &str, value: Value) -> (String, Value) {
    (key.to_owned(), value)
}

fn mistake(key: &str, label: &str, example: &str) -> Value {
    Value::Map(Arc::new(vec![
        (text("key"), text(key)),
        (text("label"), text(label)),
        (text("examples"), Value::Seq(Arc::new(vec![text(example)]))),
    ]))
}

/// A note the Notes pass completed, with these mistakes.
fn completed(
    started: DateTime<FixedOffset>,
    title: &str,
    summary: &str,
    topic: Option<&str>,
    mistakes: Vec<Value>,
    body: &str,
) -> String {
    let mut meta = vec![
        pair("type", text("session")),
        pair("started", text(&isoformat(started))),
        pair("ended", text(&isoformat(started + TimeDelta::minutes(20)))),
        pair("level", text("B1")),
        pair("conversation_model", text(MODEL)),
        pair("notes", text("done")),
        pair("notes_attempts", Value::Int("0".to_owned())),
        pair("notes_error", Value::Null),
        pair("title", text(title)),
        pair("summary", text(summary)),
    ];
    if let Some(topic) = topic {
        meta.push(pair("topic", text(topic)));
    }
    meta.push(pair("mistakes", Value::Seq(Arc::new(mistakes))));
    join_front_matter(&meta, body).expect("a front matter")
}

/// `_done_note`: a completed note, with the mistake every session here shares.
fn done_note(started: DateTime<FixedOffset>, summary: &str) -> String {
    completed(
        started,
        "Practising a job interview",
        summary,
        Some("job-interview"),
        vec![mistake(
            "past-simple-irregular",
            "Irregular past simple",
            "I goed → I went",
        )],
        "\n## Conversation\n\n**You:** Yesterday I goed there.\n\n",
    )
}

/// `_note_with_keys`: a completed note whose mistakes have these keys (each label is its key,
/// capitalised).
fn note_with_keys(started: DateTime<FixedOffset>, summary: &str, keys: &[String]) -> String {
    let mistakes = keys
        .iter()
        .map(|key| {
            let spaced = key.replace('-', " ");
            let mut letters = spaced.chars();
            let label = letters.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(letters).collect::<String>()
            });
            mistake(key, &label, &format!("{key}!"))
        })
        .collect();
    completed(
        started,
        "Practising",
        summary,
        None,
        mistakes,
        "\n## Conversation\n\n**You:** Hello.\n\n",
    )
}

fn queued(id: &str, text: &str, source: RequestSource, attempts: i64) -> QueuedRequest {
    QueuedRequest {
        id: id.to_owned(),
        text: text.to_owned(),
        source,
        attempts,
        error: None,
    }
}

fn failed(id: &str, text: &str, error: &str) -> FailedRequest {
    FailedRequest {
        id: id.to_owned(),
        text: text.to_owned(),
        error: error.to_owned(),
    }
}

fn failed_view(id: &str, text: &str, error: &str) -> FailedRequestView {
    FailedRequestView {
        id: id.to_owned(),
        text: text.to_owned(),
        error: error.to_owned(),
    }
}

fn created(path: &str, kind: MaterialKind, key: &str) -> CreatedFile {
    CreatedFile {
        path: path.to_owned(),
        kind,
        key: key.to_owned(),
        created: started().date_naive(),
    }
}

/// `_state(**fields)`.
fn state_text(state: &NotebookState) -> String {
    dump_state(state)
}

fn settings(folder: Option<&str>, auto_material: bool) -> NotebookSettings {
    NotebookSettings {
        folder: folder.map(str::to_owned),
        auto_material,
    }
}

fn shown(path: &Path) -> String {
    path.display().to_string()
}

// ---------------------------------------------------------------- the lab

/// The service's collaborators, on a temporary directory: `default` (`VT_NOTES_DIR`) and
/// `saved` (not made yet), the api user's `home` and the api's working folder `cwd` (made).
struct Lab {
    #[cfg_attr(not(unix), allow(dead_code, reason = "read by the Unix tests"))]
    temp: TempDir,
    default: PathBuf,
    saved: PathBuf,
    home: PathBuf,
    cwd: PathBuf,
    repository: Arc<MemorySettings>,
    folders: Arc<Folders>,
    worker: Arc<FakeNoteTaker>,
    gate: Arc<ProviderGate>,
    cache: Arc<FolderCache>,
}

impl Lab {
    fn new() -> Self {
        let temp = TempDir::new().expect("a temporary folder");
        let default = temp.path().join("srv/voice-tutor/notes");
        let saved = temp.path().join("media/usb/learning");
        let home = temp.path().join("home");
        let cwd = temp.path().join("cwd");
        fs::create_dir_all(&home).expect("the home");
        fs::create_dir_all(&cwd).expect("the working folder");
        Self {
            temp,
            default,
            saved,
            home,
            cwd,
            repository: MemorySettings::new(),
            folders: Folders::new(),
            worker: FakeNoteTaker::new(),
            gate: Arc::new(ProviderGate::new()),
            cache: Arc::new(FolderCache::new(zone())),
        }
    }

    /// The service's collaborators: the clock stopped at `NOW`, ids `id1`, `id2`, …, no
    /// browser.
    fn deps(&self) -> NotebookDeps {
        let ids = AtomicUsize::new(1);
        NotebookDeps {
            repository: Arc::clone(&self.repository) as _,
            folders: self.folders.factory(),
            default_folder: self.default.clone(),
            worker: Arc::clone(&self.worker) as _,
            gate: Arc::clone(&self.gate),
            now: Arc::new(now),
            new_id: Arc::new(move || format!("id{}", ids.fetch_add(1, Ordering::SeqCst))),
            state_lock: Arc::new(tokio::sync::Mutex::new(())),
            cache: Arc::clone(&self.cache),
            browser: None,
            homes: Arc::new(FakeHomes::new(Some(self.home.clone()))),
            cwd: self.cwd.clone(),
        }
    }

    fn service(&self) -> Arc<NotebookService> {
        NotebookService::new(self.deps())
    }

    /// The service over the local folder itself (`folders=LocalFolderStore`).
    fn local_service(&self) -> Arc<NotebookService> {
        NotebookService::new(NotebookDeps {
            folders: local_folders(),
            ..self.deps()
        })
    }

    fn browsing(&self, browser: &Arc<RecordingBrowser>) -> Arc<NotebookService> {
        NotebookService::new(NotebookDeps {
            browser: Some(Arc::clone(browser) as Arc<dyn FolderBrowser>),
            ..self.deps()
        })
    }

    fn default_store(&self) -> Arc<FaultyStore> {
        self.folders.at(&self.default)
    }

    fn saved_store(&self) -> Arc<FaultyStore> {
        self.folders.at(&self.saved)
    }

    /// The learner saved `saved` from Settings.
    fn save_the_folder(&self) {
        self.repository.set(Some(saved_folder(&self.saved)));
    }
}

/// `{root: {path: text}}`, as `Folders.every_file()` gives it.
fn every(entries: &[(&Path, &[(&str, &str)])]) -> BTreeMap<PathBuf, BTreeMap<String, String>> {
    entries
        .iter()
        .map(|(root, files)| (root.to_path_buf(), files_map(files)))
        .collect()
}

fn files_map(files: &[(&str, &str)]) -> BTreeMap<String, String> {
    files
        .iter()
        .map(|(path, text)| ((*path).to_owned(), (*text).to_owned()))
        .collect()
}

fn notes_queued(root: &Path, paths: &[&str]) -> Vec<(PathBuf, String)> {
    paths
        .iter()
        .map(|path| (root.to_path_buf(), (*path).to_owned()))
        .collect()
}

fn queued_notes(worker: &FakeNoteTaker) -> Vec<(PathBuf, String)> {
    worker
        .notes()
        .into_iter()
        .map(|(root, path)| (root, path.as_str().to_owned()))
        .collect()
}

fn lists(store: &FaultyStore) -> usize {
    store
        .calls()
        .all()
        .iter()
        .filter(|call| matches!(call, Call::List(..)))
        .count()
}

/// Reads of files directly in `sessions/`, by path.
fn session_reads(store: &FaultyStore) -> BTreeMap<String, usize> {
    store
        .calls()
        .reads()
        .into_iter()
        .filter(|(path, _)| rel(path).parent() == rel("sessions"))
        .collect()
}

fn counted(pairs: &[(&str, usize)]) -> BTreeMap<String, usize> {
    pairs
        .iter()
        .map(|(path, count)| ((*path).to_owned(), *count))
        .collect()
}

// ---------------------------------------------------------------- the service's answers

async fn view(service: &NotebookService) -> NotebookView {
    service
        .view()
        .await
        .unwrap_or_else(|error| panic!("view: {error}"))
}

async fn last_error(service: &NotebookService) -> Option<String> {
    view(service).await.last_error
}

async fn store_root(service: &NotebookService) -> PathBuf {
    service
        .store()
        .await
        .unwrap_or_else(|error| panic!("store: {error}"))
        .root()
        .to_path_buf()
}

async fn auto_material(service: &NotebookService) -> bool {
    service
        .auto_material()
        .await
        .unwrap_or_else(|error| panic!("auto_material: {error}"))
}

async fn save(service: &NotebookService, given: NotebookSettings) -> NotebookView {
    service
        .save(given)
        .await
        .unwrap_or_else(|error| panic!("save: {error}"))
}

/// The service's error, where it must refuse.
fn refused<T>(result: Result<T, NotebookError>, what: &str) -> NotebookError {
    match result {
        Ok(_) => panic!("{what}: went through where it must be refused"),
        Err(error) => error,
    }
}

/// `InvalidFolderError`'s message, where `save` must refuse.
async fn save_refused(service: &NotebookService, given: NotebookSettings) -> String {
    match refused(service.save(given).await, "save") {
        NotebookError::InvalidFolder(message) => message,
        other => panic!("save: refused otherwise than InvalidFolder: {other}"),
    }
}

/// `FolderNotListableError`'s message, where `folders` must refuse.
async fn not_listable(service: &NotebookService, path: Option<&str>) -> String {
    match refused(service.folders(path).await, "folders") {
        NotebookError::NotListable(error) => error.message,
        other => panic!("folders({path:?}): refused otherwise than NotListable: {other}"),
    }
}

async fn request(service: &NotebookService, text: &str) -> NotebookView {
    service
        .request_material(text)
        .await
        .unwrap_or_else(|error| panic!("request_material: {error}"))
}

/// `UnknownRequestError`'s message, where `dismiss` must refuse.
async fn dismiss_refused(service: &NotebookService, id: &str) -> String {
    let error = refused(service.dismiss(id).await, "dismiss");
    assert!(
        matches!(error, NotebookError::UnknownRequest(_)),
        "dismiss({id}): {error}"
    );
    error.to_string()
}

fn state_on_disk(root: &Path) -> NotebookState {
    let text = fs::read_to_string(root.join(STATE)).expect("state.json");
    parse_state(&text).expect("a readable state.json")
}

/// A WARN line of the service.
fn warning(text: &str) -> Line {
    Line {
        level: "WARN".to_owned(),
        target: TARGET.to_owned(),
        text: text.to_owned(),
    }
}

fn service_warnings(logs: &Logs) -> Vec<Line> {
    logs.warnings_from(TARGET)
}

/// `start()`, bounded: a start that waited for a recovery that hangs fails here instead of
/// hanging the tests (with a paused clock, the bound is virtual time).
async fn start(service: &Arc<NotebookService>) -> Running {
    tokio::time::timeout(LIMIT, service.start())
        .await
        .expect("the start never waits for the whole recovery")
}

/// `close()`, bounded.
async fn close(service: &NotebookService) {
    tokio::time::timeout(LIMIT, service.close())
        .await
        .expect("the close ends");
}

/// Lets spawned work go on.
async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

// ---------------------------------------------------------------- settings

#[tokio::test]
async fn view_starts_on_the_environment_folder() {
    let lab = Lab::new();
    let service = lab.service();

    assert_eq!(
        view(&service).await,
        NotebookView {
            folder: shown(&lab.default),
            folder_source: FolderSource::Environment,
            auto_material: false,
            pending_notes: 0,
            pending_requests: 0,
            failed_requests: Vec::new(),
            last_error: None,
            state_rebuilt: false,
        }
    );
    assert_eq!(store_root(&service).await, lab.default);
    assert!(!auto_material(&service).await);
}

#[cfg(unix)]
#[tokio::test]
async fn save_rejects_relative_and_expands_home() {
    let lab = Lab::new();
    let service = lab.service();

    assert_eq!(
        save_refused(&service, settings(Some("notes"), false)).await,
        RELATIVE
    );
    assert_eq!(
        refused(service.save(settings(Some("notes"), false)).await, "save").to_string(),
        RELATIVE
    );
    assert_eq!(lab.repository.saved(), None);
    assert_eq!(lab.folders.ensured(), Vec::<PathBuf>::new());

    let saved = save(&service, settings(Some("~/notes/"), true)).await;

    let expected = shown(&lab.home.join("notes"));
    assert_eq!(
        lab.repository.saved(),
        Some(settings(Some(&expected), true))
    );
    assert_eq!(
        lab.folders
            .ensured()
            .iter()
            .map(|root| shown(root))
            .collect::<Vec<_>>(),
        std::slice::from_ref(&expected)
    );
    assert_eq!(saved.folder, expected);
    assert_eq!(saved.folder_source, FolderSource::Saved);
    assert!(saved.auto_material);
    assert_eq!(view(&service).await, saved);
    assert!(auto_material(&service).await);
    assert_eq!(shown(&store_root(&service).await), expected);
}

#[tokio::test]
async fn save_rejects_every_relative_path() {
    for folder in ["notes", "notes/", "./notes", "../notes", "learning/notes"] {
        let lab = Lab::new();
        let service = lab.service();

        assert_eq!(
            save_refused(&service, settings(Some(folder), false)).await,
            RELATIVE,
            "{folder}"
        );
        assert_eq!(lab.repository.saved(), None, "{folder}");
        assert_eq!(lab.folders.ensured(), Vec::<PathBuf>::new(), "{folder}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn save_expands_home_and_drops_the_trailing_separator() {
    let lab = Lab::new();
    let srv = shown(&lab.temp.path().join("srv/learning"));
    let cases = [
        ("~".to_owned(), shown(&lab.home)),
        ("~/".to_owned(), shown(&lab.home)),
        ("~/notes".to_owned(), shown(&lab.home.join("notes"))),
        (
            "~/Documents/Learning English/".to_owned(),
            shown(&lab.home.join("Documents/Learning English")),
        ),
        (srv.clone(), srv.clone()),
        (format!("{srv}/"), srv.clone()),
    ];
    for (given, folder) in cases {
        let service = lab.service();

        let saved = save(&service, settings(Some(&given), false)).await;

        assert_eq!(
            lab.repository.saved(),
            Some(settings(Some(&folder), false)),
            "{given}"
        );
        assert_eq!(saved.folder, folder, "{given}");
        assert_eq!(saved.folder_source, FolderSource::Saved, "{given}");
    }
}

#[tokio::test]
async fn save_reports_a_folder_that_cannot_be_used() {
    let lab = Lab::new();
    let service = lab.service();
    lab.saved_store()
        .set_unwritable(Some("Read-only file system"));

    assert_eq!(
        save_refused(&service, settings(Some(&shown(&lab.saved)), false)).await,
        "The learning folder could not be used: Read-only file system."
    );
    assert_eq!(lab.repository.saved(), None);
    assert_eq!(view(&service).await.folder, shown(&lab.default));
}

#[tokio::test]
async fn save_none_goes_back_to_the_environment_folder() {
    let lab = Lab::new();
    let service = lab.service();
    lab.repository
        .set(Some(settings(Some(&shown(&lab.saved)), true)));
    assert_eq!(store_root(&service).await, lab.saved);

    let saved = save(&service, settings(None, false)).await;

    assert_eq!(lab.repository.saved(), Some(settings(None, false)));
    assert_eq!(saved.folder, shown(&lab.default));
    assert_eq!(saved.folder_source, FolderSource::Environment);
    assert!(!saved.auto_material);
    assert_eq!(store_root(&service).await, lab.default);
}

// ---------------------------------------------------------------- saving a conversation

#[tokio::test]
async fn save_session_writes_note_and_enqueues() {
    let lab = Lab::new();
    let service = lab.service();
    let record = record();

    service.save_session(record.clone()).await;

    assert_eq!(
        lab.folders.every_file(),
        every(&[(&lab.default, &[(NOTE, &rendered(&record))])])
    );
    let note = fs::read_to_string(lab.default.join(NOTE)).expect("the note");
    let meta = read_session_meta(&rel(NOTE), &note, &zone())
        .expect("a front matter")
        .expect("a session note");
    assert_eq!(meta.notes, NoteStatus::Pending);
    assert_eq!(
        lab.default_store().calls().guarded_writes(),
        [(NOTE.to_owned(), Expected::Absent)]
    ); // only where no file is
    assert_eq!(
        queued_notes(&lab.worker),
        notes_queued(&lab.default, &[NOTE])
    );
    assert_eq!(
        lab.worker.queued_before_written(),
        Vec::<(PathBuf, RelPath)>::new()
    );
    let status = view(&service).await;
    assert_eq!(status.pending_notes, 1);
    assert_eq!(status.last_error, None);
}

#[tokio::test]
async fn save_session_writes_to_the_saved_folder() {
    let lab = Lab::new();
    lab.save_the_folder();
    let service = lab.service();
    let record = record();

    service.save_session(record.clone()).await;

    assert_eq!(
        lab.folders.every_file(),
        every(&[(&lab.saved, &[(NOTE, &rendered(&record))])])
    );
    assert_eq!(queued_notes(&lab.worker), notes_queued(&lab.saved, &[NOTE]));
    assert_eq!(view(&service).await.pending_notes, 1);
}

#[tokio::test]
async fn save_session_skips_empty_conversation() {
    let lab = Lab::new();
    let service = lab.service();
    let mut record = SessionRecord::new(started(), CefrLevel::B1, MODEL.to_owned());
    record.tutor("t1", "Hi! What would you like to talk about?", false);
    assert_eq!(record.turns().len(), 0); // a reply to no learner turn is dropped

    service.save_session(record).await;

    assert_eq!(lab.folders.every_file(), BTreeMap::new());
    assert_eq!(queued_notes(&lab.worker), Vec::<(PathBuf, String)>::new());
    assert_eq!(last_error(&service).await, None);
}

#[tokio::test]
async fn same_minute_sessions_do_not_collide() {
    let lab = Lab::new();
    let service = lab.service();
    let first = record_of(started(), "The first conversation.");
    let second = record_of(
        started().with_second(48).expect("a second"),
        "The second one, in the same minute.",
    );

    service.save_session(first.clone()).await;
    service.save_session(second.clone()).await;

    assert_eq!(
        files_under(&lab.default),
        files_map(&[(NOTE, &rendered(&first)), (NOTE_2, &rendered(&second))])
    );
    assert_eq!(
        queued_notes(&lab.worker),
        notes_queued(&lab.default, &[NOTE, NOTE_2])
    );
    assert_eq!(view(&service).await.pending_notes, 2);
}

#[tokio::test]
async fn save_session_never_overwrites_a_file_already_there() {
    let lab = Lab::new();
    let service = lab.service();
    let learners = "---\ntype: session\nstarted: 2026-12-01T15:30:00-03:00\n---\nMy own notes.\n";
    put(&lab.default, NOTE, learners);
    let record = record();

    service.save_session(record.clone()).await;

    assert_eq!(
        files_under(&lab.default),
        files_map(&[(NOTE, learners), (NOTE_2, &rendered(&record))])
    );
    assert_eq!(
        queued_notes(&lab.worker),
        notes_queued(&lab.default, &[NOTE_2])
    );
}

/// "The learning folder {SAVED} could not be written ({reason}); the note was saved in
/// {DEFAULT} instead."
fn fell_back(lab: &Lab, reason: &str) -> String {
    format!(
        "The learning folder {} could not be written ({reason}); the note was saved in {} \
         instead.",
        lab.saved.display(),
        lab.default.display()
    )
}

#[tokio::test]
async fn save_session_falls_back_to_default_folder() {
    let lab = Lab::new();
    lab.save_the_folder();
    lab.saved_store().set_unwritable(Some("Permission denied"));
    let service = lab.service();
    let record = record();

    service.save_session(record.clone()).await; // never fails

    assert_eq!(
        lab.folders.every_file(),
        every(&[(&lab.default, &[(NOTE, &rendered(&record))])])
    );
    assert_eq!(
        queued_notes(&lab.worker),
        notes_queued(&lab.default, &[NOTE])
    );
    let status = view(&service).await;
    assert_eq!(
        status.last_error,
        Some(fell_back(&lab, "Permission denied"))
    );
    // The setting itself is kept: the drive may come back.
    assert_eq!(status.folder, shown(&lab.saved));
    assert_eq!(status.folder_source, FolderSource::Saved);
    assert_eq!(lab.repository.saved(), Some(saved_folder(&lab.saved)));
}

/// The real adapter: a saved folder under a file (as a path from another machine might be)
/// cannot be written, and the status says why in the system's own words.
#[cfg(unix)]
#[tokio::test]
async fn fallback_through_the_local_folder_names_the_systems_reason() {
    let lab = Lab::new();
    let blocker = lab.temp.path().join("blocker");
    fs::write(&blocker, "a file, not a folder\n").expect("the blocker");
    let saved = blocker.join("learning");
    lab.repository.set(Some(saved_folder(&saved)));
    let service = lab.local_service();
    let record = record();

    service.save_session(record.clone()).await;

    assert_eq!(
        fs::read_to_string(lab.default.join(NOTE)).expect("the note"),
        rendered(&record)
    );
    assert_eq!(
        queued_notes(&lab.worker),
        notes_queued(&lab.default, &[NOTE])
    );
    assert_eq!(
        last_error(&service).await,
        Some(format!(
            "The learning folder {} could not be written (Not a directory); the note was saved \
             in {} instead.",
            saved.display(),
            lab.default.display()
        ))
    );
}

/// A conversation that cannot be saved anywhere is reported; the warning names the folders
/// tried, in Python's words.
async fn cannot_be_saved_anywhere(saved_too: bool) {
    let lab = Lab::new();
    if saved_too {
        lab.save_the_folder();
        lab.saved_store().set_unwritable(Some("Permission denied"));
    }
    lab.default_store()
        .set_unwritable(Some("No space left on device"));
    let service = lab.service();

    let ((), logs) = support::capture(service.save_session(record())).await; // never fails

    assert_eq!(lab.folders.every_file(), BTreeMap::new());
    assert_eq!(queued_notes(&lab.worker), Vec::<(PathBuf, String)>::new());
    assert_eq!(
        last_error(&service).await,
        Some("A conversation could not be saved: No space left on device.".to_owned())
    );
    let full = "The learning folder could not be written: No space left on device.";
    let expected = if saved_too {
        format!(
            "A conversation could not be saved in {} nor {}: {full}",
            lab.saved.display(),
            lab.default.display()
        )
    } else {
        format!(
            "A conversation could not be saved in {}: {full}",
            lab.default.display()
        )
    };
    assert_eq!(service_warnings(&logs), [warning(&expected)]);
}

#[tokio::test]
async fn a_conversation_that_cannot_be_saved_anywhere_is_reported_environment_folder() {
    cannot_be_saved_anywhere(false).await;
}

#[tokio::test]
async fn a_conversation_that_cannot_be_saved_anywhere_is_reported_saved_folder_too() {
    cannot_be_saved_anywhere(true).await;
}

// ---------------------------------------------------------------- status

#[tokio::test]
async fn view_counts_pending_notes_and_requests() {
    let lab = Lab::new();
    let service = lab.service();
    let root = &lab.default;
    put(root, NOTE, &rendered(&record()));
    put(
        root,
        NOTE_2,
        &rendered(&record_of(
            started().with_second(50).expect("a second"),
            "Yesterday I goed to an interview.",
        )),
    );
    put(
        root,
        "sessions/2026-11-30-1000.md",
        &done_note(started(), "Done."),
    );
    put(
        root,
        "sessions/my-own-list.md",
        "Words I like: thrilled, eager.\n",
    );
    put(
        root,
        STATE,
        &state_text(&NotebookState {
            requests: vec![
                queued("q1", "phrasal verbs", RequestSource::Conversation, 0),
                queued("q2", "guía de entrevistas", RequestSource::Api, 2),
            ],
            failed: vec![failed("f1", "a song", "The provider timed out.")],
            ..NotebookState::default()
        }),
    );

    let status = view(&service).await;

    assert_eq!(status.pending_notes, 2);
    assert_eq!(status.pending_requests, 2);
    assert_eq!(
        status.failed_requests,
        [failed_view("f1", "a song", "The provider timed out.")]
    );
}

#[tokio::test]
async fn view_last_error_is_the_services_or_else_the_workers() {
    let lab = Lab::new();
    let service = lab.service();
    lab.worker.set_last_error(Some(NOTES_FAILED));
    lab.worker.set_state_rebuilt(true);

    let status = view(&service).await;

    assert_eq!(status.last_error.as_deref(), Some(NOTES_FAILED));
    assert!(status.state_rebuilt);

    lab.save_the_folder();
    lab.saved_store().set_unwritable(Some("Permission denied"));
    service.save_session(record()).await;

    assert_eq!(
        last_error(&service).await,
        Some(fell_back(&lab, "Permission denied"))
    );
}

// ---------------------------------------------------------------- memory

#[tokio::test]
async fn memory_reads_folder() {
    let lab = Lab::new();
    let service = lab.service();
    let root = &lab.default;
    let summaries = [
        "Hablaste de tu primer trabajo.",
        "Practicaste una entrevista de trabajo.",
        "Contaste tu experiencia en ventas.",
    ];
    for (back, summary) in [3, 2, 1].into_iter().zip(summaries) {
        let day = started() - TimeDelta::days(back);
        put(
            root,
            &format!("sessions/{}.md", day.format("%Y-%m-%d-%H%M")),
            &done_note(day, summary),
        );
    }
    put(root, NOTE, &rendered(&record())); // the newest, not done: no summary
    put(
        root,
        PROGRESS,
        &format!(
            "---\ntype: progress\ngoals:\n- id: g1\n  title: {INTERVIEW}\n  status: active\n  \
             since: 2026-11-20\n- id: g2\n  title: Learn phrasal verbs\n  status: done\n  \
             since: 2026-11-01\nfocus: {FOCUS}\n---\n\nMy own notes about goals.\n"
        ),
    );

    let memory = service.memory().await;

    assert_eq!(
        memory.lines().collect::<Vec<_>>(),
        [
            HEADER.to_owned(),
            format!("- Goals: {INTERVIEW}"),
            format!("- Focus: {FOCUS}"),
            MISTAKES_LINE.to_owned(),
            format!("- Last session: {}", summaries[2]),
        ]
    );

    // A broken progress.md (the learner's typo) costs the goals, not the rest.
    put(root, PROGRESS, &format!("---\ngoals: [{INTERVIEW}\n---\n"));

    assert_eq!(
        service.memory().await.lines().collect::<Vec<_>>(),
        [
            HEADER.to_owned(),
            MISTAKES_LINE.to_owned(),
            format!("- Last session: {}", summaries[2]),
        ]
    );
}

#[tokio::test]
async fn memory_is_empty_with_nothing_to_say_or_an_unreadable_folder() {
    let lab = Lab::new();
    let service = lab.service();
    assert_eq!(service.memory().await, "");

    put(
        &lab.default,
        "sessions/2026-11-30-1000.md",
        &done_note(started(), "Done."),
    );
    lab.default_store()
        .set_unreadable(Some("Permission denied"));

    assert_eq!(service.memory().await, ""); // never fails
}

// ---------------------------------------------------------------- material requests

#[tokio::test]
async fn request_and_dismiss() {
    let lab = Lab::new();
    let service = lab.service();

    let status = request(&service, "phrasal verbs").await;

    let state = state_on_disk(&lab.default);
    assert_eq!(
        state.requests,
        [queued("id1", "phrasal verbs", RequestSource::Api, 0)]
    );
    assert_eq!(lab.worker.requests(), std::slice::from_ref(&lab.default));
    assert_eq!(status.pending_requests, 1);
    assert_eq!(view(&service).await.pending_requests, 1);

    assert_eq!(
        dismiss_refused(&service, "missing").await,
        "No failed request with id missing."
    );
    assert_eq!(state_on_disk(&lab.default), state);
}

#[tokio::test]
async fn request_keeps_what_state_json_already_holds() {
    let lab = Lab::new();
    lab.save_the_folder();
    let service = lab.service();
    let made = created("exercises/articles.md", MaterialKind::Exercises, "articles");
    let waiting = queued("q1", "articles", RequestSource::Conversation, 1);
    let song = failed("f1", "a song", "The provider timed out.");
    put(
        &lab.saved,
        STATE,
        &state_text(&NotebookState {
            created: vec![made.clone()],
            requests: vec![waiting.clone()],
            failed: vec![song.clone()],
            ..NotebookState::default()
        }),
    );

    let status = request(&service, "guía de entrevistas").await;

    let state = state_on_disk(&lab.saved);
    assert_eq!(state.created, [made]);
    assert_eq!(state.failed, [song]);
    assert_eq!(
        state.requests,
        [
            waiting,
            queued("id1", "guía de entrevistas", RequestSource::Api, 0),
        ]
    );
    assert_eq!(lab.worker.requests(), std::slice::from_ref(&lab.saved));
    assert_eq!(status.pending_requests, 2);
    assert_eq!(files_under(&lab.default), BTreeMap::new());
}

#[tokio::test]
async fn dismiss_removes_a_failed_request() {
    let lab = Lab::new();
    let service = lab.service();
    let made = created(
        "guides/work/interviews.md",
        MaterialKind::Guide,
        "interviews",
    );
    let waiting = queued("q1", "articles", RequestSource::Api, 0);
    let song = failed("f1", "a song", "The provider timed out.");
    let poem = failed("f2", "a poem", "The answer was not valid JSON.");
    put(
        &lab.default,
        STATE,
        &state_text(&NotebookState {
            created: vec![made.clone()],
            requests: vec![waiting.clone()],
            failed: vec![song, poem.clone()],
            ..NotebookState::default()
        }),
    );

    let status = service
        .dismiss("f1")
        .await
        .unwrap_or_else(|error| panic!("dismiss: {error}"));

    assert_eq!(
        status.failed_requests,
        [failed_view(
            "f2",
            "a poem",
            "The answer was not valid JSON."
        )]
    );
    let state = state_on_disk(&lab.default);
    assert_eq!(state.failed, [poem]);
    assert_eq!(state.requests, [waiting]);
    assert_eq!(state.created, [made]);
    assert_eq!(lab.worker.requests(), Vec::<PathBuf>::new()); // dismissing queues nothing

    dismiss_refused(&service, "f1").await; // already gone
}

// ---------------------------------------------------------------- the worker and the gate

#[tokio::test]
async fn start_recovers_the_folder_and_aclose_stops_the_worker() {
    let lab = Lab::new();
    lab.save_the_folder();
    let service = lab.service();

    let _running = start(&service).await;
    tokio::time::timeout(Duration::from_secs(1), lab.worker.running(1))
        .await
        .expect("the worker runs");

    assert_eq!(lab.worker.recovered(), std::slice::from_ref(&lab.saved));
    assert_eq!(lab.worker.stopped(), 0);

    close(&service).await;

    assert_eq!(lab.worker.stopped(), 1);
    assert_eq!(lab.worker.going(), 0);
}

#[tokio::test]
async fn conversations_open_and_close_the_gate() {
    let lab = Lab::new();
    let service = lab.service();

    service.conversation_opened("environment");

    assert!(lab.gate.busy("environment"));
    assert!(!lab.gate.busy("p1"));

    service.conversation_closed("environment");

    assert!(!lab.gate.busy("environment"));
}

// ---------------------------------------------------------------- audit (Task 6): the view

/// Ruling (Task 6): a folder that cannot be read is reported in `last_error`, with zero counts,
/// instead of a 500 on `GET /v1/notebook`. It comes before the worker's error.
#[tokio::test]
async fn view_reports_a_folder_that_cannot_be_read() {
    let lab = Lab::new();
    let service = lab.service();
    put(&lab.default, NOTE, &rendered(&record()));
    put(
        &lab.default,
        STATE,
        &state_text(&NotebookState {
            requests: vec![queued("q1", "articles", RequestSource::Api, 0)],
            ..NotebookState::default()
        }),
    );
    lab.default_store()
        .set_unreadable(Some("Permission denied"));
    lab.worker.set_last_error(Some(NOTES_FAILED));

    assert_eq!(
        view(&service).await,
        NotebookView {
            folder: shown(&lab.default),
            folder_source: FolderSource::Environment,
            auto_material: false,
            pending_notes: 0,
            pending_requests: 0,
            failed_requests: Vec::new(),
            last_error: Some(format!(
                "The learning folder {} cannot be read (Permission denied).",
                lab.default.display()
            )),
            state_rebuilt: false,
        }
    );

    lab.default_store().set_unreadable(None); // the drive is back

    let status = view(&service).await;
    assert_eq!(status.last_error.as_deref(), Some(NOTES_FAILED));
    assert_eq!((status.pending_notes, status.pending_requests), (1, 1));
}

/// A `state.json` the learner broke by hand reads as an empty one (the worker rebuilds and
/// reports it on its next pass); dismissing anything then finds nothing and writes nothing.
#[tokio::test]
async fn view_survives_a_broken_state_json() {
    let lab = Lab::new();
    let service = lab.service();
    let broken = "{\"version\": 1, \"failed\": [{\"id\": \"f1\", \"text\": \"a song\", \"error\": \
                  \"Timed out.\"}]";
    put(&lab.default, NOTE, &rendered(&record()));
    put(&lab.default, STATE, broken);

    let status = view(&service).await;

    assert_eq!(status.pending_notes, 1);
    assert_eq!(status.pending_requests, 0);
    assert_eq!(status.failed_requests, Vec::<FailedRequestView>::new());
    assert_eq!(status.last_error, None);

    assert_eq!(
        dismiss_refused(&service, "f1").await,
        "No failed request with id f1."
    );
    assert_eq!(
        fs::read_to_string(lab.default.join(STATE)).expect("state.json"),
        broken
    );
    assert_eq!(lab.worker.requests(), Vec::<PathBuf>::new());
}

#[cfg(unix)]
fn link_dir(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link)
        .unwrap_or_else(|error| panic!("{}: {error}", link.display()));
}

/// A vault whose `sessions` folder is a link to another drive: the adapter refuses every path
/// through it (nothing outside the folder is read), and the view says so, as for any folder
/// that cannot be read, not a 500.
#[cfg(unix)]
#[tokio::test]
async fn view_reports_a_folder_whose_sessions_lead_outside() {
    let lab = Lab::new();
    let saved = lab.temp.path().join("vault");
    let elsewhere = lab.temp.path().join("elsewhere");
    fs::create_dir(&saved).expect("the vault");
    fs::create_dir(&elsewhere).expect("the other drive");
    fs::write(elsewhere.join("2026-12-01-1530.md"), rendered(&record())).expect("a note");
    link_dir(&elsewhere, &saved.join("sessions"));
    lab.repository.set(Some(saved_folder(&saved)));
    let service = lab.local_service();

    let status = view(&service).await;

    assert_eq!(status.folder, shown(&saved));
    assert_eq!(status.pending_notes, 0);
    let error = status.last_error.expect("an error");
    assert!(
        error.starts_with(&format!(
            "The learning folder {} cannot be read",
            saved.display()
        )),
        "{error}"
    );
}

// ---------------------------------------------------------------- audit: never lost

/// Listing `sessions/` is the first thing a save does; a folder that cannot even be read
/// (permissions changed) falls back like one that cannot be written.
#[tokio::test]
async fn save_session_falls_back_when_the_saved_folder_cannot_be_listed() {
    let lab = Lab::new();
    lab.save_the_folder();
    lab.saved_store().set_unreadable(Some("Permission denied"));
    let service = lab.service();
    let record = record();

    service.save_session(record.clone()).await;

    assert_eq!(
        lab.folders.every_file(),
        every(&[(&lab.default, &[(NOTE, &rendered(&record))])])
    );
    assert_eq!(
        queued_notes(&lab.worker),
        notes_queued(&lab.default, &[NOTE])
    );
    assert_eq!(
        last_error(&service).await,
        Some(fell_back(&lab, "Permission denied"))
    );
}

/// Anti-goal: a conversation that ended is lost. The saved vault's `sessions` is a link to
/// another drive, so the adapter refuses to write through it. That folder cannot be written:
/// the note goes to `VT_NOTES_DIR`, and the status says where and why.
#[cfg(unix)]
#[tokio::test]
async fn save_session_falls_back_when_the_saved_folders_sessions_lead_outside() {
    let lab = Lab::new();
    let saved = lab.temp.path().join("vault");
    let elsewhere = lab.temp.path().join("elsewhere");
    fs::create_dir(&saved).expect("the vault");
    fs::create_dir(&elsewhere).expect("the other drive");
    link_dir(&elsewhere, &saved.join("sessions"));
    lab.repository.set(Some(saved_folder(&saved)));
    let service = lab.local_service();
    let record = record();

    service.save_session(record.clone()).await; // never fails

    assert_eq!(files_under(&elsewhere), BTreeMap::new()); // nothing written outside
    assert_eq!(
        fs::read_to_string(lab.default.join(NOTE)).expect("the note"),
        rendered(&record)
    );
    assert_eq!(
        queued_notes(&lab.worker),
        notes_queued(&lab.default, &[NOTE])
    );
    let error = last_error(&service).await.expect("an error");
    assert!(
        error.starts_with(&format!(
            "The learning folder {} could not be written",
            saved.display()
        )),
        "{error}"
    );
    assert!(
        error.ends_with(&format!(
            "the note was saved in {} instead.",
            lab.default.display()
        )),
        "{error}"
    );
}

/// Anti-goal: a conversation that ended is lost. Seven conversations started in the same minute
/// close together (the api shutting down closes every socket at once): with the real adapter,
/// each note is on disk under its own name, and each is queued once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn conversations_ending_together_in_the_same_minute_are_all_saved() {
    let lab = Lab::new();
    let service = lab.local_service();
    let records: Vec<SessionRecord> = (5..60)
        .step_by(9)
        .enumerate()
        .map(|(number, second)| {
            record_of(
                started().with_second(second).expect("a second"),
                &format!("Conversation number {}.", number + 1),
            )
        })
        .collect();
    assert_eq!(records.len(), 7);

    let saving: Vec<_> = records
        .iter()
        .cloned()
        .map(|record| {
            let service = Arc::clone(&service);
            tokio::spawn(async move { service.save_session(record).await })
        })
        .collect();
    for saved in saving {
        tokio::time::timeout(LIMIT, saved)
            .await
            .expect("saved in time")
            .expect("the save's task");
    }

    let sessions = lab.default.join("sessions");
    let mut names: Vec<String> = fs::read_dir(&sessions)
        .expect("sessions/")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    let mut expected: Vec<String> = std::iter::once("2026-12-01-1530.md".to_owned())
        .chain((2..8).map(|number| format!("2026-12-01-1530-{number}.md")))
        .collect();
    expected.sort();
    assert_eq!(names, expected);
    let mut texts: Vec<String> = files_under(&sessions).into_values().collect();
    texts.sort();
    let mut written: Vec<String> = records.iter().map(rendered).collect();
    written.sort();
    assert_eq!(texts, written);
    let queued: Vec<String> = lab
        .worker
        .notes()
        .into_iter()
        .map(|(_, path)| path.as_str().to_owned())
        .collect();
    let unique: std::collections::BTreeSet<&String> = queued.iter().collect();
    assert_eq!((queued.len(), unique.len()), (7, 7));
    assert_eq!(
        lab.worker.queued_before_written(),
        Vec::<(PathBuf, RelPath)>::new()
    );
    assert_eq!(last_error(&service).await, None);
}

/// Ruling (Task 6): a name taken between listing and writing is not overwritten; the next free
/// name is used (Python's `AppearingFolder`: the learner's file appears right after `sessions/`
/// was listed).
#[tokio::test]
async fn a_file_that_appears_while_saving_is_never_overwritten() {
    let lab = Lab::new();
    let service = lab.service();
    let learners = "My own notes, saved a moment ago.\n";
    let root = lab.default.clone();
    let appeared = AtomicUsize::new(0);
    lab.default_store().run_after(move |call| {
        if matches!(call, Call::List(..)) && appeared.fetch_add(1, Ordering::SeqCst) == 0 {
            put(&root, NOTE, learners);
        }
    });
    let record = record();

    service.save_session(record.clone()).await;

    assert_eq!(
        files_under(&lab.default),
        files_map(&[(NOTE, learners), (NOTE_2, &rendered(&record))])
    );
    assert_eq!(
        lab.default_store().calls().guarded_writes(),
        [
            (NOTE.to_owned(), Expected::Absent),
            (NOTE_2.to_owned(), Expected::Absent),
        ]
    );
    assert_eq!(
        queued_notes(&lab.worker),
        notes_queued(&lab.default, &[NOTE_2])
    );
    assert_eq!(last_error(&service).await, None);
}

/// What another app writes under each name the service tries.
const SOMEONE_ELSES: &str = "Someone else's note.\n";

/// Python's `CrowdedFolder`: every name the service tries is taken by the time it writes (here,
/// another app writes under it right before).
fn crowd(store: &FaultyStore, root: &Path) {
    let root = root.to_path_buf();
    store.run_before(move |call| {
        if let Call::WriteIfUnchanged(path, _) = call {
            put(&root, path.as_str(), SOMEONE_ELSES);
        }
    });
}

/// The retries are bounded: 20 names, each tried once and only where no file is; nothing is
/// overwritten or queued, and the status says the conversation was not saved.
#[tokio::test]
async fn a_folder_with_no_free_name_gives_up() {
    let lab = Lab::new();
    let service = lab.service();
    crowd(&lab.default_store(), &lab.default);

    let ((), logs) = support::capture(service.save_session(record())).await; // never fails

    let guarded = lab.default_store().calls().guarded_writes();
    let tried: std::collections::BTreeSet<&String> = guarded.iter().map(|(path, _)| path).collect();
    assert_eq!((guarded.len(), tried.len()), (20, 20));
    assert!(
        guarded
            .iter()
            .all(|(_, expected)| *expected == Expected::Absent)
    );
    let on_disk = files_under(&lab.default);
    assert_eq!(on_disk.len(), 20);
    assert!(on_disk.values().all(|text| text == SOMEONE_ELSES));
    assert_eq!(queued_notes(&lab.worker), Vec::<(PathBuf, String)>::new());
    assert_eq!(
        last_error(&service).await,
        Some("A conversation could not be saved: No free name for the note.".to_owned())
    );
    assert_eq!(
        service_warnings(&logs),
        [warning(&format!(
            "A conversation could not be saved in {}: No free name for the note",
            lab.default.display()
        ))]
    );
}

/// `f"…: {reason}."` around a reason that is a sentence already gives "note.." in Settings.
#[tokio::test]
async fn the_status_sentence_ends_in_one_period() {
    let lab = Lab::new();
    let service = lab.service();
    crowd(&lab.default_store(), &lab.default);

    service.save_session(record()).await;

    let error = last_error(&service).await.expect("an error");
    assert!(!error.ends_with(".."), "{error}");
}

#[tokio::test]
async fn a_saved_folder_with_no_free_name_falls_back() {
    let lab = Lab::new();
    lab.save_the_folder();
    crowd(&lab.saved_store(), &lab.saved);
    let service = lab.service();
    let record = record();

    service.save_session(record.clone()).await;

    assert_eq!(
        files_under(&lab.default),
        files_map(&[(NOTE, &rendered(&record))])
    );
    assert_eq!(
        queued_notes(&lab.worker),
        notes_queued(&lab.default, &[NOTE])
    );
    assert_eq!(
        last_error(&service).await,
        Some(fell_back(&lab, "No free name for the note"))
    );
}

/// The learner saved `VT_NOTES_DIR` itself (with a trailing slash): there is nowhere else to go,
/// and the status does not claim the note went to the same folder "instead".
#[tokio::test]
async fn a_saved_folder_that_is_the_default_is_not_tried_twice() {
    let lab = Lab::new();
    lab.repository.set(Some(settings(
        Some(&format!("{}/", lab.default.display())),
        false,
    )));
    lab.default_store()
        .set_unwritable(Some("No space left on device"));
    let service = lab.service();

    service.save_session(record()).await;

    assert_eq!(lists(&lab.default_store()), 1); // one attempt: the same folder is not tried again
    assert_eq!(lab.folders.every_file(), BTreeMap::new());
    assert_eq!(queued_notes(&lab.worker), Vec::<(PathBuf, String)>::new());
    assert_eq!(
        last_error(&service).await,
        Some("A conversation could not be saved: No space left on device.".to_owned())
    );
}

/// Anti-goal: a conversation that ended is lost. A settings database that cannot be read must
/// not take the conversation with it while `VT_NOTES_DIR` can be written.
#[tokio::test]
async fn save_session_still_saves_when_the_settings_cannot_be_read() {
    let lab = Lab::new();
    lab.save_the_folder();
    lab.repository.fail_loads(1);
    let service = lab.service();
    let record = record();

    let ((), logs) = support::capture(service.save_session(record.clone())).await; // never fails

    assert_eq!(
        files_under(&lab.default),
        files_map(&[(NOTE, &rendered(&record))])
    );
    assert_eq!(
        queued_notes(&lab.worker),
        notes_queued(&lab.default, &[NOTE])
    );
    let error = last_error(&service).await.expect("an error");
    assert!(error.contains(&shown(&lab.default)), "{error}");
    // Pinned: the words of the status and of the warning.
    let cause = locked().to_string();
    assert_eq!(
        error,
        format!(
            "The saved settings could not be read ({}); the note was saved in {}.",
            cause.trim_end_matches(['.', ' ']),
            lab.default.display()
        )
    );
    assert_eq!(
        service_warnings(&logs),
        [warning(&format!(
            "The saved learning folder could not be read: {cause}"
        ))]
    );
}

/// Ruling (Task 6): the service's own error (fallback, or not saved) clears on the next note
/// saved in the folder in use; until then it comes before the worker's.
#[tokio::test]
async fn the_status_error_clears_once_a_note_is_saved_again() {
    let lab = Lab::new();
    lab.worker.set_last_error(Some(NOTES_FAILED));
    lab.save_the_folder();
    lab.saved_store().set_unwritable(Some("Permission denied"));
    let service = lab.service();
    let fallback = fell_back(&lab, "Permission denied");

    service.save_session(record_of(started(), "First.")).await;
    assert_eq!(last_error(&service).await, Some(fallback.clone()));

    let silent = SessionRecord::new(started(), CefrLevel::B1, MODEL.to_owned());
    service.save_session(silent).await; // nothing said: nothing saved, nothing cleared
    assert_eq!(last_error(&service).await, Some(fallback));

    lab.default_store()
        .set_unwritable(Some("No space left on device"));
    service.save_session(record_of(started(), "Second.")).await;
    assert_eq!(
        last_error(&service).await,
        Some("A conversation could not be saved: No space left on device.".to_owned())
    );

    lab.saved_store().set_unwritable(None); // the drive is back
    let record = record_of(started().with_hour(16).expect("an hour"), "Third.");
    service.save_session(record.clone()).await;

    assert_eq!(
        files_under(&lab.saved),
        files_map(&[("sessions/2026-12-01-1630.md", &rendered(&record))])
    );
    assert_eq!(last_error(&service).await.as_deref(), Some(NOTES_FAILED));
}

// ---------------------------------------------------------------- audit: memory

/// `memory()` never fails (`""` on any error): a conversation must start even when the
/// settings database is locked.
#[tokio::test]
async fn memory_never_raises_when_the_settings_cannot_be_read() {
    let lab = Lab::new();
    put(&lab.default, NOTE, &done_note(started(), "Done."));
    lab.repository.fail_loads(1);
    let service = lab.service();

    let (memory, logs) = support::capture(service.memory()).await;

    assert_eq!(memory, "");
    assert_eq!(
        service_warnings(&logs),
        [warning(&format!(
            "The tutor starts without the learning folder's memory: {}",
            locked()
        ))]
    );
}

/// Months of practice: 60 notes, 30 mistake keys, a dozen long goals, a long last summary and
/// some of the learner's own files in `sessions/`. The block keeps its limits.
#[tokio::test]
async fn memory_of_a_large_folder_stays_within_its_cap() {
    let lab = Lab::new();
    let service = lab.service();
    let root = &lab.default;
    let first = started() - TimeDelta::days(60);
    for day in 0..60 {
        let started = first + TimeDelta::days(day);
        let keys = [
            "past-simple-irregular".to_owned(),
            format!("topic-{:02}", day % 30),
        ];
        put(
            root,
            &format!("sessions/{}.md", started.format("%Y-%m-%d-%H%M")),
            &note_with_keys(started, &format!("Session {day}."), &keys),
        );
    }
    let newest = started() - TimeDelta::hours(1);
    let long_summary = "Hablaste de tu trabajo. ".repeat(150);
    put(
        root,
        NOTE,
        &note_with_keys(newest, &long_summary, &["articles".to_owned()]),
    );
    put(
        root,
        "sessions/my-own-list.md",
        "Words I like: thrilled, eager.\n",
    );
    put(root, "sessions/broken.md", "---\ntype: [session\n---\n");
    put(root, "sessions/index.json", "{}");
    let mut goals = String::new();
    for number in 0..12 {
        let _ = write!(
            goals,
            "- id: g{number}\n  title: Goal {number:02} {}\n  status: active\n  since: 2026-11-01\n",
            "x".repeat(180)
        );
    }
    put(
        root,
        PROGRESS,
        &format!("---\ntype: progress\ngoals:\n{goals}focus: {FOCUS}\n---\n"),
    );

    let memory = service.memory().await;

    assert!(memory.chars().count() <= MEMORY_MAX_CHARS);
    let lines: Vec<&str> = memory.lines().collect();
    assert_eq!(lines[0], HEADER);
    let goals_line = lines
        .iter()
        .find(|line| line.starts_with("- Goals: "))
        .expect("the goals");
    assert_eq!(goals_line.matches("Goal ").count(), 5);
    assert!(lines.contains(&format!("- Focus: {FOCUS}").as_str()));
    let mistakes = lines
        .iter()
        .find(|line| line.starts_with("- Recurring mistakes: "))
        .expect("the mistakes");
    assert!(
        mistakes.starts_with("- Recurring mistakes: Past simple irregular (60 sessions); "),
        "{mistakes}"
    );
    assert_eq!(
        mistakes.matches(" sessions)").count() + mistakes.matches(" session)").count(),
        5
    );
    assert!(
        lines
            .last()
            .expect("a last line")
            .starts_with("- Last session: Hablaste de tu trabajo.")
    );
}

/// The learner renamed their notes, so file names no longer follow the dates: the last session
/// is the latest `started` with `notes: done`.
#[tokio::test]
async fn memory_takes_the_newest_done_summary_by_start_time() {
    let lab = Lab::new();
    let service = lab.service();
    let root = &lab.default;
    put(
        root,
        "sessions/aa-latest.md",
        &done_note(started(), "The latest."),
    );
    put(
        root,
        "sessions/zz-oldest.md",
        &done_note(started() - TimeDelta::days(9), "The oldest."),
    );
    put(
        root,
        "sessions/mm-middle.md",
        &done_note(started() - TimeDelta::days(2), "The middle one."),
    );
    put(
        root,
        NOTE_2,
        &rendered(&record_of(
            started() + TimeDelta::days(1),
            "Yesterday I goed to an interview.",
        )),
    ); // pending

    let memory = service.memory().await;

    assert_eq!(memory.lines().last(), Some("- Last session: The latest."));
}

// ---------------------------------------------------------------- audit: requests

/// Spec (`.tutor/state.json`): a broken file is rebuilt and the agent reports that it was
/// rebuilt. Here the service rebuilds it to queue the request, so it says so, and the flag stays
/// set. The request itself is never refused.
#[tokio::test]
async fn request_on_a_broken_state_json_is_queued_and_the_rebuild_reported() {
    let lab = Lab::new();
    let service = lab.service();
    put(
        &lab.default,
        STATE,
        "{\"version\": 1, \"failed\": [{\"id\": \"f1\", \"text\": \"a song\", \"error\": \"Timed \
         out.\"}],\n\"requests\": []",
    );

    let (status, logs) = support::capture(request(&service, "phrasal verbs")).await;

    assert_eq!(
        state_on_disk(&lab.default).requests,
        [queued("id1", "phrasal verbs", RequestSource::Api, 0)]
    );
    assert_eq!(lab.worker.requests(), std::slice::from_ref(&lab.default));
    assert_eq!(status.pending_requests, 1);
    assert!(status.state_rebuilt);
    assert!(view(&service).await.state_rebuilt);
    assert_eq!(
        service_warnings(&logs),
        [warning(
            ".tutor/state.json was broken: rebuilt to queue a request"
        )]
    );

    request(&service, "articles").await; // a good state.json now: the flag stays
    assert!(view(&service).await.state_rebuilt);
}

/// A request that cannot be stored is not reported as queued, and the worker gets no job.
#[tokio::test]
async fn request_material_propagates_a_folder_that_cannot_be_written() {
    let lab = Lab::new();
    let service = lab.service();
    lab.default_store()
        .set_unwritable(Some("Read-only file system"));

    let error = refused(
        service.request_material("phrasal verbs").await,
        "request_material",
    );

    match error {
        NotebookError::Folder(error) => {
            assert_eq!(error, unavailable("written", "Read-only file system"));
        }
        other => panic!("refused otherwise than Folder: {other}"),
    }
    assert_eq!(lab.worker.requests(), Vec::<PathBuf>::new());
    assert_eq!(lab.folders.every_file(), BTreeMap::new());
}

// ---------------------------------------------------------------- audit: the lifecycle

#[tokio::test]
async fn aclose_before_start_and_twice_is_harmless() {
    let lab = Lab::new();
    let service = lab.service();

    close(&service).await; // never started

    let _running = start(&service).await;
    close(&service).await;
    close(&service).await; // already stopped
}

/// Spec: one worker, one job at a time. A second `start()` must not leave a second loop that
/// `close()` never stops.
#[tokio::test]
async fn start_twice_runs_one_worker() {
    let lab = Lab::new();
    let service = lab.service();

    let _first = start(&service).await;
    let _second = start(&service).await;
    settle().await;

    assert_eq!(lab.worker.going(), 1);
    assert_eq!(lab.worker.started(), 1);

    close(&service).await;

    assert_eq!(lab.worker.going(), 0);
}

/// The saved folder cannot be read when the api starts: the api must still start, or the
/// learner cannot even reach Settings to change the folder. The worker runs.
#[tokio::test]
async fn start_runs_the_worker_even_when_recovery_fails() {
    let lab = Lab::new();
    lab.save_the_folder();
    lab.worker
        .fail_recovery(unavailable("read", "Permission denied"));
    let service = lab.service();

    let _running = start(&service).await; // never fails
    tokio::time::timeout(Duration::from_secs(1), lab.worker.running(1))
        .await
        .expect("the worker runs");

    assert_eq!(lab.worker.recovered(), std::slice::from_ref(&lab.saved));
    close(&service).await;
}

// ---------------------------------------------------------------- the read cache

/// The cache given is the one used, shared with the library's readers: after one of them warmed
/// it, `view()` twice and then `memory()` read no session file again; the learner's own file in
/// `sessions/` is not read again either. Once the note-taker completes a note, that note alone
/// is read once more.
#[tokio::test]
async fn session_metas_use_the_cache() {
    let lab = Lab::new();
    let root = &lab.default;
    let older = "sessions/2026-11-30-1000.md";
    let own = "sessions/my-own-list.md";
    put(
        root,
        older,
        &done_note(
            started() - TimeDelta::days(1),
            "Practicaste una entrevista.",
        ),
    );
    put(root, NOTE, &rendered(&record()));
    put(root, own, "Words I like: thrilled, eager.\n");
    let store = lab.default_store();
    let warmed = lab
        .cache
        .session_metas(&*store)
        .await
        .unwrap_or_else(|error| panic!("session_metas: {error}")); // the library's panel, say
    let service = lab.service();
    assert!(Arc::ptr_eq(&service.cache(), &lab.cache));

    let first = view(&service).await;
    let second = view(&service).await;
    let memory = service.memory().await;

    let mut paths: Vec<String> = warmed.iter().map(|meta| meta.path.to_string()).collect();
    paths.sort();
    assert_eq!(paths, [older, NOTE]);
    assert_eq!((first.pending_notes, second.pending_notes), (1, 1));
    assert_eq!(
        memory.lines().last(),
        Some("- Last session: Practicaste una entrevista.")
    );
    assert_eq!(
        session_reads(&store),
        counted(&[(older, 1), (NOTE, 1), (own, 1)])
    );

    put(
        root,
        NOTE,
        &done_note(started(), "Hablaste de tu primer trabajo."),
    );

    assert_eq!(view(&service).await.pending_notes, 0);
    assert_eq!(
        service.memory().await.lines().last(),
        Some("- Last session: Hablaste de tu primer trabajo.")
    );
    assert_eq!(
        session_reads(&store),
        counted(&[(older, 1), (NOTE, 2), (own, 1)])
    );
}

/// The service keeps the cache it is given (Python made one when given none): the second look
/// at the folder reads nothing again.
#[tokio::test]
async fn the_service_keeps_a_cache_of_its_own() {
    let lab = Lab::new();
    let service = lab.service();
    put(&lab.default, NOTE, &rendered(&record()));

    assert_eq!(view(&service).await.pending_notes, 1);
    assert_eq!(view(&service).await.pending_notes, 1);
    assert_eq!(service.memory().await, "");

    assert_eq!(session_reads(&lab.default_store()), counted(&[(NOTE, 1)]));
}

/// Review Focus 5: the folder is switched in Settings while the cache is warm. The status and
/// the memory then count only the new folder's notes, though both hold the same names.
#[tokio::test]
async fn the_status_never_shows_the_old_folders_notes() {
    let lab = Lab::new();
    let service = lab.service();
    put(&lab.default, NOTE, &rendered(&record()));
    put(
        &lab.saved,
        NOTE,
        &done_note(started(), "En la carpeta nueva."),
    );
    assert_eq!(view(&service).await.pending_notes, 1);
    assert_eq!(service.memory().await, "");

    lab.save_the_folder();

    assert_eq!(view(&service).await.pending_notes, 0);
    assert_eq!(
        service.memory().await.lines().last(),
        Some("- Last session: En la carpeta nueva.")
    );
}

// ---------------------------------------------------------------- the folder browser

/// A service built without a folder browser answers the route's 422, never a 500. Pinned: the
/// path named as `Path(path or ".")` spells it.
#[tokio::test]
async fn folders_without_a_browser_cannot_be_listed() {
    let lab = Lab::new();
    let service = lab.service();
    for (path, named) in [(None, "."), (Some("/srv"), "/srv"), (Some("~"), "~")] {
        let message = not_listable(&service, path).await;

        assert!(
            message.contains("Browsing folders is not available"),
            "{message}"
        );
        assert_eq!(
            message,
            format!(
                "{named} is not a folder that can be read (Browsing folders is not available)."
            )
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn folders_expand_the_api_users_home() {
    for (given, listed) in [("~", ""), ("~/Documents", "Documents"), ("~/", "")] {
        let lab = Lab::new();
        let browser = RecordingBrowser::new();

        let listing = lab
            .browsing(&browser)
            .folders(Some(given))
            .await
            .unwrap_or_else(|error| panic!("folders({given}): {error}"));

        let expected = if listed.is_empty() {
            shown(&lab.home)
        } else {
            shown(&lab.home.join(listed))
        };
        assert_eq!(browser.asked(), std::slice::from_ref(&expected), "{given}");
        assert_eq!(listing.path, expected, "{given}");
    }
}

/// `~someone` with no such user: the reason, and no other folder listed instead.
#[tokio::test]
async fn folders_of_an_unknown_users_home_cannot_be_listed() {
    let lab = Lab::new();
    let browser = RecordingBrowser::new();

    let message = not_listable(&lab.browsing(&browser), Some("~no-such-user-for-the-tests")).await;

    assert!(message.contains("~no-such-user-for-the-tests"), "{message}");
    assert_eq!(
        message,
        "~no-such-user-for-the-tests is not a folder that can be read (Could not determine home \
         directory)."
    );
    assert_eq!(browser.asked(), Vec::<String>::new());
}

#[cfg(unix)]
#[tokio::test]
async fn folders_of_a_relative_path_start_where_the_api_runs() {
    let lab = Lab::new();
    let browser = RecordingBrowser::new();

    let listing = lab
        .browsing(&browser)
        .folders(Some("data/notes"))
        .await
        .unwrap_or_else(|error| panic!("folders: {error}"));

    let expected = shown(&lab.cwd.join("data/notes"));
    assert_eq!(browser.asked(), std::slice::from_ref(&expected));
    assert_eq!(listing.path, expected);
}

/// No path: the folder in use, else home. A path given that cannot be read is the 422 with its
/// reason, never a listing of somewhere else.
#[tokio::test]
async fn folders_without_a_path_fall_back_to_home_only_then() {
    let lab = Lab::new();
    let browser = RecordingBrowser::refusing(std::slice::from_ref(&lab.default));
    let service = lab.browsing(&browser);

    let started_at = service
        .folders(None)
        .await
        .unwrap_or_else(|error| panic!("folders: {error}"));
    let message = not_listable(&service, Some(&shown(&lab.default))).await;

    assert_eq!(started_at.path, shown(&lab.home));
    assert_eq!(
        message,
        format!(
            "{} is not a folder that can be read (Permission denied).",
            lab.default.display()
        )
    );
    assert_eq!(
        browser.asked(),
        [shown(&lab.default), shown(&lab.home), shown(&lab.default)]
    );
}

#[tokio::test]
async fn folders_without_a_path_start_at_the_saved_folder() {
    let lab = Lab::new();
    let browser = RecordingBrowser::new();
    lab.save_the_folder();

    let listing = lab
        .browsing(&browser)
        .folders(None)
        .await
        .unwrap_or_else(|error| panic!("folders: {error}"));

    assert_eq!(browser.asked(), [shown(&lab.saved)]);
    assert_eq!(
        (listing.path, listing.parent, listing.folders),
        (
            shown(&lab.saved),
            Some(shown(lab.saved.parent().expect("a parent"))),
            Vec::new()
        )
    );
}

// ---------------------------------------------------------------- pinned from Python

/// With the settings unreadable and `VT_NOTES_DIR` unwritable too, Python's own handler caught
/// the folder's error: the status quotes its whole message, a warning says the settings could
/// not be read, and an ERROR says the conversation could not be saved.
#[tokio::test]
async fn a_note_saved_nowhere_after_the_settings_failed_quotes_the_folders_message() {
    let lab = Lab::new();
    lab.save_the_folder();
    lab.repository.fail_loads(1);
    lab.default_store()
        .set_unwritable(Some("No space left on device"));
    let service = lab.service();

    let ((), logs) = support::capture(service.save_session(record())).await; // never fails

    assert_eq!(queued_notes(&lab.worker), Vec::<(PathBuf, String)>::new());
    assert_eq!(
        last_error(&service).await,
        Some(
            "A conversation could not be saved: The learning folder could not be written: No \
             space left on device."
                .to_owned()
        )
    );
    let warnings = service_warnings(&logs);
    assert_eq!(
        warnings.first(),
        Some(&warning(&format!(
            "The saved learning folder could not be read: {}",
            locked()
        ))),
        "{warnings:?}"
    );
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert_eq!(warnings[1].level, "ERROR", "{warnings:?}");
    assert!(
        warnings[1]
            .text
            .starts_with("A conversation could not be saved"),
        "{warnings:?}"
    );
}

/// The saved folder fell back: the warning names it, its error, and where the note went.
#[tokio::test]
async fn the_fallback_is_logged_in_python_s_words() {
    let lab = Lab::new();
    lab.save_the_folder();
    lab.saved_store().set_unwritable(Some("Permission denied"));
    let service = lab.service();

    let ((), logs) = support::capture(service.save_session(record())).await;

    assert_eq!(
        service_warnings(&logs),
        [warning(&format!(
            "{} could not be written (The learning folder could not be written: Permission \
             denied.); saved in {}",
            lab.saved.display(),
            lab.default.display()
        ))]
    );
}

/// A recovery that fails: the warning and the status say so, in Python's words. The status
/// shows it before the worker's own error, and a folder that cannot be read before it.
#[tokio::test]
async fn a_failed_recovery_is_reported_in_the_status() {
    let lab = Lab::new();
    lab.save_the_folder();
    lab.worker
        .fail_recovery(unavailable("read", "Permission denied"));
    lab.worker.set_last_error(Some(NOTES_FAILED));
    let service = lab.service();
    let reported = "Pending notes could not be queued at start: The learning folder could not be \
                    read: Permission denied.";

    let (_running, logs) = support::capture(start(&service)).await;

    assert_eq!(service_warnings(&logs), [warning(reported)]);
    assert_eq!(last_error(&service).await.as_deref(), Some(reported));

    lab.saved_store().set_unreadable(Some("Permission denied"));
    assert_eq!(
        last_error(&service).await,
        Some(format!(
            "The learning folder {} cannot be read (Permission denied).",
            lab.saved.display()
        ))
    );
    close(&service).await;
}

/// `RECOVERY_WAIT` is 1 s: a recovery that hangs (a sleeping network share) holds up the api's
/// start that long, no longer; the worker runs meanwhile, and the recovery goes on behind.
#[tokio::test(start_paused = true)]
async fn start_waits_for_a_hanging_recovery_at_most_recovery_wait() {
    assert_eq!(RECOVERY_WAIT, Duration::from_secs(1));
    let lab = Lab::new();
    lab.worker.hang_recovery();
    let service = lab.service();
    let begun = tokio::time::Instant::now();

    let _running = tokio::time::timeout(LIMIT, service.start())
        .await
        .expect("the start never waits for the whole recovery");

    let waited = begun.elapsed();
    assert!(
        waited >= RECOVERY_WAIT && waited < RECOVERY_WAIT + Duration::from_millis(50),
        "{waited:?}"
    );
    assert_eq!(lab.worker.recovered(), std::slice::from_ref(&lab.default));
    tokio::time::timeout(Duration::from_secs(1), lab.worker.running(1))
        .await
        .expect("the worker runs");

    lab.worker.release_recovery();
    settle().await;
    assert_eq!(last_error(&service).await, None);
    close(&service).await;
    assert_eq!(lab.worker.recoveries_dropped(), 0);
}

/// A recovery done at once: the start does not wait at all.
#[tokio::test(start_paused = true)]
async fn start_returns_at_once_when_the_recovery_is_done() {
    let lab = Lab::new();
    let service = lab.service();
    let begun = tokio::time::Instant::now();

    let _running = start(&service).await;

    assert_eq!(begun.elapsed(), Duration::ZERO);
    assert_eq!(lab.worker.recovered(), std::slice::from_ref(&lab.default));
    close(&service).await;
}

/// `close` aborts a recovery still going, then stops the worker through its token.
#[tokio::test(start_paused = true)]
async fn close_aborts_a_hanging_recovery_and_stops_the_worker() {
    let lab = Lab::new();
    lab.worker.hang_recovery();
    let service = lab.service();
    let _running = start(&service).await;
    tokio::time::timeout(Duration::from_secs(1), lab.worker.running(1))
        .await
        .expect("the worker runs");

    close(&service).await;
    settle().await;

    assert_eq!(lab.worker.recoveries_dropped(), 1);
    assert_eq!(lab.worker.stopped(), 1);
    assert_eq!(lab.worker.loops_dropped(), 0);
    assert_eq!(lab.worker.going(), 0);
}

/// Python's `max` keeps the first of equals: two done notes started at the same time give the
/// summary of the first in the folder's order.
#[tokio::test]
async fn memory_takes_the_first_note_on_a_tie() {
    let lab = Lab::new();
    let service = lab.service();
    put(
        &lab.default,
        "sessions/b.md",
        &done_note(started(), "From b."),
    );
    put(
        &lab.default,
        "sessions/a.md",
        &done_note(started(), "From a."),
    );

    assert_eq!(
        service.memory().await.lines().last(),
        Some("- Last session: From a.")
    );
}

/// The memory gives up on a folder that cannot be read, with Python's warning.
#[tokio::test]
async fn memory_warns_when_the_folder_cannot_be_read() {
    let lab = Lab::new();
    let service = lab.service();
    put(&lab.default, NOTE, &done_note(started(), "Done."));
    lab.default_store()
        .set_unreadable(Some("Permission denied"));

    let (memory, logs) = support::capture(service.memory()).await;

    assert_eq!(memory, "");
    assert_eq!(
        service_warnings(&logs),
        [warning(
            "The tutor starts without the learning folder's memory: The learning folder could \
             not be read: Permission denied."
        )]
    );
}

/// Task 12's ruling: a session note whose front matter made Python raise (an impossible date)
/// is left out of the session notes. Python's memory was then `""`; here the other notes still
/// make the memory, and the service gives no warning of its own.
#[tokio::test]
async fn memory_leaves_out_a_note_python_could_not_read() {
    let lab = Lab::new();
    let service = lab.service();
    put(
        &lab.default,
        "sessions/2026-11-30-1000.md",
        &done_note(started() - TimeDelta::days(1), "Done."),
    );
    put(
        &lab.default,
        "sessions/2026-02-30-1000.md",
        "---\ntype: session\nstarted: 2026-02-30 10:00:00\nnotes: done\nsummary: Never.\n---\n",
    );

    let (memory, logs) = support::capture(service.memory()).await;

    assert_eq!(memory.lines().last(), Some("- Last session: Done."));
    assert_eq!(service_warnings(&logs), Vec::<Line>::new());
    assert_eq!(view(&service).await.pending_notes, 0);
}

/// The browser gets each path as `Path(path).expanduser().absolute()` spells it, and the listing
/// names it so: a trailing or repeated `/` and `.` parts dropped, `..` and a leading `//` kept,
/// a relative path (`""` and `.` too) taken from the api's working folder.
#[cfg(unix)]
#[tokio::test]
async fn folders_spell_paths_as_pathlib() {
    let lab = Lab::new();
    let cwd = shown(&lab.cwd);
    let home = shown(&lab.home);
    let cases = [
        ("/tmp/", "/tmp".to_owned()),
        ("//tmp", "//tmp".to_owned()),
        ("///tmp", "/tmp".to_owned()),
        ("/tmp/./x", "/tmp/x".to_owned()),
        ("/tmp//", "/tmp".to_owned()),
        ("/tmp/../x", "/tmp/../x".to_owned()),
        ("~//x", format!("{home}/x")),
        ("a//b", format!("{cwd}/a/b")),
        ("./notes/", format!("{cwd}/notes")),
        ("", cwd.clone()),
        (".", cwd.clone()),
    ];
    for (given, expected) in cases {
        let browser = RecordingBrowser::new();

        let listing = lab
            .browsing(&browser)
            .folders(Some(given))
            .await
            .unwrap_or_else(|error| panic!("folders({given:?}): {error}"));

        assert_eq!(
            browser.asked(),
            std::slice::from_ref(&expected),
            "{given:?}"
        );
        assert_eq!(listing.path, expected, "{given:?}");
    }
}

/// Without a browser, the refusal names the path as `Path` spells it.
#[cfg(unix)]
#[tokio::test]
async fn folders_without_a_browser_name_the_path_as_pathlib_spells_it() {
    let lab = Lab::new();
    let service = lab.service();

    assert_eq!(
        not_listable(&service, Some("/srv/")).await,
        "/srv is not a folder that can be read (Browsing folders is not available)."
    );
}

/// A relative `VT_NOTES_DIR`: the view shows it as given, and the browser starts at it, taken
/// from the api's working folder.
#[cfg(unix)]
#[tokio::test]
async fn folders_without_a_path_list_a_relative_default_from_where_the_api_runs() {
    let lab = Lab::new();
    let browser = RecordingBrowser::new();
    let service = NotebookService::new(NotebookDeps {
        default_folder: PathBuf::from("data/notes"),
        browser: Some(Arc::clone(&browser) as Arc<dyn FolderBrowser>),
        ..lab.deps()
    });

    service
        .folders(None)
        .await
        .unwrap_or_else(|error| panic!("folders: {error}"));

    assert_eq!(browser.asked(), [shown(&lab.cwd.join("data/notes"))]);
    assert_eq!(view(&service).await.folder, "data/notes");
}

/// `save` keeps `str(Path(folder).expanduser())`: `..` and a leading `//` as given, and the
/// view shows a folder saved by hand as `Path` spells it, which is the store's root too.
#[cfg(unix)]
#[tokio::test]
async fn save_and_view_spell_the_folder_as_pathlib() {
    let lab = Lab::new();
    let service = lab.service();
    let base = shown(lab.temp.path());
    fs::create_dir_all(lab.temp.path().join("a")).expect("a folder");

    let doubled = format!("/{base}/double/learning/");
    let saved = save(&service, settings(Some(&doubled), false)).await;
    assert_eq!(saved.folder, format!("/{base}/double/learning"));
    assert_eq!(
        lab.repository.saved(),
        Some(settings(Some(&format!("/{base}/double/learning")), false))
    );

    let climbing = format!("{base}/a/../learning/");
    let saved = save(&service, settings(Some(&climbing), false)).await;
    assert_eq!(saved.folder, format!("{base}/a/../learning"));

    lab.repository.set(Some(settings(
        Some(&format!("{base}//srv///learning/")),
        false,
    )));
    let expected = format!("{base}/srv/learning");
    assert_eq!(view(&service).await.folder, expected);
    assert_eq!(shown(&store_root(&service).await), expected);
    assert!(
        lab.folders
            .roots()
            .iter()
            .all(|root| !shown(root).ends_with('/') && !shown(root).contains("//srv")),
        "{:?}",
        lab.folders.roots()
    );
}

/// `~someone` with no such user, or `~` with no home at all, cannot be saved: Python's
/// `RuntimeError`, in a sentence.
#[tokio::test]
async fn save_of_an_unknown_users_home_is_refused() {
    let lab = Lab::new();
    let service = lab.service();
    let homeless = NotebookService::new(NotebookDeps {
        homes: Arc::new(FakeHomes::new(None)) as Arc<dyn Homes>,
        ..lab.deps()
    });
    let refusal = format!("The folder cannot be used: {NO_HOME}");

    assert_eq!(
        save_refused(&service, settings(Some("~nobody-for-the-tests"), false)).await,
        refusal
    );
    assert_eq!(
        save_refused(&homeless, settings(Some("~"), false)).await,
        refusal
    );
    assert_eq!(lab.repository.saved(), None);
    assert_eq!(lab.folders.ensured(), Vec::<PathBuf>::new());
}

/// `sentence`: the text ending in exactly one full stop, however the reason it quotes ended.
#[test]
fn sentence_ends_in_exactly_one_full_stop() {
    for (given, expected) in [
        ("a.", "a."),
        ("a..", "a."),
        ("a. .", "a."),
        ("a", "a."),
        ("a . ", "a."),
        ("", "."),
    ] {
        assert_eq!(sentence(given), expected, "{given:?}");
    }
}

/// `read_state`: no file is a new state; a broken one a new state, said to be broken;
/// `load_state` is the state alone.
#[tokio::test]
async fn read_state_tells_a_broken_state_json() {
    let lab = Lab::new();
    let store = lab.default_store();
    let store: &dyn FolderStore = &*store;

    let missing = read_state(store).await.expect("no file");
    assert_eq!(missing, (NotebookState::default(), false));

    let state = NotebookState {
        requests: vec![queued("q1", "articles", RequestSource::Api, 0)],
        ..NotebookState::default()
    };
    put(&lab.default, STATE, &state_text(&state));
    assert_eq!(
        read_state(store).await.expect("a state"),
        (state.clone(), false)
    );
    assert_eq!(load_state(store).await.expect("a state"), state);

    put(&lab.default, STATE, "{\"version\": 1,");
    assert_eq!(
        read_state(store).await.expect("a broken state"),
        (NotebookState::default(), true)
    );
    assert_eq!(
        load_state(store).await.expect("a broken state"),
        NotebookState::default()
    );
}

/// Whoever changes `state.json` holds the state lock: a request waits while the worker holds it.
#[tokio::test]
async fn a_request_waits_for_the_state_lock() {
    let lab = Lab::new();
    let service = lab.service();
    let lock = service.state_lock();
    let held = lock.lock().await;

    let waiting = {
        let service = Arc::clone(&service);
        tokio::spawn(async move { service.request_material("phrasal verbs").await.is_ok() })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;

    assert!(!waiting.is_finished(), "the request did not wait");
    assert_eq!(files_under(&lab.default), BTreeMap::new());

    drop(held);
    assert!(
        tokio::time::timeout(LIMIT, waiting)
            .await
            .expect("the request ends")
            .expect("the request's task")
    );
    assert_eq!(state_on_disk(&lab.default).requests.len(), 1);
}

/// The view needs the settings: a database that cannot be read fails it (Python raised).
#[tokio::test]
async fn view_fails_when_the_settings_cannot_be_read() {
    let lab = Lab::new();
    lab.repository.fail_loads(5);
    let service = lab.service();

    let error = service
        .view()
        .await
        .expect_err("the settings could not be read");

    assert_eq!(error.to_string(), locked().to_string());
}

// ---------------------------------------------------------------- audit (Task 13)

/// A `progress.md` whose front matter made Python raise (an impossible date) is no
/// `BrokenProgressError`: Python's memory gave up with its words, and the tutor starts without
/// the folder's memory.
#[tokio::test]
async fn memory_gives_up_on_a_progress_md_python_could_not_read() {
    let lab = Lab::new();
    let service = lab.service();
    put(
        &lab.default,
        "sessions/2026-11-30-1000.md",
        &done_note(started(), "Done."),
    );
    put(
        &lab.default,
        PROGRESS,
        "---\ntype: progress\ngoals:\n- id: g1\n  title: A goal\n  status: active\n  since: \
         2026-02-30\n---\n",
    );

    let (memory, logs) = support::capture(service.memory()).await;

    assert_eq!(memory, "");
    assert_eq!(
        service_warnings(&logs),
        [warning(
            "The tutor starts without the learning folder's memory: day 30 must be in range \
             1..28 for month 2 in year 2026"
        )]
    );
}

/// The exact sentences for a vault whose `sessions` leads outside it (Python's
/// `PathOutsideFolderError`): the view's, and the fallback's.
#[cfg(unix)]
#[tokio::test]
async fn a_sessions_folder_leading_outside_is_named_in_python_s_words() {
    let lab = Lab::new();
    let saved = lab.temp.path().join("vault");
    let elsewhere = lab.temp.path().join("elsewhere");
    fs::create_dir(&saved).expect("the vault");
    fs::create_dir(&elsewhere).expect("the other drive");
    link_dir(&elsewhere, &saved.join("sessions"));
    lab.repository.set(Some(saved_folder(&saved)));
    let service = lab.local_service();

    assert_eq!(
        last_error(&service).await,
        Some(format!(
            "The learning folder {} cannot be read (sessions leads outside the learning folder).",
            saved.display()
        ))
    );

    service.save_session(record()).await;

    assert_eq!(
        last_error(&service).await,
        Some(format!(
            "The learning folder {} could not be written (sessions leads outside the learning \
             folder); the note was saved in {} instead.",
            saved.display(),
            lab.default.display()
        ))
    );
}

/// `Path("~").expanduser()` parses the home it finds: a home given as `…//home/./learner` is
/// `…/home/learner`, for `save`, for the browser, and for its fallback to the home.
#[cfg(unix)]
#[tokio::test]
async fn an_untidy_home_is_spelled_as_pathlib_spells_it() {
    let lab = Lab::new();
    let tidy = lab.temp.path().join("home/learner");
    fs::create_dir_all(&tidy).expect("the home");
    let untidy = PathBuf::from(format!("{}//home/./learner", lab.temp.path().display()));
    let browser = RecordingBrowser::refusing(&[tidy.join("notes")]);
    let service = NotebookService::new(NotebookDeps {
        homes: Arc::new(FakeHomes::new(Some(untidy))) as Arc<dyn Homes>,
        browser: Some(Arc::clone(&browser) as Arc<dyn FolderBrowser>),
        ..lab.deps()
    });

    let saved = save(&service, settings(Some("~/notes"), false)).await;
    service
        .folders(Some("~"))
        .await
        .unwrap_or_else(|error| panic!("folders: {error}"));
    service
        .folders(None)
        .await
        .unwrap_or_else(|error| panic!("folders: {error}")); // the saved folder refused: home

    let notes = shown(&tidy.join("notes"));
    assert_eq!(lab.repository.saved(), Some(settings(Some(&notes), false)));
    assert_eq!(saved.folder, notes);
    assert_eq!(browser.asked(), [shown(&tidy), notes.clone(), shown(&tidy)]);
}

/// `close` while the start waits for a recovery that hangs: the recovery is aborted, so the
/// start returns at once (Python's `asyncio.wait` saw the task cancelled).
#[tokio::test(start_paused = true)]
async fn close_during_the_start_s_wait_ends_the_start() {
    let lab = Lab::new();
    lab.worker.hang_recovery();
    let service = lab.service();
    let begun = tokio::time::Instant::now();
    let starting = {
        let service = Arc::clone(&service);
        tokio::spawn(async move { service.start().await })
    };
    tokio::time::timeout(Duration::from_millis(500), lab.worker.running(1))
        .await
        .expect("the worker runs");

    close(&service).await;
    let running = tokio::time::timeout(LIMIT, starting)
        .await
        .expect("the start ends")
        .expect("the start's task");

    assert!(begun.elapsed() < RECOVERY_WAIT, "{:?}", begun.elapsed());
    assert_eq!(lab.worker.recoveries_dropped(), 1);
    assert_eq!(lab.worker.going(), 0);
    drop(running);
}

/// A start after a close runs the recovery and the worker again.
#[tokio::test]
async fn start_after_close_runs_the_worker_again() {
    let lab = Lab::new();
    let service = lab.service();

    let first = start(&service).await;
    close(&service).await;
    let second = start(&service).await;
    tokio::time::timeout(LIMIT, lab.worker.running(2))
        .await
        .expect("the worker runs again");

    assert_eq!(lab.worker.started(), 2);
    assert_eq!(lab.worker.going(), 1);
    assert_eq!(
        lab.worker.recovered(),
        [lab.default.clone(), lab.default.clone()]
    );
    close(&service).await;
    drop((first, second));
}

/// A worker that ended by itself is no worker going: the next start runs one again (Python's
/// `self._running.done()`).
#[tokio::test]
async fn a_worker_that_ended_by_itself_is_started_again() {
    let lab = Lab::new();
    let service = lab.service();
    let first = start(&service).await;
    tokio::time::timeout(LIMIT, lab.worker.running(1))
        .await
        .expect("the worker runs");

    lab.worker.end_running_loops();
    tokio::time::timeout(LIMIT, async {
        while lab.worker.going() > 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the loop ends");
    settle().await;
    let second = start(&service).await;
    tokio::time::timeout(LIMIT, lab.worker.running(2))
        .await
        .expect("the worker runs again");

    assert_eq!(lab.worker.ended(), 1);
    assert_eq!(lab.worker.going(), 1);
    close(&service).await;
    assert_eq!(lab.worker.stopped(), 1);
    drop((first, second));
}

/// Ruling: dropping what a start gave aborts the worker and the recovery; the empty `Running` of
/// a second start aborts nothing.
#[tokio::test]
async fn dropping_running_aborts_the_worker_and_the_recovery() {
    let lab = Lab::new();
    let service = lab.service();
    let first = start(&service).await;
    tokio::time::timeout(LIMIT, lab.worker.running(1))
        .await
        .expect("the worker runs");

    drop(start(&service).await);
    settle().await;
    assert_eq!(lab.worker.going(), 1);

    drop(first);
    settle().await;

    assert_eq!(lab.worker.going(), 0);
    assert_eq!(lab.worker.loops_dropped(), 1);
    assert_eq!(lab.worker.stopped(), 0);
    close(&service).await; // harmless after the abort
}

/// Whoever changes `state.json` holds the state lock: a dismissal waits while the worker holds
/// it.
#[tokio::test]
async fn a_dismissal_waits_for_the_state_lock() {
    let lab = Lab::new();
    let service = lab.service();
    put(
        &lab.default,
        STATE,
        &state_text(&NotebookState {
            failed: vec![failed("f1", "a song", "The provider timed out.")],
            ..NotebookState::default()
        }),
    );
    let lock = service.state_lock();
    let held = lock.lock().await;

    let waiting = {
        let service = Arc::clone(&service);
        tokio::spawn(async move { service.dismiss("f1").await.is_ok() })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;

    assert!(!waiting.is_finished(), "the dismissal did not wait");
    assert_eq!(state_on_disk(&lab.default).failed.len(), 1);

    drop(held);
    assert!(
        tokio::time::timeout(LIMIT, waiting)
            .await
            .expect("the dismissal ends")
            .expect("the dismissal's task")
    );
    assert_eq!(
        state_on_disk(&lab.default).failed,
        Vec::<FailedRequest>::new()
    );
}
