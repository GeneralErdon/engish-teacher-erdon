//! The verdict helpers the Notes pass, the check jobs and the library's "Check answers" share
//! (`vt_api::services::exercise_checks`), as `vt_api/services/exercise_checks.py` has them:
//! - `filled` finds the recorded items the learner filled in that wait for a verdict, in every
//!   exercise file or in one: those an exact match settles (case, spacing and final punctuation
//!   ignored) and those a model must judge;
//! - `write_verdicts_guarded` writes a verdict under an item only while the item still holds the
//!   answer that was judged and no verdict line follows it yet, whoever wrote that line, and
//!   reports what it actually wrote;
//! - `with_verdicts` records those in `state.json`, never over a verdict already there.
//!
//! The first tests translate `6f457fd:services/api/tests/unit/test_exercise_checks.py` and keep its
//! names (without `test_`); its parametrized test becomes one test per case. They work on a real
//! folder in a temporary directory. Python's `CountingReads` and `SavedBeforeWrites` are
//! `notebook_support::RecordingStore`, the second with a hook that saves the file in place right
//! before the next guarded writes of it. Python's `Verdict` dataclass is `ExerciseVerdict`; its
//! `"right"` and `"wrong"` are `Verdict::Right` and `Verdict::Wrong`.
//!
//! Python's behaviours pinned here that its tests leave out, each checked by running the Python
//! helpers (3.14.10) on a temporary folder:
//! - A file that keeps changing is read and written twice, each write expecting the stamp just
//!   read, then left alone with one warning from `vt_api::services::exercise_checks`:
//!   "exercises/past-simple-irregular.md kept changing while its verdicts were written; left
//!   alone".
//! - With nothing left to write (every judged answer changed, or the file deleted), the file is
//!   read once, never written, and nothing is logged.
//! - `filled` takes the files in the order their first waiting item has in `state.json`, and
//!   each file's items in that order; it reads no file without an item waiting there.
//! - A folder error stops `filled` and `write_verdicts_guarded` with the store's own error;
//!   files are taken in the order of their first verdict, so those before the error keep the
//!   verdicts written into them.

mod notebook_support;
mod support;

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use chrono::NaiveDate;
use notebook_support::{
    FailingStore, Folder, RecordingStore, disk_stamp, rel, text_on_disk, unreadable, unwritable,
};
use support::Line;
use vt_api::domain::notebook::exercises::{
    ExerciseItem, ExerciseSet, ExerciseVerdict, FilledItem, append_set, write_verdicts,
};
use vt_api::domain::notebook::state::{
    CreatedFile, ExerciseItemRecord, MaterialKind, NotebookState, QueuedRequest, RequestSource,
};
use vt_api::ports::notebook::{Expected, FolderError, FolderStore, Stamp};
use vt_api::services::exercise_checks::{filled, with_verdicts, write_verdicts_guarded};
use vt_contracts::library::Verdict;

const PAST_KEY: &str = "past-simple-irregular";
const PAST_FILE: &str = "exercises/past-simple-irregular.md";
const WENT_BLANK: &str = "1. Yesterday I ____ (go) to the office.\n";
const WENT: &str = "1. Yesterday I went (go) to the office.\n";
const GOED_BLANK: &str = "2. Last summer we ____ (go) to the beach.\n";
const GOED: &str = "2. Last summer we goed (go) to the beach.\n";
const BOUGHT_BLANK: &str = "3. She ____ (buy) a new phone last week.\n";
/// Right, with a capital: an exact match all the same.
const BOUGHT: &str = "3. She Bought (buy) a new phone last week.\n";
const SAW_BLANK: &str = "4. They ____ (see) the film twice.\n";
const SAW: &str = "4. They saw (see) the film twice.\n";

const PHRASAL_KEY: &str = "phrasal-verbs";
const PHRASAL_FILE: &str = "exercises/phrasal-verbs.md";
const TURN: (&str, &str) = (
    "1. Can you ____ the music down?\n",
    "1. Can you turn the music down?\n",
);
const WAKE: (&str, &str) = (
    "2. I ____ up at seven every day.\n",
    "2. I wake up at seven every day.\n",
);

const GO_WHY: &str = "irregular past of go";
const GET_WHY: &str = "to get up: to leave your bed";

