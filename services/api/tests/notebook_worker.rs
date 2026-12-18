//! The note-taker's Notes pass and its recovery (`vt_api::services::notebook_worker`), as
//! `vt_api/services/notebook_worker.py` runs them (spec "The pipeline", "`progress.md`",
//! "Exercises", "`.tutor/state.json`", "Security and privacy").
//!
//! After a conversation the Notes pass completes its note (front matter keys), applies the
//! progress operations to `progress.md`, writes the exercise verdicts, records what the learner
//! asked for in `state.json`, then queues the other pending notes and the requests job. An
//! unusable pass (the provider failed, the answer still did not parse after its retry, the note
//! kept changing, or its front matter or prompt could not be written) counts an attempt, at most
//! `RUN_ATTEMPTS` per folder, note, provider and model in one run, and queues nothing else.
//!
//! The tests translate the Notes-pass tests of
//! `6f457fd:services/api/tests/unit/test_notebook_worker.py` that the plan gives Task 15, and the
//! five Notes-pass tests of `test_notebook_check_job.py`, keeping their names (without `test_`); a
//! parametrized test becomes one test per case. They drive the worker with
//! `notebook_support/worker.rs`: a real folder in a temporary directory, the real `LlmService` over
//! models scripted per kind of prompt, the real gate behind `ProviderWait`, a fixed clock and fixed
//! ids; Python's `PassThrough` wrappers are store doubles over the local folder (`always_saving`,
//! `edit_on_first_write`, `gone_on_first_read`, `HoldsAfter`, `unreadable_folders_named`).
//!
//! Material requests are made in Task 16 (`make_requested` stays `unimplemented!()` until then),
//! so no test here lets the requests job make one:
//! - `test_recover_queues_pending_notes_and_requests` is split: its notes half is
//!   `recover_queues_pending_notes`; the requests half is Task 16's.
//! - `test_gate_is_awaited_before_every_model_call`, `test_no_key_in_note_or_state` and
//!   `test_failures_are_logged_with_what_they_concern` keep their Notes calls; their material
//!   calls are Task 16's.
//! - `test_state_changes_made_while_the_model_runs_are_kept` adds a failed request meanwhile
//!   (which no job makes) instead of a queued one.
//! - `test_notes_pass_records_verdicts_with_its_requests_and_focus` reads `state.json` the moment
//!   the pass wrote it, then stops the worker before its requests job.
//!
//! Python's behaviours pinned here that its tests leave out, each checked by running the Python
//! worker (3.14.10) with these fakes:
//! - The completed note, `progress.md` and `state.json` of a pass, byte for byte.
//! - A note the learner keeps saving: the pass asks once, then two warnings "{path} kept changing
//!   while the note-taker wrote it; left alone" around "Notes for {path} in {root} could not be
//!   taken: {path} kept changing while its notes were written"; the note keeps
//!   `notes_attempts: 0` (its failure cannot be written either), and with two such notes the
//!   second is never passed. `progress.md` kept being saved: one such warning, and the agent's
//!   focus is not recorded.
//! - A second unusable answer is its problem as it is ("title: String should have at least 1
//!   character"); a failed pass logs "Notes for {path} in {root} could not be taken: {message}".
//! - `progress.md` broken: "progress.md could not be read (Line 3: expected ',' or ']', but got
//!   '<stream end>'); the agent left it alone.", and the warning "progress.md was left alone: …".
//! - A job failure counts no attempt: the LLM settings unreadable, or the note or `progress.md`
//!   refused by the folder ("The note-taker could not finish a job: …"), asks no model.
//! - A pass whose answer parses clears `last_error`, and the note keeps the attempts it had; a
//!   note over its attempts is not asked again and the status stays.
//! - A file of the learner's in `sessions/` is no note: skipped. A missing `state.json` is a
//!   rebuild when any other Markdown file is in `sessions/`, not a `.txt`.
//! - A note deleted while the model writes: nothing of the answer is applied, and no status.
//!
//! And the plan's rulings, which Python could not reach (it hung): a `progress.md` holding an
//! alias bomb makes the pass unusable in bounded time (a bomb of two levels more takes about as
//! long, where expanding it takes 81 times as long), before any model is asked; a note whose
//! front matter holds an uncuttable alias bomb cannot be completed, which is an unusable pass,
//! and the note is left as it was.
//!
//! `ask`'s cut of a second parse failure at 300 characters cannot be reached: every problem
//! `parse_json_answer` gives is one line of at most 280 characters.

mod notebook_support;
mod scaling_support;
mod support;
#[path = "notebook_support/worker.rs"]
mod worker;

use std::collections::HashSet;
use std::fmt::Write as _;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, FixedOffset, NaiveDate, TimeDelta, TimeZone as _};
use notebook_support::{FailingStore, put, rel};
use serde_json::{Value as Json, json};
use support::{Line, Logs, capture_into};
use vt_api::domain::llm::{ChatMessage, ProviderError, ProviderErrorReason, Role};
use vt_api::domain::notebook::exercises::{
    ExerciseItem, ExerciseSet, ExerciseVerdict, FilledItem, append_set, write_verdicts,
};
use vt_api::domain::notebook::frontmatter::{join_front_matter, set_keys, split_front_matter};
use vt_api::domain::notebook::paths::{RelPath, STATE_FILE, session_path};
use vt_api::domain::notebook::progress::{Goal, GoalStatus, PROGRESS_BODY, read_progress};
use vt_api::domain::notebook::session::{SessionRecord, render_session_note};
use vt_api::domain::notebook::state::{
    CreatedFile, ExerciseItemRecord, FailedRequest, MaterialKind, NotebookState, QueuedRequest,
    RequestSource, dump_state,
};
use vt_api::ports::StorageError;
use vt_api::ports::notebook::{FolderError, FolderStore};
use vt_api::pydatetime::PyDateTime;
use vt_api::pyyaml::Value;
use vt_api::pyyaml::emit::EmitError;
use vt_api::services::notebook::NoteTaker as _;
use vt_api::services::notebook_worker::{RUN_ATTEMPTS, WRITES_GRACE};
use vt_contracts::learner::CefrLevel;
use vt_contracts::library::Verdict;
use vt_contracts::llm::{LlmTask, TaskInput};
use vt_contracts::ws::InputSource;
use worker::{
    Answer, CLOUD, ENV, HoldsAfter, Kind, LOCAL, Lab, Labs, NOTES_MODEL, OTHER_NOTES_MODEL,
    Options, StoreMaker, TIMEOUT, always_saving, edit_on_first_write, env_key, gone_on_first_read,
    paths, settings, text_of, unavailable, unreadable_folders_named,
};

const NOTE: &str = "sessions/2026-12-01-1530.md";
const NOTE_2: &str = "sessions/2026-12-01-1805.md";
const NOTE_3: &str = "sessions/2026-12-01-2000.md";
const PROGRESS: &str = "progress.md";
const STATE: &str = STATE_FILE;

const SAID: &str = "Yesterday I goed to an interview.";
const TITLE: &str = "Practising a job interview";
const SUMMARY: &str = "Habló de una entrevista de trabajo y practicó el pasado.";
const INTERVIEW: &str = "Hold a job interview in English";
const EXPERIENCE: &str = "Talk about my work experience";
const FOCUS: &str = "Irregular past forms when telling stories.";
const PAST_LABEL: &str = "Pasado simple irregular";
const K_LABEL: &str = "Articles with countable nouns";
const K_EXAMPLE: &str = "I have car → I have a car";
const PHRASAL_REQUEST: &str = "phrasal verbs exercises";
const REQUEST: &str = "Exercises on phrasal verbs";
const DOWN: &str = "The provider failed (HTTP 503): overloaded.";
const NO_JSON: &str = "The answer has no JSON object.";
/// `"---\ngoals: [unclosed\n---\n\nMy own notes.\n"`: YAML that does not parse.
const BROKEN_PROGRESS: &str = "---\ngoals: [unclosed\n---\n\nMy own notes.\n";
const BROKEN_REASON: &str = "Line 3: expected ',' or ']', but got '<stream end>'";
/// Where the worker logs.
const TARGET: &str = "vt_api::services::notebook_worker";
const MODEL_LABEL: &str = "Ollama · gemma";

const NOT_YET: Option<Verdict> = None;
const RIGHT: Option<Verdict> = Some(Verdict::Right);
const WRONG: Option<Verdict> = Some(Verdict::Wrong);

/// How long a pass that must not hang may take.
const SECOND: Duration = Duration::from_secs(1);

// ---------------------------------------------------------------- times

fn buenos_aires() -> FixedOffset {
    FixedOffset::west_opt(3 * 3600).expect("an offset")
}

fn at(month: u32, day: u32, hour: u32, minute: u32, second: u32) -> DateTime<FixedOffset> {
    buenos_aires()
        .with_ymd_and_hms(2026, month, day, hour, minute, second)
        .single()
        .expect("a time")
}

fn started() -> DateTime<FixedOffset> {
    at(12, 1, 15, 30, 12)
}

fn started_2() -> DateTime<FixedOffset> {
    at(12, 1, 18, 5, 0)
}

fn started_3() -> DateTime<FixedOffset> {
    at(12, 1, 20, 0, 0)
}

/// Three done notes that share the mistake key `k`.
fn k_sessions() -> [DateTime<FixedOffset>; 3] {
    [
        at(11, 20, 10, 0, 0),
        at(11, 22, 10, 0, 0),
        at(11, 24, 10, 0, 0),
    ]
}

fn earlier() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, 25).expect("a date")
}

/// Python's `datetime.isoformat()` of a time with whole seconds.
fn isoformat(at: DateTime<FixedOffset>) -> String {
    at.format("%Y-%m-%dT%H:%M:%S%:z").to_string()
}

/// `session_path(started, set())`, as text.
fn note_of(started: DateTime<FixedOffset>) -> String {
    session_path(started, &HashSet::new()).to_string()
}

// ---------------------------------------------------------------- the folder's files

fn text(value: &str) -> Value {
    Value::Str(value.to_owned())
}

fn pair(key: &str, value: Value) -> (String, Value) {
    (key.to_owned(), value)
}

/// A JSON value as the YAML value it reads as.
fn yaml(value: &Json) -> Value {
    match value {
        Json::Null => Value::Null,
        Json::Bool(flag) => Value::Bool(*flag),
        Json::Number(number) => Value::Int(number.to_string()),
        Json::String(string) => text(string),
        Json::Array(items) => Value::Seq(Arc::new(items.iter().map(yaml).collect())),
        Json::Object(fields) => Value::Map(Arc::new(
            fields
                .iter()
                .map(|(key, value)| (text(key), yaml(value)))
                .collect(),
        )),
    }
}

