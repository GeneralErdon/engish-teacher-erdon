//! `/v1/notebook` end to end, translating `tests/integration/test_notebook_api.py` (spec:
//! "Settings and API", "Material requests and triggers"): the app on a real port over the real
//! notebook service, note-taker, folder adapter and SQL settings store, in a temporary folder
//! whose `notes/` stands for `VT_NOTES_DIR` (not created beforehand). The chat provider is a fake
//! OpenAI-compatible server that answers every call 503, read by the real HTTP adapter (Python
//! faked it at the HTTP transport).
//!
//! The note-taker runs as the api runs it (`NotebookService::start`), wired as `build_container`
//! wires it (`http_support::learning`): one provider gate and one `state.json` lock shared by the
//! service and the worker, and Automatic material read from the settings. `drain()` waits until
//! it has nothing left to do.
//!
//! The folder browser's tests ran on Python's production wiring (`build_container`, with `HOME`
//! and the working folder changed); here the service is wired by hand with the local disk's
//! browser, a given home and a given working folder (Task 20's `build_container_with` is tested
//! in `http_app`).
//!
//! Every JSON answer is checked against the committed `OpenAPI` document when the app is
//! dropped. The answers the document does not describe on purpose (the races' 404 and 409) are
//! sent unrecorded.
//!
//! Python's behaviour pinned here that its tests leave out, checked by running Python 3.14.10:
//! - the exact answers: each 422's `detail` (Linux's system reasons where the system gives one),
//!   and validation problems as `{"loc", "msg", "type"}`, without the input;
//! - `GET /v1/notebook/folders`' `path` as Starlette reads it: `path=` and a bare `path` are
//!   `""`, the api's working folder; the last `path` wins; `%7E` is `~`; a bad `%XX` byte is
//!   U+FFFD;
//! - a settings database that fails is a bare 500 on every route that reads it;
//! - (ruling) `Folder(Exists)` and `Folder(Missing)` reaching a route are 409 and 404, with the
//!   error's text, where Python answered 500.

mod http_support;
mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use http_support::{
    GivenHome, LearningSetup, NATIVE_LANGUAGE, RacingStore, Reply, TestApp, broken_container,
    container_with, learner_environment, learning, local_disk, quiet_speech, spawn_app,
    test_master_key,
};
use serde_json::{Value, json};
use support::{MemoryLearnerRepository, MemorySpeechRepository, sequential_ids};
use tempfile::TempDir;
use vt_api::adapters::chat_factory::HttpChatModelFactory;
use vt_api::adapters::folder_browser::LocalFolderBrowser;
use vt_api::adapters::http_client;
use vt_api::adapters::sql::database::{Database, open_database};
use vt_api::adapters::sql::llm_config::SqlLlmConfigRepository;
use vt_api::adapters::sql::notebook_settings::SqlNotebookSettingsRepository;
use vt_api::config::Settings;
use vt_api::domain::llm::environment_config;
use vt_api::domain::notebook::paths::RelPath;
use vt_api::domain::notebook::state::{FailedRequest, NotebookState, dump_state};
use vt_api::ports::notebook::FolderError;
use vt_api::secret::Secret;
use vt_api::services::learner::LearnerService;
use vt_api::services::llm::{LlmDeps, LlmService};
use vt_api::services::notebook::{NoteTaker, NotebookService, Running};
use vt_api::services::notebook_worker::{MAX_REQUEST_ATTEMPTS, NotebookWorker};
use vt_api::services::provider_gate::ProviderGate;
use vt_contracts::library::FolderListing;
use vt_contracts::llm::ProviderKind;
use vt_contracts::notebook::{FolderSource, NotebookView};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Long enough never to fire on a working note-taker; a broken one fails instead of hanging.
const TIMEOUT: Duration = Duration::from_secs(10);

const RELATIVE: &str = "The folder must be an absolute path.";
const REQUEST: &str = "phrasal verbs exercises";
const FAILED_ID: &str = "r9";
const STATE: &str = ".tutor/state.json";

// ---------------------------------------------------------------- the api

/// The api over the learning folder, with the note-taker running.
struct NotebookApi {
    app: TestApp,
    notebook: Arc<NotebookService>,
    worker: Arc<NotebookWorker>,
    /// `VT_NOTES_DIR`: the folder in use while no other is saved.
    notes_dir: PathBuf,
    /// The environment's chat provider (`<server>/v1`, model "m"), overloaded: every call answers
    /// 503.
    provider: MockServer,
    _running: Running,
    _database: Arc<Database>,
    /// Python's `tmp_path`: the database, `notes/` and whatever a test puts beside them.
    folder: TempDir,
}

impl NotebookApi {
    /// Python's `api` fixture: no folder browser.
    async fn new() -> Self {
        Self::in_folder(TempDir::new().expect("a temporary folder"), |_| {}).await
    }

