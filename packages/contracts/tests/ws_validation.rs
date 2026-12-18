//! The WebSocket text frames are read, and the server's events written, exactly as the Python
//! api does (`vt_api/http/ws.py`).
//!
//! **Reading:** [`ws::parse_client_event`] is `CLIENT_EVENT.validate_json(text)`. A frame it
//! refuses is answered with a `bad_event` error whose message is `str(ValidationError)`, so the
//! `Err` text is pydantic's to the byte:
//!
//! - its count line, `N validation error(s) for tagged-union[SessionStart,…,SessionEnd]`;
//! - per error, the location (the event's tag, then the field; a part holding a `.` in
//!   backticks; no line at all for an empty location), the message, then
//!   `[type=…, input_value=…, input_type=…]`, where the value is Python's `repr()` of the JSON
//!   value, cut to its first 25 and last 24 bytes (on character boundaries) past 50 bytes;
//! - the `For further information visit https://errors.pydantic.dev/2.14/v/<type>` line.
//!
//! JSON mode differs from the request bodies' Python mode (`speech_validation.rs`): broken JSON
//! is reported with the JSON parser's own words and a line and byte column; `NaN` and
//! `Infinity` are read; an integer of 19 digits or more is not a boolean; and the extra fields
//! come first, each time they appear, before the fields' problems.
//!
//! **Writing:** every [`ServerEvent`] serializes as `event.model_dump_json()`: `v`, then `type`,
//! then the fields in the model's order, `None` as `null`, non-ASCII text as it is.
//!
//! The cases are the `client_events` and `server_events` parts of `tests/golden/speech_ws.json`,
//! recorded by `tests/golden/record_speech_ws.py` from the pydantic models.

use std::collections::BTreeSet;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use vt_contracts::learner::CefrLevel;
use vt_contracts::validate::Literal;
use vt_contracts::ws::{
    self, AssistantAudioDone, AssistantAudioStarted, AssistantTextDelta, AssistantTextDone,
    ClientEvent, Correction, CorrectionItem, CorrectionKind, ErrorCode, ErrorEvent, InputSource,
    InputText, ServerEvent, SessionReady, SessionStart, SessionUpdate, TranscriptFinal,
    TurnMetrics,
};

const GOLDEN: &str = include_str!("golden/speech_ws.json");

/// The client-event sections of the golden, each tested on its own below.
const SECTIONS: [&str; 10] = [
    "valid",
    "versions",
    "tags",
    "fields",
    "extras",
    "reprs",
    "broken_json",
    "long_numbers",
    "not_an_object",
    "large",
];

/// What pydantic calls the union in the count line.
const UNION: &str =
    "tagged-union[SessionStart,SessionUpdate,InputText,InputCommit,InputInterrupt,SessionEnd]";

fn golden() -> Value {
    serde_json::from_str(GOLDEN).expect("tests/golden/speech_ws.json is a JSON object")
}

fn count(value: &Value) -> usize {
    usize::try_from(value.as_u64().expect("a count")).expect("a count fits in usize")
}

/// The frame a case holds: whole, or rebuilt from its parts (`[piece, count]`, each piece
/// `count` times; `[template, count, "numbered"]`, the template `count` times with `{i}`
/// counting from 0).
fn frame(case: &Value) -> String {
    if let Some(frame) = case.get("frame") {
        return frame.as_str().expect("a frame is a string").to_owned();
    }
    let mut text = String::new();
    for part in case["frame_parts"]
        .as_array()
        .expect("frame or frame_parts")
    {
        let part = part.as_array().expect("a part is a list");
        let piece = part[0].as_str().expect("a part's piece");
        let times = count(&part[1]);
        match part.get(2).and_then(Value::as_str) {
            None => text.push_str(&piece.repeat(times)),
            Some("numbered") => {
                for index in 0..times {
                    text.push_str(&piece.replace("{i}", &index.to_string()));
                }
            }
            Some(other) => panic!("an unknown kind of part: {other}"),
        }
    }
    text
}

/// What pydantic made of a frame.
enum Expected {
    /// The event, as `model_dump(mode="json")`.
    Event(Value),
    /// `str(ValidationError)`.
    Message(String),
    /// A message too long for the golden: its UTF-8 length and its ends.
    LongMessage {
        bytes: usize,
        head: String,
        tail: String,
    },
}