/// A YAML value as JSON, to compare with Python's `dict`s: dates and other scalars as text.
fn json_of(value: &Value) -> Json {
    match value {
        Value::Null => Json::Null,
        Value::Bool(flag) => json!(flag),
        Value::Int(digits) => digits
            .parse::<i64>()
            .map_or_else(|_| json!(digits), |number| json!(number)),
        Value::Str(string) => json!(string),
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

/// `_pending_note`: the note a conversation leaves, `notes: pending`.
fn pending_note(started: DateTime<FixedOffset>) -> String {
    let mut record = SessionRecord::new(started, CefrLevel::B1, MODEL_LABEL.to_owned());
    record.learner("t1", SAID, InputSource::Text);
    record.tutor("t1", "That sounds exciting! How did it go?", false);
    render_session_note(&record, started + TimeDelta::minutes(20))
}

fn k_mistake() -> Json {
    json!({"key": "k", "label": K_LABEL, "examples": [K_EXAMPLE]})
}

/// `_done_note`: a note an earlier pass completed.
fn done_note(started: DateTime<FixedOffset>, mistakes: &[Json]) -> String {
    let meta = vec![
        pair("type", text("session")),
        pair("started", text(&isoformat(started))),
        pair("ended", text(&isoformat(started + TimeDelta::minutes(20)))),
        pair("level", text("B1")),
        pair("conversation_model", text(MODEL_LABEL)),
        pair("notes", text("done")),
        pair("notes_attempts", Value::Int("0".to_owned())),
        pair("notes_error", Value::Null),
        pair("title", text("An earlier conversation")),
        pair("summary", text("Practicó artículos.")),
        pair("topic", text("shopping")),
        pair(
            "mistakes",
            Value::Seq(Arc::new(mistakes.iter().map(yaml).collect())),
        ),
    ];
    join_front_matter(&meta, "\n## Conversation\n\n**You:** I have car.\n\n").expect("a note")
}

/// `_progress_file`: goals, no focus, no advice, and the api's body.
fn progress_file(goals: &[Value]) -> String {
    let meta = vec![
        pair("type", text("progress")),
        pair("goals", Value::Seq(Arc::new(goals.to_vec()))),
        pair("focus", Value::Null),
        pair("advice", Value::Seq(Arc::new(Vec::new()))),
    ];
    join_front_matter(&meta, PROGRESS_BODY).expect("a progress file")
}

/// `{"id": "g1", "title": INTERVIEW, "status": "active", "since": EARLIER}`.
fn interview_goal() -> Value {
    Value::Map(Arc::new(vec![
        (text("id"), text("g1")),
        (text("title"), text(INTERVIEW)),
        (text("status"), text("active")),
        (text("since"), Value::Date(earlier())),
    ]))
}

fn state_json(state: &NotebookState) -> String {
    dump_state(state)
}

/// `_notes(**fields)`: a valid Notes answer; `fields` replace the defaults.
fn notes(fields: &Json) -> String {
    let mut answer = json!({
        "title": TITLE,
        "summary": SUMMARY,
        "topic": "Job interview",
        "mistakes": [],
        "vocabulary": [],
        "progress": {},
        "verdicts": [],
        "requests": [],
    });
    if let (Some(answer), Some(fields)) = (answer.as_object_mut(), fields.as_object()) {
        for (key, value) in fields {
            answer.insert(key.clone(), value.clone());
        }
    }
    answer.to_string()
}

/// `_notes()`.
fn plain_notes() -> String {
    notes(&json!({}))
}

/// The note's front matter, as JSON (`lab.meta(path)`).
fn meta(lab: &Lab, path: &str) -> Json {
    let text = lab.text(path);
    let (meta, _) = split_front_matter(&text).unwrap_or_else(|error| panic!("{path}: {error}"));
    Json::Object(
        meta.iter()
            .map(|(key, value)| (key.clone(), json_of(value)))
            .collect(),
    )
}

/// `(notes, notes_attempts, notes_error)` of a note.
fn status(lab: &Lab, path: &str) -> (Json, Json, Json) {
    let meta = meta(lab, path);
    (
        meta["notes"].clone(),
        meta["notes_attempts"].clone(),
        meta["notes_error"].clone(),
    )
}

fn pending(attempts: i64, error: Option<&str>) -> (Json, Json, Json) {
    (json!("pending"), json!(attempts), json!(error))
}

fn done(attempts: i64) -> (Json, Json, Json) {
    (json!("done"), json!(attempts), Json::Null)
}

/// The front matter's body (`split_front_matter(text)[1]`).
fn body_of(text: &str) -> String {
    split_front_matter(text)
        .unwrap_or_else(|error| panic!("{error}"))
        .1
        .to_owned()
}

/// `sentence(f"Notes for {path} could not be taken: {message}")`.
fn not_taken(path: &str, message: &str) -> String {
    format!(
        "Notes for {path} could not be taken: {}.",
        message.trim_end_matches(['.', ' '])
    )
}

/// The warning a failed pass logs: `Notes for {path} in {root} could not be taken: {message}`.
fn not_taken_warning(lab: &Lab, path: &str, message: &str) -> Line {
    warned(&format!(
        "Notes for {path} in {} could not be taken: {message}",
        lab.root.display()
    ))
}

fn warned(text: &str) -> Line {
    Line {
        level: "WARN".to_owned(),
        target: TARGET.to_owned(),
        text: text.to_owned(),
    }
}

fn job_failed(error: &str) -> String {
    format!(
        "The note-taker could not finish a job: {}.",
        error.trim_end_matches(['.', ' '])
    )
}

fn with_stores(stores: StoreMaker) -> Options {
    Options {
        stores,
        ..Options::default()
    }
}

/// `async with asyncio.timeout(TIMEOUT_S): await future`.
async fn within<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(TIMEOUT, future)
        .await
        .unwrap_or_else(|_| panic!("done within {TIMEOUT:?}"))
}

/// Waits until `done()`, for at most a second (`_settled`).
async fn settled(done: impl Fn() -> bool) {
    let step = Duration::from_millis(10);
    let mut waited = Duration::ZERO;
    while !done() && waited < SECOND {
        tokio::time::sleep(step).await;
        waited += step;
    }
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

/// The text of a call's last message (`messages[-1].content`).
fn last_content(messages: &[ChatMessage]) -> &str {
    &messages.last().expect("a message").content
}

fn logged_anywhere(logs: &Logs, secret: &str) -> bool {
    logs.lines()
        .iter()
        .any(|line| line.text.contains(secret) || line.target.contains(secret))
}

// ---------------------------------------------------------------- exercise files

const PAST_KEY: &str = "past-simple-irregular";
const PAST_FILE: &str = "exercises/past-simple-irregular.md";
const WENT_BLANK: &str = "1. Yesterday I ____ (go) to the office.\n";
const WENT: &str = "1. Yesterday I went (go) to the office.\n";
const GOED_BLANK: &str = "2. Last summer we ____ (go) to the beach.\n";
const GOED: &str = "2. Last summer we goed (go) to the beach.\n";
const GO_WHY: &str = "irregular past of go";
const GOED_LINE: &str =
    "past-simple-irregular/1/2 | Last summer we ____ (go) to the beach. | went | goed";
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

/// The past simple file, every item blank, and its records.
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

/// `_past_filled`: item 1 right, item 2 wrong.
fn past_filled() -> (String, Vec<ExerciseItemRecord>) {
    let (text, records) = past_set();
    (
        text.replace(WENT_BLANK, WENT).replace(GOED_BLANK, GOED),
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

fn wrong_goed() -> Json {
    json!({"item": "past-simple-irregular/1/2", "correct": false, "explanation": GO_WHY})
}

fn wrong_wake() -> Json {
    json!({"item": "phrasal-verbs/1/2", "correct": false, "explanation": GET_WHY})
}

/// A check answer.
fn verdicts(verdicts: &[Json]) -> String {
    json!({ "verdicts": verdicts }).to_string()
}

fn goed_judged() -> String {
    format!("{GOED}   ✗ went: {GO_WHY}\n")
}

/// The past simple file with item 2 filled in wrong, its records in `state.json`.
fn put_goed(lab: &Lab) -> (String, Vec<ExerciseItemRecord>) {
    let (text, records) = past_set();
    let filled = text.replace(GOED_BLANK, GOED);
    lab.put(PAST_FILE, &filled);
    lab.put(
        STATE,
        &state_json(&NotebookState {
            created: vec![past_created()],
            items: records.clone(),
            ..NotebookState::default()
        }),
    );
    (filled, records)
}

/// `_past_filled` in the folder, with its records.
fn put_past_filled(lab: &Lab) -> (String, Vec<ExerciseItemRecord>) {
    let (filled, records) = past_filled();
    lab.put(PAST_FILE, &filled);
    lab.put(
        STATE,
        &state_json(&NotebookState {
            created: vec![past_created()],
            items: records.clone(),
            ..NotebookState::default()
        }),
    );
    (filled, records)
}

/// The verdicts `state.json` records, in order (`[item.verdict for item in state.items]`).
fn all_verdicts(lab: &Lab) -> Vec<Option<Verdict>> {
    lab.state().items.iter().map(|item| item.verdict).collect()
}

/// The texts of the requests `state.json` holds; none without a `state.json`.
fn queued(lab: &Lab) -> Vec<String> {
    if !lab.exists(STATE) {
        return Vec::new();
    }
    lab.state()
        .requests
        .iter()
        .map(|request| request.text.clone())
        .collect()
}

// ================================================================ recovery and jobs

/// Python's `test_recover_queues_pending_notes_and_requests`, its notes half: recovery queues
/// every pending note. (Its requests half makes material: Task 16's.)
#[tokio::test]
async fn recover_queues_pending_notes() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(NOTE, &pending_note(started()));
    lab.put(NOTE_2, &pending_note(started_2()));
    lab.put(STATE, &state_json(&NotebookState::default()));
    lab.notes.always(Kind::Notes, plain_notes());

    lab.worker.recover(&lab.root).await.expect("recovered");
    lab.drain().await;

    assert_eq!(meta(&lab, NOTE)["notes"], "done");
    assert_eq!(meta(&lab, NOTE_2)["notes"], "done");
    assert_eq!(lab.notes.seen(Kind::Notes).len(), 2);
    let state = lab.state();
    assert_eq!(state.requests, []);
    assert_eq!(state.failed, []);
    assert_eq!(lab.material.calls(), []);
}

#[tokio::test]
async fn recover_leaves_done_notes_alone() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let [first, ..] = k_sessions();
    let done_path = note_of(first);
    let done = done_note(first, &[k_mistake()]);
    lab.put(&done_path, &done);
    lab.put(STATE, &state_json(&NotebookState::default())); // nothing queued

    lab.worker.recover(&lab.root).await.expect("recovered");
    lab.drain().await;

    assert_eq!(lab.notes.calls(), []);
    assert_eq!(lab.material.calls(), []);
    assert_eq!(lab.text(&done_path), done);
}

#[tokio::test]
async fn a_job_that_crashes_does_not_stop_the_next() {
    let logs = Logs::default();
    capture_into(&logs, async {
        let labs = Labs::new();
        let lab = labs.make_with("folder", &with_stores(unreadable_folders_named("gone")));
        let gone = labs.root("gone");
        lab.put(NOTE, &pending_note(started()));
        lab.notes.answer(Kind::Notes, [plain_notes()]);

        lab.worker.enqueue_requests(&gone);
        lab.drain().await;

        let last = lab.worker.last_error().expect("the status");
        assert!(last.contains("Input/output error"), "{last}");
        assert!(last.ends_with("error."), "{last}");
        assert!(
            logs.lines()
                .iter()
                .any(|line| line.text.contains("could not finish a job"))
        );

        lab.worker.enqueue_requests(&gone); // it fails again...
        lab.worker.enqueue_notes(&lab.root, rel(NOTE)); // ...and the next job still runs
        lab.drain().await;

        assert_eq!(meta(&lab, NOTE)["notes"], "done");
        assert!(!lab.has_stopped());
    })
    .await;
}

// ================================================================ the Notes pass

/// The completed note, as Python writes it.
const COMPLETED_NOTE: &str = "---\ntype: session\nstarted: '2026-12-01T15:30:12-03:00'\nended: '2026-12-01T15:50:12-03:00'\nlevel: B1\nconversation_model: Ollama · gemma\nnotes: done\nnotes_attempts: 0\nnotes_error: null\ntitle: Practising a job interview\nsummary: Habló de una entrevista de trabajo y practicó el pasado.\ntopic: job-interview\nmistakes:\n- key: past-simple-irregular\n  label: Pasado simple irregular\n  examples:\n  - Yesterday I goed to an interview.\nvocabulary:\n- term: to be in charge of\n  meaning: ser responsable de\n  example: I was in charge of the budget.\nrequests: []\n---\n\n## Conversation\n\n**You:** Yesterday I goed to an interview.\n\n**Tutor:** That sounds exciting! How did it go?\n\n";
/// The `progress.md` that pass writes, as Python writes it.
const COMPLETED_PROGRESS: &str = "---\ntype: progress\ngoals:\n- id: g1\n  title: Hold a job interview in English\n  status: active\n  since: 2026-12-01\nfocus: Irregular past forms when telling stories.\nadvice: []\nupdated: '2026-12-01T16:00:00-03:00'\n---\n\nThe api keeps goals, focus and advice in the lines above; this space is yours.\n";
/// And its `state.json`.
const COMPLETED_STATE: &str = "{\n  \"version\": 1,\n  \"created\": [],\n  \"deleted\": [],\n  \"items\": [],\n  \"requests\": [],\n  \"failed\": [],\n  \"agent_focus\": \"Irregular past forms when telling stories.\",\n  \"agent_advice\": []\n}\n";

fn vocabulary() -> Json {
    json!({
        "term": "to be in charge of",
        "meaning": "ser responsable de",
        "example": "I was in charge of the budget.",
    })
}

#[tokio::test]
async fn notes_pass_completes_note_and_progress() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    assert_eq!(note_of(started()), NOTE);
    let original = pending_note(started());
    lab.put(NOTE, &original);
    lab.notes.answer(
        Kind::Notes,
        [notes(&json!({
            "mistakes": [{"key": "Past Simple Irregular", "label": PAST_LABEL, "examples": [SAID]}],
            "vocabulary": [vocabulary()],
            "progress": {"add_goals": [INTERVIEW], "focus": FOCUS},
        }))],
    );

    lab.pass_for(NOTE).await;

    let meta = meta(&lab, NOTE);
    assert_eq!(meta["notes"], "done");
    assert_eq!(meta["title"], TITLE);
    assert_eq!(meta["summary"], SUMMARY);
    assert_eq!(meta["topic"], "job-interview");
    assert_eq!(
        meta["mistakes"],
        json!([{"key": "past-simple-irregular", "label": PAST_LABEL, "examples": [SAID]}])
    );
    assert_eq!(meta["vocabulary"], json!([vocabulary()]));
    assert_eq!(meta["requests"], json!([]));
    assert_eq!(meta["notes_error"], Json::Null);
    assert_eq!(meta["notes_attempts"], 0);
    let (before, body) = split_front_matter(&original).expect("the note");
    for key in ["type", "started", "ended", "level", "conversation_model"] {
        let was = before
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| json_of(value));
        assert_eq!(Some(&meta[key]), was.as_ref(), "{key}");
    }
    assert_eq!(body_of(&lab.text(NOTE)), body); // byte for byte
    assert!(lab.text(NOTE).ends_with(body));

    let progress = read_progress(Some(&lab.text(PROGRESS))).expect("progress.md");
    assert_eq!(
        progress.goals,
        [Goal {
            id: Some("g1".to_owned()),
            title: INTERVIEW.to_owned(),
            status: GoalStatus::Active,
            since: NaiveDate::from_ymd_opt(2026, 12, 1),
            extra: Vec::new(),
        }]
    );
    assert_eq!(progress.focus.as_deref(), Some(FOCUS));
    assert_eq!(
        progress.updated.as_ref().map(PyDateTime::py_str).as_deref(),
        Some("2026-12-01 16:00:00-03:00")
    );
    assert_eq!(lab.state().agent_focus.as_deref(), Some(FOCUS));

    let messages = one(lab.notes.seen(Kind::Notes));
    assert!(last_content(&messages).contains(SAID)); // the transcript

    // Python's own files, pinned byte for byte.
    assert_eq!(lab.text(NOTE), COMPLETED_NOTE);
    assert_eq!(lab.text(PROGRESS), COMPLETED_PROGRESS);
    assert_eq!(lab.text(STATE), COMPLETED_STATE);
}

