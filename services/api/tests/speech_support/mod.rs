//! What the speech adapter tests share (`speech_stt`, `speech_tts`, `speaches`, `whispercpp` and
//! `llama_router`):
//! - the golden, `tests/golden/speech_adapters.json`, recorded from the Python adapters by
//!   `tests/golden/record_speech_adapters.py`, and its replay: the requests compared with
//!   Python's (method, path, query, headers, and the JSON body or the form's parts), and the
//!   outcomes with Python's;
//! - the servers that stand in for the speech servers: wiremock for HTTP answers, and a raw TCP
//!   server where a connection must close, break off, stall, or wait for the test;
//! - a paused tokio clock that only the test moves ([`StillClock`], [`pass`]), for timeouts of
//!   30 s and more that take no real time.

#![allow(dead_code, reason = "each test target uses part of the helpers")]

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::mpsc;
use url::Url;
use vt_api::domain::llm::ProviderErrorReason;
use vt_api::domain::speech::{SpeechError, VoiceChoice};
use vt_contracts::speech::{ModelStatus, Voice};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const GOLDEN: &str = include_str!("../golden/speech_adapters.json");

/// The tests' clients, where waiting is not the point: long enough for any canned answer.
pub const PATIENT: Duration = Duration::from_secs(10);
/// How long one call may take before the test calls it hung.
pub const CALL_LIMIT: Duration = Duration::from_mins(1);
/// The real time a test on the paused clock waits for what only real time brings (a request
/// reaching the server, an answer reaching the adapter).
pub const REAL_LIMIT: Duration = Duration::from_secs(20);
/// Headers the Python recorder left out (the transport's, and the clients' user agents).
pub const TRANSPORT_HEADERS: [&str; 6] = [
    "host",
    "content-length",
    "accept-encoding",
    "connection",
    "transfer-encoding",
    "user-agent",
];

// ---------------------------------------------------------------- the golden

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Golden {
    /// The Python packages recorded.
    pub versions: BTreeMap<String, String>,
    /// The llama.cpp router's per-launch key the local-mode scenarios send.
    pub bearer: String,
    pub scenarios: BTreeMap<String, Scenario>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    /// `stt`, `tts`, `speaches`, `whispercpp` or `router`.
    pub adapter: String,
    /// The base URL's path on the server.
    pub base: String,
    /// Nothing listens at the base URL.
    pub refused: bool,
    pub client_timeout_s: f64,
    /// Text-to-speech as local mode wires it: the router's key rather than `none`.
    #[serde(default)]
    pub local: bool,
    #[serde(default)]
    pub extra_body: Option<serde_json::Map<String, Value>>,
    #[serde(default)]
    pub speed_factor: Option<f64>,
    /// Text-to-speech's model aliases, or the router's (`None`: its default).
    #[serde(default)]
    pub aliases: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub models_root: Option<String>,
    /// The module constants Python's recorder shortened to record a timeout.
    #[serde(default)]
    pub patched: BTreeMap<String, f64>,
    pub calls: Vec<Call>,
    pub answers: Vec<Value>,
    pub requests: Vec<Recorded>,
    pub outcomes: Vec<Value>,
}

impl Scenario {
    /// The client's timeout, as Python's client had it.
    pub fn client_timeout(&self) -> Duration {
        Duration::from_secs_f64(self.client_timeout_s)
    }
}

/// One call of a scenario, with its arguments.
#[derive(Deserialize, Debug, Clone)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Call {
    Transcribe {
        wav: Vec<u8>,
        model: String,
        timeout_s: f64,
    },
    Synthesize {
        text: String,
        voice: RecordedVoice,
    },
    Status {
        model: String,
    },
    Installed,
    Voices {
        model: String,
    },
    Unload {
        model: String,
    },
    Load {
        model: String,
    },
    IsSpeaches,
    Running,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct RecordedVoice {
    pub model: String,
    pub voice: String,
    pub speed: f64,
    pub sample_rate_hz: Option<u32>,
}

impl RecordedVoice {
    pub fn choice(&self) -> VoiceChoice {
        VoiceChoice {
            model: self.model.clone(),
            voice: self.voice.clone(),
            speed: self.speed,
            sample_rate_hz: self.sample_rate_hz,
        }
    }
}

/// A request that reached Python's server.
#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Recorded {
    pub method: String,
    pub path: String,
    pub query: String,
    pub headers: BTreeMap<String, String>,
    pub body: Option<RecordedBody>,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "snake_case")]
pub enum RecordedBody {
    Json(Value),
    Multipart(Vec<RecordedPart>),
}

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct RecordedPart {
    pub name: Option<String>,
    pub filename: Option<String>,
    pub content_type: Option<String>,
    pub headers: Vec<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub content_bytes: Option<Vec<u8>>,
}

impl RecordedPart {
    fn form_part(&self) -> FormPart {
        let content = match (&self.content, &self.content_bytes) {
            (Some(text), None) => text.clone().into_bytes(),
            (None, Some(bytes)) => bytes.clone(),
            other => panic!("a part has its content as text or bytes, not {other:?}"),
        };
        FormPart {
            name: self.name.clone(),
            filename: self.filename.clone(),
            content_type: self.content_type.clone(),
            headers: self.headers.clone(),
            content,
        }
    }
}

