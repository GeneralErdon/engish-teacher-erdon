//! The app around its routes (`vt_api::app::router`, `vt_api::container::build_container`), as
//! the Python api's `FastAPI` app served them (`services/api/src/vt_api/main.py`).
//!
//! The first tests translate the health, CORS, UI and database-at-startup tests of
//! `tests/integration/test_app.py` and keep their names. `test_the_api_does_not_start_with_the_wrong_key`
//! cannot be translated as it is: the Rust database is not encrypted whole, so another key opens
//! it and only the sealed API keys are lost. It becomes two tests: a corrupt key file stops the
//! start with the file named, and a new key file loses only the saved keys.
//!
//! The learning-folder, note-taker and shutdown tests of that file (`test_app.py:118-583`,
//! milestone 3) follow, through `build_container_with` and its `Overrides` (the folder store, the
//! homes and the working directory `container.py`'s tests patched). Python's tests closed the
//! `lifespan`; here `close_container` closes as `server` does: the notebook and the speech
//! clients together, then the resources dropped. Its WebSocket tests are in `ws_api.rs`.
//!
//! The rest replay `tests/golden/http_app.json`, recorded from the `FastAPI` app by
//! `tests/golden/record_http_app.py`: unknown paths, other methods and trailing slashes, CORS,
//! the trusted hosts of local mode, the UI's files and the bare 500. A `Location` may name the
//! app (`{base}`, as Starlette writes it) or be the path alone: both lead to the same place.

mod http_support;
mod learning_support;
mod notebook_support;
mod support;
mod ws_support;

use std::fs;
use std::io::{Read as _, Write as _};
use std::path::Path;
use std::sync::Arc;

use learning_support::{
    FakeLlm, REQUESTED, closed_port_url, front_matter, interview_correction, notes_answer,
    notes_prompt, pending_note,
};
use notebook_support::folders::FakeHomes;
use notebook_support::{Call, HungStore};
use vt_api::adapters::local_folder::LocalFolderStore;
use vt_api::container::{Overrides, build_container_with};
use vt_api::domain::notebook::paths::RelPath;
use vt_api::domain::notebook::session::SessionRecord;
use vt_api::ports::notebook::{FolderStore, FolderStoreFactory, SessionNotebook as _};
use vt_contracts::notebook::NotebookSettings;
use vt_contracts::ws::InputSource;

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

// The cases of `tests/unit/test_local_host.py` the golden's `trusted_hosts` does not replay: the
// conversation's socket, CORS and the origin check kept, and every route, the UI and the document
// refused before any service. Its middleware-order tests (`test_docker_mode_adds_no_middleware`,
// `test_local_mode_checks_the_host_first`) read `app.user_middleware`; what they guarded is the
// golden's preflight from another name (refused before CORS answers it) and
// `any_host_is_answered_outside_local_mode`.

/// Local mode's settings (`VT_LOCAL_ENGINES_DIR` set to `engines`): the Host check on.
fn local_mode(engines: &Path) -> Settings {
    let settings = Settings {
        local_engines_dir: Some(engines.to_path_buf()),
        ..Settings::defaults()
    };
    assert!(settings.local());
    settings
}

/// The names local mode answers, whatever the port (`OWN_NAMES`).
const OWN_NAMES: [&str; 5] = [
    "127.0.0.1:1234",
    "localhost:1234",
    "127.0.0.1",
    "localhost",
    "LOCALHOST:1234", // names are not case-sensitive
];

/// The names local mode refuses (`OTHER_NAMES`): other names, loopback addresses the app never
/// asks for (it always asks for 127.0.0.1), and malformed or empty ones.
const OTHER_NAMES: [&str; 14] = [
    "evil.example",
    "evil.example:1234",
    "localhost.evil.example:1234",
    "127.0.0.1.nip.io:1234",
    "192.168.1.10:1234",
    "voice-tutor.lan",
    "[::1]:1234",
    "[::1]",
    "127.0.0.2:1234",
    "0.0.0.0:1234",
    "localhost.:1234",
    "",
    "localhost:abc",
    "127.0.0.1:1234:1234",
];

const INVALID_HOST: &str = "Invalid host header";

/// `GET path` on `app` with `Host: host`.
async fn get_as(app: &TestApp, host: &str, path: &str) -> Reply {
    app.send(app.client.get(app.url(path)).header("host", host))
        .await
}

/// The status a conversation's handshake on `app` is answered with, sent with `Host: host` and
/// `headers`.
async fn handshake_status(app: &TestApp, host: &str, headers: &[(&str, &str)]) -> u16 {
    let request = ws_support::upgrade_request("/ws/session", host, headers);
    let (_socket, head) = ws_support::RawSocket::exchange(app.address, &request).await;
    head.status
}

