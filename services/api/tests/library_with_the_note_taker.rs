//! The library and the note-taker on one folder at once, as
//! `6f457fd:services/api/tests/unit/test_library_with_the_note_taker.py` runs them: the library's
//! writes (an edit, "Check answers", a rename) and the note-taker's (a check job, a Notes pass)
//! meet on the same files. Both run for real, wired as the api wires them: one `state.json` lock
//! and one read cache shared by the notebook service, the worker and the library, on a temporary
//! folder. The Notes model is scripted (`notebook_support/worker.rs`'s `KindModel`): it tells the
//! Notes prompt from the check prompt, and a hook runs what the learner does in the app while the
//! model is still writing its answer.
//!
//! The tests keep Python's names (without `test_`). Python's `HeldWrite` (the first guarded
//! write of a note waits, before it compares stamps, until the test lets it go) is
//! `HoldFirstWrite` here, a behaviour over the local folder shared by every store made from it.
//!
//! The Notes pass is Task 15's (and the requests a pass queues, Task 16's): until it is in,
//! `saving_a_note_the_notes_pass_completed_meanwhile_is_a_conflict`,
//! `an_edit_saved_while_the_notes_pass_writes_is_kept` and
//! `renaming_a_session_note_while_its_notes_are_written` fail.

mod notebook_support;

#[path = "notebook_support/worker.rs"]
mod worker;

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, FixedOffset, NaiveDate, TimeDelta, TimeZone as _};
use notebook_support::folders::{FakeHomes, MemorySettings};
use notebook_support::{Behaviour, Call, Double};
use serde_json::json;
use tokio::sync::watch;
use vt_api::adapters::local_folder::LocalFolderStore;
use vt_api::domain::notebook::exercises::{ExerciseItem, ExerciseSet, append_set};
use vt_api::domain::notebook::frontmatter::split_front_matter;
use vt_api::domain::notebook::paths::RelPath;
use vt_api::domain::notebook::session::{SessionRecord, render_session_note};
use vt_api::domain::notebook::state::{NotebookState, dump_state};
use vt_api::ports::notebook::{FolderError, FolderStore, FolderStoreFactory};
use vt_api::pyyaml::Value;
use vt_api::services::library::{LibraryError, LibraryService, LibraryWorker};
use vt_api::services::notebook::{NoteTaker, NotebookDeps, NotebookService};
use vt_api::services::provider_gate::ProviderGate;
use vt_contracts::learner::CefrLevel;
use vt_contracts::library::{FileWrite, LibraryFile, MoveRequest, Verdict};
use vt_contracts::ws::InputSource;
use worker::{Kind, Lab, Labs, Options, StoreMaker, TIMEOUT};

const EXERCISES: &str = "exercises/past-simple-irregular.md";
const KEY: &str = "past-simple-irregular";

/// Item 1, right: an exact match the code grades.
const WENT: (&str, &str) = (
    "1. Yesterday I ____ to the cinema.",
    "1. Yesterday I Went to the cinema.",
);
/// Item 2, wrong: the model's to judge.
const MAKED: (&str, &str) = (
    "2. She ____ a cake last week.",
    "2. She maked a cake last week.",
);
const SAW: (&str, &str) = ("3. We ____ the film twice.", "3. We saw the film twice.");

const NOTE: &str = "sessions/2026-12-02-1130.md";
const TITLE: &str = "Practising a job interview";
const LEARNER_LINE: &str = "\nMy own line, typed in the app.\n";
const REQUEST: &str = "Exercises on phrasal verbs";

// ---------------------------------------------------------------- holding a write

/// `WriteGates` and `HeldWrite`: the first guarded write of `held` waits, before it reaches the
/// folder (and compares stamps), until released. One handle serves every store made from it.
#[derive(Clone)]
struct HoldFirstWrite(Arc<HoldState>);

struct HoldState {
    held: Mutex<Option<String>>,
    taken: AtomicBool,
    reached: watch::Sender<bool>,
    released: watch::Sender<bool>,
}

impl HoldFirstWrite {
    fn new() -> Self {
        Self(Arc::new(HoldState {
            held: Mutex::new(None),
            taken: AtomicBool::new(false),
            reached: watch::Sender::new(false),
            released: watch::Sender::new(false),
        }))
    }

    /// The next guarded write of `path` is held.
    fn hold(&self, path: &str) {
        *self.0.held.lock().expect("the hold") = Some(path.to_owned());
    }

