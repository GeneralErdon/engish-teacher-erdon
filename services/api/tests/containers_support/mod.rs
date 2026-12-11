//! The container tests' harness (`containers_task_routing`, `containers_notebook_flow`,
//! `containers_library_check`), as `tests/containers/conftest.py` and the Python tests' own
//! helpers had it:
//! - [`WireMock`]: the recording mock that stands in for the chat providers (Python's `wiremock`
//!   fixture, the same image), one container per test. Stub a response with [`WireMock::stub`],
//!   then read what the api sent with [`WireMock::journal`].
//! - [`Mocked`]: a provider it imitates, under its own path prefix and answering only its own key,
//!   and the streams each protocol answers with ([`sse`], [`anthropic_stream`]).
//! - [`Mocked::answers`]: the model calls of `tests/containers/notebook_stubs/`, read in place.
//! - [`Api`]: the real api as the binary serves it (`server::start`, the production wiring) on a
//!   runtime of its own, every thread of which logs into [`Logs`] at DEBUG (Python's `caplog`),
//!   configured by `VT_*` variables alone ([`api_settings`], Python's `start_api`).
//!
//! Every wait is bounded: a broken api fails the test instead of hanging it.

#![allow(dead_code, reason = "each test target uses part of the harness")]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde::Serialize as _;
use serde_json::{Value, json};
use testcontainers::core::{IntoContainerPort, WaitFor};
use testcontainers::runners::AsyncRunner;
use testcontainers::{ContainerAsync, GenericImage, ImageExt};
use vt_api::adapters::{http_client, secret_key};
use vt_api::config::Settings;
use vt_api::pyyaml;
use vt_api::server::{self, RunningApi};
use vt_contracts::llm::LlmSettingsView;
use vt_contracts::notebook::NotebookView;

/// `tests/containers/conftest.py`'s `WIREMOCK_IMAGE`.
pub const WIREMOCK_IMAGE: &str = "wiremock/wiremock";
pub const WIREMOCK_TAG: &str = "3.13.2-alpine";
pub const WIREMOCK_PORT: u16 = 8080;

/// The model calls the learning folder's tests stub, read in place (Python's `STUBS`).
pub const STUBS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/containers/notebook_stubs"
);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------- WireMock

/// A running `WireMock` (<https://wiremock.org/docs/standalone/admin-api-reference/>).
pub struct WireMock {
    pub base_url: String,
    http: reqwest::Client,
    _container: ContainerAsync<GenericImage>,
}

