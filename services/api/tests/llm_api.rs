//! `/v1/llm/*` end to end, as `tests/integration/test_llm_api.py` has it: the real service, chat
//! adapters (`HttpChatModelFactory`) and SQL store, over HTTP; the providers are wiremock servers.
//!
//! Every test of that file is here, with its name. What changes:
//! - Python told the fake providers apart by host (`ollama.com`, `api.anthropic.com`, `llm`,
//!   `<status>.echo.example`) behind one mock transport. Here each is its own server on
//!   `127.0.0.1`, and its URL stands for the host: `OLLAMA_CLOUD_URL` is the fake ollama.com's,
//!   the environment's `http://llm:8080/v1` is the fake llama.cpp's `/v1`. The one call Python
//!   sent to the real `api.openai.com` URL (through the mock) goes to a server that knows nothing
//!   (404), so nothing leaves the machine.
//! - Python's adapters had `max_retries=0`; the Rust adapters always retry once (408, 409, 429,
//!   5xx), as production did, so a provider answering 500 is asked twice.
//! - Logs: the server's own threads are captured (`TestApp::logs`); reqwest and hyper log
//!   through the `log` crate, which nothing bridges into `tracing` here.
//! - `test_an_empty_v0003_database_starts_on_the_environment`: every v0.2 database is a
//!   `SQLCipher` file, which the Rust api moves aside; the environment then applies.
//!
//! Every JSON answer is also checked against the committed `OpenAPI` document when the app is
//! dropped (`support::TestApp`).

mod http_support;
mod support;

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http_support::{
    Reply, SERVING_TARGET, TestApp, container_of, learner_environment, quiet_speech,
    response_schema, settings_in, spawn_app, validator_for,
};
use rusqlite::types::Value as SqlValue;
use serde_json::{Value, json};
use support::{MemorySpeechRepository, sequential_ids};
use tempfile::TempDir;
use url::Url;
use vt_api::adapters::chat_factory::HttpChatModelFactory;
use vt_api::adapters::http_client::client_with;
use vt_api::adapters::secret_key::{KeySource, MasterKey, generate, load_master_key};
use vt_api::adapters::sql::database::{Database, open_database};
use vt_api::adapters::sql::learner_profile::SqlLearnerProfileRepository;
use vt_api::adapters::sql::llm_config::{SqlLlmConfigRepository, key_context};
use vt_api::config::Settings;
use vt_api::container::{Container, Resources, build_container};
use vt_api::domain::llm::{environment_config, presets};
use vt_api::secret::Secret;
use vt_api::services::learner::LearnerService;
use vt_api::services::llm::{LlmDeps, LlmService};
use vt_contracts::learner::Source;
use vt_contracts::llm::{
    ConnectionTestResult, ENVIRONMENT_PROVIDER_ID, LlmSettingsView, LlmTask, ModelList,
    ProblemDetail, ProviderInfo, ProviderKind, RegisteredProviderView, TaskView,
};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const ENV_MODEL: &str = "gemma-3-4b-it-q4";
/// Only ever refused before any call (422): the URL is never reached.
const OPENAI_URL: &str = "https://api.openai.com/v1";

const FAKE_KEY: &str = concat!("fake", "fake", "fake", "3456"); // ollama.com's
const ANTHROPIC_KEY: &str = concat!("fake", "fake", "fake", "7890"); // api.anthropic.com's
const WRONG_KEY: &str = concat!("nope", "nope", "nope", "0000"); // nobody's
const KEYS: [(&str, &str); 3] = [
    ("ollama.com", FAKE_KEY),
    ("anthropic", ANTHROPIC_KEY),
    ("wrong", WRONG_KEY),
];
const ENV_SECRET: &str = concat!("envy", "envy", "envy", "1357"); // VT_LLM_API_KEY's

const READ_ONLY: &str =
    "The environment's provider comes from the VT_LLM_* variables and cannot be changed here.";
const REJECTED_KEY: &str = "The provider rejected the API key (HTTP 401).";

/// The adapters' HTTP client in these tests: long enough for a retry after a 500.
const PATIENT: Duration = Duration::from_secs(30);

/// One character over the limit.
fn long_key() -> String {
    format!("{FAKE_KEY}{}", "k".repeat(501 - FAKE_KEY.len()))
}

/// Refused for the space inside.
fn spaced_key() -> String {
    format!("{} {}", &FAKE_KEY[..8], &FAKE_KEY[8..])
}

// ---------------------------------------------------------------- views

fn environment_provider(env_url: &str) -> RegisteredProviderView {
    RegisteredProviderView {
        id: ENVIRONMENT_PROVIDER_ID.to_owned(),
        name: "OpenAI-compatible (environment)".to_owned(),
        kind: ProviderKind::OpenaiCompatible,
        base_url: env_url.to_owned(),
        api_key_set: false,
        api_key_hint: None,
        from_environment: true,
    }
}

fn task(task: LlmTask, provider_id: &str, model: &str) -> TaskView {
    TaskView {
        task,
        provider_id: Some(provider_id.to_owned()),
        model: Some(model.to_owned()),
        same_as_conversation: false,
    }
}

fn following(task: LlmTask) -> TaskView {
    TaskView {
        task,
        provider_id: None,
        model: None,
        same_as_conversation: true,
    }
}

/// Notes and Material, as long as nobody gives them their own provider.
fn following_notes_and_material() -> Vec<TaskView> {
    vec![following(LlmTask::Notes), following(LlmTask::Material)]
}

fn environment_view(env_url: &str) -> LlmSettingsView {
    LlmSettingsView {
        source: Source::Environment,
        providers: vec![environment_provider(env_url)],
        tasks: vec![
            task(LlmTask::Conversation, ENVIRONMENT_PROVIDER_ID, ENV_MODEL),
            following(LlmTask::Corrections),
            following(LlmTask::Notes),
            following(LlmTask::Material),
        ],
    }
}

fn provider_view(
    id: &str,
    name: &str,
    kind: ProviderKind,
    base_url: &str,
) -> RegisteredProviderView {
    RegisteredProviderView {
        id: id.to_owned(),
        name: name.to_owned(),
        kind,
        base_url: base_url.to_owned(),
        api_key_set: false,
        api_key_hint: None,
        from_environment: false,
    }
}

fn keyed(view: RegisteredProviderView, hint: &str) -> RegisteredProviderView {
    RegisteredProviderView {
        api_key_set: true,
        api_key_hint: Some(hint.to_owned()),
        ..view
    }
}

/// `base` with the fields of `extra` added (Python's `{**base, **extra}`).
fn with(base: &Value, extra: &Value) -> Value {
    let mut merged = base.clone();
    for (name, value) in extra.as_object().expect("an object to add") {
        merged[name] = value.clone();
    }
    merged
}

// ---------------------------------------------------------------- fake providers

/// One request a fake provider received.
#[derive(Debug, Clone)]
struct Seen {
    /// The host it stands for (`ollama.com`, `500.echo.example`…).
    host: String,
    path: String,
    query: Option<String>,
    headers: http::HeaderMap,
    body: Vec<u8>,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }

    /// The key it carried: `x-api-key`, else the bearer token.
    fn key(&self) -> String {
        self.header("x-api-key").map_or_else(
            || {
                let authorization = self.header("authorization").unwrap_or_default();
                authorization
                    .strip_prefix("Bearer ")
                    .unwrap_or(authorization)
                    .to_owned()
            },
            str::to_owned,
        )
    }
}

type Answer = Box<dyn Fn(&Request) -> ResponseTemplate + Send + Sync>;

/// A provider that records what it receives and answers as `answer` says.
struct Fake {
    host: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    answer: Answer,
}

impl Respond for Fake {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        self.seen.lock().expect("the providers' log").push(Seen {
            host: self.host.clone(),
            path: request.url.path().to_owned(),
            query: request.url.query().map(str::to_owned),
            headers: request.headers.clone(),
            body: request.body.clone(),
        });
        (self.answer)(request)
    }
}

fn header<'a>(request: &'a Request, name: &str) -> Option<&'a str> {
    request
        .headers
        .get(name)
        .and_then(|value| value.to_str().ok())
}

/// A stream of server-sent events: `event:` when named, then `data:`.
fn sse(events: &[(Option<&str>, Value)]) -> ResponseTemplate {
    let mut body = String::new();
    for (event, data) in events {
        if let Some(event) = event {
            writeln!(body, "event: {event}").expect("a String takes any text");
        }
        let data = data
            .as_str()
            .map_or_else(|| data.to_string(), str::to_owned);
        write!(body, "data: {data}\n\n").expect("a String takes any text");
    }
    ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
}

fn chat_completion(model: &str, text: &str) -> ResponseTemplate {
    let chunk = json!({
        "id": "c", "object": "chat.completion.chunk", "created": 0, "model": model,
        "choices": [{"index": 0, "delta": {"content": text}, "finish_reason": null}],
    });
    sse(&[(None, chunk), (None, json!("[DONE]"))])
}

/// ollama.com: needs its key, lists models at /api/tags, chats over /v1.
fn ollama_cloud(request: &Request) -> ResponseTemplate {
    if header(request, "authorization") != Some(&format!("Bearer {FAKE_KEY}")) {
        return ResponseTemplate::new(401).set_body_json(json!({"error": "unauthorized"}));
    }
    if request.url.path() == "/api/tags" {
        return ResponseTemplate::new(200)
            .set_body_json(json!({"models": [{"name": "gpt-oss:120b"}]}));
    }
    chat_completion("gpt-oss:120b", "Hello, learner!")
}

/// api.anthropic.com: needs its key (`x-api-key`), lists models, streams Messages.
fn anthropic(request: &Request) -> ResponseTemplate {
    if header(request, "x-api-key") != Some(ANTHROPIC_KEY) {
        let error = json!({"type": "authentication_error", "message": "invalid x-api-key"});
        return ResponseTemplate::new(401).set_body_json(json!({"type": "error", "error": error}));
    }
    if request.url.path() == "/v1/models" {
        let models = ["claude-sonnet-5-5", "claude-haiku-5-5"];
        let data: Vec<Value> = models
            .iter()
            .map(|id| {
                json!({"id": id, "type": "model", "display_name": id,
                       "created_at": "2026-01-01T00:00:00Z"})
            })
            .collect();
        return ResponseTemplate::new(200).set_body_json(json!({
            "data": data, "has_more": false, "first_id": models[0], "last_id": models[1],
        }));
    }
    let message = json!({
        "id": "msg_1", "type": "message", "role": "assistant", "content": [],
        "model": "claude-sonnet-5-5", "stop_reason": null, "stop_sequence": null,
        "usage": {"input_tokens": 10, "output_tokens": 1},
    });
    sse(&[
        (
            Some("message_start"),
            json!({"type": "message_start", "message": message}),
        ),
        (
            Some("content_block_start"),
            json!({"type": "content_block_start", "index": 0,
                   "content_block": {"type": "text", "text": ""}}),
        ),
        (
            Some("content_block_delta"),
            json!({"type": "content_block_delta", "index": 0,
                   "delta": {"type": "text_delta", "text": "Glad to hear it."}}),
        ),
        (
            Some("content_block_stop"),
            json!({"type": "content_block_stop", "index": 0}),
        ),
        (
            Some("message_delta"),
            json!({"type": "message_delta",
                   "delta": {"stop_reason": "end_turn", "stop_sequence": null},
                   "usage": {"output_tokens": 4}}),
        ),
        (Some("message_stop"), json!({"type": "message_stop"})),
    ])
}