#[tokio::test]
async fn local_mode_answers_its_loopback_names_and_their_sockets() {
    let engines = TempDir::new().expect("a temporary folder");
    let app = spawn_app_with(
        &local_mode(engines.path()),
        fake_container().container,
        Some(false),
    );

    for host in OWN_NAMES {
        assert_eq!(get_as(&app, host, "/healthz").await.status, 200, "{host}");
        // The conversation's socket too (no Origin: not a browser, as the origin check allows).
        assert_eq!(handshake_status(&app, host, &[]).await, 101, "{host}");
    }
}

#[tokio::test]
async fn local_mode_refuses_other_hosts_and_their_sockets() {
    let engines = TempDir::new().expect("a temporary folder");
    let app = spawn_app_with(
        &local_mode(engines.path()),
        fake_container().container,
        Some(false),
    );

    for host in OTHER_NAMES {
        for path in ["/healthz", "/v1/llm/settings"] {
            let reply = get_as(&app, host, path).await;

            assert_eq!(
                (reply.status, reply.text()),
                (400, INVALID_HOST.to_owned()),
                "{host:?} {path}"
            );
        }
        // A rebound page's socket: its Origin matches its Host, so the origin check alone would
        // let it in.
        let origin = format!("http://{host}");
        assert_eq!(
            handshake_status(&app, host, &[("Origin", &origin)]).await,
            400,
            "{host:?}"
        );
    }
}

#[tokio::test]
async fn docker_mode_accepts_any_host_and_its_sockets() {
    // A home server on the LAN is reached by any name.
    let app = default_app();

    for host in ["voice-tutor.lan", "192.168.1.10:8080", "localhost:8080"] {
        assert_eq!(get_as(&app, host, "/healthz").await.status, 200, "{host}");
        assert_eq!(handshake_status(&app, host, &[]).await, 101, "{host}");
    }
}

#[tokio::test]
async fn local_mode_keeps_cors_and_the_origin_check() {
    // The Host check is added, not swapped in: CORS and the conversation's origin check stay.
    let engines = TempDir::new().expect("a temporary folder");
    let app = spawn_app_with(
        &local_mode(engines.path()),
        fake_container().container,
        Some(false),
    );
    let own = "127.0.0.1:1234";
    let from = |origin: &'static str| {
        app.client
            .get(app.url("/healthz"))
            .header("host", own)
            .header("origin", origin)
    };

    let desktop = app.send(from("tauri://localhost")).await;
    let page = app.send(from("https://evil.example")).await;
    let socket = handshake_status(&app, own, &[("Origin", "https://evil.example")]).await;

    assert_eq!(
        desktop.header("access-control-allow-origin").as_deref(),
        Some("tauri://localhost")
    );
    assert_eq!(page.header("access-control-allow-origin"), None);
    // The route refuses it before accepting: Starlette's test client saw a close with 1008,
    // uvicorn answers the handshake with a 403 (`ws_api`'s golden `refused`). Not the Host
    // check's 400.
    assert_eq!(socket, 403);
}

