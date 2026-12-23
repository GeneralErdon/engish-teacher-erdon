//! The contract: the committed `OpenAPI` document (`apps/desktop/openapi.json`, which the UI's
//! types come from) and what the app serves. It replaces `tests/unit/test_openapi.py`, which
//! generated the document from `FastAPI`: the Rust api serves the committed file as it is.
//!
//! - The routes: every route listed in `vt_api::http::openapi::ROUTES` is documented and served,
//!   and so is every route of `LOCAL_ROUTES` with the local routes mounted (local mode), and only
//!   then. Every documented operation is one of them: `NOT_YET_PORTED` below is empty. The phone's
//!   speed check ([`PHONE_ROUTES`], Android milestone 2) answers only with the phone's own speech
//!   (`device_support`'s fakes): a 404 "Not Found" elsewhere, as an unserved route.
//! - The document served: the committed one, without the local-mode paths unless they are
//!   mounted.
//! - The answers: every JSON answer of every route, succeeding and failing, validates against the
//!   schema the document gives for its path, method and status, and every documented answer is
//!   reached (`support::contract_violations`; the other HTTP tests check theirs the same way). The
//!   documented answers without a JSON body (a 204, the preview's WAV) are reached too, with the
//!   documented content.
//!   - The speech routes answer from `http_support::speech_app`: the real speech service and
//!     adapters on fake servers. The document is `FastAPI`'s, which lists no `HTTPException`
//!     answer: the speech service's refusals (404, 409, 502, and its 422 `{"detail":
//!     "<message>"}`) are not in it, and `speech_api` checks them as Python answered.
//!   - The local routes answer from `local_api_support::LocalWorld`: local mode's real services
//!     over fakes of the models folder, the engines and the hardware. Their documented answers
//!     name their refusals.
//!   - The notebook and library routes answer from the fake container's learning folder (the real
//!     services on a temporary folder): their documented answers name their refusals. A learning
//!     folder under a regular file gives the 422 of each route that writes; a `.tutor/state.json`
//!     that is a folder the 422 of those that read it; a folder that cannot be read the tree's
//!     (unix, not as root: elsewhere that answer is not reached).
//! - Request bodies: replayed from `tests/golden/http_app.json` (`bodies`), recorded from the
//!   `FastAPI` app by `tests/golden/record_http_app.py`: broken JSON, an empty body, a body that is
//!   JSON but not an object, the `Content-Type`s `FastAPI` reads as JSON and the ones it does not.

mod device_support;
mod http_support;
mod local_api_support;
mod local_services_support;
mod speech_service_support;
mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::time::Duration;

use device_support::Adapters;

use http_support::{
    FakeContainer, KOKORO, OPENAPI, Recorded, Reply, TestApp, contract_violations, fake_container,
    serve, serve_on_stacks, spawn_app, spawn_app_with, speech_app, speech_defaults,
};
use local_api_support::LocalWorld;
use local_services_support::chat;
use serde_json::{Value, json};
use vt_api::config::Settings;
use vt_api::container::{Overrides, Resources, build_container_with};
use vt_api::domain::llm::{ProviderError, ProviderErrorReason};
use vt_api::domain::notebook::state::{FailedRequest, NotebookState, dump_state};
use vt_api::http::body::PathLiteral;
use vt_api::http::openapi::{DOCUMENT, LOCAL_PATHS, LOCAL_ROUTES, ROUTES, document};
use vt_contracts::llm::LlmTask;
use vt_contracts::local::LocalTier;
use vt_contracts::notebook::NotebookSettings;

const GOLDEN: &str = include_str!("golden/http_app.json");

const KEY: &str = concat!("fake", "fake", "fake", "3456");

/// Documented operations this build does not serve: none since milestone 4 ported local mode's.
const NOT_YET_PORTED: &[(&str, &str)] = &[];

/// The phone's speed check: served only with the phone's own speech, a 404 elsewhere.
const PHONE_ROUTES: &[(&str, &str)] = &[("POST", "/v1/speech/check"), ("POST", "/v1/speech/heard")];

/// Documented answers no request can bring about, and Python never gave:
/// - `FastAPI` listed a 422 on every route; these have no body and their one parameter is any
///   string. (The speech service's own 422 is `{"detail": "<message>"}`, which the documented
///   schema, a list of issues, does not describe; no catalog key brings one about on these two
///   routes.)
/// - The 507 of a local chat model's download: `local.py` lists it, but the download runs in the
///   background, so a disk that fills shows in `last_error`, never as the answer.
const UNREACHABLE: &[(&str, &str, u16)] = &[
    ("GET", "/v1/llm/providers/{provider_id}/models", 422),
    ("DELETE", "/v1/speech/models/{key}", 422),
    ("DELETE", "/v1/speech/models/{key}/download", 422),
    ("POST", "/v1/llm/local-models/{key}/download", 422),
    ("DELETE", "/v1/llm/local-models/{key}/download", 422),
    ("DELETE", "/v1/llm/local-models/{key}", 422),
    ("POST", "/v1/llm/local-models/{key}/download", 507),
];

const REJECTED_KEY: &str = "The provider rejected the API key (HTTP 401).";

fn committed() -> Value {
    serde_json::from_str(DOCUMENT).expect("the committed document is JSON")
}

/// The committed document without the local-mode paths.
fn committed_without_local_paths() -> Value {
    let mut document = committed();
    let paths = document["paths"].as_object_mut().expect("paths");
    for path in LOCAL_PATHS {
        paths.remove(path);
    }
    document
}

/// Every (method, path template) the document lists.
fn documented_operations(document: &Value) -> BTreeSet<(String, String)> {
    document["paths"]
        .as_object()
        .expect("paths")
        .iter()
        .flat_map(|(path, operations)| {
            operations
                .as_object()
                .expect("operations")
                .keys()
                .map(move |method| (method.to_uppercase(), path.clone()))
        })
        .collect()
}

fn owned(pairs: &[(&str, &str)]) -> BTreeSet<(String, String)> {
    pairs
        .iter()
        .map(|(method, path)| ((*method).to_owned(), (*path).to_owned()))
        .collect()
}

/// `template` with each `{parameter}` filled in.
fn concrete(template: &str) -> String {
    template
        .replace("{provider_id}", "p1")
        .replace("{task}", "corrections")
        .replace("{key}", "some-model")
        .replace("{request_id}", "r1")
}

fn default_app() -> (TestApp, FakeContainer) {
    let fake = fake_container();
    let app = spawn_app(&Settings::defaults(), fake.container.clone());
    (app, fake)
}

/// The phone's api: its speech is `device_support`'s fakes, its database in `folder`.
async fn phone_app(folder: &Path) -> (TestApp, Resources) {
    let settings = http_support::settings_in(folder);
    let overrides = Overrides {
        device_speech: Some(Adapters::default().device_speech()),
        ..Overrides::default()
    };
    let (container, resources) = build_container_with(&settings, overrides)
        .await
        .unwrap_or_else(|error| panic!("the phone's api does not start: {error}"));
    (spawn_app(&settings, container), resources)
}

/// `routes` but the phone's.
fn off_the_phone(routes: &[(&'static str, &'static str)]) -> Vec<(&'static str, &'static str)> {
    routes
        .iter()
        .filter(|route| !PHONE_ROUTES.contains(route))
        .copied()
        .collect()
}

// ---------------------------------------------------------------- the routes

#[test]
fn the_document_is_json_for_this_version() {
    let document = committed();

    assert_eq!(document["openapi"], "3.1.0");
    assert_eq!(document["info"]["version"], env!("CARGO_PKG_VERSION"));
}

/// Every route this build serves with the local routes mounted.
fn all_routes() -> Vec<(&'static str, &'static str)> {
    ROUTES.iter().chain(LOCAL_ROUTES).copied().collect()
}

#[test]
fn every_route_served_is_documented() {
    let documented = documented_operations(&committed());
    let routes = owned(&all_routes());

    assert_eq!(routes.len(), all_routes().len(), "a route listed twice");
    let undocumented: Vec<_> = routes.difference(&documented).collect();
    assert_eq!(undocumented, Vec::<&(String, String)>::new());
}

#[test]
fn not_yet_ported_routes_are_listed() {
    let documented = documented_operations(&committed());

    let missing: BTreeSet<_> = documented
        .difference(&owned(&all_routes()))
        .cloned()
        .collect();

    assert_eq!(missing, owned(NOT_YET_PORTED));
}

