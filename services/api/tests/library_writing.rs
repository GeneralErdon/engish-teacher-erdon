//! The library's writing side (`vt_api::services::library`), as `vt_api/services/library.py`
//! has it: guarded edits, new folders, renames within a folder (the note-taker's records follow,
//! under `state.json`'s lock), deletions to `.trash/` and "Check answers", with `stamp_of` and
//! `check_new_name`.
//!
//! The tests translate these sections of `6f457fd:services/api/tests/unit/test_library_service.py`
//! and keep their names (without `test_`): "writing", "folders", "renaming", "deleting", "checking
//! answers", "audit: versions", "audit: new names", "audit: renaming", and the check cases of
//! "audit: a broken state.json". Parametrized tests become loops. The folder is real (the local
//! folder in a temporary directory); the notebook service is the real one with its worker faked
//! (`FakeNoteTaker`), and the library's worker is `FakeLibraryWorker`, which records the Notes jobs
//! and checks it is handed.
//!
//! The plan's Step 1 adds `a_version_truncated_to_two_seconds_still_conflicts_on_a_new_size`,
//! `a_case_only_rename_is_409_on_windows` (`#[cfg(windows)]`) and
//! `a_folder_moved_into_itself_is_422`. The last is `SAME_FOLDER` through the library (a rename
//! keeps the parent, so its target is never inside its source); the store's own "A folder
//! cannot be moved into itself." is not reachable from here.
//!
//! Python's behaviours pinned here that its tests leave out, checked by running Python 3.14.10:
//! - `stamp_of` reads each part with Python's `int()`: whitespace around (ASCII, and non-ASCII
//!   spaces such as `\xa0`, `\x85`, `　`, but not `\x1c`, which `int()` leaves in), a sign,
//!   single `_` between digits, and Unicode decimal digits (`١٢`, `１２`, `𝟙𝟚`, not `²` or `Ⅷ`).
//!   A version spelled so, of the file's real stamp, writes. A part past `i128`/`u64` (Python
//!   built a stamp no file has) or a negative size is `Never` here: the same conflict.
//! - A rename's refusals come in the plan's order: another folder before a missing source, a
//!   missing source before a target that is no note, a name too long before a protected source.
//! - The messages: "{path} does not exist.", "{path} already exists.", "The name is longer than
//!   120 characters." (in characters: 121 `é` are refused).

mod notebook_support;

#[path = "notebook_support/library.rs"]
mod library_worker;
#[path = "notebook_support/note_taker.rs"]
mod note_taker;

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, FixedOffset, NaiveDate, TimeZone as _};
use library_worker::FakeLibraryWorker;
use note_taker::FakeNoteTaker;
use notebook_support::folders::{FakeHomes, MemorySettings, local_folders};
use notebook_support::{disk_stamp, put, rel, touch};
use tempfile::TempDir;
use vt_api::adapters::local_folder::LocalFolderStore;
use vt_api::domain::library::notes::version_of;
use vt_api::domain::library::paths::{LibraryPathError, PROTECTED_REASON};
use vt_api::domain::notebook::exercises::{ExerciseItem, ExerciseSet, append_set};
use vt_api::domain::notebook::state::{
    CreatedFile, ExerciseItemRecord, MaterialKind, NotebookState, dump_state, parse_state,
    reconcile, was_deleted,
};
use vt_api::ports::notebook::{Expected, FolderStore, Stamp};
use vt_api::pydatetime::{LocalZone, local_zone};
use vt_api::services::folder_cache::FolderCache;
use vt_api::services::library::{
    LibraryError, LibraryService, LibraryWorker, SAME_FOLDER, check_new_name, stamp_of,
};
use vt_api::services::notebook::{NotebookDeps, NotebookService};
use vt_api::services::provider_gate::ProviderGate;
use vt_contracts::library::{
    FileWrite, LibraryFile, MoveRequest, MoveResult, TrashResult, Verdict,
};

const STATE: &str = ".tutor/state.json";
const EXERCISES: &str = "exercises/past-simple-irregular.md";

/// 2026-12-01 00:00 UTC: a modification time given to files by hand.
const MTIME_S: i64 = 1_796_083_200;

/// How long a call is given to show that it waits for `state.json`'s lock.
const LOCK_WAIT: Duration = Duration::from_millis(300);

/// `state.json` cut short (a sync tool, an editor): not JSON.
const BROKEN_STATE: &str = "{\"created\": [";

const TOO_LONG: &str = "The name is longer than 120 characters.";

// ---------------------------------------------------------------- the lab

fn now() -> DateTime<FixedOffset> {
    FixedOffset::west_opt(3 * 3600)
        .expect("an offset")
        .with_ymd_and_hms(2026, 12, 2, 12, 0, 0)
        .single()
        .expect("a time")
}

fn zone() -> LocalZone {
    local_zone(|_| FixedOffset::west_opt(3 * 3600))
}

/// The library over `VT_NOTES_DIR` (`folder`, not made yet), with the real notebook service.
struct Lab {
    temp: TempDir,
    folder: PathBuf,
    notebook: Arc<NotebookService>,
    worker: Arc<FakeLibraryWorker>,
    library: Arc<LibraryService>,
}

impl Lab {
    fn new() -> Self {
        let temp = TempDir::new().expect("a temporary folder");
        let folder = temp.path().join("notes");
        let cache = Arc::new(FolderCache::new(zone()));
        let notebook = NotebookService::new(NotebookDeps {
            repository: MemorySettings::new() as _,
            folders: local_folders(),
            default_folder: folder.clone(),
            worker: FakeNoteTaker::new() as _,
            gate: Arc::new(ProviderGate::new()),
            now: Arc::new(now),
            new_id: Arc::new(|| "id1".to_owned()),
            state_lock: Arc::new(tokio::sync::Mutex::new(())),
            cache: Arc::clone(&cache),
            browser: None,
            homes: Arc::new(FakeHomes::new(None)),
            cwd: temp.path().to_path_buf(),
        });
        let worker = FakeLibraryWorker::new();
        let library = LibraryService::new(
            Arc::clone(&notebook),
            Arc::clone(&worker) as Arc<dyn LibraryWorker>,
            cache,
            Arc::new(now),
        );
        Self {
            temp,
            folder,
            notebook,
            worker,
            library,
        }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.folder.join(relative)
    }

    fn exists(&self, relative: &str) -> bool {
        self.path(relative).exists()
    }

    fn text(&self, relative: &str) -> String {
        fs::read_to_string(self.path(relative)).expect("the file")
    }

    fn put(&self, relative: &str, text: &str) -> PathBuf {
        put(&self.folder, relative, text)
    }

    fn write_state(&self, state: &NotebookState) {
        self.put(STATE, &dump_state(state));
    }

    fn state(&self) -> NotebookState {
        parse_state(&self.text(STATE)).expect("a readable state.json")
    }

    fn notes_queued(&self) -> Vec<(PathBuf, String)> {
        self.worker
            .notes()
            .into_iter()
            .map(|(root, path)| (root, path.as_str().to_owned()))
            .collect()
    }

    fn checks(&self) -> Vec<(PathBuf, String)> {
        self.worker
            .checks()
            .into_iter()
            .map(|(root, path)| (root, path.as_str().to_owned()))
            .collect()
    }