fn expected(case: &Value) -> Expected {
    if let Some(event) = case.get("ok") {
        return Expected::Event(event.clone());
    }
    if let Some(message) = case.get("error") {
        return Expected::Message(message.as_str().expect("a message").to_owned());
    }
    Expected::LongMessage {
        bytes: count(&case["error_bytes"]),
        head: case["error_head"].as_str().expect("error_head").to_owned(),
        tail: case["error_tail"].as_str().expect("error_tail").to_owned(),
    }
}

/// `text` for a failure report: whole, or its start and its length.
fn shorten(text: &str) -> String {
    const LIMIT: usize = 240;
    if text.chars().count() <= LIMIT {
        format!("{text:?}")
    } else {
        format!(
            "{:?}… ({} bytes)",
            text.chars().take(LIMIT).collect::<String>(),
            text.len()
        )
    }
}

/// Where two messages part, with a little of each from a few characters before.
fn first_difference(expected: &str, actual: &str) -> String {
    const CONTEXT: usize = 80;
    let same = expected
        .chars()
        .zip(actual.chars())
        .take_while(|(wanted, got)| wanted == got)
        .count();
    let from = same.saturating_sub(CONTEXT / 2);
    let window = |text: &str| -> String { text.chars().skip(from).take(CONTEXT * 2).collect() };
    format!(
        "they part after {same} characters:\n    expected …{:?}\n    actual   …{:?}",
        window(expected),
        window(actual)
    )
}

/// How `actual` differs from what pydantic did, if it does.
fn difference(expected: &Expected, actual: &Result<ClientEvent, String>) -> Option<String> {
    match (expected, actual) {
        (Expected::Event(wanted), Ok(event)) => {
            let written = serde_json::to_value(event).expect("an event serializes");
            (written != *wanted)
                .then(|| format!("  expected the event {wanted}\n  read the event     {written}"))
        }
        (Expected::Event(wanted), Err(message)) => Some(format!(
            "  expected the event {wanted}\n  refused with {}",
            shorten(message)
        )),
        (Expected::Message(wanted), Err(message)) => (message != wanted).then(|| {
            format!(
                "  expected {}\n  actual   {}\n  {}",
                shorten(wanted),
                shorten(message),
                first_difference(wanted, message)
            )
        }),
        (Expected::LongMessage { bytes, head, tail }, Err(message)) => {
            let same = message.len() == *bytes
                && message.starts_with(head.as_str())
                && message.ends_with(tail.as_str());
            (!same).then(|| {
                format!(
                    "  expected {bytes} bytes, starting {}\n    and ending {}\n  actual   {}\n    \
                     ending {}",
                    shorten(head),
                    shorten(&last_chars(tail, 240)),
                    shorten(message),
                    shorten(&last_chars(message, 240)),
                )
            })
        }
        (Expected::Message(_) | Expected::LongMessage { .. }, Ok(event)) => Some(format!(
            "  expected a refusal, read the event {}",
            serde_json::to_value(event).expect("an event serializes")
        )),
    }
}

fn last_chars(text: &str, count: usize) -> String {
    let skip = text.chars().count().saturating_sub(count);
    text.chars().skip(skip).collect()
}