    /// The api in `folder` (`notes/` is `VT_NOTES_DIR`, the api runs in `folder`, its user's home
    /// is `folder/home`), wired as `change` says.
    async fn in_folder(folder: TempDir, change: impl FnOnce(&mut LearningSetup)) -> Self {
        let url = format!(
            "sqlite:///{}",
            folder.path().join("voice-tutor.db").display()
        );
        let database = open_database(&url, &test_master_key()).expect("a fresh database");
        let provider = MockServer::start().await;
        // `x-should-retry: false`: the adapter sends each call once, as Python's test built its
        // SDK clients (`max_retries=0`); the api's own retry once on a 5xx otherwise.
        Mock::given(any())
            .respond_with(
                ResponseTemplate::new(503)
                    .insert_header("x-should-retry", "false")
                    .set_body_json(json!({"error": {
                        "message": "The server is overloaded.",
                        "type": "server_error",
                    }})),
            )
            .mount(&provider)
            .await;
        let llm = Arc::new(LlmService::new(LlmDeps {
            repository: Arc::new(SqlLlmConfigRepository::new(Arc::clone(&database))),
            chat_models: Arc::new(HttpChatModelFactory::new(http_client::client(false), None)),
            environment: environment_config(
                ProviderKind::OpenaiCompatible,
                &format!("{}/v1", provider.uri()),
                "m",
                Secret::default(),
                None,
            ),
            new_id: sequential_ids(),
            warm_up: None,
        }));
        let learner = Arc::new(LearnerService::new(
            MemoryLearnerRepository::new(),
            learner_environment(),
            NATIVE_LANGUAGE.to_owned(),
        ));
        let gate = Arc::new(ProviderGate::new());
        let notes_dir = folder.path().join("notes");
        let mut setup = LearningSetup {
            notes_dir,
            settings: Arc::new(SqlNotebookSettingsRepository::new(Arc::clone(&database))),
            browser: None,
            homes: Arc::new(GivenHome(Some(folder.path().join("home")))),
            cwd: folder.path().to_path_buf(),
            keep: None,
            folders: local_disk(),
        };
        change(&mut setup);
        let notes_dir = setup.notes_dir.clone();
        let learning = learning(&llm, &learner, &gate, setup);
        let container = container_with(
            llm,
            learner,
            quiet_speech(MemorySpeechRepository::new()),
            gate,
            &learning,
        );
        let app = spawn_app(&Settings::defaults(), Arc::new(container));
        let running = learning.notebook.start().await;
        Self {
            app,
            notebook: learning.notebook,
            worker: learning.worker,
            notes_dir,
            provider,
            _running: running,
            _database: database,
            folder,
        }
    }

    fn tmp(&self) -> &Path {
        self.folder.path()
    }

    async fn drain(&self) {
        tokio::time::timeout(TIMEOUT, self.worker.drain())
            .await
            .unwrap_or_else(|_| panic!("the note-taker is idle within {TIMEOUT:?}"));
    }

    /// How many calls reached the provider.
    async fn provider_calls(&self) -> usize {
        self.provider
            .received_requests()
            .await
            .map_or(0, |requests| requests.len())
    }

    async fn view(&self) -> NotebookView {
        view(&self.app.get("/v1/notebook").await, 200)
    }
}

/// Python's `home` fixture: the api user's home (`<folder>/home`), with folders, a hidden one, and
/// a file.
fn make_home(folder: &Path) -> PathBuf {
    let home = folder.join("home");
    for name in ["Documents", "apuntes", ".config", "Zeta"] {
        fs::create_dir_all(home.join(name)).expect("a folder of the home");
    }
    fs::write(home.join("notes.txt"), "a file, not a folder").expect("a file of the home");
    home
}

/// The api as `build_container` wires it for browsing: the local disk's folder browser, the
/// user's home at `<folder>/home`, `VT_NOTES_DIR` at `notes_dir`, running in `cwd`.
async fn browsing(folder: TempDir, notes_dir: PathBuf, cwd: PathBuf) -> NotebookApi {
    NotebookApi::in_folder(folder, |setup| {
        setup.notes_dir = notes_dir;
        setup.cwd = cwd;
        setup.browser = Some(Arc::new(LocalFolderBrowser));
    })
    .await
}

fn view(reply: &Reply, status: u16) -> NotebookView {
    assert_eq!(reply.status, status, "{}", reply.text());
    reply.parse()
}

fn listing(reply: &Reply) -> FolderListing {
    assert_eq!(reply.status, 200, "{}", reply.text());
    reply.parse()
}

