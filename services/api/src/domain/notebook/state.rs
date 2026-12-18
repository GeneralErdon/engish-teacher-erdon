//! The agent's bookkeeping, `.tutor/state.json`, as `state.py` keeps it: what it created (so a
//! deleted file is not made again), the exercise items it is waiting to check, the material
//! requests not done yet, and the focus and advice it last wrote (so the learner's own edits can
//! be told apart).

use std::collections::HashSet;
use std::fmt::{self, Write as _};

use chrono::NaiveDate;
use vt_contracts::library::Verdict;
use vt_contracts::validate::{Issue, Literal as _, Loc};

use crate::adapters::python_json::{self, Failure};
use crate::pydantic_lax::{Extra, Read, date, integer, list_of, literal, model, nullable, string};
use crate::pydatetime::date_isoformat;
use crate::pyyaml::Value;

pub const STATE_VERSION: i64 = 1;

/// `MaterialKind`: `Literal["exercises", "guide"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MaterialKind {
    Exercises,
    Guide,
}

impl MaterialKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Exercises => "exercises",
            Self::Guide => "guide",
        }
    }
}

/// `QueuedRequest.source`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RequestSource {
    Conversation,
    Api,
}

impl RequestSource {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Conversation => "conversation",
            Self::Api => "api",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedFile {
    pub path: String,
    pub kind: MaterialKind,
    pub key: String,
    pub created: NaiveDate,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExerciseItemRecord {
    /// `<key>/<set>/<number>`.
    pub id: String,
    pub path: String,
    pub set: i64,
    pub number: i64,
    pub prompt: String,
    pub answers: Vec<String>,
    pub verdict: Option<Verdict>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedRequest {
    pub id: String,
    pub text: String,
    pub source: RequestSource,
    pub attempts: i64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedRequest {
    pub id: String,
    pub text: String,
    pub error: String,
}

/// `NotebookState`; `Default` is a new state at [`STATE_VERSION`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NotebookState {
    pub created: Vec<CreatedFile>,
    pub deleted: Vec<CreatedFile>,
    pub items: Vec<ExerciseItemRecord>,
    pub requests: Vec<QueuedRequest>,
    pub failed: Vec<FailedRequest>,
    pub agent_focus: Option<String>,
    pub agent_advice: Option<Vec<String>>,
}

/// `StateError`: `state.json` is not valid JSON or does not match the schema. Its `Display` is
/// Python's `str()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateError(pub String);

impl fmt::Display for StateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for StateError {}

fn material_kind(value: &Value, loc: Vec<Loc>) -> Read<MaterialKind> {
    literal(&["exercises", "guide"])(value, loc).map(|kind| {
        if kind == "guide" {
            MaterialKind::Guide
        } else {
            MaterialKind::Exercises
        }
    })
}

fn created_file(value: &Value, loc: Vec<Loc>) -> Read<Option<CreatedFile>> {
    let mut fields = model(
        value,
        loc,
        "CreatedFile",
        &["path", "kind", "key", "created"],
        Extra::Forbid,
    )?;
    let path = fields.required("path", string);
    let kind = fields.required("kind", material_kind);
    let key = fields.required("key", string);
    let created = fields.required("created", date);
    fields.finish()?;
    Ok(path
        .zip(kind)
        .zip(key)
        .zip(created)
        .map(|(((path, kind), key), created)| CreatedFile {
            path,
            kind,
            key,
            created,
        }))
}

fn verdict(value: &Value, loc: Vec<Loc>) -> Read<Verdict> {
    let text = literal(Verdict::VALUES)(value, loc.clone())?;
    Verdict::parse(text)
        .ok_or_else(|| vec![vt_contracts::validate::literal_issue(Verdict::VALUES, loc)])
}

fn exercise_item(value: &Value, loc: Vec<Loc>) -> Read<Option<ExerciseItemRecord>> {
    let names = &[
        "id", "path", "set", "number", "prompt", "answers", "verdict",
    ];
    let mut fields = model(value, loc, "ExerciseItemRecord", names, Extra::Forbid)?;
    let id = fields.required("id", string);
    let path = fields.required("path", string);
    let set = fields.required("set", integer);
    let number = fields.required("number", integer);
    let prompt = fields.required("prompt", string);
    let answers = fields.required("answers", list_of(0, None, string));
    let verdict = fields.optional("verdict", None, nullable(verdict));
    fields.finish()?;
    Ok((|| {
        Some(ExerciseItemRecord {
            id: id?,
            path: path?,
            set: set?,
            number: number?,
            prompt: prompt?,
            answers: answers?,
            verdict: verdict?,
        })
    })())
}

fn request_source(value: &Value, loc: Vec<Loc>) -> Read<RequestSource> {
    literal(&["conversation", "api"])(value, loc).map(|source| {
        if source == "api" {
            RequestSource::Api
        } else {
            RequestSource::Conversation
        }
    })
}

fn queued_request(value: &Value, loc: Vec<Loc>) -> Read<Option<QueuedRequest>> {
    let names = &["id", "text", "source", "attempts", "error"];
    let mut fields = model(value, loc, "QueuedRequest", names, Extra::Forbid)?;
    let id = fields.required("id", string);
    let text = fields.required("text", string);
    let source = fields.required("source", request_source);
    let attempts = fields.optional("attempts", 0, integer);
    let error = fields.optional("error", None, nullable(string));
    fields.finish()?;
    Ok((|| {
        Some(QueuedRequest {
            id: id?,
            text: text?,
            source: source?,
            attempts: attempts?,
            error: error?,
        })
    })())
}

fn failed_request(value: &Value, loc: Vec<Loc>) -> Read<Option<FailedRequest>> {
    let mut fields = model(
        value,
        loc,
        "FailedRequest",
        &["id", "text", "error"],
        Extra::Forbid,
    )?;
    let id = fields.required("id", string);
    let text = fields.required("text", string);
    let error = fields.required("error", string);
    fields.finish()?;
    Ok((|| {
        Some(FailedRequest {
            id: id?,
            text: text?,
            error: error?,
        })
    })())
}

/// `version: Literal[1] = 1`: 1, `True` or `1.0`.
fn version(value: &Value, loc: Vec<Loc>) -> Read<()> {
    let one = match value {
        Value::Int(digits) => digits == "1",
        Value::Bool(truth) => *truth,
        Value::Float(float) => crate::pyyaml::value::exact_integer(*float).as_deref() == Some("1"),
        _ => false,
    };
    if one {
        Ok(())
    } else {
        Err(vec![Issue::new(loc, "literal_error", "Input should be 1")])
    }
}

/// A list of models whose items all read.
fn models<T>(
    read: impl Fn(&Value, Vec<Loc>) -> Read<Option<T>>,
) -> impl Fn(&Value, Vec<Loc>) -> Read<Vec<T>> {
    let list = list_of(0, None, read);
    move |value, loc| list(value, loc).map(|items| items.into_iter().flatten().collect())
}

fn notebook_state(value: &Value) -> Read<NotebookState> {
    let names = &[
        "version",
        "created",
        "deleted",
        "items",
        "requests",
        "failed",
        "agent_focus",
        "agent_advice",
    ];
    let mut fields = model(value, Vec::new(), "NotebookState", names, Extra::Forbid)?;
    fields.optional("version", (), version);
    let created = fields.optional("created", Vec::new(), models(created_file));
    let deleted = fields.optional("deleted", Vec::new(), models(created_file));
    let items = fields.optional("items", Vec::new(), models(exercise_item));
    let requests = fields.optional("requests", Vec::new(), models(queued_request));
    let failed = fields.optional("failed", Vec::new(), models(failed_request));
    let agent_focus = fields.optional("agent_focus", None, nullable(string));
    let agent_advice = fields.optional("agent_advice", None, nullable(list_of(0, None, string)));
    fields.finish()?;
    Ok(NotebookState {
        created: created.unwrap_or_default(),
        deleted: deleted.unwrap_or_default(),
        items: items.unwrap_or_default(),
        requests: requests.unwrap_or_default(),
        failed: failed.unwrap_or_default(),
        agent_focus: agent_focus.flatten(),
        agent_advice: agent_advice.flatten(),
    })
}

/// `parse_state`: `json.loads`, then the model, extra fields forbidden.
///
/// # Errors
/// [`StateError`] with Python's text. JSON nested past 1000 levels or an integer past 4300 digits
/// is one too (ruling: Python let `RecursionError` or `ValueError` out, a 500), as is an integer
/// past `i64` (ruling: the fields are `i64`).
pub fn parse_state(text: &str) -> Result<NotebookState, StateError> {
    let data = match python_json::parse(text) {
        Ok(data) => data,
        Err(Failure::At { msg, .. }) => {
            return Err(StateError(format!("state.json is not valid JSON: {msg}")));
        }
        Err(Failure::Other) => {
            return Err(StateError(
                "state.json is too large or too deeply nested to read.".to_owned(),
            ));
        }
    };
    let value = Value::from(&data);
    if !matches!(value, Value::Map(_)) {
        return Err(StateError("state.json must hold an object.".to_owned()));
    }
    notebook_state(&value).map_err(|problems| {
        StateError(format!(
            "state.json does not match its schema ({} problems).",
            problems.len()
        ))
    })
}

/// A JSON value as `json.dumps` writes it, keeping the order of its fields.
enum Json {
    Null,
    Int(i64),
    Str(String),
    List(Vec<Json>),
    Object(Vec<(&'static str, Json)>),
}

/// `json.dumps`' string, with `ensure_ascii=False`.
fn write_string(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `json.dumps(value, indent=2)`.
fn write_json(out: &mut String, value: &Json, depth: usize) {
    let indent = |out: &mut String, depth: usize| {
        out.push('\n');
        out.push_str(&"  ".repeat(depth));
    };
    match value {
        Json::Null => out.push_str("null"),
        Json::Int(number) => out.push_str(&number.to_string()),
        Json::Str(text) => write_string(out, text),
        Json::List(items) if items.is_empty() => out.push_str("[]"),
        Json::List(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                indent(out, depth + 1);
                write_json(out, item, depth + 1);
            }
            indent(out, depth);
            out.push(']');
        }
        Json::Object(fields) if fields.is_empty() => out.push_str("{}"),
        Json::Object(fields) => {
            out.push('{');
            for (index, (key, item)) in fields.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                indent(out, depth + 1);
                write_string(out, key);
                out.push_str(": ");
                write_json(out, item, depth + 1);
            }
            indent(out, depth);
            out.push('}');
        }
    }
}

fn text(value: &str) -> Json {
    Json::Str(value.to_owned())
}

fn texts(values: &[String]) -> Json {
    Json::List(values.iter().map(|value| text(value)).collect())
}

fn optional_text(value: Option<&String>) -> Json {
    value.map_or(Json::Null, |value| text(value))
}

fn created_json(file: &CreatedFile) -> Json {
    Json::Object(vec![
        ("path", text(&file.path)),
        ("kind", text(file.kind.as_str())),
        ("key", text(&file.key)),
        ("created", Json::Str(date_isoformat(file.created))),
    ])
}

/// `dump_state`: `json.dumps(state.model_dump(mode="json"), indent=2, ensure_ascii=False)` and a
/// line break; `version` first, then the fields in declaration order.
#[must_use]
pub fn dump_state(state: &NotebookState) -> String {
    let items = state
        .items
        .iter()
        .map(|item| {
            Json::Object(vec![
                ("id", text(&item.id)),
                ("path", text(&item.path)),
                ("set", Json::Int(item.set)),
                ("number", Json::Int(item.number)),
                ("prompt", text(&item.prompt)),
                ("answers", texts(&item.answers)),
                (
                    "verdict",
                    item.verdict
                        .map_or(Json::Null, |verdict| text(verdict.as_str())),
                ),
            ])
        })
        .collect();
    let requests = state
        .requests
        .iter()
        .map(|request| {
            Json::Object(vec![
                ("id", text(&request.id)),
                ("text", text(&request.text)),
                ("source", text(request.source.as_str())),
                ("attempts", Json::Int(request.attempts)),
                ("error", optional_text(request.error.as_ref())),
            ])
        })
        .collect();
    let failed = state
        .failed
        .iter()
        .map(|failed| {
            Json::Object(vec![
                ("id", text(&failed.id)),
                ("text", text(&failed.text)),
                ("error", text(&failed.error)),
            ])
        })
        .collect();
    let document = Json::Object(vec![
        ("version", Json::Int(STATE_VERSION)),
        (
            "created",
            Json::List(state.created.iter().map(created_json).collect()),
        ),
        (
            "deleted",
            Json::List(state.deleted.iter().map(created_json).collect()),
        ),
        ("items", Json::List(items)),
        ("requests", Json::List(requests)),
        ("failed", Json::List(failed)),
        ("agent_focus", optional_text(state.agent_focus.as_ref())),
        (
            "agent_advice",
            state.agent_advice.as_deref().map_or(Json::Null, texts),
        ),
    ]);
    let mut out = String::new();
    write_json(&mut out, &document, 0);
    out.push('\n');
    out
}

/// `reconcile`: files the agent created that are gone were deleted by the learner: remember
/// them, and forget the exercise items they held. `None` when nothing changes.
#[must_use]
pub fn reconcile<S: std::hash::BuildHasher>(
    state: &NotebookState,
    existing: &HashSet<String, S>,
) -> Option<NotebookState> {
    let gone: Vec<CreatedFile> = state
        .created
        .iter()
        .filter(|created| !existing.contains(&created.path))
        .cloned()
        .collect();
    if gone.is_empty() && state.items.iter().all(|item| existing.contains(&item.path)) {
        return None;
    }
    let mut next = state.clone();
    next.created
        .retain(|created| existing.contains(&created.path));
    next.deleted.extend(gone);
    next.items.retain(|item| existing.contains(&item.path));
    Some(next)
}

/// `was_deleted`.
#[must_use]
pub fn was_deleted(state: &NotebookState, kind: MaterialKind, key: &str) -> bool {
    state
        .deleted
        .iter()
        .any(|deleted| deleted.kind == kind && deleted.key == key)
}
