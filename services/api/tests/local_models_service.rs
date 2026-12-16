//! Settings → Language model → Local models, and this computer's hardware report (plan Task 8).
//! The cases of Python's `tests/unit/test_local_models_service.py` and the `test_system_report*`
//! cases of `test_recommend.py`, and what the plan adds.
//!
//! **The local chat models:** the three tiers with their size and state, downloaded and
//! uninstalled one by one through the one models folder.
//! - A download runs in the background, and its bytes show while it runs. The engines are told
//!   once it is in, in a task of their own, so nothing that stops the download leaves the router
//!   stopped halfway through a restart.
//! - Another download running anywhere (the first-run queue, Settings → Voice) refuses a new one
//!   (409). A failure shows in `last_error`; a cancelled download ends silently.
//! - Cancel is the learner's: the partial file goes. It stops only this tier's download, never
//!   another service's. Closing the app keeps the partial file.
//! - Uninstall removes the file and tells the engines. It is refused (409) while a task uses the
//!   model on "This computer", and the list says which tasks do (`in_use_by`).
//!
//! **The hardware report:** the probe's GPUs, memory and the models folder's free disk, the chat
//! model those GPUs recommend, and the engines' state. A disk that cannot be read is an error.
//!
//! Real `LlmService` over in-memory settings; fakes for the folder, the engines and the probe
//! (`local_services_support`).

mod local_services_support;
mod speech_service_support;
mod support;

use std::path::PathBuf;
use std::sync::Arc;

use local_services_support::{
    Events, FakeEngines, FakeFiles, FakeProbe, FlakyLlmStore, KOKORO, SMALL_Q8, assign_local, chat,
    eventually, local_llm, save_api_for_the_conversation, total_bytes, turns, within,
};
use support::capture;
use vt_api::domain::local_models::{LOCAL_CHAT, LocalChatEntry};
use vt_api::domain::speech::SpeechSettingsError;
use vt_api::ports::StorageError;
use vt_api::ports::speech::{DownloadFailure, ModelFiles as _};
use vt_api::services::downloads;
use vt_api::services::llm::LlmService;
use vt_api::services::local_models::{LocalModelsError, LocalModelsService};
use vt_api::services::system::SystemService;
use vt_contracts::llm::LlmTask;
use vt_contracts::local::{
    ChatChoice, ChatRecommendation, EngineName, EngineState, EngineStatus, GpuInfo, LocalChatModel,
    LocalChatModels, LocalTier,
};
use vt_contracts::speech::ModelState;

/// The module the service logs from (Python's logger name).
const LOG_TARGET: &str = "vt_api::services::local_models";

const BUSY: &str = "Another model is downloading: wait for it, or cancel it first.";

fn small() -> &'static LocalChatEntry {
    chat(LocalTier::Small)
}

fn medium() -> &'static LocalChatEntry {
    chat(LocalTier::Medium)
}

fn large() -> &'static LocalChatEntry {
    chat(LocalTier::Large)
}

// ---------------------------------------------------------------- the fixture

struct Fixture {
    events: Events,
    files: Arc<FakeFiles>,
    engines: Arc<FakeEngines>,
    store: Arc<FlakyLlmStore>,
    llm: Arc<LlmService>,
    local_models: Arc<LocalModelsService>,
}

impl Fixture {
    fn new() -> Self {
        let events = Events::default();
        let files = FakeFiles::new(&events);
        let engines = FakeEngines::new(&events);
        let store = FlakyLlmStore::new();
        let llm = local_llm(store.clone());
        let local_models =
            LocalModelsService::new(files.shared(), Arc::clone(&llm), engines.shared());
        Self {
            events,
            files,
            engines,
            store,
            llm,
            local_models,
        }
    }

    async fn view(&self) -> LocalChatModels {
        self.local_models.view().await.expect("the view")
    }

    async fn row(&self, key: &str) -> LocalChatModel {
        row(&self.view().await, key)
    }

