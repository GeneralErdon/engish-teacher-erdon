//! The note-taker's material (`vt_api::services::notebook_worker`), as
//! `vt_api/services/notebook_worker.py` makes it (spec "Material requests and triggers",
//! "Exercises", "Guides"): what the learner asked for, always, and with Automatic material on,
//! up to two automatic items after a conversation.
//!
//! - **Requests** are made in order, each through the Material task: a plan, then exercises (a
//!   new set at the end of the key's file) or a guide (a free name, `-2` up to `-99`). A failure
//!   counts against that request only, which moves to `failed` at `MAX_REQUEST_ATTEMPTS`.
//! - **Automatic material**: first exercises for recurring mistakes whose file is missing or
//!   fully answered, then a guide per goal added in this pass, never what the learner deleted,
//!   at most `AUTO_ITEMS_PER_CONVERSATION` tries, made or failed.
//!
//! The tests translate the Task 16 tests of
//! `6f457fd:services/api/tests/unit/test_notebook_worker.py` and keep their names (without
//! `test_`); a parametrized test becomes one test per case. They also complete what Task 15 had to
//! split because no material could be made then: `recover_queues_pending_notes_and_requests`,
//! `gate_is_awaited_before_every_model_call`, `no_key_in_note_or_state`,
//! `failures_are_logged_with_what_they_concern` and
//! `state_changes_made_while_the_model_runs_are_kept`, each whole, as Python has them. They drive
//! the worker with `notebook_support/worker.rs`, as `notebook_worker.rs` does.
//!
//! `a_request_whose_folder_refuses_the_write_fails_like_any_other` makes links and read-only
//! folders, so it runs on Unix only (Windows needs a privilege for links, and keeps writing into
//! a read-only folder).
//!
//! Python's behaviours pinned here that its tests leave out, each checked by running the Python
//! worker (3.14.10) with these fakes:
//! - The exercise file a request creates, its `state.json`, and the guide a request writes, byte
//!   for byte.
//! - A requested set goes at the end of a file the learner wrote, numbered after the last
//!   `## Set N` heading (1 when there is none; 4 after sets 1 and 3), and the file is not
//!   recorded as the agent's.
//! - A plan without a key names its file from its title (`exercises/phrasal-verbs-two.md`); a key
//!   is slugified (`PHRASAL VERBS!!` is `phrasal-verbs`); a guide without a category is in
//!   `guides/general/`.
//! - A requested set for a key the sessions know is written with that key's label and examples;
//!   the plan is told the known keys and the deleted material.
//! - A goal guide's plan is asked for "A guide for the learner's new goal: {title}" with no known
//!   keys and the deleted paths; whatever its kind, a guide is written, keyed by the goal.
//! - The messages: "No free name for {base}"; "{path} was deleted or kept changing while the
//!   exercises were written"; "Material request {id} in {root} failed: {message}" with the status
//!   "A material request failed: {message}."; "Automatic material in {root} failed: {message}",
//!   with no status.
//! - A request whose `attempts` is the largest 64-bit integer fails into `failed`.
//! - A Material model that never gives a valid set costs exactly two calls per automatic try.

mod notebook_support;
mod support;
#[path = "notebook_support/worker.rs"]
mod worker;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, FixedOffset, NaiveDate, TimeDelta, TimeZone as _};
use notebook_support::rel;
use serde_json::{Value as Json, json};
use support::{Line, Logs, capture_into};
use vt_api::domain::llm::{
    ChatMessage, ProviderError, ProviderErrorReason, SavedLlmSettings, TaskAssignment,
};
use vt_api::domain::notebook::exercises::{ExerciseItem, ExerciseSet, append_set};
use vt_api::domain::notebook::frontmatter::{join_front_matter, split_front_matter};
use vt_api::domain::notebook::paths::{STATE_FILE, session_path};
use vt_api::domain::notebook::progress::{PROGRESS_BODY, read_progress};
use vt_api::domain::notebook::session::{SessionRecord, render_session_note};
use vt_api::domain::notebook::state::{
    CreatedFile, ExerciseItemRecord, MaterialKind, NotebookState, QueuedRequest, RequestSource,
    dump_state,
};
use vt_api::pyyaml::Value;
use vt_api::services::notebook::NoteTaker as _;
use vt_api::services::notebook_worker::{
    AUTO_ITEMS_PER_CONVERSATION, MATERIAL_MAX_TOKENS, MAX_REQUEST_ATTEMPTS, NOTES_MAX_TOKENS,
};
use vt_api::teacher::notebook::{exercises_messages, plan_messages};
use vt_contracts::learner::CefrLevel;
use vt_contracts::library::Verdict;
use vt_contracts::llm::{LlmTask, ProviderKind};
use vt_contracts::ws::InputSource;
use worker::{
    Answer, CLOUD, ENV, Kind, LOCAL, Lab, Labs, MATERIAL_MODEL, NATIVE_LANGUAGE, NOTES_MODEL,
    Options, StoreMaker, TIMEOUT, always_saving, cloud_key, cloud_provider, env_key,
    local_provider, profile, provider, unavailable,
};

const NOTE: &str = "sessions/2026-12-01-1530.md";
const NOTE_2: &str = "sessions/2026-12-01-1805.md";
const PROGRESS: &str = "progress.md";
const STATE: &str = STATE_FILE;
const PHRASAL_FILE: &str = "exercises/phrasal-verbs.md";
const K_FILE: &str = "exercises/k.md";

const SAID: &str = "Yesterday I goed to an interview.";
const TITLE: &str = "Practising a job interview";
const SUMMARY: &str = "Habló de una entrevista de trabajo y practicó el pasado.";
const INTERVIEW: &str = "Hold a job interview in English";
const EXPERIENCE: &str = "Talk about my work experience";
const FOCUS: &str = "Irregular past forms when telling stories.";
const K_LABEL: &str = "Articles with countable nouns";
const K_EXAMPLE: &str = "I have car → I have a car";
const PHRASAL_REQUEST: &str = "phrasal verbs exercises";
const DOWN: &str = "The provider failed (HTTP 503): overloaded.";
/// Where the worker logs.
const TARGET: &str = "vt_api::services::notebook_worker";
const MODEL_LABEL: &str = "Ollama · gemma";
const TODAY: &str = "2026-12-01";

const PLAN_PHRASAL: &str =
    r#"{"kind": "exercises", "title": "Phrasal verbs", "key": "phrasal-verbs"}"#;
const COMPATIBLE: &str = "compatible";
const OPENAI_COMPATIBLE: &str = "openai-compatible";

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

/// The front matter's body (`split_front_matter(text)[1]`).
fn body_of(text: &str) -> String {
    split_front_matter(text)
        .unwrap_or_else(|error| panic!("{error}"))
        .1
        .to_owned()
}

fn warned(text: &str) -> Line {
    Line {
        level: "WARN".to_owned(),
        target: TARGET.to_owned(),
        text: text.to_owned(),
    }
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

/// The one item (`(x,) = items`).
fn one<T: std::fmt::Debug>(items: Vec<T>) -> T {
    let [only] = <[T; 1]>::try_from(items).unwrap_or_else(|items| panic!("one: {items:?}"));
    only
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

// ---------------------------------------------------------------- material

fn today() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 1).expect("a date")
}

/// `EXERCISE_SET`: five phrasal-verb items.
fn exercise_set() -> String {
    json!({
        "title": "Phrasal verbs",
        "items": [
            {"prompt": "Can you ____ the music down?", "answers": ["turn"]},
            {"prompt": "I ____ up at seven every day.", "answers": ["get"]},
            {"prompt": "She ____ after her little brother.", "answers": ["looks"]},
            {"prompt": "We ran ____ of milk.", "answers": ["out"]},
            {"prompt": "Don't give ____ now!", "answers": ["up"]},
        ],
    })
    .to_string()
}

