//! The note-taker's side, as `teacher/notebook.py` has it: what it is asked after a conversation
//! (the Notes pass) and for study material (a plan, then exercises or a guide), and the shapes
//! its JSON answers must have. The code validates every answer and does the filing; the model
//! never chooses a path.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fmt::Write as _;
use std::sync::Arc;

use chrono::{NaiveDate, Timelike as _};
use vt_contracts::learner::LearnerProfile;
use vt_contracts::python::float_repr;
use vt_contracts::validate::{Issue, Loc};

use super::conversation::explanation_language;
use super::prompts::{self, substitute};
use crate::domain::llm::{ChatMessage, Role};
use crate::domain::notebook::exercises::FilledItem;
use crate::domain::notebook::mistakes::KeyCount;
use crate::domain::notebook::progress::{Goal, ProgressData, ProgressOps};
use crate::domain::notebook::state::MaterialKind;
use crate::pydantic_lax::{
    Extra, Read, boolean, constrained_string, list_of, literal, model, null_as_empty, nullable,
    string,
};
use crate::pydatetime::{PyDateTime, date_isoformat};
use crate::pystr::strip;
use crate::pyyaml::Value;
use crate::pyyaml::emit::{EmitError, MAX_EMIT_NODES, MAX_EMIT_TEXT, safe_dump};

/// The most frequent keys only: the list grows for months and a small model's context does not.
pub const KNOWN_KEYS_SHOWN: usize = 40;

/// `_progress`'s `safe_dump` width.
const PROGRESS_WIDTH: usize = 1000;

/// The deepest value pydantic-core's JSON dump writes: an extra is level 1, each list, dict,
/// set, pairs list, pair and the last scalar one more (dict keys and the models not).
const JSON_DEPTH_MAX: usize = 255;

/// One mistake the Notes pass found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MistakeAnswer {
    pub key: String,
    pub label: String,
    pub examples: Vec<String>,
}

/// One word or phrase worth keeping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VocabularyAnswer {
    pub term: String,
    pub meaning: String,
    pub example: String,
}

/// The verdict on one exercise item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerdictAnswer {
    pub item: String,
    pub correct: bool,
    pub explanation: String,
}

/// What the Notes pass returns for one conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotesAnswer {
    pub title: String,
    pub summary: String,
    pub topic: String,
    pub mistakes: Vec<MistakeAnswer>,
    pub vocabulary: Vec<VocabularyAnswer>,
    pub progress: ProgressOps,
    pub verdicts: Vec<VerdictAnswer>,
    pub requests: Vec<String>,
}

/// What a check of the learner's answers returns: the same verdicts as the Notes pass.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CheckAnswer {
    pub verdicts: Vec<VerdictAnswer>,
}

/// What a material request becomes: exercises on a key, or a guide in a category. The file name
/// comes from the title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaterialPlan {
    pub kind: MaterialKind,
    pub title: String,
    pub key: Option<String>,
    pub category: Option<String>,
    pub outline: Vec<String>,
}

fn mistake(value: &Value, loc: Vec<Loc>) -> Read<Option<MistakeAnswer>> {
    let names = &["key", "label", "examples"];
    let mut fields = model(value, loc, "MistakeAnswer", names, Extra::Ignore)?;
    let key = fields.required("key", string);
    let label = fields.required("label", string);
    let examples = fields.optional("examples", Vec::new(), list_of(0, Some(5), string));
    fields.finish()?;
    Ok((|| {
        Some(MistakeAnswer {
            key: key?,
            label: label?,
            examples: examples?,
        })
    })())
}

fn word(value: &Value, loc: Vec<Loc>) -> Read<Option<VocabularyAnswer>> {
    let names = &["term", "meaning", "example"];
    let mut fields = model(value, loc, "VocabularyAnswer", names, Extra::Ignore)?;
    let term = fields.required("term", string);
    let meaning = fields.required("meaning", string);
    let example = fields.optional("example", String::new(), string);
    fields.finish()?;
    Ok((|| {
        Some(VocabularyAnswer {
            term: term?,
            meaning: meaning?,
            example: example?,
        })
    })())
}

