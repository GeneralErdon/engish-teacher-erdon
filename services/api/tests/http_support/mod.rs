//! The HTTP tests' helpers (`http_app`, `learner_api`, `llm_api`, `speech_api`, `notebook_api`,
//! `library_api`, `contract`): the app on a real port ([`spawn_app`]), its logs, and containers
//! built from the fakes of `super::support`.
//!
//! Every container carries the learning folder as `build_container` wires it ([`learning`]): the
//! real notebook service, note-taker and library over a real folder in a temporary directory,
//! which lives as long as the container does. The note-taker is not running unless a test starts
//! it (`NotebookService::start`).
//!
//! Every JSON answer of a documented operation is recorded, and checked against the committed
//! `OpenAPI` document when the app is dropped ([`contract_violations`]).
//!
//! The speech routes run on the real speech adapters against fake servers: Speaches on wiremock
//! ([`FakeSpeaches`]), and the Hugging Face Hub on threads of its own ([`FakeHub`]), whose
//! downloads run until they are stopped, into a temporary models folder ([`speech_app`]). The
//! other containers' speech has no server running at all ([`quiet_speech`]).

#![allow(dead_code, reason = "each test target uses part of the helpers")]

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use futures::FutureExt as _;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tempfile::TempDir;
use tracing::instrument::WithSubscriber as _;
use url::Url;
use vt_api::adapters::folder_browser::LocalFolderBrowser;
use vt_api::adapters::hf_download::{Hub, repo_folder_name};
use vt_api::adapters::http_client;
use vt_api::adapters::local_folder::LocalFolderStore;
use vt_api::adapters::model_files::HfModelFiles;
use vt_api::adapters::openai_stt::OpenAiSpeechToText;
use vt_api::adapters::openai_tts::{OpenAiTextToSpeech, TtsOptions};
use vt_api::adapters::secret_key::{KeySource, MasterKey};
use vt_api::adapters::speaches::SpeachesServer;
use vt_api::adapters::sql::database::{Database, open_database};
use vt_api::adapters::sql::speech_settings::SqlSpeechSettingsRepository;
use vt_api::adapters::whispercpp::{CONNECT_TIMEOUT_S, WhisperCppSpeechToText};
use vt_api::app::router;
use vt_api::config::Settings;
use vt_api::container::{Container, Resources, StartError, build_container};
use vt_api::domain::llm::environment_config;
use vt_api::domain::local_models::LOCAL_CHAT;
use vt_api::domain::notebook::paths::RelPath;
use vt_api::domain::speech::{DEFAULT_GPU_MODEL, single_file_repos, split_model_id};
use vt_api::http::openapi::DOCUMENT;
use vt_api::ports::notebook::{
    Entry, Expected, FileText, FolderBrowser, FolderError, FolderStore, FolderStoreFactory, Homes,
    NotebookSettingsRepository, ProviderWait,
};
use vt_api::ports::speech::{ModelFiles, SpeechSettingsRepository};
use vt_api::pydatetime::system_zone;
use vt_api::secret::Secret;
use vt_api::services::folder_cache::FolderCache;
use vt_api::services::learner::LearnerService;
use vt_api::services::library::{LibraryService, LibraryWorker};
use vt_api::services::llm::{LlmDeps, LlmService};
use vt_api::services::notebook::{NoteTaker, NotebookDeps, NotebookService};
use vt_api::services::notebook_worker::{NotebookWorker, WorkerDeps};
use vt_api::services::provider_gate::ProviderGate;
use vt_api::services::speech::{Clock, SpeechDeps, SpeechService};
use vt_contracts::learner::{CefrLevel, ExplanationLanguage, LearnerProfile};
use vt_contracts::llm::ProviderKind;
use vt_contracts::speech::{SpeechMode, SpeechSettings, SttEngine};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::support::{
    BrokenStore, Logs, MemoryLearnerRepository, MemoryNotebookSettings, MemoryRepository,
    MemorySpeechRepository, ScriptedFactory, capture_into, sequential_ids,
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
    serve_on(app, 2)
}

/// Serves `app` on a runtime of `workers` worker threads (and the blocking ones).
pub fn serve_on(app: axum::Router, workers: usize) -> TestApp {
    serve_on_stacks(app, workers, None)
}