/// `K_SET`: the same set, as the domain holds it.
fn k_set() -> ExerciseSet {
    let item = |prompt: &str, answer: &str| ExerciseItem {
        prompt: prompt.to_owned(),
        answers: vec![answer.to_owned()],
        hint: None,
    };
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

/// `_plan_guide(title, category)`.
fn plan_guide(title: &str, category: &str) -> String {
    json!({"kind": "guide", "title": title, "category": category, "outline": ["Your last job"]})
        .to_string()
}

/// `_plan_guide(title)`, in "Job interviews".
fn job_guide(title: &str) -> String {
    plan_guide(title, "Job interviews")
}

/// `_guide_markdown(title)`.
fn guide_markdown(title: &str) -> String {
    format!("# {title}\n\n## Your last job\n\nUse the past simple: *I worked at a bank.*\n")
}

/// `_put_recurring_k`: three done notes sharing the mistake key `k`.
fn put_recurring_k(lab: &Lab) {
    for started in k_sessions() {
        lab.put(&note_of(started), &done_note(started, &[k_mistake()]));
    }
}

/// `_put_recurring(lab, *keys)`: three done notes that all share these mistake keys.
fn put_recurring(lab: &Lab, keys: &[&str]) {
    let mistakes: Vec<Json> = keys
        .iter()
        .map(|key| json!({"key": key, "label": format!("Mistake {key}"), "examples": [format!("{key}!")]}))
        .collect();
    for started in k_sessions() {
        lab.put(&note_of(started), &done_note(started, &mistakes));
    }
}

/// `QueuedRequest(id=id, text=text, source="api")`.
fn queued(id: &str, text: &str) -> QueuedRequest {
    QueuedRequest {
        id: id.to_owned(),
        text: text.to_owned(),
        source: RequestSource::Api,
        attempts: 0,
        error: None,
    }
}

fn with_requests(requests: Vec<QueuedRequest>) -> String {
    state_json(&NotebookState {
        requests,
        ..NotebookState::default()
    })
}

fn made(path: &str, kind: MaterialKind, key: &str, created: NaiveDate) -> CreatedFile {
    CreatedFile {
        path: path.to_owned(),
        kind,
        key: key.to_owned(),
        created,
    }
}

fn auto_on() -> Options {
    Options {
        auto: true,
        ..Options::default()
    }
}

fn notes_on(provider: &str) -> Options {
    Options {
        notes_provider: provider.to_owned(),
        ..Options::default()
    }
}

/// The keys of what `state.json` records as made.
fn created_keys(lab: &Lab) -> Vec<String> {
    lab.state()
        .created
        .into_iter()
        .map(|created| created.key)
        .collect()
}

/// The entries of a folder, sorted (`_children`).
fn children(folder: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(folder)
        .unwrap_or_else(|error| panic!("{}: {error}", folder.display()))
        .map(|entry| entry.expect("an entry").path())
        .collect();
    entries.sort();
    entries
}

/// A warning of the worker, with the folder written `{root}`.
fn warned_in(lab: &Lab, text: &str) -> Line {
    warned(&text.replace("{root}", &lab.root.display().to_string()))
}

// ================================================================ requests

/// The exercise file a request creates, as Python writes it.
const PHRASAL_SET_FILE: &str = "---\ntype: exercises\nkey: phrasal-verbs\ntitle: Phrasal verbs\ncreated: '2026-12-01'\n---\n\n# Phrasal verbs\n\n## Set 1 · 2026-12-01\n\n1. Can you ____ the music down?\n   > [!success]- Solution\n   > turn\n2. I ____ up at seven every day.\n   > [!success]- Solution\n   > get\n3. She ____ after her little brother.\n   > [!success]- Solution\n   > looks\n4. We ran ____ of milk.\n   > [!success]- Solution\n   > out\n5. Don't give ____ now!\n   > [!success]- Solution\n   > up\n";

/// Its set, appended to a file of the learner's.
const PHRASAL_SET_1: &str = "\n## Set 1 · 2026-12-01\n\n1. Can you ____ the music down?\n   > [!success]- Solution\n   > turn\n2. I ____ up at seven every day.\n   > [!success]- Solution\n   > get\n3. She ____ after her little brother.\n   > [!success]- Solution\n   > looks\n4. We ran ____ of milk.\n   > [!success]- Solution\n   > out\n5. Don't give ____ now!\n   > [!success]- Solution\n   > up\n";

fn phrasal_state() -> NotebookState {
    let (_, items) = append_set(None, "phrasal-verbs", &k_set(), 1, today());
    NotebookState {
        created: vec![made(
            PHRASAL_FILE,
            MaterialKind::Exercises,
            "phrasal-verbs",
            today(),
        )],
        items,
        agent_advice: Some(Vec::new()),
        ..NotebookState::default()
    }
}

#[tokio::test]
async fn requests_from_conversation_create_material_even_with_switch_off() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(NOTE, &pending_note(started()));
    lab.notes.answer(
        Kind::Notes,
        [notes(&json!({ "requests": [PHRASAL_REQUEST] }))],
    );
    lab.material.answer(Kind::Plan, [PLAN_PHRASAL]);
    lab.material.answer(Kind::Exercises, [exercise_set()]);

    lab.pass_for(NOTE).await;

    assert_eq!(meta(&lab, NOTE)["requests"], json!([PHRASAL_REQUEST]));
    assert!(lab.text(PHRASAL_FILE).contains("## Set 1"));
    let state = lab.state();
    assert_eq!(
        state.created,
        [made(
            PHRASAL_FILE,
            MaterialKind::Exercises,
            "phrasal-verbs",
            today()
        )]
    );
    assert_eq!(state.requests, []);
    let ids: Vec<&str> = state.items.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(
        ids,
        (1..=5)
            .map(|number| format!("phrasal-verbs/1/{number}"))
            .collect::<Vec<_>>()
    );
    let paths: HashSet<&str> = state.items.iter().map(|item| item.path.as_str()).collect();
    assert_eq!(paths, HashSet::from([PHRASAL_FILE]));
    let plan = one(lab.material.seen(Kind::Plan));
    assert!(last_content(&plan).contains(PHRASAL_REQUEST));
    let exercises = one(lab.material.seen(Kind::Exercises));
    assert!(
        last_content(&exercises).contains(&format!("The learner asked for: {PHRASAL_REQUEST}"))
    );

    // Python's own files, pinned byte for byte.
    assert_eq!(lab.text(PHRASAL_FILE), PHRASAL_SET_FILE);
    assert_eq!(lab.text(STATE), state_json(&phrasal_state()));
    assert_eq!(lab.worker.last_error(), None);
}

#[tokio::test]
async fn conversation_requests_wait_in_the_queue_until_made() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(NOTE, &pending_note(started()));
    lab.notes.answer(
        Kind::Notes,
        [notes(&json!({ "requests": [PHRASAL_REQUEST] }))],
    );
    lab.material.always(Kind::Plan, unavailable(DOWN));

    lab.pass_for(NOTE).await;

    assert_eq!(meta(&lab, NOTE)["notes"], "done");
    let waiting = one(lab.state().requests);
    assert!(waiting.id.starts_with("id-"), "{}", waiting.id); // from `new_id`
    assert_eq!(
        (waiting.text.as_str(), waiting.source, waiting.attempts),
        (PHRASAL_REQUEST, RequestSource::Conversation, 1)
    );
    let error = waiting.error.expect("its error");
    assert!(error.contains(DOWN.trim_end_matches('.')), "{error}");
    let last = lab.worker.last_error().expect("the status");
    assert!(last.contains(DOWN.trim_end_matches('.')), "{last}");
}

#[tokio::test]
async fn failed_request_moves_to_failed_after_five_attempts() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(
        STATE,
        &with_requests(vec![queued("api-1", PHRASAL_REQUEST)]),
    );
    lab.material.always(Kind::Plan, unavailable(DOWN));

    for attempt in 1..MAX_REQUEST_ATTEMPTS {
        lab.worker.enqueue_requests(&lab.root);
        lab.drain().await;
        let state = lab.state();
        let waiting = one(state.requests);
        assert_eq!(waiting.attempts, attempt);
        let error = waiting.error.expect("its error");
        assert!(error.contains(DOWN.trim_end_matches('.')), "{error}");
        assert_eq!(state.failed, []);
    }

    lab.worker.enqueue_requests(&lab.root);
    lab.drain().await;

    let state = lab.state();
    assert_eq!(state.requests, []);
    let failed = one(state.failed);
    assert_eq!(
        (failed.id.as_str(), failed.text.as_str()),
        ("api-1", PHRASAL_REQUEST)
    );
    assert!(failed.error.contains(DOWN.trim_end_matches('.')));
    assert_eq!(lab.material.seen(Kind::Plan).len(), 5);

    lab.worker.enqueue_requests(&lab.root); // a failed request costs no more tokens
    lab.drain().await;

    assert_eq!(lab.material.seen(Kind::Plan).len(), 5);
}

#[tokio::test]
async fn each_request_counts_only_its_own_failures() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let first = queued("api-1", "a guide on small talk");
    let second = QueuedRequest {
        attempts: 2,
        error: Some("Earlier.".to_owned()),
        ..queued("api-2", PHRASAL_REQUEST)
    };
    lab.put(STATE, &with_requests(vec![first, second]));
    lab.material.answer(
        Kind::Plan,
        [Answer::from(unavailable(DOWN)), Answer::from(PLAN_PHRASAL)],
    );
    lab.material.answer(Kind::Exercises, [exercise_set()]);

    lab.worker.enqueue_requests(&lab.root);
    lab.drain().await;

    let state = lab.state();
    let waiting = one(state.requests);
    assert_eq!((waiting.id.as_str(), waiting.attempts), ("api-1", 1));
    let keys: Vec<&str> = state
        .created
        .iter()
        .map(|created| created.key.as_str())
        .collect();
    assert_eq!(keys, ["phrasal-verbs"]);
    assert_eq!(state.failed, []);
}

