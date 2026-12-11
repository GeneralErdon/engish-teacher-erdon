//! `progress.md`, as `progress.py` keeps it: the learner's goals, focus and advice in its front
//! matter. The agent changes it only through validated operations, applied to the file as it is
//! on disk, and never undoes what the learner did: it adds and closes goals, never reopens,
//! retitles or deletes one, and a focus or advice the learner wrote is theirs until they empty
//! it.

use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;

use chrono::{DateTime, FixedOffset, NaiveDate, Timelike as _};
use vt_contracts::validate::{Issue, Loc};

use super::frontmatter::{FrontMatterError, Meta, join_front_matter, set_keys, split_front_matter};
use crate::pydantic_lax::{
    Extra, Read, constrained_string, date, datetime, list_of, literal, model, null_as_empty,
    nullable, string,
};
use crate::pydatetime::PyDateTime;
use crate::pystr::{casefold, splitlines, strip};
use crate::pyyaml::Value;

pub const PROGRESS_BODY: &str =
    "\nThe api keeps goals, focus and advice in the lines above; this space is yours.\n";
pub const GOAL_TITLE_MAX: usize = 200;

/// A goal's status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GoalStatus {
    Active,
    Done,
    Dropped,
}

impl GoalStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Done => "done",
            Self::Dropped => "dropped",
        }
    }

    fn parse(text: &str) -> Self {
        match text {
            "done" => Self::Done,
            "dropped" => Self::Dropped,
            _ => Self::Active,
        }
    }
}

/// A goal; one written by hand as a plain string is an active goal with that title. `extra`
/// holds the learner's other keys (`extra="allow"`).
#[derive(Debug, Clone, PartialEq)]
pub struct Goal {
    pub id: Option<String>,
    pub title: String,
    pub status: GoalStatus,
    pub since: Option<NaiveDate>,
    pub extra: Meta,
}

/// `ProgressData`: `type` is checked, not kept; `extra` holds the learner's other keys.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProgressData {
    pub goals: Vec<Goal>,
    pub focus: Option<String>,
    pub advice: Vec<String>,
    pub updated: Option<PyDateTime>,
    pub extra: Meta,
}

/// `BrokenProgressError`: `progress.md` cannot be read: its YAML does not parse, or a field has
/// the wrong type. `escaped` marks an exception Python let past `_load` instead (ruling, as
/// [`FrontMatterError`]'s): not a `BrokenProgressError` there, so callers let it go on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokenProgressError {
    pub message: String,
    pub line: Option<u64>,
    pub escaped: bool,
}

impl fmt::Display for BrokenProgressError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(line) => write!(formatter, "Line {line}: {}", self.message),
            None => formatter.write_str(&self.message),
        }
    }
}

impl std::error::Error for BrokenProgressError {}

impl From<FrontMatterError> for BrokenProgressError {
    fn from(error: FrontMatterError) -> Self {
        Self {
            message: error.message,
            line: error.line,
            escaped: error.escaped,
        }
    }
}

fn broken(message: impl Into<String>, line: Option<u64>) -> BrokenProgressError {
    BrokenProgressError {
        message: message.into(),
        line,
        escaped: false,
    }
}

/// `GoalClose`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalClose {
    pub id: String,
    pub status: GoalStatus,
}

/// `ProgressOps`: what the Notes pass may do to `progress.md`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProgressOps {
    pub add_goals: Vec<String>,
    pub close_goals: Vec<GoalClose>,
    pub focus: Option<String>,
    pub advice: Option<Vec<String>>,
}

fn goal_close(value: &Value, loc: Vec<Loc>) -> Read<Option<GoalClose>> {
    let mut fields = model(value, loc, "GoalClose", &["id", "status"], Extra::Ignore)?;
    let id = fields.required("id", string);
    let status = fields.required("status", literal(&["done", "dropped"]));
    fields.finish()?;
    Ok(id.zip(status).map(|(id, status)| GoalClose {
        id,
        status: GoalStatus::parse(status),
    }))
}