static RECORDED: LazyLock<Golden> = LazyLock::new(|| {
    serde_json::from_str(GOLDEN).expect("tests/golden/speech_adapters.json is the golden")
});

pub fn golden() -> &'static Golden {
    &RECORDED
}

pub fn scenario(name: &str) -> &'static Scenario {
    golden()
        .scenarios
        .get(name)
        .unwrap_or_else(|| panic!("speech_adapters.json has no scenario {name}"))
}

/// The router's key, as the golden's local-mode scenarios send it.
pub fn bearer() -> String {
    golden().bearer.clone()
}

/// Where a mismatch comes from.
pub fn recorded_from() -> String {
    let versions = &golden().versions;
    format!(
        "recorded from openai {} and httpx2 {}",
        versions["openai"], versions["httpx2"]
    )
}

/// Every scenario of one adapter is replayed by some test.
pub fn assert_covered(adapter: &str, groups: &[&[&str]]) {
    let recorded: BTreeSet<&str> = golden()
        .scenarios
        .iter()
        .filter(|(_, scenario)| scenario.adapter == adapter)
        .map(|(name, _)| name.as_str())
        .collect();
    let mut replayed = BTreeSet::new();
    for name in groups.iter().flat_map(|group| group.iter()) {
        assert!(replayed.insert(*name), "{name} is replayed twice");
    }
    assert_eq!(replayed, recorded, "the {adapter} scenarios replayed");
}

// ---------------------------------------------------------------- outcomes

/// A provider error as the golden writes it: whisper.cpp's `EngineUnreachable` is `unreachable`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub reason: String,
    pub message: String,
    pub unreachable: bool,
}

/// What one call gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Text(Result<String, Failure>),
    /// Every byte streamed, then the error that ended the stream, if any.
    Audio {
        audio: Vec<u8>,
        error: Option<Failure>,
    },
    Status(ModelStatus),
    Models(Result<Vec<String>, Failure>),
    Voices(Result<Vec<Voice>, Failure>),
    Done(Result<(), Failure>),
    Value(bool),
}

pub fn reason_name(reason: ProviderErrorReason) -> &'static str {
    match reason {
        ProviderErrorReason::Auth => "auth",
        ProviderErrorReason::NotFound => "not_found",
        ProviderErrorReason::RateLimited => "rate_limited",
        ProviderErrorReason::BadRequest => "bad_request",
        ProviderErrorReason::Unavailable => "unavailable",
        ProviderErrorReason::Connection => "connection",
    }
}

pub fn failure(error: &SpeechError) -> Failure {
    let problem = error.provider_error();
    Failure {
        reason: reason_name(problem.reason).to_owned(),
        message: problem.message,
        unreachable: matches!(error, SpeechError::EngineUnreachable { .. }),
    }
}

pub fn connection(message: String) -> Failure {
    Failure {
        reason: "connection".to_owned(),
        message,
        unreachable: false,
    }
}

pub fn bad_request(message: String) -> Failure {
    Failure {
        reason: "bad_request".to_owned(),
        message,
        unreachable: false,
    }
}

pub fn engine_unreachable(base_url: &str) -> Failure {
    Failure {
        reason: "connection".to_owned(),
        message: format!("Could not connect to {base_url}."),
        unreachable: true,
    }
}

/// `value` with `{base}` written out.
fn with_base(value: &Value, base: &str) -> Value {
    serde_json::from_str(&value.to_string().replace("{base}", base)).expect("JSON")
}

fn recorded_failure(error: &Value) -> Failure {
    Failure {
        reason: error["reason"].as_str().expect("a reason").to_owned(),
        message: error["message"].as_str().expect("a message").to_owned(),
        unreachable: error["unreachable"].as_bool().expect("unreachable"),
    }
}

pub fn byte_list(value: &Value) -> Vec<u8> {
    value
        .as_array()
        .unwrap_or_else(|| panic!("not bytes: {value}"))
        .iter()
        .map(|byte| {
            byte.as_u64()
                .and_then(|byte| u8::try_from(byte).ok())
                .expect("a byte")
        })
        .collect()
}

/// The recorded outcome of `call`, with `{base}` written out. Python let another exception
/// than `ProviderError` escape where the golden says `escaped`: a test of its own rules on it.
pub fn expected(call: &Call, outcome: &Value, base: &str) -> Outcome {
    assert!(
        outcome.get("escaped").is_none(),
        "Python let {} escape: a test of its own rules on it",
        outcome["escaped"]
    );
    let outcome = with_base(outcome, base);
    let error = || recorded_failure(&outcome["error"]);
    match call {
        Call::Transcribe { .. } => Outcome::Text(match outcome.get("text") {
            Some(text) => Ok(text.as_str().expect("a text").to_owned()),
            None => Err(error()),
        }),
        Call::Synthesize { .. } => Outcome::Audio {
            audio: byte_list(&outcome["audio"]),
            error: (!outcome["error"].is_null()).then(error),
        },
        Call::Status { .. } => Outcome::Status(
            serde_json::from_value(outcome["status"].clone()).expect("a ModelStatus"),
        ),
        Call::Installed => Outcome::Models(match outcome.get("models") {
            Some(_) if outcome.get("not_strings").is_some() => {
                panic!("Python kept ids that are not strings: a test of its own rules on them")
            }
            Some(models) => Ok(serde_json::from_value(models.clone()).expect("model ids")),
            None => Err(error()),
        }),
        Call::Voices { .. } => Outcome::Voices(match outcome.get("voices") {
            Some(voices) => Ok(serde_json::from_value(voices.clone()).expect("voices")),
            None => Err(error()),
        }),
        Call::Unload { .. } | Call::Load { .. } => Outcome::Done(match outcome.get("done") {
            Some(_) => Ok(()),
            None => Err(error()),
        }),
        Call::IsSpeaches | Call::Running => {
            Outcome::Value(outcome["value"].as_bool().expect("a boolean"))
        }
    }
}