#[tokio::test]
async fn notes_pass_retries_bad_json_once() {
    let labs = Labs::new();
    let lab = labs.make("retried");
    lab.put(NOTE, &pending_note(started()));
    lab.notes
        .answer(Kind::Notes, ["oops".to_owned(), plain_notes()]);

    lab.pass_for(NOTE).await;

    let meta = meta(&lab, NOTE);
    assert_eq!(meta["notes"], "done");
    assert_eq!(meta["notes_attempts"], 0); // a retry inside one attempt is not a failed attempt
    let (first, second) = two(lab.notes.seen(Kind::Notes));
    assert_eq!(second[..first.len()], first[..]);
    assert_eq!(
        second[second.len() - 2],
        ChatMessage {
            role: Role::Assistant,
            content: "oops".to_owned()
        }
    );
    assert_eq!(second.last().expect("the retry").role, Role::User);
    assert!(last_content(&second).contains(NO_JSON.trim_end_matches('.')));

    let failing = labs.make("failing");
    failing.put(NOTE, &pending_note(started()));
    failing.notes.answer(Kind::Notes, ["oops", "still oops"]);

    failing.pass_for(NOTE).await;

    assert_eq!(status(&failing, NOTE), pending(1, Some(NO_JSON)));
    assert_eq!(failing.notes.seen(Kind::Notes).len(), 2); // one answer and its one retry
    assert!(failing.worker.last_error().is_some());
}

#[tokio::test]
async fn done_or_missing_note_is_skipped() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let [first, ..] = k_sessions();
    let done_path = note_of(first);
    let done = done_note(first, &[k_mistake()]);
    lab.put(&done_path, &done);

    lab.worker.enqueue_notes(&lab.root, rel(&done_path));
    lab.worker
        .enqueue_notes(&lab.root, rel("sessions/2026-12-09-0900.md"));
    lab.drain().await;

    assert_eq!(lab.notes.calls(), []);
    assert_eq!(lab.text(&done_path), done);
    assert_eq!(lab.worker.last_error(), None);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Meanwhile {
    Deletes,
    Breaks,
    MarksDone,
}

async fn a_note_deleted_or_broken_meanwhile_is_left_as_the_learner_left_it(learner: Meanwhile) {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let original = pending_note(started());
    lab.put(NOTE, &original);
    let broken = original.replacen("level: B1", "level: [B1", 1);
    assert_ne!(broken, original);
    {
        let (root, broken) = (lab.root.clone(), broken.clone());
        lab.notes.meanwhile(Kind::Notes, move || {
            if learner == Meanwhile::Deletes {
                std::fs::remove_file(root.join(NOTE)).expect("deleted");
            } else {
                put(&root, NOTE, &broken);
            }
        });
    }
    lab.notes
        .answer(Kind::Notes, [notes(&json!({"progress": {"focus": FOCUS}}))]);

    lab.pass_for(NOTE).await;

    if learner == Meanwhile::Deletes {
        assert!(!lab.exists(NOTE)); // never written again
    } else {
        assert_eq!(lab.text(NOTE), broken);
    }
    // Python's own outcome, pinned: nothing of the answer is applied, and no status.
    assert!(!lab.exists(PROGRESS));
    assert!(!lab.exists(STATE));
    assert_eq!(lab.worker.last_error(), None);
}

#[tokio::test]
async fn a_note_deleted_or_broken_meanwhile_is_left_as_the_learner_left_it_deletes() {
    a_note_deleted_or_broken_meanwhile_is_left_as_the_learner_left_it(Meanwhile::Deletes).await;
}

#[tokio::test]
async fn a_note_deleted_or_broken_meanwhile_is_left_as_the_learner_left_it_breaks() {
    a_note_deleted_or_broken_meanwhile_is_left_as_the_learner_left_it(Meanwhile::Breaks).await;
}

/// Two notes whose guarded writes never land (a sync tool rewriting every file it syncs, a mount
/// whose stamps never match): each pass "succeeds" yet leaves its note pending, and must not hand
/// the turn to the other note forever. Each note gets at most `RUN_ATTEMPTS` passes.
#[tokio::test]
async fn a_note_that_cannot_be_completed_is_not_passed_again_and_again() {
    let logs = Logs::default();
    capture_into(&logs, async {
        let labs = Labs::new();
        let lab = labs.make_with(
            "folder",
            &with_stores(always_saving(|path| path.parent() == rel("sessions"))),
        );
        lab.put(NOTE, &pending_note(started()));
        lab.put(NOTE_2, &pending_note(started_2()));
        lab.notes
            .answer(Kind::Notes, vec![plain_notes(); 4 * RUN_ATTEMPTS]); // then it fails

        lab.worker.enqueue_notes(&lab.root, rel(NOTE));
        lab.drain().await;

        assert_eq!(meta(&lab, NOTE)["notes"], "pending"); // never over the learner's saves
        assert_eq!(meta(&lab, NOTE_2)["notes"], "pending");
        assert!(lab.notes.calls().len() <= 2 * RUN_ATTEMPTS);

        // Python's own outcome, pinned: one pass, which fails, and nothing more is queued.
        assert_eq!(lab.notes.calls().len(), 1);
        assert_eq!(status(&lab, NOTE), pending(0, None));
        assert_eq!(status(&lab, NOTE_2), pending(0, None));
        let kept_changing = format!("{NOTE} kept changing while its notes were written");
        assert_eq!(
            lab.worker.last_error(),
            Some(not_taken(NOTE, &kept_changing))
        );
        let left_alone = warned(&format!(
            "{NOTE} kept changing while the note-taker wrote it; left alone"
        ));
        assert_eq!(
            logs.warnings(),
            [
                left_alone.clone(),
                not_taken_warning(&lab, NOTE, &kept_changing),
                left_alone,
            ]
        );
    })
    .await;
}

#[tokio::test]
async fn a_blank_title_is_never_written() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(NOTE, &pending_note(started()));
    lab.notes.answer(
        Kind::Notes,
        [notes(&json!({"title": "   "})), plain_notes()],
    );

    lab.pass_for(NOTE).await;

    let title = meta(&lab, NOTE)["title"].clone();
    assert!(
        title.as_str().is_some_and(|title| !title.trim().is_empty()),
        "{title}"
    );
}