/// The warning of a file that kept changing.
const KEPT_CHANGING: &str =
    "exercises/past-simple-irregular.md kept changing while its verdicts were written; left alone";

fn earlier() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, 25).expect("a date")
}

fn item(prompt: &str, answer: &str) -> ExerciseItem {
    ExerciseItem {
        prompt: prompt.to_owned(),
        answers: vec![answer.to_owned()],
        hint: None,
    }
}

fn past_set() -> ExerciseSet {
    ExerciseSet {
        title: "Pasado simple: verbos irregulares".to_owned(),
        items: vec![
            item("Yesterday I ____ (go) to the office.", "went"),
            item("Last summer we ____ (go) to the beach.", "went"),
            item("She ____ (buy) a new phone last week.", "bought"),
            item("They ____ (see) the film twice.", "saw"),
            item("I ____ (sleep) well last night.", "slept"),
        ],
    }
}

fn phrasal_set() -> ExerciseSet {
    ExerciseSet {
        title: "Phrasal verbs".to_owned(),
        items: vec![
            item("Can you ____ the music down?", "turn"),
            item("I ____ up at seven every day.", "get"),
            item("She ____ after her little brother.", "looks"),
            item("We ran ____ of milk.", "out"),
            item("Don't give ____ now!", "up"),
        ],
    }
}

/// `_past`: items 1 and 3 right (exact matches), item 2 wrong, items 4 and 5 blank.
fn past() -> (String, Vec<ExerciseItemRecord>) {
    let (text, records) = append_set(None, PAST_KEY, &past_set(), 1, earlier());
    let filled_in = text
        .replace(WENT_BLANK, WENT)
        .replace(GOED_BLANK, GOED)
        .replace(BOUGHT_BLANK, BOUGHT);
    (filled_in, records)
}

/// `_phrasal`: item 1 right (an exact match), item 2 wrong, the rest blank.
fn phrasal() -> (String, Vec<ExerciseItemRecord>) {
    let (text, records) = append_set(None, PHRASAL_KEY, &phrasal_set(), 1, earlier());
    (
        text.replace(TURN.0, TURN.1).replace(WAKE.0, WAKE.1),
        records,
    )
}

fn filled_item(record: &ExerciseItemRecord, answer: &str) -> FilledItem {
    FilledItem {
        record: record.clone(),
        answer: answer.to_owned(),
    }
}

fn right(record: &ExerciseItemRecord, answer: &str) -> (FilledItem, ExerciseVerdict) {
    (
        filled_item(record, answer),
        ExerciseVerdict {
            item_id: record.id.clone(),
            correct: true,
            explanation: String::new(),
        },
    )
}

fn wrong(record: &ExerciseItemRecord, answer: &str, why: &str) -> (FilledItem, ExerciseVerdict) {
    (
        filled_item(record, answer),
        ExerciseVerdict {
            item_id: record.id.clone(),
            correct: false,
            explanation: why.to_owned(),
        },
    )
}

fn judged(pairs: &[(&ExerciseItemRecord, Verdict)]) -> HashMap<String, Verdict> {
    pairs
        .iter()
        .map(|(record, verdict)| (record.id.clone(), *verdict))
        .collect()
}

fn state_of(items: Vec<ExerciseItemRecord>) -> NotebookState {
    NotebookState {
        items,
        ..NotebookState::default()
    }
}

/// `record` with a verdict recorded.
fn recorded(record: &ExerciseItemRecord, verdict: Verdict) -> ExerciseItemRecord {
    ExerciseItemRecord {
        verdict: Some(verdict),
        ..record.clone()
    }
}

// ---------------------------------------------------------------- the helpers' answers

type Found = (Vec<FilledItem>, Vec<(FilledItem, ExerciseVerdict)>);

async fn filled_in(store: &dyn FolderStore, state: &NotebookState, path: Option<&str>) -> Found {
    let path = path.map(rel);
    filled(store, state, path.as_ref())
        .await
        .unwrap_or_else(|error| panic!("filled: {error}"))
}

async fn guarded(
    store: &dyn FolderStore,
    verdicts: &[(FilledItem, ExerciseVerdict)],
) -> HashMap<String, Verdict> {
    write_verdicts_guarded(store, verdicts)
        .await
        .unwrap_or_else(|error| panic!("write_verdicts_guarded: {error}"))
}

