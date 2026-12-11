//! The app around its routes (`vt_api::app::router`, `vt_api::container::build_container`), as
//! the Python api's `FastAPI` app served them (`services/api/src/vt_api/main.py`).
//!
//! The first tests translate the health, CORS, UI and database-at-startup tests of
//! `tests/integration/test_app.py` and keep their names. `test_the_api_does_not_start_with_the_wrong_key`
//! cannot be translated as it is: the Rust database is not encrypted whole, so another key opens
//! it and only the sealed API keys are lost. It becomes two tests: a corrupt key file stops the
//! start with the file named, and a new key file loses only the saved keys. The learning-folder,
//! note-taker, shutdown and WebSocket tests of that file belong to later milestones.
//!
//! The rest replay `tests/golden/http_app.json`, recorded from the `FastAPI` app by
//! `tests/golden/record_http_app.py`: unknown paths, other methods and trailing slashes, CORS,
//! the trusted hosts of local mode, the UI's files and the bare 500. A `Location` may name the
//! app (`{base}`, as Starlette writes it) or be the path alone: both lead to the same place.

mod http_support;
mod support;

use std::fs;
use std::io::{Read as _, Write as _};
use std::path::Path;
use std::sync::Arc;

use http_support::{
    Reply, TestApp, broken_container, build_container_logged, container_of, fake_container,
    settings_in, spawn_app, spawn_app_with,
};
use serde_json::{Value, json};
use support::{MemoryRepository, sequential_ids};
use tempfile::TempDir;
use url::Url;
use vt_api::adapters::secret_key::{SecretKeyError, generate};
use vt_api::adapters::sql::database::{DatabaseError, LEGACY_SUFFIX};
use vt_api::config::Settings;
use vt_api::container::{Container, Resources, StartError};
use vt_api::domain::llm::{ProviderConfig, environment_config};
use vt_api::ports::llm::{ChatModel, ChatModelFactory};
use vt_api::secret::Secret;
use vt_api::services::llm::{LlmDeps, LlmService};
use vt_contracts::health::{HealthResponse, HealthStatus, Service};
use vt_contracts::learner::{CefrLevel, ExplanationLanguage, LearnerProfileView, Source};
use vt_contracts::llm::{
    ENVIRONMENT_PROVIDER_ID, LlmSettingsView, LlmTask, ProviderKind, RegisteredProviderView,
    TaskView,
};

const GOLDEN: &str = include_str!("golden/http_app.json");

/// The response headers the golden keeps: the ones CORS sets or changes, and the routing ones.
const WATCHED: [&str; 11] = [
    "access-control-allow-origin",
    "access-control-allow-methods",
    "access-control-allow-headers",
    "access-control-allow-credentials",
    "access-control-allow-private-network",
    "access-control-expose-headers",
    "access-control-max-age",
    "vary",
    "allow",
    "location",
    "content-type",
];

const KEY: &str = concat!("fake", "fake", "fake", "3456");
const ENV_KEY: &str = concat!("envy", "envy", "envy", "2468");

fn golden() -> Value {
    serde_json::from_str(GOLDEN).expect("tests/golden/http_app.json is JSON")
}

fn cases<'a>(golden: &'a Value, pointer: &str) -> &'a [Value] {
    golden
        .pointer(pointer)
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("the golden has a list at {pointer}"))
}

fn string<'a>(case: &'a Value, field: &str) -> &'a str {
    case[field]
        .as_str()
        .unwrap_or_else(|| panic!("{field} in {case}"))
}

/// How strictly a case is compared.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Strictness {
    /// Every watched header as recorded.
    Exact,
    /// A file's `Content-Type` by its media type alone (`text/html`, not its charset), a
    /// script's as any JavaScript type.
    Files,
}

/// The media type of a `Content-Type`, JavaScript's under one name.
fn media_type(content_type: &str) -> String {
    let essence = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    match essence.as_str() {
        "application/javascript" | "application/x-javascript" => "text/javascript".to_owned(),
        _ => essence,
    }
}