/// The service queues a request while the worker is working through the queue: the job already
/// running does not see it, so the queue must not swallow the new job as a duplicate.
#[tokio::test]
async fn a_request_queued_while_material_is_made_gets_made_too() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(
        STATE,
        &with_requests(vec![queued("api-1", PHRASAL_REQUEST)]),
    );
    {
        let (lock, root, worker) = (
            Arc::clone(&lab.state_lock),
            lab.root.clone(),
            Arc::clone(&lab.worker),
        );
        lab.material.during(Kind::Exercises, move || async move {
            {
                let _changing = lock.lock().await; // as NotebookService::request_material does
                let file = root.join(STATE);
                let text = std::fs::read_to_string(&file).expect("state.json");
                let mut state =
                    vt_api::domain::notebook::state::parse_state(&text).expect("state.json");
                state
                    .requests
                    .push(queued("api-2", "a guide on small talk"));
                std::fs::write(&file, dump_state(&state)).expect("state.json written");
            }
            worker.enqueue_requests(&root);
        });
    }
    lab.material.answer(
        Kind::Plan,
        [
            PLAN_PHRASAL.to_owned(),
            plan_guide("Small talk", "Conversation"),
        ],
    );
    lab.material.answer(Kind::Exercises, [exercise_set()]);
    lab.material
        .answer(Kind::Guide, [guide_markdown("Small talk")]);

    lab.worker.enqueue_requests(&lab.root);
    lab.drain().await;

    let state = lab.state();
    assert_eq!(state.requests, []);
    assert_eq!(created_keys(&lab), ["phrasal-verbs", "small-talk"]);
}

/// Global Constraints: a material request text has 1 to 500 characters, trimmed. The API
/// refuses longer ones; a model can still return one.
#[tokio::test]
async fn a_long_request_from_a_conversation_is_trimmed_like_one_from_settings() {
    let opening = "Exercises on phrasal verbs, please:";
    let long = format!("{opening}{}", " turn up,".repeat(600));
    assert!(long.chars().count() > 5_000);
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(NOTE, &pending_note(started()));
    lab.notes
        .answer(Kind::Notes, [notes(&json!({ "requests": [long] }))]);
    lab.material.always(Kind::Plan, unavailable(DOWN)); // it stays queued

    lab.pass_for(NOTE).await;

    let waiting = one(lab.state().requests);
    assert!((1..=500).contains(&waiting.text.chars().count()));
    assert!(waiting.text.starts_with(opening));
    let plan = one(lab.material.seen(Kind::Plan));
    assert!(!last_content(&plan).contains(&long));
}

/// The status and the log of a failed request, as Python words them.
#[tokio::test]
async fn a_failed_request_is_logged_with_its_id_and_reported() {
    let logs = Logs::default();
    capture_into(&logs, async {
        let labs = Labs::new();
        let lab = labs.make("folder");
        lab.put(
            STATE,
            &with_requests(vec![queued("api-1", PHRASAL_REQUEST)]),
        );
        lab.material.always(Kind::Plan, unavailable(DOWN));

        lab.worker.enqueue_requests(&lab.root);
        lab.drain().await;

        assert_eq!(
            logs.warnings(),
            [warned_in(
                &lab,
                &format!("Material request api-1 in {{root}} failed: {DOWN}")
            )]
        );
        assert_eq!(
            lab.worker.last_error(),
            Some(format!("A material request failed: {DOWN}"))
        );
        let waiting = one(lab.state().requests);
        assert_eq!(
            (waiting.attempts, waiting.error.as_deref()),
            (1, Some(DOWN))
        );
    })
    .await;
}

/// A request whose `attempts` (in `state.json`, which the learner can edit) is the largest
/// 64-bit integer fails into `failed`, as Python's unbounded count does; nothing overflows.
#[tokio::test]
async fn a_request_at_the_largest_attempts_fails_into_the_failed_list() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(
        STATE,
        &with_requests(vec![QueuedRequest {
            attempts: i64::MAX,
            ..queued("api-1", PHRASAL_REQUEST)
        }]),
    );
    lab.material.always(Kind::Plan, unavailable(DOWN));

    lab.worker.enqueue_requests(&lab.root);
    lab.drain().await;

    let state = lab.state();
    assert_eq!(state.requests, []);
    let failed = one(state.failed);
    assert_eq!(
        (
            failed.id.as_str(),
            failed.text.as_str(),
            failed.error.as_str()
        ),
        ("api-1", PHRASAL_REQUEST, DOWN)
    );
    assert!(!lab.has_stopped());
}

// ================================================================ exercises and guides

/// The guide a request writes under a free name, as Python writes it.
const PHRASES_GUIDE: &str = "---\ntype: guide\ntitle: Phrases for job interviews\ncategory: Job Interviews\ncreated: '2026-12-01'\nrequest: a guide with phrases for job interviews\n---\n\n# Phrases for job interviews\n\n## Your last job\n\nUse the past simple: *I worked at a bank.*\n";

#[tokio::test]
async fn guide_request_gets_a_free_name() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let taken = "guides/job-interviews/phrases-for-job-interviews.md";
    let learners = "# My own notes on interviews\n";
    lab.put(taken, learners);
    let request = "a guide with phrases for job interviews";
    lab.put(STATE, &with_requests(vec![queued("api-1", request)]));
    lab.material.answer(
        Kind::Plan,
        [plan_guide("Phrases for job interviews", "Job Interviews")],
    );
    lab.material
        .answer(Kind::Guide, [guide_markdown("Phrases for job interviews")]);

    lab.worker.enqueue_requests(&lab.root);
    lab.drain().await;

    let path = "guides/job-interviews/phrases-for-job-interviews-2.md";
    assert_eq!(lab.text(taken), learners);
    let written = lab.text(path);
    let meta = meta(&lab, path);
    assert_eq!(meta["type"], "guide");
    assert_eq!(meta["title"], "Phrases for job interviews");
    assert_eq!(meta["request"], request);
    assert!(body_of(&written).contains("# Phrases for job interviews"));
    let state = lab.state();
    assert_eq!(
        state.created,
        [made(
            path,
            MaterialKind::Guide,
            "phrases-for-job-interviews",
            today()
        )]
    );
    assert_eq!(state.requests, []);
    let guide = one(lab.material.seen(Kind::Guide));
    assert!(last_content(&guide).contains(&format!("The learner asked for: {request}")));
    assert_eq!(written, PHRASES_GUIDE); // Python's own guide, pinned
}

#[tokio::test]
async fn requested_material_is_made_even_if_deleted_before() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let deleted = made(
        PHRASAL_FILE,
        MaterialKind::Exercises,
        "phrasal-verbs",
        earlier(),
    );
    lab.put(
        STATE,
        &state_json(&NotebookState {
            deleted: vec![deleted],
            requests: vec![queued("api-1", PHRASAL_REQUEST)],
            ..NotebookState::default()
        }),
    );
    lab.material.answer(Kind::Plan, [PLAN_PHRASAL]);
    lab.material.answer(Kind::Exercises, [exercise_set()]);

    lab.worker.enqueue_requests(&lab.root);
    lab.drain().await;

    assert!(lab.text(PHRASAL_FILE).contains("## Set 1")); // asking again means they want it
    assert_eq!(lab.state().requests, []);
    let plan = one(lab.material.seen(Kind::Plan));
    assert!(last_content(&plan).contains("phrasal-verbs")); // "deleted these; avoid them"
}

#[tokio::test]
async fn requested_set_is_not_forced_into_a_file_the_learner_keeps_saving() {
    let logs = Logs::default();
    capture_into(&logs, async {
        let labs = Labs::new();
        let lab = labs.make_with(
            "folder",
            &with_stores(always_saving(|path| path.as_str() == PHRASAL_FILE)),
        );
        let learners = "# My phrasal verbs\n\n1. I get ____ at seven.\n";
        lab.put(PHRASAL_FILE, learners);
        lab.put(
            STATE,
            &with_requests(vec![queued("api-1", PHRASAL_REQUEST)]),
        );
        lab.material.answer(Kind::Plan, [PLAN_PHRASAL]);
        lab.material.answer(Kind::Exercises, [exercise_set()]);

        lab.worker.enqueue_requests(&lab.root);
        lab.drain().await;

        assert_eq!(
            lab.text(PHRASAL_FILE).trim_end_matches('\n'),
            learners.trim_end_matches('\n')
        ); // only their saves
        let state = lab.state();
        let waiting = one(state.requests.clone());
        assert_eq!(waiting.attempts, 1);
        let error = waiting.error.expect("its error");
        assert!(error.contains(PHRASAL_FILE), "{error}");
        assert_eq!(state.created, []);
        assert_eq!(state.items, []);

        // Python's own message and log, pinned.
        let message =
            format!("{PHRASAL_FILE} was deleted or kept changing while the exercises were written");
        assert_eq!(error, message);
        assert_eq!(
            logs.warnings(),
            [
                warned(&format!(
                    "{PHRASAL_FILE} kept changing while the note-taker wrote it; left alone"
                )),
                warned_in(
                    &lab,
                    &format!("Material request api-1 in {{root}} failed: {message}")
                ),
            ]
        );
    })
    .await;
}

