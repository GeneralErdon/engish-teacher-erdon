//! The realtime protocol on `/ws/session` (docs/architecture.md, "Realtime protocol").
//!
//! Text frames carry these JSON events; binary frames carry audio: the learner's microphone from
//! the client, the tutor's voice from the server (formats in [`crate::audio`]). Every event has a
//! `type` (the discriminator, on [`ClientEvent`] and [`ServerEvent`]) and a protocol version `v`.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::Write as _;

use jiter::JsonValue;
use serde::ser::{Error as _, SerializeMap as _};
use serde::{Deserialize, Serialize, Serializer};

use crate::learner::CefrLevel;
use crate::python::{self, PyValue};

pub const PROTOCOL_VERSION: u8 = 1;

fn protocol_version() -> u8 {
    PROTOCOL_VERSION
}

literal_enum! {
    pub enum CorrectionKind {
        Grammar = "grammar",
        Vocabulary = "vocabulary",
        Spelling = "spelling",
        Naturalness = "naturalness",
    }
}

literal_enum! {
    pub enum ErrorCode {
        BadEvent = "bad_event",
        NotStarted = "not_started",
        LlmFailed = "llm_failed",
        SttFailed = "stt_failed",
        TtsFailed = "tts_failed",
        NoSpeech = "no_speech",
        AudioTooShort = "audio_too_short",
        SpeechModelMissing = "speech_model_missing",
        SpeechEngineUnavailable = "speech_engine_unavailable",
        CorrectionsFailed = "corrections_failed",
    }
}

literal_enum! {
    pub enum InputSource { Text = "text", Voice = "voice" }
}

// ---------------------------------------------------------------- client -> server

/// Begin a conversation. Level and explanation language come from the learner profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionStart {
    #[serde(default = "protocol_version")]
    pub v: u8,
    #[serde(default)]
    pub topic: Option<String>,
    /// The tutor reads its replies aloud.
    #[serde(default)]
    pub speak: bool,
}

/// Change session options. Applies from the next reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionUpdate {
    #[serde(default = "protocol_version")]
    pub v: u8,
    pub speak: bool,
}

/// A typed message from the learner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputText {
    #[serde(default = "protocol_version")]
    pub v: u8,
    pub text: String,
}

/// The learner finished speaking: transcribe the audio sent so far.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputCommit {
    #[serde(default = "protocol_version")]
    pub v: u8,
}

/// Stop the tutor's current reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputInterrupt {
    #[serde(default = "protocol_version")]
    pub v: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionEnd {
    #[serde(default = "protocol_version")]
    pub v: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ClientEvent {
    #[serde(rename = "session.start")]
    SessionStart(SessionStart),
    #[serde(rename = "session.update")]
    SessionUpdate(SessionUpdate),
    #[serde(rename = "input.text")]
    InputText(InputText),
    #[serde(rename = "input.commit")]
    InputCommit(InputCommit),
    #[serde(rename = "input.interrupt")]
    InputInterrupt(InputInterrupt),
    #[serde(rename = "session.end")]
    SessionEnd(SessionEnd),
}

// ---------------------------------------------------------------- server -> client

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionReady {
    #[serde(default = "protocol_version")]
    pub v: u8,
    pub level: CefrLevel,
    /// Label of the active chat model provider, e.g. "Ollama Cloud".
    pub provider: String,
    pub model: String,
}

/// What the learner said (or typed) in this turn, as the server will use it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranscriptFinal {
    #[serde(default = "protocol_version")]
    pub v: u8,
    pub turn_id: String,
    pub text: String,
    pub source: InputSource,
    /// Speech-to-text time, from the end of speech to this event (voice turns only).
    #[serde(default)]
    pub stt_ms: Option<i64>,
    /// The turn went over the longest-turn setting and was transcribed up to it.
    #[serde(default)]
    pub cut: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssistantTextDelta {
    #[serde(default = "protocol_version")]
    pub v: u8,
    pub turn_id: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssistantTextDone {
    #[serde(default = "protocol_version")]
    pub v: u8,
    pub turn_id: String,
    /// The whole reply (what was sent so far, if interrupted).
    pub text: String,
    #[serde(default)]
    pub interrupted: bool,
}

/// The tutor's voice for this reply follows as binary frames: PCM16 little-endian, mono, at
/// `sample_rate`, sentence by sentence as the reply is generated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssistantAudioStarted {
    #[serde(default = "protocol_version")]
    pub v: u8,
    pub turn_id: String,
    pub sample_rate: i64,
}

/// No more audio for this reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssistantAudioDone {
    #[serde(default = "protocol_version")]
    pub v: u8,
    pub turn_id: String,
    #[serde(default)]
    pub interrupted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CorrectionItem {
    pub original: String,
    pub suggestion: String,
    pub kind: CorrectionKind,
    pub explanation: String,
}

/// Feedback on the learner's message. `corrected == text` and no items: nothing to fix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Correction {
    #[serde(default = "protocol_version")]
    pub v: u8,
    pub turn_id: String,
    pub corrected: String,
    pub items: Vec<CorrectionItem>,
    /// From the learner's message to this event.
    pub latency_ms: i64,
}