/// The helper's error, where it must fail.
fn failure<T>(result: Result<T, FolderError>, what: &str) -> FolderError {
    match result {
        Ok(_) => panic!("{what}: answered where the folder failed"),
        Err(error) => error,
    }
}

/// `_text`: the file's text through `store`, `None` when there is none.
async fn text_of(store: &dyn FolderStore, path: &str) -> Option<String> {
    store
        .read(&rel(path))
        .await
        .unwrap_or_else(|error| panic!("read {path}: {error}"))
        .map(|read| read.text)
}

async fn write(store: &dyn FolderStore, path: &str, text: &str) {
    store
        .write(&rel(path), text)
        .await
        .unwrap_or_else(|error| panic!("write {path}: {error}"));
}

/// `SavedBeforeWrites`: the learner's editor saves `edit(text)` to `path` (in place) right
/// before each of the next `times` guarded writes of it, so each of those writes finds the file
/// changed since it was read. Also gives the stamp of each save, in order.
fn saved_before_writes(
    root: &Path,
    path: &'static str,
    edit: impl Fn(&str) -> String + Send + Sync + 'static,
    times: usize,
) -> (RecordingStore, Arc<Mutex<Vec<Stamp>>>) {
    let store = RecordingStore::new(root);
    let left = Mutex::new(times);
    let file = root.join(path);
    let saves = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&saves);
    store.set_before(move |call| {
        if !call.is_guarded_write_of(path) {
            return;
        }
        let saving = {
            let mut left = left.lock().expect("the saves left");
            left.checked_sub(1).map(|fewer| *left = fewer).is_some()
        };
        if saving {
            let current = text_on_disk(&file);
            std::fs::write(&file, edit(&current)).expect("the learner saves");
            kept.lock().expect("the saves").push(disk_stamp(&file));
        }
    });
    (store, saves)
}

// ---------------------------------------------------------------- filled

#[tokio::test]
async fn filled_splits_exact_matches_from_items_to_judge() {
    let folder = Folder::new();
    let store = folder.store();
    let (past, past_records) = past();
    let (phrasal, phrasal_records) = phrasal();
    write(&store, PAST_FILE, &past).await;
    write(&store, PHRASAL_FILE, &phrasal).await;
    let state = state_of([past_records.clone(), phrasal_records.clone()].concat());

    let (to_judge, exact) = filled_in(&store, &state, None).await;

    assert_eq!(
        to_judge,
        [
            filled_item(&past_records[1], "goed"),
            filled_item(&phrasal_records[1], "wake"),
        ]
    );
    assert_eq!(
        exact,
        [
            right(&past_records[0], "went"),
            right(&past_records[2], "Bought"),
            right(&phrasal_records[0], "turn"),
        ]
    );
}

/// A check is for one file: the others are not read (a large folder has many).
#[tokio::test]
async fn filled_for_one_path_reads_only_that_file() {
    let folder = Folder::new();
    let store = RecordingStore::new(&folder.root);
    let (past, past_records) = past();
    let (phrasal, phrasal_records) = phrasal();
    write(&store, PAST_FILE, &past).await;
    write(&store, PHRASAL_FILE, &phrasal).await;
    let state = state_of([past_records, phrasal_records.clone()].concat());

    let (to_judge, exact) = filled_in(&store, &state, Some(PHRASAL_FILE)).await;

    assert_eq!(to_judge, [filled_item(&phrasal_records[1], "wake")]);
    assert_eq!(exact, [right(&phrasal_records[0], "turn")]);
    assert!(
        !store.calls().read_paths().contains(&PAST_FILE.to_owned()),
        "{:?}",
        store.calls().read_paths()
    );
}

/// Item 1 is recorded as judged; item 4 is followed by a verdict line the learner wrote
/// (`state.json` never heard of it); item 5 is blank; the phrasal verbs file was deleted.
#[tokio::test]
async fn filled_skips_what_is_judged_blank_or_gone() {
    let folder = Folder::new();
    let store = folder.store();
    let (past, past_records) = past();
    let past = past.replace(SAW_BLANK, &format!("{SAW}   ✓\n"));
    write(&store, PAST_FILE, &past).await;
    let (_, phrasal_records) = phrasal();
    let mut records = vec![recorded(&past_records[0], Verdict::Right)];
    records.extend_from_slice(&past_records[1..]);
    records.extend(phrasal_records);

    let (to_judge, exact) = filled_in(&store, &state_of(records), None).await;

    assert_eq!(to_judge, [filled_item(&past_records[1], "goed")]);
    assert_eq!(exact, [right(&past_records[2], "Bought")]);
}