/// A requested set goes at the end of a file the learner wrote: set 1 when it has no `## Set`
/// heading, then the number after the last one (sets 1 and 3: set 4). The file is the learner's,
/// so it is not recorded as made; its items are.
#[tokio::test]
async fn a_requested_set_continues_the_learners_file_after_its_last_set() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let learners = "# My phrasal verbs\n\n1. I get ____ at seven.\n";
    lab.put(PHRASAL_FILE, learners);
    lab.put(
        STATE,
        &with_requests(vec![queued("api-1", PHRASAL_REQUEST)]),
    );
    lab.material.always(Kind::Plan, PLAN_PHRASAL);
    lab.material.always(Kind::Exercises, exercise_set());

    lab.worker.enqueue_requests(&lab.root);
    lab.drain().await;

    assert_eq!(lab.text(PHRASAL_FILE), format!("{learners}{PHRASAL_SET_1}"));
    let state = lab.state();
    assert_eq!(state.created, []);
    let ids: Vec<&str> = state.items.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(
        ids,
        (1..=5)
            .map(|number| format!("phrasal-verbs/1/{number}"))
            .collect::<Vec<_>>()
    );

    lab.put(
        PHRASAL_FILE,
        &format!(
            "{}\n## Set 3 · 2026-11-30\n\n1. Mine ____.\n",
            lab.text(PHRASAL_FILE)
        ),
    );
    lab.put(
        STATE,
        &state_json(&NotebookState {
            requests: vec![queued("api-2", PHRASAL_REQUEST)],
            ..NotebookState::default()
        }),
    );
    lab.worker.enqueue_requests(&lab.root);
    lab.drain().await;

    let headings: Vec<String> = lab
        .text(PHRASAL_FILE)
        .lines()
        .filter(|line| line.starts_with("## "))
        .map(str::to_owned)
        .collect();
    assert_eq!(
        headings,
        [
            "## Set 1 · 2026-12-01",
            "## Set 3 · 2026-11-30",
            "## Set 4 · 2026-12-01"
        ]
    );
    let ids: Vec<String> = lab.state().items.into_iter().map(|item| item.id).collect();
    assert_eq!(
        ids,
        (1..=5)
            .map(|number| format!("phrasal-verbs/4/{number}"))
            .collect::<Vec<_>>()
    );
}

/// A plan without a key names the file from its title; a key is slugified; a guide without a
/// category goes to `guides/general/`.
#[tokio::test]
async fn a_plan_without_a_key_or_category_still_names_its_file() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(
        STATE,
        &with_requests(vec![
            queued("a", PHRASAL_REQUEST),
            queued("b", PHRASAL_REQUEST),
            queued("c", "a guide"),
        ]),
    );
    lab.material.answer(
        Kind::Plan,
        [
            json!({"kind": "exercises", "title": "Phrasal Verbs Two"}).to_string(),
            json!({"kind": "exercises", "title": "x", "key": "PHRASAL VERBS!!"}).to_string(),
            json!({"kind": "guide", "title": "Small talk", "outline": []}).to_string(),
        ],
    );
    lab.material.always(Kind::Exercises, exercise_set());
    lab.material
        .answer(Kind::Guide, [guide_markdown("Small talk")]);

    lab.worker.enqueue_requests(&lab.root);
    lab.drain().await;

    let state = lab.state();
    let created: Vec<(String, MaterialKind, String)> = state
        .created
        .into_iter()
        .map(|created| (created.path, created.kind, created.key))
        .collect();
    assert_eq!(
        created,
        [
            (
                "exercises/phrasal-verbs-two.md".to_owned(),
                MaterialKind::Exercises,
                "phrasal-verbs-two".to_owned()
            ),
            (
                PHRASAL_FILE.to_owned(),
                MaterialKind::Exercises,
                "phrasal-verbs".to_owned()
            ),
            (
                "guides/general/small-talk.md".to_owned(),
                MaterialKind::Guide,
                "small-talk".to_owned()
            ),
        ]
    );
    assert_eq!(state.requests, []);
}

/// A requested set for a key the sessions already know is written for that key's label and
/// examples; the plan is told the known keys and the deleted material.
#[tokio::test]
async fn a_requested_set_for_a_known_key_uses_its_label_and_examples() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let known = json!({
        "key": "phrasal-verbs",
        "label": "Phrasal verbs (mistakes)",
        "examples": ["I get on the bus late", "turn of the light"],
    });
    for started in k_sessions() {
        lab.put(
            &note_of(started),
            &done_note(started, std::slice::from_ref(&known)),
        );
    }
    lab.put(
        STATE,
        &with_requests(vec![queued("api-1", PHRASAL_REQUEST)]),
    );
    lab.material.answer(Kind::Plan, [PLAN_PHRASAL]);
    lab.material.answer(Kind::Exercises, [exercise_set()]);

    lab.worker.enqueue_requests(&lab.root);
    lab.drain().await;

    let plan = one(lab.material.seen(Kind::Plan));
    assert_eq!(
        last_content(&plan),
        "Known mistake keys (key: label):\nphrasal-verbs: Phrasal verbs (mistakes)\n\nMaterial the learner deleted:\n(nothing)\n\nThe learner's request:\nphrasal verbs exercises"
    );
    let exercises = one(lab.material.seen(Kind::Exercises));
    assert_eq!(
        exercises,
        exercises_messages(
            "phrasal-verbs",
            "Phrasal verbs (mistakes)",
            &[
                "I get on the bus late".to_owned(),
                "turn of the light".to_owned()
            ],
            &profile(),
            NATIVE_LANGUAGE,
            Some(PHRASAL_REQUEST),
        )
    );
    assert_eq!(
        last_content(&exercises),
        "The mistake to practise: Phrasal verbs (mistakes)\nExamples from the learner's conversations:\n- I get on the bus late\n- turn of the light\n\nThe learner asked for: phrasal verbs exercises"
    );
}

/// Nothing is written outside the folder; the request counts a failed attempt (so it ends in the
/// failed list instead of costing tokens forever) and the next request is still made.
#[cfg(unix)]
async fn a_request_whose_folder_refuses_the_write_fails_like_any_other(
    folder: &str,
    outside_link: bool,
) {
    use std::os::unix::fs::PermissionsExt as _;

    let labs = Labs::new();
    let lab = labs.make("folder");
    let outside = labs.root("outside");
    std::fs::create_dir(&outside).expect("a folder outside");
    let target = lab.root.join(folder);
    if outside_link {
        std::os::unix::fs::symlink(&outside, &target).expect("a link out");
    } else {
        std::fs::create_dir(&target).expect("the folder");
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o555))
            .expect("read-only");
        if std::fs::write(target.join("probe"), "").is_ok() {
            // Root writes into read-only folders (Python skips the case too).
            let _ = std::fs::remove_file(target.join("probe"));
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))
                .expect("writable again");
            return;
        }
    }
    let exercises = queued("ex", PHRASAL_REQUEST);
    let guide = queued("guide", "a guide on small talk");
    let small_talk = plan_guide("Small talk", "Conversation");
    let (first, second) = if folder == "exercises" {
        (exercises, guide.clone())
    } else {
        (guide.clone(), exercises)
    };
    let plans = if folder == "exercises" {
        [PLAN_PHRASAL.to_owned(), small_talk]
    } else {
        [small_talk, PLAN_PHRASAL.to_owned()]
    };
    lab.put(STATE, &with_requests(vec![first.clone(), second.clone()]));
    lab.material.answer(Kind::Plan, plans);
    lab.material.answer(Kind::Exercises, [exercise_set()]);
    lab.material
        .answer(Kind::Guide, [guide_markdown("Small talk")]);

    lab.worker.enqueue_requests(&lab.root);
    lab.drain().await;
    if !outside_link {
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))
            .expect("writable again");
    }

    assert_eq!(children(&outside), Vec::<PathBuf>::new());
    let state = lab.state();
    let waiting: Vec<(&str, i64)> = state
        .requests
        .iter()
        .map(|request| (request.id.as_str(), request.attempts))
        .collect();
    assert_eq!(waiting, [(first.id.as_str(), 1)]);
    assert!(
        state.requests[0]
            .error
            .as_deref()
            .is_some_and(|error| !error.is_empty())
    );
    let expected = if second == guide {
        "small-talk"
    } else {
        "phrasal-verbs"
    };
    assert_eq!(created_keys(&lab), [expected]);
}