/// The `detail` of a `{"detail": "..."}` answer.
fn problem(reply: &Reply, status: u16) -> String {
    assert_eq!(reply.status, status, "{}", reply.text());
    let body = reply.json();
    let keys: Vec<&String> = body.as_object().expect("an object").keys().collect();
    assert_eq!(keys, ["detail"], "{body}");
    let detail = body["detail"].as_str().expect("a text detail").to_owned();
    assert_ne!(detail, "");
    detail
}

/// A malformed request: 422 with where and why, as a list.
fn validation(reply: &Reply) -> Vec<Value> {
    assert_eq!(reply.status, 422, "{}", reply.text());
    let issues = reply.json()["detail"]
        .as_array()
        .expect("a list of issues")
        .clone();
    assert_ne!(issues.len(), 0);
    issues
}

/// `value` as httpx's `params=` writes it in a query.
fn query(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

#[cfg(unix)]
fn text(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn shown(path: &Path) -> String {
    path.display().to_string()
}

// ---------------------------------------------------------------- permissions

/// `path` with `mode` until dropped, then its mode before (Python's `_mode`).
#[cfg(unix)]
struct Mode {
    path: PathBuf,
    before: u32,
}

#[cfg(unix)]
impl Mode {
    fn set(path: &Path, mode: u32) -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        let before = fs::metadata(path).expect("the entry").permissions().mode();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod");
        Self {
            path: path.to_path_buf(),
            before,
        }
    }
}

#[cfg(unix)]
impl Drop for Mode {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(self.before));
    }
}

/// Whether permissions stop this process (they do not stop root: Python's `_NOT_AS_ROOT`).
#[cfg(unix)]
fn permissions_apply() -> bool {
    let probe = TempDir::new().expect("a temporary folder");
    let locked = probe.path().join("locked");
    fs::create_dir(&locked).expect("made");
    let applies = {
        let _mode = Mode::set(&locked, 0o000);
        fs::read_dir(&locked).is_err()
    };
    if !applies {
        eprintln!("skipped: permissions do not apply to this user (root)");
    }
    applies
}

// ---------------------------------------------------------------- GET /v1/notebook

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_notebook_defaults() {
    let api = NotebookApi::new().await;

    let view = api.view().await;

    assert_eq!(
        view,
        NotebookView {
            folder: shown(&api.notes_dir),
            folder_source: FolderSource::Environment,
            auto_material: false,
            pending_notes: 0,
            pending_requests: 0,
            failed_requests: Vec::new(),
            last_error: None,
            state_rebuilt: false,
        }
    );
}