/// `actual` leads where `expected` (absolute, as Starlette writes it) does.
fn same_location(actual: &str, expected: &str, base: &str) -> bool {
    actual == expected || expected.strip_prefix(base) == Some(actual)
}

/// The methods of an `Allow` header, sorted, as the golden keeps them.
fn sorted_methods(allow: &str) -> String {
    let mut methods: Vec<&str> = allow.split(',').map(str::trim).collect();
    methods.sort_unstable();
    methods.join(", ")
}

/// Every way `reply` differs from the recorded `case`.
fn differences(case: &Value, reply: &Reply, base: &str, strictness: Strictness) -> Vec<String> {
    let mut found = Vec::new();
    if Some(u64::from(reply.status)) != case["status"].as_u64() {
        found.push(format!(
            "status {} (Python: {})",
            reply.status, case["status"]
        ));
    }
    if let Some(expected) = case.get("json") {
        let actual = serde_json::from_slice::<Value>(&reply.bytes);
        if actual.as_ref().ok() != Some(expected) {
            found.push(format!("body {:?} (Python: {expected})", reply.text()));
        }
    } else if let Some(keys) = case.get("json_keys") {
        let actual = serde_json::from_slice::<Value>(&reply.bytes)
            .ok()
            .and_then(|body| {
                body.as_object()
                    .map(|object| object.keys().cloned().collect())
            })
            .map(|mut keys: Vec<String>| {
                keys.sort();
                json!(keys)
            });
        if actual.as_ref() != Some(keys) {
            found.push(format!("a body with the keys {actual:?} (Python: {keys})"));
        }
    } else if reply.text() != string(case, "text") {
        found.push(format!(
            "body {:?} (Python: {:?})",
            reply.text(),
            case["text"]
        ));
    }
    for name in WATCHED {
        let expected = case["headers"][name]
            .as_str()
            .map(|value| value.replace("{base}", base));
        let actual = reply.header(name);
        let same = match (name, &actual, &expected) {
            ("location", Some(actual), Some(expected)) => same_location(actual, expected, base),
            // Starlette lists GET and HEAD in a Python set's order: the golden sorts them.
            ("allow", Some(actual), Some(expected)) => sorted_methods(actual) == *expected,
            ("content-type", Some(actual), Some(expected)) if strictness == Strictness::Files => {
                media_type(actual) == media_type(expected)
            }
            _ => actual == expected,
        };
        if !same {
            found.push(format!("{name}: {actual:?} (Python: {expected:?})"));
        }
    }
    found
}

/// Sends the recorded request of `case` (method, path, `request` headers, and `body` when it
/// has one).
async fn replay(app: &TestApp, case: &Value) -> Reply {
    let method = reqwest::Method::from_bytes(string(case, "method").as_bytes()).expect("a method");
    let mut request = app.client.request(method, app.url(string(case, "path")));
    if let Some(headers) = case["request"].as_object() {
        for (name, value) in headers {
            request = request.header(name.as_str(), value.as_str().expect("a header value"));
        }
    }
    if let Some(body) = case["request_body"].as_str() {
        request = request.body(body.to_owned());
    }
    app.send(request).await
}

/// Replays every case at `pointer` on `app`; returns the differences, each named by its case.
async fn replay_all(
    app: &TestApp,
    golden: &Value,
    pointer: &str,
    strictness: Strictness,
) -> Vec<String> {
    let mut found = Vec::new();
    for case in cases(golden, pointer) {
        let reply = replay(app, case).await;
        for difference in differences(case, &reply, &app.base_url, strictness) {
            found.push(format!(
                "{} ({} {}): {difference}",
                string(case, "name"),
                string(case, "method"),
                string(case, "path")
            ));
        }
    }
    found
}

fn default_app() -> TestApp {
    spawn_app(&Settings::defaults(), fake_container().container)
}

// ---------------------------------------------------------------- health