#[cfg(unix)]
#[tokio::test]
async fn a_request_whose_folder_refuses_the_write_fails_like_any_other_exercises_outside() {
    a_request_whose_folder_refuses_the_write_fails_like_any_other("exercises", true).await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_request_whose_folder_refuses_the_write_fails_like_any_other_guides_outside() {
    a_request_whose_folder_refuses_the_write_fails_like_any_other("guides", true).await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_request_whose_folder_refuses_the_write_fails_like_any_other_exercises_read_only() {
    a_request_whose_folder_refuses_the_write_fails_like_any_other("exercises", false).await;
}

#[tokio::test]
async fn a_guide_with_no_free_name_left_is_a_failed_request() {
    let logs = Logs::default();
    capture_into(&logs, async {
        let labs = Labs::new();
        let lab = labs.make("folder");
        let folder = lab.root.join("guides").join("job-interviews");
        std::fs::create_dir_all(&folder).expect("the folder");
        let mut names = vec!["phrases.md".to_owned()];
        names.extend((2..100).map(|number| format!("phrases-{number}.md")));
        for name in &names {
            std::fs::write(folder.join(name), "mine\n").expect("a file of the learner's");
        }
        lab.put(
            STATE,
            &with_requests(vec![queued("api-1", "a guide with phrases")]),
        );
        lab.material.answer(Kind::Plan, [job_guide("Phrases")]);
        lab.material
            .answer(Kind::Guide, [guide_markdown("Phrases")]);

        lab.worker.enqueue_requests(&lab.root);
        lab.drain().await;

        let mut found: Vec<String> = children(&folder)
            .iter()
            .map(|path| {
                path.file_name()
                    .expect("a name")
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        found.sort();
        let mut expected = names.clone();
        expected.sort();
        assert_eq!(found, expected);
        for name in &names {
            assert_eq!(
                std::fs::read_to_string(folder.join(name)).expect("the file"),
                "mine\n"
            );
        }
        let state = lab.state();
        let waiting = one(state.requests.clone());
        assert_eq!(waiting.attempts, 1);
        let error = waiting.error.expect("its error");
        assert!(
            error.contains("guides/job-interviews/phrases.md"),
            "{error}"
        );
        assert_eq!(state.created, []);

        // Python's own message, status and log, pinned.
        let message = "No free name for guides/job-interviews/phrases.md";
        assert_eq!(error, message);
        assert_eq!(
            lab.worker.last_error(),
            Some(format!("A material request failed: {message}."))
        );
        assert_eq!(
            logs.warnings(),
            [warned_in(
                &lab,
                &format!("Material request api-1 in {{root}} failed: {message}")
            )]
        );
    })
    .await;
}

#[tokio::test]
async fn model_names_never_lead_outside_the_folder() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(NOTE, &pending_note(started()));
    let escape = json!({"key": "../../escape", "label": "x", "examples": []});
    lab.notes.answer(
        Kind::Notes,
        [notes(&json!({
            "topic": "../../etc",
            "mistakes": [escape],
            "requests": ["some exercises", "a guide"],
        }))],
    );
    lab.material.answer(
        Kind::Plan,
        [
            json!({"kind": "exercises", "title": "../../../tmp/evil", "key": "../../../evil"})
                .to_string(),
            json!({"kind": "guide", "title": "../../passwd", "category": "../../..", "outline": []})
                .to_string(),
        ],
    );
    lab.material.answer(Kind::Exercises, [exercise_set()]);
    lab.material.answer(Kind::Guide, [guide_markdown("passwd")]);

    lab.pass_for(NOTE).await;

    let temp = lab.root.parent().expect("the temporary folder");
    assert_eq!(children(temp), std::slice::from_ref(&lab.root));
    let meta = meta(&lab, NOTE);
    assert_eq!(meta["topic"], "etc");
    assert_eq!(
        meta["mistakes"],
        json!([{"key": "escape", "label": "x", "examples": []}])
    );
    let state = lab.state();
    assert_eq!(state.requests, []);
    let paths: Vec<&str> = state
        .created
        .iter()
        .map(|created| created.path.as_str())
        .collect();
    assert_eq!(paths.len(), 2, "{paths:?}");
    assert_eq!(paths[0], "exercises/evil.md");
    assert!(paths[1].starts_with("guides/"), "{}", paths[1]);
    assert!(paths[1].ends_with("/passwd.md"), "{}", paths[1]);
    let root = lab.root.canonicalize().expect("the folder");
    for path in paths {
        let file = lab.root.join(path).canonicalize().expect("the file");
        assert!(file.starts_with(&root), "{}", file.display());
    }
}

#[tokio::test]
async fn material_waits_for_a_conversation_on_its_provider() {
    let labs = Labs::new();
    let lab = labs.make_with("folder", &notes_on(CLOUD)); // Material stays on the environment's
    lab.put(NOTE, &pending_note(started()));
    lab.notes.answer(
        Kind::Notes,
        [notes(&json!({ "requests": [PHRASAL_REQUEST] }))],
    );
    lab.material.answer(Kind::Plan, [PLAN_PHRASAL]);
    lab.material.answer(Kind::Exercises, [exercise_set()]);
    lab.gate.opened(ENV);

    lab.worker.enqueue_notes(&lab.root, rel(NOTE));
    let drained = {
        let worker = Arc::clone(&lab.worker);
        tokio::spawn(async move { worker.drain().await })
    };
    within(lab.gate.waiting()).await;
    assert_eq!(meta(&lab, NOTE)["notes"], "done"); // Notes went ahead on the other provider
    assert_eq!(lab.material.calls(), []);

    lab.gate.closed(ENV);
    within(drained).await.expect("drain() ends without a panic");

    assert!(lab.text(PHRASAL_FILE).contains("## Set 1"));
}

/// Exercise titles and answers are model text: a line break in them must not start a `## Set`
/// heading or an item line, which would shift the set numbers and hide the real items from the
/// checks.
#[tokio::test]
async fn model_text_cannot_add_headings_or_items_to_an_exercise_file() {
    let injected = "\n\n## Set 9 · 2026-01-01\n\n2. fake ____";
    let items: Vec<Json> = (1..=5)
        .map(|number| {
            json!({
                "prompt": format!("Can you ____ the music down? ({number})"),
                "answers": [format!("turn{injected}")],
            })
        })
        .collect();
    let sneaky = json!({"title": format!("Phrasal verbs{injected}"), "items": items}).to_string();
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(
        STATE,
        &with_requests(vec![queued("api-1", PHRASAL_REQUEST)]),
    );
    lab.material.answer(Kind::Plan, [PLAN_PHRASAL]);
    lab.material.answer(Kind::Exercises, [sneaky]);

    lab.worker.enqueue_requests(&lab.root);
    lab.drain().await;

    let text = lab.text(PHRASAL_FILE);
    let body = body_of(&text);
    let headings: Vec<&str> = body
        .lines()
        .filter(|line| line.starts_with("## "))
        .collect();
    assert_eq!(headings, [format!("## Set 1 · {TODAY}")]);
    let numbers: Vec<&str> = body
        .lines()
        .filter(|line| line.chars().next().is_some_and(char::is_numeric))
        .map(|line| line.split('.').next().unwrap_or_default())
        .collect();
    assert_eq!(numbers, ["1", "2", "3", "4", "5"]);
}

// ================================================================ automatic material

/// Recurring `k`, and two new goals in the pass.
fn recurring_k_and_two_new_goals(lab: &Lab) {
    put_recurring_k(lab);
    lab.put(NOTE, &pending_note(started()));
    lab.notes.answer(
        Kind::Notes,
        [notes(
            &json!({"progress": {"add_goals": [EXPERIENCE, INTERVIEW]}}),
        )],
    );
}

#[tokio::test]
async fn auto_material_only_when_switch_on_and_capped() {
    let labs = Labs::new();
    let on = labs.make_with("on", &auto_on());
    recurring_k_and_two_new_goals(&on);
    on.material.answer(Kind::Exercises, [exercise_set()]);
    on.material.answer(Kind::Plan, [job_guide(EXPERIENCE)]);
    on.material
        .answer(Kind::Guide, [guide_markdown(EXPERIENCE)]);

    on.pass_for(NOTE).await;

    let guide = "guides/job-interviews/talk-about-my-work-experience.md";
    assert_eq!(
        on.state().created,
        [
            made(K_FILE, MaterialKind::Exercises, "k", today()),
            made(
                guide,
                MaterialKind::Guide,
                "talk-about-my-work-experience",
                today()
            ),
        ]
    );
    assert!(on.exists(K_FILE));
    assert!(on.exists(guide));
    let kinds: Vec<Kind> = on
        .material
        .calls()
        .into_iter()
        .map(|(kind, _)| kind)
        .collect();
    assert_eq!(kinds, [Kind::Exercises, Kind::Plan, Kind::Guide]);
    let exercises = one(on.material.seen(Kind::Exercises));
    assert!(last_content(&exercises).contains(K_LABEL));
    assert!(!last_content(&exercises).contains("The learner asked for")); // request=None
    let plan = one(on.material.seen(Kind::Plan));
    assert!(last_content(&plan).contains(EXPERIENCE));

    let off = labs.make("off");
    recurring_k_and_two_new_goals(&off);

    off.pass_for(NOTE).await;

    let goals = read_progress(Some(&off.text(PROGRESS)))
        .expect("progress.md")
        .goals;
    assert_eq!(goals.len(), 2);
    assert_eq!(off.material.calls(), []);
    assert_eq!(off.state().created, []);
    assert!(!off.exists(K_FILE));
    assert!(!off.exists("guides"));
}

#[tokio::test]
async fn automatic_guides_only_for_goals_new_in_this_pass() {
    let labs = Labs::new();
    let lab = labs.make_with("folder", &auto_on());
    let typed_by_hand = Value::Map(Arc::new(vec![(
        text("title"),
        text(&EXPERIENCE.to_lowercase()),
    )]));
    lab.put(PROGRESS, &progress_file(&[typed_by_hand]));
    lab.put(NOTE, &pending_note(started()));
    lab.notes.answer(
        Kind::Notes,
        [notes(
            &json!({"progress": {"add_goals": [EXPERIENCE, INTERVIEW]}}),
        )],
    );
    lab.material.answer(Kind::Plan, [job_guide(INTERVIEW)]);
    lab.material
        .answer(Kind::Guide, [guide_markdown(INTERVIEW)]);

    lab.pass_for(NOTE).await;

    let titles: Vec<String> = read_progress(Some(&lab.text(PROGRESS)))
        .expect("progress.md")
        .goals
        .into_iter()
        .map(|goal| goal.title)
        .collect();
    assert_eq!(titles, [EXPERIENCE.to_lowercase(), INTERVIEW.to_owned()]);
    let plan = one(lab.material.seen(Kind::Plan));
    assert!(last_content(&plan).contains(INTERVIEW));
    let kinds: Vec<MaterialKind> = lab
        .state()
        .created
        .into_iter()
        .map(|created| created.kind)
        .collect();
    assert_eq!(kinds, [MaterialKind::Guide]);
}

#[tokio::test]
async fn deleted_material_is_not_regenerated() {
    let labs = Labs::new();
    let lab = labs.make_with("folder", &auto_on());
    put_recurring_k(&lab);
    lab.put(NOTE, &pending_note(started()));
    lab.notes
        .always(Kind::Notes, notes(&json!({ "mistakes": [k_mistake()] })));
    lab.material.always(Kind::Exercises, exercise_set());
    let k_made = made(K_FILE, MaterialKind::Exercises, "k", today());

    lab.pass_for(NOTE).await;

    assert_eq!(lab.state().created, std::slice::from_ref(&k_made));
    std::fs::remove_file(lab.root.join(K_FILE)).expect("deleted"); // the learner deletes it
    lab.put(NOTE_2, &pending_note(started_2()));

    lab.pass_for(NOTE_2).await;

    assert_eq!(meta(&lab, NOTE_2)["notes"], "done");
    assert!(!lab.exists(K_FILE));
    let state = lab.state();
    assert_eq!(state.created, []);
    assert_eq!(state.deleted, [k_made]);
    assert_eq!(state.items, []);
    assert_eq!(lab.material.seen(Kind::Exercises).len(), 1);
}

/// `exercises/k.md` has every item answered, so `k` gets a new set; the learner deletes the file
/// while the Material model writes it. The set must not bring the file back.
#[tokio::test]
async fn an_automatic_set_is_not_written_into_a_file_deleted_meanwhile() {
    let logs = Logs::default();
    capture_into(&logs, async {
        let labs = Labs::new();
        let lab = labs.make_with("folder", &auto_on());
        put_recurring_k(&lab);
        let (text, records) = append_set(None, "k", &k_set(), 1, earlier());
        let answered: Vec<ExerciseItemRecord> = records
            .into_iter()
            .map(|record| ExerciseItemRecord {
                verdict: Some(Verdict::Right),
                ..record
            })
            .collect();
        let k_made = made(K_FILE, MaterialKind::Exercises, "k", earlier());
        lab.put(K_FILE, &text);
        lab.put(
            STATE,
            &state_json(&NotebookState {
                created: vec![k_made.clone()],
                items: answered,
                ..NotebookState::default()
            }),
        );
        lab.put(NOTE, &pending_note(started()));
        lab.notes.answer(Kind::Notes, [plain_notes()]);
        lab.material.answer(Kind::Exercises, [exercise_set()]);
        {
            let root = lab.root.clone();
            lab.material.meanwhile(Kind::Exercises, move || {
                std::fs::remove_file(root.join(K_FILE)).expect("deleted");
            });
        }

        lab.pass_for(NOTE).await;

        assert_eq!(lab.material.seen(Kind::Exercises).len(), 1); // it was due a set
        assert!(!lab.exists(K_FILE));
        let state = lab.state();
        assert_eq!(state.deleted, [k_made]);
        assert_eq!(state.created, []);
        assert_eq!(state.items, []);

        // Python's own log, pinned: no status for automatic material.
        assert_eq!(
            logs.warnings(),
            [warned_in(
                &lab,
                &format!(
                    "Automatic material in {{root}} failed: {K_FILE} was deleted or kept changing while the exercises were written"
                )
            )]
        );
        assert_eq!(lab.worker.last_error(), None);
    })
    .await;
}

#[tokio::test]
async fn automatic_exercises_stop_at_the_cap() {
    let labs = Labs::new();
    let lab = labs.make_with("folder", &auto_on());
    put_recurring(&lab, &["a", "b", "c"]);
    lab.put(NOTE, &pending_note(started()));
    lab.notes.answer(Kind::Notes, [plain_notes()]);
    lab.material.always(Kind::Exercises, exercise_set());

    lab.pass_for(NOTE).await;

    assert_eq!(created_keys(&lab), ["a", "b"]);
    assert!(!lab.exists("exercises/c.md"));
    assert_eq!(
        lab.material.seen(Kind::Exercises).len(),
        AUTO_ITEMS_PER_CONVERSATION
    );
}

#[tokio::test]
async fn a_failed_automatic_item_is_not_queued_and_the_next_one_runs() {
    let logs = Logs::default();
    capture_into(&logs, async {
        let labs = Labs::new();
        let lab = labs.make_with("folder", &auto_on());
        put_recurring(&lab, &["j", "k"]);
        lab.put(NOTE, &pending_note(started()));
        lab.notes.answer(Kind::Notes, [plain_notes()]);
        let leaky = format!(
            "The provider refused the request: invalid api key {}",
            env_key()
        );
        lab.material.answer(
            Kind::Exercises,
            [
                Answer::from(ProviderError {
                    reason: ProviderErrorReason::BadRequest,
                    message: leaky,
                }),
                Answer::from(exercise_set()),
            ],
        );

        lab.pass_for(NOTE).await;

        let state = lab.state();
        assert_eq!(created_keys(&lab), ["k"]);
        assert!(!lab.exists("exercises/j.md"));
        assert_eq!(state.requests, []);
        assert_eq!(state.failed, []);
        assert!(!logged_anywhere(&logs, &env_key()));
        assert!(!lab.text(STATE).contains(&env_key()));

        // Python's own log, pinned: no status for automatic material.
        assert_eq!(
            logs.warnings(),
            [warned_in(
                &lab,
                "Automatic material in {root} failed: The provider refused the request: invalid api key [API key]"
            )]
        );
        assert_eq!(lab.worker.last_error(), None);
    })
    .await;
}

/// Spec: the code "runs at most 2 automatic items per conversation". With a Material model that
/// never gives a valid set, a learner with many recurring mistakes must not pay for a try (and
/// its retry) on every one of them after each conversation.
#[tokio::test]
async fn failing_automatic_items_still_count_toward_the_cap() {
    let labs = Labs::new();
    let lab = labs.make_with("folder", &auto_on());
    put_recurring(&lab, &["a", "b", "c", "d"]);
    lab.put(NOTE, &pending_note(started()));
    lab.notes.answer(Kind::Notes, [plain_notes()]);
    lab.material
        .always(Kind::Exercises, "Sorry, I cannot write exercises.");

    lab.pass_for(NOTE).await;

    assert_eq!(lab.state().created, []);
    let calls = lab.material.seen(Kind::Exercises).len();
    assert!(calls <= 2 * AUTO_ITEMS_PER_CONVERSATION, "{calls}");
    assert_eq!(calls, 2 * AUTO_ITEMS_PER_CONVERSATION); // Python's own count: a try and its retry
}

#[tokio::test]
async fn no_new_set_while_the_last_one_is_unfinished() {
    let labs = Labs::new();
    let lab = labs.make_with("folder", &auto_on());
    put_recurring_k(&lab);
    let (text, records) = append_set(None, "k", &k_set(), 1, earlier());
    let mut one_answered = records;
    one_answered[0].verdict = Some(Verdict::Right);
    lab.put(K_FILE, &text);
    lab.put(
        STATE,
        &state_json(&NotebookState {
            created: vec![made(K_FILE, MaterialKind::Exercises, "k", earlier())],
            items: one_answered,
            ..NotebookState::default()
        }),
    );
    lab.put(NOTE, &pending_note(started()));
    lab.notes.answer(Kind::Notes, [plain_notes()]);

    lab.pass_for(NOTE).await;

    assert_eq!(lab.material.calls(), []);
    assert_eq!(lab.text(K_FILE), text);
}

#[tokio::test]
async fn a_goal_guide_the_learner_deleted_is_not_made_again_when_the_goal_returns() {
    let labs = Labs::new();
    let lab = labs.make_with("folder", &auto_on());
    let deleted = made(
        "guides/job-interviews/hold-a-job-interview-in-english.md",
        MaterialKind::Guide,
        "hold-a-job-interview-in-english",
        earlier(),
    );
    lab.put(
        STATE,
        &state_json(&NotebookState {
            deleted: vec![deleted.clone()],
            ..NotebookState::default()
        }),
    );
    lab.put(NOTE, &pending_note(started()));
    lab.notes.answer(
        Kind::Notes,
        [notes(
            &json!({"progress": {"add_goals": [INTERVIEW, EXPERIENCE]}}),
        )],
    );
    lab.material.answer(Kind::Plan, [job_guide(EXPERIENCE)]);
    lab.material
        .answer(Kind::Guide, [guide_markdown(EXPERIENCE)]);

    lab.pass_for(NOTE).await;

    let plan = one(lab.material.seen(Kind::Plan));
    assert!(last_content(&plan).contains(EXPERIENCE));
    assert_eq!(created_keys(&lab), ["talk-about-my-work-experience"]);
    assert!(!lab.exists(&deleted.path));
}

#[tokio::test]
async fn a_failed_goal_guide_does_not_stop_the_next() {
    let labs = Labs::new();
    let lab = labs.make_with("folder", &auto_on());
    lab.put(NOTE, &pending_note(started()));
    lab.notes.answer(
        Kind::Notes,
        [notes(
            &json!({"progress": {"add_goals": [INTERVIEW, EXPERIENCE]}}),
        )],
    );
    lab.material.answer(
        Kind::Plan,
        [
            Answer::from(unavailable(DOWN)),
            Answer::from(job_guide(EXPERIENCE)),
        ],
    );
    lab.material
        .answer(Kind::Guide, [guide_markdown(EXPERIENCE)]);

    lab.pass_for(NOTE).await;

    let state = lab.state();
    assert_eq!(created_keys(&lab), ["talk-about-my-work-experience"]);
    assert_eq!(state.requests, []); // automatic items are not queued
}

/// The goal guide's plan is asked for the goal, with no known keys and the deleted paths to
/// avoid; whatever kind it answers, a guide is written (its category, its title), keyed by the
/// goal, and the guide prompt carries no request.
#[tokio::test]
async fn the_goal_guide_asks_for_the_goal_and_is_always_a_guide() {
    let labs = Labs::new();
    let lab = labs.make_with("folder", &auto_on());
    let deleted = made("guides/x/old.md", MaterialKind::Guide, "old", earlier());
    lab.put(
        STATE,
        &state_json(&NotebookState {
            deleted: vec![deleted],
            ..NotebookState::default()
        }),
    );
    lab.put(NOTE, &pending_note(started()));
    lab.notes.answer(
        Kind::Notes,
        [notes(&json!({"progress": {"add_goals": [INTERVIEW]}}))],
    );
    lab.material.answer(
        Kind::Plan,
        [
            json!({"kind": "exercises", "title": "Interviews", "key": "nope",
                "category": "Work", "outline": ["A"]})
            .to_string(),
        ],
    );
    lab.material
        .answer(Kind::Guide, [guide_markdown(INTERVIEW)]);

    lab.pass_for(NOTE).await;

    let plan = one(lab.material.seen(Kind::Plan));
    assert_eq!(
        plan,
        plan_messages(
            &format!("A guide for the learner's new goal: {INTERVIEW}"),
            &profile(),
            NATIVE_LANGUAGE,
            &[],
            &["guides/x/old.md".to_owned()],
        )
    );
    let created: Vec<(String, MaterialKind, String)> = lab
        .state()
        .created
        .into_iter()
        .map(|created| (created.path, created.kind, created.key))
        .collect();
    assert_eq!(
        created,
        [(
            "guides/work/interviews.md".to_owned(),
            MaterialKind::Guide,
            "hold-a-job-interview-in-english".to_owned()
        )]
    );
    let guide = one(lab.material.seen(Kind::Guide));
    assert_eq!(last_content(&guide), "Title: Interviews\nOutline:\n- A");
}

// ================================================================ output budgets

/// One registered provider per protocol, plus `anthropic_compatible`.
fn budget_settings(notes_on: &str, material_on: &str) -> SavedLlmSettings {
    let assigned = |provider_id: &str, model: &str| TaskAssignment {
        provider_id: provider_id.to_owned(),
        model: model.to_owned(),
    };
    SavedLlmSettings {
        providers: vec![
            cloud_provider(),
            local_provider(),
            provider(
                COMPATIBLE,
                "A Messages API proxy",
                ProviderKind::AnthropicCompatible,
                "https://proxy.example/anthropic",
                &cloud_key(),
            ),
            provider(
                OPENAI_COMPATIBLE,
                "llama.cpp at home",
                ProviderKind::OpenaiCompatible,
                "http://localhost:8081/v1",
                "",
            ),
        ],
        tasks: [
            (LlmTask::Notes, assigned(notes_on, NOTES_MODEL)),
            (LlmTask::Material, assigned(material_on, MATERIAL_MODEL)),
        ]
        .into(),
    }
}

/// On a provider that speaks the Messages API (`anthropic`, `anthropic_compatible`), every Notes
/// call asks for `NOTES_MAX_TOKENS` and every material call (plan, exercises, guide; requested or
/// automatic) for `MATERIAL_MAX_TOKENS`, retries included. On the `OpenAI` and Ollama protocols
/// every call leaves the limit to the provider. Each task follows its own provider.
async fn every_model_call_asks_for_its_tasks_output_budget(
    notes_on: &str,
    material_on: &str,
    notes_budget: Option<u32>,
    material_budget: Option<u32>,
) {
    let labs = Labs::new();
    let lab = labs.make_with("folder", &auto_on());
    lab.saved.put(Some(budget_settings(notes_on, material_on)));
    put_recurring_k(&lab); // one automatic set, for `k`
    lab.put(NOTE, &pending_note(started()));
    let guide_request = "a guide with phrases for job interviews";
    lab.notes.answer(
        Kind::Notes,
        [
            "oops".to_owned(), // retried
            notes(&json!({
                "requests": [PHRASAL_REQUEST, guide_request],
                "progress": {"add_goals": [INTERVIEW]}, // one automatic guide
            })),
        ],
    );
    lab.material.answer(
        Kind::Plan,
        [
            "oops".to_owned(), // retried
            PLAN_PHRASAL.to_owned(),
            job_guide("Phrases for job interviews"),
            job_guide(INTERVIEW),
        ],
    );
    lab.material.answer(
        Kind::Exercises,
        ["oops".to_owned(), exercise_set(), exercise_set()], // the first retried
    );
    lab.material.answer(
        Kind::Guide,
        [
            guide_markdown("Phrases for job interviews"),
            guide_markdown(INTERVIEW),
        ],
    );

    lab.pass_for(NOTE).await;

    // Not vacuous: every call of every kind was made, the retries too, and all of it written.
    assert_eq!(lab.state().requests, []);
    assert_eq!(lab.state().created.len(), 4); // two requested, two automatic
    assert_eq!(lab.notes.budgets(), [(Kind::Notes, notes_budget); 2]);
    let mut budgets: Vec<(&str, Option<u32>)> = lab
        .material
        .budgets()
        .into_iter()
        .map(|(kind, budget)| (kind.as_str(), budget))
        .collect();
    budgets.sort_unstable();
    let mut expected = vec![("plan", material_budget); 4];
    expected.extend([("exercises", material_budget); 3]);
    expected.extend([("guide", material_budget); 2]);
    expected.sort_unstable();
    assert_eq!(budgets, expected);
}

#[tokio::test]
async fn every_model_call_asks_for_its_tasks_output_budget_both_on_messages_api() {
    every_model_call_asks_for_its_tasks_output_budget(
        CLOUD,
        COMPATIBLE,
        Some(NOTES_MAX_TOKENS),
        Some(MATERIAL_MAX_TOKENS),
    )
    .await;
}

#[tokio::test]
async fn every_model_call_asks_for_its_tasks_output_budget_openai_and_ollama_protocols() {
    every_model_call_asks_for_its_tasks_output_budget(OPENAI_COMPATIBLE, ENV, None, None).await;
}

#[tokio::test]
async fn every_model_call_asks_for_its_tasks_output_budget_only_material_on_anthropic() {
    every_model_call_asks_for_its_tasks_output_budget(
        LOCAL,
        CLOUD,
        None,
        Some(MATERIAL_MAX_TOKENS),
    )
    .await;
}

#[tokio::test]
async fn every_model_call_asks_for_its_tasks_output_budget_only_notes_on_anthropic_compatible() {
    every_model_call_asks_for_its_tasks_output_budget(
        COMPATIBLE,
        OPENAI_COMPATIBLE,
        Some(NOTES_MAX_TOKENS),
        None,
    )
    .await;
}

// ================================================================ Task 15's tests, whole

#[tokio::test]
async fn recover_queues_pending_notes_and_requests() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(NOTE, &pending_note(started()));
    lab.put(NOTE_2, &pending_note(started_2()));
    lab.put(
        STATE,
        &with_requests(vec![queued("api-1", PHRASAL_REQUEST)]),
    );
    lab.notes.always(Kind::Notes, plain_notes());
    lab.material.answer(Kind::Plan, [PLAN_PHRASAL]);
    lab.material.answer(Kind::Exercises, [exercise_set()]);

    lab.worker.recover(&lab.root).await.expect("recovered");
    lab.drain().await;

    assert_eq!(meta(&lab, NOTE)["notes"], "done");
    assert_eq!(meta(&lab, NOTE_2)["notes"], "done");
    assert_eq!(lab.notes.seen(Kind::Notes).len(), 2);
    let state = lab.state();
    assert_eq!(state.requests, []);
    assert_eq!(state.failed, []);
    assert!(lab.text(PHRASAL_FILE).contains("## Set 1"));
}

#[tokio::test]
async fn gate_is_awaited_before_every_model_call() {
    let labs = Labs::new();
    let lab = labs.make_with("folder", &notes_on(CLOUD));
    lab.put(NOTE, &pending_note(started()));
    lab.notes.answer(
        Kind::Notes,
        [
            "oops".to_owned(),
            notes(&json!({ "requests": [PHRASAL_REQUEST] })),
        ],
    );
    lab.material.answer(Kind::Plan, [PLAN_PHRASAL]);
    lab.material.answer(Kind::Exercises, [exercise_set()]);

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
    assert_eq!(
        called,
        [NOTES_MODEL, NOTES_MODEL, MATERIAL_MODEL, MATERIAL_MODEL]
    );
    for index in calls {
        assert!(index > 0);
        let provider = if events[index].1 == NOTES_MODEL {
            CLOUD
        } else {
            ENV
        };
        assert_eq!(events[index - 1], ("wait".to_owned(), provider.to_owned()));
    }
}

#[tokio::test]
async fn no_key_in_note_or_state() {
    let logs = Logs::default();
    capture_into(&logs, async {
        let leaky = format!(
            "The provider refused the request: invalid api key {}",
            env_key()
        );
        let refused = ProviderError {
            reason: ProviderErrorReason::BadRequest,
            message: leaky,
        };
        let labs = Labs::new();
        let lab = labs.make("folder");
        lab.put(NOTE, &pending_note(started()));
        lab.put(
            STATE,
            &with_requests(vec![queued("api-1", PHRASAL_REQUEST)]),
        );
        lab.notes.always(Kind::Notes, refused.clone());
        lab.material.always(Kind::Plan, refused);

        lab.pass_for(NOTE).await;

        assert!(!lab.text(NOTE).contains(&env_key()));
        assert_ne!(meta(&lab, NOTE)["notes_error"], Json::Null);
        let last = lab.worker.last_error().expect("the status");
        assert!(!last.contains(&env_key()));

        lab.worker.enqueue_requests(&lab.root);
        lab.drain().await;

        let waiting = one(lab.state().requests);
        assert!(waiting.error.is_some());
        assert!(!lab.text(STATE).contains(&env_key()));
        let last = lab.worker.last_error().expect("the status");
        assert!(!last.contains(&env_key()));
        assert!(!logged_anywhere(&logs, &env_key()));
    })
    .await;
}

/// Spec, "Status and errors": the api logs every failure with the file it concerns.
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

        logs.clear();
        lab.put(
            STATE,
            &with_requests(vec![queued("api-1", PHRASAL_REQUEST)]),
        );
        lab.material.always(Kind::Plan, unavailable(DOWN));
        lab.worker.enqueue_requests(&lab.root);
        lab.drain().await;

        assert!(
            logs.warnings_from(TARGET)
                .iter()
                .any(|line| line.text.contains(PHRASAL_REQUEST) || line.text.contains("api-1"))
        );
    })
    .await;
}