/// What one replay of a scenario gave.
pub struct Replay {
    /// The server's address: `{base}` in the recorded messages.
    pub base: String,
    pub outcomes: Vec<Outcome>,
    pub requests: Vec<Seen>,
}

/// How the outcomes differ from Python's, one line each. `ruled`: the calls where Python let
/// another exception escape, with the exception's name and the outcome the Rust api gives.
pub fn outcome_problems(
    name: &str,
    replay: &Replay,
    ruled: &[(usize, &str, Outcome)],
) -> Vec<String> {
    let scenario = scenario(name);
    assert_eq!(
        replay.outcomes.len(),
        scenario.outcomes.len(),
        "{name}: the calls"
    );
    let mut problems = Vec::new();
    for (index, (actual, recorded)) in replay.outcomes.iter().zip(&scenario.outcomes).enumerate() {
        let expected = match ruled.iter().find(|(call, _, _)| *call == index) {
            Some((_, escaped, outcome)) => {
                assert_eq!(
                    recorded["escaped"], *escaped,
                    "{name}, call {index}: Python no longer lets {escaped} escape: drop the ruling"
                );
                outcome.clone()
            }
            None => expected(&scenario.calls[index], recorded, &replay.base),
        };
        if *actual != expected {
            problems.push(format!(
                "{name}, call {index} ({:?}):\n    actual:   {actual:?}\n    recorded: {expected:?}",
                scenario.calls[index]
            ));
        }
    }
    problems
}

/// How the requests differ from Python's: method, path, query, headers (but the transport's
/// and the user agent, which is the api's own) and body (JSON, or the form's parts).
pub fn request_problems(name: &str, replay: &Replay) -> Vec<String> {
    let recorded = &scenario(name).requests;
    if replay.requests.len() != recorded.len() {
        let sent: Vec<String> = replay
            .requests
            .iter()
            .map(|seen| format!("{} {}", seen.method, seen.path))
            .collect();
        return vec![format!(
            "{name}: {} requests sent ({sent:?}), {} recorded",
            replay.requests.len(),
            recorded.len()
        )];
    }
    let mut problems = Vec::new();
    for (index, (actual, expected)) in replay.requests.iter().zip(recorded).enumerate() {
        let what = format!("{name}, request {index}");
        let mut differ = |field: &str, same: bool, actual: String, expected: String| {
            if !same {
                problems.push(format!(
                    "{what}: the {field}\n    actual:   {actual}\n    recorded: {expected}"
                ));
            }
        };
        differ(
            "method",
            actual.method == expected.method,
            actual.method.clone(),
            expected.method.clone(),
        );
        differ(
            "path",
            actual.path == expected.path,
            actual.path.clone(),
            expected.path.clone(),
        );
        differ(
            "query",
            actual.query == expected.query,
            actual.query.clone(),
            expected.query.clone(),
        );
        let sent_headers = actual.sent_headers();
        let actual_headers: Vec<(&str, &str)> = sent_headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let expected_headers: Vec<(&str, &str)> = expected
            .headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        differ(
            "headers",
            actual_headers == expected_headers,
            format!("{actual_headers:?}"),
            format!("{expected_headers:?}"),
        );
        let agent = actual.header("user-agent");
        differ(
            "user agent",
            agent == Some(user_agent().as_str()),
            format!("{agent:?}"),
            user_agent(),
        );
        // JSON objects compare whatever their keys' order (serde_json keeps the order here).
        let (actual_body, expected_body) = (
            actual.recorded_body(),
            expected_body(expected.body.as_ref()),
        );
        differ(
            "body",
            actual_body == expected_body,
            format!("{actual_body:?}"),
            format!("{expected_body:?}"),
        );
    }
    problems
}