#[tokio::test]
async fn healthz() {
    let app = default_app();

    let response = app.get("/healthz").await;

    assert_eq!(response.status, 200);
    assert_eq!(
        response.parse::<HealthResponse>(),
        HealthResponse {
            status: HealthStatus::Ok,
            service: Service::Api,
            version: env!("CARGO_PKG_VERSION").to_owned(),
        }
    );
    assert_eq!(response.json(), golden()["health"]["json"]);
    assert_eq!(response.content_type(), "application/json");
}

// ---------------------------------------------------------------- CORS

#[tokio::test]
async fn cors_allows_the_desktop_app() {
    let app = default_app();

    for origin in ["tauri://localhost", "http://tauri.localhost"] {
        let response = app
            .send(app.client.get(app.url("/healthz")).header("origin", origin))
            .await;

        assert_eq!(
            response.header("access-control-allow-origin").as_deref(),
            Some(origin)
        );
    }
}

#[tokio::test]
async fn cors_rejects_other_origins() {
    let app = default_app();

    let response = app
        .send(
            app.client
                .get(app.url("/healthz"))
                .header("origin", "https://evil.example"),
        )
        .await;

    assert_eq!(response.header("access-control-allow-origin"), None);
}

#[tokio::test]
async fn cors_answers_as_starlette() {
    let app = default_app();

    let found = replay_all(&app, &golden(), "/cors/default", Strictness::Exact).await;

    assert_eq!(found, Vec::<String>::new());
}

#[tokio::test]
async fn cors_with_any_origin_answers_as_starlette() {
    let settings = Settings {
        cors_origins: vec!["*".to_owned()],
        ..Settings::defaults()
    };
    let app = spawn_app(&settings, fake_container().container);

    let found = replay_all(&app, &golden(), "/cors/any_origin", Strictness::Exact).await;

    assert_eq!(found, Vec::<String>::new());
}

/// The `Access-Control-Allow-Origin` of a `GET /healthz` from `origin`.
async fn allowed_origin(app: &TestApp, origin: &str) -> Option<String> {
    let request = app.client.get(app.url("/healthz")).header("origin", origin);
    app.send(request)
        .await
        .header("access-control-allow-origin")
}

#[tokio::test]
async fn cors_follows_the_configured_origins() {
    let settings = Settings {
        cors_origins: vec!["http://example.test".to_owned()],
        ..Settings::defaults()
    };
    let app = spawn_app(&settings, fake_container().container);

    assert_eq!(
        allowed_origin(&app, "http://example.test").await.as_deref(),
        Some("http://example.test")
    );
    assert_eq!(allowed_origin(&app, "tauri://localhost").await, None);
    let preflight = app
        .send(
            app.client
                .request(reqwest::Method::OPTIONS, app.url("/v1/learner"))
                .header("origin", "tauri://localhost")
                .header("access-control-request-method", "PUT"),
        )
        .await;
    assert_eq!(
        (preflight.status, preflight.text()),
        (400, "Disallowed CORS origin".to_owned())
    );
}

// ---------------------------------------------------------------- the UI

/// The golden's files at `files` in `parent/ui`, and the file out of reach next to that folder.
fn write_ui(parent: &Path, golden: &Value, files: &str) -> std::path::PathBuf {
    let folder = parent.join("ui");
    for (name, text) in golden[files].as_object().expect("the UI's files") {
        let path = folder.join(name);
        fs::create_dir_all(path.parent().expect("a parent folder")).expect("a folder");
        fs::write(&path, text.as_str().expect("a file's text")).expect("a UI file");
    }
    fs::write(
        parent.join(string(golden, "ui_out_of_reach_file")),
        "not for the browser",
    )
    .expect("the file out of reach");
    folder
}

/// The golden's links (`ui_links`) in `folder`. Unix only: Windows makes symbolic links only
/// with a privilege, so the cases that go through one are skipped there ([`through_a_link`]).
#[cfg(unix)]
fn link_ui(folder: &Path, golden: &Value) {
    for (name, target) in golden["ui_links"].as_object().expect("the UI's links") {
        let target = target.as_str().expect("a link's target");
        std::os::unix::fs::symlink(target, folder.join(name)).expect("a link");
    }
}