    /// `_existing`: what the note-taker's reconciliation sees as existing.
    async fn existing(&self) -> HashSet<String> {
        LocalFolderStore::new(self.folder.clone())
            .list(&rel("."), true)
            .await
            .expect("the listing")
            .into_iter()
            .map(|path| path.as_str().to_owned())
            .collect()
    }
}

/// `_version`: the version of the file on disk now.
fn version(file: &Path) -> String {
    let stamp = disk_stamp(file);
    version_of(stamp.mtime_ns, stamp.size)
}

/// `_session`: a session note written by hand.
fn session(started: &str, notes: &str) -> String {
    format!(
        "---\ntype: session\nstarted: {started}\nlevel: B1\nnotes: {notes}\nnotes_attempts: \
         0\n---\n\n## Conversation\n\n**You:** Yesterday I goed to an interview.\n"
    )
}

fn item(prompt: &str, answer: &str) -> ExerciseItem {
    ExerciseItem {
        prompt: prompt.to_owned(),
        answers: vec![answer.to_owned()],
        hint: None,
    }
}

/// `_exercises`: the agent's exercise file, as written (every blank empty), and its records.
fn exercises() -> (String, Vec<ExerciseItemRecord>) {
    let set = ExerciseSet {
        title: "Irregular past simple".to_owned(),
        items: vec![
            item("Yesterday I ____ to the cinema.", "went"),
            item("She ____ a cake last week.", "made"),
            item("We ____ the film twice.", "saw"),
            item("They ____ home late.", "came"),
            item("He ____ his keys.", "lost"),
        ],
    };
    let day = NaiveDate::from_ymd_opt(2026, 12, 1).expect("a date");
    append_set(None, "past-simple-irregular", &set, 1, day)
}

/// `_filled_exercises`: 1. an exact answer; 2. a wrong one; 3. blank; 4. filled and followed by
/// a verdict line; 5. filled, judged in `state.json`.
fn filled_exercises() -> (String, Vec<ExerciseItemRecord>) {
    let (text, mut records) = exercises();
    let text = text
        .replace(
            "1. Yesterday I ____ to the cinema.",
            "1. Yesterday I Went to the cinema.",
        )
        .replace(
            "2. She ____ a cake last week.",
            "2. She maked a cake last week.",
        )
        .replace("4. They ____ home late.", "4. They came home late.\n   ✓")
        .replace("5. He ____ his keys.", "5. He lost his keys.");
    records[4].verdict = Some(Verdict::Right);
    (text, records)
}

fn created(path: &str, kind: MaterialKind, key: &str) -> CreatedFile {
    CreatedFile {
        path: path.to_owned(),
        kind,
        key: key.to_owned(),
        created: NaiveDate::from_ymd_opt(2026, 12, 1).expect("a date"),
    }
}

fn guide(path: &str, key: &str) -> CreatedFile {
    created(path, MaterialKind::Guide, key)
}

fn new_note(path: &str, text: &str, version: Option<&str>) -> FileWrite {
    FileWrite {
        path: path.to_owned(),
        text: text.to_owned(),
        version: version.map(str::to_owned),
    }
}

fn rename(source: &str, target: &str) -> MoveRequest {
    MoveRequest {
        source: source.to_owned(),
        target: target.to_owned(),
    }
}

// ---------------------------------------------------------------- the service's answers

fn ok<T>(result: Result<T, LibraryError>, what: &str) -> T {
    result.unwrap_or_else(|error| panic!("{what}: {error}"))
}

/// The library's error, where it must refuse.
fn refused<T>(result: Result<T, LibraryError>, what: &str) -> LibraryError {
    match result {
        Ok(_) => panic!("{what}: went through where it must be refused"),
        Err(error) => error,
    }
}

/// The note a conflict carries (`None`: the note is gone).
fn conflict<T>(result: Result<T, LibraryError>, what: &str) -> Option<LibraryFile> {
    match refused(result, what) {
        LibraryError::Conflict(current) => *current,
        other => panic!("{what}: refused otherwise than Conflict: {other}"),
    }
}

/// `LibraryPathError`'s message.
fn path_refused<T>(result: Result<T, LibraryError>, what: &str) -> String {
    match refused(result, what) {
        LibraryError::Path(LibraryPathError(message)) => message,
        other => panic!("{what}: refused otherwise than Path: {other}"),
    }
}

fn not_found<T>(result: Result<T, LibraryError>, what: &str) -> String {
    match refused(result, what) {
        LibraryError::NotFound(message) => message,
        other => panic!("{what}: refused otherwise than NotFound: {other}"),
    }
}

fn exists<T>(result: Result<T, LibraryError>, what: &str) -> String {
    match refused(result, what) {
        LibraryError::Exists(message) => message,
        other => panic!("{what}: refused otherwise than Exists: {other}"),
    }
}

fn protected<T>(result: Result<T, LibraryError>, what: &str) -> String {
    match refused(result, what) {
        LibraryError::Protected(message) => message,
        other => panic!("{what}: refused otherwise than Protected: {other}"),
    }
}

/// Whether `work` is still waiting after `LOCK_WAIT` (`_waits_for_the_lock`).
async fn waits<T: Send + 'static>(work: &tokio::task::JoinHandle<T>) -> bool {
    tokio::time::sleep(LOCK_WAIT).await;
    !work.is_finished()
}

// ---------------------------------------------------------------- writing

#[tokio::test]
async fn write_creates_a_note_only_when_absent() {
    let lab = Lab::new();

    let written = ok(
        lab.library
            .write(new_note("notes/new.md", "# New\n", None))
            .await,
        "write",
    );

    assert_eq!(lab.text("notes/new.md"), "# New\n");
    assert_eq!(
        (
            written.path.as_str(),
            written.text.as_str(),
            written.title.as_str()
        ),
        ("notes/new.md", "# New\n", "New")
    );
    assert_eq!(written.version, version(&lab.path("notes/new.md")));
}

#[tokio::test]
async fn write_with_the_version_read_replaces_the_text() {
    let lab = Lab::new();
    let note = lab.put("notes/a.md", "# A\n");
    let read = ok(lab.library.file("notes/a.md").await, "file");

    let written = ok(
        lab.library
            .write(new_note(
                "notes/a.md",
                "# A\n\nMore.\n",
                Some(&read.version),
            ))
            .await,
        "write",
    );
    let again = ok(
        lab.library
            .write(new_note(
                "notes/a.md",
                "# A\n\nMore, again.\n",
                Some(&written.version),
            ))
            .await,
        "write again",
    );

    assert_eq!(lab.text("notes/a.md"), "# A\n\nMore, again.\n");
    assert_eq!(again.version, version(&note));
    assert_eq!(
        ok(lab.library.file("notes/a.md").await, "file").text,
        "# A\n\nMore, again.\n"
    );
}

/// The note-taker, a verdict or Obsidian wrote the file since the editor read it: nothing is
/// written, and the conflict carries the file as it is now.
#[tokio::test]
async fn write_over_a_newer_file_is_a_conflict() {
    let lab = Lab::new();
    let note = lab.put("notes/a.md", "# A\n");
    let read = ok(lab.library.file("notes/a.md").await, "file");
    fs::write(&note, "# A\n\nWritten in Obsidian meanwhile.\n").expect("written");

    let current = conflict(
        lab.library
            .write(new_note("notes/a.md", "# Mine\n", Some(&read.version)))
            .await,
        "write",
    )
    .expect("the note as it is now");

    assert_eq!(
        lab.text("notes/a.md"),
        "# A\n\nWritten in Obsidian meanwhile.\n"
    );
    assert_eq!(current.text, "# A\n\nWritten in Obsidian meanwhile.\n");
    assert_eq!(current.version, version(&note));
}