#[tokio::test]
async fn local_mode_refuses_other_hosts_everywhere() {
    // Every route, the static UI and the document included; and a refused request reaches no
    // service, so it changes nothing.
    let folder = TempDir::new().expect("a temporary folder");
    let ui = folder.path().join("ui");
    fs::create_dir(&ui).expect("the UI's folder");
    fs::write(ui.join("index.html"), "<h1>voice-tutor</h1>").expect("index.html");
    let settings = Settings {
        ui_dir: Some(ui),
        ..local_mode(&folder.path().join("engines"))
    };
    let fake = fake_container();
    let app = spawn_app_with(&settings, Arc::clone(&fake.container), Some(false));
    let provider = json!({"name": "Cloud", "kind": "ollama_cloud",
                          "base_url": "https://ollama.com", "api_key": KEY});
    let learner = json!({"level": "C1", "explanations": "english"});
    let calls: [(&str, &str, Option<&Value>); 7] = [
        ("GET", "/", None), // the UI
        ("GET", "/openapi.json", None),
        ("GET", "/docs", None),
        ("GET", "/nowhere", None),
        ("POST", "/v1/llm/providers", Some(&provider)),
        ("PUT", "/v1/learner", Some(&learner)),
        ("DELETE", "/v1/llm/settings", None),
    ];

    for (method, path, body) in calls {
        let method = reqwest::Method::from_bytes(method.as_bytes()).expect("a method");
        let mut request = app
            .client
            .request(method.clone(), app.url(path))
            .header("host", "evil.example");
        if let Some(body) = body {
            request = request.json(body);
        }
        let reply = app.send(request).await;

        assert_eq!(
            (reply.status, reply.text()),
            (400, INVALID_HOST.to_owned()),
            "{method} {path}"
        );
    }
    assert_eq!(fake.llm_settings.saves(), 0);
    assert_eq!(fake.learner_profile.saved(), None);

    // The same requests with the api's own name do reach the UI and the services: the checks
    // above observe something.
    assert_eq!(app.get("/").await.text(), "<h1>voice-tutor</h1>");
    assert_eq!(app.post("/v1/llm/providers", &provider).await.status, 200);
    assert_eq!(app.put("/v1/learner", &learner).await.status, 200);
    assert_eq!(fake.llm_settings.saves(), 1);
    assert!(fake.learner_profile.saved().is_some());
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

// ---------------------------------------------------------------- the learning folder (milestone 3)
//
// `test_app.py:118-583`, through `build_container_with` (Task 20): the production wiring, with
// the homes, the working folder or the folder stores replaced where a test needs it (Python
// patched `HOME`, the working folder and `LocalFolderStore` instead). A test that Python ran
// through the container's context manager ends it as `RunningApi::shutdown`'s step 2 does: the
// notebook and the speech service closed together, then the resources dropped.

/// Long enough never to fire on a working api; a broken one fails instead of hanging.
const LEARNING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// The container's end, as the server's shutdown ends it after the conversations: the notebook
/// and the speech service closed together, then the resources dropped.
async fn close_container(container: &Container, resources: Resources) {
    let closing = async {
        tokio::join!(container.notebook.close(), resources.close());
    };
    tokio::time::timeout(LEARNING_TIMEOUT, closing)
        .await
        .expect("the container closes");
    drop(resources);
}

/// `build_container_with(settings, overrides)` on the test's own runtime (the note-taker it
/// starts runs there; `build_container_logged`'s runtime ends with the build), or the reason it
/// does not start, panicking.
async fn start_with(settings: &Settings, overrides: Overrides) -> (Arc<Container>, Resources) {
    build_container_with(settings, overrides)
        .await
        .unwrap_or_else(|error| panic!("the api does not start: {error}"))
}

/// Where the tests of `the_learning_folder_is_vt_notes_dir` run: `home/` and `cwd/` in a
/// temporary folder, the api's home and working folder.
struct Places {
    folder: TempDir,
}

impl Places {
    fn new() -> Self {
        let folder = TempDir::new().expect("a temporary folder");
        fs::create_dir(folder.path().join("home")).expect("the home");
        fs::create_dir(folder.path().join("cwd")).expect("the working folder");
        Self { folder }
    }

    fn tmp(&self) -> &Path {
        self.folder.path()
    }

    fn overrides(&self) -> Overrides {
        Overrides {
            homes: Some(Arc::new(FakeHomes::new(Some(self.tmp().join("home"))))),
            cwd: Some(self.tmp().join("cwd")),
            ..Overrides::default()
        }
    }
}

/// Until another folder is saved, the folder in use is `VT_NOTES_DIR`, made absolute: `~` is the
/// api user's home, and a relative path starts where the api runs.
async fn the_learning_folder_is_vt_notes_dir(
    notes_dir: std::path::PathBuf,
    places: &Places,
    expected: &Path,
) {
    let settings = Settings {
        notes_dir,
        ..settings_in(places.tmp())
    };
    let (container, _resources) = start_with(&settings, places.overrides()).await;
    let app = spawn_app(&settings, container);

    let response = app.get("/v1/notebook").await;

    assert_eq!(response.status, 200, "{}", response.text());
    let view = response.json();
    assert_eq!(
        (view["folder"].clone(), view["folder_source"].clone()),
        (json!(expected.display().to_string()), json!("environment"))
    );
}

#[tokio::test]
async fn the_learning_folder_is_vt_notes_dir_absolute() {
    let places = Places::new();
    let notes = places.tmp().join("notes");
    the_learning_folder_is_vt_notes_dir(notes.clone(), &places, &notes).await;
}

#[tokio::test]
async fn the_learning_folder_is_vt_notes_dir_home() {
    let places = Places::new();
    let expected = places.tmp().join("home").join("learning");
    the_learning_folder_is_vt_notes_dir("~/learning".into(), &places, &expected).await;
}

#[tokio::test]
async fn the_learning_folder_is_vt_notes_dir_relative() {
    let places = Places::new();
    let expected = places.tmp().join("cwd").join("learning");
    the_learning_folder_is_vt_notes_dir("learning".into(), &places, &expected).await;
}

/// An empty `VT_NOTES_DIR` is `Path("")`, which is `.`: the working folder itself.
#[tokio::test]
async fn the_learning_folder_is_vt_notes_dir_empty() {
    let places = Places::new();
    let expected = places.tmp().join("cwd");
    the_learning_folder_is_vt_notes_dir("".into(), &places, &expected).await;
}

/// The plan: `VT_NOTES_DIR` is normalised as Python's `Path` normalises it (`config::python_path`):
/// doubled slashes, `.` parts and a trailing slash go.
#[cfg(unix)]
#[tokio::test]
async fn the_learning_folder_is_vt_notes_dir_normalised() {
    let places = Places::new();
    let written = format!("{}//notes/./deep/", places.tmp().display());
    let expected = places.tmp().join("notes").join("deep");
    the_learning_folder_is_vt_notes_dir(written.into(), &places, &expected).await;
}

/// Python's `Path.expanduser()` raised "Could not determine home directory." for a `~` it could
/// not read, and the api did not start: `StartError::NotesDir`, with Python's words.
async fn a_vt_notes_dir_in_a_home_that_cannot_be_found_stops_the_start(
    notes_dir: &str,
    homes: FakeHomes,
) {
    let places = Places::new();
    let settings = Settings {
        notes_dir: notes_dir.into(),
        ..settings_in(places.tmp())
    };
    let overrides = Overrides {
        homes: Some(Arc::new(homes)),
        cwd: Some(places.tmp().join("cwd")),
        ..Overrides::default()
    };

    let Err(error) = build_container_with(&settings, overrides).await else {
        panic!("the api started");
    };

    match &error {
        StartError::NotesDir(message) => {
            assert_eq!(message, "Could not determine home directory.");
        }
        other => panic!("not a NotesDir error: {other:?}"),
    }
    assert_eq!(error.to_string(), "Could not determine home directory.");
    // The database was open by then: it is closed again, as Python's exit stack closed it (the
    // write-ahead log goes with its last connection).
    let wal = places.tmp().join("voice-tutor.db-wal");
    assert!(
        places.tmp().join("voice-tutor.db").exists() && !wal.exists(),
        "the database is still open: {}",
        wal.display()
    );
}

#[tokio::test]
async fn a_vt_notes_dir_in_a_home_that_cannot_be_found_stops_the_start_no_home() {
    a_vt_notes_dir_in_a_home_that_cannot_be_found_stops_the_start(
        "~/learning",
        FakeHomes::new(None),
    )
    .await;
}

#[tokio::test]
async fn a_vt_notes_dir_in_a_home_that_cannot_be_found_stops_the_start_unknown_user() {
    let places = Places::new();
    a_vt_notes_dir_in_a_home_that_cannot_be_found_stops_the_start(
        "~nobody-here/learning",
        FakeHomes::new(Some(places.tmp().join("home"))),
    )
    .await;
}

/// Polls the note until `done` holds for its front matter (or panics after `within`).
async fn note_until(
    note: &Path,
    within: std::time::Duration,
    done: impl Fn(&Value) -> bool,
) -> Value {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        let meta = front_matter(note);
        if done(&meta) {
            return meta;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{} after {within:?}: {meta}",
            note.display()
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// A conversation saved through the notebook now: one typed turn.
fn a_record() -> SessionRecord {
    let mut record = SessionRecord::new(
        chrono::Local::now().fixed_offset(),
        CefrLevel::B1,
        "Ollama · gemma".to_owned(),
    );
    record.learner("t1", "I have saw a dolphin.", InputSource::Text);
    record.tutor("t1", "Wonderful!", false);
    record
}

/// What a note-taker still running would log once the database is gone: the job it took up
/// fails on the settings.
fn worker_lines(logs: &support::Logs) -> Vec<String> {
    logs.lines()
        .into_iter()
        .filter(|line| line.target.starts_with("vt_api::services::notebook_worker"))
        .map(|line| format!("{} {}", line.level, line.text))
        .collect()
}

/// `build_container` builds the notebook and its note-taker and starts it: a note an earlier run
/// left pending is taken up at once (here its provider is down, so the attempt is recorded in
/// the note). Automatic material follows the saved settings. On exit the note-taker stops: a
/// conversation saved then is not taken up (nothing of the note-taker runs, logs or writes).
#[tokio::test]
async fn the_note_taker_starts_and_stops_with_the_api() {
    let logs = support::Logs::default();
    support::capture_into(&logs, async {
        let folder = TempDir::new().expect("a temporary folder");
        let notes_dir = folder.path().join("notes");
        let note = pending_note(&notes_dir);
        let settings = Settings {
            llm_base_url: Url::parse(&closed_port_url()).expect("a URL"),
            ..settings_in(folder.path())
        };

        let (container, resources) = start_with(&settings, Overrides::default()).await;
        let meta = note_until(&note, std::time::Duration::from_secs(30), |meta| {
            meta["notes_attempts"] == 1
        })
        .await;

        assert_eq!(
            (meta["notes"].clone(), meta["notes_attempts"].clone()),
            (json!("pending"), json!(1))
        );
        let error = meta["notes_error"].as_str().unwrap_or_default().to_owned();
        assert!(error.contains("Could not connect"), "{error}");
        assert_eq!(container.notebook.auto_material().await.ok(), Some(false));
        container
            .notebook
            .save(NotebookSettings {
                folder: None,
                auto_material: true,
            })
            .await
            .expect("the settings are saved");
        assert_eq!(container.notebook.auto_material().await.ok(), Some(true));

        close_container(&container, resources).await;
        logs.clear();
        let before = learning_support::note_paths(&notes_dir);
        container.notebook.save_session(a_record()).await;
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;

        let after = learning_support::note_paths(&notes_dir);
        let added: Vec<_> = after.iter().filter(|path| !before.contains(path)).collect();
        let [added] = added[..] else {
            panic!("one note saved in {}: {after:?}", notes_dir.display());
        };
        let meta = front_matter(added);
        assert_eq!(
            (meta["notes"].clone(), meta["notes_attempts"].clone()),
            (json!("pending"), json!(0))
        );
        assert_eq!(
            worker_lines(&logs),
            Vec::<String>::new(),
            "a note-taker still runs after the api stopped"
        );
    })
    .await;
}

/// Dropped without its close (the api dropped, a test's panic), the resources stop the
/// note-taker and the recovery all the same.
#[tokio::test]
async fn dropping_the_resources_stops_the_note_taker() {
    let logs = support::Logs::default();
    support::capture_into(&logs, async {
        let folder = TempDir::new().expect("a temporary folder");
        let notes_dir = folder.path().join("notes");
        let settings = Settings {
            llm_base_url: Url::parse(&closed_port_url()).expect("a URL"),
            ..settings_in(folder.path())
        };
        let (container, resources) = start_with(&settings, Overrides::default()).await;

        drop(resources);
        container.notebook.save_session(a_record()).await;
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;

        let [note] = &learning_support::note_paths(&notes_dir)[..] else {
            panic!("one note in {}", notes_dir.display());
        };
        let meta = front_matter(note);
        assert_eq!(
            (meta["notes"].clone(), meta["notes_attempts"].clone()),
            (json!("pending"), json!(0))
        );
        assert_eq!(
            worker_lines(&logs),
            Vec::<String>::new(),
            "a note-taker still runs after the resources went"
        );
    })
    .await;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Unusable {
    Missing,
    AFile,
    UnderAFile,
    Unreadable,
}

/// `VT_NOTES_DIR` is missing (not created yet), a file, under a file, or a folder the api's user
/// cannot read (with a note an earlier run left pending inside). The api still starts: Settings
/// is where the learner fixes the folder, and the status says what is wrong.
async fn the_api_starts_with_an_unusable_vt_notes_dir(how: Unusable) {
    let folder = TempDir::new().expect("a temporary folder");
    let tmp = folder.path();
    let mut notes_dir = tmp.join("notes");
    match how {
        Unusable::Missing => {}
        Unusable::AFile => fs::write(&notes_dir, "not a folder").expect("a file"),
        Unusable::UnderAFile => {
            fs::write(tmp.join("a-file"), "not a folder").expect("a file");
            notes_dir = tmp.join("a-file").join("notes");
        }
        Unusable::Unreadable => {
            pending_note(&notes_dir);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                fs::set_permissions(&notes_dir, fs::Permissions::from_mode(0o000))
                    .expect("unreadable");
                if fs::read_dir(&notes_dir).is_ok() {
                    // Root reads any folder (Python skips the case too).
                    fs::set_permissions(&notes_dir, fs::Permissions::from_mode(0o755))
                        .expect("readable again");
                    return;
                }
            }
        }
    }
    let settings = Settings {
        notes_dir: notes_dir.clone(),
        ..settings_in(tmp)
    };

    let started = start_with(&settings, Overrides::default()).await;
    let app = spawn_app(&settings, Arc::clone(&started.0));
    let health = app.get("/healthz").await;
    let view = app.get("/v1/notebook").await;
    #[cfg(unix)]
    if how == Unusable::Unreadable {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&notes_dir, fs::Permissions::from_mode(0o755)).expect("readable");
    }

    assert_eq!(health.status, 200);
    assert_eq!(view.status, 200, "{}", view.text());
    let body = view.json();
    assert_eq!(
        (body["folder"].clone(), body["folder_source"].clone()),
        (json!(notes_dir.display().to_string()), json!("environment"))
    );
    if how == Unusable::Unreadable {
        let last = body["last_error"].as_str().unwrap_or_default().to_owned();
        assert!(last.contains("Permission denied"), "{last}");
    }
    if how == Unusable::Missing {
        assert!(!notes_dir.exists()); // nothing written until there is something to write
    }
}

#[tokio::test]
async fn the_api_starts_with_an_unusable_vt_notes_dir_missing() {
    the_api_starts_with_an_unusable_vt_notes_dir(Unusable::Missing).await;
}

#[tokio::test]
async fn the_api_starts_with_an_unusable_vt_notes_dir_a_file() {
    the_api_starts_with_an_unusable_vt_notes_dir(Unusable::AFile).await;
}

#[tokio::test]
async fn the_api_starts_with_an_unusable_vt_notes_dir_under_a_file() {
    the_api_starts_with_an_unusable_vt_notes_dir(Unusable::UnderAFile).await;
}

#[cfg(unix)]
#[tokio::test]
async fn the_api_starts_with_an_unusable_vt_notes_dir_unreadable() {
    the_api_starts_with_an_unusable_vt_notes_dir(Unusable::Unreadable).await;
}

/// The folder stores of `build_container_with`: `store` for `root`, the local folder elsewhere.
fn stores_with(root: &Path, store: Arc<dyn FolderStore>) -> FolderStoreFactory {
    let root = root.to_path_buf();
    Arc::new(move |folder: &Path| -> Arc<dyn FolderStore> {
        if folder == root {
            Arc::clone(&store)
        } else {
            Arc::new(LocalFolderStore::new(folder.to_path_buf()))
        }
    })
}

/// The learning folder is on a drive that stops answering (a network share or NAS gone to sleep,
/// an external disk spinning up): every look at it waits. The api still starts at once, as it
/// does for a folder it cannot read: taking up what an earlier run left pending must not keep
/// Settings and conversations from opening.
#[tokio::test]
async fn the_api_starts_while_its_learning_folder_hangs() {
    let folder = TempDir::new().expect("a temporary folder");
    let notes_dir = folder.path().join("notes");
    pending_note(&notes_dir);
    // Both walks of the folder hang: the pending notes are found through `scan` (the read
    // cache), other listings go through `list`.
    let hung = Arc::new(HungStore::when(&notes_dir, |call| {
        matches!(call, Call::List(..) | Call::Scan(..))
    }));
    let settings = Settings {
        llm_base_url: Url::parse(&closed_port_url()).expect("a URL"),
        ..settings_in(folder.path())
    };
    let overrides = Overrides {
        folders: Some(stores_with(
            &notes_dir,
            Arc::clone(&hung) as Arc<dyn FolderStore>,
        )),
        ..Overrides::default()
    };

    let started = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        build_container_with(&settings, overrides),
    )
    .await;
    let hanging = hung.held() > 0;
    hung.release();

    let (container, resources) = started
        .expect("the api waited for the learning folder before starting")
        .unwrap_or_else(|error| panic!("the api does not start: {error}"));
    assert!(
        hanging,
        "nothing was waiting for the folder: the test proved nothing"
    );
    close_container(&container, resources).await;
}

/// The api stops while the Notes model is still thinking (a local model can take minutes). The
/// pass is dropped: its call is hung up, nothing of it runs once the api has stopped, and the
/// note stays pending, with no attempt counted, for the next start.
#[tokio::test]
async fn shutdown_drops_a_notes_pass_waiting_on_its_model() {
    let logs = support::Logs::default();
    support::capture_into(&logs, async {
        let folder = TempDir::new().expect("a temporary folder");
        let note = pending_note(&folder.path().join("notes"));
        let llm = FakeLlm::start(|_| learning_support::Reply::Hold);
        let settings = Settings {
            llm_base_url: Url::parse(&llm.url).expect("a URL"),
            ..settings_in(folder.path())
        };

        let (container, resources) = start_with(&settings, Overrides::default()).await;
        assert!(
            llm.held_within(1, LEARNING_TIMEOUT).await,
            "the Notes call never came"
        );
        close_container(&container, resources).await;
        assert!(
            llm.hung_up_within(1, LEARNING_TIMEOUT).await,
            "the held call was never hung up"
        );
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;

        let asked: Vec<bool> = llm
            .asked()
            .iter()
            .map(|system| system.starts_with(notes_prompt()))
            .collect();
        assert_eq!(asked, [true]);
        let meta = front_matter(&note);
        assert_eq!(
            (
                meta["notes"].clone(),
                meta["notes_attempts"].clone(),
                meta["notes_error"].clone()
            ),
            (json!("pending"), json!(0), Value::Null)
        );
        let warnings: Vec<String> = logs.warnings().into_iter().map(|line| line.text).collect();
        assert_eq!(warnings, Vec::<String>::new());
    })
    .await;
}

/// Once the Notes model has answered, its results are written whole even if the api shuts
/// down: here the api stops while the answer's first write (the note) is on its way to a slow
/// drive (0.2 s). The writes must be done when the container's close returns: the note done, and
/// the request the learner made in the conversation queued in `state.json` (the note's
/// `requests` alone never queue it again).
#[tokio::test]
async fn shutdown_returns_once_the_notes_already_answered_are_written() {
    let folder = TempDir::new().expect("a temporary folder");
    let notes_dir = folder.path().join("notes");
    let note = pending_note(&notes_dir);
    let slow = Arc::new(HungStore::when(
        &notes_dir,
        |call| matches!(call, Call::WriteIfUnchanged(path, _) if path.parent() == RelPath::new("sessions")),
    ));
    let llm = FakeLlm::start(|system| {
        if system.starts_with(notes_prompt()) {
            learning_support::Reply::Texts(vec![notes_answer()])
        } else {
            learning_support::Reply::Hold
        }
    });
    let settings = Settings {
        llm_base_url: Url::parse(&llm.url).expect("a URL"),
        ..settings_in(folder.path())
    };
    let overrides = Overrides {
        folders: Some(stores_with(
            &notes_dir,
            Arc::clone(&slow) as Arc<dyn FolderStore>,
        )),
        ..Overrides::default()
    };

    let (container, resources) = start_with(&settings, overrides).await;
    tokio::time::timeout(LEARNING_TIMEOUT, slow.holding(1))
        .await
        .expect("answered; writing the note");
    let drive_answers = {
        let slow = Arc::clone(&slow);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            slow.release();
        })
    };
    close_container(&container, resources).await;
    // The api has stopped.
    let meta = front_matter(&note);
    let state_file = notes_dir.join(".tutor").join("state.json");
    let state: Value = fs::read_to_string(&state_file)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| json!({}));
    slow.release();
    let _ = drive_answers.await;

    assert_eq!(
        meta["notes"], "done",
        "the api stopped before the answered note was written"
    );
    let requests: Vec<Value> = state["requests"]
        .as_array()
        .map(|requests| {
            requests
                .iter()
                .map(|request| request["text"].clone())
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(
        requests,
        [json!(REQUESTED)],
        "the request made in the conversation was lost"
    );
}

/// The settings of the api served in-process, everything it writes in `dir`, the speech servers
/// where nothing listens.
fn served_in(dir: &Path, llm_url: &str) -> Settings {
    let refused = http_support::refused_base();
    Settings {
        host: "127.0.0.1".to_owned(),
        port: 0,
        llm_provider: ProviderKind::OpenaiCompatible,
        llm_base_url: Url::parse(llm_url).expect("a URL"),
        llm_model: "m".to_owned(),
        stt_base_url: refused.clone(),
        tts_base_url: refused.clone(),
        stt_gpu_base_url: refused,
        ..settings_in(dir)
    }
}

/// `docker stop` or Ctrl+C mid-conversation, on the real server. The socket is closed (1012) and
/// the shutdown waits for the conversation to end before the container closes the database and
/// the clients, so the note is written where Settings says (the database still answers), with
/// the turn and its correction. The Notes pass it queues on the way out is dropped: the note
/// stays pending for the next start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_conversation_open_when_the_api_stops_is_saved() {
    let llm = FakeLlm::start(|system| {
        if system.starts_with(notes_prompt()) {
            learning_support::Reply::Hold // still thinking when the api stops
        } else if system.contains(learning_support::CORRECTION_MARKER) {
            learning_support::Reply::Texts(vec![interview_correction()])
        } else {
            learning_support::Reply::Texts(vec![
                "That sounds exciting!".to_owned(),
                " How did it go?".to_owned(),
            ])
        }
    });
    let folder = TempDir::new().expect("a temporary folder");
    let saved_folder = folder.path().join("learning");
    let api = vt_api::server::start(served_in(folder.path(), &llm.url))
        .await
        .unwrap_or_else(|error| panic!("the api does not start: {error}"));
    let address = api.local_addr();

    let saved = vt_api::adapters::http_client::client(false)
        .put(format!("http://{address}/v1/notebook"))
        .json(&json!({"folder": saved_folder.display().to_string()}))
        .send()
        .await
        .expect("an answer");
    assert_eq!(saved.status(), 200, "{:?}", saved.text().await);
    let mut ws = ws_support::open(&format!("ws://{address}/ws/session"), &[]).await;
    ws.start().await;
    let frames = ws.text_turn("Yesterday I goed to an interview.").await;
    if !frames.iter().any(|frame| frame.contains("\"correction\"")) {
        ws.until("correction").await;
    }

    let shutting_down = tokio::spawn(api.shutdown()); // SIGTERM
    let closed = tokio::time::timeout(LEARNING_TIMEOUT, ws.closing())
        .await
        .expect("the socket closes");
    let _ = ws.try_next(std::time::Duration::from_millis(200)).await;
    let shut_down = tokio::time::timeout(vt_api::server::GRACEFUL_SHUTDOWN * 2, shutting_down)
        .await
        .expect("the shutdown ends")
        .expect("the shutdown ran");

    assert!(shut_down.is_ok(), "{shut_down:?}");
    assert_eq!(closed.close_code(), Some(1012), "{closed:?}");
    let [(meta, body)] = &learning_support::notes(&saved_folder)[..] else {
        panic!("one note in {}", saved_folder.display());
    };
    assert_eq!(
        (meta["notes"].clone(), meta["notes_attempts"].clone()),
        (json!("pending"), json!(0))
    );
    assert!(
        body.contains("**You:** Yesterday I goed to an interview."),
        "{body}"
    );
    assert!(
        body.contains("**Tutor:** That sounds exciting! How did it go?"),
        "{body}"
    );
    assert!(body.contains("Yesterday I went to an interview."), "{body}");
    assert!(
        !folder.path().join("notes").exists(),
        "not diverted to VT_NOTES_DIR"
    );
}

