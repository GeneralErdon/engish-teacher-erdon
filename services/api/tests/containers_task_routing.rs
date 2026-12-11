//! Each AI task on its own provider and model, and each key on its own server, through the real
//! api against a recording mock: translated from `tests/containers/test_task_routing.py`.
//!
//! The api is the production binary in services mode (`process_support::ApiSetup`: the real
//! wiring and adapters, a settings database of its own), configured by `VT_*` variables alone, as
//! Python's `start_api` configured `create_app`. `WireMock` (`tests/containers/conftest.py`'s image,
//! one container per test, reset between the cases of a test as Python reset it between tests)
//! imitates the providers, each under its own path prefix and answering only its own key, the
//! stubs built at run time as Python built them:
//! - `/openai/v1`: the Chat Completions API (`chat/completions` streamed as SSE, `models`);
//! - `/anthropic`: the Messages API (`/v1/messages` streamed as SSE, `/v1/models`);
//! - `/ollama`: Ollama Cloud (`/api/tags`, and chat over `/v1/chat/completions`);
//! - `/environment/v1`: the environment's provider (`VT_LLM_*`), on the Chat Completions API;
//! - `/custom/v1`: a custom OpenAI-compatible server.
//!
//! Under a prefix, a request without its key gets a 401. No assertion prints a key.
//!
//! What changes:
//! - The Notes task (the note-taker after each conversation, lines 584-586 and 600-602) waits for
//!   milestone 3, as the Global Constraints rule: no Notes request is expected or awaited.
//! - Python's caplog (DEBUG) is the api's own log here: `api.log` at `VT_LOG_LEVEL=DEBUG`, and
//!   its console.
//! - The stray `OPENAI_*` and `ANTHROPIC_*` variables are set on the api's process.
//! - Parametrized tests loop over their cases.
//!
//! Needs Docker: `cargo test -p vt-api --test containers_task_routing -- --ignored`.

mod process_support;
mod ws_support;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::process::Stdio;
use std::time::{Duration, Instant};

use process_support::{ApiProcess, ApiSetup, free_port};
use serde_json::{Value, json};
use tempfile::TempDir;
use testcontainers::core::{IntoContainerPort, WaitFor};
use testcontainers::runners::AsyncRunner;
use testcontainers::{ContainerAsync, GenericImage, ImageExt};
use vt_api::adapters::http_client;
use vt_contracts::llm::{
    ConnectionTestResult, ENVIRONMENT_PROVIDER_ID, LlmSettingsView, ModelList,
};
use vt_contracts::ws::{ErrorCode, ServerEvent, SessionReady};
use ws_support::{Frame, Socket, code_name, kind_of, open};

const WIREMOCK_IMAGE: &str = "wiremock/wiremock";
const WIREMOCK_TAG: &str = "3.13.2-alpine";
const WIREMOCK_PORT: u16 = 8080;

/// Built, not literals: secret scanners flag key-like literals.
fn environment_key() -> String {
    format!("{}1001", "fake".repeat(3))
}
fn openai_key() -> String {
    format!("{}2002", "fake".repeat(3))
}
fn anthropic_key() -> String {
    format!("{}3003", "fake".repeat(3))
}
fn ollama_key() -> String {
    format!("{}4004", "fake".repeat(3))
}
fn custom_key() -> String {
    format!("{}5005", "fake".repeat(3))
}
/// Nobody's: every mocked provider answers it with a 401.
fn wrong_key() -> String {
    format!("{}4010", "nope".repeat(3))
}

/// What the adapters send when a provider has no key (`chat_factory::NO_KEY`).
const NO_KEY: &str = "none";
const ENVIRONMENT_MODEL: &str = "m-env";
const REPLY: &str = "Nice! What did you do there?";
const LEARNER_SAID: &str = "I have went to the beach";
/// In the corrections task's system prompt, never in the reply's.
const CORRECTIONS_PROMPT: &str = "corrections as JSON";
/// In the Notes pass's system prompt (milestone 3: never sent here).
const NOTES_PROMPT: &str = "You take notes for an English learner";
const TURN_TIMEOUT: Duration = Duration::from_secs(15);
/// How long the socket stays silent before a test takes it that nothing more is coming.
const QUIET: Duration = Duration::from_secs(1);

const CORRECTIONS_FAILED: &str = "Corrections are unavailable: The provider rejected the API key \
                                  (HTTP 401). Check the Corrections task in Settings → Language \
                                  model.";

fn correction() -> Value {
    json!({
        "corrected": "I went to the beach",
        "items": [{
            "original": "have went",
            "suggestion": "went",
            "kind": "grammar",
            "explanation": "Pasado simple.",
        }],
    })
}

/// What `POST /v1/llm/test` says for each `ProviderError` reason.
fn reason_message(reason: &str) -> &'static str {
    match reason {
        "auth" => "The provider rejected the API key (HTTP 401).",
        "not_found" => "Not found (HTTP 404): check the base URL and the model name.",
        "rate_limited" => "Rate limit or quota reached (HTTP 429). Try again later.",
        other => panic!("no message for {other}"),
    }
}

// ---------------------------------------------------------------- WireMock

/// A running `WireMock` (<https://wiremock.org/docs/standalone/admin-api-reference/>).
struct WireMock {
    base_url: String,
    http: reqwest::Client,
    _container: ContainerAsync<GenericImage>,
}