impl WireMock {
    pub async fn start() -> Self {
        let container = GenericImage::new(WIREMOCK_IMAGE, WIREMOCK_TAG)
            .with_exposed_port(WIREMOCK_PORT.tcp())
            .with_wait_for(WaitFor::message_on_stdout("extensions:"))
            .with_startup_timeout(Duration::from_mins(2))
            .start()
            .await
            .expect("Docker runs WireMock");
        let host = container.get_host().await.expect("WireMock's host");
        let port = container
            .get_host_port_ipv4(WIREMOCK_PORT)
            .await
            .expect("WireMock's port");
        let mock = Self {
            base_url: format!("http://{host}:{port}"),
            http: http_client::client(false),
            _container: container,
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let health = mock
                .http
                .get(format!("{}/__admin/health", mock.base_url))
                .send()
                .await;
            if health.is_ok_and(|answer| answer.status().is_success()) {
                return mock;
            }
            assert!(Instant::now() < deadline, "WireMock never got healthy");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Adds a stub mapping: `{"request": {...}, "response": {...}}`.
    pub async fn stub(&self, mapping: Value) {
        let answer = self
            .http
            .post(format!("{}/__admin/mappings", self.base_url))
            .json(&mapping)
            .send()
            .await
            .expect("WireMock answers");
        assert!(
            answer.status().is_success(),
            "a stub refused: {}",
            answer.status()
        );
    }

    /// Removes every stub and empties the journal.
    pub async fn reset(&self) {
        let answer = self
            .http
            .post(format!("{}/__admin/reset", self.base_url))
            .send()
            .await
            .expect("WireMock answers");
        assert!(answer.status().is_success());
    }

    /// The request journal, oldest first.
    pub async fn journal(&self) -> Vec<Seen> {
        let answer: Value = self
            .http
            .get(format!("{}/__admin/requests", self.base_url))
            .send()
            .await
            .expect("WireMock answers")
            .json()
            .await
            .expect("the journal is JSON");
        let mut seen: Vec<Seen> = answer["requests"]
            .as_array()
            .expect("the journal's requests")
            .iter()
            .map(Seen::from_entry)
            .collect();
        seen.reverse(); // WireMock lists the newest first
        seen
    }

    /// Polls the journal until `condition` holds (panics after `within`).
    pub async fn eventually(
        &self,
        condition: impl Fn(&[Seen]) -> bool,
        what: &str,
        within: Duration,
    ) {
        let deadline = Instant::now() + within;
        while !condition(&self.journal().await) {
            assert!(Instant::now() < deadline, "Timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

/// One request `WireMock` received, and its answer.
#[derive(Debug, Clone)]
pub struct Seen {
    pub method: String,
    /// With the query, if any.
    pub url: String,
    /// Names in lower case.
    pub headers: BTreeMap<String, String>,
    pub body: String,
    pub status: u16,
}

impl Seen {
    pub fn from_entry(entry: &Value) -> Self {
        let request = &entry["request"];
        let headers = request["headers"]
            .as_object()
            .map(|headers| {
                headers
                    .iter()
                    .map(|(name, value)| {
                        let value = match value {
                            Value::String(text) => text.clone(),
                            Value::Array(values) => values
                                .iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(", "),
                            other => other.to_string(),
                        };
                        (name.to_ascii_lowercase(), value)
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            method: request["method"].as_str().unwrap_or_default().to_owned(),
            url: request["url"].as_str().unwrap_or_default().to_owned(),
            headers,
            body: request["body"].as_str().unwrap_or_default().to_owned(),
            status: entry["response"]["status"]
                .as_u64()
                .and_then(|status| u16::try_from(status).ok())
                .unwrap_or_default(),
        }
    }

    /// The URL without its query.
    pub fn path(&self) -> &str {
        self.url.split('?').next().unwrap_or_default()
    }

    /// The first path segment: whose server the request reached.
    pub fn prefix(&self) -> &str {
        self.path().split('/').nth(1).unwrap_or_default()
    }

    /// The body as JSON (Python's `json.loads(seen.body)`); panics when it is not.
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|error| {
            panic!(
                "{} {}: a body that is not JSON: {error}",
                self.method,
                self.path()
            )
        })
    }

    /// The `model` the body asks for, if it is JSON and has one.
    pub fn model(&self) -> Option<String> {
        serde_json::from_str::<Value>(&self.body)
            .ok()
            .and_then(|body| body["model"].as_str().map(str::to_owned))
    }

    /// What its key headers carry (`x-api-key`, `authorization` without `Bearer `).
    pub fn credentials(&self) -> Vec<String> {
        ["x-api-key", "authorization"]
            .iter()
            .filter_map(|name| self.headers.get(*name))
            .map(|value| value.strip_prefix("Bearer ").unwrap_or(value).to_owned())
            .collect()
    }
}

// ---------------------------------------------------------------- the mocked providers

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Openai,
    Anthropic,
    Ollama,
}

/// A provider `WireMock` imitates: its preset, where it lives, and the one key it accepts. No
/// `Debug`: a failing test must never print its key.
#[derive(Clone)]
pub struct Mocked {
    /// Whose key it is; also the first segment of every path under it (`/<owner>/...`).
    pub owner: &'static str,
    /// Its name in the api's registry.
    pub name: &'static str,
    pub kind: &'static str,
    pub protocol: Protocol,
    /// The path of the base URL the user enters.
    pub root: &'static str,
    pub key: String,
}

impl Mocked {
    pub fn base_url(&self, wiremock: &WireMock) -> String {
        format!("{}{}", wiremock.base_url, self.root)
    }

    pub fn chat_path(&self) -> String {
        match self.protocol {
            Protocol::Anthropic => format!("{}/v1/messages", self.root),
            Protocol::Ollama => format!("{}/v1/chat/completions", self.root),
            Protocol::Openai => format!("{}/chat/completions", self.root),
        }
    }

    /// The header a request must carry its key in.
    pub fn with_key(&self) -> Value {
        if self.protocol == Protocol::Anthropic {
            json!({"X-Api-Key": {"equalTo": self.key}})
        } else {
            json!({"Authorization": {"equalTo": format!("Bearer {}", self.key)}})
        }
    }

    /// Stubs the mapping `notebook_stubs/<name>.json` for chat requests to this provider that
    /// carry its key and ask for `model`, answered after `delay_ms` (none when 0): a 200 answer is
    /// streamed in the provider's protocol, anything else is sent as it is (Python's
    /// `Mocked.answers`).
    pub async fn answers(&self, wiremock: &WireMock, name: &str, model: &str, delay_ms: u64) {
        let mapping = stub_mapping(name);
        let mut request = mapping["request"].clone();
        let mut patterns = request["bodyPatterns"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        patterns.push(json!({"matchesJsonPath": {"expression": "$.model", "equalTo": model}}));
        let fields = request
            .as_object_mut()
            .unwrap_or_else(|| panic!("{name}.json: its request is an object"));
        fields.insert("urlPath".to_owned(), json!(self.chat_path()));
        fields.insert("headers".to_owned(), self.with_key());
        fields.insert("bodyPatterns".to_owned(), Value::Array(patterns));
        let mut response = mapping["response"].clone();
        if response.get("status").map_or(Some(200), Value::as_u64) == Some(200) {
            let text = match response.get("body") {
                Some(Value::String(body)) => body.clone(),
                _ => py_dumps(&response["jsonBody"]),
            };
            let stream = if self.protocol == Protocol::Anthropic {
                anthropic_stream(model, &text)
            } else {
                sse(model, &text)
            };
            response = json!({
                "status": 200,
                "headers": {"Content-Type": "text/event-stream"},
                "body": stream,
            });
        }
        if delay_ms > 0 {
            response["fixedDelayMilliseconds"] = json!(delay_ms);
        }
        wiremock
            .stub(json!({"priority": 5, "request": request, "response": response}))
            .await;
    }
}

/// A Chat Completions stream: `text` in two chunks (cut at half its characters, as Python's
/// `len(text) // 2`).
pub fn sse(model: &str, text: &str) -> String {
    let half = text
        .char_indices()
        .nth(text.chars().count() / 2)
        .map_or(text.len(), |(index, _)| index);
    let mut stream = String::new();
    for part in [&text[..half], &text[half..]] {
        let chunk = json!({
            "id": "c",
            "object": "chat.completion.chunk",
            "created": 0,
            "model": model,
            "choices": [{"index": 0, "delta": {"content": part}, "finish_reason": null}],
        });
        let _ = write!(stream, "data: {chunk}\n\n");
    }
    stream + "data: [DONE]\n\n"
}

/// A Messages API stream with one text block.
pub fn anthropic_stream(model: &str, text: &str) -> String {
    let message = json!({
        "id": "msg_1",
        "type": "message",
        "role": "assistant",
        "content": [],
        "model": model,
        "stop_reason": null,
        "stop_sequence": null,
        "usage": {"input_tokens": 10, "output_tokens": 1},
    });
    let events = [
        (
            "message_start",
            json!({"type": "message_start", "message": message}),
        ),
        (
            "content_block_start",
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": text}}),
        ),
        (
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 0}),
        ),
        (
            "message_delta",
            json!({"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": null}, "usage": {"output_tokens": 8}}),
        ),
        ("message_stop", json!({"type": "message_stop"})),
    ];
    let mut stream = String::new();
    for (name, data) in &events {
        let _ = write!(stream, "event: {name}\ndata: {data}\n\n");
    }
    stream
}

/// Python's `json.dumps(value)` with its defaults: `", "` and `": "` between items, keys in their
/// order, and every character past ASCII escaped (`ensure_ascii`).
pub fn py_dumps(value: &Value) -> String {
    struct Spaced;
    impl serde_json::ser::Formatter for Spaced {
        fn begin_array_value<W: ?Sized + io::Write>(
            &mut self,
            writer: &mut W,
            first: bool,
        ) -> io::Result<()> {
            if first {
                Ok(())
            } else {
                writer.write_all(b", ")
            }
        }

        fn begin_object_key<W: ?Sized + io::Write>(
            &mut self,
            writer: &mut W,
            first: bool,
        ) -> io::Result<()> {
            if first {
                Ok(())
            } else {
                writer.write_all(b", ")
            }
        }

        fn begin_object_value<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
            writer.write_all(b": ")
        }
    }
    let mut written = Vec::new();
    value
        .serialize(&mut serde_json::Serializer::with_formatter(
            &mut written,
            Spaced,
        ))
        .expect("JSON values serialize");
    let text = String::from_utf8(written).expect("serde_json writes UTF-8");
    let mut ascii = String::with_capacity(text.len());
    for character in text.chars() {
        if character.is_ascii() {
            ascii.push(character);
        } else {
            let mut units = [0; 2];
            for unit in character.encode_utf16(&mut units) {
                let _ = write!(ascii, "\\u{unit:04x}");
            }
        }
    }
    ascii
}

/// The mapping `notebook_stubs/<name>.json`, as written.
pub fn stub_mapping(name: &str) -> Value {
    let path = Path::new(STUBS).join(format!("{name}.json"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The JSON a mapping in `notebook_stubs/` answers with (Python's `_answer`).
pub fn stub_answer(name: &str) -> Value {
    stub_mapping(name)["response"]["jsonBody"].clone()
}

// ---------------------------------------------------------------- logs

/// What the api logged, every thread of its runtime, as `tracing-subscriber` formats it: one line
/// per event, `LEVEL target: message fields` (Python's `caplog` at DEBUG).
#[derive(Clone, Default)]
pub struct Logs(Arc<Mutex<Vec<u8>>>);

impl Logs {
    /// Everything logged so far.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&lock(&self.0)).into_owned()
    }

    /// A dispatcher that writes every event at DEBUG or above here.
    fn dispatch(&self) -> tracing::Dispatch {
        LazyLock::force(&INTERESTED);
        let buffer = Arc::clone(&self.0);
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || LogWriter(Arc::clone(&buffer)))
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .without_time()
            .with_target(true)
            .finish();
        tracing::Dispatch::new(subscriber)
    }
}

struct LogWriter(Arc<Mutex<Vec<u8>>>);

impl io::Write for LogWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        lock(&self.0).extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A subscriber that wants every callsite `sometimes` (so each event asks the thread's own
/// default) and records nothing (`tests/support`'s, for the same reason).
struct Interested;

impl tracing::Subscriber for Interested {
    fn register_callsite(
        &self,
        _: &'static tracing::Metadata<'static>,
    ) -> tracing::subscriber::Interest {
        tracing::subscriber::Interest::sometimes()
    }

    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        false
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, _: &tracing::Event<'_>) {}

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

/// Two [`Interested`] dispatchers that live as long as the process: with a single dispatcher
/// made, `tracing` asks only the default of the thread that first reaches a callsite (the test's
/// own, which has none) and would cache `never` for the api's threads too.
static INTERESTED: LazyLock<[tracing::Dispatch; 2]> = LazyLock::new(|| {
    [
        tracing::Dispatch::new(Interested),
        tracing::Dispatch::new(Interested),
    ]
});

// ---------------------------------------------------------------- the api

/// Python's `start_api`: the settings of the production wiring from `VT_*` variables alone (never
/// a `.env` file), a new database in `dir` under a generated master key, no keyring, the learning
/// folder in `dir/notes`, then `variables`. On `127.0.0.1` (the default), a port the system
/// picks.
pub fn api_settings(dir: &Path, variables: &[(&str, String)]) -> Settings {
    let path = |name: &str| dir.join(name).display().to_string();
    let mut environment: BTreeMap<String, String> = BTreeMap::from([
        (
            "VT_DATABASE_URL".to_owned(),
            format!("sqlite:///{}", path("voice-tutor.db")),
        ),
        ("VT_SECRET_KEY".to_owned(), secret_key::generate()),
        ("VT_SECRET_KEY_FILE".to_owned(), path("secret.key")),
        ("VT_KEYRING".to_owned(), "false".to_owned()),
        // Never the real /data/notes.
        ("VT_NOTES_DIR".to_owned(), path("notes")),
    ]);
    for (name, value) in variables {
        environment.insert((*name).to_owned(), value.clone());
    }
    let mut settings = Settings::from_sources(&environment, None)
        .unwrap_or_else(|error| panic!("the settings are refused: {error}"));
    settings.port = 0;
    settings
}

/// An answer the api gave over HTTP.
#[derive(Debug, Clone)]
pub struct Answer {
    pub status: u16,
    pub text: String,
}

impl Answer {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.text)
            .unwrap_or_else(|error| panic!("not JSON ({error}): {}", self.text))
    }
}

/// The real api, as the binary serves it (`server::start`), on a runtime of its own whose every
/// thread logs into the [`Logs`] it was started with. Dropped without [`Api::stop`], its runtime
/// stops in the background.
pub struct Api {
    runtime: Option<tokio::runtime::Runtime>,
    running: Option<RunningApi>,
    pub address: SocketAddr,
    pub wiremock_url: String,
    http: reqwest::Client,
}

impl Api {
    /// Starts the api with `settings`, its log in `logs`, its providers registered at `wiremock`.
    pub async fn start(settings: Settings, logs: &Logs, wiremock: &WireMock) -> Self {
        let dispatch = logs.dispatch();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .on_thread_start(move || {
                std::mem::forget(tracing::dispatcher::set_default(&dispatch));
            })
            .build()
            .expect("the api's runtime");
        let running = runtime
            .spawn(server::start(settings))
            .await
            .expect("the start ran")
            .unwrap_or_else(|error| panic!("the api does not start: {error}"));
        Self {
            address: running.local_addr(),
            runtime: Some(runtime),
            running: Some(running),
            wiremock_url: wiremock.base_url.clone(),
            http: http_client::client(false),
        }
    }

    /// `RunningApi::shutdown` on the api's runtime, as the lifespan's end did in Python (the
    /// note-taker stops, the database closes); then its runtime stops.
    pub async fn stop(mut self) {
        let running = self.running.take().expect("the api is running");
        let shutdown = self
            .runtime
            .as_ref()
            .expect("the api's runtime")
            .spawn(running.shutdown());
        shutdown
            .await
            .expect("the shutdown ran")
            .unwrap_or_else(|error| panic!("the api did not stop cleanly: {error}"));
    }

    pub async fn call(&self, method: reqwest::Method, path: &str, body: Option<&Value>) -> Answer {
        let url = format!("http://{}{path}", self.address);
        let mut request = self.http.request(method.clone(), &url);
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request
            .send()
            .await
            .unwrap_or_else(|error| panic!("{method} {path}: no answer: {error}"));
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        Answer { status, text }
    }

    /// Registers `mocked` with its own key and URL; its id.
    pub async fn register(&self, mocked: &Mocked) -> String {
        let body = json!({
            "name": mocked.name,
            "kind": mocked.kind,
            "base_url": format!("{}{}", self.wiremock_url, mocked.root),
            "api_key": mocked.key,
        });
        let answer = self
            .call(reqwest::Method::POST, "/v1/llm/providers", Some(&body))
            .await;
        settings_view(&answer)
            .providers
            .into_iter()
            .find(|provider| provider.name == mocked.name)
            .map(|provider| provider.id)
            .expect("the provider registered")
    }

    pub async fn assign(&self, task: &str, provider_id: &str, model: &str) {
        let body = json!({"provider_id": provider_id, "model": model});
        let answer = self
            .call(
                reqwest::Method::PUT,
                &format!("/v1/llm/tasks/{task}"),
                Some(&body),
            )
            .await;
        settings_view(&answer);
    }

    /// `GET /v1/notebook`, which must answer 200: the view, and the body as sent.
    pub async fn notebook_answer(&self) -> (NotebookView, String) {
        let answer = self.call(reqwest::Method::GET, "/v1/notebook", None).await;
        assert_eq!(answer.status, 200, "{}", answer.text);
        let view = serde_json::from_str(&answer.text)
            .unwrap_or_else(|error| panic!("not a notebook view ({error}): {}", answer.text));
        (view, answer.text)
    }

    pub async fn notebook(&self) -> NotebookView {
        self.notebook_answer().await.0
    }
}

impl Drop for Api {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            let entered = runtime.enter();
            drop(self.running.take());
            drop(entered);
            runtime.shutdown_background();
        }
    }
}

fn settings_view(answer: &Answer) -> LlmSettingsView {
    assert_eq!(answer.status, 200, "{}", answer.text);
    serde_json::from_str(&answer.text).expect("a settings view")
}

// ---------------------------------------------------------------- the learning folder

/// A YAML value as JSON, as Python's `yaml.safe_load` gives it and a test compares it: scalars
/// other than text, numbers, booleans and null as their `str()`.
pub fn yaml_json(value: &pyyaml::Value) -> Value {
    match value {
        pyyaml::Value::Null => Value::Null,
        pyyaml::Value::Bool(flag) => json!(flag),
        pyyaml::Value::Int(digits) => digits
            .parse::<i64>()
            .map_or_else(|_| json!(digits), |number| json!(number)),
        pyyaml::Value::Float(number) => json!(number),
        pyyaml::Value::Str(text) => json!(text),
        pyyaml::Value::Seq(items) => Value::Array(items.iter().map(yaml_json).collect()),
        pyyaml::Value::Map(pairs) => Value::Object(
            pairs
                .iter()
                .map(|(key, value)| (key.py_str(), yaml_json(value)))
                .collect(),
        ),
        other => json!(other.py_str()),
    }
}

/// A Markdown file's front matter and body (Python's `_front_matter`): the text split on its
/// first two `---\n`, the head read by `yaml.safe_load` (the api's port of `PyYAML`).
pub fn front_matter(path: &Path) -> (Value, String) {
    let text =
        std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned());
    assert!(
        text.starts_with("---\n"),
        "{} has no front matter",
        name.unwrap_or_default()
    );
    let parts: Vec<&str> = text.splitn(3, "---\n").collect();
    let [_, head, body] = parts[..] else {
        panic!("{}: no end to its front matter", path.display());
    };
    let meta = pyyaml::load::safe_load(head)
        .unwrap_or_else(|error| panic!("{}: its front matter: {error:?}", path.display()));
    (yaml_json(&meta), body.to_owned())
}

/// The session notes, by name (Python's `_notes`).
pub fn session_notes(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder.join("sessions")) else {
        return Vec::new();
    };
    let mut notes: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            let hidden = path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with('.'));
            path.extension().is_some_and(|extension| extension == "md") && !hidden
        })
        .collect();
    notes.sort();
    notes
}

