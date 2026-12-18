//! The library's reading side (`vt_api::services::library`), as `vt_api/services/library.py`
//! has it: the tree, a note's view, search and the progress panel, over the folder in use (the
//! notebook service's) through the shared read cache; and the helpers they stand on,
//! `parse_note` (Python's `_parse`), `properties_json` (`_json`) and
//! `pydatetime::from_timestamp_utc` (`_when`).
//!
//! The tests translate these sections of `6f457fd:services/api/tests/unit/test_library_service.py`
//! and keep their names (without `test_`): "the tree", "a file", "search", "the panel", "the
//! default clock", "audit: odd front matter", the file-view and dashboard cases of "audit: a broken
//! state.json", and "audit: odd timestamps". Parametrized tests become loops. The folder is real
//! (the local folder in a temporary directory); the notebook service is the real one (Task 13) with
//! its worker faked (`FakeNoteTaker`), and the library's worker is `FakeLibraryWorker`. Session
//! notes are read in a local zone at UTC-3, as Python's tests set `TZ=ART3`.
//!
//! Left out here, for Task 18: the `check` part of `test_the_library_works_on_the_folder_in_use`
//! and of `test_a_state_json_that_does_not_fit_its_schema_is_broken_too`.
//! `test_search_does_not_fold_unchanged_notes_again` measured CPU time; here it checks that the
//! views a search made are kept by the cache and used by the next search instead of folding
//! again (a view kept by hand shows through).
//!
//! The rest compare with `tests/golden/library.json`'s `when` and `json` sections, recorded by
//! `tests/golden/record_library.py` from Python 3.14.10: `_when` over modification times (float
//! seconds, microseconds rounded half to even, nothing outside the years 1 to 9999), and `_json`
//! over front matter of every YAML type, aliases that hold themselves, per-property budgets and
//! an alias bomb. The plan's rulings apply on top: an integer past 64 bits is an `f64`, past
//! `f64`'s range `null`; a set is written in file order.
//!
//! Python's behaviours pinned here that its tests leave out, checked by running Python:
//! - The panel's `today` is the date of `now()` in its own offset, each session's day the date
//!   of its `started` in its own offset: with `now` at 01:00 in Tokyo on 12-02 (16:00 UTC on
//!   12-01), Python gave a streak of 3, practised today, 3 sessions and 60 minutes this week.
//! - Times travel as pydantic writes them: `2025-12-02T13:00:00.123457Z`.
//! - A key that is `True` and one that is `1` are one key in Python's dicts (`{1: a, true: b}`
//!   gives `"1": "b"`), in the golden's `containers` case.

mod notebook_support;
mod scaling_support;

#[path = "notebook_support/library.rs"]
mod library_worker;
#[path = "notebook_support/note_taker.rs"]
mod note_taker;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::{self, FileTimes};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use chrono::{
    DateTime, Datelike as _, FixedOffset, Local, NaiveDate, TimeZone as _, Timelike as _,
};
use library_worker::FakeLibraryWorker;
use note_taker::FakeNoteTaker;
use notebook_support::folders::{FakeHomes, MemorySettings, local_folders, saved_folder};
use notebook_support::{disk_stamp, put, rel, touch};
use serde::Deserialize;
use serde_json::{Map, Value as Json, json};
use tempfile::TempDir;
use vt_api::domain::library::notes::{note_title, version_of};
use vt_api::domain::library::paths::PROTECTED_REASON;
use vt_api::domain::notebook::exercises::{ExerciseItem, ExerciseSet, append_set};
use vt_api::domain::notebook::frontmatter::split_front_matter;
use vt_api::domain::notebook::progress::read_progress;
use vt_api::domain::notebook::state::{ExerciseItemRecord, NotebookState, dump_state};
use vt_api::pydatetime::{LocalZone, from_timestamp_utc, local_zone};
use vt_api::pyyaml::Value;
use vt_api::services::folder_cache::{FolderCache, SearchView};
use vt_api::services::library::{
    GOALS_SHOWN, LibraryError, LibraryService, LibraryWorker, MISTAKES_SHOWN, PROPERTY_VALUES_MAX,
    RECENT_SHOWN, parse_note, properties_json,
};
use vt_api::services::notebook::{NotebookDeps, NotebookService};
use vt_api::services::provider_gate::ProviderGate;
use vt_contracts::library::{
    Dashboard, EntryKind, ExerciseItemView, ExerciseStats, GoalView, LibraryFile, MistakeView,
    NoteKind, Protection, SearchResult, TreeEntry, Verdict,
};
use vt_contracts::notebook::NotebookSettings;

const GOLDEN_TEXT: &str = include_str!("golden/library.json");

const STATE: &str = ".tutor/state.json";
const EXERCISES: &str = "exercises/past-simple-irregular.md";

/// 2026-12-01 00:00 UTC: a modification time given to files by hand.
const MTIME_S: i64 = 1_796_083_200;

/// 2025-12-02 13:00 UTC.
const BASE_S: i64 = 1_764_680_400;

/// `state.json` cut short (a sync tool, an editor): not JSON.
const BROKEN_STATE: &str = "{\"created\": [";

type Clock = Arc<dyn Fn() -> DateTime<FixedOffset> + Send + Sync>;

// ---------------------------------------------------------------- time

fn offset(hours: i32) -> FixedOffset {
    FixedOffset::east_opt(hours * 3600).expect("an offset")
}

fn at(
    hours: i32,
    (year, month, day): (i32, u32, u32),
    (hour, minute): (u32, u32),
) -> DateTime<FixedOffset> {
    offset(hours)
        .with_ymd_and_hms(year, month, day, hour, minute, 0)
        .single()
        .expect("a time")
}

/// `NOW`: the api's clock, Wednesday 2026-12-02 at noon in Buenos Aires.
fn now() -> DateTime<FixedOffset> {
    at(-3, (2026, 12, 2), (12, 0))
}

fn clock(at: DateTime<FixedOffset>) -> Clock {
    Arc::new(move || at)
}

/// The api's local zone: UTC-3, as Python's tests set `TZ=ART3`.
fn zone() -> LocalZone {
    local_zone(|_| FixedOffset::west_opt(3 * 3600))
}

/// The UTC time of `seconds` past the epoch.
fn utc(seconds: i64, micros: u32) -> DateTime<FixedOffset> {
    chrono::Utc
        .timestamp_opt(seconds, micros * 1000)
        .single()
        .expect("a time")
        .fixed_offset()
}

// ---------------------------------------------------------------- the lab

/// The library over `VT_NOTES_DIR` (`folder`, not made yet), with the real notebook service.
struct Lab {
    temp: TempDir,
    folder: PathBuf,
    repository: Arc<MemorySettings>,
    notebook: Arc<NotebookService>,
    worker: Arc<FakeLibraryWorker>,
    cache: Arc<FolderCache>,
}