/// The service queues a request (under the shared lock) while the Notes model answers: the
/// worker re-reads `state.json` under the lock before writing it, so neither change is lost.
#[tokio::test]
async fn state_changes_made_while_the_model_runs_are_kept() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(NOTE, &pending_note(started()));
    lab.put(STATE, &state_json(&NotebookState::default()));
    lab.notes
        .answer(Kind::Notes, [notes(&json!({"progress": {"focus": FOCUS}}))]);
    lab.material.answer(Kind::Plan, [PLAN_PHRASAL]);
    lab.material.answer(Kind::Exercises, [exercise_set()]);

    lab.worker.enqueue_notes(&lab.root, rel(NOTE));
    within(lab.notes.called()).await;
    {
        let _changing = lab.state_lock.lock().await; // as NotebookService::request_material
        let mut state = lab.state();
        tokio::time::sleep(Duration::from_millis(50)).await; // the pass goes on meanwhile
        state.requests.push(queued("api-1", PHRASAL_REQUEST));
        lab.put(STATE, &state_json(&state));
    }
    lab.drain().await;

    let state = lab.state();
    assert_eq!(state.agent_focus.as_deref(), Some(FOCUS));
    let waiting: Vec<&str> = state
        .requests
        .iter()
        .map(|request| request.id.as_str())
        .collect();
    let made: Vec<&str> = state
        .created
        .iter()
        .map(|created| created.path.as_str())
        .collect();
    assert!(
        (waiting == ["api-1"] && made.is_empty()) || (waiting.is_empty() && made == [PHRASAL_FILE]),
        "{waiting:?} {made:?}"
    );
    // Python's own outcome, pinned: the request is made after the pass.
    assert_eq!((waiting, made), (Vec::<&str>::new(), vec![PHRASAL_FILE]));
}