#[tokio::test]
async fn filled_with_nothing_recorded() {
    let folder = Folder::new();
    let store = folder.store();
    let (past, _) = past();
    write(&store, PAST_FILE, &past).await; // a file state.json does not know: not the agent's

    assert_eq!(
        filled_in(&store, &NotebookState::default(), None).await,
        (Vec::new(), Vec::new())
    );
    assert_eq!(
        filled_in(&store, &NotebookState::default(), Some(PAST_FILE)).await,
        (Vec::new(), Vec::new())
    );
}

// ---------------------------------------------------------------- write_verdicts_guarded

#[tokio::test]
async fn write_verdicts_guarded_writes_each_verdict_and_reports_it() {
    let folder = Folder::new();
    let store = folder.store();
    let (past, past_records) = past();
    let (phrasal, phrasal_records) = phrasal();
    write(&store, PAST_FILE, &past).await;
    write(&store, PHRASAL_FILE, &phrasal).await;
    let on_past = vec![
        right(&past_records[0], "went"),
        wrong(&past_records[1], "goed", GO_WHY),
    ];
    let on_phrasal = vec![wrong(&phrasal_records[1], "wake", GET_WHY)];

    let written = guarded(&store, &[on_past.clone(), on_phrasal.clone()].concat()).await;

    assert_eq!(
        written,
        judged(&[
            (&past_records[0], Verdict::Right),
            (&past_records[1], Verdict::Wrong),
            (&phrasal_records[1], Verdict::Wrong),
        ])
    );
    assert_eq!(
        text_of(&store, PAST_FILE).await,
        Some(write_verdicts(&past, &on_past))
    );
    assert!(write_verdicts(&past, &on_past).contains(&format!("{WENT}   ✓\n")));
    assert!(write_verdicts(&past, &on_past).contains(&format!("{GOED}   ✗ went: {GO_WHY}\n")));
    assert_eq!(
        text_of(&store, PHRASAL_FILE).await,
        Some(write_verdicts(&phrasal, &on_phrasal))
    );
}

#[tokio::test]
async fn write_verdicts_guarded_with_nothing_to_write() {
    let folder = Folder::new();
    let store = folder.store();
    let (past, _) = past();
    write(&store, PAST_FILE, &past).await;

    assert_eq!(guarded(&store, &[]).await, HashMap::new());
    assert_eq!(text_of(&store, PAST_FILE).await, Some(past));
}

/// The learner fixed (or cleared) item 2 while the model judged "goed": that verdict no longer
/// applies, so it is neither written nor reported (a reported verdict is recorded, and a
/// recorded item is never checked again).
async fn an_answer_changed_since_it_was_judged_gets_no_verdict(now_reads: &str) {
    let folder = Folder::new();
    let store = folder.store();
    let (past, records) = past();
    let changed = past.replace(
        GOED,
        &format!("2. Last summer we {now_reads} (go) to the beach.\n"),
    );
    write(&store, PAST_FILE, &changed).await;
    let went = right(&records[0], "went");

    let written = guarded(&store, &[went.clone(), wrong(&records[1], "goed", GO_WHY)]).await;

    assert_eq!(written, judged(&[(&records[0], Verdict::Right)]));
    assert_eq!(
        text_of(&store, PAST_FILE).await,
        Some(write_verdicts(&changed, &[went]))
    );
}

#[tokio::test]
async fn an_answer_changed_since_it_was_judged_gets_no_verdict_when_corrected() {
    an_answer_changed_since_it_was_judged_gets_no_verdict("went").await;
}

#[tokio::test]
async fn an_answer_changed_since_it_was_judged_gets_no_verdict_when_cleared() {
    an_answer_changed_since_it_was_judged_gets_no_verdict("____").await;
}