/// The requests and outcomes of every named scenario are Python's.
pub async fn assert_replays<F, R>(names: &[&'static str], replay: F)
where
    F: Fn(&'static str) -> R,
    R: Future<Output = Replay>,
{
    let mut problems = Vec::new();
    for name in names {
        let replay = replay(name).await;
        problems.extend(request_problems(name, &replay));
        problems.extend(outcome_problems(name, &replay, &[]));
    }
    assert!(
        problems.is_empty(),
        "{}:\n{}",
        recorded_from(),
        problems.join("\n")
    );
}

/// The requests and outcomes of one replay are Python's, but for the `ruled` calls (see
/// [`outcome_problems`]).
pub fn assert_replay(name: &str, replay: &Replay, ruled: &[(usize, &str, Outcome)]) {
    let mut problems = request_problems(name, replay);
    problems.extend(outcome_problems(name, replay, ruled));
    assert!(
        problems.is_empty(),
        "{}:\n{}",
        recorded_from(),
        problems.join("\n")
    );
}

pub fn user_agent() -> String {
    format!("voice-tutor/{}", env!("CARGO_PKG_VERSION"))
}

/// The body as the golden compares it.
#[derive(Debug, PartialEq, Eq)]
pub enum SentBody {
    None,
    Json(Value),
    Form(Vec<FormPart>),
    /// Neither JSON nor a form: Python's recorder refused such a body.
    Other(Vec<u8>),
}

fn expected_body(body: Option<&RecordedBody>) -> SentBody {
    match body {
        None => SentBody::None,
        Some(RecordedBody::Json(value)) => SentBody::Json(value.clone()),
        Some(RecordedBody::Multipart(parts)) => {
            SentBody::Form(parts.iter().map(RecordedPart::form_part).collect())
        }
    }
}

// ---------------------------------------------------------------- requests and forms

/// One request as the server saw it.
#[derive(Debug, Clone)]
pub struct Seen {
    pub method: String,
    /// As sent, percent-encoding included.
    pub path: String,
    pub query: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Seen {
    pub fn from_wiremock(request: &Request) -> Self {
        Self {
            method: request.method.as_str().to_owned(),
            path: request.url.path().to_owned(),
            query: request.url.query().unwrap_or_default().to_owned(),
            headers: request
                .headers
                .iter()
                .map(|(name, value)| {
                    let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
                    (name.as_str().to_ascii_lowercase(), value)
                })
                .collect(),
            body: request.body.clone(),
        }
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("a JSON body")
    }

    /// The form's parts, read with the boundary its content type gives.
    pub fn form(&self) -> Vec<FormPart> {
        let content_type = self.header("content-type").expect("a content type");
        let (_, parts) = form(content_type, &self.body)
            .unwrap_or_else(|problem| panic!("not a form ({problem}): {self:?}"));
        parts
    }

    /// The headers the golden compares: lower case, without the transport's and the user agent,
    /// and a form's boundary written `{boundary}`. A header sent twice is kept twice, so the
    /// comparison sees it.
    pub fn sent_headers(&self) -> Vec<(String, String)> {
        let mut headers: Vec<(String, String)> = self
            .headers
            .iter()
            .filter(|(name, _)| !TRANSPORT_HEADERS.contains(&name.to_ascii_lowercase().as_str()))
            .map(|(name, value)| {
                let name = name.to_ascii_lowercase();
                let value = match value.split_once("boundary=") {
                    Some((head, _)) if name == "content-type" => {
                        format!("{head}boundary={{boundary}}")
                    }
                    _ => value.clone(),
                };
                (name, value)
            })
            .collect();
        headers.sort();
        headers
    }

    fn recorded_body(&self) -> SentBody {
        if self.body.is_empty() {
            return SentBody::None;
        }
        let content_type = self.header("content-type").unwrap_or_default();
        if content_type.starts_with("multipart/form-data") {
            return match form(content_type, &self.body) {
                Ok((_, parts)) => SentBody::Form(parts),
                Err(_) => SentBody::Other(self.body.clone()),
            };
        }
        if content_type.starts_with("application/json")
            && let Ok(value) = serde_json::from_slice(&self.body)
        {
            return SentBody::Json(value);
        }
        SentBody::Other(self.body.clone())
    }
}

/// One part of a `multipart/form-data` body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormPart {
    /// `name` and `filename` from its `Content-Disposition`.
    pub name: Option<String>,
    pub filename: Option<String>,
    pub content_type: Option<String>,
    /// The part's header names, lower case, in order.
    pub headers: Vec<String>,
    pub content: Vec<u8>,
}

impl FormPart {
    pub fn text(&self) -> String {
        String::from_utf8(self.content.clone()).expect("a text part")
    }
}

fn split_on<'a>(haystack: &'a [u8], needle: &[u8]) -> Vec<&'a [u8]> {
    let mut pieces = Vec::new();
    let mut start = 0;
    let mut at = 0;
    while at + needle.len() <= haystack.len() {
        if &haystack[at..at + needle.len()] == needle {
            pieces.push(&haystack[start..at]);
            at += needle.len();
            start = at;
        } else {
            at += 1;
        }
    }
    pieces.push(&haystack[start..]);
    pieces
}

/// The boundary of a `multipart/form-data` body, and its parts, read as Python's recorder read
/// them.
///
/// # Errors
/// What does not read as a form.
pub fn form(content_type: &str, body: &[u8]) -> Result<(String, Vec<FormPart>), String> {
    let (_, boundary) = content_type.split_once("boundary=").ok_or("no boundary")?;
    let boundary = boundary.trim().trim_matches('"').to_owned();
    let delimiter = format!("--{boundary}");
    let sections = split_on(body, delimiter.as_bytes());
    let (Some(first), Some(last)) = (sections.first(), sections.last()) else {
        return Err("no sections".to_owned());
    };
    if !first.is_empty() || *last != b"--\r\n" || sections.len() < 2 {
        return Err(format!("not a form: {:?}", String::from_utf8_lossy(body)));
    }
    let mut parts = Vec::new();
    for section in &sections[1..sections.len() - 1] {
        let inner = section
            .strip_prefix(b"\r\n")
            .and_then(|inner| inner.strip_suffix(b"\r\n"))
            .ok_or("a part without its line breaks")?;
        let head_end = find(inner, b"\r\n\r\n", 0).ok_or("a part without a head")?;
        let head = String::from_utf8(inner[..head_end].to_vec())
            .map_err(|_| "a part's head is no text")?;
        let content = inner[head_end + 4..].to_vec();
        let mut part = FormPart {
            name: None,
            filename: None,
            content_type: None,
            headers: Vec::new(),
            content,
        };
        for line in head.split("\r\n") {
            let (name, value) = line.split_once(':').ok_or("a header without a colon")?;
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim();
            if name == "content-disposition" {
                for parameter in value.split(';').skip(1) {
                    let (key, quoted) = parameter
                        .trim()
                        .split_once('=')
                        .unwrap_or((parameter.trim(), ""));
                    let quoted = quoted.trim_matches('"').to_owned();
                    match key {
                        "name" => part.name = Some(quoted),
                        "filename" => part.filename = Some(quoted),
                        other => return Err(format!("a disposition with {other}")),
                    }
                }
            } else if name == "content-type" {
                part.content_type = Some(value.to_owned());
            }
            part.headers.push(name);
        }
        parts.push(part);
    }
    Ok((boundary, parts))
}

// ---------------------------------------------------------------- the servers

/// A base URL where nothing listens: connecting is refused.
pub fn refused_base() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let address = listener.local_addr().expect("an address");
    drop(listener);
    format!("http://{address}")
}