// ---------------------------------------------------------------- Task 20's audit

/// Python's `Path.expanduser()` works on any path Python holds, bytes that are not UTF-8
/// included (as surrogate escapes): `~/notes\xff` is in the api user's home, and the notes are
/// written there. Only a `Settings` built in code holds such a path today (the environment is
/// read lossily, milestone 1's deferred minor), but `build_container_with` takes any.
#[cfg(unix)]
#[tokio::test]
async fn a_vt_notes_dir_that_is_not_utf8_is_in_the_home_all_the_same() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;

    let places = Places::new();
    let settings = Settings {
        notes_dir: OsStr::from_bytes(b"~/notes\xff").into(),
        llm_base_url: Url::parse(&closed_port_url()).expect("a URL"),
        ..settings_in(places.tmp())
    };
    let (container, resources) = start_with(&settings, places.overrides()).await;

    container.notebook.save_session(a_record()).await;
    close_container(&container, resources).await;

    let home_notes = places
        .tmp()
        .join("home")
        .join(OsStr::from_bytes(b"notes\xff"));
    let unexpanded = places
        .tmp()
        .join("cwd")
        .join("~")
        .join(OsStr::from_bytes(b"notes\xff"));
    assert_eq!(
        (
            learning_support::note_paths(&home_notes).len(),
            learning_support::note_paths(&unexpanded).len()
        ),
        (1, 0),
        "the note is not in {}",
        home_notes.display()
    );
}