/// Serves `app` as [`serve_on`] does, every thread of its runtime on a stack of `stack_size`
/// bytes, if given (else tokio's default, 2 MiB, as the api's own runtime).
pub fn serve_on_stacks(app: axum::Router, workers: usize, stack_size: Option<usize>) -> TestApp {
    let logs = Logs::default();
    let dispatch = dispatch_into(&logs);
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    if let Some(stack_size) = stack_size {
        builder.thread_stack_size(stack_size);
    }
    let runtime = builder
        .worker_threads(workers)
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
        self.send(self.build(method, path, body)).await
    }

    /// [`TestApp::request`], its answer not recorded: for answers the document does not describe
    /// on purpose (`FastAPI`'s document lists no `HTTPException` answer).
    pub async fn request_unrecorded(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Reply {
        self.send_unrecorded(self.build(method, path, body)).await
    }

    fn build(&self, method: &str, path: &str, body: Option<&Value>) -> reqwest::RequestBuilder {
        let method = reqwest::Method::from_bytes(method.as_bytes()).expect("an HTTP method");
        let mut request = self.client.request(method, self.url(path));
        if let Some(body) = body {
            request = request
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(serde_json::to_vec(body).expect("a JSON body"));
        }
        request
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

// ---------------------------------------------------------------- the learning folder

/// The users' homes as given: `~` is `home`, and no `~name` has one.
pub struct GivenHome(pub Option<PathBuf>);

impl Homes for GivenHome {
    fn home(&self) -> Option<PathBuf> {
        self.0.clone()
    }

    fn user_home(&self, _name: &str) -> Option<PathBuf> {
        None
    }
}

/// What the learning folder of a container is built on, besides the LLM and learner services
/// and the gate.
pub struct LearningSetup {
    /// `VT_NOTES_DIR`: the folder in use while no other is saved.
    pub notes_dir: PathBuf,
    pub settings: Arc<dyn NotebookSettingsRepository>,
    /// Settings' folder browser: the local disk's, or none.
    pub browser: Option<Arc<dyn FolderBrowser>>,
    pub homes: Arc<dyn Homes>,
    /// The api's working folder.
    pub cwd: PathBuf,
    /// The temporary folder the paths above are in, kept as long as the folder stores are.
    pub keep: Option<Arc<TempDir>>,
    /// The folders: the local disk's ([`local_disk`]), or a test's.
    pub folders: FolderStoreFactory,
}

/// The local disk's folders, as the api makes them (`LocalFolderStore`).
pub fn local_disk() -> FolderStoreFactory {
    Arc::new(|root: &Path| -> Arc<dyn FolderStore> {
        Arc::new(LocalFolderStore::new(root.to_path_buf()))
    })
}

impl LearningSetup {
    /// In a temporary folder of its own: `VT_NOTES_DIR` is `<folder>/notes` (not created), the
    /// api runs in `<folder>`, and its user's home is `<folder>/home` (not created); the local
    /// disk's folder browser.
    pub fn in_temporary_folder(settings: Arc<dyn NotebookSettingsRepository>) -> Self {
        let folder = Arc::new(TempDir::new().expect("a temporary folder"));
        Self {
            notes_dir: folder.path().join("notes"),
            settings,
            browser: Some(Arc::new(LocalFolderBrowser)),
            homes: Arc::new(GivenHome(Some(folder.path().join("home")))),
            cwd: folder.path().to_path_buf(),
            keep: Some(folder),
            folders: local_disk(),
        }
    }

    /// The temporary folder the paths are in, when there is one.
    pub fn folder(&self) -> Option<PathBuf> {
        self.keep.as_ref().map(|folder| folder.path().to_path_buf())
    }
}

/// The notebook, its note-taker and the library.
pub struct Learning {
    pub notebook: Arc<NotebookService>,
    pub worker: Arc<NotebookWorker>,
    pub library: Arc<LibraryService>,
}

/// The learning folder as `container.py`'s `_notebook` wires it: the note-taker built first,
/// reading Automatic material from the settings; one `gate`, one `state.json` lock and one read
/// cache for the service, the note-taker and the library. Ids are `w1`, `r2`…: the note-taker's
/// and the service's from one count.
pub fn learning(
    llm: &Arc<LlmService>,
    learner: &Arc<LearnerService>,
    gate: &Arc<ProviderGate>,
    setup: LearningSetup,
) -> Learning {
    let keep = setup.keep;
    let stores = setup.folders;
    let folders: FolderStoreFactory = Arc::new(move |root: &Path| -> Arc<dyn FolderStore> {
        let _kept = &keep;
        stores(root)
    });
    let state_lock = Arc::new(tokio::sync::Mutex::new(()));
    let cache = Arc::new(FolderCache::new(system_zone()));
    let now: Arc<dyn Fn() -> chrono::DateTime<chrono::FixedOffset> + Send + Sync> =
        Arc::new(|| chrono::Local::now().fixed_offset());
    let ids = Arc::new(std::sync::atomic::AtomicUsize::new(1));
    let count = |prefix: &'static str| -> Arc<dyn Fn() -> String + Send + Sync> {
        let ids = Arc::clone(&ids);
        Arc::new(move || {
            format!(
                "{prefix}{}",
                ids.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            )
        })
    };
    let settings = Arc::clone(&setup.settings);
    let worker = NotebookWorker::new(WorkerDeps {
        llm: Arc::clone(llm),
        learner: Arc::clone(learner),
        folders: Arc::clone(&folders),
        gate: Arc::clone(gate) as Arc<dyn ProviderWait>,
        auto_material: Arc::new(move || {
            let settings = Arc::clone(&settings);
            Box::pin(async move {
                Ok(settings
                    .load()
                    .await?
                    .is_some_and(|saved| saved.auto_material))
            })
        }),
        now: Arc::clone(&now),
        new_id: count("w"),
        state_lock: Arc::clone(&state_lock),
        cache: Arc::clone(&cache),
    });
    let notebook = NotebookService::new(NotebookDeps {
        repository: setup.settings,
        folders,
        default_folder: setup.notes_dir,
        worker: Arc::clone(&worker) as Arc<dyn NoteTaker>,
        gate: Arc::clone(gate),
        now: Arc::clone(&now),
        new_id: count("r"),
        state_lock,
        cache: Arc::clone(&cache),
        browser: setup.browser,
        homes: setup.homes,
        cwd: setup.cwd,
    });
    let library = LibraryService::new(
        Arc::clone(&notebook),
        Arc::clone(&worker) as Arc<dyn LibraryWorker>,
        cache,
        now,
    );
    Learning {
        notebook,
        worker,
        library,
    }
}

/// The container of these services, the gate and the learning folder; without local mode's
/// services, as outside local mode.
pub fn container_with(
    llm: Arc<LlmService>,
    learner: Arc<LearnerService>,
    speech: Arc<SpeechService>,
    gate: Arc<ProviderGate>,
    learning: &Learning,
) -> Container {
    Container {
        llm,
        learner,
        speech,
        gate,
        notebook: Arc::clone(&learning.notebook),
        library: Arc::clone(&learning.library),
        engines: None,
        system: None,
        setup: None,
        local_models: None,
        speech_check: None,
    }
}

/// A local folder in a race: reading `read`'s path, or writing `write`'s, fails with its error
/// (another app making or removing that entry in the instant between the service's look and
/// its step). Everything else is the local disk's.
pub struct RacingStore {
    inner: LocalFolderStore,
    read: Option<(RelPath, FolderError)>,
    write: Option<(RelPath, FolderError)>,
}

impl RacingStore {
    /// The factory of these stores.
    pub fn factory(
        read: Option<(&str, FolderError)>,
        write: Option<(&str, FolderError)>,
    ) -> FolderStoreFactory {
        let read = read.map(|(path, error)| (RelPath::new(path), error));
        let write = write.map(|(path, error)| (RelPath::new(path), error));
        Arc::new(move |root: &Path| -> Arc<dyn FolderStore> {
            Arc::new(Self {
                inner: LocalFolderStore::new(root.to_path_buf()),
                read: read.clone(),
                write: write.clone(),
            })
        })
    }

    fn failing(
        planted: Option<&(RelPath, FolderError)>,
        path: &RelPath,
    ) -> Result<(), FolderError> {
        match planted {
            Some((at, error)) if at == path => Err(error.clone()),
            _ => Ok(()),
        }
    }
}

#[async_trait::async_trait]
impl FolderStore for RacingStore {
    fn root(&self) -> &Path {
        self.inner.root()
    }

    async fn ensure(&self) -> Result<(), FolderError> {
        self.inner.ensure().await
    }

    async fn read(&self, path: &RelPath) -> Result<Option<FileText>, FolderError> {
        Self::failing(self.read.as_ref(), path)?;
        self.inner.read(path).await
    }

    async fn write(&self, path: &RelPath, text: &str) -> Result<(), FolderError> {
        Self::failing(self.write.as_ref(), path)?;
        self.inner.write(path, text).await
    }

    async fn write_if_unchanged(
        &self,
        path: &RelPath,
        text: &str,
        expected: Expected,
    ) -> Result<bool, FolderError> {
        Self::failing(self.write.as_ref(), path)?;
        self.inner.write_if_unchanged(path, text, expected).await
    }

    async fn list(
        &self,
        directory: &RelPath,
        recursive: bool,
    ) -> Result<Vec<RelPath>, FolderError> {
        self.inner.list(directory, recursive).await
    }

    async fn scan(&self, directory: &RelPath, recursive: bool) -> Result<Vec<Entry>, FolderError> {
        self.inner.scan(directory, recursive).await
    }

    async fn make_folder(&self, path: &RelPath) -> Result<(), FolderError> {
        Self::failing(self.write.as_ref(), path)?;
        self.inner.make_folder(path).await
    }

    async fn move_entry(&self, source: &RelPath, target: &RelPath) -> Result<(), FolderError> {
        Self::failing(self.write.as_ref(), target)?;
        self.inner.move_entry(source, target).await
    }

    async fn trash(&self, path: &RelPath) -> Result<RelPath, FolderError> {
        Self::failing(self.write.as_ref(), path)?;
        self.inner.trash(path).await
    }
}

// ---------------------------------------------------------------- containers on fakes

/// A container on fakes, and the fakes, to script or inspect.
pub struct FakeContainer {
    pub container: Arc<Container>,
    pub factory: Arc<ScriptedFactory>,
    pub llm_settings: Arc<MemoryRepository>,
    pub learner_profile: Arc<MemoryLearnerRepository>,
    /// Where the container's speech service keeps its settings.
    pub speech_settings: Arc<MemorySpeechRepository>,
    /// The container's provider gate, shared with its notebook.
    pub gate: Arc<ProviderGate>,
    /// The container's notebook: the real service, its note-taker not running.
    pub notebook: Arc<NotebookService>,
    pub worker: Arc<NotebookWorker>,
    pub library: Arc<LibraryService>,
    /// Where the notebook keeps its settings.
    pub notebook_settings: Arc<MemoryNotebookSettings>,
    /// The temporary folder of the learning folder ([`LearningSetup::in_temporary_folder`]).
    pub folder: PathBuf,
    /// `VT_NOTES_DIR`: `<folder>/notes`, not created.
    pub notes_dir: PathBuf,
}

/// A container of `llm`, `learner` and `speech`, with a provider gate of its own and the
/// learning folder on that gate, in a temporary folder ([`LearningSetup::in_temporary_folder`]),
/// its settings in memory.
pub fn container_of(
    llm: Arc<LlmService>,
    learner: Arc<LearnerService>,
    speech: Arc<SpeechService>,
) -> Container {
    let gate = Arc::new(ProviderGate::new());
    let learning = learning(
        &llm,
        &learner,
        &gate,
        LearningSetup::in_temporary_folder(MemoryNotebookSettings::new()),
    );
    container_with(llm, learner, speech, gate, &learning)
}

/// The LLM service over a [`MemoryRepository`] and a [`ScriptedFactory`] (the environment's
/// provider: [`FAKE_ENV_URL`], [`FAKE_ENV_MODEL`], no key; ids `p1`, `p2`…), the learner service
/// over a [`MemoryLearnerRepository`] ([`learner_environment`], [`NATIVE_LANGUAGE`]), the speech
/// service with no server running over a [`MemorySpeechRepository`] ([`quiet_speech`]), and the
/// learning folder on the container's gate, in a temporary folder
/// ([`LearningSetup::in_temporary_folder`]), its settings in a [`MemoryNotebookSettings`].
pub fn fake_container() -> FakeContainer {
    let factory = ScriptedFactory::new();
    let llm_settings = MemoryRepository::new();
    let learner_profile = MemoryLearnerRepository::new();
    let llm = Arc::new(LlmService::new(LlmDeps {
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
    }));
    let learner = Arc::new(LearnerService::new(
        learner_profile.clone(),
        learner_environment(),
        NATIVE_LANGUAGE.to_owned(),
    ));
    let speech_settings = MemorySpeechRepository::new();
    let gate = Arc::new(ProviderGate::new());
    let notebook_settings = MemoryNotebookSettings::new();
    let setup = LearningSetup::in_temporary_folder(notebook_settings.clone());
    let folder = setup.folder().expect("a temporary folder");
    let notes_dir = setup.notes_dir.clone();
    let learning = learning(&llm, &learner, &gate, setup);
    let container = container_with(
        llm,
        learner,
        quiet_speech(speech_settings.clone()),
        Arc::clone(&gate),
        &learning,
    );
    FakeContainer {
        container: Arc::new(container),
        factory,
        llm_settings,
        learner_profile,
        speech_settings,
        gate,
        notebook: learning.notebook,
        worker: learning.worker,
        library: learning.library,
        notebook_settings,
        folder,
        notes_dir,
    }
}

/// A container whose stores always fail ([`BrokenStore`]), the speech and notebook settings'
/// included.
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
    let learner = Arc::new(LearnerService::new(
        Arc::new(BrokenStore),
        learner_environment(),
        NATIVE_LANGUAGE.to_owned(),
    ));
    let llm = Arc::new(llm);
    let gate = Arc::new(ProviderGate::new());
    let learning = learning(
        &llm,
        &learner,
        &gate,
        LearningSetup::in_temporary_folder(Arc::new(BrokenStore)),
    );
    Arc::new(container_with(
        llm,
        learner,
        quiet_speech(Arc::new(BrokenStore)),
        gate,
        &learning,
    ))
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

// ---------------------------------------------------------------- speech

/// Speaches' recognition default (`VT_STT_MODEL`).
pub const WHISPER: &str = "Systran/faster-distil-whisper-small.en";
pub const SMALL: &str = "Systran/faster-whisper-small.en";
pub const TINY: &str = "Systran/faster-whisper-tiny.en";
/// The voice default (`VT_TTS_MODEL`).
pub const KOKORO: &str = "speaches-ai/Kokoro-82M-v1.0-ONNX";
pub const KOKORO_INT8: &str = "speaches-ai/Kokoro-82M-v1.0-ONNX-int8";
/// whisper.cpp's default (`VT_STT_GPU_MODEL`), a single file of a repository.
pub const SMALL_Q8: &str = DEFAULT_GPU_MODEL;
/// A voice model of the fake registry whose id holds a space, for the query's decoding.
pub const SPACED_VOICES: &str = "voices/with space";
/// More voice models of the fake registry, with Heart alone, whose ids only a query decoded as
/// `parse_qsl` decodes it names: a `+`, a `;`, an `=`, a `%`, a non-ASCII letter, a NUL, and
/// U+FFFD where bytes are not UTF-8 (three, or one then `a`).
pub const ODD_VOICES: [&str; 8] = [
    "voices/a+b",
    "voices/a;b",
    "voices/a=b",
    "voices/100%",
    "voices/\u{e9}",
    "voices/a\u{0}b",
    "voices/\u{fffd}\u{fffd}\u{fffd}",
    "voices/\u{fffd}a",
];

/// What Speaches holds in `test_speech_api.py` (`installed`, shared with the models folder,
/// which also holds [`SMALL_Q8`]): two recognition models and Kokoro's two voice models.
pub const SPEACHES_INSTALLED: [&str; 4] = [WHISPER, SMALL, KOKORO, KOKORO_INT8];

/// The samples the fake voice server speaks for any text: 100 of them, PCM16 little-endian (the
/// Python fixture's `_pcm`, `b"\x01\x00" * 100`).
pub fn pcm() -> Vec<u8> {
    [1_u8, 0].repeat(100)
}

/// Heart and Emma, Kokoro's voices as the routes answer them.
pub fn kokoro_voices() -> Value {
    json!([
        {"id": "af_heart", "name": "Heart", "accent": "american", "gender": "female"},
        {"id": "bf_emma", "name": "Emma", "accent": "british", "gender": "female"},
    ])
}

/// The speech settings when nothing is saved (Python's `speech_defaults` fixture), which are
/// `Settings::defaults()`'s.
pub fn speech_defaults() -> SpeechSettings {
    SpeechSettings {
        stt_model: WHISPER.to_owned(),
        stt_engine: SttEngine::Openai,
        stt_gpu_model: DEFAULT_GPU_MODEL.to_owned(),
        tts_model: KOKORO.to_owned(),
        tts_voice: "af_heart".to_owned(),
        tts_speed: 0.95,
        max_turn_s: 120,
    }
}

/// A base URL (`…/v1`) where nothing listens: every connection is refused.
pub fn refused_base() -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let address = listener.local_addr().expect("an address");
    drop(listener);
    Url::parse(&format!("http://{address}/v1")).expect("a URL")
}