/// The environment's llama.cpp: no key.
fn llama_cpp(request: &Request) -> ResponseTemplate {
    if request.url.path() == "/v1/models" {
        let model =
            json!({"id": ENV_MODEL, "object": "model", "created": 0, "owned_by": "llamacpp"});
        return ResponseTemplate::new(200)
            .set_body_json(json!({"object": "list", "data": [model]}));
    }
    chat_completion(ENV_MODEL, "Hi from llama.cpp!")
}

/// A provider that quotes the key it was sent in its error body (some proxies do).
fn echoes_the_key(request: &Request, status: u16) -> ResponseTemplate {
    let key = header(request, "x-api-key")
        .or_else(|| header(request, "authorization"))
        .unwrap_or_default();
    let message = format!("Invalid API key provided: {key}");
    if request.url.path() == "/api/tags" {
        // Ollama's model list: read as plain text
        return ResponseTemplate::new(status).set_body_string(message);
    }
    if header(request, "x-api-key").is_some() {
        // the Messages API
        let error = json!({"type": "invalid_request_error", "message": message});
        return ResponseTemplate::new(status)
            .set_body_json(json!({"type": "error", "error": error}));
    }
    let error =
        json!({"message": message, "type": "invalid_request_error", "code": "invalid_api_key"});
    ResponseTemplate::new(status).set_body_json(json!({"error": error}))
}

/// Every provider the tests reach, each on its own server; records every request.
struct FakeProviders {
    ollama_cloud: MockServer,
    anthropic: MockServer,
    llama_cpp: MockServer,
    nobody: MockServer,
    echo: Vec<(u16, MockServer)>,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl FakeProviders {
    async fn start() -> Self {
        let seen = Arc::new(Mutex::new(Vec::new()));
        Self {
            ollama_cloud: serve("ollama.com", &seen, Box::new(ollama_cloud)).await,
            anthropic: serve("api.anthropic.com", &seen, Box::new(anthropic)).await,
            llama_cpp: serve("llm", &seen, Box::new(llama_cpp)).await,
            nobody: serve("nobody", &seen, Box::new(|_| ResponseTemplate::new(404))).await,
            echo: Vec::new(),
            seen,
        }
    }

    /// `https://ollama.com`'s stand-in.
    fn ollama_cloud_url(&self) -> String {
        self.ollama_cloud.uri()
    }

    /// `https://api.anthropic.com`'s stand-in.
    fn anthropic_url(&self) -> String {
        self.anthropic.uri()
    }

    /// `http://llm:8080/v1`'s stand-in: the environment's provider.
    fn env_url(&self) -> String {
        format!("{}/v1", self.llama_cpp.uri())
    }

    /// A server that knows nothing (`https://api.openai.com/v1`'s stand-in where it is reached).
    fn nobody_url(&self) -> String {
        format!("{}/v1", self.nobody.uri())
    }

    /// `https://<status>.echo.example`'s stand-in: answers every request with `status` and the
    /// key it was sent.
    async fn add_echo(&mut self, status: u16) -> String {
        let server = serve(
            &format!("{status}.echo.example"),
            &self.seen,
            Box::new(move |request| echoes_the_key(request, status)),
        )
        .await;
        let url = server.uri();
        self.echo.push((status, server));
        url
    }

    fn ollama_cloud_json(&self) -> Value {
        json!({"kind": "ollama_cloud", "base_url": self.ollama_cloud_url()})
    }

    fn requests(&self) -> Vec<Seen> {
        self.seen.lock().expect("the providers' log").clone()
    }

    fn last_request(&self) -> Seen {
        self.requests().pop().expect("a request reached a provider")
    }

    /// Which key went to which server.
    fn keys_by_host(&self) -> BTreeSet<(String, String)> {
        self.requests()
            .iter()
            .map(|seen| (seen.host.clone(), seen.key()))
            .collect()
    }
}

async fn serve(host: &str, seen: &Arc<Mutex<Vec<Seen>>>, answer: Answer) -> MockServer {
    let server = MockServer::start().await;
    let fake = Fake {
        host: host.to_owned(),
        seen: Arc::clone(seen),
        answer,
    };
    Mock::given(any()).respond_with(fake).mount(&server).await;
    server
}

// ---------------------------------------------------------------- fixtures

/// The app on the real service, adapters and database, and the fake providers.
struct Api {
    app: TestApp,
    providers: FakeProviders,
    container: Arc<Container>,
    _database: Arc<Database>,
    _folder: TempDir,
}

fn master_key() -> MasterKey {
    MasterKey {
        value: [9; 32],
        source: KeySource::Environment,
        location: "VT_SECRET_KEY".to_owned(),
    }
}

async fn client() -> Api {
    client_with_providers(FakeProviders::start().await)
}

fn client_with_providers(providers: FakeProviders) -> Api {
    let folder = TempDir::new().expect("a temporary folder");
    let url = format!(
        "sqlite:///{}",
        folder.path().join("voice-tutor.db").display()
    );
    let database = open_database(&url, &master_key()).expect("a fresh database");
    let llm = LlmService::new(LlmDeps {
        repository: Arc::new(SqlLlmConfigRepository::new(Arc::clone(&database))),
        chat_models: Arc::new(HttpChatModelFactory::new(client_with(false, PATIENT), None)),
        environment: environment_config(
            ProviderKind::OpenaiCompatible,
            &providers.env_url(),
            ENV_MODEL,
            Secret::default(),
            None,
        ),
        new_id: sequential_ids(),
        warm_up: None,
    });
    let learner = LearnerService::new(
        Arc::new(SqlLearnerProfileRepository::new(Arc::clone(&database))),
        learner_environment(),
        "es".to_owned(),
    );
    let container = Arc::new(container_of(
        Arc::new(llm),
        Arc::new(learner),
        quiet_speech(MemorySpeechRepository::new()),
    ));
    Api {
        app: spawn_app(&Settings::defaults(), Arc::clone(&container)),
        providers,
        container,
        _database: database,
        _folder: folder,
    }
}

fn view(response: &Reply) -> LlmSettingsView {
    assert_eq!(response.status, 200, "{}", response.text());
    response.parse()
}

impl Api {
    fn environment_view(&self) -> LlmSettingsView {
        environment_view(&self.providers.env_url())
    }

    async fn register(
        &self,
        name: &str,
        kind: &str,
        base_url: &str,
        api_key: Option<&str>,
    ) -> LlmSettingsView {
        let body = json!({"name": name, "kind": kind, "base_url": base_url, "api_key": api_key});
        view(&self.app.post("/v1/llm/providers", &body).await)
    }

    async fn register_ollama_cloud(&self, name: &str, api_key: &str) -> LlmSettingsView {
        let url = self.providers.ollama_cloud_url();
        self.register(name, "ollama_cloud", &url, Some(api_key))
            .await
    }

    async fn assign(&self, task: &str, provider_id: &str, model: &str) -> LlmSettingsView {
        let body = json!({"provider_id": provider_id, "model": model});
        view(&self.app.put(&format!("/v1/llm/tasks/{task}"), &body).await)
    }

    async fn settings(&self) -> LlmSettingsView {
        view(&self.app.get("/v1/llm/settings").await)
    }