#[tokio::test]
async fn creating_a_note_that_exists_is_a_conflict() {
    let lab = Lab::new();
    lab.put("notes/a.md", "# Already here\n");

    let current = conflict(
        lab.library
            .write(new_note("notes/a.md", "# New\n", None))
            .await,
        "write",
    )
    .expect("the note as it is");

    assert_eq!(lab.text("notes/a.md"), "# Already here\n");
    assert_eq!(current.text, "# Already here\n");
}

#[tokio::test]
async fn write_to_a_deleted_note_is_a_conflict_without_a_current_file() {
    let lab = Lab::new();
    let note = lab.put("notes/a.md", "# A\n");
    let read = ok(lab.library.file("notes/a.md").await, "file");
    fs::remove_file(&note).expect("deleted");

    let current = conflict(
        lab.library
            .write(new_note("notes/a.md", "# Mine\n", Some(&read.version)))
            .await,
        "write",
    );

    assert_eq!(current, None);
    assert!(
        !note.exists(),
        "a deleted note is only made again by `Save it again`"
    );
}

#[tokio::test]
async fn write_only_reaches_markdown_notes_in_the_folder() {
    for path in [
        "notes/a.txt",
        "notes/a",
        ".tutor/state.md",
        "notes/.a.md",
        "../a.md",
        "/srv/a.md",
    ] {
        let lab = Lab::new();

        path_refused(lab.library.write(new_note(path, "x", None)).await, path);

        assert!(!lab.exists(".tutor"), "{path}");
        assert!(!lab.temp.path().join("a.md").exists(), "{path}");
    }
}

// ---------------------------------------------------------------- folders

#[tokio::test]
async fn make_folder() {
    let lab = Lab::new();

    ok(
        lab.library.make_folder("notes/Mis guías").await,
        "make_folder",
    );

    assert!(lab.path("notes/Mis guías").is_dir());
    assert_eq!(
        exists(lab.library.make_folder("notes/Mis guías").await, "again"),
        "notes/Mis guías already exists."
    );
    lab.put("notes/a.md", "# A\n");
    assert_eq!(
        exists(lab.library.make_folder("notes/a.md").await, "over a note"),
        "notes/a.md already exists."
    );
}

#[tokio::test]
async fn make_folder_refuses_hidden_and_outside_paths() {
    for path in [".hidden", "notes/.git", "../outside", "/srv/x", "a//b"] {
        let lab = Lab::new();

        path_refused(lab.library.make_folder(path).await, path);

        assert!(!lab.temp.path().join("outside").exists(), "{path}");
    }
}

// ---------------------------------------------------------------- renaming

#[tokio::test]
async fn move_renames_a_note_within_its_folder() {
    let lab = Lab::new();
    lab.put("notes/a.md", "# A\n");

    let moved = ok(
        lab.library
            .move_entry(rename("notes/a.md", "notes/b.md"))
            .await,
        "move",
    );

    assert_eq!(
        moved,
        MoveResult {
            path: "notes/b.md".to_owned()
        }
    );
    assert!(!lab.exists("notes/a.md"));
    assert_eq!(lab.text("notes/b.md"), "# A\n");
    assert_eq!(lab.notes_queued(), Vec::new());
}

/// A renamed guide, or guide category folder, is still the agent's: its `created` records
/// follow it, so the next reconciliation does not count it as deleted.
#[tokio::test]
async fn move_rewrites_guide_records_so_the_agent_keeps_them() {
    let lab = Lab::new();
    lab.put("guides/grammar/past.md", "# Past\n");
    lab.put("guides/grammar/articles.md", "# Articles\n");
    lab.put("guides/vocabulary/food.md", "# Food\n");
    lab.write_state(&NotebookState {
        created: vec![
            guide("guides/grammar/past.md", "past"),
            guide("guides/grammar/articles.md", "articles"),
            guide("guides/vocabulary/food.md", "food"),
        ],
        ..NotebookState::default()
    });

    ok(
        lab.library
            .move_entry(rename(
                "guides/grammar/past.md",
                "guides/grammar/past simple.md",
            ))
            .await,
        "move the guide",
    );
    ok(
        lab.library
            .move_entry(rename("guides/grammar", "guides/gramática"))
            .await,
        "move the category",
    );

    let state = lab.state();
    assert_eq!(
        state
            .created
            .iter()
            .map(|record| record.path.as_str())
            .collect::<Vec<_>>(),
        [
            "guides/gramática/past simple.md",
            "guides/gramática/articles.md",
            "guides/vocabulary/food.md",
        ]
    );
    let existing = lab.existing().await;
    let reconciled = reconcile(&state, &existing).unwrap_or(state);
    assert_eq!(reconciled.deleted, Vec::new());
}

/// The rename and the record rewrite happen together under `state.json`'s lock: a
/// reconciliation in between would see the guide gone and remember it as deleted.
#[tokio::test]
async fn move_happens_under_the_state_lock() {
    let lab = Lab::new();
    lab.put("guides/grammar/past.md", "# Past\n");
    lab.write_state(&NotebookState {
        created: vec![guide("guides/grammar/past.md", "past-simple")],
        ..NotebookState::default()
    });
    let before = lab.text(STATE);
    let lock = lab.notebook.state_lock();
    let held = lock.lock().await;

    let moving = {
        let library = Arc::clone(&lab.library);
        tokio::spawn(async move {
            library
                .move_entry(rename("guides/grammar/past.md", "guides/grammar/simple.md"))
                .await
                .map(|moved| moved.path)
                .map_err(|error| error.to_string())
        })
    };
    let waited = waits(&moving).await;
    assert!(lab.exists("guides/grammar/past.md"));
    assert_eq!(lab.text(STATE), before);
    drop(held);

    let moved = moving.await.expect("the move's task");
    assert!(waited, "the move did not wait for the state lock");
    assert_eq!(moved.as_deref(), Ok("guides/grammar/simple.md"));
    assert_eq!(
        lab.state()
            .created
            .iter()
            .map(|record| record.path.as_str())
            .collect::<Vec<_>>(),
        ["guides/grammar/simple.md"]
    );
}

#[tokio::test]
async fn moving_a_pending_session_note_queues_its_notes_again() {
    let lab = Lab::new();
    lab.put(
        "sessions/2026-12-01-1530.md",
        &session("2026-12-01T15:30:00-03:00", "pending"),
    );
    lab.put(
        "sessions/2026-11-30-1000.md",
        &session("2026-11-30T10:00:00-03:00", "done"),
    );

    ok(
        lab.library
            .move_entry(rename(
                "sessions/2026-12-01-1530.md",
                "sessions/2026-12-01-1530 interview.md",
            ))
            .await,
        "move the pending note",
    );
    ok(
        lab.library
            .move_entry(rename(
                "sessions/2026-11-30-1000.md",
                "sessions/2026-11-30 bakery.md",
            ))
            .await,
        "move the done note",
    );

    assert_eq!(
        lab.notes_queued(),
        [(
            lab.folder.clone(),
            "sessions/2026-12-01-1530 interview.md".to_owned()
        )]
    );
}

