//! The HTTP tests' helpers (`http_app`, `learner_api`, `llm_api`, `contract`): the app on a real
//! port ([`spawn_app`]), its logs, and containers built from the fakes of `super::support`.
//!
//! Every JSON answer of a documented operation is recorded, and checked against the committed
//! `OpenAPI` document when the app is dropped ([`contract_violations`]).

#![allow(dead_code, reason = "each test target uses part of the helpers")]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use futures::FutureExt as _;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tracing::instrument::WithSubscriber as _;
use vt_api::app::router;
use vt_api::config::Settings;
use vt_api::container::{Container, Resources, StartError, build_container};
use vt_api::domain::llm::environment_config;
use vt_api::http::openapi::DOCUMENT;
use vt_api::secret::Secret;
use vt_api::services::learner::LearnerService;
use vt_api::services::llm::{LlmDeps, LlmService};
use vt_api::services::provider_gate::ProviderGate;
use vt_api::services::session_notebook::GateOnlyNotebook;
use vt_contracts::learner::{CefrLevel, ExplanationLanguage, LearnerProfile};
use vt_contracts::llm::ProviderKind;

use super::support::{
    BrokenStore, Logs, MemoryLearnerRepository, MemoryRepository, ScriptedFactory, capture_into,
    sequential_ids,
};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().expect("a helper's lock")
}

/// The dispatcher that [`capture_into`] runs its future with (every event, `TRACE` included,
/// written to `logs`), taken from inside that future, to give to threads.
fn dispatch_into(logs: &Logs) -> tracing::Dispatch {
    capture_into(logs, async {
        tracing::dispatcher::get_default(tracing::Dispatch::clone)
    })
    .now_or_never()
    .expect("a future that is ready at once")
}

// ---------------------------------------------------------------- the app over HTTP

/// The committed `OpenAPI` document, parsed once.
pub static OPENAPI: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(DOCUMENT).expect("apps/desktop/openapi.json is JSON"));

/// One answer of a documented operation with a JSON body, for the contract checks.
#[derive(Debug, Clone)]
pub struct Recorded {
    /// Upper case, as in `ROUTES`.
    pub method: String,
    /// The document's path template the request matched (`/v1/llm/providers/{provider_id}`).
    pub template: String,
    /// The path requested.
    pub path: String,
    pub status: u16,
    /// The body, or its text when it is not JSON although its type says so.
    pub body: Result<Value, String>,
}

/// An answer, read whole.
#[derive(Debug, Clone)]
pub struct Reply {
    pub status: u16,
    pub headers: http::HeaderMap,
    pub bytes: Vec<u8>,
}

impl Reply {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }

    /// The body as JSON; panics with the status and the text when it is not.
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes).unwrap_or_else(|error| {
            panic!(
                "a {} answer that is not JSON ({error}): {}",
                self.status,
                self.text()
            )
        })
    }

    /// The body as `T` (the contract types refuse unknown fields): Python's
    /// `model_validate_json`.
    pub fn parse<T: DeserializeOwned>(&self) -> T {
        serde_json::from_slice(&self.bytes).unwrap_or_else(|error| {
            panic!(
                "a {} answer that is not a {} ({error}): {}",
                self.status,
                std::any::type_name::<T>(),
                self.text()
            )
        })
    }

    /// Every value of the header `name`, joined with `, `; `None` when it was not sent.
    pub fn header(&self, name: &str) -> Option<String> {
        let values: Vec<String> = self
            .headers
            .get_all(name)
            .iter()
            .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
            .collect();
        (!values.is_empty()).then(|| values.join(", "))
    }

    /// The `Content-Type`, or `""`.
    pub fn content_type(&self) -> String {
        self.header("content-type").unwrap_or_default()
    }

    /// Python's `response.json()` after a `status_code` check: the status, then the body.
    pub fn status_and_json(&self) -> (u16, Value) {
        (self.status, self.json())
    }
}

/// The app serving on `127.0.0.1` on a port of its own, on a runtime of its own whose every
/// thread (workers and blocking ones) writes its logs to [`TestApp::logs`]. Dropping it stops the
/// server, then checks every recorded answer against the document ([`contract_violations`]),
/// unless the test is already failing.
pub struct TestApp {
    /// `http://127.0.0.1:<port>`.
    pub base_url: String,
    pub address: SocketAddr,
    /// No proxy, no redirects followed.
    pub client: reqwest::Client,
    logs: Logs,
    recorded: Arc<Mutex<Vec<Recorded>>>,
    runtime: Option<tokio::runtime::Runtime>,
}