#[test]
fn the_local_routes_are_the_operations_of_the_local_paths() {
    // Each operation of a local path is a local route, in `local.py`'s order; no other route is
    // on a local path.
    let local_paths: BTreeSet<&str> = LOCAL_PATHS.into_iter().collect();
    let documented: BTreeSet<(String, String)> = documented_operations(&committed())
        .into_iter()
        .filter(|(_, path)| local_paths.contains(path.as_str()))
        .collect();

    assert_eq!(owned(LOCAL_ROUTES), documented);
    assert_eq!(
        LOCAL_ROUTES,
        [
            ("GET", "/v1/system"),
            ("GET", "/v1/setup"),
            ("POST", "/v1/setup"),
            ("DELETE", "/v1/setup"),
            ("GET", "/v1/llm/local-models"),
            ("POST", "/v1/llm/local-models/{key}/download"),
            ("DELETE", "/v1/llm/local-models/{key}/download"),
            ("DELETE", "/v1/llm/local-models/{key}"),
        ]
    );
    let elsewhere: Vec<_> = ROUTES
        .iter()
        .filter(|(_, path)| local_paths.contains(path))
        .collect();
    assert_eq!(elsewhere, Vec::<&(&str, &str)>::new());
}

/// The routes of `routes` that `app` does not serve: a 404 `{"detail": "Not Found"}` or a 405.
async fn unserved(app: &TestApp, routes: &[(&str, &str)]) -> Vec<String> {
    let mut unserved = Vec::new();
    for (method, template) in routes {
        let body = (*method == "PUT" || *method == "POST").then(|| json!({}));
        // Unrecorded: the speech service refuses `some-model` with a 404 the document does not
        // describe (see the module's notes); the answers are checked below.
        let response = app
            .request_unrecorded(method, &concrete(template), body.as_ref())
            .await;
        let not_found = response.status == 404
            && serde_json::from_slice::<Value>(&response.bytes).ok()
                == Some(json!({"detail": "Not Found"}));
        if not_found || response.status == 405 {
            unserved.push(format!("{method} {template}: {}", response.status));
        }
    }
    unserved
}