    async fn test(&self, provider_id: &str, model: &str) -> Reply {
        let body = json!({"provider_id": provider_id, "model": model});
        self.app.post("/v1/llm/test", &body).await
    }
}

// ---------------------------------------------------------------- presets and settings

#[tokio::test]
async fn presets_route_replaces_providers_catalogue() {
    let api = client().await;

    let response = api.app.get("/v1/llm/presets").await;

    assert_eq!(response.status, 200);
    let listed = response.parse::<Vec<ProviderInfo>>();
    assert_eq!(listed.len(), 7);
    assert_eq!(
        listed.iter().map(|preset| preset.kind).collect::<Vec<_>>(),
        presets()
            .iter()
            .map(|preset| preset.kind)
            .collect::<Vec<_>>()
    );
    // The old catalogue route is gone: /providers only registers.
    assert_eq!(api.app.get("/v1/llm/providers").await.status, 405);
}

#[tokio::test]
async fn settings_start_from_the_environment() {
    let api = client().await;

    assert_eq!(api.settings().await, api.environment_view());
}

// ---------------------------------------------------------------- providers and tasks

#[tokio::test]
async fn register_two_providers_and_assign_tasks() {
    let api = client().await;
    let anthropic_url = api.providers.anthropic_url();
    let cloud_url = api.providers.ollama_cloud_url();
    api.register(
        "Anthropic at work",
        "anthropic",
        &anthropic_url,
        Some(ANTHROPIC_KEY),
    )
    .await;
    let registered = api.register_ollama_cloud("Ollama Cloud", FAKE_KEY).await;

    assert_eq!(registered.source, Source::Saved);
    assert_eq!(
        registered.providers,
        vec![
            environment_provider(&api.providers.env_url()),
            keyed(
                provider_view(
                    "p1",
                    "Anthropic at work",
                    ProviderKind::Anthropic,
                    &anthropic_url
                ),
                "…7890"
            ),
            keyed(
                provider_view("p2", "Ollama Cloud", ProviderKind::OllamaCloud, &cloud_url),
                "…3456"
            ),
        ]
    );

    api.assign("conversation", "p1", "claude-sonnet-5-5").await;
    let assigned = api.assign("corrections", "p2", "gpt-oss:120b").await;

    let mut expected = vec![
        task(LlmTask::Conversation, "p1", "claude-sonnet-5-5"),
        task(LlmTask::Corrections, "p2", "gpt-oss:120b"),
    ];
    expected.extend(following_notes_and_material());
    assert_eq!(assigned.tasks, expected);
    assert_eq!(api.settings().await, assigned);

    // Each provider answers a test with its own saved key, and no key reaches another server.
    for (provider_id, model, reply) in [
        ("p1", "claude-sonnet-5-5", "Glad to hear it."),
        ("p2", "gpt-oss:120b", "Hello, learner!"),
    ] {
        let result = api
            .test(provider_id, model)
            .await
            .parse::<ConnectionTestResult>();
        assert_eq!((result.ok, result.reply.as_deref()), (true, Some(reply)));
    }
    assert_eq!(
        api.providers.keys_by_host(),
        BTreeSet::from([
            ("api.anthropic.com".to_owned(), ANTHROPIC_KEY.to_owned()),
            ("ollama.com".to_owned(), FAKE_KEY.to_owned()),
        ])
    );
}

#[tokio::test]
async fn configure_ollama_cloud_from_scratch() {
    // The settings screen's flow: check the typed key, register the provider, test it, give it
    // the conversation, then list its models again without sending the key.
    let api = client().await;
    let cloud = api.providers.ollama_cloud_json();

    let checked = api
        .app
        .post(
            "/v1/llm/models",
            &with(&cloud, &json!({"api_key": FAKE_KEY})),
        )
        .await;
    assert_eq!(checked.parse::<ModelList>().models, vec!["gpt-oss:120b"]);

    let registered = api.register_ollama_cloud("Ollama Cloud", FAKE_KEY).await;
    assert_eq!(
        registered
            .providers
            .last()
            .expect("p1")
            .api_key_hint
            .as_deref(),
        Some("…3456")
    );

    let result = api
        .test("p1", "gpt-oss:120b")
        .await
        .parse::<ConnectionTestResult>();
    assert_eq!(
        (result.ok, result.reply.as_deref()),
        (true, Some("Hello, learner!"))
    );

    let saved = api.assign("conversation", "p1", "gpt-oss:120b").await;
    assert_eq!(
        saved.tasks[0],
        task(LlmTask::Conversation, "p1", "gpt-oss:120b")
    );

    // The edit form reuses the saved key for the same provider and URL, and only for it.
    let again = api
        .app
        .post(
            "/v1/llm/models",
            &with(&cloud, &json!({"provider_id": "p1"})),
        )
        .await;
    let anonymous = api.app.post("/v1/llm/models", &cloud).await;
    assert_eq!(again.status, 200, "{}", again.text());
    assert_eq!(anonymous.status, 502, "{}", anonymous.text());
    assert_eq!(api.settings().await, saved);
}

#[tokio::test]
async fn a_provider_that_needs_a_key_cannot_be_saved_without_one() {
    let api = client().await;

    let body = with(
        &api.providers.ollama_cloud_json(),
        &json!({"name": "Cloud"}),
    );
    let response = api.app.post("/v1/llm/providers", &body).await;

    assert_eq!(
        response.status_and_json(),
        (422, json!({"detail": "Ollama Cloud needs an API key."}))
    );
    assert_eq!(api.settings().await, api.environment_view());
}

#[tokio::test]
async fn duplicate_names_are_422() {
    let api = client().await;
    api.register(
        "Home llama",
        "openai_compatible",
        "http://home:8080/v1",
        None,
    )
    .await;

    let response = api
        .app
        .post(
            "/v1/llm/providers",
            &json!({"name": " home LLAMA ", "kind": "openai_compatible",
                    "base_url": "http://lan:1/v1"}),
        )
        .await;

    assert_eq!(
        response.status_and_json(),
        (
            422,
            json!({"detail": "A provider named home LLAMA already exists."})
        )
    );
}

#[tokio::test]
async fn update_provider_drops_the_key_on_a_new_url() {
    let api = client().await;
    api.register(
        "Router",
        "openai_compatible",
        "https://router.example/v1",
        Some(FAKE_KEY),
    )
    .await;
    api.register_ollama_cloud("Ollama Cloud", FAKE_KEY).await;

    let moved = api
        .app
        .put(
            "/v1/llm/providers/p1",
            &json!({"name": "Home", "base_url": "http://home:8080/v1"}),
        )
        .await;
    let refused = api
        .app
        .put(
            "/v1/llm/providers/p2",
            &json!({"name": "Ollama Cloud", "base_url": "https://ollama.example"}),
        )
        .await;

    assert_eq!(
        view(&moved).providers[1],
        provider_view(
            "p1",
            "Home",
            ProviderKind::OpenaiCompatible,
            "http://home:8080/v1"
        )
    );
    assert_eq!(
        refused.status_and_json(),
        (422, json!({"detail": "Ollama Cloud needs an API key."}))
    );
}

#[tokio::test]
async fn conversation_cannot_follow_itself() {
    let api = client().await;

    let response = api
        .app
        .put(
            "/v1/llm/tasks/conversation",
            &json!({"same_as_conversation": true}),
        )
        .await;

    assert_eq!(
        response.status_and_json(),
        (
            422,
            json!({"detail": "Conversation needs its own provider and model."})
        )
    );
}

#[tokio::test]
async fn delete_in_use_is_409_with_tasks() {
    let api = client().await;
    api.register_ollama_cloud("Spare", FAKE_KEY).await;
    api.assign("corrections", "p1", "gpt-oss:120b").await;

    let refused = api.app.delete("/v1/llm/providers/p1").await;

    assert_eq!(
        refused.status_and_json(),
        (
            409,
            json!({
                "detail": "Spare is used by Corrections: choose another provider for it first.",
                "tasks": ["corrections"],
            })
        )
    );
    let ids: Vec<String> = api
        .settings()
        .await
        .providers
        .into_iter()
        .map(|p| p.id)
        .collect();
    assert_eq!(ids, vec![ENVIRONMENT_PROVIDER_ID, "p1"]);

    api.assign("conversation", "p1", "gpt-oss:120b").await;
    let both = api.app.delete("/v1/llm/providers/p1").await;

    assert_eq!(
        both.status_and_json(),
        (
            409,
            json!({
                "detail": "Spare is used by Conversation and Corrections: choose another \
                           provider for them first.",
                "tasks": ["conversation", "corrections"],
            })
        )
    );

    api.assign("conversation", ENVIRONMENT_PROVIDER_ID, ENV_MODEL)
        .await;
    api.app
        .put(
            "/v1/llm/tasks/corrections",
            &json!({"same_as_conversation": true}),
        )
        .await;
    let deleted = view(&api.app.delete("/v1/llm/providers/p1").await);

    let ids: Vec<String> = deleted.providers.into_iter().map(|p| p.id).collect();
    assert_eq!(ids, vec![ENVIRONMENT_PROVIDER_ID]);
}

#[tokio::test]
async fn notes_and_material_get_their_own_provider_and_follow_again() {
    let api = client().await;
    api.register_ollama_cloud("Spare", FAKE_KEY).await;
    api.assign("notes", "p1", "gpt-oss:120b").await;
    let assigned = api.assign("material", "p1", "gpt-oss:120b").await;

    assert_eq!(
        assigned.tasks[2..],
        [
            task(LlmTask::Notes, "p1", "gpt-oss:120b"),
            task(LlmTask::Material, "p1", "gpt-oss:120b"),
        ]
    );
    // Read back from the database: the new tasks' rows need no migration.
    assert_eq!(api.settings().await, assigned);
    let refused = api.app.delete("/v1/llm/providers/p1").await;
    assert_eq!(
        refused.status_and_json(),
        (
            409,
            json!({
                "detail": "Spare is used by Notes and Material: choose another provider for \
                           them first.",
                "tasks": ["notes", "material"],
            })
        )
    );

    for task in ["notes", "material"] {
        let response = api
            .app
            .put(
                &format!("/v1/llm/tasks/{task}"),
                &json!({"same_as_conversation": true}),
            )
            .await;
        assert_eq!(response.status, 200, "{task}: {}", response.text());
    }
    assert_eq!(
        api.settings().await.tasks[2..],
        following_notes_and_material()[..]
    );
}

#[tokio::test]
async fn environment_provider_edits_are_422() {
    // Read-only, never 409 (the conversation uses it), 404 or 500.
    let api = client().await;
    let update = api
        .app
        .put(
            &format!("/v1/llm/providers/{ENVIRONMENT_PROVIDER_ID}"),
            &json!({"name": "Mine now", "base_url": "http://elsewhere:8080/v1",
                    "api_key": FAKE_KEY}),
        )
        .await;
    let delete = api
        .app
        .delete(&format!("/v1/llm/providers/{ENVIRONMENT_PROVIDER_ID}"))
        .await;

    for response in [update, delete] {
        assert_eq!(
            response.status_and_json(),
            (422, json!({"detail": READ_ONLY}))
        );
    }
    assert_eq!(api.settings().await, api.environment_view());
}

#[tokio::test]
async fn unknown_provider_is_404() {
    let api = client().await;
    let calls: [(&str, &str, Option<Value>); 5] = [
        (
            "PUT",
            "/v1/llm/providers/nope",
            Some(json!({"name": "Nope", "base_url": "http://nope.example"})),
        ),
        ("DELETE", "/v1/llm/providers/nope", None),
        ("GET", "/v1/llm/providers/nope/models", None),
        (
            "PUT",
            "/v1/llm/tasks/corrections",
            Some(json!({"provider_id": "nope", "model": "m"})),
        ),
        (
            "POST",
            "/v1/llm/test",
            Some(json!({"provider_id": "nope", "model": "m"})),
        ),
    ];

    for (method, url, body) in calls {
        let response = api.app.request(method, url, body.as_ref()).await;

        assert_eq!(
            (method, url, response.status_and_json()),
            (
                method,
                url,
                (404, json!({"detail": "No provider with id nope."}))
            )
        );
    }
    assert_eq!(api.settings().await, api.environment_view());
}

#[tokio::test]
async fn reset_forgets_saved_settings() {
    let api = client().await;
    api.register_ollama_cloud("Ollama Cloud", FAKE_KEY).await;
    api.assign("conversation", "p1", "gpt-oss:120b").await;

    let reset = view(&api.app.delete("/v1/llm/settings").await);

    assert_eq!(reset, api.environment_view());
    assert_eq!(api.settings().await, api.environment_view());
    assert_eq!(api.app.get("/v1/llm/providers/p1/models").await.status, 404);
    let body = with(
        &api.providers.ollama_cloud_json(),
        &json!({"provider_id": "p1"}),
    );
    let reused = api.app.post("/v1/llm/models", &body).await;
    assert_eq!(reused.status, 502, "{}", reused.text());
}

// ---------------------------------------------------------------- model lists and tests

#[tokio::test]
async fn provider_models_lists_from_the_saved_connection() {
    let api = client().await;
    let anthropic_url = api.providers.anthropic_url();
    api.register_ollama_cloud("Ollama Cloud", FAKE_KEY).await;
    api.register(
        "Anthropic at work",
        "anthropic",
        &anthropic_url,
        Some(ANTHROPIC_KEY),
    )
    .await;
    api.register_ollama_cloud("Old key", WRONG_KEY).await;

    let cloud = api.app.get("/v1/llm/providers/p1/models").await;

    assert_eq!(cloud.parse::<ModelList>().models, vec!["gpt-oss:120b"]);
    let request = api.providers.last_request();
    assert_eq!(
        (
            request.host.as_str(),
            request.path.as_str(),
            request.query.as_deref()
        ),
        ("ollama.com", "/api/tags", None)
    );
    assert_eq!(
        request.header("authorization"),
        Some(format!("Bearer {FAKE_KEY}").as_str())
    );

    let anthropic = api.app.get("/v1/llm/providers/p2/models").await;
    let environment = api
        .app
        .get(&format!(
            "/v1/llm/providers/{ENVIRONMENT_PROVIDER_ID}/models"
        ))
        .await;
    let rejected = api.app.get("/v1/llm/providers/p3/models").await;

    assert_eq!(
        anthropic.parse::<ModelList>().models,
        vec!["claude-haiku-5-5", "claude-sonnet-5-5"]
    );
    assert_eq!(environment.parse::<ModelList>().models, vec![ENV_MODEL]);
    assert_eq!(
        rejected.status_and_json(),
        (502, json!({"detail": REJECTED_KEY}))
    );
}

#[tokio::test]
async fn provider_failures() {
    let api = client().await;
    let body = with(
        &api.providers.ollama_cloud_json(),
        &json!({"api_key": WRONG_KEY}),
    );
    let models = api.app.post("/v1/llm/models", &body).await;

    assert_eq!(models.status, 502);
    assert_eq!(models.parse::<ProblemDetail>().detail, REJECTED_KEY);

    api.register_ollama_cloud("Old key", WRONG_KEY).await;
    let test = api.test("p1", "gpt-oss:120b").await;

    assert_eq!(test.status, 200);
    assert_eq!(
        test.parse::<ConnectionTestResult>(),
        ConnectionTestResult {
            ok: false,
            latency_ms: None,
            reply: None,
            error: Some(REJECTED_KEY.to_owned()),
        }
    );
}

#[tokio::test]
async fn no_response_contains_a_key() {
    // Every route, with keys in the bodies, succeeding and failing.
    let api = client().await;
    let cloud = api.providers.ollama_cloud_json();
    let anthropic_url = api.providers.anthropic_url();
    let env_url = api.providers.env_url();
    let ollama = with(
        &cloud,
        &json!({"name": "Ollama Cloud", "api_key": FAKE_KEY}),
    );
    let duplicate = with(&ollama, &json!({"name": " ollama cloud "}));
    let anthropic = json!({"name": "Anthropic at work", "kind": "anthropic",
                           "base_url": anthropic_url});
    let rename = json!({"name": "Anthropic", "base_url": anthropic_url});
    let environment = json!({"name": "Env", "base_url": env_url, "api_key": FAKE_KEY});
    let sonnet = json!({"provider_id": "p2", "model": "claude-sonnet-5-5"});
    let gpt_oss = json!({"provider_id": "p1", "model": "gpt-oss:120b"});
    let env_path = format!("/v1/llm/providers/{ENVIRONMENT_PROVIDER_ID}");
    let calls: Vec<(&str, &str, Option<Value>, u16)> = vec![
        ("GET", "/v1/llm/presets", None, 200),
        ("GET", "/v1/llm/settings", None, 200),
        (
            "POST",
            "/v1/llm/models",
            Some(with(&cloud, &json!({"api_key": FAKE_KEY}))),
            200,
        ),
        (
            "POST",
            "/v1/llm/models",
            Some(with(&cloud, &json!({"api_key": WRONG_KEY}))),
            502,
        ),
        ("POST", "/v1/llm/providers", Some(ollama.clone()), 200),
        (
            "POST",
            "/v1/llm/providers",
            Some(with(&anthropic, &json!({"api_key": ANTHROPIC_KEY}))),
            200,
        ),
        ("POST", "/v1/llm/providers", Some(duplicate), 422),
        ("PUT", "/v1/llm/providers/p2", Some(rename.clone()), 200),
        (
            "PUT",
            "/v1/llm/providers/p2",
            Some(with(&rename, &json!({"api_key": ANTHROPIC_KEY}))),
            200,
        ),
        ("PUT", &env_path, Some(environment), 422),
        (
            "POST",
            "/v1/llm/models",
            Some(with(&cloud, &json!({"provider_id": "p1"}))),
            200,
        ),
        ("GET", "/v1/llm/providers/p1/models", None, 200),
        ("GET", "/v1/llm/providers/p2/models", None, 200),
        (
            "PUT",
            "/v1/llm/tasks/conversation",
            Some(sonnet.clone()),
            200,
        ),
        (
            "PUT",
            "/v1/llm/tasks/corrections",
            Some(gpt_oss.clone()),
            200,
        ),
        ("POST", "/v1/llm/test", Some(gpt_oss), 200),
        ("POST", "/v1/llm/test", Some(sonnet), 200),
        ("DELETE", "/v1/llm/providers/p1", None, 409),
        ("GET", "/v1/llm/settings", None, 200),
        ("DELETE", "/v1/llm/settings", None, 200),
    ];

    let mut texts = Vec::new();
    for (method, url, body, expected) in &calls {
        let response = api.app.request(method, url, body.as_ref()).await;
        assert_eq!(
            (*method, *url, response.status),
            (*method, *url, *expected),
            "{}",
            response.text()
        );
        texts.push(response.text());
    }

    // the settings name the keys by their hints only
    assert!(texts[texts.len() - 2].contains("…3456"));
    let leaks: Vec<(&str, &str, &str)> = calls
        .iter()
        .zip(&texts)
        .flat_map(|((method, url, _, _), text)| {
            KEYS.iter()
                .filter(|(_, key)| text.contains(key))
                .map(move |(name, _)| (*method, *url, *name))
        })
        .collect();
    assert_eq!(leaks, vec![]);
}

#[tokio::test]
async fn invalid_bodies_are_rejected() {
    let api = client().await;
    let models = api
        .app
        .post(
            "/v1/llm/models",
            &json!({"kind": "ollama", "base_url": "nope"}),
        )
        .await;
    let blank = api
        .app
        .post(
            "/v1/llm/providers",
            &json!({"name": "   ", "kind": "ollama", "base_url": api.providers.ollama_cloud_url()}),
        )
        .await;
    let half = api
        .app
        .put("/v1/llm/tasks/corrections", &json!({"provider_id": "p1"}))
        .await;

    assert_eq!([models.status, blank.status, half.status], [422, 422, 422]);
}

// ---------------------------------------------------------------- wiring and schema

#[tokio::test]
async fn lifespan_keeps_an_injected_container() {
    // The app serves the container it is given, and builds none of its own.
    let api = client().await;

    assert_eq!(api.app.get("/v1/llm/settings").await.status, 200);
    assert!(Arc::strong_count(&api.container) > 1);
}

#[tokio::test]
async fn schema_documents_the_error_bodies() {
    let api = client().await;
    let document = api.app.get("/openapi.json").await.json();
    let body = |path: &str, method: &str, status: &str| {
        document["paths"][path][method]["responses"][status]["content"]["application/json"]
            ["schema"]
            .clone()
    };

    let problem = json!({"$ref": "#/components/schemas/ProblemDetail"});
    assert_eq!(
        body("/v1/llm/providers/{provider_id}", "delete", "409"),
        json!({"$ref": "#/components/schemas/ProviderInUse"})
    );
    for (path, method) in [
        ("/v1/llm/providers/{provider_id}", "put"),
        ("/v1/llm/providers/{provider_id}", "delete"),
        ("/v1/llm/providers/{provider_id}/models", "get"),
        ("/v1/llm/tasks/{task}", "put"),
        ("/v1/llm/test", "post"),
    ] {
        assert_eq!(body(path, method, "404"), problem, "{method} {path}");
    }
    assert_eq!(
        body("/v1/llm/providers/{provider_id}/models", "get", "502"),
        problem
    );
    assert_eq!(body("/v1/llm/models", "post", "502"), problem);
}

// ---------------------------------------------------------------- 422 bodies never echo the input

/// (name, method, url, body, the `loc` of each issue).
fn invalid_bodies() -> Vec<(&'static str, &'static str, &'static str, Value, Vec<Value>)> {
    vec![
        (
            "create-without-a-name",
            "POST",
            "/v1/llm/providers",
            json!({"kind": "openai", "base_url": OPENAI_URL, "api_key": FAKE_KEY}),
            vec![json!(["body", "name"])],
        ),
        (
            "create-with-a-501-character-key",
            "POST",
            "/v1/llm/providers",
            json!({"name": "OpenAI", "kind": "openai", "base_url": OPENAI_URL,
                   "api_key": long_key()}),
            vec![json!(["body", "api_key"])],
        ),
        (
            "create-with-a-space-inside-the-key",
            "POST",
            "/v1/llm/providers",
            json!({"name": "OpenAI", "kind": "openai", "base_url": OPENAI_URL,
                   "api_key": spaced_key()}),
            vec![json!(["body", "api_key"])],
        ),
        (
            "create-with-a-misspelt-key-field",
            "POST",
            "/v1/llm/providers",
            json!({"name": "OpenAI", "kind": "openai", "base_url": OPENAI_URL,
                   "apiKey": FAKE_KEY}),
            vec![json!(["body", "apiKey"])],
        ),
        (
            "update-with-a-bad-url",
            "PUT",
            "/v1/llm/providers/p1",
            json!({"name": "Home", "base_url": "not a url", "api_key": FAKE_KEY}),
            vec![json!(["body", "base_url"])],
        ),
        (
            "update-without-a-name-and-a-bad-url",
            "PUT",
            "/v1/llm/providers/p1",
            json!({"base_url": "not a url", "api_key": FAKE_KEY}),
            vec![json!(["body", "name"]), json!(["body", "base_url"])],
        ),
        (
            "models-with-a-bad-kind",
            "POST",
            "/v1/llm/models",
            json!({"kind": "openai-ish", "base_url": OPENAI_URL, "api_key": FAKE_KEY}),
            vec![json!(["body", "kind"])],
        ),
        (
            "models-with-a-list-for-a-body",
            "POST",
            "/v1/llm/models",
            json!([OPENAI_URL, FAKE_KEY]),
            vec![json!(["body"])],
        ),
    ]
}

#[tokio::test]
async fn a_422_never_echoes_the_request() {
    // FastAPI's default 422 quotes each wrong value (`input`, `ctx`), and for a missing field
    // the whole body, key included. The body still says which field is wrong, and why.
    let api = client().await;

    for (name, method, url, body, locs) in invalid_bodies() {
        let response = api.app.request(method, url, Some(&body)).await;

        assert_eq!(response.status, 422, "{name}: {}", response.text());
        for secret in [FAKE_KEY, &FAKE_KEY[8..]] {
            // [8..]: SPACED_KEY after its space
            assert!(
                !response.text().contains(secret),
                "{name}: {}",
                response.text()
            );
        }
        let errors = response.json()["detail"]
            .as_array()
            .expect("issues")
            .clone();
        let found: Vec<Value> = errors.iter().map(|error| error["loc"].clone()).collect();
        assert_eq!(found, locs, "{name}");
        for error in &errors {
            assert!(
                error["msg"].as_str().is_some_and(|msg| !msg.is_empty()),
                "{name}"
            );
            assert!(error.get("input").is_none(), "{name}");
            assert!(error.get("ctx").is_none(), "{name}");
        }
        assert_eq!(api.settings().await, api.environment_view(), "{name}");
    }
}

#[tokio::test]
async fn an_unknown_task_is_422() {
    let api = client().await;

    let response = api
        .app
        .put(
            "/v1/llm/tasks/not-a-task",
            &json!({"provider_id": ENVIRONMENT_PROVIDER_ID, "model": ENV_MODEL}),
        )
        .await;

    assert_eq!(response.status, 422);
    let errors = response.json()["detail"]
        .as_array()
        .expect("issues")
        .clone();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0]["loc"], json!(["path", "task"]));
    assert!(errors[0].get("input").is_none());
    assert_eq!(api.settings().await, api.environment_view());
}

