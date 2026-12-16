//! The local-mode routes (plan Task 10): `/v1/system`, `/v1/setup` and `/v1/llm/local-models`.
//! They translate `tests/integration/test_local_api.py` and keep its names.
//!
//! They exist only with the local routes (local mode, unless the router is told otherwise), while
//! the committed `OpenAPI` document always lists them, so the UI's generated types know them.
//! Without them their paths are any unknown path's: 404 `{"detail": "Not Found"}`, or the UI's
//! files. Registered after the LLM routes and before the learner's, they follow the dispatcher's
//! rules: a known path with another method is a 405 naming the first route's method, a trailing
//! slash a 307.
//!
//! Errors answer in the app's problem format: a service's refusal its own status with
//! `{"detail": "<message>"}`, a malformed body the 422 list of the other routes' bodies. A store or
//! a disk that fails, and a container without local mode's services, are a bare 500.
//!
//! The real services over in-memory settings, with fakes for the models folder, the engines and
//! the hardware (`local_api_support`, over `local_services_support`). Every JSON answer is
//! checked against the committed document when the app is dropped (`http_support::TestApp`); the
//! answers the document does not describe on purpose (a route's absence, the speech service's
//! refusal) are sent unrecorded.

mod http_support;
mod local_api_support;
mod local_services_support;
mod speech_service_support;
mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use http_support::{OPENAPI, Reply, TestApp, fake_container, spawn_app_with};
use local_api_support::{LocalWorld, local_settings, lunar_lake, wire};
use local_services_support::{
    BASE_Q8_KEY, Events, FakeEngines, FakeFiles, FakeProbe, FlakyLlmStore, KOKORO, KOKORO_KEY,
    SMALL_Q8, SMALL_Q8_KEY, chat, eventually, local_llm, save_api_for_the_conversation, within,
};
use serde_json::{Value, json};
use speech_service_support::{Fakes, MemorySpeechRepository};
use tempfile::TempDir;
use url::Url;
use vt_api::adapters::hf_download::Hub;
use vt_api::adapters::model_files::HfModelFiles;
use vt_api::config::Settings;
use vt_api::domain::local_models::{LocalChatEntry, chat_single_file_repos};
use vt_api::domain::speech::{
    KOKORO_MMPROJ_FILE, KOKORO_MODEL_FILE, SpeechSettingsError, single_file_repos,
};
use vt_api::ports::engines::Engines as _;
use vt_api::ports::llm::LlmConfigRepository;
use vt_api::ports::speech::{DownloadFailure, ModelFiles};
use vt_contracts::llm::{ENVIRONMENT_PROVIDER_ID, LlmSettingsView, LlmTask};
use vt_contracts::local::{
    ChatChoice, ChatRecommendation, LocalChatModels, LocalTier, SetupItemState, SetupState,
    SystemReport,
};
use vt_contracts::speech::{DownloadProgress, ModelState};
use wiremock::{MockServer, Respond, ResponseTemplate};

fn small() -> &'static LocalChatEntry {
    chat(LocalTier::Small)
}

fn medium() -> &'static LocalChatEntry {
    chat(LocalTier::Medium)
}

fn large() -> &'static LocalChatEntry {
    chat(LocalTier::Large)
}

const UNKNOWN_TIER: &str = "There is no local chat model 'chat-huge'.";
const BUSY: &str = "Another model is downloading: wait for it, or cancel it first.";

/// The message of an error answered as `ProblemDetail` (`{"detail": "..."}`).
fn detail(reply: &Reply) -> String {
    let detail = reply.json()["detail"]
        .as_str()
        .unwrap_or_else(|| panic!("not a ProblemDetail: {}", reply.text()))
        .to_owned();
    assert!(!detail.is_empty(), "an empty detail");
    detail
}

async fn setup_state(app: &TestApp) -> SetupState {
    let reply = app.get("/v1/setup").await;
    assert_eq!(reply.status, 200, "{}", reply.text());
    reply.parse()
}