/// The same verdicts again (a check job, then a Notes pass that judged the same answers): the
/// items are followed by a verdict line now, so nothing is written or reported.
#[tokio::test]
async fn a_verdict_is_never_written_twice() {
    let folder = Folder::new();
    let store = folder.store();
    let (past, records) = past();
    write(&store, PAST_FILE, &past).await;
    let verdicts = vec![
        right(&records[0], "went"),
        wrong(&records[1], "goed", GO_WHY),
    ];
    guarded(&store, &verdicts).await;
    let once = text_of(&store, PAST_FILE).await;

    let again = guarded(&store, &verdicts).await;

    assert_eq!(again, HashMap::new());
    assert_eq!(text_of(&store, PAST_FILE).await, once);
}

#[tokio::test]
async fn a_verdict_line_written_by_hand_counts() {
    let folder = Folder::new();
    let store = folder.store();
    let (past, records) = past();
    let by_hand = past.replace(GOED, &format!("{GOED}   ✗ went: I knew it\n"));
    write(&store, PAST_FILE, &by_hand).await;
    let went = right(&records[0], "went");

    let written = guarded(&store, &[went.clone(), wrong(&records[1], "goed", GO_WHY)]).await;

    assert_eq!(written, judged(&[(&records[0], Verdict::Right)]));
    let text = text_of(&store, PAST_FILE).await.expect("the file");
    assert_eq!(text, write_verdicts(&by_hand, &[went]));
    assert_eq!(text.matches('✗').count(), 1);
}

#[tokio::test]
async fn a_deleted_file_gets_no_verdicts_and_stays_deleted() {
    let folder = Folder::new();
    let store = folder.store();
    let (_, records) = past();

    let written = guarded(&store, &[wrong(&records[1], "goed", GO_WHY)]).await;

    assert_eq!(written, HashMap::new());
    assert_eq!(text_of(&store, PAST_FILE).await, None);
}

/// The learner saves the file between the helper's read and its write: it reads again and
/// writes the verdicts into what the learner saved.
#[tokio::test]
async fn an_edit_saved_between_read_and_write_is_kept() {
    let folder = Folder::new();
    let mine = "\nMy own note about the past.\n";
    let (store, _) = saved_before_writes(
        &folder.root,
        PAST_FILE,
        move |text| format!("{text}{mine}"),
        1,
    );
    let (past, records) = past();
    write(&store, PAST_FILE, &past).await;
    let verdicts = vec![
        right(&records[0], "went"),
        wrong(&records[1], "goed", GO_WHY),
    ];

    let written = guarded(&store, &verdicts).await;

    assert_eq!(
        written,
        judged(&[(&records[0], Verdict::Right), (&records[1], Verdict::Wrong)])
    );
    assert_eq!(
        text_of(&store, PAST_FILE).await,
        Some(write_verdicts(&format!("{past}{mine}"), &verdicts))
    );
}

/// Saved again before every write (an editor or a sync tool): the helper gives up, and reports
/// nothing it did not write.
#[tokio::test]
async fn a_file_that_keeps_changing_gets_no_verdicts_and_reports_none() {
    let folder = Folder::new();
    let (store, _) = saved_before_writes(&folder.root, PAST_FILE, |text| format!("{text}\n"), 10);
    let (past, records) = past();
    write(&store, PAST_FILE, &past).await;

    let written = guarded(
        &store,
        &[
            right(&records[0], "went"),
            wrong(&records[1], "goed", GO_WHY),
        ],
    )
    .await;

    assert_eq!(written, HashMap::new());
    let text = text_of(&store, PAST_FILE).await.expect("the file");
    assert_eq!(text.trim_end_matches('\n'), past.trim_end_matches('\n')); // only the learner's saves
    assert!(!text.contains('✓'));
    assert!(!text.contains('✗'));
}

/// The learner's save between the helper's read and its write changed item 2's answer: on the
/// read after the conflict, the rule "still the answer judged" is applied again, so "goed" gets
/// no verdict under the new answer and is not reported; item 1 is still written.
#[tokio::test]
async fn an_answer_changed_in_a_save_between_read_and_write_gets_no_verdict() {
    let folder = Folder::new();
    let corrected = "2. Last summer we had gone (go) to the beach.\n"; // not the same size: a new stamp
    let (store, _) = saved_before_writes(
        &folder.root,
        PAST_FILE,
        move |text| text.replace(GOED, corrected),
        1,
    );
    let (past, records) = past();
    write(&store, PAST_FILE, &past).await;
    let went = right(&records[0], "went");

    let written = guarded(&store, &[went.clone(), wrong(&records[1], "goed", GO_WHY)]).await;

    assert_eq!(written, judged(&[(&records[0], Verdict::Right)]));
    let text = text_of(&store, PAST_FILE).await.expect("the file");
    assert_eq!(
        text,
        write_verdicts(&past.replace(GOED, corrected), &[went])
    );
    assert!(!text.contains('✗'));
}