impl ProgressOps {
    /// `ProgressOps.model_validate(value)`: at most 2 goals to add, at most 5 pieces of advice,
    /// closes only to `done` or `dropped`.
    ///
    /// # Errors
    /// pydantic's problems, in its order.
    pub fn from_value(value: &Value) -> Result<Self, Vec<Issue>> {
        Self::read(value, Vec::new())
    }

    /// [`ProgressOps::from_value`] at `loc` (a model's field).
    ///
    /// # Errors
    /// pydantic's problems, in its order.
    pub fn read(value: &Value, loc: Vec<Loc>) -> Result<Self, Vec<Issue>> {
        let names = &["add_goals", "close_goals", "focus", "advice"];
        let mut fields = model(value, loc, "ProgressOps", names, Extra::Ignore)?;
        let add_goals = fields.optional("add_goals", Vec::new(), list_of(0, Some(2), string));
        let close_goals = fields.optional("close_goals", Vec::new(), list_of(0, None, goal_close));
        let focus = fields.optional("focus", None, nullable(string));
        let advice = fields.optional("advice", None, nullable(list_of(0, Some(5), string)));
        fields.finish()?;
        Ok(Self {
            add_goals: add_goals.unwrap_or_default(),
            close_goals: close_goals
                .unwrap_or_default()
                .into_iter()
                .flatten()
                .collect(),
            focus: focus.flatten(),
            advice: advice.flatten(),
        })
    }
}

/// `AgentWrote`: the focus and advice the agent last wrote; a different value in the file is the
/// learner's.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentWrote {
    pub focus: Option<String>,
    pub advice: Option<Vec<String>>,
}

fn status(value: &Value, loc: Vec<Loc>) -> Read<GoalStatus> {
    literal(&["active", "done", "dropped"])(value, loc).map(GoalStatus::parse)
}

/// `Goal`, its `_plain_string` before-validator first: a string is a goal with that title.
fn goal(value: &Value, loc: Vec<Loc>) -> Read<Option<Goal>> {
    let plain;
    let value = if let Value::Str(title) = value {
        plain = Value::Map(Arc::new(vec![(
            Value::Str("title".to_owned()),
            Value::Str(title.clone()),
        )]));
        &plain
    } else {
        value
    };
    let names = &["id", "title", "status", "since"];
    let mut fields = model(value, loc, "Goal", names, Extra::Allow)?;
    let id = fields.optional("id", None, nullable(string));
    let title = fields.required("title", constrained_string(1, Some(GOAL_TITLE_MAX), false));
    let status = fields.optional("status", GoalStatus::Active, status);
    let since = fields.optional("since", None, nullable(date));
    let extra = fields.finish()?;
    Ok((|| {
        Some(Goal {
            id: id?,
            title: title?,
            status: status?,
            since: since?,
            extra,
        })
    })())
}

fn progress_data(value: &Value) -> Read<ProgressData> {
    let names = &["type", "goals", "focus", "advice", "updated"];
    let mut fields = model(value, Vec::new(), "ProgressData", names, Extra::Allow)?;
    fields.optional("type", "progress", literal(&["progress"]));
    let goals = fields.optional("goals", Vec::new(), null_as_empty(list_of(0, None, goal)));
    let focus = fields.optional("focus", None, nullable(string));
    let advice = fields.optional(
        "advice",
        Vec::new(),
        null_as_empty(list_of(0, None, string)),
    );
    let updated = fields.optional("updated", None, nullable(datetime));
    let extra = fields.finish()?;
    Ok(ProgressData {
        goals: goals.unwrap_or_default().into_iter().flatten().collect(),
        focus: focus.flatten(),
        advice: advice.unwrap_or_default(),
        updated: updated.flatten(),
        extra,
    })
}

fn meta_value(meta: &Meta) -> Value {
    Value::Map(Arc::new(
        meta.iter()
            .map(|(key, value)| (Value::Str(key.clone()), value.clone()))
            .collect(),
    ))
}