fn verdict(value: &Value, loc: Vec<Loc>) -> Read<Option<VerdictAnswer>> {
    let names = &["item", "correct", "explanation"];
    let mut fields = model(value, loc, "VerdictAnswer", names, Extra::Ignore)?;
    let item = fields.required("item", string);
    let correct = fields.required("correct", boolean);
    let explanation = fields.optional("explanation", String::new(), string);
    fields.finish()?;
    Ok((|| {
        Some(VerdictAnswer {
            item: item?,
            correct: correct?,
            explanation: explanation?,
        })
    })())
}

/// `Model.model_validate(value)` of a nested model's reader, at the top.
fn top<T>(read: impl Fn(&Value, Vec<Loc>) -> Read<Option<T>>, value: &Value) -> Read<T> {
    read(value, Vec::new())?.ok_or_else(Vec::new)
}

impl MistakeAnswer {
    /// `MistakeAnswer.model_validate(value)`.
    ///
    /// # Errors
    /// pydantic's problems, in its order.
    pub fn from_value(value: &Value) -> Result<Self, Vec<Issue>> {
        top(mistake, value)
    }
}

impl VocabularyAnswer {
    /// `VocabularyAnswer.model_validate(value)`.
    ///
    /// # Errors
    /// pydantic's problems, in its order.
    pub fn from_value(value: &Value) -> Result<Self, Vec<Issue>> {
        top(word, value)
    }
}

impl VerdictAnswer {
    /// `VerdictAnswer.model_validate(value)`.
    ///
    /// # Errors
    /// pydantic's problems, in its order.
    pub fn from_value(value: &Value) -> Result<Self, Vec<Issue>> {
        top(verdict, value)
    }
}

fn verdicts(value: &Value, loc: Vec<Loc>) -> Read<Vec<VerdictAnswer>> {
    null_as_empty(list_of(0, None, verdict))(value, loc)
        .map(|found| found.into_iter().flatten().collect())
}

impl NotesAnswer {
    /// `NotesAnswer.model_validate(value)`: the title stripped, then 1–120 characters; the
    /// summary at most 600; at most 10 mistakes, 15 words and 5 requests; `null` lists empty.
    ///
    /// # Errors
    /// pydantic's problems, in its order.
    pub fn from_value(value: &Value) -> Result<Self, Vec<Issue>> {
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
        let mut fields = model(value, Vec::new(), "NotesAnswer", names, Extra::Ignore)?;
        let title = fields.required("title", constrained_string(1, Some(120), true));
        let summary = fields.required("summary", constrained_string(0, Some(600), false));
        let topic = fields.required("topic", string);
        let mistakes = fields.optional(
            "mistakes",
            Vec::new(),
            null_as_empty(list_of(0, Some(10), mistake)),
        );
        let vocabulary = fields.optional(
            "vocabulary",
            Vec::new(),
            null_as_empty(list_of(0, Some(15), word)),
        );
        let progress = fields.optional("progress", ProgressOps::default(), ProgressOps::read);
        let verdicts = fields.optional("verdicts", Vec::new(), verdicts);
        let requests = fields.optional(
            "requests",
            Vec::new(),
            null_as_empty(list_of(0, Some(5), string)),
        );
        fields.finish()?;
        (|| {
            Some(Self {
                title: title?,
                summary: summary?,
                topic: topic?,
                mistakes: mistakes?.into_iter().flatten().collect(),
                vocabulary: vocabulary?.into_iter().flatten().collect(),
                progress: progress?,
                verdicts: verdicts?,
                requests: requests?,
            })
        })()
        .ok_or_else(Vec::new)
    }
}