#[tokio::test]
async fn a_mistake_listed_ten_times_is_written_once() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(NOTE, &pending_note(started()));
    let spellings = [
        "Past simple irregular",
        "past-simple-irregular",
        "PAST SIMPLE IRREGULAR",
    ];
    let same: Vec<Json> = (0..10)
        .map(|index| json!({"key": spellings[index % 3], "label": PAST_LABEL, "examples": [SAID]}))
        .collect();
    lab.notes
        .answer(Kind::Notes, [notes(&json!({ "mistakes": same }))]);

    lab.pass_for(NOTE).await;

    let mistakes = meta(&lab, NOTE)["mistakes"].clone();
    let keys: Vec<&Json> = mistakes
        .as_array()
        .expect("a list")
        .iter()
        .map(|mistake| &mistake["key"])
        .collect();
    assert_eq!(keys, [&json!(PAST_KEY)]);
}

// ================================================================ budgets and outages

#[tokio::test]
async fn failed_notes_stop_after_three_attempts_per_run() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(NOTE, &pending_note(started()));
    lab.notes.always(Kind::Notes, unavailable(DOWN));

    for _ in 0..RUN_ATTEMPTS + 2 {
        lab.worker.enqueue_notes(&lab.root, rel(NOTE));
        lab.drain().await;
    }

    assert_eq!(status(&lab, NOTE), pending(3, Some(DOWN)));
    assert_eq!(lab.notes.calls().len(), 3);
    let last = lab.worker.last_error().expect("the status");
    assert!(last.contains(DOWN.trim_end_matches('.')), "{last}");

    lab.worker.recover(&lab.root).await.expect("recovered"); // the same run: still over
    lab.drain().await;

    assert_eq!(lab.notes.calls().len(), 3);
}

#[tokio::test]
async fn a_new_notes_model_gives_a_fresh_budget() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(NOTE, &pending_note(started()));
    lab.notes.always(Kind::Notes, unavailable(DOWN));
    for _ in 0..RUN_ATTEMPTS {
        lab.worker.enqueue_notes(&lab.root, rel(NOTE));
        lab.drain().await;
    }
    assert_eq!(meta(&lab, NOTE)["notes_attempts"], 3);

    lab.saved.put(Some(settings(ENV, OTHER_NOTES_MODEL))); // the learner picks another model
    lab.other.answer(Kind::Notes, [plain_notes()]);
    lab.worker.recover(&lab.root).await.expect("recovered");
    lab.drain().await;

    assert_eq!(meta(&lab, NOTE)["notes"], "done");
    assert_eq!(lab.other.calls().len(), 1);
    assert_eq!(lab.notes.calls().len(), 3);
}

/// The Notes provider is down with two notes pending. A failed pass must not queue the other
/// pending notes: each note is tried once; the next pass that succeeds picks up the rest.
#[tokio::test]
async fn an_outage_does_not_spend_every_retry() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(NOTE, &pending_note(started()));
    lab.put(NOTE_2, &pending_note(started_2()));
    lab.notes.always(Kind::Notes, unavailable(DOWN));

    lab.worker.recover(&lab.root).await.expect("recovered");
    lab.drain().await;

    assert_eq!(lab.notes.seen(Kind::Notes).len(), 2); // one call per note, no more
    for note in [NOTE, NOTE_2] {
        assert_eq!(status(&lab, note), pending(1, Some(DOWN)), "{note}");
    }

    lab.notes.always(Kind::Notes, plain_notes()); // the provider is back
    lab.put(NOTE_3, &pending_note(started_3())); // the next conversation
    lab.pass_for(NOTE_3).await;

    for note in [NOTE, NOTE_2, NOTE_3] {
        assert_eq!(meta(&lab, note)["notes"], "done", "{note}");
    }
    assert_eq!(lab.notes.seen(Kind::Notes).len(), 5);
}

async fn a_failed_pass_leaves_a_note_deleted_or_closed_meanwhile(learner: Meanwhile) {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let original = pending_note(started());
    lab.put(NOTE, &original);
    let closed = set_keys(&original, &[pair("notes", text("done"))]).expect("closed");
    {
        let (root, closed) = (lab.root.clone(), closed.clone());
        lab.notes.meanwhile(Kind::Notes, move || {
            if learner == Meanwhile::Deletes {
                std::fs::remove_file(root.join(NOTE)).expect("deleted");
            } else {
                put(&root, NOTE, &closed);
            }
        });
    }
    lab.notes.always(Kind::Notes, unavailable(DOWN));

    lab.pass_for(NOTE).await;

    if learner == Meanwhile::Deletes {
        assert!(!lab.exists(NOTE));
    } else {
        assert_eq!(lab.text(NOTE), closed); // no notes_error, no attempt added
    }
    assert!(lab.worker.last_error().is_some()); // the failure is still reported
}

#[tokio::test]
async fn a_failed_pass_leaves_a_note_deleted_or_closed_meanwhile_deletes() {
    a_failed_pass_leaves_a_note_deleted_or_closed_meanwhile(Meanwhile::Deletes).await;
}

#[tokio::test]
async fn a_failed_pass_leaves_a_note_deleted_or_closed_meanwhile_marks_done() {
    a_failed_pass_leaves_a_note_deleted_or_closed_meanwhile(Meanwhile::MarksDone).await;
}

// ================================================================ messages and keys

#[tokio::test]
async fn notes_error_is_at_most_300_characters() {
    let long = format!(
        "The provider failed (HTTP 500): {}",
        "overloaded, ".repeat(60)
    );
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(NOTE, &pending_note(started()));
    lab.notes.always(Kind::Notes, unavailable(&long));

    lab.pass_for(NOTE).await;

    let error = meta(&lab, NOTE)["notes_error"].clone();
    let error = error.as_str().expect("a text");
    assert!(
        (1..=300).contains(&error.chars().count()),
        "{}",
        error.chars().count()
    );
    assert!(error.starts_with("The provider failed (HTTP 500): overloaded"));
}

#[tokio::test]
async fn an_error_from_a_provider_without_a_key_is_kept_as_it_was() {
    let labs = Labs::new();
    let lab = labs.make_with(
        "folder",
        &Options {
            notes_provider: LOCAL.to_owned(),
            ..Options::default()
        },
    );
    lab.put(NOTE, &pending_note(started()));
    let message = "The provider could not be reached at http://localhost:11434.";
    lab.notes.always(Kind::Notes, unavailable(message));

    lab.pass_for(NOTE).await;

    assert_eq!(meta(&lab, NOTE)["notes_error"], message); // nothing redacted, nothing mangled
}

/// Python's test, its Notes half: the key reaches neither the note nor `last_error` nor the log,
/// and the request waiting in `state.json` is left alone. (Its requests half is Task 16's.)
#[tokio::test]
async fn no_key_in_note_or_state() {
    let logs = Logs::default();
    capture_into(&logs, async {
        let leaky = format!(
            "The provider refused the request: invalid api key {}",
            env_key()
        );
        let labs = Labs::new();
        let lab = labs.make("folder");
        lab.put(NOTE, &pending_note(started()));
        let waiting = NotebookState {
            requests: vec![QueuedRequest {
                id: "api-1".to_owned(),
                text: PHRASAL_REQUEST.to_owned(),
                source: RequestSource::Api,
                attempts: 0,
                error: None,
            }],
            ..NotebookState::default()
        };
        lab.put(STATE, &state_json(&waiting));
        lab.notes.always(
            Kind::Notes,
            ProviderError {
                reason: ProviderErrorReason::BadRequest,
                message: leaky,
            },
        );

        lab.pass_for(NOTE).await;

        assert!(!lab.text(NOTE).contains(&env_key()));
        assert_ne!(meta(&lab, NOTE)["notes_error"], Json::Null);
        let last = lab.worker.last_error().expect("the status");
        assert!(!last.contains(&env_key()));
        assert_eq!(lab.text(STATE), state_json(&waiting));
        assert!(!logged_anywhere(&logs, &env_key()));
    })
    .await;
}

/// Spec, "Status and errors": the api logs every failure with the file it concerns. (Python's
/// second half, a failed request, is Task 16's.)
#[tokio::test]
async fn failures_are_logged_with_what_they_concern() {
    let logs = Logs::default();
    capture_into(&logs, async {
        let labs = Labs::new();
        let lab = labs.make("folder");
        lab.put(NOTE, &pending_note(started()));
        lab.notes.always(Kind::Notes, unavailable(DOWN));

        lab.pass_for(NOTE).await;

        assert!(
            logs.warnings_from(TARGET)
                .iter()
                .any(|line| line.text.contains(NOTE))
        );
        // Python's own line, pinned.
        assert_eq!(logs.warnings(), [not_taken_warning(&lab, NOTE, DOWN)]);
    })
    .await;
}

// ================================================================ state.json

#[tokio::test]
async fn broken_state_json_is_rebuilt_and_reported() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(NOTE, &pending_note(started()));
    lab.put(STATE, "{\"version\": 1, \"created\": [");
    lab.notes.answer(Kind::Notes, [plain_notes()]);

    lab.pass_for(NOTE).await;

    assert!(lab.worker.state_rebuilt());
    assert_eq!(meta(&lab, NOTE)["notes"], "done");
    assert_eq!(lab.state().deleted, []); // parses again; nothing counts as deleted
}

#[tokio::test]
async fn missing_state_json_is_a_rebuild_only_when_other_notes_exist() {
    let labs = Labs::new();
    let first_use = labs.make("first-use");
    first_use.put(NOTE, &pending_note(started()));
    first_use.notes.answer(Kind::Notes, [plain_notes()]);

    first_use.pass_for(NOTE).await;

    assert!(!first_use.worker.state_rebuilt());
    assert_eq!(first_use.state().created, []);

    let lost = labs.make("lost");
    let [first, ..] = k_sessions();
    lost.put(&note_of(first), &done_note(first, &[k_mistake()]));
    lost.put(NOTE, &pending_note(started()));
    lost.notes.answer(Kind::Notes, [plain_notes()]);

    lost.pass_for(NOTE).await;

    assert!(lost.worker.state_rebuilt());
    assert_eq!(lost.state().deleted, []);
}

/// The service changes `state.json` (under the shared lock) while the Notes model answers: the
/// worker re-reads it under the lock before writing it, so neither change is lost. Python's test
/// queues a request meanwhile, which the requests job then makes (Task 16); here the service
/// records a failed request, which no job touches.
#[tokio::test]
async fn state_changes_made_while_the_model_runs_are_kept() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(NOTE, &pending_note(started()));
    lab.put(STATE, &state_json(&NotebookState::default()));
    lab.notes
        .answer(Kind::Notes, [notes(&json!({"progress": {"focus": FOCUS}}))]);

    lab.worker.enqueue_notes(&lab.root, rel(NOTE));
    within(lab.notes.called()).await;
    {
        let _changing = lab.state_lock.lock().await; // as the service does
        let mut state = lab.state();
        tokio::time::sleep(Duration::from_millis(50)).await; // the pass goes on meanwhile
        state.failed.push(FailedRequest {
            id: "api-1".to_owned(),
            text: PHRASAL_REQUEST.to_owned(),
            error: DOWN.to_owned(),
        });
        lab.put(STATE, &state_json(&state));
    }
    lab.drain().await;

    let state = lab.state();
    assert_eq!(state.agent_focus.as_deref(), Some(FOCUS));
    let failed: Vec<&str> = state
        .failed
        .iter()
        .map(|failed| failed.id.as_str())
        .collect();
    assert_eq!(failed, ["api-1"]);
}

