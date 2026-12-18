//! The note-taker's prompts, messages and answers (`vt_api::teacher::notebook`, the new prompts
//! of `vt_api::teacher::prompts`), as the Python api's `teacher/notebook.py` and
//! `teacher/prompts.py` have them.
//!
//! The first tests translate `tests/unit/test_teacher_notebook.py` and keep its names (without
//! `test_`). Pydantic models are read by each answer's `from_value`, and a model's JSON answer by
//! `parse_json_answer(raw, Model::from_value)`. A `progress.md` is read by Task 8's
//! `read_progress`, from the golden's `progress_texts`.
//!
//! The rest compare with `tests/golden/teacher_notebook.json`, recorded by
//! `tests/golden/record_teacher_notebook.py`:
//! - every prompt's text, verbatim;
//! - every builder's messages over a corpus of profiles, keys (45, of which 40 are shown),
//!   `progress.md` files (extras of every YAML type, goals as strings, `$` and braces) and items;
//! - each answer model's lax outcome: the value as `model_dump(mode="json")`, or every problem's
//!   `loc`, `type` and `msg` in pydantic's order.
//!
//! Python's behaviours worth knowing, all pinned by the golden:
//! - `_progress` is pydantic's JSON dump (`type`, `updated` and top-level `None`s left out; a
//!   date or a datetime as its `isoformat()`, a set or pairs as lists, `inf` and `nan` as
//!   `null`, bytes decoded as UTF-8), then `safe_dump` at width 1000, stripped. A key that is not
//!   a string was made one by `str()`, so `1` and `true` are one key.
//! - Bytes that are not UTF-8, or a value holding itself, made `_progress` raise: `notes_messages`
//!   answers an `EmitError` there, which the worker takes as an unusable answer.
//!
//! The rulings pinned here, not Python's behaviour:
//! - A progress holding an alias bomb makes `notes_messages` answer `EmitError::TooLarge` in
//!   bounded time (two levels more take about as long): Python expanded it until it ran out of
//!   memory.
//! - A set of two items or more is shown in file order (Python: hash order, which changes from
//!   run to run).

mod scaling_support;

use std::fmt::Write as _;
use std::sync::{Arc, LazyLock};

use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{Value as Json, json};
use vt_api::domain::llm::{ChatMessage, Role};
use vt_api::domain::notebook::answers::parse_json_answer;
use vt_api::domain::notebook::exercises::{ExerciseSet, FilledItem};
use vt_api::domain::notebook::mistakes::KeyCount;
use vt_api::domain::notebook::progress::{GoalStatus, ProgressData, ProgressOps, read_progress};
use vt_api::domain::notebook::state::ExerciseItemRecord;
use vt_api::pyyaml::Value;
use vt_api::pyyaml::emit::EmitError;
use vt_api::teacher::conversation::{correction_messages, explanation_language};
use vt_api::teacher::notebook::{
    CheckAnswer, KNOWN_KEYS_SHOWN, MaterialPlan, MistakeAnswer, NotesAnswer, NotesContext,
    VerdictAnswer, VocabularyAnswer, check_messages, exercises_messages, guide_messages,
    notes_messages, plan_messages, retry_messages,
};
use vt_api::teacher::prompts;
use vt_contracts::learner::{CefrLevel, ExplanationLanguage, LearnerProfile};
use vt_contracts::validate::{Issue, Loc};

const GOLDEN_TEXT: &str = include_str!("golden/teacher_notebook.json");

const JSON_ONLY: &str = "Reply with JSON only, no other text, in exactly this shape:";
const TRANSCRIPT: &str = "**You:** Yesterday I goed to a job interview.\n\n**Tutor:** That sounds exciting! How did it go?";
const TRICKY: &str = "it costs $5, ${level} or $$ {0} {title} $";

/// The failures a message lists before it counts the rest.
const SHOWN: usize = 20;