#[tokio::test]
async fn a_bad_task_and_a_bad_body_are_reported_together() {
    // Not in the Python tests: what FastAPI answered (recorded by hand from `create_app`). It
    // checks the path and the body together, the path first; broken JSON alone stops it before.
    let api = client().await;
    let task_issue = json!({
        "loc": ["path", "task"],
        "msg": "Input should be 'conversation', 'corrections', 'notes' or 'material'",
        "type": "literal_error",
    });

    let long_id = api
        .app
        .put(
            "/v1/llm/tasks/not-a-task",
            &json!({"provider_id": "a".repeat(41)}),
        )
        .await;
    let no_body = api
        .app
        .request("PUT", "/v1/llm/tasks/not-a-task", None)
        .await;
    let broken = api
        .app
        .send(
            api.app
                .client
                .put(api.app.url("/v1/llm/tasks/not-a-task"))
                .header("content-type", "application/json")
                .body(r#"{"provider_id": "#),
        )
        .await;

    assert_eq!(
        long_id.status_and_json(),
        (
            422,
            json!({"detail": [task_issue, {
                "loc": ["body", "provider_id"],
                "msg": "String should have at most 40 characters",
                "type": "string_too_long",
            }]})
        )
    );
    assert_eq!(
        no_body.status_and_json(),
        (
            422,
            json!({"detail": [task_issue,
                              {"loc": ["body"], "msg": "Field required", "type": "missing"}]})
        )
    );
    assert_eq!(
        broken.status_and_json(),
        (
            422,
            json!({"detail": [{"loc": ["body", 16], "msg": "JSON decode error",
                               "type": "json_invalid"}]})
        )
    );
}

#[tokio::test]
async fn the_published_422_schema_describes_every_422_body() {
    // Both kinds of 422 a route answers, an invalid change (`{"detail": "..."}`) and a body
    // that does not parse (`{"detail": [...]}`), fit the schema the UI's types are made from.
    let api = client().await;
    api.register_ollama_cloud("Ollama Cloud", FAKE_KEY).await;
    let cloud_url = api.providers.ollama_cloud_url();
    let env_path = format!("/v1/llm/providers/{ENVIRONMENT_PROVIDER_ID}");
    let calls: Vec<(&str, &str, &str, Option<Value>)> = vec![
        (
            "POST",
            "/v1/llm/providers",
            "/v1/llm/providers",
            Some(with(
                &api.providers.ollama_cloud_json(),
                &json!({"name": "Cloud"}),
            )),
        ),
        (
            "POST",
            "/v1/llm/providers",
            "/v1/llm/providers",
            Some(json!({"kind": "openai", "base_url": OPENAI_URL, "api_key": FAKE_KEY})),
        ),
        (
            "PUT",
            "/v1/llm/providers/p1",
            "/v1/llm/providers/{provider_id}",
            Some(json!({"name": "Ollama Cloud", "base_url": cloud_url, "api_key": ""})),
        ),
        (
            "PUT",
            "/v1/llm/providers/p1",
            "/v1/llm/providers/{provider_id}",
            Some(json!({"name": "x"})),
        ),
        ("DELETE", &env_path, "/v1/llm/providers/{provider_id}", None),
        (
            "PUT",
            "/v1/llm/tasks/conversation",
            "/v1/llm/tasks/{task}",
            Some(json!({"same_as_conversation": true})),
        ),
        (
            "PUT",
            "/v1/llm/tasks/not-a-task",
            "/v1/llm/tasks/{task}",
            Some(json!({"same_as_conversation": true})),
        ),
        (
            "POST",
            "/v1/llm/models",
            "/v1/llm/models",
            Some(json!({"kind": "openai-ish"})),
        ),
        (
            "POST",
            "/v1/llm/test",
            "/v1/llm/test",
            Some(json!({"provider_id": "p1"})),
        ),
    ];

    let mut misfits = Vec::new();
    for (method, url, path, body) in calls {
        let response = api.app.request(method, url, body.as_ref()).await;
        assert_eq!((method, url, response.status), (method, url, 422));
        let schema = response_schema(method, path, 422).expect("a documented 422 body");
        let answer = response.json();
        if !validator_for(schema).is_valid(&answer) {
            misfits.push((method, path, schema.clone(), answer));
        }
    }
    assert_eq!(misfits, vec![]);
}

/// Every property name reachable from `schema`.
fn properties(schema: &Value, components: &Value, seen: &BTreeSet<String>) -> BTreeSet<String> {
    if let Some(reference) = schema["$ref"].as_str() {
        let name = reference
            .rsplit('/')
            .next()
            .expect("a component name")
            .to_owned();
        if seen.contains(&name) {
            return BTreeSet::new();
        }
        let mut seen = seen.clone();
        seen.insert(name.clone());
        return properties(&components[&name], components, &seen);
    }
    let mut names: BTreeSet<String> = schema["properties"]
        .as_object()
        .map(|properties| properties.keys().cloned().collect())
        .unwrap_or_default();
    let mut children: Vec<&Value> = schema["properties"]
        .as_object()
        .map(|properties| properties.values().collect())
        .unwrap_or_default();
    for key in ["anyOf", "oneOf"] {
        children.extend(schema[key].as_array().into_iter().flatten());
    }
    if let Some(items) = schema.get("items") {
        children.push(items);
    }
    for child in children {
        names.extend(properties(child, components, seen));
    }
    names
}

#[tokio::test]
async fn the_published_422_schema_promises_no_input() {
    // The UI's generated types must not offer an `input` or `ctx` that never comes.
    let api = client().await;
    let document = api.app.get("/openapi.json").await.json();
    let components = &document["components"]["schemas"];

    let mut promised = Vec::new();
    for (path, operations) in document["paths"].as_object().expect("paths") {
        if !path.starts_with("/v1/llm/") {
            continue;
        }
        for (method, operation) in operations.as_object().expect("operations") {
            let Some(response) = operation["responses"].get("422") else {
                continue;
            };
            let schema = &response["content"]["application/json"]["schema"];
            let names: Vec<String> = properties(schema, components, &BTreeSet::new())
                .into_iter()
                .filter(|name| name == "input" || name == "ctx")
                .collect();
            if !names.is_empty() {
                promised.push((path.clone(), method.clone(), names));
            }
        }
    }
    assert_eq!(promised, vec![]);
}

// ---------------------------------------------------------------- keys: whitespace and hints

#[tokio::test]
async fn a_key_of_only_spaces_is_no_key() {
    let api = client().await;
    let cloud = api.providers.ollama_cloud_json();
    let created = api
        .app
        .post(
            "/v1/llm/providers",
            &with(&cloud, &json!({"name": "Cloud", "api_key": "   "})),
        )
        .await;

    assert_eq!(
        created.status_and_json(),
        (422, json!({"detail": "Ollama Cloud needs an API key."}))
    );

    let router_url = "https://router.example/v1";
    let router = api
        .register("Router", "openai_compatible", router_url, Some(FAKE_KEY))
        .await;
    let router_id = router.providers.last().expect("Router").id.clone();
    let cloud_view = api.register_ollama_cloud("Ollama Cloud", FAKE_KEY).await;
    let cloud_id = cloud_view
        .providers
        .last()
        .expect("Ollama Cloud")
        .id
        .clone();

    let removed = api
        .app
        .put(
            &format!("/v1/llm/providers/{router_id}"),
            &json!({"name": "Router", "base_url": router_url, "api_key": " \t "}),
        )
        .await;
    let refused = api
        .app
        .put(
            &format!("/v1/llm/providers/{cloud_id}"),
            &json!({"name": "Ollama Cloud", "base_url": api.providers.ollama_cloud_url(),
                    "api_key": "  "}),
        )
        .await;

    let removed = view(&removed);
    let router_view = removed
        .providers
        .iter()
        .find(|p| p.id == router_id)
        .expect("Router");
    assert_eq!(
        (router_view.api_key_set, router_view.api_key_hint.as_deref()),
        (false, None)
    ); // as with ""
    assert_eq!(
        refused.status_and_json(),
        (422, json!({"detail": "Ollama Cloud needs an API key."}))
    );
    let settings = api.settings().await;
    let cloud_view = settings
        .providers
        .iter()
        .find(|p| p.id == cloud_id)
        .expect("Ollama Cloud");
    assert!(cloud_view.api_key_set); // the refused change kept the saved key

    // On an unsaved connection, spaces mean "send no key", not "reuse the saved one".
    let listing = api
        .app
        .post(
            "/v1/llm/models",
            &with(&cloud, &json!({"api_key": "   ", "provider_id": cloud_id})),
        )
        .await;
    assert_eq!(listing.status, 502, "{}", listing.text());
    assert_ne!(
        api.providers.last_request().header("authorization"),
        Some(format!("Bearer {FAKE_KEY}").as_str())
    );
}

#[tokio::test]
async fn a_pasted_key_is_saved_without_its_surrounding_whitespace() {
    let api = client().await;
    let pasted = format!("  {FAKE_KEY}\n");

    let checked = api
        .app
        .post(
            "/v1/llm/models",
            &with(
                &api.providers.ollama_cloud_json(),
                &json!({"api_key": pasted}),
            ),
        )
        .await;
    let view = api.register_ollama_cloud("Ollama Cloud", &pasted).await;
    let provider_id = &view.providers.last().expect("Ollama Cloud").id;
    let listed = api
        .app
        .get(&format!("/v1/llm/providers/{provider_id}/models"))
        .await;

    assert_eq!(checked.status, 200, "{}", checked.text());
    assert_eq!(
        view.providers
            .last()
            .expect("Ollama Cloud")
            .api_key_hint
            .as_deref(),
        Some("…3456")
    );
    assert_eq!(listed.parse::<ModelList>().models, vec!["gpt-oss:120b"]);
    assert_eq!(
        api.providers.keys_by_host(),
        BTreeSet::from([("ollama.com".to_owned(), FAKE_KEY.to_owned())])
    );
}

#[tokio::test]
async fn a_key_no_header_can_carry_is_an_answer_not_a_crash() {
    // Pasted keys pick up characters outside ASCII, which no header can carry: refuse the key
    // (422) or report the failure (502). Python's "openai" case named `api.openai.com`; here it
    // is a server that knows nothing, so a key let through still never leaves the machine.
    let api = client().await;
    let keys = [
        ("zero-width space", format!("{FAKE_KEY}\u{200b}")),
        (
            "curly quote",
            format!("{}\u{2019}{}", &FAKE_KEY[..12], &FAKE_KEY[13..]),
        ),
    ];
    let connections = [
        ("ollama-cloud", api.providers.ollama_cloud_json()),
        (
            "openai",
            json!({"kind": "openai", "base_url": api.providers.nobody_url()}),
        ),
    ];

    for (key_name, key) in &keys {
        for (connection_name, connection) in &connections {
            let body = with(connection, &json!({"api_key": key}));
            let response = api.app.post("/v1/llm/models", &body).await;

            assert!(
                [422, 502].contains(&response.status),
                "{connection_name}, {key_name}: {} {}",
                response.status,
                response.text()
            );
            assert!(
                !response.text().contains(&FAKE_KEY[..12]),
                "{connection_name}, {key_name}"
            );
        }
    }
}

/// Upper-case letters that appear nowhere else in a response, so a leak cannot hide.
fn key_of_length(length: usize) -> String {
    (0..length)
        .map(|index| char::from(b'A' + u8::try_from((index * 7 + 3) % 26).expect("a letter")))
        .collect()
}

#[tokio::test]
async fn the_key_hint_shows_at_most_the_last_four_characters() {
    for length in [1, 4, 5, 11, 12, 13, 40, 500] {
        let api = client().await;
        let key = key_of_length(length);
        let response = api
            .app
            .post(
                "/v1/llm/providers",
                &json!({"name": "Router", "kind": "openai_compatible",
                        "base_url": "https://router.example/v1", "api_key": key}),
            )
            .await;

        let providers: Vec<RegisteredProviderView> = view(&response)
            .providers
            .into_iter()
            .filter(|provider| !provider.from_environment)
            .collect();
        assert_eq!(providers.len(), 1, "{length}");
        assert!(providers[0].api_key_set, "{length}");
        let expected = (length >= 12).then(|| format!("…{}", &key[length - 4..]));
        assert_eq!(providers[0].api_key_hint, expected, "{length}");
        if length >= 5 {
            let tail = &key[length - 5..];
            assert!(!response.text().contains(tail), "{length}");
            assert!(
                !api.app.get("/v1/llm/settings").await.text().contains(tail),
                "{length}"
            );
        }
    }
}

// ---------------------------------------------------------------- a provider that echoes the key

#[tokio::test]
async fn a_provider_that_echoes_the_key_never_gets_it_into_an_error() {
    for status in [400, 422, 500] {
        for kind in ["openai_compatible", "anthropic_compatible", "ollama"] {
            echoes_the_key_for(status, kind).await;
        }
    }
}

async fn echoes_the_key_for(status: u16, kind: &str) {
    let mut providers = FakeProviders::start().await;
    let root = providers.add_echo(status).await;
    let api = client_with_providers(providers);
    let base_url = if kind == "openai_compatible" {
        format!("{root}/v1")
    } else {
        root
    };
    let case = format!("{status}, {kind}");
    let connection = json!({"kind": kind, "base_url": base_url, "api_key": FAKE_KEY});

    let unsaved = api.app.post("/v1/llm/models", &connection).await;
    let registered = api.register("Echo", kind, &base_url, Some(FAKE_KEY)).await;
    let provider_id = &registered.providers.last().expect("Echo").id;
    let saved = api
        .app
        .get(&format!("/v1/llm/providers/{provider_id}/models"))
        .await;
    let test = api.test(provider_id, "m").await;

    // Python counted exactly 3 requests (no retries); the Rust adapters retry a 500 once.
    let echo_host = format!("{status}.echo.example");
    let echoed = api
        .providers
        .requests()
        .into_iter()
        .filter(|seen| seen.host == echo_host)
        .count();
    assert!(echoed >= 3, "{case}: {echoed} requests reached the echo");
    // so it echoed it
    assert_eq!(
        api.providers.keys_by_host(),
        BTreeSet::from([(echo_host, FAKE_KEY.to_owned())]),
        "{case}"
    );
    assert_eq!(
        [unsaved.status, saved.status, test.status],
        [502, 502, 200],
        "{case}"
    );
    for failed in [&unsaved, &saved] {
        assert!(!failed.parse::<ProblemDetail>().detail.is_empty(), "{case}"); // still says what failed
    }
    let result = test.parse::<ConnectionTestResult>();
    assert!(!result.ok, "{case}");
    assert!(
        result.error.is_some_and(|error| !error.is_empty()),
        "{case}"
    );
    for response in [&unsaved, &saved, &test] {
        assert!(
            !response.text().contains(FAKE_KEY),
            "{case}: {}",
            response.text()
        );
    }
}

// ---------------------------------------------------------------- logs

#[tokio::test]
async fn no_log_record_carries_a_key() {
    // Every failure a key can be part of, logged at any level by the server's threads.
    let mut providers = FakeProviders::start().await;
    let echo_root = providers.add_echo(500).await;
    let api = client_with_providers(providers);
    let echo = json!({"kind": "openai_compatible", "base_url": format!("{echo_root}/v1")});
    let echo_url = format!("{echo_root}/v1");
    let old_key = api
        .register_ollama_cloud("Old key", WRONG_KEY)
        .await
        .providers;
    let echoing = api
        .register("Echo", "openai_compatible", &echo_url, Some(ANTHROPIC_KEY))
        .await
        .providers;
    let old_key_id = old_key.last().expect("Old key").id.clone();
    let echo_id = echoing.last().expect("Echo").id.clone();
    let cloud = api.providers.ollama_cloud_json();
    let rename = json!({"name": "Old key", "base_url": api.providers.ollama_cloud_url()});
    let no_name = json!({"kind": "openai", "base_url": OPENAI_URL, "api_key": FAKE_KEY});
    let calls: Vec<(&str, String, Option<Value>)> = vec![
        ("POST", "/v1/llm/providers".to_owned(), Some(no_name)),
        (
            "POST",
            "/v1/llm/providers".to_owned(),
            Some(with(&cloud, &json!({"name": "x", "api_key": long_key()}))),
        ),
        (
            "POST",
            "/v1/llm/providers".to_owned(),
            Some(with(&cloud, &json!({"name": "x", "api_key": spaced_key()}))),
        ),
        (
            "POST",
            "/v1/llm/models".to_owned(),
            Some(with(&cloud, &json!({"api_key": WRONG_KEY}))),
        ),
        (
            "POST",
            "/v1/llm/models".to_owned(),
            Some(with(&echo, &json!({"api_key": ANTHROPIC_KEY}))),
        ),
        (
            "GET",
            format!("/v1/llm/providers/{old_key_id}/models"),
            None,
        ),
        ("GET", format!("/v1/llm/providers/{echo_id}/models"), None),
        (
            "POST",
            "/v1/llm/test".to_owned(),
            Some(json!({"provider_id": old_key_id, "model": "gpt-oss:120b"})),
        ),
        (
            "POST",
            "/v1/llm/test".to_owned(),
            Some(json!({"provider_id": echo_id, "model": "m"})),
        ),
        (
            "PUT",
            format!("/v1/llm/providers/{old_key_id}"),
            Some(with(&rename, &json!({"api_key": ""}))),
        ),
    ];
    for (method, url, body) in &calls {
        let response = api.app.request(method, url, body.as_ref()).await;
        assert!([200, 422, 502].contains(&response.status), "{method} {url}");
    }

    let lines = api.app.logs().lines();
    // the capture does see the server's threads
    assert!(
        lines.iter().any(|line| line.target == SERVING_TARGET),
        "{lines:?}"
    );
    let long = long_key();
    let spaced = spaced_key();
    let mut secrets: Vec<(&str, &str)> = KEYS.to_vec();
    secrets.extend([("long", long.as_str()), ("spaced", &spaced[8..])]);
    let leaks: Vec<(String, String, &str)> = lines
        .iter()
        .flat_map(|line| {
            let text = format!("{} {} {}", line.target, line.level, line.text);
            secrets
                .iter()
                .filter(move |(_, key)| text.contains(key))
                .map(|(name, _)| (line.target.clone(), line.level.clone(), *name))
                .collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(leaks, vec![]);
}

// ---------------------------------------------------------------- concurrency and saving

#[tokio::test]
async fn two_providers_added_at_once_are_both_kept() {
    let api = client().await;
    let home = json!({"name": "Home", "kind": "ollama", "base_url": "http://home:11434"});
    let office = json!({"name": "Office", "kind": "ollama", "base_url": "http://office:11434"});

    let (first, second) = tokio::join!(
        api.app.post("/v1/llm/providers", &home),
        api.app.post("/v1/llm/providers", &office),
    );

    assert_eq!([first.status, second.status], [200, 200]);
    let mut names: Vec<String> = api
        .settings()
        .await
        .providers
        .into_iter()
        .map(|p| p.name)
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec!["Home", "Office", "OpenAI-compatible (environment)"]
    );
}

#[tokio::test]
async fn two_changes_at_once_are_both_kept() {
    // A provider added while a task changes: neither change overwrites the other.
    let api = client().await;
    let home = json!({"name": "Home", "kind": "ollama", "base_url": "http://home:11434"});
    let corrections = json!({"provider_id": ENVIRONMENT_PROVIDER_ID, "model": "small-model"});

    let (added, assigned) = tokio::join!(
        api.app.post("/v1/llm/providers", &home),
        api.app.put("/v1/llm/tasks/corrections", &corrections),
    );

    assert_eq!([added.status, assigned.status], [200, 200]);
    let settings = api.settings().await;
    let names: Vec<&str> = settings.providers.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names[1..], ["Home"]);
    assert_eq!(
        settings.tasks[1],
        task(LlmTask::Corrections, ENVIRONMENT_PROVIDER_ID, "small-model")
    );
}

#[tokio::test]
async fn two_providers_with_one_name_at_once_keep_one() {
    // The second sees the first: one is saved, the other is a duplicate (422).
    let api = client().await;
    let home = json!({"kind": "ollama", "base_url": "http://home:11434"});

    let first_body = with(&home, &json!({"name": "Home"}));
    let second_body = with(&home, &json!({"name": " home "}));

    let (first, second) = tokio::join!(
        api.app.post("/v1/llm/providers", &first_body),
        api.app.post("/v1/llm/providers", &second_body),
    );

    let mut statuses = [first.status, second.status];
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 422]);
    let names: Vec<String> = api
        .settings()
        .await
        .providers
        .into_iter()
        .map(|p| p.name.to_lowercase())
        .collect();
    assert_eq!(names[1..], ["home"]);
}