// ================================================================ audit of the implementation

/// `plan.key or ""` and `plan.category or "general"`, checked against Python (3.14.10): an empty
/// key names the file from the title, and an empty category is `general`.
#[tokio::test]
async fn an_empty_key_or_category_falls_back_as_python() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(
        STATE,
        &with_requests(vec![queued("a", PHRASAL_REQUEST), queued("b", "a guide")]),
    );
    lab.material.answer(
        Kind::Plan,
        [
            json!({"kind": "exercises", "title": "Phrasal Verbs Three", "key": ""}).to_string(),
            json!({"kind": "guide", "title": "Small talk", "category": "", "outline": []})
                .to_string(),
        ],
    );
    lab.material.always(Kind::Exercises, exercise_set());
    lab.material
        .answer(Kind::Guide, [guide_markdown("Small talk")]);

    lab.worker.enqueue_requests(&lab.root);
    lab.drain().await;

    let state = lab.state();
    let created: Vec<(&str, &str)> = state
        .created
        .iter()
        .map(|created| (created.path.as_str(), created.key.as_str()))
        .collect();
    assert_eq!(
        created,
        [
            ("exercises/phrasal-verbs-three.md", "phrasal-verbs-three"),
            ("guides/general/small-talk.md", "small-talk"),
        ]
    );
    assert_eq!(state.requests, []);
}