/// The target of the line [`spawn_app`] logs on a server thread once it serves.
pub const SERVING_TARGET: &str = "vt_api_tests::serving";

/// Serves `router(settings, container, None)`: the local routes follow the settings.
pub fn spawn_app(settings: &Settings, container: Arc<Container>) -> TestApp {
    spawn_app_with(settings, container, None)
}

/// Serves `router(settings, container, local_routes)`.
pub fn spawn_app_with(
    settings: &Settings,
    container: Arc<Container>,
    local_routes: Option<bool>,
) -> TestApp {
    // Built here, so a router that panics fails the test that asked for it.
    serve(router(settings, container, local_routes))
}

/// Serves `app` as [`spawn_app`] serves the api's router.
pub fn serve(app: axum::Router) -> TestApp {
    let logs = Logs::default();
    let dispatch = dispatch_into(&logs);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(move || {
            // For the thread's whole life: a guard dropped would restore the previous default.
            std::mem::forget(tracing::dispatcher::set_default(&dispatch));
        })
        .build()
        .expect("the app's runtime");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
    listener
        .set_nonblocking(true)
        .expect("a non-blocking listener");
    let address = listener.local_addr().expect("the listener's address");
    runtime.spawn(async move {
        let listener = tokio::net::TcpListener::from_std(listener).expect("a tokio listener");
        tracing::info!(target: SERVING_TARGET, "serving on {address}");
        let service = app.into_make_service_with_connect_info::<SocketAddr>();
        axum::serve(listener, service)
            .await
            .expect("the app serves");
    });
    TestApp {
        base_url: format!("http://{address}"),
        address,
        client: http_client(),
        logs,
        recorded: Arc::new(Mutex::new(Vec::new())),
        runtime: Some(runtime),
    }
}

/// The tests' client: plain HTTP to the app (TLS set up with ring only because reqwest asks for
/// a provider), no proxy, redirects answered, not followed.
fn http_client() -> reqwest::Client {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("TLS versions")
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(150))
        .tls_backend_preconfigured(tls)
        .build()
        .expect("the tests' HTTP client")
}

impl TestApp {
    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }

    /// Python's `client.request(method, url, json=body)`: no body at all for `None`.
    pub async fn request(&self, method: &str, path: &str, body: Option<&Value>) -> Reply {
        let method = reqwest::Method::from_bytes(method.as_bytes()).expect("an HTTP method");
        let mut request = self.client.request(method, self.url(path));
        if let Some(body) = body {
            request = request
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(serde_json::to_vec(body).expect("a JSON body"));
        }
        self.send(request).await
    }

    pub async fn get(&self, path: &str) -> Reply {
        self.request("GET", path, None).await
    }

    pub async fn delete(&self, path: &str) -> Reply {
        self.request("DELETE", path, None).await
    }

    pub async fn post(&self, path: &str, body: &Value) -> Reply {
        self.request("POST", path, Some(body)).await
    }

    pub async fn put(&self, path: &str, body: &Value) -> Reply {
        self.request("PUT", path, Some(body)).await
    }

    /// Sends `request` (built on [`TestApp::client`]) and records its answer.
    pub async fn send(&self, request: reqwest::RequestBuilder) -> Reply {
        let (method, path, reply) = self.exchange(request).await;
        self.record(&method, &path, &reply);
        reply
    }

    /// Sends `request` without recording its answer: for answers the document does not describe
    /// on purpose.
    pub async fn send_unrecorded(&self, request: reqwest::RequestBuilder) -> Reply {
        self.exchange(request).await.2
    }

    async fn exchange(&self, request: reqwest::RequestBuilder) -> (String, String, Reply) {
        let request = request.build().expect("a request");
        let method = request.method().as_str().to_owned();
        let path = request.url().path().to_owned();
        let response = self
            .client
            .execute(request)
            .await
            .unwrap_or_else(|error| panic!("{method} {path}: no answer: {error}"));
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let bytes = response
            .bytes()
            .await
            .unwrap_or_else(|error| panic!("{method} {path}: the body broke off: {error}"))
            .to_vec();
        (
            method,
            path,
            Reply {
                status,
                headers,
                bytes,
            },
        )
    }

    fn record(&self, method: &str, path: &str, reply: &Reply) {
        let Some(template) = documented_template(method, path) else {
            return;
        };
        if reply.bytes.is_empty() || !reply.content_type().starts_with("application/json") {
            return;
        }
        let body = serde_json::from_slice(&reply.bytes).map_err(|_| reply.text());
        lock(&self.recorded).push(Recorded {
            method: method.to_owned(),
            template,
            path: path.to_owned(),
            status: reply.status,
            body,
        });
    }

    /// Every JSON answer of a documented operation so far, in order.
    pub fn recorded(&self) -> Vec<Recorded> {
        lock(&self.recorded).clone()
    }

    /// What the server logged so far.
    pub fn logs(&self) -> Logs {
        self.logs.clone()
    }
}