    async fn reached(&self) {
        let mut reached = self.0.reached.subscribe();
        tokio::time::timeout(TIMEOUT, reached.wait_for(|reached| *reached))
            .await
            .expect("the write reached the hold")
            .expect("the hold lives");
    }

    fn release(&self) {
        self.0.released.send_replace(true);
    }

    /// The local folder at each root, under this hold.
    fn stores(&self) -> StoreMaker {
        let hold = self.clone();
        Arc::new(move |root: &Path| -> Arc<dyn FolderStore> {
            Arc::new(Double::over(
                Arc::new(LocalFolderStore::new(root.to_path_buf())),
                hold.clone(),
            ))
        })
    }
}

#[async_trait]
impl Behaviour for HoldFirstWrite {
    async fn before(&self, call: &Call) -> Result<(), FolderError> {
        let held = self.0.held.lock().expect("the hold").clone();
        if let Call::WriteIfUnchanged(path, _) = call
            && held.as_deref() == Some(path.as_str())
            && !self.0.taken.swap(true, Ordering::SeqCst)
        {
            self.0.reached.send_replace(true);
            let mut released = self.0.released.subscribe();
            let _ = released.wait_for(|released| *released).await;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- the desk

/// One learning folder, the running note-taker and the library over it (Python's `Desk`).
struct Desk {
    _labs: Labs,
    lab: Lab,
    library: Arc<LibraryService>,
    hold: HoldFirstWrite,
}

fn now() -> DateTime<FixedOffset> {
    worker::now()
}

impl Desk {
    fn new() -> Self {
        let labs = Labs::new();
        let hold = HoldFirstWrite::new();
        let stores = hold.stores();
        let lab = labs.make_with(
            "notes",
            &Options {
                stores: Arc::clone(&stores),
                ..Options::default()
            },
        );
        let folders: FolderStoreFactory = stores;
        let ids = AtomicUsize::new(1);
        let notebook = NotebookService::new(NotebookDeps {
            repository: MemorySettings::new() as _,
            folders,
            default_folder: lab.root.clone(),
            worker: Arc::clone(&lab.worker) as Arc<dyn NoteTaker>,
            gate: Arc::new(ProviderGate::new()),
            now: Arc::new(now),
            new_id: Arc::new(move || format!("api-{}", ids.fetch_add(1, Ordering::SeqCst))),
            state_lock: Arc::clone(&lab.state_lock),
            cache: Arc::clone(&lab.cache),
            browser: None,
            homes: Arc::new(FakeHomes::new(None)),
            cwd: lab.root.clone(),
        });
        let library = LibraryService::new(
            notebook,
            Arc::clone(&lab.worker) as Arc<dyn LibraryWorker>,
            Arc::clone(&lab.cache),
            Arc::new(now),
        );
        Self {
            _labs: labs,
            lab,
            library,
            hold,
        }
    }

    fn root(&self) -> &Path {
        &self.lab.root
    }

    /// `_exercises`: the exercise file with these answers filled in, and its records.
    fn exercises(&self, answers: &[(&str, &str)]) -> String {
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
        let day = NaiveDate::from_ymd_opt(2026, 12, 1).expect("a date");
        let (mut text, records) = append_set(None, KEY, &set, 1, day);
        for (blank, filled) in answers {
            text = text.replace(blank, filled);
        }
        self.lab.put(EXERCISES, &text);
        self.lab.put(
            ".tutor/state.json",
            &dump_state(&NotebookState {
                items: records,
                ..NotebookState::default()
            }),
        );
        text
    }

    fn verdicts(&self) -> Vec<Option<Verdict>> {
        self.lab.verdicts(EXERCISES)
    }

    fn kinds(&self) -> Vec<Kind> {
        self.lab
            .notes
            .calls()
            .into_iter()
            .map(|(kind, _)| kind)
            .collect()
    }
}

/// `_verdict_lines`: the verdict marks, in order.
fn verdict_lines(text: &str) -> Vec<char> {
    text.lines()
        .filter_map(|line| line.trim().chars().next())
        .filter(|first| *first == '✓' || *first == '✗')
        .collect()
}

/// `_under`: the line right after `item`'s line.
fn under(text: &str, item: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let at = lines
        .iter()
        .position(|line| *line == item)
        .unwrap_or_else(|| panic!("{item} in {text}"));
    lines
        .get(at + 1)
        .map_or_else(String::new, |line| line.trim().to_owned())
}

/// `_check_answer`: the item 2 is wrong.
fn wrong_maked() -> String {
    json!({"verdicts": [
        {"item": format!("{KEY}/1/2"), "correct": false, "explanation": "irregular past of make"}
    ]})
    .to_string()
}

/// `_notes_answer`.
fn notes_answer(requests: &[&str]) -> String {
    json!({
        "title": TITLE,
        "summary": "Habló de una entrevista de trabajo.",
        "topic": "Job interview",
        "mistakes": [],
        "vocabulary": [],
        "progress": {},
        "verdicts": [],
        "requests": requests,
    })
    .to_string()
}

/// `_pending_note`: the note a conversation left, its Notes pass still to come.
fn pending_note() -> String {
    let started = FixedOffset::west_opt(3 * 3600)
        .expect("an offset")
        .with_ymd_and_hms(2026, 12, 2, 11, 30, 12)
        .single()
        .expect("a time");
    let mut record = SessionRecord::new(started, CefrLevel::B1, "Ollama · gemma".to_owned());
    record.learner("t1", "Yesterday I goed to an interview.", InputSource::Text);
    record.tutor("t1", "That sounds exciting! How did it go?", false);
    render_session_note(&record, started + TimeDelta::minutes(20))
}

/// The note's `notes` field.
fn notes_of(text: &str) -> Option<String> {
    let (meta, _) = split_front_matter(text).expect("a front matter");
    meta.into_iter()
        .find(|(key, _)| key == "notes")
        .and_then(|(_, value)| match &value {
            Value::Str(notes) => Some(notes.clone()),
            _ => None,
        })
}

fn ok<T>(result: Result<T, LibraryError>, what: &str) -> T {
    result.unwrap_or_else(|error| panic!("{what}: {error}"))
}

/// The note a conflict carries.
fn conflict<T>(result: Result<T, LibraryError>, what: &str) -> Option<LibraryFile> {
    match result {
        Ok(_) => panic!("{what}: written where it must conflict"),
        Err(LibraryError::Conflict(current)) => *current,
        Err(other) => panic!("{what}: refused otherwise than Conflict: {other}"),
    }
}

// ---------------------------------------------------------------- "Check answers" and check jobs

/// A check job is waiting for the model (it already matched item 1 exactly and sent item 2)
/// when the learner presses "Check answers": the library writes item 1's verdict at once. The
/// job's own verdict for item 1 is then dropped, item 2 gets the model's, and the second job the
/// press queued finds nothing left to ask.
#[tokio::test]
async fn check_while_a_check_job_waits_for_the_model_writes_each_verdict_once() {
    let desk = Desk::new();
    desk.exercises(&[WENT, MAKED]);
    let pressed: Arc<Mutex<Vec<LibraryFile>>> = Arc::default();
    {
        let (library, pressed) = (Arc::clone(&desk.library), Arc::clone(&pressed));
        desk.lab.notes.during(Kind::Check, move || async move {
            let view = library.check(EXERCISES).await.expect("the press");
            pressed.lock().expect("the presses").push(view);
        });
    }
    desk.lab.notes.answer(Kind::Check, [wrong_maked()]);

    desk.lab
        .worker
        .enqueue_check(desk.root(), RelPath::new(EXERCISES));
    desk.lab.drain().await;

    let text = desk.lab.text(EXERCISES);
    assert_eq!(verdict_lines(&text), ['✓', '✗']);
    assert_eq!(under(&text, WENT.1), "✓");
    assert!(under(&text, MAKED.1).starts_with("✗ made"), "{text}");
    assert_eq!(
        desk.verdicts(),
        [Some(Verdict::Right), Some(Verdict::Wrong), None, None, None]
    );
    assert_eq!(desk.kinds(), [Kind::Check]);
    let pressed = pressed.lock().expect("the presses").clone();
    assert_eq!(
        pressed[0]
            .items
            .iter()
            .map(|item| item.verdict)
            .collect::<Vec<_>>(),
        [Some(Verdict::Right), None, None, None, None]
    );
    assert!(pressed[0].checking);
    assert_eq!(
        desk.lab
            .worker
            .check_error(desk.root(), &RelPath::new(EXERCISES)),
        None
    );
    assert!(desk.lab.worker.checking(desk.root()).is_empty());
}

/// While the model judges item 2, the learner fills item 3 in reading mode (a guarded write
/// over the version read) and checks it: its answer and its verdict survive the job's write.
#[tokio::test]
async fn an_answer_filled_and_checked_while_the_model_judges_is_kept() {
    let desk = Desk::new();
    desk.exercises(&[WENT, MAKED]);
    {
        let library = Arc::clone(&desk.library);
        desk.lab.notes.during(Kind::Check, move || async move {
            let view = library.file(EXERCISES).await.expect("the file");
            library
                .write(FileWrite {
                    path: EXERCISES.to_owned(),
                    text: view.text.replace(SAW.0, SAW.1),
                    version: Some(view.version),
                })
                .await
                .expect("the learner's save");
            library.check(EXERCISES).await.expect("the press");
        });
    }
    desk.lab.notes.answer(Kind::Check, [wrong_maked()]);

    ok(desk.library.check(EXERCISES).await, "check");
    desk.lab.drain().await;

    let text = desk.lab.text(EXERCISES);
    assert_eq!(verdict_lines(&text), ['✓', '✗', '✓']);
    assert_eq!(under(&text, WENT.1), "✓");
    assert!(under(&text, MAKED.1).starts_with("✗ made"), "{text}");
    assert_eq!(under(&text, SAW.1), "✓");
    assert_eq!(
        desk.verdicts(),
        [
            Some(Verdict::Right),
            Some(Verdict::Wrong),
            Some(Verdict::Right),
            None,
            None
        ]
    );
    assert_eq!(desk.kinds(), [Kind::Check]);
}

/// Pressing "Check answers" again and again while a check is pending queues one more job at
/// most, and no verdict is written twice.
#[tokio::test]
async fn two_presses_while_the_model_judges_ask_it_once_more_at_most() {
    let desk = Desk::new();
    desk.exercises(&[WENT, MAKED]);
    {
        let library = Arc::clone(&desk.library);
        desk.lab.notes.during(Kind::Check, move || async move {
            library.check(EXERCISES).await.expect("the first press");
            library.check(EXERCISES).await.expect("the second press");
        });
    }
    desk.lab.notes.answer(Kind::Check, [wrong_maked()]);

    ok(desk.library.check(EXERCISES).await, "check");
    desk.lab.drain().await;

    assert_eq!(verdict_lines(&desk.lab.text(EXERCISES)), ['✓', '✗']);
    assert_eq!(desk.kinds(), [Kind::Check]);
}

// ---------------------------------------------------------------- edits and the Notes pass

/// The learner opened the session note while the note-taker was writing its notes; their save
/// (over the version they read) arrives after the pass completed the note: 409 with the
/// completed note, and the note-taker's work is not overwritten. (Task 15.)
#[tokio::test]
async fn saving_a_note_the_notes_pass_completed_meanwhile_is_a_conflict() {
    let desk = Desk::new();
    desk.lab.put(NOTE, &pending_note());
    let opened: Arc<Mutex<Vec<LibraryFile>>> = Arc::default();
    {
        let (library, opened) = (Arc::clone(&desk.library), Arc::clone(&opened));
        desk.lab.notes.during(Kind::Notes, move || async move {
            let view = library.file(NOTE).await.expect("the note");
            opened.lock().expect("the opened").push(view);
        });
    }
    desk.lab.notes.answer(Kind::Notes, [notes_answer(&[])]);

    desk.lab.pass_for(NOTE).await;
    let completed = desk.lab.text(NOTE);
    assert_eq!(notes_of(&completed).as_deref(), Some("done"));
    let opened = opened.lock().expect("the opened").clone();
    let opened = opened.first().expect("the note was opened meanwhile");

    let current = conflict(
        desk.library
            .write(FileWrite {
                path: NOTE.to_owned(),
                text: format!("{}{LEARNER_LINE}", opened.text),
                version: Some(opened.version.clone()),
            })
            .await,
        "the late save",
    )
    .expect("the completed note");

    assert_eq!(desk.lab.text(NOTE), completed);
    assert_eq!(
        (
            current.text.as_str(),
            current.notes_pending,
            current.title.as_str()
        ),
        (completed.as_str(), false, TITLE)
    );
    assert!(opened.notes_pending);
}

/// The learner's save lands in the instant between the note-taker reading the note and writing
/// it back: the note-taker's write sees the new stamp, reads the note again and completes the
/// learner's version. The learner's next save, over the version it got back, is then the 409,
/// never a silent overwrite. (Task 15.)
#[tokio::test]
async fn an_edit_saved_while_the_notes_pass_writes_is_kept() {
    let desk = Desk::new();
    desk.lab.put(NOTE, &pending_note());
    desk.hold.hold(NOTE);
    desk.lab.notes.answer(Kind::Notes, [notes_answer(&[])]);
    let read = ok(desk.library.file(NOTE).await, "file");

    NoteTaker::enqueue_notes(&*desk.lab.worker, desk.root(), RelPath::new(NOTE));
    desk.hold.reached().await;
    let saved = ok(
        desk.library
            .write(FileWrite {
                path: NOTE.to_owned(),
                text: format!("{}{LEARNER_LINE}", read.text),
                version: Some(read.version.clone()),
            })
            .await,
        "the learner's save",
    );
    desk.hold.release();
    desk.lab.drain().await;

    let finished = desk.lab.text(NOTE);
    let (meta, body) = split_front_matter(&finished).expect("a front matter");
    let field = |key: &str| {
        meta.iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
    };
    assert_eq!(field("notes"), Some(Value::Str("done".to_owned())));
    assert_eq!(field("title"), Some(Value::Str(TITLE.to_owned())));
    assert!(body.ends_with(LEARNER_LINE), "{finished}");
    let current = conflict(
        desk.library
            .write(FileWrite {
                path: NOTE.to_owned(),
                text: "# Mine\n".to_owned(),
                version: Some(saved.version),
            })
            .await,
        "the next save",
    )
    .expect("the note as it is");
    assert_eq!(current.text, finished);
    assert_eq!(desk.lab.text(NOTE), finished);
}

/// The learner renames the session note (within `sessions/`) while the Notes model writes: the
/// note under its new name ends up completed, and the conversation's material request is queued
/// once, not once per pass. (Tasks 15 and 16.)
#[tokio::test]
async fn renaming_a_session_note_while_its_notes_are_written() {
    let desk = Desk::new();
    desk.lab.put(NOTE, &pending_note());
    let renamed = "sessions/2026-12-02-1130 interview.md";
    {
        let library = Arc::clone(&desk.library);
        desk.lab.notes.during(Kind::Notes, move || async move {
            library
                .move_entry(MoveRequest {
                    source: NOTE.to_owned(),
                    target: renamed.to_owned(),
                })
                .await
                .expect("the rename");
        });
    }
    desk.lab.notes.answer(
        Kind::Notes,
        [notes_answer(&[REQUEST]), notes_answer(&[REQUEST])],
    );

    desk.lab.pass_for(NOTE).await;

    assert!(!desk.lab.exists(NOTE));
    assert_eq!(notes_of(&desk.lab.text(renamed)).as_deref(), Some("done"));
    let state = desk.lab.state();
    let asked: Vec<&str> = state
        .requests
        .iter()
        .map(|request| request.text.as_str())
        .chain(state.failed.iter().map(|failed| failed.text.as_str()))
        .collect();
    assert_eq!(
        asked.iter().filter(|text| **text == REQUEST).count(),
        1,
        "{asked:?}"
    );
}

/// The hold itself: a guarded write of another file is never held, and the held one goes on
/// once released (so the tests above cannot hang on it).
#[tokio::test]
async fn the_hold_holds_only_the_first_write_of_its_note() {
    let desk = Desk::new();
    desk.lab.put("notes/a.md", "# A\n");
    desk.lab.put(NOTE, "# Note\n");
    desk.hold.hold(NOTE);
    let library = Arc::clone(&desk.library);

    let other = ok(desk.library.file("notes/a.md").await, "file");
    ok(
        tokio::time::timeout(
            Duration::from_secs(5),
            library.write(FileWrite {
                path: "notes/a.md".to_owned(),
                text: "# A2\n".to_owned(),
                version: Some(other.version),
            }),
        )
        .await
        .expect("another file is never held"),
        "write",
    );
    let note = ok(desk.library.file(NOTE).await, "file");
    let writing = tokio::spawn(async move {
        library
            .write(FileWrite {
                path: NOTE.to_owned(),
                text: "# Note 2\n".to_owned(),
                version: Some(note.version),
            })
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    });
    desk.hold.reached().await;
    assert!(!writing.is_finished());
    desk.hold.release();

    tokio::time::timeout(TIMEOUT, writing)
        .await
        .expect("the held write ends once released")
        .expect("the write's task")
        .expect("the write");
    assert_eq!(desk.lab.text(NOTE), "# Note 2\n");
}