/// The guide's body is streamed, never parsed or retried: a provider failure is the request's
/// failure after one call, and any text is the guide's body. Checked against Python.
#[tokio::test]
async fn a_guide_body_is_one_call_never_retried() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(
        STATE,
        &with_requests(vec![queued("a", "a guide"), queued("b", "a guide")]),
    );
    lab.material
        .answer(Kind::Plan, [job_guide("Small talk"), job_guide("Weather")]);
    lab.material.answer(
        Kind::Guide,
        [Answer::from(unavailable(DOWN)), Answer::from("oops")],
    );

    lab.worker.enqueue_requests(&lab.root);
    lab.drain().await;

    let state = lab.state();
    let waiting: Vec<(&str, i64, Option<&str>)> = state
        .requests
        .iter()
        .map(|request| {
            (
                request.id.as_str(),
                request.attempts,
                request.error.as_deref(),
            )
        })
        .collect();
    assert_eq!(waiting, [("a", 1, Some(DOWN))]);
    assert_eq!(created_keys(&lab), ["weather"]);
    assert_eq!(lab.material.seen(Kind::Guide).len(), 2);
    assert_eq!(
        lab.text("guides/job-interviews/weather.md"),
        "---\ntype: guide\ntitle: Weather\ncategory: Job interviews\ncreated: '2026-12-01'\nrequest: a guide\n---\n\n# Weather\n\noops\n"
    );
}

/// The next set number counts only `## Set N` headings with ASCII digits followed by no word
/// character (Task 9's ruling on `set_numbers`): `## Set ٣` and `## Set 7x` are not sets, so
/// after `## Set 2` comes set 3. Python counted the Arabic-Indic `٣` and wrote set 4.
#[tokio::test]
async fn the_next_set_counts_only_ascii_set_headings_as_ruled() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    lab.put(
        PHRASAL_FILE,
        "# Mine\n\n## Set 2\n\n1. a ____.\n\n## Set \u{663}\n\n1. b ____.\n\n## Set 7x\n",
    );
    lab.put(STATE, &with_requests(vec![queued("a", PHRASAL_REQUEST)]));
    lab.material.answer(Kind::Plan, [PLAN_PHRASAL]);
    lab.material.answer(Kind::Exercises, [exercise_set()]);

    lab.worker.enqueue_requests(&lab.root);
    lab.drain().await;

    let headings: Vec<String> = lab
        .text(PHRASAL_FILE)
        .lines()
        .filter(|line| line.starts_with("## "))
        .map(str::to_owned)
        .collect();
    assert_eq!(
        headings,
        [
            "## Set 2",
            "## Set \u{663}",
            "## Set 7x",
            "## Set 3 · 2026-12-01"
        ]
    );
    let ids: Vec<String> = lab.state().items.into_iter().map(|item| item.id).collect();
    assert_eq!(
        ids,
        (1..=5)
            .map(|number| format!("phrasal-verbs/3/{number}"))
            .collect::<Vec<_>>()
    );
}

/// The coordinator's ruling: a file whose last set is numbered `i64::MAX` gets no further set
/// (Python wrote `## Set 9223372036854775808`); the request fails as a file that kept changing
/// would, and the file is left as it was.
#[tokio::test]
async fn a_file_at_the_largest_set_number_gets_no_further_set_as_ruled() {
    let labs = Labs::new();
    let lab = labs.make("folder");
    let learners = "# Mine\n\n## Set 9223372036854775807\n\n1. a ____.\n";
    lab.put(PHRASAL_FILE, learners);
    lab.put(STATE, &with_requests(vec![queued("a", PHRASAL_REQUEST)]));
    lab.material.answer(Kind::Plan, [PLAN_PHRASAL]);
    lab.material.answer(Kind::Exercises, [exercise_set()]);

    lab.worker.enqueue_requests(&lab.root);
    lab.drain().await;

    assert_eq!(lab.text(PHRASAL_FILE), learners);
    let waiting = one(lab.state().requests);
    assert_eq!(
        (waiting.attempts, waiting.error.as_deref()),
        (
            1,
            Some(
                "exercises/phrasal-verbs.md was deleted or kept changing while the exercises were written"
            )
        )
    );
    assert!(!lab.has_stopped());
}