/// A UI case whose path starts with one of the golden's links.
fn through_a_link(golden: &Value, case: &Value) -> bool {
    let path = string(case, "path");
    golden["ui_links"]
        .as_object()
        .expect("the UI's links")
        .keys()
        .any(|name| path == format!("/{name}") || path.starts_with(&format!("/{name}/")))
}

/// Replays the UI cases at `pointer` on `app`; returns the differences, each named by its case.
async fn replay_ui(app: &TestApp, golden: &Value, pointer: &str) -> Vec<String> {
    let mut found = Vec::new();
    for case in cases(golden, pointer) {
        if !cfg!(unix) && pointer == "/ui" && through_a_link(golden, case) {
            continue;
        }
        let method =
            reqwest::Method::from_bytes(string(case, "method").as_bytes()).expect("a method");
        let mut request = app
            .client
            .request(method.clone(), app.url(string(case, "path")));
        if method == reqwest::Method::PUT {
            request = request.json(&json!({"level": "C1", "explanations": "english"}));
        }
        let reply = app.send(request).await;
        for difference in differences(case, &reply, &app.base_url, Strictness::Files) {
            found.push(format!("{}: {difference}", string(case, "name")));
        }
        assert!(
            !reply.text().contains("not for the browser"),
            "{}: the file out of reach was served",
            string(case, "name")
        );
    }
    found
}

#[tokio::test]
async fn serves_the_ui_without_shadowing_the_api() {
    let folder = TempDir::new().expect("a temporary folder");
    fs::write(folder.path().join("index.html"), "<h1>voice-tutor</h1>").expect("index.html");
    let settings = Settings {
        ui_dir: Some(folder.path().to_path_buf()),
        ..Settings::defaults()
    };
    let app = spawn_app(&settings, fake_container().container);

    let page = app.get("/").await;
    let health = app.get("/healthz").await;

    assert_eq!(page.text(), "<h1>voice-tutor</h1>");
    assert_eq!(health.status, 200);
}

#[tokio::test]
async fn the_ui_answers_as_starlette() {
    let golden = golden();
    let parent = TempDir::new().expect("a temporary folder");
    let folder = write_ui(parent.path(), &golden, "ui_files");
    #[cfg(unix)]
    link_ui(&folder, &golden);
    let settings = Settings {
        ui_dir: Some(folder),
        ..Settings::defaults()
    };
    let app = spawn_app(&settings, fake_container().container);

    let found = replay_ui(&app, &golden, "/ui").await;

    assert_eq!(found, Vec::<String>::new());
}

#[tokio::test]
async fn the_ui_answers_with_its_404_page_as_starlette() {
    // `StaticFiles(html=True)` serves the folder's `404.html` (status 404) for a path it does not
    // find, a path that leaves the folder included; not for a path it cannot look up (a NUL).
    let golden = golden();
    let parent = TempDir::new().expect("a temporary folder");
    let settings = Settings {
        ui_dir: Some(write_ui(parent.path(), &golden, "ui_404_files")),
        ..Settings::defaults()
    };
    let app = spawn_app(&settings, fake_container().container);

    let found = replay_ui(&app, &golden, "/ui_404_page").await;

    assert_eq!(found, Vec::<String>::new());
}

// ---------------------------------------------------------------- routing

#[tokio::test]
async fn unknown_routes_other_methods_and_trailing_slashes_answer_as_starlette() {
    let app = default_app();

    let found = replay_all(&app, &golden(), "/routing", Strictness::Exact).await;

    assert_eq!(found, Vec::<String>::new());
}

/// Sends `request` as it is over a new connection and returns the whole answer (HTTP/1.0: the
/// server closes the connection once it answered).
async fn raw_exchange(app: &TestApp, request: &'static [u8]) -> String {
    let address = app.address;
    tokio::task::spawn_blocking(move || {
        let mut stream = std::net::TcpStream::connect(address).expect("a connection");
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(10)))
            .expect("a timeout");
        stream.write_all(request).expect("a request");
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).expect("an answer");
        String::from_utf8_lossy(&answer).into_owned()
    })
    .await
    .expect("the exchange")
}