    /// Waits until the tier `key` shows as `state`.
    async fn becomes(&self, key: &str, state: ModelState) {
        within(&format!("{key} becoming {state:?}"), async {
            while self.row(key).await.state != state {
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
        })
        .await;
    }

    /// The learner's Cancel of the tier `key`, which is carried out or finds nothing to stop.
    async fn cancel(&self, key: &str) {
        within("the cancel", self.local_models.cancel(key))
            .await
            .expect("a cancel of a known tier");
    }

    /// Starts the download of `entry` and waits until it is held half-way.
    async fn download_held(&self, entry: &LocalChatEntry) {
        self.local_models
            .download(entry.key)
            .await
            .expect("a download started");
        assert_eq!(self.files.at_gate().await, entry.model_id);
    }
}

fn row(view: &LocalChatModels, key: &str) -> LocalChatModel {
    view.models
        .iter()
        .find(|model| model.key == key)
        .unwrap_or_else(|| panic!("no row {key} in {view:?}"))
        .clone()
}

/// The refusal a route answers with: its status and its message for the learner.
fn refusal<T: std::fmt::Debug>(result: Result<T, LocalModelsError>) -> SpeechSettingsError {
    match result {
        Err(LocalModelsError::Refused(refused)) => refused,
        other => panic!("not a refusal: {other:?}"),
    }
}

fn refused(status: u16, message: &str) -> SpeechSettingsError {
    SpeechSettingsError {
        status,
        message: message.to_owned(),
    }
}

// ---------------------------------------------------------------- the list

#[tokio::test]
async fn the_view_lists_the_three_tiers() {
    let fixture = Fixture::new();
    // The voice is not a chat model.
    fixture.files.add(&[SMALL_Q8, KOKORO, large().model_id]);

    let view = fixture.view().await;

    let rows: Vec<_> = view
        .models
        .iter()
        .map(|m| {
            (
                m.key.as_str(),
                m.tier,
                m.label.as_str(),
                m.alias.as_str(),
                m.approx_mb,
            )
        })
        .collect();
    let tiers: Vec<_> = LOCAL_CHAT
        .iter()
        .map(|e| (e.key, e.tier, e.label, e.alias, e.approx_mb))
        .collect();
    assert_eq!(rows, tiers);
    assert_eq!(
        view.models.iter().map(|m| m.state).collect::<Vec<_>>(),
        [
            ModelState::Available,
            ModelState::Available,
            ModelState::Installed
        ]
    );
    assert!(
        view.models
            .iter()
            .all(|m| m.done_bytes.is_none() && m.total_bytes.is_none()),
        "{view:?}"
    );
    assert_eq!(view.last_error, None);
    assert_eq!(fixture.engines.entered(), 0);
}

/// "This computer" serves the conversation on the medium tier until the learner picks another
/// (the environment's model), and the other tasks follow the conversation; corrections can be
/// given their own. The tasks come in `LLM_TASKS` order.
#[tokio::test]
async fn the_view_says_which_tasks_use_each_model() {
    let fixture = Fixture::new();
    assign_local(&fixture.llm, LlmTask::Corrections, LocalTier::Small).await;

    let view = fixture.view().await;

    assert_eq!(row(&view, small().key).in_use_by, [LlmTask::Corrections]);
    assert_eq!(
        row(&view, medium().key).in_use_by,
        [LlmTask::Conversation, LlmTask::Notes, LlmTask::Material]
    );
    assert_eq!(row(&view, large().key).in_use_by, Vec::<LlmTask>::new());
}

/// Only the tasks on "This computer" count: with the conversation on a saved API, the tasks that
/// follow it use no local model, and one given a local model of its own does.
#[tokio::test]
async fn a_task_on_a_saved_provider_uses_no_local_model() {
    let fixture = Fixture::new();
    save_api_for_the_conversation(&fixture.llm).await;
    assign_local(&fixture.llm, LlmTask::Notes, LocalTier::Large).await;

    let view = fixture.view().await;

    assert_eq!(row(&view, small().key).in_use_by, Vec::<LlmTask>::new());
    assert_eq!(row(&view, medium().key).in_use_by, Vec::<LlmTask>::new());
    assert_eq!(row(&view, large().key).in_use_by, [LlmTask::Notes]);
}

#[tokio::test]
async fn the_view_fails_when_the_settings_cannot_be_read() {
    let fixture = Fixture::new();
    fixture.store.fail(true);

    let failed = fixture.local_models.view().await;

    assert!(matches!(failed, Err(StorageError::Closed)), "{failed:?}");
}

// ---------------------------------------------------------------- downloading

/// In the background, with its bytes while it runs; the engines are told once it is in.
#[tokio::test]
async fn a_download_shows_its_bytes_then_tells_the_engines() {
    let fixture = Fixture::new();
    fixture.files.hold();

    let started = fixture
        .local_models
        .download(large().key)
        .await
        .expect("a download started");

    assert_eq!(row(&started, large().key).state, ModelState::Downloading);
    assert_eq!(started.last_error, None);
    assert_eq!(fixture.files.at_gate().await, large().model_id);
    let running = fixture.view().await;
    let total = total_bytes(large().model_id);
    assert_eq!(
        row(&running, large().key),
        LocalChatModel {
            key: large().key.to_owned(),
            tier: LocalTier::Large,
            label: large().label.to_owned(),
            alias: large().alias.to_owned(),
            approx_mb: large().approx_mb,
            state: ModelState::Downloading,
            done_bytes: Some(total / 2),
            total_bytes: Some(total),
            in_use_by: Vec::new(),
        }
    );
    // The other tiers show nothing of it.
    for other in [small(), medium()] {
        let other = row(&running, other.key);
        assert_eq!(
            (other.state, other.done_bytes, other.total_bytes),
            (ModelState::Available, None, None)
        );
    }
    assert_eq!(fixture.engines.entered(), 0);

    fixture.files.release();
    fixture.becomes(large().key, ModelState::Installed).await;

    assert_eq!(
        fixture.events.all(),
        [
            format!("download {}", large().model_id),
            format!("done {}", large().model_id),
            "models_changed".to_owned(),
        ]
    );
    let installed = fixture.row(large().key).await;
    assert_eq!((installed.done_bytes, installed.total_bytes), (None, None));
    assert_eq!(fixture.view().await.last_error, None);
}

#[tokio::test]
async fn download_of_an_unknown_model_is_404() {
    let fixture = Fixture::new();

    let answer = refusal(fixture.local_models.download("chat-huge").await);

    assert_eq!(
        answer,
        refused(404, "There is no local chat model 'chat-huge'.")
    );
    turns().await;
    assert_eq!(fixture.files.downloads(), Vec::<String>::new());
}

/// Settings → Voice is downloading through the same folder.
#[tokio::test]
async fn download_while_another_service_downloads_is_409() {
    let fixture = Fixture::new();
    fixture.files.hold();
    let files = Arc::clone(&fixture.files);
    let other = tokio::spawn(async move { files.download(KOKORO).await });
    assert_eq!(fixture.files.at_gate().await, KOKORO);

    let answer = refusal(fixture.local_models.download(small().key).await);

    assert_eq!(answer, refused(409, BUSY));
    turns().await;
    assert_eq!(fixture.files.downloads(), [KOKORO]);
    assert_eq!(fixture.row(small().key).await.state, ModelState::Available);
    fixture.files.release();
    assert_eq!(within("the other download", other).await.unwrap(), Ok(()));
}

/// The first-run queue holds the folder between two of its downloads, while the engines restart
/// and nothing shows in `progress()`.
#[tokio::test]
async fn download_while_the_first_run_queue_holds_the_folder_is_409() {
    let fixture = Fixture::new();
    let folder = fixture.files.shared();
    downloads::reserve(&folder, "the first-run queue");

    let answer = refusal(fixture.local_models.download(small().key).await);

    assert_eq!(answer, refused(409, BUSY));
    turns().await;
    assert_eq!(fixture.files.downloads(), Vec::<String>::new());

    // Once the queue lets the folder go, the download starts.
    downloads::release(&folder, "the first-run queue");
    fixture
        .local_models
        .download(small().key)
        .await
        .expect("a download started");
    fixture.becomes(small().key, ModelState::Installed).await;
}

#[tokio::test]
async fn a_second_download_while_one_runs_is_409() {
    let fixture = Fixture::new();
    fixture.files.hold();
    fixture.download_held(small()).await;

    let another = refusal(fixture.local_models.download(large().key).await);
    let the_same = refusal(fixture.local_models.download(small().key).await);

    assert_eq!(another, refused(409, BUSY));
    assert_eq!(the_same, refused(409, BUSY));
    assert_eq!(fixture.files.downloads(), [small().model_id]);
    fixture.files.release();
    fixture.becomes(small().key, ModelState::Installed).await;
    assert_eq!(fixture.files.downloads(), [small().model_id]);
}

/// While the engines restart for the model just downloaded, nothing shows in `progress()`, but
/// the download has not ended: another one waits.
#[tokio::test]
async fn a_download_while_the_engines_restart_for_the_last_one_is_409() {
    let fixture = Fixture::new();
    fixture.engines.hold();
    fixture
        .local_models
        .download(small().key)
        .await
        .expect("a download started");
    eventually("the engines being told", || fixture.engines.entered() == 1).await;

    let answer = refusal(fixture.local_models.download(large().key).await);

    assert_eq!(answer, refused(409, BUSY));
    fixture.engines.release();
    eventually("the restart's end", || fixture.engines.completed() == 1).await;
    assert_eq!(fixture.files.downloads(), [small().model_id]);
}

/// The folder refuses a download that does not fit (507) once it knows the size, or the network
/// fails (502), in the background: the list shows why, a warning is logged, the model stays
/// available, and its partial file is kept. Trying again clears the error.
async fn a_failed_download_shows_its_error(error: SpeechSettingsError) {
    let fixture = Fixture::new();
    fixture.files.fail(large().model_id, error.clone());

    let ((), logs) = capture(async {
        fixture
            .local_models
            .download(large().key)
            .await
            .expect("a download started");
        within("the failure showing", async {
            while fixture.view().await.last_error.is_none() {
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
        })
        .await;
    })
    .await;

    let view = fixture.view().await;
    assert_eq!(view.last_error.as_deref(), Some(error.message.as_str()));
    assert_eq!(row(&view, large().key).state, ModelState::Available);
    assert!(fixture.files.has_partial(large().model_id));
    assert_eq!(fixture.files.cancels(), 0);
    assert_eq!(fixture.engines.entered(), 0);
    assert!(
        !logs.warnings_from(LOG_TARGET).is_empty(),
        "a failed download is logged: {:?}",
        logs.lines()
    );

    let again = fixture
        .local_models
        .download(large().key)
        .await
        .expect("a download started");
    assert_eq!(again.last_error, None);
    fixture.becomes(large().key, ModelState::Installed).await;

    let view = fixture.view().await;
    assert_eq!(view.last_error, None);
    assert_eq!(fixture.engines.completed(), 1);
    assert_eq!(
        fixture.files.downloads(),
        [large().model_id, large().model_id]
    );
}

#[tokio::test]
async fn a_download_that_does_not_fit_shows_its_error() {
    a_failed_download_shows_its_error(refused(
        507,
        &format!(
            "Not enough disk space to download {}: it needs 7659 MB and 900 MB are free.",
            large().model_id
        ),
    ))
    .await;
}

#[tokio::test]
async fn a_download_the_network_fails_shows_its_error() {
    a_failed_download_shows_its_error(refused(
        502,
        &format!("Downloading {} failed: Connection reset", large().model_id),
    ))
    .await;
}

// ---------------------------------------------------------------- cancelling

/// The learner's Cancel goes through the folder, so the partial file goes. It ends silently:
/// no error in the list, no warning, and the engines are not told.
#[tokio::test]
async fn cancel_removes_the_partial_file_and_ends_silently() {
    let fixture = Fixture::new();
    fixture.files.hold();

    let ((), logs) = capture(async {
        fixture.download_held(small()).await;
        assert!(fixture.files.has_partial(small().model_id));

        fixture.cancel(small().key).await;

        fixture.becomes(small().key, ModelState::Available).await;
        turns().await;
    })
    .await;

    assert_eq!(fixture.files.cancels(), 1);
    assert!(!fixture.files.has_partial(small().model_id));
    assert_eq!(fixture.files.interrupted(), Vec::<String>::new());
    assert_eq!(fixture.files.downloading(), None);
    let view = fixture.view().await;
    assert_eq!(view.last_error, None);
    assert_eq!(row(&view, small().key).state, ModelState::Available);
    assert_eq!(fixture.engines.entered(), 0);
    assert!(
        logs.warnings_from(LOG_TARGET).is_empty(),
        "{:?}",
        logs.lines()
    );

    // The list stays usable: the download starts again.
    fixture.files.release_all();
    fixture
        .local_models
        .download(small().key)
        .await
        .expect("a download started");
    fixture.becomes(small().key, ModelState::Installed).await;
}

/// Python's 404, which the route documents: there is no such tier, whatever is downloading.
#[tokio::test]
async fn cancel_of_an_unknown_model_is_404() {
    let fixture = Fixture::new();
    let expected = refused(404, "There is no local chat model 'chat-huge'.");

    let idle = refusal(fixture.local_models.cancel("chat-huge").await);

    assert_eq!(idle, expected);

    fixture.files.hold();
    fixture.download_held(small()).await;
    let while_downloading = refusal(fixture.local_models.cancel("chat-huge").await);

    assert_eq!(while_downloading, expected);
    assert_eq!(fixture.files.cancels(), 0);
    assert_eq!(
        fixture.files.downloading().as_deref(),
        Some(small().model_id)
    );
}

#[tokio::test]
async fn cancel_with_nothing_downloading_does_nothing() {
    let fixture = Fixture::new();
    fixture.files.add(&[large().model_id]);

    fixture.cancel(large().key).await;
    fixture.cancel(small().key).await;

    assert_eq!(fixture.files.cancels(), 0);
    assert_eq!(fixture.files.deleted(), Vec::<String>::new());
    assert_eq!(fixture.row(large().key).await.state, ModelState::Installed);
}

/// Cancel names a tier: another tier's download goes on.
#[tokio::test]
async fn cancel_of_another_tier_leaves_the_download_running() {
    let fixture = Fixture::new();
    fixture.files.hold();
    fixture.download_held(large()).await;

    fixture.cancel(small().key).await;

    assert_eq!(fixture.files.cancels(), 0);
    assert_eq!(
        fixture.files.downloading().as_deref(),
        Some(large().model_id)
    );
    assert!(fixture.files.has_partial(large().model_id));
    fixture.files.release();
    fixture.becomes(large().key, ModelState::Installed).await;
}

/// The folder is shared: a cancel here never lands on the download Settings → Voice or the
/// first-run queue runs (closing milestone 2's note).
#[tokio::test]
async fn cancel_never_stops_another_services_download() {
    let fixture = Fixture::new();
    fixture.files.hold();
    let files = Arc::clone(&fixture.files);
    let other = tokio::spawn(async move { files.download(KOKORO).await });
    assert_eq!(fixture.files.at_gate().await, KOKORO);

    for entry in &LOCAL_CHAT {
        fixture.cancel(entry.key).await;
    }

    assert_eq!(fixture.files.cancels(), 0);
    assert_eq!(fixture.files.downloading().as_deref(), Some(KOKORO));
    fixture.files.release();
    assert_eq!(within("the other download", other).await.unwrap(), Ok(()));
}

/// Milestone 2's note: this tier's file is in and the engines restart for it, so its download
/// has not ended yet, while Settings → Voice starts a download of its own. A Cancel of the tier
/// finds another model in the folder's `progress()`, and leaves it alone.
#[tokio::test]
async fn cancel_while_the_engines_restart_never_stops_another_services_download() {
    let fixture = Fixture::new();
    fixture.engines.hold();
    fixture
        .local_models
        .download(small().key)
        .await
        .expect("a download started");
    eventually("the engines being told", || fixture.engines.entered() == 1).await;
    fixture.files.hold();
    let files = Arc::clone(&fixture.files);
    let other = tokio::spawn(async move { files.download(KOKORO).await });
    assert_eq!(fixture.files.at_gate().await, KOKORO);

    fixture.cancel(small().key).await;

    assert_eq!(fixture.files.cancels(), 0);
    assert_eq!(fixture.files.downloading().as_deref(), Some(KOKORO));
    fixture.files.release();
    assert_eq!(within("the other download", other).await.unwrap(), Ok(()));
    fixture.engines.release();
    eventually("the restart's end", || fixture.engines.settled()).await;
    assert_eq!(fixture.engines.interrupted(), 0);
}

/// A download cancelled, or the app closed, while the engines restart for the model that just
/// arrived: the restart runs in a task of its own, so it finishes and the router runs again.
#[tokio::test]
async fn a_download_cancelled_while_the_engines_restart_leaves_the_router_running() {
    let fixture = Fixture::new();
    fixture.engines.hold();
    fixture
        .local_models
        .download(small().key)
        .await
        .expect("a download started");
    eventually("the engines being told", || fixture.engines.entered() == 1).await;
    assert_eq!(fixture.engines.router(), EngineState::Stopped); // mid-restart
    assert!(fixture.files.has(small().model_id));

    // The learner's Cancel finds no download in the folder; then the app closes.
    fixture.cancel(small().key).await;
    let local_models = Arc::clone(&fixture.local_models);
    let closing = tokio::spawn(async move { local_models.close().await });
    turns().await;
    assert_eq!(fixture.engines.interrupted(), 0);
    fixture.engines.release();
    within("the close", closing).await.unwrap();

    eventually("the restart's end", || fixture.engines.settled()).await;
    assert_eq!(fixture.engines.interrupted(), 0);
    assert_eq!(fixture.engines.completed(), 1);
    assert_eq!(fixture.engines.router(), EngineState::Running);
    assert_eq!(fixture.files.cancels(), 0);
    assert!(fixture.files.has(small().model_id));
}

/// Closing the app is not the learner's Cancel: the download stops, and its partial file stays
/// for the next launch to continue.
#[tokio::test]
async fn closing_keeps_the_partial_file() {
    let fixture = Fixture::new();
    fixture.files.hold();
    fixture.download_held(large()).await;

    within("the close", fixture.local_models.close()).await;

    assert_eq!(fixture.files.downloading(), None);
    assert_eq!(fixture.files.interrupted(), [large().model_id]);
    assert_eq!(fixture.files.cancels(), 0);
    assert!(fixture.files.has_partial(large().model_id));
    turns().await;
    assert_eq!(fixture.files.downloads(), [large().model_id]);
    assert_eq!(fixture.engines.entered(), 0);
}

#[tokio::test]
async fn closing_with_nothing_downloading_does_nothing() {
    let fixture = Fixture::new();

    within("the close", fixture.local_models.close()).await;

    assert_eq!(fixture.files.cancels(), 0);
    assert_eq!(fixture.files.interrupted(), Vec::<String>::new());
}

// ---------------------------------------------------------------- uninstalling

/// The file goes, then the engines are told.
#[tokio::test]
async fn uninstall_removes_the_file_then_tells_the_engines() {
    let fixture = Fixture::new();
    fixture.files.add(&[large().model_id, small().model_id]);

    fixture
        .local_models
        .uninstall(large().key)
        .await
        .expect("the model uninstalled");

    assert_eq!(fixture.files.deleted(), [large().model_id]);
    assert_eq!(
        fixture.events.all(),
        [
            format!("delete {}", large().model_id),
            "models_changed".to_owned()
        ]
    );
    assert_eq!(fixture.row(large().key).await.state, ModelState::Available);
    assert_eq!(fixture.row(small().key).await.state, ModelState::Installed);
}

/// The conversation runs on the medium tier, and the other tasks follow it: removing it would
/// leave the learner without a tutor. Once the conversation is on an API, it can go.
#[tokio::test]
async fn uninstall_in_use_is_409() {
    let fixture = Fixture::new();
    fixture.files.add(&[medium().model_id]);

    let answer = refusal(fixture.local_models.uninstall(medium().key).await);

    assert_eq!(
        answer,
        refused(
            409,
            "Gemma 3 4B (medium) is in use by conversation, corrections, notes, material: \
             choose another model for them first."
        )
    );
    assert_eq!(fixture.files.deleted(), Vec::<String>::new());
    assert_eq!(fixture.engines.entered(), 0);
    assert!(fixture.files.has(medium().model_id));

    save_api_for_the_conversation(&fixture.llm).await;
    assert_eq!(
        fixture.row(medium().key).await.in_use_by,
        Vec::<LlmTask>::new()
    );
    fixture
        .local_models
        .uninstall(medium().key)
        .await
        .expect("the model uninstalled");

    assert_eq!(fixture.files.deleted(), [medium().model_id]);
    assert_eq!(fixture.engines.completed(), 1);
}

#[tokio::test]
async fn uninstall_of_a_model_another_task_uses_is_409() {
    let fixture = Fixture::new();
    fixture.files.add(&[small().model_id]);
    assign_local(&fixture.llm, LlmTask::Notes, LocalTier::Small).await;

    let answer = refusal(fixture.local_models.uninstall(small().key).await);

    assert_eq!(
        answer,
        refused(
            409,
            "Gemma 3 1B (small) is in use by notes: choose another model for it first."
        )
    );
    assert_eq!(fixture.files.deleted(), Vec::<String>::new());
    assert_eq!(fixture.engines.entered(), 0);
}

#[tokio::test]
async fn uninstall_of_a_downloading_model_is_409() {
    let fixture = Fixture::new();
    fixture.files.hold();
    fixture.download_held(large()).await;

    let answer = refusal(fixture.local_models.uninstall(large().key).await);

    assert_eq!(
        answer,
        refused(409, "Gemma 3 12B (large) is downloading: cancel it first.")
    );
    assert_eq!(fixture.files.deleted(), Vec::<String>::new());
    assert_eq!(
        fixture.files.downloading().as_deref(),
        Some(large().model_id)
    );
    assert!(fixture.files.has_partial(large().model_id));
    fixture.files.release();
    fixture.becomes(large().key, ModelState::Installed).await;
}

/// A model in use and downloading: the tasks that use it are the first reason given.
#[tokio::test]
async fn uninstall_of_a_downloading_model_in_use_names_its_tasks() {
    let fixture = Fixture::new();
    fixture.files.hold();
    fixture.download_held(medium()).await;

    let answer = refusal(fixture.local_models.uninstall(medium().key).await);

    assert_eq!(answer.status, 409);
    assert!(answer.message.contains("is in use by"), "{answer:?}");
    fixture.files.release();
    fixture.becomes(medium().key, ModelState::Installed).await;
}

#[tokio::test]
async fn uninstall_of_an_unknown_model_is_404() {
    let fixture = Fixture::new();

    let answer = refusal(fixture.local_models.uninstall("chat-huge").await);

    assert_eq!(
        answer,
        refused(404, "There is no local chat model 'chat-huge'.")
    );
    assert_eq!(fixture.files.deleted(), Vec::<String>::new());
    assert_eq!(fixture.engines.entered(), 0);
}

/// The request dropped (the learner closed the window) while the engines restart without the
/// removed model: the restart runs in a task of its own and finishes.
#[tokio::test]
async fn an_uninstall_dropped_while_the_engines_restart_leaves_the_router_running() {
    let fixture = Fixture::new();
    fixture.files.add(&[large().model_id]);
    fixture.engines.hold();
    let local_models = Arc::clone(&fixture.local_models);
    let key = large().key;
    let uninstalling = tokio::spawn(async move { local_models.uninstall(key).await });
    eventually("the engines being told", || fixture.engines.entered() == 1).await;
    assert_eq!(fixture.engines.router(), EngineState::Stopped);

    uninstalling.abort();
    let _ = uninstalling.await;
    turns().await;
    assert_eq!(fixture.engines.interrupted(), 0);
    fixture.engines.release();

    eventually("the restart's end", || fixture.engines.settled()).await;
    assert_eq!(fixture.engines.interrupted(), 0);
    assert_eq!(fixture.engines.completed(), 1);
    assert_eq!(fixture.engines.router(), EngineState::Running);
    assert_eq!(fixture.files.deleted(), [large().model_id]);
}

// ---------------------------------------------------------------- audit: several threads

/// Two downloads asked at the same moment on two threads: one starts, the other is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_downloads_on_two_threads_one_is_refused() {
    for round in 0..50 {
        let fixture = Fixture::new();
        fixture.files.hold();
        let (one, other) = (
            Arc::clone(&fixture.local_models),
            Arc::clone(&fixture.local_models),
        );

        let first = tokio::spawn(async move { one.download(small().key).await });
        let second = tokio::spawn(async move { other.download(large().key).await });
        let outcomes = [
            within("a download's answer", first).await.unwrap(),
            within("a download's answer", second).await.unwrap(),
        ];

        let started = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
        let busy = outcomes
            .iter()
            .filter(|outcome| {
                matches!(outcome, Err(LocalModelsError::Refused(error)) if *error == refused(409, BUSY))
            })
            .count();
        assert_eq!((started, busy), (1, 1), "round {round}: {outcomes:?}");
        fixture.files.at_gate().await;
        fixture.files.release_all();
        eventually("the download's end", || fixture.engines.completed() == 1).await;
        assert_eq!(fixture.files.downloads().len(), 1, "round {round}");
    }
}

/// Downloads, cancels and the app closing, landing together on several threads: no restart of
/// the engines is cut halfway, one model downloads at a time, and nothing is left running.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn downloads_cancels_and_a_close_on_several_threads_leave_nothing_running() {
    for round in 0..60 {
        let fixture = Fixture::new();
        let (one, other, canceller) = (
            Arc::clone(&fixture.local_models),
            Arc::clone(&fixture.local_models),
            Arc::clone(&fixture.local_models),
        );

        let first = tokio::spawn(async move { one.download(small().key).await });
        let second = tokio::spawn(async move { other.download(large().key).await });
        let cancel = tokio::spawn(async move {
            for _ in 0..round % 7 {
                tokio::task::yield_now().await;
            }
            canceller.cancel(small().key).await
        });
        for outcome in [first, second] {
            match within("a download's answer", outcome).await.unwrap() {
                Ok(_) | Err(LocalModelsError::Refused(_)) => {}
                Err(other) => panic!("round {round}: {other:?}"),
            }
        }
        within("the cancel", cancel)
            .await
            .unwrap()
            .expect("a cancel of a known tier");
        within("the close", fixture.local_models.close()).await;

        eventually("the restarts' end", || fixture.engines.settled()).await;
        assert_eq!(fixture.engines.interrupted(), 0, "round {round}");
        assert_eq!(fixture.files.downloading(), None, "round {round}");
        let view = fixture.view().await;
        assert!(
            view.models
                .iter()
                .all(|model| model.state != ModelState::Downloading),
            "round {round}: {view:?}"
        );
        assert_eq!(view.last_error, None, "round {round}");
        // Panics if two models ever downloaded at once.
        fixture.files.downloads();
    }
}