/// Seconds since it was made (Python's `time.perf_counter`).
fn perf_counter() -> Clock {
    let start = Instant::now();
    Arc::new(move || start.elapsed().as_secs_f64())
}

/// Services mode's speech service, wired by hand as `container.py`'s `_services` wires it: the
/// speech clients at `stt` and `tts` (with the key `none`), Speaches at each (recognition at
/// `stt`, voices at `tts`), whisper.cpp at `gpu` (models root `/models`), and `files`.
pub fn services_speech(
    repository: Arc<dyn SpeechSettingsRepository>,
    stt: &Url,
    tts: &Url,
    gpu: &Url,
    files: Option<Arc<dyn ModelFiles>>,
) -> Arc<SpeechService> {
    let http = http_client::client(false);
    SpeechService::new(SpeechDeps {
        repository,
        stt: Arc::new(OpenAiSpeechToText::new(
            http_client::long_answers(false, http_client::TIMEOUT),
            stt.clone(),
        )),
        tts: Arc::new(OpenAiTextToSpeech::new(
            http.clone(),
            tts.clone(),
            "none".to_owned(),
            TtsOptions::default(),
        )),
        recognition_server: Arc::new(SpeachesServer::new(http.clone(), stt.clone())),
        voice_server: Arc::new(SpeachesServer::new(http, tts.clone())),
        files,
        defaults: speech_defaults(),
        gpu_stt: Some(Arc::new(WhisperCppSpeechToText::new(
            http_client::long_answers(false, Duration::from_secs(CONNECT_TIMEOUT_S)),
            gpu.clone(),
            "/models".to_owned(),
        ))),
        clock: perf_counter(),
        mode: SpeechMode::Services,
        models_changed: None,
    })
}