#[tokio::test]
async fn a_redirect_without_a_host_header_names_the_server() {
    // Starlette builds the 307's URL from `Host`, else from the server's own address
    // (`scope["server"]`): never a name and port the client did not use. A bare path leads to
    // the same place.
    let app = default_app();

    let answer = raw_exchange(&app, b"GET /healthz/ HTTP/1.0\r\n\r\n").await;

    let location = answer
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("location")
                .then(|| value.trim().to_owned())
        })
        .unwrap_or_else(|| panic!("no Location: {answer}"));
    assert!(answer.contains(" 307 "), "{answer}");
    assert!(
        same_location(&location, &app.url("/healthz"), &app.base_url),
        "{location} (the server is {})",
        app.base_url
    );
}

// ---------------------------------------------------------------- trusted hosts (local mode)

#[tokio::test]
async fn local_mode_answers_only_its_loopback_names() {
    let engines = TempDir::new().expect("a temporary folder");
    let settings = Settings {
        local_engines_dir: Some(engines.path().to_path_buf()),
        ..Settings::defaults()
    };
    let app = spawn_app_with(&settings, fake_container().container, Some(false));

    let found = replay_all(&app, &golden(), "/trusted_hosts", Strictness::Exact).await;

    assert_eq!(found, Vec::<String>::new());
}

#[tokio::test]
async fn any_host_is_answered_outside_local_mode() {
    let app = default_app();

    let response = app
        .send(
            app.client
                .get(app.url("/healthz"))
                .header("host", "evil.example"),
        )
        .await;

    assert_eq!(response.status, 200, "{}", response.text());
}

// ---------------------------------------------------------------- the unexpected

#[tokio::test]
async fn a_store_that_fails_is_a_bare_500() {
    let golden = golden();
    let app = spawn_app(&Settings::defaults(), broken_container());

    for case in cases(&golden, "/internal") {
        let mut request = app.client.get(app.url("/v1/learner"));
        if let Some(origin) = case["request"]["Origin"].as_str() {
            request = request.header("origin", origin);
        }
        let response = app.send(request).await;

        // As Starlette's `ServerErrorMiddleware` answers, from outside CORS: no CORS headers,
        // not even `Vary`.
        assert_eq!(
            differences(case, &response, &app.base_url, Strictness::Exact),
            Vec::<String>::new(),
            "{}",
            string(case, "name")
        );
    }
    let settings = app.get("/v1/llm/settings").await;
    assert_eq!(
        (settings.status, settings.text()),
        (500, "Internal Server Error".to_owned())
    );
    // The cause is logged, never sent.
    let logs = app.logs();
    assert!(
        logs.warnings()
            .iter()
            .any(|line| line.text.to_lowercase().contains("closed")),
        "{:?}",
        logs.lines()
    );
}

/// A chat model factory with a bug: it panics.
struct PanickingFactory;

impl ChatModelFactory for PanickingFactory {
    fn create(&self, _provider: &ProviderConfig) -> Arc<dyn ChatModel> {
        panic!("a bug in an adapter");
    }
}

#[tokio::test]
async fn a_handler_that_panics_is_a_bare_500_and_the_api_keeps_serving() {
    // Python: an exception that escapes a route reaches Starlette's `ServerErrorMiddleware`,
    // outside CORS (the golden's `internal`): 500, `Internal Server Error`, no CORS headers.
    let llm = LlmService::new(LlmDeps {
        repository: MemoryRepository::new(),
        chat_models: Arc::new(PanickingFactory),
        environment: environment_config(
            ProviderKind::OpenaiCompatible,
            "http://llm:8080/v1",
            "m",
            Secret::default(),
            None,
        ),
        new_id: sequential_ids(),
        warm_up: None,
    });
    let fake = fake_container();
    let container = Arc::new(container_of(
        Arc::new(llm),
        Arc::clone(&fake.container.learner),
        Arc::clone(&fake.container.speech),
    ));
    let app = spawn_app(&Settings::defaults(), container);
    let golden = golden();
    let python = cases(&golden, "/internal")
        .iter()
        .find(|case| case["request"]["Origin"].is_string())
        .expect("the bare 500 to an allowed origin");

    let response = app
        .send(
            app.client
                .post(app.url("/v1/llm/models"))
                .header("origin", "tauri://localhost")
                .json(&json!({"kind": "openai_compatible", "base_url": "http://x.example/v1"})),
        )
        .await;

    assert_eq!(
        differences(python, &response, &app.base_url, Strictness::Exact),
        Vec::<String>::new()
    );
    assert_eq!(app.get("/healthz").await.status, 200);
}

