//! The note-taker's bookkeeping, `.tutor/state.json` (`vt_api::domain::notebook::state`), the
//! models' JSON answers (`vt_api::domain::notebook::answers`), and pydantic 2.14's lax validation
//! they rest on (`vt_api::pydantic_lax`), as the Python api has them
//! (`services/api/src/vt_api/domain/notebook/{state,answers}.py`).
//!
//! The first tests translate `tests/unit/test_notebook_state.py` and
//! `tests/unit/test_notebook_answers.py` and keep their names. Pytest's parametrized cases become
//! loops; `reconcile` answers `None` where Python returned the state it was given. Two answer
//! tests are left out: `_Strip`'s are about a model's own Python validator recursing, which no
//! Rust model has.
//!
//! The rest compare with `tests/golden/lax.json`, recorded with pydantic 2.14.1 by
//! `tests/golden/record_lax.py`:
//! - `state`: `parse_state` over `state.json` texts: strings, floats and `true` for ints, dates
//!   with a time and timestamps, extra keys, wrong versions, deep and huge JSON. Where Python read
//!   one, `dump_state` of it is Python's text byte for byte; where it refused one, the
//!   `StateError`'s text is Python's (its `json.loads` message, or the count of problems).
//! - `answers`: `parse_json_answer` over model answers (fenced, prose around, broken JSON,
//!   `null` lists, `"true"` as a bool, limits, extra keys) for the test's models and copies of the
//!   worker's (`NotesAnswer`, `CheckAnswer`, `MaterialPlan`): the value, or the message exactly.
//! - `json_errors`: one text for each message `json.loads` raises, through both.
//! - `yaml`: front matter values read by `pyyaml::load::safe_load`, then a model: the value, or
//!   every problem's `loc`, `type` and `msg` in pydantic's order (dates and datetimes from YAML,
//!   bytes, sets, timestamps, keys that are not strings).
//! - `audit_state` and `audit_yaml`, the audit's: random JSON, strings `dump_state` escapes, a
//!   version a hair under 1, dates from NaN and infinities, int strings at pydantic's limits; and
//!   every field of `_Wide` given sets, ordered maps, a list holding itself, bytes (which pydantic
//!   reads as it reads a string, for an `int` and a `bool` too), ints and floats past `i64`, NaN,
//!   timestamps, and date-only strings for a `datetime` (naive, as pydantic reads them). Ints past
//!   `i64` for an `int` field are left out (the ruling below).
//!
//! The models here are built with `pydantic_lax`'s readers, each a
//! `fn(&Value, Vec<Loc>) -> Result<T, Vec<Issue>>`: `string`, `constrained_string(min, max,
//! strip)`, `boolean`, `integer`, `date`, `datetime`, `list_of(min, max, item)`,
//! `literal(values)`, `nullable(read)`; and `model(value, loc, name, fields, extra)`, whose
//! `required` and `optional` read the fields in declaration order and whose `finish` adds the
//! problems with the keys (`extra_forbidden`, `invalid_key`) and answers the extra entries
//! `Extra::Allow` keeps. A model's value is compared as JSON, a date as `{"date": …}` and a
//! datetime as `{"datetime": isoformat}`.
//!
//! The rulings pinned here, not Python's behaviour:
//! - A `state.json` the Rust JSON reader refuses (nesting past 1000 levels, an integer past 4300
//!   digits) is a `StateError`, so the state is rebuilt: Python let `RecursionError` or
//!   `ValueError` out (a 500), or, between 1000 levels and its own limit, refused it as the schema
//!   does.
//! - An integer past `i64` is pydantic's `int_parsing_size` for an `int` field, so a `StateError`
//!   in `state.json`: the api's fields are `i64`, where Python's ints have no bound.
//! - A negative int key sits in a problem's `loc` as its digits (`Loc::Key`): `Loc::Index` holds
//!   a `usize`.
//! - The text of those `StateError`s is not pinned.

use std::collections::HashSet;
use std::sync::LazyLock;

use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{Map, Value as Json, json};
use vt_api::domain::notebook::answers::{AnswerParseError, parse_json_answer};
use vt_api::domain::notebook::state::{
    CreatedFile, ExerciseItemRecord, FailedRequest, MaterialKind, NotebookState, QueuedRequest,
    RequestSource, STATE_VERSION, dump_state, parse_state, reconcile, was_deleted,
};
use vt_api::pydantic_lax::{
    Extra, boolean, constrained_string, date, datetime, integer, list_of, literal, model, nullable,
    string,
};
use vt_api::pydatetime::PyDateTime;
use vt_api::pyyaml::Value;
use vt_api::pyyaml::load::safe_load;
use vt_contracts::library::Verdict;
use vt_contracts::validate::{Issue, Loc};

const GOLDEN_TEXT: &str = include_str!("golden/lax.json");

type Read<T> = Result<T, Vec<Issue>>;

// ---------------------------------------------------------------- the state fixtures

fn day(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).expect("a real day")
}

fn past_simple() -> CreatedFile {
    CreatedFile {
        path: "exercises/past-simple-irregular.md".to_owned(),
        kind: MaterialKind::Exercises,
        key: "past-simple-irregular".to_owned(),
        created: day(2026, 12, 1),
    }
}

fn interviews() -> CreatedFile {
    CreatedFile {
        path: "guides/job-interviews/talking-about-experience.md".to_owned(),
        kind: MaterialKind::Guide,
        key: "talking-about-experience".to_owned(),
        created: day(2026, 12, 2),
    }
}

fn articles() -> CreatedFile {
    CreatedFile {
        path: "exercises/articles.md".to_owned(),
        kind: MaterialKind::Exercises,
        key: "articles".to_owned(),
        created: day(2026, 11, 28),
    }
}

fn item(path: &str, key: &str, set: i64, number: i64) -> ExerciseItemRecord {
    ExerciseItemRecord {
        id: format!("{key}/{set}/{number}"),
        path: path.to_owned(),
        set,
        number,
        prompt: "Yesterday I ____ (go) to the office.".to_owned(),
        answers: vec!["went".to_owned()],
        verdict: None,
    }
}