#[tokio::test]
async fn every_listed_route_is_served() {
    let (app, _fake) = default_app();

    assert_eq!(
        unserved(&app, &off_the_phone(ROUTES)).await,
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn every_listed_route_is_served_on_the_phone() {
    let folder = tempfile::TempDir::new().expect("a temporary folder");
    let (phone, _resources) = phone_app(folder.path()).await;

    assert_eq!(unserved(&phone, ROUTES).await, Vec::<String>::new());
}

#[tokio::test]
async fn the_phones_routes_are_not_served_elsewhere() {
    let (app, _fake) = default_app();
    let world = LocalWorld::new();
    let local = world.spawn();

    assert_eq!(unserved(&app, PHONE_ROUTES).await.len(), PHONE_ROUTES.len());
    assert_eq!(
        unserved(&local, PHONE_ROUTES).await.len(),
        PHONE_ROUTES.len()
    );
}

#[tokio::test]
async fn every_route_is_served_with_the_local_routes() {
    let world = LocalWorld::new();
    let app = world.spawn();

    assert_eq!(
        unserved(&app, &off_the_phone(&all_routes())).await,
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn local_and_not_yet_ported_routes_are_not_served_elsewhere() {
    let (app, _fake) = default_app();

    let mut served = Vec::new();
    for (method, template) in NOT_YET_PORTED.iter().chain(LOCAL_ROUTES) {
        // Unrecorded: the document describes what these routes answer, not this 404.
        let method = reqwest::Method::from_bytes(method.as_bytes()).expect("a method");
        let request = app
            .client
            .request(method.clone(), app.url(&concrete(template)));
        let response = app.send_unrecorded(request).await;
        if response.status_and_json() != (404, json!({"detail": "Not Found"})) {
            served.push(format!("{method} {template}: {}", response.status));
        }
    }

    assert_eq!(served, Vec::<String>::new());
}

// ---------------------------------------------------------------- the document served

#[test]
fn the_document_follows_the_local_routes() {
    assert_eq!(document(true), committed());
    assert_eq!(document(false), committed_without_local_paths());
    let paths = committed()["paths"].clone();
    for path in LOCAL_PATHS {
        assert!(paths.get(path).is_some(), "{path} is not in the document");
    }
}

#[tokio::test]
async fn the_document_is_served_as_committed() {
    for (local_routes, expected) in [
        (Some(true), committed()),
        (Some(false), committed_without_local_paths()),
        (None, committed_without_local_paths()),
    ] {
        let app = spawn_app_with(
            &Settings::defaults(),
            fake_container().container,
            local_routes,
        );

        let response = app.get("/openapi.json").await;

        assert_eq!(response.status, 200, "{local_routes:?}");
        assert_eq!(
            response.content_type(),
            "application/json",
            "{local_routes:?}"
        );
        assert!(
            response.json() == expected,
            "{local_routes:?}: not the committed document"
        );
    }
}

// ---------------------------------------------------------------- the answers

/// The learner and the providers, succeeding and failing.
async fn learner_and_providers(app: &TestApp) {
    let calls: Vec<(&str, &str, Option<Value>, u16)> = vec![
        ("GET", "/healthz", None, 200),
        ("GET", "/v1/learner", None, 200),
        (
            "PUT",
            "/v1/learner",
            Some(json!({"level": "C1", "explanations": "english"})),
            200,
        ),
        (
            "PUT",
            "/v1/learner",
            Some(json!({"level": "D1", "explanations": "native"})),
            422,
        ),
        ("PUT", "/v1/learner", None, 422),
        ("GET", "/v1/llm/presets", None, 200),
        ("GET", "/v1/llm/settings", None, 200),
        (
            "POST",
            "/v1/llm/models",
            Some(json!({"kind": "openai_compatible", "base_url": "http://x.example/v1"})),
            200,
        ),
        (
            "POST",
            "/v1/llm/models",
            Some(json!({"kind": "openai-ish"})),
            422,
        ),
        (
            "POST",
            "/v1/llm/providers",
            Some(json!({"name": "Cloud", "kind": "ollama_cloud",
                        "base_url": "https://ollama.com", "api_key": KEY})),
            200,
        ),
        (
            "POST",
            "/v1/llm/providers",
            Some(json!({"name": "No key", "kind": "ollama_cloud",
                        "base_url": "https://ollama.com"})),
            422,
        ),
        (
            "POST",
            "/v1/llm/providers",
            Some(json!({"kind": "ollama"})),
            422,
        ),
        (
            "PUT",
            "/v1/llm/providers/p1",
            Some(json!({"name": "Cloud 2", "base_url": "https://ollama.com"})),
            200,
        ),
        (
            "PUT",
            "/v1/llm/providers/nope",
            Some(json!({"name": "Nope", "base_url": "http://nope.example"})),
            404,
        ),
        (
            "PUT",
            "/v1/llm/providers/environment",
            Some(json!({"name": "Mine", "base_url": "http://elsewhere.example"})),
            422,
        ),
        (
            "PUT",
            "/v1/llm/providers/p1",
            Some(json!({"name": "x"})),
            422,
        ),
        ("GET", "/v1/llm/providers/p1/models", None, 200),
        ("GET", "/v1/llm/providers/nope/models", None, 404),
    ];
    run(app, &calls).await;
}

/// The provider calls, failing.
async fn provider_failures(app: &TestApp, fake: &FakeContainer) {
    fake.factory.script(|script| {
        script.error = Some(ProviderError {
            reason: ProviderErrorReason::Auth,
            message: REJECTED_KEY.to_owned(),
        });
    });
    let failing: Vec<(&str, &str, Option<Value>, u16)> = vec![
        ("GET", "/v1/llm/providers/p1/models", None, 502),
        (
            "POST",
            "/v1/llm/models",
            Some(json!({"kind": "openai_compatible", "base_url": "http://x.example/v1"})),
            502,
        ),
        (
            "POST",
            "/v1/llm/test",
            Some(json!({"provider_id": "p1", "model": "m"})),
            200,
        ),
    ];
    run(app, &failing).await;
    fake.factory.script(|script| script.error = None);
}

/// The tasks, the tests, removing and resetting.
async fn tasks_tests_and_removals(app: &TestApp) {
    let calls: Vec<(&str, &str, Option<Value>, u16)> = vec![
        (
            "POST",
            "/v1/llm/test",
            Some(json!({"provider_id": "p1", "model": "m"})),
            200,
        ),
        (
            "POST",
            "/v1/llm/test",
            Some(json!({"provider_id": "nope", "model": "m"})),
            404,
        ),
        (
            "POST",
            "/v1/llm/test",
            Some(json!({"provider_id": "p1"})),
            422,
        ),
        (
            "PUT",
            "/v1/llm/tasks/corrections",
            Some(json!({"provider_id": "p1", "model": "gpt-oss:120b"})),
            200,
        ),
        (
            "PUT",
            "/v1/llm/tasks/corrections",
            Some(json!({"provider_id": "nope", "model": "m"})),
            404,
        ),
        (
            "PUT",
            "/v1/llm/tasks/conversation",
            Some(json!({"same_as_conversation": true})),
            422,
        ),
        (
            "PUT",
            "/v1/llm/tasks/not-a-task",
            Some(json!({"same_as_conversation": true})),
            422,
        ),
        ("DELETE", "/v1/llm/providers/p1", None, 409),
        ("DELETE", "/v1/llm/providers/nope", None, 404),
        ("DELETE", "/v1/llm/providers/environment", None, 422),
        (
            "PUT",
            "/v1/llm/tasks/corrections",
            Some(json!({"same_as_conversation": true})),
            200,
        ),
        ("DELETE", "/v1/llm/providers/p1", None, 200),
        ("DELETE", "/v1/llm/settings", None, 200),
    ];
    run(app, &calls).await;
}

/// The speech routes, succeeding and refusing a body or a query: every answer the document
/// gives them a JSON body for. A download starts and runs until the app is dropped.
async fn speech_answers(app: &TestApp) {
    let defaults = serde_json::to_value(speech_defaults()).expect("the settings as JSON");
    let mut too_short = defaults.clone();
    too_short["max_turn_s"] = json!(10);
    let calls: Vec<(&str, &str, Option<Value>, u16)> = vec![
        ("GET", "/v1/speech/settings", None, 200),
        ("PUT", "/v1/speech/settings", Some(defaults), 200),
        ("PUT", "/v1/speech/settings", Some(too_short), 422),
        ("GET", "/v1/speech/models", None, 200),
        ("GET", "/v1/speech/status", None, 200),
        (
            "GET",
            "/v1/speech/voices?model=speaches-ai/Kokoro-82M-v1.0-ONNX",
            None,
            200,
        ),
        ("GET", "/v1/speech/voices", None, 422),
        (
            "POST",
            "/v1/speech/preview",
            Some(json!({"model": KOKORO, "voice": "af_heart", "speed": 2.0})),
            422,
        ),
        (
            "POST",
            "/v1/speech/models/whisper-tiny-en/download",
            Some(json!({"activate": "maybe"})),
            422,
        ),
        (
            "POST",
            "/v1/speech/models/whisper-tiny-en/download",
            Some(json!({})),
            202,
        ),
    ];
    run(app, &calls).await;
}

/// The local routes, succeeding and refusing: every answer the document gives them a JSON body
/// for, but the unreachable ones. A download is left at the folder's gate until the app is
/// dropped.
async fn local_answers(app: &TestApp, world: &LocalWorld) {
    let api = json!({"chat": "api"});
    let calls: Vec<(&str, &str, Option<Value>, u16)> = vec![
        ("GET", "/v1/system", None, 200),
        ("GET", "/v1/setup", None, 200),
        ("GET", "/v1/llm/local-models", None, 200),
        // The service's 422 (`ProblemDetail`), then the body's (`ValidationProblem`).
        ("POST", "/v1/setup", Some(json!({"chat": "local"})), 422),
        ("POST", "/v1/setup", Some(json!({"chat": "cloud"})), 422),
        ("POST", "/v1/llm/local-models/chat-huge/download", None, 404),
        (
            "DELETE",
            "/v1/llm/local-models/chat-huge/download",
            None,
            404,
        ),
        ("DELETE", "/v1/llm/local-models/chat-huge", None, 404),
    ];
    run(app, &calls).await;
    world.probe.set_free_mb(400);
    let medium = json!({"chat": "local", "tier": "medium"});
    run(app, &[("POST", "/v1/setup", Some(medium), 507)]).await;
    world.probe.set_free_mb(120_000);
    // The conversation runs on the medium tier: in use.
    world.files.add(&[chat(LocalTier::Medium).model_id]);
    world.files.hold();
    let calls: Vec<(&str, &str, Option<Value>, u16)> = vec![
        ("DELETE", "/v1/llm/local-models/chat-medium", None, 409),
        ("POST", "/v1/setup", Some(api.clone()), 202),
    ];
    run(app, &calls).await;
    world.files.at_gate().await;
    let calls: Vec<(&str, &str, Option<Value>, u16)> = vec![
        ("POST", "/v1/setup", Some(api), 409),
        (
            "POST",
            "/v1/llm/local-models/chat-small/download",
            None,
            409,
        ),
        ("DELETE", "/v1/setup", None, 200),
        (
            "POST",
            "/v1/llm/local-models/chat-large/download",
            None,
            202,
        ),
    ];
    run(app, &calls).await;
}

/// `value` as a query value.
fn query(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().expect("a parent")).expect("the folders");
    fs::write(path, text).expect("written");
}

/// `state.json` holding one request that failed too often, `r9`.
fn failed_request_state() -> String {
    dump_state(&NotebookState {
        failed: vec![FailedRequest {
            id: "r9".to_owned(),
            text: "phrasal verbs".to_owned(),
            error: "The server is overloaded.".to_owned(),
        }],
        ..NotebookState::default()
    })
}

/// Whether permissions stop this process (they do not stop root).
#[cfg(unix)]
fn permissions_apply() -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    let probe = tempfile::TempDir::new().expect("a temporary folder");
    let locked = probe.path().join("locked");
    fs::create_dir(&locked).expect("made");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).expect("chmod");
    let applies = fs::read_dir(&locked).is_err();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("chmod");
    applies
}

/// The tree of a learning folder that cannot be read: 422 (not as root). Whether it was reached.
#[cfg(unix)]
async fn unreadable_tree(app: &TestApp, folder: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    if !permissions_apply() {
        return false;
    }
    fs::set_permissions(folder, fs::Permissions::from_mode(0o000)).expect("chmod");
    let response = app.get("/v1/library/tree").await;
    fs::set_permissions(folder, fs::Permissions::from_mode(0o755)).expect("chmod");
    assert_eq!(response.status, 422, "{}", response.text());
    true
}

/// The notebook and library routes, succeeding and refusing: every documented answer, in the
/// fake container's learning folder (created by the first write). Returns the answers not
/// reached here (the unreadable tree's, where permissions do not apply).
#[allow(
    clippy::too_many_lines,
    reason = "one call per documented answer, in the order the folder needs"
)]
async fn notebook_and_library(
    app: &TestApp,
    fake: &FakeContainer,
) -> BTreeSet<(String, String, u16)> {
    let folder = fake.notes_dir.clone();
    let under_a_file = fake.folder.join("a-file").join("notes");
    write(&fake.folder.join("a-file"), "not a folder");
    let calls: Vec<(&str, String, Option<Value>, u16)> = vec![
        ("GET", "/v1/notebook".to_owned(), None, 200),
        (
            "PUT",
            "/v1/notebook".to_owned(),
            Some(json!({"folder": null, "auto_material": false})),
            200,
        ),
        (
            "PUT",
            "/v1/notebook".to_owned(),
            Some(json!({"folder": under_a_file.display().to_string()})),
            422,
        ),
        (
            "PUT",
            "/v1/notebook".to_owned(),
            Some(json!({"folder": format!("/{}", "x".repeat(1024))})),
            422,
        ),
        (
            "GET",
            format!(
                "/v1/notebook/folders?path={}",
                query(&fake.folder.display().to_string())
            ),
            None,
            200,
        ),
        (
            "GET",
            format!(
                "/v1/notebook/folders?path={}",
                query(&fake.folder.join("a-file").display().to_string())
            ),
            None,
            422,
        ),
        (
            "POST",
            "/v1/notebook/requests".to_owned(),
            Some(json!({"text": "phrasal verbs"})),
            202,
        ),
        (
            "POST",
            "/v1/notebook/requests".to_owned(),
            Some(json!({"text": ""})),
            422,
        ),
        ("DELETE", "/v1/notebook/requests/r1".to_owned(), None, 404),
    ];
    run_owned(app, &calls).await;
    write(&folder.join(".tutor/state.json"), &failed_request_state());
    let note = json!({"path": "notes/a.md", "text": "# A\n", "version": null});
    let calls: Vec<(&str, String, Option<Value>, u16)> = vec![
        ("DELETE", "/v1/notebook/requests/r9".to_owned(), None, 200),
        (
            "PUT",
            "/v1/library/file".to_owned(),
            Some(note.clone()),
            200,
        ),
        ("PUT", "/v1/library/file".to_owned(), Some(note), 409),
        (
            "PUT",
            "/v1/library/file".to_owned(),
            Some(json!({"path": "notes/a.txt", "text": "x", "version": null})),
            422,
        ),
        (
            "PUT",
            "/v1/library/file".to_owned(),
            Some(json!({"path": "notes/a.md", "text": "x"})),
            422,
        ),
        (
            "GET",
            "/v1/library/file?path=notes/a.md".to_owned(),
            None,
            200,
        ),
        (
            "GET",
            "/v1/library/file?path=notes/missing.md".to_owned(),
            None,
            404,
        ),
        (
            "GET",
            "/v1/library/file?path=.tutor/state.json".to_owned(),
            None,
            422,
        ),
        ("GET", "/v1/library/file".to_owned(), None, 422),
        (
            "POST",
            "/v1/library/folders".to_owned(),
            Some(json!({"path": "sessions"})),
            201,
        ),
        (
            "POST",
            "/v1/library/folders".to_owned(),
            Some(json!({"path": "sessions"})),
            409,
        ),
        (
            "POST",
            "/v1/library/folders".to_owned(),
            Some(json!({"path": "notes/.git"})),
            422,
        ),
        (
            "PUT",
            "/v1/library/file".to_owned(),
            Some(json!({"path": "notes/c.md", "text": "# C\n", "version": null})),
            200,
        ),
        (
            "POST",
            "/v1/library/move".to_owned(),
            Some(json!({"source": "notes/a.md", "target": "notes/b.md"})),
            200,
        ),
        (
            "POST",
            "/v1/library/move".to_owned(),
            Some(json!({"source": "notes/a.md", "target": "notes/d.md"})),
            404,
        ),
        (
            "POST",
            "/v1/library/move".to_owned(),
            Some(json!({"source": "notes/b.md", "target": "notes/c.md"})),
            409,
        ),
        (
            "POST",
            "/v1/library/move".to_owned(),
            Some(json!({"source": "notes/b.md", "target": "other/b.md"})),
            422,
        ),
        (
            "DELETE",
            "/v1/library/entries?path=notes/b.md".to_owned(),
            None,
            200,
        ),
        (
            "DELETE",
            "/v1/library/entries?path=notes/b.md".to_owned(),
            None,
            404,
        ),
        (
            "DELETE",
            "/v1/library/entries?path=sessions".to_owned(),
            None,
            409,
        ),
        (
            "DELETE",
            "/v1/library/entries?path=.tutor".to_owned(),
            None,
            422,
        ),
        ("DELETE", "/v1/library/entries".to_owned(), None, 422),
        ("GET", "/v1/library/tree".to_owned(), None, 200),
        ("GET", "/v1/library/search?q=note".to_owned(), None, 200),
        ("GET", "/v1/library/search".to_owned(), None, 422),
        ("GET", "/v1/library/dashboard".to_owned(), None, 200),
    ];
    run_owned(app, &calls).await;
    write(&folder.join("exercises/x.md"), "1. x ____\n");
    let calls: Vec<(&str, String, Option<Value>, u16)> = vec![
        (
            "POST",
            "/v1/library/check".to_owned(),
            Some(json!({"path": "exercises/x.md"})),
            202,
        ),
        (
            "POST",
            "/v1/library/check".to_owned(),
            Some(json!({"path": "exercises/missing.md"})),
            404,
        ),
        (
            "POST",
            "/v1/library/check".to_owned(),
            Some(json!({"path": ".tutor/state.json"})),
            422,
        ),
    ];
    run_owned(app, &calls).await;
    // `.tutor/state.json` that is a folder: what reads it cannot.
    fs::remove_file(folder.join(".tutor/state.json")).expect("the state");
    fs::create_dir(folder.join(".tutor/state.json")).expect("a folder in its place");
    let calls: Vec<(&str, String, Option<Value>, u16)> = vec![
        ("GET", "/v1/library/dashboard".to_owned(), None, 422),
        ("DELETE", "/v1/notebook/requests/r9".to_owned(), None, 422),
    ];
    run_owned(app, &calls).await;
    fs::remove_dir(folder.join(".tutor/state.json")).expect("the folder");
    // The learning folder saved under a regular file: what writes to it cannot.
    fake.notebook_settings.set(Some(NotebookSettings {
        folder: Some(under_a_file.display().to_string()),
        auto_material: false,
    }));
    let calls: Vec<(&str, String, Option<Value>, u16)> = vec![
        (
            "POST",
            "/v1/notebook/requests".to_owned(),
            Some(json!({"text": "phrasal verbs"})),
            422,
        ),
        (
            "PUT",
            "/v1/library/file".to_owned(),
            Some(json!({"path": "notes/a.md", "text": "# A\n", "version": null})),
            422,
        ),
        (
            "POST",
            "/v1/library/folders".to_owned(),
            Some(json!({"path": "notes/new"})),
            422,
        ),
    ];
    run_owned(app, &calls).await;
    fake.notebook_settings.set(None);
    let mut not_here = BTreeSet::new();
    #[cfg(unix)]
    let reached = unreadable_tree(app, &folder).await;
    #[cfg(not(unix))]
    let reached = false;
    if !reached {
        not_here.insert(("GET".to_owned(), "/v1/library/tree".to_owned(), 422));
    }
    not_here
}

