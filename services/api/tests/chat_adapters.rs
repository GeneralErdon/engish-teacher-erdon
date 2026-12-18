//! The chat adapters (`vt_api::adapters::{anthropic_chat, openai_chat, chat_factory}`) speak the
//! providers' wire protocols as the Python api did with the official `openai` and `anthropic`
//! SDKs (`services/api/src/vt_api/adapters/`). wiremock stands in for the providers; a raw TCP
//! server stands in where a connection must break, stall or close.
//!
//! The first tests translate `tests/unit/test_chat_adapters.py` and keep its names. Python's
//! fixture turned retries off (`max_retries=0`); the Rust adapters always retry once, as
//! production did, so a canned answer repeats for the retry. One test is left out,
//! `test_closing_the_factory_closes_its_pools`: a `reqwest::Client` has no `aclose`, its pool
//! closes when its last clone drops.
//!
//! The rest replay `tests/golden/chat_adapters.json`, recorded from the Python adapters by
//! `tests/golden/record_chat_adapters.py`: the same calls, against the same canned answers, send
//! the same requests and give the same text, models and errors. Where Python let an exception
//! other than `ProviderError` escape (an Anthropic stream that breaks off or stalls), the Rust
//! adapters give the error the other paths give. Then come the retries, the HTTP client, the
//! factory's choice of client, the environment (in a child process: the workspace forbids
//! `unsafe`, so the tests cannot set variables in their own process), and the SSE parser against
//! both SDKs' decoders.

