//! The note-taker's check jobs (`vt_api::services::notebook_worker`), as
//! `vt_api/services/notebook_worker.py` runs them (spec "Exercises in reading mode", "The
//! note-taker: check jobs"), and the loop, model calls and shutdown they go through.
//!
//! "Check answers" on an exercise file queues a check job: `enqueue_check(root, path)`. The job
//! reads that file's filled, unjudged items, writes the exact matches itself, and asks the Notes
//! task about the rest with the short check prompt: the same provider gate, the same output
//! budget and one parse retry as the Notes pass. Verdicts are written only while the item still
//! holds the answer judged and no verdict line follows it, whoever wrote it. `checking(root)`
//! lists the paths with a check queued or running; `check_error(root, path)` keeps a failure
//! until that path's next check starts, and a failure also sets `last_error`.
//!
//! The first tests translate `6f457fd:services/api/tests/unit/test_notebook_check_job.py` and keep
//! its names (without `test_`); a parametrized test becomes one test per case. They drive the
//! worker as Python's do, with the doubles of `notebook_support/worker.rs`: a real folder in a
//! temporary directory, the real `LlmService` over scripted models that tell the Notes prompt from
//! the check prompt, the real gate behind `ProviderWait` (logged), a fixed clock and fixed ids. The
//! worker runs for the whole test; `drain()` returns once it is idle. Python's `task.cancel()` is
//! the stop token, and a `during` hook is the model's `meanwhile`, `meanwhile_every` or `hold`.
//! `test_constants` comes from `test_notebook_worker.py`.
//!
//! Left to Task 15, which has the Notes pass: `test_check_and_notes_pass_never_duplicate_a_verdict`,
//! `test_notes_pass_still_judges_filled_items` and
//! `test_notes_pass_records_verdicts_with_its_requests_and_focus`, as the plan says; and two more
//! that run a Notes pass too: `test_checking_counts_check_jobs_only`, and the second half of
//! `test_a_verdict_line_already_under_an_item_counts_as_judged` (its check half is here).
//!
//! Python's behaviours pinned here that its tests leave out, each checked by running the Python
//! worker (3.14.10) with these fakes:
//! - A provider error is redacted (only a key of 8 characters or more: "fake123" stays,
//!   "fake1234" goes, every time it appears), put on one line, and cut to 299 code points and
//!   "…" past 300; 300 exactly are kept.
//! - A folder error (the check's state read, the file's read, a verdict write, `state.json`'s
//!   write) is a failed check whose message is the error's own, on one line, cut to 300 code
//!   points with no "…". Verdict lines written before `state.json` refused stay in the file.
//! - `last_error` is the failure with its trailing full stops and spaces replaced by one full
//!   stop ("Overloaded ... ." gives "…: Overloaded."); the log line, a warning from
//!   `vt_api::services::notebook_worker`, keeps the failure as it is. A check that works warns
//!   nothing, and does not clear an earlier `last_error`.
//! - Records lost while the model judges: the verdict line is written, `state.json` is rebuilt
//!   empty, `state_rebuilt` is set, and nothing is reported. A check with no records leaves
//!   `state.json` as it found it (missing, or broken without `state_rebuilt`).
//! - A file the learner keeps saving gets no verdict, and no error: the one warning is
//!   `exercise_checks`' own.
//! - A job that fails outside the check's own steps (the LLM settings cannot be read) writes
//!   nothing, not even the exact matches; it logs the ERROR "The note-taker could not finish a
//!   job", sets `last_error` to "The note-taker could not finish a job: {error}.", leaves no
//!   `check_error`, and the next check runs.
//! - On the environment's Ollama Cloud provider no output budget is sent.
//!
//! And the plan's own rules, on a paused clock: a check waiting for a busy provider re-reads
//! Settings every `SETTINGS_RECHECK`, so moving Notes elsewhere ends the wait; a stop drops the
//! job at once, waits up to `WRITES_GRACE` for writes a model's answer started, and leaves them
//! running past it.
//!
//! Last, the audit of the implementation, each checked against the Python worker (3.14.10): the
//! model's last verdict on an item counts; a provider failure on the retry fails the check; a
//! path leading out of the folder fails the check, any other folder error fails the job; the
//! same path in two folders is two checks; a stop while waiting for a provider or for the next
//! job returns at once; and a failed job is on record (`last_error`) before `drain()` returns,
//! as Python's `task_done()` in `_run`'s `finally` makes it, even on a multi-threaded runtime.

mod notebook_support;
mod support;
#[path = "notebook_support/worker.rs"]
mod worker;

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::NaiveDate;
use notebook_support::{FailingStore, RecordingStore, put, rel, text_on_disk};
use serde_json::{Value as Json, json};
use support::{Line, Logs, capture_into};
use tokio::time::Instant;
use vt_api::domain::llm::{ChatMessage, Role};
use vt_api::domain::notebook::exercises::{
    ExerciseItem, ExerciseSet, ExerciseVerdict, FilledItem, append_set, write_verdicts,
};
use vt_api::domain::notebook::paths::{RelPath, STATE_FILE};
use vt_api::domain::notebook::state::{
    CreatedFile, ExerciseItemRecord, MaterialKind, NotebookState, dump_state,
};
use vt_api::ports::StorageError;
use vt_api::ports::notebook::{FolderError, FolderStore};
use vt_api::services::notebook::NoteTaker as _;
use vt_api::services::notebook_worker::{
    AUTO_ITEMS_PER_CONVERSATION, MATERIAL_MAX_TOKENS, MAX_REQUEST_ATTEMPTS, NOTES_MAX_TOKENS,
    REQUEST_MAX_CHARS, RUN_ATTEMPTS, SETTINGS_RECHECK, TRANSCRIPT_BUDGET, WRITES_GRACE,
};
use vt_api::teacher::notebook::check_messages;
use vt_contracts::library::Verdict;
use vt_contracts::llm::ProviderKind;
use worker::{
    Answer, CLOUD, ENV, HoldsAfter, Kind, Lab, Labs, NATIVE_LANGUAGE, NOTES_MODEL, Options,
    StoreMaker, TIMEOUT, cloud_key, env_key, paths, profile, provider, settings, settings_with,
    text_of, unavailable,
};

const STATE: &str = STATE_FILE;

const DOWN: &str = "The provider failed (HTTP 503): overloaded.";
const NO_JSON: &str = "The answer has no JSON object.";
const REDACTED: &str = "The provider refused the request: invalid api key [API key]";
/// The longest error the note-taker keeps (project 2).
const ERROR_MAX: usize = 300;
const READ_REFUSED: &str = "Input/output error";
const WRITE_REFUSED: &str = "Permission denied";
/// `state.json` cut short (a sync tool, an editor): not JSON, so its records are lost.
const BROKEN_STATE: &str = "{\"created\": [";

/// Where the worker logs.
const TARGET: &str = "vt_api::services::notebook_worker";
/// How far a time on the paused clock may land past the timer it waited for.
const TICK: Duration = Duration::from_millis(5);

const NOT_YET: Option<Verdict> = None;
const RIGHT: Option<Verdict> = Some(Verdict::Right);
const WRONG: Option<Verdict> = Some(Verdict::Wrong);

// ---------------------------------------------------------------- exercise files

const PAST_KEY: &str = "past-simple-irregular";
const PAST_FILE: &str = "exercises/past-simple-irregular.md";
const WENT_BLANK: &str = "1. Yesterday I ____ (go) to the office.\n";
const WENT: &str = "1. Yesterday I went (go) to the office.\n";
const GOED_BLANK: &str = "2. Last summer we ____ (go) to the beach.\n";
const GOED: &str = "2. Last summer we goed (go) to the beach.\n";
const BOUGHT_BLANK: &str = "3. She ____ (buy) a new phone last week.\n";
/// Right, with a capital: an exact match all the same.
const BOUGHT: &str = "3. She Bought (buy) a new phone last week.\n";
const GO_WHY: &str = "irregular past of go";
/// Item 2 as the model reads it.
const GOED_LINE: &str =
    "past-simple-irregular/1/2 | Last summer we ____ (go) to the beach. | went | goed";
const SEEN: (&str, &str) = (
    "4. They ____ (see) the film twice.\n",
    "4. They seen (see) the film twice.\n",
);
const SEE_WHY: &str = "irregular past of see";
/// Not an accepted answer, but right in context: the model's to say.
const HAD_SEEN: (&str, &str) = (
    "4. They ____ (see) the film twice.\n",
    "4. They had seen (see) the film twice.\n",
);
const SOLUTION: &str = "   > [!success]- Solution\n";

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
const GET_WHY: &str = "to get up: to leave your bed";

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

fn created(path: &str, key: &str) -> CreatedFile {
    CreatedFile {
        path: path.to_owned(),
        kind: MaterialKind::Exercises,
        key: key.to_owned(),
        created: earlier(),
    }
}

fn past_created() -> CreatedFile {
    created(PAST_FILE, PAST_KEY)
}

fn phrasal_created() -> CreatedFile {
    created(PHRASAL_FILE, PHRASAL_KEY)
}

/// `_past_set`: the past simple file, every item blank, and its records.
fn past_set() -> (String, Vec<ExerciseItemRecord>) {
    let set = ExerciseSet {
        title: "Pasado simple: verbos irregulares".to_owned(),
        items: vec![
            item("Yesterday I ____ (go) to the office.", "went"),
            item("Last summer we ____ (go) to the beach.", "went"),
            item("She ____ (buy) a new phone last week.", "bought"),
            item("They ____ (see) the film twice.", "saw"),
            item("I ____ (sleep) well last night.", "slept"),
        ],
    };
    append_set(None, PAST_KEY, &set, 1, earlier())
}