/// Through the production wiring (`build_container_with`, the app's router): the WebSocket
/// handler counts a conversation once on the container's gate, the one the note-taker waits on.
/// One close (the test's own) frees the provider; after the conversation it is free.
#[tokio::test]
async fn one_conversation_counts_once_on_the_containers_gate() {
    let llm = FakeLlm::start(|system| {
        if system.starts_with(notes_prompt()) {
            learning_support::Reply::Hold
        } else if system.contains(learning_support::CORRECTION_MARKER) {
            learning_support::Reply::Texts(vec![interview_correction()])
        } else {
            learning_support::Reply::Texts(vec!["Nice".to_owned(), "!".to_owned()])
        }
    });
    let folder = TempDir::new().expect("a temporary folder");
    let settings = served_in(folder.path(), &llm.url);
    let (container, resources) = start_with(&settings, Overrides::default()).await;
    let app = spawn_app(&settings, Arc::clone(&container));
    let mut ws = ws_support::open(&format!("ws://{}/ws/session", app.address), &[]).await;
    ws.start().await;
    ws.text_turn("Yesterday I goed to an interview.").await;

    let busy = container.gate.busy(ENVIRONMENT_PROVIDER_ID);
    container.gate.closed(ENVIRONMENT_PROVIDER_ID);
    let counted_twice = container.gate.busy(ENVIRONMENT_PROVIDER_ID);
    container.gate.opened(ENVIRONMENT_PROVIDER_ID); // as it was
    let closed = ws.end_cleanly().await;
    let free = !container.gate.busy(ENVIRONMENT_PROVIDER_ID);
    close_container(&container, resources).await;

    assert!(busy, "the conversation's provider is not held");
    assert!(
        !counted_twice,
        "the conversation is counted twice on the gate"
    );
    assert_eq!(closed.close_code(), Some(1000));
    assert!(free, "the provider is still held");
}

