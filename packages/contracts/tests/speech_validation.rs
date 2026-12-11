//! The speech request bodies are accepted, normalized or refused exactly as the Python api does:
//! `PUT /v1/speech/settings` ([`SpeechSettings`]), `POST /v1/speech/models/{key}/download`
//! ([`DownloadRequest`]) and `POST /v1/speech/preview` ([`VoicePreview`]).
//!
//! The cases are the `speech` part of `tests/golden/speech_ws.json`, recorded by
//! `tests/golden/record_speech_ws.py` through pydantic as the Python api's web framework runs it:
//! `validate_python(body, from_attributes=True)`, which is lax. A number field takes a boolean or
//! a numeric string (`" 1.0 "`, `"1_0"`, `"nan"`), an integer field takes a float with no fraction
//! or a string such as `"30.0"`, and a body that is not an object is `model_attributes_type`. Each
//! case gives a JSON body and either `ok`, the validated body as pydantic writes it, or `errors`,
//! the 422 issues with `loc` relative to the body, in pydantic's order: the fields in the model's
//! order, then the extra keys in the body's order.
//!
//! Integers past 64 bits are not among the inputs: `serde_json` reads them as floats, which
//! pydantic answers differently (`int_parsing_size` where Python's integer gives
//! `less_than_equal`).

use serde::Serialize;
use serde_json::{Value, json};
use vt_contracts::speech::{DownloadRequest, SpeechSettings, SttEngine, VoicePreview};
use vt_contracts::validate::{FromJson, Issue, Loc};

const GOLDEN: &str = include_str!("golden/speech_ws.json");

/// The bodies with a `FromJson`, as named in the golden's `speech` part.
const BODIES: [&str; 3] = ["SpeechSettings", "DownloadRequest", "VoicePreview"];

const KOKORO: &str = "speaches-ai/Kokoro-82M-v1.0-ONNX";

fn golden() -> serde_json::Map<String, Value> {
    let golden: Value =
        serde_json::from_str(GOLDEN).expect("tests/golden/speech_ws.json is a JSON object");
    golden["speech"]
        .as_object()
        .expect("the golden has a speech part")
        .clone()
}

/// What `T::from_json` makes of `input`, as JSON: the body, or the issues.
fn outcome<T: FromJson + Serialize>(input: &Value) -> Result<Value, Value> {
    match T::from_json(input) {
        Ok(body) => Ok(serde_json::to_value(&body).expect("a valid body serializes")),
        Err(issues) => Err(serde_json::to_value(&issues).expect("issues serialize")),
    }
}

fn shorten(value: &Value) -> String {
    const LIMIT: usize = 300;
    let text = value.to_string();
    if text.chars().count() <= LIMIT {
        text
    } else {
        format!(
            "{}… ({} characters)",
            text.chars().take(LIMIT).collect::<String>(),
            text.chars().count()
        )
    }
}

fn describe(outcome: &Result<Value, Value>) -> String {
    match outcome {
        Ok(body) => format!("ok {}", shorten(body)),
        Err(issues) => format!("errors {}", shorten(issues)),
    }
}