#[tokio::test]
async fn move_keeps_an_entry_in_its_folder() {
    for (source, target) in [
        ("notes/a.md", "other/a.md"),
        ("notes/a.md", "a.md"),
        ("notes/a.md", "notes/sub/a.md"),
        ("guides/grammar", "notes/grammar"),
        ("sessions/2026-12-01-1530.md", "notes/2026-12-01-1530.md"),
    ] {
        let lab = Lab::new();
        lab.put("notes/a.md", "# A\n");
        fs::create_dir_all(lab.path("notes/sub")).expect("a folder");
        fs::create_dir_all(lab.path("other")).expect("a folder");
        lab.put("guides/grammar/past.md", "# Past\n");
        lab.put(
            "sessions/2026-12-01-1530.md",
            &session("2026-12-01T15:30:00-03:00", "done"),
        );

        let message = path_refused(lab.library.move_entry(rename(source, target)).await, source);

        assert_eq!(message, SAME_FOLDER, "{source}");
        assert!(lab.exists(source), "{source}");
        assert!(!lab.exists(target), "{target}");
    }
}

#[tokio::test]
async fn move_refuses_the_note_takers_places() {
    for (source, target) in [
        ("sessions", "conversations"),
        ("exercises", "practice"),
        ("guides", "reference"),
        ("progress.md", "goals.md"),
        (EXERCISES, "exercises/irregular verbs.md"),
    ] {
        let lab = Lab::new();
        lab.put(
            "sessions/2026-12-01-1530.md",
            &session("2026-12-01T15:30:00-03:00", "done"),
        );
        lab.put(EXERCISES, &exercises().0);
        lab.put("guides/grammar/past.md", "# Past\n");
        lab.put("progress.md", "---\ntype: progress\n---\n");

        let message = protected(lab.library.move_entry(rename(source, target)).await, source);

        assert_eq!(message, PROTECTED_REASON, "{source}");
        assert!(lab.exists(source), "{source}");
        assert!(!lab.exists(target), "{target}");
    }
}

#[tokio::test]
async fn move_of_a_missing_entry_is_not_found() {
    let lab = Lab::new();
    fs::create_dir_all(lab.path("notes")).expect("a folder");

    let message = not_found(
        lab.library
            .move_entry(rename("notes/missing.md", "notes/b.md"))
            .await,
        "move",
    );

    assert_eq!(message, "notes/missing.md does not exist.");
}

#[tokio::test]
async fn move_onto_an_existing_entry_changes_nothing() {
    let lab = Lab::new();
    lab.put("notes/a.md", "# A\n");
    lab.put("notes/b.md", "# B\n");

    let message = exists(
        lab.library
            .move_entry(rename("notes/a.md", "notes/b.md"))
            .await,
        "move",
    );

    assert_eq!(message, "notes/b.md already exists.");
    assert_eq!(lab.text("notes/a.md"), "# A\n");
    assert_eq!(lab.text("notes/b.md"), "# B\n");
}

#[tokio::test]
async fn move_refuses_a_target_name_a_note_cannot_have() {
    let long = format!("notes/{}.md", "x".repeat(118)); // 121 characters
    for target in [
        "notes/.hidden.md",
        "notes/b.txt",
        long.as_str(),
        "notes/a\\b.md",
        "../b.md",
    ] {
        let lab = Lab::new();
        lab.put("notes/a.md", "# A\n");

        path_refused(
            lab.library.move_entry(rename("notes/a.md", target)).await,
            target,
        );

        assert!(lab.exists("notes/a.md"), "{target}");
    }
}

// ---------------------------------------------------------------- deleting

#[tokio::test]
async fn delete_moves_a_note_to_the_trash() {
    let lab = Lab::new();
    lab.put("notes/a.md", "# First\n");

    let first = ok(lab.library.delete("notes/a.md").await, "delete");
    lab.put("notes/a.md", "# Second\n");
    let second = ok(lab.library.delete("notes/a.md").await, "delete again");

    assert_eq!(
        first,
        TrashResult {
            trashed_to: ".trash/notes/a.md".to_owned()
        }
    );
    assert_eq!(
        second,
        TrashResult {
            trashed_to: ".trash/notes/a 2.md".to_owned()
        }
    );
    assert!(!lab.exists("notes/a.md"));
    assert_eq!(lab.text(".trash/notes/a.md"), "# First\n");
    assert_eq!(lab.text(".trash/notes/a 2.md"), "# Second\n");
}

#[tokio::test]
async fn delete_moves_a_folder_with_its_contents() {
    let lab = Lab::new();
    lab.put("notes/trip/day 1.md", "# Day 1\n");

    let trashed = ok(lab.library.delete("notes/trip").await, "delete");

    assert_eq!(
        trashed,
        TrashResult {
            trashed_to: ".trash/notes/trip".to_owned()
        }
    );
    assert_eq!(lab.text(".trash/notes/trip/day 1.md"), "# Day 1\n");
    let tree = ok(lab.library.tree().await, "tree");
    assert!(
        tree.entries.iter().all(|entry| entry.path != "notes/trip"),
        "{tree:?}"
    );
}

/// Deleting through the library is deleting by hand: the agent's reconciliation records the
/// file as deleted (and drops its exercise items), so it is never made again.
#[tokio::test]
async fn the_agent_never_makes_a_deleted_file_again() {
    for (path, kind, key) in [
        ("guides/grammar/past.md", MaterialKind::Guide, "past"),
        (EXERCISES, MaterialKind::Exercises, "past-simple-irregular"),
    ] {
        let lab = Lab::new();
        let (text, records) = exercises();
        lab.put("guides/grammar/past.md", "# Past\n");
        lab.put(EXERCISES, &text);
        lab.write_state(&NotebookState {
            created: vec![
                guide("guides/grammar/past.md", "past"),
                created(EXERCISES, MaterialKind::Exercises, "past-simple-irregular"),
            ],
            items: records,
            ..NotebookState::default()
        });

        ok(lab.library.delete(path).await, path);

        let state = lab.state();
        let existing = lab.existing().await;
        let reconciled = reconcile(&state, &existing).unwrap_or(state);
        assert_eq!(
            reconciled
                .deleted
                .iter()
                .map(|record| record.path.as_str())
                .collect::<Vec<_>>(),
            [path]
        );
        assert!(was_deleted(&reconciled, kind, key), "{path}");
        if kind == MaterialKind::Exercises {
            assert_eq!(reconciled.items, Vec::new());
        }
    }
}

#[tokio::test]
async fn delete_refuses_the_note_takers_places() {
    for path in ["sessions", "exercises", "guides", "progress.md"] {
        let lab = Lab::new();
        lab.put(
            "sessions/2026-12-01-1530.md",
            &session("2026-12-01T15:30:00-03:00", "done"),
        );
        lab.put(EXERCISES, &exercises().0);
        lab.put("guides/grammar/past.md", "# Past\n");
        lab.put("progress.md", "---\ntype: progress\n---\n");

        let message = protected(lab.library.delete(path).await, path);

        assert_eq!(message, PROTECTED_REASON, "{path}");
        assert!(lab.exists(path), "{path}");
        assert!(!lab.exists(".trash"), "{path}");
    }
}

#[tokio::test]
async fn delete_of_a_missing_entry_is_not_found() {
    let lab = Lab::new();
    lab.put("notes/a.md", "# A\n");

    let message = not_found(lab.library.delete("notes/missing.md").await, "delete");

    assert_eq!(message, "notes/missing.md does not exist.");
}