/// `_phrasal_set`.
fn phrasal_set() -> (String, Vec<ExerciseItemRecord>) {
    let set = ExerciseSet {
        title: "Phrasal verbs".to_owned(),
        items: vec![
            item("Can you ____ the music down?", "turn"),
            item("I ____ up at seven every day.", "get"),
            item("She ____ after her little brother.", "looks"),
            item("We ran ____ of milk.", "out"),
            item("Don't give ____ now!", "up"),
        ],
    };
    append_set(None, PHRASAL_KEY, &set, 1, earlier())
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

/// `_state_json(created=..., items=...)`.
fn state_json(created: Vec<CreatedFile>, items: Vec<ExerciseItemRecord>) -> String {
    dump_state(&NotebookState {
        created,
        items,
        ..NotebookState::default()
    })
}

/// A check answer.
fn verdicts(verdicts: &[Json]) -> String {
    json!({ "verdicts": verdicts }).to_string()
}

fn verdict_of(item: &str, correct: bool, explanation: &str) -> Json {
    json!({ "item": item, "correct": correct, "explanation": explanation })
}

fn wrong_goed() -> Json {
    verdict_of("past-simple-irregular/1/2", false, GO_WHY)
}

fn wrong_seen() -> Json {
    verdict_of("past-simple-irregular/1/4", false, SEE_WHY)
}

fn wrong_wake() -> Json {
    verdict_of("phrasal-verbs/1/2", false, GET_WHY)
}

/// The leaky message of the environment's provider.
fn leaky() -> String {
    format!(
        "The provider refused the request: invalid api key {}",
        env_key()
    )
}

/// `sentence(f"Answers in {path} could not be checked: {failure}")`.
fn not_checked(path: &str, failure: &str) -> String {
    format!(
        "Answers in {path} could not be checked: {}.",
        failure.trim_end_matches(['.', ' '])
    )
}

/// The line under item 2 once judged wrong.
fn goed_judged() -> String {
    format!("{GOED}   ✗ went: {GO_WHY}\n")
}

/// `_put_goed`: the past simple file with item 2 filled in wrong ("goed"), the rest blank, and
/// its records in `state.json`.
fn put_goed(lab: &Lab) -> (String, Vec<ExerciseItemRecord>) {
    let (text, records) = past_set();
    let filled = text.replace(GOED_BLANK, GOED);
    lab.put(PAST_FILE, &filled);
    lab.put(STATE, &state_json(vec![past_created()], records.clone()));
    (filled, records)
}

/// `_put_both`: two exercise files, each with item 1 right (an exact match) and item 2 wrong.
fn put_both(
    lab: &Lab,
) -> (
    String,
    Vec<ExerciseItemRecord>,
    String,
    Vec<ExerciseItemRecord>,
) {
    let (past_text, past_records) = past_set();
    let past = past_text
        .replace(WENT_BLANK, WENT)
        .replace(GOED_BLANK, GOED);
    let (phrasal_text, phrasal_records) = phrasal_set();
    let phrasal = phrasal_text.replace(TURN.0, TURN.1).replace(WAKE.0, WAKE.1);
    lab.put(PAST_FILE, &past);
    lab.put(PHRASAL_FILE, &phrasal);
    let mut items = past_records.clone();
    items.extend(phrasal_records.clone());
    lab.put(
        STATE,
        &state_json(vec![past_created(), phrasal_created()], items),
    );
    (past, past_records, phrasal, phrasal_records)
}

/// Notes on the `cloud` provider (Anthropic).
fn cloud_notes() -> Options {
    Options {
        notes_provider: CLOUD.to_owned(),
        ..Options::default()
    }
}

fn with_stores(stores: StoreMaker) -> Options {
    Options {
        stores,
        ..Options::default()
    }
}

fn check_error(lab: &Lab, path: &str) -> Option<String> {
    lab.worker.check_error(&lab.root, &rel(path))
}

fn checking(lab: &Lab) -> HashSet<RelPath> {
    lab.worker.checking(&lab.root)
}

/// The one item (`(x,) = items`).
fn one<T: std::fmt::Debug>(items: Vec<T>) -> T {
    let [only] = <[T; 1]>::try_from(items).unwrap_or_else(|items| panic!("one: {items:?}"));
    only
}

/// The two items (`x, y = items`).
fn two<T: std::fmt::Debug>(items: Vec<T>) -> (T, T) {
    let [first, second] =
        <[T; 2]>::try_from(items).unwrap_or_else(|items| panic!("two: {items:?}"));
    (first, second)
}

/// `async with asyncio.timeout(TIMEOUT_S): await future`.
async fn within<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(TIMEOUT, future)
        .await
        .unwrap_or_else(|_| panic!("done within {TIMEOUT:?}"))
}

/// Waits until `done()`, for at most [`TIMEOUT`]: work a stopped worker leaves running has no
/// event to wait on (`_settled`).
async fn settled(done: impl Fn() -> bool) {
    let step = Duration::from_millis(10);
    let mut waited = Duration::ZERO;
    while !done() && waited < TIMEOUT {
        tokio::time::sleep(step).await;
        waited += step;
    }
}

/// The warning a failed check logs.
fn warned(text: &str) -> Line {
    Line {
        level: "WARN".to_owned(),
        target: TARGET.to_owned(),
        text: text.to_owned(),
    }
}

fn logged_anywhere(logs: &Logs, secret: &str) -> bool {
    logs.lines()
        .iter()
        .any(|line| line.text.contains(secret) || line.target.contains(secret))
}

// ---------------------------------------------------------------- constants

#[test]
fn constants() {
    assert_eq!(RUN_ATTEMPTS, 3);
    assert_eq!(MAX_REQUEST_ATTEMPTS, 5);
    assert_eq!(AUTO_ITEMS_PER_CONVERSATION, 2);
    assert_eq!(TRANSCRIPT_BUDGET, 24_000);
    assert_eq!(NOTES_MAX_TOKENS, 4096);
    assert_eq!(MATERIAL_MAX_TOKENS, 8192);
}

/// Python's `WRITES_GRACE_S`, `SETTINGS_RECHECK_S` and `REQUEST_MAX_CHARS` (plan, Global
/// Constraints).
#[test]
fn the_waits_and_the_request_cap_are_pythons() {
    assert_eq!(WRITES_GRACE, Duration::from_secs(5));
    assert_eq!(SETTINGS_RECHECK, Duration::from_secs(1));
    assert_eq!(REQUEST_MAX_CHARS, 500);
}

// ---------------------------------------------------------------- the job

#[tokio::test]
async fn check_job_writes_model_verdicts() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let (filled, records) = put_goed(&lab);
    lab.notes.answer(Kind::Check, [verdicts(&[wrong_goed()])]);

    lab.check(PAST_FILE).await;

    let expected = write_verdicts(&filled, &[wrong(&records[1], "goed", GO_WHY)]);
    assert_eq!(lab.text(PAST_FILE), expected);
    assert!(expected.contains(&format!("{}{SOLUTION}", goed_judged())));
    assert_eq!(
        lab.verdicts(PAST_FILE),
        [NOT_YET, WRONG, NOT_YET, NOT_YET, NOT_YET]
    );
    assert_eq!(lab.state().created, [past_created()]);
    // One call, with the check prompt and only the item to judge.
    let messages = one(lab.notes.seen(Kind::Check));
    assert_eq!(
        messages,
        check_messages(
            &profile(),
            NATIVE_LANGUAGE,
            &[filled_item(&records[1], "goed")]
        )
    );
    assert!(text_of(&messages).contains(GOED_LINE));
    assert_eq!(lab.notes.seen(Kind::Notes), Vec::<Vec<ChatMessage>>::new());
    assert_eq!(lab.material.calls(), []);
    assert_eq!(check_error(&lab, PAST_FILE), None);
    assert_eq!(lab.worker.last_error(), None);
    assert!(checking(&lab).is_empty());
}

/// Nothing left for the model: the job writes what the code matched and asks nobody.
#[tokio::test]
async fn check_job_writes_exact_matches_without_the_model() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let (text, records) = past_set();
    let filled = text.replace(WENT_BLANK, WENT).replace(BOUGHT_BLANK, BOUGHT);
    lab.put(PAST_FILE, &filled);
    lab.put(STATE, &state_json(vec![past_created()], records.clone()));

    lab.check(PAST_FILE).await;

    assert_eq!(
        lab.text(PAST_FILE),
        write_verdicts(
            &filled,
            &[right(&records[0], "went"), right(&records[2], "Bought")]
        )
    );
    assert_eq!(
        lab.verdicts(PAST_FILE),
        [RIGHT, NOT_YET, RIGHT, NOT_YET, NOT_YET]
    );
    assert_eq!(lab.notes.calls(), []);
    assert_eq!(lab.material.calls(), []);
    assert_eq!(check_error(&lab, PAST_FILE), None);
    assert_eq!(lab.worker.last_error(), None);
}

/// Exact matches by the code and the rest by the model, in the file checked; the other exercise
/// file waits for its own check (or the next Notes pass).
#[tokio::test]
async fn check_job_judges_only_its_own_file() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let (past, past_records, phrasal, _) = put_both(&lab);
    lab.notes.answer(Kind::Check, [verdicts(&[wrong_goed()])]);

    lab.check(PAST_FILE).await;

    assert_eq!(
        lab.text(PAST_FILE),
        write_verdicts(
            &past,
            &[
                right(&past_records[0], "went"),
                wrong(&past_records[1], "goed", GO_WHY)
            ]
        )
    );
    assert_eq!(lab.text(PHRASAL_FILE), phrasal);
    assert_eq!(
        lab.verdicts(PAST_FILE),
        [RIGHT, WRONG, NOT_YET, NOT_YET, NOT_YET]
    );
    assert_eq!(lab.verdicts(PHRASAL_FILE), [NOT_YET; 5]);
    let asked = text_of(&one(lab.notes.seen(Kind::Check)));
    assert!(asked.contains(GOED_LINE));
    assert!(!asked.contains(&format!("{PAST_KEY}/1/1 |"))); // matched by the code
    assert!(!asked.contains(&format!("{PHRASAL_KEY}/")));
}