/// `.tutor/state.json`, as on disk.
pub fn state(folder: &Path) -> Value {
    let path = folder.join(".tutor").join("state.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// Every file under `folder`, hidden folders included (Python's `folder.rglob("*")`): its path
/// relative to `folder`, with `/`, and its name.
fn every_file(folder: &Path) -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    let mut folders = vec![folder.to_path_buf()];
    while let Some(current) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                folders.push(path);
            } else if kind.is_file() {
                let relative = path
                    .strip_prefix(folder)
                    .expect("under the folder")
                    .components()
                    .map(|part| part.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                found.push((relative, path));
            }
        }
    }
    found
}

/// Every file in the folder, relative, sorted (`.tutor/` included, temporary files left out:
/// Python's `_files`).
pub fn folder_files(folder: &Path) -> Vec<String> {
    let mut files: Vec<String> = every_file(folder)
        .into_iter()
        .filter(|(_, path)| {
            !path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with('.'))
        })
        .map(|(relative, _)| relative)
        .collect();
    files.sort();
    files
}

/// `(place, whose key)` for every key of `keys` (`(key, whose)`) found in a text of `texts`.
pub fn keys_in(
    texts: &[(String, String)],
    keys: &[(String, &'static str)],
) -> Vec<(String, &'static str)> {
    texts
        .iter()
        .flat_map(|(place, text)| {
            keys.iter()
                .filter(|(key, _)| text.contains(key.as_str()))
                .map(|(_, whose)| (place.clone(), *whose))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// `(file, whose key)` for every key found in any file of the folder, `.tutor/` and temporary
/// files included (Python's `_keys_in_folder`).
pub fn keys_in_folder(
    folder: &Path,
    keys: &[(String, &'static str)],
) -> Vec<(String, &'static str)> {
    let texts: Vec<(String, String)> = every_file(folder)
        .into_iter()
        .map(|(relative, path)| {
            let bytes = std::fs::read(&path).unwrap_or_default();
            (relative, String::from_utf8_lossy(&bytes).into_owned())
        })
        .collect();
    keys_in(&texts, keys)
}