impl Drop for TestApp {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
        if std::thread::panicking() {
            return;
        }
        let violations = contract_violations(&self.recorded());
        assert!(
            violations.is_empty(),
            "answers the committed OpenAPI document does not describe:\n{}",
            violations.join("\n")
        );
    }
}

/// The document's path template that `path` matches, if the document gives it `method`. A
/// `{name}` segment matches any non-empty segment; the template with the fewest of them wins.
pub fn documented_template(method: &str, path: &str) -> Option<String> {
    let segments: Vec<&str> = path.split('/').collect();
    let method = method.to_lowercase();
    OPENAPI["paths"]
        .as_object()
        .expect("the document has paths")
        .iter()
        .filter(|(_, operations)| operations.get(&method).is_some())
        .filter_map(|(template, _)| {
            let parts: Vec<&str> = template.split('/').collect();
            let matches = parts.len() == segments.len()
                && parts.iter().zip(&segments).all(|(part, segment)| {
                    part == segment || (part.starts_with('{') && !segment.is_empty())
                });
            matches.then(|| {
                (
                    parts.iter().filter(|part| part.starts_with('{')).count(),
                    template,
                )
            })
        })
        .min()
        .map(|(_, template)| template.clone())
}

/// The schema the document gives the JSON body of `status` answers to `method template`.
pub fn response_schema(method: &str, template: &str, status: u16) -> Option<&'static Value> {
    let schema = &OPENAPI["paths"][template][method.to_lowercase()]["responses"]
        [status.to_string()]["content"]["application/json"]["schema"];
    (!schema.is_null()).then_some(schema)
}

/// A validator for `schema`, its `$ref`s resolved against the whole document, formats checked.
pub fn validator_for(schema: &Value) -> jsonschema::Validator {
    let root = serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "allOf": [schema],
        "components": OPENAPI["components"].clone(),
    });
    jsonschema::draft202012::options()
        .should_validate_formats(true)
        .build(&root)
        .unwrap_or_else(|error| panic!("{schema}: the schema does not compile: {error}"))
}

/// Every way the `recorded` answers depart from the document: a status it does not list for
/// the operation, a body that is not JSON, or one its schema refuses. One line each.
pub fn contract_violations(recorded: &[Recorded]) -> Vec<String> {
    let mut validators: HashMap<(String, String, u16), jsonschema::Validator> = HashMap::new();
    let mut violations = Vec::new();
    for answer in recorded {
        let at = format!(
            "{} {} ({}) answered {}",
            answer.method, answer.path, answer.template, answer.status
        );
        let body = match &answer.body {
            Ok(body) => body,
            Err(text) => {
                violations.push(format!(
                    "{at}: a JSON type, a body that is not JSON: {text}"
                ));
                continue;
            }
        };
        let Some(schema) = response_schema(&answer.method, &answer.template, answer.status) else {
            violations.push(format!(
                "{at}, a status the document gives no JSON body: {body}"
            ));
            continue;
        };
        let key = (
            answer.method.clone(),
            answer.template.clone(),
            answer.status,
        );
        let validator = validators
            .entry(key)
            .or_insert_with(|| validator_for(schema));
        for error in validator.iter_errors(body) {
            violations.push(format!(
                "{at}: at {:?}: {error}",
                error.instance_path().to_string()
            ));
        }
    }
    violations
}

// ---------------------------------------------------------------- containers

/// The learner service's environment in every HTTP test: B1, native explanations.
pub fn learner_environment() -> LearnerProfile {
    LearnerProfile {
        level: CefrLevel::B1,
        explanations: ExplanationLanguage::Native,
    }
}

/// The learner's native language (`VT_LEARNER_L1`) in every HTTP test.
pub const NATIVE_LANGUAGE: &str = "es";

/// The environment's provider of the fake container: llama.cpp in Docker.
pub const FAKE_ENV_URL: &str = "http://llm:8080/v1";
pub const FAKE_ENV_MODEL: &str = "gemma-3-4b-it-q4";