/// The Notes model, after waiting for the Notes provider, with the Notes output budget (sent on
/// the Messages API).
#[tokio::test]
async fn check_job_asks_the_notes_task_with_its_budget() {
    let labs = Labs::new();
    let lab = labs.make_with("folder", &cloud_notes());
    put_goed(&lab);
    lab.notes.answer(Kind::Check, [verdicts(&[wrong_goed()])]);

    lab.check(PAST_FILE).await;

    assert_eq!(lab.notes.budgets(), [(Kind::Check, Some(NOTES_MAX_TOKENS))]);
    assert_eq!(lab.material.calls(), []);
    let call = lab.events.index("call", NOTES_MODEL).expect("a call");
    assert!(call > 0);
    assert_eq!(
        lab.events.all()[call - 1],
        ("wait".to_owned(), CLOUD.to_owned())
    );
    assert!(
        lab.text(PAST_FILE)
            .contains(&format!("   ✗ went: {GO_WHY}\n"))
    );
}

#[tokio::test]
async fn check_job_retries_bad_json_once() {
    let labs = Labs::new();
    let lab = labs.make("retried");
    put_goed(&lab);
    lab.notes
        .answer(Kind::Check, ["oops".to_owned(), verdicts(&[wrong_goed()])]);

    lab.check(PAST_FILE).await;

    assert!(lab.text(PAST_FILE).contains(&goed_judged()));
    let (first, second) = two(lab.notes.seen(Kind::Check));
    assert_eq!(second[..first.len()], first[..]);
    assert_eq!(
        second[second.len() - 2],
        ChatMessage {
            role: Role::Assistant,
            content: "oops".to_owned()
        }
    );
    let last = second.last().expect("the retry");
    assert_eq!(last.role, Role::User);
    assert!(last.content.contains(NO_JSON.trim_end_matches('.')));
    assert_eq!(check_error(&lab, PAST_FILE), None);

    let failing = labs.make("failing");
    let (filled, _) = put_goed(&failing);
    failing.notes.answer(Kind::Check, ["oops", "still oops"]);

    failing.check(PAST_FILE).await;

    // One answer and its one retry, no more.
    assert_eq!(failing.notes.seen(Kind::Check).len(), 2);
    assert_eq!(check_error(&failing, PAST_FILE).as_deref(), Some(NO_JSON));
    assert_eq!(failing.text(PAST_FILE), filled);
    assert_eq!(failing.verdicts(PAST_FILE), [NOT_YET; 5]);
}

// ---------------------------------------------------------------- giving way to conversations

#[tokio::test]
async fn check_job_waits_for_an_open_conversation_on_its_provider() {
    let labs = Labs::new();
    let lab = labs.make("same");
    put_goed(&lab);
    lab.notes.answer(Kind::Check, [verdicts(&[wrong_goed()])]);
    lab.gate.opened(ENV);

    lab.worker.enqueue_check(&lab.root, rel(PAST_FILE));
    let drained = {
        let worker = Arc::clone(&lab.worker);
        tokio::spawn(async move { worker.drain().await })
    };
    within(lab.gate.waiting()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert_eq!(lab.notes.calls(), []);
    assert!(!drained.is_finished());
    assert_eq!(checking(&lab), paths(&[PAST_FILE])); // still pending

    lab.gate.closed(ENV);
    within(drained).await.expect("drain() ends without a panic");

    assert_eq!(lab.notes.seen(Kind::Check).len(), 1);
    assert!(lab.text(PAST_FILE).contains(&goed_judged()));
    assert!(checking(&lab).is_empty());

    let elsewhere = labs.make_with("elsewhere", &cloud_notes());
    put_goed(&elsewhere);
    elsewhere
        .notes
        .answer(Kind::Check, [verdicts(&[wrong_goed()])]);
    elsewhere.gate.opened(ENV);

    elsewhere.check(PAST_FILE).await; // at once, while the conversation is still open

    assert!(elsewhere.gate.is_busy(ENV));
    assert!(elsewhere.text(PAST_FILE).contains(&goed_judged()));
    assert!(elsewhere.events.contains("wait", CLOUD));
}

// ---------------------------------------------------------------- what the file view reads

async fn check_job_failure_is_reported_per_path(said: &str, kept: &str) {
    let logs = Logs::default();
    capture_into(&logs, async {
        let labs = Labs::new();
        let lab = labs.make("folder");
        let (filled, _) = put_goed(&lab);
        lab.notes.answer(Kind::Check, [unavailable(said)]);

        lab.check(PAST_FILE).await;

        assert_eq!(check_error(&lab, PAST_FILE).as_deref(), Some(kept));
        assert_eq!(lab.worker.last_error(), Some(not_checked(PAST_FILE, kept)));
        assert_eq!(check_error(&lab, PHRASAL_FILE), None); // per path
        assert_eq!(
            lab.worker
                .check_error(&labs.root("elsewhere"), &rel(PAST_FILE)),
            None
        ); // per folder
        assert!(checking(&lab).is_empty());
        assert_eq!(lab.text(PAST_FILE), filled);
        assert!(!logged_anywhere(&logs, &env_key()));

        // The learner presses "Check answers" again: the old error goes as the check starts.
        let seen = Arc::new(Mutex::new(Vec::new()));
        {
            let (worker, root, seen) =
                (Arc::clone(&lab.worker), lab.root.clone(), Arc::clone(&seen));
            lab.notes.meanwhile(Kind::Check, move || {
                let now = worker.check_error(&root, &rel(PAST_FILE));
                seen.lock().expect("the list").push(now);
            });
        }
        lab.notes.answer(Kind::Check, [verdicts(&[wrong_goed()])]);

        lab.check(PAST_FILE).await;

        assert_eq!(*seen.lock().expect("the list"), [None]);
        assert_eq!(check_error(&lab, PAST_FILE), None);
        assert!(lab.text(PAST_FILE).contains(&goed_judged()));
    })
    .await;
}

#[tokio::test]
async fn check_job_failure_is_reported_per_path_ending_in_a_full_stop() {
    check_job_failure_is_reported_per_path(DOWN, DOWN).await;
}

#[tokio::test]
async fn check_job_failure_is_reported_per_path_with_the_key() {
    check_job_failure_is_reported_per_path(&leaky(), REDACTED).await;
}

#[tokio::test]
async fn checking_lists_queued_and_running_paths() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    put_both(&lab);
    lab.notes.answer(
        Kind::Check,
        [verdicts(&[wrong_goed()]), verdicts(&[wrong_wake()])],
    );
    let snapshots: Arc<Mutex<Vec<HashSet<RelPath>>>> = Arc::default();
    {
        // In every check call, while the model writes.
        let (worker, root, snapshots) = (
            Arc::clone(&lab.worker),
            lab.root.clone(),
            Arc::clone(&snapshots),
        );
        lab.notes.meanwhile_every(Kind::Check, move || {
            let now = worker.checking(&root);
            snapshots.lock().expect("the list").push(now);
        });
    }
    lab.gate.opened(ENV); // the first check waits for the conversation to end

    assert!(checking(&lab).is_empty());
    lab.worker.enqueue_check(&lab.root, rel(PAST_FILE));
    lab.worker.enqueue_check(&lab.root, rel(PHRASAL_FILE));
    lab.worker.enqueue_check(&lab.root, rel(PAST_FILE)); // already queued: once

    assert_eq!(checking(&lab), paths(&[PAST_FILE, PHRASAL_FILE]));
    within(lab.gate.waiting()).await; // the first one is running now
    assert_eq!(checking(&lab), paths(&[PAST_FILE, PHRASAL_FILE]));
    assert!(lab.worker.checking(&labs.root("elsewhere")).is_empty());

    lab.gate.closed(ENV);
    lab.drain().await;

    assert_eq!(
        *snapshots.lock().expect("the list"),
        [paths(&[PAST_FILE, PHRASAL_FILE]), paths(&[PHRASAL_FILE])]
    );
    assert!(checking(&lab).is_empty());
    assert_eq!(lab.notes.seen(Kind::Check).len(), 2);
    assert_eq!(lab.verdicts(PAST_FILE)[..2], [RIGHT, WRONG]);
    assert_eq!(lab.verdicts(PHRASAL_FILE)[..2], [RIGHT, WRONG]);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Nothing {
    AllBlank,
    NotAnExerciseFile,
    Deleted,
}

async fn a_check_with_nothing_to_judge_asks_no_model(case: Nothing) {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let (text, records) = past_set();
    lab.put(STATE, &state_json(vec![past_created()], records));
    let mut path = PAST_FILE;
    if case != Nothing::Deleted {
        lab.put(PAST_FILE, &text); // every item blank
    }
    if case == Nothing::NotAnExerciseFile {
        // A file of the learner's: no item recorded.
        path = "notes/my-own-exercises.md";
        lab.put(path, "# Mine\n\n1. Yesterday I went (go) to the office.\n");
    }
    lab.notes.always(Kind::Check, verdicts(&[wrong_goed()]));

    lab.check(path).await;

    assert_eq!(lab.notes.calls(), []);
    assert_eq!(check_error(&lab, path), None);
    assert_eq!(lab.worker.last_error(), None);
    assert!(checking(&lab).is_empty());
    assert_eq!(lab.exists(PAST_FILE), case != Nothing::Deleted); // never recreated
}

#[tokio::test]
async fn a_check_with_nothing_to_judge_asks_no_model_all_blank() {
    a_check_with_nothing_to_judge_asks_no_model(Nothing::AllBlank).await;
}

#[tokio::test]
async fn a_check_with_nothing_to_judge_asks_no_model_not_an_exercise_file() {
    a_check_with_nothing_to_judge_asks_no_model(Nothing::NotAnExerciseFile).await;
}

#[tokio::test]
async fn a_check_with_nothing_to_judge_asks_no_model_deleted() {
    a_check_with_nothing_to_judge_asks_no_model(Nothing::Deleted).await;
}

// ---------------------------------------------------------------- with the Notes pass

/// `state.json` still waits for item 2, but the line under it is a verdict (the learner wrote
/// it): a check job does not judge it again. (The Notes-pass half of Python's test is Task
/// 15's.)
#[tokio::test]
async fn a_verdict_line_already_under_an_item_counts_as_judged() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let (text, records) = past_set();
    let by_hand = text.replace(GOED_BLANK, &format!("{GOED}   ✗ went: I knew it\n"));
    lab.put(PAST_FILE, &by_hand);
    lab.put(STATE, &state_json(vec![past_created()], records));
    lab.notes.always(Kind::Check, verdicts(&[wrong_goed()]));

    lab.check(PAST_FILE).await;

    assert_eq!(lab.notes.seen(Kind::Check), Vec::<Vec<ChatMessage>>::new());
    assert_eq!(lab.text(PAST_FILE), by_hand);
}