impl CheckAnswer {
    /// `CheckAnswer.model_validate(value)`.
    ///
    /// # Errors
    /// pydantic's problems, in its order.
    pub fn from_value(value: &Value) -> Result<Self, Vec<Issue>> {
        let mut fields = model(
            value,
            Vec::new(),
            "CheckAnswer",
            &["verdicts"],
            Extra::Ignore,
        )?;
        let verdicts = fields.optional("verdicts", Vec::new(), verdicts);
        fields.finish()?;
        Ok(Self {
            verdicts: verdicts.unwrap_or_default(),
        })
    }
}

impl MaterialPlan {
    /// `MaterialPlan.model_validate(value)`.
    ///
    /// # Errors
    /// pydantic's problems, in its order.
    pub fn from_value(value: &Value) -> Result<Self, Vec<Issue>> {
        let names = &["kind", "title", "key", "category", "outline"];
        let mut fields = model(value, Vec::new(), "MaterialPlan", names, Extra::Ignore)?;
        let kind = fields.required("kind", literal(&["exercises", "guide"]));
        let title = fields.required("title", constrained_string(1, Some(120), false));
        let key = fields.optional("key", None, nullable(string));
        let category = fields.optional("category", None, nullable(string));
        let outline = fields.optional("outline", Vec::new(), list_of(0, Some(12), string));
        fields.finish()?;
        (|| {
            Some(Self {
                kind: if kind? == "guide" {
                    MaterialKind::Guide
                } else {
                    MaterialKind::Exercises
                },
                title: title?,
                key: key?,
                category: category?,
                outline: outline?,
            })
        })()
        .ok_or_else(Vec::new)
    }
}

/// The nodes a JSON-mode dump may still make, and the bytes of text it may still copy, an alias
/// copied each time it is met (ruling: Python expanded an alias bomb until memory ran out; the
/// emitter would refuse past the same text, but only once all of it was copied).
struct Budget {
    nodes: usize,
    text: usize,
}

impl Budget {
    const fn new() -> Self {
        Self {
            nodes: MAX_EMIT_NODES,
            text: MAX_EMIT_TEXT,
        }
    }

    fn spend(&mut self) -> Result<(), EmitError> {
        self.nodes = self.nodes.checked_sub(1).ok_or(EmitError::TooLarge)?;
        Ok(())
    }

    /// Before copying `bytes` of text.
    fn copy(&mut self, bytes: usize) -> Result<(), EmitError> {
        self.text = self.text.checked_sub(bytes).ok_or(EmitError::TooLarge)?;
        Ok(())
    }
}

/// pydantic's `ser_json_bytes="utf8"`.
fn utf8(bytes: &[u8]) -> Result<String, EmitError> {
    String::from_utf8(bytes.to_vec())
        .map_err(|_| EmitError::Unrepresentable("bytes that are not UTF-8".to_owned()))
}

/// pydantic's JSON datetime: `T`, the microseconds only when there are some, and the offset in
/// whole minutes (truncated), `Z` for none.
fn json_datetime(datetime: &PyDateTime) -> String {
    let naive = datetime.naive;
    let mut text = format!(
        "{}T{:02}:{:02}:{:02}",
        date_isoformat(naive.date()),
        naive.hour(),
        naive.minute(),
        naive.second()
    );
    let micro = naive.nanosecond() % 1_000_000_000 / 1000;
    if micro != 0 {
        let _ = write!(text, ".{micro:06}");
    }
    if let Some(offset) = datetime.offset {
        let seconds = offset.local_minus_utc();
        if seconds == 0 {
            text.push('Z');
        } else {
            let sign = if seconds < 0 { '-' } else { '+' };
            let minutes = seconds.unsigned_abs() / 60;
            let _ = write!(text, "{sign}{:02}:{:02}", minutes / 60, minutes % 60);
        }
    }
    text
}

/// The text a scalar's copy holds.
fn copied(value: &Value) -> usize {
    match value {
        Value::Str(text) | Value::Int(text) => text.len(),
        Value::Binary(bytes) => bytes.len(),
        _ => 0,
    }
}