/// `build_container_with` twice in one process (two apps, as a test suite runs them): each
/// note-taker takes up its own folder's pending note, and closing the first leaves the second
/// running (a conversation saved in it is taken up).
#[tokio::test]
async fn two_containers_in_one_process_run_their_own_note_takers() {
    let first = TempDir::new().expect("a temporary folder");
    let second = TempDir::new().expect("a temporary folder");
    let settings_of = |dir: &Path| Settings {
        llm_base_url: Url::parse(&closed_port_url()).expect("a URL"),
        ..settings_in(dir)
    };
    let pending = [
        pending_note(&first.path().join("notes")),
        pending_note(&second.path().join("notes")),
    ];
    let (one, one_resources) = start_with(&settings_of(first.path()), Overrides::default()).await;
    let (two, two_resources) = start_with(&settings_of(second.path()), Overrides::default()).await;
    for note in &pending {
        note_until(note, std::time::Duration::from_secs(30), |meta| {
            meta["notes_attempts"] == 1
        })
        .await;
    }

    close_container(&one, one_resources).await;
    let notes_dir = second.path().join("notes");
    let before = learning_support::note_paths(&notes_dir);
    two.notebook.save_session(a_record()).await;
    let after = learning_support::note_paths(&notes_dir);
    let added: Vec<_> = after.iter().filter(|path| !before.contains(path)).collect();
    let [added] = added[..] else {
        panic!("one note saved in {}: {after:?}", notes_dir.display());
    };
    note_until(added, std::time::Duration::from_secs(30), |meta| {
        meta["notes_attempts"] == 1
    })
    .await;
    close_container(&two, two_resources).await;
}