// ---------------------------------------------------------------- audit: what the model answers

/// The model may name items it was not asked about: the exact match the code graded (as wrong),
/// an item of the other file, a blank item, an id that is no item, and the item asked about
/// twice. Only the item asked about gets a verdict, and only one line.
#[tokio::test]
async fn check_job_writes_only_verdicts_for_the_items_it_asked_about() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let (past, past_records, phrasal, _) = put_both(&lab);
    lab.notes.answer(
        Kind::Check,
        [verdicts(&[
            verdict_of("past-simple-irregular/1/1", false, "not right"),
            wrong_goed(),
            wrong_wake(),
            verdict_of("past-simple-irregular/1/4", true, ""),
            verdict_of("nope/1/1", true, ""),
            wrong_goed(),
        ])],
    );

    lab.check(PAST_FILE).await;

    let text = lab.text(PAST_FILE);
    assert_eq!(
        text,
        write_verdicts(
            &past,
            &[
                right(&past_records[0], "went"),
                wrong(&past_records[1], "goed", GO_WHY)
            ]
        )
    );
    assert_eq!(text.matches('✓').count(), 1);
    assert_eq!(text.matches('✗').count(), 1);
    assert_eq!(lab.text(PHRASAL_FILE), phrasal);
    assert_eq!(
        lab.verdicts(PAST_FILE),
        [RIGHT, WRONG, NOT_YET, NOT_YET, NOT_YET]
    );
    assert_eq!(lab.verdicts(PHRASAL_FILE), [NOT_YET; 5]);
    assert_eq!(check_error(&lab, PAST_FILE), None);
    assert_eq!(lab.worker.last_error(), None);
}

/// The model judged item 4 (right in context, though not an accepted answer) and said nothing of
/// item 2: item 2 keeps waiting, with no error, and the next check asks about it alone.
#[tokio::test]
async fn items_the_model_left_out_wait_for_the_next_check() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let (text, records) = past_set();
    let filled = text
        .replace(GOED_BLANK, GOED)
        .replace(HAD_SEEN.0, HAD_SEEN.1);
    lab.put(PAST_FILE, &filled);
    lab.put(STATE, &state_json(vec![past_created()], records.clone()));
    let lenient = verdict_of("past-simple-irregular/1/4", true, "also right");
    lab.notes.answer(
        Kind::Check,
        [verdicts(&[lenient]), verdicts(&[wrong_goed()])],
    );

    lab.check(PAST_FILE).await;

    let had_seen = (
        filled_item(&records[3], "had seen"),
        ExerciseVerdict {
            item_id: records[3].id.clone(),
            correct: true,
            explanation: "also right".to_owned(),
        },
    );
    let once = write_verdicts(&filled, &[had_seen]);
    assert_eq!(lab.text(PAST_FILE), once);
    assert!(once.contains(&format!("{}   ✓\n", HAD_SEEN.1)));
    assert_eq!(
        lab.verdicts(PAST_FILE),
        [NOT_YET, NOT_YET, NOT_YET, RIGHT, NOT_YET]
    );
    assert_eq!(check_error(&lab, PAST_FILE), None);
    assert_eq!(lab.worker.last_error(), None);
    let first = text_of(&one(lab.notes.seen(Kind::Check)));
    assert!(first.contains(GOED_LINE));
    assert!(
        first.contains(
            "past-simple-irregular/1/4 | They ____ (see) the film twice. | saw | had seen"
        )
    );

    lab.check(PAST_FILE).await;

    assert_eq!(
        lab.text(PAST_FILE),
        write_verdicts(&once, &[wrong(&records[1], "goed", GO_WHY)])
    );
    assert_eq!(
        lab.verdicts(PAST_FILE),
        [NOT_YET, WRONG, NOT_YET, RIGHT, NOT_YET]
    );
    let (_, second) = two(lab.notes.seen(Kind::Check));
    let second = text_of(&second);
    assert!(second.contains(GOED_LINE));
    assert!(!second.contains(&format!("{PAST_KEY}/1/4 |")));
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Model {
    Fails,
    JudgesNothing,
    AnswersNull,
}

/// Item 1 is an exact match, item 2 needs the model. An exact match is right whatever the model
/// does: it is written and recorded even when the model fails (the failure is still reported for
/// the file) or judges nothing.
async fn exact_matches_are_written_whatever_the_model_answers(model: Model) {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let (text, records) = past_set();
    let filled = text.replace(WENT_BLANK, WENT).replace(GOED_BLANK, GOED);
    lab.put(PAST_FILE, &filled);
    lab.put(STATE, &state_json(vec![past_created()], records.clone()));
    let answer = match model {
        Model::Fails => Answer::from(unavailable(DOWN)),
        Model::JudgesNothing => Answer::from(verdicts(&[])),
        Model::AnswersNull => Answer::from("{\"verdicts\": null}"),
    };
    lab.notes.answer(Kind::Check, [answer]);

    lab.check(PAST_FILE).await;

    assert_eq!(
        lab.text(PAST_FILE),
        write_verdicts(&filled, &[right(&records[0], "went")])
    );
    assert_eq!(
        lab.verdicts(PAST_FILE),
        [RIGHT, NOT_YET, NOT_YET, NOT_YET, NOT_YET]
    );
    assert!(text_of(&one(lab.notes.seen(Kind::Check))).contains(GOED_LINE));
    let failed = model == Model::Fails;
    assert_eq!(
        check_error(&lab, PAST_FILE).as_deref(),
        failed.then_some(DOWN)
    );
    assert_eq!(lab.worker.last_error().is_some(), failed);
    assert!(checking(&lab).is_empty());
}

#[tokio::test]
async fn exact_matches_are_written_whatever_the_model_answers_fails() {
    exact_matches_are_written_whatever_the_model_answers(Model::Fails).await;
}

#[tokio::test]
async fn exact_matches_are_written_whatever_the_model_answers_judges_nothing() {
    exact_matches_are_written_whatever_the_model_answers(Model::JudgesNothing).await;
}

#[tokio::test]
async fn exact_matches_are_written_whatever_the_model_answers_answers_null() {
    exact_matches_are_written_whatever_the_model_answers(Model::AnswersNull).await;
}

// ---------------------------------------------------------------- audit: records lost

/// `state.json` went missing (or broke) after the learner pressed "Check answers": no item of
/// the file is recorded any more, and only recorded items can be checked. Nothing is asked or
/// written, the job does not crash, and a broken `state.json` is never replaced without the
/// rebuild being reported.
async fn a_check_without_records_judges_nothing(broken: bool) {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let (text, _) = past_set();
    let filled = text.replace(WENT_BLANK, WENT).replace(GOED_BLANK, GOED);
    lab.put(PAST_FILE, &filled);
    if broken {
        lab.put(STATE, BROKEN_STATE);
    }
    lab.notes.always(Kind::Check, verdicts(&[wrong_goed()]));

    lab.check(PAST_FILE).await;

    assert_eq!(lab.notes.calls(), []);
    assert_eq!(lab.text(PAST_FILE), filled);
    assert!(
        !lab.worker
            .last_error()
            .unwrap_or_default()
            .contains("could not finish a job")
    );
    assert!(checking(&lab).is_empty());
    if broken {
        assert!(lab.text(STATE) == BROKEN_STATE || lab.worker.state_rebuilt());
    }
    // Python's own outcome, pinned: `state.json` as the check found it, nothing reported.
    if broken {
        assert_eq!(lab.text(STATE), BROKEN_STATE);
    } else {
        assert!(!lab.exists(STATE));
    }
    assert!(!lab.worker.state_rebuilt());
    assert_eq!(lab.worker.last_error(), None);
}

#[tokio::test]
async fn a_check_without_records_judges_nothing_missing() {
    a_check_without_records_judges_nothing(false).await;
}

#[tokio::test]
async fn a_check_without_records_judges_nothing_broken() {
    a_check_without_records_judges_nothing(true).await;
}

/// `state.json` breaks while the model judges, so the records are rebuilt away. The job ends
/// without crashing, the rebuild is reported, `state.json` is valid again, and item 2 has at
/// most one verdict line.
#[tokio::test]
async fn records_lost_while_the_model_judges() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let (filled, records) = put_goed(&lab);
    {
        let root = lab.root.clone();
        lab.notes.meanwhile(Kind::Check, move || {
            put(&root, STATE, BROKEN_STATE);
        });
    }
    lab.notes.answer(Kind::Check, [verdicts(&[wrong_goed()])]);

    lab.check(PAST_FILE).await;

    assert_eq!(lab.worker.last_error(), None);
    assert_eq!(check_error(&lab, PAST_FILE), None);
    let judged = write_verdicts(&filled, &[wrong(&records[1], "goed", GO_WHY)]);
    let text = lab.text(PAST_FILE);
    assert!(text == filled || text == judged, "{text}");
    if lab.text(STATE) != BROKEN_STATE {
        assert!(lab.worker.state_rebuilt());
        lab.state(); // valid again
    }

    // Python's own outcome, pinned: the line is written, `state.json` rebuilt empty.
    assert_eq!(text, judged);
    assert_eq!(lab.text(STATE), dump_state(&NotebookState::default()));
    assert!(lab.worker.state_rebuilt());
}

// ---------------------------------------------------------------- audit: the learner, meanwhile