// ---------------------------------------------------------------- the golden

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Golden {
    versions: Versions,
    prompts: std::collections::BTreeMap<String, String>,
    progress_texts: std::collections::BTreeMap<String, String>,
    notes: Vec<NotesCase>,
    check: Vec<CheckCase>,
    plan: Vec<PlanCase>,
    exercises: Vec<ExercisesCase>,
    guide: Vec<GuideCase>,
    retry: Vec<RetryCase>,
    answers: std::collections::BTreeMap<String, Vec<AnswerCase>>,
    #[serde(rename = "append_set")]
    _append_set: Json,
    #[serde(rename = "filled_items")]
    _filled_items: Json,
    #[serde(rename = "write_verdicts")]
    _write_verdicts: Json,
    #[serde(rename = "answer_matches")]
    _answer_matches: Json,
    #[serde(rename = "set_headings")]
    _set_headings: Json,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Versions {
    python: String,
    pydantic: String,
    pydantic_core: String,
    pyyaml: String,
}

/// `[key, label, sessions, examples]`.
type KeyRow = (String, String, i64, Vec<String>);
/// `[record, the learner's answer]`.
type ItemRow = (Json, String);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NotesCase {
    name: String,
    transcript: String,
    profile: Json,
    native_language: String,
    known_keys: Vec<KeyRow>,
    /// A name in `progress_texts`.
    progress: Option<String>,
    to_check: Vec<ItemRow>,
    today: [i32; 3],
    messages: Option<Vec<(String, String)>>,
    raised: Option<Json>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckCase {
    profile: Json,
    native_language: String,
    to_check: Vec<ItemRow>,
    messages: Vec<(String, String)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanCase {
    request: String,
    profile: Json,
    native_language: String,
    known_keys: Vec<KeyRow>,
    avoid: Vec<String>,
    messages: Vec<(String, String)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExercisesCase {
    key: String,
    label: String,
    examples: Vec<String>,
    request: Option<String>,
    profile: Json,
    native_language: String,
    messages: Vec<(String, String)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GuideCase {
    plan: Json,
    profile: Json,
    request: Option<String>,
    native_language: String,
    messages: Vec<(String, String)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetryCase {
    asked: Vec<(String, String)>,
    raw: String,
    problem: String,
    messages: Vec<(String, String)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AnswerCase {
    input: String,
    value: Option<Json>,
    errors: Option<Vec<(Vec<Json>, String, String)>>,
}

static GOLDEN: LazyLock<Golden> =
    LazyLock::new(|| serde_json::from_str(GOLDEN_TEXT).expect("the golden reads"));

// ---------------------------------------------------------------- helpers

fn value_of(json: &Json) -> Value {
    match json {
        Json::Null => Value::Null,
        Json::Bool(flag) => Value::Bool(*flag),
        Json::Number(number) if number.is_i64() || number.is_u64() => {
            Value::Int(number.to_string())
        }
        Json::Number(number) => Value::Float(number.as_f64().unwrap_or(f64::NAN)),
        Json::String(text) => Value::Str(text.clone()),
        Json::Array(items) => Value::Seq(Arc::new(items.iter().map(value_of).collect())),
        Json::Object(entries) => Value::Map(Arc::new(
            entries
                .iter()
                .map(|(key, item)| (Value::Str(key.clone()), value_of(item)))
                .collect(),
        )),
    }
}

fn issues_of(issues: &[Issue]) -> Vec<(Vec<Json>, String, String)> {
    issues
        .iter()
        .map(|issue| {
            let loc = issue
                .loc
                .iter()
                .map(|part| match part {
                    Loc::Key(key) => json!(key),
                    Loc::Index(index) => json!(index),
                })
                .collect();
            (loc, issue.kind.clone(), issue.msg.clone())
        })
        .collect()
}

const fn role_name(role: Role) -> &'static str {
    match role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
    }
}

fn message(role: Role, content: &str) -> ChatMessage {
    ChatMessage {
        role,
        content: content.to_owned(),
    }
}

fn pairs_of(messages: &[ChatMessage]) -> Vec<(String, String)> {
    messages
        .iter()
        .map(|message| (role_name(message.role).to_owned(), message.content.clone()))
        .collect()
}

/// Everything the model reads, system and user alike.
fn text_of(messages: &[ChatMessage]) -> String {
    messages
        .iter()
        .map(|message| message.content.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn profile(level: CefrLevel, explanations: ExplanationLanguage) -> LearnerProfile {
    LearnerProfile {
        level,
        explanations,
    }
}

fn b1_native() -> LearnerProfile {
    profile(CefrLevel::B1, ExplanationLanguage::Native)
}

fn c1_english() -> LearnerProfile {
    profile(CefrLevel::C1, ExplanationLanguage::English)
}

fn profile_of(json: &Json) -> LearnerProfile {
    profile(
        serde_json::from_value(json["level"].clone()).expect("a level"),
        serde_json::from_value(json["explanations"].clone()).expect("an explanation language"),
    )
}

fn date(fields: [i32; 3]) -> NaiveDate {
    NaiveDate::from_ymd_opt(
        fields[0],
        fields[1].unsigned_abs(),
        fields[2].unsigned_abs(),
    )
    .expect("a date")
}

fn today() -> NaiveDate {
    date([2026, 12, 1])
}

fn key_count(key: &str, label: &str, sessions: i64, examples: &[&str]) -> KeyCount {
    KeyCount {
        key: key.to_owned(),
        label: label.to_owned(),
        sessions,
        examples: examples.iter().map(|&example| example.to_owned()).collect(),
    }
}

fn known_keys() -> Vec<KeyCount> {
    vec![
        key_count(
            "past-simple-irregular",
            "Irregular past simple",
            4,
            &["I goed → I went"],
        ),
        key_count("articles", "Articles", 1, &[]),
    ]
}

fn keys_of(rows: &[KeyRow]) -> Vec<KeyCount> {
    rows.iter()
        .map(|(key, label, sessions, examples)| KeyCount {
            key: key.clone(),
            label: label.clone(),
            sessions: *sessions,
            examples: examples.clone(),
        })
        .collect()
}

fn record(id: &str, number: i64, prompt: &str, answers: &[&str]) -> ExerciseItemRecord {
    ExerciseItemRecord {
        id: id.to_owned(),
        path: "exercises/past-simple-irregular.md".to_owned(),
        set: 1,
        number,
        prompt: prompt.to_owned(),
        answers: answers.iter().map(|&answer| answer.to_owned()).collect(),
        verdict: None,
    }
}

fn record_of(json: &Json) -> ExerciseItemRecord {
    let text = |key: &str| json[key].as_str().unwrap_or_default().to_owned();
    ExerciseItemRecord {
        id: text("id"),
        path: text("path"),
        set: json["set"].as_i64().unwrap_or_default(),
        number: json["number"].as_i64().unwrap_or_default(),
        prompt: text("prompt"),
        answers: json["answers"]
            .as_array()
            .map(|answers| {
                answers
                    .iter()
                    .filter_map(Json::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        verdict: None,
    }
}

fn items_of(rows: &[ItemRow]) -> Vec<FilledItem> {
    rows.iter()
        .map(|(record, answer)| FilledItem {
            record: record_of(record),
            answer: answer.clone(),
        })
        .collect()
}

fn filled() -> FilledItem {
    FilledItem {
        record: record(
            "past-simple-irregular/1/2",
            2,
            "Last summer we ____ (go) to the beach.",
            &["went"],
        ),
        answer: "gone".to_owned(),
    }
}

fn filled_2() -> FilledItem {
    FilledItem {
        record: record(
            "past-simple-irregular/1/3",
            3,
            "She ____ (buy) a new phone last week.",
            &["bought", "has bought"],
        ),
        answer: "buyed".to_owned(),
    }
}

/// A `progress.md` of the golden, read by Task 8's `read_progress`.
fn progress_named(name: &str) -> ProgressData {
    let text = GOLDEN
        .progress_texts
        .get(name)
        .unwrap_or_else(|| panic!("no progress text {name:?}"));
    read_progress(Some(text)).unwrap_or_else(|error| panic!("{name:?} is not read: {error}"))
}

fn plan_of(json: &Json) -> MaterialPlan {
    MaterialPlan::from_value(&value_of(json))
        .unwrap_or_else(|issues| panic!("{json} is refused: {issues:?}"))
}

fn guide_plan() -> MaterialPlan {
    plan_of(&json!({
        "kind": "guide",
        "title": "Phrases for job interviews",
        "category": "interviews",
        "outline": ["Introducing yourself", "Talking about past jobs", "Asking questions at the end"],
    }))
}

fn notes_with(
    profile: &LearnerProfile,
    keys: &[KeyCount],
    progress: Option<&ProgressData>,
    to_check: &[FilledItem],
) -> Vec<ChatMessage> {
    notes_messages(NotesContext {
        transcript: TRANSCRIPT,
        profile,
        native_language: "es",
        known_keys: keys,
        progress,
        to_check,
        today: today(),
    })
    .unwrap_or_else(|error| panic!("notes_messages: {error:?}"))
}

/// `_notes()`: the test's defaults.
fn notes() -> Vec<ChatMessage> {
    let progress = progress_named("progress");
    notes_with(&b1_native(), &known_keys(), Some(&progress), &[filled()])
}

fn plan_messages_of() -> Vec<ChatMessage> {
    plan_messages(
        "Exercises on irregular verbs, please",
        &b1_native(),
        "es",
        &known_keys(),
        &[
            "exercises/articles.md".to_owned(),
            "guides/grammar/phrasal-verbs.md".to_owned(),
        ],
    )
}

fn exercises_of(request: Option<&str>) -> Vec<ChatMessage> {
    exercises_messages(
        "past-simple-irregular",
        "Irregular past simple",
        &[
            "I goed → I went".to_owned(),
            "she buyed → she bought".to_owned(),
        ],
        &b1_native(),
        "es",
        request,
    )
}

fn guide_of(request: Option<&str>) -> Vec<ChatMessage> {
    guide_messages(&guide_plan(), &b1_native(), "es", request)
}

fn check_of(profile: &LearnerProfile, to_check: &[FilledItem]) -> Vec<ChatMessage> {
    check_messages(profile, "es", to_check)
}

fn report(what: &str, total: usize, mut wrong: Vec<String>) {
    let count = wrong.len();
    let more = count.saturating_sub(SHOWN);
    wrong.truncate(SHOWN);
    if more > 0 {
        wrong.push(format!("… and {more} more"));
    }
    assert!(
        count == 0,
        "{count} of {total} {what} differ from Python:\n{}",
        wrong.join("\n")
    );
}

// ---------------------------------------------------------------- answers as JSON

#[allow(clippy::trivially_copy_pass_by_ref)] // `GoalStatus` need not be `Copy`
const fn status_name(status: &GoalStatus) -> &'static str {
    match status {
        GoalStatus::Active => "active",
        GoalStatus::Done => "done",
        GoalStatus::Dropped => "dropped",
    }
}

fn ops_json(ops: &ProgressOps) -> Json {
    json!({
        "add_goals": ops.add_goals,
        "close_goals": ops
            .close_goals
            .iter()
            .map(|close| json!({"id": close.id, "status": status_name(&close.status)}))
            .collect::<Vec<_>>(),
        "focus": ops.focus,
        "advice": ops.advice,
    })
}

fn mistake_json(mistake: &MistakeAnswer) -> Json {
    json!({"key": mistake.key, "label": mistake.label, "examples": mistake.examples})
}

fn word_json(word: &VocabularyAnswer) -> Json {
    json!({"term": word.term, "meaning": word.meaning, "example": word.example})
}

fn verdict_json(verdict: &VerdictAnswer) -> Json {
    json!({"item": verdict.item, "correct": verdict.correct, "explanation": verdict.explanation})
}

fn notes_json(answer: &NotesAnswer) -> Json {
    json!({
        "title": answer.title,
        "summary": answer.summary,
        "topic": answer.topic,
        "mistakes": answer.mistakes.iter().map(mistake_json).collect::<Vec<_>>(),
        "vocabulary": answer.vocabulary.iter().map(word_json).collect::<Vec<_>>(),
        "progress": ops_json(&answer.progress),
        "verdicts": answer.verdicts.iter().map(verdict_json).collect::<Vec<_>>(),
        "requests": answer.requests,
    })
}

fn check_json(answer: &CheckAnswer) -> Json {
    json!({"verdicts": answer.verdicts.iter().map(verdict_json).collect::<Vec<_>>()})
}

fn plan_json(plan: &MaterialPlan) -> Json {
    json!({
        "kind": plan.kind.as_str(),
        "title": plan.title,
        "key": plan.key,
        "category": plan.category,
        "outline": plan.outline,
    })
}

fn set_json(set: &ExerciseSet) -> Json {
    json!({
        "title": set.title,
        "items": set
            .items
            .iter()
            .map(|item| json!({"prompt": item.prompt, "answers": item.answers, "hint": item.hint}))
            .collect::<Vec<_>>(),
    })
}

/// A model's outcome as the golden writes it.
fn outcome(model: &str, value: &Value) -> Result<Json, Vec<(Vec<Json>, String, String)>> {
    let read = match model {
        "NotesAnswer" => NotesAnswer::from_value(value).map(|answer| notes_json(&answer)),
        "CheckAnswer" => CheckAnswer::from_value(value).map(|answer| check_json(&answer)),
        "MaterialPlan" => MaterialPlan::from_value(value).map(|plan| plan_json(&plan)),
        "MistakeAnswer" => MistakeAnswer::from_value(value).map(|answer| mistake_json(&answer)),
        "VocabularyAnswer" => VocabularyAnswer::from_value(value).map(|answer| word_json(&answer)),
        "VerdictAnswer" => VerdictAnswer::from_value(value).map(|answer| verdict_json(&answer)),
        "ExerciseSet" => ExerciseSet::from_value(value).map(|set| set_json(&set)),
        other => panic!("no model {other}"),
    };
    read.map_err(|issues| issues_of(&issues))
}

// ---------------------------------------------------------------- the explanation language

#[test]
fn explanation_language_is_the_corrections_text() {
    for (profile, expected) in [
        (
            b1_native(),
            "the learner's native language (ISO 639 code `es`)",
        ),
        (c1_english(), "English"),
    ] {
        let system = &correction_messages("hi", &profile, "es")[0].content;
        assert_eq!(explanation_language(&profile, "es"), expected);
        assert!(system.contains(&format!("Write each explanation in {expected},")));
    }
}

// ---------------------------------------------------------------- the Notes prompt

#[test]
fn notes_messages_lists_keys_and_items() {
    let text = text_of(&notes());
    assert!(text.contains("past-simple-irregular: Irregular past simple"));
    assert!(text.contains("articles: Articles"));
    assert!(text.contains("past-simple-irregular/1/2"));
    assert!(text.contains("gone"));
    assert!(text.contains(&explanation_language(&b1_native(), "es")));
}

#[test]
fn notes_messages_show_each_item_as_one_line() {
    assert!(text_of(&notes()).contains(
        "past-simple-irregular/1/2 | Last summer we ____ (go) to the beach. | went | gone"
    ));
}

#[test]
fn notes_messages_carry_the_transcript() {
    assert!(text_of(&notes()).contains(TRANSCRIPT));
}

#[test]
fn notes_messages_show_progress_as_yaml() {
    let text = text_of(&notes());
    assert!(text.contains("id: g1"));
    assert!(text.contains("title: Hold a job interview in English"));
    assert!(text.contains("focus: Irregular past forms"));
}

#[test]
fn notes_messages_name_the_ways_to_close_a_goal() {
    let text = text_of(&notes());
    assert!(text.contains("done"));
    assert!(text.contains("dropped"));
}

#[test]
fn notes_messages_without_keys_progress_or_items() {
    let messages = notes_with(&b1_native(), &[], None, &[]);
    assert!(text_of(&messages).contains(JSON_ONLY));
    assert!(text_of(&messages).contains(TRANSCRIPT));
}

// ---------------------------------------------------------------- JSON prompts and their shapes

const NOTES_FIELDS: &[&str] = &[
    "title",
    "summary",
    "topic",
    "mistakes",
    "vocabulary",
    "progress",
    "verdicts",
    "requests",
    "key",
    "label",
    "examples",
    "term",
    "meaning",
    "example",
    "add_goals",
    "close_goals",
    "id",
    "status",
    "focus",
    "advice",
    "item",
    "correct",
    "explanation",
];
const PLAN_FIELDS: &[&str] = &["kind", "title", "key", "category", "outline"];
const EXERCISES_FIELDS: &[&str] = &["title", "items", "prompt", "answers"];

/// The one message holding `JSON_ONLY`, and the shape after it.
fn shape_text(messages: &[ChatMessage]) -> String {
    let asking: Vec<&ChatMessage> = messages
        .iter()
        .filter(|message| message.content.contains(JSON_ONLY))
        .collect();
    assert_eq!(asking.len(), 1, "one message asks for JSON");
    asking[0]
        .content
        .split_once(JSON_ONLY)
        .map(|(_, shape)| shape.to_owned())
        .unwrap_or_default()
}

#[test]
fn json_prompts_end_with_the_shape() {
    for (name, messages, fields) in [
        ("notes", notes(), NOTES_FIELDS),
        ("plan", plan_messages_of(), PLAN_FIELDS),
        (
            "exercises",
            exercises_of(Some("With work situations")),
            EXERCISES_FIELDS,
        ),
    ] {
        let shape = shape_text(&messages);
        assert!(shape.contains('{'), "{name}");
        let missing: Vec<&&str> = fields
            .iter()
            .filter(|field| !shape.contains(&format!("\"{field}\"")))
            .collect();
        assert!(missing.is_empty(), "{name}: {missing:?}");
    }
}

#[test]
fn guide_prompt_asks_for_markdown_only() {
    let text = text_of(&guide_of(Some("A guide for my interview next week")));
    let plan = guide_plan();
    assert!(text.contains("Markdown"));
    assert!(!text.contains(JSON_ONLY));
    assert!(text.contains(&plan.title));
    assert!(plan.outline.iter().all(|heading| text.contains(heading)));
    assert!(text.contains(&explanation_language(&b1_native(), "es")));
    assert!(text.contains("B1"));
    assert!(text.contains("A guide for my interview next week"));
}

#[test]
fn plan_messages_carry_the_request_keys_and_what_to_avoid() {
    let text = text_of(&plan_messages_of());
    for expected in [
        "Exercises on irregular verbs, please",
        "past-simple-irregular",
        "exercises/articles.md",
        "guides/grammar/phrasal-verbs.md",
    ] {
        assert!(text.contains(expected), "{expected}");
    }
}

#[test]
fn exercises_messages_carry_the_mistake_and_the_request() {
    let text = text_of(&exercises_of(Some("With work situations")));
    for expected in [
        "Irregular past simple",
        "I goed → I went",
        "she buyed → she bought",
        "With work situations",
        "B1",
        "____",
    ] {
        assert!(text.contains(expected), "{expected}");
    }
}

#[test]
fn no_request_is_not_written_as_none() {
    assert!(!text_of(&exercises_of(None)).contains("None"));
    assert!(!text_of(&guide_of(None)).contains("None"));
}

// ---------------------------------------------------------------- answer schemas

fn minimal() -> Json {
    json!({"title": "T", "summary": "S", "topic": "x"})
}

fn mistake() -> Json {
    json!({"key": "past-simple-irregular", "label": "Pasado simple irregular"})
}

fn word() -> Json {
    json!({"term": "résumé", "meaning": "currículum"})
}

fn with(base: &Json, key: &str, value: Json) -> Json {
    let mut merged = base.clone();
    merged[key] = value;
    merged
}

fn notes_answer(json: &Json) -> Result<NotesAnswer, Vec<Issue>> {
    NotesAnswer::from_value(&value_of(json))
}

#[test]
fn notes_answer_defaults() {
    let answer = notes_answer(&minimal()).expect("it reads");
    assert_eq!(
        (
            answer.title.as_str(),
            answer.summary.as_str(),
            answer.topic.as_str()
        ),
        ("T", "S", "x")
    );
    assert_eq!(answer.mistakes.len(), 0);
    assert_eq!(answer.vocabulary.len(), 0);
    assert_eq!(answer.verdicts.len(), 0);
    assert_eq!(answer.requests.len(), 0);
    assert_eq!(
        ops_json(&answer.progress),
        json!({"add_goals": [], "close_goals": [], "focus": null, "advice": null})
    );
}

#[test]
fn nested_answer_defaults() {
    assert_eq!(
        MistakeAnswer::from_value(&value_of(&mistake()))
            .expect("it reads")
            .examples
            .len(),
        0
    );
    assert_eq!(
        VocabularyAnswer::from_value(&value_of(&word()))
            .expect("it reads")
            .example,
        ""
    );
    let verdict = VerdictAnswer::from_value(&value_of(
        &json!({"item": "past-simple-irregular/1/2", "correct": true}),
    ))
    .expect("it reads");
    assert_eq!(verdict.explanation, "");
}

#[test]
fn notes_answer_limits() {
    for (field, value) in [
        ("title", json!("")),
        ("title", json!("t".repeat(121))),
        ("summary", json!("s".repeat(601))),
        ("mistakes", json!(vec![mistake(); 11])),
        ("vocabulary", json!(vec![word(); 16])),
        ("requests", json!(vec!["More exercises"; 6])),
        (
            "mistakes",
            json!([with(&mistake(), "examples", json!(vec!["e"; 6]))]),
        ),
    ] {
        assert!(
            notes_answer(&with(&minimal(), field, value)).is_err(),
            "{field}"
        );
    }
}

#[test]
fn notes_answer_at_its_limits_is_valid() {
    let answer = notes_answer(&json!({
        "title": "t".repeat(120),
        "summary": "s".repeat(600),
        "topic": "x",
        "mistakes": vec![with(&mistake(), "examples", json!(vec!["e"; 5])); 10],
        "vocabulary": vec![word(); 15],
        "requests": vec!["More exercises"; 5],
    }))
    .expect("it reads");
    assert_eq!(answer.mistakes.len(), 10);
    assert_eq!(answer.vocabulary.len(), 15);
    assert_eq!(answer.requests.len(), 5);
}

#[test]
fn a_full_notes_answer_parses() {
    let full = json!({
        "title": "Entrevista de trabajo",
        "summary": "Hablaste de una entrevista de trabajo.",
        "topic": "job interviews",
        "mistakes": [{"key": "past-simple-irregular", "label": "Pasado simple irregular", "examples": ["I goed → I went"]}],
        "vocabulary": [{"term": "résumé", "meaning": "currículum", "example": "I sent my résumé."}],
        "progress": {
            "add_goals": ["Talk about past jobs"],
            "close_goals": [{"id": "g1", "status": "done"}],
            "focus": "Irregular past forms",
            "advice": ["Say the past form aloud first."],
        },
        "verdicts": [{"item": "past-simple-irregular/1/2", "correct": false, "explanation": "go → went"}],
        "requests": ["Exercises on irregular verbs"],
    });
    let answer = parse_json_answer(&format!("```json\n{full}\n```"), NotesAnswer::from_value)
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        answer.mistakes.iter().map(mistake_json).collect::<Vec<_>>(),
        [
            json!({"key": "past-simple-irregular", "label": "Pasado simple irregular", "examples": ["I goed → I went"]})
        ]
    );
    assert_eq!(answer.progress.add_goals, ["Talk about past jobs"]);
    assert_eq!(answer.progress.close_goals.len(), 1);
    assert_eq!(answer.progress.close_goals[0].id, "g1");
    assert!(matches!(
        answer.progress.close_goals[0].status,
        GoalStatus::Done
    ));
    assert_eq!(
        answer.verdicts.iter().map(verdict_json).collect::<Vec<_>>(),
        [
            json!({"item": "past-simple-irregular/1/2", "correct": false, "explanation": "go → went"})
        ]
    );
    assert_eq!(answer.requests, ["Exercises on irregular verbs"]);
}

#[test]
fn answers_ignore_extra_fields() {
    let mut extra = with(&minimal(), "mood", json!("happy"));
    extra["mistakes"] = json!([with(&mistake(), "severity", json!(3))]);
    let notes = notes_answer(&extra).expect("it reads");
    let plan = plan_of(
        &json!({"kind": "guide", "title": "Interview phrases", "category": "interviews", "slug": "x"}),
    );
    assert_eq!(
        notes.mistakes.iter().map(mistake_json).collect::<Vec<_>>(),
        [
            json!({"key": "past-simple-irregular", "label": "Pasado simple irregular", "examples": []})
        ]
    );
    assert_eq!(plan.category.as_deref(), Some("interviews"));
}

#[test]
fn material_plan_kinds() {
    for kind in ["exercises", "guide"] {
        let plan = plan_of(&json!({"kind": kind, "title": "Irregular verbs"}));
        assert_eq!(plan.kind.as_str(), kind);
        assert_eq!(
            (plan.key, plan.category, plan.outline.len()),
            (None, None, 0)
        );
    }
    assert!(
        MaterialPlan::from_value(&value_of(
            &json!({"kind": "video", "title": "Irregular verbs"})
        ))
        .is_err()
    );
}

#[test]
fn material_plan_limits() {
    let base = json!({"kind": "guide", "title": "Interview phrases", "category": "x"});
    let mut at_limits = with(&base, "title", json!("t".repeat(120)));
    at_limits["outline"] = json!(vec!["section"; 12]);
    plan_of(&at_limits);
    for (field, value) in [
        ("title", json!("")),
        ("title", json!("t".repeat(121))),
        ("outline", json!(vec!["section"; 13])),
    ] {
        assert!(
            MaterialPlan::from_value(&value_of(&with(&base, field, value))).is_err(),
            "{field}"
        );
    }
}

// ---------------------------------------------------------------- the retry

#[test]
fn retry_messages_appends_problem() {
    let asked = vec![
        message(Role::System, "Take notes."),
        message(Role::User, TRANSCRIPT),
    ];
    let raw = r#"{"title": "", "summary": "S", "topic": "x"}"#;
    let problem = "title: String should have at least 1 character";
    let messages = retry_messages(&asked, raw, problem);
    assert_eq!(
        pairs_of(&messages),
        pairs_of(&[
            asked[0].clone(),
            asked[1].clone(),
            message(Role::Assistant, raw),
            message(
                Role::User,
                &format!(
                    "That answer could not be used: {problem}. Reply again with JSON only, in exactly the shape asked for."
                )
            ),
        ])
    );
}

#[test]
fn retry_messages_leave_the_first_attempt_alone() {
    let asked = notes();
    let before = asked.clone();
    let _ = retry_messages(&asked, "not json", "The answer has no JSON object.");
    assert_eq!(pairs_of(&asked), pairs_of(&before));
}

// ---------------------------------------------------------------- audit: shapes the schemas read

/// `_fill`: an enumeration such as `"done|dropped"` becomes one of its options.
fn fill(value: &Json, pick: usize) -> Json {
    match value {
        Json::Object(entries) => Json::Object(
            entries
                .iter()
                .map(|(key, item)| (key.clone(), fill(item, pick)))
                .collect(),
        ),
        Json::Array(items) => Json::Array(items.iter().map(|item| fill(item, pick)).collect()),
        Json::String(text) if text.contains('|') && !text.contains(' ') => {
            json!(text.split('|').nth(pick).unwrap_or_default())
        }
        other => other.clone(),
    }
}

/// `_paths`: every key path in a JSON value, lists collapsed to `[]`.
fn paths(value: &Json, at: &[String], out: &mut std::collections::BTreeSet<Vec<String>>) {
    match value {
        Json::Object(entries) => {
            for (key, item) in entries {
                let mut here = at.to_vec();
                here.push(key.clone());
                out.insert(here.clone());
                paths(item, &here, out);
            }
        }
        Json::Array(items) => {
            let mut here = at.to_vec();
            here.push("[]".to_owned());
            for item in items {
                paths(item, &here, out);
            }
        }
        _ => {}
    }
}

fn path_set(value: &Json) -> std::collections::BTreeSet<Vec<String>> {
    let mut out = std::collections::BTreeSet::new();
    paths(value, &[], &mut out);
    out
}

fn shape(messages: &[ChatMessage]) -> Json {
    serde_json::from_str(&shape_text(messages)).expect("the shape is JSON")
}

#[test]
fn each_shape_filled_in_is_a_valid_answer() {
    for pick in [0, 1] {
        for (name, messages) in [
            ("notes", notes()),
            ("plan", plan_messages_of()),
            ("exercises", exercises_of(Some("With work situations"))),
        ] {
            let mut answer = fill(&shape(&messages), pick);
            if name == "exercises" {
                let items = answer["items"].as_array().cloned().unwrap_or_default();
                answer["items"] = json!(
                    items
                        .iter()
                        .cycle()
                        .take(5 * items.len())
                        .cloned()
                        .collect::<Vec<_>>()
                );
            }
            let raw = answer.to_string();
            let dumped = match name {
                "notes" => parse_json_answer(&raw, NotesAnswer::from_value).map(|a| notes_json(&a)),
                "plan" => parse_json_answer(&raw, MaterialPlan::from_value).map(|p| plan_json(&p)),
                _ => parse_json_answer(&raw, ExerciseSet::from_value).map(|s| set_json(&s)),
            }
            .unwrap_or_else(|error| panic!("{name} {pick}: {error}"));
            // Every field of the shape is read: no path of the answer is dropped.
            let read = path_set(&dumped);
            let missing: Vec<_> = path_set(&answer)
                .into_iter()
                .filter(|path| !read.contains(path))
                .collect();
            assert!(missing.is_empty(), "{name} {pick}: {missing:?}");
        }
    }
}

#[test]
fn the_shapes_name_the_choices_the_schemas_accept() {
    let notes_shape = shape(&notes());
    let plan_shape = shape(&plan_messages_of());
    let statuses: Vec<&str> = notes_shape["progress"]["close_goals"][0]["status"]
        .as_str()
        .unwrap_or_default()
        .split('|')
        .collect();
    let kinds: Vec<&str> = plan_shape["kind"]
        .as_str()
        .unwrap_or_default()
        .split('|')
        .collect();
    let mut sorted_statuses = statuses.clone();
    sorted_statuses.sort_unstable();
    let mut sorted_kinds = kinds.clone();
    sorted_kinds.sort_unstable();
    assert_eq!(sorted_statuses, ["done", "dropped"]);
    assert_eq!(sorted_kinds, ["exercises", "guide"]);
    for status in statuses {
        let ops = json!({"close_goals": [{"id": "g1", "status": status}]});
        assert!(ProgressOps::from_value(&value_of(&ops)).is_ok(), "{status}");
    }
    for kind in kinds {
        plan_of(&json!({"kind": kind, "title": "T"}));
    }
}

// ---------------------------------------------------------------- audit: what the model must hear

fn words(line: &str) -> Vec<&str> {
    line.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect()
}

#[test]
fn notes_prompt_states_each_list_cap() {
    let messages = notes();
    let system = &messages[0].content;
    for (field, caps) in [
        ("mistakes", ["ten", "10"]),
        ("vocabulary", ["fifteen", "15"]),
        ("requests", ["five", "5"]),
        ("progress", ["two", "2"]),
        ("progress", ["five", "5"]),
    ] {
        let rules: Vec<&str> = system
            .lines()
            .filter(|line| line.starts_with(&format!("- {field}:")))
            .collect();
        assert_eq!(rules.len(), 1, "{field}");
        assert!(
            words(rules[0]).iter().any(|word| caps.contains(word)),
            "{field}: {}",
            rules[0]
        );
    }
}

#[test]
fn notes_system_prompt_depends_on_the_profile_alone() {
    let first = notes()[0].clone();
    let other = notes_messages(NotesContext {
        transcript: "**You:** Something else entirely.",
        profile: &b1_native(),
        native_language: "es",
        known_keys: &[],
        progress: None,
        to_check: &[],
        today: date([2027, 1, 1]),
    })
    .expect("the messages")[0]
        .clone();
    assert_eq!(pairs_of(std::slice::from_ref(&first)), pairs_of(&[other]));
    assert_eq!(role_name(first.role), "system");
}

#[test]
fn notes_messages_show_closed_goals_with_their_status() {
    let progress = progress_named("closed goal");
    let text = text_of(&notes_with(
        &b1_native(),
        &known_keys(),
        Some(&progress),
        &[filled()],
    ));
    assert!(text.contains("id: g2"));
    assert!(text.contains("status: done"));
}

#[test]
fn notes_messages_show_every_accepted_answer() {
    let mut item = filled();
    item.record.answers = vec!["went".to_owned(), "had gone".to_owned()];
    item.answer = "goed".to_owned();
    let progress = progress_named("progress");
    let text = text_of(&notes_with(
        &b1_native(),
        &known_keys(),
        Some(&progress),
        &[item],
    ));
    assert!(text.contains("went / had gone | goed"));
}

#[test]
fn exercises_without_a_label_name_the_key() {
    let messages = exercises_messages("past-simple-irregular", "", &[], &b1_native(), "es", None);
    assert!(text_of(&messages).contains("The mistake to practise: past-simple-irregular"));
}

#[test]
fn a_guide_without_an_outline_still_asks_for_one() {
    let mut plan = guide_plan();
    plan.outline.clear();
    let text = text_of(&guide_messages(&plan, &c1_english(), "es", None));
    assert!(text.contains(&format!("# {}", plan.title)));
    assert!(text.contains("English"));
    assert!(!text.contains("None"));
}

#[test]
fn plan_messages_with_nothing_known_or_deleted() {
    let messages = plan_messages("A guide to phrasal verbs", &c1_english(), "es", &[], &[]);
    assert!(text_of(&messages).contains("A guide to phrasal verbs"));
    assert!(messages[0].content.contains(JSON_ONLY));
}

// ---------------------------------------------------------------- audit: `$` and braces in values

fn tricky_builders() -> Vec<(&'static str, Vec<ChatMessage>)> {
    let mut tricky_item = filled();
    tricky_item.record.prompt = format!("{TRICKY} ____");
    tricky_item.record.answers = vec![TRICKY.to_owned()];
    TRICKY.clone_into(&mut tricky_item.answer);
    let progress = progress_named("tricky");
    let keys = [key_count("dollar-sign", TRICKY, 1, &[])];
    let plan = plan_of(
        &json!({"kind": "guide", "title": TRICKY, "category": TRICKY, "outline": [TRICKY]}),
    );
    vec![
        (
            "notes",
            notes_messages(NotesContext {
                transcript: TRICKY,
                profile: &b1_native(),
                native_language: "es",
                known_keys: &keys,
                progress: Some(&progress),
                to_check: &[tricky_item],
                today: today(),
            })
            .expect("the messages"),
        ),
        (
            "plan",
            plan_messages(TRICKY, &b1_native(), "es", &keys, &[TRICKY.to_owned()]),
        ),
        (
            "exercises",
            exercises_messages(
                "dollar-sign",
                TRICKY,
                &[TRICKY.to_owned()],
                &b1_native(),
                "es",
                Some(TRICKY),
            ),
        ),
        (
            "guide",
            guide_messages(&plan, &b1_native(), "es", Some(TRICKY)),
        ),
        (
            "retry",
            retry_messages(&[], TRICKY, &format!("{TRICKY} is wrong")),
        ),
    ]
}

#[test]
fn dollars_and_braces_in_values_reach_the_model_as_written() {
    for (name, messages) in tricky_builders() {
        let text = text_of(&messages);
        assert!(text.contains(TRICKY), "{name}");
        assert!(
            !text.replace(TRICKY, "").contains('$'),
            "{name}: a placeholder left"
        );
    }
}

#[test]
fn notes_messages_show_every_dollar_value_in_place() {
    let builders = tricky_builders();
    let user = &builders[0].1[1].content;
    assert!(user.matches(TRICKY).count() >= 9, "{user}");
}

#[test]
fn the_guide_title_keeps_its_dollars_in_the_heading() {
    let builders = tricky_builders();
    let system = &builders[3].1[0].content;
    assert!(system.contains(&format!("start with \"# {TRICKY}\"")));
}

// ---------------------------------------------------------------- audit: the retry's full stop

#[test]
fn retry_says_the_problem_with_one_full_stop() {
    for (problem, said) in [
        (
            "The answer has no JSON object.",
            "The answer has no JSON object",
        ),
        (
            "The JSON is nested too deeply. ",
            "The JSON is nested too deeply",
        ),
        (
            "title: String should have at least 1 character",
            "title: String should have at least 1 character",
        ),
        (
            "mistakes: List should have at most 10 items after validation, not 11 (and 2 more problems)",
            "mistakes: List should have at most 10 items after validation, not 11 (and 2 more problems)",
        ),
    ] {
        let retry = retry_messages(&[], "{}", problem)
            .last()
            .map(|message| message.content.clone())
            .unwrap_or_default();
        assert_eq!(
            retry,
            format!(
                "That answer could not be used: {said}. Reply again with JSON only, in exactly the shape asked for."
            )
        );
        assert!(!retry.contains(".."));
    }
}

#[test]
fn retry_quotes_what_the_parser_found() {
    let past_a_cap = with(&minimal(), "mistakes", json!(vec![mistake(); 11])).to_string();
    for raw in [
        "I could not find anything to note.",
        "{'title': 'T'}",
        r#"{"title": "", "summary": "S", "topic": "x"}"#,
        past_a_cap.as_str(),
    ] {
        let Err(error) = parse_json_answer(raw, NotesAnswer::from_value) else {
            panic!("{raw:?} parses");
        };
        let problem = error.to_string();
        let messages = retry_messages(&notes(), raw, &problem);
        let n = messages.len();
        assert_eq!(
            pairs_of(&messages[n - 2..n - 1]),
            [("assistant".to_owned(), raw.to_owned())]
        );
        assert!(
            messages[n - 1]
                .content
                .contains(problem.trim_end_matches('.'))
        );
        assert!(!messages[n - 1].content.contains(".."));
    }
}

// ---------------------------------------------------------------- the check prompt (library)

#[test]
fn check_messages_list_items_and_ask_json() {
    let messages = check_of(&b1_native(), &[filled(), filled_2()]);
    let text = text_of(&messages);
    let first = "past-simple-irregular/1/2 | Last summer we ____ (go) to the beach. | went | gone";
    let second = "past-simple-irregular/1/3 | She ____ (buy) a new phone last week. | bought / has bought | buyed";
    assert!(text.contains(first));
    assert!(text.contains(second));
    assert!(text.find(first) < text.find(second));
    assert!(text.contains(&explanation_language(&b1_native(), "es")));
    let check_shape = shape(&messages);
    let notes_shape = shape(&notes());
    let keys: Vec<&String> = check_shape
        .as_object()
        .map(|object| object.keys().collect())
        .unwrap_or_default();
    assert_eq!(keys, ["verdicts"]);
    assert_eq!(check_shape["verdicts"], notes_shape["verdicts"]);
}

#[test]
fn check_explanations_follow_the_profile() {
    let native = text_of(&check_of(&b1_native(), &[filled(), filled_2()]));
    let english = text_of(&check_of(&c1_english(), &[filled(), filled_2()]));
    assert!(native.contains(&explanation_language(&b1_native(), "es")));
    assert!(!english.contains(&explanation_language(&b1_native(), "es")));
    assert!(english.contains(&explanation_language(&c1_english(), "es")));
}

#[test]
fn check_system_prompt_depends_on_the_profile_alone() {
    let first = check_of(&b1_native(), &[filled(), filled_2()])[0].clone();
    let other = check_of(&b1_native(), &[filled_2()])[0].clone();
    assert_eq!(pairs_of(std::slice::from_ref(&first)), pairs_of(&[other]));
    assert_eq!(role_name(first.role), "system");
    assert!(!first.content.contains("past-simple-irregular/1/2"));
}

#[test]
fn the_check_shape_filled_in_is_a_valid_answer() {
    let answer = fill(&shape(&check_of(&b1_native(), &[filled(), filled_2()])), 0);
    let parsed = parse_json_answer(&answer.to_string(), CheckAnswer::from_value)
        .unwrap_or_else(|error| panic!("{error}"));
    let read = path_set(&check_json(&parsed));
    assert!(path_set(&answer).iter().all(|path| read.contains(path)));
}

#[test]
fn check_answer_null_verdicts_are_empty() {
    assert_eq!(
        CheckAnswer::from_value(&value_of(&json!({"verdicts": null})))
            .expect("it reads")
            .verdicts
            .len(),
        0
    );
    assert_eq!(
        parse_json_answer(r#"{"verdicts": null}"#, CheckAnswer::from_value)
            .expect("it reads")
            .verdicts
            .len(),
        0
    );
}

#[test]
fn a_full_check_answer_parses() {
    let full = json!({
        "verdicts": [
            {"item": "past-simple-irregular/1/2", "correct": false, "explanation": "go → went"},
            {"item": "past-simple-irregular/1/3", "correct": true},
        ],
        "mood": "happy",
    });
    let answer = parse_json_answer(&format!("```json\n{full}\n```"), CheckAnswer::from_value)
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        answer.verdicts.iter().map(verdict_json).collect::<Vec<_>>(),
        [
            json!({"item": "past-simple-irregular/1/2", "correct": false, "explanation": "go → went"}),
            json!({"item": "past-simple-irregular/1/3", "correct": true, "explanation": ""}),
        ]
    );
}

#[test]
fn check_lists_the_items_as_the_notes_prompt_does() {
    let items = [filled(), filled_2()];
    let progress = progress_named("progress");
    let notes_user = notes_with(&b1_native(), &known_keys(), Some(&progress), &items)
        .last()
        .map(|message| message.content.clone())
        .unwrap_or_default();
    let from = notes_user
        .find("Exercise items to check")
        .expect("the items");
    let block = notes_user[from..].split("\n\n").next().unwrap_or_default();
    assert_eq!(block.matches('\n').count(), items.len());
    assert!(text_of(&check_of(&b1_native(), &items)).contains(block));
}

// ---------------------------------------------------------------- the golden

#[test]
fn the_golden_is_python_3_14_10_pydantic_2_14_1_and_pyyaml_6_0_3() {
    let versions = &GOLDEN.versions;
    assert_eq!(versions.python, "3.14.10");
    assert_eq!(versions.pydantic, "2.14.1");
    assert_eq!(versions.pydantic_core, "2.50.1");
    assert_eq!(versions.pyyaml, "6.0.3");
}

#[test]
fn prompts_are_python_s_verbatim() {
    let ours = [
        ("JSON_ONLY", prompts::JSON_ONLY),
        ("NOTES", prompts::NOTES),
        ("NOTES_CONTEXT", prompts::NOTES_CONTEXT),
        ("CHECK", prompts::CHECK),
        ("CHECK_CONTEXT", prompts::CHECK_CONTEXT),
        ("MATERIAL_PLAN", prompts::MATERIAL_PLAN),
        ("MATERIAL_CONTEXT", prompts::MATERIAL_CONTEXT),
        ("EXERCISES", prompts::EXERCISES),
        ("EXERCISES_CONTEXT", prompts::EXERCISES_CONTEXT),
        ("GUIDE", prompts::GUIDE),
        ("GUIDE_CONTEXT", prompts::GUIDE_CONTEXT),
        ("RETRY", prompts::RETRY),
    ];
    assert_eq!(ours.len(), GOLDEN.prompts.len());
    for (name, text) in ours {
        assert_eq!(
            Some(text),
            GOLDEN.prompts.get(name).map(String::as_str),
            "{name}"
        );
    }
    assert_eq!(KNOWN_KEYS_SHOWN, 40);
}

#[test]
fn notes_messages_are_python_s() {
    let mut wrong = Vec::new();
    for case in &GOLDEN.notes {
        let progress = case.progress.as_deref().map(progress_named);
        let profile = profile_of(&case.profile);
        let keys = keys_of(&case.known_keys);
        let items = items_of(&case.to_check);
        let ours = notes_messages(NotesContext {
            transcript: &case.transcript,
            profile: &profile,
            native_language: &case.native_language,
            known_keys: &keys,
            progress: progress.as_ref(),
            to_check: &items,
            today: date(case.today),
        });
        match (ours, &case.messages, &case.raised) {
            (Ok(messages), Some(theirs), _) if pairs_of(&messages) == *theirs => {}
            (Ok(messages), Some(theirs), _) => wrong.push(format!(
                "{:?}: {:?}\n  Python's {theirs:?}",
                case.name,
                pairs_of(&messages)
            )),
            // Where `_progress` raised, the dump is an `EmitError`.
            (Err(_), None, Some(_)) => {}
            (Ok(messages), None, raised) => wrong.push(format!(
                "{:?}: {:?} where Python raised {raised:?}",
                case.name,
                pairs_of(&messages)
            )),
            (Err(error), _, _) => {
                wrong.push(format!("{:?}: {error:?} where Python answered", case.name));
            }
        }
    }
    report("Notes cases", GOLDEN.notes.len(), wrong);
}

#[test]
fn check_plan_exercises_guide_and_retry_messages_are_python_s() {
    let mut wrong = Vec::new();
    let mut total = 0;
    let mut compare = |what: String, ours: Vec<ChatMessage>, theirs: &[(String, String)]| {
        total += 1;
        if pairs_of(&ours) != theirs {
            wrong.push(format!(
                "{what}: {:?}\n  Python's {theirs:?}",
                pairs_of(&ours)
            ));
        }
    };
    for case in &GOLDEN.check {
        let items = items_of(&case.to_check);
        let ours = check_messages(&profile_of(&case.profile), &case.native_language, &items);
        compare(format!("check {} items", items.len()), ours, &case.messages);
    }
    for case in &GOLDEN.plan {
        let ours = plan_messages(
            &case.request,
            &profile_of(&case.profile),
            &case.native_language,
            &keys_of(&case.known_keys),
            &case.avoid,
        );
        compare(format!("plan {:?}", case.request), ours, &case.messages);
    }
    for case in &GOLDEN.exercises {
        let ours = exercises_messages(
            &case.key,
            &case.label,
            &case.examples,
            &profile_of(&case.profile),
            &case.native_language,
            case.request.as_deref(),
        );
        compare(format!("exercises {:?}", case.label), ours, &case.messages);
    }
    for case in &GOLDEN.guide {
        let ours = guide_messages(
            &plan_of(&case.plan),
            &profile_of(&case.profile),
            &case.native_language,
            case.request.as_deref(),
        );
        compare(format!("guide {}", case.plan), ours, &case.messages);
    }
    for case in &GOLDEN.retry {
        let asked: Vec<ChatMessage> = case
            .asked
            .iter()
            .map(|(role, content)| {
                let role = match role.as_str() {
                    "system" => Role::System,
                    "assistant" => Role::Assistant,
                    _ => Role::User,
                };
                message(role, content)
            })
            .collect();
        let ours = retry_messages(&asked, &case.raw, &case.problem);
        compare(format!("retry {:?}", case.problem), ours, &case.messages);
    }
    report("message lists", total, wrong);
}

#[test]
fn answers_validate_as_pydantic_does() {
    let mut wrong = Vec::new();
    let mut total = 0;
    for (model, cases) in &GOLDEN.answers {
        for case in cases {
            total += 1;
            let input: Json = serde_json::from_str(&case.input).expect("the input reads");
            let ours = outcome(model, &value_of(&input));
            let theirs = match (&case.value, &case.errors) {
                (Some(value), _) => Ok(value.clone()),
                (None, errors) => Err(errors.clone().unwrap_or_default()),
            };
            if ours != theirs {
                let mut input = case.input.clone();
                input.truncate(120);
                wrong.push(format!("{model} {input}: {ours:?}\n  Python's {theirs:?}"));
            }
        }
    }
    assert!(total > 80, "{total} answers");
    report("answers", total, wrong);
}

/// pydantic's JSON dump of an extra counts every value on the way down, the extra itself first
/// and the last scalar too (a mapping's keys not), and raises at the 256th: "Circular reference
/// detected (depth exceeded)", whatever the values are. `CSafeLoader` reads nesting to 1000, so
/// the dump is where Python stops.
#[test]
fn notes_messages_refuse_a_progress_nested_deeper_than_pydantic_dumps() {
    let cases = [
        ("255 lists, the last empty", true),
        ("256 lists, the last empty", false),
        ("a text 255 deep", true),
        ("a text 256 deep", false),
        ("a null 256 deep", false),
        ("a nan 256 deep", false),
        ("a mapping's value 255 deep", true),
        ("a mapping's value 256 deep", false),
        ("an empty mapping 256 deep", false),
        ("a set's member 255 deep", true),
        ("a set's member 256 deep", false),
        ("a pair's key 255 deep", true),
        ("a pair's key 256 deep", false),
        ("a goal's extra 255 deep", true),
        ("a goal's extra 256 deep", false),
        ("an alias 256 deep", false),
        ("a null extra and a text 256 deep", false),
        ("a text 300 deep", false),
    ];
    let mut wrong = Vec::new();
    for (name, dumped) in cases {
        let progress = progress_named(name);
        let outcome = notes_messages(NotesContext {
            transcript: TRANSCRIPT,
            profile: &b1_native(),
            native_language: "es",
            known_keys: &[],
            progress: Some(&progress),
            to_check: &[],
            today: today(),
        });
        if outcome.is_ok() != dumped {
            let python = if dumped {
                "dumped it"
            } else {
                "raised \"Circular reference detected (depth exceeded)\""
            };
            let ours = outcome.map(|messages| {
                let mut user = messages[1].content.clone();
                user.truncate(200);
                user
            });
            wrong.push(format!("{name:?}: {ours:?}\n  Python {python}"));
        }
    }
    report("nestings", cases.len(), wrong);
}

const DEEP_CHILD: &str = "VT_TEACHER_NOTEBOOK_DEEP_CHILD";

/// `CSafeLoader` reads 1000 levels, and Python's dump raised for this one; here the refusal must
/// come before the stack runs out on a thread of 2 MiB, tokio's worker size. A stack overflow
/// aborts the process, so the work runs in a child: this test binary, run again for this test
/// alone.
#[test]
fn notes_messages_on_a_progress_nested_1000_deep_fit_a_2_mib_stack() {
    const NAME: &str = "notes_messages_on_a_progress_nested_1000_deep_fit_a_2_mib_stack";
    if std::env::var_os(DEEP_CHILD).is_some() {
        let text = format!("---\ndeep: {}a{}\n---\n", "[".repeat(999), "]".repeat(999));
        let refused = std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(move || {
                let progress = read_progress(Some(&text)).unwrap_or_else(|error| panic!("{error}"));
                notes_messages(NotesContext {
                    transcript: TRANSCRIPT,
                    profile: &b1_native(),
                    native_language: "es",
                    known_keys: &[],
                    progress: Some(&progress),
                    to_check: &[],
                    today: today(),
                })
                .is_err()
            })
            .expect("a thread")
            .join()
            .expect("the thread ends");
        assert!(
            refused,
            "Python raised \"Circular reference detected (depth exceeded)\"; here it was dumped"
        );
        return;
    }
    let child = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args(["--exact", NAME, "--nocapture", "--test-threads", "1"])
        .env(DEEP_CHILD, "1")
        .output()
        .expect("the child runs");
    assert!(
        child.status.success(),
        "{}: {}\n{}",
        child.status,
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr)
    );
}

/// Set in the child of [`progresses_nested_deep_fit_in_a_small_stack`].
const SMALL_STACK_CHILD: &str = "VT_TEACHER_NOTEBOOK_SMALL_STACK_CHILD";

/// The child's threads' stacks, as `RUST_MIN_STACK` sets them: smaller than the 2 MiB of
/// libtest's threads and tokio's workers. Windows' debug legs (measured by `llvm-cov`) take more
/// stack per call than Linux's; the dump of a progress 255 levels deep took between 768 KiB and
/// 1 MiB here on Linux. Off Windows, a quarter of a mebibyte; on Windows, whose debug frames are
/// bigger, half the default.
const SMALL_STACK: &str = if cfg!(windows) { "1048576" } else { "262144" };

#[test]
fn progresses_nested_deep_fit_in_a_small_stack() {
    // In a child process: a stack that overflows aborts the process.
    let test = "child_progresses_nested_deep";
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
#[ignore = "run by progresses_nested_deep_fit_in_a_small_stack, in a child process"]
fn child_progresses_nested_deep() {
    // Dumping a progress up to 255 levels deep (pydantic's limit), refusing one past it, and one
    // 1000 deep, must not take the stack per level.
    if std::env::var_os(SMALL_STACK_CHILD).is_none() {
        return;
    }
    notes_messages_refuse_a_progress_nested_deeper_than_pydantic_dumps();
    let text = format!("---\ndeep: {}a{}\n---\n", "[".repeat(999), "]".repeat(999));
    let progress = read_progress(Some(&text)).unwrap_or_else(|error| panic!("{error}"));
    let outcome = notes_messages(NotesContext {
        transcript: TRANSCRIPT,
        profile: &b1_native(),
        native_language: "es",
        known_keys: &[],
        progress: Some(&progress),
        to_check: &[],
        today: today(),
    });
    assert!(outcome.is_err(), "refused, as Python's dump raised");
}

// ---------------------------------------------------------------- the rulings

/// `levels` anchored lists, each of nine aliases of the one before.
fn alias_bomb(levels: usize) -> String {
    let names: Vec<char> = ('a'..='z').take(levels).collect();
    let mut text = format!(
        "{0}: &{0} [lol, lol, lol, lol, lol, lol, lol, lol, lol]\n",
        names[0]
    );
    for pair in names.windows(2) {
        let aliases = vec![format!("*{}", pair[0]); 9].join(", ");
        let _ = writeln!(text, "{0}: &{0} [{aliases}]", pair[1]);
    }
    text
}

/// Python's pydantic dump expanded every alias until memory ran out (ruling).
#[test]
fn notes_messages_on_an_alias_bomb_in_progress_fail_in_bounded_time() {
    // Seven levels and nine are both past the node limit: the refusal takes about as long,
    // where expanding nine levels takes 81 times as long as seven.
    scaling_support::assert_grows_at_most(
        "the Notes messages",
        (7, 9),
        scaling_support::BOUNDED,
        |levels| {
            let text = format!("---\ngoals: []\n{}---\n", alias_bomb(levels));
            let (took, outcome) = scaling_support::timed(|| {
                let progress = read_progress(Some(&text)).unwrap_or_else(|error| panic!("{error}"));
                notes_messages(NotesContext {
                    transcript: TRANSCRIPT,
                    profile: &b1_native(),
                    native_language: "es",
                    known_keys: &[],
                    progress: Some(&progress),
                    to_check: &[],
                    today: today(),
                })
            });
            assert!(
                matches!(outcome, Err(EmitError::TooLarge)),
                "{:?}",
                outcome.map(|m| pairs_of(&m))
            );
            took
        },
    );
}

/// Python shows a set in its hash table's order. For texts, dates and bytes that order changes
/// from run to run; for numbers, bools and null it does not, and it is not the file's:
/// `!!set {3, 1, 2}` is 1, 2, 3, `{true, 5, 0}` is 0, true, 5, and `{2, null, 1}` is null, 1,
/// 2. Here every set is in file order (ruling), its equal members merged as Python merges them
/// (the first kept: `{1, 1.0, true, 2}` is 1, 2).
#[test]
fn a_set_in_progress_is_shown_in_file_order() {
    let cases = [
        ("{b, a, c}", "- b\n- a\n- c\n"),
        ("{3, 1, 2}", "- 3\n- 1\n- 2\n"),
        ("{true, 5, 0}", "- true\n- 5\n- 0\n"),
        ("{2, null, 1}", "- 2\n- null\n- 1\n"),
        ("{1, 1.0, true, 2}", "- 1\n- 2\n"),
    ];
    for (set, shown) in cases {
        let progress = read_progress(Some(&format!("---\ntags: !!set {set}\n---\n")))
            .unwrap_or_else(|error| panic!("{set}: {error}"));
        let messages = notes_with(&b1_native(), &[], Some(&progress), &[]);
        assert!(
            messages[1]
                .content
                .contains(&format!("goals: []\nadvice: []\ntags:\n{shown}\n")),
            "{set}: {}",
            messages[1].content
        );
    }
}

// ---------------------------------------------------------------- aliases of a long text (ruling)

const MIB: usize = 1024 * 1024;

/// The budget of reading a mebibyte of text and refusing it, unoptimised.
#[cfg(target_os = "linux")]
const TEXT_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);

/// A `progress.md` whose `x` is `aliases` aliases of `anchored`, a node anchored `&a`.
fn aliases_of(anchored: &str, aliases: usize) -> String {
    format!(
        "---\na: &a {anchored}\nx: [{}]\n---\n",
        vec!["*a"; aliases].join(", ")
    )
}

/// The report's file: 1.1 MB, 30,000 aliases of a mebibyte of text. Python read it in
/// milliseconds; copied, it is 30 GB. The constructor refuses it past `MAX_TEXT` (ruling), so
/// the Notes pass is told the progress cannot be read, in time that does not grow with the
/// aliases: 300 of them take about as long, as the constructor stops at `MAX_TEXT`, where copying
/// takes a hundred times as long.
#[test]
fn read_progress_refuses_a_text_aliased_30_000_times_quickly() {
    let text = "a".repeat(MIB);
    scaling_support::assert_grows_at_most(
        "refusing the aliases",
        (300, 30_000),
        scaling_support::BOUNDED,
        |aliases| {
            let progress = aliases_of(&text, aliases);
            let (took, outcome) = scaling_support::timed(|| read_progress(Some(&progress)));
            match outcome {
                Ok(progress) => panic!("read, with {} extras", progress.extra.len()),
                Err(error) => assert_eq!(
                    (error.to_string(), error.escaped),
                    (
                        "Line 2: the YAML's aliases repeat too much text".to_owned(),
                        false
                    )
                ),
            }
            took
        },
    );
}

#[cfg(target_os = "linux")]
const MEMORY_CHILD: &str = "VT_TEACHER_NOTEBOOK_MEMORY_CHILD";

/// `VmHWM`, this process's peak resident memory, in bytes.
#[cfg(target_os = "linux")]
fn peak_memory() -> usize {
    let status = std::fs::read_to_string("/proc/self/status").expect("/proc/self/status");
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .and_then(|kilobytes| {
            kilobytes
                .trim()
                .trim_end_matches(" kB")
                .parse::<usize>()
                .ok()
        })
        .map(|kilobytes| kilobytes * 1024)
        .expect("a VmHWM line")
}

/// An alias of a collection shares it, as in Python, which reads these files at once; the
/// constructor counts its text once and reads it too. Python's dump then writes the text once per
/// alias (256 MiB here, a minute of PyYAML's emitter; 30,000 aliases would be 30 GB); the
/// JSON-mode dump must refuse past `MAX_EMIT_TEXT` (ruling) without copying the text once per
/// alias first, which needs at most 16 MiB of copies, not 256. The peak memory is measured in a
/// child: this test binary, run again for this test alone.
#[cfg(target_os = "linux")]
#[test]
fn notes_messages_on_a_collection_aliased_past_max_emit_text_stay_small() {
    const NAME: &str = "notes_messages_on_a_collection_aliased_past_max_emit_text_stay_small";
    if std::env::var_os(MEMORY_CHILD).is_none() {
        let child = std::process::Command::new(std::env::current_exe().expect("this test binary"))
            .args(["--exact", NAME, "--nocapture", "--test-threads", "1"])
            .env(MEMORY_CHILD, "1")
            .output()
            .expect("the child runs");
        assert!(
            child.status.success(),
            "{}: {}\n{}",
            child.status,
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
        return;
    }
    let text = "a".repeat(MIB);
    let shapes = [
        ("a list holding the text", format!("[{text}]")),
        (
            "a mapping keyed by the text",
            format!("\n  ? {text}\n  : 1"),
        ),
        (
            "a list holding 768 KiB of binary data",
            format!("[!!binary {}]", "YWFh".repeat(768 * 1024 / 3)),
        ),
    ];
    let baseline = peak_memory();
    for (name, anchored) in shapes {
        let progress = read_progress(Some(&aliases_of(&anchored, 256)))
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        let started = std::time::Instant::now();
        let outcome = notes_messages(NotesContext {
            transcript: TRANSCRIPT,
            profile: &b1_native(),
            native_language: "es",
            known_keys: &[],
            progress: Some(&progress),
            to_check: &[],
            today: today(),
        });
        let elapsed = started.elapsed();
        let grown = peak_memory().saturating_sub(baseline);
        assert!(
            matches!(outcome, Err(EmitError::TooLarge)),
            "{name}: {:?}",
            outcome.map(|messages| messages[1].content.len())
        );
        assert!(elapsed < TEXT_BUDGET, "{name}: it took {elapsed:?}");
        assert!(
            grown < 96 * MIB,
            "{name}: the peak memory grew by {} MiB",
            grown / MIB
        );
    }
}