/// A dict key in JSON mode.
fn json_key(key: &Value, budget: &mut Budget) -> Result<String, EmitError> {
    budget.copy(copied(key))?;
    Ok(match key {
        Value::Float(float) if float.is_finite() => float_repr(*float),
        // `None`, and `inf` and `nan` too.
        Value::Null | Value::Float(_) => "None".to_owned(),
        Value::Bool(truth) => truth.to_string(),
        Value::Int(digits) => digits.clone(),
        Value::Str(text) => text.clone(),
        Value::Binary(bytes) => utf8(bytes)?,
        Value::Date(date) => date_isoformat(*date),
        Value::DateTime(datetime) => json_datetime(datetime),
        other => other.py_str(),
    })
}

/// pydantic's "Circular reference detected (depth exceeded)", past [`JSON_DEPTH_MAX`].
fn too_deep() -> EmitError {
    EmitError::Unrepresentable(format!(
        "a value nested more than {JSON_DEPTH_MAX} levels deep"
    ))
}

/// `model_dump(mode="json")` of a value at `depth`: a date or datetime as text, a set or pairs
/// as lists, `inf` and `nan` as `null`, bytes decoded as UTF-8. Past [`JSON_DEPTH_MAX`],
/// pydantic's "Circular reference detected (depth exceeded)". Depth first and in order, as a
/// recursion would go, but on a stack of its own: a deep value needs no deep call stack.
fn json_value(value: &Value, budget: &mut Budget, depth: usize) -> Result<Value, EmitError> {
    let mut current = match json_start(value, budget, depth)? {
        Started::Done(done) => return Ok(done),
        Started::Open(frame) => frame,
    };
    let mut parents: Vec<JsonFrame<'_>> = Vec::new();
    loop {
        if let Some((value, depth)) = current.next(budget)? {
            match json_start(value, budget, depth)? {
                Started::Done(done) => current.take(done),
                Started::Open(inner) => parents.push(std::mem::replace(&mut current, inner)),
            }
            continue;
        }
        let done = current.finish();
        let Some(parent) = parents.pop() else {
            return Ok(done);
        };
        current = parent;
        current.take(done);
    }
}

/// A value begun in JSON mode: a scalar is done, a collection open for its items.
enum Started<'a> {
    Done(Value),
    Open(JsonFrame<'a>),
}

/// `value` at `depth`, counted against `budget`.
fn json_start<'a>(
    value: &'a Value,
    budget: &mut Budget,
    depth: usize,
) -> Result<Started<'a>, EmitError> {
    if depth > JSON_DEPTH_MAX {
        return Err(too_deep());
    }
    budget.spend()?;
    budget.copy(copied(value))?;
    Ok(Started::Done(match value {
        Value::Float(float) if float.is_finite() => Value::Float(*float),
        // `None`, and `inf` and `nan` too.
        Value::Null | Value::Float(_) => Value::Null,
        Value::Bool(truth) => Value::Bool(*truth),
        Value::Int(digits) => Value::Int(digits.clone()),
        Value::Str(text) => Value::Str(text.clone()),
        Value::Binary(bytes) => Value::Str(utf8(bytes)?),
        Value::Date(date) => Value::Str(date_isoformat(*date)),
        Value::DateTime(datetime) => Value::Str(json_datetime(datetime)),
        Value::Seq(items) | Value::Set(items) => {
            return Ok(Started::Open(JsonFrame::List {
                items: items.iter(),
                kept: Vec::with_capacity(items.len()),
                depth,
            }));
        }
        Value::Pairs(pairs) => {
            return Ok(Started::Open(JsonFrame::Pairs {
                pairs: pairs.iter(),
                kept: Vec::with_capacity(pairs.len()),
                depth,
                pair: Vec::new(),
                value: None,
            }));
        }
        Value::Map(entries) => {
            return Ok(Started::Open(JsonFrame::Dict {
                entries: entries.iter(),
                kept: Vec::with_capacity(entries.len()),
                places: HashMap::new(),
                depth,
                key: None,
            }));
        }
        Value::Recursive => {
            return Err(EmitError::Unrepresentable(
                "a value that holds itself".to_owned(),
            ));
        }
    }))
}