// ================================================================ the learner's edits and progress

#[tokio::test]
async fn learner_edits_survive_a_pass() {
    let edited = Arc::new(AtomicBool::new(false));
    let labs = Labs::new();
    let lab = labs.make_with(
        "folder",
        &with_stores(edit_on_first_write(
            PROGRESS,
            |text| text.replacen("status: active", "status: done", 1),
            Arc::clone(&edited),
        )),
    );
    lab.put(PROGRESS, &progress_file(&[interview_goal()]));
    lab.put(NOTE, &pending_note(started()));
    lab.notes.answer(
        Kind::Notes,
        [notes(&json!({"progress": {"add_goals": [EXPERIENCE]}}))],
    );

    lab.pass_for(NOTE).await;

    assert!(edited.load(std::sync::atomic::Ordering::SeqCst)); // written with write_if_unchanged
    let goals: Vec<(Option<String>, String, GoalStatus)> = read_progress(Some(&lab.text(PROGRESS)))
        .expect("progress.md")
        .goals
        .into_iter()
        .map(|goal| (goal.id, goal.title, goal.status))
        .collect();
    assert_eq!(
        goals,
        [
            (
                Some("g1".to_owned()),
                INTERVIEW.to_owned(),
                GoalStatus::Done
            ),
            (
                Some("g2".to_owned()),
                EXPERIENCE.to_owned(),
                GoalStatus::Active
            ),
        ]
    );
    assert_eq!(body_of(&lab.text(PROGRESS)), PROGRESS_BODY);
    assert_eq!(meta(&lab, NOTE)["notes"], "done");
}

#[tokio::test]
async fn learner_edits_to_the_note_survive_a_pass() {
    let edited = Arc::new(AtomicBool::new(false));
    let labs = Labs::new();
    let lab = labs.make_with(
        "folder",
        &with_stores(edit_on_first_write(
            NOTE,
            |text| set_keys(text, &[pair("mood", self::text("tired"))]).expect("an edit"),
            Arc::clone(&edited),
        )),
    );
    let original = pending_note(started());
    lab.put(NOTE, &original);
    lab.notes.answer(Kind::Notes, [plain_notes()]);

    lab.pass_for(NOTE).await;

    assert!(edited.load(std::sync::atomic::Ordering::SeqCst));
    let meta = meta(&lab, NOTE);
    assert_eq!(meta["mood"], "tired");
    assert_eq!(meta["notes"], "done");
    assert_eq!(meta["title"], TITLE);
    assert_eq!(body_of(&lab.text(NOTE)), body_of(&original));
}

#[tokio::test]
async fn broken_progress_is_left_alone_and_reported() {
    let logs = Logs::default();
    capture_into(&logs, async {
        let labs = Labs::new();
        let lab = labs.make("folder");
        lab.put(PROGRESS, BROKEN_PROGRESS);
        lab.put(NOTE, &pending_note(started()));
        lab.notes.answer(
            Kind::Notes,
            [notes(
                &json!({"progress": {"add_goals": [INTERVIEW], "focus": FOCUS}}),
            )],
        );

        lab.pass_for(NOTE).await;

        assert_eq!(lab.text(PROGRESS), BROKEN_PROGRESS);
        assert_eq!(meta(&lab, NOTE)["notes"], "done");
        let last = lab.worker.last_error().expect("the status");
        assert!(last.contains("progress.md"), "{last}");
        let messages = one(lab.notes.seen(Kind::Notes));
        assert!(!last_content(&messages).contains("goals: [unclosed")); // the model sees none

        // Python's own status and log, pinned.
        assert_eq!(
            last,
            format!("progress.md could not be read ({BROKEN_REASON}); the agent left it alone.")
        );
        assert_eq!(
            logs.warnings(),
            [warned(&format!(
                "progress.md was left alone: {BROKEN_REASON}"
            ))]
        );
        assert_eq!(lab.state().agent_focus, None);
    })
    .await;
}

#[tokio::test]
async fn progress_broken_meanwhile_is_left_alone_and_reported() {
    let labs = Labs::new();
    let lab = labs.make_with(
        "folder",
        &Options {
            auto: true,
            ..Options::default()
        },
    );
    lab.put(PROGRESS, &progress_file(&[interview_goal()]));
    lab.put(NOTE, &pending_note(started()));
    {
        let root = lab.root.clone();
        lab.notes.meanwhile(Kind::Notes, move || {
            put(&root, PROGRESS, BROKEN_PROGRESS);
        });
    }
    lab.notes.answer(
        Kind::Notes,
        [notes(
            &json!({"progress": {"add_goals": [EXPERIENCE], "focus": FOCUS}}),
        )],
    );

    lab.pass_for(NOTE).await;

    assert_eq!(lab.text(PROGRESS), BROKEN_PROGRESS);
    assert_eq!(meta(&lab, NOTE)["notes"], "done");
    let last = lab.worker.last_error().expect("the status");
    assert!(last.contains("progress.md"), "{last}");
    assert!(last.ends_with("left it alone."), "{last}");
    assert_eq!(lab.state().agent_focus, None); // the agent wrote nothing
    assert_eq!(lab.material.calls(), []); // no goal was added, so no goal guide
}

// ================================================================ verdicts in the pass

#[tokio::test]
async fn verdicts_written_for_filled_items() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let (filled, records) = put_past_filled(&lab);
    lab.put(NOTE, &pending_note(started()));
    lab.notes.answer(
        Kind::Notes,
        [notes(&json!({ "verdicts": [wrong_goed()] })), plain_notes()],
    );

    lab.pass_for(NOTE).await;

    let expected = write_verdicts(
        &filled,
        &[
            right(&records[0], "went"),
            wrong(&records[1], "goed", GO_WHY),
        ],
    );
    assert_eq!(lab.text(PAST_FILE), expected);
    assert!(expected.contains("1. Yesterday I went (go) to the office.\n   ✓\n"));
    assert!(expected.contains(&goed_judged()));
    assert_eq!(
        all_verdicts(&lab),
        [RIGHT, WRONG, NOT_YET, NOT_YET, NOT_YET]
    );
    let first = one(lab.notes.seen(Kind::Notes));
    assert!(last_content(&first).contains(&format!("{PAST_KEY}/1/2 |"))); // only unmatched
    assert!(!last_content(&first).contains(&format!("{PAST_KEY}/1/1 |")));

    lab.put(NOTE_2, &pending_note(started_2())); // the next conversation
    lab.pass_for(NOTE_2).await;

    let (_, second) = two(lab.notes.seen(Kind::Notes));
    assert!(!last_content(&second).contains(&format!("{PAST_KEY}/1/"))); // nothing left
    assert_eq!(lab.text(PAST_FILE), expected);
    assert_eq!(
        all_verdicts(&lab),
        [RIGHT, WRONG, NOT_YET, NOT_YET, NOT_YET]
    );
}

#[tokio::test]
async fn an_exercise_file_deleted_meanwhile_gets_no_verdicts() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    put_past_filled(&lab);
    lab.put(NOTE, &pending_note(started()));
    {
        let root = lab.root.clone();
        lab.notes.meanwhile(Kind::Notes, move || {
            std::fs::remove_file(root.join(PAST_FILE)).expect("deleted");
        });
    }
    lab.notes
        .answer(Kind::Notes, [notes(&json!({ "verdicts": [wrong_goed()] }))]);

    lab.pass_for(NOTE).await;

    assert!(!lab.exists(PAST_FILE));
    let state = lab.state();
    assert_eq!(state.items, []);
    assert_eq!(state.created, []);
    assert_eq!(state.deleted, [past_created()]);
}

#[tokio::test]
async fn an_exercise_file_gone_between_listing_and_reading_is_skipped() {
    let labs = Labs::new();
    let lab = labs.make_with("folder", &with_stores(gone_on_first_read(PAST_FILE)));
    put_past_filled(&lab);
    lab.put(NOTE, &pending_note(started()));
    lab.notes
        .answer(Kind::Notes, [notes(&json!({ "verdicts": [wrong_goed()] }))]);

    lab.pass_for(NOTE).await;

    assert_eq!(meta(&lab, NOTE)["notes"], "done");
    let messages = one(lab.notes.seen(Kind::Notes));
    assert!(!last_content(&messages).contains(&format!("{PAST_KEY}/1/"))); // gone
    assert!(!lab.exists(PAST_FILE));
    assert_eq!(lab.state().deleted, [past_created()]);
}

/// The learner fixes (or clears) their answer while the Notes model judges the old one: the old
/// verdict no longer applies, so it is neither written under the new answer nor recorded.
async fn no_verdict_for_an_answer_the_learner_changed_meanwhile(now_reads: &'static str) {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let (filled, _) = put_past_filled(&lab);
    lab.put(NOTE, &pending_note(started()));
    let changed = filled.replace(
        GOED,
        &format!("2. Last summer we {now_reads} (go) to the beach.\n"),
    );
    {
        let root = lab.root.clone();
        lab.notes.meanwhile(Kind::Notes, move || {
            put(&root, PAST_FILE, &changed);
        });
    }
    lab.notes
        .answer(Kind::Notes, [notes(&json!({ "verdicts": [wrong_goed()] }))]);

    lab.pass_for(NOTE).await;

    let text = lab.text(PAST_FILE);
    assert!(text.contains("1. Yesterday I went (go) to the office.\n   ✓\n")); // still marked
    assert!(!text.contains('✗'));
    assert_ne!(all_verdicts(&lab)[1], WRONG);
}

#[tokio::test]
async fn no_verdict_for_an_answer_the_learner_changed_meanwhile_corrected() {
    no_verdict_for_an_answer_the_learner_changed_meanwhile("went").await;
}

#[tokio::test]
async fn no_verdict_for_an_answer_the_learner_changed_meanwhile_cleared() {
    no_verdict_for_an_answer_the_learner_changed_meanwhile("____").await;
}

/// The model may judge items it was not asked about: unknown ids, an item the code already
/// matched, an item still blank. Only the items sent to it count.
#[tokio::test]
async fn verdicts_only_for_items_waiting_for_one() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    put_past_filled(&lab);
    lab.put(NOTE, &pending_note(started()));
    let stray = json!([
        {"item": "nope/1/1", "correct": false, "explanation": "?"},
        {"item": "../../x", "correct": true},
        {"item": "past-simple-irregular/1/1", "correct": false, "explanation": "the model disagrees"},
        {"item": "past-simple-irregular/1/3", "correct": true},
    ]);
    lab.notes.answer(
        Kind::Notes,
        [notes(&json!({ "verdicts": stray })), plain_notes()],
    );

    lab.pass_for(NOTE).await;

    let text = lab.text(PAST_FILE);
    assert_eq!(text.matches("   ✓\n").count(), 1); // item 1, by the code
    assert!(!text.contains('✗'));
    assert_eq!(
        all_verdicts(&lab),
        [RIGHT, NOT_YET, NOT_YET, NOT_YET, NOT_YET]
    );

    lab.put(NOTE_2, &pending_note(started_2()));
    lab.pass_for(NOTE_2).await;

    let (_, second) = two(lab.notes.seen(Kind::Notes));
    assert!(last_content(&second).contains(&format!("{PAST_KEY}/1/2 |"))); // still waiting
}