/// Runs every case recorded for `body` through `T::from_json` and reports each difference.
fn matches_pydantic<T: FromJson + Serialize>(body: &str) {
    let golden = golden();
    let cases = golden[body]
        .as_array()
        .unwrap_or_else(|| panic!("no cases for {body}"));
    let mut failures = Vec::new();
    for case in cases {
        let name = case["name"].as_str().expect("a case has a name");
        let input = &case["input"];
        let expected = match (case.get("ok"), case.get("errors")) {
            (Some(ok), None) => Ok(ok.clone()),
            (None, Some(errors)) => Err(errors.clone()),
            _ => panic!("{body} / {name}: a case has either ok or errors"),
        };
        let actual = outcome::<T>(input);
        if actual != expected {
            failures.push(format!(
                "{body} / {name}\n  input:    {}\n  expected: {}\n  actual:   {}",
                shorten(input),
                describe(&expected),
                describe(&actual)
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} {body} cases differ from pydantic:\n\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n\n")
    );
}

#[test]
fn speech_settings_are_validated_as_pydantic_does() {
    matches_pydantic::<SpeechSettings>("SpeechSettings");
}

#[test]
fn a_download_request_is_validated_as_pydantic_does() {
    matches_pydantic::<DownloadRequest>("DownloadRequest");
}

#[test]
fn a_voice_preview_is_validated_as_pydantic_does() {
    matches_pydantic::<VoicePreview>("VoicePreview");
}

#[test]
fn every_recorded_speech_body_is_tested() {
    let mut recorded: Vec<String> = golden().keys().cloned().collect();
    recorded.sort_unstable();
    let mut tested: Vec<String> = BODIES.iter().map(|body| (*body).to_owned()).collect();
    tested.sort_unstable();
    assert_eq!(recorded, tested);
}

// ---------------------------------------------------------------- the Python api's tests

/// The Python api's speech defaults (`tests/conftest.py`).
fn defaults() -> Value {
    json!({
        "stt_model": "Systran/faster-distil-whisper-small.en",
        "stt_engine": "openai",
        "stt_gpu_model": "ggerganov/whisper.cpp/ggml-small.en-q8_0.bin",
        "tts_model": KOKORO,
        "tts_voice": "af_heart",
        "tts_speed": 0.95,
        "max_turn_s": 120,
    })
}

fn with(mut body: Value, field: &str, value: Value) -> Value {
    body[field] = value;
    body
}

/// `test_speech_api.py::test_settings_round_trip`: the body it saves is read as sent.
#[test]
fn settings_round_trip() {
    let body = with(
        with(
            with(
                defaults(),
                "stt_model",
                json!("Systran/faster-whisper-small.en"),
            ),
            "tts_speed",
            json!(1.1),
        ),
        "max_turn_s",
        json!(180),
    );

    let settings = SpeechSettings::from_json(&body).expect("a valid body");

    assert_eq!(
        settings,
        SpeechSettings {
            stt_model: "Systran/faster-whisper-small.en".to_owned(),
            stt_engine: SttEngine::Openai,
            stt_gpu_model: "ggerganov/whisper.cpp/ggml-small.en-q8_0.bin".to_owned(),
            tts_model: KOKORO.to_owned(),
            tts_voice: "af_heart".to_owned(),
            tts_speed: 1.1,
            max_turn_s: 180,
        }
    );
}

/// `test_speech_api.py::test_a_turn_shorter_than_30_seconds_is_rejected`, with pydantic's issue.
#[test]
fn a_turn_shorter_than_30_seconds_is_rejected() {
    let body = with(defaults(), "max_turn_s", json!(10));

    let issues = SpeechSettings::from_json(&body).expect_err("10 s is refused");

    assert_eq!(
        issues,
        vec![Issue::new(
            vec![Loc::from("max_turn_s")],
            "greater_than_equal",
            "Input should be greater than or equal to 30",
        )]
    );
}

/// The UI's bodies for a voice speed outside 0.7–1.3: `le` is checked before `ge`.
#[test]
fn a_speed_outside_its_range_names_the_bound_it_crosses() {
    let slow = with(defaults(), "tts_speed", json!(0.5));
    let fast = with(defaults(), "tts_speed", json!(1.5));

    assert_eq!(
        SpeechSettings::from_json(&slow).expect_err("0.5 is refused"),
        vec![Issue::new(
            vec![Loc::from("tts_speed")],
            "greater_than_equal",
            "Input should be greater than or equal to 0.7",
        )]
    );
    assert_eq!(
        SpeechSettings::from_json(&fast).expect_err("1.5 is refused"),
        vec![Issue::new(
            vec![Loc::from("tts_speed")],
            "less_than_equal",
            "Input should be less than or equal to 1.3",
        )]
    );
}

/// `test_speech_api.py` starts every download with `json={}`: the model is not activated.
#[test]
fn a_download_body_may_be_empty() {
    assert_eq!(
        DownloadRequest::from_json(&json!({})).expect("an empty body is valid"),
        DownloadRequest { activate: false }
    );
    assert_eq!(
        DownloadRequest::from_json(&json!({"activate": true})).expect("a valid body"),
        DownloadRequest { activate: true }
    );
}

/// `test_speech_api.py::test_a_preview_is_a_wav`'s body.
#[test]
fn a_preview_body_is_read() {
    let body = json!({"model": KOKORO, "voice": "af_heart", "speed": 1.0});

    assert_eq!(
        VoicePreview::from_json(&body).expect("a valid body"),
        VoicePreview {
            model: KOKORO.to_owned(),
            voice: "af_heart".to_owned(),
            speed: 1.0,
        }
    );
}

/// The settings view sent back as it was read (`GET` then `PUT`): its three read-only fields are
/// refused, never ignored.
#[test]
fn the_settings_view_is_not_a_settings_body() {
    let mut view = defaults();
    view["source"] = json!("saved");
    view["missing"] = json!([]);
    view["pending"] = json!([]);

    let issues = SpeechSettings::from_json(&view).expect_err("the view has extra fields");

    let extra = |key: &str| {
        Issue::new(
            vec![Loc::from(key)],
            "extra_forbidden",
            "Extra inputs are not permitted",
        )
    };
    assert_eq!(
        issues,
        vec![extra("source"), extra("missing"), extra("pending")]
    );
}