/// The speech service of a container whose speech servers are not running: Speaches, the voice
/// server and whisper.cpp refuse every connection, and there is no models folder
/// (`VT_SPEECH_MODELS_DIR` unset). Its settings are kept in `repository`.
pub fn quiet_speech(repository: Arc<dyn SpeechSettingsRepository>) -> Arc<SpeechService> {
    services_speech(
        repository,
        &refused_base(),
        &refused_base(),
        &refused_base(),
        None,
    )
}

/// Speaches on wiremock, answering as `test_speech_api.py`'s `FakeServer` and its speech clients
/// did:
/// - `GET /v1/models` lists the models it was started with (each kind's `installed`, and the
///   readiness `status` reports);
/// - `GET /v1/registry?task=text-to-speech` lists Kokoro's two models with Heart, Emma and a
///   Spanish voice (not English, so never listed), and [`SPACED_VOICES`] with Heart;
///   Each of [`ODD_VOICES`] has Heart too;
/// - `POST /v1/audio/speech` speaks [`pcm`] (after a delay, if it was started with one);
/// - `DELETE /api/ps/{model}` unloads a model.
pub struct FakeSpeaches {
    pub server: MockServer,
}

struct SpeachesAnswers {
    installed: Vec<String>,
    speech_delay: Duration,
}