/// Latency of the tutor's reply, in milliseconds, from the learner's message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnMetrics {
    #[serde(default = "protocol_version")]
    pub v: u8,
    pub turn_id: String,
    /// Until the tutor's first word; `None` if the reply was empty.
    pub first_token_ms: Option<i64>,
    /// Until the whole reply.
    pub reply_ms: i64,
    /// Until the tutor's voice starts; `None` if the reply was not spoken.
    #[serde(default)]
    pub first_audio_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErrorEvent {
    #[serde(default = "protocol_version")]
    pub v: u8,
    pub code: ErrorCode,
    pub message: String,
    pub retryable: bool,
}

/// Written as pydantic's `model_dump_json()`: `v`, then `type`, then the event's fields.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type")]
pub enum ServerEvent {
    #[serde(rename = "session.ready")]
    SessionReady(SessionReady),
    #[serde(rename = "transcript.final")]
    TranscriptFinal(TranscriptFinal),
    #[serde(rename = "assistant.text.delta")]
    AssistantTextDelta(AssistantTextDelta),
    #[serde(rename = "assistant.text.done")]
    AssistantTextDone(AssistantTextDone),
    #[serde(rename = "assistant.audio.started")]
    AssistantAudioStarted(AssistantAudioStarted),
    #[serde(rename = "assistant.audio.done")]
    AssistantAudioDone(AssistantAudioDone),
    #[serde(rename = "correction")]
    Correction(Correction),
    #[serde(rename = "turn.metrics")]
    TurnMetrics(TurnMetrics),
    #[serde(rename = "error")]
    ErrorEvent(ErrorEvent),
}

impl ServerEvent {
    /// The event's `type`.
    #[must_use]
    pub const fn tag(&self) -> &'static str {
        match self {
            Self::SessionReady(_) => "session.ready",
            Self::TranscriptFinal(_) => "transcript.final",
            Self::AssistantTextDelta(_) => "assistant.text.delta",
            Self::AssistantTextDone(_) => "assistant.text.done",
            Self::AssistantAudioStarted(_) => "assistant.audio.started",
            Self::AssistantAudioDone(_) => "assistant.audio.done",
            Self::Correction(_) => "correction",
            Self::TurnMetrics(_) => "turn.metrics",
            Self::ErrorEvent(_) => "error",
        }
    }
}

impl Serialize for ServerEvent {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let fields = match self {
            Self::SessionReady(event) => serde_json::to_value(event),
            Self::TranscriptFinal(event) => serde_json::to_value(event),
            Self::AssistantTextDelta(event) => serde_json::to_value(event),
            Self::AssistantTextDone(event) => serde_json::to_value(event),
            Self::AssistantAudioStarted(event) => serde_json::to_value(event),
            Self::AssistantAudioDone(event) => serde_json::to_value(event),
            Self::Correction(event) => serde_json::to_value(event),
            Self::TurnMetrics(event) => serde_json::to_value(event),
            Self::ErrorEvent(event) => serde_json::to_value(event),
        }
        .map_err(S::Error::custom)?;
        let serde_json::Value::Object(fields) = fields else {
            return Err(S::Error::custom("an event is written as an object"));
        };
        let mut map = serializer.serialize_map(Some(fields.len() + 1))?;
        for (key, value) in &fields {
            map.serialize_entry(key, value)?;
            if key == "v" {
                map.serialize_entry("type", self.tag())?;
            }
        }
        map.end()
    }
}

// ---------------------------------------------------------------- reading a client event

/// The client events' tags, in `CLIENT_EVENT`'s order.
const TAGS: [&str; 6] = [
    "session.start",
    "session.update",
    "input.text",
    "input.commit",
    "input.interrupt",
    "session.end",
];

/// What pydantic calls the union in its count line.
const UNION: &str =
    "tagged-union[SessionStart,SessionUpdate,InputText,InputCommit,InputInterrupt,SessionEnd]";