async fn run_owned(app: &TestApp, calls: &[(&str, String, Option<Value>, u16)]) {
    for (method, url, body, status) in calls {
        let response = app.request(method, url, body.as_ref()).await;
        assert_eq!(
            (*method, url.as_str(), response.status),
            (*method, url.as_str(), *status),
            "{}",
            response.text()
        );
    }
}

/// A call, the status it is answered with, and the body when it is checked.
type Answered = (
    &'static str,
    &'static str,
    Option<Value>,
    u16,
    Option<Value>,
);

/// The plan's learning folder placed under a regular file: each route answers as Python's did
/// (checked by running Python 3.14.10 on Linux, where the system's reason is "Not a directory").
/// Reading finds nothing there; writing is refused with a 422.
#[tokio::test]
#[allow(clippy::too_many_lines, reason = "one call per route")]
async fn a_learning_folder_under_a_regular_file_answers_as_python_did() {
    let (app, fake) = default_app();
    write(&fake.folder.join("a-file"), "not a folder");
    let home = fake.folder.join("home");
    fs::create_dir(&home).expect("the api user's home");
    let under_a_file = fake.folder.join("a-file").join("notes");
    let shown = under_a_file.display().to_string();
    fake.notebook_settings.set(Some(NotebookSettings {
        folder: Some(shown.clone()),
        auto_material: false,
    }));
    let not_written = "The learning folder could not be written: Not a directory.";
    let calls: Vec<Answered> = vec![
        (
            "GET",
            "/v1/library/tree",
            None,
            200,
            Some(json!({"entries": []})),
        ),
        (
            "GET",
            "/v1/library/file?path=notes/a.md",
            None,
            404,
            Some(json!({"detail": "notes/a.md does not exist."})),
        ),
        (
            "PUT",
            "/v1/library/file",
            Some(json!({"path": "notes/a.md", "text": "# A\n", "version": null})),
            422,
            Some(json!({"detail": not_written})),
        ),
        (
            "POST",
            "/v1/library/folders",
            Some(json!({"path": "notes"})),
            422,
            Some(json!({"detail": not_written})),
        ),
        (
            "POST",
            "/v1/library/move",
            Some(json!({"source": "notes/a.md", "target": "notes/b.md"})),
            404,
            Some(json!({"detail": "notes/a.md does not exist."})),
        ),
        (
            "DELETE",
            "/v1/library/entries?path=notes/a.md",
            None,
            404,
            Some(json!({"detail": "notes/a.md does not exist."})),
        ),
        (
            "GET",
            "/v1/library/search?q=note",
            None,
            200,
            Some(json!({"results": []})),
        ),
        ("GET", "/v1/library/dashboard", None, 200, None),
        (
            "POST",
            "/v1/library/check",
            Some(json!({"path": "exercises/x.md"})),
            404,
            Some(json!({"detail": "exercises/x.md does not exist."})),
        ),
        ("GET", "/v1/notebook", None, 200, None),
        (
            "PUT",
            "/v1/notebook",
            Some(json!({"folder": shown, "auto_material": true})),
            422,
            Some(json!({"detail": "The learning folder could not be used: Not a directory."})),
        ),
        (
            "POST",
            "/v1/notebook/requests",
            Some(json!({"text": "phrasal verbs"})),
            422,
            Some(json!({"detail": not_written})),
        ),
        (
            "DELETE",
            "/v1/notebook/requests/r1",
            None,
            404,
            Some(json!({"detail": "No failed request with id r1."})),
        ),
        (
            "GET",
            "/v1/notebook/folders",
            None,
            200,
            Some(json!({
                "path": home.display().to_string(),
                "parent": fake.folder.display().to_string(),
                "folders": [],
            })),
        ),
    ];

    for (method, url, body, status, expected) in calls {
        let response = app.request(method, url, body.as_ref()).await;

        assert_eq!(
            response.status,
            status,
            "{method} {url}: {}",
            response.text()
        );
        if let Some(expected) = expected
            && (cfg!(unix) || status != 422)
        {
            assert_eq!(response.json(), expected, "{method} {url}");
        }
    }
    let view = app.get("/v1/notebook").await.json();
    assert_eq!(
        (view["folder"].clone(), view["folder_source"].clone()),
        (json!(shown), json!("saved"))
    );
    assert!(!fake.folder.join("a-file").is_dir());
}