// ================================================================ the gate and shutdown

#[tokio::test]
async fn worker_waits_for_open_conversation_on_same_provider() {
    let labs = Labs::new();
    let lab = labs.make("same");
    lab.put(NOTE, &pending_note(started()));
    lab.notes.answer(Kind::Notes, [plain_notes()]);
    lab.gate.opened(ENV);

    lab.worker.enqueue_notes(&lab.root, rel(NOTE));
    let drained = {
        let worker = Arc::clone(&lab.worker);
        tokio::spawn(async move { worker.drain().await })
    };
    within(lab.gate.waiting()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert_eq!(lab.notes.calls(), []);
    assert!(!drained.is_finished());

    lab.gate.closed(ENV);
    within(drained).await.expect("drain() ends without a panic");

    assert_eq!(lab.notes.calls().len(), 1);
    assert_eq!(meta(&lab, NOTE)["notes"], "done");

    let elsewhere = labs.make_with(
        "elsewhere",
        &Options {
            notes_provider: CLOUD.to_owned(),
            ..Options::default()
        },
    );
    elsewhere.put(NOTE, &pending_note(started()));
    elsewhere.notes.answer(Kind::Notes, [plain_notes()]);
    elsewhere.gate.opened(ENV);

    elsewhere.pass_for(NOTE).await; // at once, while the conversation is still open

    assert!(elsewhere.gate.is_busy(ENV));
    assert_eq!(meta(&elsewhere, NOTE)["notes"], "done");
    assert!(elsewhere.events.contains("wait", CLOUD));
}

/// Python's test, its Notes calls: the answer and its retry each wait for the Notes provider
/// first. (Its material calls are Task 16's.)
#[tokio::test]
async fn gate_is_awaited_before_every_model_call() {
    let labs = Labs::new();
    let lab = labs.make_with(
        "folder",
        &Options {
            notes_provider: CLOUD.to_owned(),
            ..Options::default()
        },
    );
    lab.put(NOTE, &pending_note(started()));
    lab.notes
        .answer(Kind::Notes, ["oops".to_owned(), plain_notes()]);

    lab.pass_for(NOTE).await;

    let events = lab.events.all();
    let calls: Vec<usize> = events
        .iter()
        .enumerate()
        .filter(|(_, (what, _))| what == "call")
        .map(|(index, _)| index)
        .collect();
    let called: Vec<&str> = calls
        .iter()
        .map(|&index| events[index].1.as_str())
        .collect();
    assert_eq!(called, [NOTES_MODEL, NOTES_MODEL]);
    for index in calls {
        assert!(index > 0);
        assert_eq!(events[index - 1], ("wait".to_owned(), CLOUD.to_owned()));
    }
    assert_eq!(meta(&lab, NOTE)["notes"], "done");
}

/// Spec: "The learner keeps control: moving Notes or Material to another provider in Settings
/// removes the wait." A Notes job already waiting for the conversation's provider goes ahead on
/// the provider the learner moved Notes to.
#[tokio::test]
async fn moving_notes_to_another_provider_ends_the_wait() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(NOTE, &pending_note(started()));
    lab.notes.answer(Kind::Notes, [plain_notes()]);
    lab.gate.opened(ENV);

    lab.worker.enqueue_notes(&lab.root, rel(NOTE));
    within(lab.gate.waiting()).await;
    // The learner moves Notes in Settings (PUT /v1/llm/tasks/notes).
    lab.llm
        .assign_task(
            LlmTask::Notes,
            &TaskInput {
                provider_id: Some(CLOUD.to_owned()),
                model: Some(NOTES_MODEL.to_owned()),
                same_as_conversation: false,
            },
        )
        .await
        .expect("Notes moved");
    let moved = lab
        .llm
        .task_model(LlmTask::Notes)
        .await
        .expect("the settings");
    assert_eq!(moved.task.provider_id, CLOUD);
    let drained = tokio::time::timeout(Duration::from_secs(2), lab.worker.drain()).await;
    lab.gate.closed(ENV); // lets a worker still waiting go, whatever happened
    drained.expect("the wait ended within 2 s");

    assert_eq!(meta(&lab, NOTE)["notes"], "done");
    assert!(!lab.gate.is_busy(ENV));
    assert!(lab.events.contains("wait", CLOUD));
}

#[tokio::test]
async fn shutdown_during_the_notes_call_leaves_every_file_as_it_was() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let original = pending_note(started());
    lab.put(NOTE, &original);
    let still_writing = lab.notes.hold(Kind::Notes);
    lab.notes.answer(
        Kind::Notes,
        [notes(
            &json!({"progress": {"focus": FOCUS}, "requests": [PHRASAL_REQUEST]}),
        )],
    );

    lab.worker.enqueue_notes(&lab.root, rel(NOTE));
    within(still_writing.asked()).await;
    lab.shut_down().await; // NotebookService::close()

    assert_eq!(lab.text(NOTE), original); // still pending: the next start takes it again
    assert!(!lab.exists(PROGRESS));
    assert!(!lab.exists(STATE));
}

/// Once the note says `notes: done`, nothing will ever read its requests again: they must be in
/// `state.json` by then (or the note must stay pending). Same for the focus the agent wrote.
/// On a paused clock: Python's test waits out the five seconds of `WRITES_GRACE`.
#[tokio::test(start_paused = true)]
async fn shutdown_while_a_pass_writes_its_results_loses_no_request() {
    let labs = Labs::new();
    let held = HoldsAfter::guarded_write_of(PROGRESS);
    let lab = labs.make_with("folder", &with_stores(held.stores()));
    lab.put(NOTE, &pending_note(started()));
    lab.notes.answer(
        Kind::Notes,
        [notes(
            &json!({"progress": {"focus": FOCUS}, "requests": [PHRASAL_REQUEST]}),
        )],
    );

    lab.worker.enqueue_notes(&lab.root, rel(NOTE));
    within(lab.notes.called()).await;
    within(held.reached()).await;
    let stopped = tokio::time::Instant::now();
    lab.stop.cancel(); // NotebookService::close()
    within(lab.take_task())
        .await
        .expect("run() ends without a panic");
    assert!(stopped.elapsed() >= WRITES_GRACE);
    held.release(); // a write that goes on past the stop may finish now

    settled(|| queued(&lab).contains(&PHRASAL_REQUEST.to_owned())).await;

    if meta(&lab, NOTE)["notes"] == "done" {
        assert_eq!(queued(&lab), [PHRASAL_REQUEST]);
    }
    if read_progress(Some(&lab.text(PROGRESS)))
        .expect("progress.md")
        .focus
        .as_deref()
        == Some(FOCUS)
    {
        assert!(lab.exists(STATE));
        assert_eq!(lab.state().agent_focus.as_deref(), Some(FOCUS));
    }
    // Python's own outcome, pinned: the whole answer is written.
    assert_eq!(meta(&lab, NOTE)["notes"], "done");
    assert_eq!(queued(&lab), [PHRASAL_REQUEST]);
    assert_eq!(lab.state().agent_focus.as_deref(), Some(FOCUS));
}

// ================================================================ with check jobs

#[derive(Clone, Copy, PartialEq, Eq)]
enum Order {
    CheckThenNotes,
    NotesThenCheck,
}

/// Both judge item 2, one after the other: the second finds it judged. The Notes model names it
/// even when it is not asked about it.
async fn check_and_notes_pass_never_duplicate_a_verdict(order: Order) {
    let labs = Labs::new();
    let lab = labs.make("folder");
    put_goed(&lab);
    lab.put(NOTE, &pending_note(started()));
    lab.notes.always(Kind::Check, verdicts(&[wrong_goed()]));
    lab.notes
        .always(Kind::Notes, notes(&json!({ "verdicts": [wrong_goed()] })));

    if order == Order::CheckThenNotes {
        lab.worker.enqueue_check(&lab.root, rel(PAST_FILE));
        lab.worker.enqueue_notes(&lab.root, rel(NOTE));
    } else {
        // The learner presses "Check answers" while the Notes model writes.
        let (worker, root) = (Arc::clone(&lab.worker), lab.root.clone());
        lab.notes.meanwhile(Kind::Notes, move || {
            worker.enqueue_check(&root, rel(PAST_FILE));
        });
        lab.worker.enqueue_notes(&lab.root, rel(NOTE));
    }
    lab.drain().await;

    let text = lab.text(PAST_FILE);
    assert_eq!(text.matches('✗').count(), 1);
    assert!(text.contains(&format!("{}{SOLUTION}", goed_judged())));
    assert_eq!(
        lab.verdicts(PAST_FILE),
        [NOT_YET, WRONG, NOT_YET, NOT_YET, NOT_YET]
    );
    assert_eq!(meta(&lab, NOTE)["notes"], "done");
    let asked = lab.notes.seen(Kind::Check).len()
        + lab
            .notes
            .seen(Kind::Notes)
            .iter()
            .filter(|messages| text_of(messages).contains(GOED_LINE))
            .count();
    assert_eq!(asked, 1); // the second did not ask about it again
    assert_eq!(lab.worker.checking(&lab.root), HashSet::new());
}

#[tokio::test]
async fn check_and_notes_pass_never_duplicate_a_verdict_check_then_notes() {
    check_and_notes_pass_never_duplicate_a_verdict(Order::CheckThenNotes).await;
}

#[tokio::test]
async fn check_and_notes_pass_never_duplicate_a_verdict_notes_then_check() {
    check_and_notes_pass_never_duplicate_a_verdict(Order::NotesThenCheck).await;
}

/// `test_notebook_check_job.py`'s second half of
/// `test_a_verdict_line_already_under_an_item_counts_as_judged`: `state.json` still waits for
/// item 2, but the line under it is a verdict the learner wrote: the Notes pass does not judge it
/// again.
#[tokio::test]
async fn a_verdict_line_already_under_an_item_counts_as_judged_by_the_notes_pass() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let (text, records) = past_set();
    let by_hand = text.replace(GOED_BLANK, &format!("{GOED}   ✗ went: I knew it\n"));
    lab.put(PAST_FILE, &by_hand);
    lab.put(
        STATE,
        &state_json(&NotebookState {
            created: vec![past_created()],
            items: records,
            ..NotebookState::default()
        }),
    );
    lab.put(NOTE, &pending_note(started()));
    lab.notes.always(Kind::Check, verdicts(&[wrong_goed()]));
    lab.notes
        .always(Kind::Notes, notes(&json!({ "verdicts": [wrong_goed()] })));

    lab.pass_for(NOTE).await;

    let messages = one(lab.notes.seen(Kind::Notes));
    assert!(!text_of(&messages).contains(GOED_LINE));
    assert_eq!(lab.text(PAST_FILE), by_hand);
    assert_eq!(meta(&lab, NOTE)["notes"], "done");
}