pub fn url(base: &str, path: &str) -> Url {
    Url::parse(&format!("{base}{path}")).expect("a valid URL")
}

/// A canned answer of the golden, for wiremock.
pub fn template(answer: &Value) -> ResponseTemplate {
    if let Some(delay) = answer.get("delay_s").and_then(Value::as_f64) {
        return template(&answer["then"]).set_delay(Duration::from_secs_f64(delay));
    }
    let mut template = ResponseTemplate::new(status_of(answer));
    for (name, value) in headers_of(answer) {
        template = template.insert_header(name.as_str(), value.as_str());
    }
    template.set_body_bytes(body_of(answer))
}

fn status_of(answer: &Value) -> u16 {
    answer["status"]
        .as_u64()
        .and_then(|status| u16::try_from(status).ok())
        .unwrap_or_else(|| panic!("no HTTP status in {answer}"))
}

fn headers_of(answer: &Value) -> Vec<(String, String)> {
    answer["headers"]
        .as_object()
        .expect("headers")
        .iter()
        .map(|(name, value)| {
            (
                name.clone(),
                value.as_str().expect("a header value").to_owned(),
            )
        })
        .collect()
}

fn body_of(answer: &Value) -> Vec<u8> {
    match (answer.get("body"), answer.get("body_bytes")) {
        (Some(text), None) => text.as_str().expect("a body").as_bytes().to_vec(),
        (None, Some(bytes)) => byte_list(bytes),
        _ => panic!("a body as text or bytes in {answer}"),
    }
}

fn is_http(answer: &Value) -> bool {
    answer.get("status").is_some()
        || answer
            .get("delay_s")
            .is_some_and(|_| is_http(&answer["then"]))
}