use std::collections::{BTreeMap, HashSet};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::process::Command;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde::Deserialize;
use serde_json::{Value, json};
use vt_api::adapters::anthropic_chat::{ANTHROPIC_VERSION, AnthropicChatModel, DEFAULT_MAX_TOKENS};
use vt_api::adapters::chat_factory::{HidingChatModelFactory, HttpChatModelFactory, NO_KEY};
use vt_api::adapters::http_client::{TIMEOUT, client, client_with};
use vt_api::adapters::openai_chat::{MEMORY_HINT, OllamaChatModel, OpenAiChatModel};
use vt_api::adapters::provider_errors::{
    MAX_DETAIL_CHARS, MIN_REDACTED_CHARS, connection_failed, from_status, redact, timed_out,
};
use vt_api::adapters::sse::{SseEvent, sse_events};
use vt_api::domain::llm::{ChatMessage, ProviderConfig, ProviderError, ProviderErrorReason, Role};
use vt_api::ports::llm::{ChatModel, ChatModelFactory};
use vt_api::secret::Secret;
use vt_contracts::llm::ProviderKind;
use vt_contracts::llm::ProviderKind::{
    Anthropic, AnthropicCompatible, Ollama, OllamaCloud, Openai, OpenaiCompatible,
};
use wiremock::matchers::{any, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const GOLDEN: &str = include_str!("golden/chat_adapters.json");

const MODEL: &str = "the-model";
const HINT: &str = "Try a smaller local model in Settings → Language model.";
/// The local router's base URL is the server's under this path, as in the golden.
const ROUTER_PATH: &str = "/v1";
/// Another OpenAI-compatible server, which may well serve a model called `kokoro`.
const ELSEWHERE_PATH: &str = "/elsewhere/v1";
/// The tests' clients: long enough for any canned answer.
const PATIENT: Duration = Duration::from_secs(10);
/// A client that gives up before a delayed answer comes.
const IMPATIENT: Duration = Duration::from_millis(300);
/// How long one call may take before the test calls it hung.
const CALL_LIMIT: Duration = Duration::from_mins(1);
/// The base URL `sse_events` is told about in the parser's tests.
const SSE_BASE: &str = "http://provider.test/v1";
/// Headers the Python recorder left out (the transport's, and the SDKs' user agent).
const TRANSPORT_HEADERS: [&str; 6] = [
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
struct Golden {
    /// The SDK versions recorded.
    sdks: BTreeMap<String, String>,
    key: String,
    scenarios: BTreeMap<String, Scenario>,
    sse: Vec<SseCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    /// Python's retries: 1 (production) for the `retry_*` scenarios, else 0.
    retries: u32,
    timeout_s: f64,
    local_router: Option<String>,
    calls: Vec<Call>,
    answers: Vec<Value>,
    attempts: usize,
    #[serde(default)]
    requests: Option<Vec<Recorded>>,
    outcomes: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    kind: ProviderKind,
    base: String,
    key: String,
    #[serde(default)]
    stream: Option<StreamCall>,
    #[serde(default)]
    list: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StreamCall {
    messages: Vec<RecordedMessage>,
    max_tokens: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordedMessage {
    role: String,
    content: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recorded {
    method: String,
    path: String,
    query: String,
    headers: BTreeMap<String, String>,
    body: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SseCase {
    name: String,
    chunks: Vec<ChunkSpec>,
    events: Vec<RecordedEvent>,
}

/// A network chunk: UTF-8 text, or raw bytes (a character cut in two).
#[derive(Deserialize)]
#[serde(untagged)]
enum ChunkSpec {
    Text(String),
    Bytes(Vec<u8>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordedEvent {
    event: Option<String>,
    data: String,
}

static RECORDED: LazyLock<Golden> = LazyLock::new(|| {
    serde_json::from_str(GOLDEN).expect("tests/golden/chat_adapters.json is the golden")
});

fn golden() -> &'static Golden {
    &RECORDED
}

fn scenario(name: &str) -> &'static Scenario {
    golden()
        .scenarios
        .get(name)
        .unwrap_or_else(|| panic!("chat_adapters.json has no scenario {name}"))
}

/// The key every scenario sends (structured, not random).
fn key() -> &'static str {
    &golden().key
}

/// Where a mismatch comes from.
fn recorded_from() -> String {
    let sdks = &golden().sdks;
    format!(
        "recorded from openai {} and anthropic {}",
        sdks["openai"], sdks["anthropic"]
    )
}

/// A canned answer of the golden, for wiremock.
fn template(answer: &Value) -> ResponseTemplate {
    if let Some(delay) = answer.get("delay_s").and_then(Value::as_f64) {
        return template(&answer["then"]).set_delay(Duration::from_secs_f64(delay));
    }
    let status = answer["status"]
        .as_u64()
        .and_then(|status| u16::try_from(status).ok())
        .unwrap_or_else(|| panic!("no HTTP status in {answer}"));
    let mut template = ResponseTemplate::new(status);
    for (name, value) in answer["headers"].as_object().expect("headers") {
        template = template.insert_header(name.as_str(), value.as_str().expect("a header value"));
    }
    let body = match answer.get("body_repeated") {
        Some(parts) => repeated(parts),
        None => answer["body"].as_str().expect("a body").to_owned(),
    };
    template.set_body_bytes(body.into_bytes())
}

/// The `index`th canned answer of a scenario.
fn canned(name: &str, index: usize) -> ResponseTemplate {
    template(&scenario(name).answers[index])
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .unwrap_or_else(|| panic!("not a list: {value}"))
        .iter()
        .map(|item| item.as_str().expect("a string").to_owned())
        .collect()
}

// ---------------------------------------------------------------- calling the adapters

fn message(role: Role, content: &str) -> ChatMessage {
    ChatMessage {
        role,
        content: content.to_owned(),
    }
}

fn conversation() -> Vec<ChatMessage> {
    vec![
        message(Role::System, "You are an English teacher."),
        message(Role::User, "Hi!"),
        message(Role::Assistant, "Hello! How are you?"),
        message(Role::User, "Fine, thanks."),
    ]
}

fn config(kind: ProviderKind, base_url: &str, api_key: &str) -> ProviderConfig {
    ProviderConfig {
        kind,
        base_url: base_url.to_owned(),
        model: MODEL.to_owned(),
        api_key: Secret::new(api_key.to_owned()),
    }
}

fn factory() -> HttpChatModelFactory {
    HttpChatModelFactory::new(client_with(false, PATIENT), None)
}

fn local_factory(router: &str) -> HttpChatModelFactory {
    HttpChatModelFactory::new(
        client_with(false, PATIENT),
        Some((router.to_owned(), client_with(false, PATIENT))),
    )
}

/// Every chunk until the end or the first error. After an error the stream must end.
async fn collect(
    mut stream: BoxStream<'static, Result<String, ProviderError>>,
) -> (Vec<String>, Option<ProviderError>) {
    let run = async move {
        let mut chunks = Vec::new();
        while let Some(item) = stream.next().await {
            match item {
                Ok(chunk) => chunks.push(chunk),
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
    tokio::time::timeout(CALL_LIMIT, run)
        .await
        .expect("the stream ends within a minute")
}

async fn reply(
    model: &dyn ChatModel,
    messages: Vec<ChatMessage>,
    max_tokens: Option<u32>,
) -> Result<String, ProviderError> {
    match collect(model.stream(messages, max_tokens)).await {
        (chunks, None) => Ok(chunks.concat()),
        (_, Some(error)) => Err(error),
    }
}

async fn listed(model: &dyn ChatModel) -> Result<Vec<String>, ProviderError> {
    tokio::time::timeout(CALL_LIMIT, model.list_models())
        .await
        .expect("the models come within a minute")
}

fn reason_name(reason: ProviderErrorReason) -> &'static str {
    match reason {
        ProviderErrorReason::Auth => "auth",
        ProviderErrorReason::NotFound => "not_found",
        ProviderErrorReason::RateLimited => "rate_limited",
        ProviderErrorReason::BadRequest => "bad_request",
        ProviderErrorReason::Unavailable => "unavailable",
        ProviderErrorReason::Connection => "connection",
    }
}

fn connection_error(message: String) -> ProviderError {
    ProviderError {
        reason: ProviderErrorReason::Connection,
        message,
    }
}

// ---------------------------------------------------------------- the providers

/// One request as the provider saw it.
#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    query: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Seen {
    fn from_wiremock(request: &Request) -> Self {
        Self {
            method: request.method.as_str().to_owned(),
            path: request.url.path().to_owned(),
            query: request.url.query().unwrap_or_default().to_owned(),
            headers: request
                .headers
                .iter()
                .map(|(name, value)| {
                    let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
                    (name.as_str().to_owned(), value)
                })
                .collect(),
            body: request.body.clone(),
        }
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("a JSON body")
    }
}

async fn seen(server: &MockServer) -> Vec<Seen> {
    server
        .received_requests()
        .await
        .expect("wiremock records requests")
        .iter()
        .map(Seen::from_wiremock)
        .collect()
}

/// What the raw server does with a request. Each answer ends the connection.
#[derive(Clone)]
enum Raw {
    /// A chunked event stream that sends this, then closes the connection.
    DropAfter(String),
    /// A chunked event stream that sends this, then nothing for a while.
    StallAfter(String, Duration),
    /// The connection closes without an answer.
    Close,
    /// A chunked event stream that sends these, `gap` apart, then ends.
    Trickle(Vec<String>, Duration),
}

/// An HTTP/1.1 server on a std thread, answering the `n`th request with `answers[n]`, the last
/// one repeated.
struct RawServer {
    base: String,
    log: Arc<Mutex<Vec<Seen>>>,
}

impl RawServer {
    fn start(answers: Vec<Raw>) -> Self {
        assert!(!answers.is_empty(), "a raw server needs an answer");
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
        let base = format!("http://{}", listener.local_addr().expect("an address"));
        let log = Arc::new(Mutex::new(Vec::new()));
        let shared = Arc::clone(&log);
        std::thread::spawn(move || {
            for connection in listener.incoming().flatten() {
                let log = Arc::clone(&shared);
                let answers = answers.clone();
                std::thread::spawn(move || serve_raw(connection, &log, &answers));
            }
        });
        Self { base, log }
    }

    fn requests(&self) -> Vec<Seen> {
        self.log.lock().expect("the request log").clone()
    }
}

fn serve_raw(mut connection: TcpStream, log: &Mutex<Vec<Seen>>, answers: &[Raw]) {
    let Some(request) = read_request(&mut connection) else {
        return;
    };
    let turn = {
        let mut log = log.lock().expect("the request log");
        log.push(request);
        log.len() - 1
    };
    // Write errors are the client's leaving (a timeout): nothing to do.
    match &answers[turn.min(answers.len() - 1)] {
        Raw::DropAfter(first) => {
            let _ = start_event_stream(&mut connection)
                .and_then(|()| send_chunk(&mut connection, first));
        }
        Raw::StallAfter(first, pause) => {
            let _ = start_event_stream(&mut connection)
                .and_then(|()| send_chunk(&mut connection, first));
            std::thread::sleep(*pause);
        }
        Raw::Close => {}
        Raw::Trickle(chunks, gap) => {
            let _ = start_event_stream(&mut connection);
            for chunk in chunks {
                std::thread::sleep(*gap);
                let _ = send_chunk(&mut connection, chunk);
            }
            let _ = connection.write_all(b"0\r\n\r\n");
        }
    }
    let _ = connection.shutdown(Shutdown::Both);
}

fn start_event_stream(connection: &mut TcpStream) -> std::io::Result<()> {
    connection.write_all(
        b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n",
    )?;
    connection.flush()
}

fn send_chunk(connection: &mut TcpStream, data: &str) -> std::io::Result<()> {
    write!(connection, "{:x}\r\n{data}\r\n", data.len())?;
    connection.flush()
}

fn read_request(connection: &mut TcpStream) -> Option<Seen> {
    connection.set_read_timeout(Some(PATIENT)).ok()?;
    let mut data = Vec::new();
    let mut buffer = [0_u8; 4096];
    let head_end = loop {
        if let Some(end) = data.windows(4).position(|window| window == b"\r\n\r\n") {
            break end;
        }
        let read = connection.read(&mut buffer).ok()?;
        if read == 0 {
            return None;
        }
        data.extend_from_slice(&buffer[..read]);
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
    let length = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = data[head_end + 4..].to_vec();
    while body.len() < length {
        let read = connection.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&buffer[..read]);
    }
    Some(Seen {
        method,
        path: path.to_owned(),
        query: query.to_owned(),
        headers,
        body,
    })
}

/// A base URL where nothing listens: connecting is refused.
fn refused_base() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let address = listener.local_addr().expect("an address");
    drop(listener);
    format!("http://{address}")
}

enum Provider {
    Mock(MockServer),
    Raw(RawServer),
}

impl Provider {
    /// wiremock for HTTP answers; the raw server for a connection that breaks, stalls or closes.
    async fn serving(answers: &[Value]) -> Self {
        let http =
            |answer: &Value| answer.get("status").is_some() || answer.get("delay_s").is_some();
        if answers.iter().all(http) {
            let server = MockServer::start().await;
            let last = answers.len() - 1;
            for (turn, answer) in answers.iter().enumerate() {
                let mock = Mock::given(any()).respond_with(template(answer));
                if turn < last {
                    mock.up_to_n_times(1).mount(&server).await;
                } else {
                    mock.mount(&server).await;
                }
            }
            return Self::Mock(server);
        }
        Self::Raw(RawServer::start(answers.iter().map(raw_answer).collect()))
    }

    fn uri(&self) -> String {
        match self {
            Self::Mock(server) => server.uri(),
            Self::Raw(server) => server.base.clone(),
        }
    }

    async fn requests(&self) -> Vec<Seen> {
        match self {
            Self::Mock(server) => seen(server).await,
            Self::Raw(server) => server.requests(),
        }
    }
}

fn raw_answer(answer: &Value) -> Raw {
    if let Some(first) = answer.get("drop_after").and_then(Value::as_str) {
        return Raw::DropAfter(first.to_owned());
    }
    if let Some(first) = answer.get("stall_after").and_then(Value::as_str) {
        let seconds = answer["seconds"].as_f64().expect("seconds");
        return Raw::StallAfter(first.to_owned(), Duration::from_secs_f64(seconds));
    }
    assert_eq!(
        answer.get("close"),
        Some(&Value::Bool(true)),
        "the raw server cannot give {answer}"
    );
    Raw::Close
}

// ---------------------------------------------------------------- replaying the golden

#[derive(Debug)]
enum Outcome {
    Streamed {
        chunks: Vec<String>,
        error: Option<ProviderError>,
    },
    Listed(Result<Vec<String>, ProviderError>),
}

struct Replay {
    /// The provider's address: `{base}` in the recorded messages.
    base: String,
    outcomes: Vec<Outcome>,
    requests: Vec<Seen>,
}

impl Replay {
    fn text(&self, call: usize) -> String {
        match &self.outcomes[call] {
            Outcome::Streamed {
                chunks,
                error: None,
            } => chunks.concat(),
            other => panic!("call {call} did not stream a reply: {other:?}"),
        }
    }

    fn models(&self, call: usize) -> Vec<String> {
        match &self.outcomes[call] {
            Outcome::Listed(Ok(models)) => models.clone(),
            other => panic!("call {call} did not list models: {other:?}"),
        }
    }

    fn error(&self, call: usize) -> &ProviderError {
        match &self.outcomes[call] {
            Outcome::Streamed {
                error: Some(error), ..
            }
            | Outcome::Listed(Err(error)) => error,
            other => panic!("call {call} did not fail: {other:?}"),
        }
    }
}

fn recorded_messages(messages: &[RecordedMessage]) -> Vec<ChatMessage> {
    messages
        .iter()
        .map(|recorded| {
            let role = match recorded.role.as_str() {
                "system" => Role::System,
                "user" => Role::User,
                "assistant" => Role::Assistant,
                other => panic!("no role {other}"),
            };
            message(role, &recorded.content)
        })
        .collect()
}

/// Runs a recorded scenario against its canned answers, on the factory production builds.
async fn replay(name: &str) -> Replay {
    let scenario = scenario(name);
    let provider = Provider::serving(&scenario.answers).await;
    let base = provider.uri();
    let timeout = Duration::from_secs_f64(scenario.timeout_s);
    let local = scenario
        .local_router
        .as_ref()
        .map(|router| (format!("{base}{router}"), client_with(false, timeout)));
    let factory = HttpChatModelFactory::new(client_with(false, timeout), local);
    let mut outcomes = Vec::new();
    for call in &scenario.calls {
        let provider_config = config(call.kind, &format!("{base}{}", call.base), &call.key);
        let model = factory.create(&provider_config);
        let outcome = match (&call.stream, call.list) {
            (Some(stream), None) => {
                let messages = recorded_messages(&stream.messages);
                let (chunks, error) = collect(model.stream(messages, stream.max_tokens)).await;
                Outcome::Streamed { chunks, error }
            }
            (None, Some(true)) => Outcome::Listed(listed(model.as_ref()).await),
            _ => panic!("{name}: a call streams or lists"),
        };
        outcomes.push(outcome);
    }
    let requests = provider.requests().await;
    Replay {
        base,
        outcomes,
        requests,
    }
}

/// A body written as `[text, times]` pairs.
fn repeated(parts: &Value) -> String {
    parts
        .as_array()
        .expect("body parts")
        .iter()
        .map(|part| {
            let text = part[0].as_str().expect("a text");
            let times = part[1].as_u64().and_then(|n| usize::try_from(n).ok());
            text.repeat(times.expect("a count"))
        })
        .collect()
}

fn recorded_error(outcome: &Value, base: &str) -> Option<(String, String)> {
    let error = outcome.get("error").filter(|error| !error.is_null())?;
    let reason = error["reason"].as_str().expect("a reason").to_owned();
    let text = error["message"].as_str().expect("a message");
    Some((reason, text.replace("{base}", base)))
}

fn described(error: &ProviderError) -> (String, String) {
    (reason_name(error.reason).to_owned(), error.message.clone())
}

fn non_empty(chunks: &[String]) -> Vec<&str> {
    chunks
        .iter()
        .map(String::as_str)
        .filter(|chunk| !chunk.is_empty())
        .collect()
}

/// The text, models and errors are the Python adapters'.
fn assert_outcomes(name: &str, replay: &Replay) {
    let problems = outcome_problems(name, replay);
    assert!(
        problems.is_empty(),
        "{name} ({}):\n{}",
        recorded_from(),
        problems.join("\n")
    );
}

/// How the outcomes differ from the recorded ones, one line each.
fn outcome_problems(name: &str, replay: &Replay) -> Vec<String> {
    let recorded = &scenario(name).outcomes;
    assert_eq!(replay.outcomes.len(), recorded.len(), "{name}: the calls");
    let mut problems = Vec::new();
    for (call, (actual, expected)) in replay.outcomes.iter().zip(recorded).enumerate() {
        assert!(
            expected.get("escaped").is_none(),
            "{name}, call {call}: Python let {} escape; a test of its own checks it",
            expected["escaped"]
        );
        let expected_error = recorded_error(expected, &replay.base);
        let (text, error) = match actual {
            Outcome::Streamed { chunks, error } => {
                let recorded_chunks = strings(&expected["chunks"]);
                let text = (non_empty(chunks) != non_empty(&recorded_chunks))
                    .then(|| format!("the text {chunks:?}, recorded {recorded_chunks:?}"));
                (text, error.as_ref())
            }
            Outcome::Listed(result) => {
                let models = expected["models"]
                    .as_array()
                    .map(|_| strings(&expected["models"]));
                let text = (result.as_ref().ok() != models.as_ref())
                    .then(|| format!("the models {:?}, recorded {models:?}", result.as_ref().ok()));
                (text, result.as_ref().err())
            }
        };
        problems.extend(text.map(|text| format!("{name}, call {call}: {text}")));
        let actual_error = error.map(described);
        if actual_error != expected_error {
            problems.push(format!(
                "{name}, call {call}: the error\n    actual:   {actual_error:?}\n    \
                 recorded: {expected_error:?}"
            ));
        }
    }
    problems
}

/// The requests are the Python adapters': method, path, query, headers (but the transport's and
/// the user agent, which is the api's own) and body.
fn assert_requests(name: &str, replay: &Replay) {
    let recorded = scenario(name)
        .requests
        .as_ref()
        .unwrap_or_else(|| panic!("{name} has no recorded requests"));
    assert_eq!(
        replay.requests.len(),
        recorded.len(),
        "{name}: the requests sent"
    );
    for (index, (actual, expected)) in replay.requests.iter().zip(recorded).enumerate() {
        let what = format!("{name}, request {index} ({})", recorded_from());
        assert_eq!(actual.method, expected.method, "{what}: the method");
        assert_eq!(actual.path, expected.path, "{what}: the path");
        assert_eq!(actual.query, expected.query, "{what}: the query");
        let mut headers = BTreeMap::new();
        for (header, value) in &actual.headers {
            if !TRANSPORT_HEADERS.contains(&header.as_str()) {
                let again = headers.insert(header.clone(), value.clone());
                assert!(again.is_none(), "{what}: {header} sent twice");
            }
        }
        assert_eq!(headers, expected.headers, "{what}: the headers");
        assert_eq!(
            actual.header("user-agent"),
            Some(user_agent().as_str()),
            "{what}: the user agent"
        );
        match &expected.body {
            None => assert!(actual.body.is_empty(), "{what}: a body"),
            Some(body) => assert_eq!(&actual.json(), body, "{what}: the body"),
        }
    }
}

fn user_agent() -> String {
    format!("voice-tutor/{}", env!("CARGO_PKG_VERSION"))
}

fn roles(body: &Value) -> Vec<&str> {
    body["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .map(|message| message["role"].as_str().expect("a role"))
        .collect()
}

// ---------------------------------------------------------------- Chat Completions

#[tokio::test]
async fn openai_streams_text() {
    // openai, {base}/v1, the conversation, max_tokens=50.
    let replay = replay("openai_stream").await;

    assert_eq!(replay.text(0), "Great to hear!");
    let request = &replay.requests[0];
    assert_eq!(request.path, "/v1/chat/completions");
    assert_eq!(
        request.header("authorization"),
        Some(format!("Bearer {}", key()).as_str())
    );
    let body = request.json();
    assert_eq!(body["model"], "the-model");
    assert_eq!(body["max_tokens"], 50);
    assert_eq!(roles(&body), ["system", "user", "assistant", "user"]);
    assert_requests("openai_stream", &replay);
    assert_outcomes("openai_stream", &replay);
}

#[tokio::test]
async fn openai_leaves_the_token_limit_to_the_provider() {
    // gemini, {base}/openai, no limit.
    let replay = replay("gemini_stream_unlimited").await;

    assert!(replay.requests[0].json().get("max_tokens").is_none());
    assert_requests("gemini_stream_unlimited", &replay);
}

#[tokio::test]
async fn gemini_model_ids_lose_their_prefix() {
    let replay = replay("gemini_models").await;

    assert_eq!(replay.models(0), ["embedding-001", "gemini-3.8-flash"]);
    assert_requests("gemini_models", &replay);
}

#[tokio::test]
async fn openai_http_errors_become_provider_errors() {
    let cases = [
        (401, ProviderErrorReason::Auth),
        (403, ProviderErrorReason::Auth),
        (404, ProviderErrorReason::NotFound),
        (429, ProviderErrorReason::RateLimited),
        (400, ProviderErrorReason::BadRequest),
        (503, ProviderErrorReason::Unavailable),
    ];
    for (status, reason) in cases {
        let name = format!("openai_http_{status}");
        // A stream, then a model list, both answered `{"error": {"message": "nope", ...}}`.
        let replay = replay(&name).await;

        let (streaming, listing) = (replay.error(0), replay.error(1));
        assert_eq!(
            (streaming.reason, listing.reason),
            (reason, reason),
            "{name}"
        );
        assert!(!streaming.message.contains(key()), "{name}: {streaming:?}");
        assert_outcomes(&name, &replay);
    }
}

#[tokio::test]
async fn openai_network_failures() {
    // Nothing listens: the connection is refused.
    let base = format!("{}/v1", refused_base());
    let model = factory().create(&config(OpenaiCompatible, &base, ""));
    let refused = reply(model.as_ref(), conversation(), None).await;
    assert_eq!(
        refused,
        Err(connection_error(format!("Could not connect to {base}.")))
    );

    // The answer comes after the client stopped waiting.
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(
            canned("openai_compatible_no_key_stream", 0).set_delay(Duration::from_secs(2)),
        )
        .mount(&server)
        .await;
    let base = format!("{}/v1", server.uri());
    let impatient = HttpChatModelFactory::new(client_with(false, IMPATIENT), None);
    let model = impatient.create(&config(OpenaiCompatible, &base, ""));
    let slow = reply(model.as_ref(), conversation(), None).await;
    assert_eq!(
        slow,
        Err(connection_error(format!("{base} did not answer in time.")))
    );
}

#[test]
fn never_falls_back_to_credentials_from_the_environment() {
    in_child(
        "child_never_falls_back_to_credentials_from_the_environment",
        &[
            ("OPENAI_API_KEY", ENV_KEY),
            ("OPENAI_ORG_ID", "org-env"),
            ("OPENAI_PROJECT_ID", "proj-env"),
        ],
    );
}

#[tokio::test]
#[ignore = "run by never_falls_back_to_credentials_from_the_environment, in a child process"]
async fn child_never_falls_back_to_credentials_from_the_environment() {
    if !is_child() {
        return;
    }
    assert_eq!(std::env::var("OPENAI_API_KEY").as_deref(), Ok(ENV_KEY));
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(canned("openai_compatible_no_key_models", 0))
        .mount(&server)
        .await;
    let lmstudio = format!("{}/v1", server.uri());

    let models = listed(
        factory()
            .create(&config(OpenaiCompatible, &lmstudio, ""))
            .as_ref(),
    )
    .await;

    assert_eq!(models, Ok(vec![]));
    let requests = seen(&server).await;
    let request = requests.last().expect("a request");
    assert_eq!(
        request.header("authorization"),
        Some(format!("Bearer {NO_KEY}").as_str())
    );
    assert_eq!(request.header("openai-organization"), None);
    assert_eq!(request.header("openai-project"), None);
}

// ---------------------------------------------------------------- Ollama

#[tokio::test]
async fn ollama_chats_under_v1_and_lists_tags() {
    for suffix in ["", "/v1"] {
        let server = MockServer::start().await;
        Mock::given(path("/api/tags"))
            .respond_with(canned("ollama_cloud_v1", 0))
            .mount(&server)
            .await;
        Mock::given(any())
            .respond_with(canned("ollama_cloud_v1", 1))
            .mount(&server)
            .await;
        let base_url = format!("{}{suffix}", server.uri());
        let model = factory().create(&config(OllamaCloud, &base_url, key()));

        assert_eq!(
            listed(model.as_ref()).await,
            Ok(vec!["gemma4:31b".to_owned(), "gpt-oss:120b".to_owned()]),
            "{base_url}"
        );
        let requests = seen(&server).await;
        let last = requests.last().expect("a request");
        assert_eq!(
            (last.method.as_str(), last.path.as_str()),
            ("GET", "/api/tags")
        );
        assert_eq!(
            last.header("authorization"),
            Some(format!("Bearer {}", key()).as_str())
        );

        assert_eq!(
            reply(model.as_ref(), conversation(), None).await,
            Ok("Hi".to_owned())
        );
        let requests = seen(&server).await;
        let last = requests.last().expect("a request");
        assert_eq!(
            (last.method.as_str(), last.path.as_str()),
            ("POST", "/v1/chat/completions")
        );
    }
}

#[tokio::test]
async fn ollama_tag_errors() {
    // 401, "unauthorized".
    let replay = replay("ollama_tags_401_text").await;

    assert_eq!(replay.error(0).reason, ProviderErrorReason::Auth);
    assert_outcomes("ollama_tags_401_text", &replay);
}

#[tokio::test]
async fn ollama_tag_network_failures() {
    let root = refused_base();
    let model = factory().create(&config(Ollama, &root, ""));
    assert_eq!(
        listed(model.as_ref()).await,
        Err(connection_error(format!("Could not connect to {root}.")))
    );

    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(canned("ollama_models", 0).set_delay(Duration::from_secs(2)))
        .mount(&server)
        .await;
    let root = server.uri();
    let impatient = HttpChatModelFactory::new(client_with(false, IMPATIENT), None);
    let model = impatient.create(&config(Ollama, &root, ""));
    assert_eq!(
        listed(model.as_ref()).await,
        Err(connection_error(format!("{root} did not answer in time.")))
    );
}

// ---------------------------------------------------------------- Anthropic Messages

#[tokio::test]
async fn anthropic_streams_only_the_text() {
    // anthropic, {base}, the conversation, no limit; a thinking block before the text.
    let replay = replay("anthropic_stream").await;

    assert_eq!(replay.text(0), "Glad to hear it.");
    let request = &replay.requests[0];
    assert_eq!(request.path, "/v1/messages");
    assert_eq!(request.header("x-api-key"), Some(key()));
    let body = request.json();
    assert_eq!(body["system"], "You are an English teacher.");
    assert_eq!(body["max_tokens"], 1024);
    assert_eq!(roles(&body), ["user", "assistant", "user"]);
    assert_requests("anthropic_stream", &replay);
}

#[tokio::test]
async fn anthropic_without_a_system_prompt() {
    // anthropic_compatible, {base}/anthropic, no key, one user message, max_tokens=64.
    let replay = replay("anthropic_compatible_no_system").await;

    let body = replay.requests[0].json();
    assert!(body.get("system").is_none());
    assert_eq!(body["max_tokens"], 64);
    assert_eq!(replay.requests[0].header("x-api-key"), Some(NO_KEY));
    assert_requests("anthropic_compatible_no_system", &replay);
}

#[tokio::test]
async fn anthropic_lists_models() {
    let server = MockServer::start().await;
    let data: Vec<Value> = ["claude-sonnet-5-5", "claude-haiku-5-5"]
        .iter()
        .map(|id| {
            json!({
                "id": id,
                "type": "model",
                "display_name": id,
                "created_at": "2026-01-01T00:00:00Z",
            })
        })
        .collect();
    let page = json!({
        "data": data,
        "has_more": false,
        "first_id": "claude-sonnet-5-5",
        "last_id": "claude-haiku-5-5",
    });
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200).set_body_json(page))
        .mount(&server)
        .await;

    let model = factory().create(&config(Anthropic, &server.uri(), key()));

    assert_eq!(
        listed(model.as_ref()).await,
        Ok(vec![
            "claude-haiku-5-5".to_owned(),
            "claude-sonnet-5-5".to_owned()
        ])
    );
}

#[tokio::test]
async fn anthropic_http_errors() {
    for (status, reason) in [
        (401, ProviderErrorReason::Auth),
        (529, ProviderErrorReason::Unavailable),
    ] {
        let name = format!("anthropic_http_{status}");
        let replay = replay(&name).await;

        assert_eq!(
            (replay.error(0).reason, replay.error(1).reason),
            (reason, reason)
        );
        assert_outcomes(&name, &replay);
    }
}

#[tokio::test]
async fn anthropic_network_failures() {
    let base = refused_base();
    let model = factory().create(&config(Anthropic, &base, key()));
    assert_eq!(
        listed(model.as_ref()).await,
        Err(connection_error(format!("Could not connect to {base}.")))
    );

    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(canned("anthropic_trailing_slash", 1).set_delay(Duration::from_secs(2)))
        .mount(&server)
        .await;
    let base = server.uri();
    let impatient = HttpChatModelFactory::new(client_with(false, IMPATIENT), None);
    let model = impatient.create(&config(Anthropic, &base, key()));
    assert_eq!(
        listed(model.as_ref()).await,
        Err(connection_error(format!("{base} did not answer in time.")))
    );
}

// ---------------------------------------------------------------- local mode: the router

fn listed_models(ids: &[&str]) -> ResponseTemplate {
    let data: Vec<Value> = ids
        .iter()
        .map(|id| json!({"id": id, "object": "model", "created": 0, "owned_by": "llamacpp"}))
        .collect();
    ResponseTemplate::new(200).set_body_json(json!({"object": "list", "data": data}))
}

fn kokoro() -> HashSet<String> {
    HashSet::from(["kokoro".to_owned()])
}

#[tokio::test]
async fn hiding_factory_drops_kokoro_from_the_router_list_only() {
    // The router serves the voice too, but it is no chat model: "This computer" does not list
    // it. Another server's `kokoro` is its own business.
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(listed_models(&["gemma-3-4b-it", "kokoro", "gemma-3-1b-it"]))
        .mount(&server)
        .await;
    let router = format!("{}{ROUTER_PATH}", server.uri());
    let elsewhere = format!("{}{ELSEWHERE_PATH}", server.uri());
    let hiding = HidingChatModelFactory::new(Arc::new(factory()), &router, kokoro());

    let router_models = listed(
        hiding
            .create(&config(OpenaiCompatible, &router, key()))
            .as_ref(),
    )
    .await;
    let other_models = listed(
        hiding
            .create(&config(OpenaiCompatible, &elsewhere, key()))
            .as_ref(),
    )
    .await;

    assert_eq!(
        router_models,
        Ok(vec!["gemma-3-1b-it".to_owned(), "gemma-3-4b-it".to_owned()])
    );
    assert_eq!(
        other_models,
        Ok(vec![
            "gemma-3-1b-it".to_owned(),
            "gemma-3-4b-it".to_owned(),
            "kokoro".to_owned()
        ])
    );
    assert_eq!(seen(&server).await[0].path, "/v1/models");
}

#[tokio::test]
async fn hiding_factory_passes_chat_through() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(canned("openai_compatible_no_key_stream", 0))
        .mount(&server)
        .await;
    let router = format!("{}{ROUTER_PATH}", server.uri());
    let hiding = HidingChatModelFactory::new(Arc::new(factory()), &router, kokoro());

    let model = hiding.create(&config(OpenaiCompatible, &router, "router-key"));

    assert_eq!(
        reply(model.as_ref(), conversation(), None).await,
        Ok("Hi".to_owned())
    );
    let requests = seen(&server).await;
    let request = requests.last().expect("a request");
    assert_eq!(request.path, "/v1/chat/completions");
    assert_eq!(request.header("authorization"), Some("Bearer router-key"));
    assert_eq!(request.json()["model"], "the-model");
}

#[tokio::test]
async fn hiding_factory_ignores_a_trailing_slash() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(listed_models(&["kokoro", "gemma-3-1b-it"]))
        .mount(&server)
        .await;
    let router = format!("{}{ROUTER_PATH}", server.uri());
    for (hidden_at, asked_at) in [
        (format!("{router}/"), router.clone()),
        (router.clone(), format!("{router}/")),
    ] {
        let hiding = HidingChatModelFactory::new(Arc::new(factory()), &hidden_at, kokoro());

        let models = listed(
            hiding
                .create(&config(OpenaiCompatible, &asked_at, key()))
                .as_ref(),
        )
        .await;

        assert_eq!(
            models,
            Ok(vec!["gemma-3-1b-it".to_owned()]),
            "{hidden_at} and {asked_at}"
        );
    }
}

#[tokio::test]
async fn memory_hint_only_for_the_local_router() {
    // Review Focus 3: a local chat model too big for the GPU. The reply's error says to pick a
    // smaller one, but only from the local router: another server's memory is not ours to fix.
    for kind in ["memory", "alloc", "long_message"] {
        let name = format!("router_{kind}");
        // The router, then another server; both answer llama.cpp's 500.
        let replay = replay(&name).await;

        let (local, other) = (replay.error(0), replay.error(1));
        assert_eq!(
            (local.reason, other.reason),
            (
                ProviderErrorReason::Unavailable,
                ProviderErrorReason::Unavailable
            ),
            "{name}"
        );
        assert!(
            local.message.ends_with(&format!(" {HINT}")),
            "{name}: {local:?}"
        );
        assert_eq!(
            local.message.strip_suffix(&format!(" {HINT}")),
            Some(other.message.as_str())
        );
        assert!(!other.message.contains(HINT), "{name}: {other:?}");
        assert_outcomes(&name, &replay);
    }
}

#[tokio::test]
async fn no_memory_hint_for_other_router_errors() {
    for kind in ["401", "context", "500"] {
        let name = format!("router_other_{kind}");
        let replay = replay(&name).await;

        assert!(!replay.error(0).message.contains(HINT), "{name}");
        assert_outcomes(&name, &replay);
    }
}

#[tokio::test]
async fn no_memory_hint_without_a_local_router() {
    // Docker's factory knows no local router.
    let server = MockServer::start().await;
    let error =
        json!({"error": {"code": 500, "message": "out of device memory", "type": "server_error"}});
    Mock::given(any())
        .respond_with(ResponseTemplate::new(500).set_body_json(error))
        .mount(&server)
        .await;
    let router = format!("{}{ROUTER_PATH}", server.uri());

    let model = factory().create(&config(OpenaiCompatible, &router, key()));
    let failure = reply(model.as_ref(), conversation(), None)
        .await
        .expect_err("a 500");

    assert!(!failure.message.contains(HINT), "{failure:?}");
}

#[tokio::test]
async fn memory_hint_for_the_routers_failed_to_load() {
    // What the pinned router (b12556) really answers when a model's instance dies while it
    // loads, as a model too big for the GPU does: a 500 that names neither memory nor alloc.
    let replay = replay("router_failed_to_load").await;

    let error = replay.error(0);
    assert!(error.message.contains("failed to load"), "{error:?}");
    assert!(error.message.ends_with(&format!(" {HINT}")), "{error:?}");
    assert_outcomes("router_failed_to_load", &replay);
}

#[tokio::test]
async fn memory_hint_ignores_a_trailing_slash() {
    let server = MockServer::start().await;
    let error =
        json!({"error": {"code": 500, "message": "out of device memory", "type": "server_error"}});
    Mock::given(any())
        .respond_with(ResponseTemplate::new(500).set_body_json(error))
        .mount(&server)
        .await;
    let router = format!("{}{ROUTER_PATH}", server.uri());
    for (configured, asked) in [
        (format!("{router}/"), router.clone()),
        (router.clone(), format!("{router}/")),
    ] {
        let model = local_factory(&configured).create(&config(OpenaiCompatible, &asked, key()));

        let failure = reply(model.as_ref(), conversation(), None)
            .await
            .expect_err("a 500");

        assert!(
            failure.message.ends_with(&format!(" {HINT}")),
            "{configured}, {asked}: {failure:?}"
        );
    }
}

// ---------------------------------------------------------------- the wire: what the SDKs sent

#[tokio::test]
async fn openai_requests_are_what_the_sdk_sent() {
    for name in [
        "openai_stream",
        "gemini_stream_unlimited",
        "gemini_models",
        "openai_zero_max_tokens",
        "openai_compatible_no_key_models",
        "openai_compatible_no_key_stream",
        "openai_trailing_slash",
    ] {
        let replay = replay(name).await;

        assert_requests(name, &replay);
        assert_outcomes(name, &replay);
    }
}

#[tokio::test]
async fn anthropic_requests_are_what_the_sdk_sent() {
    for name in [
        "anthropic_stream",
        "anthropic_compatible_no_system",
        "anthropic_two_system_prompts",
        "anthropic_zero_max_tokens",
        "anthropic_models_paginated",
        "anthropic_trailing_slash",
    ] {
        let replay = replay(name).await;

        assert_requests(name, &replay);
        assert_outcomes(name, &replay);
    }
}

#[tokio::test]
async fn ollama_requests_are_what_the_python_adapter_sent() {
    for name in ["ollama_models", "ollama_cloud_v1"] {
        let replay = replay(name).await;

        assert_requests(name, &replay);
        assert_outcomes(name, &replay);
    }
}

#[tokio::test]
async fn anthropic_lists_every_page() {
    // The first page says `has_more`; the second is asked for after the first's last id.
    let replay = replay("anthropic_models_paginated").await;

    assert_eq!(
        replay.models(0),
        ["claude-haiku-5-5", "claude-opus-5-5", "claude-sonnet-5-5"]
    );
    let queries: Vec<&str> = replay.requests.iter().map(|r| r.query.as_str()).collect();
    assert_eq!(queries, ["", "after_id=claude-haiku-5-5"]);
}

#[tokio::test]
async fn system_prompts_are_joined_and_a_zero_limit_is_the_default() {
    let joined = replay("anthropic_two_system_prompts").await;
    let body = joined.requests[0].json();
    assert_eq!(
        body["system"],
        "You are an English teacher.\n\nAnswer in one sentence."
    );
    assert_eq!(roles(&body), ["user", "user"]);

    // Python's `max_tokens or DEFAULT_MAX_TOKENS`: 0 is no limit given.
    let messages = replay("anthropic_zero_max_tokens").await;
    assert_eq!(
        messages.requests[0].json()["max_tokens"],
        DEFAULT_MAX_TOKENS
    );
    // Chat Completions sends what it is given.
    let chat = replay("openai_zero_max_tokens").await;
    assert_eq!(chat.requests[0].json()["max_tokens"], 0);
}

#[tokio::test]
async fn a_trailing_slash_in_the_base_url_is_dropped() {
    // In the paths (`openai_trailing_slash`, `anthropic_trailing_slash`) and in the messages.
    let replay = replay("trailing_slash_in_messages").await;

    assert_eq!(
        replay.error(0),
        &connection_error(format!("Could not connect to {}/v1.", replay.base))
    );
    assert_eq!(
        replay.error(1),
        &connection_error(format!("Could not connect to {}.", replay.base))
    );
    assert_outcomes("trailing_slash_in_messages", &replay);
}

// ---------------------------------------------------------------- what the adapters take

#[tokio::test]
async fn openai_takes_the_text_of_every_choice_until_done() {
    // Empty and null contents, two choices in one chunk, and a chunk after `[DONE]`.
    let replay = replay("openai_reply_details").await;

    assert_eq!(replay.text(0), "ABC");
    assert_outcomes("openai_reply_details", &replay);
}

#[tokio::test]
async fn anthropic_takes_only_text_deltas() {
    // A ping, a tool's JSON, a signature, and an empty text delta among the text.
    let replay = replay("anthropic_reply_details").await;

    assert_eq!(replay.text(0), "One two");
    assert_outcomes("anthropic_reply_details", &replay);
}

// ---------------------------------------------------------------- errors

#[tokio::test]
async fn error_messages_are_the_sdks() {
    // The SDKs quote a JSON body as Python prints the parsed value (`{'error': ...}`), any other
    // body as its stripped text, and an empty one as `Error code: <status>`. Ollama's model
    // list quotes the body as it came.
    for name in [
        "openai_http_400",
        "anthropic_http_400",
        "openai_400_text",
        "openai_400_empty",
        "openai_400_json_string",
        "openai_400_json_values",
        "openai_400_long_detail",
        "anthropic_400_text",
        "ollama_tags_500_json",
    ] {
        let replay = replay(name).await;

        assert_outcomes(name, &replay);
    }
}

#[tokio::test]
async fn the_key_is_redacted_from_provider_errors() {
    for name in [
        "openai_500_key_echoed",
        "openai_400_key_echoed_as_text",
        "openai_401_key_echoed",
        "ollama_tags_500_json",
        "anthropic_mid_stream_error_with_key",
        "openai_mid_stream_error",
    ] {
        let replay = replay(name).await;

        for outcome in &replay.outcomes {
            assert!(
                !format!("{outcome:?}").contains(key()),
                "{name}: {outcome:?}"
            );
        }
        assert_outcomes(name, &replay);
    }
}

#[test]
fn provider_errors_are_the_python_ones() {
    let detail = "  the detail \n";
    let cases = [
        (
            401,
            ProviderErrorReason::Auth,
            "The provider rejected the API key (HTTP 401).",
        ),
        (
            403,
            ProviderErrorReason::Auth,
            "The provider rejected the API key (HTTP 403).",
        ),
        (
            404,
            ProviderErrorReason::NotFound,
            "Not found (HTTP 404): check the base URL and the model name.",
        ),
        (
            429,
            ProviderErrorReason::RateLimited,
            "Rate limit or quota reached (HTTP 429). Try again later.",
        ),
        (
            400,
            ProviderErrorReason::BadRequest,
            "The provider refused the request: the detail",
        ),
        (
            422,
            ProviderErrorReason::BadRequest,
            "The provider refused the request: the detail",
        ),
        // An Anthropic `error` event comes in a 200.
        (
            200,
            ProviderErrorReason::BadRequest,
            "The provider refused the request: the detail",
        ),
        (
            500,
            ProviderErrorReason::Unavailable,
            "The provider failed (HTTP 500): the detail",
        ),
        (
            529,
            ProviderErrorReason::Unavailable,
            "The provider failed (HTTP 529): the detail",
        ),
    ];
    for (status, reason, text) in cases {
        assert_eq!(
            from_status(status, detail, None),
            ProviderError {
                reason,
                message: text.to_owned()
            },
            "{status}"
        );
    }
    assert_eq!(
        connection_failed("http://localhost:8080/v1"),
        connection_error("Could not connect to http://localhost:8080/v1.".to_owned())
    );
    assert_eq!(
        timed_out("http://localhost:8080/v1"),
        connection_error("http://localhost:8080/v1 did not answer in time.".to_owned())
    );
    assert_eq!((MAX_DETAIL_CHARS, MIN_REDACTED_CHARS), (300, 8));
}

#[test]
fn redact_leaves_placeholders_alone() {
    let secret = key();
    let text = format!("{secret} and {secret} again");
    assert_eq!(redact(&text, Some(secret)), "[API key] and [API key] again");
    assert_eq!(redact(&text, None), text);
    // `none` and other short "keys" are placeholders: replacing them would mangle the message.
    assert_eq!(redact("none of it", Some(NO_KEY)), "none of it");
    assert_eq!(
        redact("abcdefg in abcdefg", Some("abcdefg")),
        "abcdefg in abcdefg"
    );
    assert_eq!(
        redact("abcdefgh in abcdefgh", Some("abcdefgh")),
        "[API key] in [API key]"
    );
    assert_eq!(redact("", Some("")), "");
}

#[test]
fn the_detail_is_redacted_stripped_then_cut_at_300_characters() {
    let secret = key();
    // Redacted first: the key never shows, even cut in two at the end.
    let padding = "é".repeat(MAX_DETAIL_CHARS - 4);
    let detail = format!("  {padding}{secret}");
    let error = from_status(400, &detail, Some(secret));
    let quoted = error
        .message
        .strip_prefix("The provider refused the request: ")
        .expect("the prefix");
    assert_eq!(
        quoted.chars().count(),
        MAX_DETAIL_CHARS,
        "characters, not bytes"
    );
    assert_eq!(quoted, format!("{padding}[API"));
    assert!(!error.message.contains(&secret[..4]));

    // Stripped before it is cut: leading blanks do not use up the 300.
    let detail = format!("{}{}", " ".repeat(10), "x".repeat(400));
    let error = from_status(503, &detail, None);
    assert_eq!(
        error.message,
        format!(
            "The provider failed (HTTP 503): {}",
            "x".repeat(MAX_DETAIL_CHARS)
        )
    );
}

#[tokio::test]
async fn a_mid_stream_error_is_a_provider_error() {
    // Chat Completions' `data: {"error": ...}` after a chunk; the Messages API's `event: error`,
    // as JSON and as text. What came before the error is kept; nothing after it.
    for name in [
        "openai_mid_stream_error",
        "anthropic_mid_stream_error",
        "anthropic_mid_stream_error_text",
    ] {
        let replay = replay(name).await;

        match &replay.outcomes[0] {
            Outcome::Streamed {
                chunks,
                error: Some(_),
            } => assert_eq!(chunks.concat(), "Hel", "{name}"),
            other => panic!("{name}: {other:?}"),
        }
        assert_outcomes(name, &replay);
    }
}

#[tokio::test]
async fn a_200_that_is_not_an_event_stream_streams_nothing() {
    // The SDKs read any body as events: JSON or HTML has none, so the reply is empty.
    for name in [
        "openai_200_not_an_event_stream",
        "anthropic_200_not_an_event_stream",
    ] {
        let replay = replay(name).await;

        assert_outcomes(name, &replay);
    }
}

#[tokio::test]
async fn a_dropped_connection_after_the_first_chunk_is_a_provider_error() {
    let chat = replay("openai_dropped_after_first_chunk").await;
    assert_outcomes("openai_dropped_after_first_chunk", &chat);

    // Python let httpx2's `RemoteProtocolError` escape the Anthropic adapter (the golden says
    // so); here it is the connection error of the other paths.
    let messages = replay("anthropic_dropped_after_first_chunk").await;
    assert_eq!(
        scenario("anthropic_dropped_after_first_chunk").outcomes[0]["escaped"],
        "RemoteProtocolError"
    );
    match &messages.outcomes[0] {
        Outcome::Streamed {
            chunks,
            error: Some(error),
        } => {
            assert_eq!(chunks.concat(), "Hel");
            let expected = connection_error(format!("Could not connect to {}.", messages.base));
            assert_eq!(error, &expected);
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn no_answer_in_time_is_a_timeout() {
    // The answer comes a second late, to a client that waits 0.3 s.
    for name in ["openai_stream_times_out", "anthropic_models_time_out"] {
        let replay = replay(name).await;

        assert_outcomes(name, &replay);
    }
}

#[tokio::test]
async fn a_stream_that_stalls_times_out() {
    let chat = replay("openai_mid_stream_stall").await;
    assert_outcomes("openai_mid_stream_stall", &chat);

    // Python let httpx2's `ReadTimeout` escape the Anthropic adapter; here it is the timeout of
    // the other paths.
    let messages = replay("anthropic_mid_stream_stall").await;
    assert_eq!(
        scenario("anthropic_mid_stream_stall").outcomes[0]["escaped"],
        "ReadTimeout"
    );
    match &messages.outcomes[0] {
        Outcome::Streamed {
            chunks,
            error: Some(error),
        } => {
            assert_eq!(chunks.concat(), "Hel");
            let expected = connection_error(format!("{} did not answer in time.", messages.base));
            assert_eq!(error, &expected);
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_slow_stream_is_no_timeout_while_chunks_keep_coming() {
    // The timeout is between two reads, not for the whole reply: a long answer streams on.
    let chunks: Vec<String> = ["Once", " upon", " a", " time", " there", " was"]
        .iter()
        .map(|word| {
            let chunk = json!({"choices": [{"index": 0, "delta": {"content": word}}]});
            format!("data: {chunk}\n\n")
        })
        .chain(["data: [DONE]\n\n".to_owned()])
        .collect();
    let server = RawServer::start(vec![Raw::Trickle(chunks, Duration::from_millis(150))]);
    let base = format!("{}/v1", server.base);
    let factory = HttpChatModelFactory::new(client_with(false, Duration::from_millis(400)), None);

    let started = Instant::now();
    let text = reply(
        factory.create(&config(Openai, &base, key())).as_ref(),
        conversation(),
        None,
    )
    .await;

    assert_eq!(text, Ok("Once upon a time there was".to_owned()));
    assert!(
        started.elapsed() > Duration::from_millis(900),
        "the reply took longer than a timeout"
    );
}

// ---------------------------------------------------------------- retries

/// Replays retry scenarios: as many requests as Python's production factory sent, and the same
/// outcome.
async fn assert_attempts(names: &[&str]) {
    for &name in names {
        let recorded = scenario(name);
        assert_eq!(
            recorded.retries, 1,
            "{name} was recorded with production's retry"
        );
        let replay = replay(name).await;

        assert_eq!(
            replay.requests.len(),
            recorded.attempts,
            "{name}: the attempts"
        );
        assert_outcomes(name, &replay);
    }
}

#[tokio::test]
async fn retry_once_then_fail() {
    assert_attempts(&[
        "retry_openai_408",
        "retry_openai_409",
        "retry_openai_429",
        "retry_openai_500",
        "retry_openai_503",
        "retry_openai_closed_without_answer",
        "retry_openai_times_out",
        "retry_anthropic_529",
        "retry_anthropic_models_529",
        "retry_anthropic_closed_without_answer",
    ])
    .await;
}

#[tokio::test]
async fn a_retry_can_succeed() {
    assert_attempts(&[
        "retry_openai_503_then_200",
        "retry_openai_models_503_then_200",
        "retry_anthropic_529_then_200",
    ])
    .await;
}

#[tokio::test]
async fn no_retry_for_other_statuses() {
    assert_attempts(&["retry_openai_400", "retry_openai_404"]).await;
}

#[tokio::test]
async fn x_should_retry_is_obeyed() {
    assert_attempts(&[
        "retry_openai_400_should_retry_true",
        "retry_openai_503_should_retry_false",
        "retry_anthropic_400_should_retry_true",
        "retry_anthropic_529_should_retry_false",
    ])
    .await;
}

/// One server answering every request with `answer` plus `x-should-retry: true`; what the call
/// gave and how many requests the server got.
async fn with_should_retry_true<T>(
    answer: ResponseTemplate,
    provider: impl FnOnce(&MockServer) -> ProviderConfig,
    call: impl AsyncFnOnce(&dyn ChatModel) -> T,
) -> (T, usize) {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(answer.insert_header("x-should-retry", "true"))
        .mount(&server)
        .await;
    let model = factory().create(&provider(&server));
    let outcome = call(model.as_ref()).await;
    (outcome, seen(&server).await.len())
}

/// The Messages API's model list: one page.
fn anthropic_models_page(ids: &[&str]) -> ResponseTemplate {
    let data: Vec<Value> = ids
        .iter()
        .map(|id| {
            json!({"id": id, "type": "model", "display_name": id,
                   "created_at": "2026-01-01T00:00:00Z"})
        })
        .collect();
    ResponseTemplate::new(200).set_body_json(json!({
        "data": data, "has_more": false, "first_id": ids[0], "last_id": ids[ids.len() - 1],
    }))
}

#[tokio::test]
async fn a_2xx_saying_x_should_retry_is_used_without_a_retry_openai() {
    // The SDKs read `x-should-retry` only for an answer `raise_for_status` refused (4xx, 5xx):
    // a 2xx is the answer, whatever the header says.
    let openai = |server: &MockServer| config(Openai, &format!("{}/v1", server.uri()), key());

    let (streamed, streams) = with_should_retry_true(
        canned("openai_compatible_no_key_stream", 0),
        openai,
        async |model: &dyn ChatModel| reply(model, conversation(), None).await,
    )
    .await;
    let (models, lists) = with_should_retry_true(
        listed_models(&["b-model", "a-model"]),
        openai,
        async |model: &dyn ChatModel| listed(model).await,
    )
    .await;

    assert_eq!(
        [(streamed.map(|text| vec![text]), streams), (models, lists)],
        [
            (Ok(vec!["Hi".to_owned()]), 1),
            (Ok(vec!["a-model".to_owned(), "b-model".to_owned()]), 1),
        ],
        "the chat stream, then the model list"
    );
}

#[tokio::test]
async fn a_2xx_saying_x_should_retry_is_used_without_a_retry_anthropic() {
    let anthropic = |server: &MockServer| config(Anthropic, &server.uri(), key());

    let (streamed, streams) = with_should_retry_true(
        canned("anthropic_stream", 0),
        anthropic,
        async |model: &dyn ChatModel| reply(model, conversation(), None).await,
    )
    .await;
    let (models, lists) = with_should_retry_true(
        anthropic_models_page(&["claude-sonnet-5-5", "claude-haiku-5-5"]),
        anthropic,
        async |model: &dyn ChatModel| listed(model).await,
    )
    .await;

    assert_eq!(
        [(streamed.map(|text| vec![text]), streams), (models, lists)],
        [
            (Ok(vec!["Glad to hear it.".to_owned()]), 1),
            (
                Ok(vec![
                    "claude-haiku-5-5".to_owned(),
                    "claude-sonnet-5-5".to_owned()
                ]),
                1
            ),
        ],
        "the chat stream, then the model list"
    );
}

#[tokio::test]
async fn no_retry_after_the_first_byte() {
    // The stream broke after it started: the text may be half sent, so it is not asked again.
    assert_attempts(&[
        "retry_openai_not_after_the_first_byte",
        "retry_openai_not_after_a_stall",
    ])
    .await;
}

#[tokio::test]
async fn the_ollama_model_list_is_asked_once() {
    // Python asked `/api/tags` with plain httpx2, without the SDKs' retry.
    assert_attempts(&[
        "retry_ollama_tags_503",
        "retry_ollama_tags_closed_without_answer",
    ])
    .await;
}

#[derive(Clone, Copy, Debug)]
enum Protocol {
    ChatCompletions,
    Messages,
}

/// How long a stream took whose first answer was a 503 with `headers`, then the reply.
async fn time_a_retry(protocol: Protocol, headers: &[(&str, &str)]) -> Duration {
    let (ok, text) = match protocol {
        Protocol::ChatCompletions => ("openai_compatible_no_key_stream", "Hi"),
        Protocol::Messages => ("anthropic_stream", "Glad to hear it."),
    };
    let server = MockServer::start().await;
    let busy = json!({"error": {"message": "busy", "type": "server_error"}});
    let mut first = ResponseTemplate::new(503).set_body_json(busy);
    for &(name, value) in headers {
        first = first.insert_header(name, value);
    }
    Mock::given(any())
        .respond_with(first)
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(any())
        .respond_with(canned(ok, 0))
        .mount(&server)
        .await;
    let provider = match protocol {
        Protocol::ChatCompletions => config(Openai, &format!("{}/v1", server.uri()), key()),
        Protocol::Messages => config(Anthropic, &server.uri(), key()),
    };
    let model = factory().create(&provider);

    let started = Instant::now();
    let answer = reply(model.as_ref(), conversation(), None).await;
    let waited = started.elapsed();

    assert_eq!(answer, Ok(text.to_owned()), "{protocol:?}, {headers:?}");
    assert_eq!(
        seen(&server).await.len(),
        2,
        "{protocol:?}, {headers:?}: one retry"
    );
    waited
}

fn assert_waited(waited: Duration, at_least: Duration, below: Duration, what: &str) {
    assert!(
        waited >= at_least && waited < below,
        "{what}: waited {waited:?}, not in [{at_least:?}, {below:?})"
    );
}

#[tokio::test]
async fn retry_after_is_honoured() {
    let second = Duration::from_secs(1);
    let (chat, messages) = tokio::join!(
        time_a_retry(Protocol::ChatCompletions, &[("retry-after", "1")]),
        time_a_retry(Protocol::Messages, &[("retry-after", "1")]),
    );
    assert_waited(chat, second, Duration::from_millis(2500), "retry-after: 1");
    assert_waited(
        messages,
        second,
        Duration::from_millis(2500),
        "retry-after: 1",
    );

    // Seconds may be a fraction, as the SDKs read them.
    let fraction = time_a_retry(Protocol::ChatCompletions, &[("retry-after", "1.5")]).await;
    assert_waited(
        fraction,
        Duration::from_millis(1500),
        Duration::from_secs(3),
        "1.5 s",
    );
}

#[tokio::test]
async fn retry_after_ms_comes_first() {
    let (alone, both) = tokio::join!(
        time_a_retry(Protocol::ChatCompletions, &[("retry-after-ms", "800")]),
        time_a_retry(
            Protocol::Messages,
            &[("retry-after-ms", "800"), ("retry-after", "3")]
        ),
    );
    assert_waited(
        alone,
        Duration::from_millis(800),
        Duration::from_millis(2300),
        "800 ms",
    );
    assert_waited(
        both,
        Duration::from_millis(800),
        Duration::from_millis(2300),
        "800 ms, not 3 s",
    );
}

#[tokio::test]
async fn without_retry_after_the_wait_is_half_a_second_less_jitter() {
    // 0.5 s times a jitter in [0.75, 1]; a `retry-after` of 0 or one that is no number counts
    // for nothing.
    let at_least = Duration::from_millis(370);
    let below = Duration::from_millis(1500);
    let (none, zero, negative, words) = tokio::join!(
        time_a_retry(Protocol::ChatCompletions, &[]),
        time_a_retry(Protocol::Messages, &[("retry-after", "0")]),
        time_a_retry(Protocol::ChatCompletions, &[("retry-after", "-1")]),
        time_a_retry(Protocol::Messages, &[("retry-after", "soon")]),
    );
    assert_waited(none, at_least, below, "no retry-after");
    assert_waited(zero, at_least, below, "retry-after: 0");
    assert_waited(negative, at_least, below, "retry-after: -1");
    assert_waited(words, at_least, below, "retry-after: soon");
}

// ---------------------------------------------------------------- keys and the environment

const CHILD: &str = "VT_CHAT_ADAPTERS_CHILD";
/// What the environment's provider variables hold in the child: never sent.
const ENV_KEY: &str = concat!("env", "-key-", "0000-1111");
const PROXY_VARIABLES: [&str; 8] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
];

/// A child's threads' stacks, as `RUST_MIN_STACK` sets them, smaller than the 2 MiB that tokio's
/// workers and libtest's threads have. Windows' debug legs (measured by `llvm-cov`) overflowed
/// 2 MiB reading 1000 levels where Linux fit in 2 MiB but not in 1: what is read must not take
/// the stack per level. Off Windows, a quarter of a mebibyte: 1000 levels must fit beside what
/// the rest of a test takes (about 160 KiB in a debug build on Linux). On Windows, whose debug
/// frames are bigger, half the default: the rest must fit there too.
const SMALL_STACK: (&str, &str) = (
    "RUST_MIN_STACK",
    if cfg!(windows) { "1048576" } else { "262144" },
);

fn is_child() -> bool {
    std::env::var_os(CHILD).is_some()
}

/// Runs the ignored test `test` of this binary in a child process with `variables` set (and no
/// proxy variables but these). It must run and pass.
fn in_child(test: &str, variables: &[(&str, &str)]) {
    let mut command = Command::new(std::env::current_exe().expect("the test binary"));
    command.args([test, "--exact", "--ignored", "--test-threads=1"]);
    // The child's stacks are the default ones, whatever this process was given, unless
    // `variables` set them ([`SMALL_STACK`]).
    command.env_remove("RUST_MIN_STACK");
    for name in PROXY_VARIABLES {
        command.env_remove(name);
    }
    command.env(CHILD, "1").envs(variables.iter().copied());

    let output = command.output().expect("the test binary runs");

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
fn no_key_sends_none_never_an_environment_key() {
    let elsewhere = refused_base();
    in_child(
        "child_no_key_sends_none",
        &[
            ("OPENAI_API_KEY", ENV_KEY),
            ("OPENAI_ORG_ID", ENV_KEY),
            ("OPENAI_PROJECT_ID", ENV_KEY),
            ("OPENAI_BASE_URL", elsewhere.as_str()),
            ("ANTHROPIC_API_KEY", ENV_KEY),
            ("ANTHROPIC_AUTH_TOKEN", ENV_KEY),
            ("ANTHROPIC_BASE_URL", elsewhere.as_str()),
            ("OLLAMA_API_KEY", ENV_KEY),
        ],
    );
}

#[tokio::test]
#[ignore = "run by no_key_sends_none_never_an_environment_key, in a child process"]
async fn child_no_key_sends_none() {
    if !is_child() {
        return;
    }
    assert_eq!(std::env::var("ANTHROPIC_API_KEY").as_deref(), Ok(ENV_KEY));
    let server = MockServer::start().await;
    for (verb, at, answer) in [
        (
            "POST",
            "/openai/v1/chat/completions",
            canned("openai_compatible_no_key_stream", 0),
        ),
        (
            "GET",
            "/openai/v1/models",
            canned("openai_compatible_no_key_models", 0),
        ),
        (
            "POST",
            "/anthropic/v1/messages",
            canned("anthropic_stream", 0),
        ),
        (
            "GET",
            "/anthropic/v1/models",
            canned("anthropic_trailing_slash", 1),
        ),
        ("GET", "/ollama/api/tags", canned("ollama_models", 0)),
        (
            "POST",
            "/ollama/v1/chat/completions",
            canned("openai_compatible_no_key_stream", 0),
        ),
    ] {
        Mock::given(method(verb))
            .and(path(at))
            .respond_with(answer)
            .mount(&server)
            .await;
    }
    let uri = server.uri();
    for (kind, base_url) in [
        (OpenaiCompatible, format!("{uri}/openai/v1")),
        (AnthropicCompatible, format!("{uri}/anthropic")),
        (Ollama, format!("{uri}/ollama")),
    ] {
        let model = factory().create(&config(kind, &base_url, ""));
        assert!(listed(model.as_ref()).await.is_ok(), "{kind:?}");
        assert!(
            reply(model.as_ref(), conversation(), None).await.is_ok(),
            "{kind:?}"
        );
    }

    let requests = seen(&server).await;
    assert_eq!(requests.len(), 6);
    for request in &requests {
        for (header, value) in &request.headers {
            assert!(
                !value.contains(ENV_KEY),
                "{} sent {header}: {value}",
                request.path
            );
        }
        assert_eq!(request.header("openai-organization"), None);
        assert_eq!(request.header("openai-project"), None);
        if request.path.starts_with("/anthropic") {
            assert_eq!(
                request.header("x-api-key"),
                Some(NO_KEY),
                "{}",
                request.path
            );
            assert_eq!(request.header("authorization"), None, "{}", request.path);
        } else {
            let bearer = format!("Bearer {NO_KEY}");
            assert_eq!(
                request.header("authorization"),
                Some(bearer.as_str()),
                "{}",
                request.path
            );
        }
    }
}

// ---------------------------------------------------------------- the HTTP client

#[test]
fn the_local_router_goes_without_the_proxy() {
    // A proxy that is not there: whatever goes through it fails.
    let proxy = refused_base();
    in_child(
        "child_the_local_router_goes_without_the_proxy",
        &[
            ("HTTP_PROXY", proxy.as_str()),
            ("http_proxy", proxy.as_str()),
            ("ALL_PROXY", proxy.as_str()),
            ("all_proxy", proxy.as_str()),
        ],
    );
}

#[tokio::test]
#[ignore = "run by the_local_router_goes_without_the_proxy, in a child process"]
async fn child_the_local_router_goes_without_the_proxy() {
    if !is_child() {
        return;
    }
    assert!(std::env::var_os("HTTP_PROXY").is_some());
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(listed_models(&["gemma-3-1b-it"]))
        .mount(&server)
        .await;
    let router = format!("{}{ROUTER_PATH}", server.uri());
    let elsewhere = format!("{}{ELSEWHERE_PATH}", server.uri());
    let factory = HttpChatModelFactory::new(client(true), Some((router.clone(), client(false))));

    let local = listed(
        factory
            .create(&config(OpenaiCompatible, &router, key()))
            .as_ref(),
    )
    .await;
    let proxied = listed(
        factory
            .create(&config(OpenaiCompatible, &elsewhere, key()))
            .as_ref(),
    )
    .await;

    assert_eq!(local, Ok(vec!["gemma-3-1b-it".to_owned()]));
    assert_eq!(
        proxied,
        Err(connection_error(format!(
            "Could not connect to {elsewhere}."
        )))
    );
    assert_eq!(
        seen(&server).await.len(),
        1,
        "only the router's request came straight"
    );
}

#[tokio::test]
async fn the_local_router_uses_the_local_client() {
    // The shared client gives up before the answer comes; the router's own client waits.
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(listed_models(&["gemma-3-1b-it"]).set_delay(Duration::from_millis(800)))
        .mount(&server)
        .await;
    let router = format!("{}{ROUTER_PATH}", server.uri());
    let elsewhere = format!("{}{ELSEWHERE_PATH}", server.uri());
    let factory = HttpChatModelFactory::new(
        client_with(false, IMPATIENT),
        Some((router.clone(), client_with(false, PATIENT))),
    );

    for base_url in [router.clone(), format!("{router}/")] {
        let models = listed(
            factory
                .create(&config(OpenaiCompatible, &base_url, key()))
                .as_ref(),
        )
        .await;
        assert_eq!(models, Ok(vec!["gemma-3-1b-it".to_owned()]), "{base_url}");
    }
    let other = listed(
        factory
            .create(&config(OpenaiCompatible, &elsewhere, key()))
            .as_ref(),
    )
    .await;
    assert_eq!(
        other,
        Err(connection_error(format!(
            "{elsewhere} did not answer in time."
        )))
    );
}

#[tokio::test]
async fn the_client_says_it_is_voice_tutor() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(listed_models(&["m"]))
        .mount(&server)
        .await;
    let factory = HttpChatModelFactory::new(client(false), None);

    let base_url = format!("{}/v1", server.uri());
    let models = listed(
        factory
            .create(&config(OpenaiCompatible, &base_url, ""))
            .as_ref(),
    )
    .await;

    assert_eq!(models, Ok(vec!["m".to_owned()]));
    assert_eq!(
        seen(&server).await[0].header("user-agent"),
        Some(user_agent().as_str())
    );
    assert_eq!(user_agent(), "voice-tutor/0.2.0");
    assert_eq!(TIMEOUT, Duration::from_secs(30));
}

#[tokio::test]
async fn the_adapters_work_without_the_factory() {
    let server = MockServer::start().await;
    for (verb, at, answer) in [
        ("POST", "/v1/messages", canned("anthropic_stream", 0)),
        (
            "POST",
            "/v1/chat/completions",
            canned("openai_compatible_no_key_stream", 0),
        ),
        ("GET", "/api/tags", canned("ollama_models", 0)),
        (
            "POST",
            "/router/v1/chat/completions",
            canned("router_memory", 0),
        ),
    ] {
        Mock::given(method(verb))
            .and(path(at))
            .respond_with(answer)
            .mount(&server)
            .await;
    }
    let http = client_with(false, PATIENT);
    let uri = server.uri();

    let anthropic = AnthropicChatModel::new(http.clone(), &uri, key(), MODEL);
    let text = reply(&anthropic, vec![message(Role::User, "Hi")], None).await;
    assert_eq!(text, Ok("Glad to hear it.".to_owned()));
    let requests = seen(&server).await;
    let request = requests.last().expect("a request");
    assert_eq!(request.header("anthropic-version"), Some(ANTHROPIC_VERSION));
    assert_eq!(request.json()["max_tokens"], DEFAULT_MAX_TOKENS);

    let openai = OpenAiChatModel::new(http.clone(), &format!("{uri}/v1"), key(), MODEL, false);
    assert_eq!(
        reply(&openai, conversation(), Some(10)).await,
        Ok("Hi".to_owned())
    );

    let ollama = OllamaChatModel::new(http.clone(), &uri, NO_KEY, MODEL);
    let models = listed(&ollama).await;
    assert_eq!(
        models,
        Ok(vec!["gemma4:31b".to_owned(), "gpt-oss:120b".to_owned()])
    );
    assert_eq!(
        reply(&ollama, conversation(), None).await,
        Ok("Hi".to_owned())
    );
    assert_eq!(
        seen(&server).await.last().expect("a request").path,
        "/v1/chat/completions"
    );

    let router = OpenAiChatModel::new(http, &format!("{uri}/router/v1"), key(), MODEL, true);
    let failure = reply(&router, conversation(), None)
        .await
        .expect_err("a 500");
    assert!(
        failure.message.ends_with(&format!(" {MEMORY_HINT}")),
        "{failure:?}"
    );
    assert_eq!(MEMORY_HINT, HINT);
}

// ---------------------------------------------------------------- server-sent events

fn sse_case(name: &str) -> &'static SseCase {
    golden()
        .sse
        .iter()
        .find(|case| case.name == name)
        .unwrap_or_else(|| panic!("chat_adapters.json has no SSE case {name}"))
}

async fn parse(chunks: Vec<reqwest::Result<Bytes>>) -> Vec<Result<SseEvent, ProviderError>> {
    let body = futures::stream::iter(chunks);
    tokio::time::timeout(CALL_LIMIT, sse_events(body, SSE_BASE.to_owned()).collect())
        .await
        .expect("the events end with the body")
}

/// The events both SDKs read from the recorded chunks.
async fn assert_sse(names: &[&str]) {
    for &name in names {
        let case = sse_case(name);
        let chunks = case
            .chunks
            .iter()
            .map(|chunk| {
                Ok(match chunk {
                    ChunkSpec::Text(text) => Bytes::from(text.clone()),
                    ChunkSpec::Bytes(bytes) => Bytes::from(bytes.clone()),
                })
            })
            .collect();
        let expected: Vec<Result<SseEvent, ProviderError>> = case
            .events
            .iter()
            .map(|event| {
                Ok(SseEvent {
                    event: event.event.clone(),
                    data: event.data.clone(),
                })
            })
            .collect();

        assert_eq!(
            parse(chunks).await,
            expected,
            "{name} ({})",
            recorded_from()
        );
    }
}

#[tokio::test]
async fn sse_line_ends_lf_crlf_and_cr() {
    assert_sse(&[
        "lf",
        "crlf",
        "cr",
        "crlf_split_across_chunks",
        "crlf_blank_line_split",
    ])
    .await;
}

#[tokio::test]
async fn sse_a_data_field_split_across_network_chunks() {
    assert_sse(&[
        "data_split_across_chunks",
        "blank_line_split_across_chunks",
        "utf8_split_across_chunks",
        "one_byte_at_a_time",
    ])
    .await;
}

#[tokio::test]
async fn sse_multi_line_data_is_joined_with_newlines() {
    assert_sse(&[
        "multi_line_data",
        "field_without_colon",
        "one_space_dropped",
        "colon_in_value",
    ])
    .await;
}

#[tokio::test]
async fn sse_comments_and_other_fields_are_ignored() {
    assert_sse(&["comments", "unknown_fields"]).await;
}

#[tokio::test]
async fn sse_an_event_without_a_blank_line_at_the_end_is_dropped() {
    // Both SDKs drop it, as the WHATWG rules say: an event ends with a blank line.
    assert_sse(&["no_blank_line_at_eof", "no_line_end_at_eof"]).await;
}

#[tokio::test]
async fn sse_event_names() {
    assert_sse(&[
        "event_and_data",
        "event_does_not_carry_over",
        "many_events_one_chunk",
        "done",
    ])
    .await;
}

#[tokio::test]
async fn sse_bodies_without_events() {
    assert_sse(&["empty_body", "only_blank_lines"]).await;
}

#[tokio::test]
async fn sse_every_recorded_case() {
    let names: Vec<&str> = golden().sse.iter().map(|case| case.name.as_str()).collect();
    assert_sse(&names).await;
}

#[tokio::test]
async fn sse_a_body_that_breaks_off_is_a_connection_error() {
    // A real transport error: the connection to a port where nothing listens.
    let broken = client_with(false, PATIENT)
        .get(refused_base())
        .send()
        .await
        .expect_err("nothing listens");

    let events = parse(vec![
        Ok(Bytes::from_static(b"data: a\n\n")),
        Ok(Bytes::from_static(b"data: b")),
        Err(broken),
    ])
    .await;

    assert_eq!(
        events,
        vec![
            Ok(SseEvent {
                event: None,
                data: "a".to_owned()
            }),
            Err(connection_error(format!(
                "Could not connect to {SSE_BASE}."
            ))),
        ]
    );
}

// ---------------------------------------------------------------- details pinned by the audit

/// The base URL a scenario's call was made to.
fn call_base(name: &str, replay: &Replay, call: usize) -> String {
    format!("{}{}", replay.base, scenario(name).calls[call].base)
}

/// The golden's scenarios whose names `pick` keeps.
fn scenarios_named(pick: impl Fn(&str) -> bool) -> Vec<&'static str> {
    golden()
        .scenarios
        .keys()
        .map(String::as_str)
        .filter(|name| pick(name))
        .collect()
}

/// Replays every scenario and asserts all their outcomes, listing every difference at once.
async fn assert_all_outcomes(names: &[&str]) {
    let mut problems = Vec::new();
    for &name in names {
        let replay = replay(name).await;
        problems.extend(outcome_problems(name, &replay));
    }
    assert!(
        problems.is_empty(),
        "{} ({}):\n{}",
        problems.len(),
        recorded_from(),
        problems.join("\n")
    );
}

#[tokio::test]
async fn python_prints_the_error_body() {
    // The SDKs' message is Python's `str()` of the parsed body: floats as `repr` writes them,
    // unbounded integers, `inf` and `nan` (Python's `json` reads them), the quote it picks, its
    // escapes for what does not print (lone surrogates, non-characters and unassigned code
    // points included). Every `repr_*` and `text_*` scenario.
    let names = scenarios_named(|name| name.starts_with("repr_") || name.starts_with("text_"));
    assert!(names.len() > 30, "the golden has its repr cases");
    assert_all_outcomes(&names).await;
}

#[test]
fn lists_and_dicts_print_in_order_as_python_prints_them() {
    // The printer keeps what is left to print on a stack of its own: items and entries come out
    // first to last, each dict's key before its value, with Python's separators, however the
    // lists and dicts nest. The first text is Python 3.14's `repr()`; each level around it is
    // `{'k': [inner, inner], 'z': 0}`.
    use vt_contracts::python::{PyValue, points, repr};
    let int = |digits: &str| PyValue::Int(digits.to_owned());
    let dict = |entries: Vec<(&str, PyValue)>| {
        PyValue::Dict(
            entries
                .into_iter()
                .map(|(key, value)| (points(key), value))
                .collect(),
        )
    };
    let mut value = dict(vec![
        (
            "a",
            PyValue::List(vec![
                int("1"),
                PyValue::List(vec![int("2"), int("3")]),
                dict(vec![
                    ("b", PyValue::text("x")),
                    ("c", PyValue::List(vec![PyValue::None, PyValue::Bool(true)])),
                ]),
            ]),
        ),
        ("d", dict(vec![])),
        (
            "e",
            PyValue::List(vec![
                PyValue::List(vec![]),
                PyValue::List(vec![PyValue::List(vec![])]),
                dict(vec![(
                    "f",
                    dict(vec![
                        ("g", PyValue::Float(1.5)),
                        ("h", PyValue::Bool(false)),
                    ]),
                )]),
            ]),
        ),
        ("i", PyValue::text("it's")),
    ]);
    let mut expected = concat!(
        "{'a': [1, [2, 3], {'b': 'x', 'c': [None, True]}], 'd': {}, ",
        "'e': [[], [[]], {'f': {'g': 1.5, 'h': False}}], 'i': \"it's\"}"
    )
    .to_owned();
    assert_eq!(repr(&value), expected);

    for _ in 0..3 {
        let inner = value.clone();
        value = dict(vec![
            ("k", PyValue::List(vec![inner, value])),
            ("z", int("0")),
        ]);
        expected = format!("{{'k': [{expected}, {expected}], 'z': 0}}");
        assert_eq!(repr(&value), expected);
    }
}

#[tokio::test]
async fn unassigned_code_points_are_escaped_as_python_escapes_them() {
    // Milestone 1 ruled that the Rust api printed them raw, having no Unicode tables; the
    // printer now has Python's (Unicode 16), and the ruling is gone. U+0378 and U+E0000 sit
    // beside the non-characters U+FDD0, U+FFFF and U+10FFFF in one body, all escaped.
    let recorded = &scenario("repr_unassigned").outcomes[0]["error"]["message"];
    let message = recorded.as_str().expect("a message");
    for escape in [
        "\\u0378",
        "\\ufdd0",
        "\\uffff",
        "\\U000e0000",
        "\\U0010ffff",
    ] {
        assert!(message.contains(escape), "{escape} in {message}");
    }

    assert_all_outcomes(&["repr_unassigned"]).await;
}

#[tokio::test]
async fn python_json_reads_bodies_as_json_loads() {
    // What `json.loads` reads and what it refuses (then the SDKs quote the stripped text):
    // numbers, escapes and surrogates, raw characters in strings, whitespace between tokens,
    // commas, extra data, a byte order mark, keys, and Python's 4300-digit limit on integers.
    // The deep ones run in a child process (`deeply_nested_bodies_do_not_crash`).
    let names = scenarios_named(|name| name.starts_with("json_") && !name.ends_with("_deep"));
    assert!(names.len() > 40, "the golden has its JSON cases");
    assert_all_outcomes(&names).await;
}

#[test]
fn nested_bodies_are_read_as_python_reads_them() {
    // 1000 levels of lists and of dicts: Python's `json` reads them, and the SDKs print them.
    in_child("child_nested_bodies", &[]);
}

#[test]
fn nested_bodies_fit_in_a_small_stack() {
    // The same 1000 levels, read and printed on a small stack (256 KiB off Windows): the reader,
    // the printer and what drops the values must not take the stack per level.
    in_child("child_nested_bodies", &[SMALL_STACK]);
}

#[tokio::test]
#[ignore = "run by nested_bodies_are_read_as_python_reads_them and \
            nested_bodies_fit_in_a_small_stack, in a child process"]
async fn child_nested_bodies() {
    if !is_child() {
        return;
    }
    assert_all_outcomes(&["json_arrays_1000_deep", "json_objects_1000_deep"]).await;
}

#[test]
fn deeply_nested_bodies_do_not_crash() {
    // 100 000 levels, closed or not, in an error body and in an Anthropic `error` event: Python's
    // `json` raised `RecursionError`, and the SDKs quoted the text. On the 2 MiB stack tokio's
    // workers have, the reader must not overflow: that would take the api down.
    in_child("child_deeply_nested_bodies", &[]);
}

#[test]
fn deeply_nested_bodies_fit_in_a_small_stack() {
    // The same 100 000 levels on a small stack: the reader goes 1000 levels down before it gives
    // up, and that must not take the stack per level either.
    in_child("child_deeply_nested_bodies", &[SMALL_STACK]);
}

#[tokio::test]
#[ignore = "run by deeply_nested_bodies_do_not_crash and \
            deeply_nested_bodies_fit_in_a_small_stack, in a child process"]
async fn child_deeply_nested_bodies() {
    if !is_child() {
        return;
    }
    let names = scenarios_named(|name| name.starts_with("deep_"));
    assert_eq!(names.len(), 4, "{names:?}");
    assert_all_outcomes(&names).await;
}

#[tokio::test]
async fn a_key_that_cannot_be_sent_is_a_connection_error() {
    // A line break in the key: no request leaves, nothing is retried, nothing panics.
    let replay = replay("key_with_a_line_break").await;

    assert_eq!(replay.requests.len(), 0);
    assert_eq!(scenario("key_with_a_line_break").attempts, 0);
    assert_outcomes("key_with_a_line_break", &replay);
}

#[tokio::test]
async fn openai_done_ends_the_reply_whatever_follows() {
    // `[DONE]` as a prefix, as the SDK checked it; nothing after it is read.
    let replay = replay("openai_done_prefix").await;

    assert_eq!(replay.text(0), "Hi");
    assert_outcomes("openai_done_prefix", &replay);
}

#[tokio::test]
async fn openai_an_error_that_is_null_or_empty_is_no_error() {
    let replay = replay("openai_error_null_is_no_error").await;

    assert_eq!(replay.text(0), "Hi!");
    assert_outcomes("openai_error_null_is_no_error", &replay);
}

#[tokio::test]
async fn more_mid_stream_errors() {
    // `{"error": "boom"}`; the Messages API's `event: error` with no data, and with a JSON
    // string.
    for name in [
        "openai_mid_stream_error_string",
        "anthropic_error_event_empty",
        "anthropic_error_event_json_string",
    ] {
        let replay = replay(name).await;

        assert_outcomes(name, &replay);
    }
}

#[tokio::test]
async fn anthropic_reads_events_by_their_name() {
    // Text deltas without `event:` lines are no text; text after `message_stop` still is.
    for name in [
        "anthropic_unnamed_events_ignored",
        "anthropic_text_after_message_stop",
    ] {
        let replay = replay(name).await;

        assert_outcomes(name, &replay);
    }
}

#[tokio::test]
async fn data_that_is_no_json_is_skipped() {
    // Python's SDKs raised a `JSONDecodeError` that crashed the request (the golden says so);
    // the Rust adapters skip the event and read on.
    for name in ["openai_data_not_json", "anthropic_data_not_json"] {
        assert_eq!(
            scenario(name).outcomes[0]["escaped"],
            "JSONDecodeError",
            "{name}"
        );
        let replay = replay(name).await;

        assert_eq!(replay.text(0), "Hello", "{name}");
    }
}

#[tokio::test]
async fn anthropic_empty_system_prompts() {
    // One empty system prompt is none; two are "\n\n", as Python's `or` let them through.
    for name in [
        "anthropic_empty_system_prompt",
        "anthropic_two_empty_system_prompts",
    ] {
        let replay = replay(name).await;

        assert_requests(name, &replay);
        assert_outcomes(name, &replay);
    }
}

#[tokio::test]
async fn anthropic_model_pages_as_the_sdk_asked_for_them() {
    // Ids repeated across pages stay (Python sorted a list); an id that needs escaping in the
    // query; `has_more` without a `last_id` ends the listing.
    for name in [
        "anthropic_models_duplicates",
        "anthropic_models_odd_after_id",
        "anthropic_models_has_more_without_last_id",
    ] {
        let replay = replay(name).await;

        assert_requests(name, &replay);
        assert_outcomes(name, &replay);
    }
}

#[tokio::test]
async fn redirects_are_followed_as_the_sdks_followed_them() {
    // The production clients (`DefaultAsyncHttpxClient`) followed redirects: a 302 for a model
    // list, a 307 for a stream (the body sent again).
    for name in ["openai_models_redirected", "anthropic_stream_redirected"] {
        let replay = replay(name).await;

        assert_requests(name, &replay);
        assert_outcomes(name, &replay);
    }
}

#[tokio::test]
async fn x_should_retry_must_say_true_or_false_exactly() {
    // `TRUE` is no `true`: a 400 is not retried; `no` is no `false`: a 503 is.
    assert_attempts(&[
        "retry_openai_400_should_retry_upper_case",
        "retry_openai_503_should_retry_other",
    ])
    .await;
}

#[tokio::test]
async fn a_model_list_that_is_no_json_is_a_connection_error() {
    // Python crashed on each (the golden names the exceptions). The Rust adapters give the same
    // error for all three protocols.
    for (name, escaped) in [
        ("openai_models_200_not_json", "AttributeError"),
        ("anthropic_models_200_not_json", "AttributeError"),
        ("ollama_tags_200_not_json", "ValidationError"),
    ] {
        assert_eq!(scenario(name).outcomes[0]["escaped"], escaped, "{name}");
        let replay = replay(name).await;

        let expected = connection_error(format!(
            "Could not connect to {}.",
            call_base(name, &replay, 0)
        ));
        match &replay.outcomes[0] {
            Outcome::Listed(Err(error)) => assert_eq!(error, &expected, "{name}"),
            other => panic!("{name}: {other:?}, not {expected:?}"),
        }
    }
}

#[tokio::test]
async fn a_model_list_without_its_list_is_empty() {
    for name in [
        "openai_models_200_without_data",
        "anthropic_models_200_without_data",
    ] {
        let replay = replay(name).await;

        assert_outcomes(name, &replay);
    }
    // Python's Ollama adapter crashed on it; the Rust one is as lenient as the others.
    let name = "ollama_tags_200_without_models";
    assert_eq!(scenario(name).outcomes[0]["escaped"], "ValidationError");
    let ollama = replay(name).await;
    assert_eq!(ollama.models(0), Vec::<String>::new());
}

#[tokio::test]
async fn sse_ids_and_retries_as_the_sdks_keep_them() {
    // The last event id stays set across events, so each blank line after it makes an empty
    // event; `retry:` alone makes one too.
    assert_sse(&[
        "id_keeps_dispatching",
        "id_alone",
        "id_emptied",
        "id_with_nul_ignored",
        "retry_alone",
        "retry_not_a_number",
    ])
    .await;
}

#[tokio::test]
async fn sse_an_empty_event_name_is_none() {
    assert_sse(&["empty_event_name", "event_alone"]).await;
}

#[tokio::test]
async fn sse_only_cr_and_lf_end_lines() {
    // Vertical tab, form feed, U+001C, U+2028 and U+0085 stay in the data; a byte order mark
    // is part of the first field's name, and so is a space before the colon.
    assert_sse(&[
        "lf_then_cr_at_eof",
        "other_line_breaks_kept",
        "byte_order_mark",
        "space_before_colon",
    ])
    .await;
}