impl Respond for SpeachesAnswers {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let voices = json!([
            {"id": "af_heart", "name": "Heart", "language": "en-us", "gender": "female"},
            {"id": "bf_emma", "name": "Emma", "language": "en-gb", "gender": "female"},
            {"id": "ef_dora", "name": "Dora", "language": "es", "gender": "female"},
        ]);
        let heart = json!([
            {"id": "af_heart", "name": "Heart", "language": "en-us", "gender": "female"},
        ]);
        let path = request.url.path();
        match (request.method.as_str(), path) {
            ("GET", "/v1/models") => {
                let data: Vec<Value> = self
                    .installed
                    .iter()
                    .map(|id| json!({"id": id, "object": "model", "owned_by": "speaches"}))
                    .collect();
                ResponseTemplate::new(200).set_body_json(json!({"object": "list", "data": data}))
            }
            ("GET", "/v1/registry") => {
                let mut data = vec![
                    json!({"id": KOKORO, "voices": voices}),
                    json!({"id": KOKORO_INT8, "voices": voices}),
                    json!({"id": SPACED_VOICES, "voices": heart}),
                ];
                data.extend(
                    ODD_VOICES
                        .iter()
                        .map(|id| json!({"id": id, "voices": heart})),
                );
                ResponseTemplate::new(200).set_body_json(json!({"object": "list", "data": data}))
            }
            ("POST", "/v1/audio/speech") => ResponseTemplate::new(200)
                .insert_header("content-type", "audio/pcm")
                .set_body_bytes(pcm())
                .set_delay(self.speech_delay),
            ("DELETE", _) if path.starts_with("/api/ps/") => {
                ResponseTemplate::new(200).set_body_json(json!({"message": "unloaded"}))
            }
            _ => ResponseTemplate::new(404).set_body_json(json!({"detail": "Not Found"})),
        }
    }
}