/// `read_progress`: an empty progress for no file.
///
/// # Errors
/// [`BrokenProgressError`]: the front matter's error with its line, a front matter that never
/// closes ("The front matter has no closing `---` line." at line 1), or the first problem's
/// `{loc}: {msg}`.
pub fn read_progress(text: Option<&str>) -> Result<ProgressData, BrokenProgressError> {
    let Some(text) = text else {
        return Ok(ProgressData::default());
    };
    let (meta, body) = split_front_matter(text)?;
    if body == text && splitlines(text, false).first() == Some(&"---") {
        return Err(broken(
            "The front matter has no closing `---` line.",
            Some(1),
        ));
    }
    progress_data(&meta_value(&meta)).map_err(|problems| {
        let Some(first) = problems.first() else {
            return broken("progress.md is not valid", None);
        };
        let place: Vec<String> = first
            .loc
            .iter()
            .map(|part| match part {
                Loc::Key(key) => key.clone(),
                Loc::Index(index) => index.to_string(),
            })
            .collect();
        broken(format!("{}: {}", place.join("."), first.msg), None)
    })
}

/// `_goal_yaml`: `goal.model_dump()`: `id`, `title`, `status`, `since`, then the extras, which
/// share their values with the goal.
#[must_use]
pub fn goal_yaml(goal: &Goal) -> Value {
    let mut entries = vec![
        (
            Value::Str("id".to_owned()),
            goal.id.clone().map_or(Value::Null, Value::Str),
        ),
        (
            Value::Str("title".to_owned()),
            Value::Str(goal.title.clone()),
        ),
        (
            Value::Str("status".to_owned()),
            Value::Str(goal.status.as_str().to_owned()),
        ),
        (
            Value::Str("since".to_owned()),
            goal.since.map_or(Value::Null, Value::Date),
        ),
    ];
    entries.extend(
        goal.extra
            .iter()
            .map(|(key, value)| (Value::Str(key.clone()), value.clone())),
    );
    Value::Map(Arc::new(entries))
}

/// `goals_yaml != [_goal_yaml(goal) for goal in data.goals]`: the extras are the same objects on
/// both sides, which Python's `==` takes as equal before comparing them (a NaN of their own, or a
/// goal holding itself, included), so only a goal's own fields or the count can differ.
fn goals_changed(read: &[Goal], next: &[Goal]) -> bool {
    read.len() != next.len()
        || read.iter().zip(next).any(|(before, after)| {
            (&before.id, &before.title, before.status, before.since)
                != (&after.id, &after.title, after.status, after.since)
        })
}

/// `now.replace(microsecond=0).isoformat()`.
fn whole_seconds(now: DateTime<FixedOffset>) -> String {
    let naive = now.naive_local();
    PyDateTime {
        naive: naive.with_nanosecond(0).unwrap_or(naive),
        offset: Some(*now.offset()),
    }
    .isoformat('T')
}

fn texts(values: &[String]) -> Value {
    Value::Seq(Arc::new(values.iter().cloned().map(Value::Str).collect()))
}

