//! What a conversation said, built turn by turn by the realtime session, as the Python api's
//! `domain/notebook/session.py` kept it. Replies and corrections arrive in any order: each finds
//! its turn by id, and one for a turn not recorded yet is dropped.

use std::fmt::Write as _;

use chrono::{DateTime, FixedOffset, NaiveTime, Timelike as _};
use vt_contracts::learner::CefrLevel;
use vt_contracts::ws::{CorrectionItem, InputSource};

use super::frontmatter::{FrontMatterError, join_front_matter, split_front_matter};
use super::paths::{RelPath, slugify};
use crate::pydatetime::{LocalZone, PyDateTime, from_isoformat, local_aware};
use crate::pystr::strip;
use crate::pyyaml::Value;

/// A turn's correction: the learner's sentence fixed, and what was fixed in it.
#[derive(Debug, Clone, PartialEq)]
pub struct NoteCorrection {
    pub corrected: String,
    pub items: Vec<CorrectionItem>,
}

/// One turn: what the learner said and how, the tutor's reply, and its correction.
#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub turn_id: String,
    pub source: InputSource,
    pub learner: String,
    /// The reply; empty until one arrives.
    pub tutor: String,
    /// The learner cut the reply short.
    pub interrupted: bool,
    pub correction: Option<NoteCorrection>,
}

/// The conversation's turns in the order they started, with when it started, at what level and
/// with which model.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionRecord {
    started: DateTime<FixedOffset>,
    pub level: CefrLevel,
    pub conversation_model: String,
    turns: Vec<Turn>,
}

impl SessionRecord {
    #[must_use]
    pub const fn new(
        started: DateTime<FixedOffset>,
        level: CefrLevel,
        conversation_model: String,
    ) -> Self {
        Self {
            started,
            level,
            conversation_model,
            turns: Vec::new(),
        }
    }

    /// When the conversation started, to the microsecond, with its offset.
    #[must_use]
    pub const fn started(&self) -> DateTime<FixedOffset> {
        self.started
    }

    #[must_use]
    pub fn turns(&self) -> &[Turn] {
        &self.turns
    }

    fn turn(&mut self, turn_id: &str) -> Option<&mut Turn> {
        self.turns.iter_mut().find(|turn| turn.turn_id == turn_id)
    }

    /// A fresh turn under `turn_id`. A repeated id replaces the whole turn in its place, as a
    /// Python `dict` keeps a key's first position.
    pub fn learner(&mut self, turn_id: &str, text: &str, source: InputSource) {
        let fresh = Turn {
            turn_id: turn_id.to_owned(),
            source,
            learner: text.to_owned(),
            tutor: String::new(),
            interrupted: false,
            correction: None,
        };
        match self.turn(turn_id) {
            Some(turn) => *turn = fresh,
            None => self.turns.push(fresh),
        }
    }

    /// The turn's reply, and whether it was cut short: every reply overwrites the last.
    pub fn tutor(&mut self, turn_id: &str, text: &str, interrupted: bool) {
        if let Some(turn) = self.turn(turn_id) {
            text.clone_into(&mut turn.tutor);
            turn.interrupted = interrupted;
        }
    }

    /// The turn's correction. No items means nothing to fix: the turn keeps what it had.
    pub fn correction(&mut self, turn_id: &str, corrected: &str, items: &[CorrectionItem]) {
        if items.is_empty() {
            return;
        }
        if let Some(turn) = self.turn(turn_id) {
            turn.correction = Some(NoteCorrection {
                corrected: corrected.to_owned(),
                items: items.to_vec(),
            });
        }
    }
}

/// The front matter keys the Notes pass owns; every other key and the body are the learner's.
pub const AGENT_KEYS: [&str; 9] = [
    "notes",
    "notes_attempts",
    "notes_error",
    "title",
    "summary",
    "topic",
    "mistakes",
    "vocabulary",
    "requests",
];

/// A session note's `notes`: whether the Notes pass has written its keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteStatus {
    Pending,
    Done,
}

/// A mistake the Notes pass recorded: its key (a slug), its label and examples.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteMistake {
    pub key: String,
    pub label: String,
    pub examples: Vec<String>,
}

/// A session note's front matter, as the api reads it back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionMeta {
    pub path: RelPath,
    pub started: DateTime<FixedOffset>,
    pub notes: NoteStatus,
    pub attempts: i64,
    pub title: Option<String>,
    pub summary: Option<String>,
    pub mistakes: Vec<NoteMistake>,
    pub requests: Vec<String>,
    /// When the conversation ended; `None` when the note has no readable `ended`.
    pub ended: Option<DateTime<FixedOffset>>,
}

fn turn_lines(turn: &Turn) -> String {
    let you = if turn.source == InputSource::Text {
        "**You:**"
    } else {
        "**You (voice):**"
    };
    let mut lines = format!("{you} {}\n\n", turn.learner);
    if let Some(correction) = turn.correction.as_ref().filter(|c| !c.items.is_empty()) {
        let _ = writeln!(lines, "> **Correction:** {}", correction.corrected);
        for item in &correction.items {
            let _ = writeln!(
                lines,
                "> - ~~{}~~ → **{}**: {}",
                item.original, item.suggestion, item.explanation
            );
        }
        lines.push('\n');
    }
    if !turn.tutor.is_empty() {
        let interrupted = if turn.interrupted {
            " *(interrupted)*"
        } else {
            ""
        };
        let _ = write!(lines, "**Tutor:** {}{interrupted}\n\n", turn.tutor);
    }
    lines
}