#[tokio::test]
async fn delete_never_reaches_hidden_or_outside_paths() {
    for path in [
        ".tutor",
        ".tutor/state.json",
        ".trash/notes/a.md",
        "../x.md",
    ] {
        let lab = Lab::new();
        lab.write_state(&NotebookState::default());
        lab.put(".trash/notes/a.md", "# Trashed\n");

        path_refused(lab.library.delete(path).await, path);

        assert!(lab.exists(STATE), "{path}");
        assert!(lab.exists(".trash/notes/a.md"), "{path}");
    }
}

// ---------------------------------------------------------------- checking answers

fn verdicts(view: &LibraryFile) -> Vec<Option<Verdict>> {
    view.items.iter().map(|item| item.verdict).collect()
}

#[tokio::test]
async fn check_grades_exact_answers_now_and_queues_the_rest() {
    let lab = Lab::new();
    let (text, records) = filled_exercises();
    let note = lab.put(EXERCISES, &text);
    lab.write_state(&NotebookState {
        items: records,
        ..NotebookState::default()
    });

    let view = ok(lab.library.check(EXERCISES).await, "check");

    let written = lab.text(EXERCISES);
    assert!(
        written.contains("1. Yesterday I Went to the cinema.\n   ✓\n"),
        "{written}"
    );
    assert!(
        written.contains("2. She maked a cake last week.\n   > [!success]- Solution"),
        "{written}"
    ); // for the model
    assert_eq!(written.matches('✓').count(), 2); // item 1 now, item 4 as it was: never twice
    assert_eq!(
        lab.state()
            .items
            .iter()
            .map(|item| (item.id.as_str(), item.verdict))
            .collect::<Vec<_>>(),
        [
            ("past-simple-irregular/1/1", Some(Verdict::Right)),
            ("past-simple-irregular/1/2", None),
            ("past-simple-irregular/1/3", None),
            ("past-simple-irregular/1/4", None),
            ("past-simple-irregular/1/5", Some(Verdict::Right)),
        ]
    );
    assert_eq!(lab.checks(), [(lab.folder.clone(), EXERCISES.to_owned())]);
    assert_eq!(view.path, EXERCISES);
    assert_eq!(view.text, written);
    assert_eq!(view.version, version(&note));
    assert_eq!(view.checkable, 1);
    assert!(view.checking);
    assert_eq!(
        verdicts(&view),
        [Some(Verdict::Right), None, None, None, Some(Verdict::Right)]
    );
}

#[tokio::test]
async fn check_with_only_exact_answers_queues_nothing() {
    let lab = Lab::new();
    let (text, records) = exercises();
    let text = text
        .replace(
            "1. Yesterday I ____ to the cinema.",
            "1. Yesterday I WENT to the cinema.",
        )
        .replace("3. We ____ the film twice.", "3. We  saw  the film twice.");
    lab.put(EXERCISES, &text);
    lab.write_state(&NotebookState {
        items: records,
        ..NotebookState::default()
    });

    let view = ok(lab.library.check(EXERCISES).await, "check");

    assert_eq!(lab.checks(), Vec::new());
    assert_eq!((view.checkable, view.checking), (0, false));
    assert_eq!(
        verdicts(&view),
        [Some(Verdict::Right), None, Some(Verdict::Right), None, None]
    );
}

#[tokio::test]
async fn check_with_nothing_filled_writes_nothing() {
    let lab = Lab::new();
    let (text, records) = exercises();
    let note = lab.put(EXERCISES, &text);
    lab.write_state(&NotebookState {
        items: records,
        ..NotebookState::default()
    });
    let before = version(&note);

    let view = ok(lab.library.check(EXERCISES).await, "check");

    assert_eq!(lab.text(EXERCISES), text);
    assert_eq!(view.version, before);
    assert_eq!(lab.checks(), Vec::new());
}

/// Verdicts and `state.json` change together, under the lock the note-taker shares.
#[tokio::test]
async fn check_waits_for_the_state_lock() {
    let lab = Lab::new();
    let (text, records) = filled_exercises();
    lab.put(EXERCISES, &text);
    lab.write_state(&NotebookState {
        items: records,
        ..NotebookState::default()
    });
    let lock = lab.notebook.state_lock();
    let held = lock.lock().await;

    let checking = {
        let library = Arc::clone(&lab.library);
        tokio::spawn(async move {
            library
                .check(EXERCISES)
                .await
                .map(|_| ())
                .map_err(|error| error.to_string())
        })
    };
    let waited = waits(&checking).await;
    assert_eq!(lab.text(EXERCISES), text);
    drop(held);

    checking
        .await
        .expect("the check's task")
        .expect("the check");
    assert!(waited, "the check did not wait for the state lock");
    let written = lab.text(EXERCISES);
    let before_item_2 = written
        .split("2. She maked")
        .next()
        .expect("the text before item 2");
    assert!(before_item_2.contains("   ✓\n"), "{written}");
}

#[tokio::test]
async fn check_of_a_missing_file_is_not_found() {
    let lab = Lab::new();
    lab.write_state(&NotebookState {
        items: exercises().1,
        ..NotebookState::default()
    });

    let message = not_found(lab.library.check(EXERCISES).await, "check");

    assert_eq!(message, format!("{EXERCISES} does not exist."));
    assert_eq!(lab.checks(), Vec::new());
}

#[tokio::test]
async fn check_never_reaches_hidden_paths() {
    let lab = Lab::new();
    lab.write_state(&NotebookState::default());

    path_refused(lab.library.check(".tutor/state.json").await, "check");
}

// ---------------------------------------------------------------- audit: versions

/// A version is opaque to the UI, but one the api cannot have built matches no file: never a
/// 500, never a write; the conflict carries the note as it is.
#[tokio::test]
async fn write_with_a_version_no_file_can_have_is_a_conflict() {
    let huge = format!("{}-1", "9".repeat(5000));
    for given in [
        "",
        "garbage",
        "12",
        "-",
        "1-2-3",
        "abc-12",
        "12-abc",
        huge.as_str(),
    ] {
        let lab = Lab::new();
        lab.put("notes/a.md", "# A\n");

        let current = conflict(
            lab.library
                .write(new_note("notes/a.md", "# Mine\n", Some(given)))
                .await,
            given,
        )
        .expect("the note as it is");

        assert_eq!(lab.text("notes/a.md"), "# A\n", "{given:.20}");
        assert_eq!(current.text, "# A\n", "{given:.20}");
    }
}

#[tokio::test]
async fn write_with_a_version_no_file_can_have_never_creates_the_note() {
    let lab = Lab::new();
    fs::create_dir_all(lab.path("notes")).expect("a folder");

    let current = conflict(
        lab.library
            .write(new_note("notes/new.md", "# New\n", Some("garbage")))
            .await,
        "write",
    );

    assert_eq!(current, None);
    assert!(!lab.exists("notes/new.md"));
}

/// Names longer than 120 characters are refused only as new names: a note named that way
/// outside the app can still be edited.
#[tokio::test]
async fn write_keeps_a_long_name_the_learner_gave_the_file_by_hand() {
    let lab = Lab::new();
    let path = format!("notes/{}.md", "n".repeat(150));
    let note = lab.put(&path, "# Long\n");

    let written = ok(
        lab.library
            .write(new_note(&path, "# Long\n\nMore.\n", Some(&version(&note))))
            .await,
        "write",
    );

    assert_eq!(written.text, "# Long\n\nMore.\n");
    assert_eq!(lab.text(&path), "# Long\n\nMore.\n");
}