#[tokio::test]
async fn local_mode_refuses_a_request_without_a_host() {
    // Starlette's `TrustedHostMiddleware`: `parse_host_header(None)` is `None`, a 400. HTTP/1.0
    // lets a client leave `Host` out.
    let engines = TempDir::new().expect("a temporary folder");
    let settings = Settings {
        local_engines_dir: Some(engines.path().to_path_buf()),
        ..Settings::defaults()
    };
    let app = spawn_app_with(&settings, fake_container().container, Some(false));

    let answer = raw_exchange(&app, b"GET /healthz HTTP/1.0\r\n\r\n").await;

    assert!(
        answer.starts_with("HTTP/1.0 400") || answer.starts_with("HTTP/1.1 400"),
        "{answer}"
    );
    assert!(answer.ends_with("\r\n\r\nInvalid host header"), "{answer}");
}

// ---------------------------------------------------------------- the database at startup

#[tokio::test]
async fn starting_logs_where_the_key_comes_from_never_a_key() {
    // Python's `container.py`: "Settings database ready; its key comes from %s".
    let folder = TempDir::new().expect("a temporary folder");
    let master = generate();
    let settings = Settings {
        secret_key: Some(Secret::new(master.clone())),
        llm_api_key: Secret::new(ENV_KEY.to_owned()),
        ..settings_in(folder.path())
    };

    let (started, logs) = build_container_logged(&settings).await;

    let _running = started.unwrap_or_else(|error| panic!("{error}"));
    let lines = logs.lines();
    assert!(
        lines.iter().any(|line| line.level == "INFO"
            && line.text == "Settings database ready; its key comes from VT_SECRET_KEY"),
        "{lines:?}"
    );
    for line in &lines {
        assert!(!line.text.contains(&master), "{line:?}");
        assert!(!line.text.contains(ENV_KEY), "{line:?}");
    }
}

/// The production wiring on `settings`; panics with the reason it does not start.
async fn start(settings: &Settings) -> (Arc<Container>, Resources) {
    match build_container_logged(settings).await.0 {
        Ok(started) => started,
        Err(error) => panic!("the api does not start: {error}"),
    }
}

/// Why the production wiring does not start on `settings`.
async fn start_error(settings: &Settings) -> StartError {
    match build_container_logged(settings).await.0 {
        Ok(_) => panic!("the api started"),
        Err(error) => error,
    }
}

#[tokio::test]
async fn lifespan_opens_the_encrypted_database() {
    let folder = TempDir::new().expect("a temporary folder");
    let settings = settings_in(folder.path());
    {
        let (container, _resources) = start(&settings).await;
        let app = spawn_app(&settings, container);
        assert_eq!(app.get("/healthz").await.status, 200);
        let saved = app
            .put(
                "/v1/learner",
                &json!({"level": "C1", "explanations": "english"}),
            )
            .await;
        assert_eq!(saved.status, 200, "{}", saved.text());
    } // the app stops, the resources close the database

    // No keyring in tests: a key file was created, and it opens the database again.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(folder.path().join("secret.key"))
            .expect("a key file")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let (container, _resources) = start(&settings).await;
    let app = spawn_app(&settings, container);
    assert_eq!(app.get("/v1/learner").await.json()["level"], "C1");
}