#[tokio::test]
async fn testing_a_model_never_saved_saves_nothing() {
    // The test runs what is on screen, before saving: it must not save it.
    let api = client().await;
    let untouched = api.test(ENVIRONMENT_PROVIDER_ID, "not-saved-yet").await;

    assert!(
        untouched.parse::<ConnectionTestResult>().ok,
        "{}",
        untouched.text()
    );
    assert_eq!(api.settings().await, api.environment_view()); // still nothing saved

    let registered = api.register_ollama_cloud("Ollama Cloud", FAKE_KEY).await;
    let provider_id = registered
        .providers
        .last()
        .expect("Ollama Cloud")
        .id
        .clone();
    let saved = api
        .assign("conversation", &provider_id, "gpt-oss:120b")
        .await;
    let tried = api.test(&provider_id, "never-saved:7b").await;

    assert!(tried.parse::<ConnectionTestResult>().ok, "{}", tried.text());
    let sent: Value =
        serde_json::from_slice(&api.providers.last_request().body).expect("a JSON request");
    assert_eq!(sent["model"], "never-saved:7b");
    assert_eq!(api.settings().await, saved);
}

// ---------------------------------------------------------------- what the UI's fake imitates

const PRESET_KINDS: &str = "Input should be 'ollama', 'ollama_cloud', 'openai', 'anthropic', \
                            'gemini', 'openai_compatible' or 'anthropic_compatible'";