/// The state once the queue no longer runs, read again after it stopped: a state read while the
/// queue ends, on another thread, may hold what was there just before.
async fn settled(app: &TestApp) -> SetupState {
    within("the queue stopping", async {
        while setup_state(app).await.running {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
    setup_state(app).await
}

async fn local_models(app: &TestApp) -> LocalChatModels {
    let reply = app.get("/v1/llm/local-models").await;
    assert_eq!(reply.status, 200, "{}", reply.text());
    reply.parse()
}

/// The provider id and model the conversation runs on, as `GET /v1/llm/settings` shows it.
async fn conversation(app: &TestApp) -> (Option<String>, Option<String>) {
    let reply = app.get("/v1/llm/settings").await;
    assert_eq!(reply.status, 200, "{}", reply.text());
    let settings: LlmSettingsView = reply.parse();
    let task = settings
        .tasks
        .into_iter()
        .find(|task| task.task == LlmTask::Conversation)
        .expect("the conversation's task");
    (task.provider_id, task.model)
}

fn on_this_computer(tier: &LocalChatEntry) -> (Option<String>, Option<String>) {
    (
        Some(ENVIRONMENT_PROVIDER_ID.to_owned()),
        Some(tier.alias.to_owned()),
    )
}

fn an_api() -> Value {
    json!({"chat": "api"})
}

fn local(tier: &str) -> Value {
    json!({"chat": "local", "tier": tier})
}

/// `{"detail": "Not Found"}` with a 404: what any unknown path answers.
fn not_found(reply: &Reply) -> bool {
    reply.status == 404
        && serde_json::from_slice::<Value>(&reply.bytes).ok()
            == Some(json!({"detail": "Not Found"}))
}

/// The eight operations, with a request each can serve.
const OPERATIONS: [(&str, &str); 8] = [
    ("GET", "/v1/system"),
    ("GET", "/v1/setup"),
    ("POST", "/v1/setup"),
    ("DELETE", "/v1/setup"),
    ("GET", "/v1/llm/local-models"),
    ("POST", "/v1/llm/local-models/chat-small/download"),
    ("DELETE", "/v1/llm/local-models/chat-small/download"),
    ("DELETE", "/v1/llm/local-models/chat-small"),
];

fn body_for(method: &str, path: &str) -> Option<Value> {
    (method == "POST" && path == "/v1/setup").then(an_api)
}

// ---------------------------------------------------------------- where the routes exist

/// Python's `test_local_routes_exist_only_in_local_mode`, one case: `local` mode or Docker,
/// `local_routes` given to the router, whether the routes are `mounted`.
async fn local_routes_exist_only_in_local_mode(
    local: bool,
    local_routes: Option<bool>,
    mounted: bool,
) {
    let world = LocalWorld::new();
    let settings = if local {
        world.settings()
    } else {
        Settings::defaults()
    };
    let app = world.spawn_with(&settings, local_routes);

    if mounted {
        for path in ["/v1/system", "/v1/setup", "/v1/llm/local-models"] {
            let reply = app.get(path).await;
            assert_eq!(reply.status, 200, "GET {path}: {}", reply.text());
        }
        let posted = app.post("/v1/setup", &an_api()).await;
        assert_eq!(posted.status, 202, "{}", posted.text());
    } else {
        // Unrecorded: the document describes the routes, not their absence.
        let mut answered = Vec::new();
        for (method, path) in OPERATIONS {
            let reply = app
                .request_unrecorded(method, path, body_for(method, path).as_ref())
                .await;
            if !not_found(&reply) {
                answered.push(format!(
                    "{method} {path}: {} {}",
                    reply.status,
                    reply.text()
                ));
            }
        }
        assert_eq!(answered, Vec::<String>::new());
        assert_eq!(world.files.downloads(), Vec::<String>::new());
        assert_eq!(world.probe.disk_paths(), Vec::<PathBuf>::new());
    }
    // The rest of the api is there either way.
    assert_eq!(app.get("/v1/llm/settings").await.status, 200);
}

#[tokio::test]
async fn local_routes_exist_only_in_local_mode_docker_not_there() {
    local_routes_exist_only_in_local_mode(false, None, false).await;
}

#[tokio::test]
async fn local_routes_exist_only_in_local_mode_local_mode_there() {
    local_routes_exist_only_in_local_mode(true, None, true).await;
}

#[tokio::test]
async fn local_routes_exist_only_in_local_mode_forced_on_as_the_schema_is_written() {
    local_routes_exist_only_in_local_mode(false, Some(true), true).await;
}

#[tokio::test]
async fn local_routes_exist_only_in_local_mode_forced_off() {
    local_routes_exist_only_in_local_mode(true, Some(false), false).await;
}

#[tokio::test]
async fn without_the_local_routes_the_ui_serves_their_paths() {
    // Mounted last, the UI takes every path no route matches: a local route's path too, when
    // the local routes are not mounted. When they are, the route wins.
    let world = LocalWorld::new();
    let ui = world.folder.path().join("ui");
    fs::create_dir_all(ui.join("v1")).expect("the UI's folder");
    fs::write(ui.join("index.html"), "<h1>voice-tutor</h1>").expect("index.html");
    fs::write(ui.join("v1").join("setup"), "the UI's own setup").expect("a UI file");
    let settings = Settings {
        ui_dir: Some(ui),
        ..world.settings()
    };

    let without = world.spawn_with(&settings, Some(false));
    let page = without.request_unrecorded("GET", "/v1/setup", None).await;
    let missing = without.request_unrecorded("GET", "/v1/system", None).await;
    let with = world.spawn_with(&settings, Some(true));
    let route = with.get("/v1/setup").await;

    assert_eq!(
        (page.status, page.text()),
        (200, "the UI's own setup".to_owned())
    );
    assert_eq!(missing.status, 404, "{}", missing.text());
    assert_eq!(route.status, 200, "{}", route.text());
    assert!(!route.parse::<SetupState>().running);
}

#[test]
fn openapi_lists_the_local_routes() {
    let paths = &OPENAPI["paths"];
    let schema = |path: &str, method: &str, status: &str| {
        paths[path][method]["responses"][status]["content"]["application/json"]["schema"].clone()
    };
    let reference = |name: &str| json!({"$ref": format!("#/components/schemas/{name}")});
    let statuses = |path: &str, method: &str| -> BTreeSet<String> {
        paths[path][method]["responses"]
            .as_object()
            .expect("responses")
            .keys()
            .cloned()
            .collect()
    };
    let has = |path: &str, method: &str, wanted: &[&str]| {
        let listed = statuses(path, method);
        wanted.iter().all(|status| listed.contains(*status))
    };

    assert_eq!(
        schema("/v1/system", "get", "200"),
        reference("SystemReport")
    );
    assert_eq!(schema("/v1/setup", "get", "200"), reference("SetupState"));
    assert_eq!(schema("/v1/setup", "post", "202"), reference("SetupState"));
    assert_eq!(
        schema("/v1/setup", "delete", "200"),
        reference("SetupState")
    );
    assert_eq!(
        paths["/v1/setup"]["post"]["requestBody"]["content"]["application/json"]["schema"],
        reference("SetupChoice")
    );
    assert!(has("/v1/setup", "post", &["409", "422", "507"]));
    assert_eq!(
        schema("/v1/llm/local-models", "get", "200"),
        reference("LocalChatModels")
    );
    let download = "/v1/llm/local-models/{key}/download";
    assert_eq!(
        schema(download, "post", "202"),
        reference("LocalChatModels")
    );
    assert!(has(download, "post", &["404", "409"]));
    assert!(has(download, "delete", &["204"]));
    assert!(has(
        "/v1/llm/local-models/{key}",
        "delete",
        &["204", "404", "409"]
    ));
}

// ---------------------------------------------------------------- the dispatcher's rules

/// `method path`, answered with `status`: a 405's `Allow`, or a 307's `Location` path.
type Routed = (&'static str, &'static str, u16, Option<&'static str>);

async fn routed(app: &TestApp, cases: &[Routed]) -> Vec<String> {
    let mut found = Vec::new();
    for (method, path, status, header) in cases {
        let reply = app.request_unrecorded(method, path, None).await;
        let actual = match reply.status {
            405 => reply.header("allow"),
            307 => reply.header("location"),
            _ => None,
        };
        let expected = header.map(|header| match *status {
            307 => app.url(header),
            _ => header.to_owned(),
        });
        let body_as_starlette = match reply.status {
            405 => reply.json() == json!({"detail": "Method Not Allowed"}),
            404 => not_found(&reply),
            307 => reply.bytes.is_empty(),
            _ => true,
        };
        if (reply.status, actual.as_ref()) != (*status, expected.as_ref()) || !body_as_starlette {
            found.push(format!(
                "{method} {path}: {} {actual:?} {:?} (expected {status} {expected:?})",
                reply.status,
                reply.text()
            ));
        }
    }
    found
}

#[tokio::test]
async fn the_local_paths_answer_other_methods_and_trailing_slashes_as_starlette() {
    // A known path with another method: 405, naming only the first route of that path (FastAPI's
    // routes answer only their method, so no HEAD). A path that matches only with or without a
    // trailing slash: 307, the query kept.
    let world = LocalWorld::new();
    let app = world.spawn();

    let found = routed(
        &app,
        &[
            ("PUT", "/v1/system", 405, Some("GET")),
            ("PUT", "/v1/setup", 405, Some("GET")),
            ("PATCH", "/v1/setup", 405, Some("GET")),
            ("POST", "/v1/llm/local-models", 405, Some("GET")),
            (
                "GET",
                "/v1/llm/local-models/chat-small/download",
                405,
                Some("POST"),
            ),
            (
                "PUT",
                "/v1/llm/local-models/chat-small/download",
                405,
                Some("POST"),
            ),
            (
                "GET",
                "/v1/llm/local-models/chat-small",
                405,
                Some("DELETE"),
            ),
            (
                "POST",
                "/v1/llm/local-models/chat-small",
                405,
                Some("DELETE"),
            ),
            ("GET", "/v1/system/", 307, Some("/v1/system")),
            ("POST", "/v1/setup/", 307, Some("/v1/setup")),
            ("DELETE", "/v1/setup/?a=1", 307, Some("/v1/setup?a=1")),
            (
                "GET",
                "/v1/llm/local-models/",
                307,
                Some("/v1/llm/local-models"),
            ),
            (
                "POST",
                "/v1/llm/local-models/chat-small/download/",
                307,
                Some("/v1/llm/local-models/chat-small/download"),
            ),
            (
                "DELETE",
                "/v1/llm/local-models/chat-small/",
                307,
                Some("/v1/llm/local-models/chat-small"),
            ),
            ("POST", "/v1/llm/local-models//download", 404, None),
            (
                "DELETE",
                "/v1/llm/local-models/",
                307,
                Some("/v1/llm/local-models"),
            ),
            ("GET", "/v1/systems", 404, None),
        ],
    )
    .await;

    assert_eq!(found, Vec::<String>::new());
    // None of these reached a service.
    assert_eq!(world.files.downloads(), Vec::<String>::new());
    assert_eq!(world.files.deleted(), Vec::<String>::new());
}

#[tokio::test]
async fn without_the_local_routes_their_paths_have_no_405_and_no_307() {
    let world = LocalWorld::new();
    let app = world.spawn_with(&world.settings(), Some(false));

    let found = routed(
        &app,
        &[
            ("PUT", "/v1/system", 404, None),
            ("PATCH", "/v1/setup", 404, None),
            ("GET", "/v1/llm/local-models/chat-small", 404, None),
            ("GET", "/v1/system/", 404, None),
            ("POST", "/v1/setup/", 404, None),
            ("DELETE", "/v1/llm/local-models/chat-small/", 404, None),
        ],
    )
    .await;

    assert_eq!(found, Vec::<String>::new());
}

#[tokio::test]
async fn a_container_without_local_modes_services_is_a_bare_500() {
    // Python's routes read `container.system` (or `setup`, `local_models`), which a container
    // built without local mode lacks: an exception, Starlette's bare 500.
    let app = spawn_app_with(
        &Settings::defaults(),
        fake_container().container,
        Some(true),
    );

    let mut found = Vec::new();
    for (method, path) in OPERATIONS {
        let reply = app
            .request(method, path, body_for(method, path).as_ref())
            .await;
        if (reply.status, reply.text()) != (500, "Internal Server Error".to_owned()) {
            found.push(format!(
                "{method} {path}: {} {}",
                reply.status,
                reply.text()
            ));
        }
    }

    assert_eq!(found, Vec::<String>::new());
    assert_eq!(app.get("/healthz").await.status, 200);
}

// ---------------------------------------------------------------- /v1/system

#[tokio::test]
async fn get_system() {
    let world = LocalWorld::new();
    let app = world.spawn();

    let reply = app.get("/v1/system").await;

    assert_eq!(reply.status, 200, "{}", reply.text());
    let report: SystemReport = reply.parse();
    assert_eq!(report.gpus, vec![lunar_lake()]);
    assert_eq!(
        (
            report.ram_total_mb,
            report.ram_available_mb,
            report.disk_free_mb
        ),
        (32768, 21000, 120_000)
    );
    assert_eq!(
        report.recommendation,
        ChatRecommendation {
            choice: ChatChoice::Local,
            tier: LocalTier::Medium,
        }
    );
    assert_eq!(report.engines, world.engines.status());
    assert_eq!(world.probe.disk_paths(), [world.models_dir.as_path()]);
}

// ---------------------------------------------------------------- /v1/setup

#[tokio::test]
async fn setup_round_trip() {
    let world = LocalWorld::new();
    let app = world.spawn();
    let fresh = setup_state(&app).await;
    assert_eq!((fresh.ready, fresh.running), (false, false));
    assert_eq!(keys(&fresh), [SMALL_Q8_KEY, KOKORO_KEY]);

    let reply = app.post("/v1/setup", &local("small")).await;

    assert_eq!(reply.status, 202, "{}", reply.text());
    let started: SetupState = reply.parse();
    assert!(started.running);
    assert_eq!(keys(&started), [SMALL_Q8_KEY, KOKORO_KEY, small().key]);
    let done = settled(&app).await;
    assert!(done.ready, "{done:?}");
    assert_eq!(
        world.files.downloads(),
        [SMALL_Q8, KOKORO, small().model_id]
    );
    assert_eq!(conversation(&app).await, on_this_computer(small()));
}

fn keys(state: &SetupState) -> Vec<&str> {
    state.items.iter().map(|item| item.key.as_str()).collect()
}

#[tokio::test]
async fn setup_a_second_start_is_409() {
    let world = LocalWorld::new();
    let app = world.spawn();
    world.files.hold();
    assert_eq!(app.post("/v1/setup", &an_api()).await.status, 202);
    assert_eq!(world.files.at_gate().await, SMALL_Q8);

    let reply = app.post("/v1/setup", &local("small")).await;

    assert_eq!(reply.status, 409, "{}", reply.text());
    assert_eq!(
        detail(&reply),
        "The first-run downloads are running already."
    );
    assert_eq!(world.files.downloads(), [SMALL_Q8]);
}

#[tokio::test]
async fn setup_delete_cancels_the_queue() {
    let world = LocalWorld::new();
    let app = world.spawn();
    world.files.hold();
    assert_eq!(app.post("/v1/setup", &local("small")).await.status, 202);
    assert_eq!(world.files.at_gate().await, SMALL_Q8);

    let reply = app.delete("/v1/setup").await;

    assert_eq!(reply.status, 200, "{}", reply.text());
    assert!(!reply.parse::<SetupState>().running);
    assert_eq!(world.files.cancels(), 1);
    assert_eq!(world.files.downloading(), None);
    assert_eq!(world.files.downloads(), [SMALL_Q8]);
}

/// Python's `test_setup_a_malformed_choice_is_422`, one case: a 422, and nothing started.
async fn setup_a_malformed_choice_is_422(body: Option<&Value>) -> Value {
    let world = LocalWorld::new();
    let app = world.spawn();

    let reply = app.request("POST", "/v1/setup", body).await;

    assert_eq!(reply.status, 422, "{}", reply.text());
    assert_eq!(world.files.downloads(), Vec::<String>::new());
    assert!(!setup_state(&app).await.running);
    reply.json()
}

/// The `loc` of each issue of a 422 list.
fn locations(problem: &Value) -> Vec<Value> {
    problem["detail"]
        .as_array()
        .unwrap_or_else(|| panic!("not a list of issues: {problem}"))
        .iter()
        .map(|issue| issue["loc"].clone())
        .collect()
}

#[tokio::test]
async fn setup_a_malformed_choice_is_422_local_without_a_tier() {
    // The service's own 422: `{"detail": message}`, as `_LocalRoute` answers a refusal.
    let problem = setup_a_malformed_choice_is_422(Some(&json!({"chat": "local"}))).await;

    assert_eq!(
        problem,
        json!({"detail": "Choose the size of the local chat model."})
    );
}

#[tokio::test]
async fn setup_a_malformed_choice_is_422_an_unknown_tier() {
    let problem = setup_a_malformed_choice_is_422(Some(&local("huge"))).await;

    assert_eq!(locations(&problem), [json!(["body", "tier"])]);
}

#[tokio::test]
async fn setup_a_malformed_choice_is_422_an_unknown_choice() {
    let problem = setup_a_malformed_choice_is_422(Some(&json!({"chat": "cloud"}))).await;

    assert_eq!(locations(&problem), [json!(["body", "chat"])]);
}

#[tokio::test]
async fn setup_a_malformed_choice_is_422_no_choice() {
    let problem = setup_a_malformed_choice_is_422(Some(&json!({}))).await;

    assert_eq!(locations(&problem), [json!(["body", "chat"])]);
}

#[tokio::test]
async fn setup_a_malformed_choice_is_422_a_field_it_does_not_take() {
    let problem =
        setup_a_malformed_choice_is_422(Some(&json!({"chat": "api", "tier": null, "gpu": 0})))
            .await;

    assert_eq!(locations(&problem), [json!(["body", "gpu"])]);
}

#[tokio::test]
async fn setup_a_malformed_choice_is_422_no_body() {
    // FastAPI: a required body that is not there is `missing` at `["body"]`.
    let problem = setup_a_malformed_choice_is_422(None).await;

    assert_eq!(locations(&problem), [json!(["body"])]);
    assert_eq!(problem["detail"][0]["type"], "missing");
}

#[tokio::test]
async fn setup_what_does_not_fit_is_507() {
    let world = LocalWorld::new();
    let app = world.spawn();
    world.probe.set_free_mb(400);

    let reply = app.post("/v1/setup", &local("medium")).await;

    assert_eq!(reply.status, 507, "{}", reply.text());
    assert!(detail(&reply).to_lowercase().contains("disk"));
    assert_eq!(world.files.downloads(), Vec::<String>::new());
    assert!(!setup_state(&app).await.running);
}

// ---------------------------------------------------------------- /v1/llm/local-models

#[tokio::test]
async fn local_models_round_trip() {
    let world = LocalWorld::new();
    let app = world.spawn();
    let listed = local_models(&app).await;
    let listed_keys: Vec<&str> = listed.models.iter().map(|m| m.key.as_str()).collect();
    assert_eq!(listed_keys, [small().key, medium().key, large().key]);
    assert!(
        listed
            .models
            .iter()
            .all(|model| model.state == ModelState::Available)
    );

    let reply = app
        .request(
            "POST",
            &format!("/v1/llm/local-models/{}/download", large().key),
            None,
        )
        .await;

    assert_eq!(reply.status, 202, "{}", reply.text());
    let _: LocalChatModels = reply.parse();
    eventually("the large tier downloaded and served", || {
        world.files.has(large().model_id) && world.engines.completed() > 0
    })
    .await;
    let installed = local_models(&app).await;
    let state = installed
        .models
        .iter()
        .find(|model| model.key == large().key)
        .map(|model| model.state);
    assert_eq!(state, Some(ModelState::Installed));

    let reply = app
        .delete(&format!("/v1/llm/local-models/{}", large().key))
        .await;

    assert_eq!(reply.status, 204, "{}", reply.text());
    assert_eq!(world.files.deleted(), [large().model_id]);
}

#[tokio::test]
async fn local_models_delete_download_cancels_it() {
    let world = LocalWorld::new();
    let app = world.spawn();
    world.files.hold();
    let path = format!("/v1/llm/local-models/{}/download", small().key);
    assert_eq!(app.request("POST", &path, None).await.status, 202);
    assert_eq!(world.files.at_gate().await, small().model_id);

    let reply = app.delete(&path).await;

    assert_eq!(reply.status, 204, "{}", reply.text());
    assert_eq!(world.files.cancels(), 1);
    assert_eq!(world.files.downloading(), None);
}

/// Python's `test_local_models_unknown_is_404`, one case.
async fn local_models_unknown_is_404(method: &str, path: &str) {
    let world = LocalWorld::new();
    let app = world.spawn();

    let reply = app.request(method, path, None).await;

    assert_eq!(reply.status, 404, "{}", reply.text());
    assert_eq!(detail(&reply), UNKNOWN_TIER);
    assert_eq!(
        (world.files.downloads(), world.files.deleted()),
        (Vec::new(), Vec::new())
    );
}

#[tokio::test]
async fn local_models_unknown_is_404_download() {
    local_models_unknown_is_404("POST", "/v1/llm/local-models/chat-huge/download").await;
}

#[tokio::test]
async fn local_models_unknown_is_404_cancel() {
    local_models_unknown_is_404("DELETE", "/v1/llm/local-models/chat-huge/download").await;
}

#[tokio::test]
async fn local_models_unknown_is_404_uninstall() {
    local_models_unknown_is_404("DELETE", "/v1/llm/local-models/chat-huge").await;
}

#[tokio::test]
async fn local_models_uninstall_in_use_is_409() {
    // The conversation runs on the medium tier ("This computer"'s model until another is picked).
    let world = LocalWorld::new();
    let app = world.spawn();
    world.files.add(&[medium().model_id]);

    let reply = app
        .delete(&format!("/v1/llm/local-models/{}", medium().key))
        .await;

    assert_eq!(reply.status, 409, "{}", reply.text());
    assert!(detail(&reply).to_lowercase().contains("in use"));
    assert_eq!(world.files.deleted(), Vec::<String>::new());
}

#[tokio::test]
async fn local_models_download_while_the_setup_downloads_is_409() {
    let world = LocalWorld::new();
    let app = world.spawn();
    world.files.hold();
    assert_eq!(app.post("/v1/setup", &an_api()).await.status, 202);
    assert_eq!(world.files.at_gate().await, SMALL_Q8);

    let reply = app
        .request(
            "POST",
            &format!("/v1/llm/local-models/{}/download", small().key),
            None,
        )
        .await;

    assert_eq!(reply.status, 409, "{}", reply.text());
    assert_eq!(detail(&reply), BUSY);
    assert_eq!(world.files.downloads(), [SMALL_Q8]);
}

#[tokio::test]
async fn a_204_is_empty_with_a_json_content_type() {
    // As FastAPI answers a `status_code=204` route, and as the speech routes answer.
    let world = LocalWorld::new();
    let app = world.spawn();

    for path in [
        "/v1/llm/local-models/chat-small/download",
        "/v1/llm/local-models/chat-small",
    ] {
        let reply = app.delete(path).await;

        assert_eq!(
            (reply.status, reply.bytes.len(), reply.content_type()),
            (204, 0, "application/json".to_owned()),
            "DELETE {path}"
        );
    }
}

// ---------------------------------------------------------------- audit: never stranded

#[tokio::test]
async fn setup_two_posts_at_once_one_202_one_409() {
    let world = LocalWorld::new();
    let app = world.spawn();
    world.files.hold();
    let (small_tier, api) = (local("small"), an_api());

    let (first, second) = tokio::join!(
        app.post("/v1/setup", &small_tier),
        app.post("/v1/setup", &api),
    );

    let mut statuses = [first.status, second.status];
    statuses.sort_unstable();
    assert_eq!(statuses, [202, 409], "{} / {}", first.text(), second.text());
    detail(if first.status == 409 { &first } else { &second });
    world.files.release_all();
    assert!(!settled(&app).await.running);
    let downloads = world.files.downloads();
    let distinct: BTreeSet<&String> = downloads.iter().collect();
    assert_eq!(distinct.len(), downloads.len(), "{downloads:?}");
}

#[tokio::test]
async fn setup_a_disk_that_fills_up_midway_shows_on_the_item_and_try_again_resumes() {
    // Review Focus 4 through the routes: the up-front check passed, then the disk filled up during
    // Kokoro. The item says so; its partial file stays; "Try again" continues it.
    let world = LocalWorld::new();
    let app = world.spawn();
    let message = format!(
        "Not enough disk space to finish {KOKORO}: free some space, then try again to continue it."
    );
    world
        .files
        .fail(KOKORO, SpeechSettingsError::new(507, message.as_str()));

    assert_eq!(app.post("/v1/setup", &an_api()).await.status, 202);
    let failed = settled(&app).await;

    let kokoro = failed
        .items
        .iter()
        .find(|item| item.key == KOKORO_KEY)
        .expect("Kokoro's item");
    assert_eq!(
        (kokoro.state, kokoro.error.as_deref()),
        (SetupItemState::Failed, Some(message.as_str()))
    );
    assert!(!failed.ready);
    assert!(world.files.has_partial(KOKORO));
    assert_eq!(world.files.cancels(), 0);

    assert_eq!(app.post("/v1/setup", &an_api()).await.status, 202);
    let resumed = settled(&app).await;

    assert!(resumed.voice_ready, "{resumed:?}");
    assert!(resumed.items.iter().all(|item| item.error.is_none()));
    assert_eq!(world.files.downloads(), [SMALL_Q8, KOKORO, KOKORO]);
}

/// Python's `test_no_other_download_starts_while_the_first_run_queue_runs`, one case: between
/// two of the queue's downloads (the engines restart for the first) no download runs, but the
/// queue does: another download now would run beside the queue's next one in the one models
/// folder. `recorded`: whether the document describes the refusal (the speech service's 409 is
/// not in it).
async fn no_other_download_starts_while_the_first_run_queue_runs(
    path: &str,
    body: Option<&Value>,
    recorded: bool,
) {
    let world = LocalWorld::new();
    let app = world.spawn();
    world.engines.hold();
    assert_eq!(app.post("/v1/setup", &an_api()).await.status, 202);
    eventually("the engines restarting for the first download", || {
        world.engines.entered() == 1
    })
    .await;
    assert_eq!(world.files.downloading(), None);
    assert!(setup_state(&app).await.running);

    let reply = if recorded {
        app.request("POST", path, body).await
    } else {
        app.request_unrecorded("POST", path, body).await
    };

    assert_eq!(reply.status, 409, "{}", reply.text());
    detail(&reply);
    world.engines.release();
    let done = settled(&app).await;
    assert!(done.voice_ready, "{done:?}");
    assert_eq!(world.files.downloads(), [SMALL_Q8, KOKORO]);
}

#[tokio::test]
async fn no_other_download_starts_while_the_first_run_queue_runs_local_model() {
    no_other_download_starts_while_the_first_run_queue_runs(
        &format!("/v1/llm/local-models/{}/download", small().key),
        None,
        true,
    )
    .await;
}

#[tokio::test]
async fn no_other_download_starts_while_the_first_run_queue_runs_settings_voice() {
    no_other_download_starts_while_the_first_run_queue_runs(
        &format!("/v1/speech/models/{BASE_Q8_KEY}/download"),
        Some(&json!({"activate": false})),
        false,
    )
    .await;
}

// ---------------------------------------------------------------- what fails

/// `(status, text)` of a bare 500, as Starlette's outermost error middleware answered it.
fn bare_500() -> (u16, String) {
    (500, "Internal Server Error".to_owned())
}

#[tokio::test]
async fn settings_that_cannot_be_read_are_a_bare_500() {
    let world = LocalWorld::new();
    let app = world.spawn();
    world.store.fail(true);

    let mut found = Vec::new();
    for (method, path) in OPERATIONS {
        // Cancelling a download reads no settings; the system report neither.
        if path == "/v1/system" || (method == "DELETE" && path.ends_with("/download")) {
            continue;
        }
        let reply = app
            .request(method, path, body_for(method, path).as_ref())
            .await;
        if (reply.status, reply.text()) != bare_500() {
            found.push(format!(
                "{method} {path}: {} {}",
                reply.status,
                reply.text()
            ));
        }
    }

    assert_eq!(found, Vec::<String>::new());
    assert_eq!(app.get("/v1/system").await.status, 200);
    // The cause is logged, never sent.
    let logs = app.logs();
    assert!(
        logs.warnings()
            .iter()
            .any(|line| line.text.contains("the settings database is closed")),
        "{:?}",
        logs.lines()
    );
}

#[tokio::test]
async fn a_disk_that_cannot_be_read_is_a_bare_500() {
    let world = LocalWorld::new();
    let app = world.spawn();
    world.probe.fail_disk("the models' disk went away");

    let system = app.get("/v1/system").await;
    let started = app.post("/v1/setup", &an_api()).await;

    assert_eq!((system.status, system.text()), bare_500());
    assert_eq!((started.status, started.text()), bare_500());
    assert_eq!(world.files.downloads(), Vec::<String>::new());
    assert!(!setup_state(&app).await.running);
    let logs = app.logs();
    assert!(
        logs.warnings()
            .iter()
            .any(|line| line.text.contains("the models' disk went away")),
        "{:?}",
        logs.lines()
    );
}

// ---------------------------------------------------------------- the Host check

#[tokio::test]
async fn the_local_routes_refuse_other_hosts_before_any_service() {
    // `test_local_host.py`'s `test_local_mode_refuses_other_hosts_everywhere`, for the local
    // routes: a page whose name was rebound to 127.0.0.1 reaches no service.
    let world = LocalWorld::new();
    let app = world.spawn();

    let mut found = Vec::new();
    for (method, path) in OPERATIONS {
        let method = reqwest::Method::from_bytes(method.as_bytes()).expect("a method");
        let mut request = app
            .client
            .request(method.clone(), app.url(path))
            .header("host", "evil.example");
        if let Some(body) = body_for(method.as_str(), path) {
            request = request.json(&body);
        }
        let reply = app.send(request).await;
        if (reply.status, reply.text()) != (400, "Invalid host header".to_owned()) {
            found.push(format!(
                "{method} {path}: {} {}",
                reply.status,
                reply.text()
            ));
        }
    }

    assert_eq!(found, Vec::<String>::new());
    assert_eq!(world.probe.disk_paths(), Vec::<PathBuf>::new());
    assert_eq!(world.files.downloads(), Vec::<String>::new());
    assert_eq!(world.files.deleted(), Vec::<String>::new());
    assert_eq!(world.events.all(), Vec::<String>::new());
    // The same request with the api's own name does reach the services.
    assert_eq!(app.get("/v1/system").await.status, 200);
    assert_eq!(world.probe.disk_paths().len(), 1);
}

// ---------------------------------------------------------------- audit: the dispatcher

#[tokio::test]
async fn head_is_a_405_on_the_local_routes_and_a_404_without_them() {
    // FastAPI's routes answer only their method: HEAD is a 405 naming it, with no body, and
    // reaches no service. The document, a plain Starlette route, answers HEAD as GET.
    let world = LocalWorld::new();
    let app = world.spawn();
    let without = world.spawn_with(&world.settings(), Some(false));

    let mut found = Vec::new();
    for (path, allowed) in [
        ("/v1/system", "GET"),
        ("/v1/setup", "GET"),
        ("/v1/llm/local-models", "GET"),
        ("/v1/llm/local-models/chat-small/download", "POST"),
        ("/v1/llm/local-models/chat-small", "DELETE"),
    ] {
        let mounted = app.request_unrecorded("HEAD", path, None).await;
        if (mounted.status, mounted.header("allow"), mounted.bytes.len())
            != (405, Some(allowed.to_owned()), 0)
        {
            found.push(format!(
                "HEAD {path}: {} {:?}",
                mounted.status,
                mounted.header("allow")
            ));
        }
        let absent = without.request_unrecorded("HEAD", path, None).await;
        if (absent.status, absent.header("allow")) != (404, None) {
            found.push(format!("HEAD {path} without them: {}", absent.status));
        }
    }
    let document = app.request_unrecorded("HEAD", "/openapi.json", None).await;

    assert_eq!(found, Vec::<String>::new());
    assert_eq!(document.status, 200);
    assert_eq!(world.probe.disk_paths(), Vec::<PathBuf>::new());
}

#[tokio::test]
async fn with_the_ui_the_local_paths_other_methods_are_the_uis() {
    // Starlette tries every route, then the UI's mount (which matches any path), and only then a
    // route's 405 or 307: with the UI, a local route's path asked with another method, or with a
    // trailing slash, is the UI's to answer (405 "GET, HEAD", 404), as for the other routes.
    let world = LocalWorld::new();
    let ui = world.folder.path().join("ui");
    fs::create_dir_all(&ui).expect("the UI's folder");
    fs::write(ui.join("index.html"), "<h1>voice-tutor</h1>").expect("index.html");
    let settings = Settings {
        ui_dir: Some(ui),
        ..world.settings()
    };
    let app = world.spawn_with(&settings, None);

    let route = app.get("/v1/system").await;
    let found = routed(
        &app,
        &[
            ("PUT", "/v1/system", 405, Some("GET, HEAD")),
            ("PATCH", "/v1/setup", 405, Some("GET, HEAD")),
            (
                "POST",
                "/v1/llm/local-models/chat-small",
                405,
                Some("GET, HEAD"),
            ),
            ("DELETE", "/v1/llm/local-models/", 405, Some("GET, HEAD")),
            ("GET", "/v1/llm/local-models/chat-small/download", 404, None),
            ("GET", "/v1/system/", 404, None),
            ("GET", "/v1/setup/?a=1", 404, None),
        ],
    )
    .await;
    let head = app.request_unrecorded("HEAD", "/v1/system", None).await;

    assert_eq!(route.status, 200, "{}", route.text());
    assert_eq!(found, Vec::<String>::new());
    assert_eq!((head.status, head.header("allow")), (404, None));
}

#[tokio::test]
async fn the_key_is_the_segment_as_the_server_decoded_it() {
    // uvicorn decodes the path (`%XX`, the bytes as UTF-8, bad ones as U+FFFD) before Starlette
    // matches it: an escaped key is the key, an escaped slash cuts the segment, and an unknown key
    // is named as Python's `repr` writes it.
    let world = LocalWorld::new();
    let app = world.spawn();
    world.files.add(&[small().model_id]);

    let escaped = app.delete("/v1/llm/local-models/chat%2Dsmall").await;

    assert_eq!(escaped.status, 204, "{}", escaped.text());
    assert_eq!(world.files.deleted(), [small().model_id]);

    let mut found = Vec::new();
    for (path, named) in [
        ("/v1/llm/local-models/chat'x", r#""chat'x""#),
        ("/v1/llm/local-models/a%00b", r"'a\x00b'"),
        ("/v1/llm/local-models/%C3%A9t%C3%A9", "'été'"),
        ("/v1/llm/local-models/%FF", "'\u{fffd}'"),
        // Decoded, the path is the cancel route's, for the key `x`.
        ("/v1/llm/local-models/x%2Fdownload", "'x'"),
    ] {
        let reply = app.delete(path).await;
        let expected = json!({"detail": format!("There is no local chat model {named}.")});
        if reply.status_and_json() != (404, expected) {
            found.push(format!("DELETE {path}: {} {}", reply.status, reply.text()));
        }
    }
    let slash = app
        .request_unrecorded("POST", "/v1/llm/local-models/a%2Fb/download", None)
        .await;

    assert_eq!(found, Vec::<String>::new());
    assert!(not_found(&slash), "{} {}", slash.status, slash.text());
    assert_eq!(world.files.downloads(), Vec::<String>::new());
}

#[tokio::test]
async fn the_routes_without_a_body_ignore_one() {
    // FastAPI reads no body for a route that declares none: whatever is sent is not looked at.
    let world = LocalWorld::new();
    let app = world.spawn();
    let garbage = |method: &str, path: &str| {
        let method = reqwest::Method::from_bytes(method.as_bytes()).expect("a method");
        app.client
            .request(method, app.url(path))
            .header("content-type", "application/json")
            .body("not json")
    };

    let mut found = Vec::new();
    for (method, path, status) in [
        ("GET", "/v1/system", 200),
        ("GET", "/v1/setup", 200),
        ("DELETE", "/v1/setup", 200),
        ("GET", "/v1/llm/local-models", 200),
        ("DELETE", "/v1/llm/local-models/chat-small", 204),
        ("DELETE", "/v1/llm/local-models/chat-small/download", 204),
        ("POST", "/v1/llm/local-models/chat-small/download", 202),
    ] {
        let reply = app.send(garbage(method, path)).await;
        if reply.status != status {
            found.push(format!(
                "{method} {path}: {} {}",
                reply.status,
                reply.text()
            ));
        }
    }

    assert_eq!(found, Vec::<String>::new());
}

// ---------------------------------------------------------------- audit: body, service, errors

/// A raw `POST /v1/setup`: `body` sent as JSON, or no body at all.
async fn post_setup(app: &TestApp, body: Option<&'static str>) -> Reply {
    let mut request = app.client.post(app.url("/v1/setup"));
    if let Some(body) = body {
        request = request
            .header("content-type", "application/json")
            .body(body);
    }
    app.send(request).await
}

#[tokio::test]
async fn a_container_without_local_modes_services_still_reads_the_body_first() {
    // FastAPI reads and validates the body before the route runs, and Python's missing service
    // failed only inside it (`_setup` handed back `None`; `None.start` raised): a malformed body
    // is the 422 the app with its services answers, a well-formed one the bare 500.
    let world = LocalWorld::new();
    let with = world.spawn();
    let without = spawn_app_with(
        &Settings::defaults(),
        fake_container().container,
        Some(true),
    );

    let mut found = Vec::new();
    for body in [
        None,
        Some("{"),
        Some(r#"{"chat": "cloud"}"#),
        Some(r#"{"chat": "local", "tier": "huge"}"#),
        Some(r#"{"chat": "api", "gpu": 0}"#),
    ] {
        let expected = post_setup(&with, body).await;
        let reply = post_setup(&without, body).await;
        assert_eq!(expected.status, 422, "{body:?}: {}", expected.text());
        if (reply.status, reply.text()) != (expected.status, expected.text()) {
            found.push(format!("{body:?}: {} {}", reply.status, reply.text()));
        }
    }
    let mut failed = Vec::new();
    for body in [r#"{"chat": "api"}"#, r#"{"chat": "local"}"#] {
        let reply = post_setup(&without, Some(body)).await;
        if (reply.status, reply.text()) != bare_500() {
            failed.push(format!("{body}: {} {}", reply.status, reply.text()));
        }
    }

    assert_eq!(found, Vec::<String>::new());
    assert_eq!(failed, Vec::<String>::new());
    assert!(
        without
            .logs()
            .lines()
            .iter()
            .any(|line| line.level == "ERROR"),
        "{:?}",
        without.logs().lines()
    );
}

/// The models folder of the fakes, whose files cannot be removed: `delete` answers `refusal`,
/// as the real folder refuses a file it may not remove (500 "Could not delete …").
struct Undeletable {
    files: Arc<FakeFiles>,
    refusal: SpeechSettingsError,
}

#[async_trait]
impl ModelFiles for Undeletable {
    fn progress(&self) -> Option<(String, DownloadProgress)> {
        self.files.progress()
    }

    async fn download(&self, model_id: &str) -> Result<(), DownloadFailure> {
        self.files.download(model_id).await
    }

    async fn cancel(&self) {
        self.files.cancel().await;
    }

    async fn delete(&self, _model_id: &str) -> Result<(), SpeechSettingsError> {
        Err(self.refusal.clone())
    }

    async fn incomplete(&self) -> BTreeSet<String> {
        self.files.incomplete().await
    }

    async fn present(&self, model_ids: &[String]) -> BTreeSet<String> {
        self.files.present(model_ids).await
    }

    async fn snapshot_path(&self, model_id: &str) -> Option<String> {
        self.files.snapshot_path(model_id).await
    }

    async fn snapshot_dir(&self, model_id: &str) -> Option<String> {
        self.files.snapshot_dir(model_id).await
    }

    fn cleanup(&self) {
        self.files.cleanup();
    }
}

const DESKTOP: &str = "tauri://localhost";

fn allowed_origin(reply: &Reply) -> Option<String> {
    reply.header("access-control-allow-origin")
}

#[tokio::test]
async fn a_file_that_cannot_be_removed_answers_its_refusal_through_cors() {
    // The folder's refusal, 500 "Could not delete …", is a refusal like any other: FastAPI
    // answered `HTTPException(500, message)` as JSON, through CORS, unlike an unhandled error.
    let message = format!("Could not delete {}: Permission denied", small().model_id);
    let refusal = SpeechSettingsError::new(500, message.as_str());
    let world = LocalWorld::with_files(move |files| {
        Arc::new(Undeletable {
            files: Arc::clone(files),
            refusal,
        })
    });
    let app = world.spawn();
    world.files.add(&[small().model_id]);
    let path = format!("/v1/llm/local-models/{}", small().key);

    // Unrecorded: FastAPI's document lists no `HTTPException` answer.
    let reply = app
        .send_unrecorded(app.client.delete(app.url(&path)).header("origin", DESKTOP))
        .await;

    assert_eq!(reply.status_and_json(), (500, json!({"detail": message})));
    assert_eq!(allowed_origin(&reply).as_deref(), Some(DESKTOP));
    assert!(world.files.has(small().model_id));
}

#[tokio::test]
async fn a_refusal_keeps_cors_and_a_bare_500_does_not() {
    // CORS wraps the routes and their refusals; Starlette's outermost error middleware answers
    // the bare 500 outside it. A preflight never reaches a route.
    let world = LocalWorld::new();
    let app = world.spawn();

    let refused = app
        .send(
            app.client
                .post(app.url("/v1/llm/local-models/chat-huge/download"))
                .header("origin", DESKTOP),
        )
        .await;
    let preflight = app
        .send_unrecorded(
            app.client
                .request(reqwest::Method::OPTIONS, app.url("/v1/setup"))
                .header("origin", DESKTOP)
                .header("access-control-request-method", "POST"),
        )
        .await;
    world.store.fail(true);
    let failed = app
        .send(
            app.client
                .get(app.url("/v1/setup"))
                .header("origin", DESKTOP),
        )
        .await;

    assert_eq!(
        (refused.status, allowed_origin(&refused).as_deref()),
        (404, Some(DESKTOP))
    );
    assert_eq!(
        (preflight.status, allowed_origin(&preflight).as_deref()),
        (200, Some(DESKTOP))
    );
    assert_eq!((failed.status, failed.text()), bare_500());
    assert_eq!(allowed_origin(&failed), None);
}

#[tokio::test]
async fn no_answer_and_no_log_line_shows_a_key() {
    // The router's key (the environment's provider) and a saved provider's API key are in the LLM
    // settings the local routes read and write: neither shows in an answer or a log line,
    // refusals, a failing store, a failed move of the conversation and a failing disk included.
    // Built, not literals, as `local_llm` and `save_api_for_the_conversation` build them.
    let keys = ["rout".repeat(4), format!("{}3456", "fake".repeat(3))];
    let world = LocalWorld::new();
    let app = world.spawn();
    let logs = app.logs();
    save_api_for_the_conversation(&world.llm).await;

    let mut replies = vec![
        app.get("/v1/system").await,
        app.get("/v1/setup").await,
        app.get("/v1/llm/local-models").await,
        app.post("/v1/setup", &local("huge")).await,
        app.post("/v1/setup", &json!({"chat": "local"})).await,
        app.request("POST", "/v1/llm/local-models/chat-huge/download", None)
            .await,
    ];
    // The store stops answering before the queue moves the conversation.
    world.files.hold();
    replies.push(app.post("/v1/setup", &local("small")).await);
    assert_eq!(world.files.at_gate().await, SMALL_Q8);
    replies.push(app.post("/v1/setup", &an_api()).await);
    let download = format!("/v1/llm/local-models/{}/download", small().key);
    replies.push(app.request("POST", &download, None).await);
    world.store.fail(true);
    world.files.release_all();
    eventually("the conversation's move failing", || {
        logs.warnings()
            .iter()
            .any(|line| line.text.contains("could not move"))
    })
    .await;
    for (method, path) in OPERATIONS {
        replies.push(
            app.request(method, path, body_for(method, path).as_ref())
                .await,
        );
    }
    world.store.fail(false);
    settled(&app).await;
    // The store back, the queue moves the conversation to the small tier, now in use.
    replies.push(app.post("/v1/setup", &local("small")).await);
    settled(&app).await;
    let in_use = app
        .delete(&format!("/v1/llm/local-models/{}", small().key))
        .await;
    assert_eq!(in_use.status, 409, "{}", in_use.text());
    replies.push(in_use);
    world.probe.fail_disk("the models' disk went away");
    replies.push(app.get("/v1/system").await);

    let lines = logs.lines();
    assert!(
        lines
            .iter()
            .any(|line| line.text.contains("the settings database is closed")),
        "{lines:?}"
    );
    // Where a key shows, never the key itself.
    let mut shown = Vec::new();
    for (index, key) in keys.iter().enumerate() {
        for (at, reply) in replies.iter().enumerate() {
            if String::from_utf8_lossy(&reply.bytes).contains(key.as_str()) {
                shown.push(format!("key {index} in answer {at} ({})", reply.status));
            }
        }
        for line in lines.iter().filter(|line| line.text.contains(key.as_str())) {
            shown.push(format!(
                "key {index} in a {} line from {}",
                line.level, line.target
            ));
        }
    }
    assert_eq!(shown, Vec::<String>::new());
}

// ---------------------------------------------------------------- audit: offline, then online

/// The commit of every repository of the [`Mirror`].
const MIRROR_COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

/// The Hub as `hub_mirror.py` served it, for the models the first run downloads: each
/// repository at [`MIRROR_COMMIT`], its files whole, kept in git (an `ETag`, no checksum).
struct Mirror {
    repos: BTreeMap<String, BTreeMap<String, Vec<u8>>>,
}

impl Mirror {
    fn new(files: &[(&str, Vec<u8>)]) -> Self {
        let mut repos: BTreeMap<String, BTreeMap<String, Vec<u8>>> = BTreeMap::new();
        for (path, data) in files {
            let (repo, file) = path.rsplit_once('/').expect("a repository, then a file");
            repos
                .entry(repo.to_owned())
                .or_default()
                .insert(file.to_owned(), data.clone());
        }
        Self { repos }
    }
}

/// A 40-digit `ETag` of its own for each file name (a git id's shape).
fn mirror_etag(file: &str) -> String {
    let hash = file.bytes().fold(0_u128, |hash, byte| {
        hash.wrapping_mul(131).wrapping_add(u128::from(byte))
    });
    format!("\"{hash:040x}\"")
}

impl Respond for Mirror {
    fn respond(&self, request: &wiremock::Request) -> ResponseTemplate {
        let path = request.url.path();
        if let Some(repo_id) = path.strip_prefix("/api/models/") {
            let Some(files) = self.repos.get(repo_id) else {
                return ResponseTemplate::new(404);
            };
            let siblings: Vec<Value> = files
                .iter()
                .map(|(name, data)| json!({"rfilename": name, "size": data.len()}))
                .collect();
            return ResponseTemplate::new(200)
                .set_body_json(json!({"id": repo_id, "sha": MIRROR_COMMIT, "siblings": siblings}));
        }
        let parts: Vec<&str> = path.trim_start_matches('/').splitn(5, '/').collect();
        let [org, name, "resolve", _revision, file] = parts[..] else {
            return ResponseTemplate::new(404);
        };
        let Some(data) = self
            .repos
            .get(&format!("{org}/{name}"))
            .and_then(|files| files.get(file))
        else {
            return ResponseTemplate::new(404);
        };
        let answer = ResponseTemplate::new(200)
            .insert_header("ETag", mirror_etag(file).as_str())
            .insert_header("X-Repo-Commit", MIRROR_COMMIT);
        if request.method.as_str() == "HEAD" {
            answer
                .insert_header("Content-Length", data.len().to_string().as_str())
                .set_body_bytes(data.clone())
        } else {
            answer.set_body_bytes(data.clone())
        }
    }
}

/// A loopback port nothing listens on: the Hub, unreachable.
fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
    listener.local_addr().expect("an address").port()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn setup_offline_ends_on_a_message_and_try_again_online_finishes() {
    // Anti-goal: "The first run strands the learner": no network ends on a clear message, never a
    // spinner; once online, "Try again" finishes. The real models folder and downloader, against
    // a Hub that refuses connections, then a mirror of it on the same address.
    let folder = TempDir::new().expect("a temporary folder");
    let models_dir = folder.path().join("José Pérez").join("models");
    let port = closed_port();
    let hub = Hub {
        endpoint: Url::parse(&format!("http://127.0.0.1:{port}")).expect("a URL"),
        token: None,
    };
    let mut repos = single_file_repos(SMALL_Q8);
    repos.extend(chat_single_file_repos());
    let files: Arc<dyn ModelFiles> =
        Arc::new(HfModelFiles::new(models_dir.clone(), repos, hub, true));
    let fakes = Fakes::with_repository(MemorySpeechRepository::new());
    fakes.gpu.set_up(false);
    let speech = fakes.local_with(|deps| deps.files = Some(Arc::clone(&files)));
    let engines = FakeEngines::new(&Events::default());
    let probe = FakeProbe::with(vec![lunar_lake()], (32768, 20000), 100_000);
    let llm = local_llm(FlakyLlmStore::new() as Arc<dyn LlmConfigRepository>);
    let container = wire(
        &files,
        &llm,
        &speech,
        &engines.shared(),
        probe.shared(),
        models_dir,
    );
    let app = spawn_app_with(
        &local_settings(&folder.path().join("engines")),
        Arc::new(container),
        None,
    );

    // No network needed.
    assert_eq!(app.get("/v1/system").await.status, 200);
    let started = app.post("/v1/setup", &local("small")).await;
    assert_eq!(started.status, 202, "{}", started.text());
    let offline = settled(&app).await;

    let first = &offline.items[0];
    assert_eq!(
        (first.key.as_str(), first.state),
        (SMALL_Q8_KEY, SetupItemState::Failed)
    );
    let error = first.error.as_deref().unwrap_or_default();
    assert!(error.contains("Hugging Face"), "{error}");
    assert!(
        offline.items[1..]
            .iter()
            .all(|item| item.state == SetupItemState::Needed),
        "{offline:?}"
    );
    assert!(!offline.ready);

    let kokoro_model = format!("{KOKORO}/{KOKORO_MODEL_FILE}");
    let kokoro_mmproj = format!("{KOKORO}/{KOKORO_MMPROJ_FILE}");
    let mirror = Mirror::new(&[
        (SMALL_Q8, b"whisper small.en q8 ".repeat(512)),
        (kokoro_model.as_str(), b"kokoro model ".repeat(512)),
        (kokoro_mmproj.as_str(), b"mmproj ".repeat(1024)),
        (small().model_id, b"gemma 1b ".repeat(1024)),
    ]);
    let listener = TcpListener::bind(("127.0.0.1", port)).expect("the Hub's address, now online");
    let server = MockServer::builder().listener(listener).start().await;
    wiremock::Mock::given(wiremock::matchers::any())
        .respond_with(mirror)
        .mount(&server)
        .await;

    let again = app.post("/v1/setup", &local("small")).await;
    assert_eq!(again.status, 202, "{}", again.text());
    let online = settled(&app).await;

    let states: Vec<(&str, SetupItemState)> = online
        .items
        .iter()
        .map(|item| (item.key.as_str(), item.state))
        .collect();
    assert_eq!(
        states,
        [
            (SMALL_Q8_KEY, SetupItemState::Done),
            (KOKORO_KEY, SetupItemState::Done),
            (small().key, SetupItemState::Done),
        ],
        "{online:?}"
    );
    assert!(online.ready);
    assert_eq!(engines.completed(), 3);
    assert_eq!(conversation(&app).await, on_this_computer(small()));
}