impl FakeSpeaches {
    /// Holding `installed`.
    pub async fn start(installed: &[&str]) -> Self {
        Self::slow_to_speak(installed, Duration::ZERO).await
    }

    /// Holding `installed`, and answering a request for speech only after `delay`.
    pub async fn slow_to_speak(installed: &[&str], delay: Duration) -> Self {
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(SpeachesAnswers {
                installed: installed.iter().map(|id| (*id).to_owned()).collect(),
                speech_delay: delay,
            })
            .mount(&server)
            .await;
        Self { server }
    }

    /// `http://127.0.0.1:<port>/v1`, as `VT_STT_BASE_URL` and `VT_TTS_BASE_URL` name it.
    pub fn base_url(&self) -> Url {
        Url::parse(&format!("{}/v1", self.server.uri())).expect("a URL")
    }

    /// The base URL as a model status reports it.
    pub fn status_url(&self) -> String {
        format!("{}/v1", self.server.uri())
    }

    /// `METHOD path` of each request so far, in order.
    pub async fn requests(&self) -> Vec<String> {
        self.received()
            .await
            .iter()
            .map(|request| format!("{} {}", request.method, request.url.path()))
            .collect()
    }

    /// The JSON bodies of the speech asked for (`POST /v1/audio/speech`), in order.
    pub async fn speech_asked(&self) -> Vec<Value> {
        self.received()
            .await
            .iter()
            .filter(|request| request.url.path() == "/v1/audio/speech")
            .map(|request| serde_json::from_slice(&request.body).expect("a JSON body"))
            .collect()
    }

    async fn received(&self) -> Vec<Request> {
        self.server
            .received_requests()
            .await
            .expect("wiremock records requests")
    }
}

/// The main revision of every repository of the [`FakeHub`].
pub const HUB_REVISION: &str = "c0ffee0000000000000000000000000000000000";
/// The size of every file of the [`FakeHub`].
pub const HUB_FILE_SIZE: usize = 1000;
/// The bytes a `GET` of a file sends before it goes quiet.
pub const HUB_SENT: usize = 100;

/// whisper.cpp's GGML files (`ggerganov/whisper.cpp`), the GPU catalog's.
const GGML_FILES: [&str; 6] = [
    "ggml-base.en.bin",
    "ggml-small.en-q8_0.bin",
    "ggml-medium.en-q5_0.bin",
    "ggml-large-v3-turbo-q5_0.bin",
    "ggml-large-v3-turbo-q8_0.bin",
    "ggml-large-v3-turbo.bin",
];

/// The Hugging Face Hub (`HF_ENDPOINT`) on threads of its own, so a test process and its child
/// can both reach it. Every repository is at [`HUB_REVISION`] with one file, `model.bin`
/// (`ggerganov/whisper.cpp` has the GGML files, a local chat tier's repository its GGUF file),
/// each of [`HUB_FILE_SIZE`] bytes, kept in git (an
/// `ETag`, no checksum). A `GET` of a file sends [`HUB_SENT`] bytes, then nothing until the
/// client goes: a download runs until it is stopped.
pub struct FakeHub {
    /// `http://127.0.0.1:<port>`.
    pub url: String,
    log: Arc<Mutex<Vec<String>>>,
}