/// The past simple file is saved again before every write; the phrasal verbs file still gets
/// its verdict, and only that one is reported.
#[tokio::test]
async fn one_file_that_keeps_changing_does_not_stop_the_others() {
    let folder = Folder::new();
    let (store, _) = saved_before_writes(&folder.root, PAST_FILE, |text| format!("{text}\n"), 10);
    let (past, past_records) = past();
    let (phrasal, phrasal_records) = phrasal();
    write(&store, PAST_FILE, &past).await;
    write(&store, PHRASAL_FILE, &phrasal).await;
    let on_phrasal = vec![wrong(&phrasal_records[1], "wake", GET_WHY)];

    let written = guarded(
        &store,
        &[
            vec![wrong(&past_records[1], "goed", GO_WHY)],
            on_phrasal.clone(),
        ]
        .concat(),
    )
    .await;

    assert_eq!(written, judged(&[(&phrasal_records[1], Verdict::Wrong)]));
    assert_eq!(
        text_of(&store, PHRASAL_FILE).await,
        Some(write_verdicts(&phrasal, &on_phrasal))
    );
    let text = text_of(&store, PAST_FILE).await.expect("the file");
    assert!(!text.contains('✗'));
}

// ---------------------------------------------------------------- with_verdicts

/// `_records`: the past simple set, item 2 already judged right.
fn records() -> Vec<ExerciseItemRecord> {
    let (_, records) = past();
    let mut changed = vec![records[0].clone(), recorded(&records[1], Verdict::Right)];
    changed.extend_from_slice(&records[2..]);
    changed
}

#[test]
fn with_verdicts_changes_only_items_still_unjudged() {
    let records = records();
    let state = NotebookState {
        created: vec![CreatedFile {
            path: PAST_FILE.to_owned(),
            kind: MaterialKind::Exercises,
            key: PAST_KEY.to_owned(),
            created: earlier(),
        }],
        items: records.clone(),
        requests: vec![QueuedRequest {
            id: "api-1".to_owned(),
            text: "phrasal verbs exercises".to_owned(),
            source: RequestSource::Api,
            attempts: 0,
            error: None,
        }],
        agent_focus: Some("Irregular past forms.".to_owned()),
        ..NotebookState::default()
    };
    let mut verdicts = judged(&[
        (&records[0], Verdict::Wrong),
        (&records[1], Verdict::Wrong), // judged meanwhile by someone else: kept as it is
        (&records[2], Verdict::Right),
    ]);
    verdicts.insert("nope/1/1".to_owned(), Verdict::Right); // not an item of this folder

    let changed = with_verdicts(state.clone(), &verdicts);

    assert_eq!(
        changed
            .items
            .iter()
            .map(|item| item.verdict)
            .collect::<Vec<_>>(),
        [
            Some(Verdict::Wrong),
            Some(Verdict::Right),
            Some(Verdict::Right),
            None,
            None
        ]
    );
    assert_eq!(
        NotebookState {
            items: state.items.clone(),
            ..changed
        },
        state
    ); // nothing else changed
    assert_eq!(
        state
            .items
            .iter()
            .map(|item| item.verdict)
            .collect::<Vec<_>>(),
        [None, Some(Verdict::Right), None, None, None]
    );
}

#[test]
fn with_no_verdicts_the_state_is_the_same() {
    let state = state_of(records());

    assert_eq!(with_verdicts(state.clone(), &HashMap::new()), state);
}

// ---------------------------------------------------------------- pinned from Python