/// A container on fakes, and the fakes, to script or inspect.
pub struct FakeContainer {
    pub container: Arc<Container>,
    pub factory: Arc<ScriptedFactory>,
    pub llm_settings: Arc<MemoryRepository>,
    pub learner_profile: Arc<MemoryLearnerRepository>,
    /// The container's provider gate, shared with its notebook.
    pub gate: Arc<ProviderGate>,
    /// The container's notebook: milestone 2's stand-in, whose saved records are kept.
    pub notebook: Arc<GateOnlyNotebook>,
}

/// A container of `llm` and `learner`, with a provider gate of its own and milestone 2's
/// notebook on that gate ([`GateOnlyNotebook`]).
pub fn container_of(llm: Arc<LlmService>, learner: Arc<LearnerService>) -> Container {
    let gate = Arc::new(ProviderGate::new());
    let notebook = Arc::new(GateOnlyNotebook::new(Arc::clone(&gate)));
    Container {
        llm,
        learner,
        gate,
        notebook,
    }
}

/// The LLM service over a [`MemoryRepository`] and a [`ScriptedFactory`] (the environment's
/// provider: [`FAKE_ENV_URL`], [`FAKE_ENV_MODEL`], no key; ids `p1`, `p2`…), the learner service
/// over a [`MemoryLearnerRepository`] ([`learner_environment`], [`NATIVE_LANGUAGE`]), and a
/// [`GateOnlyNotebook`] on the container's gate.
pub fn fake_container() -> FakeContainer {
    let factory = ScriptedFactory::new();
    let llm_settings = MemoryRepository::new();
    let learner_profile = MemoryLearnerRepository::new();
    let llm = LlmService::new(LlmDeps {
        repository: llm_settings.clone(),
        chat_models: factory.clone(),
        environment: environment_config(
            ProviderKind::OpenaiCompatible,
            FAKE_ENV_URL,
            FAKE_ENV_MODEL,
            Secret::default(),
            None,
        ),
        new_id: sequential_ids(),
        warm_up: None,
    });
    let learner = LearnerService::new(
        learner_profile.clone(),
        learner_environment(),
        NATIVE_LANGUAGE.to_owned(),
    );
    let gate = Arc::new(ProviderGate::new());
    let notebook = Arc::new(GateOnlyNotebook::new(Arc::clone(&gate)));
    FakeContainer {
        container: Arc::new(Container {
            llm: Arc::new(llm),
            learner: Arc::new(learner),
            gate: Arc::clone(&gate),
            notebook: notebook.clone(),
        }),
        factory,
        llm_settings,
        learner_profile,
        gate,
        notebook,
    }
}

/// A container whose stores always fail ([`BrokenStore`]).
pub fn broken_container() -> Arc<Container> {
    let llm = LlmService::new(LlmDeps {
        repository: Arc::new(BrokenStore),
        chat_models: ScriptedFactory::new(),
        environment: environment_config(
            ProviderKind::OpenaiCompatible,
            FAKE_ENV_URL,
            FAKE_ENV_MODEL,
            Secret::default(),
            None,
        ),
        new_id: sequential_ids(),
        warm_up: None,
    });
    let learner = LearnerService::new(
        Arc::new(BrokenStore),
        learner_environment(),
        NATIVE_LANGUAGE.to_owned(),
    );
    Arc::new(container_of(Arc::new(llm), Arc::new(learner)))
}

/// `build_container(settings)`, run on a runtime of its own whose every thread logs into the
/// returned [`Logs`] (a database opened on a blocking thread included).
pub async fn build_container_logged(
    settings: &Settings,
) -> (Result<(Arc<Container>, Resources), StartError>, Logs) {
    let logs = Logs::default();
    let dispatch = dispatch_into(&logs);
    let on_start = dispatch.clone();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .on_thread_start(move || {
            std::mem::forget(tracing::dispatcher::set_default(&on_start));
        })
        .build()
        .expect("a runtime to start on");
    let settings = settings.clone();
    let built = runtime
        .spawn(async move { build_container(&settings).await }.with_subscriber(dispatch))
        .await
        .expect("build_container ran to its end");
    runtime.shutdown_background();
    (built, logs)
}

/// The production wiring's settings with everything it writes in `folder`: the database
/// (`voice-tutor.db`), the key file (`secret.key`) and the learning folder (`notes`). No
/// `VT_SECRET_KEY`, and never the OS keyring.
pub fn settings_in(folder: &Path) -> Settings {
    Settings {
        database_url: format!("sqlite:///{}", folder.join("voice-tutor.db").display()),
        secret_key: None,
        secret_key_file: folder.join("secret.key"),
        keyring: false,
        notes_dir: folder.join("notes"),
        ..Settings::defaults()
    }
}