const NOT_IN_A_HEADER: &str =
    "Value error, An API key has no spaces or special characters inside: paste it again.";

fn issue(loc: &Value, msg: &str, kind: &str) -> Value {
    json!({"loc": loc, "msg": msg, "type": kind})
}

/// A request the api refuses, and the issues it names.
struct Refusal {
    name: &'static str,
    method: &'static str,
    url: &'static str,
    body: Option<Value>,
    issues: Vec<Value>,
}

fn refusal(
    name: &'static str,
    method: &'static str,
    url: &'static str,
    body: Option<Value>,
    issues: Vec<Value>,
) -> Refusal {
    Refusal {
        name,
        method,
        url,
        body,
        issues,
    }
}

const TOO_LONG_ID: &str = "String should have at most 40 characters";

/// The refusals of single fields and of field order.
fn field_refusals() -> Vec<Refusal> {
    vec![
        refusal(
            "fields-in-order-then-extra-fields",
            "POST",
            "/v1/llm/providers",
            Some(
                json!({"name": "x", "kind": "openai_compatible", "base_url": "ftp://x",
                        "api_key": format!("two {FAKE_KEY}"), "model": "m"}),
            ),
            vec![
                issue(
                    &json!(["body", "base_url"]),
                    "URL scheme should be 'http' or 'https'",
                    "url_scheme",
                ),
                issue(&json!(["body", "api_key"]), NOT_IN_A_HEADER, "value_error"),
                issue(
                    &json!(["body", "model"]),
                    "Extra inputs are not permitted",
                    "extra_forbidden",
                ),
            ],
        ),
        refusal(
            "a-preset-outside-the-catalogue",
            "POST",
            "/v1/llm/models",
            Some(json!({"kind": "openai-ish", "base_url": "http://x.example"})),
            vec![issue(
                &json!(["body", "kind"]),
                PRESET_KINDS,
                "literal_error",
            )],
        ),
        refusal(
            "a-task-that-does-not-exist",
            "PUT",
            "/v1/llm/tasks/not-a-task",
            Some(json!({"same_as_conversation": true})),
            vec![issue(
                &json!(["path", "task"]),
                "Input should be 'conversation', 'corrections', 'notes' or 'material'",
                "literal_error",
            )],
        ),
        refusal(
            "same-as-conversation-null",
            "PUT",
            "/v1/llm/tasks/corrections",
            Some(json!({"provider_id": ENVIRONMENT_PROVIDER_ID, "model": "m",
                        "same_as_conversation": null})),
            vec![issue(
                &json!(["body", "same_as_conversation"]),
                "Input should be a valid boolean",
                "bool_type",
            )],
        ),
        refusal(
            "a-provider-id-too-long",
            "POST",
            "/v1/llm/models",
            Some(
                json!({"kind": "openai_compatible", "base_url": "http://x.example",
                        "provider_id": "a".repeat(41)}),
            ),
            vec![issue(
                &json!(["body", "provider_id"]),
                TOO_LONG_ID,
                "string_too_long",
            )],
        ),
        refusal(
            "an-empty-provider-id",
            "POST",
            "/v1/llm/models",
            Some(
                json!({"kind": "openai_compatible", "base_url": "http://x.example",
                        "provider_id": ""}),
            ),
            vec![issue(
                &json!(["body", "provider_id"]),
                "String should have at least 1 character",
                "string_too_short",
            )],
        ),
    ]
}