// ---------------------------------------------------------------- PUT /v1/notebook

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn put_notebook_validates_folder() {
    let api = NotebookApi::new().await;

    let relative = api
        .app
        .put(
            "/v1/notebook",
            &json!({"folder": "relative", "auto_material": true}),
        )
        .await;

    assert_eq!(
        relative.status_and_json(),
        (422, json!({"detail": RELATIVE}))
    );
    // Refused as a whole: the switch was not saved either.
    let unchanged = api.view().await;
    assert_eq!(
        (unchanged.folder_source, unchanged.auto_material),
        (FolderSource::Environment, false)
    );

    let chosen = api.tmp().join("learning"); // not there yet: created
    let saved = view(
        &api.app
            .put(
                "/v1/notebook",
                &json!({"folder": shown(&chosen), "auto_material": true}),
            )
            .await,
        200,
    );

    assert_eq!(
        (
            saved.folder.clone(),
            saved.folder_source,
            saved.auto_material
        ),
        (shown(&chosen), FolderSource::Saved, true)
    );
    assert!(chosen.is_dir());
    assert_eq!(api.view().await, saved);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn put_notebook_without_a_folder_goes_back_to_vt_notes_dir() {
    for folder in [Value::Null, json!(""), json!("   ")] {
        let api = NotebookApi::new().await;
        view(
            &api.app
                .put(
                    "/v1/notebook",
                    &json!({"folder": shown(&api.tmp().join("elsewhere"))}),
                )
                .await,
            200,
        );

        let reset = view(
            &api.app
                .put(
                    "/v1/notebook",
                    &json!({"folder": folder, "auto_material": true}),
                )
                .await,
            200,
        );

        assert_eq!(
            (reset.folder, reset.folder_source, reset.auto_material),
            (shown(&api.notes_dir), FolderSource::Environment, true),
            "{folder}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn put_notebook_refuses_a_folder_that_cannot_be_created() {
    let api = NotebookApi::new().await;
    fs::write(api.tmp().join("a-file"), "not a folder").expect("a file");

    let response = api
        .app
        .put(
            "/v1/notebook",
            &json!({"folder": shown(&api.tmp().join("a-file").join("notes"))}),
        )
        .await;

    let detail = problem(&response, 422);
    assert!(
        detail.starts_with("The learning folder could not be used"),
        "{detail}"
    );
    #[cfg(unix)]
    assert_eq!(
        detail,
        "The learning folder could not be used: Not a directory."
    );
    assert_eq!(api.view().await.folder_source, FolderSource::Environment);
}

/// Review Focus 4's neighbours: `~name` for a user the system does not know (a typo for
/// `~/notes`), or a character no path may hold. The learner still gets a 422 with a reason,
/// never a 500, and nothing is saved.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn put_notebook_answers_422_for_any_folder_it_cannot_use() {
    for (folder, expected) in [
        (
            "~no-such-user-vt/notes",
            "The folder cannot be used: Could not determine home directory.",
        ),
        (
            "/srv/notes\0x",
            if cfg!(windows) {
                RELATIVE
            } else {
                "The learning folder could not be used: mkdir: embedded null character in path."
            },
        ),
    ] {
        let api = NotebookApi::new().await;

        let response = api
            .app
            .put("/v1/notebook", &json!({"folder": folder}))
            .await;

        assert_eq!(problem(&response, 422), expected, "{folder:?}");
        assert_eq!(api.view().await.folder_source, FolderSource::Environment);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn put_notebook_malformed_body_is_a_validation_problem() {
    let api = NotebookApi::new().await;
    let long_folder = format!("/{}", "x".repeat(1024));

    let response = api
        .app
        .put("/v1/notebook", &json!({"folder": long_folder}))
        .await;

    assert_eq!(
        validation(&response),
        [json!({
            "loc": ["body", "folder"],
            "msg": "String should have at most 1024 characters",
            "type": "string_too_long",
        })]
    );
    assert!(!response.text().contains(&long_folder)); // the body is never echoed back
}

// ---------------------------------------------------------------- material requests

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn request_then_dismiss() {
    let api = NotebookApi::new().await;

    let posted = api
        .app
        .post(
            "/v1/notebook/requests",
            &json!({"text": format!("  {REQUEST}  ")}),
        )
        .await;

    assert_eq!(view(&posted, 202).pending_requests, 1);

    // The Material provider keeps failing: the request is tried once for the POST, then again
    // each time requests are taken up (after a later Notes pass, or at start), until it fails.
    api.drain().await;
    for _ in 1..MAX_REQUEST_ATTEMPTS {
        NoteTaker::enqueue_requests(&*api.worker, &api.notes_dir);
        api.drain().await;
    }

    let view_after = api.view().await;
    assert_eq!(view_after.pending_requests, 0);
    let [failed] = view_after.failed_requests.as_slice() else {
        panic!("one failed request: {view_after:?}");
    };
    assert_eq!(failed.text, REQUEST);
    assert!(failed.error.contains("HTTP 503"), "{}", failed.error);
    assert!(view_after.last_error.is_some());
    assert_eq!(
        api.provider_calls().await,
        usize::try_from(MAX_REQUEST_ATTEMPTS).expect("a count")
    );

    let dismissed = view(
        &api.app
            .delete(&format!("/v1/notebook/requests/{}", failed.id))
            .await,
        200,
    );

    assert_eq!(dismissed.failed_requests, Vec::new());
    assert_eq!(api.view().await.failed_requests, Vec::new());

    let again = api
        .app
        .delete(&format!("/v1/notebook/requests/{}", failed.id))
        .await;
    let unknown = api.app.delete("/v1/notebook/requests/nope").await;

    assert_eq!(
        again.status_and_json(),
        (
            404,
            json!({"detail": format!("No failed request with id {}.", failed.id)})
        )
    );
    assert_eq!(
        unknown.status_and_json(),
        (404, json!({"detail": "No failed request with id nope."}))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn request_text_is_validated() {
    let too_short = json!({
        "loc": ["body", "text"],
        "msg": "String should have at least 1 character",
        "type": "string_too_short",
    });
    let too_long = json!({
        "loc": ["body", "text"],
        "msg": "String should have at most 500 characters",
        "type": "string_too_long",
    });
    for (text, issue) in [
        (String::new(), too_short.clone()),
        ("   ".to_owned(), too_short),
        ("x".repeat(501), too_long),
    ] {
        let api = NotebookApi::new().await;

        let response = api
            .app
            .post("/v1/notebook/requests", &json!({"text": text}))
            .await;

        assert_eq!(validation(&response), [issue], "{text:?}");
        assert_eq!(api.view().await.pending_requests, 0);
    }
}

/// Ledger (Task 6 → 9): queueing a request writes `state.json`; a folder that refuses it is the
/// learner's to fix (422 with the reason), never a 500. Nothing is queued.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn request_on_a_folder_whose_tutor_folder_is_a_file_is_422() {
    let api = NotebookApi::new().await;
    fs::create_dir_all(&api.notes_dir).expect("the learning folder");
    fs::write(api.notes_dir.join(".tutor"), "not a folder").expect("a file");

    let response = api
        .app
        .post("/v1/notebook/requests", &json!({"text": REQUEST}))
        .await;

    let detail = problem(&response, 422);
    assert!(detail.contains("could not be written"), "{detail}");
    #[cfg(unix)]
    assert_eq!(
        detail,
        "The learning folder could not be written: File exists."
    );
    api.drain().await;
    assert_eq!(api.provider_calls().await, 0);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn request_on_a_folder_whose_tutor_folder_leads_outside_is_422() {
    let api = NotebookApi::new().await;
    let outside = api.tmp().join("outside");
    fs::create_dir_all(&api.notes_dir).expect("the learning folder");
    fs::create_dir(&outside).expect("a folder outside");
    std::os::unix::fs::symlink(&outside, api.notes_dir.join(".tutor")).expect("a link");

    let response = api
        .app
        .post("/v1/notebook/requests", &json!({"text": REQUEST}))
        .await;

    assert_eq!(
        problem(&response, 422),
        ".tutor/state.json leads outside the learning folder."
    );
    api.drain().await;
    assert_eq!(api.provider_calls().await, 0);
    assert!(!outside.join("state.json").exists());
}

// ---------------------------------------------------------------- dismissing on a broken folder

/// `state.json`, as an earlier run left it: one request that failed too often.
fn with_a_failed_request(state_dir: &Path) -> PathBuf {
    fs::create_dir_all(state_dir).expect("the state's folder");
    let state = state_dir.join("state.json");
    let failed = NotebookState {
        failed: vec![FailedRequest {
            id: FAILED_ID.to_owned(),
            text: REQUEST.to_owned(),
            error: "The server is overloaded.".to_owned(),
        }],
        ..NotebookState::default()
    };
    fs::write(&state, dump_state(&failed)).expect("the state");
    state
}

/// The learning folder became read-only (permissions changed, a read-only mount): the failed
/// request is still listed, and dismissing it answers 422 with the reason instead of a 500.
/// Nothing changes.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dismiss_on_a_folder_that_cannot_be_written_is_422() {
    if !permissions_apply() {
        return;
    }
    let api = NotebookApi::new().await;
    let state = with_a_failed_request(&api.notes_dir.join(".tutor"));
    let before = text(&state);

    let (listed, response) = {
        let _mode = Mode::set(state.parent().expect("the state's folder"), 0o555);
        (
            api.view().await,
            api.app
                .delete(&format!("/v1/notebook/requests/{FAILED_ID}"))
                .await,
        )
    };

    let ids: Vec<&str> = listed
        .failed_requests
        .iter()
        .map(|failed| failed.id.as_str())
        .collect();
    assert_eq!(ids, [FAILED_ID]);
    assert_eq!(
        problem(&response, 422),
        "The learning folder could not be written: Permission denied."
    );
    assert_eq!(text(&state), before);
    let after = api.view().await;
    assert_eq!(after.failed_requests.len(), 1);
    assert_eq!(after.failed_requests[0].id, FAILED_ID);
}

/// `state.json` cannot be read: GET says so in `last_error`, and dismissing answers 422 (whether
/// the id exists cannot be known), not 404 or 500.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dismiss_on_a_folder_that_cannot_be_read_is_422() {
    if !permissions_apply() {
        return;
    }
    let api = NotebookApi::new().await;
    let state = with_a_failed_request(&api.notes_dir.join(".tutor"));

    let (listed, response) = {
        let _mode = Mode::set(&state, 0o000);
        (
            api.view().await,
            api.app
                .delete(&format!("/v1/notebook/requests/{FAILED_ID}"))
                .await,
        )
    };

    assert_eq!(
        listed.last_error,
        Some(format!(
            "The learning folder {} cannot be read (Permission denied).",
            shown(&api.notes_dir)
        ))
    );
    assert_eq!(
        problem(&response, 422),
        "The learning folder could not be read: Permission denied."
    );
}

/// `.tutor/` is a link that leads out of the learning folder (to another folder's bookkeeping):
/// the request is not dismissed there, and the answer is 422 with the reason.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dismiss_through_a_link_out_of_the_folder_is_422() {
    let folder = TempDir::new().expect("a temporary folder");
    // Planted before the api starts, as Python's fixture had started already: the recovery
    // refuses it too.
    let outside = folder.path().join("elsewhere");
    let state = with_a_failed_request(&outside);
    let before = text(&state);
    let notes_dir = folder.path().join("notes");
    fs::create_dir(&notes_dir).expect("the learning folder");
    std::os::unix::fs::symlink(&outside, notes_dir.join(".tutor")).expect("a link");
    let api = NotebookApi::in_folder(folder, |_| {}).await;

    let response = api
        .app
        .delete(&format!("/v1/notebook/requests/{FAILED_ID}"))
        .await;

    assert_eq!(
        response.status_and_json(),
        (
            422,
            json!({"detail": ".tutor/state.json leads outside the learning folder."})
        )
    );
    assert_eq!(text(&state), before);
}

// ---------------------------------------------------------------- GET /v1/notebook/folders
// The folder browser in Settings → Learning (spec: "The folder browser"; plan: Task 4).

fn make_learning_folder(notes_dir: &Path) {
    for name in ["sessions", "Zeta", "alpha", ".tutor"] {
        fs::create_dir_all(notes_dir.join(name)).expect("a folder of the learning folder");
    }
    fs::write(notes_dir.join("progress.md"), "---\ntype: progress\n---\n").expect("progress.md");
}

/// Folder names only (no files, no dot-folders), sorted ignoring case.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folders_start_at_the_folder_in_use() {
    let folder = TempDir::new().expect("a temporary folder");
    let tmp = folder.path().to_path_buf();
    make_home(&tmp);
    let notes_dir = tmp.join("notes");
    make_learning_folder(&notes_dir);
    let api = browsing(folder, notes_dir.clone(), tmp.clone()).await;

    let found = listing(&api.app.get("/v1/notebook/folders").await);

    assert_eq!(
        found,
        FolderListing {
            path: shown(&notes_dir),
            parent: Some(shown(&tmp)),
            folders: vec!["alpha".to_owned(), "sessions".to_owned(), "Zeta".to_owned()],
        }
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folders_start_at_home_while_the_folder_in_use_is_missing() {
    let folder = TempDir::new().expect("a temporary folder");
    let tmp = folder.path().to_path_buf();
    let home = make_home(&tmp);
    // Not created: `VT_NOTES_DIR` before the first conversation.
    let notes_dir = tmp.join("notes");
    let api = browsing(folder, notes_dir.clone(), tmp.clone()).await;

    let found = listing(&api.app.get("/v1/notebook/folders").await);

    assert_eq!(
        found,
        FolderListing {
            path: shown(&home),
            parent: Some(shown(&tmp)),
            folders: vec![
                "apuntes".to_owned(),
                "Documents".to_owned(),
                "Zeta".to_owned()
            ],
        }
    );
    assert!(
        !notes_dir.exists(),
        "browsing never creates the learning folder"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folders_start_at_the_saved_folder() {
    let folder = TempDir::new().expect("a temporary folder");
    let tmp = folder.path().to_path_buf();
    make_home(&tmp);
    let notes_dir = tmp.join("notes");
    make_learning_folder(&notes_dir);
    let saved = tmp.join("saved");
    fs::create_dir_all(saved.join("B1")).expect("a folder");
    let api = browsing(folder, notes_dir, tmp.clone()).await;

    let put = api
        .app
        .put("/v1/notebook", &json!({"folder": shown(&saved)}))
        .await;
    let found = listing(&api.app.get("/v1/notebook/folders").await);

    assert_eq!(put.status, 200, "{}", put.text());
    assert_eq!(
        found,
        FolderListing {
            path: shown(&saved),
            parent: Some(shown(&tmp)),
            folders: vec!["B1".to_owned()],
        }
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folders_of_a_given_folder() {
    let folder = TempDir::new().expect("a temporary folder");
    let tmp = folder.path().to_path_buf();
    let home = make_home(&tmp);
    let notes_dir = tmp.join("notes");
    make_learning_folder(&notes_dir);
    let api = browsing(folder, notes_dir, tmp.clone()).await;

    let found = listing(
        &api.app
            .get(&format!(
                "/v1/notebook/folders?path={}",
                query(&shown(&home))
            ))
            .await,
    );

    assert_eq!(
        found,
        FolderListing {
            path: shown(&home),
            parent: Some(shown(&tmp)),
            folders: vec![
                "apuntes".to_owned(),
                "Documents".to_owned(),
                "Zeta".to_owned()
            ],
        }
    );
    #[cfg(unix)]
    {
        let root = listing(&api.app.get("/v1/notebook/folders?path=%2F").await);
        assert_eq!((root.path.as_str(), root.parent), ("/", None));
    }
}

/// The dialog shows the reason and stays usable; no other folder is listed instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folders_of_something_that_is_not_a_readable_folder_is_422() {
    for (name, reason) in [
        ("notes.txt", "it is not a folder"),
        ("missing", "it does not exist"),
    ] {
        let folder = TempDir::new().expect("a temporary folder");
        let tmp = folder.path().to_path_buf();
        let home = make_home(&tmp);
        let target = home.join(name);
        let api = browsing(folder, tmp.join("notes"), tmp.clone()).await;

        let response = api
            .app
            .get(&format!(
                "/v1/notebook/folders?path={}",
                query(&shown(&target))
            ))
            .await;

        assert_eq!(
            problem(&response, 422),
            format!(
                "{} is not a folder that can be read ({reason}).",
                shown(&target)
            )
        );
    }
}

/// `VT_NOTES_DIR=data/notes` starts where the api runs; the browser still shows (and hands back)
/// an absolute path, the only kind Settings can save.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folders_with_a_relative_vt_notes_dir_are_absolute() {
    let folder = TempDir::new().expect("a temporary folder");
    let tmp = folder.path().to_path_buf();
    make_home(&tmp);
    let cwd = tmp.join("cwd");
    fs::create_dir_all(cwd.join("data/notes/sessions")).expect("the learning folder");
    let api = browsing(folder, PathBuf::from("data/notes"), cwd.clone()).await;

    let found = listing(&api.app.get("/v1/notebook/folders").await);

    assert!(Path::new(&found.path).is_absolute(), "{}", found.path);
    assert_eq!(
        found,
        FolderListing {
            path: shown(&cwd.join("data").join("notes")),
            parent: Some(shown(&cwd.join("data"))),
            folders: vec!["sessions".to_owned()],
        }
    );
}

/// `~` is the home of the user the api runs as: its absolute path comes back, the only kind
/// Settings can save.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folders_of_the_api_users_home() {
    for (given, inside) in [("~", ""), ("~/Documents", "Documents")] {
        let folder = TempDir::new().expect("a temporary folder");
        let tmp = folder.path().to_path_buf();
        let home = make_home(&tmp);
        fs::create_dir(home.join("Documents/B1")).expect("a folder");
        let api = browsing(folder, tmp.join("notes"), tmp.clone()).await;

        let found = listing(
            &api.app
                .get(&format!("/v1/notebook/folders?path={}", query(given)))
                .await,
        );

        let expected = if inside.is_empty() {
            FolderListing {
                path: shown(&home),
                parent: Some(shown(&tmp)),
                folders: vec![
                    "apuntes".to_owned(),
                    "Documents".to_owned(),
                    "Zeta".to_owned(),
                ],
            }
        } else {
            FolderListing {
                path: shown(&home.join(inside)),
                parent: Some(shown(&home)),
                folders: vec!["B1".to_owned()],
            }
        };
        assert_eq!(found, expected, "{given}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folders_of_an_unknown_users_home_is_422() {
    let folder = TempDir::new().expect("a temporary folder");
    let tmp = folder.path().to_path_buf();
    make_home(&tmp);
    let api = browsing(folder, tmp.join("notes"), tmp.clone()).await;

    let response = api
        .app
        .get("/v1/notebook/folders?path=~no-such-user-for-the-tests")
        .await;

    assert_eq!(
        problem(&response, 422),
        "~no-such-user-for-the-tests is not a folder that can be read (Could not determine home \
         directory)."
    );
}

/// An api built without the browser (the `api` fixture's service has none) says so: never a 500,
/// and no folder is listed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folders_without_a_folder_browser_is_422() {
    let api = NotebookApi::new().await;

    let response = api.app.get("/v1/notebook/folders").await;

    let detail = problem(&response, 422);
    assert!(
        detail.contains("Browsing folders is not available"),
        "{detail}"
    );
}

/// The plan's addition: `path=` is given, and empty: `Path("")` is the api's working folder
/// (Python: `Path("").expanduser().absolute()`), not the folder in use.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_empty_path_query_lists_the_working_folder() {
    let folder = TempDir::new().expect("a temporary folder");
    let tmp = folder.path().to_path_buf();
    make_home(&tmp);
    let notes_dir = tmp.join("notes");
    make_learning_folder(&notes_dir);
    let cwd = tmp.join("cwd");
    for name in ["Zeta/inner", "alpha"] {
        fs::create_dir_all(cwd.join(name)).expect("a folder of the working folder");
    }
    let api = browsing(folder, notes_dir, cwd.clone()).await;
    let working = FolderListing {
        path: shown(&cwd),
        parent: Some(shown(&tmp)),
        folders: vec!["alpha".to_owned(), "Zeta".to_owned()],
    };

    for given in ["path=", "path"] {
        let found = listing(&api.app.get(&format!("/v1/notebook/folders?{given}")).await);

        assert_eq!(found, working, "?{given}");
    }
}

/// Starlette's reading, checked against `FastAPI`: the last `path` wins (an empty one too), `%7E`
/// is `~`, a relative path is taken from the working folder, a bad `%XX` byte is U+FFFD.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_folders_path_is_read_as_starlette_reads_it() {
    let folder = TempDir::new().expect("a temporary folder");
    let tmp = folder.path().to_path_buf();
    let home = make_home(&tmp);
    let cwd = tmp.join("cwd");
    for name in ["Zeta/inner", "alpha"] {
        fs::create_dir_all(cwd.join(name)).expect("a folder of the working folder");
    }
    let api = browsing(folder, tmp.join("notes"), cwd.clone()).await;

    let last = listing(&api.app.get("/v1/notebook/folders?path=.&path=").await);
    let empty_first = listing(&api.app.get("/v1/notebook/folders?path=&path=Zeta").await);
    let tilde = listing(&api.app.get("/v1/notebook/folders?path=%7E").await);
    let bad = api.app.get("/v1/notebook/folders?path=%FF").await;

    assert_eq!(last.path, shown(&cwd));
    assert_eq!(
        empty_first,
        FolderListing {
            path: shown(&cwd.join("Zeta")),
            parent: Some(shown(&cwd)),
            folders: vec!["inner".to_owned()],
        }
    );
    assert_eq!(tilde.path, shown(&home));
    assert_eq!(
        problem(&bad, 422),
        format!(
            "{} is not a folder that can be read (it does not exist).",
            shown(&cwd.join("\u{FFFD}"))
        )
    );
}

// ---------------------------------------------------------------- what Python left to a 500

/// A settings database that fails (closed while the api stops) is a bare 500 on every route that
/// reads it, as Python's unhandled exception was.
#[tokio::test]
async fn a_settings_database_that_fails_is_a_bare_500() {
    let app = spawn_app(&Settings::defaults(), broken_container());
    let calls: [(&str, &str, Option<Value>); 5] = [
        ("GET", "/v1/notebook", None),
        (
            "PUT",
            "/v1/notebook",
            Some(json!({"folder": null, "auto_material": true})),
        ),
        (
            "POST",
            "/v1/notebook/requests",
            Some(json!({"text": REQUEST})),
        ),
        ("DELETE", "/v1/notebook/requests/r1", None),
        ("GET", "/v1/notebook/folders", None),
    ];

    for (method, path, body) in calls {
        let response = app.request(method, path, body.as_ref()).await;

        assert_eq!(
            (response.status, response.text()),
            (500, "Internal Server Error".to_owned()),
            "{method} {path}"
        );
    }
}

/// Ruling: another app makes or removes `state.json` in the instant between the service's look
/// and its step. Python let `FolderExistsError` and `FolderMissingError` escape (500); the routes
/// answer 409 and 404 with the error's text.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_state_made_or_removed_in_a_race_is_409_or_404() {
    let cases = [
        (
            Some((STATE, FolderError::Exists(RelPath::new(STATE)))),
            None,
            409,
            ".tutor/state.json already exists.",
        ),
        (
            Some((STATE, FolderError::Missing(RelPath::new(STATE)))),
            None,
            404,
            ".tutor/state.json does not exist.",
        ),
        (
            None,
            Some((STATE, FolderError::Exists(RelPath::new(STATE)))),
            409,
            ".tutor/state.json already exists.",
        ),
        (
            None,
            Some((STATE, FolderError::Missing(RelPath::new(STATE)))),
            404,
            ".tutor/state.json does not exist.",
        ),
    ];
    for (read, write, status, detail) in cases {
        let folder = TempDir::new().expect("a temporary folder");
        with_a_failed_request(&folder.path().join("notes").join(".tutor"));
        let reading = read.is_some();
        let api = NotebookApi::in_folder(folder, |setup| {
            setup.folders = RacingStore::factory(read, write);
        })
        .await;

        // A dismissal reads the state first; a request writes it.
        let response = if reading {
            api.app
                .request_unrecorded(
                    "DELETE",
                    &format!("/v1/notebook/requests/{FAILED_ID}"),
                    None,
                )
                .await
        } else {
            api.app
                .request_unrecorded(
                    "POST",
                    "/v1/notebook/requests",
                    Some(&json!({"text": REQUEST})),
                )
                .await
        };

        assert_eq!(
            response.status_and_json(),
            (status, json!({ "detail": detail })),
            "reading: {reading}"
        );
    }
}

#[test]
fn the_ruling_s_errors_read_as_python_s() {
    assert_eq!(
        FolderError::Exists(RelPath::new(STATE)).to_string(),
        ".tutor/state.json already exists."
    );
    assert_eq!(
        FolderError::Missing(RelPath::new(STATE)).to_string(),
        ".tutor/state.json does not exist."
    );
}

/// The routes answer from the container's notebook: the very service the WebSocket handler is
/// handed (`Container::notebook`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_routes_answer_from_the_container_s_notebook() {
    let api = NotebookApi::new().await;

    let routed = api.view().await;

    assert_eq!(routed, api.notebook.view().await.expect("the view"));
}