// ---------------------------------------------------------------- audit: new names

/// Global Constraints: "A new name has at most 120 characters. Violations answer 422".
#[tokio::test]
async fn make_folder_refuses_a_name_longer_than_120_characters() {
    let lab = Lab::new();
    fs::create_dir_all(lab.path("notes")).expect("a folder");

    let message = path_refused(
        lab.library
            .make_folder(&format!("notes/{}", "f".repeat(121)))
            .await,
        "make_folder",
    );

    assert_eq!(message, TOO_LONG);
    assert_eq!(fs::read_dir(lab.path("notes")).expect("notes/").count(), 0);
    ok(
        lab.library
            .make_folder(&format!("notes/{}", "f".repeat(120)))
            .await,
        "the longest new name",
    );
    assert!(lab.path(&format!("notes/{}", "f".repeat(120))).is_dir());
}

/// Global Constraints: created files are new names, at most 120 characters with `.md`.
#[tokio::test]
async fn creating_a_note_refuses_a_name_longer_than_120_characters() {
    let lab = Lab::new();
    fs::create_dir_all(lab.path("notes")).expect("a folder");

    let message = path_refused(
        lab.library
            .write(new_note(
                &format!("notes/{}.md", "n".repeat(118)),
                "# Long\n",
                None,
            ))
            .await,
        "write",
    );

    assert_eq!(message, TOO_LONG);
    assert_eq!(fs::read_dir(lab.path("notes")).expect("notes/").count(), 0);
    ok(
        lab.library
            .write(new_note(
                &format!("notes/{}.md", "n".repeat(117)),
                "# Ok\n",
                None,
            ))
            .await,
        "the longest new note",
    );
}

// ---------------------------------------------------------------- audit: renaming

#[tokio::test]
async fn renaming_to_the_same_name_is_already_there() {
    for path in ["notes/a.md", "notes/trip"] {
        let lab = Lab::new();
        lab.put("notes/a.md", "# A\n");
        lab.put("notes/trip/day 1.md", "# Day 1\n");

        let message = exists(lab.library.move_entry(rename(path, path)).await, path);

        assert_eq!(message, format!("{path} already exists."));
        assert_eq!(lab.text("notes/a.md"), "# A\n");
        assert_eq!(lab.text("notes/trip/day 1.md"), "# Day 1\n");
    }
}

/// A renamed note must stay a note: the tree, search and the note-taker only see `.md`.
#[tokio::test]
async fn a_session_note_keeps_a_markdown_name() {
    let source = "sessions/2026-12-01-1530.md";
    for notes in ["pending", "done"] {
        for target in [
            "sessions/2026-12-01-1530",
            "sessions/2026-12-01-1530.txt",
            "sessions/2026-12-01-1530.MD",
        ] {
            let lab = Lab::new();
            lab.put(source, &session("2026-12-01T15:30:00-03:00", notes));

            path_refused(lab.library.move_entry(rename(source, target)).await, target);

            assert!(lab.exists(source), "{target}");
            assert!(!lab.exists(target), "{target}");
            assert_eq!(lab.notes_queued(), Vec::new(), "{target}");
        }
    }
}

/// With `state.json` unreadable there are no records to follow the guide; the file the
/// note-taker reports and rebuilds is not replaced by an empty one.
#[tokio::test]
async fn renaming_guides_leaves_a_broken_state_json_alone() {
    let lab = Lab::new();
    lab.put("guides/grammar/past.md", "# Past\n");
    lab.put(STATE, BROKEN_STATE);

    ok(
        lab.library
            .move_entry(rename("guides/grammar/past.md", "guides/grammar/b.md"))
            .await,
        "move the guide",
    );
    ok(
        lab.library
            .move_entry(rename("guides/grammar", "guides/gramática"))
            .await,
        "move the category",
    );

    assert_eq!(lab.text(STATE), BROKEN_STATE);
    assert_eq!(lab.text("guides/gramática/b.md"), "# Past\n");
}

/// Nothing the agent recorded moved: `state.json` keeps its bytes and its stamp, and a folder
/// that never had one does not get one.
#[tokio::test]
async fn renaming_the_learners_own_notes_leaves_state_json_alone() {
    let lab = Lab::new();
    lab.put("notes/a.md", "# A\n");
    ok(
        lab.library
            .move_entry(rename("notes/a.md", "notes/b.md"))
            .await,
        "move",
    );
    assert!(!lab.exists(".tutor"));

    lab.write_state(&NotebookState {
        created: vec![guide("guides/grammar/past.md", "past-simple")],
        ..NotebookState::default()
    });
    let state = lab.path(STATE);
    let before = (fs::read(&state).expect("state.json"), disk_stamp(&state));
    ok(
        lab.library
            .move_entry(rename("notes/b.md", "notes/c.md"))
            .await,
        "move again",
    );

    assert_eq!(
        (fs::read(&state).expect("state.json"), disk_stamp(&state)),
        before
    );
}

/// Only the top-level `sessions/`, `exercises/`, `guides/` and `progress.md` (and files directly
/// in `exercises/`) are the note-taker's: the same names deeper down are the learner's.
#[tokio::test]
async fn names_like_the_note_takers_places_elsewhere_are_free() {
    for (source, target) in [
        ("notes/sessions", "notes/conversations"),
        ("notes/exercises", "notes/practice"),
        ("notes/guides", "notes/reference"),
        ("notes/progress.md", "notes/goals.md"),
        ("guides/sessions", "guides/talks"),
        ("sessions/nested", "sessions/older"),
        ("exercises/extra", "exercises/more"),
    ] {
        let lab = Lab::new();
        if rel(source).suffix() == ".md" {
            lab.put(source, "# Mine\n");
        } else {
            lab.put(&format!("{source}/inside.md"), "# Mine\n");
        }

        let moved = ok(lab.library.move_entry(rename(source, target)).await, source);
        let trashed = ok(lab.library.delete(target).await, target);

        assert_eq!(
            moved,
            MoveResult {
                path: target.to_owned()
            }
        );
        assert_eq!(
            trashed,
            TrashResult {
                trashed_to: format!(".trash/{target}")
            }
        );
        assert!(!lab.exists(source), "{source}");
        assert!(!lab.exists(target), "{target}");
    }
}

#[tokio::test]
async fn deleting_a_folder_that_holds_names_like_the_note_takers_places() {
    let lab = Lab::new();
    lab.put(
        "notes/sessions/2026-12-01-1530.md",
        &session("2026-12-01T15:30:00-03:00", "done"),
    );
    lab.put("notes/exercises/past.md", "# Past\n");
    lab.put("notes/progress.md", "# Progress\n");
    lab.put(
        "sessions/2026-12-01-1530.md",
        &session("2026-12-01T15:30:00-03:00", "done"),
    );

    let trashed = ok(lab.library.delete("notes").await, "delete");

    assert_eq!(
        trashed,
        TrashResult {
            trashed_to: ".trash/notes".to_owned()
        }
    );
    assert!(lab.exists(".trash/notes/sessions/2026-12-01-1530.md"));
    assert!(lab.exists(".trash/notes/progress.md"));
    assert!(lab.exists("sessions/2026-12-01-1530.md"));
}

// ---------------------------------------------------------------- audit: a broken state.json