/// A collection being dumped at `depth`, with what it has kept so far.
enum JsonFrame<'a> {
    /// A list or a set: a list.
    List {
        items: std::slice::Iter<'a, Value>,
        kept: Vec<Value>,
        depth: usize,
    },
    /// Pairs: a list of two-item lists, each pair one level more.
    Pairs {
        pairs: std::slice::Iter<'a, (Value, Value)>,
        kept: Vec<Value>,
        depth: usize,
        /// The pair being dumped, and its value while its key is.
        pair: Vec<Value>,
        value: Option<&'a Value>,
    },
    /// A dict: a later key equal to an earlier one takes its place.
    Dict {
        entries: std::slice::Iter<'a, (Value, Value)>,
        kept: Vec<(Value, Value)>,
        places: HashMap<String, usize>,
        depth: usize,
        /// The key of the value being dumped.
        key: Option<String>,
    },
}

impl<'a> JsonFrame<'a> {
    /// The next item to dump and its depth, or `None` once every item is kept.
    fn next(&mut self, budget: &mut Budget) -> Result<Option<(&'a Value, usize)>, EmitError> {
        Ok(match self {
            Self::List { items, depth, .. } => items.next().map(|item| (item, *depth + 1)),
            Self::Pairs {
                pairs,
                kept,
                depth,
                pair,
                value,
            } => {
                if let Some(value) = value.take() {
                    return Ok(Some((value, *depth + 2)));
                }
                if !pair.is_empty() {
                    kept.push(Value::Seq(Arc::new(std::mem::take(pair))));
                }
                let Some((key, next)) = pairs.next() else {
                    return Ok(None);
                };
                budget.spend()?;
                if *depth + 1 > JSON_DEPTH_MAX {
                    return Err(too_deep());
                }
                *value = Some(next);
                Some((key, *depth + 2))
            }
            Self::Dict {
                entries,
                depth,
                key,
                ..
            } => match entries.next() {
                Some((name, value)) => {
                    *key = Some(json_key(name, budget)?);
                    Some((value, *depth + 1))
                }
                None => None,
            },
        })
    }

    /// The item [`Self::next`] gave, dumped.
    fn take(&mut self, done: Value) {
        match self {
            Self::List { kept, .. } => kept.push(done),
            Self::Pairs { pair, .. } => pair.push(done),
            Self::Dict {
                kept, places, key, ..
            } => {
                let Some(key) = key.take() else { return };
                match places.entry(key) {
                    Entry::Occupied(place) => kept[*place.get()].1 = done,
                    Entry::Vacant(place) => {
                        kept.push((Value::Str(place.key().clone()), done));
                        place.insert(kept.len() - 1);
                    }
                }
            }
        }
    }

    fn finish(self) -> Value {
        match self {
            Self::List { kept, .. } | Self::Pairs { kept, .. } => Value::Seq(Arc::new(kept)),
            Self::Dict { kept, .. } => Value::Map(Arc::new(kept)),
        }
    }
}

fn text(name: &str, value: impl Into<String>) -> (Value, Value) {
    (Value::Str(name.to_owned()), Value::Str(value.into()))
}

/// A model's extras in JSON mode, `None`s left out (`exclude_none`).
fn json_extras(
    extra: &[(String, Value)],
    entries: &mut Vec<(Value, Value)>,
    budget: &mut Budget,
) -> Result<(), EmitError> {
    for (key, value) in extra {
        if !matches!(value, Value::Null) {
            entries.push((Value::Str(key.clone()), json_value(value, budget, 1)?));
        }
    }
    Ok(())
}