/// `_guarded` tries twice: each try reads the file and writes expecting the stamp it just read
/// (the second, the stamp of the learner's first save). Then it leaves the file alone, with one
/// warning naming it, at Python's level and in its words.
#[tokio::test]
async fn a_file_that_keeps_changing_is_tried_twice_then_left_with_a_warning() {
    let folder = Folder::new();
    let (store, saves) =
        saved_before_writes(&folder.root, PAST_FILE, |text| format!("{text}\n"), 10);
    let (past, records) = past();
    write(&store, PAST_FILE, &past).await;
    let first = disk_stamp(&folder.path(PAST_FILE));
    store.calls().clear();

    let (written, logs) = support::capture(write_verdicts_guarded(
        &store,
        &[wrong(&records[1], "goed", GO_WHY)],
    ))
    .await;

    assert_eq!(
        written.unwrap_or_else(|error| panic!("write_verdicts_guarded: {error}")),
        HashMap::new()
    );
    let saves = saves.lock().expect("the saves").clone();
    assert_eq!(saves.len(), 2, "the learner saved before each write");
    assert_eq!(store.calls().read_paths(), [PAST_FILE, PAST_FILE]);
    assert_eq!(
        store.calls().guarded_writes(),
        [
            (PAST_FILE.to_owned(), Expected::Stamp(first)),
            (PAST_FILE.to_owned(), Expected::Stamp(saves[0])),
        ]
    );
    assert_eq!(
        logs.warnings(),
        [Line {
            level: "WARN".to_owned(),
            target: "vt_api::services::exercise_checks".to_owned(),
            text: KEPT_CHANGING.to_owned(),
        }]
    );
}

/// Nothing left to write is no write and no warning: every judged answer changed since, or the
/// file is gone. The file is read once and left as it is.
#[tokio::test]
async fn nothing_left_to_write_is_no_write_and_no_warning() {
    let folder = Folder::new();
    let store = RecordingStore::new(&folder.root);
    let (past, records) = past();
    let changed = past.replace(GOED, "2. Last summer we went (go) to the beach.\n");
    write(&store, PAST_FILE, &changed).await;
    let before = disk_stamp(&folder.path(PAST_FILE));
    store.calls().clear();
    let verdicts = [wrong(&records[1], "goed", GO_WHY)];

    let (written, logs) = support::capture(write_verdicts_guarded(&store, &verdicts)).await;

    assert_eq!(
        written.unwrap_or_else(|error| panic!("write_verdicts_guarded: {error}")),
        HashMap::new()
    );
    assert_eq!(store.calls().read_paths(), [PAST_FILE]);
    assert_eq!(
        store.calls().guarded_writes(),
        Vec::<(String, Expected)>::new()
    );
    assert_eq!(disk_stamp(&folder.path(PAST_FILE)), before);
    assert_eq!(logs.warnings(), Vec::<Line>::new());

    std::fs::remove_file(folder.path(PAST_FILE)).expect("deleted");
    store.calls().clear();
    let (written, logs) = support::capture(write_verdicts_guarded(&store, &verdicts)).await;

    assert_eq!(
        written.unwrap_or_else(|error| panic!("write_verdicts_guarded: {error}")),
        HashMap::new()
    );
    assert_eq!(store.calls().read_paths(), [PAST_FILE]);
    assert_eq!(
        store.calls().guarded_writes(),
        Vec::<(String, Expected)>::new()
    );
    assert_eq!(logs.warnings(), Vec::<Line>::new());
}

/// `filled` takes the files in the order their first waiting item has in `state.json` (not
/// sorted), and each file's items in their order there.
#[tokio::test]
async fn filled_follows_the_state_file_by_file() {
    let folder = Folder::new();
    let store = RecordingStore::new(&folder.root);
    let (past, past_records) = past();
    let (phrasal, phrasal_records) = phrasal();
    write(&store, PAST_FILE, &past).await;
    write(&store, PHRASAL_FILE, &phrasal).await;

    let (to_judge, exact) = filled_in(
        &store,
        &state_of([phrasal_records.clone(), past_records.clone()].concat()),
        None,
    )
    .await;

    assert_eq!(
        to_judge,
        [
            filled_item(&phrasal_records[1], "wake"),
            filled_item(&past_records[1], "goed"),
        ]
    );
    assert_eq!(
        exact,
        [
            right(&phrasal_records[0], "turn"),
            right(&past_records[0], "went"),
            right(&past_records[2], "Bought"),
        ]
    );
    assert_eq!(store.calls().read_paths(), [PHRASAL_FILE, PAST_FILE]);

    store.calls().clear();
    let mut interleaved = vec![
        past_records[0].clone(),
        phrasal_records[0].clone(),
        past_records[1].clone(),
        phrasal_records[1].clone(),
    ];
    interleaved.extend_from_slice(&past_records[2..]);
    interleaved.extend_from_slice(&phrasal_records[2..]);

    let (to_judge, exact) = filled_in(&store, &state_of(interleaved), None).await;

    assert_eq!(
        to_judge,
        [
            filled_item(&past_records[1], "goed"),
            filled_item(&phrasal_records[1], "wake"),
        ]
    );
    assert_eq!(
        exact,
        [
            right(&past_records[0], "went"),
            right(&past_records[2], "Bought"),
            right(&phrasal_records[0], "turn"),
        ]
    );
    assert_eq!(store.calls().read_paths(), [PAST_FILE, PHRASAL_FILE]);
}