/// Only recorded items can be checked, and a broken `state.json` holds no records: the file
/// keeps its text, `state.json` keeps its bytes, and nothing goes to the model.
#[tokio::test]
async fn check_with_a_broken_state_json_writes_nothing() {
    let lab = Lab::new();
    let (text, _) = filled_exercises();
    lab.put(EXERCISES, &text);
    lab.put(STATE, BROKEN_STATE);

    let view = ok(lab.library.check(EXERCISES).await, "check");

    assert_eq!(lab.text(EXERCISES), text);
    assert_eq!(lab.text(STATE), BROKEN_STATE);
    assert_eq!(lab.checks(), Vec::new());
    assert_eq!(
        (view.items, view.checkable, view.checking),
        (Vec::new(), 0, false)
    );
}

/// The check part (the dashboard's is Task 17's).
#[tokio::test]
async fn a_state_json_that_does_not_fit_its_schema_is_broken_too() {
    for text in ["[]", "{\"created\": \"not a list\"}", ""] {
        let lab = Lab::new();
        let (exercises_text, _) = filled_exercises();
        lab.put(EXERCISES, &exercises_text);
        lab.put(STATE, text);

        let view = ok(lab.library.check(EXERCISES).await, "check");

        assert_eq!(view.items, Vec::new(), "{text:?}");
        assert_eq!(lab.checks(), Vec::new(), "{text:?}");
        assert_eq!(lab.text(STATE), text);
    }
}

// ---------------------------------------------------------------- the plan's additions

/// Review Focus 1: on FAT and exFAT a modification time keeps 2 seconds. Another app saves the
/// note within the same 2 seconds (the same time on disk) but at another size: the version the
/// editor read still conflicts, and nothing is written.
#[tokio::test]
async fn a_version_truncated_to_two_seconds_still_conflicts_on_a_new_size() {
    let lab = Lab::new();
    let two_seconds = i128::from(MTIME_S) * 1_000_000_000;
    let note = lab.put("notes/a.md", "# A\n");
    touch(&note, two_seconds);
    let read = ok(lab.library.file("notes/a.md").await, "file");
    fs::write(&note, "# A, saved elsewhere\n").expect("saved elsewhere");
    touch(&note, two_seconds);
    assert_eq!(disk_stamp(&note).mtime_ns, two_seconds);

    let current = conflict(
        lab.library
            .write(new_note("notes/a.md", "# Mine\n", Some(&read.version)))
            .await,
        "write",
    )
    .expect("the note as it is");

    assert_eq!(lab.text("notes/a.md"), "# A, saved elsewhere\n");
    assert_eq!(current.text, "# A, saved elsewhere\n");
}

/// On Windows, a rename that changes only the letter case finds its target already there: 409,
/// and nothing changes.
#[cfg(windows)]
#[tokio::test]
async fn a_case_only_rename_is_409_on_windows() {
    let lab = Lab::new();
    lab.put("notes/a.md", "# A\n");

    let message = exists(
        lab.library
            .move_entry(rename("notes/a.md", "notes/A.md"))
            .await,
        "move",
    );

    assert_eq!(message, "notes/A.md already exists.");
    assert_eq!(lab.text("notes/a.md"), "# A\n");
}

/// A folder renamed into itself is refused as a 422 before anything is made: a rename keeps an
/// entry in its folder (`SAME_FOLDER`), so the store's own refusal is never reached.
#[tokio::test]
async fn a_folder_moved_into_itself_is_422() {
    let lab = Lab::new();
    lab.put("notes/trip/day 1.md", "# Day 1\n");

    let message = path_refused(
        lab.library
            .move_entry(rename("notes/trip", "notes/trip/inner"))
            .await,
        "move",
    );

    assert_eq!(message, SAME_FOLDER);
    assert!(!lab.exists("notes/trip/inner"));
    assert_eq!(lab.text("notes/trip/day 1.md"), "# Day 1\n");
}

// ---------------------------------------------------------------- pinned from Python

#[test]
fn same_folder_is_python_s_words() {
    assert_eq!(SAME_FOLDER, "Rename keeps an entry in its folder.");
}

fn stamp(mtime_ns: i128, size: u64) -> Expected {
    Expected::Stamp(Stamp { mtime_ns, size })
}

/// `_stamp_of`: `partition("-")`, then Python's `int()` on each part; anything that does not
/// read matches no file.
#[test]
fn stamp_of_reads_a_version_as_python_s_int_does() {
    assert_eq!(stamp_of(None), Expected::Absent);
    for (given, expected) in [
        ("12-34", stamp(12, 34)),
        (" 12 - 34 ", stamp(12, 34)),
        ("\t7\t-\t8\t", stamp(7, 8)),
        (" 12\n-1", stamp(12, 1)),
        ("\u{3000}12\u{3000}-34", stamp(12, 34)),
        ("\u{85}12\u{85}-3", stamp(12, 3)),
        ("\u{a0}12-3", stamp(12, 3)),
        ("1_000-2", stamp(1000, 2)),
        ("1_2-3_4", stamp(12, 34)),
        ("+5-3", stamp(5, 3)),
        ("00012-0034", stamp(12, 34)),
        ("0-0", stamp(0, 0)),
        ("١٢-٣", stamp(12, 3)),
        ("\u{661}_\u{662}-3", stamp(12, 3)),
        ("１２-３", stamp(12, 3)),
        ("𝟙𝟚-3", stamp(12, 3)),
        ("-5-3", Expected::Never),
        ("12-34-56", Expected::Never),
        ("12-", Expected::Never),
        ("-", Expected::Never),
        ("", Expected::Never),
        (" -3", Expected::Never),
        ("12-\t", Expected::Never),
        ("1__0-1", Expected::Never),
        ("_12-34", Expected::Never),
        ("12_-34", Expected::Never),
        ("0x10-1", Expected::Never),
        ("1e3-2", Expected::Never),
        ("1.0-2", Expected::Never),
        ("1 2-3", Expected::Never),
        ("1\u{2009}2-3", Expected::Never),
        ("12\u{0}-3", Expected::Never),
        ("\u{1c}12-3", Expected::Never),
        ("\u{200b}12-3", Expected::Never),
        ("²-3", Expected::Never),
        ("Ⅷ-3", Expected::Never),
    ] {
        assert_eq!(stamp_of(Some(given)), expected, "{given:?}");
    }
}

/// Parts no file's stamp can hold match no file: Python built a stamp (an mtime past `i128`, a
/// negative or huge size) that matched none, or refused 5,000 digits (`int()`'s limit).
#[test]
fn stamp_of_a_version_no_file_can_have_is_never() {
    let wide = format!("{}-1", "9".repeat(41));
    let huge_size = format!("1-{}", "9".repeat(23));
    let limit = format!("{}-1", "9".repeat(5000));
    for given in ["12--5", wide.as_str(), huge_size.as_str(), limit.as_str()] {
        assert_eq!(stamp_of(Some(given)), Expected::Never, "{given:.30}");
    }
}