fn goal_json(goal: &Goal, budget: &mut Budget) -> Result<Value, EmitError> {
    budget.spend()?;
    let mut entries = Vec::new();
    if let Some(id) = &goal.id {
        entries.push(text("id", id.clone()));
    }
    entries.push(text("title", goal.title.clone()));
    entries.push(text("status", goal.status.as_str()));
    if let Some(since) = goal.since {
        entries.push(text("since", date_isoformat(since)));
    }
    json_extras(&goal.extra, &mut entries, budget)?;
    Ok(Value::Map(Arc::new(entries)))
}

/// `_progress`: the progress as pydantic's JSON dump (no `type`, `updated` or `None`s), written
/// by `safe_dump` at width 1000, stripped.
fn progress_text(progress: Option<&ProgressData>) -> Result<String, EmitError> {
    let Some(progress) = progress else {
        return Ok("(none yet)".to_owned());
    };
    let mut budget = Budget::new();
    let goals = progress
        .goals
        .iter()
        .map(|goal| goal_json(goal, &mut budget))
        .collect::<Result<Vec<_>, _>>()?;
    let mut entries = vec![(Value::Str("goals".to_owned()), Value::Seq(Arc::new(goals)))];
    if let Some(focus) = &progress.focus {
        entries.push(text("focus", focus.clone()));
    }
    entries.push((
        Value::Str("advice".to_owned()),
        Value::Seq(Arc::new(
            progress.advice.iter().cloned().map(Value::Str).collect(),
        )),
    ));
    json_extras(&progress.extra, &mut entries, &mut budget)?;
    let dumped = safe_dump(&Value::Map(Arc::new(entries)), PROGRESS_WIDTH)?;
    Ok(strip(&dumped).to_owned())
}

/// `_keys`.
fn keys_text(known_keys: &[KeyCount]) -> String {
    let shown: Vec<String> = known_keys
        .iter()
        .take(KNOWN_KEYS_SHOWN)
        .map(|count| format!("{}: {}", count.key, count.label))
        .collect();
    if shown.is_empty() {
        "(none yet)".to_owned()
    } else {
        shown.join("\n")
    }
}

/// `_items`.
fn items_text(to_check: &[FilledItem]) -> String {
    let lines: Vec<String> = to_check
        .iter()
        .map(|item| {
            format!(
                "{} | {} | {} | {}",
                item.record.id,
                item.record.prompt,
                item.record.answers.join(" / "),
                item.answer
            )
        })
        .collect();
    if lines.is_empty() {
        "(none)".to_owned()
    } else {
        lines.join("\n")
    }
}

/// `_request`.
fn request_text(request: Option<&str>) -> String {
    match request {
        Some(request) if !request.is_empty() => format!("\n\nThe learner asked for: {request}"),
        _ => String::new(),
    }
}

fn or<'a>(text: &'a str, otherwise: &'a str) -> &'a str {
    if text.is_empty() { otherwise } else { text }
}

fn message(role: Role, content: String) -> ChatMessage {
    ChatMessage { role, content }
}

/// The system prompt every JSON pass shares: the level, the explanations' language, `JSON_ONLY`.
fn json_system(template: &str, profile: &LearnerProfile, native_language: &str) -> String {
    substitute(
        template,
        &[
            ("level", profile.level.as_str()),
            ("language", &explanation_language(profile, native_language)),
            ("json_only", prompts::JSON_ONLY),
        ],
    )
}

/// What the Notes pass is told about one conversation.
#[derive(Debug, Clone, Copy)]
pub struct NotesContext<'a> {
    pub transcript: &'a str,
    pub profile: &'a LearnerProfile,
    pub native_language: &'a str,
    pub known_keys: &'a [KeyCount],
    pub progress: Option<&'a ProgressData>,
    pub to_check: &'a [FilledItem],
    pub today: NaiveDate,
}