/// The goals after a pass: every goal given an id and a day, the new ones added (not twice,
/// by case-folded title), and the closes applied to goals read from the file and still active.
fn next_goals(data: &ProgressData, ops: &ProgressOps, today: NaiveDate) -> Vec<Goal> {
    let mut taken: HashSet<String> = data
        .goals
        .iter()
        .filter_map(|goal| goal.id.clone().filter(|id| !id.is_empty()))
        .collect();
    let read_ids = taken.clone();
    let mut next_id = || {
        let mut number = 1_u64;
        while taken.contains(&format!("g{number}")) {
            number += 1;
        }
        let id = format!("g{number}");
        taken.insert(id.clone());
        id
    };
    let mut goals: Vec<Goal> = data
        .goals
        .iter()
        .map(|goal| {
            let mut goal = goal.clone();
            if goal.id.as_deref().is_none_or(str::is_empty) {
                goal.id = Some(next_id());
            }
            goal.since = goal.since.or(Some(today));
            goal
        })
        .collect();
    let mut titles: HashSet<String> = goals.iter().map(|goal| casefold(&goal.title)).collect();
    for raw in &ops.add_goals {
        let cut: String = strip(raw).chars().take(GOAL_TITLE_MAX).collect();
        let title = strip(&cut);
        if !title.is_empty() && titles.insert(casefold(title)) {
            goals.push(Goal {
                id: Some(next_id()),
                title: title.to_owned(),
                status: GoalStatus::Active,
                since: Some(today),
                extra: Vec::new(),
            });
        }
    }
    let mut closing: Vec<(&str, GoalStatus)> = Vec::new();
    for close in &ops.close_goals {
        if read_ids.contains(&close.id) {
            match closing.iter_mut().find(|(id, _)| *id == close.id) {
                Some(entry) => entry.1 = close.status,
                None => closing.push((&close.id, close.status)),
            }
        }
    }
    for goal in &mut goals {
        if goal.status == GoalStatus::Active
            && let Some(&(_, status)) = closing
                .iter()
                .find(|(id, _)| Some(*id) == goal.id.as_deref())
        {
            goal.status = status;
        }
    }
    goals
}

/// `apply_progress`: `text` with the operations applied, and what the agent now owns.
///
/// # Errors
/// [`BrokenProgressError`] when the file cannot be read (the agent then leaves it alone), or
/// cannot be written back (only a value that holds itself or an alias bomb can cause that).
pub fn apply_progress(
    text: Option<&str>,
    ops: &ProgressOps,
    wrote: &AgentWrote,
    today: NaiveDate,
    now: DateTime<FixedOffset>,
) -> Result<(String, AgentWrote), BrokenProgressError> {
    let data = read_progress(text)?;
    let goals = next_goals(&data, ops, today);
    let (mut focus, mut wrote_focus) = (data.focus.clone(), wrote.focus.clone());
    if data.focus.as_deref().is_none_or(str::is_empty) || data.focus == wrote.focus {
        if ops.focus.is_some() {
            focus.clone_from(&ops.focus);
        }
        wrote_focus.clone_from(&focus);
    }
    let (mut advice, mut wrote_advice) = (data.advice.clone(), wrote.advice.clone());
    if data.advice.is_empty() || wrote.advice.as_ref() == Some(&data.advice) {
        if let Some(given) = &ops.advice {
            advice.clone_from(given);
        }
        wrote_advice = Some(advice.clone());
    }
    let goals_yaml = Value::Seq(Arc::new(goals.iter().map(goal_yaml).collect()));
    let updated = Value::Str(whole_seconds(now));
    let written = match text {
        None => {
            let new_file = vec![
                ("type".to_owned(), Value::Str("progress".to_owned())),
                ("goals".to_owned(), goals_yaml),
                (
                    "focus".to_owned(),
                    focus.clone().map_or(Value::Null, Value::Str),
                ),
                ("advice".to_owned(), texts(&advice)),
                ("updated".to_owned(), updated),
            ];
            join_front_matter(&new_file, PROGRESS_BODY)?
        }
        Some(text) => {
            let mut changes: Meta = Vec::new();
            let (meta, _) = split_front_matter(text)?;
            if !meta.iter().any(|(key, _)| key == "type") {
                changes.push(("type".to_owned(), Value::Str("progress".to_owned())));
            }
            if goals_changed(&data.goals, &goals) {
                changes.push(("goals".to_owned(), goals_yaml));
            }
            if focus != data.focus {
                changes.push((
                    "focus".to_owned(),
                    focus.clone().map_or(Value::Null, Value::Str),
                ));
            }
            if advice != data.advice {
                changes.push(("advice".to_owned(), texts(&advice)));
            }
            changes.push(("updated".to_owned(), updated));
            set_keys(text, &changes)?
        }
    };
    Ok((
        written,
        AgentWrote {
            focus: wrote_focus,
            advice: wrote_advice,
        },
    ))
}