impl FakeHub {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
        let url = format!("http://{}", listener.local_addr().expect("an address"));
        let log = Arc::new(Mutex::new(Vec::new()));
        let shared = Arc::clone(&log);
        std::thread::spawn(move || {
            for connection in listener.incoming().flatten() {
                let log = Arc::clone(&shared);
                std::thread::spawn(move || serve_hub(connection, &log));
            }
        });
        Self { url, log }
    }

    /// The Hub as `Hub::from_env` reads it with `HF_ENDPOINT` set to [`FakeHub::url`].
    pub fn hub(&self) -> Hub {
        Hub {
            endpoint: Url::parse(&self.url).expect("a URL"),
            token: None,
        }
    }

    /// `METHOD path` of each request so far, in order.
    pub fn requests(&self) -> Vec<String> {
        lock(&self.log).clone()
    }
}

fn serve_hub(mut connection: TcpStream, log: &Mutex<Vec<String>>) {
    let _ = connection.set_read_timeout(Some(Duration::from_secs(120)));
    let Some(head) = read_head(&mut connection) else {
        return;
    };
    let mut lines = head.split("\r\n");
    let mut start = lines.next().unwrap_or_default().split(' ');
    let method = start.next().unwrap_or_default().to_owned();
    let target = start.next().unwrap_or_default();
    let path = target.split('?').next().unwrap_or_default().to_owned();
    let range = lines
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("range"))
        .map(|(_, value)| value.trim().to_owned());
    lock(log).push(format!("{method} {path}"));
    // Write errors are the client's leaving: nothing to do.
    let _ = answer_hub(&mut connection, &method, &path, range.as_deref());
    let _ = connection.shutdown(Shutdown::Both);
}

/// The request's head, read byte by byte (the requests have no body).
fn read_head(connection: &mut TcpStream) -> Option<String> {
    let mut head = Vec::new();
    let mut byte = [0_u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match connection.read(&mut byte) {
            Ok(1) if head.len() < 64 * 1024 => head.push(byte[0]),
            _ => return None,
        }
    }
    String::from_utf8(head).ok()
}

/// A 40-digit `ETag` of its own for each file name (a git id's shape: no checksum).
fn hub_etag(file: &str) -> String {
    let hash = file.bytes().fold(0_u128, |hash, byte| {
        hash.wrapping_mul(131).wrapping_add(u128::from(byte))
    });
    format!("{hash:040x}")
}

fn write_head(
    connection: &mut TcpStream,
    status: &str,
    headers: &[(&str, String)],
    length: usize,
) -> io::Result<()> {
    let mut head = format!("HTTP/1.1 {status}\r\n");
    for (name, value) in headers {
        write!(head, "{name}: {value}\r\n").expect("a String takes any text");
    }
    write!(
        head,
        "Content-Length: {length}\r\nConnection: close\r\n\r\n"
    )
    .expect("a String takes any text");
    connection.write_all(head.as_bytes())?;
    connection.flush()
}

fn answer_hub(
    connection: &mut TcpStream,
    method: &str,
    path: &str,
    range: Option<&str>,
) -> io::Result<()> {
    if let Some(repo_id) = path.strip_prefix("/api/models/") {
        let chat_file = LOCAL_CHAT.iter().find_map(|entry| {
            entry
                .model_id
                .strip_prefix(repo_id)
                .and_then(|file| file.strip_prefix('/'))
        });
        let names: Vec<&str> = if repo_id == "ggerganov/whisper.cpp" {
            GGML_FILES.to_vec()
        } else if let Some(file) = chat_file {
            vec![file]
        } else {
            vec!["model.bin"]
        };
        let siblings: Vec<Value> = names
            .iter()
            .map(|name| json!({"rfilename": name, "size": HUB_FILE_SIZE}))
            .collect();
        let body = json!({"id": repo_id, "sha": HUB_REVISION, "siblings": siblings}).to_string();
        let headers = [("Content-Type", "application/json".to_owned())];
        write_head(connection, "200 OK", &headers, body.len())?;
        connection.write_all(body.as_bytes())?;
        return connection.flush();
    }
    let parts: Vec<&str> = path.trim_start_matches('/').splitn(5, '/').collect();
    let [_org, _name, "resolve", _revision, file] = parts[..] else {
        return write_head(connection, "404 Not Found", &[], 0);
    };
    let mut headers = vec![
        ("ETag", format!("\"{}\"", hub_etag(file))),
        ("X-Repo-Commit", HUB_REVISION.to_owned()),
        ("Accept-Ranges", "bytes".to_owned()),
    ];
    if method == "HEAD" {
        return write_head(connection, "200 OK", &headers, HUB_FILE_SIZE);
    }
    let start = range
        .and_then(|range| range.strip_prefix("bytes="))
        .and_then(|range| range.strip_suffix('-'))
        .and_then(|start| start.parse::<usize>().ok())
        .unwrap_or(0)
        .min(HUB_FILE_SIZE);
    let status = if start > 0 {
        headers.push((
            "Content-Range",
            format!("bytes {start}-{}/{HUB_FILE_SIZE}", HUB_FILE_SIZE - 1),
        ));
        "206 Partial Content"
    } else {
        "200 OK"
    };
    write_head(connection, status, &headers, HUB_FILE_SIZE - start)?;
    connection.write_all(&vec![0x5a; HUB_SENT.min(HUB_FILE_SIZE - start)])?;
    connection.flush()?;
    // Nothing more until the client goes.
    let mut rest = [0_u8; 64];
    while matches!(connection.read(&mut rest), Ok(read) if read > 0) {}
    Ok(())
}