fn full_state() -> NotebookState {
    let mut judged = item(&past_simple().path, &past_simple().key, 1, 2);
    judged.verdict = Some(Verdict::Right);
    NotebookState {
        created: vec![past_simple(), interviews()],
        deleted: vec![articles()],
        items: vec![
            item(&past_simple().path, &past_simple().key, 1, 1),
            judged,
            item("exercises/phrasal-verbs.md", "phrasal-verbs", 2, 1),
        ],
        requests: vec![
            QueuedRequest {
                id: "r1".to_owned(),
                text: "ejercicios de phrasal verbs".to_owned(),
                source: RequestSource::Conversation,
                attempts: 0,
                error: None,
            },
            QueuedRequest {
                id: "r2".to_owned(),
                text: "a guide on «false friends»".to_owned(),
                source: RequestSource::Api,
                attempts: 2,
                error: Some("The provider answered 503.".to_owned()),
            },
        ],
        failed: vec![FailedRequest {
            id: "r0".to_owned(),
            text: "un poema".to_owned(),
            error: "The answer was not valid JSON.".to_owned(),
        }],
        agent_focus: Some("Irregular past forms when telling stories.".to_owned()),
        agent_advice: Some(vec![
            "Before each answer, think of the verb's past form first.".to_owned(),
        ]),
    }
}

fn paths(paths: &[&str]) -> HashSet<String> {
    paths.iter().map(|path| (*path).to_owned()).collect()
}

fn parsed(text: &str) -> NotebookState {
    match parse_state(text) {
        Ok(state) => state,
        Err(error) => panic!("{text:?} is refused: {error}"),
    }
}

// ---------------------------------------------------------------- test_notebook_state.py

#[test]
fn test_a_new_state_is_empty_at_the_current_version() {
    let state = NotebookState::default();
    assert_eq!(STATE_VERSION, 1);
    assert_eq!(state.created, []);
    assert_eq!(state.deleted, []);
    assert_eq!(state.items, []);
    assert_eq!(state.requests, []);
    assert_eq!(state.failed, []);
    assert_eq!(state.agent_focus, None);
    assert_eq!(state.agent_advice, None);
    assert!(dump_state(&state).starts_with("{\n  \"version\": 1,\n"));
}