// ---------------------------------------------------------------- the fakes

/// What the tests above rely on from the fake folder: a held download shows half its bytes and
/// is not yet present; one that fails or is dropped keeps its partial file; the learner's Cancel
/// removes it.
#[tokio::test]
async fn the_fake_folder_behaves_as_the_models_folder() {
    let events = Events::default();
    let files = FakeFiles::new(&events);
    files.hold();
    let ids = [small().model_id.to_owned()];

    // Dropped half-way: the partial file is kept.
    let folder = Arc::clone(&files);
    let download = tokio::spawn(async move { folder.download(small().model_id).await });
    assert_eq!(files.at_gate().await, small().model_id);
    let total = total_bytes(small().model_id);
    let (model, progress) = files.progress().expect("a download in progress");
    assert_eq!(model, small().model_id);
    assert_eq!(
        (progress.done_bytes, progress.total_bytes),
        (total / 2, Some(total))
    );
    assert!(files.present(&ids).await.is_empty());
    download.abort();
    let _ = download.await;
    assert_eq!(files.progress(), None);
    assert_eq!(files.interrupted(), [small().model_id]);
    assert!(files.incomplete().await.contains(small().model_id));

    // Cancelled by the learner: the partial file goes.
    let folder = Arc::clone(&files);
    let download = tokio::spawn(async move { folder.download(small().model_id).await });
    assert_eq!(files.at_gate().await, small().model_id);
    within("the cancel", files.cancel()).await;
    assert_eq!(
        within("the download", download).await.unwrap(),
        Err(DownloadFailure::Cancelled)
    );
    assert_eq!(files.cancels(), 1);
    assert!(files.incomplete().await.is_empty());

    // Failed: the partial file is kept, and the next download ends.
    let failure = refused(502, "Hugging Face is unavailable.");
    files.fail(small().model_id, failure.clone());
    files.release_all();
    assert_eq!(
        files.download(small().model_id).await,
        Err(DownloadFailure::Settings(failure))
    );
    assert!(files.incomplete().await.contains(small().model_id));
    assert_eq!(files.download(small().model_id).await, Ok(()));
    assert!(files.incomplete().await.is_empty());
    assert_eq!(files.present(&ids).await.len(), 1);
    assert_eq!(files.downloads().len(), 4);
}