/// `filled` reads no file where no recorded item waits for a verdict: a file whose items are
/// all judged, asked for by path or not, and any file when nothing is recorded.
#[tokio::test]
async fn filled_reads_no_file_without_an_item_waiting() {
    let folder = Folder::new();
    let store = RecordingStore::new(&folder.root);
    let (past, past_records) = past();
    let (phrasal, phrasal_records) = phrasal();
    write(&store, PAST_FILE, &past).await;
    write(&store, PHRASAL_FILE, &phrasal).await;
    let all_judged: Vec<ExerciseItemRecord> = phrasal_records
        .iter()
        .map(|record| recorded(record, Verdict::Right))
        .collect();

    let nothing: Found = (Vec::new(), Vec::new());
    let mut with_past = past_records.clone();
    with_past.extend(all_judged.iter().cloned());
    assert_eq!(
        filled_in(&store, &state_of(with_past), Some(PHRASAL_FILE)).await,
        nothing
    );
    assert_eq!(
        filled_in(&store, &state_of(all_judged), None).await,
        nothing
    );
    assert_eq!(
        filled_in(&store, &NotebookState::default(), None).await,
        nothing
    );
    assert_eq!(
        filled_in(&store, &NotebookState::default(), Some(PAST_FILE)).await,
        nothing
    );
    assert_eq!(store.calls().read_paths(), Vec::<String>::new());
}

/// A folder that cannot be read stops both helpers with the store's own error.
#[tokio::test]
async fn a_folder_that_cannot_be_read_stops_the_checks() {
    let folder = Folder::new();
    let (past, records) = past();
    write(&folder.store(), PAST_FILE, &past).await;
    let failing = FailingStore::new(&folder.root, unreadable());

    assert_eq!(
        failure(
            filled(&failing, &state_of(records.clone()), None).await,
            "filled"
        ),
        unreadable()
    );
    assert_eq!(
        failure(
            write_verdicts_guarded(&failing, &[wrong(&records[1], "goed", GO_WHY)]).await,
            "write_verdicts_guarded"
        ),
        unreadable()
    );
    assert_eq!(text_on_disk(&folder.path(PAST_FILE)), past);
}

/// A write that fails stops the verdicts with the store's error. The files are taken in the
/// order of their first verdict (not sorted): the phrasal verbs file, before the failing past
/// simple file, keeps the verdict written into it.
#[tokio::test]
async fn a_write_that_fails_stops_the_verdicts_after_the_files_before_it() {
    let folder = Folder::new();
    let (past, past_records) = past();
    let (phrasal, phrasal_records) = phrasal();
    write(&folder.store(), PAST_FILE, &past).await;
    write(&folder.store(), PHRASAL_FILE, &phrasal).await;
    let failing = FailingStore::when(&folder.root, |call| {
        call.is_guarded_write_of(PAST_FILE).then(unwritable)
    });
    let on_phrasal = vec![wrong(&phrasal_records[1], "wake", GET_WHY)];

    let error = failure(
        write_verdicts_guarded(
            &failing,
            &[
                on_phrasal.clone(),
                vec![wrong(&past_records[1], "goed", GO_WHY)],
            ]
            .concat(),
        )
        .await,
        "write_verdicts_guarded",
    );

    assert_eq!(error, unwritable());
    assert_eq!(
        text_on_disk(&folder.path(PHRASAL_FILE)),
        write_verdicts(&phrasal, &on_phrasal)
    );
    assert_eq!(text_on_disk(&folder.path(PAST_FILE)), past);
}