/// A regression test after the verdict helpers moved to `exercise_checks`: the Notes pass judges
/// the filled items of every exercise file, exact matches by the code and the rest by the
/// model, and records them.
#[tokio::test]
async fn notes_pass_still_judges_filled_items() {
    let labs = Labs::new();
    let lab = labs.make("folder");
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
        &state_json(&NotebookState {
            created: vec![past_created(), created(PHRASAL_FILE, PHRASAL_KEY)],
            items,
            ..NotebookState::default()
        }),
    );
    lab.put(NOTE, &pending_note(started()));
    lab.notes.answer(
        Kind::Notes,
        [notes(&json!({ "verdicts": [wrong_goed(), wrong_wake()] }))],
    );

    lab.pass_for(NOTE).await;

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
    assert_eq!(
        lab.text(PHRASAL_FILE),
        write_verdicts(
            &phrasal,
            &[
                right(&phrasal_records[0], "turn"),
                wrong(&phrasal_records[1], "wake", GET_WHY)
            ]
        )
    );
    assert_eq!(
        lab.verdicts(PAST_FILE),
        [RIGHT, WRONG, NOT_YET, NOT_YET, NOT_YET]
    );
    assert_eq!(
        lab.verdicts(PHRASAL_FILE),
        [RIGHT, WRONG, NOT_YET, NOT_YET, NOT_YET]
    );
    assert_eq!(meta(&lab, NOTE)["notes"], "done");
    let asked = text_of(&one(lab.notes.seen(Kind::Notes)));
    assert!(asked.contains(GOED_LINE));
    assert!(asked.contains("phrasal-verbs/1/2 | I ____ up at seven every day. | get | wake"));
    assert!(!asked.contains(&format!("{PAST_KEY}/1/1 |"))); // matched by the code
    assert!(!asked.contains(&format!("{PHRASAL_KEY}/1/1 |")));
    assert_eq!(lab.notes.seen(Kind::Check), Vec::<Vec<ChatMessage>>::new());
}

/// After the move to `exercise_checks`, the Notes pass still records its verdicts in the same
/// `state.json` update as the requests it heard and the focus it wrote: none of them lost.
/// Python lets the requests job fail on the request afterwards; here `state.json` is read the
/// moment the pass wrote it, and the worker is stopped before its requests job (Task 16's).
#[tokio::test]
async fn notes_pass_records_verdicts_with_its_requests_and_focus() {
    let labs = Labs::new();
    let held = HoldsAfter::writes_of(STATE);
    let lab = labs.make_with("folder", &with_stores(held.stores()));
    put_goed(&lab);
    lab.put(NOTE, &pending_note(started()));
    lab.notes.answer(
        Kind::Notes,
        [notes(&json!({
            "verdicts": [wrong_goed()],
            "requests": [REQUEST],
            "progress": {"focus": FOCUS},
        }))],
    );

    lab.worker.enqueue_notes(&lab.root, rel(NOTE));
    within(held.reached()).await; // the pass's one write of state.json is done

    let state = lab.state();
    assert_eq!(
        lab.verdicts(PAST_FILE),
        [NOT_YET, WRONG, NOT_YET, NOT_YET, NOT_YET]
    );
    let requests: Vec<&str> = state
        .requests
        .iter()
        .map(|request| request.text.as_str())
        .collect();
    assert_eq!(requests, [REQUEST]);
    assert_eq!(state.agent_focus.as_deref(), Some(FOCUS));
    assert_eq!(state.created, [past_created()]);
    assert!(lab.text(PAST_FILE).contains(&goed_judged()));

    lab.stop.cancel();
    held.release();
    within(lab.take_task())
        .await
        .expect("run() ends without a panic");
}

/// While a Notes pass runs (a job with a path too), no file is being checked; a check queued
/// meanwhile is.
#[tokio::test]
async fn checking_counts_check_jobs_only() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    put_goed(&lab);
    lab.put(NOTE, &pending_note(started()));
    lab.notes.answer(Kind::Notes, [plain_notes()]);
    lab.notes.answer(Kind::Check, [verdicts(&[wrong_goed()])]);
    let snapshots: Arc<Mutex<Vec<HashSet<RelPath>>>> = Arc::default();
    {
        let (worker, root, snapshots) = (
            Arc::clone(&lab.worker),
            lab.root.clone(),
            Arc::clone(&snapshots),
        );
        lab.notes.meanwhile(Kind::Notes, move || {
            let before = worker.checking(&root);
            worker.enqueue_check(&root, rel(PAST_FILE));
            let after = worker.checking(&root);
            snapshots.lock().expect("the list").extend([before, after]);
        });
    }

    lab.pass_for(NOTE).await;

    assert_eq!(
        *snapshots.lock().expect("the list"),
        [HashSet::new(), paths(&[PAST_FILE])]
    );
    assert_eq!(lab.worker.checking(&lab.root), HashSet::new());
    assert_eq!(
        lab.verdicts(PAST_FILE),
        [NOT_YET, WRONG, NOT_YET, NOT_YET, NOT_YET]
    );
}

// ================================================================ pinned from Python

/// The worker's own guarded write: a note the learner keeps saving is never completed. The pass
/// asks once; the note's two tries, then its failure's two, each find it saved again; the
/// worker warns for each, and the note keeps `notes_attempts: 0`. The per-run budget still
/// counts: five passes ask three times.
#[tokio::test]
async fn a_note_the_learner_keeps_saving_is_left_to_the_learner() {
    let logs = Logs::default();
    capture_into(&logs, async {
        let labs = Labs::new();
        let lab = labs.make_with(
            "folder",
            &with_stores(always_saving(|path| path.as_str() == NOTE)),
        );
        let original = pending_note(started());
        lab.put(NOTE, &original);
        lab.notes.always(Kind::Notes, plain_notes());

        lab.pass_for(NOTE).await;

        assert_eq!(lab.notes.calls().len(), 1);
        assert_eq!(status(&lab, NOTE), pending(0, None));
        assert_eq!(lab.text(NOTE), original + "\n\n\n\n");
        let kept_changing = format!("{NOTE} kept changing while its notes were written");
        assert_eq!(
            lab.worker.last_error(),
            Some(not_taken(NOTE, &kept_changing))
        );
        let left_alone = warned(&format!(
            "{NOTE} kept changing while the note-taker wrote it; left alone"
        ));
        assert_eq!(
            logs.warnings(),
            [
                left_alone.clone(),
                not_taken_warning(&lab, NOTE, &kept_changing),
                left_alone,
            ]
        );

        for _ in 0..4 {
            lab.pass_for(NOTE).await;
        }
        assert_eq!(lab.notes.calls().len(), RUN_ATTEMPTS);
    })
    .await;
}

/// `progress.md` saved again before every guarded write: it is left alone with the worker's
/// warning, the note is completed all the same, and the agent's focus is not recorded.
#[tokio::test]
async fn progress_the_learner_keeps_saving_is_left_alone() {
    let logs = Logs::default();
    capture_into(&logs, async {
        let labs = Labs::new();
        let lab = labs.make_with(
            "folder",
            &with_stores(always_saving(|path| path.as_str() == PROGRESS)),
        );
        let progress = progress_file(&[interview_goal()]);
        lab.put(PROGRESS, &progress);
        lab.put(NOTE, &pending_note(started()));
        lab.notes.answer(
            Kind::Notes,
            [notes(
                &json!({"progress": {"add_goals": [EXPERIENCE], "focus": FOCUS}}),
            )],
        );

        lab.pass_for(NOTE).await;

        assert_eq!(status(&lab, NOTE), done(0));
        assert_eq!(lab.text(PROGRESS), progress + "\n\n");
        assert_eq!(lab.state().agent_focus, None);
        assert_eq!(lab.worker.last_error(), None);
        assert_eq!(
            logs.warnings(),
            [warned(
                "progress.md kept changing while the note-taker wrote it; left alone"
            )]
        );
    })
    .await;
}

/// The retry's answer does not parse either: its problem, as `parse_json_answer` words it, is
/// the note's error, the status and the log's reason.
#[tokio::test]
async fn a_second_unusable_notes_answer_is_kept_as_its_problem() {
    let problem = "title: String should have at least 1 character";
    let logs = Logs::default();
    capture_into(&logs, async {
        let labs = Labs::new();
        let lab = labs.make("folder");
        lab.put(NOTE, &pending_note(started()));
        lab.notes.answer(
            Kind::Notes,
            ["oops".to_owned(), notes(&json!({"title": "   "}))],
        );

        lab.pass_for(NOTE).await;

        assert_eq!(status(&lab, NOTE), pending(1, Some(problem)));
        assert_eq!(lab.worker.last_error(), Some(not_taken(NOTE, problem)));
        assert_eq!(logs.warnings(), [not_taken_warning(&lab, NOTE, problem)]);
    })
    .await;
}

/// A pass whose answer parses clears the status a failed one left; the note keeps the attempt
/// that failure wrote.
#[tokio::test]
async fn a_pass_that_works_clears_the_status_and_keeps_the_attempts() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(NOTE, &pending_note(started()));
    lab.notes.answer(
        Kind::Notes,
        [Answer::from(unavailable(DOWN)), Answer::from(plain_notes())],
    );

    lab.pass_for(NOTE).await;

    assert_eq!(lab.worker.last_error(), Some(not_taken(NOTE, DOWN)));

    lab.pass_for(NOTE).await;

    assert_eq!(lab.worker.last_error(), None);
    assert_eq!(status(&lab, NOTE), done(1));
}

/// Over its attempts, a note is not asked about again, and the status stays the last failure's.
#[tokio::test]
async fn a_note_over_its_attempts_asks_nobody_and_keeps_the_status() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(NOTE, &pending_note(started()));
    lab.notes.always(Kind::Notes, unavailable(DOWN));
    for _ in 0..RUN_ATTEMPTS {
        lab.pass_for(NOTE).await;
    }
    let before = lab.worker.last_error();
    lab.notes.always(Kind::Notes, plain_notes());

    lab.pass_for(NOTE).await;

    assert_eq!(lab.notes.calls().len(), RUN_ATTEMPTS);
    assert_eq!(lab.worker.last_error(), before);
    assert_eq!(status(&lab, NOTE), pending(3, Some(DOWN)));
}

/// A file of the learner's in `sessions/` is no session note: its job asks nobody and writes
/// nothing.
#[tokio::test]
async fn a_file_in_sessions_that_is_no_note_is_skipped() {
    let own = "sessions/my-own-list.md";
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(own, "Words I like.\n");
    lab.notes.always(Kind::Notes, plain_notes());

    lab.pass_for(own).await;

    assert_eq!(lab.notes.calls(), []);
    assert_eq!(lab.text(own), "Words I like.\n");
    assert_eq!(lab.worker.last_error(), None);
}

/// `_current_state`: a missing `state.json` is a rebuild when `sessions/` lists another file
/// (a Markdown file of the learner's counts), not when it holds only what the store does not
/// list.
#[tokio::test]
async fn a_missing_state_json_counts_any_other_markdown_in_sessions() {
    let labs = Labs::new();
    for (name, other, rebuilt) in [
        ("markdown", "sessions/my-own-list.md", true),
        ("text", "sessions/notes.txt", false),
    ] {
        let lab = labs.make(name);
        lab.put(other, "Words.\n");
        lab.put(NOTE, &pending_note(started()));
        lab.notes.answer(Kind::Notes, [plain_notes()]);

        lab.pass_for(NOTE).await;

        assert_eq!(lab.worker.state_rebuilt(), rebuilt, "{other}");
        assert_eq!(meta(&lab, NOTE)["notes"], "done");
    }
}