/// The longest `topic` and `text`, in characters.
const MAX_TOPIC: usize = 200;
const MAX_TEXT: usize = 4000;

/// One error of pydantic's: where, what, why, and the input as it prints it.
struct Problem {
    loc: Vec<String>,
    kind: &'static str,
    msg: String,
    input: String,
    input_type: &'static str,
}

impl Problem {
    fn new(loc: Vec<String>, (kind, msg): Refusal, input: &JsonValue<'_>) -> Self {
        let input = py(input);
        Self {
            loc,
            kind,
            msg,
            input: python::cut(python::repr(&input)),
            input_type: input.type_name(),
        }
    }
}

/// Why a value is refused: its `type` and `msg`.
type Refusal = (&'static str, String);

fn refusal(kind: &'static str, msg: &str) -> Refusal {
    (kind, msg.to_owned())
}

/// A text frame as `CLIENT_EVENT.validate_json` reads it. `Err` holds pydantic's
/// `str(ValidationError)`, the `bad_event` message.
///
/// The frame is parsed as pydantic-core parses JSON, with jiter: its own error texts with a line
/// and a byte column, a nesting limit of 200, `NaN` and `Infinity` read as floats, and a repeated
/// key taking its last value.
///
/// # Errors
/// The frame is not JSON, or not a client event.
pub fn parse_client_event(text: &str) -> Result<ClientEvent, String> {
    let invalid = |description: String| {
        report(&[Problem {
            loc: Vec::new(),
            kind: "json_invalid",
            msg: format!("Invalid JSON: {description}"),
            input: python::cut(python::string_repr(&python::points(text))),
            input_type: "str",
        }])
    };
    let data = text.as_bytes();
    let value = JsonValue::parse(data, true).map_err(|error| invalid(error.description(data)))?;
    read_event(&value).map_err(|problems| report(&problems))
}

/// `str(ValidationError)`: the count line, then each error with its location (when it has
/// one), message, input and link.
fn report(problems: &[Problem]) -> String {
    let count = problems.len();
    let mut text = format!(
        "{count} validation error{} for {UNION}",
        if count == 1 { "" } else { "s" }
    );
    for problem in problems {
        text.push('\n');
        if !problem.loc.is_empty() {
            let parts: Vec<Cow<'_, str>> = problem
                .loc
                .iter()
                .map(|part| {
                    if part.contains('.') {
                        Cow::Owned(format!("`{part}`"))
                    } else {
                        Cow::Borrowed(part.as_str())
                    }
                })
                .collect();
            text.push_str(&parts.join("."));
            text.push('\n');
        }
        let _ = write!(
            text,
            "  {} [type={}, input_value={}, input_type={}]\n    For further information visit \
             https://errors.pydantic.dev/2.14/v/{}",
            problem.msg, problem.kind, problem.input, problem.input_type, problem.kind
        );
    }
    text
}

/// The JSON value as pydantic hands it to Python: an object becomes a dict, a repeated key
/// keeping its first place and its last value.
fn py(value: &JsonValue<'_>) -> PyValue {
    match value {
        JsonValue::Null => PyValue::None,
        JsonValue::Bool(flag) => PyValue::Bool(*flag),
        JsonValue::Int(int) => PyValue::Int(int.to_string()),
        JsonValue::BigInt(int) => PyValue::Int(int.to_string()),
        JsonValue::Float(float) => PyValue::Float(*float),
        JsonValue::Str(text) => PyValue::text(text),
        JsonValue::Array(items) => PyValue::List(items.iter().map(py).collect()),
        JsonValue::Object(entries) => {
            let mut dict: Vec<(Vec<u32>, PyValue)> = Vec::new();
            let mut places: HashMap<&str, usize> = HashMap::new();
            for (key, value) in entries.iter() {
                let value = py(value);
                if let Some(&place) = places.get(key.as_ref()) {
                    dict[place].1 = value;
                } else {
                    places.insert(key.as_ref(), dict.len());
                    dict.push((python::points(key), value));
                }
            }
            PyValue::Dict(dict)
        }
    }
}

/// The tagged union: an object, its `type` (the last one), then that event's model.
fn read_event(value: &JsonValue<'_>) -> Result<ClientEvent, Vec<Problem>> {
    let JsonValue::Object(entries) = value else {
        return Err(vec![Problem::new(
            Vec::new(),
            refusal("dict_type", "Input should be an object"),
            value,
        )]);
    };
    let Some(tag) = last(entries, "type") else {
        return Err(vec![Problem::new(
            Vec::new(),
            refusal(
                "union_tag_not_found",
                "Unable to extract tag using discriminator 'type'",
            ),
            value,
        )]);
    };
    let tag = match tag {
        JsonValue::Str(tag) if TAGS.contains(&tag.as_ref()) => {
            TAGS.into_iter().find(|known| *known == tag.as_ref())
        }
        _ => None,
    };
    let Some(tag) = tag else {
        let found = python::str_of(&py(last(entries, "type").unwrap_or(&JsonValue::Null)));
        let expected: Vec<String> = TAGS.iter().map(|tag| format!("'{tag}'")).collect();
        return Err(vec![Problem::new(
            Vec::new(),
            (
                "union_tag_invalid",
                format!(
                    "Input tag '{found}' found using 'type' does not match any of the expected \
                     tags: {}",
                    expected.join(", ")
                ),
            ),
            value,
        )]);
    };
    let entries = entries.as_slice();
    match tag {
        "session.start" => {
            let mut model = Model::new(tag, entries, value, &["v", "type", "topic", "speak"]);
            let v = model.optional("v", PROTOCOL_VERSION, version);
            let topic = model.optional("topic", None, topic);
            let speak = model.optional("speak", false, boolean);
            model.done(|| {
                ClientEvent::SessionStart(SessionStart {
                    v: v.expect("checked"),
                    topic: topic.expect("checked"),
                    speak: speak.expect("checked"),
                })
            })
        }
        "session.update" => {
            let mut model = Model::new(tag, entries, value, &["v", "type", "speak"]);
            let v = model.optional("v", PROTOCOL_VERSION, version);
            let speak = model.required("speak", boolean);
            model.done(|| {
                ClientEvent::SessionUpdate(SessionUpdate {
                    v: v.expect("checked"),
                    speak: speak.expect("checked"),
                })
            })
        }
        "input.text" => {
            let mut model = Model::new(tag, entries, value, &["v", "type", "text"]);
            let v = model.optional("v", PROTOCOL_VERSION, version);
            let text = model.required("text", input_text);
            model.done(|| {
                ClientEvent::InputText(InputText {
                    v: v.expect("checked"),
                    text: text.expect("checked"),
                })
            })
        }
        _ => {
            let mut model = Model::new(tag, entries, value, &["v", "type"]);
            let v = model.optional("v", PROTOCOL_VERSION, version);
            model.done(|| {
                let v = v.expect("checked");
                match tag {
                    "input.commit" => ClientEvent::InputCommit(InputCommit { v }),
                    "input.interrupt" => ClientEvent::InputInterrupt(InputInterrupt { v }),
                    _ => ClientEvent::SessionEnd(SessionEnd { v }),
                }
            })
        }
    }
}

/// The last value of `key`: a JSON object read by pydantic keeps the last of repeated keys.
fn last<'a, 'j>(
    entries: &'a [(Cow<'j, str>, JsonValue<'j>)],
    key: &str,
) -> Option<&'a JsonValue<'j>> {
    entries
        .iter()
        .rev()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

/// One event's model being read, in JSON mode: every extra key first (each time it appears, in
/// input order), then the fields' problems in the model's order.
struct Model<'a, 'j> {
    tag: &'static str,
    entries: &'a [(Cow<'j, str>, JsonValue<'j>)],
    whole: &'a JsonValue<'j>,
    problems: Vec<Problem>,
}

impl<'a, 'j> Model<'a, 'j> {
    fn new(
        tag: &'static str,
        entries: &'a [(Cow<'j, str>, JsonValue<'j>)],
        whole: &'a JsonValue<'j>,
        known: &[&str],
    ) -> Self {
        let problems = entries
            .iter()
            .filter(|(key, _)| !known.contains(&key.as_ref()))
            .map(|(key, value)| {
                Problem::new(
                    vec![tag.to_owned(), key.to_string()],
                    refusal("extra_forbidden", "Extra inputs are not permitted"),
                    value,
                )
            })
            .collect();
        Self {
            tag,
            entries,
            whole,
            problems,
        }
    }

    fn loc(&self, field: &str) -> Vec<String> {
        vec![self.tag.to_owned(), field.to_owned()]
    }

    fn required<T>(
        &mut self,
        field: &str,
        read: impl FnOnce(&JsonValue<'_>) -> Result<T, Refusal>,
    ) -> Option<T> {
        if let Some(value) = last(self.entries, field) {
            return self.record(field, value, read);
        }
        let problem = Problem::new(
            self.loc(field),
            refusal("missing", "Field required"),
            self.whole,
        );
        self.problems.push(problem);
        None
    }

    fn optional<T>(
        &mut self,
        field: &str,
        default: T,
        read: impl FnOnce(&JsonValue<'_>) -> Result<T, Refusal>,
    ) -> Option<T> {
        match last(self.entries, field) {
            Some(value) => self.record(field, value, read),
            None => Some(default),
        }
    }

    fn record<T>(
        &mut self,
        field: &str,
        value: &JsonValue<'_>,
        read: impl FnOnce(&JsonValue<'_>) -> Result<T, Refusal>,
    ) -> Option<T> {
        match read(value) {
            Ok(read) => Some(read),
            Err(refused) => {
                let problem = Problem::new(self.loc(field), refused, value);
                self.problems.push(problem);
                None
            }
        }
    }

    fn done(self, build: impl FnOnce() -> ClientEvent) -> Result<ClientEvent, Vec<Problem>> {
        if self.problems.is_empty() {
            Ok(build())
        } else {
            Err(self.problems)
        }
    }
}

/// `v: Literal[1]` in JSON mode: `1`, `true` and the float `1.0` are 1; an integer past 64 bits
/// cannot be compared at all.
fn version(value: &JsonValue<'_>) -> Result<u8, Refusal> {
    match value {
        JsonValue::Int(1) | JsonValue::Bool(true) => Ok(PROTOCOL_VERSION),
        JsonValue::Float(float) if float.to_bits() == 1.0_f64.to_bits() => Ok(PROTOCOL_VERSION),
        JsonValue::BigInt(int) if i64::try_from(int).is_err() => Err(refusal(
            "int_parsing_size",
            "Unable to parse input string as an integer, exceeded maximum size",
        )),
        _ => Err(refusal("literal_error", "Input should be 1")),
    }
}

/// `topic: str | None` of at most 200 characters.
fn topic(value: &JsonValue<'_>) -> Result<Option<String>, Refusal> {
    match value {
        JsonValue::Null => Ok(None),
        other => {
            let text = string(other)?;
            if text.chars().count() > MAX_TOPIC {
                return Err(refusal(
                    "string_too_long",
                    &format!("String should have at most {MAX_TOPIC} characters"),
                ));
            }
            Ok(Some(text))
        }
    }
}

/// `text: str` of 1 to 4000 characters.
fn input_text(value: &JsonValue<'_>) -> Result<String, Refusal> {
    let text = string(value)?;
    let length = text.chars().count();
    if length < 1 {
        return Err(refusal(
            "string_too_short",
            "String should have at least 1 character",
        ));
    }
    if length > MAX_TEXT {
        return Err(refusal(
            "string_too_long",
            &format!("String should have at most {MAX_TEXT} characters"),
        ));
    }
    Ok(text)
}

fn string(value: &JsonValue<'_>) -> Result<String, Refusal> {
    match value {
        JsonValue::Str(text) => Ok(text.to_string()),
        _ => Err(refusal("string_type", "Input should be a valid string")),
    }
}

/// A `bool` in lax JSON mode: `true` and `false`, the numbers 0 and 1, and the strings
/// `0 off f false n no` and `1 on t true y yes` in any case. Other i64s and whole floats are
/// `bool_parsing`; the rest (a big integer, which jiter makes of 19 digits or more) `bool_type`.
fn boolean(value: &JsonValue<'_>) -> Result<bool, Refusal> {
    let parsing = || {
        refusal(
            "bool_parsing",
            "Input should be a valid boolean, unable to interpret input",
        )
    };
    let not_a_bool = || refusal("bool_type", "Input should be a valid boolean");
    match value {
        JsonValue::Bool(flag) => Ok(*flag),
        JsonValue::Int(0) => Ok(false),
        JsonValue::Int(1) => Ok(true),
        JsonValue::Int(_) => Err(parsing()),
        JsonValue::Float(float) if *float == 0.0 => Ok(false),
        JsonValue::Float(float) if float.to_bits() == 1.0_f64.to_bits() => Ok(true),
        JsonValue::Float(float)
            if float.fract() == 0.0 && float.abs() < 9.223_372_036_854_776e18 =>
        {
            Err(parsing())
        }
        JsonValue::Str(text) => match text.to_ascii_lowercase().as_str() {
            "0" | "off" | "f" | "false" | "n" | "no" => Ok(false),
            "1" | "on" | "t" | "true" | "y" | "yes" => Ok(true),
            _ => Err(parsing()),
        },
        _ => Err(not_a_bool()),
    }
}