#[tokio::test]
async fn a_corrupt_key_file_stops_the_start_with_the_file_named() {
    let folder = TempDir::new().expect("a temporary folder");
    let settings = settings_in(folder.path());
    fs::write(&settings.secret_key_file, "not a key\n").expect("a corrupt key file");

    let error = start_error(&settings).await;

    let file = settings.secret_key_file.display().to_string();
    match &error {
        StartError::Key(SecretKeyError::Malformed { location }) => assert_eq!(location, &file),
        other => panic!("not a malformed key: {other:?}"),
    }
    let message = error.to_string();
    assert!(message.contains(&file), "{message}");
    assert!(message.contains("vt-api generate-key"), "{message}");
    // The key comes first: the database was not even created.
    assert!(!folder.path().join("voice-tutor.db").exists());
}

#[tokio::test]
async fn a_malformed_vt_secret_key_stops_the_start_without_showing_it() {
    let folder = TempDir::new().expect("a temporary folder");
    let typo = concat!("not", "-a-", "key-", "1234");
    let settings = Settings {
        secret_key: Some(Secret::new(typo.to_owned())),
        ..settings_in(folder.path())
    };

    let error = start_error(&settings).await;

    match &error {
        StartError::Key(SecretKeyError::Malformed { location }) => {
            assert_eq!(location, "VT_SECRET_KEY");
        }
        other => panic!("not a malformed key: {other:?}"),
    }
    assert!(!error.to_string().contains(typo));
    assert!(!format!("{error:?}").contains(typo));
}

#[tokio::test]
async fn vt_secret_key_needs_no_key_file() {
    let folder = TempDir::new().expect("a temporary folder");
    let settings = Settings {
        secret_key: Some(Secret::new(generate())),
        ..settings_in(folder.path())
    };

    let (container, _resources) = start(&settings).await;
    let app = spawn_app(&settings, container);

    assert_eq!(app.get("/v1/learner").await.status, 200);
    assert!(!settings.secret_key_file.exists());
    assert!(folder.path().join("voice-tutor.db").exists());
}

#[tokio::test]
async fn a_new_key_file_loses_only_the_saved_api_keys() {
    let folder = TempDir::new().expect("a temporary folder");
    let settings = settings_in(folder.path());
    let cloud = json!({
        "name": "Cloud", "kind": "ollama_cloud", "base_url": "https://ollama.com", "api_key": KEY,
    });
    {
        let (container, _resources) = start(&settings).await;
        let app = spawn_app(&settings, container);
        let profile = json!({"level": "C1", "explanations": "english"});
        assert_eq!(app.put("/v1/learner", &profile).await.status, 200);
        assert_eq!(app.post("/v1/llm/providers", &cloud).await.status, 200);
    }
    fs::remove_file(&settings.secret_key_file).expect("the key file removed");

    let (container, _resources) = start(&settings).await;
    let app = spawn_app(&settings, container);
    let learner = app.get("/v1/learner").await.parse::<LearnerProfileView>();
    let llm = app.get("/v1/llm/settings").await.parse::<LlmSettingsView>();

    assert_eq!(
        (learner.level, learner.source),
        (CefrLevel::C1, Source::Saved)
    );
    let provider = llm.providers.last().expect("the saved provider");
    assert_eq!(
        (
            provider.name.as_str(),
            provider.api_key_set,
            provider.api_key_hint.as_deref()
        ),
        ("Cloud", false, None)
    );
    let errors: Vec<_> = app
        .logs()
        .warnings()
        .into_iter()
        .filter(|line| line.level == "ERROR")
        .map(|line| line.text)
        .collect();
    assert_eq!(
        errors,
        vec!["The saved API key for Cloud cannot be decrypted: enter it again".to_owned()]
    );
}