/// A canned answer of the golden, for the raw server.
pub fn raw_answer(answer: &Value) -> Raw {
    if answer.get("status").is_some() {
        return Raw::Respond {
            status: status_of(answer),
            headers: headers_of(answer),
            body: body_of(answer),
        };
    }
    if let Some(delay) = answer.get("delay_s").and_then(Value::as_f64) {
        return Raw::Delay(
            Duration::from_secs_f64(delay),
            Box::new(raw_answer(&answer["then"])),
        );
    }
    if answer.get("close") == Some(&Value::Bool(true)) {
        return Raw::Close;
    }
    if let Some(cut) = answer.get("truncated") {
        return Raw::Truncated {
            status: status_of(cut),
            headers: headers_of(cut),
            body: cut["body"].as_str().expect("a body").as_bytes().to_vec(),
            declared: cut["declared"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .expect("a length"),
        };
    }
    if let Some(chunks) = answer.get("chunked").and_then(Value::as_array) {
        return Raw::Chunked {
            chunks: chunks.iter().map(byte_list).collect(),
            gap: Duration::from_secs_f64(answer["gap_s"].as_f64().expect("a gap")),
        };
    }
    if let Some(first) = answer.get("drop_after") {
        return Raw::DropAfter(byte_list(first));
    }
    if let Some(first) = answer.get("stall_after") {
        let seconds = answer["seconds"].as_f64().expect("seconds");
        return Raw::StallAfter(byte_list(first), Duration::from_secs_f64(seconds));
    }
    panic!("the raw server cannot give {answer}")
}

/// The server a scenario talks to.
pub enum Provider {
    Mock(MockServer),
    Raw(RawServer),
    Refused(String),
}

impl Provider {
    /// wiremock for HTTP answers; the raw server for a connection that closes, breaks off or
    /// stalls; no server at all for a refused one.
    pub async fn serving(scenario: &Scenario) -> Self {
        if scenario.refused {
            return Self::Refused(refused_base());
        }
        let answers = &scenario.answers;
        if !answers.iter().all(is_http) {
            return Self::Raw(RawServer::start(answers.iter().map(raw_answer).collect()));
        }
        let server = MockServer::start().await;
        let last = answers.len().saturating_sub(1);
        for (turn, answer) in answers.iter().enumerate() {
            let mock = Mock::given(any()).respond_with(template(answer));
            if turn < last {
                mock.up_to_n_times(1).mount(&server).await;
            } else {
                mock.mount(&server).await;
            }
        }
        Self::Mock(server)
    }

    pub fn uri(&self) -> String {
        match self {
            Self::Mock(server) => server.uri(),
            Self::Raw(server) => server.base(),
            Self::Refused(base) => base.clone(),
        }
    }

    pub async fn requests(&self) -> Vec<Seen> {
        match self {
            Self::Mock(server) => seen(server).await,
            Self::Raw(server) => server.requests(),
            Self::Refused(_) => Vec::new(),
        }
    }
}

pub async fn seen(server: &MockServer) -> Vec<Seen> {
    server
        .received_requests()
        .await
        .expect("wiremock records requests")
        .iter()
        .map(Seen::from_wiremock)
        .collect()
}

/// What the raw server does with a request. Every answer ends its connection.
#[derive(Debug, Clone)]
pub enum Raw {
    Respond {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    /// Real time passes, then the answer.
    Delay(Duration, Box<Raw>),
    /// The answer waits for [`RawServer::release`].
    Held(Box<Raw>),
    /// The connection closes after the request, with no answer.
    Close,
    /// A head that declares `declared` bytes, then only `body`, then the connection closes.
    Truncated {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        declared: usize,
    },
    /// A chunked 200 `audio/pcm` answer, its chunks `gap` apart.
    Chunked { chunks: Vec<Vec<u8>>, gap: Duration },
    /// A chunked 200 `audio/pcm` answer: the first chunk at once, each other one after a
    /// [`RawServer::release`].
    Paced(Vec<Vec<u8>>),
    /// A chunked 200 that sends this, then closes the connection.
    DropAfter(Vec<u8>),
    /// A chunked 200 that sends this, then nothing for a while.
    StallAfter(Vec<u8>, Duration),
}

pub fn respond(status: u16, content_type: &str, body: &[u8]) -> Raw {
    Raw::Respond {
        status,
        headers: vec![("content-type".to_owned(), content_type.to_owned())],
        body: body.to_vec(),
    }
}

pub fn respond_json(status: u16, body: &Value) -> Raw {
    respond(status, "application/json", body.to_string().as_bytes())
}

pub fn held(answer: Raw) -> Raw {
    Raw::Held(Box::new(answer))
}

/// Releases that the held answers take one at a time; once open, nothing waits.
#[derive(Default)]
struct Gate {
    state: Mutex<GateState>,
    changed: Condvar,
}

#[derive(Default)]
struct GateState {
    released: usize,
    taken: usize,
    open: bool,
}

impl Gate {
    fn wait(&self) {
        let mut state = self.state.lock().expect("the gate");
        while !state.open && state.released == state.taken {
            state = self.changed.wait(state).expect("the gate");
        }
        if state.released > state.taken {
            state.taken += 1;
        }
    }

    fn release(&self) {
        self.state.lock().expect("the gate").released += 1;
        self.changed.notify_all();
    }

    fn open(&self) {
        self.state.lock().expect("the gate").open = true;
        self.changed.notify_all();
    }
}

struct Shared {
    answers: Vec<Raw>,
    log: Mutex<Vec<Seen>>,
    gate: Gate,
    active: AtomicUsize,
    most_active: AtomicUsize,
    arrived: mpsc::UnboundedSender<()>,
}

/// An HTTP/1.1 server on std threads, answering the `n`th request with `answers[n]`, the last
/// one repeated, each on a connection of its own (`connection: close`).
pub struct RawServer {
    base: String,
    shared: Arc<Shared>,
    arrivals: tokio::sync::Mutex<mpsc::UnboundedReceiver<()>>,
}

impl RawServer {
    pub fn start(answers: Vec<Raw>) -> Self {
        assert!(!answers.is_empty(), "a raw server needs an answer");
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
        let base = format!("http://{}", listener.local_addr().expect("an address"));
        let (arrived, arrivals) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            answers,
            log: Mutex::new(Vec::new()),
            gate: Gate::default(),
            active: AtomicUsize::new(0),
            most_active: AtomicUsize::new(0),
            arrived,
        });
        let serving = Arc::clone(&shared);
        std::thread::spawn(move || {
            for connection in listener.incoming().flatten() {
                let shared = Arc::clone(&serving);
                std::thread::spawn(move || serve(connection, &shared));
            }
        });
        Self {
            base,
            shared,
            arrivals: tokio::sync::Mutex::new(arrivals),
        }
    }

    pub fn base(&self) -> String {
        self.base.clone()
    }

    pub fn requests(&self) -> Vec<Seen> {
        self.shared.log.lock().expect("the request log").clone()
    }

    pub fn paths(&self) -> Vec<String> {
        self.requests().into_iter().map(|seen| seen.path).collect()
    }

    /// Lets one held answer (or one paced chunk) go.
    pub fn release(&self) {
        self.shared.gate.release();
    }

    /// The most requests the server was answering at once.
    pub fn most_active(&self) -> usize {
        self.shared.most_active.load(Ordering::SeqCst)
    }

    /// Returns once the next request has reached the server (within [`REAL_LIMIT`] of real time).
    pub async fn arrival(&self) {
        let mut arrivals = self.arrivals.lock().await;
        within_real_time(REAL_LIMIT, arrivals.recv())
            .await
            .expect("the request reaches the server")
            .expect("the server runs");
    }
}