impl WireMock {
    async fn start() -> Self {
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
    async fn stub(&self, mapping: Value) {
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
    async fn reset(&self) {
        let answer = self
            .http
            .post(format!("{}/__admin/reset", self.base_url))
            .send()
            .await
            .expect("WireMock answers");
        assert!(answer.status().is_success());
    }

    /// The request journal, oldest first.
    async fn journal(&self) -> Vec<Seen> {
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

    /// Polls the journal until `condition` holds (panics after [`TURN_TIMEOUT`]).
    async fn eventually(&self, condition: impl Fn(&[Seen]) -> bool, what: &str) {
        let deadline = Instant::now() + TURN_TIMEOUT;
        while !condition(&self.journal().await) {
            assert!(Instant::now() < deadline, "Timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

/// One request `WireMock` received, and its answer.
#[derive(Debug, Clone)]
struct Seen {
    method: String,
    /// With the query, if any.
    url: String,
    /// Names in lower case.
    headers: BTreeMap<String, String>,
    body: String,
    status: u16,
}

impl Seen {
    fn from_entry(entry: &Value) -> Self {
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

    fn path(&self) -> &str {
        self.url.split('?').next().unwrap_or_default()
    }

    /// The first path segment: whose server the request reached.
    fn prefix(&self) -> &str {
        self.path().split('/').nth(1).unwrap_or_default()
    }

    fn model(&self) -> Option<String> {
        serde_json::from_str::<Value>(&self.body)
            .ok()
            .and_then(|body| body["model"].as_str().map(str::to_owned))
    }

    /// Which task's prompt the request carried.
    fn task(&self) -> &'static str {
        if self.body.contains(NOTES_PROMPT) {
            "notes"
        } else if self.body.contains(CORRECTIONS_PROMPT) {
            "corrections"
        } else {
            "conversation"
        }
    }

    /// What its key headers carry (`x-api-key`, `authorization` without `Bearer `).
    fn credentials(&self) -> Vec<String> {
        ["x-api-key", "authorization"]
            .iter()
            .filter_map(|name| self.headers.get(*name))
            .map(|value| value.strip_prefix("Bearer ").unwrap_or(value).to_owned())
            .collect()
    }
}

// ---------------------------------------------------------------- the mocked providers

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Protocol {
    Openai,
    Anthropic,
    Ollama,
}

/// A provider `WireMock` imitates: its preset, where it lives, and the one key it accepts.
#[derive(Clone)]
struct Mocked {
    /// Whose key it is; also the first segment of every path under it (`/<owner>/...`).
    owner: &'static str,
    /// Its name in the api's registry.
    name: &'static str,
    kind: &'static str,
    protocol: Protocol,
    /// The path of the base URL the user enters.
    root: &'static str,
    key: String,
}

fn environment() -> Mocked {
    Mocked {
        owner: "environment",
        name: "OpenAI-compatible (environment)",
        kind: "openai_compatible",
        protocol: Protocol::Openai,
        root: "/environment/v1",
        key: environment_key(),
    }
}

fn openai() -> Mocked {
    Mocked {
        owner: "openai",
        name: "OpenAI (mock)",
        kind: "openai",
        protocol: Protocol::Openai,
        root: "/openai/v1",
        key: openai_key(),
    }
}

fn anthropic() -> Mocked {
    Mocked {
        owner: "anthropic",
        name: "Anthropic (mock)",
        kind: "anthropic",
        protocol: Protocol::Anthropic,
        root: "/anthropic",
        key: anthropic_key(),
    }
}

fn ollama() -> Mocked {
    Mocked {
        owner: "ollama",
        name: "Ollama Cloud (mock)",
        kind: "ollama_cloud",
        protocol: Protocol::Ollama,
        root: "/ollama",
        key: ollama_key(),
    }
}

fn custom() -> Mocked {
    Mocked {
        owner: "custom",
        name: "Custom (mock)",
        kind: "openai_compatible",
        protocol: Protocol::Openai,
        root: "/custom/v1",
        key: custom_key(),
    }
}

/// One registered provider per protocol.
fn registered() -> [Mocked; 3] {
    [openai(), anthropic(), ollama()]
}

impl Mocked {
    fn base_url(&self, wiremock: &WireMock) -> String {
        format!("{}{}", wiremock.base_url, self.root)
    }

    fn chat_path(&self) -> String {
        match self.protocol {
            Protocol::Anthropic => format!("{}/v1/messages", self.root),
            Protocol::Ollama => format!("{}/v1/chat/completions", self.root),
            Protocol::Openai => format!("{}/chat/completions", self.root),
        }
    }

    fn models_path(&self) -> String {
        match self.protocol {
            Protocol::Anthropic => format!("{}/v1/models", self.root),
            Protocol::Ollama => format!("{}/api/tags", self.root),
            Protocol::Openai => format!("{}/models", self.root),
        }
    }

    fn with_key(&self) -> Value {
        if self.protocol == Protocol::Anthropic {
            json!({"X-Api-Key": {"equalTo": self.key}})
        } else {
            json!({"Authorization": {"equalTo": format!("Bearer {}", self.key)}})
        }
    }

    /// Chat requests for `model`, with the key, get `text` streamed back.
    async fn serves(&self, wiremock: &WireMock, model: &str, text: &str) {
        let request = json!({
            "method": "POST",
            "urlPath": self.chat_path(),
            "headers": self.with_key(),
            "bodyPatterns": [{"matchesJsonPath": {"expression": "$.model", "equalTo": model}}],
        });
        let stream = if self.protocol == Protocol::Anthropic {
            anthropic_stream(model, text)
        } else {
            sse(model, text)
        };
        let response = json!({"status": 200, "headers": {"Content-Type": "text/event-stream"}, "body": stream});
        wiremock
            .stub(json!({"priority": 5, "request": request, "response": response}))
            .await;
    }

    /// Model lists asked with the key get `models`, in the protocol's shape.
    async fn lists(&self, wiremock: &WireMock, models: &[&str]) {
        let request =
            json!({"method": "GET", "urlPath": self.models_path(), "headers": self.with_key()});
        let response = json!({"status": 200, "jsonBody": model_list(self.protocol, models)});
        wiremock
            .stub(json!({"priority": 5, "request": request, "response": response}))
            .await;
    }

    /// Whatever no other stub answers under the prefix (a missing or wrong key) gets a 401.
    async fn refuses_other_keys(&self, wiremock: &WireMock) {
        let request = json!({"urlPathPattern": format!("/{}/.*", self.owner)});
        wiremock
            .stub(
                json!({"priority": 9, "request": request, "response": self.error(401, "bad key")}),
            )
            .await;
    }

    /// Answers `status`, with `message` in the protocol's error body: chat requests for `model`
    /// that carry the key, or, without a model, every request under the prefix.
    async fn fails(&self, wiremock: &WireMock, status: u16, message: &str, model: Option<&str>) {
        let request = match model {
            Some(model) => json!({
                "method": "POST",
                "urlPath": self.chat_path(),
                "headers": self.with_key(),
                "bodyPatterns": [{"matchesJsonPath": {"expression": "$.model", "equalTo": model}}],
            }),
            None => json!({"urlPathPattern": format!("/{}/.*", self.owner)}),
        };
        wiremock
            .stub(
                json!({"priority": 1, "request": request, "response": self.error(status, message)}),
            )
            .await;
    }

    fn error(&self, status: u16, message: &str) -> Value {
        let body = if self.protocol == Protocol::Anthropic {
            let error_type = match status {
                400 => "invalid_request_error",
                401 => "authentication_error",
                404 => "not_found_error",
                429 => "rate_limit_error",
                _ => "api_error",
            };
            json!({"type": "error", "error": {"type": error_type, "message": message}})
        } else {
            json!({"error": {"message": message, "type": "invalid_request_error", "code": null}})
        };
        // No retry: the adapters would retry a 429 or 5xx once, after a backoff that only slows
        // the tests; what is under test is the error that reaches the user.
        json!({"status": status, "headers": {"x-should-retry": "false"}, "jsonBody": body})
    }
}

/// A Chat Completions stream: `text` in two chunks.
fn sse(model: &str, text: &str) -> String {
    let half = text.len() / 2;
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
fn anthropic_stream(model: &str, text: &str) -> String {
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

fn model_list(protocol: Protocol, models: &[&str]) -> Value {
    match protocol {
        Protocol::Anthropic => json!({
            "data": models.iter().map(|model| json!({
                "id": model,
                "type": "model",
                "display_name": model,
                "created_at": "2026-01-01T00:00:00Z",
            })).collect::<Vec<_>>(),
            "has_more": false,
            "first_id": models.first(),
            "last_id": models.last(),
        }),
        Protocol::Ollama => {
            json!({"models": models.iter().map(|model| json!({"name": model})).collect::<Vec<_>>()})
        }
        Protocol::Openai => json!({
            "object": "list",
            "data": models.iter().map(|model| json!({
                "id": model, "object": "model", "created": 0, "owned_by": "mock",
            })).collect::<Vec<_>>(),
        }),
    }
}

/// A local port with nothing listening on it.
fn refused_url() -> String {
    format!("http://127.0.0.1:{}", free_port())
}

// ---------------------------------------------------------------- the api

/// A `/ws/session` client that keeps every frame it receives, as sent and parsed.
struct Conversation {
    socket: Socket,
}

impl Conversation {
    fn events(&self) -> Vec<ServerEvent> {
        self.socket.received_events()
    }

    fn frames(&self) -> &[String] {
        &self.socket.texts
    }

    fn kinds(&self) -> Vec<String> {
        self.socket.kinds()
    }

    /// One more frame, if one comes within `within`.
    async fn receive(&mut self, within: Duration) -> bool {
        match self.socket.try_next(within).await {
            None => false,
            Some(Frame::Text(_)) => true,
            Some(other) => panic!(
                "The api closed the session ({other:?}); it had sent {:?}",
                self.kinds()
            ),
        }
    }

    async fn until(&mut self, done: impl Fn(&[ServerEvent]) -> bool, what: &str) {
        let deadline = Instant::now() + TURN_TIMEOUT;
        while !done(&self.events()) {
            let left = deadline.saturating_duration_since(Instant::now());
            let received = !left.is_zero() && self.receive(left).await;
            assert!(
                received,
                "No {what} within {TURN_TIMEOUT:?}; the api sent {:?}",
                self.kinds()
            );
        }
    }

    /// Types `text`; this turn's events, up to when an event of every kind in `until` came
    /// (kinds as `kind_of` names them).
    async fn turn(&mut self, text: &str, until: &[&str]) -> Vec<ServerEvent> {
        let start = self.events().len();
        self.socket
            .send_json(&json!({"type": "input.text", "v": 1, "text": text}))
            .await;
        let wanted: BTreeSet<String> = until.iter().map(|kind| (*kind).to_owned()).collect();
        self.until(
            |events| {
                let seen: BTreeSet<String> = events[start..].iter().map(kind_of).collect();
                wanted.is_subset(&seen)
            },
            &format!("{wanted:?}"),
        )
        .await;
        self.events()[start..].to_vec()
    }

    /// Every frame that still comes, until the socket is quiet for [`QUIET`].
    async fn drain(&mut self) {
        while self.receive(QUIET).await {}
    }

    fn ready(&self) -> SessionReady {
        match self.events().first() {
            Some(ServerEvent::SessionReady(ready)) => ready.clone(),
            other => panic!("session.ready first: {other:?}"),
        }
    }

    /// `session.end`, and every frame until the api closes the socket.
    async fn end(&mut self) {
        self.socket
            .send_json(&json!({"type": "session.end", "v": 1}))
            .await;
        while let Some(Frame::Text(_) | Frame::Binary(_)) =
            self.socket.try_next(ws_support::TIMEOUT).await
        {}
    }
}

/// An answer the api gave over HTTP.
struct Answer {
    status: u16,
    text: String,
}

/// The real api over HTTP and WebSocket. Keeps every HTTP response, to search for keys.
struct Api {
    process: ApiProcess,
    wiremock_url: String,
    http: reqwest::Client,
    /// `(place, headers and body)` of every HTTP response.
    responses: Vec<(String, String)>,
    _folder: TempDir,
}

/// What the SDKs read from the environment when they are not given a value: nothing sends them,
/// since the settings screen is the single source of what reaches a provider.
fn stray_variables() -> [(&'static str, String); 6] {
    let stray = |suffix: &str| format!("{}{suffix}", "stray".repeat(3));
    [
        ("OPENAI_API_KEY", stray("0001")),
        ("OPENAI_ADMIN_KEY", stray("0002")),
        ("OPENAI_ORG_ID", stray("0003")),
        ("OPENAI_PROJECT_ID", stray("0004")),
        ("ANTHROPIC_API_KEY", stray("0005")),
        ("ANTHROPIC_AUTH_TOKEN", stray("0006")),
    ]
}

impl Api {
    /// The api, with the environment's provider (`VT_LLM_*`) and the speech servers on the mock:
    /// nothing it calls leaves the test (Python's `_start`). Its log at DEBUG; with `stray`, the
    /// SDKs' variables set too.
    fn start(wiremock: &WireMock, stray: bool) -> Self {
        let folder = TempDir::new().expect("a temporary folder");
        let mut setup = ApiSetup::new(folder.path(), false);
        let environment = environment();
        setup
            .set("VT_LLM_PROVIDER", environment.kind)
            .set("VT_LLM_BASE_URL", environment.base_url(wiremock))
            .set("VT_LLM_MODEL", ENVIRONMENT_MODEL)
            .set("VT_LLM_API_KEY", environment.key.clone())
            .set(
                "VT_STT_BASE_URL",
                format!("{}/speech/v1", wiremock.base_url),
            )
            .set(
                "VT_TTS_BASE_URL",
                format!("{}/speech/v1", wiremock.base_url),
            )
            .set(
                "VT_STT_GPU_BASE_URL",
                format!("{}/speech-gpu/v1", wiremock.base_url),
            )
            .set("VT_LOG_LEVEL", "DEBUG");
        let mut command = setup.command(&[]);
        if stray {
            command.envs(stray_variables());
        }
        let mut process = setup.spawn_command(command, Stdio::null());
        process.wait_until_up();
        Self {
            process,
            wiremock_url: wiremock.base_url.clone(),
            http: http_client::client(false),
            responses: Vec::new(),
            _folder: folder,
        }
    }

    async fn call(&mut self, method: reqwest::Method, path: &str, body: Option<Value>) -> Answer {
        let url = format!("http://{}{path}", self.process.address);
        let mut request = self.http.request(method.clone(), &url);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request
            .send()
            .await
            .unwrap_or_else(|error| panic!("{method} {path}: no answer: {error}"));
        let status = response.status().as_u16();
        let headers = format!("{:?}", response.headers());
        let text = response.text().await.unwrap_or_default();
        let place = format!("REST {}: {method} {path} {status}", self.responses.len());
        self.responses.push((place, format!("{headers}\n{text}")));
        Answer { status, text }
    }

    async fn view(&mut self) -> LlmSettingsView {
        let answer = self
            .call(reqwest::Method::GET, "/v1/llm/settings", None)
            .await;
        view(&answer)
    }

    /// Registers `mocked` with its own key and URL, unless others are given; its id.
    async fn register(
        &mut self,
        mocked: &Mocked,
        api_key: Option<&str>,
        base_url: Option<&str>,
    ) -> String {
        let body = json!({
            "name": mocked.name,
            "kind": mocked.kind,
            "base_url": base_url.map_or_else(|| format!("{}{}", self.wiremock_url, mocked.root), str::to_owned),
            "api_key": api_key.unwrap_or(&mocked.key),
        });
        let answer = self
            .call(reqwest::Method::POST, "/v1/llm/providers", Some(body))
            .await;
        view(&answer)
            .providers
            .into_iter()
            .find(|provider| provider.name == mocked.name)
            .map(|provider| provider.id)
            .expect("the provider registered")
    }

    /// Gives a provider a new URL and no new key.
    async fn move_to(&mut self, provider_id: &str, mocked: &Mocked, base_url: &str) {
        let body = json!({"name": mocked.name, "base_url": base_url, "api_key": null});
        let answer = self
            .call(
                reqwest::Method::PUT,
                &format!("/v1/llm/providers/{provider_id}"),
                Some(body),
            )
            .await;
        view(&answer);
    }

    async fn assign(&mut self, task: &str, provider_id: &str, model: &str) {
        let body = json!({"provider_id": provider_id, "model": model});
        let answer = self
            .call(
                reqwest::Method::PUT,
                &format!("/v1/llm/tasks/{task}"),
                Some(body),
            )
            .await;
        view(&answer);
    }

    async fn models(&mut self, provider_id: &str) -> Answer {
        self.call(
            reqwest::Method::GET,
            &format!("/v1/llm/providers/{provider_id}/models"),
            None,
        )
        .await
    }

    /// `POST /v1/llm/models`: a connection that may not be saved.
    async fn list_models(
        &mut self,
        kind: &str,
        base_url: &str,
        api_key: Option<&str>,
        provider_id: Option<&str>,
    ) -> Answer {
        let body = json!({"kind": kind, "base_url": base_url, "api_key": api_key, "provider_id": provider_id});
        self.call(reqwest::Method::POST, "/v1/llm/models", Some(body))
            .await
    }

    async fn test(&mut self, provider_id: &str, model: &str) -> ConnectionTestResult {
        let body = json!({"provider_id": provider_id, "model": model});
        let answer = self
            .call(reqwest::Method::POST, "/v1/llm/test", Some(body))
            .await;
        assert_eq!(answer.status, 200, "{}", answer.text);
        serde_json::from_str(&answer.text).expect("a connection test result")
    }

    /// A started session: `session.start` sent, `session.ready` received.
    async fn conversation(&self) -> Conversation {
        let url = format!("ws://{}/ws/session", self.process.address);
        let mut conversation = Conversation {
            socket: open(&url, &[]).await,
        };
        conversation
            .socket
            .send_json(&json!({"type": "session.start", "v": 1}))
            .await;
        conversation
            .until(|events| !events.is_empty(), "session.ready")
            .await;
        conversation
    }

    /// What the api logged (`api.log` at DEBUG) and printed.
    fn logged(&self) -> String {
        format!("{}\n{}", self.process.api_log(), self.process.stderr())
    }
}

fn view(answer: &Answer) -> LlmSettingsView {
    assert_eq!(answer.status, 200, "{}", answer.text);
    serde_json::from_str(&answer.text).expect("a settings view")
}

fn models_of(answer: &Answer) -> Vec<String> {
    assert_eq!(answer.status, 200, "{}", answer.text);
    serde_json::from_str::<ModelList>(&answer.text)
        .expect("a model list")
        .models
}

fn sorted<T: Ord>(mut items: Vec<T>) -> Vec<T> {
    items.sort();
    items
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

// ---------------------------------------------------------------- tests

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs Docker"]
async fn each_task_reaches_its_own_provider_and_model() {
    // test_task_routing.py:570-602, without the Notes task (milestone 3).
    let wiremock = WireMock::start().await;
    for mocked in [anthropic(), openai()] {
        mocked.refuses_other_keys(&wiremock).await;
    }
    anthropic().serves(&wiremock, "m-conv", REPLY).await;
    openai()
        .serves(&wiremock, "m-corr", &correction().to_string())
        .await;
    let mut api = Api::start(&wiremock, false);
    let conversation_id = api.register(&anthropic(), None, None).await;
    api.assign("conversation", &conversation_id, "m-conv").await;
    let corrections_id = api.register(&openai(), None, None).await;
    api.assign("corrections", &corrections_id, "m-corr").await;

    let mut session = api.conversation().await;
    let events = session
        .turn(LEARNER_SAID, &["turn.metrics", "correction"])
        .await;
    session.end().await;

    let ready = session.ready();
    assert_eq!(
        (ready.provider.as_str(), ready.model.as_str()),
        (anthropic().name, "m-conv")
    );
    let replies: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            ServerEvent::AssistantTextDone(done) => Some(done.text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(replies, [REPLY]);
    let corrections: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            ServerEvent::Correction(correction) => Some(correction.clone()),
            _ => None,
        })
        .collect();
    let [correction] = &corrections[..] else {
        panic!("one correction: {corrections:?}");
    };
    assert_eq!(correction.corrected, "I went to the beach");
    let suggestions: Vec<&str> = correction
        .items
        .iter()
        .map(|item| item.suggestion.as_str())
        .collect();
    assert_eq!(suggestions, ["went"]);
    let chats: Vec<(String, String, Option<String>)> = wiremock
        .journal()
        .await
        .iter()
        .filter(|seen| seen.task() != "notes")
        .map(|seen| (seen.task().to_owned(), seen.path().to_owned(), seen.model()))
        .collect();
    assert_eq!(
        sorted(chats),
        [
            (
                "conversation".to_owned(),
                "/anthropic/v1/messages".to_owned(),
                Some("m-conv".to_owned())
            ),
            (
                "corrections".to_owned(),
                "/openai/v1/chat/completions".to_owned(),
                Some("m-corr".to_owned())
            ),
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs Docker"]
#[allow(clippy::too_many_lines, reason = "one Python test, step by step")]
async fn keys_go_only_to_their_own_url() {
    // test_task_routing.py:623-691: every request the api makes, through every path that sends a
    // key, carries only the key of the server it reaches, or none. A URL change without a new
    // key drops the key, and a saved key is never reused for another preset or URL.
    let wiremock = WireMock::start().await;
    let everyone = [environment(), custom(), openai(), anthropic(), ollama()];
    for mocked in &everyone {
        mocked.refuses_other_keys(&wiremock).await;
        mocked
            .serves(&wiremock, &format!("m-{}", mocked.owner), REPLY)
            .await;
        mocked
            .serves(
                &wiremock,
                &format!("m-{}-corrections", mocked.owner),
                &correction().to_string(),
            )
            .await;
        mocked
            .lists(&wiremock, &[&format!("m-{}", mocked.owner)])
            .await;
    }
    let mut api = Api::start(&wiremock, true);
    let mut ids: BTreeMap<&str, String> =
        BTreeMap::from([("environment", ENVIRONMENT_PROVIDER_ID.to_owned())]);
    for mocked in [custom(), openai(), anthropic(), ollama()] {
        let id = api.register(&mocked, None, None).await;
        ids.insert(mocked.owner, id);
    }
    let elsewhere = format!("{}/elsewhere", wiremock.base_url);

    // Model lists and connection tests, for every provider.
    for (owner, provider_id) in ids.clone() {
        api.models(&provider_id).await;
        api.test(&provider_id, &format!("m-{owner}")).await;
    }
    // A key is reused for its own provider's preset and URL only.
    for mocked in registered() {
        let id = ids[mocked.owner].clone();
        api.list_models(mocked.kind, &mocked.base_url(&wiremock), None, Some(&id))
            .await;
        api.list_models(
            mocked.kind,
            &format!("{elsewhere}{}", mocked.root),
            None,
            Some(&id),
        )
        .await;
    }
    let anthropic_id = ids["anthropic"].clone();
    api.list_models(
        "anthropic_compatible",
        &anthropic().base_url(&wiremock),
        None,
        Some(&anthropic_id),
    )
    .await;
    // A provider moved to another URL without a new key has no key there.
    let custom_id = ids["custom"].clone();
    api.move_to(
        &custom_id,
        &custom(),
        &format!("{}/moved/v1", wiremock.base_url),
    )
    .await;
    api.models(&custom_id).await;
    api.test(&custom_id, "m-custom").await;
    // Conversations, with every provider on a task.
    for (conversation, corrections) in [(anthropic(), openai()), (ollama(), environment())] {
        let id = ids[conversation.owner].clone();
        api.assign("conversation", &id, &format!("m-{}", conversation.owner))
            .await;
        let id = ids[corrections.owner].clone();
        api.assign(
            "corrections",
            &id,
            &format!("m-{}-corrections", corrections.owner),
        )
        .await;
        let mut session = api.conversation().await;
        session
            .turn(LEARNER_SAID, &["turn.metrics", "correction"])
            .await;
        session.end().await;
    }

    let mut secrets: BTreeMap<String, String> = everyone
        .iter()
        .map(|mocked| (mocked.key.clone(), mocked.owner.to_owned()))
        .collect();
    secrets.extend(
        stray_variables()
            .into_iter()
            .map(|(name, value)| (value, format!("${name}"))),
    );
    let journal = wiremock.journal().await;
    let misdirected: Vec<(String, String, String)> = journal
        .iter()
        .flat_map(|seen| {
            let carried = [seen.url.clone(), seen.body.clone()]
                .into_iter()
                .chain(seen.headers.values().cloned())
                .collect::<Vec<_>>()
                .join(" ");
            secrets
                .iter()
                .filter(move |(secret, whose)| {
                    carried.contains(secret.as_str()) && whose.as_str() != seen.prefix()
                })
                .map(|(_, whose)| (seen.method.clone(), seen.path().to_owned(), whose.clone()))
                .collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(misdirected, []);
    let unknown: Vec<(String, String)> = journal
        .iter()
        .flat_map(|seen| {
            seen.credentials()
                .into_iter()
                .filter(|credential| !secrets.contains_key(credential) && credential != NO_KEY)
                .map(|_| (seen.method.clone(), seen.path().to_owned()))
                .collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(unknown, []);
    // Not vacuous: each key reached its own server; the moved provider, the other URLs and the
    // other preset (`anthropic_compatible` at Anthropic's URL) got no key.
    let with_own_key: BTreeSet<&str> = journal
        .iter()
        .filter(|seen| !seen.credentials().is_empty() && seen.status == 200)
        .map(Seen::prefix)
        .collect();
    assert!(
        with_own_key.is_superset(&BTreeSet::from([
            "environment",
            "openai",
            "anthropic",
            "ollama",
            "custom",
        ])),
        "{with_own_key:?}"
    );
    let without_key: BTreeSet<&str> = journal
        .iter()
        .filter(|seen| {
            seen.credentials()
                .iter()
                .all(|credential| credential == NO_KEY)
        })
        .map(Seen::prefix)
        .collect();
    assert_eq!(
        without_key,
        BTreeSet::from(["moved", "elsewhere", "anthropic"])
    );
    let tasks: BTreeSet<(&str, &str)> = journal
        .iter()
        .filter(|seen| seen.method == "POST")
        .map(|seen| (seen.task(), seen.prefix()))
        .collect();
    assert!(
        tasks.is_superset(&BTreeSet::from([
            ("conversation", "anthropic"),
            ("corrections", "openai"),
            ("conversation", "ollama"),
            ("corrections", "environment"),
        ])),
        "{tasks:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs Docker"]
async fn model_lists_come_from_the_right_provider() {
    // test_task_routing.py:702-731: saved providers (with their saved key) and unsaved
    // connections (with the key typed) list their own server's models, each through its
    // protocol's model list.
    let lists: BTreeMap<&str, [&str; 2]> = BTreeMap::from([
        ("environment", ["m-env-small", "m-env"]),
        ("openai", ["gpt-mock-b", "gpt-mock-a"]),
        ("anthropic", ["claude-mock-b", "claude-mock-a"]),
        ("ollama", ["qwen-mock:0.5b", "llama-mock:1b"]),
    ]);
    let wiremock = WireMock::start().await;
    for mocked in [environment(), openai(), anthropic(), ollama()] {
        mocked.refuses_other_keys(&wiremock).await;
        mocked.lists(&wiremock, &lists[mocked.owner]).await;
    }
    let mut api = Api::start(&wiremock, false);
    let mut ids: BTreeMap<&str, String> =
        BTreeMap::from([("environment", ENVIRONMENT_PROVIDER_ID.to_owned())]);
    for mocked in registered() {
        let id = api.register(&mocked, None, None).await;
        ids.insert(mocked.owner, id);
    }

    let mut saved = BTreeMap::new();
    for (owner, provider_id) in ids.clone() {
        let answer = api.models(&provider_id).await;
        saved.insert(owner, models_of(&answer));
    }
    let mut unsaved = BTreeMap::new();
    for mocked in registered() {
        let answer = api
            .list_models(
                mocked.kind,
                &mocked.base_url(&wiremock),
                Some(&mocked.key),
                None,
            )
            .await;
        unsaved.insert(mocked.owner, models_of(&answer));
    }

    let expected: BTreeMap<&str, Vec<String>> = lists
        .iter()
        .map(|(owner, models)| (*owner, sorted(strings(models))))
        .collect();
    assert_eq!(saved, expected);
    let expected_unsaved: BTreeMap<&str, Vec<String>> = expected
        .iter()
        .filter(|(owner, _)| **owner != "environment")
        .map(|(owner, models)| (*owner, models.clone()))
        .collect();
    assert_eq!(unsaved, expected_unsaved);
    let asked: BTreeSet<(String, String, u16)> = wiremock
        .journal()
        .await
        .iter()
        .map(|seen| (seen.method.clone(), seen.path().to_owned(), seen.status))
        .collect();
    let get = |path: &str| ("GET".to_owned(), path.to_owned(), 200);
    assert_eq!(
        asked,
        BTreeSet::from([
            get("/environment/v1/models"),
            get("/openai/v1/models"),
            get("/anthropic/v1/models"),
            get("/ollama/api/tags"),
        ])
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs Docker"]
async fn provider_errors_map_to_reasons() {
    // test_task_routing.py:734-769, each provider and reason: through `POST /v1/llm/test`, 401 is
    // `auth`, 404 `not_found`, 429 `rate_limited`, and a refused connection `connection`, on
    // every protocol. A failed test is a result, not an error.
    let wiremock = WireMock::start().await;
    for mocked in registered() {
        for reason in ["auth", "not_found", "rate_limited", "connection"] {
            let case = format!("{} {reason}", mocked.owner);
            wiremock.reset().await;
            mocked.refuses_other_keys(&wiremock).await;
            mocked
                .fails(&wiremock, 404, "model m-404 not found", Some("m-404"))
                .await;
            mocked
                .fails(&wiremock, 429, "too many requests", Some("m-429"))
                .await;
            let mut api = Api::start(&wiremock, false);
            let refused = format!("{}{}", refused_url(), mocked.root);

            let result = match reason {
                "auth" => {
                    let id = api.register(&mocked, Some(&wrong_key()), None).await;
                    api.test(&id, "m-any").await
                }
                "not_found" => {
                    let id = api.register(&mocked, None, None).await;
                    api.test(&id, "m-404").await
                }
                "rate_limited" => {
                    let id = api.register(&mocked, None, None).await;
                    api.test(&id, "m-429").await
                }
                _ => {
                    let id = api.register(&mocked, None, Some(&refused)).await;
                    api.test(&id, "m-any").await
                }
            };

            assert!(!result.ok, "{case}");
            assert_eq!(
                (result.reply.as_deref(), result.latency_ms),
                (None, None),
                "{case}"
            );
            let answered: BTreeSet<(String, u16)> = wiremock
                .journal()
                .await
                .iter()
                .map(|seen| (seen.path().to_owned(), seen.status))
                .collect();
            if reason == "connection" {
                let error = result.error.unwrap_or_default();
                assert!(
                    error.starts_with(&format!("Could not connect to {refused}")),
                    "{case}: {error}"
                );
                assert_eq!(answered, BTreeSet::new(), "{case}");
            } else {
                let status = match reason {
                    "auth" => 401,
                    "not_found" => 404,
                    _ => 429,
                };
                assert_eq!(
                    result.error.as_deref(),
                    Some(reason_message(reason)),
                    "{case}"
                );
                assert_eq!(
                    answered,
                    BTreeSet::from([(mocked.chat_path(), status)]),
                    "{case}"
                );
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs Docker"]
async fn corrections_401_sends_corrections_failed_once() {
    // test_task_routing.py:772-802: corrections run on a provider whose key is refused. Over two
    // turns, the conversation replies both times, corrections are asked both times, and the
    // learner is told once.
    let wiremock = WireMock::start().await;
    for mocked in [anthropic(), openai()] {
        mocked.refuses_other_keys(&wiremock).await;
    }
    anthropic().serves(&wiremock, "m-conv", REPLY).await;
    // Never reached: wrong key.
    openai()
        .serves(&wiremock, "m-corr", &correction().to_string())
        .await;
    let mut api = Api::start(&wiremock, false);
    let conversation_id = api.register(&anthropic(), None, None).await;
    api.assign("conversation", &conversation_id, "m-conv").await;
    let corrections_id = api.register(&openai(), Some(&wrong_key()), None).await;
    api.assign("corrections", &corrections_id, "m-corr").await;
    let corrections_asked = |journal: &[Seen]| -> Vec<(Option<String>, u16)> {
        journal
            .iter()
            .filter(|seen| seen.prefix() == "openai")
            .map(|seen| (seen.model(), seen.status))
            .collect()
    };

    let mut session = api.conversation().await;
    session
        .turn(LEARNER_SAID, &["turn.metrics", "error:corrections_failed"])
        .await;
    session
        .turn("Yesterday I go to the cinema", &["turn.metrics"])
        .await;
    wiremock
        .eventually(
            |journal| corrections_asked(journal).len() == 2,
            "the second turn's corrections",
        )
        .await;
    session.drain().await;
    session.end().await;

    let events = session.events();
    let errors: Vec<(String, String)> = events
        .iter()
        .filter_map(|event| match event {
            ServerEvent::ErrorEvent(error) => Some((code_name(error.code), error.message.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        errors,
        [(
            code_name(ErrorCode::CorrectionsFailed),
            CORRECTIONS_FAILED.to_owned()
        )]
    );
    let replies: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            ServerEvent::AssistantTextDone(done) => Some(done.text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(replies, [REPLY, REPLY]);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, ServerEvent::Correction(_)))
    );
    assert_eq!(
        corrections_asked(&wiremock.journal().await),
        [
            (Some("m-corr".to_owned()), 401),
            (Some("m-corr".to_owned()), 401)
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs Docker"]
#[allow(clippy::too_many_lines, reason = "one Python test, step by step")]
async fn a_provider_echoing_the_key_never_gets_it_out() {
    // test_task_routing.py:805-877, each status: every provider repeats the key it was sent in
    // its error body, as some proxies do. The errors still reach the user, with the key
    // replaced, through connection tests, model lists (saved and typed in), both tasks of a
    // conversation, and the log.
    let wiremock = WireMock::start().await;
    for status in [400, 500] {
        wiremock.reset().await;
        let echoing = [environment(), openai(), anthropic(), ollama()];
        for mocked in &echoing {
            mocked
                .fails(
                    &wiremock,
                    status,
                    &format!("Invalid API key provided: {}", mocked.key),
                    None,
                )
                .await;
        }
        let mut api = Api::start(&wiremock, false);
        let mut ids: Vec<(&str, String)> =
            vec![("environment", ENVIRONMENT_PROVIDER_ID.to_owned())];
        for mocked in registered() {
            let id = api.register(&mocked, None, None).await;
            ids.push((mocked.owner, id));
        }

        let mut tests = BTreeMap::new();
        for (owner, provider_id) in &ids {
            tests.insert(*owner, api.test(provider_id, "m-any").await);
        }
        let mut lists = Vec::new();
        for (_, provider_id) in &ids {
            lists.push(api.models(provider_id).await);
        }
        for mocked in registered() {
            lists.push(
                api.list_models(
                    mocked.kind,
                    &mocked.base_url(&wiremock),
                    Some(&mocked.key),
                    None,
                )
                .await,
            );
        }
        let mut sessions = Vec::new();
        for (conversation, corrections) in [(anthropic(), openai()), (ollama(), environment())] {
            let id = ids
                .iter()
                .find(|(owner, _)| *owner == conversation.owner)
                .map(|(_, id)| id.clone())
                .expect("the conversation's provider");
            api.assign("conversation", &id, "m-conv").await;
            let id = ids
                .iter()
                .find(|(owner, _)| *owner == corrections.owner)
                .map(|(_, id)| id.clone())
                .expect("the corrections' provider");
            api.assign("corrections", &id, "m-corr").await;
            let mut session = api.conversation().await;
            session
                .turn(
                    LEARNER_SAID,
                    &["error:llm_failed", "error:corrections_failed"],
                )
                .await;
            session.end().await;
            sessions.push(session);
        }
        api.view().await;

        let mut places: Vec<(String, String)> = api.responses.clone();
        for (number, session) in sessions.iter().enumerate() {
            for (index, frame) in session.frames().iter().enumerate() {
                places.push((
                    format!("WebSocket session {number}, frame {index}"),
                    frame.clone(),
                ));
            }
        }
        places.push(("the api's log".to_owned(), api.logged()));
        let leaks: Vec<(String, &str)> = places
            .iter()
            .flat_map(|(place, text)| {
                echoing
                    .iter()
                    .filter(|mocked| text.contains(&mocked.key))
                    .map(|mocked| (place.clone(), mocked.owner))
                    .collect::<Vec<_>>()
            })
            .collect();
        assert_eq!(leaks, [], "status {status}");
        // Not vacuous: the provider's own words, key replaced, reached the user everywhere.
        let redacted: BTreeMap<&str, bool> = tests
            .iter()
            .map(|(owner, result)| {
                let error = result.error.as_deref().unwrap_or_default();
                (*owner, !result.ok && error.contains("[API key]"))
            })
            .collect();
        assert!(
            redacted.values().all(|redacted| *redacted),
            "status {status}: {redacted:?}"
        );
        assert_eq!(redacted.len(), 4, "status {status}");
        let listed: Vec<(u16, bool)> = lists
            .iter()
            .map(|answer| (answer.status, answer.text.contains("[API key]")))
            .collect();
        assert_eq!(listed, [(502, true); 7], "status {status}");
        let failures: Vec<String> = sessions
            .iter()
            .flat_map(Conversation::events)
            .filter_map(|event| match event {
                ServerEvent::ErrorEvent(error) if error.message.contains("[API key]") => {
                    Some(code_name(error.code))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            sorted(failures),
            strings(&[
                "corrections_failed",
                "corrections_failed",
                "llm_failed",
                "llm_failed"
            ]),
            "status {status}"
        );
        assert!(
            api.logged().contains("[API key]"),
            "status {status}: nothing logged"
        );
    }
}