#[test]
fn test_state_round_trip_and_reconcile() {
    let state = full_state();
    assert_eq!(parsed(&dump_state(&state)), state);

    let existing = paths(&[
        &interviews().path,
        "exercises/phrasal-verbs.md",
        "sessions/2026-12-01-1530.md",
    ]);
    let reconciled = reconcile(&state, &existing).expect("files are gone");
    assert_eq!(reconciled.created, vec![interviews()]);
    assert_eq!(reconciled.deleted, vec![articles(), past_simple()]);
    let kept: Vec<&str> = reconciled
        .items
        .iter()
        .map(|item| item.path.as_str())
        .collect();
    assert_eq!(kept, ["exercises/phrasal-verbs.md"]);
    assert!(was_deleted(
        &reconciled,
        MaterialKind::Exercises,
        &past_simple().key
    ));
    assert!(!was_deleted(
        &reconciled,
        MaterialKind::Guide,
        &interviews().key
    ));

    assert!(parse_state("{").is_err());
    assert!(parse_state(r#"{"version": 2}"#).is_err());
}

#[test]
fn test_dump_is_json_indented_by_two() {
    let text = dump_state(&full_state());
    let read: Json = serde_json::from_str(&text).expect("the dump is JSON");
    assert_eq!(read["version"], 1);
    assert!(text.starts_with("{\n  \"version\": 1,\n"), "{text}");
}

#[test]
fn test_dump_of_an_empty_state_round_trips() {
    let empty = NotebookState::default();
    assert_eq!(parsed(&dump_state(&empty)), empty);
}

#[test]
fn test_parse_state_rejects_what_the_schema_does_not_allow() {
    let texts = [
        "",
        "[]",
        "null",
        r#""state""#,
        r#"{"version": 1"#,
        r#"{"version": 1, "created": "exercises/a.md"}"#,
        r#"{"version": 1, "created": [{"path": "exercises/a.md", "kind": "poem", "key": "a", "created": "2026-12-01"}]}"#,
        r#"{"version": 1, "requests": [{"id": "r1", "text": "x", "source": "email"}]}"#,
        r#"{"version": 1, "items": [{"id": "a/1/1", "path": "exercises/a.md", "set": 1, "number": 1, "prompt": "p", "answers": ["x"], "verdict": "maybe"}]}"#,
    ];
    for text in texts {
        assert!(parse_state(text).is_err(), "{text:?} is read");
    }
}

#[test]
fn test_reconcile_keeps_everything_when_every_file_is_there() {
    let existing = paths(&[
        &past_simple().path,
        &interviews().path,
        "exercises/phrasal-verbs.md",
    ]);
    assert_eq!(reconcile(&full_state(), &existing), None);
}

#[test]
fn test_reconcile_keeps_the_queue_and_the_agent_values() {
    let state = full_state();
    let reconciled = reconcile(&state, &HashSet::new()).expect("every file is gone");
    assert_eq!(reconciled.created, []);
    assert_eq!(
        reconciled.deleted,
        vec![articles(), past_simple(), interviews()]
    );
    assert_eq!(reconciled.items, []);
    assert_eq!(reconciled.requests, state.requests);
    assert_eq!(reconciled.failed, state.failed);
    assert_eq!(reconciled.agent_focus, state.agent_focus);
    assert_eq!(reconciled.agent_advice, state.agent_advice);
}

#[test]
fn test_reconcile_is_idempotent() {
    let existing = paths(&[&interviews().path]);
    let once = reconcile(&full_state(), &existing).expect("files are gone");
    assert_eq!(reconcile(&once, &existing), None);
}

#[test]
fn test_was_deleted_matches_kind_and_key() {
    let state = reconcile(&full_state(), &paths(&[&past_simple().path])).expect("files are gone");
    assert!(was_deleted(&state, MaterialKind::Guide, &interviews().key));
    assert!(was_deleted(
        &state,
        MaterialKind::Exercises,
        &articles().key
    ));
    assert!(!was_deleted(
        &state,
        MaterialKind::Exercises,
        &interviews().key
    ));
    assert!(!was_deleted(
        &state,
        MaterialKind::Guide,
        &past_simple().key
    ));
    assert!(!was_deleted(
        &state,
        MaterialKind::Exercises,
        &past_simple().key
    ));
    assert!(!was_deleted(
        &NotebookState::default(),
        MaterialKind::Exercises,
        "anything"
    ));
}

#[test]
fn test_parse_state_of_an_empty_object_is_a_new_state() {
    for text in ["{}", r#"{"version": 1}"#, "  {\"version\": 1}\n\n"] {
        assert_eq!(parsed(text), NotebookState::default(), "{text:?}");
    }
}

#[test]
fn test_parse_state_rejects_more_than_the_schema_allows() {
    let texts = [
        r#"{"version": 1, "future_key": true}"#,
        r#"{"version": "1"}"#,
        r#"{"version": 0}"#,
        r#"{"version": 1, "created": [{"path": "exercises/a.md", "kind": "exercises", "key": "a", "created": "yesterday"}]}"#,
    ];
    for text in texts {
        assert!(parse_state(text).is_err(), "{text:?} is read");
    }
}

#[test]
fn test_dump_keeps_text_readable_and_ends_with_a_newline() {
    let text = dump_state(&full_state());
    assert!(text.contains("«false friends»"), "{text}");
    assert!(text.ends_with("}\n"), "{text}");
    assert!(text.contains(r#""created": "2026-12-01""#), "{text}");
}

#[test]
fn test_reconcile_does_not_change_the_state_it_is_given() {
    let state = full_state();
    let snapshot = state.clone();
    let _ = reconcile(&state, &HashSet::new());
    assert_eq!(state, snapshot);
}

#[test]
fn test_reconcile_drops_items_of_a_missing_file_the_agent_did_not_create() {
    let state = full_state();
    let existing = paths(&[&past_simple().path, &interviews().path]);
    let reconciled = reconcile(&state, &existing).expect("an item's file is gone");
    assert_eq!(reconciled.created, state.created);
    assert_eq!(reconciled.deleted, state.deleted);
    let kept: Vec<&str> = reconciled
        .items
        .iter()
        .map(|item| item.path.as_str())
        .collect();
    assert_eq!(
        kept,
        [past_simple().path.as_str(), past_simple().path.as_str()]
    );
}

// ---------------------------------------------------------------- the models

fn date_json(date: NaiveDate) -> Json {
    json!({ "date": date.to_string() })
}

fn datetime_json(datetime: &PyDateTime) -> Json {
    json!({ "datetime": datetime.isoformat('T') })
}

/// A value kept by `Extra::Allow`, as the golden writes it.
fn value_json(value: &Value) -> Json {
    match value {
        Value::Null => Json::Null,
        Value::Bool(flag) => json!(flag),
        Value::Int(digits) => serde_json::from_str(digits).expect("digits"),
        Value::Float(float) => json!(float),
        Value::Str(text) => json!(text),
        Value::Date(date) => date_json(*date),
        Value::DateTime(datetime) => datetime_json(datetime),
        Value::Seq(items) => Json::Array(items.iter().map(value_json).collect()),
        Value::Map(entries) => Json::Object(
            entries
                .iter()
                .map(|(key, value)| (key.py_str(), value_json(value)))
                .collect(),
        ),
        other => panic!("no JSON for {}", other.py_str()),
    }
}

/// `_Item`: `answer: str`.
fn answer_item(value: &Value, loc: Vec<Loc>) -> Read<Json> {
    let mut fields = model(value, loc, "_Item", &["answer"], Extra::Ignore)?;
    let answer = fields.required("answer", string);
    fields.finish()?;
    Ok(json!({ "answer": answer }))
}

/// `_Answer`: `title: str`, `count: int`, `items: list[_Item] = []`.
fn answer(value: &Value, loc: Vec<Loc>) -> Read<Json> {
    let mut fields = model(
        value,
        loc,
        "_Answer",
        &["title", "count", "items"],
        Extra::Ignore,
    )?;
    let title = fields.required("title", string);
    let count = fields.required("count", integer);
    let items = fields.optional("items", Vec::new(), list_of(0, None, answer_item));
    fields.finish()?;
    Ok(json!({ "title": title, "count": count, "items": items }))
}

/// `_Wide`: every reader once.
fn wide(value: &Value, loc: Vec<Loc>) -> Read<Json> {
    let names = &[
        "name", "flag", "count", "when", "at", "kind", "tags", "scores",
    ];
    let mut fields = model(value, loc, "_Wide", names, Extra::Ignore)?;
    let name = fields.required("name", constrained_string(1, Some(10), true));
    let flag = fields.required("flag", boolean);
    let count = fields.optional("count", 0, integer);
    let when = fields.required("when", date);
    let at = fields.optional("at", None, nullable(datetime));
    let kind = fields.optional("kind", "exercises", literal(&["exercises", "guide"]));
    let tags = fields.optional("tags", None, nullable(list_of(0, None, string)));
    let scores = fields.optional("scores", vec![0], list_of(1, Some(3), integer));
    fields.finish()?;
    Ok(json!({
        "name": name,
        "flag": flag,
        "count": count,
        "when": when.map(date_json),
        "at": at.flatten().as_ref().map(datetime_json),
        "kind": kind,
        "tags": tags,
        "scores": scores,
    }))
}

/// `_Forbid`: `extra="forbid"`, `id: str`, `n: int = 0`.
fn forbid(value: &Value, loc: Vec<Loc>) -> Read<Json> {
    let mut fields = model(value, loc, "_Forbid", &["id", "n"], Extra::Forbid)?;
    let id = fields.required("id", string);
    let n = fields.optional("n", 0, integer);
    let extras = fields.finish()?;
    assert!(extras.is_empty(), "Extra::Forbid keeps nothing");
    Ok(json!({ "id": id, "n": n }))
}

/// `_Allow`: `extra="allow"`, `id: str`; `model_dump` adds the extra entries after the fields.
fn allow(value: &Value, loc: Vec<Loc>) -> Read<Json> {
    let mut fields = model(value, loc, "_Allow", &["id"], Extra::Allow)?;
    let id = fields.required("id", string);
    let extras = fields.finish()?;
    let mut dumped = Map::new();
    dumped.insert("id".to_owned(), json!(id));
    for (key, value) in &extras {
        dumped.insert(key.clone(), value_json(value));
    }
    Ok(Json::Object(dumped))
}

/// The worker's `_null_is_empty`: a `mode="before"` validator making `null` an empty list.
fn null_is_empty<T>(
    read: impl Fn(&Value, Vec<Loc>) -> Read<Vec<T>>,
) -> impl Fn(&Value, Vec<Loc>) -> Read<Vec<T>> {
    move |value, loc| {
        if matches!(value, Value::Null) {
            Ok(Vec::new())
        } else {
            read(value, loc)
        }
    }
}

/// `MistakeAnswer`.
fn mistake(value: &Value, loc: Vec<Loc>) -> Read<Json> {
    let names = &["key", "label", "examples"];
    let mut fields = model(value, loc, "MistakeAnswer", names, Extra::Ignore)?;
    let key = fields.required("key", string);
    let label = fields.required("label", string);
    let examples = fields.optional("examples", Vec::new(), list_of(0, Some(5), string));
    fields.finish()?;
    Ok(json!({ "key": key, "label": label, "examples": examples }))
}

/// `VocabularyAnswer`.
fn vocabulary(value: &Value, loc: Vec<Loc>) -> Read<Json> {
    let names = &["term", "meaning", "example"];
    let mut fields = model(value, loc, "VocabularyAnswer", names, Extra::Ignore)?;
    let term = fields.required("term", string);
    let meaning = fields.required("meaning", string);
    let example = fields.optional("example", String::new(), string);
    fields.finish()?;
    Ok(json!({ "term": term, "meaning": meaning, "example": example }))
}

/// `VerdictAnswer`.
fn verdict(value: &Value, loc: Vec<Loc>) -> Read<Json> {
    let names = &["item", "correct", "explanation"];
    let mut fields = model(value, loc, "VerdictAnswer", names, Extra::Ignore)?;
    let item = fields.required("item", string);
    let correct = fields.required("correct", boolean);
    let explanation = fields.optional("explanation", String::new(), string);
    fields.finish()?;
    Ok(json!({ "item": item, "correct": correct, "explanation": explanation }))
}

/// `GoalClose`.
fn goal_close(value: &Value, loc: Vec<Loc>) -> Read<Json> {
    let mut fields = model(value, loc, "GoalClose", &["id", "status"], Extra::Ignore)?;
    let id = fields.required("id", string);
    let status = fields.required("status", literal(&["done", "dropped"]));
    fields.finish()?;
    Ok(json!({ "id": id, "status": status }))
}

fn progress_ops_default() -> Json {
    json!({ "add_goals": [], "close_goals": [], "focus": null, "advice": null })
}

/// `ProgressOps`.
fn progress_ops(value: &Value, loc: Vec<Loc>) -> Read<Json> {
    let names = &["add_goals", "close_goals", "focus", "advice"];
    let mut fields = model(value, loc, "ProgressOps", names, Extra::Ignore)?;
    let add_goals = fields.optional("add_goals", Vec::new(), list_of(0, Some(2), string));
    let close_goals = fields.optional("close_goals", Vec::new(), list_of(0, None, goal_close));
    let focus = fields.optional("focus", None, nullable(string));
    let advice = fields.optional("advice", None, nullable(list_of(0, Some(5), string)));
    fields.finish()?;
    Ok(json!({
        "add_goals": add_goals,
        "close_goals": close_goals,
        "focus": focus.flatten(),
        "advice": advice.flatten(),
    }))
}

/// `NotesAnswer`.
fn notes(value: &Value, loc: Vec<Loc>) -> Read<Json> {
    let names = &[
        "title",
        "summary",
        "topic",
        "mistakes",
        "vocabulary",
        "progress",
        "verdicts",
        "requests",
    ];
    let mut fields = model(value, loc, "NotesAnswer", names, Extra::Ignore)?;
    let title = fields.required("title", constrained_string(1, Some(120), true));
    let summary = fields.required("summary", constrained_string(0, Some(600), false));
    let topic = fields.required("topic", string);
    let mistakes = fields.optional(
        "mistakes",
        Vec::new(),
        null_is_empty(list_of(0, Some(10), mistake)),
    );
    let vocabulary = fields.optional(
        "vocabulary",
        Vec::new(),
        null_is_empty(list_of(0, Some(15), vocabulary)),
    );
    let progress = fields.optional("progress", progress_ops_default(), progress_ops);
    let verdicts = fields.optional(
        "verdicts",
        Vec::new(),
        null_is_empty(list_of(0, None, verdict)),
    );
    let requests = fields.optional(
        "requests",
        Vec::new(),
        null_is_empty(list_of(0, Some(5), string)),
    );
    fields.finish()?;
    Ok(json!({
        "title": title,
        "summary": summary,
        "topic": topic,
        "mistakes": mistakes,
        "vocabulary": vocabulary,
        "progress": progress,
        "verdicts": verdicts,
        "requests": requests,
    }))
}

/// `CheckAnswer`.
fn check(value: &Value, loc: Vec<Loc>) -> Read<Json> {
    let mut fields = model(value, loc, "CheckAnswer", &["verdicts"], Extra::Ignore)?;
    let verdicts = fields.optional(
        "verdicts",
        Vec::new(),
        null_is_empty(list_of(0, None, verdict)),
    );
    fields.finish()?;
    Ok(json!({ "verdicts": verdicts }))
}

/// `MaterialPlan`.
fn plan(value: &Value, loc: Vec<Loc>) -> Read<Json> {
    let names = &["kind", "title", "key", "category", "outline"];
    let mut fields = model(value, loc, "MaterialPlan", names, Extra::Ignore)?;
    let kind = fields.required("kind", literal(&["exercises", "guide"]));
    let title = fields.required("title", constrained_string(1, Some(120), false));
    let key = fields.optional("key", None, nullable(string));
    let category = fields.optional("category", None, nullable(string));
    let outline = fields.optional("outline", Vec::new(), list_of(0, Some(12), string));
    fields.finish()?;
    Ok(json!({
        "kind": kind,
        "title": title,
        "key": key.flatten(),
        "category": category.flatten(),
        "outline": outline,
    }))
}

type ModelFn = fn(&Value, Vec<Loc>) -> Read<Json>;

/// `record_lax.py`'s `MODELS`.
fn model_named(name: &str) -> ModelFn {
    match name {
        "_Answer" => answer,
        "_Wide" => wide,
        "_Forbid" => forbid,
        "_Allow" => allow,
        "NotesAnswer" => notes,
        "CheckAnswer" => check,
        "MaterialPlan" => plan,
        other => panic!("no model {other}"),
    }
}

/// `parse_json_answer(raw, model)`, the value as JSON.
fn read_answer(raw: &str, read: ModelFn) -> Result<Json, AnswerParseError> {
    parse_json_answer(raw, |value: &Value| read(value, Vec::new()))
}

// ---------------------------------------------------------------- test_notebook_answers.py

const BARE: &str = r#"{"title": "Práctica", "count": 2}"#;

fn expected() -> Json {
    json!({ "title": "Práctica", "count": 2, "items": [] })
}

/// The message, checked to be one line under 300 characters.
fn short_line(error: &AnswerParseError) -> &str {
    let message = error.0.as_str();
    assert_ne!(message, "");
    assert!(!message.contains('\n'), "{message:?}");
    assert!(message.chars().count() < 300, "{message:?}");
    message
}

fn failure(raw: &str, read: ModelFn) -> AnswerParseError {
    match read_answer(raw, read) {
        Ok(value) => panic!("{raw:?} reads as {value}"),
        Err(error) => error,
    }
}

#[test]
fn test_parse_json_answer_tolerates_wrapping() {
    let raws = [
        BARE.to_owned(),
        format!("```json\n{BARE}\n```"),
        format!("```\n{BARE}\n```\n"),
        format!("Sure! Here is the JSON you asked for: {BARE} Let me know if you need more."),
        format!("Here it is:\n\n```json\n{BARE}\n```\n\nHope it helps."),
        r#"{"title": "a } and { inside", "count": 2}"#.to_owned(),
    ];
    for raw in &raws {
        let read = match read_answer(raw, answer) {
            Ok(read) => read,
            Err(error) => panic!("{raw:?}: {}", error.0),
        };
        assert_eq!(read["count"], 2, "{raw:?}");
        if raw.starts_with(r#"{"title": "a }"#) {
            assert_eq!(read["title"], "a } and { inside");
        } else {
            assert_eq!(read, expected(), "{raw:?}");
        }
    }
}

#[test]
fn test_parse_json_answer_validates_nested_models() {
    let raw = r#"{"title": "T", "count": 1, "items": [{"answer": "went"}]}"#;
    let read = read_answer(raw, answer).map_err(|error| error.0);
    assert_eq!(
        read.map(|read| read["items"].clone()),
        Ok(json!([{ "answer": "went" }]))
    );
}

#[test]
fn test_parse_json_answer_without_an_object_fails() {
    for raw in ["nothing", "", "}{", "```json\n```"] {
        short_line(&failure(raw, answer));
    }
}

#[test]
fn test_parse_json_answer_names_a_missing_field() {
    let error = failure(r#"{"title": "T"}"#, answer);
    assert!(short_line(&error).contains("count"));
}

#[test]
fn test_parse_json_answer_names_a_nested_missing_field() {
    let raw = r#"{"title": "T", "count": 1, "items": [{"answer": "went"}, {}]}"#;
    let error = failure(raw, answer);
    assert!(short_line(&error).contains("answer"));
}

#[test]
fn test_every_failure_is_one_short_line() {
    let many: Vec<String> = (0..200).map(|i| format!(r#"{{"wrong": {i}}}"#)).collect();
    let raws = [
        r#"{"title": "T", "count": }"#.to_owned(),
        r#"{"title": "T", "count": 2,}"#.to_owned(),
        "{'title': 'T', 'count': 2}".to_owned(),
        r#"{"title": "T", "count": "two\nlines\nof\ntext"}"#.to_owned(),
        format!(r#"{{"title": "T", "count": "{}"}}"#, "x".repeat(2000)),
        format!(
            r#"{{"title": "T", "count": 1, "items": [{}]}}"#,
            many.join(", ")
        ),
        format!("{{{}}}", "\n".repeat(50)),
    ];
    for raw in &raws {
        short_line(&failure(raw, answer));
    }
}

#[test]
fn test_an_unclosed_fence_still_parses() {
    let read = read_answer(&format!("```json\n{BARE}\n"), answer).map_err(|error| error.0);
    assert_eq!(read, Ok(expected()));
}

#[test]
fn test_parse_json_answer_ignores_extra_fields_unless_the_model_forbids_them() {
    let raw = r#"{"title": "Práctica", "count": 2, "mood": "x"}"#;
    assert_eq!(
        read_answer(raw, answer).map_err(|error| error.0),
        Ok(expected())
    );
}

#[test]
fn test_the_message_names_a_badly_typed_field() {
    let error = failure(r#"{"title": "T", "count": "two"}"#, answer);
    assert!(short_line(&error).starts_with("count"));
}

#[test]
fn test_the_message_names_the_first_problem_and_counts_the_rest() {
    let error = failure(r#"{"title": 5}"#, answer);
    let message = short_line(&error);
    assert!(message.starts_with("title"), "{message}");
    assert!(message.contains("1 more"), "{message}");
}

#[test]
fn test_more_malformed_answers_fail_with_one_short_line() {
    let raws = [
        format!("{BARE}\n{BARE}"),
        r#"{"title": "T", "count": NaN}"#.to_owned(),
        r#"{"title": "T" "count": 2}"#.to_owned(),
    ];
    for raw in &raws {
        short_line(&failure(raw, answer));
    }
}

#[test]
fn test_degenerate_answers_still_raise_answer_parse_error() {
    let raws = [
        format!(r#"{{"title": "T", "count": 1{}}}"#, "0".repeat(5_000)),
        format!(
            r#"{{"title": "T", "count": 1, "items": {}{}}}"#,
            "[".repeat(500_000),
            "]".repeat(500_000)
        ),
    ];
    for raw in &raws {
        let error = failure(raw, answer);
        assert_eq!(
            short_line(&error),
            "The JSON is too large or too deeply nested to read."
        );
    }
}

#[test]
fn a_state_file_python_could_not_read_is_rebuilt() {
    // 100,000 levels: Python's `json` raised `RecursionError` out of `parse_state` (a 500);
    // here a `StateError`, so the state is rebuilt (ruling). `record_lax.py` checks Python's.
    let text = format!(
        r#"{{"created": {}{}}}"#,
        "[".repeat(100_000),
        "]".repeat(100_000)
    );
    assert!(parse_state(&text).is_err());
}

/// `json.loads`'s message where an error comes right after a list or dict closes, inside one, or
/// 1000 levels down: the reader keeps its open lists and dicts on a stack of its own, and must
/// say what Python's recursive scanner said. The texts and messages are Python 3.14's.
const JSON_ERRORS_AROUND_NESTING: [(&str, &str); 25] = [
    ("[[1]x]", "Expecting ',' delimiter"),
    (r#"{"a": {"b": 1}x}"#, "Expecting ',' delimiter"),
    ("[[1],]", "Illegal trailing comma before end of array"),
    (
        r#"{"a": {"b": 1},}"#,
        "Illegal trailing comma before end of object",
    ),
    ("[[1]", "Expecting ',' delimiter"),
    (r#"{"a": [1]"#, "Expecting ',' delimiter"),
    (
        r#"[{"a": 1,}]"#,
        "Illegal trailing comma before end of object",
    ),
    (
        r#"{"a": [[1,]]}"#,
        "Illegal trailing comma before end of array",
    ),
    ("[[], {} x]", "Expecting ',' delimiter"),
    (r#"[{"a": 1} {"b": 2}]"#, "Expecting ',' delimiter"),
    (r#"{"a": {"b" 1}}"#, "Expecting ':' delimiter"),
    (
        r#"{"a": {1: 2}}"#,
        "Expecting property name enclosed in double quotes",
    ),
    (
        r#"{"a": {"b": 1, }}"#,
        "Illegal trailing comma before end of object",
    ),
    ("[[[]]]]", "Extra data"),
    (r#"{"a": [}"#, "Expecting value"),
    (r#"{"a": {"b": }}"#, "Expecting value"),
    (
        "[[1] , [2] ,]",
        "Illegal trailing comma before end of array",
    ),
    ("[{}, ]", "Illegal trailing comma before end of array"),
    (
        r#"{"a": [] , }"#,
        "Illegal trailing comma before end of object",
    ),
    ("[[]", "Expecting ',' delimiter"),
    (r#"{"a": {}"#, "Expecting ',' delimiter"),
    (
        r#"[{"a": [1, {"b": [2,]}]}]"#,
        "Illegal trailing comma before end of array",
    ),
    (
        r#"{"a": {"b": {"c": 1} , "d": [] ,}}"#,
        "Illegal trailing comma before end of object",
    ),
    ("[[] [] ]", "Expecting ',' delimiter"),
    (
        r#"{"a": 1, "a": {"b": 1,}}"#,
        "Illegal trailing comma before end of object",
    ),
];

/// Texts 1000 levels deep with an error at the bottom or just after, and Python 3.14's message.
fn deep_json_errors() -> [(String, &'static str); 5] {
    [
        (
            format!("{}1,]{}", "[".repeat(1000), "]".repeat(999)),
            "Illegal trailing comma before end of array",
        ),
        (format!("{}x", "[".repeat(1000)), "Expecting value"),
        (
            format!(
                r#"{}{{"b": 1,}}{}"#,
                r#"{"a": "#.repeat(999),
                "}".repeat(999)
            ),
            "Illegal trailing comma before end of object",
        ),
        (
            format!("{}[1]x{}", "[".repeat(999), "]".repeat(998)),
            "Expecting ',' delimiter",
        ),
        (
            format!("{}{}x", "[".repeat(1000), "]".repeat(1000)),
            "Extra data",
        ),
    ]
}

#[test]
fn json_errors_around_nested_lists_and_dicts_read_as_python() {
    let deep = deep_json_errors();
    let cases = JSON_ERRORS_AROUND_NESTING
        .into_iter()
        .chain(deep.iter().map(|(text, msg)| (text.as_str(), *msg)));
    let mut wrong = Vec::new();
    for (text, msg) in cases {
        let expected = format!("state.json is not valid JSON: {msg}");
        match parse_state(text) {
            Ok(_) => wrong.push(format!("{:?}: read", short(text))),
            Err(error) if error.to_string() != expected => wrong.push(format!(
                "{:?}: {:?} where Python says {msg:?}",
                short(text),
                error.to_string()
            )),
            Err(_) => {}
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// More than 1000 lists or dicts open at once is too deep, whether the innermost is empty or not,
/// and before whatever error follows it.
#[test]
fn json_1001_levels_deep_is_too_deep_to_read() {
    let too_deep = "state.json is too large or too deeply nested to read.";
    for text in [
        format!("{}{}", "[".repeat(1001), "]".repeat(1001)),
        format!("{}1{}", "[".repeat(1001), "]".repeat(1001)),
        format!("{}x", "[".repeat(1001)),
        format!("{}1,]", "[".repeat(1001)),
        format!("{}{{}}{}", r#"{"a": "#.repeat(1000), "}".repeat(1000)),
        format!(
            r#"{}{{"b": 1}}{}"#,
            r#"{"a": "#.repeat(1000),
            "}".repeat(1000)
        ),
        format!(r#"{}{{"b": 1,}}"#, r#"{"a": "#.repeat(1000)),
    ] {
        let error = parse_state(&text).map(|_| ()).expect_err("too deep");
        assert_eq!(error.to_string(), too_deep, "{:?}", short(&text));
    }
}

/// Set in a child: its `child_*` test runs.
const CHILD: &str = "VT_NOTEBOOK_STATE_CHILD";

/// The stacks of [`child_state_and_answers_1000_deep`]'s threads, as `RUST_MIN_STACK` sets them:
/// smaller than the 2 MiB of tokio's workers, which read the models' answers and `state.json`.
/// Windows' debug legs (measured by `llvm-cov`) take several times Linux's stack per call; a text
/// 1000 levels deep took more than 1 MiB here on Linux. Off Windows, a quarter of a mebibyte; on
/// Windows, whose debug frames are bigger, half the default.
const SMALL_STACK: &str = if cfg!(windows) { "1048576" } else { "262144" };

#[test]
fn state_and_answers_1000_deep_fit_in_a_small_stack() {
    // In a child process: a stack that overflows aborts the process.
    let test = "child_state_and_answers_1000_deep";
    let output = std::process::Command::new(std::env::current_exe().expect("the test binary"))
        .args([test, "--exact", "--ignored", "--test-threads=1"])
        .env(CHILD, "1")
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
#[ignore = "run by state_and_answers_1000_deep_fit_in_a_small_stack, in a child process"]
fn child_state_and_answers_1000_deep() {
    // JSON 1000 levels deep is read (1001 is not): what is made of it for the models
    // (`pyyaml::Value`), their lax validation and what drops it must not take the stack per
    // level, in a field the model reads and in one it ignores.
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    let deep = |depth: usize| format!("{}{}", "[".repeat(depth), "]".repeat(depth));

    let state = parse_state(&format!(r#"{{"created": {}}}"#, deep(999)))
        .map(|_| ())
        .expect_err("not a date");
    assert_eq!(
        state.to_string(),
        "state.json does not match its schema (1 problems)."
    );

    let read = read_answer(
        &format!(r#"{{"title": "T", "count": 2, "extra": {}}}"#, deep(999)),
        answer,
    );
    assert_eq!(read, Ok(json!({"title": "T", "count": 2, "items": []})));

    let refused = failure(
        &format!(r#"{{"title": "T", "count": 2, "items": {}}}"#, deep(999)),
        answer,
    );
    assert_eq!(
        refused.0,
        "items.0: Input should be a valid dictionary or instance of _Item"
    );
}

// ---------------------------------------------------------------- the golden

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Golden {
    versions: Versions,
    state: Vec<StateCase>,
    answers: Vec<AnswerCase>,
    json_errors: Vec<JsonErrorCase>,
    yaml: Vec<YamlCase>,
    audit_state: Vec<StateCase>,
    audit_yaml: Vec<YamlCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Versions {
    pydantic: String,
    python: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StateCase {
    name: String,
    text: String,
    /// Refused here where Python read it (ruling): the text of the `StateError` is not pinned.
    rust_refuses: bool,
    /// `dump_state` of what Python read.
    dump: Option<String>,
    /// `str()` of Python's `StateError`.
    error: Option<String>,
    /// The schema's first problem, `[loc, type, msg]`, and how many there were.
    first: Option<Json>,
    count: Option<usize>,
    /// The exception Python let out instead (`ValueError`, `RecursionError`).
    escaped: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AnswerCase {
    name: String,
    model: String,
    raw: String,
    value: Option<Json>,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JsonErrorCase {
    name: String,
    text: String,
    /// `JSONDecodeError.msg`.
    msg: String,
    /// `str()` of `parse_state`'s `StateError`.
    state: String,
    /// `str()` of `parse_json_answer(text, _Answer)`'s `AnswerParseError`.
    answer: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct YamlCase {
    name: String,
    model: String,
    text: String,
    value: Option<Json>,
    /// Every problem, `[loc, type, msg]`, in pydantic's order.
    errors: Option<Vec<(Vec<Json>, String, String)>>,
}

static GOLDEN: LazyLock<Golden> =
    LazyLock::new(|| serde_json::from_str(GOLDEN_TEXT).expect("the golden reads"));

fn short(text: &str) -> String {
    let mut shown: String = text.chars().take(60).collect();
    if shown.len() < text.len() {
        shown.push('…');
    }
    shown
}

fn loc_of(parts: &[Json]) -> Vec<Loc> {
    parts
        .iter()
        .map(|part| match part {
            Json::String(key) => Loc::Key(key.clone()),
            // A negative int key sits in `loc` as its digits (ruling: `Loc::Index` holds a `usize`).
            Json::Number(index) => index
                .as_u64()
                .and_then(|index| usize::try_from(index).ok())
                .map_or_else(|| Loc::Key(index.to_string()), Loc::Index),
            other => panic!("a loc part {other}"),
        })
        .collect()
}

fn report(wrong: &[String], total: usize) {
    assert!(
        wrong.is_empty(),
        "{} of {total} cases differ from Python:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn the_golden_is_pydantic_2_14_1_on_python_3_14_10() {
    assert_eq!(GOLDEN.versions.pydantic, "2.14.1");
    assert_eq!(GOLDEN.versions.python, "3.14.10");
}

fn state_differs(case: &StateCase) -> Option<String> {
    let outcome = parse_state(&case.text);
    if case.rust_refuses || case.escaped.is_some() {
        assert!(
            case.rust_refuses,
            "Python let {:?} escape: the case refuses",
            case.escaped
        );
        return outcome
            .is_ok()
            .then(|| "read where it is refused (ruling)".to_owned());
    }
    match (outcome, &case.dump, &case.error) {
        (Ok(state), Some(dump), None) => {
            let ours = dump_state(&state);
            (ours != *dump).then(|| format!("dumps as\n{ours}\nwhere Python's is\n{dump}"))
        }
        (Err(error), None, Some(message)) => {
            let ours = error.to_string();
            (ours != *message).then(|| {
                format!(
                    "refused with {ours:?} where Python's is {message:?} (first {:?} of {:?})",
                    case.first, case.count
                )
            })
        }
        (Ok(state), None, Some(message)) => Some(format!(
            "read, dumping as {}, where Python refused it: {message:?} (first {:?})",
            short(&dump_state(&state)),
            case.first
        )),
        (Err(error), Some(_), None) => Some(format!("refused, {error}, where Python read it")),
        _ => Some("the golden holds neither a dump nor an error".to_owned()),
    }
}

fn check_state(cases: &[StateCase]) {
    assert!(!cases.is_empty(), "the golden holds no case");
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|case| {
            state_differs(case)
                .map(|why| format!("{:?} ({:?}): {why}", case.name, short(&case.text)))
        })
        .collect();
    report(&wrong, cases.len());
}

#[test]
fn state_files_read_and_dump_as_python_reads_and_dumps_them() {
    check_state(&GOLDEN.state);
}

#[test]
fn audit_state_files_read_and_dump_as_python_reads_and_dumps_them() {
    check_state(&GOLDEN.audit_state);
}

#[test]
fn answers_read_as_parse_json_answer_reads_them() {
    let mut wrong = Vec::new();
    for case in &GOLDEN.answers {
        let outcome = read_answer(&case.raw, model_named(&case.model));
        let why = match (outcome, &case.value, &case.error) {
            (Ok(read), Some(value), None) => {
                (read != *value).then(|| format!("reads as {read} where Python's is {value}"))
            }
            (Err(error), None, Some(message)) => (error.0 != *message)
                .then(|| format!("says {:?} where Python says {message:?}", error.0)),
            (Ok(read), None, Some(message)) => {
                Some(format!("reads as {read} where Python says {message:?}"))
            }
            (Err(error), Some(value), None) => {
                Some(format!("says {:?} where Python reads {value}", error.0))
            }
            _ => Some("the golden holds neither a value nor an error".to_owned()),
        };
        if let Some(why) = why {
            wrong.push(format!(
                "{:?} as {} ({:?}): {why}",
                case.name,
                case.model,
                short(&case.raw)
            ));
        }
    }
    report(&wrong, GOLDEN.answers.len());
}

#[test]
fn every_json_loads_message_reads_as_python() {
    let mut wrong = Vec::new();
    for case in &GOLDEN.json_errors {
        match parse_state(&case.text) {
            Ok(_) => wrong.push(format!("{:?}: parse_state read it", case.name)),
            Err(error) if error.to_string() != case.state => wrong.push(format!(
                "{:?}: parse_state says {:?} where Python says {:?} ({})",
                case.name,
                error.to_string(),
                case.state,
                case.msg
            )),
            Err(_) => {}
        }
        match read_answer(&case.text, answer) {
            Ok(read) => wrong.push(format!("{:?}: the answer read as {read}", case.name)),
            Err(error) if error.0 != case.answer => wrong.push(format!(
                "{:?}: parse_json_answer says {:?} where Python says {:?}",
                case.name, error.0, case.answer
            )),
            Err(_) => {}
        }
    }
    report(&wrong, GOLDEN.json_errors.len());
}

fn issues_json(issues: &[Issue]) -> Vec<(Vec<Loc>, String, String)> {
    issues
        .iter()
        .map(|issue| (issue.loc.clone(), issue.kind.clone(), issue.msg.clone()))
        .collect()
}

fn check_yaml(cases: &[YamlCase]) {
    assert!(!cases.is_empty(), "the golden holds no case");
    let mut wrong = Vec::new();
    for case in cases {
        let value = match safe_load(&case.text) {
            Ok(value) => value,
            Err(error) => panic!("{:?}: the YAML is refused: {:?}", case.name, error.problem),
        };
        let outcome = model_named(&case.model)(&value, Vec::new());
        let why = match (outcome, &case.value, &case.errors) {
            (Ok(read), Some(want), None) => {
                (read != *want).then(|| format!("reads as {read} where Python's is {want}"))
            }
            (Err(issues), None, Some(errors)) => {
                let ours = issues_json(&issues);
                let theirs: Vec<(Vec<Loc>, String, String)> = errors
                    .iter()
                    .map(|(loc, kind, msg)| (loc_of(loc), kind.clone(), msg.clone()))
                    .collect();
                (ours != theirs)
                    .then(|| format!("problems\n{ours:?}\nwhere Python's are\n{theirs:?}"))
            }
            (Ok(read), None, Some(errors)) => Some(format!(
                "reads as {read} where Python refused it: {errors:?}"
            )),
            (Err(issues), Some(want), None) => Some(format!(
                "refused, {:?}, where Python reads {want}",
                issues_json(&issues)
            )),
            _ => Some("the golden holds neither a value nor errors".to_owned()),
        };
        if let Some(why) = why {
            wrong.push(format!(
                "{:?} as {} ({:?}): {why}",
                case.name,
                case.model,
                short(&case.text)
            ));
        }
    }
    report(&wrong, cases.len());
}

#[test]
fn front_matter_values_validate_as_pydantic_validates_them() {
    check_yaml(&GOLDEN.yaml);
}

#[test]
fn audit_front_matter_values_validate_as_pydantic_validates_them() {
    check_yaml(&GOLDEN.audit_yaml);
}