#[derive(Clone, Copy, PartialEq, Eq)]
enum Learner {
    Corrects,
    Clears,
    Deletes,
}

/// The learner fixes item 2, clears it, or deletes the file while the model judges "goed": that
/// verdict no longer applies, so it is neither written nor recorded, and a deleted file is never
/// brought back. A corrected answer is still checkable afterwards.
async fn an_answer_changed_while_the_model_judges_gets_no_verdict(learner: Learner) {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let (filled, records) = put_goed(&lab);
    let corrected = filled.replace(GOED, "2. Last summer we went (go) to the beach.\n");
    let changed = match learner {
        Learner::Corrects => Some(corrected.clone()),
        Learner::Clears => Some(filled.replace(GOED, GOED_BLANK)),
        Learner::Deletes => None,
    };
    {
        let (root, changed) = (lab.root.clone(), changed.clone());
        lab.notes.meanwhile(Kind::Check, move || match &changed {
            None => std::fs::remove_file(root.join(PAST_FILE)).expect("deleted"),
            Some(text) => {
                put(&root, PAST_FILE, text);
            }
        });
    }
    lab.notes.answer(Kind::Check, [verdicts(&[wrong_goed()])]);

    lab.check(PAST_FILE).await;

    match &changed {
        None => assert!(!lab.exists(PAST_FILE)),
        Some(text) => assert_eq!(&lab.text(PAST_FILE), text),
    }
    assert_eq!(lab.verdicts(PAST_FILE), [NOT_YET; 5]);
    assert!(checking(&lab).is_empty());

    if learner == Learner::Corrects {
        // "went" now: an exact match, no model needed.
        lab.check(PAST_FILE).await;

        assert_eq!(
            lab.text(PAST_FILE),
            write_verdicts(&corrected, &[right(&records[1], "went")])
        );
        assert_eq!(
            lab.verdicts(PAST_FILE),
            [NOT_YET, RIGHT, NOT_YET, NOT_YET, NOT_YET]
        );
        assert_eq!(lab.notes.seen(Kind::Check).len(), 1);
    }
}

#[tokio::test]
async fn an_answer_changed_while_the_model_judges_gets_no_verdict_corrects() {
    an_answer_changed_while_the_model_judges_gets_no_verdict(Learner::Corrects).await;
}

#[tokio::test]
async fn an_answer_changed_while_the_model_judges_gets_no_verdict_clears() {
    an_answer_changed_while_the_model_judges_gets_no_verdict(Learner::Clears).await;
}

#[tokio::test]
async fn an_answer_changed_while_the_model_judges_gets_no_verdict_deletes() {
    an_answer_changed_while_the_model_judges_gets_no_verdict(Learner::Deletes).await;
}

/// The learner fills item 4 while the first check is with the model and presses "Check
/// answers" again. The running check is no longer queued, so the second press is kept: it runs
/// after, and asks only about item 4.
#[tokio::test]
async fn a_check_pressed_again_while_it_runs_runs_once_more() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let (filled, records) = put_goed(&lab);
    let snapshots: Arc<Mutex<Vec<HashSet<RelPath>>>> = Arc::default();
    {
        let (worker, root, snapshots) = (
            Arc::clone(&lab.worker),
            lab.root.clone(),
            Arc::clone(&snapshots),
        );
        lab.notes.meanwhile(Kind::Check, move || {
            let text = text_on_disk(&root.join(PAST_FILE)).replace(SEEN.0, SEEN.1);
            put(&root, PAST_FILE, &text);
            worker.enqueue_check(&root, rel(PAST_FILE));
            let now = worker.checking(&root);
            snapshots.lock().expect("the list").push(now);
        });
    }
    lab.notes.answer(
        Kind::Check,
        [verdicts(&[wrong_goed()]), verdicts(&[wrong_seen()])],
    );

    lab.check(PAST_FILE).await;

    assert_eq!(*snapshots.lock().expect("the list"), [paths(&[PAST_FILE])]);
    let (first, second) = two(lab.notes.seen(Kind::Check));
    assert!(text_of(&first).contains(GOED_LINE));
    let second = text_of(&second);
    assert!(
        second.contains("past-simple-irregular/1/4 | They ____ (see) the film twice. | saw | seen")
    );
    assert!(!second.contains(GOED_LINE));
    assert_eq!(
        lab.text(PAST_FILE),
        write_verdicts(
            &filled.replace(SEEN.0, SEEN.1),
            &[
                wrong(&records[1], "goed", GO_WHY),
                wrong(&records[3], "seen", SEE_WHY)
            ]
        )
    );
    assert_eq!(
        lab.verdicts(PAST_FILE),
        [NOT_YET, WRONG, NOT_YET, WRONG, NOT_YET]
    );
    assert!(checking(&lab).is_empty());
}

// ---------------------------------------------------------------- audit: shutdown in the middle

#[tokio::test]
async fn shutdown_during_the_check_call_leaves_the_folder_as_it_was() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let (filled, _) = put_goed(&lab);
    let state = lab.text(STATE);
    let still_writing = lab.notes.hold(Kind::Check);
    lab.notes.answer(Kind::Check, [verdicts(&[wrong_goed()])]);

    lab.worker.enqueue_check(&lab.root, rel(PAST_FILE));
    within(still_writing.asked()).await;
    lab.shut_down().await; // NotebookService::close()

    assert_eq!(lab.text(PAST_FILE), filled);
    assert_eq!(lab.text(STATE), state);
}

/// The model has answered: its verdicts are written and recorded even if the api shuts down
/// meanwhile, as the Notes pass's results are, before the worker lets go of the folder. Never a
/// verdict line that `state.json` does not record.
#[tokio::test]
async fn shutdown_while_a_check_writes_its_verdicts_writes_them_whole() {
    let labs = Labs::new();
    let held = HoldsAfter::guarded_write_of(PAST_FILE);
    let lab = labs.make_with("folder", &with_stores(held.stores()));
    let (filled, records) = put_goed(&lab);
    lab.notes.answer(Kind::Check, [verdicts(&[wrong_goed()])]);

    lab.worker.enqueue_check(&lab.root, rel(PAST_FILE));
    within(held.reached()).await; // the verdict line is in the file; state.json is next
    lab.stop.cancel(); // NotebookService::close()
    held.release(); // a write that goes on past the stop may finish now
    within(lab.take_task())
        .await
        .expect("run() ends without a panic");

    assert_eq!(
        lab.text(PAST_FILE),
        write_verdicts(&filled, &[wrong(&records[1], "goed", GO_WHY)])
    );
    assert_eq!(
        lab.verdicts(PAST_FILE),
        [NOT_YET, WRONG, NOT_YET, NOT_YET, NOT_YET]
    );
}

// ---------------------------------------------------------------- audit: what the file view reads

/// The learner presses "Check answers", then switches Settings to another folder holding a copy
/// of the file before the check runs. The check belongs to the folder it was asked in: the new
/// folder's file view shows no check and no error, and nothing is written there.
#[tokio::test]
async fn a_check_stays_with_the_folder_it_was_asked_in() {
    let labs = Labs::new();
    let lab = labs.make("old");
    let (filled, records) = put_goed(&lab);
    let new = labs.root("new");
    let copies: Vec<(&str, String)> = [PAST_FILE, STATE]
        .into_iter()
        .map(|path| (path, lab.text(path)))
        .collect();
    for (path, text) in &copies {
        put(&new, path, text);
    }
    lab.notes.answer(
        Kind::Check,
        [
            Answer::from(unavailable(DOWN)),
            Answer::from(verdicts(&[wrong_goed()])),
        ],
    );
    lab.gate.opened(ENV); // a conversation holds the check back while Settings changes

    lab.worker.enqueue_check(&lab.root, rel(PAST_FILE));
    within(lab.gate.waiting()).await;

    assert_eq!(checking(&lab), paths(&[PAST_FILE]));
    assert!(lab.worker.checking(&new).is_empty());

    lab.gate.closed(ENV);
    lab.drain().await;

    assert_eq!(check_error(&lab, PAST_FILE).as_deref(), Some(DOWN));
    assert_eq!(lab.worker.check_error(&new, &rel(PAST_FILE)), None);

    lab.check(PAST_FILE).await;

    assert_eq!(
        lab.text(PAST_FILE),
        write_verdicts(&filled, &[wrong(&records[1], "goed", GO_WHY)])
    );
    assert_eq!(
        lab.verdicts(PAST_FILE),
        [NOT_YET, WRONG, NOT_YET, NOT_YET, NOT_YET]
    );
    for (path, text) in &copies {
        assert_eq!(&text_on_disk(&new.join(path)), text);
    }
}

#[derive(Clone, Copy)]
enum Refused {
    Read,
    Written,
}

/// What the local folder says when it refuses the file (Python's `Refusing`).
fn refusal(refused: Refused) -> FolderError {
    let (doing, reason) = match refused {
        Refused::Read => ("read", READ_REFUSED),
        Refused::Written => ("written", WRITE_REFUSED),
    };
    FolderError::Unavailable {
        message: format!("The learning folder could not be {doing}: {reason}."),
        reason: reason.to_owned(),
    }
}

/// A folder that refuses to read `path` (a drive that went away) or to write it (a folder made
/// read-only), as the local folder reports it.
fn refusing(path: &'static str, refused: Refused) -> StoreMaker {
    Arc::new(move |root: &Path| {
        let store: Arc<dyn FolderStore> = Arc::new(FailingStore::when(root, move |call| {
            let hit = match refused {
                Refused::Read => call.is_read_of(path),
                Refused::Written => call.is_guarded_write_of(path),
            };
            hit.then(|| refusal(refused))
        }));
        store
    })
}