impl Drop for RawServer {
    fn drop(&mut self) {
        self.shared.gate.open();
    }
}

fn serve(mut connection: TcpStream, shared: &Shared) {
    let Some(request) = read_request(&mut connection) else {
        return;
    };
    let turn = {
        let mut log = shared.log.lock().expect("the request log");
        log.push(request);
        log.len() - 1
    };
    let now = shared.active.fetch_add(1, Ordering::SeqCst) + 1;
    shared.most_active.fetch_max(now, Ordering::SeqCst);
    let _ = shared.arrived.send(());
    let answer = &shared.answers[turn.min(shared.answers.len() - 1)];
    // Write errors are the client's leaving (a timeout): nothing to do.
    let _ = give(&mut connection, shared, answer);
    let _ = connection.shutdown(Shutdown::Both);
}

/// Waits as `answer` says, then answers: the request stops counting as active just before.
fn give(connection: &mut TcpStream, shared: &Shared, answer: &Raw) -> std::io::Result<()> {
    match answer {
        Raw::Delay(pause, then) => {
            std::thread::sleep(*pause);
            return give(connection, shared, then);
        }
        Raw::Held(then) => {
            shared.gate.wait();
            return give(connection, shared, then);
        }
        _ => {}
    }
    shared.active.fetch_sub(1, Ordering::SeqCst);
    match answer {
        Raw::Respond {
            status,
            headers,
            body,
        } => {
            head(
                connection,
                *status,
                headers,
                &[("content-length", &body.len().to_string())],
            )?;
            connection.write_all(body)?;
        }
        Raw::Truncated {
            status,
            headers,
            body,
            declared,
        } => {
            head(
                connection,
                *status,
                headers,
                &[("content-length", &declared.to_string())],
            )?;
            connection.write_all(body)?;
        }
        Raw::Chunked { chunks, gap } => {
            stream_head(connection)?;
            for chunk in chunks {
                send_chunk(connection, chunk)?;
                std::thread::sleep(*gap);
            }
            connection.write_all(b"0\r\n\r\n")?;
        }
        Raw::Paced(chunks) => {
            stream_head(connection)?;
            for (index, chunk) in chunks.iter().enumerate() {
                if index > 0 {
                    shared.gate.wait();
                }
                send_chunk(connection, chunk)?;
            }
            connection.write_all(b"0\r\n\r\n")?;
        }
        Raw::DropAfter(first) => {
            stream_head(connection)?;
            send_chunk(connection, first)?;
        }
        Raw::StallAfter(first, pause) => {
            stream_head(connection)?;
            send_chunk(connection, first)?;
            std::thread::sleep(*pause);
        }
        Raw::Close | Raw::Delay(..) | Raw::Held(_) => {}
    }
    connection.flush()
}

fn head(
    connection: &mut TcpStream,
    status: u16,
    headers: &[(String, String)],
    more: &[(&str, &str)],
) -> std::io::Result<()> {
    let lines = headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .chain(more.iter().copied())
        .map(|(name, value)| format!("{name}: {value}\r\n"))
        .collect::<Vec<_>>()
        .concat();
    let text = format!("HTTP/1.1 {status} Answer\r\nconnection: close\r\n{lines}\r\n");
    connection.write_all(text.as_bytes())?;
    connection.flush()
}

fn stream_head(connection: &mut TcpStream) -> std::io::Result<()> {
    head(
        connection,
        200,
        &[("content-type".to_owned(), "audio/pcm".to_owned())],
        &[("transfer-encoding", "chunked")],
    )
}

fn send_chunk(connection: &mut TcpStream, data: &[u8]) -> std::io::Result<()> {
    connection.write_all(format!("{:x}\r\n", data.len()).as_bytes())?;
    connection.write_all(data)?;
    connection.write_all(b"\r\n")?;
    connection.flush()
}

/// Reads until `data` holds at least `wanted` bytes.
fn fill(connection: &mut TcpStream, data: &mut Vec<u8>, wanted: usize) -> Option<()> {
    let mut buffer = [0_u8; 4096];
    while data.len() < wanted {
        let read = connection.read(&mut buffer).ok()?;
        if read == 0 {
            return None;
        }
        data.extend_from_slice(&buffer[..read]);
    }
    Some(())
}

fn find(data: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    data.get(from..)?
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|at| at + from)
}

/// Reads a body sent in chunks, from `at` in `data`.
fn read_chunked(connection: &mut TcpStream, data: &mut Vec<u8>, mut at: usize) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let line_end = loop {
            if let Some(end) = find(data, b"\r\n", at) {
                break end;
            }
            let wanted = data.len() + 1;
            fill(connection, data, wanted)?;
        };
        let line = String::from_utf8_lossy(&data[at..line_end]).into_owned();
        let size = usize::from_str_radix(line.split(';').next()?.trim(), 16).ok()?;
        at = line_end + 2;
        fill(connection, data, at + size + 2)?;
        if size == 0 {
            return Some(body);
        }
        body.extend_from_slice(&data[at..at + size]);
        at += size + 2;
    }
}