/// The refusals of keys, URLs, whole bodies, and of several fields at once.
fn body_refusals() -> Vec<Refusal> {
    vec![
        refusal(
            "a-key-over-500-characters",
            "POST",
            "/v1/llm/providers",
            Some(
                json!({"name": "x", "kind": "openai_compatible", "base_url": "http://x.example",
                        "api_key": "k".repeat(501)}),
            ),
            vec![issue(
                &json!(["body", "api_key"]),
                "Value should have at most 500 items after validation, not 501",
                "too_long",
            )],
        ),
        refusal(
            "a-key-with-a-byte-order-mark",
            "POST",
            "/v1/llm/providers",
            Some(
                json!({"name": "x", "kind": "openai_compatible", "base_url": "http://x.example",
                        "api_key": format!("\u{feff}{FAKE_KEY}")}),
            ),
            vec![issue(
                &json!(["body", "api_key"]),
                NOT_IN_A_HEADER,
                "value_error",
            )],
        ),
        refusal(
            "an-empty-base-url",
            "POST",
            "/v1/llm/models",
            Some(json!({"kind": "openai_compatible", "base_url": ""})),
            vec![issue(
                &json!(["body", "base_url"]),
                "Input should be a valid URL, input is empty",
                "url_parsing",
            )],
        ),
        refusal(
            "no-body",
            "POST",
            "/v1/llm/providers",
            None,
            vec![issue(&json!(["body"]), "Field required", "missing")],
        ),
        refusal(
            "a-list-for-a-body",
            "POST",
            "/v1/llm/models",
            Some(json!(["http://x.example"])),
            vec![issue(
                &json!(["body"]),
                "Input should be a valid dictionary or object to extract fields from",
                "model_attributes_type",
            )],
        ),
        refusal(
            "several-issues",
            "PUT",
            "/v1/llm/tasks/corrections",
            Some(
                json!({"extra": 1, "same_as_conversation": null, "model": "",
                        "provider_id": "a".repeat(41)}),
            ),
            vec![
                issue(
                    &json!(["body", "provider_id"]),
                    TOO_LONG_ID,
                    "string_too_long",
                ),
                issue(
                    &json!(["body", "model"]),
                    "String should have at least 1 character",
                    "string_too_short",
                ),
                issue(
                    &json!(["body", "same_as_conversation"]),
                    "Input should be a valid boolean",
                    "bool_type",
                ),
                issue(
                    &json!(["body", "extra"]),
                    "Extra inputs are not permitted",
                    "extra_forbidden",
                ),
            ],
        ),
    ]
}

#[tokio::test]
async fn the_ui_fake_imitates_these_refusals() {
    // `apps/desktop/src/test/fake-api.ts` answers these bodies word for word, and its own test
    // pins them there. The UI shows these messages: when one changes here, change the fake too.
    let api = client().await;

    for Refusal {
        name,
        method,
        url,
        body,
        issues,
    } in field_refusals().into_iter().chain(body_refusals())
    {
        let response = api.app.request(method, url, body.as_ref()).await;

        assert_eq!(
            response.status_and_json(),
            (422, json!({"detail": issues})),
            "{name}"
        );
        assert_eq!(api.settings().await, api.environment_view(), "{name}");
    }
}

#[tokio::test]
async fn the_ui_fake_imitates_how_names_urls_and_keys_are_read() {
    // As `fake-api.test.ts` "stores names, URLs and keys as the api reads them".
    let api = client().await;
    let add = |name: &str, base_url: &str, api_key: Option<&str>| {
        json!({"name": name, "kind": "openai_compatible", "base_url": base_url,
               "api_key": api_key})
    };
    let last = |response: &Reply| view(response).providers.pop().expect("a provider");
    let post = |body: Value| {
        let app = &api.app;
        async move { app.post("/v1/llm/providers", &body).await }
    };

    // URLs as the WHATWG URL standard normalizes them (pydantic's AnyHttpUrl).
    let home = last(&post(add("Home", "HTTP://LocalHost:80/v1/", None)).await);
    assert_eq!(home.base_url, "http://localhost/v1");
    let short = last(&post(add("Short", "http:example.com", None)).await);
    assert_eq!(short.base_url, "http://example.com");
    let spaced = last(&post(add("Spaced", "  http://spaced.example/v1  ", None)).await);
    assert_eq!(spaced.base_url, "http://spaced.example/v1");

    // Names lose Unicode White_Space at both ends and are compared under casefold.
    let strasse = last(&post(add("\u{a0}Strasse\u{3000}", "http://a.example", None)).await);
    assert_eq!(strasse.name, "Strasse");
    let sharp_s = post(add("Straße", "http://b.example", None)).await;
    assert_eq!(
        sharp_s.status_and_json(),
        (
            422,
            json!({"detail": "A provider named Straße already exists."})
        )
    );

    // Lengths count code points: 60 llamas fit, 61 do not.
    let fits = post(add(&"🦙".repeat(60), "http://c.example", None)).await;
    assert_eq!(fits.status, 200, "{}", fits.text());
    let too_long = post(add(&"🦙".repeat(61), "http://d.example", None)).await;
    assert_eq!(
        too_long.status_and_json(),
        (
            422,
            json!({"detail": [issue(
                &json!(["body", "name"]),
                "String should have at most 60 characters",
                "string_too_long",
            )]})
        )
    );

    // A key loses what Python's str.strip() takes, U+001F and U+0085 included.
    let key = format!("\u{1f}{FAKE_KEY}\u{85}");
    let keyed = last(&post(add("Keyed", "http://e.example", Some(&key))).await);
    assert_eq!(
        (keyed.api_key_set, keyed.api_key_hint.as_deref()),
        (true, Some("…3456"))
    );

    // The old catalogue route: the path only registers now.
    let old = api.app.get("/v1/llm/providers").await;
    assert_eq!(
        old.status_and_json(),
        (405, json!({"detail": "Method Not Allowed"}))
    );
}

// ---------------------------------------------------------------- the production wiring

/// The api as `vt-api` starts it (`build_container` on `Settings`, the real adapters), on a new
/// database in a temporary folder, which the test can open afterwards.
struct ProductionApi {
    folder: TempDir,
    /// `VT_SECRET_KEY`.
    secret_key: String,
}

impl ProductionApi {
    fn new() -> Self {
        Self {
            folder: TempDir::new().expect("a temporary folder"),
            secret_key: generate(),
        }
    }

    /// The settings `VT_*` would give, with `VT_SECRET_KEY` and the files in the folder, then
    /// `change`.
    fn settings(&self, change: impl FnOnce(&mut Settings)) -> Settings {
        let mut settings = Settings {
            secret_key: Some(Secret::new(self.secret_key.clone())),
            ..settings_in(self.folder.path())
        };
        change(&mut settings);
        settings
    }

    fn database_url(&self) -> String {
        self.settings(|_| {}).database_url
    }