/// The exercise file cannot be read (a drive that went away) or written (a folder made
/// read-only) when the check runs. That is a failed check like a provider error: the file view
/// must show why ("Could not check: <reason>"), not a check that ended with nothing.
async fn a_folder_that_refuses_the_file_is_a_failed_check(refused: Refused) {
    let labs = Labs::new();
    let lab = labs.make_with("folder", &with_stores(refusing(PAST_FILE, refused)));
    let (filled, _) = put_goed(&lab);
    lab.notes.answer(Kind::Check, [verdicts(&[wrong_goed()])]);

    lab.check(PAST_FILE).await;

    let error = check_error(&lab, PAST_FILE).expect("a failed check");
    let reason = match refused {
        Refused::Read => READ_REFUSED,
        Refused::Written => WRITE_REFUSED,
    };
    assert!(error.contains(reason), "{error}");
    assert_eq!(
        lab.worker.last_error(),
        Some(not_checked(PAST_FILE, &error))
    );
    assert!(checking(&lab).is_empty());
    assert_eq!(lab.text(PAST_FILE), filled);
    assert_eq!(lab.verdicts(PAST_FILE), [NOT_YET; 5]);
    // Python's own message, pinned: the folder's error as it is.
    assert_eq!(error, refusal(refused).to_string());
}

#[tokio::test]
async fn a_folder_that_refuses_the_file_is_a_failed_check_read() {
    a_folder_that_refuses_the_file_is_a_failed_check(Refused::Read).await;
}

#[tokio::test]
async fn a_folder_that_refuses_the_file_is_a_failed_check_written() {
    a_folder_that_refuses_the_file_is_a_failed_check(Refused::Written).await;
}

/// On the provider the Notes task uses (not the environment's): its key never reaches the file
/// view, `last_error` or the log, and the reason fits on one line of the view.
async fn check_error_holds_no_key_and_stays_one_short_line(said: &str, starts: &str) {
    let logs = Logs::default();
    capture_into(&logs, async {
        let labs = Labs::new();
        let lab = labs.make_with("folder", &cloud_notes());
        put_goed(&lab);
        lab.notes.answer(Kind::Check, [unavailable(said)]);

        lab.check(PAST_FILE).await;

        let error = check_error(&lab, PAST_FILE).expect("a failed check");
        assert!(error.starts_with(starts), "{error}");
        assert!(error.chars().count() <= ERROR_MAX);
        assert!(!error.contains('\n'));
        let last = lab.worker.last_error().expect("the status");
        assert!(last.starts_with(&format!("Answers in {PAST_FILE} could not be checked: ")));
        for shown in [&error, &last] {
            assert!(!shown.contains(&cloud_key()), "{shown}");
        }
        assert!(!logged_anywhere(&logs, &cloud_key()));
    })
    .await;
}

#[tokio::test]
async fn check_error_holds_no_key_and_stays_one_short_line_with_the_key() {
    check_error_holds_no_key_and_stays_one_short_line(
        &format!(
            "The provider refused the request: invalid x-api-key {}",
            cloud_key()
        ),
        "The provider refused the request: invalid x-api-key [API key]",
    )
    .await;
}

#[tokio::test]
async fn check_error_holds_no_key_and_stays_one_short_line_long_on_several_lines() {
    check_error_holds_no_key_and_stays_one_short_line(
        &format!(
            "{} was refused.\n\nDetails:\n{}",
            cloud_key(),
            "overloaded ".repeat(100)
        ),
        "[API key] was refused. Details: overloaded overloaded",
    )
    .await;
}

// ---------------------------------------------------------------- pinned from Python: messages

/// `(check_error, last_error)` after a check whose model fails with `said`, on `lab`.
async fn failure_of(lab: &Lab, said: &str) -> (Option<String>, Option<String>) {
    put_goed(lab);
    lab.notes.answer(Kind::Check, [unavailable(said)]);
    lab.check(PAST_FILE).await;
    (check_error(lab, PAST_FILE), lab.worker.last_error())
}

/// The first `count` code points of `text`.
fn first_chars(text: &str, count: usize) -> String {
    text.chars().take(count).collect()
}

/// Python's `_safe`: 300 code points are kept; past that, 299 and "…". The cut comes after the
/// key is redacted and the message put on one line.
#[tokio::test]
async fn provider_errors_are_cut_to_300_characters_as_python_cuts_them() {
    let labs = Labs::new();

    let exactly = "x".repeat(ERROR_MAX);
    let (error, last) = failure_of(&labs.make("x300"), &exactly).await;
    assert_eq!(error.as_deref(), Some(exactly.as_str()));
    assert_eq!(last, Some(not_checked(PAST_FILE, &exactly)));

    let (error, last) = failure_of(&labs.make("x301"), &"x".repeat(ERROR_MAX + 1)).await;
    let cut = format!("{}…", "x".repeat(ERROR_MAX - 1));
    assert_eq!(error.as_deref(), Some(cut.as_str()));
    assert_eq!(
        last,
        Some(format!(
            "Answers in {PAST_FILE} could not be checked: {cut}."
        ))
    );

    // Code points, not bytes.
    let (error, _) = failure_of(&labs.make("n301"), &"ñ".repeat(ERROR_MAX + 1)).await;
    assert_eq!(error, Some(format!("{}…", "ñ".repeat(ERROR_MAX - 1))));

    let said = format!(
        "{} was refused.\n\nDetails:\n{}",
        cloud_key(),
        "overloaded ".repeat(100)
    );
    let (error, _) = failure_of(&labs.make_with("long", &cloud_notes()), &said).await;
    let one_line = format!(
        "[API key] was refused. Details: {}",
        ["overloaded"; 100].join(" ")
    );
    assert_eq!(
        error,
        Some(format!("{}…", first_chars(&one_line, ERROR_MAX - 1)))
    );
}

/// Python redacts the key of the provider the task runs on only from 8 characters, every time
/// it appears: a shorter one (a placeholder such as "ollama") would blank out ordinary words.
#[tokio::test]
async fn a_key_is_redacted_from_8_characters() {
    let labs = Labs::new();
    for (id, key, said, kept) in [
        (
            "seven",
            "fake123",
            "invalid key fake123",
            "invalid key fake123",
        ),
        (
            "eight",
            "fake1234",
            "invalid key fake1234 and fake1234",
            "invalid key [API key] and [API key]",
        ),
    ] {
        let lab = labs.make(id);
        let registered = provider(
            id,
            id,
            ProviderKind::Anthropic,
            "https://api.anthropic.com",
            key,
        );
        lab.saved
            .put(Some(settings_with(vec![registered], id, NOTES_MODEL)));

        let (error, last) = failure_of(&lab, said).await;

        assert_eq!(error.as_deref(), Some(kept), "{id}");
        assert_eq!(last, Some(not_checked(PAST_FILE, kept)), "{id}");
        assert!(lab.events.contains("wait", id));
    }
}

/// `sentence()`: whatever full stops and spaces the reason ends in, the status ends in exactly
/// one; the file view and the log keep the reason as it is.
#[tokio::test]
async fn the_status_ends_in_one_full_stop_and_the_log_keeps_the_reason() {
    let logs = Logs::default();
    capture_into(&logs, async {
        let labs = Labs::new();
        let (error, last) = failure_of(&labs.make("dots"), "Overloaded ... . ").await;

        assert_eq!(error.as_deref(), Some("Overloaded ... ."));
        assert_eq!(
            last.as_deref(),
            Some("Answers in exercises/past-simple-irregular.md could not be checked: Overloaded.")
        );
        assert_eq!(
            logs.warnings(),
            [warned(
                "Answers in exercises/past-simple-irregular.md could not be checked: Overloaded ... ."
            )]
        );
    })
    .await;
}

/// A check that works warns nothing; one that fails logs one warning from the worker, with the
/// file and the reason.
#[tokio::test]
async fn a_check_warns_only_when_it_fails() {
    let logs = Logs::default();
    capture_into(&logs, async {
        let labs = Labs::new();
        let quiet = labs.make("quiet");
        put_goed(&quiet);
        quiet.notes.answer(Kind::Check, [verdicts(&[wrong_goed()])]);

        quiet.check(PAST_FILE).await;

        assert!(quiet.text(PAST_FILE).contains(&goed_judged()));
        assert!(logs.warnings().is_empty(), "{:?}", logs.warnings());

        failure_of(&labs.make("down"), DOWN).await;

        assert_eq!(
            logs.warnings(),
            [warned(&format!(
                "Answers in {PAST_FILE} could not be checked: {DOWN}"
            ))]
        );
    })
    .await;
}

/// `_write_step`: a folder error is the check's failure as `str(error)` puts it, on one line
/// and cut at 300 code points, with no "…" (unlike a provider's message).
#[tokio::test]
async fn a_folder_error_is_one_line_cut_at_300_characters() {
    let message = format!(
        "The learning folder could not be read:\n{}",
        "a\tlong   reason ".repeat(40)
    );
    let refused = message.clone();
    let stores: StoreMaker = Arc::new(move |root: &Path| {
        let refused = refused.clone();
        let store: Arc<dyn FolderStore> = Arc::new(FailingStore::when(root, move |call| {
            call.is_read_of(PAST_FILE)
                .then(|| FolderError::Unavailable {
                    message: refused.clone(),
                    reason: "long".to_owned(),
                })
        }));
        store
    });
    let labs = Labs::new();
    let lab = labs.make_with("folder", &with_stores(stores));
    put_goed(&lab);

    lab.check(PAST_FILE).await;

    let one_line = message.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut = first_chars(&one_line, ERROR_MAX);
    assert!(cut.ends_with("a long re"), "{cut}");
    assert_eq!(check_error(&lab, PAST_FILE), Some(cut.clone()));
    assert_eq!(
        lab.worker.last_error(),
        Some(format!(
            "Answers in {PAST_FILE} could not be checked: {cut}."
        ))
    );
    assert_eq!(lab.notes.calls(), []);
}