fn read_request(connection: &mut TcpStream) -> Option<Seen> {
    connection.set_read_timeout(Some(PATIENT)).ok()?;
    let mut data = Vec::new();
    let head_end = loop {
        if let Some(end) = find(&data, b"\r\n\r\n", 0) {
            break end;
        }
        let wanted = data.len() + 1;
        fill(connection, &mut data, wanted)?;
    };
    let head = String::from_utf8_lossy(&data[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut start = lines.next()?.split(' ');
    let method = start.next()?.to_owned();
    let target = start.next()?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    let chunked = headers
        .iter()
        .any(|(name, value)| name == "transfer-encoding" && value.eq_ignore_ascii_case("chunked"));
    let body = if chunked {
        read_chunked(connection, &mut data, head_end + 4)?
    } else {
        let length = headers
            .iter()
            .find(|(name, _)| name == "content-length")
            .and_then(|(_, value)| value.parse::<usize>().ok())
            .unwrap_or(0);
        fill(connection, &mut data, head_end + 4 + length)?;
        data[head_end + 4..head_end + 4 + length].to_vec()
    };
    Some(Seen {
        method,
        path: path.to_owned(),
        query: query.to_owned(),
        headers,
        body,
    })
}

/// An address where a connection waits unanswered until the client's connect timeout: a
/// listener with no room left in its queue drops the first packet of every new connection
/// (Linux; Windows refuses them instead, which is no wait).
pub struct NoRoom {
    pub base: String,
    _listener: tokio::net::TcpListener,
    _queued: Vec<TcpStream>,
}

impl NoRoom {
    pub fn open() -> Self {
        let socket = tokio::net::TcpSocket::new_v4().expect("a socket");
        let address: SocketAddr = "127.0.0.1:0".parse().expect("an address");
        socket.bind(address).expect("a free port");
        let listener = socket.listen(0).expect("a listener");
        let address = listener.local_addr().expect("an address");
        let mut queued = Vec::new();
        let mut full = false;
        for _ in 0..8 {
            if let Ok(stream) = TcpStream::connect_timeout(&address, Duration::from_millis(250)) {
                queued.push(stream);
            } else {
                full = true;
                break;
            }
        }
        assert!(
            full,
            "the listen queue never filled: this test needs a connection that waits"
        );
        Self {
            base: format!("http://{address}"),
            _listener: listener,
            _queued: queued,
        }
    }
}

// ---------------------------------------------------------------- time

/// The call's output, or a failed test when it takes more than [`CALL_LIMIT`].
pub async fn limited<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(CALL_LIMIT, future)
        .await
        .expect("the call ends within a minute")
}

/// `future`'s output, or `None` when it has not ended after `limit` of real time, which the
/// paused clock does not count.
pub async fn within_real_time<F: Future>(limit: Duration, future: F) -> Option<F::Output> {
    let (done, expired) = tokio::sync::oneshot::channel::<()>();
    std::thread::spawn(move || {
        std::thread::sleep(limit);
        let _ = done.send(());
    });
    tokio::select! {
        output = future => Some(output),
        _ = expired => None,
    }
}

/// The output of a spawned call that has ended, or has its [`REAL_LIMIT`] to end.
pub async fn finished<T>(call: tokio::task::JoinHandle<T>) -> T {
    within_real_time(REAL_LIMIT, call)
        .await
        .expect("the call ends")
        .expect("the call does not panic")
}

/// Holds the paused clock still. tokio moves a paused clock on by itself whenever the runtime
/// has nothing to do, even while a request is on its way through a real socket, so a timeout
/// would fire before the server could answer; it does not while a blocking task runs. Only
/// [`pass`] moves the clock then. Needs `#[tokio::test(start_paused = true)]`.
pub struct StillClock {
    _stop: std::sync::mpsc::Sender<()>,
}

impl StillClock {
    pub fn hold() -> Self {
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        drop(tokio::task::spawn_blocking(move || {
            let _ = stopped.recv();
        }));
        Self { _stop: stop }
    }
}

/// Lets every task that can run run first (a call just spawned starts its request and its
/// timers), moves the held clock on by `by`, then lets every timer that expired fire and every
/// task it woke run.
pub async fn pass(by: Duration) {
    settle().await;
    tokio::time::advance(by).await;
    settle().await;
}

async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

// ---------------------------------------------------------------- streams

/// Every chunk until the end or the first error, each checked to be whole samples. After an
/// error the stream must end.
pub async fn drain(
    mut stream: BoxStream<'static, Result<Bytes, SpeechError>>,
) -> (Vec<Bytes>, Option<SpeechError>) {
    let run = async move {
        let mut chunks = Vec::new();
        while let Some(item) = stream.next().await {
            match item {
                Ok(chunk) => {
                    assert!(
                        !chunk.is_empty() && chunk.len() % 2 == 0,
                        "a chunk of {} bytes: whole samples only",
                        chunk.len()
                    );
                    chunks.push(chunk);
                }
                Err(error) => {
                    assert!(
                        stream.next().await.is_none(),
                        "the stream goes on after {error:?}"
                    );
                    return (chunks, Some(error));
                }
            }
        }
        (chunks, None)
    };
    limited(run).await
}

/// The audio and the error of a stream, as [`Outcome::Audio`].
pub async fn audio_outcome(stream: BoxStream<'static, Result<Bytes, SpeechError>>) -> Outcome {
    let (chunks, error) = drain(stream).await;
    Outcome::Audio {
        audio: chunks.concat(),
        error: error.as_ref().map(failure),
    }
}