/// `isoformat()` of an aware time without its microseconds.
fn whole_seconds(at: DateTime<FixedOffset>) -> Value {
    let naive = at
        .naive_local()
        .with_nanosecond(0)
        .unwrap_or_else(|| at.naive_local());
    Value::Str(
        PyDateTime {
            naive,
            offset: Some(*at.offset()),
        }
        .isoformat('T'),
    )
}

/// `render_session_note`: the note the code writes when a conversation ends.
#[must_use]
pub fn render_session_note(record: &SessionRecord, ended: DateTime<FixedOffset>) -> String {
    let meta = vec![
        ("type".to_owned(), Value::Str("session".to_owned())),
        ("started".to_owned(), whole_seconds(record.started())),
        ("ended".to_owned(), whole_seconds(ended)),
        (
            "level".to_owned(),
            Value::Str(record.level.as_str().to_owned()),
        ),
        (
            "conversation_model".to_owned(),
            Value::Str(record.conversation_model.clone()),
        ),
        ("notes".to_owned(), Value::Str("pending".to_owned())),
        ("notes_attempts".to_owned(), Value::Int("0".to_owned())),
        ("notes_error".to_owned(), Value::Null),
    ];
    let mut body = String::from("\n## Conversation\n\n");
    for turn in record.turns() {
        body.push_str(&turn_lines(turn));
    }
    // Strings, an int and None, which `_dump` always writes.
    join_front_matter(&meta, &body).unwrap_or_default()
}

/// `_datetime`: a start or end time; one written without an offset (by hand, say) is the api's
/// local time; `None` for anything else, or a time with no local time.
fn datetime_of(value: Option<&Value>, zone: &LocalZone) -> Option<DateTime<FixedOffset>> {
    match value? {
        Value::Str(text) => local_aware(&from_isoformat(text)?, zone),
        Value::DateTime(datetime) => local_aware(datetime, zone),
        Value::Date(date) => zone(date.and_time(NaiveTime::MIN)),
        _ => None,
    }
}

fn text_of(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::Str(text) => Some(text.clone()),
        _ => None,
    }
}

/// `_strings`: a list's strings, nothing else.
fn strings_of(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Seq(items)) => items
            .iter()
            .filter_map(|item| match item {
                Value::Str(text) => Some(text.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// `dict.get(key)` on a loaded mapping.
fn get<'a>(entries: &'a [(Value, Value)], key: &str) -> Option<&'a Value> {
    entries
        .iter()
        .find(|(name, _)| matches!(name, Value::Str(name) if name == key))
        .map(|(_, value)| value)
}

/// `_mistakes`: the mistakes with a key; a key edited by hand ("Past Simple") still counts with
/// `past-simple`.
fn mistakes_of(value: Option<&Value>) -> Vec<NoteMistake> {
    let Some(Value::Seq(items)) = value else {
        return Vec::new();
    };
    let mut mistakes = Vec::new();
    for item in items.iter() {
        let Value::Map(entries) = item else {
            continue;
        };
        let Some(Value::Str(key)) = get(entries, "key") else {
            continue;
        };
        if strip(key).is_empty() {
            continue;
        }
        let label = match get(entries, "label") {
            Some(Value::Str(label)) if !label.is_empty() => label.clone(),
            _ => key.clone(),
        };
        mistakes.push(NoteMistake {
            key: slugify(key, "mistake"),
            label,
            examples: strings_of(get(entries, "examples")),
        });
    }
    mistakes
}

/// `read_session_meta`: the note's front matter, or `None` when it is not a readable session
/// note.
///
/// # Errors
/// An exception Python let past `_load` (`FrontMatterError::escaped`), which it raised here.
pub fn read_session_meta(
    path: &RelPath,
    text: &str,
    zone: &LocalZone,
) -> Result<Option<SessionMeta>, FrontMatterError> {
    let meta = match split_front_matter(text) {
        Ok((meta, _)) => meta,
        Err(error) if error.escaped => return Err(error),
        Err(_) => return Ok(None),
    };
    let field = |key: &str| {
        meta.iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    };
    let Some(started) = datetime_of(field("started"), zone) else {
        return Ok(None);
    };
    if !matches!(field("type"), Some(Value::Str(kind)) if kind == "session") {
        return Ok(None);
    }
    let attempts = match field("notes_attempts") {
        // Past 64 bits, 0 (ruling).
        Some(Value::Int(digits)) => digits.parse().unwrap_or(0),
        _ => 0,
    };
    let notes = if matches!(field("notes"), Some(Value::Str(notes)) if notes == "done") {
        NoteStatus::Done
    } else {
        NoteStatus::Pending
    };
    let mistakes = match field("mistakes") {
        Some(Value::Seq(_)) => mistakes_of(field("mistakes")),
        _ => Vec::new(),
    };
    Ok(Some(SessionMeta {
        path: path.clone(),
        started,
        notes,
        attempts,
        title: text_of(field("title")),
        summary: text_of(field("summary")),
        mistakes,
        requests: strings_of(field("requests")),
        ended: datetime_of(field("ended"), zone),
    }))
}

/// `transcript_for_model`: the note's body, or its first and last `budget / 2` characters when
/// it is longer.
///
/// # Errors
/// An exception Python let past `_load` (`FrontMatterError::escaped`), which it raised here.
pub fn transcript_for_model(text: &str, budget: usize) -> Result<String, FrontMatterError> {
    let body = match split_front_matter(text) {
        Ok((_, body)) => body,
        Err(error) if error.escaped => return Err(error),
        Err(_) => text,
    };
    let length = body.chars().count();
    if length <= budget {
        return Ok(body.to_owned());
    }
    let half = budget / 2;
    let head: String = body.chars().take(half).collect();
    let tail: String = body.chars().skip(length - half).collect();
    Ok(format!("{head}\n\n[…]\n\n{tail}"))
}