/// `_write_step` wraps the check's read of `state.json`: a folder that refuses it is a failed
/// check, before any model is asked.
#[tokio::test]
async fn a_state_json_the_folder_cannot_read_is_a_failed_check() {
    let stores: StoreMaker = Arc::new(|root: &Path| {
        let store: Arc<dyn FolderStore> = Arc::new(FailingStore::when(root, |call| {
            call.is_read_of(STATE).then(|| refusal(Refused::Read))
        }));
        store
    });
    let labs = Labs::new();
    let lab = labs.make_with("folder", &with_stores(stores));
    let (filled, _) = put_goed(&lab);
    lab.notes.always(Kind::Check, verdicts(&[wrong_goed()]));

    lab.check(PAST_FILE).await;

    assert_eq!(
        check_error(&lab, PAST_FILE),
        Some(refusal(Refused::Read).to_string())
    );
    assert_eq!(lab.notes.calls(), []);
    assert_eq!(lab.text(PAST_FILE), filled);
}

/// `_write_step` wraps `_apply_verdicts`, `state.json`'s write included: refused there, the check
/// fails with that error, and the verdict lines already written stay in the file unrecorded, as
/// in Python.
#[tokio::test]
async fn verdicts_whose_state_json_is_refused_are_a_failed_check() {
    let stores: StoreMaker = Arc::new(|root: &Path| {
        let store: Arc<dyn FolderStore> = Arc::new(FailingStore::when(root, |call| {
            let writes_state = matches!(
                call,
                notebook_support::Call::Write(path)
                    | notebook_support::Call::WriteIfUnchanged(path, _)
                    if path.as_str() == STATE
            );
            writes_state.then(|| refusal(Refused::Written))
        }));
        store
    });
    let labs = Labs::new();
    let lab = labs.make_with("folder", &with_stores(stores));
    let (text, records) = past_set();
    let filled = text.replace(WENT_BLANK, WENT).replace(GOED_BLANK, GOED);
    lab.put(PAST_FILE, &filled);
    lab.put(STATE, &state_json(vec![past_created()], records.clone()));
    lab.notes.answer(Kind::Check, [verdicts(&[wrong_goed()])]);

    lab.check(PAST_FILE).await;

    let refused = refusal(Refused::Written).to_string();
    assert_eq!(check_error(&lab, PAST_FILE), Some(refused.clone()));
    assert_eq!(
        lab.worker.last_error(),
        Some(not_checked(PAST_FILE, &refused))
    );
    assert_eq!(
        lab.text(PAST_FILE),
        write_verdicts(
            &filled,
            &[
                right(&records[0], "went"),
                wrong(&records[1], "goed", GO_WHY)
            ]
        )
    );
    assert_eq!(lab.verdicts(PAST_FILE), [NOT_YET; 5]);
}

/// The learner's editor (or a sync tool) saves the file again right before every guarded write
/// of it: the verdicts are left out, and that is no failure of the check. The one warning is the
/// verdict helper's.
#[tokio::test]
async fn a_file_the_learner_keeps_saving_gets_no_verdict_and_no_error() {
    let logs = Logs::default();
    capture_into(&logs, async {
        let labs = Labs::new();
        let root = labs.root("folder");
        let store = Arc::new(RecordingStore::new(&root));
        {
            let file = root.join(PAST_FILE);
            store.set_before(move |call| {
                if call.is_guarded_write_of(PAST_FILE) {
                    let saved = text_on_disk(&file) + "\n";
                    std::fs::write(&file, saved).expect("saved again");
                }
            });
        }
        let stores: StoreMaker = {
            let store = Arc::clone(&store);
            Arc::new(move |_: &Path| {
                let store: Arc<dyn FolderStore> = store.clone();
                store
            })
        };
        let lab = labs.make_with("folder", &with_stores(stores));
        let (filled, _) = put_goed(&lab);
        let state = lab.text(STATE);
        lab.notes.answer(Kind::Check, [verdicts(&[wrong_goed()])]);

        lab.check(PAST_FILE).await;

        assert_eq!(lab.text(PAST_FILE), filled + "\n\n"); // saved before each of two tries
        assert_eq!(lab.text(STATE), state);
        assert_eq!(check_error(&lab, PAST_FILE), None);
        assert_eq!(lab.worker.last_error(), None);
        assert_eq!(
            logs.warnings(),
            [Line {
                level: "WARN".to_owned(),
                target: "vt_api::services::exercise_checks".to_owned(),
                text: format!(
                    "{PAST_FILE} kept changing while its verdicts were written; left alone"
                ),
            }]
        );
    })
    .await;
}

// ---------------------------------------------------------------- pinned from Python: the loop

/// A job that fails outside the check's own steps (here the LLM settings cannot be read) is the
/// loop's failure: an ERROR, `last_error` says so, the file gets nothing (not even its exact
/// matches) and no `check_error`, and the next job runs. A later check that works leaves that
/// `last_error` as it is.
#[tokio::test]
async fn a_check_that_cannot_finish_does_not_stop_the_next() {
    let logs = Logs::default();
    capture_into(&logs, async {
        let labs = Labs::new();
        let lab = labs.make("folder");
        let (text, records) = past_set();
        let filled = text.replace(WENT_BLANK, WENT).replace(GOED_BLANK, GOED);
        lab.put(PAST_FILE, &filled);
        lab.put(STATE, &state_json(vec![past_created()], records.clone()));
        lab.saved.fail(true);
        lab.notes.answer(Kind::Check, [verdicts(&[wrong_goed()])]);

        lab.check(PAST_FILE).await;

        let failed = format!(
            "The note-taker could not finish a job: {}.",
            StorageError::Closed
        );
        assert_eq!(lab.worker.last_error(), Some(failed.clone()));
        assert_eq!(check_error(&lab, PAST_FILE), None);
        assert_eq!(lab.text(PAST_FILE), filled);
        assert_eq!(lab.verdicts(PAST_FILE), [NOT_YET; 5]);
        assert!(checking(&lab).is_empty());
        assert_eq!(lab.notes.calls(), []);
        let warnings = logs.warnings();
        let line = one(warnings);
        assert_eq!(
            (line.level.as_str(), line.target.as_str()),
            ("ERROR", TARGET)
        );
        assert!(
            line.text
                .starts_with("The note-taker could not finish a job"),
            "{}",
            line.text
        );

        lab.saved.fail(false);
        lab.check(PAST_FILE).await;

        assert_eq!(
            lab.verdicts(PAST_FILE),
            [RIGHT, WRONG, NOT_YET, NOT_YET, NOT_YET]
        );
        assert_eq!(lab.worker.last_error(), Some(failed));
        assert!(!lab.has_stopped());
    })
    .await;
}

/// Output budgets go only to the Anthropic protocol: the environment's Ollama Cloud gets none.
#[tokio::test]
async fn a_check_on_the_environments_ollama_provider_sends_no_output_budget() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    put_goed(&lab);
    lab.notes.answer(Kind::Check, [verdicts(&[wrong_goed()])]);

    lab.check(PAST_FILE).await;

    assert_eq!(lab.notes.budgets(), [(Kind::Check, None)]);
    assert_eq!(
        lab.events.all(),
        [
            ("wait".to_owned(), ENV.to_owned()),
            ("call".to_owned(), NOTES_MODEL.to_owned())
        ]
    );
}

// ---------------------------------------------------------------- the plan's waits, on a paused clock

/// "Moving the task to another provider ends the wait": while the Notes provider is busy, the
/// check waits on it for `SETTINGS_RECHECK` at a time, reading Settings again before each wait;
/// once Notes moves, the next wait is on the new provider, which is free.
#[tokio::test(start_paused = true)]
async fn moving_notes_to_another_provider_ends_a_checks_wait() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let (filled, records) = put_goed(&lab);
    lab.notes.answer(Kind::Check, [verdicts(&[wrong_goed()])]);
    lab.gate.opened(ENV);

    lab.worker.enqueue_check(&lab.root, rel(PAST_FILE));
    within(lab.gate.waiting()).await;
    tokio::time::sleep(SETTINGS_RECHECK * 3 + SETTINGS_RECHECK / 2).await;

    assert_eq!(lab.notes.calls(), []);
    assert_eq!(checking(&lab), paths(&[PAST_FILE]));

    // The learner moves Notes in Settings (PUT /v1/llm/tasks/notes).
    lab.saved.put(Some(settings(CLOUD, NOTES_MODEL)));
    lab.drain().await;

    let waits = lab.gate.waits();
    let providers: Vec<&str> = waits.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(providers, [ENV, ENV, ENV, ENV, CLOUD]);
    for pair in waits.windows(2) {
        let gap = pair[1].1 - pair[0].1;
        assert!(
            gap >= SETTINGS_RECHECK && gap < SETTINGS_RECHECK + TICK,
            "{gap:?}"
        );
    }
    let call = lab.events.index("call", NOTES_MODEL).expect("a call");
    assert_eq!(
        lab.events.all()[call - 1],
        ("wait".to_owned(), CLOUD.to_owned())
    );
    assert!(lab.gate.is_busy(ENV));
    assert_eq!(
        lab.text(PAST_FILE),
        write_verdicts(&filled, &[wrong(&records[1], "goed", GO_WHY)])
    );
}

/// "`run` stops at once when `stop` fires and drops the job in progress. It then waits up to
/// `WRITES_GRACE` for the tracked writes": writes still held at the grace's end are left
/// running, and finish once they can.
#[tokio::test(start_paused = true)]
async fn stopping_waits_writes_grace_for_answered_writes_and_leaves_them_running() {
    let labs = Labs::new();
    let held = HoldsAfter::guarded_write_of(PAST_FILE);
    let lab = labs.make_with("folder", &with_stores(held.stores()));
    let (filled, records) = put_goed(&lab);
    lab.notes.answer(Kind::Check, [verdicts(&[wrong_goed()])]);

    lab.worker.enqueue_check(&lab.root, rel(PAST_FILE));
    within(held.reached()).await;
    let stopped = Instant::now();
    lab.stop.cancel();
    within(lab.take_task())
        .await
        .expect("run() ends without a panic");
    let waited = stopped.elapsed();

    assert!(
        waited >= WRITES_GRACE && waited < WRITES_GRACE + TICK,
        "{waited:?}"
    );
    let judged = write_verdicts(&filled, &[wrong(&records[1], "goed", GO_WHY)]);
    assert_eq!(lab.text(PAST_FILE), judged); // written before the hold
    assert_eq!(lab.verdicts(PAST_FILE), [NOT_YET; 5]); // state.json is next

    held.release();
    settled(|| lab.verdicts(PAST_FILE)[1] == WRONG).await;

    assert_eq!(
        lab.verdicts(PAST_FILE),
        [NOT_YET, WRONG, NOT_YET, NOT_YET, NOT_YET]
    );
    assert_eq!(lab.text(PAST_FILE), judged);
}