/// Runs every frame of a golden section through `parse_client_event` and reports each
/// difference from pydantic.
fn section_matches_pydantic(section: &str) {
    let golden = golden();
    let cases = golden["client_events"][section]
        .as_array()
        .unwrap_or_else(|| panic!("no client_events.{section} in the golden"));
    let mut failures = Vec::new();
    for case in cases {
        let name = case["name"].as_str().expect("a case has a name");
        let text = frame(case);
        let actual = ws::parse_client_event(&text);
        if let Some(difference) = difference(&expected(case), &actual) {
            failures.push(format!(
                "{section} / {name}\n  frame:    {}\n{difference}",
                shorten(&text)
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} {section} frames differ from pydantic:\n\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n\n")
    );
}

// ---------------------------------------------------------------- client events, from the golden

#[test]
fn valid_events_are_read_as_pydantic_reads_them() {
    section_matches_pydantic("valid");
}

#[test]
fn the_protocol_version_is_checked_as_pydantic_does() {
    section_matches_pydantic("versions");
}

#[test]
fn event_types_are_told_apart_as_pydantic_does() {
    section_matches_pydantic("tags");
}

#[test]
fn fields_are_checked_as_pydantic_does() {
    section_matches_pydantic("fields");
}

#[test]
fn extra_fields_are_refused_as_pydantic_does() {
    section_matches_pydantic("extras");
}

#[test]
fn refused_values_are_printed_as_python_prints_them() {
    section_matches_pydantic("reprs");
}

#[test]
fn broken_json_is_reported_as_pydantic_reports_it() {
    section_matches_pydantic("broken_json");
}

/// pydantic-core's JSON parser stops at a number longer than 4300 characters, its minus sign
/// counted, wherever the number is and whatever follows it; an exponent's digits are not an
/// integer, and a number inside a string is not a number.
#[test]
fn long_numbers_are_read_as_pydantic_reads_them() {
    section_matches_pydantic("long_numbers");
}

#[test]
fn json_that_is_not_an_object_is_refused_as_pydantic_does() {
    section_matches_pydantic("not_an_object");
}

#[test]
fn frames_of_a_megabyte_are_answered_as_pydantic_answers_them() {
    section_matches_pydantic("large");
}

#[test]
fn every_recorded_section_is_tested() {
    let golden = golden();
    let mut recorded: Vec<&str> = golden["client_events"]
        .as_object()
        .expect("the golden has client_events")
        .keys()
        .map(String::as_str)
        .collect();
    recorded.sort_unstable();
    let mut tested = SECTIONS.to_vec();
    tested.sort_unstable();
    assert_eq!(recorded, tested);
}

// ---------------------------------------------------------------- the Python tests

/// `test_ws.py::test_client_events_are_told_apart_by_type`.
#[test]
fn client_events_are_told_apart_by_type() {
    let event = ws::parse_client_event(r#"{"type": "input.text", "v": 1, "text": "Hi"}"#);

    assert_eq!(
        event,
        Ok(ClientEvent::InputText(InputText {
            v: 1,
            text: "Hi".to_owned(),
        }))
    );
}

/// `test_ws.py::test_version_and_type_default_on_the_way_out`: `SessionStart()` has every
/// field, and a frame with only its type reads as it.
#[test]
fn version_and_type_default_on_the_way_out() {
    let event = ClientEvent::SessionStart(SessionStart {
        v: ws::PROTOCOL_VERSION,
        topic: None,
        speak: false,
    });

    assert_eq!(
        serde_json::to_value(&event).expect("serializes"),
        json!({"v": 1, "type": "session.start", "topic": null, "speak": false})
    );
    assert_eq!(
        ws::parse_client_event(r#"{"type": "session.start"}"#),
        Ok(event)
    );
}

/// `test_ws.py::test_the_voice_can_be_switched_during_a_session`.
#[test]
fn the_voice_can_be_switched_during_a_session() {
    let event = ws::parse_client_event(r#"{"type": "session.update", "v": 1, "speak": true}"#);

    assert_eq!(
        event,
        Ok(ClientEvent::SessionUpdate(SessionUpdate {
            v: 1,
            speak: true
        }))
    );
}

/// `test_ws.py::test_rejects_invalid_client_events`.
#[test]
fn rejects_invalid_client_events() {
    for raw in [
        r#"{"type": "input.text", "v": 2, "text": "Hi"}"#,
        r#"{"type": "input.text", "v": 1, "text": ""}"#,
        r#"{"type": "input.audio", "v": 1}"#,
        r#"{"type": "session.start", "v": 1, "extra": true}"#,
    ] {
        assert!(
            ws::parse_client_event(raw).is_err(),
            "{raw} is read as an event"
        );
    }
}

/// `test_ws_api.py::test_invalid_events_get_an_error_and_the_session_goes_on`: the `bad_event`
/// message for an unknown type is pydantic's.
#[test]
fn an_unknown_event_type_gets_pydantics_message() {
    let message =
        ws::parse_client_event(r#"{"type": "dance", "v": 1}"#).expect_err("dance is not an event");

    assert_eq!(
        message,
        format!(
            "1 validation error for {UNION}\n  Input tag 'dance' found using 'type' does not \
             match any of the expected tags: 'session.start', 'session.update', 'input.text', \
             'input.commit', 'input.interrupt', 'session.end' [type=union_tag_invalid, \
             input_value={{'type': 'dance', 'v': 1}}, input_type=dict]\n    For further \
             information visit https://errors.pydantic.dev/2.14/v/union_tag_invalid"
        )
    );
}

/// Two problems in one event: the count line is plural, and each problem has its location,
/// its message and its link.
#[test]
fn the_bad_event_message_lists_every_problem() {
    let message = ws::parse_client_event(r#"{"type": "input.text", "v": 2, "text": ""}"#)
        .expect_err("two problems");

    assert_eq!(message, BAD_EVENT_MESSAGE);
}

const BAD_EVENT_MESSAGE: &str = "2 validation errors for \
    tagged-union[SessionStart,SessionUpdate,InputText,InputCommit,InputInterrupt,SessionEnd]\n\
    `input.text`.v\n  Input should be 1 [type=literal_error, input_value=2, input_type=int]\n    \
    For further information visit https://errors.pydantic.dev/2.14/v/literal_error\n\
    `input.text`.text\n  String should have at least 1 character [type=string_too_short, \
    input_value='', input_type=str]\n    For further information visit \
    https://errors.pydantic.dev/2.14/v/string_too_short";

/// `test_ws.py::test_server_events_round_trip`: a correction reads back as it was written.
#[test]
fn server_events_round_trip() {
    let correction = ServerEvent::Correction(Correction {
        v: ws::PROTOCOL_VERSION,
        turn_id: "t1".to_owned(),
        corrected: "I went home".to_owned(),
        items: vec![item(
            "have went",
            "went",
            CorrectionKind::Grammar,
            "Past simple.",
        )],
        latency_ms: 900,
    });

    let text = serde_json::to_string(&correction).expect("serializes");

    assert_eq!(
        serde_json::from_str::<ServerEvent>(&text).expect("reads back"),
        correction
    );
}

/// `test_ws.py::test_corrections_failed_is_an_error_code`.
#[test]
fn corrections_failed_is_an_error_code() {
    let event = ServerEvent::ErrorEvent(ErrorEvent {
        v: ws::PROTOCOL_VERSION,
        code: ErrorCode::CorrectionsFailed,
        message: "x".to_owned(),
        retryable: true,
    });

    let text = serde_json::to_string(&event).expect("serializes");

    assert_eq!(
        text,
        r#"{"v":1,"type":"error","code":"corrections_failed","message":"x","retryable":true}"#
    );
    assert_eq!(
        serde_json::from_str::<ServerEvent>(&text).expect("reads back"),
        event
    );
}

// ---------------------------------------------------------------- large frames in time

/// Generous for a debug build; a parse or a message that grows faster than its input does not
/// meet it.
const LARGE_BOUND: Duration = Duration::from_secs(15);

/// `parse_client_event(text)`, on a thread of its own, failing the test past `bound`.
fn parsed_within(text: String, bound: Duration) -> Result<ClientEvent, String> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let _ = sender.send(ws::parse_client_event(&text));
    });
    match receiver.recv_timeout(bound) {
        Ok(result) => result,
        Err(RecvTimeoutError::Timeout) => panic!("no answer within {bound:?}"),
        Err(RecvTimeoutError::Disconnected) => panic!("parse_client_event panicked"),
    }
}

#[test]
fn every_large_frame_is_answered_in_time() {
    let golden = golden();
    for case in golden["client_events"]["large"]
        .as_array()
        .expect("client_events.large")
    {
        let name = case["name"].as_str().expect("a case has a name");
        let text = frame(case);
        let started = std::time::Instant::now();
        let _ = parsed_within(text, LARGE_BOUND);
        assert!(
            started.elapsed() < LARGE_BOUND,
            "{name}: answered in {:?}",
            started.elapsed()
        );
    }
}

/// 150,000 extra keys: one error each, in the frame's order, as the golden's "three extra
/// fields" shows them, and the whole message written in time (it is about 29 MB, as Python's).
#[test]
fn a_frame_of_many_extra_keys_is_answered_in_time() {
    const KEYS: usize = 150_000;
    let keys: Vec<String> = (0..KEYS).map(|index| format!(r#""k{index}":0"#)).collect();
    let text = format!(r#"{{"type":"session.end",{}}}"#, keys.join(","));

    let message = parsed_within(text, LARGE_BOUND).expect_err("every key is extra");

    let blocks: Vec<String> = (0..KEYS)
        .map(|index| {
            format!(
                "`session.end`.k{index}\n  Extra inputs are not permitted [type=extra_forbidden, \
                 input_value=0, input_type=int]\n    For further information visit \
                 https://errors.pydantic.dev/2.14/v/extra_forbidden"
            )
        })
        .collect();
    let expected = format!(
        "{KEYS} validation errors for {UNION}\n{}",
        blocks.join("\n")
    );
    assert!(
        message == expected,
        "the message differs: {}",
        first_difference(&expected, &message)
    );
}

// ---------------------------------------------------------------- server events

/// Text that JSON writers escape differently: every short escape, NUL and U+001F, quotes, a
/// backslash, DEL, the line and paragraph separators, an emoji, `</script>` and a combining
/// accent. As the recorder's `ESCAPES`.
const ESCAPES: &str = "h\u{e9}llo \"q\" \\ \n\t\r\u{8}\u{c}\u{0}\u{1f}\u{7f}\u{2028}\u{2029} \
                       \u{1f600} </script> \u{e9}\u{301}";

fn item(
    original: &str,
    suggestion: &str,
    kind: CorrectionKind,
    explanation: &str,
) -> CorrectionItem {
    CorrectionItem {
        original: original.to_owned(),
        suggestion: suggestion.to_owned(),
        kind,
        explanation: explanation.to_owned(),
    }
}

fn ready(level: CefrLevel, provider: &str, model: &str) -> ServerEvent {
    ServerEvent::SessionReady(SessionReady {
        v: ws::PROTOCOL_VERSION,
        level,
        provider: provider.to_owned(),
        model: model.to_owned(),
    })
}

fn transcript(
    turn_id: &str,
    text: &str,
    source: InputSource,
    stt_ms: Option<i64>,
    cut: bool,
) -> ServerEvent {
    ServerEvent::TranscriptFinal(TranscriptFinal {
        v: ws::PROTOCOL_VERSION,
        turn_id: turn_id.to_owned(),
        text: text.to_owned(),
        source,
        stt_ms,
        cut,
    })
}

fn delta(text: &str) -> ServerEvent {
    ServerEvent::AssistantTextDelta(AssistantTextDelta {
        v: ws::PROTOCOL_VERSION,
        turn_id: "t1".to_owned(),
        text: text.to_owned(),
    })
}

fn done(turn_id: &str, text: &str, interrupted: bool) -> ServerEvent {
    ServerEvent::AssistantTextDone(AssistantTextDone {
        v: ws::PROTOCOL_VERSION,
        turn_id: turn_id.to_owned(),
        text: text.to_owned(),
        interrupted,
    })
}

fn audio_started(turn_id: &str, sample_rate: i64) -> ServerEvent {
    ServerEvent::AssistantAudioStarted(AssistantAudioStarted {
        v: ws::PROTOCOL_VERSION,
        turn_id: turn_id.to_owned(),
        sample_rate,
    })
}

fn audio_done(interrupted: bool) -> ServerEvent {
    ServerEvent::AssistantAudioDone(AssistantAudioDone {
        v: ws::PROTOCOL_VERSION,
        turn_id: "t1".to_owned(),
        interrupted,
    })
}

fn correction(
    turn_id: &str,
    corrected: &str,
    items: Vec<CorrectionItem>,
    latency_ms: i64,
) -> ServerEvent {
    ServerEvent::Correction(Correction {
        v: ws::PROTOCOL_VERSION,
        turn_id: turn_id.to_owned(),
        corrected: corrected.to_owned(),
        items,
        latency_ms,
    })
}

fn metrics(
    turn_id: &str,
    first_token_ms: Option<i64>,
    reply_ms: i64,
    first_audio_ms: Option<i64>,
) -> ServerEvent {
    ServerEvent::TurnMetrics(TurnMetrics {
        v: ws::PROTOCOL_VERSION,
        turn_id: turn_id.to_owned(),
        first_token_ms,
        reply_ms,
        first_audio_ms,
    })
}

fn error(code: ErrorCode, message: &str, retryable: bool) -> ServerEvent {
    ServerEvent::ErrorEvent(ErrorEvent {
        v: ws::PROTOCOL_VERSION,
        code,
        message: message.to_owned(),
        retryable,
    })
}

/// The recorder's corrections: one of each kind, with non-ASCII explanations.
fn every_kind() -> Vec<CorrectionItem> {
    vec![
        item("have went", "went", CorrectionKind::Grammar, "Past simple."),
        item(
            "make a photo",
            "take a photo",
            CorrectionKind::Vocabulary,
            "Se dice \u{ab}take a photo\u{bb}.",
        ),
        item(
            "recieve",
            "receive",
            CorrectionKind::Spelling,
            "i before e.",
        ),
        item(
            "I am agree",
            "I agree",
            CorrectionKind::Naturalness,
            "\u{201c}Agree\u{201d} is a verb: \u{4f60}\u{540c}\u{610f}.",
        ),
    ]
}

fn session_events() -> Vec<(&'static str, ServerEvent)> {
    vec![
        (
            "session.ready",
            ready(CefrLevel::B1, "Ollama Cloud", "llama3.2:3b"),
        ),
        (
            "session.ready at A1 with a non-ASCII provider",
            ready(CefrLevel::A1, "Mi proveedor (Espa\u{f1}a)", "qwen3:0.6b"),
        ),
        (
            "session.ready at C2 (the ws api test)",
            ready(CefrLevel::C2, "Grader at Home", "big"),
        ),
        (
            "transcript.final of a typed turn",
            transcript("t1", "I goed home.", InputSource::Text, None, false),
        ),
        (
            "transcript.final of a spoken turn that was cut",
            transcript("t2", "I have went", InputSource::Voice, Some(850), true),
        ),
        (
            "transcript.final of a spoken turn without its time",
            transcript("t3", "Hello", InputSource::Voice, None, false),
        ),
        (
            "transcript.final of zero milliseconds",
            transcript("t4", "Hi", InputSource::Voice, Some(0), false),
        ),
        (
            "transcript.final with text to escape",
            transcript("t5", ESCAPES, InputSource::Text, None, false),
        ),
    ]
}

fn reply_events() -> Vec<(&'static str, ServerEvent)> {
    vec![
        ("assistant.text.delta", delta("Hello")),
        ("assistant.text.delta of a space", delta(" ")),
        (
            "assistant.text.delta with non-ASCII",
            delta("\u{bf}Qu\u{e9} tal? \u{4f60}\u{597d} \u{1f600}"),
        ),
        ("assistant.text.done", done("t1", "Hello there.", false)),
        (
            "assistant.text.done interrupted",
            done("t1", "Hello th", true),
        ),
        (
            "assistant.text.done empty and interrupted",
            done("t1", "", true),
        ),
        (
            "assistant.text.done with text to escape",
            done("t\"1\"", ESCAPES, false),
        ),
        ("assistant.audio.started", audio_started("t1", 24_000)),
        (
            "assistant.audio.started at 22050 Hz",
            audio_started("t2", 22_050),
        ),
        ("assistant.audio.done", audio_done(false)),
        ("assistant.audio.done interrupted", audio_done(true)),
    ]
}

fn feedback_events() -> Vec<(&'static str, ServerEvent)> {
    vec![
        (
            "correction with nothing to fix",
            correction("t1", "I went home.", vec![], 0),
        ),
        (
            "correction (the Python test)",
            correction("t1", "I went home", every_kind()[..1].to_vec(), 900),
        ),
        (
            "correction of every kind",
            correction(
                "t7",
                "I agree: I took a photo and will receive it.",
                every_kind(),
                1234,
            ),
        ),
        (
            "turn.metrics of an empty reply",
            metrics("t1", None, 0, None),
        ),
        (
            "turn.metrics of a spoken reply",
            metrics("t2", Some(320), 2100, Some(640)),
        ),
        (
            "turn.metrics at the integer limits",
            metrics("t3", Some(i64::MIN), i64::MAX, Some(0)),
        ),
    ]
}

/// One error per code, then the `bad_event` with pydantic's message, then one to escape.
fn error_events() -> Vec<(String, ServerEvent)> {
    let mut events: Vec<(String, ServerEvent)> = ErrorCode::VALUES
        .iter()
        .map(|code| {
            let parsed = ErrorCode::parse(code).expect("one of the codes");
            let retryable = !matches!(*code, "bad_event" | "not_started");
            (
                format!("error {code}"),
                error(parsed, &format!("Message for {code}."), retryable),
            )
        })
        .collect();
    events.push((
        "error bad_event with pydantic's message".to_owned(),
        error(ErrorCode::BadEvent, BAD_EVENT_MESSAGE, false),
    ));
    events.push((
        "error with a message to escape".to_owned(),
        error(ErrorCode::LlmFailed, ESCAPES, true),
    ));
    events
}

/// The recorder's server events, by name and in its order.
fn server_events() -> Vec<(String, ServerEvent)> {
    session_events()
        .into_iter()
        .chain(reply_events())
        .chain(feedback_events())
        .map(|(name, event)| (name.to_owned(), event))
        .chain(error_events())
        .collect()
}

/// The golden's server events: name and `model_dump_json()`.
fn recorded_server_events() -> Vec<(String, String)> {
    golden()["server_events"]
        .as_array()
        .expect("the golden has server_events")
        .iter()
        .map(|event| {
            (
                event["name"].as_str().expect("a name").to_owned(),
                event["json"].as_str().expect("its JSON").to_owned(),
            )
        })
        .collect()
}

#[test]
fn the_server_events_here_are_the_recorded_ones() {
    let recorded = recorded_server_events();
    let built = server_events();
    let recorded_names: Vec<&str> = recorded.iter().map(|(name, _)| name.as_str()).collect();
    let built_names: Vec<&str> = built.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        built_names, recorded_names,
        "the events differ from the recorder's"
    );
    // The values too, whatever order the keys are written in.
    for ((name, json), (_, event)) in recorded.iter().zip(&built) {
        let read: ServerEvent = serde_json::from_str(json)
            .unwrap_or_else(|error| panic!("{name}: the recorded JSON does not read: {error}"));
        assert_eq!(
            &read, event,
            "{name}: this file's event is not the recorder's"
        );
    }
}

#[test]
fn every_server_event_is_written_as_model_dump_json() {
    let recorded = recorded_server_events();
    let built = server_events();
    let mut failures = Vec::new();
    for ((name, json), (_, event)) in recorded.iter().zip(&built) {
        let written = serde_json::to_string(event).expect("an event serializes");
        if written != *json {
            failures.push(format!(
                "{name}\n  expected {json}\n  written  {written}\n  {}",
                first_difference(json, &written)
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} server events are not written as pydantic writes them:\n\n{}",
        failures.len(),
        recorded.len(),
        failures.join("\n\n")
    );
}

#[test]
fn every_server_event_type_and_error_code_is_recorded() {
    let recorded: Vec<Value> = recorded_server_events()
        .iter()
        .map(|(_, json)| serde_json::from_str(json).expect("JSON"))
        .collect();
    let types: BTreeSet<&str> = recorded
        .iter()
        .map(|event| event["type"].as_str().expect("a type"))
        .collect();
    assert_eq!(
        types,
        BTreeSet::from([
            "session.ready",
            "transcript.final",
            "assistant.text.delta",
            "assistant.text.done",
            "assistant.audio.started",
            "assistant.audio.done",
            "correction",
            "turn.metrics",
            "error",
        ])
    );
    let codes: BTreeSet<&str> = recorded
        .iter()
        .filter_map(|event| event.get("code").and_then(Value::as_str))
        .collect();
    assert_eq!(codes, ErrorCode::VALUES.iter().copied().collect());
}