/// A job that fails outside the pass's own steps is no unusable pass: the LLM settings cannot be
/// read. No model is asked, no attempt is counted or written, and once the settings read again
/// the note is completed.
#[tokio::test]
async fn a_notes_job_without_its_settings_counts_no_attempt() {
    let logs = Logs::default();
    capture_into(&logs, async {
        let labs = Labs::new();
        let lab = labs.make("folder");
        let original = pending_note(started());
        lab.put(NOTE, &original);
        lab.saved.fail(true);
        lab.notes.always(Kind::Notes, plain_notes());

        for _ in 0..=RUN_ATTEMPTS {
            lab.pass_for(NOTE).await;
        }

        assert_eq!(
            lab.worker.last_error(),
            Some(job_failed(&StorageError::Closed.to_string()))
        );
        assert_eq!(lab.text(NOTE), original);
        assert_eq!(lab.notes.calls(), []);
        let errors = logs.warnings();
        assert_eq!(errors.len(), RUN_ATTEMPTS + 1);
        for line in errors {
            assert_eq!(
                (line.level.as_str(), line.target.as_str()),
                ("ERROR", TARGET)
            );
            assert!(
                line.text
                    .starts_with("The note-taker could not finish a job")
            );
        }

        lab.saved.fail(false);
        lab.pass_for(NOTE).await;

        assert_eq!(status(&lab, NOTE), done(0));
        assert_eq!(lab.worker.last_error(), None);
    })
    .await;
}

/// The folder refuses to read the note, or `progress.md`: a job failure, as Python lets
/// `FolderUnavailableError` through those reads. No model is asked, and the note is unchanged.
#[tokio::test]
async fn a_folder_refusing_the_notes_pass_a_read_fails_the_job() {
    let refusal = FolderError::Unavailable {
        message: "The learning folder could not be read: Input/output error.".to_owned(),
        reason: "Input/output error".to_owned(),
    };
    let labs = Labs::new();
    for refused in [NOTE, PROGRESS] {
        let error = refusal.clone();
        let stores: StoreMaker = Arc::new(move |root: &std::path::Path| {
            let error = error.clone();
            let store: Arc<dyn FolderStore> = Arc::new(FailingStore::when(root, move |call| {
                call.is_read_of(refused).then(|| error.clone())
            }));
            store
        });
        let lab = labs.make_with(
            refused.replace(['/', '.'], "-").as_str(),
            &with_stores(stores),
        );
        let original = pending_note(started());
        lab.put(NOTE, &original);
        lab.notes.always(Kind::Notes, plain_notes());

        lab.pass_for(NOTE).await;

        assert_eq!(
            lab.worker.last_error(),
            Some(job_failed(&refusal.to_string())),
            "{refused}"
        );
        assert_eq!(lab.notes.calls(), [], "{refused}");
        assert_eq!(lab.text(NOTE), original, "{refused}");
    }
}

// ================================================================ the plan's rulings

/// `levels` anchored lists (at most 26), each of nine aliases of the one before: 9^levels
/// strings once expanded.
fn alias_bomb_lines(levels: u8) -> String {
    let names: Vec<char> = (b'a'..b'a' + levels).map(char::from).collect();
    let mut lines = format!("{0}: &{0} [{1}]\n", names[0], ["lol"; 9].join(", "));
    for pair in names.windows(2) {
        let aliases = vec![format!("*{}", pair[0]); 9].join(", ");
        let _ = writeln!(lines, "{0}: &{0} [{aliases}]", pair[1]);
    }
    lines
}

/// Seven levels and nine, both past the node limit: a pass over either takes about as long, as
/// writing stops at the limit; expanded, nine levels take 81 times as long.
const BOMB_LEVELS: (usize, usize) = (7, 9);

fn levels_of(levels: usize) -> u8 {
    u8::try_from(levels).expect("a few levels")
}

/// Python's prompt dump expanded the alias bomb until memory ran out (ruling): here the Notes
/// prompt cannot be written, which is an unusable pass, in bounded time and before any model is
/// asked. `progress.md` is left as it is.
#[tokio::test]
async fn a_notes_pass_on_an_alias_bomb_progress_is_unusable_in_bounded_time() {
    let labs = Labs::new();
    let mut made = 0;
    scaling_support::assert_grows_at_most_async(
        "a pass over the bomb",
        BOMB_LEVELS,
        scaling_support::BOUNDED,
        |levels| {
            made += 1;
            let lab = labs.make(&format!("folder-{made}"));
            let progress = format!(
                "---\ngoals: []\n{}---\n",
                alias_bomb_lines(levels_of(levels))
            );
            lab.put(PROGRESS, &progress);
            lab.put(NOTE, &pending_note(started()));
            lab.notes.always(Kind::Notes, plain_notes());
            async move {
                let begun = std::time::Instant::now();
                lab.pass_for(NOTE).await;
                let took = begun.elapsed();

                assert_eq!(lab.notes.calls(), []);
                let message = EmitError::TooLarge.to_string();
                assert_eq!(status(&lab, NOTE), pending(1, Some(&message)));
                assert_eq!(lab.worker.last_error(), Some(not_taken(NOTE, &message)));
                assert_eq!(lab.text(PROGRESS), progress);
                took
            }
        },
    )
    .await;
}

/// The note's front matter holds an alias bomb no key line can be cut from: `set_keys` cannot
/// write it (Python hung), which is an unusable pass (ruling). Its failure cannot be written
/// either, so the note is left as it was; the passes take bounded time, and the run's budget
/// still counts.
#[tokio::test]
async fn a_note_whose_front_matter_cannot_be_written_is_an_unusable_pass() {
    let labs = Labs::new();
    let mut made = 0;
    scaling_support::assert_grows_at_most_async(
        "the passes over the bomb",
        BOMB_LEVELS,
        scaling_support::BOUNDED,
        |levels| {
            made += 1;
            let lab = labs.make(&format!("folder-{made}"));
            let original = pending_note(started()).replacen(
                "\n---\n",
                &format!("\n{}---\n", alias_bomb_lines(levels_of(levels))),
                1,
            );
            lab.put(NOTE, &original);
            lab.notes.always(Kind::Notes, plain_notes());
            async move {
                let begun = std::time::Instant::now();
                for _ in 0..=RUN_ATTEMPTS {
                    lab.pass_for(NOTE).await;
                }
                let took = begun.elapsed();

                assert_eq!(lab.notes.calls().len(), RUN_ATTEMPTS);
                assert_eq!(lab.text(NOTE), original);
                assert_eq!(
                    lab.worker.last_error(),
                    Some(not_taken(
                        NOTE,
                        "The front matter cannot be written: the YAML would be too large"
                    ))
                );
                assert!(!lab.exists(PROGRESS));
                assert!(!lab.exists(STATE));
                took
            }
        },
    )
    .await;
}

// ================================================================ audit of the implementation

/// `_mistakes` and `_requests_of`, checked against the Python worker (3.14.10): the same key in
/// three spellings is one mistake, in the place it first came, with the first label, its
/// examples once each in the order seen and at most five; a topic of no letters is
/// "conversation"; each request is put on one line (Python's white space: U+3000, U+2028,
/// U+2029), cut to 500 code points and only then stripped, and a blank one is dropped. The note
/// and `state.json` (read the moment the pass wrote it, before the requests job, Task 16's)
/// hold the same requests, with fresh ids.
#[tokio::test]
async fn the_pass_merges_mistakes_and_trims_requests_as_python_does() {
    let labs = Labs::new();
    let held = HoldsAfter::writes_of(STATE);
    let lab = labs.make_with("folder", &with_stores(held.stores()));
    lab.put(NOTE, &pending_note(started()));
    let mistakes = json!([
        {"key": "Past simple irregular", "label": "First label", "examples": ["e1", "e2", "e1"]},
        {"key": "Articles", "label": "Artículos", "examples": ["a1"]},
        {"key": "PAST SIMPLE IRREGULAR", "label": "Second label",
         "examples": ["e2", "e3", "e4", "e5", "e6"]},
        {"key": "past-simple-irregular", "label": "Third", "examples": []},
    ]);
    let requests = json!([
        "  phrasal\n\nverbs \u{3000} exercises  ",
        "   ",
        "w ".repeat(300),
        "é".repeat(600),
        "\u{2028}guide\u{2029}",
    ]);
    lab.notes.answer(
        Kind::Notes,
        [notes(&json!({
            "mistakes": mistakes,
            "requests": requests,
            "topic": "¿¿??",
        }))],
    );

    lab.worker.enqueue_notes(&lab.root, rel(NOTE));
    within(held.reached()).await;

    let meta = meta(&lab, NOTE);
    assert_eq!(
        meta["mistakes"],
        json!([
            {"key": "past-simple-irregular", "label": "First label",
             "examples": ["e1", "e2", "e3", "e4", "e5"]},
            {"key": "articles", "label": "Artículos", "examples": ["a1"]},
        ])
    );
    assert_eq!(meta["topic"], "conversation");
    let expected = [
        "phrasal verbs exercises".to_owned(),
        format!("{}w", "w ".repeat(249)),
        "é".repeat(500),
        "guide".to_owned(),
    ];
    assert_eq!(meta["requests"], json!(expected));
    let state: Vec<(String, String, RequestSource)> = lab
        .state()
        .requests
        .into_iter()
        .map(|request| (request.id, request.text, request.source))
        .collect();
    let ids = ["id-1", "id-2", "id-3", "id-4"];
    assert_eq!(
        state,
        ids.iter()
            .zip(&expected)
            .map(|(id, text)| ((*id).to_owned(), text.clone(), RequestSource::Conversation))
            .collect::<Vec<_>>()
    );

    lab.stop.cancel();
    held.release();
    within(lab.take_task())
        .await
        .expect("run() ends without a panic");
}

/// A note whose `notes_attempts` the learner (or a sync tool) set to the largest 64-bit
/// integer: its failed pass records one more, as Python writes it (an `int` has no limit), and
/// the worker goes on. Global Constraints: no overflowing arithmetic on file contents.
#[tokio::test]
async fn a_failed_pass_counts_past_the_largest_64_bit_attempts_as_python() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let note = set_keys(
        &pending_note(started()),
        &[pair(
            "notes_attempts",
            Value::Int("9223372036854775807".to_owned()),
        )],
    )
    .expect("the note");
    lab.put(NOTE, &note);
    lab.notes.always(Kind::Notes, unavailable(DOWN));

    lab.pass_for(NOTE).await;

    let attempts: Vec<String> = lab
        .text(NOTE)
        .lines()
        .filter(|line| line.starts_with("notes_attempts"))
        .map(str::to_owned)
        .collect();
    assert_eq!(attempts, ["notes_attempts: 9223372036854775808"]);
    assert_eq!(meta(&lab, NOTE)["notes_error"], DOWN);
    assert_eq!(lab.worker.last_error(), Some(not_taken(NOTE, DOWN)));
    assert!(!lab.has_stopped());
}