/// With no model answer to write, a stop returns at once: no grace is waited, and an answer
/// that comes after it changes nothing.
#[tokio::test(start_paused = true)]
async fn stopping_while_the_model_writes_returns_at_once() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let (filled, _) = put_goed(&lab);
    let state = lab.text(STATE);
    let still_writing = lab.notes.hold(Kind::Check);
    lab.notes.answer(Kind::Check, [verdicts(&[wrong_goed()])]);

    lab.worker.enqueue_check(&lab.root, rel(PAST_FILE));
    within(still_writing.asked()).await;
    let stopped = Instant::now();
    lab.stop.cancel();
    within(lab.take_task())
        .await
        .expect("run() ends without a panic");

    assert!(stopped.elapsed() < TICK, "{:?}", stopped.elapsed());

    still_writing.release();
    tokio::time::sleep(WRITES_GRACE).await;

    assert_eq!(lab.text(PAST_FILE), filled);
    assert_eq!(lab.text(STATE), state);
}

// ---------------------------------------------------------------- audit of the implementation

/// The model names item 2 twice: its last verdict counts (`by_id`, a dict, keeps the last).
#[tokio::test]
async fn the_models_last_verdict_on_an_item_counts() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let (filled, records) = put_goed(&lab);
    let first = verdict_of("past-simple-irregular/1/2", true, "first");
    lab.notes
        .answer(Kind::Check, [verdicts(&[first, wrong_goed()])]);

    lab.check(PAST_FILE).await;

    assert_eq!(
        lab.text(PAST_FILE),
        write_verdicts(&filled, &[wrong(&records[1], "goed", GO_WHY)])
    );
    assert_eq!(
        lab.verdicts(PAST_FILE),
        [NOT_YET, WRONG, NOT_YET, NOT_YET, NOT_YET]
    );
}

/// The retry's call fails at the provider: that is the check's failure, after two calls, and
/// the exact match is written all the same.
#[tokio::test]
async fn a_provider_failure_on_the_retry_fails_the_check() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let (text, records) = past_set();
    let filled = text.replace(WENT_BLANK, WENT).replace(GOED_BLANK, GOED);
    lab.put(PAST_FILE, &filled);
    lab.put(STATE, &state_json(vec![past_created()], records.clone()));
    lab.notes.answer(
        Kind::Check,
        [Answer::from("oops"), Answer::from(unavailable(DOWN))],
    );

    lab.check(PAST_FILE).await;

    assert_eq!(lab.notes.seen(Kind::Check).len(), 2);
    assert_eq!(check_error(&lab, PAST_FILE).as_deref(), Some(DOWN));
    assert_eq!(
        lab.text(PAST_FILE),
        write_verdicts(&filled, &[right(&records[0], "went")])
    );
    assert_eq!(
        lab.verdicts(PAST_FILE),
        [RIGHT, NOT_YET, NOT_YET, NOT_YET, NOT_YET]
    );
}

/// A store whose read of `path` fails with `error`.
fn failing_read(path: &'static str, error: FolderError) -> StoreMaker {
    Arc::new(move |root: &Path| {
        let error = error.clone();
        let store: Arc<dyn FolderStore> = Arc::new(FailingStore::when(root, move |call| {
            call.is_read_of(path).then(|| error.clone())
        }));
        store
    })
}

/// `_write_step` turns a path leading out of the folder into the check's failure, as it does a
/// folder that cannot be used.
#[tokio::test]
async fn a_path_leading_outside_the_folder_is_a_failed_check() {
    let outside = format!("{PAST_FILE} leads outside the learning folder.");
    let labs = Labs::new();
    let lab = labs.make_with(
        "folder",
        &with_stores(failing_read(
            PAST_FILE,
            FolderError::Outside(outside.clone()),
        )),
    );
    put_goed(&lab);

    lab.check(PAST_FILE).await;

    assert_eq!(check_error(&lab, PAST_FILE), Some(outside.clone()));
    assert_eq!(
        lab.worker.last_error(),
        Some(not_checked(PAST_FILE, &outside))
    );
}

/// Any other folder error is no failure of the check but of the job, as an exception
/// `_write_step` lets through is in Python: "The note-taker could not finish a job: …", logged
/// as an ERROR, with no `check_error`.
#[tokio::test]
async fn another_folder_error_fails_the_job() {
    let logs = Logs::default();
    capture_into(&logs, async {
        let labs = Labs::new();
        let lab = labs.make_with(
            "folder",
            &with_stores(failing_read(PAST_FILE, FolderError::Missing(rel(PAST_FILE)))),
        );
        put_goed(&lab);

        lab.check(PAST_FILE).await;

        assert_eq!(check_error(&lab, PAST_FILE), None);
        assert_eq!(
            lab.worker.last_error().as_deref(),
            Some(
                "The note-taker could not finish a job: exercises/past-simple-irregular.md does not exist."
            )
        );
        assert!(checking(&lab).is_empty());
        let line = one(logs.warnings());
        assert_eq!((line.level.as_str(), line.target.as_str()), ("ERROR", TARGET));
        assert!(line.text.starts_with("The note-taker could not finish a job"));
    })
    .await;
}

/// A check is one job per folder and path: the same path in two folders is two checks.
#[tokio::test]
async fn the_same_path_in_two_folders_is_two_checks() {
    let labs = Labs::new();
    let lab = labs.make("one");
    put_goed(&lab);
    let other = labs.root("two");
    for path in [PAST_FILE, STATE] {
        put(&other, path, &lab.text(path));
    }
    lab.notes.always(Kind::Check, verdicts(&[wrong_goed()]));
    lab.gate.opened(ENV);

    lab.worker.enqueue_check(&lab.root, rel(PAST_FILE));
    lab.worker.enqueue_check(&other, rel(PAST_FILE));

    assert_eq!(checking(&lab), paths(&[PAST_FILE]));
    assert_eq!(lab.worker.checking(&other), paths(&[PAST_FILE]));
    lab.gate.closed(ENV);
    lab.drain().await;

    assert_eq!(lab.notes.seen(Kind::Check).len(), 2);
    assert!(lab.text(PAST_FILE).contains(&goed_judged()));
    assert!(text_on_disk(&other.join(PAST_FILE)).contains(&goed_judged()));
}

/// Stopped while a check waits for a conversation's provider: `run` returns at once, no model
/// is asked, nothing is written, and no check is left listed, even once the provider is free.
#[tokio::test(start_paused = true)]
async fn stopping_while_a_check_waits_for_its_provider_returns_at_once() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let (filled, _) = put_goed(&lab);
    let state = lab.text(STATE);
    lab.notes.answer(Kind::Check, [verdicts(&[wrong_goed()])]);
    lab.gate.opened(ENV);

    lab.worker.enqueue_check(&lab.root, rel(PAST_FILE));
    within(lab.gate.waiting()).await;
    let stopped = Instant::now();
    lab.stop.cancel();
    within(lab.take_task())
        .await
        .expect("run() ends without a panic");

    assert!(stopped.elapsed() < TICK, "{:?}", stopped.elapsed());
    assert!(checking(&lab).is_empty());
    lab.gate.closed(ENV);
    tokio::time::sleep(SETTINGS_RECHECK * 2).await;

    assert_eq!(lab.notes.calls(), []);
    assert_eq!(lab.text(PAST_FILE), filled);
    assert_eq!(lab.text(STATE), state);
}

/// Stopped while waiting for the next job: `run` returns at once, and a check queued afterwards
/// asks nobody.
#[tokio::test(start_paused = true)]
async fn stopping_an_idle_worker_returns_at_once() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let (filled, _) = put_goed(&lab);
    lab.notes.always(Kind::Check, verdicts(&[wrong_goed()]));
    tokio::task::yield_now().await;

    let stopped = Instant::now();
    lab.stop.cancel();
    within(lab.take_task())
        .await
        .expect("run() ends without a panic");

    assert!(stopped.elapsed() < TICK, "{:?}", stopped.elapsed());
    lab.worker.enqueue_check(&lab.root, rel(PAST_FILE));
    tokio::time::sleep(SETTINGS_RECHECK).await;
    assert_eq!(lab.notes.calls(), []);
    assert_eq!(lab.text(PAST_FILE), filled);
}

/// How long the log takes over the line a failed job writes.
const SLOW_LOG: Duration = Duration::from_millis(500);

/// A log writer that takes [`SLOW_LOG`] over the job-failure line, as a slow terminal or disk
/// would.
struct SlowOnJobFailure;

impl std::io::Write for SlowOnJobFailure {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let failure = b"could not finish a job";
        if bytes.windows(failure.len()).any(|window| window == failure) {
            std::thread::sleep(SLOW_LOG);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Python's `_run` calls `task_done()` in its `finally`, after the failure is logged and kept in
/// `last_error`: once `drain()` returns, a failed job is on record. On a multi-threaded runtime
/// (the api's), `drain()` must not return while the worker is still logging the failure.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_job_is_on_record_when_drain_returns() {
    support::keep_callsites_interested();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(|| SlowOnJobFailure)
        .with_ansi(false)
        .finish();
    tracing::instrument::WithSubscriber::with_subscriber(
        async {
            let labs = Labs::new();
            let lab = labs.make("folder");
            put_goed(&lab);
            lab.saved.fail(true);

            lab.check(PAST_FILE).await;

            assert_eq!(
                lab.worker.last_error(),
                Some(format!(
                    "The note-taker could not finish a job: {}.",
                    StorageError::Closed
                ))
            );
        },
        subscriber,
    )
    .await;
}