impl Lab {
    fn new() -> Self {
        let temp = TempDir::new().expect("a temporary folder");
        let folder = temp.path().join("notes");
        let repository = MemorySettings::new();
        let cache = Arc::new(FolderCache::new(zone()));
        let notebook = NotebookService::new(NotebookDeps {
            repository: Arc::clone(&repository) as _,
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
        Self {
            temp,
            folder,
            repository,
            notebook,
            worker: FakeLibraryWorker::new(),
            cache,
        }
    }

    /// The library, its clock at `NOW`.
    fn library(&self) -> Arc<LibraryService> {
        self.library_at(clock(now()))
    }

    fn library_at(&self, now: Clock) -> Arc<LibraryService> {
        LibraryService::new(
            Arc::clone(&self.notebook),
            Arc::clone(&self.worker) as Arc<dyn LibraryWorker>,
            Arc::clone(&self.cache),
            now,
        )
    }
}

// ---------------------------------------------------------------- files

/// `_put`: a file the learner, Obsidian or the agent left in the folder, dated by hand when
/// `mtime_s` is given.
fn put_at(folder: &Path, path: &str, text: &str, mtime_s: Option<i64>) -> PathBuf {
    let file = put(folder, path, text);
    if let Some(seconds) = mtime_s {
        touch(&file, i128::from(seconds) * 1_000_000_000);
    }
    file
}

fn put_in(folder: &Path, path: &str, text: &str) -> PathBuf {
    put_at(folder, path, text, None)
}

/// `_version`: the version of the file on disk now.
fn version(file: &Path) -> String {
    let stamp = disk_stamp(file);
    version_of(stamp.mtime_ns, stamp.size)
}

fn write_state(folder: &Path, state: &NotebookState) {
    put_in(folder, STATE, &dump_state(state));
}

/// `_session`: a session note written by hand (as Obsidian would): timestamps as YAML gives
/// them, unquoted, unless the caller quotes them.
fn session(
    started: &str,
    ended: Option<&str>,
    notes: &str,
    title: Option<&str>,
    mistakes: &[(&str, &str)],
) -> String {
    let mut lines = vec![
        "---".to_owned(),
        "type: session".to_owned(),
        format!("started: {started}"),
    ];
    if let Some(ended) = ended {
        lines.push(format!("ended: {ended}"));
    }
    lines.extend([
        "level: B1".to_owned(),
        format!("notes: {notes}"),
        "notes_attempts: 0".to_owned(),
    ]);
    if let Some(title) = title {
        lines.push(format!("title: {title}"));
    }
    if !mistakes.is_empty() {
        lines.push("mistakes:".to_owned());
        for (key, label) in mistakes {
            lines.extend([
                format!("- key: {key}"),
                format!("  label: {label}"),
                "  examples: []".to_owned(),
            ]);
        }
    }
    lines.extend(
        [
            "---",
            "",
            "## Conversation",
            "",
            "**You:** Yesterday I goed to an interview.",
            "",
        ]
        .map(str::to_owned),
    );
    lines.join("\n")
}

fn done(started: &str) -> String {
    session(started, None, "done", None, &[])
}

fn item(prompt: &str, answer: &str) -> ExerciseItem {
    ExerciseItem {
        prompt: prompt.to_owned(),
        answers: vec![answer.to_owned()],
        hint: None,
    }
}

/// `_exercises`: the agent's exercise file for `past-simple-irregular`, as written, and its
/// records.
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

fn protected() -> Protection {
    Protection {
        rename: Some(PROTECTED_REASON.to_owned()),
        delete: Some(PROTECTED_REASON.to_owned()),
    }
}

fn free() -> Protection {
    Protection::default()
}

fn rename_protected() -> Protection {
    Protection {
        rename: Some(PROTECTED_REASON.to_owned()),
        delete: None,
    }
}

/// Python's `float(int(digits))`: the nearest `f64`.
fn float(digits: &str) -> f64 {
    digits.parse().expect("digits")
}

fn object(value: &Json) -> Map<String, Json> {
    value.as_object().expect("an object").clone()
}

// ---------------------------------------------------------------- the service's answers

async fn tree_of(library: &LibraryService) -> Vec<TreeEntry> {
    library
        .tree()
        .await
        .unwrap_or_else(|error| panic!("tree: {error}"))
        .entries
}

async fn file(library: &LibraryService, path: &str) -> LibraryFile {
    library
        .file(path)
        .await
        .unwrap_or_else(|error| panic!("file {path}: {error}"))
}

async fn search(library: &LibraryService, query: &str) -> Vec<SearchResult> {
    library
        .search(query)
        .await
        .unwrap_or_else(|error| panic!("search {query}: {error}"))
        .results
}

async fn dashboard(library: &LibraryService) -> Dashboard {
    library
        .dashboard()
        .await
        .unwrap_or_else(|error| panic!("dashboard: {error}"))
}

/// The library's error, where it must refuse.
fn refused<T>(result: Result<T, LibraryError>, what: &str) -> LibraryError {
    match result {
        Ok(_) => panic!("{what}: answered where it must refuse"),
        Err(error) => error,
    }
}

/// `_found`: each result's path, and what its snippets show as the match.
fn found(results: &[SearchResult]) -> Vec<(String, Vec<String>)> {
    results
        .iter()
        .map(|result| {
            (
                result.path.clone(),
                result
                    .snippets
                    .iter()
                    .map(|snippet| snippet.match_.clone())
                    .collect(),
            )
        })
        .collect()
}

fn paths_of(results: &[SearchResult]) -> Vec<String> {
    results.iter().map(|result| result.path.clone()).collect()
}

// ---------------------------------------------------------------- the tree

#[tokio::test]
async fn tree_lists_folders_and_notes_with_their_protection() {
    let lab = Lab::new();
    let folder = &lab.folder;
    put_in(
        folder,
        "sessions/2026-12-01-1530.md",
        &done("2026-12-01T15:30:00-03:00"),
    );
    put_in(folder, EXERCISES, &exercises().0);
    put_in(folder, "guides/grammar/past.md", "# Past\n");
    put_in(folder, "progress.md", "---\ntype: progress\n---\n");
    put_in(folder, "notes/a.md", "# A\n");
    put_in(folder, "notes/b.txt", "not a note");
    put_in(folder, "data.json", "{}");
    put_in(folder, ".tutor/state.json", "{}");
    put_in(folder, ".trash/old.md", "# Old\n");
    put_in(folder, ".obsidian/workspace.md", "# Workspace\n");
    fs::create_dir_all(folder.join("empty")).expect("a folder");
    fs::create_dir_all(folder.join("sessions/nested")).expect("a folder");

    let entries: BTreeMap<String, TreeEntry> = tree_of(&lab.library())
        .await
        .into_iter()
        .map(|entry| (entry.path.clone(), entry))
        .collect();

    let folders: BTreeSet<&str> = entries
        .iter()
        .filter(|(_, entry)| entry.kind == EntryKind::Folder)
        .map(|(path, _)| path.as_str())
        .collect();
    assert_eq!(
        folders,
        BTreeSet::from([
            "sessions",
            "sessions/nested",
            "exercises",
            "guides",
            "guides/grammar",
            "notes",
            "empty",
        ])
    );
    let protections: BTreeMap<&str, Protection> = entries
        .iter()
        .map(|(path, entry)| (path.as_str(), entry.protection.clone()))
        .collect();
    assert_eq!(
        protections,
        BTreeMap::from([
            ("sessions", protected()),
            ("sessions/2026-12-01-1530.md", free()),
            ("sessions/nested", free()),
            ("exercises", protected()),
            (EXERCISES, rename_protected()),
            ("guides", protected()),
            ("guides/grammar", free()),
            ("guides/grammar/past.md", free()),
            ("progress.md", protected()),
            ("notes", free()),
            ("notes/a.md", free()),
            ("empty", free()),
        ])
    );
}

#[tokio::test]
async fn tree_gives_each_file_its_modification_time() {
    let lab = Lab::new();
    put_at(&lab.folder, "notes/a.md", "# A\n", Some(BASE_S)); // 2025-12-02 13:00 UTC

    let entries = tree_of(&lab.library()).await;

    let entry = entries
        .iter()
        .find(|entry| entry.path == "notes/a.md")
        .expect("the note");
    let modified = entry.modified.expect("a time");
    assert_eq!(modified, utc(BASE_S, 0));
    assert_eq!(modified.offset().local_minus_utc(), 0);
}

#[tokio::test]
async fn tree_of_a_folder_that_does_not_exist_yet_is_empty() {
    let lab = Lab::new();

    assert_eq!(tree_of(&lab.library()).await, Vec::new());
}

/// The saved folder, else `VT_NOTES_DIR`: switching it in Settings switches the library. (The
/// Python test also checked one note there; that part is Task 18's.)
#[tokio::test]
async fn the_library_works_on_the_folder_in_use() {
    let lab = Lab::new();
    let saved = lab.temp.path().join("saved");
    put_in(&lab.folder, "notes/environment.md", "# Environment\n");
    put_in(&saved, "notes/saved.md", "# Saved\n");
    lab.repository.set(Some(saved_folder(&saved)));
    let library = lab.library();

    let paths: BTreeSet<String> = tree_of(&library)
        .await
        .into_iter()
        .map(|entry| entry.path)
        .collect();

    assert!(paths.contains("notes/saved.md"), "{paths:?}");
    assert!(!paths.contains("notes/environment.md"), "{paths:?}");
    assert_eq!(file(&library, "notes/saved.md").await.title, "Saved");
    assert!(matches!(
        refused(library.file("notes/environment.md").await, "file"),
        LibraryError::NotFound(_)
    ));
}

// ---------------------------------------------------------------- a file

#[tokio::test]
async fn file_view_of_a_pending_session_note() {
    let lab = Lab::new();
    let path = "sessions/2026-12-01-1530.md";
    let note = put_in(
        &lab.folder,
        path,
        &session(
            "2026-12-01T15:30:12-03:00",
            Some("2026-12-01T15:52:40-03:00"),
            "pending",
            None,
            &[],
        ),
    );

    let view = file(&lab.library(), path).await;

    assert_eq!(
        view,
        LibraryFile {
            path: path.to_owned(),
            text: fs::read_to_string(&note).expect("the note"),
            version: version(&note),
            title: "2026-12-01-1530".to_owned(), // no title yet, no `# ` heading: the file name
            kind: NoteKind::Session,
            properties: Some(object(&json!({
                "type": "session",
                "started": "2026-12-01T15:30:12-03:00",
                "ended": "2026-12-01T15:52:40-03:00",
                "level": "B1",
                "notes": "pending",
                "notes_attempts": 0,
            }))),
            properties_error: None,
            items: Vec::new(),
            checkable: 0,
            checking: false,
            check_error: None,
            notes_pending: true,
            protection: free(),
        }
    );
}

#[tokio::test]
async fn file_view_of_a_completed_session_note() {
    let lab = Lab::new();
    let path = "sessions/2026-12-01-1530.md";
    put_in(
        &lab.folder,
        path,
        &session(
            "2026-12-01T15:30:12-03:00",
            None,
            "done",
            Some("Practising a job interview"),
            &[],
        ),
    );

    let view = file(&lab.library(), path).await;

    assert_eq!(
        (view.kind, view.title.as_str(), view.notes_pending),
        (NoteKind::Session, "Practising a job interview", false)
    );
}

/// Front matter written by hand: YAML reads dates and times as objects, which JSON cannot
/// carry. They become ISO strings, nested ones too; everything else keeps its JSON type.
#[tokio::test]
async fn file_properties_are_json_dates_become_iso_strings() {
    let lab = Lab::new();
    put_in(
        &lab.folder,
        "notes/café.md",
        "---\ntitle: Café notes\ncreated: 2026-12-01\nstarted: 2026-12-01T15:30:12-03:00\nnaive: \
         2026-11-29T10:00:00\ntags:\n- grammar\n- B1\nnested:\n  when: 2026-11-30\n  count: \
         3\ndone: true\nscore: 0.5\nempty:\n---\n# Heading\n\nBody.\n",
    );

    let view = file(&lab.library(), "notes/café.md").await;

    assert_eq!(
        view.properties,
        Some(object(&json!({
            "title": "Café notes",
            "created": "2026-12-01",
            "started": "2026-12-01T15:30:12-03:00",
            "naive": "2026-11-29T10:00:00",
            "tags": ["grammar", "B1"],
            "nested": {"when": "2026-11-30", "count": 3},
            "done": true,
            "score": 0.5,
            "empty": null,
        })))
    );
    assert_eq!(view.properties_error, None);
    assert_eq!(
        (view.title.as_str(), view.kind),
        ("Café notes", NoteKind::Note)
    );
    let travelled: LibraryFile =
        serde_json::from_str(&serde_json::to_string(&view).expect("JSON")).expect("read back");
    assert_eq!(travelled, view); // it travels as JSON
}

#[tokio::test]
async fn file_without_front_matter_has_no_properties() {
    let lab = Lab::new();
    put_in(&lab.folder, "notes/plain.md", "# A plain note\n\nText.\n");

    let view = file(&lab.library(), "notes/plain.md").await;

    assert_eq!((view.properties, view.properties_error), (None, None));
    assert_eq!(
        (view.title.as_str(), view.kind),
        ("A plain note", NoteKind::Note)
    );
}

#[tokio::test]
async fn file_with_broken_front_matter_says_why() {
    let lab = Lab::new();
    let text = "---\ntitle: [unclosed\n---\n# Broken\n";
    put_in(&lab.folder, "notes/broken.md", text);
    let broken = split_front_matter(text).expect_err("a broken front matter");

    let view = file(&lab.library(), "notes/broken.md").await;

    assert_eq!(view.properties, None);
    assert_eq!(view.properties_error, Some(broken.to_string()));
    assert_eq!(view.text, text);
}

#[tokio::test]
async fn file_view_of_progress_is_protected() {
    let lab = Lab::new();
    put_in(
        &lab.folder,
        "progress.md",
        "---\ntype: progress\ngoals: []\n---\n",
    );

    let view = file(&lab.library(), "progress.md").await;

    assert_eq!(
        (view.kind, view.protection),
        (NoteKind::Progress, protected())
    );
}

/// Its recorded items (only this file's), how many are filled and not judged yet (exact or
/// not), and the worker's check status for it.
#[tokio::test]
async fn file_view_of_an_exercise_file() {
    let lab = Lab::new();
    let (text, records) = filled_exercises();
    let note = put_in(&lab.folder, EXERCISES, &text);
    let other = ExerciseItemRecord {
        id: "articles/1/1".to_owned(),
        path: "exercises/articles.md".to_owned(),
        set: 1,
        number: 1,
        prompt: "I saw ____ elephant.".to_owned(),
        answers: vec!["an".to_owned()],
        verdict: None,
    };
    let mut items = records.clone();
    items.push(other);
    write_state(
        &lab.folder,
        &NotebookState {
            items,
            ..NotebookState::default()
        },
    );
    lab.worker
        .set_check_error(&lab.folder, EXERCISES, "The provider is down.");

    let view = file(&lab.library(), EXERCISES).await;

    assert_eq!(view.kind, NoteKind::Exercises);
    assert_eq!(view.title, "Irregular past simple");
    assert_eq!(view.version, version(&note));
    assert_eq!(
        view.items,
        records
            .iter()
            .map(|record| ExerciseItemView {
                id: record.id.clone(),
                set: 1,
                number: record.number,
                verdict: record.verdict,
            })
            .collect::<Vec<_>>()
    );
    assert_eq!(view.checkable, 2); // item 1 (exact) and item 2 (for the model)
    assert_eq!(
        (view.checking, view.check_error.as_deref()),
        (false, Some("The provider is down."))
    );
    assert_eq!(view.protection, rename_protected());
    assert!(!view.notes_pending);
}

#[tokio::test]
async fn file_view_shows_a_check_in_progress() {
    let lab = Lab::new();
    let (text, records) = filled_exercises();
    put_in(&lab.folder, EXERCISES, &text);
    write_state(
        &lab.folder,
        &NotebookState {
            items: records,
            ..NotebookState::default()
        },
    );
    lab.worker.add_check(&lab.folder, EXERCISES);

    assert!(file(&lab.library(), EXERCISES).await.checking);
}

#[tokio::test]
async fn file_that_does_not_exist_is_not_found() {
    let lab = Lab::new();
    put_in(&lab.folder, "notes/a.md", "# A\n");

    let error = refused(lab.library().file("notes/missing.md").await, "file");

    match error {
        LibraryError::NotFound(message) => {
            assert_eq!(message, "notes/missing.md does not exist.");
        }
        other => panic!("refused otherwise than NotFound: {other}"),
    }
}

#[tokio::test]
async fn file_never_reaches_hidden_or_outside_paths() {
    let lab = Lab::new();
    write_state(&lab.folder, &NotebookState::default());
    put_in(&lab.folder, ".trash/notes/a.md", "# Trashed\n");
    put_in(&lab.folder, "notes/.hidden.md", "# Hidden\n");
    let library = lab.library();
    for path in [
        ".tutor/state.json",
        ".trash/notes/a.md",
        "notes/.hidden.md",
        "../outside.md",
        "/etc/x.md",
    ] {
        let error = refused(library.file(path).await, path);

        assert!(matches!(error, LibraryError::Path(_)), "{path}: {error}");
    }
}

// ---------------------------------------------------------------- search

#[tokio::test]
async fn search_finds_names_first_then_content() {
    let lab = Lab::new();
    let folder = &lab.folder;
    put_in(
        folder,
        "notes/phrasal.md",
        "---\ntitle: Phrasal verbs\n---\n# Phrasal\n\nGet up early. Then get over it.\n",
    );
    put_in(
        folder,
        "sessions/2026-12-01-1000.md",
        &session(
            "2026-12-01T10:00:00-03:00",
            None,
            "done",
            Some("Get together"),
            &[],
        ),
    );
    put_in(
        folder,
        "notes/other.md",
        "# Other\n\nI need to get going.\n",
    );
    put_in(
        folder,
        "notes/unrelated.md",
        "# Unrelated\n\nNothing here.\n",
    );
    put_in(folder, "notes/get.txt", "get get get");
    put_in(folder, "data.json", "{\"get\": 1}");
    write_state(
        folder,
        &NotebookState {
            agent_focus: Some("get it right".to_owned()),
            ..NotebookState::default()
        },
    );
    put_in(folder, ".trash/get.md", "# Get\n\nget\n");
    put_in(folder, ".obsidian/get.md", "# Get\n\nget\n");

    let results = search(&lab.library(), "GET").await;

    assert_eq!(
        results
            .iter()
            .take(1)
            .map(|result| (result.path.as_str(), result.name_match))
            .collect::<Vec<_>>(),
        [("sessions/2026-12-01-1000.md", true)]
    );
    assert_eq!(
        paths_of(&results).into_iter().collect::<BTreeSet<_>>(),
        BTreeSet::from([
            "sessions/2026-12-01-1000.md".to_owned(),
            "notes/phrasal.md".to_owned(),
            "notes/other.md".to_owned(),
        ])
    );
    let phrasal = results
        .iter()
        .find(|result| result.path == "notes/phrasal.md")
        .expect("the phrasal verbs");
    assert_eq!(
        (phrasal.title.as_str(), phrasal.name_match),
        ("Phrasal verbs", false)
    );
    let first = &phrasal.snippets[0];
    assert_eq!(first.match_, "Get"); // as the note wrote it
    assert!(first.after.starts_with(" up early."), "{first:?}");
    let other = results
        .iter()
        .find(|result| result.path == "notes/other.md")
        .expect("the other");
    assert_eq!(other.title, "Other");
}

#[tokio::test]
async fn search_ignores_accents_and_needs_two_characters() {
    let lab = Lab::new();
    put_in(
        &lab.folder,
        "guides/Guía #2.md",
        "# Guía de verbos\n\nLa guía.\n",
    );
    let library = lab.library();

    let accented = search(&library, "guia").await;
    let short = search(&library, "g").await;

    assert_eq!(
        accented
            .iter()
            .map(|result| (
                result.path.as_str(),
                result.title.as_str(),
                result.name_match
            ))
            .collect::<Vec<_>>(),
        [("guides/Guía #2.md", "Guía de verbos", true)]
    );
    assert_eq!(short, Vec::new());
}

#[tokio::test]
async fn search_reads_the_new_text_of_a_changed_note() {
    let lab = Lab::new();
    let library = lab.library();
    let note = put_in(&lab.folder, "notes/a.md", "# A\n\nabout cats\n");
    assert_eq!(paths_of(&search(&library, "cats").await), ["notes/a.md"]);

    fs::write(&note, "# A\n\nabout dogs, a longer text now\n").expect("written");

    assert_eq!(search(&library, "cats").await, Vec::new());
    assert_eq!(paths_of(&search(&library, "dogs").await), ["notes/a.md"]);
}

/// The folder is switched in Settings between two searches. Both folders hold the same note,
/// path, size and modification time alike, with other words in it: each search finds the words
/// of the folder in use, before and after switching back.
#[tokio::test]
async fn search_never_shows_the_text_of_the_folder_it_left() {
    let lab = Lab::new();
    let one = lab.temp.path().join("one");
    let two = lab.temp.path().join("two");
    put_at(&one, "notes/a.md", "# A\n\nabout cats\n", Some(MTIME_S));
    put_at(&two, "notes/a.md", "# A\n\nabout dogs\n", Some(MTIME_S));
    let library = lab.library();

    lab.repository.set(Some(saved_folder(&one)));
    let in_one = search(&library, "cats").await;
    lab.repository.set(Some(saved_folder(&two)));
    let cats_in_two = search(&library, "cats").await;
    let dogs_in_two = search(&library, "dogs").await;
    lab.repository.set(Some(saved_folder(&one)));
    let dogs_back_in_one = search(&library, "dogs").await;
    let cats_back_in_one = search(&library, "cats").await;

    let cats = vec![("notes/a.md".to_owned(), vec!["cats".to_owned()])];
    assert_eq!(found(&in_one), cats);
    assert_eq!(found(&cats_back_in_one), cats);
    assert_eq!(
        found(&dogs_in_two),
        [("notes/a.md".to_owned(), vec!["dogs".to_owned()])]
    );
    assert_eq!(cats_in_two, Vec::new());
    assert_eq!(dogs_back_in_one, Vec::new());
}

/// A note is deleted, then a sync tool brings back a file of the same size with the old
/// modification time, but another text: search finds the text that is there now.
#[tokio::test]
async fn search_of_a_note_restored_with_its_old_stamp_finds_its_new_text() {
    let lab = Lab::new();
    let library = lab.library();
    let note = put_at(
        &lab.folder,
        "notes/a.md",
        "# A\n\nabout cats\n",
        Some(MTIME_S),
    );
    let before = found(&search(&library, "cats").await);
    fs::remove_file(&note).expect("deleted");
    let gone = search(&library, "cats").await;
    put_at(
        &lab.folder,
        "notes/a.md",
        "# A\n\nabout dogs\n",
        Some(MTIME_S),
    );

    assert_eq!(before, [("notes/a.md".to_owned(), vec!["cats".to_owned()])]);
    assert_eq!(gone, Vec::new());
    assert_eq!(
        found(&search(&library, "dogs").await),
        [("notes/a.md".to_owned(), vec!["dogs".to_owned()])]
    );
    assert_eq!(search(&library, "cats").await, Vec::new());
}

/// Final review in Python: every search folded every note again, although the read cache knew
/// none had changed. Each note's view (its title and folded text) is kept by its stamp: after a
/// search, the cache holds every note's view, and the next search uses it instead of folding
/// again (a title kept by hand for an unchanged note shows through).
#[tokio::test]
async fn search_does_not_fold_unchanged_notes_again() {
    let lab = Lab::new();
    let library = lab.library();
    let zygote = put_in(
        &lab.folder,
        "notes/zygote.md",
        "# Zygote\n\nA zygote is a cell.\n",
    );
    let other = put_in(
        &lab.folder,
        "guides/long.md",
        "# Long guide\n\nNo such word.\n",
    );

    let first = search(&library, "zygote").await;

    assert_eq!(
        found(&first),
        [("notes/zygote.md".to_owned(), vec!["Zygote".to_owned()])]
    );
    for (path, file, title) in [
        ("notes/zygote.md", &zygote, "Zygote"),
        ("guides/long.md", &other, "Long guide"),
    ] {
        let kept = lab
            .cache
            .search_view(&lab.folder, &rel(path), disk_stamp(file))
            .expect("the view the search made");
        assert_eq!(kept.title, title, "{path}");
    }

    let stamp = disk_stamp(&zygote);
    let kept = lab
        .cache
        .search_view(&lab.folder, &rel("notes/zygote.md"), stamp)
        .expect("the view");
    lab.cache.keep_search_view(
        &lab.folder,
        rel("notes/zygote.md"),
        SearchView {
            stamp,
            title: "Kept by the cache".to_owned(),
            folded: Arc::clone(&kept.folded),
        },
    );
    let next = search(&library, "cell").await;

    assert_eq!(
        next.iter()
            .map(|result| (result.path.as_str(), result.title.as_str()))
            .collect::<Vec<_>>(),
        [("notes/zygote.md", "Kept by the cache")]
    );
}

// ---------------------------------------------------------------- the panel

/// `_seed_sessions` (Review Focus 4): hand-made and odd session notes, today being Wednesday
/// 2026-12-02. s3 is Monday by its own clock, Sunday in the api's offset: it keeps both the
/// week and the streak. Broken notes are skipped, never a 500.
#[allow(clippy::too_many_lines, reason = "one Python fixture, note by note")]
fn seed_sessions(folder: &Path) {
    let irregular = ("past-simple-irregular", "Irregular past simple");
    let articles = ("articles", "Articles");
    let notes = [
        (
            "s1",
            session(
                "2026-12-02T00:01:00-03:00",
                Some("2026-12-02T00:31:00-03:00"),
                "done",
                None,
                &[irregular, articles],
            ),
        ),
        (
            "s2",
            session(
                "'2026-12-01T23:59:00-03:00'",
                Some("'2026-12-02T00:09:00-03:00'"),
                "done",
                None,
                &[irregular, ("prepositions-of-time", "Prepositions of time")],
            ),
        ),
        (
            "s3",
            session(
                "2026-11-30T07:00:00+09:00",
                None,
                "done",
                None,
                &[irregular],
            ),
        ),
        (
            "s4",
            session(
                "2026-11-29T10:00:00",
                Some("2026-11-29T10:20:00"),
                "done",
                None,
                &[("third-person-s", "Third person -s")],
            ),
        ),
        (
            "s5",
            session(
                "2026-12-01T10:00:00-03:00",
                Some("2026-12-01T09:00:00-03:00"),
                "done",
                None,
                &[articles, ("word-order", "Word order")],
            ),
        ),
        (
            "s6",
            session(
                "2026-12-03T09:00:00-03:00",
                Some("2026-12-03T09:15:00-03:00"),
                "done",
                None,
                &[],
            ),
        ),
        (
            "s7",
            session(
                "2026-11-27T18:00:00-03:00",
                Some("2026-11-27T18:30:00-03:00"),
                "done",
                None,
                &[("false-friends", "False friends")],
            ),
        ),
        (
            "s8",
            session(
                "2026-12-01T12:00:00-03:00",
                Some("later"),
                "done",
                None,
                &[],
            ),
        ),
    ];
    for (name, text) in notes {
        put_in(folder, &format!("sessions/{name}.md"), &text);
    }
    put_in(
        folder,
        "sessions/no-start.md",
        "---\ntype: session\nnotes: done\n---\n",
    );
    put_in(
        folder,
        "sessions/broken.md",
        "---\ntype: session\nstarted: [unclosed\n---\n",
    );
    put_in(
        folder,
        "sessions/not-a-session.md",
        "# Just a note in sessions\n",
    );
}

#[tokio::test]
async fn dashboard_figures_on_odd_session_notes() {
    let lab = Lab::new();
    seed_sessions(&lab.folder);

    let panel = dashboard(&lab.library()).await;

    assert_eq!((panel.streak_days, panel.practised_today), (4, true));
    assert_eq!((panel.week_sessions, panel.week_minutes), (5, 40));
}

#[tokio::test]
async fn dashboard_streak_alive_from_yesterday() {
    let lab = Lab::new();
    seed_sessions(&lab.folder);
    let friday = at(-3, (2026, 12, 4), (9, 0));

    let panel = dashboard(&lab.library_at(clock(friday))).await;

    // 12-03 (s6) is yesterday, 12-02 the day before: alive, not practised today.
    assert_eq!((panel.streak_days, panel.practised_today), (5, false));
}

fn mistake(key: &str, label: &str, sessions: i64, exercises_path: Option<&str>) -> MistakeView {
    MistakeView {
        key: key.to_owned(),
        label: label.to_owned(),
        sessions,
        exercises_path: exercises_path.map(str::to_owned),
    }
}

#[tokio::test]
async fn dashboard_mistakes_top_five_with_their_exercises() {
    let lab = Lab::new();
    seed_sessions(&lab.folder);
    put_in(&lab.folder, EXERCISES, &exercises().0);

    let mistakes = dashboard(&lab.library()).await.mistakes;

    assert_eq!(
        mistakes,
        [
            mistake(
                "past-simple-irregular",
                "Irregular past simple",
                3,
                Some(EXERCISES)
            ),
            mistake("articles", "Articles", 2, None),
            mistake("false-friends", "False friends", 1, None),
            mistake("prepositions-of-time", "Prepositions of time", 1, None),
            mistake("third-person-s", "Third person -s", 1, None),
        ]
    );
}

#[tokio::test]
async fn dashboard_exercises_count_items_of_files_that_exist() {
    let lab = Lab::new();
    let (text, mut records) = exercises();
    records[0].verdict = Some(Verdict::Right);
    records[1].verdict = Some(Verdict::Wrong);
    let gone = [Some(Verdict::Right), Some(Verdict::Wrong), None]
        .into_iter()
        .zip(1_i64..)
        .map(|(verdict, number)| ExerciseItemRecord {
            id: format!("gone/1/{number}"),
            path: "exercises/gone.md".to_owned(),
            set: 1,
            number,
            prompt: "I ____ it.".to_owned(),
            answers: vec!["did".to_owned()],
            verdict,
        });
    put_in(&lab.folder, EXERCISES, &text);
    records.extend(gone);
    write_state(
        &lab.folder,
        &NotebookState {
            items: records,
            ..NotebookState::default()
        },
    );

    let figures = dashboard(&lab.library()).await.exercises;

    assert_eq!(
        figures,
        ExerciseStats {
            judged: 2,
            right: 1,
            to_do: 3
        }
    );
}

fn goal(id: Option<&str>, title: &str) -> GoalView {
    GoalView {
        id: id.map(str::to_owned),
        title: title.to_owned(),
    }
}

#[tokio::test]
async fn dashboard_goals_are_the_first_five_active() {
    let lab = Lab::new();
    put_in(
        &lab.folder,
        "progress.md",
        "---\ntype: progress\ngoals:\n- {id: g1, title: Hold a job interview, status: \
         active}\n- {id: g2, title: Order at a restaurant, status: done}\n- Talk about my \
         weekend\n- {id: g4, title: Goal four, status: active}\n- {id: g5, title: Goal five, \
         status: active}\n- {id: g6, title: Goal six, status: active}\n- {id: g7, title: Goal \
         seven, status: active}\n- {id: g8, title: Goal eight, status: dropped}\n---\n",
    );

    let panel = dashboard(&lab.library()).await;

    assert_eq!(
        panel.goals,
        [
            goal(Some("g1"), "Hold a job interview"),
            goal(None, "Talk about my weekend"),
            goal(Some("g4"), "Goal four"),
            goal(Some("g5"), "Goal five"),
            goal(Some("g6"), "Goal six"),
        ]
    );
    assert_eq!(panel.goals_error, None);
}

#[tokio::test]
async fn dashboard_says_why_progress_cannot_be_read() {
    for text in [
        "---\ngoals: [unclosed\n---\n",
        "---\ngoals: not a list\n---\n",
        "---\ntype: progress\ngoals: []\n", // never closed
    ] {
        let lab = Lab::new();
        seed_sessions(&lab.folder);
        put_in(&lab.folder, "progress.md", text);
        let broken = read_progress(Some(text)).expect_err("a broken progress.md");

        let panel = dashboard(&lab.library()).await;

        assert_eq!(panel.goals, Vec::new(), "{text:?}");
        let error = panel.goals_error.expect("why");
        assert!(error.contains(&broken.message), "{text:?}: {error}");
        assert_eq!(error, broken.to_string(), "{text:?}");
        assert_eq!(panel.streak_days, 4, "{text:?}"); // the rest of the panel is still there
    }
}

/// The 8 most recently modified notes, newest first, `progress.md` left out (it has its own
/// place on the panel), with their kind and title. Only notes: no JSON, nothing hidden.
#[tokio::test]
async fn dashboard_recent_notes() {
    let lab = Lab::new();
    let folder = &lab.folder;
    let files = [
        ("notes/old-1.md", "# Old one\n".to_owned()),
        ("notes/old-2.md", "# Old two\n".to_owned()),
        (
            "guides/grammar/past.md",
            "---\ntype: guide\ntitle: Past simple guide\n---\n# Past\n".to_owned(),
        ),
        ("exercises/articles.md", "# Articles\n".to_owned()),
        (
            "sessions/2026-12-01-1000.md",
            session(
                "2026-12-01T10:00:00-03:00",
                None,
                "done",
                Some("At the bakery"),
                &[],
            ),
        ),
        ("notes/plain.md", "No heading here.\n".to_owned()),
        ("notes/heading.md", "# A heading\n".to_owned()),
        (
            "notes/front.md",
            "---\ntitle: Front title\n---\n# Not this\n".to_owned(),
        ),
        ("notes/nine.md", "# Nine\n".to_owned()),
        ("notes/ten.md", "# Ten\n".to_owned()),
        ("progress.md", "---\ntype: progress\n---\n".to_owned()),
        ("data.json", "{}".to_owned()),
        (".tutor/state.json", dump_state(&NotebookState::default())),
        (".trash/notes/gone.md", "# Gone\n".to_owned()),
    ];
    for ((path, text), second) in files.iter().zip(1..) {
        put_at(folder, path, text, Some(BASE_S + second));
    }

    let recent = dashboard(&lab.library()).await.recent;

    assert_eq!(
        recent
            .iter()
            .map(|note| (note.path.as_str(), note.kind, note.title.as_str()))
            .collect::<Vec<_>>(),
        [
            ("notes/ten.md", NoteKind::Note, "Ten"),
            ("notes/nine.md", NoteKind::Note, "Nine"),
            ("notes/front.md", NoteKind::Note, "Front title"),
            ("notes/heading.md", NoteKind::Note, "A heading"),
            ("notes/plain.md", NoteKind::Note, "plain"),
            (
                "sessions/2026-12-01-1000.md",
                NoteKind::Session,
                "At the bakery"
            ),
            ("exercises/articles.md", NoteKind::Exercises, "Articles"),
            (
                "guides/grammar/past.md",
                NoteKind::Guide,
                "Past simple guide"
            ),
        ]
    );
    assert_eq!(recent[0].modified, utc(BASE_S + 10, 0));
    assert_eq!(recent[0].modified.offset().local_minus_utc(), 0);
}

#[tokio::test]
async fn dashboard_of_a_folder_that_does_not_exist_yet() {
    let lab = Lab::new();

    assert_eq!(
        dashboard(&lab.library()).await,
        Dashboard {
            streak_days: 0,
            practised_today: false,
            week_sessions: 0,
            week_minutes: 0,
            exercises: ExerciseStats {
                judged: 0,
                right: 0,
                to_do: 0
            },
            goals: Vec::new(),
            goals_error: None,
            mistakes: Vec::new(),
            recent: Vec::new(),
        }
    );
}

// ---------------------------------------------------------------- the default clock

/// The api's own clock (the wiring hands the library the local time, with its offset): a
/// session started now is today's.
#[tokio::test]
async fn without_a_clock_the_panel_uses_the_api_local_time() {
    let lab = Lab::new();
    let started = Local::now().fixed_offset();
    let started = started.with_nanosecond(0).unwrap_or(started);
    put_in(
        &lab.folder,
        "sessions/now.md",
        &done(&started.format("%Y-%m-%dT%H:%M:%S%:z").to_string()),
    );
    let local: Clock = Arc::new(|| Local::now().fixed_offset());

    let panel = dashboard(&lab.library_at(local)).await;

    assert_eq!((panel.streak_days, panel.practised_today), (1, true));
}

// ---------------------------------------------------------------- audit: odd front matter

/// YAML tags Obsidian never writes but a hand or a script can: bytes, sets, ordered maps,
/// mappings keyed by dates, numbers or null. Each becomes something JSON carries. (Ruling: an
/// integer past 64 bits is an `f64`.)
#[tokio::test]
async fn file_properties_of_odd_yaml_travel_as_json() {
    let lab = Lab::new();
    put_in(
        &lab.folder,
        "notes/odd.md",
        "---\ntitle: Odd YAML\nblob: !!binary aGVsbG8=\ntags: !!set {grammar: null, B1: \
         null}\nordered: !!omap [{first: 1}, {second: 2}]\npairs: !!pairs [{x: 1}, {x: 2}]\nkeys: \
         {2026-12-01: a date, 1: a number, null: nothing}\ndeep: [[2026-11-30, {when: \
         2026-11-29 10:00:00}]]\nbig: 123456789012345678901234567890\n---\nBody.\n",
    );

    let view = file(&lab.library(), "notes/odd.md").await;

    let properties = view.properties.clone().expect("properties");
    assert_eq!(view.properties_error, None);
    assert_eq!(properties["title"], "Odd YAML");
    assert_eq!(properties["blob"], "b'hello'");
    assert_eq!(properties["tags"], "{'grammar', 'B1'}"); // ruling: file order
    assert_eq!(properties["ordered"], json!([["first", 1], ["second", 2]]));
    assert_eq!(properties["pairs"], json!([["x", 1], ["x", 2]]));
    let keys = properties["keys"].as_object().expect("a mapping");
    assert_eq!(keys["2026-12-01"], "a date");
    assert_eq!(keys["1"], "a number");
    assert_eq!(keys["None"], "nothing");
    assert_eq!(
        properties["deep"],
        json!([["2026-11-30", {"when": "2026-11-29T10:00:00"}]])
    );
    assert_eq!(
        properties["big"],
        json!(float("123456789012345678901234567890"))
    );
    let travelled: LibraryFile =
        serde_json::from_str(&serde_json::to_string(&view).expect("JSON")).expect("read back");
    assert_eq!(travelled, view);
}

/// A YAML alias inside its own anchor builds a value that contains itself: the note still
/// opens, and `properties` is finite JSON (`null` where the value holds itself).
#[tokio::test]
async fn file_with_front_matter_that_refers_to_itself_still_opens() {
    for (front, looped) in [
        ("looped: &x [1, *x]\n", json!([1, null])),
        ("looped: &x {self: *x}\n", json!({"self": null})),
    ] {
        let lab = Lab::new();
        let text = format!("---\ntitle: Loop\n{front}---\n# Loop\n");
        put_in(&lab.folder, "notes/loop.md", &text);

        let view = file(&lab.library(), "notes/loop.md").await;

        assert_eq!(view.text, text, "{front}");
        let properties = view.properties.clone().expect("properties");
        assert_eq!(properties["looped"], looped, "{front}");
        let travelled: LibraryFile =
            serde_json::from_str(&serde_json::to_string(&view).expect("JSON")).expect("read back");
        assert_eq!(travelled, view, "{front}");
    }
}

// ---------------------------------------------------------------- audit: a broken state.json

#[tokio::test]
async fn file_view_with_a_broken_state_json_has_no_items() {
    let lab = Lab::new();
    let (text, _) = filled_exercises();
    put_in(&lab.folder, EXERCISES, &text);
    put_in(&lab.folder, STATE, BROKEN_STATE);

    let view = file(&lab.library(), EXERCISES).await;

    assert_eq!((view.items, view.checkable), (Vec::new(), 0));
    assert_eq!(view.text, text);
}

/// No exercise figures can be read, the rest of the panel is still there, and the panel never
/// writes.
#[tokio::test]
async fn dashboard_with_a_broken_state_json() {
    let lab = Lab::new();
    seed_sessions(&lab.folder);
    let (text, _) = filled_exercises();
    put_in(&lab.folder, EXERCISES, &text);
    let state = put_in(&lab.folder, STATE, BROKEN_STATE);

    let panel = dashboard(&lab.library()).await;

    assert_eq!(
        panel.exercises,
        ExerciseStats {
            judged: 0,
            right: 0,
            to_do: 0
        }
    );
    assert_eq!((panel.streak_days, panel.week_sessions), (4, 5));
    assert_eq!(fs::read_to_string(state).expect("state.json"), BROKEN_STATE);
}

/// The dashboard part (the check is Task 18's): a `state.json` that does not fit its schema is
/// broken too.
#[tokio::test]
async fn a_state_json_that_does_not_fit_its_schema_is_broken_too() {
    for text in ["[]", "{\"created\": \"not a list\"}", ""] {
        let lab = Lab::new();
        let (exercises_text, _) = filled_exercises();
        put_in(&lab.folder, EXERCISES, &exercises_text);
        let state = put_in(&lab.folder, STATE, text);

        let panel = dashboard(&lab.library()).await;

        assert_eq!(
            panel.exercises,
            ExerciseStats {
                judged: 0,
                right: 0,
                to_do: 0
            },
            "{text:?}"
        );
        assert_eq!(fs::read_to_string(state).expect("state.json"), text);
    }
}

// ---------------------------------------------------------------- audit: odd timestamps

/// `mtime` set to `seconds` past the epoch, beyond what nanoseconds in a `u64` hold.
fn set_mtime_seconds(path: &Path, seconds: u64) {
    let at = SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
    let file = fs::OpenOptions::new()
        .write(true)
        .open(path)
        .expect("the file opens");
    file.set_times(FileTimes::new().set_accessed(at).set_modified(at))
        .expect("the times are set");
}

/// A broken clock or sync tool can stamp a file far in the future (the disk takes it). The tree
/// and the panel still answer, and list the note.
#[tokio::test]
async fn a_note_dated_past_year_9999_does_not_break_the_tree_or_the_panel() {
    let lab = Lab::new();
    put_in(&lab.folder, "notes/a.md", "# A\n");
    let future = put_in(&lab.folder, "notes/future.md", "# Future\n");
    let year_10000 = 253_402_300_800 + 100;
    set_mtime_seconds(&future, year_10000);
    if disk_stamp(&future).mtime_ns / 1_000_000_000 != i128::from(year_10000) {
        eprintln!("this file system cannot keep such a time");
        return;
    }
    let library = lab.library();

    let tree = tree_of(&library).await;
    let panel = dashboard(&library).await;

    let paths: BTreeSet<String> = tree.into_iter().map(|entry| entry.path).collect();
    assert!(
        paths.contains("notes/a.md") && paths.contains("notes/future.md"),
        "{paths:?}"
    );
    assert!(
        panel.recent.iter().any(|note| note.path == "notes/a.md"),
        "{:?}",
        panel.recent
    );
}

// ---------------------------------------------------------------- the plan's additions

/// A warm library over a vault of `notes` notes (a multiple of 50): session notes (8%), guides
/// (2%) and the learner's notes, with `progress.md`.
async fn warm_vault(notes: usize) -> (Lab, Arc<LibraryService>) {
    let lab = Lab::new();
    for number in 0..notes * 400 / 5_000 {
        let day = 1 + number % 28;
        put_in(
            &lab.folder,
            &format!("sessions/2026-11-{day:02}-{number:04}.md"),
            &session(
                &format!("2026-11-{day:02}T10:00:00-03:00"),
                Some(&format!("2026-11-{day:02}T10:20:00-03:00")),
                "done",
                Some(&format!("Session {number}")),
                &[("past-simple-irregular", "Irregular past simple")],
            ),
        );
    }
    for number in 0..notes * 100 / 5_000 {
        put_in(
            &lab.folder,
            &format!("guides/topic-{:02}/guide-{number:03}.md", number % 10),
            &format!(
                "---\ntype: guide\ntitle: Guide {number}\n---\n# Guide {number}\n\nAbout the past simple.\n"
            ),
        );
    }
    for number in 0..notes * 4_500 / 5_000 {
        let word = if number % 10 == 0 {
            "interview"
        } else {
            "holiday"
        };
        put_in(
            &lab.folder,
            &format!("notes/topic-{:02}/note-{number:04}.md", number / 100),
            &format!(
                "# Note {number}\n\nThe learner wrote about an {word} in Guía número {number}.\n"
            ),
        );
    }
    put_in(
        &lab.folder,
        "progress.md",
        "---\ntype: progress\ngoals:\n- {id: g1, title: Hold a job interview, status: active}\n---\n",
    );
    let library = lab.library();
    // Cold: every file read and folded once.
    assert!(tree_of(&library).await.len() > notes);
    assert_ne!(search(&library, "interview").await.len(), 0);
    dashboard(&library).await;
    (lab, library)
}

/// Review Focus 2: a vault of 5,000 notes (session notes, guides, the learner's notes), once
/// warm, answers the tree, a search and the panel quickly (2 seconds each in the release build).
/// Here each answer's time grows at most 35 times from a vault of 500 notes to 5,000: about
/// ten times when it reads the cache once, a hundred when it works through the notes for each
/// note.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tree_search_and_dashboard_of_5000_notes_answer_in_linear_time_warm() {
    const SIZES: (usize, usize) = (500, 5_000);
    const MAX_RATIO: f64 = scaling_support::LINEAR_TEN_TIMES;
    let (_small_lab, small) = warm_vault(SIZES.0).await;
    let (_large_lab, large) = warm_vault(SIZES.1).await;
    let library_of = |notes: usize| if notes == SIZES.0 { &small } else { &large };

    scaling_support::assert_grows_at_most_async("the tree", SIZES, MAX_RATIO, |notes| {
        let library = library_of(notes);
        async move {
            let started = Instant::now();
            let tree = tree_of(library).await;
            let took = started.elapsed();
            assert!(tree.len() > notes);
            took
        }
    })
    .await;
    scaling_support::assert_grows_at_most_async("search", SIZES, MAX_RATIO, |notes| {
        let library = library_of(notes);
        async move {
            let started = Instant::now();
            let hits = search(library, "interview").await;
            let took = started.elapsed();
            assert_ne!(hits.len(), 0);
            took
        }
    })
    .await;
    scaling_support::assert_grows_at_most_async("the panel", SIZES, MAX_RATIO, |notes| {
        let library = library_of(notes);
        async move {
            let started = Instant::now();
            let panel = dashboard(library).await;
            let took = started.elapsed();
            assert_eq!(panel.recent.len(), RECENT_SHOWN);
            took
        }
    })
    .await;
}

/// The panel's `today` is the date of `now()` in its own offset, and each session counts on
/// the day of its own `started`. Pinned from Python: `now` at 01:00 on 12-02 in Tokyo (16:00 on
/// 12-01 in UTC) gives a streak of 3, practised today, 3 sessions and 60 minutes this week;
/// read in UTC it would be 2 and 40.
#[tokio::test]
async fn the_panel_uses_now_in_its_own_offset() {
    let lab = Lab::new();
    for (name, started, ended) in [
        (
            "a",
            "2026-12-02T00:30:00+09:00",
            "2026-12-02T00:50:00+09:00",
        ),
        (
            "b",
            "2026-12-01T20:00:00-03:00",
            "2026-12-01T20:20:00-03:00",
        ),
        (
            "c",
            "2026-11-30T10:00:00+09:00",
            "2026-11-30T10:20:00+09:00",
        ),
    ] {
        put_in(
            &lab.folder,
            &format!("sessions/{name}.md"),
            &session(started, Some(ended), "done", None, &[]),
        );
    }

    let tokyo = dashboard(&lab.library_at(clock(at(9, (2026, 12, 2), (1, 0))))).await;
    let in_utc = dashboard(&lab.library_at(clock(at(0, (2026, 12, 1), (16, 0))))).await;

    assert_eq!(
        (
            tokyo.streak_days,
            tokyo.practised_today,
            tokyo.week_sessions,
            tokyo.week_minutes
        ),
        (3, true, 3, 60)
    );
    assert_eq!(
        (
            in_utc.streak_days,
            in_utc.practised_today,
            in_utc.week_sessions,
            in_utc.week_minutes
        ),
        (2, true, 2, 40)
    );
}

/// Times travel as pydantic writes them, through `vt_contracts::datetime`: UTC as `Z`, and six
/// digits of fraction when there is one (pinned from Python's `model_dump_json`).
#[tokio::test]
async fn tree_and_recent_notes_send_times_as_pydantic_writes_them() {
    let lab = Lab::new();
    let note = put_in(&lab.folder, "notes/a.md", "# A\n");
    touch(&note, i128::from(BASE_S) * 1_000_000_000 + 123_456_789);
    let library = lab.library();

    let tree = tree_of(&library).await;
    let panel = dashboard(&library).await;

    let entry = tree
        .iter()
        .find(|entry| entry.path == "notes/a.md")
        .expect("the note");
    assert_eq!(
        serde_json::to_value(entry).expect("JSON")["modified"],
        "2025-12-02T13:00:00.123457Z"
    );
    assert_eq!(
        serde_json::to_value(&panel.recent[0]).expect("JSON")["modified"],
        "2025-12-02T13:00:00.123457Z"
    );
}

#[test]
fn the_library_s_constants_are_python_s() {
    assert_eq!(GOALS_SHOWN, 5);
    assert_eq!(MISTAKES_SHOWN, 5);
    assert_eq!(RECENT_SHOWN, 8);
    assert_eq!(PROPERTY_VALUES_MAX, 10_000);
}

/// `_parse`: front matter gives its properties, even empty ones; no front matter gives none;
/// a front matter that cannot be read gives none, its error, and the whole text as the body
/// (so the title comes from the whole text).
#[test]
fn parse_note_reads_a_note_as_python_s_parse() {
    let empty = parse_note("---\n---\nBody.\n");
    assert_eq!(empty.properties, Some(Vec::new()));
    assert_eq!(empty.error, None);
    assert_eq!(empty.body, "Body.\n");

    let titled = parse_note("---\ntitle: T\n---\n# H\n");
    assert_eq!(
        titled.properties,
        Some(vec![("title".to_owned(), Value::Str("T".to_owned()))])
    );
    assert_eq!(titled.body, "# H\n");

    let plain = parse_note("# Plain\n\nText.\n");
    assert_eq!((plain.properties, plain.error), (None, None));
    assert_eq!(plain.body, "# Plain\n\nText.\n");

    let text = "---\ntitle: [unclosed\n---\n# Broken\n";
    let broken = parse_note(text);
    let error = split_front_matter(text).expect_err("broken");
    assert_eq!(broken.properties, None);
    assert_eq!(broken.error, Some(error.to_string()));
    assert_eq!(broken.body, text);
}

/// Set in the child of [`properties_998_levels_deep_fit_in_a_small_stack`].
const SMALL_STACK_CHILD: &str = "VT_LIBRARY_READING_SMALL_STACK_CHILD";

/// The child's threads' stacks, as `RUST_MIN_STACK` sets them: smaller than the 2 MiB of
/// libtest's threads and tokio's workers, which read the notes. Windows' debug legs (measured by
/// `llvm-cov`) take more stack per call than Linux's; the properties of a front matter 998 levels
/// deep took more than 1 MiB here on Linux. Off Windows, a quarter of a mebibyte; on Windows,
/// whose debug frames are bigger, half the default.
const SMALL_STACK: &str = if cfg!(windows) { "1048576" } else { "262144" };

#[test]
fn properties_998_levels_deep_fit_in_a_small_stack() {
    // In a child process: a stack that overflows aborts the process.
    let test = "child_properties_998_levels_deep";
    let output = std::process::Command::new(std::env::current_exe().expect("the test binary"))
        .args([test, "--exact", "--ignored", "--test-threads=1"])
        .env(SMALL_STACK_CHILD, "1")
        .env("RUST_MIN_STACK", SMALL_STACK)
        .output()
        .expect("the test binary runs");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "{test} failed in a child process:\n{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("1 passed"),
        "{test} did not run in the child process:\n{stdout}"
    );
}