// ---------------------------------------------------------------- the hardware report

fn models_dir() -> PathBuf {
    PathBuf::from("the-data-folder").join("models")
}

fn integrated(free_mb: i64) -> GpuInfo {
    GpuInfo {
        name: "Intel(R) Graphics (LNL)".to_owned(),
        total_mb: 23699,
        free_mb,
        integrated: true,
    }
}

fn system(probe: &Arc<FakeProbe>, engines: &Arc<FakeEngines>) -> SystemService {
    SystemService::new(probe.shared(), engines.shared(), models_dir())
}

/// `GET /v1/system`: the probe's GPUs, memory and the models folder's free disk, the
/// recommendation for those GPUs, and the engines' states.
#[tokio::test]
async fn the_system_report() {
    let lunar_lake = integrated(13000);
    let probe = FakeProbe::with(vec![lunar_lake.clone()], (32768, 21000), 120_000);
    let engines = FakeEngines::new(&Events::default());
    engines.set_recognition(EngineState::Failed, Some("whisper could not start"));

    let report = system(&probe, &engines).report().await.expect("a report");

    assert_eq!(report.gpus, [lunar_lake]);
    assert_eq!(
        (report.ram_total_mb, report.ram_available_mb),
        (32768, 21000)
    );
    assert_eq!(report.disk_free_mb, 120_000);
    assert_eq!(probe.disk_paths(), [models_dir()]);
    assert_eq!(
        report.recommendation,
        ChatRecommendation {
            choice: ChatChoice::Local,
            tier: LocalTier::Medium,
        }
    );
    // The router, then recognition, as the engines say.
    assert_eq!(
        report.engines,
        [
            EngineStatus {
                engine: EngineName::Router,
                state: EngineState::Running,
                message: None,
            },
            EngineStatus {
                engine: EngineName::Recognition,
                state: EngineState::Failed,
                message: Some("whisper could not start".to_owned()),
            },
        ]
    );
}