/// A version spelled as Python's `int()` reads it (spaces around, Unicode digits) is the
/// file's version: the write goes through.
#[tokio::test]
async fn a_version_spelled_otherwise_of_the_same_stamp_writes() {
    let lab = Lab::new();
    let note = lab.put("notes/a.md", "# A\n");
    touch(&note, i128::from(MTIME_S) * 1_000_000_000);
    let real = disk_stamp(&note);
    let arabic: String = real
        .mtime_ns
        .to_string()
        .chars()
        .map(|digit| char::from_u32(0x660 + digit.to_digit(10).expect("a digit")).expect("a digit"))
        .collect();

    ok(
        lab.library
            .write(new_note(
                "notes/a.md",
                "# B\n",
                Some(&format!(" {} - {} ", real.mtime_ns, real.size)),
            ))
            .await,
        "spaced",
    );
    assert_eq!(lab.text("notes/a.md"), "# B\n");

    touch(&note, i128::from(MTIME_S) * 1_000_000_000);
    let size: String = disk_stamp(&note)
        .size
        .to_string()
        .chars()
        .map(|digit| {
            char::from_u32(0xFF10 + digit.to_digit(10).expect("a digit")).expect("a digit")
        })
        .collect();
    ok(
        lab.library
            .write(new_note(
                "notes/a.md",
                "# C\n",
                Some(&format!("{arabic}-{size}")),
            ))
            .await,
        "in other digits",
    );
    assert_eq!(lab.text("notes/a.md"), "# C\n");
}

/// `_check_new_name`: at most 120 characters (not bytes), counting `.md`.
#[test]
fn check_new_name_counts_characters() {
    for (name, allowed) in [
        ("x".repeat(120), true),
        ("x".repeat(121), false),
        ("é".repeat(120), true),
        ("é".repeat(121), false),
        (format!("{}.md", "x".repeat(117)), true),
        (format!("{}.md", "x".repeat(118)), false),
    ] {
        let given = check_new_name(&rel(&format!("notes/{name}")));

        if allowed {
            assert_eq!(given, Ok(()), "{}", name.chars().count());
        } else {
            assert_eq!(
                given,
                Err(LibraryPathError(TOO_LONG.to_owned())),
                "{}",
                name.chars().count()
            );
        }
    }
}

/// The order of a rename's refusals, pinned from Python: another folder before a missing
/// source; a missing source before a target that is no note; a name too long before a
/// protected source.
#[tokio::test]
async fn a_rename_s_refusals_come_in_python_s_order() {
    let lab = Lab::new();
    lab.put("notes/a.md", "# A\n");
    lab.put(
        "sessions/2026-12-01-1530.md",
        &session("2026-12-01T15:30:00-03:00", "done"),
    );
    fs::create_dir_all(lab.path("notes/trip")).expect("a folder");
    let long = "x".repeat(121);

    assert_eq!(
        path_refused(
            lab.library
                .move_entry(rename("notes/missing.md", "other/x.md"))
                .await,
            "another folder"
        ),
        SAME_FOLDER
    );
    assert_eq!(
        not_found(
            lab.library
                .move_entry(rename("notes/missing.md", "notes/x.txt"))
                .await,
            "missing"
        ),
        "notes/missing.md does not exist."
    );
    assert_eq!(
        path_refused(
            lab.library.move_entry(rename("sessions", &long)).await,
            "too long"
        ),
        TOO_LONG
    );
    assert_eq!(
        path_refused(
            lab.library
                .move_entry(rename("notes/a.md", "notes/b.txt"))
                .await,
            "no note"
        ),
        "'notes/b.txt' is not a Markdown note (.md)."
    );
    assert_eq!(
        ok(
            lab.library
                .move_entry(rename("notes/trip", "notes/trip.md"))
                .await,
            "a folder may end in .md"
        ),
        MoveResult {
            path: "notes/trip.md".to_owned()
        }
    );
}

/// More of `int()`'s edges, pinned from Python (Task 18 audit): one sign only, and none after
/// white space past it; underscores only between digits; digits of several scripts in one
/// number; the white space `int()` turns into a space (not `\u{feff}` or `\u{180e}`); and the
/// 4,300-digit limit, exactly.
#[test]
fn stamp_of_reads_odd_spellings_as_python_s_int_does() {
    let zeros = "0".repeat(4300);
    let too_many = "0".repeat(4301);
    let cases: Vec<(String, Expected)> = vec![
        ("+-5-1".to_owned(), Expected::Never),
        ("--5-1".to_owned(), Expected::Never),
        ("\u{663}_-1".to_owned(), Expected::Never),
        (format!("{zeros}-1"), stamp(0, 1)),
        (format!("{too_many}-1"), Expected::Never),
        (format!("5-{zeros}"), stamp(5, 0)),
        (format!("5-{too_many}"), Expected::Never),
        ("1-+\u{3000}3".to_owned(), Expected::Never),
        ("1-\u{3000}+3".to_owned(), stamp(1, 3)),
        ("\u{b}5\u{c}-\u{c}3\u{b}".to_owned(), stamp(5, 3)),
        ("5_0-3".to_owned(), stamp(50, 3)),
        ("5-_3".to_owned(), Expected::Never),
        ("5-3_".to_owned(), Expected::Never),
        ("+5-+3".to_owned(), stamp(5, 3)),
        ("5-\u{663}_".to_owned(), Expected::Never),
        ("5-\u{663}_\u{663}".to_owned(), stamp(5, 33)),
        ("0_0-0".to_owned(), stamp(0, 0)),
        ("\u{661}\u{ff12}-3".to_owned(), stamp(12, 3)),
        ("1\u{3000}2-3".to_owned(), Expected::Never),
        ("5-+_3".to_owned(), Expected::Never),
        ("+_5-3".to_owned(), Expected::Never),
        ("5-3\u{0}".to_owned(), Expected::Never),
        ("\u{a0}+5-3".to_owned(), stamp(5, 3)),
        ("+\u{a0}5-3".to_owned(), Expected::Never),
        ("5\u{2028}-3".to_owned(), stamp(5, 3)),
        ("5-3\u{2029}".to_owned(), stamp(5, 3)),
        ("\u{feff}5-3".to_owned(), Expected::Never),
        ("\u{180e}5-3".to_owned(), Expected::Never),
        ("\u{2000}5-3".to_owned(), stamp(5, 3)),
        ("\u{205f}5-3".to_owned(), stamp(5, 3)),
        ("5-0x3".to_owned(), Expected::Never),
        ("5-0b1".to_owned(), Expected::Never),
        ("5-0o7".to_owned(), Expected::Never),
        ("5-007".to_owned(), stamp(5, 7)),
        ("5- 7".to_owned(), stamp(5, 7)),
        ("5 -7".to_owned(), stamp(5, 7)),
        ("\u{660}-\u{660}".to_owned(), stamp(0, 0)),
    ];
    for (given, expected) in cases {
        assert_eq!(stamp_of(Some(&given)), expected, "{given:.20?}");
    }
}

/// Ruling (as for its view): a session note whose front matter made Python raise is no pending
/// note, so a rename within `sessions/` goes through and queues nothing. (Python renamed it,
/// then answered a 500.)
#[tokio::test]
async fn moving_a_session_note_python_could_not_read_queues_nothing() {
    let lab = Lab::new();
    lab.put(
        "sessions/2026-02-30-1000.md",
        "---\ntype: session\nstarted: 2026-02-30 10:00:00\nnotes: pending\n---\n# Odd\n",
    );

    let moved = ok(
        lab.library
            .move_entry(rename("sessions/2026-02-30-1000.md", "sessions/odd.md"))
            .await,
        "move",
    );

    assert_eq!(
        moved,
        MoveResult {
            path: "sessions/odd.md".to_owned()
        }
    );
    assert_eq!(lab.notes_queued(), Vec::new());
}