async fn run(app: &TestApp, calls: &[(&str, &str, Option<Value>, u16)]) {
    for (method, url, body, status) in calls {
        let response = app.request(method, url, body.as_ref()).await;
        assert_eq!(
            (*method, *url, response.status),
            (*method, *url, *status),
            "{}",
            response.text()
        );
    }
}

/// The phone's speed check, and what its recognizer hears in a recording (raw PCM16, 16 kHz).
async fn phone_answers(phone: &TestApp) {
    let checked = phone.post("/v1/speech/check", &json!({})).await;
    assert_eq!(checked.status, 200, "{}", checked.text());
    let request = phone
        .client
        .post(phone.url("/v1/speech/heard"))
        .header("content-type", "application/octet-stream")
        .body(vec![0_u8; 16_000]);
    let heard = phone.send(request).await;
    assert_eq!(heard.status, 200, "{}", heard.text());
}

/// The documented answers of the routes served, the local ones included, `(method, path,
/// status)` → the media types of the answer's body (none for a 204).
fn documented_answers() -> BTreeMap<(String, String, u16), BTreeSet<String>> {
    all_routes()
        .into_iter()
        .flat_map(|(method, path)| {
            OPENAPI["paths"][path][method.to_lowercase()]["responses"]
                .as_object()
                .expect("responses")
                .iter()
                .map(|(status, answer)| {
                    let status = status.parse().expect("a numeric status");
                    let media_types = answer["content"]
                        .as_object()
                        .map(|content| content.keys().cloned().collect())
                        .unwrap_or_default();
                    ((method.to_owned(), path.to_owned(), status), media_types)
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

#[tokio::test]
async fn responses_validate_against_their_schemas() {
    let (app, fake) = default_app();
    let speech = speech_app().await;
    let world = LocalWorld::new();
    let local = world.spawn();
    let folder = tempfile::TempDir::new().expect("a temporary folder");
    let (phone, _resources) = phone_app(folder.path()).await;

    learner_and_providers(&app).await;
    phone_answers(&phone).await;
    provider_failures(&app, &fake).await;
    tasks_tests_and_removals(&app).await;
    speech_answers(&speech.app).await;
    local_answers(&local, &world).await;
    let not_here = notebook_and_library(&app, &fake).await;

    let recorded: Vec<Recorded> = app
        .recorded()
        .into_iter()
        .chain(speech.app.recorded())
        .chain(local.recorded())
        .chain(phone.recorded())
        .collect();
    assert_eq!(contract_violations(&recorded), Vec::<String>::new());
    // Every documented answer of every route served was reached, and checked.
    let reached: BTreeSet<(String, String, u16)> = recorded
        .iter()
        .map(|answer| {
            (
                answer.method.clone(),
                answer.template.clone(),
                answer.status,
            )
        })
        .collect();
    let unreachable: BTreeSet<(String, String, u16)> = UNREACHABLE
        .iter()
        .map(|(method, path, status)| ((*method).to_owned(), (*path).to_owned(), *status))
        .collect();
    // Those with a JSON body; the others are `answers_without_a_json_body_are_as_documented`'s.
    let documented: BTreeSet<(String, String, u16)> = documented_answers()
        .into_iter()
        .filter(|(_, media_types)| media_types.contains("application/json"))
        .map(|(answer, _)| answer)
        .filter(|answer| !unreachable.contains(answer) && !not_here.contains(answer))
        .collect();
    let missed: Vec<_> = documented.difference(&reached).collect();
    assert_eq!(missed, Vec::<&(String, String, u16)>::new());
}

#[tokio::test]
async fn answers_without_a_json_body_are_as_documented() {
    // A 204 has no body; the preview is `audio/wav` (`FastAPI`'s `responses={200: {"content":
    // {"audio/wav": {}}}}`).
    let speech = speech_app().await;
    let world = LocalWorld::new();
    let local = world.spawn();
    let preview = json!({"model": KOKORO, "voice": "af_heart", "speed": 1.0});
    let calls: Vec<(&TestApp, &str, &str, &str, Option<Value>)> = vec![
        (
            &speech.app,
            "DELETE",
            "/v1/speech/models/whisper-tiny-en/download",
            "/v1/speech/models/{key}/download",
            None,
        ),
        (
            &speech.app,
            "DELETE",
            "/v1/speech/models/whisper-small-en",
            "/v1/speech/models/{key}",
            None,
        ),
        (
            &speech.app,
            "POST",
            "/v1/speech/preview",
            "/v1/speech/preview",
            Some(preview),
        ),
        (
            &local,
            "DELETE",
            "/v1/llm/local-models/chat-small/download",
            "/v1/llm/local-models/{key}/download",
            None,
        ),
        (
            &local,
            "DELETE",
            "/v1/llm/local-models/chat-small",
            "/v1/llm/local-models/{key}",
            None,
        ),
    ];

    let mut reached = BTreeSet::new();
    let mut found = Vec::new();
    for (app, method, path, template, body) in calls {
        let reply = app.request(method, path, body.as_ref()).await;
        let answer = (method.to_owned(), template.to_owned(), reply.status);
        let media_types = documented_answers().get(&answer).cloned();
        let documented = match media_types {
            None => false,
            Some(types) if types.is_empty() => reply.bytes.is_empty(),
            Some(types) => {
                !reply.bytes.is_empty()
                    && types.contains(&reply.content_type())
                    && !types.contains("application/json")
            }
        };
        if !documented {
            found.push(format!(
                "{method} {path}: {} {} ({} bytes)",
                reply.status,
                reply.content_type(),
                reply.bytes.len()
            ));
        }
        reached.insert(answer);
    }

    assert_eq!(found, Vec::<String>::new());
    let without_json: BTreeSet<(String, String, u16)> = documented_answers()
        .into_iter()
        .filter(|(_, media_types)| !media_types.contains("application/json"))
        .map(|(answer, _)| answer)
        .collect();
    assert_eq!(without_json, reached);
}

// ---------------------------------------------------------------- request bodies

fn golden_bodies() -> Vec<Value> {
    let golden: Value = serde_json::from_str(GOLDEN).expect("tests/golden/http_app.json is JSON");
    golden["bodies"].as_array().expect("the bodies").clone()
}

fn string<'a>(case: &'a Value, field: &str) -> &'a str {
    case[field]
        .as_str()
        .unwrap_or_else(|| panic!("{field} in {case}"))
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&text[index..index + 2], 16).expect("hex"))
        .collect()
}

/// The bytes of a recorded body.
fn body_of(case: &Value) -> Vec<u8> {
    if let Some(spec) = case.get("body_spec") {
        return built(spec);
    }
    case["body"].as_str().map_or_else(
        || unhex(string(case, "body_hex")),
        |text| text.as_bytes().to_vec(),
    )
}

/// A body too long to keep in the golden, from its spec: `nested` lists, or a number of `digits`
/// digits with its `sign`.
fn built(spec: &Value) -> Vec<u8> {
    let count = |field: &str| {
        usize::try_from(spec[field].as_u64().expect("a count")).expect("a count that fits")
    };
    if spec.get("nested").is_some() {
        let depth = count("nested");
        return format!("{}{}", "[".repeat(depth), "]".repeat(depth)).into_bytes();
    }
    format!("{}{}", string(spec, "sign"), "1".repeat(count("digits"))).into_bytes()
}

/// Sends the recorded body of `case`, with its `Content-Type` (or none).
async fn send_body(app: &TestApp, case: &Value, record: bool) -> Reply {
    let method = reqwest::Method::from_bytes(string(case, "method").as_bytes()).expect("a method");
    let mut request = app
        .client
        .request(method, app.url(string(case, "path")))
        .body(body_of(case));
    if let Some(content_type) = case["content_type"].as_str() {
        request = request.header("content-type", content_type);
    }
    if record {
        app.send(request).await
    } else {
        app.send_unrecorded(request).await
    }
}

/// How `reply` differs from what `FastAPI` answered to `case`.
fn differs(case: &Value, reply: &Reply) -> Option<String> {
    let expected = (case["status"].as_u64(), case.get("json").cloned());
    let actual = (
        Some(u64::from(reply.status)),
        serde_json::from_slice::<Value>(&reply.bytes).ok(),
    );
    let content_type = reply.content_type();
    (actual != expected || content_type != "application/json").then(|| {
        format!(
            "{}: {} {} {:?} (FastAPI: {} {})",
            string(case, "name"),
            reply.status,
            content_type,
            reply.text(),
            case["status"],
            case["json"]
        )
    })
}

/// Replays the golden cases `select` picks; returns how the answers differ.
async fn replay_bodies(select: impl Fn(&Value) -> bool) -> Vec<String> {
    let (app, _fake) = default_app();
    replay_bodies_to(&app, select).await
}

/// Replays the golden cases `select` picks to `app`; returns how the answers differ.
async fn replay_bodies_to(app: &TestApp, select: impl Fn(&Value) -> bool) -> Vec<String> {
    let mut found = Vec::new();
    let mut replayed = 0;
    for case in golden_bodies().iter().filter(|case| select(case)) {
        replayed += 1;
        // A 400 is not in the document: FastAPI's answer to a body it cannot parse at all.
        let reply = send_body(app, case, case["status"] != 400).await;
        found.extend(differs(case, &reply));
    }
    assert!(replayed > 0, "no case selected");
    found
}

fn issue_types(case: &Value) -> Vec<&str> {
    case["json"]["detail"]
        .as_array()
        .map(|issues| {
            issues
                .iter()
                .filter_map(|issue| issue["type"].as_str())
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn broken_json_is_a_422() {
    let found = replay_bodies(|case| issue_types(case) == ["json_invalid"]).await;

    assert_eq!(found, Vec::<String>::new());
}

#[tokio::test]
async fn an_empty_body_is_a_422() {
    let found = replay_bodies(|case| case["body"] == "").await;

    assert_eq!(found, Vec::<String>::new());
}

#[tokio::test]
async fn request_bodies_are_read_as_fastapi_reads_them() {
    // Every recorded body, the JSON that is not an object and the `Content-Type`s included.
    let found = replay_bodies(|case| case.get("body_hex").is_none()).await;

    assert_eq!(found, Vec::<String>::new());
}

/// The stacks of the threads that serve [`child_request_bodies_nested_1000_deep`], smaller than
/// the 2 MiB of the api's own runtime (tokio's default). Windows' debug legs (measured by
/// `llvm-cov`) overflowed 2 MiB reading a provider's body 1000 levels deep where Linux fit in
/// 2 MiB but not in 1: what is read must not take the stack per level. Off Windows, a quarter of
/// a mebibyte (a shallow body takes between 192 and 256 KiB in a debug build on Linux: 1000
/// levels must take next to nothing more); on Windows, whose debug frames are bigger, half the
/// default.
const SMALL_STACK: usize = if cfg!(windows) { 1 << 20 } else { 1 << 18 };

/// Set in a child: its `child_*` test runs.
const CHILD: &str = "VT_CONTRACT_CHILD";

#[test]
fn request_bodies_nested_1000_deep_fit_in_a_small_stack() {
    // In a child process: a stack that overflows aborts the process, and would take every other
    // test of this binary down with it.
    let test = "child_request_bodies_nested_1000_deep";
    let output = std::process::Command::new(std::env::current_exe().expect("the test binary"))
        .args([test, "--exact", "--ignored", "--test-threads=1"])
        .env(CHILD, "1")
        .output()
        .expect("the test binary runs");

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

#[tokio::test]
#[ignore = "run by request_bodies_nested_1000_deep_fit_in_a_small_stack, in a child process"]
async fn child_request_bodies_nested_1000_deep() {
    // Lists 1000 levels deep (a 422: not an object) and 100 000 deep (a 400: the reader gives up
    // 1000 levels down), answered as FastAPI answered them by an app whose threads have a small
    // stack: reading the body, handing it to the validators and dropping it must not take the
    // stack per level.
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    let fake = fake_container();
    let app = serve_on_stacks(
        vt_api::app::router(&Settings::defaults(), fake.container.clone(), None),
        2,
        Some(SMALL_STACK),
    );

    let found = replay_bodies_to(&app, |case| {
        case.get("body_spec")
            .is_some_and(|spec| spec.get("nested").is_some())
    })
    .await;

    assert_eq!(found, Vec::<String>::new());
}

#[tokio::test]
async fn escaped_lone_surrogates_are_refused_as_pydantic_refuses_them() {
    // `json.loads` reads `"\ud800"` as a str holding a lone surrogate. pydantic refuses such a
    // str in every field before its own checks (`string_unicode`), except where a validator runs
    // first (an API key: "special characters"), where the field does not exist
    // (`extra_forbidden`), or where no str is read (a list, a top-level string). A field name
    // holding one is refused at `["body"]`.
    let found = replay_bodies(|case| string(case, "name").contains("lone surrogate escaped")).await;

    assert_eq!(found, Vec::<String>::new());
}

/// Where `json.loads` put an error that comes right after a list or dict closes, inside one, or
/// 1000 levels down: the reader keeps its open lists and dicts on a stack of its own, and must
/// answer at Python's offset. The texts and offsets are Python 3.14's.
const JSON_ERRORS_AROUND_NESTING: [(&str, usize); 25] = [
    ("[[1]x]", 4),
    (r#"{"a": {"b": 1}x}"#, 14),
    ("[[1],]", 4),
    (r#"{"a": {"b": 1},}"#, 14),
    ("[[1]", 4),
    (r#"{"a": [1]"#, 9),
    (r#"[{"a": 1,}]"#, 8),
    (r#"{"a": [[1,]]}"#, 9),
    ("[[], {} x]", 8),
    (r#"[{"a": 1} {"b": 2}]"#, 10),
    (r#"{"a": {"b" 1}}"#, 11),
    (r#"{"a": {1: 2}}"#, 7),
    (r#"{"a": {"b": 1, }}"#, 13),
    ("[[[]]]]", 6),
    (r#"{"a": [}"#, 7),
    (r#"{"a": {"b": }}"#, 12),
    ("[[1] , [2] ,]", 11),
    ("[{}, ]", 3),
    (r#"{"a": [] , }"#, 9),
    ("[[]", 3),
    (r#"{"a": {}"#, 8),
    (r#"[{"a": [1, {"b": [2,]}]}]"#, 19),
    (r#"{"a": {"b": {"c": 1} , "d": [] ,}}"#, 31),
    ("[[] [] ]", 4),
    (r#"{"a": 1, "a": {"b": 1,}}"#, 21),
];

/// Sends `body` as JSON to `PUT /v1/learner`.
async fn put_learner(app: &TestApp, body: String) -> (u16, Value) {
    let request = app
        .client
        .put(app.url("/v1/learner"))
        .header("content-type", "application/json")
        .body(body);
    app.send_unrecorded(request).await.status_and_json()
}

fn json_invalid_at(offset: usize) -> Value {
    json!({"detail": [{
        "loc": ["body", offset],
        "msg": "JSON decode error",
        "type": "json_invalid",
    }]})
}

fn not_an_object() -> Value {
    json!({"detail": [{
        "loc": ["body"],
        "msg": "Input should be a valid dictionary or object to extract fields from",
        "type": "model_attributes_type",
    }]})
}

fn too_deep() -> Value {
    json!({"detail": "There was an error parsing the body"})
}

#[tokio::test]
async fn json_errors_around_nested_lists_and_dicts_are_at_pythons_offset() {
    let (app, _fake) = default_app();
    let deep = [
        (format!("{}1,]{}", "[".repeat(1000), "]".repeat(999)), 1001),
        (format!("{}x", "[".repeat(1000)), 1000),
        (
            format!(
                r#"{}{{"b": 1,}}{}"#,
                r#"{"a": "#.repeat(999),
                "}".repeat(999)
            ),
            6001,
        ),
        (format!("{}[1]x{}", "[".repeat(999), "]".repeat(998)), 1002),
        (format!("{}{}x", "[".repeat(1000), "]".repeat(1000)), 2000),
    ];
    let cases = JSON_ERRORS_AROUND_NESTING
        .iter()
        .map(|&(text, offset)| (text.to_owned(), offset))
        .chain(deep);

    let mut wrong = Vec::new();
    for (text, offset) in cases {
        let answer = put_learner(&app, text.clone()).await;
        if answer != (422, json_invalid_at(offset)) {
            let shown: String = text.chars().take(60).collect();
            wrong.push(format!(
                "{shown:?}: {answer:?}, where Python's offset is {offset}"
            ));
        }
    }

    assert_eq!(wrong, Vec::<String>::new());
}

#[tokio::test]
async fn json_1000_levels_deep_is_read_and_1001_is_not() {
    // 1000 lists or dicts open at once are read (then refused: not an object), whether the
    // innermost is empty or not; one more is too deep (a 400), before any error after it.
    let (app, _fake) = default_app();
    let lists =
        |depth: usize, inner: &str| format!("{}{inner}{}", "[".repeat(depth), "]".repeat(depth));
    // A list around `depth - 1` dicts.
    let dicts = |depth: usize, inner: &str| {
        format!(
            "[{}{inner}{}]",
            r#"{"a": "#.repeat(depth - 2),
            "}".repeat(depth - 2)
        )
    };
    let cases = [
        (lists(1000, ""), (422, not_an_object())),
        (lists(1000, "1"), (422, not_an_object())),
        (dicts(1000, "{}"), (422, not_an_object())),
        (dicts(1000, r#"{"b": 1}"#), (422, not_an_object())),
        (lists(1001, ""), (400, too_deep())),
        (lists(1001, "1"), (400, too_deep())),
        (dicts(1001, "{}"), (400, too_deep())),
        (dicts(1001, r#"{"b": 1}"#), (400, too_deep())),
        (format!("{}x", "[".repeat(1001)), (400, too_deep())),
        (format!("{}1,]", "[".repeat(1001)), (400, too_deep())),
    ];

    for (text, expected) in cases {
        let shown: String = text.chars().take(40).collect();
        assert_eq!(put_learner(&app, text).await, expected, "{shown:?}");
    }
}

#[tokio::test]
async fn a_lone_surrogate_after_nested_values_is_found_where_it_is() {
    // Where a lone surrogate sits is kept as the body is read, past lists and dicts that open and
    // close before it: the field after them is refused for it, the field before them is not.
    let (app, _fake) = default_app();
    let unreadable = json!({
        "loc": ["body", "explanations"],
        "msg": "Input should be a valid string, unable to parse raw data as a unicode string",
        "type": "string_unicode",
    });
    let level = json!({
        "loc": ["body", "level"],
        "msg": "Input should be 'A1', 'A2', 'B1', 'B2', 'C1' or 'C2'",
        "type": "literal_error",
    });
    for body in [
        r#"{"level": [["x"], {"k": ["y"]}], "explanations": "\ud800"}"#,
        r#"{"level": [[], [[["\ud800"]]], {"k": {"\ud800": "\ud800"}}], "explanations": "\ud800"}"#,
        r#"{"explanations": "\ud800", "level": {"k": [1, {"j": "\ud800"}]}}"#,
    ] {
        let answer = put_learner(&app, body.to_owned()).await;
        assert_eq!(
            answer,
            (422, json!({"detail": [level, unreadable]})),
            "{body}"
        );
    }
}

/// Bodies Python read, ruled a 400 here: a lone surrogate encoded raw. `json.loads` decodes with
/// `surrogatepass`, so pydantic saw the surrogate (422 `string_unicode`); no client sends one.
const RULED_UNDECODABLE: [&str; 2] = [
    "a lone surrogate raw in UTF-16LE",
    "a lone surrogate raw in UTF-8",
];

#[tokio::test]
async fn utf16_and_utf32_bodies_are_read_as_json_loads_reads_bytes() {
    // `json.loads` on bytes: the encoding from a byte order mark, else from where the zero bytes
    // are (`json.detect_encoding`), else UTF-8. Recorded from `create_app` (`wide_bodies`).
    let golden: Value = serde_json::from_str(GOLDEN).expect("tests/golden/http_app.json is JSON");
    let (app, _fake) = default_app();
    let unparsable = json!({"detail": "There was an error parsing the body"});

    let mut found = Vec::new();
    for case in golden["wide_bodies"].as_array().expect("the wide bodies") {
        let name = string(case, "name");
        let ruled = RULED_UNDECODABLE.contains(&name);
        let expected = if ruled {
            (400, unparsable.clone())
        } else {
            let status =
                u16::try_from(case["status"].as_u64().expect("a status")).expect("a status");
            (status, case["json"].clone())
        };
        let request = app
            .client
            .put(app.url("/v1/learner"))
            .header("content-type", "application/json")
            .body(unhex(string(case, "body_hex")));
        // A 400 is not in the document.
        let reply = if expected.0 == 400 {
            app.send_unrecorded(request).await
        } else {
            app.send(request).await
        };
        if reply.status_and_json() != expected {
            found.push(format!(
                "{name}: {} {} (expected {expected:?})",
                reply.status,
                reply.text()
            ));
        }
    }

    assert_eq!(found, Vec::<String>::new());
}

#[tokio::test]
async fn bytes_that_are_not_utf8_are_refused_without_a_500() {
    // FastAPI answered 400 `{"detail": "There was an error parsing the body"}` (ruled: kept).
    let (app, _fake) = default_app();

    for case in golden_bodies()
        .iter()
        .filter(|case| case.get("body_hex").is_some())
    {
        let reply = send_body(&app, case, false).await;

        assert_eq!(
            reply.status_and_json(),
            (
                400,
                json!({"detail": "There was an error parsing the body"})
            ),
            "{}",
            string(case, "name")
        );
        assert_eq!(
            reply.content_type(),
            "application/json",
            "{}",
            string(case, "name")
        );
    }
}

/// Bodies a 422 refuses, each carrying [`KEY`] somewhere: in the field refused, in another
/// field, in a field that does not exist, or in JSON that does not parse.
fn bodies_with_the_key() -> Vec<(&'static str, &'static str, Vec<u8>)> {
    let json = |value: Value| serde_json::to_vec(&value).expect("JSON");
    vec![
        (
            "POST",
            "/v1/llm/providers",
            json(
                json!({"kind": "openai", "base_url": "https://api.openai.com/v1",
                        "api_key": KEY}),
            ),
        ),
        (
            "POST",
            "/v1/llm/providers",
            json(json!({"name": "x", "kind": "openai", "base_url": "not a url", "api_key": KEY})),
        ),
        (
            "POST",
            "/v1/llm/providers",
            json(
                json!({"name": "x", "kind": "openai", "base_url": "https://a.example",
                        "api_key": format!("{KEY} {KEY}")}),
            ),
        ),
        (
            "POST",
            "/v1/llm/providers",
            json(json!({"name": KEY, "kind": KEY, "base_url": KEY, "secret": KEY})),
        ),
        (
            "POST",
            "/v1/llm/providers",
            json(
                json!({"name": ["x"], "kind": "openai", "base_url": "https://a.example",
                        "api_key": [KEY]}),
            ),
        ),
        (
            "PUT",
            "/v1/llm/providers/p1",
            json(json!({"base_url": 42, "api_key": KEY})),
        ),
        (
            "POST",
            "/v1/llm/models",
            json(
                json!({"kind": "openai-ish", "base_url": "https://a.example", "api_key": KEY,
                        "provider_id": KEY.repeat(4)}),
            ),
        ),
        ("POST", "/v1/llm/models", json(json!([KEY]))),
        ("POST", "/v1/llm/models", json(json!(KEY))),
        (
            "PUT",
            "/v1/llm/tasks/corrections",
            json(json!({"provider_id": KEY.repeat(4), "model": KEY, "extra": KEY})),
        ),
        (
            "POST",
            "/v1/llm/test",
            json(json!({"provider_id": KEY, "model": [KEY]})),
        ),
        (
            "PUT",
            "/v1/learner",
            json(json!({"level": KEY, "explanations": KEY})),
        ),
        (
            "POST",
            "/v1/llm/providers",
            format!(r#"{{"name": "x", "api_key": "{KEY}""#).into_bytes(),
        ),
        (
            "POST",
            "/v1/llm/providers",
            format!(r#"{{"api_key": "{KEY}" "name": "x"}}"#).into_bytes(),
        ),
    ]
}

#[tokio::test]
async fn a_422_never_echoes_the_body() {
    let (app, _fake) = default_app();

    for (method, path, body) in bodies_with_the_key() {
        let shown = String::from_utf8_lossy(&body).into_owned();
        let method = reqwest::Method::from_bytes(method.as_bytes()).expect("a method");
        let request = app
            .client
            .request(method, app.url(path))
            .header("content-type", "application/json")
            .body(body);

        let reply = app.send(request).await;

        assert_eq!(reply.status, 422, "{shown}: {}", reply.text());
        assert!(!reply.text().contains(KEY), "{shown}: {}", reply.text());
        let issues = reply.json()["detail"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(!issues.is_empty(), "{shown}: {}", reply.text());
        for issue in issues {
            let fields: BTreeSet<&str> = issue
                .as_object()
                .expect("an issue")
                .keys()
                .map(String::as_str)
                .collect();
            assert_eq!(fields, BTreeSet::from(["loc", "msg", "type"]), "{shown}");
        }
    }
}

#[tokio::test]
async fn the_path_literal_extractor_reads_its_parameter() {
    // `vt_api::http::body::PathLiteral`, in an axum route of its own: the parameter's value
    // when it is one of the literal's, else FastAPI's 422 at `["path", <name>]`.
    let app = serve(axum::Router::new().route(
        "/v1/llm/tasks/{task}",
        axum::routing::put(|PathLiteral(task): PathLiteral<LlmTask>| async move {
            task.as_str().to_owned()
        }),
    ));

    let known = app.put("/v1/llm/tasks/notes", &json!({})).await;
    let unknown = app.put("/v1/llm/tasks/nope", &json!({})).await;

    assert_eq!((known.status, known.text()), (200, "notes".to_owned()));
    assert_eq!(
        unknown.status_and_json(),
        (
            422,
            json!({"detail": [{
                "loc": ["path", "task"],
                "msg": "Input should be 'conversation', 'corrections', 'notes' or 'material'",
                "type": "literal_error",
            }]})
        )
    );
}

#[tokio::test]
async fn head_on_the_document_gives_the_length_of_its_body() {
    // FastAPI's document route takes HEAD: no body, the `Content-Length` of the GET's
    // (`document_head` in the golden).
    let golden: Value = serde_json::from_str(GOLDEN).expect("tests/golden/http_app.json is JSON");
    let python = &golden["document_head"];
    assert_eq!(python["head_content_length"], python["get_length"]);
    assert_eq!(python["head_body_length"], 0);
    let (app, _fake) = default_app();

    let head = app.send(app.client.head(app.url("/openapi.json"))).await;
    let whole = app.get("/openapi.json").await;

    assert_eq!(head.status, 200);
    assert_eq!(head.bytes, Vec::<u8>::new());
    assert_eq!(head.content_type(), "application/json");
    assert_eq!(
        head.header("content-length"),
        Some(whole.bytes.len().to_string())
    );
}

// ---------------------------------------------------------------- large bodies

/// Keys in each large body. Reading an object by comparing each key with every earlier one took
/// 26 s for 100 000 keys in a debug build; the Python api answers 0.6 s for them.
const LARGE: usize = 150_000;

/// How long a large body may take, its answer read whole: generous for a debug build on a slow
/// runner, far short of what reading it in quadratic time takes.
const LARGE_BOUND: Duration = Duration::from_secs(15);

fn large_key(index: usize) -> String {
    format!("k{index:06}")
}

/// `body` as JSON to `method path`, answered within `bound`; the answer is not recorded (its
/// size would make the contract check the slow part).
async fn answered_within(
    app: &TestApp,
    method: reqwest::Method,
    path: &str,
    body: String,
    bound: Duration,
) -> Reply {
    let request = app
        .client
        .request(method, app.url(path))
        .header("content-type", "application/json")
        .body(body);
    tokio::time::timeout(bound, app.send_unrecorded(request))
        .await
        .unwrap_or_else(|_| panic!("{path}: no answer within {bound:?}"))
}

/// One `extra_forbidden` per key, in this order.
fn extra_forbidden(keys: impl Iterator<Item = String>) -> Value {
    let issues: Vec<Value> = keys
        .map(|key| {
            json!({"loc": ["body", key], "msg": "Extra inputs are not permitted",
                   "type": "extra_forbidden"})
        })
        .collect();
    json!({"detail": issues})
}

/// A valid provider, then [`LARGE`] extra keys, each holding `value` (JSON text).
fn provider_with_extra_keys(value: &str) -> String {
    let mut body =
        String::from(r#"{"name": "x", "kind": "openai", "base_url": "http://x.example""#);
    for index in 0..LARGE {
        write!(body, r#", "{}": {value}"#, large_key(index)).expect("a String takes any text");
    }
    body.push('}');
    body
}

#[tokio::test]
async fn a_body_of_many_extra_keys_is_answered_in_time() {
    // Python: 422, one `extra_forbidden` per key, in the body's order.
    let (app, _fake) = default_app();

    let reply = answered_within(
        &app,
        reqwest::Method::POST,
        "/v1/llm/providers",
        provider_with_extra_keys("0"),
        LARGE_BOUND,
    )
    .await;

    assert_eq!(reply.status, 422);
    assert!(
        reply.json() == extra_forbidden((0..LARGE).map(large_key)),
        "not one issue per key, in order"
    );
}

#[tokio::test]
async fn a_body_of_many_extra_keys_holding_lone_surrogates_is_answered_in_time() {
    // An unknown field is refused whatever it holds: `extra_forbidden`, not `string_unicode`.
    let (app, _fake) = default_app();

    let reply = answered_within(
        &app,
        reqwest::Method::POST,
        "/v1/llm/providers",
        provider_with_extra_keys(r#""\ud800""#),
        LARGE_BOUND,
    )
    .await;

    assert_eq!(reply.status, 422);
    assert!(
        reply.json() == extra_forbidden((0..LARGE).map(large_key)),
        "not one issue per key, in order"
    );
}

#[tokio::test]
async fn a_repeated_key_keeps_its_first_place_and_its_last_value_in_a_large_body() {
    // Python's dict: a key seen again keeps its first place and takes the last value. Every
    // extra key comes twice, the second time in reverse order: the issues keep the first order.
    // `level` comes first as "D1" and last as "C2": the last value is read, so no issue for it.
    let mut body = String::from(r#"{"level": "D1", "explanations": "english""#);
    for index in 0..LARGE {
        write!(body, r#", "{}": 1"#, large_key(index)).expect("a String takes any text");
    }
    for index in (0..LARGE).rev() {
        write!(body, r#", "{}": 2"#, large_key(index)).expect("a String takes any text");
    }
    body.push_str(r#", "level": "C2"}"#);
    let (app, _fake) = default_app();

    let reply = answered_within(&app, reqwest::Method::PUT, "/v1/learner", body, LARGE_BOUND).await;

    assert_eq!(reply.status, 422);
    assert!(
        reply.json() == extra_forbidden((0..LARGE).map(large_key)),
        "not one issue per key, in first-seen order"
    );
}

#[tokio::test]
async fn a_large_object_inside_a_field_is_read_in_linear_time() {
    // Reading alone, without a large answer: 200 000 keys under `level`, which is no level.
    const KEYS: usize = 200_000;
    let mut body = String::from(r#"{"level": {"#);
    for index in 0..KEYS {
        if index > 0 {
            body.push_str(", ");
        }
        write!(body, r#""{}": 0"#, large_key(index)).expect("a String takes any text");
    }
    body.push_str(r#"}, "explanations": "native"}"#);
    let (app, _fake) = default_app();

    let reply = answered_within(
        &app,
        reqwest::Method::PUT,
        "/v1/learner",
        body,
        Duration::from_secs(5),
    )
    .await;

    assert_eq!(
        reply.status_and_json(),
        (
            422,
            json!({"detail": [{
                "loc": ["body", "level"],
                "msg": "Input should be 'A1', 'A2', 'B1', 'B2', 'C1' or 'C2'",
                "type": "literal_error",
            }]})
        )
    );
}