/// `notes_messages`.
///
/// # Errors
/// [`EmitError`] when the progress cannot be dumped (Python raised there): the caller's unusable
/// answer.
pub fn notes_messages(context: NotesContext<'_>) -> Result<Vec<ChatMessage>, EmitError> {
    let system = json_system(prompts::NOTES, context.profile, context.native_language);
    let progress = progress_text(context.progress)?;
    let user = substitute(
        prompts::NOTES_CONTEXT,
        &[
            ("today", &date_isoformat(context.today)),
            ("keys", &keys_text(context.known_keys)),
            ("progress", &progress),
            ("items", &items_text(context.to_check)),
            ("transcript", context.transcript),
        ],
    );
    Ok(vec![
        message(Role::System, system),
        message(Role::User, user),
    ])
}

/// `check_messages`: judge the answers the learner asked to have checked, outside any
/// conversation.
#[must_use]
pub fn check_messages(
    profile: &LearnerProfile,
    native_language: &str,
    to_check: &[FilledItem],
) -> Vec<ChatMessage> {
    let system = json_system(prompts::CHECK, profile, native_language);
    let user = substitute(prompts::CHECK_CONTEXT, &[("items", &items_text(to_check))]);
    vec![message(Role::System, system), message(Role::User, user)]
}

/// `plan_messages`.
#[must_use]
pub fn plan_messages(
    request: &str,
    profile: &LearnerProfile,
    native_language: &str,
    known_keys: &[KeyCount],
    avoid: &[String],
) -> Vec<ChatMessage> {
    let system = json_system(prompts::MATERIAL_PLAN, profile, native_language);
    let avoid = avoid.join("\n");
    let user = substitute(
        prompts::MATERIAL_CONTEXT,
        &[
            ("keys", &keys_text(known_keys)),
            ("avoid", or(&avoid, "(nothing)")),
            ("request", request),
        ],
    );
    vec![message(Role::System, system), message(Role::User, user)]
}

/// `exercises_messages`.
#[must_use]
pub fn exercises_messages(
    key: &str,
    label: &str,
    examples: &[String],
    profile: &LearnerProfile,
    native_language: &str,
    request: Option<&str>,
) -> Vec<ChatMessage> {
    let system = json_system(prompts::EXERCISES, profile, native_language);
    let examples: Vec<String> = examples
        .iter()
        .map(|example| format!("- {example}"))
        .collect();
    let examples = examples.join("\n");
    let user = substitute(
        prompts::EXERCISES_CONTEXT,
        &[
            ("label", or(label, key)),
            ("examples", or(&examples, "(none)")),
            ("request", &request_text(request)),
        ],
    );
    vec![message(Role::System, system), message(Role::User, user)]
}

/// `guide_messages`.
#[must_use]
pub fn guide_messages(
    plan: &MaterialPlan,
    profile: &LearnerProfile,
    native_language: &str,
    request: Option<&str>,
) -> Vec<ChatMessage> {
    let system = substitute(
        prompts::GUIDE,
        &[
            ("level", profile.level.as_str()),
            ("language", &explanation_language(profile, native_language)),
            ("title", &plan.title),
        ],
    );
    let outline: Vec<String> = plan
        .outline
        .iter()
        .map(|heading| format!("- {heading}"))
        .collect();
    let outline = outline.join("\n");
    let user = substitute(
        prompts::GUIDE_CONTEXT,
        &[
            ("title", &plan.title),
            ("outline", or(&outline, "(your choice)")),
            ("request", &request_text(request)),
        ],
    );
    vec![message(Role::System, system), message(Role::User, user)]
}

/// `retry_messages`: the first attempt, the unusable answer, and what was wrong with it.
#[must_use]
pub fn retry_messages(messages: &[ChatMessage], raw: &str, problem: &str) -> Vec<ChatMessage> {
    let retry = substitute(
        prompts::RETRY,
        &[("problem", problem.trim_end_matches(['.', ' ']))],
    );
    let mut all = messages.to_vec();
    all.push(message(Role::Assistant, raw.to_owned()));
    all.push(message(Role::User, retry));
    all
}