/// The folder of `model_id`'s repository in the models folder `cache`.
pub fn repo_folder(cache: &Path, model_id: &str) -> PathBuf {
    let (repo_id, _file) = split_model_id(model_id).expect("a model id");
    cache.join(repo_folder_name(&repo_id))
}

/// `model_id` complete in the models folder `cache`, as a finished download leaves it (its file
/// in the snapshot of [`HUB_REVISION`], `refs/main` naming it). Its repository's folder.
pub fn install_in_cache(cache: &Path, model_id: &str) -> PathBuf {
    let (_repo_id, file) = split_model_id(model_id).expect("a model id");
    let repo = repo_folder(cache, model_id);
    let snapshot = repo.join("snapshots").join(HUB_REVISION);
    fs::create_dir_all(&snapshot).expect("the snapshot's folder");
    fs::create_dir_all(repo.join("refs")).expect("the refs' folder");
    fs::write(repo.join("refs").join("main"), HUB_REVISION).expect("refs/main");
    let name = file.unwrap_or_else(|| "model.bin".to_owned());
    fs::write(snapshot.join(name), vec![0x5a; HUB_FILE_SIZE]).expect("the model's file");
    repo
}

/// The partial files of a download of `model_id` in `cache` (`blobs/*.incomplete`), with their
/// sizes.
pub fn partial_files(cache: &Path, model_id: &str) -> Vec<(PathBuf, u64)> {
    let Ok(listing) = fs::read_dir(repo_folder(cache, model_id).join("blobs")) else {
        return Vec::new();
    };
    listing
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "incomplete")
        })
        .map(|path| {
            let size = fs::metadata(&path).map_or(0, |metadata| metadata.len());
            (path, size)
        })
        .collect()
}

/// The master key of the tests' settings databases.
pub fn test_master_key() -> MasterKey {
    MasterKey {
        value: [7; 32],
        source: KeySource::Environment,
        location: "VT_SECRET_KEY".to_owned(),
    }
}

/// `test_speech_api.py`'s `client` fixture, over the real adapters: the real speech service over
/// the real settings database, Speaches holding [`SPEACHES_INSTALLED`] for both the learner's
/// voice and the tutor's ([`FakeSpeaches`]), whisper.cpp stopped, and the models folder (a
/// Hugging Face cache holding [`SMALL_Q8`]) downloading from a [`FakeHub`]. The LLM and learner
/// services are [`fake_container`]'s, which the speech routes never reach.
pub struct SpeechApp {
    pub app: TestApp,
    pub speech: Arc<SpeechService>,
    pub speaches: FakeSpeaches,
    pub hub: FakeHub,
    /// The models folder (`VT_SPEECH_MODELS_DIR`).
    pub cache: PathBuf,
    pub database: Arc<Database>,
    _folder: TempDir,
}

pub async fn speech_app() -> SpeechApp {
    let folder = TempDir::new().expect("a temporary folder");
    let url = format!(
        "sqlite:///{}",
        folder.path().join("voice-tutor.db").display()
    );
    let database = open_database(&url, &test_master_key()).expect("a fresh database");
    let speaches = FakeSpeaches::start(&SPEACHES_INSTALLED).await;
    let hub = FakeHub::start();
    let cache = folder.path().join("models");
    install_in_cache(&cache, SMALL_Q8);
    let files: Arc<dyn ModelFiles> = Arc::new(HfModelFiles::new(
        cache.clone(),
        single_file_repos(DEFAULT_GPU_MODEL),
        hub.hub(),
        false,
    ));
    let speech = services_speech(
        Arc::new(SqlSpeechSettingsRepository::new(Arc::clone(&database))),
        &speaches.base_url(),
        &speaches.base_url(),
        &refused_base(),
        Some(files),
    );
    let fake = fake_container();
    let container = container_of(
        Arc::clone(&fake.container.llm),
        Arc::clone(&fake.container.learner),
        Arc::clone(&speech),
    );
    SpeechApp {
        app: spawn_app(&Settings::defaults(), Arc::new(container)),
        speech,
        speaches,
        hub,
        cache,
        database,
        _folder: folder,
    }
}