#[tokio::test]
async fn a_v02_sqlcipher_file_is_moved_aside_and_the_api_starts() {
    let folder = TempDir::new().expect("a temporary folder");
    let settings = settings_in(folder.path());
    let database = folder.path().join("voice-tutor.db");
    let old: Vec<u8> = (0..=u8::MAX)
        .cycle()
        .take(4096)
        .map(|byte| byte.wrapping_mul(7).wrapping_add(3))
        .collect();
    fs::write(&database, &old).expect("a v0.2 file");

    let (built, logs) = build_container_logged(&settings).await;
    let (container, _resources) = built.unwrap_or_else(|error| panic!("{error}"));
    let app = spawn_app(&settings, container);

    let aside = folder.path().join(format!("voice-tutor.db{LEGACY_SUFFIX}"));
    assert_eq!(fs::read(&aside).expect("the old file, moved aside"), old);
    assert_eq!(
        app.get("/v1/learner")
            .await
            .parse::<LearnerProfileView>()
            .source,
        Source::Environment
    );
    assert!(
        logs.warnings()
            .iter()
            .any(|line| line.text.contains("from voice-tutor 0.2 (SQLCipher)")),
        "{:?}",
        logs.lines()
    );
}

#[tokio::test]
async fn a_database_url_that_is_not_sqlite_stops_the_start() {
    let folder = TempDir::new().expect("a temporary folder");
    let settings = Settings {
        database_url: "postgresql://tutor@db.example/voice".to_owned(),
        ..settings_in(folder.path())
    };

    match start_error(&settings).await {
        StartError::Database(DatabaseError::Url(message)) => assert!(
            message.starts_with("VT_DATABASE_URL must point to a SQLite file"),
            "{message}"
        ),
        other => panic!("not a database URL error: {other:?}"),
    }
}

#[tokio::test]
async fn dropping_the_resources_closes_the_database() {
    let folder = TempDir::new().expect("a temporary folder");
    let settings = settings_in(folder.path());
    let app = {
        let (container, _resources) = start(&settings).await;
        let app = spawn_app(&settings, container);
        assert_eq!(app.get("/v1/learner").await.status, 200);
        app
    }; // the resources are dropped, the app still serves

    let response = app.get("/v1/learner").await;

    assert_eq!(
        (response.status, response.text()),
        (500, "Internal Server Error".to_owned())
    );
}

#[tokio::test]
async fn the_environments_provider_and_learner_come_from_the_settings() {
    let folder = TempDir::new().expect("a temporary folder");
    let settings = Settings {
        llm_provider: ProviderKind::OpenaiCompatible,
        llm_base_url: Url::parse("http://llm.example:8080/v1/").expect("a URL"),
        llm_model: "m-env".to_owned(),
        llm_api_key: Secret::new(ENV_KEY.to_owned()),
        learner_level: CefrLevel::C2,
        learner_explanations: ExplanationLanguage::English,
        learner_l1: "pt-BR".to_owned(),
        ..settings_in(folder.path())
    };
    let (container, _resources) = start(&settings).await;
    let app = spawn_app(&settings, container);

    let llm = app.get("/v1/llm/settings").await;
    let learner = app.get("/v1/learner").await.parse::<LearnerProfileView>();

    assert!(!llm.text().contains(ENV_KEY));
    let view = llm.parse::<LlmSettingsView>();
    assert_eq!(view.source, Source::Environment);
    assert_eq!(
        view.providers,
        vec![RegisteredProviderView {
            id: ENVIRONMENT_PROVIDER_ID.to_owned(),
            name: "OpenAI-compatible (environment)".to_owned(),
            kind: ProviderKind::OpenaiCompatible,
            base_url: "http://llm.example:8080/v1".to_owned(),
            api_key_set: true,
            api_key_hint: Some("…2468".to_owned()),
            from_environment: true,
        }]
    );
    assert_eq!(
        view.tasks[0],
        TaskView {
            task: LlmTask::Conversation,
            provider_id: Some(ENVIRONMENT_PROVIDER_ID.to_owned()),
            model: Some("m-env".to_owned()),
            same_as_conversation: false,
        }
    );
    assert_eq!(
        learner,
        LearnerProfileView {
            level: CefrLevel::C2,
            explanations: ExplanationLanguage::English,
            native_language: "pt-BR".to_owned(),
            source: Source::Environment,
        }
    );
}