#[tokio::test]
async fn the_system_report_without_a_gpu_recommends_an_api() {
    let probe = FakeProbe::new();
    let engines = FakeEngines::new(&Events::default());

    let report = system(&probe, &engines).report().await.expect("a report");

    assert_eq!(report.gpus, Vec::<GpuInfo>::new());
    assert_eq!(
        report.recommendation,
        ChatRecommendation {
            choice: ChatChoice::Api,
            tier: LocalTier::Small,
        }
    );
}

/// The engines' status is read for each report: an engine that failed since the last one shows.
#[tokio::test]
async fn the_system_report_reads_the_engines_status_each_time() {
    let probe = FakeProbe::new();
    let engines = FakeEngines::new(&Events::default());
    let system = system(&probe, &engines);

    let before = system.report().await.expect("a report");
    engines.set_recognition(EngineState::Starting, None);
    let after = system.report().await.expect("a report");

    let recognition = |report: &vt_contracts::local::SystemReport| report.engines[1].state;
    assert_eq!(recognition(&before), EngineState::Running);
    assert_eq!(recognition(&after), EngineState::Starting);
}

/// A disk that cannot be read fails the report (a 500, as in Python), with the probe's error.
#[tokio::test]
async fn the_system_report_fails_when_the_disk_cannot_be_read() {
    let probe = FakeProbe::new();
    probe.fail_disk("the models folder is gone");
    let engines = FakeEngines::new(&Events::default());
    let system = system(&probe, &engines);

    let failed = system.report().await;
    let free = system.disk_free_mb().await;

    let error = failed.expect_err("a report without the disk");
    assert_eq!(error.to_string(), "the models folder is gone");
    assert_eq!(
        free.expect_err("no free space").to_string(),
        "the models folder is gone"
    );
}

/// The free space the setup checks: the models folder's.
#[tokio::test]
async fn the_free_disk_space_is_the_models_folders() {
    let probe = FakeProbe::with(Vec::new(), (32768, 20000), 4321);
    let engines = FakeEngines::new(&Events::default());

    let free = system(&probe, &engines).disk_free_mb().await;

    assert_eq!(free.expect("the free space"), 4321);
    assert_eq!(probe.disk_paths(), [models_dir()]);
}