    fn master(&self) -> MasterKey {
        load_master_key(
            Some(&self.secret_key),
            &self.folder.path().join("secret.key"),
            None,
        )
        .expect("the master key")
    }

    /// Starts the api on `settings`: drop it to stop it (the resources close the database).
    async fn start(&self, settings: &Settings) -> Running {
        let (container, resources) = match build_container(settings).await {
            Ok(started) => started,
            Err(error) => panic!("the api does not start: {error}"),
        };
        Running {
            app: spawn_app(settings, container),
            _resources: resources,
        }
    }
}

/// The api started by [`ProductionApi::start`]; the app stops first, then the resources close.
struct Running {
    app: TestApp,
    _resources: Resources,
}

/// A local URL nothing listens on: a provider call there fails at once, and nothing leaves.
fn closed_port_url() -> String {
    let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
    let port = probe.local_addr().expect("its address").port();
    drop(probe);
    format!("http://127.0.0.1:{port}/v1")
}

/// Every value of every row of every table, with where it is.
async fn stored_values(database: &Arc<Database>) -> Vec<(String, SqlValue)> {
    database
        .run(|connection| {
            let mut tables = connection
                .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")?;
            let names: Vec<String> = tables
                .query_map([], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            let mut values = Vec::new();
            for table in names {
                let mut rows = connection.prepare(&format!("SELECT * FROM \"{table}\""))?;
                let columns: Vec<String> = rows.column_names().map(str::to_owned).collect();
                let mut cursor = rows.query([])?;
                while let Some(row) = cursor.next()? {
                    for (index, column) in columns.iter().enumerate() {
                        values.push((format!("{table}.{column}"), row.get::<_, SqlValue>(index)?));
                    }
                }
            }
            Ok(values)
        })
        .await
        .expect("the stored rows")
}

fn holds(value: &SqlValue, secret: &str) -> bool {
    match value {
        SqlValue::Text(text) => text.contains(secret),
        SqlValue::Blob(bytes) => bytes
            .windows(secret.len())
            .any(|window| window == secret.as_bytes()),
        _ => false,
    }
}

/// Every change the settings screen can make with the environment's provider at `env_url`, the
/// one that once copied its key included (a provider at the environment's own preset and URL,
/// saved with the key left empty), after a model list that borrows the environment's key.
/// Returns that model list's answer, the others' answers, and the new provider's id.
async fn every_change_the_screen_can_make(
    app: &TestApp,
    env_url: &str,
) -> (Reply, Vec<Reply>, String) {
    // The environment's own connection, its key borrowed to list models: nothing listens.
    let borrowed = json!({"kind": "openai_compatible", "base_url": env_url, "api_key": null,
                          "provider_id": ENVIRONMENT_PROVIDER_ID});
    let listed = app.post("/v1/llm/models", &borrowed).await;
    let same_server = json!({"name": "Same server", "kind": "openai_compatible",
                             "base_url": env_url, "api_key": null});
    let cloud = json!({"name": "Cloud", "kind": "ollama_cloud",
                       "base_url": "https://ollama.com", "api_key": FAKE_KEY});
    let mut responses = vec![app.post("/v1/llm/providers", &same_server).await];
    let same_id = view(&responses[0])
        .providers
        .last()
        .expect("Same server")
        .id
        .clone();
    responses.push(app.post("/v1/llm/providers", &cloud).await);
    let changes = [
        (
            "/v1/llm/tasks/conversation".to_owned(),
            json!({"provider_id": same_id, "model": "m-env"}),
        ),
        (
            "/v1/llm/tasks/corrections".to_owned(),
            json!({"provider_id": ENVIRONMENT_PROVIDER_ID, "model": "m-env"}),
        ),
        (
            format!("/v1/llm/providers/{same_id}"),
            json!({"name": "Same server", "base_url": format!("{env_url}/"), "api_key": null}),
        ),
    ];
    for (url, body) in &changes {
        responses.push(app.put(url, body).await);
    }
    responses.push(app.get("/v1/llm/settings").await);
    (listed, responses, same_id)
}

/// What the database holds once the api stopped.
struct ReadBack {
    /// Each provider's row: id, URL, sealed key.
    sealed: Vec<(String, String, Option<Vec<u8>>)>,
    /// Every value of every row of every table.
    stored: Vec<(String, SqlValue)>,
    /// The sealed keys, opened, sorted.
    opened: Vec<String>,
}

async fn read_back(production: &ProductionApi) -> ReadBack {
    let database = open_database(&production.database_url(), &production.master())
        .expect("the database, opened again");
    let sealed: Vec<(String, String, Option<Vec<u8>>)> = database
        .run(|connection| {
            let mut rows = connection.prepare("SELECT id, base_url, api_key FROM llm_providers")?;
            rows.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect()
        })
        .await
        .expect("the providers' rows");
    let stored = stored_values(&database).await;
    let mut opened: Vec<String> = sealed
        .iter()
        .filter_map(|(id, base_url, key)| {
            let key = key.as_ref()?;
            Some(
                database
                    .secrets()
                    .open(key, &key_context(id, base_url))
                    .expect("a sealed key"),
            )
        })
        .collect();
    opened.sort();
    database.close();
    ReadBack {
        sealed,
        stored,
        opened,
    }
}

/// The files directly in `folder` whose bytes hold `secret`.
fn files_holding(folder: &std::path::Path, secret: &str) -> Vec<std::path::PathBuf> {
    fs::read_dir(folder)
        .expect("the folder")
        .map(|entry| entry.expect("an entry").path())
        .filter(|path| path.is_file())
        .filter(|path| {
            let bytes = fs::read(path).expect("a file");
            bytes
                .windows(secret.len())
                .any(|window| window == secret.as_bytes())
        })
        .collect()
}

#[tokio::test]
async fn the_environment_key_never_reaches_the_database() {
    // Anti-goal: no new copy of an environment secret in the database. Through the production
    // wiring, with `VT_LLM_API_KEY` set: every change the settings screen can make. Then every
    // stored row is read, sealed keys opened, and the files themselves searched.
    let production = ProductionApi::new();
    let env_url = closed_port_url();
    let settings = production.settings(|settings| {
        settings.llm_provider = ProviderKind::OpenaiCompatible;
        settings.llm_base_url = Url::parse(&env_url).expect("a URL");
        settings.llm_model = "m-env".to_owned();
        settings.llm_api_key = Secret::new(ENV_SECRET.to_owned());
    });
    let running = production.start(&settings).await;
    let (listed, responses, same_id) =
        every_change_the_screen_can_make(&running.app, &env_url).await;
    drop(running);

    assert_eq!(listed.status, 502, "{}", listed.text());
    let statuses: Vec<u16> = responses.iter().map(|response| response.status).collect();
    assert_eq!(statuses, vec![200; responses.len()]);
    let settings_view = view(responses.last().expect("the settings"));
    let key_set = |id: &str| {
        settings_view
            .providers
            .iter()
            .find(|p| p.id == id)
            .expect("a provider")
            .api_key_set
    };
    assert_eq!(
        (key_set(ENVIRONMENT_PROVIDER_ID), key_set(&same_id)),
        (true, false)
    );
    assert!(!listed.text().contains(ENV_SECRET));
    assert!(
        !responses
            .iter()
            .any(|response| response.text().contains(ENV_SECRET))
    );

    let database = read_back(&production).await;
    // its row never exists
    assert!(
        !database
            .sealed
            .iter()
            .any(|(id, _, _)| id == ENVIRONMENT_PROVIDER_ID)
    );
    let same_row = database
        .sealed
        .iter()
        .find(|(id, _, _)| *id == same_id)
        .expect("its row");
    assert_eq!(same_row.2, None); // no key was typed for it: none is stored
    assert_eq!(database.opened, vec![FAKE_KEY]); // Cloud's, so the keys were read
    let copies: Vec<&String> = database
        .stored
        .iter()
        .filter(|(_, value)| holds(value, ENV_SECRET))
        .map(|(at, _)| at)
        .collect();
    assert_eq!(copies, Vec::<&String>::new());
    // Plain SQLite now: the files themselves (the write-ahead log included) never held it.
    assert_eq!(
        files_holding(production.folder.path(), ENV_SECRET),
        Vec::<std::path::PathBuf>::new()
    );
}

#[tokio::test]
async fn an_empty_v0003_database_starts_on_the_environment() {
    // Python: a database left at revision 0003 with nothing saved is migrated, and the
    // environment applies. Every v0.2 database is a SQLCipher file, which the Rust api moves
    // aside before making a new one: the environment applies all the same.
    let production = ProductionApi::new();
    let settings = production.settings(|_| {});
    let file = production.folder.path().join("voice-tutor.db");
    let sqlcipher: Vec<u8> = (0..=u8::MAX)
        .cycle()
        .take(8192)
        .map(|byte| byte ^ 0x5a)
        .collect();
    fs::write(&file, sqlcipher).expect("a v0.2 file");

    let running = production.start(&settings).await;
    let app = &running.app;
    let settings_view = view(&app.get("/v1/llm/settings").await);

    assert_eq!(settings_view, environment_view("http://llm:8080/v1"));
}

#[tokio::test]
async fn the_conversation_on_the_environment_follows_a_new_vt_llm_model() {
    // The spec's GPU-offload case through the production wiring: Conversation stays on the
    // environment's provider, Corrections go to the cloud. After `VT_LLM_MODEL` changes and the
    // api starts again on the same database, the conversation is on the new model, not on the
    // one `.env` named when the settings were first saved.
    let production = ProductionApi::new();
    let cloud = json!({"name": "Cloud", "kind": "ollama_cloud",
                       "base_url": "https://ollama.com", "api_key": FAKE_KEY});
    let before_settings =
        production.settings(|settings| settings.llm_model = "m-before".to_owned());
    let running = production.start(&before_settings).await;
    let app = &running.app;
    let added = view(&app.post("/v1/llm/providers", &cloud).await);
    let cloud_id = added.providers.last().expect("Cloud").id.clone();
    let before = view(
        &app.put(
            "/v1/llm/tasks/corrections",
            &json!({"provider_id": cloud_id, "model": "gpt-oss:120b"}),
        )
        .await,
    );
    drop(running);

    let after_settings = production.settings(|settings| settings.llm_model = "m-after".to_owned());
    let running = production.start(&after_settings).await;
    let app = &running.app;
    let after = view(&app.get("/v1/llm/settings").await);

    let corrections = task(LlmTask::Corrections, &cloud_id, "gpt-oss:120b");
    let mut expected = vec![
        task(LlmTask::Conversation, ENVIRONMENT_PROVIDER_ID, "m-before"),
        corrections.clone(),
    ];
    expected.extend(following_notes_and_material());
    assert_eq!(before.tasks, expected);
    assert_eq!(after.source, Source::Saved);
    expected[0] = task(LlmTask::Conversation, ENVIRONMENT_PROVIDER_ID, "m-after");
    assert_eq!(after.tasks, expected);
}