#[test]
#[ignore = "run by properties_998_levels_deep_fit_in_a_small_stack, in a child process"]
fn child_properties_998_levels_deep() {
    // A property 998 lists deep (999 levels with the front matter's mapping, within the YAML
    // reader's 1000): reading it, making its JSON (`_json`) and dropping both must not take the
    // stack per level.
    if std::env::var_os(SMALL_STACK_CHILD).is_none() {
        return;
    }
    let text = format!(
        "---\ndeep: {}{}\n---\nThe body.\n",
        "[".repeat(998),
        "]".repeat(998)
    );
    let (meta, body) = split_front_matter(&text).expect("a front matter");
    assert_eq!(body, "The body.\n");

    let properties = properties_json(&meta);

    let mut depth = 0;
    let mut here = &properties["deep"];
    while let Json::Array(items) = here {
        depth += 1;
        match items.as_slice() {
            [inner] => here = inner,
            [] => break,
            _ => panic!("one item per level"),
        }
    }
    assert_eq!(depth, 998);
    drop(properties);
    drop(meta);
}

// ---------------------------------------------------------------- the goldens

#[derive(Deserialize)]
struct Golden {
    when: Vec<WhenCase>,
    json: Vec<JsonCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WhenCase {
    ns: String,
    utc: Option<[u32; 7]>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JsonCase {
    name: String,
    yaml: String,
    properties: Json,
}

fn golden() -> Golden {
    serde_json::from_str(GOLDEN_TEXT).expect("tests/golden/library.json")
}

/// A time as the golden writes it: `[year, month, day, hour, minute, second, microsecond]`.
fn parts(at: DateTime<FixedOffset>) -> [u32; 7] {
    [
        u32::try_from(at.year()).expect("a year in 1..=9999"),
        at.month(),
        at.day(),
        at.hour(),
        at.minute(),
        at.second(),
        at.nanosecond() / 1_000,
    ]
}

/// `_when` over every recorded modification time: the same UTC time, to the microsecond, or
/// none where Python had none.
#[test]
fn from_timestamp_utc_follows_python() {
    for case in golden().when {
        let ns: i128 = case.ns.parse().expect("nanoseconds");

        let given = from_timestamp_utc(ns);

        assert_eq!(given.map(parts), case.utc, "{ns}");
        if let Some(given) = given {
            assert_eq!(given.offset().local_minus_utc(), 0, "{ns}");
        }
    }
}

/// None outside the years 1 to 9999, before as well as after, however far.
#[test]
fn from_timestamp_utc_before_year_1_and_after_year_9999() {
    let first = -62_135_596_800_i128 * 1_000_000_000;
    let past_last = 253_402_300_800_i128 * 1_000_000_000;

    assert_eq!(
        from_timestamp_utc(first).map(parts),
        Some([1, 1, 1, 0, 0, 0, 0])
    );
    assert_eq!(from_timestamp_utc(first - 1_000_000_000), None);
    assert_eq!(
        from_timestamp_utc(past_last - 1_000_000_000).map(parts),
        Some([9999, 12, 31, 23, 59, 59, 0])
    );
    assert_eq!(from_timestamp_utc(past_last), None);
    for far in [i128::MIN, -(10_i128.pow(30)), 10_i128.pow(30), i128::MAX] {
        assert_eq!(from_timestamp_utc(far), None, "{far}");
    }
}

/// The plan's rulings over Python's answer: an integer outside 64 bits is an `f64`, `null`
/// past `f64`'s range.
fn ruled(value: &Json) -> Json {
    match value {
        Json::Object(map) if map.len() == 1 && map.get("int").is_some_and(Json::is_string) => {
            let digits = map["int"].as_str().unwrap_or_default();
            if let Ok(int) = digits.parse::<i64>() {
                json!(int)
            } else if let Ok(int) = digits.parse::<u64>() {
                json!(int)
            } else {
                digits
                    .parse::<f64>()
                    .ok()
                    .filter(|float| float.is_finite())
                    .and_then(serde_json::Number::from_f64)
                    .map_or(Json::Null, Json::Number)
            }
        }
        Json::Object(map) => Json::Object(
            map.iter()
                .map(|(key, inner)| (key.clone(), ruled(inner)))
                .collect(),
        ),
        Json::Array(items) => Json::Array(items.iter().map(ruled).collect()),
        other => other.clone(),
    }
}

fn shortened(value: &Json) -> String {
    let text = value.to_string();
    if text.chars().count() > 300 {
        format!("{}…", text.chars().take(300).collect::<String>())
    } else {
        text
    }
}

/// `_json` over every recorded front matter: each property as Python gave it (the rulings
/// applied), key for key.
#[test]
fn properties_json_follows_python() {
    let mut failures = Vec::new();
    for case in golden().json {
        let parsed = parse_note(&format!("---\n{}---\nBody.\n", case.yaml));
        assert_eq!(parsed.error, None, "{}", case.name);
        let meta = parsed.properties.expect("properties");

        let given = properties_json(&meta);

        let expected = ruled(&case.properties);
        let expected = expected.as_object().expect("an object");
        let keys: Vec<&String> = given.keys().collect();
        let expected_keys: Vec<&String> = expected.keys().collect();
        if keys != expected_keys {
            failures.push(format!(
                "{}: keys {keys:?}, Python's {expected_keys:?}",
                case.name
            ));
        }
        for (key, value) in expected {
            let mine = given.get(key).unwrap_or(&Json::Null);
            if mine != value {
                failures.push(format!(
                    "{} / {key}: gave {}, Python {}",
                    case.name,
                    shortened(mine),
                    shortened(value)
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn properties_of(yaml: &str) -> Map<String, Json> {
    let parsed = parse_note(&format!("---\n{yaml}---\nBody.\n"));
    properties_json(&parsed.properties.expect("properties"))
}

/// Each top-level property has its own budget of `PROPERTY_VALUES_MAX` values, containers
/// counted, keys not: past it a value is `null`, and a container entered before keeps its
/// length, filled with `null`s.
#[test]
fn properties_json_budget_is_per_property_and_cuts_a_container_short() {
    let ones = vec!["1"; 10_005].join(", ");
    let properties = properties_of(&format!("big: [{ones}]\nsmall: [1, 1]\n"));

    let big = properties["big"].as_array().expect("a list");
    assert_eq!(big.len(), 10_005);
    assert!(big[..9_999].iter().all(|value| *value == json!(1)));
    assert!(big[9_999..].iter().all(Json::is_null));
    assert_eq!(properties["small"], json!([1, 1]));

    let inner = vec!["1"; 9_997].join(", ");
    let properties = properties_of(&format!("deep: [[{inner}], [1, 1, 1], [1]]\n"));
    let deep = properties["deep"].as_array().expect("a list");
    assert_eq!(deep.len(), 3);
    assert_eq!(deep[0].as_array().map(Vec::len), Some(9_997));
    assert_eq!(deep[1], json!([null, null, null]));
    assert_eq!(deep[2], Json::Null);
}

/// Integers: exact within `i64` and `u64`; past them an `f64` (ruling); past `f64`'s range
/// `null` (ruling: Python printed every digit, which the UI read as `Infinity`). A bool stays a
/// bool, and floats JSON cannot hold are `null`.
#[test]
fn properties_json_integers_past_64_bits_and_past_f64() {
    let huge = "1".repeat(400);
    let properties = properties_of(&format!(
        "max_u64: 18446744073709551615\npast_u64: 18446744073709551616\nbelow_i64: \
         -9223372036854775809\nhuge: {huge}\nnegative_huge: -{huge}\nflag: true\nnan: .nan\ninf: \
         .inf\n"
    ));

    assert_eq!(properties["max_u64"], json!(u64::MAX));
    assert_eq!(properties["past_u64"], json!(float("18446744073709551616")));
    assert_eq!(
        properties["below_i64"],
        json!(float("-9223372036854775809"))
    );
    assert_eq!(properties["huge"], Json::Null);
    assert_eq!(properties["negative_huge"], Json::Null);
    assert_eq!(properties["flag"], json!(true));
    assert_eq!(properties["nan"], Json::Null);
    assert_eq!(properties["inf"], Json::Null);
}

/// Dates are `YYYY-MM-DD`; datetimes Python's `isoformat()`: `T`, `+00:00` never `Z`, six
/// digits of fraction when there is one, no offset when naive.
#[test]
fn properties_json_datetimes_with_and_without_offsets_or_fractions() {
    let properties = properties_of(
        "day: 2026-12-01\nnaive: 2026-11-29 10:00:00\nfraction: 2026-11-29 10:00:00.5\nz: \
         2026-12-01T15:30:12Z\nminus3: 2026-12-01T15:30:12.25-03:00\n",
    );

    assert_eq!(properties["day"], "2026-12-01");
    assert_eq!(properties["naive"], "2026-11-29T10:00:00");
    assert_eq!(properties["fraction"], "2026-11-29T10:00:00.500000");
    assert_eq!(properties["z"], "2026-12-01T15:30:12+00:00");
    assert_eq!(properties["minus3"], "2026-12-01T15:30:12.250000-03:00");
}

/// Ruling: a set is written as Python's `str()` of it, its members in file order (Python's
/// order is its hash order).
#[test]
fn properties_json_writes_a_set_in_file_order() {
    let properties = properties_of("tags: !!set {zeta: null, alpha: null, 3: null}\n");

    assert_eq!(properties["tags"], "{'zeta', 'alpha', 3}");
}

/// A front matter of `levels` anchored lists (at most 26), each of nine aliases of the one
/// before: 9^levels strings once expanded.
fn alias_bomb_front(levels: u8) -> String {
    let names: Vec<char> = (b'a'..b'a' + levels).map(char::from).collect();
    let mut front = format!("a: &a [{}]\n", ["lol"; 9].join(", "));
    for pair in names.windows(2) {
        let items = vec![format!("*{}", pair[0]); 9].join(", ");
        let _ = writeln!(front, "{0}: &{0} [{items}]", pair[1]);
    }
    front
}

/// An alias bomb ("billion laughs": nine levels of nine) in a note's front matter: the note
/// opens in bounded time (seven levels take about as long; expanded, nine take 81 times as
/// long), each property cut at its budget, and it travels as JSON.
#[tokio::test]
async fn a_front_matter_alias_bomb_answers_in_bounded_time() {
    let lab = Lab::new();
    let library = lab.library();
    // A new note each time: none is in the cache yet.
    let mut made = 0;
    scaling_support::assert_grows_at_most_async(
        "the bomb",
        (7, 9),
        scaling_support::BOUNDED,
        |levels| {
            let levels = u8::try_from(levels).expect("a few levels");
            made += 1;
            let path = format!("notes/bomb-{made}.md");
            put_in(
                &lab.folder,
                &path,
                &format!("---\n{}---\n# Bomb\n", alias_bomb_front(levels)),
            );
            let library = &library;
            async move {
                let started = Instant::now();
                let view = file(library, &path).await;
                let shown = serde_json::to_string(&view).expect("JSON");
                let took = started.elapsed();

                let last = char::from(b'a' + levels - 1).to_string();
                let properties = view.properties.expect("properties");
                assert_eq!(properties[&last].as_array().map(Vec::len), Some(9));
                assert!(shown.len() < 10_000_000, "{} bytes", shown.len());
                took
            }
        },
    )
    .await;
}

/// A front matter 10,000 levels deep: the note opens in time that grows at most linearly with
/// the depth, its front matter refused as Task 5 ruled ("the YAML is nested too deeply"), its
/// title from the whole text. From 2,000 levels to 20,000 (both refused) it takes at most 35
/// times as long: ten times when it reads the text once, a hundred when it reads it again for
/// each level.
#[tokio::test]
async fn a_front_matter_10000_levels_deep_answers_in_linear_time() {
    let lab = Lab::new();
    let library = lab.library();
    // A new note each time: none is in the cache yet.
    let mut made = 0;
    scaling_support::assert_grows_at_most_async(
        "a deep front matter",
        (2_000, 20_000),
        scaling_support::LINEAR_TEN_TIMES,
        |levels| {
            let text = format!(
                "---\ndeep: {}{}\n---\n# Deep\n",
                "[".repeat(levels),
                "]".repeat(levels)
            );
            made += 1;
            let path = format!("notes/deep-{made}.md");
            put_in(&lab.folder, &path, &text);
            let library = &library;
            async move {
                let started = Instant::now();
                let view = file(library, &path).await;
                let took = started.elapsed();

                assert_eq!(view.properties, None);
                assert_eq!(
                    view.properties_error.as_deref(),
                    Some("Line 2: the YAML is nested too deeply")
                );
                assert_eq!(view.title, note_title(&rel(&path), None, &text));
                assert_eq!(view.text, text);
                took
            }
        },
    )
    .await;
}

// ---------------------------------------------------------------- settings stay as they are

/// The library never writes the notebook settings.
#[tokio::test]
async fn reading_the_library_saves_no_settings() {
    let lab = Lab::new();
    lab.repository.set(Some(NotebookSettings {
        folder: None,
        auto_material: true,
    }));
    let library = lab.library();

    tree_of(&library).await;
    search(&library, "anything").await;
    dashboard(&library).await;

    assert_eq!(lab.repository.saves(), 0);
}

// ---------------------------------------------------------------- audit (Task 17)

/// Pinned from Python: the recent notes are the newest first, notes of equal times in the
/// folder's order (`sorted(..., reverse=True)` is stable), a note no calendar can date skipped
/// without taking a place, and `RECENT_SHOWN` of them.
#[tokio::test]
async fn recent_notes_keep_the_folder_s_order_on_equal_times_and_skip_undatable_ones() {
    let lab = Lab::new();
    for name in ["b", "a", "c"] {
        put_at(
            &lab.folder,
            &format!("notes/{name}.md"),
            &format!("# {name}\n"),
            Some(BASE_S),
        );
    }
    put_at(&lab.folder, "notes/new.md", "# New\n", Some(BASE_S + 1));
    for number in 1..=8 {
        put_at(
            &lab.folder,
            &format!("notes/old-{number}.md"),
            &format!("# Old {number}\n"),
            Some(BASE_S - number),
        );
    }
    let future = put_in(&lab.folder, "notes/future.md", "# Future\n");
    let year_10000 = 253_402_300_800 + 100;
    set_mtime_seconds(&future, year_10000);
    if disk_stamp(&future).mtime_ns / 1_000_000_000 != i128::from(year_10000) {
        eprintln!("this file system cannot keep such a time");
        return;
    }

    let recent = dashboard(&lab.library()).await.recent;

    assert_eq!(
        recent
            .iter()
            .map(|note| note.path.as_str())
            .collect::<Vec<_>>(),
        [
            "notes/new.md",
            "notes/a.md",
            "notes/b.md",
            "notes/c.md",
            "notes/old-1.md",
            "notes/old-2.md",
            "notes/old-3.md",
            "notes/old-4.md",
        ]
    );
}

/// What makes Python's YAML constructor raise rather than refuse (a day that does not exist):
/// `day 30 must be in range 1..28 for month 2 in year 2026`.
const NO_SUCH_DAY: &str = "day 30 must be in range 1..28 for month 2 in year 2026";

/// Ruling: a session note whose front matter made Python raise (a 500 there) opens, its error
/// shown as any other. With no properties it is a plain note by its kind (the `sessions/`
/// folder does not make a session note), so it is not pending either.
#[tokio::test]
async fn a_session_note_python_could_not_read_shows_its_error_and_is_not_pending() {
    let lab = Lab::new();
    let path = "sessions/2026-02-30-1000.md";
    let text = "---\ntype: session\nstarted: 2026-02-30 10:00:00\nnotes: pending\n---\n# Odd\n";
    put_in(&lab.folder, path, text);

    let view = file(&lab.library(), path).await;

    assert_eq!(view.text, text);
    assert_eq!(view.properties, None);
    assert_eq!(view.properties_error.as_deref(), Some(NO_SUCH_DAY));
    assert_eq!(view.kind, NoteKind::Note);
    assert!(!view.notes_pending);
}

/// Ruling: a `progress.md` whose front matter made Python raise (a 500 there) leaves the goals
/// empty with its error shown, and the rest of the panel there.
#[tokio::test]
async fn a_progress_md_python_could_not_read_shows_its_error() {
    let lab = Lab::new();
    seed_sessions(&lab.folder);
    put_in(
        &lab.folder,
        "progress.md",
        "---\ntype: progress\ngoals:\n- id: g1\n  title: A goal\n  status: active\n  since: \
         2026-02-30\n---\n",
    );

    let panel = dashboard(&lab.library()).await;

    assert_eq!(panel.goals, Vec::new());
    assert_eq!(panel.goals_error.as_deref(), Some(NO_SUCH_DAY));
    assert_eq!(panel.streak_days, 4);
}
