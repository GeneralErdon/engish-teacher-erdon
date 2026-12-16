//! The first-run setup (plan Task 9). The cases of Python's `tests/unit/test_setup_service.py`,
//! and what the plan adds.
//!
//! The state is derived, never stored:
//! - **voice ready:** the selected whisper.cpp recognition file and Kokoro (its whole
//!   repository) are in the models folder;
//! - **chat ready:** the conversation resolves to "This computer" (the environment provider) and
//!   its model's file is there, or it resolves to a saved provider;
//! - **ready:** both.
//!
//! `start` queues what is missing, one model at a time: the recognition model, Kokoro, then (for
//! "On this computer") the chat tier.
//! - After each download the engines are told, in a task of their own, so a cancel never leaves
//!   the router stopped halfway.
//! - A failed download stops the queue with its error and keeps its partial file for the next
//!   start to resume. Once the tier is in, the conversation runs on it.
//! - `cancel` is the learner's Cancel: the running download stops and its partial file goes.
//!   `close` is the app closing: the partial file is kept.
//! - Every download goes through the one models folder, which the queue holds for its whole run:
//!   a start is refused (409) while any download runs, and (507) before any download when the
//!   missing models do not fit on the disk, with 10 % to spare.
//!
//! Real `LlmService` and `SpeechService` (local mode) over in-memory settings; fakes for the
//! models folder, the engines and the hardware probe (`local_services_support`).

mod local_services_support;
mod speech_service_support;
mod support;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use local_services_support::{
    API_MODEL, BASE_EN, BASE_EN_KEY, BASE_Q8, BASE_Q8_KEY, BASE_Q8_MB, Events, FakeEngines,
    FakeFiles, FakeProbe, FlakyLlmStore, KOKORO, KOKORO_KEY, KOKORO_MB, SMALL_Q8, SMALL_Q8_KEY,
    SMALL_Q8_MB, assign_local, assign_local_model, chat, eventually, local_llm, local_speech,
    save_api_for_the_conversation, task_on, this_computer, total_bytes, turns, within,
};
use speech_service_support::{MemorySpeechRepository, local_defaults, with};
use support::capture;
use vt_api::domain::local_models::LocalChatEntry;
use vt_api::domain::speech::SpeechSettingsError;
use vt_api::ports::speech::ModelFiles as _;
use vt_api::services::downloads;
use vt_api::services::llm::LlmService;
use vt_api::services::local_models::{LocalModelsError, LocalModelsService};
use vt_api::services::setup::{SetupError, SetupService};
use vt_api::services::speech::{SpeechService, SpeechServiceError};
use vt_api::services::system::SystemService;
use vt_contracts::llm::LlmTask;
use vt_contracts::local::{
    ChatChoice, EngineState, LocalTier, SetupChoice, SetupItem, SetupItemState, SetupState,
};

use SetupItemState::{Done, Downloading, Failed, Needed, Waiting};

/// The module the service logs from (Python's logger name).
const LOG_TARGET: &str = "vt_api::services::setup";

const RUNNING_ALREADY: &str = "The first-run downloads are running already.";
const BUSY: &str = "Another model is downloading: wait for it, or cancel it first.";

const AN_API: SetupChoice = SetupChoice {
    chat: ChatChoice::Api,
    tier: None,
};

fn local(tier: LocalTier) -> SetupChoice {
    SetupChoice {
        chat: ChatChoice::Local,
        tier: Some(tier),
    }
}

fn small() -> &'static LocalChatEntry {
    chat(LocalTier::Small)
}

fn medium() -> &'static LocalChatEntry {
    chat(LocalTier::Medium)
}

fn large() -> &'static LocalChatEntry {
    chat(LocalTier::Large)
}

fn models_dir() -> PathBuf {
    PathBuf::from("the-data-folder").join("models")
}

fn no_space(needed_mb: i64, free_mb: i64) -> SpeechSettingsError {
    refused(
        507,
        &format!(
            "Not enough disk space: the models need about {needed_mb} MB and {free_mb} MB are \
             free."
        ),
    )
}

fn refused(status: u16, message: &str) -> SpeechSettingsError {
    SpeechSettingsError {
        status,
        message: message.to_owned(),
    }
}

/// The refusal a route answers with: its status and its message for the learner.
fn refusal(result: Result<SetupState, SetupError>) -> SpeechSettingsError {
    match result {
        Err(SetupError::Refused(refused)) => refused,
        other => panic!("not a refusal: {other:?}"),
    }
}

fn keys(state: &SetupState) -> Vec<&str> {
    state.items.iter().map(|item| item.key.as_str()).collect()
}

fn states(state: &SetupState) -> Vec<(&str, SetupItemState)> {
    state
        .items
        .iter()
        .map(|item| (item.key.as_str(), item.state))
        .collect()
}

fn item<'a>(state: &'a SetupState, key: &str) -> &'a SetupItem {
    state
        .items
        .iter()
        .find(|item| item.key == key)
        .unwrap_or_else(|| panic!("no item {key} in {state:?}"))
}

/// `voice_ready`, `chat_ready` and `ready`.
fn readiness(state: &SetupState) -> (bool, bool, bool) {
    (state.voice_ready, state.chat_ready, state.ready)
}

// ---------------------------------------------------------------- the fixture

struct Fixture {
    events: Events,
    files: Arc<FakeFiles>,
    engines: Arc<FakeEngines>,
    probe: Arc<FakeProbe>,
    store: Arc<FlakyLlmStore>,
    llm: Arc<LlmService>,
    speech_settings: Arc<MemorySpeechRepository>,
    speech: Arc<SpeechService>,
    setup: Arc<SetupService>,
}

impl Fixture {
    /// A fresh models folder, 100 000 MiB free, and the conversation on "This computer" with
    /// the medium tier, as local mode starts.
    fn new() -> Self {
        let events = Events::default();
        let files = FakeFiles::new(&events);
        let engines = FakeEngines::new(&events);
        let probe = FakeProbe::new();
        let store = FlakyLlmStore::new();
        let llm = local_llm(store.clone());
        let speech_settings = MemorySpeechRepository::new();
        let speech = local_speech(&files, Arc::clone(&speech_settings));
        let setup = build(&files, &llm, &speech, &engines, &probe);
        Self {
            events,
            files,
            engines,
            probe,
            store,
            llm,
            speech_settings,
            speech,
            setup,
        }
    }

    /// The service of the next launch, over the same folder and settings.
    fn relaunched(&self) -> Arc<SetupService> {
        build(
            &self.files,
            &self.llm,
            &self.speech,
            &self.engines,
            &self.probe,
        )
    }

    /// The learner chose this recognition model in Settings → Voice.
    fn select_recognition(&self, model_id: &str) {
        self.speech_settings
            .put(Some(with(&local_defaults(), |settings| {
                model_id.clone_into(&mut settings.stt_gpu_model);
            })));
    }

    async fn state(&self) -> SetupState {
        self.setup.state().await.expect("the state")
    }

    async fn start(&self, choice: SetupChoice) -> SetupState {
        self.setup.start(choice).await.expect("the queue started")
    }

    /// The state once the queue no longer runs.
    async fn settled(&self) -> SetupState {
        settled(&self.setup).await
    }

    /// A download runs, or something holds the folder.
    fn busy(&self) -> bool {
        downloads::busy(&self.files.shared())
    }

    async fn conversation(&self) -> (String, String) {
        task_on(&self.llm, LlmTask::Conversation).await
    }
}

fn build(
    files: &Arc<FakeFiles>,
    llm: &Arc<LlmService>,
    speech: &Arc<SpeechService>,
    engines: &Arc<FakeEngines>,
    probe: &Arc<FakeProbe>,
) -> Arc<SetupService> {
    let system = Arc::new(SystemService::new(
        probe.shared(),
        engines.shared(),
        models_dir(),
    ));
    SetupService::new(
        files.shared(),
        Arc::clone(llm),
        Arc::clone(speech),
        engines.shared(),
        system,
    )
}

/// The state once the queue no longer runs. It is read again after the queue has stopped: a
/// state read while the queue ends, on another thread, may hold what was there just before.
async fn settled(setup: &SetupService) -> SetupState {
    within("the queue stopping", async {
        while setup.state().await.expect("the state").running {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        setup.state().await.expect("the state")
    })
    .await
}

/// What the tests below rely on from the fixture: local mode's defaults, read through the real
/// services.
#[tokio::test]
async fn the_fixture_is_local_modes_first_run() {
    let fixture = Fixture::new();

    let speech = fixture.speech.view().await.expect("the speech settings");
    assert_eq!(speech.stt_gpu_model, SMALL_Q8);
    assert_eq!(
        fixture.conversation().await,
        this_computer(LocalTier::Medium)
    );
    assert!(!fixture.busy());

    // A recognition model chosen in Settings → Voice is the one the view names, downloaded
    // or not.
    fixture.select_recognition(BASE_Q8);
    let speech = fixture.speech.view().await.expect("the speech settings");
    assert_eq!(speech.stt_gpu_model, BASE_Q8);

    let provider = save_api_for_the_conversation(&fixture.llm).await;
    assert_eq!(
        fixture.conversation().await,
        (provider, API_MODEL.to_owned())
    );
}

// ---------------------------------------------------------------- the state

/// Nothing downloaded: the voice models are needed. The chat model is not chosen yet, so nothing
/// is listed for it, and the conversation (on "This computer", the medium tier's alias until the
/// learner picks) has no file: not ready.
#[tokio::test]
async fn state_on_a_fresh_folder() {
    let fixture = Fixture::new();

    let state = fixture.state().await;

    assert_eq!(readiness(&state), (false, false, false));
    assert!(!state.running);
    assert_eq!(
        state.items,
        [
            SetupItem {
                key: SMALL_Q8_KEY.to_owned(),
                label: "Whisper small (English, 8-bit)".to_owned(),
                approx_mb: SMALL_Q8_MB,
                state: Needed,
                done_bytes: 0,
                total_bytes: None,
                error: None,
            },
            SetupItem {
                key: KOKORO_KEY.to_owned(),
                label: "Kokoro".to_owned(),
                approx_mb: KOKORO_MB,
                state: Needed,
                done_bytes: 0,
                total_bytes: None,
                error: None,
            },
        ]
    );
    assert_eq!(fixture.engines.entered(), 0);
    assert_eq!(fixture.files.downloads(), Vec::<String>::new());
}

/// A relaunch after the first run: derived from the folder and the settings, so an offline start
/// never goes back to the first-run screen.
async fn state_ready_on_this_computer(tier: Option<LocalTier>) {
    let fixture = Fixture::new();
    let model = chat(tier.unwrap_or(LocalTier::Medium));
    fixture.files.add(&[SMALL_Q8, KOKORO, model.model_id]);
    if let Some(tier) = tier {
        assign_local(&fixture.llm, LlmTask::Conversation, tier).await;
    }

    let state = fixture.state().await;

    assert_eq!(readiness(&state), (true, true, true));
    assert!(!state.running);
    assert_eq!(state.items, []);
}

#[tokio::test]
async fn state_ready_on_the_environments_own_model() {
    state_ready_on_this_computer(None).await;
}

#[tokio::test]
async fn state_ready_on_a_tier_assigned_to_this_computer() {
    state_ready_on_this_computer(Some(LocalTier::Small)).await;
}

#[tokio::test]
async fn state_ready_on_another_tier_assigned_to_this_computer() {
    state_ready_on_this_computer(Some(LocalTier::Large)).await;
}

/// Another tier's file does not count: the one the conversation names must be there.
#[tokio::test]
async fn state_this_computer_without_its_file_is_not_chat_ready() {
    let fixture = Fixture::new();
    fixture.files.add(&[SMALL_Q8, KOKORO, large().model_id]);
    assign_local(&fixture.llm, LlmTask::Conversation, LocalTier::Small).await;

    let state = fixture.state().await;

    assert_eq!(readiness(&state), (true, false, false));
}

/// "This computer" serves only the three tiers: a conversation on any other model name has no
/// file to be ready with.
#[tokio::test]
async fn state_this_computer_on_a_model_that_is_no_tier_is_not_chat_ready() {
    let fixture = Fixture::new();
    fixture.files.add(&[
        SMALL_Q8,
        KOKORO,
        small().model_id,
        medium().model_id,
        large().model_id,
    ]);
    assign_local_model(&fixture.llm, LlmTask::Conversation, "gemma-3-27b-it").await;

    let state = fixture.state().await;

    assert_eq!(readiness(&state), (true, false, false));
}

#[tokio::test]
async fn state_a_saved_api_provider_is_chat_ready_without_any_chat_file() {
    let fixture = Fixture::new();
    save_api_for_the_conversation(&fixture.llm).await;

    let before_voice = fixture.state().await;
    fixture.files.add(&[SMALL_Q8, KOKORO]);
    let after_voice = fixture.state().await;

    assert_eq!(readiness(&before_voice), (false, true, false));
    assert_eq!(readiness(&after_voice), (true, true, true));
}

#[tokio::test]
async fn state_voice_needs_both_models() {
    let cases: [(&[&str], bool, &[&str]); 3] = [
        (&[SMALL_Q8], false, &[KOKORO_KEY]),
        (&[KOKORO], false, &[SMALL_Q8_KEY]),
        (&[SMALL_Q8, KOKORO], true, &[]),
    ];
    for (present, voice_ready, needed) in cases {
        let fixture = Fixture::new();
        fixture.files.add(present);

        let state = fixture.state().await;

        assert_eq!(state.voice_ready, voice_ready, "with {present:?}");
        assert_eq!(
            states(&state),
            needed.iter().map(|key| (*key, Needed)).collect::<Vec<_>>(),
            "with {present:?}"
        );
    }
}

/// The learner chose base.en q8 in Settings → Voice: its file and Kokoro make the voice ready,
/// without the default's; and it is the one listed while it is missing.
#[tokio::test]
async fn state_voice_follows_the_selected_recognition_model() {
    let fixture = Fixture::new();
    fixture.select_recognition(BASE_Q8);

    let missing = fixture.state().await;
    fixture.files.add(&[BASE_Q8, KOKORO]);
    let there = fixture.state().await;

    assert!(!missing.voice_ready);
    assert_eq!(
        states(&missing),
        [(BASE_Q8_KEY, Needed), (KOKORO_KEY, Needed)]
    );
    assert_eq!(item(&missing, BASE_Q8_KEY).approx_mb, BASE_Q8_MB);
    assert_eq!(
        item(&missing, BASE_Q8_KEY).label,
        "Whisper base (English, q8)"
    );
    assert!(there.voice_ready);
    assert_eq!(there.items, []);
}

/// The default's file alone does not make the voice ready once another model is selected.
#[tokio::test]
async fn state_voice_is_not_ready_with_another_recognition_model_than_the_selected() {
    let fixture = Fixture::new();
    fixture.select_recognition(BASE_Q8);
    fixture.files.add(&[SMALL_Q8, KOKORO]);

    let state = fixture.state().await;

    assert!(!state.voice_ready);
    assert_eq!(states(&state), [(BASE_Q8_KEY, Needed)]);
}

#[tokio::test]
async fn state_fails_when_the_settings_cannot_be_read() {
    let llm_down = Fixture::new();
    llm_down.store.fail(true);
    let speech_down = Fixture::new();
    speech_down.speech_settings.fail_loads(true);

    for fixture in [&llm_down, &speech_down] {
        let failed = fixture.setup.state().await;

        assert!(matches!(failed, Err(SetupError::Storage(_))), "{failed:?}");
    }
}

// ---------------------------------------------------------------- starting

#[tokio::test]
async fn start_local() {
    let fixture = Fixture::new();
    fixture.files.hold();
    let queue = [SMALL_Q8_KEY, KOKORO_KEY, small().key];

    let started = fixture.start(local(LocalTier::Small)).await;

    assert!(started.running);
    assert_eq!(readiness(&started), (false, false, false));
    assert_eq!(states(&started), queue.map(|key| (key, Waiting)));
    assert_eq!(
        started
            .items
            .iter()
            .map(|item| (item.approx_mb, item.done_bytes, item.total_bytes))
            .collect::<Vec<_>>(),
        [
            (SMALL_Q8_MB, 0, None),
            (KOKORO_MB, 0, None),
            (small().approx_mb, 0, None)
        ]
    );
    assert_eq!(item(&started, small().key).label, small().label);
    assert!(fixture.busy());

    for (index, model_id) in [SMALL_Q8, KOKORO, small().model_id].into_iter().enumerate() {
        assert_eq!(fixture.files.at_gate().await, model_id);
        let state = fixture.state().await;
        assert!(state.running);
        let expected: Vec<_> = queue
            .iter()
            .enumerate()
            .map(|(i, key)| {
                let state = match i.cmp(&index) {
                    std::cmp::Ordering::Less => Done,
                    std::cmp::Ordering::Equal => Downloading,
                    std::cmp::Ordering::Greater => Waiting,
                };
                (*key, state)
            })
            .collect();
        assert_eq!(states(&state), expected);
        // Only the model downloading shows bytes.
        let total = total_bytes(model_id);
        let bytes: Vec<_> = state
            .items
            .iter()
            .map(|item| (item.done_bytes, item.total_bytes))
            .collect();
        let expected: Vec<_> = (0..queue.len())
            .map(|i| {
                if i == index {
                    (total / 2, Some(total))
                } else {
                    (0, None)
                }
            })
            .collect();
        assert_eq!(bytes, expected);
        // The conversation moves to the tier only once its file is in.
        assert_eq!(
            fixture.conversation().await,
            this_computer(LocalTier::Medium)
        );
        fixture.files.release();
    }

    let state = fixture.settled().await;

    assert_eq!(states(&state), queue.map(|key| (key, Done)));
    assert!(state.items.iter().all(|item| item.error.is_none()));
    assert_eq!(readiness(&state), (true, true, true));
    assert!(!state.running);
    assert_eq!(
        fixture.conversation().await,
        this_computer(LocalTier::Small)
    );
    // One model at a time, and the engines told after each, before the next begins.
    assert_eq!(
        fixture.events.all(),
        [
            format!("download {SMALL_Q8}"),
            format!("done {SMALL_Q8}"),
            "models_changed".to_owned(),
            format!("download {KOKORO}"),
            format!("done {KOKORO}"),
            "models_changed".to_owned(),
            format!("download {}", small().model_id),
            format!("done {}", small().model_id),
            "models_changed".to_owned(),
        ]
    );
    assert_eq!(fixture.engines.router(), EngineState::Running);
    assert_eq!(fixture.files.downloads().len(), 3);
    // The folder is let go once the queue ends.
    assert!(!fixture.busy());
}

/// The answer is read before the queue's first download can end, on however many threads: it
/// says the queue runs, and nothing in it is done yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn start_answers_before_the_first_download_can_end() {
    for round in 0..25 {
        let fixture = Fixture::new();

        let started = fixture.start(local(LocalTier::Small)).await;

        assert!(started.running, "round {round}: {started:?}");
        assert_eq!(
            states(&started),
            [
                (SMALL_Q8_KEY, Waiting),
                (KOKORO_KEY, Waiting),
                (small().key, Waiting)
            ],
            "round {round}"
        );
        assert_eq!(readiness(&started), (false, false, false), "round {round}");
        assert!(fixture.settled().await.ready, "round {round}");
    }
}

/// Kokoro was downloaded by an earlier run: only the rest is queued.
#[tokio::test]
async fn start_local_skips_what_is_there() {
    let fixture = Fixture::new();
    fixture.files.add(&[KOKORO]);

    let started = fixture.start(local(LocalTier::Large)).await;
    let state = fixture.settled().await;

    assert_eq!(keys(&started), [SMALL_Q8_KEY, large().key]);
    assert_eq!(fixture.files.downloads(), [SMALL_Q8, large().model_id]);
    assert!(state.ready);
    assert_eq!(
        fixture.conversation().await,
        this_computer(LocalTier::Large)
    );
}

#[tokio::test]
async fn start_local_with_everything_there_only_assigns_the_conversation() {
    let fixture = Fixture::new();
    fixture.files.add(&[SMALL_Q8, KOKORO, large().model_id]);

    let started = fixture.start(local(LocalTier::Large)).await;
    let state = fixture.settled().await;

    assert_eq!(started.items, []);
    assert_eq!(fixture.files.downloads(), Vec::<String>::new());
    assert!(state.ready);
    assert_eq!(
        fixture.conversation().await,
        this_computer(LocalTier::Large)
    );
    assert_eq!(fixture.engines.entered(), 0);
    assert!(!fixture.busy());
}

/// The first-run screen shown again by mistake: Start changes nothing it does not need to.
#[tokio::test]
async fn start_once_ready_downloads_nothing() {
    let fixture = Fixture::new();
    fixture.files.add(&[SMALL_Q8, KOKORO, medium().model_id]);

    fixture.start(local(LocalTier::Medium)).await;
    let state = fixture.settled().await;

    assert_eq!(fixture.files.downloads(), Vec::<String>::new());
    assert!(state.ready);
    assert_eq!(
        fixture.conversation().await,
        this_computer(LocalTier::Medium)
    );
}

/// The learner first tried "An API", then chose "On this computer".
#[tokio::test]
async fn start_local_moves_the_conversation_off_a_saved_api() {
    let fixture = Fixture::new();
    save_api_for_the_conversation(&fixture.llm).await;

    fixture.start(local(LocalTier::Small)).await;
    let state = fixture.settled().await;

    assert!(state.ready);
    assert_eq!(
        fixture.conversation().await,
        this_computer(LocalTier::Small)
    );
}

/// The UI saved the provider and gave it the conversation (its Test passed) before Start.
#[tokio::test]
async fn start_api_downloads_only_voice() {
    let fixture = Fixture::new();
    let provider_id = save_api_for_the_conversation(&fixture.llm).await;

    let started = fixture.start(AN_API).await;
    let state = fixture.settled().await;

    assert_eq!(keys(&started), [SMALL_Q8_KEY, KOKORO_KEY]);
    assert_eq!(states(&state), [(SMALL_Q8_KEY, Done), (KOKORO_KEY, Done)]);
    assert_eq!(fixture.files.downloads(), [SMALL_Q8, KOKORO]);
    assert_eq!(readiness(&state), (true, true, true));
    assert_eq!(
        fixture.conversation().await,
        (provider_id, API_MODEL.to_owned())
    );
    assert_eq!(
        fixture.events.all(),
        [
            format!("download {SMALL_Q8}"),
            format!("done {SMALL_Q8}"),
            "models_changed".to_owned(),
            format!("download {KOKORO}"),
            format!("done {KOKORO}"),
            "models_changed".to_owned(),
        ]
    );
}

/// "An API" with a tier left in the body: the tier counts for nothing.
#[tokio::test]
async fn an_api_choice_ignores_a_tier() {
    let fixture = Fixture::new();
    let provider_id = save_api_for_the_conversation(&fixture.llm).await;

    let started = fixture
        .start(SetupChoice {
            chat: ChatChoice::Api,
            tier: Some(LocalTier::Large),
        })
        .await;
    let state = fixture.settled().await;

    assert_eq!(keys(&started), [SMALL_Q8_KEY, KOKORO_KEY]);
    assert_eq!(fixture.files.downloads(), [SMALL_Q8, KOKORO]);
    assert!(state.ready);
    assert_eq!(
        fixture.conversation().await,
        (provider_id, API_MODEL.to_owned())
    );
}

/// The selected recognition model is the one downloaded, not the default.
#[tokio::test]
async fn start_downloads_the_selected_recognition_model() {
    let fixture = Fixture::new();
    fixture.select_recognition(BASE_Q8);

    let started = fixture.start(local(LocalTier::Small)).await;
    let state = fixture.settled().await;

    assert_eq!(keys(&started), [BASE_Q8_KEY, KOKORO_KEY, small().key]);
    assert_eq!(
        fixture.files.downloads(),
        [BASE_Q8, KOKORO, small().model_id]
    );
    assert!(state.ready);
}

/// "On this computer" needs a size, whatever else is going on: the choice is checked first.
#[tokio::test]
async fn a_local_choice_without_a_tier_is_422() {
    let fixture = Fixture::new();
    let no_tier = SetupChoice {
        chat: ChatChoice::Local,
        tier: None,
    };
    let expected = refused(422, "Choose the size of the local chat model.");

    let idle = refusal(fixture.setup.start(no_tier.clone()).await);

    assert_eq!(idle, expected);
    turns().await;
    assert_eq!(fixture.files.downloads(), Vec::<String>::new());
    assert!(!fixture.state().await.running);
    assert!(!fixture.busy());

    fixture.files.hold();
    fixture.start(local(LocalTier::Small)).await;
    assert_eq!(fixture.files.at_gate().await, SMALL_Q8);
    let while_running = refusal(fixture.setup.start(no_tier).await);

    assert_eq!(while_running, expected);
    assert!(fixture.state().await.running);
}

#[tokio::test]
async fn start_refuses_a_second_start() {
    let fixture = Fixture::new();
    fixture.files.hold();
    fixture.start(local(LocalTier::Small)).await;
    assert_eq!(fixture.files.at_gate().await, SMALL_Q8);

    let the_same = refusal(fixture.setup.start(local(LocalTier::Small)).await);
    let another = refusal(fixture.setup.start(AN_API).await);

    assert_eq!(the_same, refused(409, RUNNING_ALREADY));
    assert_eq!(another, refused(409, RUNNING_ALREADY));
    assert_eq!(fixture.files.downloads(), [SMALL_Q8]);
    let state = fixture.state().await;
    assert!(state.running);
    // The queue that runs is untouched.
    assert_eq!(
        states(&state),
        [
            (SMALL_Q8_KEY, Downloading),
            (KOKORO_KEY, Waiting),
            (small().key, Waiting)
        ]
    );
    assert!(fixture.busy());
}

/// Settings → Voice or Local models is downloading through the same folder.
#[tokio::test]
async fn start_refuses_while_another_download_runs() {
    let fixture = Fixture::new();
    fixture.files.hold();
    let files = Arc::clone(&fixture.files);
    let other = tokio::spawn(async move { files.download(large().model_id).await });
    assert_eq!(fixture.files.at_gate().await, large().model_id);

    let answer = refusal(fixture.setup.start(local(LocalTier::Small)).await);

    assert_eq!(answer, refused(409, BUSY));
    assert_eq!(fixture.files.downloads(), [large().model_id]);
    assert!(!fixture.state().await.running);
    fixture.files.release();
    assert_eq!(within("the other download", other).await.unwrap(), Ok(()));
    // The other download's end leaves the folder free: nothing was reserved.
    assert!(!fixture.busy());
}

/// A download that begins between the first look and the reservation (while the disk is read):
/// the second look sees it, the reservation is given back, and the start is a 409.
#[tokio::test]
async fn a_reservation_made_meanwhile_turns_start_into_a_409() {
    let fixture = Fixture::new();
    let files = Arc::clone(&fixture.files);
    let once = AtomicBool::new(false);
    fixture.probe.on_disk_read(move || {
        if !once.swap(true, Ordering::SeqCst) {
            files.begin_elsewhere(large().model_id);
        }
    });

    let answer = refusal(fixture.setup.start(local(LocalTier::Small)).await);

    assert_eq!(answer, refused(409, BUSY));
    assert_eq!(fixture.probe.disk_paths(), [models_dir()]);
    turns().await;
    assert_eq!(fixture.files.downloads(), Vec::<String>::new());
    let state = fixture.state().await;
    assert!(!state.running);
    // No queue is left behind: only what the voice needs is listed.
    assert_eq!(
        states(&state),
        [(SMALL_Q8_KEY, Needed), (KOKORO_KEY, Needed)]
    );

    // Once the other download ends, nothing holds the folder, and Start works.
    fixture.files.end_elsewhere();
    assert!(!fixture.busy());
    fixture.start(local(LocalTier::Small)).await;
    assert!(fixture.settled().await.ready);
}

/// The settings fail once the folder is reserved (the answer reads them): the reservation is
/// given back, nothing downloads, and Start works again once they answer.
#[tokio::test]
async fn a_state_that_fails_after_the_reservation_releases_it() {
    let fixture = Fixture::new();
    fixture.store.fail(true);

    let failed = fixture.setup.start(local(LocalTier::Small)).await;

    assert!(matches!(failed, Err(SetupError::Storage(_))), "{failed:?}");
    turns().await;
    assert!(!fixture.busy());
    assert_eq!(fixture.files.downloads(), Vec::<String>::new());

    fixture.store.fail(false);
    assert!(!fixture.state().await.running);
    let started = fixture.start(local(LocalTier::Small)).await;
    assert!(started.running);
    assert_eq!(keys(&started), [SMALL_Q8_KEY, KOKORO_KEY, small().key]);
    assert!(fixture.settled().await.ready);
    assert_eq!(fixture.files.downloads().len(), 3);
}

/// Between two of its downloads, while the engines restart, nothing shows in `progress()`: the
/// queue holds the folder, so Settings → Voice and Local models start nothing beside it.
#[tokio::test]
async fn the_queue_holds_the_folder_between_two_downloads() {
    let fixture = Fixture::new();
    fixture.files.hold();
    fixture.engines.hold();
    fixture.start(AN_API).await;
    assert_eq!(fixture.files.at_gate().await, SMALL_Q8);
    fixture.files.release();
    eventually("the engines being told", || fixture.engines.entered() == 1).await;

    assert_eq!(fixture.files.progress(), None);
    assert!(fixture.busy());
    let state = fixture.state().await;
    assert!(state.running);
    assert_eq!(
        states(&state),
        [(SMALL_Q8_KEY, Done), (KOKORO_KEY, Waiting)]
    );

    fixture.engines.release();
    assert_eq!(fixture.files.at_gate().await, KOKORO);
    fixture.files.release();
    fixture.settled().await;
    assert!(!fixture.busy());
}

// ---------------------------------------------------------------- the disk

/// "A download that cannot fit on the disk is refused before it starts (507)": the missing
/// models together, with 10 % to spare.
#[tokio::test]
async fn start_refuses_what_does_not_fit() {
    // 264 + 258 + 2374 MB, plus 10 %: 3186 MB. The voice alone: 522 MB, plus 10 %: 574 MB.
    let cases: [(&[&str], SetupChoice, i64, i64); 7] = [
        (&[], local(LocalTier::Medium), 1000, 3186),
        (&[], local(LocalTier::Medium), 2700, 3186),
        (&[], local(LocalTier::Medium), 3185, 3186),
        (&[SMALL_Q8], local(LocalTier::Large), 7000, 7942),
        (&[], AN_API, 400, 574),
        (&[], AN_API, 560, 574),
        (&[], AN_API, 573, 574),
    ];
    for (present, choice, free_mb, needed_mb) in cases {
        let fixture = Fixture::new();
        fixture.files.add(present);
        fixture.probe.set_free_mb(free_mb);
        let case = format!("{choice:?} with {present:?} and {free_mb} MB free");

        let answer = refusal(fixture.setup.start(choice).await);

        assert_eq!(answer, no_space(needed_mb, free_mb), "{case}");
        turns().await;
        assert_eq!(fixture.files.downloads(), Vec::<String>::new(), "{case}");
        let state = fixture.state().await;
        assert!(!state.running, "{case}");
        assert!(
            state.items.iter().all(|item| item.state == Needed),
            "{case}: {state:?}"
        );
        assert!(!fixture.busy(), "{case}");
        // The models folder was asked about.
        assert_eq!(fixture.probe.disk_paths(), [models_dir()], "{case}");
    }
}

#[tokio::test]
async fn start_begins_what_fits() {
    // Only what is missing counts: the medium tier alone needs 2611 MB.
    let cases: [(&[&str], SetupChoice, i64); 5] = [
        (&[], local(LocalTier::Medium), 100_000),
        (&[], local(LocalTier::Medium), 3186),
        (&[SMALL_Q8, KOKORO], local(LocalTier::Medium), 2700),
        (&[], AN_API, 1000),
        (&[], AN_API, 574),
    ];
    for (present, choice, free_mb) in cases {
        let fixture = Fixture::new();
        fixture.files.add(present);
        fixture.probe.set_free_mb(free_mb);
        let case = format!("{choice:?} with {present:?} and {free_mb} MB free");

        fixture.start(choice).await;
        let state = fixture.settled().await;

        assert!(!fixture.files.downloads().is_empty(), "{case}");
        assert!(state.voice_ready, "{case}");
        assert!(
            state.items.iter().all(|item| item.state == Done),
            "{case}: {state:?}"
        );
    }
}

/// The room asked for is Python's `round(sum × 1.1)`, which rounds a half to the even number:
/// 148 + 258 + 769 = 1175 MB, plus 10 %, is 1292.5, so 1292 MB are enough and 1291 are not.
#[tokio::test]
async fn the_space_needed_rounds_half_to_even() {
    let short = Fixture::new();
    short.select_recognition(BASE_EN);
    short.probe.set_free_mb(1291);
    let enough = Fixture::new();
    enough.select_recognition(BASE_EN);
    enough.probe.set_free_mb(1292);

    let answer = refusal(short.setup.start(local(LocalTier::Small)).await);
    let started = enough.start(local(LocalTier::Small)).await;

    assert_eq!(answer, no_space(1292, 1291));
    assert_eq!(keys(&started), [BASE_EN_KEY, KOKORO_KEY, small().key]);
    assert!(enough.settled().await.ready);
}

#[tokio::test]
async fn start_fails_when_the_disk_cannot_be_read() {
    let fixture = Fixture::new();
    fixture.probe.fail_disk("the models folder is gone");

    let failed = fixture.setup.start(local(LocalTier::Small)).await;

    match failed {
        Err(SetupError::Disk(error)) => {
            assert_eq!(error.to_string(), "the models folder is gone");
        }
        other => panic!("not a disk error: {other:?}"),
    }
    turns().await;
    assert_eq!(fixture.files.downloads(), Vec::<String>::new());
    assert!(!fixture.state().await.running);
    assert!(!fixture.busy());
}

/// The large tier filled the disk partway, and its partial file is kept. The learner frees some
/// room, not the whole model's 7.7 GB again, and taps "Try again": the queue starts, and the
/// download continues (its own check, in the models folder, asks room for its missing bytes
/// only).
#[tokio::test]
async fn try_again_after_a_full_disk_asks_room_only_for_what_is_left() {
    let fixture = Fixture::new();
    fixture.files.add(&[SMALL_Q8, KOKORO]);
    fixture.files.fail(
        large().model_id,
        refused(
            507,
            &format!(
                "Not enough disk space to finish {}: free some space, then try again to \
                 continue it.",
                large().model_id
            ),
        ),
    );
    fixture.start(local(LocalTier::Large)).await;
    let failed = fixture.settled().await;
    assert_eq!(item(&failed, large().key).state, Failed);
    assert!(fixture.files.has_partial(large().model_id));
    // Room for the rest of it, far from the 7658 MB of the whole.
    fixture.probe.set_free_mb(1000);

    fixture.start(local(LocalTier::Large)).await;
    let state = fixture.settled().await;

    assert_eq!(
        fixture.files.downloads(),
        [large().model_id, large().model_id]
    );
    assert_eq!(item(&state, large().key).state, Done);
    assert!(state.ready);
}

#[tokio::test]
async fn start_leaves_kept_partials_out_of_the_space_check() {
    let cases: [(&[&str], i64); 3] = [
        // Each download checks its own missing bytes: nothing is left to check up front.
        (&[KOKORO, large().model_id], 0),
        // Kokoro alone: 258 MB, plus 10 %: 284 MB. The large tier's partial is left out.
        (&[large().model_id], 300),
        (&[large().model_id], 284),
    ];
    for (partial, free_mb) in cases {
        let fixture = Fixture::new();
        fixture.files.add(&[SMALL_Q8]);
        fixture.files.add_partial(partial);
        fixture.probe.set_free_mb(free_mb);
        let case = format!("{partial:?} partial and {free_mb} MB free");

        fixture.start(local(LocalTier::Large)).await;
        let state = fixture.settled().await;

        assert_eq!(
            fixture.files.downloads(),
            [KOKORO, large().model_id],
            "{case}"
        );
        assert!(state.ready, "{case}");
    }
}

#[tokio::test]
async fn start_still_refuses_what_has_no_partial_and_does_not_fit() {
    let cases: [(&[&str], &[&str], i64, i64); 3] = [
        // Kokoro has no partial: it still counts; the large tier's partial does not.
        (&[SMALL_Q8], &[large().model_id], 250, 284),
        (&[SMALL_Q8], &[large().model_id], 283, 284),
        // A partial of another tier says nothing of the large one's: 6962 MB, plus 10 %.
        (&[SMALL_Q8, KOKORO], &[medium().model_id], 1000, 7658),
    ];
    for (present, partial, free_mb, needed_mb) in cases {
        let fixture = Fixture::new();
        fixture.files.add(present);
        fixture.files.add_partial(partial);
        fixture.probe.set_free_mb(free_mb);
        let case = format!("{present:?} present, {partial:?} partial, {free_mb} MB free");

        let answer = refusal(fixture.setup.start(local(LocalTier::Large)).await);

        assert_eq!(answer, no_space(needed_mb, free_mb), "{case}");
        turns().await;
        assert_eq!(fixture.files.downloads(), Vec::<String>::new(), "{case}");
        assert!(!fixture.state().await.running, "{case}");
    }
}

// ---------------------------------------------------------------- failures

/// A failed download ends on a clear message and a way forward ("Try again"), never on a
/// spinner: the queue stops, a warning is logged, the partial file is kept, and a new start
/// resumes from it.
async fn a_failed_item_stops_the_queue_and_a_new_start_resumes(error: SpeechSettingsError) {
    let fixture = Fixture::new();
    fixture.files.fail(KOKORO, error.clone());

    let (failed, logs) = capture(async {
        fixture.start(local(LocalTier::Small)).await;
        fixture.settled().await
    })
    .await;

    // The chat tier never started.
    assert_eq!(fixture.files.downloads(), [SMALL_Q8, KOKORO]);
    assert_eq!(
        states(&failed),
        [
            (SMALL_Q8_KEY, Done),
            (KOKORO_KEY, Failed),
            (small().key, Needed)
        ]
    );
    assert_eq!(
        item(&failed, KOKORO_KEY).error.as_deref(),
        Some(error.message.as_str())
    );
    assert_eq!(item(&failed, SMALL_Q8_KEY).error, None);
    assert_eq!(item(&failed, small().key).error, None);
    assert_eq!(readiness(&failed), (false, false, false));
    // Not moved.
    assert_eq!(
        fixture.conversation().await,
        this_computer(LocalTier::Medium)
    );
    // Kept to resume from: only the learner's Cancel removes a partial file.
    assert!(fixture.files.has_partial(KOKORO));
    assert_eq!(fixture.files.cancels(), 0);
    assert_eq!(fixture.files.deleted(), Vec::<String>::new());
    // After the recognition model.
    assert_eq!(fixture.engines.completed(), 1);
    assert!(!fixture.busy());
    assert!(
        !logs.warnings_from(LOG_TARGET).is_empty(),
        "a failed download is logged: {:?}",
        logs.lines()
    );

    let started = fixture.start(local(LocalTier::Small)).await;
    let resumed = fixture.settled().await;

    assert_eq!(keys(&started), [KOKORO_KEY, small().key]);
    assert!(started.items.iter().all(|item| item.error.is_none()));
    assert_eq!(
        fixture.files.downloads(),
        [SMALL_Q8, KOKORO, KOKORO, small().model_id]
    );
    assert_eq!(states(&resumed), [(KOKORO_KEY, Done), (small().key, Done)]);
    assert!(resumed.items.iter().all(|item| item.error.is_none()));
    assert!(resumed.ready);
    assert_eq!(
        fixture.conversation().await,
        this_computer(LocalTier::Small)
    );
}

#[tokio::test]
async fn a_download_the_network_fails_stops_the_queue_and_a_new_start_resumes() {
    a_failed_item_stops_the_queue_and_a_new_start_resumes(refused(
        502,
        &format!("Downloading {KOKORO} failed: Connection reset by peer"),
    ))
    .await;
}

#[tokio::test]
async fn a_disk_that_fills_up_stops_the_queue_and_a_new_start_resumes() {
    a_failed_item_stops_the_queue_and_a_new_start_resumes(refused(
        507,
        &format!(
            "Not enough disk space to finish {KOKORO}: free some space, then try again to \
             continue it."
        ),
    ))
    .await;
}

#[tokio::test]
async fn a_failed_chat_tier_leaves_the_conversation_where_it_was() {
    let fixture = Fixture::new();
    fixture.files.fail(
        large().model_id,
        refused(502, "Hugging Face is unavailable."),
    );

    fixture.start(local(LocalTier::Large)).await;
    let state = fixture.settled().await;

    assert_eq!(item(&state, large().key).state, Failed);
    assert_eq!(
        item(&state, large().key).error.as_deref(),
        Some("Hugging Face is unavailable.")
    );
    assert_eq!(readiness(&state), (true, false, false));
    assert_eq!(
        fixture.conversation().await,
        this_computer(LocalTier::Medium)
    );
}

/// Once the queue has stopped on a failure, nothing is queued any more: the models after the
/// failed one are needed, as after a cancel, not "waiting" for a queue that is gone.
#[tokio::test]
async fn a_failed_item_leaves_nothing_waiting() {
    let fixture = Fixture::new();
    fixture
        .files
        .fail(SMALL_Q8, refused(502, "Hugging Face is unavailable."));

    fixture.start(local(LocalTier::Small)).await;
    let state = fixture.settled().await;

    assert_eq!(
        states(&state),
        [
            (SMALL_Q8_KEY, Failed),
            (KOKORO_KEY, Needed),
            (small().key, Needed)
        ]
    );
    assert_eq!(fixture.files.downloads(), [SMALL_Q8]);
    assert_eq!(fixture.engines.entered(), 0);
}

// ---------------------------------------------------------------- cancelling

#[tokio::test]
async fn cancel_stops_the_queue_and_start_begins_again() {
    let fixture = Fixture::new();
    fixture.files.hold();
    fixture.start(local(LocalTier::Small)).await;
    assert_eq!(fixture.files.at_gate().await, SMALL_Q8);
    fixture.files.release();
    assert_eq!(fixture.files.at_gate().await, KOKORO);

    let cancelled = within("the cancel", fixture.setup.cancel())
        .await
        .expect("the state");

    assert!(!cancelled.running);
    // The learner's Cancel: through the folder, its partial removed.
    assert_eq!(fixture.files.cancels(), 1);
    assert!(!fixture.files.has_partial(KOKORO));
    assert_eq!(fixture.files.interrupted(), Vec::<String>::new());
    turns().await;
    assert_eq!(fixture.files.downloading(), None);
    assert_eq!(fixture.files.downloads(), [SMALL_Q8, KOKORO]);
    // Nothing waits for a queue that is gone.
    assert_eq!(
        states(&cancelled),
        [
            (SMALL_Q8_KEY, Done),
            (KOKORO_KEY, Needed),
            (small().key, Needed)
        ]
    );
    assert!(cancelled.items.iter().all(|item| item.error.is_none()));
    assert_eq!(fixture.state().await, cancelled);
    assert_eq!(
        fixture.conversation().await,
        this_computer(LocalTier::Medium)
    );
    assert!(!fixture.busy());

    // The screen stays usable: Start begins again, from what is still missing.
    let started = fixture.start(local(LocalTier::Small)).await;
    assert!(started.running);
    assert_eq!(keys(&started), [KOKORO_KEY, small().key]);
    assert_eq!(fixture.files.at_gate().await, KOKORO);
    fixture.files.release();
    assert_eq!(fixture.files.at_gate().await, small().model_id);
    fixture.files.release();
    let state = fixture.settled().await;

    assert_eq!(
        fixture.files.downloads(),
        [SMALL_Q8, KOKORO, KOKORO, small().model_id]
    );
    assert!(state.ready);
}

/// A cancelled download is not a failure: no error on its item, and no warning.
#[tokio::test]
async fn cancel_ends_the_queue_silently() {
    let fixture = Fixture::new();
    fixture.files.hold();

    let (cancelled, logs) = capture(async {
        fixture.start(AN_API).await;
        assert_eq!(fixture.files.at_gate().await, SMALL_Q8);
        let cancelled = within("the cancel", fixture.setup.cancel())
            .await
            .expect("the state");
        turns().await;
        cancelled
    })
    .await;

    assert_eq!(
        states(&cancelled),
        [(SMALL_Q8_KEY, Needed), (KOKORO_KEY, Needed)]
    );
    assert!(cancelled.items.iter().all(|item| item.error.is_none()));
    assert!(
        logs.warnings_from(LOG_TARGET).is_empty(),
        "{:?}",
        logs.lines()
    );
    assert_eq!(fixture.engines.entered(), 0);
}

#[tokio::test]
async fn cancel_with_nothing_running() {
    let fixture = Fixture::new();

    let state = within("the cancel", fixture.setup.cancel())
        .await
        .expect("the state");

    assert!(!state.running);
    assert_eq!(fixture.files.cancels(), 0);
    assert_eq!(
        states(&state),
        [(SMALL_Q8_KEY, Needed), (KOKORO_KEY, Needed)]
    );
}

/// A cancel once the queue has ended changes nothing of what it did.
#[tokio::test]
async fn cancel_after_the_queue_ended_keeps_what_it_downloaded() {
    let fixture = Fixture::new();
    fixture.start(local(LocalTier::Small)).await;
    let ended = fixture.settled().await;

    let state = within("the cancel", fixture.setup.cancel())
        .await
        .expect("the state");

    assert_eq!(state, ended);
    assert!(state.ready);
    assert_eq!(fixture.files.cancels(), 0);
    assert_eq!(fixture.files.deleted(), Vec::<String>::new());
}

/// A cancel landing while the engines restart for a new model: the restart finishes, the router
/// runs again, the cancel waits for it, and the queue still stops.
#[tokio::test]
async fn cancel_never_leaves_the_router_stopped() {
    let fixture = Fixture::new();
    fixture.files.hold();
    fixture.engines.hold();
    fixture.start(local(LocalTier::Small)).await;
    assert_eq!(fixture.files.at_gate().await, SMALL_Q8);
    fixture.files.release();
    eventually("the engines being told", || fixture.engines.entered() == 1).await;
    assert_eq!(fixture.engines.router(), EngineState::Stopped); // mid-restart

    let setup = Arc::clone(&fixture.setup);
    let cancelling = tokio::spawn(async move { setup.cancel().await });
    turns().await;
    assert!(
        !cancelling.is_finished(),
        "the cancel answers once the restart has ended"
    );
    assert_eq!(fixture.engines.interrupted(), 0);
    fixture.engines.release();
    let state = within("the cancel", cancelling)
        .await
        .unwrap()
        .expect("the state");

    eventually("the restart's end", || fixture.engines.settled()).await;
    assert_eq!(fixture.engines.interrupted(), 0);
    assert_eq!(fixture.engines.completed(), 1);
    assert_eq!(fixture.engines.router(), EngineState::Running);
    assert!(!state.running);
    assert_eq!(
        states(&state),
        [
            (SMALL_Q8_KEY, Done),
            (KOKORO_KEY, Needed),
            (small().key, Needed)
        ]
    );
    turns().await;
    // Nothing after the cancel, and no download was there to stop.
    assert_eq!(fixture.files.downloads(), [SMALL_Q8]);
    assert_eq!(fixture.files.cancels(), 0);
    assert!(!fixture.state().await.running);
    assert!(!fixture.busy());
}

// ---------------------------------------------------------------- closing

/// Closing the app is not the learner's Cancel: the download stops, and its partial file stays
/// for the next launch to continue. The learner's Cancel, at the next launch, removes it.
#[tokio::test]
async fn closing_keeps_the_partial_and_cancel_removes_it() {
    let fixture = Fixture::new();
    fixture.files.hold();
    fixture.start(local(LocalTier::Small)).await;
    assert_eq!(fixture.files.at_gate().await, SMALL_Q8);

    within("the close", fixture.setup.close()).await;

    assert_eq!(fixture.files.downloading(), None);
    assert_eq!(fixture.files.interrupted(), [SMALL_Q8]);
    assert_eq!(fixture.files.cancels(), 0);
    assert!(fixture.files.has_partial(SMALL_Q8));
    turns().await;
    assert_eq!(fixture.files.downloads(), [SMALL_Q8]);
    assert!(!fixture.busy());
    let closed = fixture.state().await;
    assert!(!closed.running);
    assert_eq!(
        states(&closed),
        [
            (SMALL_Q8_KEY, Needed),
            (KOKORO_KEY, Needed),
            (small().key, Needed)
        ]
    );

    // The next launch continues the partial file, until the learner cancels.
    let relaunched = fixture.relaunched();
    relaunched
        .start(local(LocalTier::Small))
        .await
        .expect("the queue started");
    assert_eq!(fixture.files.at_gate().await, SMALL_Q8);
    let cancelled = within("the cancel", relaunched.cancel())
        .await
        .expect("the state");

    assert!(!cancelled.running);
    assert_eq!(fixture.files.cancels(), 1);
    assert!(!fixture.files.has_partial(SMALL_Q8));
    assert_eq!(fixture.files.interrupted(), [SMALL_Q8]);
    assert_eq!(fixture.files.downloads(), [SMALL_Q8, SMALL_Q8]);
}

/// The app closing while the engines restart for a new model: the close waits for the restart,
/// which is never cut halfway.
#[tokio::test]
async fn closing_waits_for_an_engine_restart_in_flight() {
    let fixture = Fixture::new();
    fixture.files.hold();
    fixture.engines.hold();
    fixture.start(local(LocalTier::Small)).await;
    assert_eq!(fixture.files.at_gate().await, SMALL_Q8);
    fixture.files.release();
    eventually("the engines being told", || fixture.engines.entered() == 1).await;

    let setup = Arc::clone(&fixture.setup);
    let closing = tokio::spawn(async move { setup.close().await });
    turns().await;
    assert!(
        !closing.is_finished(),
        "the close ends once the restart has ended"
    );
    fixture.engines.release();
    within("the close", closing).await.unwrap();

    assert!(fixture.engines.settled());
    assert_eq!(fixture.engines.interrupted(), 0);
    assert_eq!(fixture.engines.completed(), 1);
    assert_eq!(fixture.engines.router(), EngineState::Running);
    turns().await;
    assert_eq!(fixture.files.downloads(), [SMALL_Q8]);
    assert_eq!(fixture.files.cancels(), 0);
    assert!(!fixture.busy());
}

#[tokio::test]
async fn closing_with_nothing_running() {
    let fixture = Fixture::new();

    within("the close", fixture.setup.close()).await;

    assert_eq!(fixture.files.cancels(), 0);
    assert_eq!(fixture.files.interrupted(), Vec::<String>::new());
    assert_eq!(fixture.engines.entered(), 0);
}

// ---------------------------------------------------------------- audit

/// Two clicks on Start, or two windows: one queue, each model downloaded once.
#[tokio::test]
async fn two_starts_at_once_one_is_refused() {
    let fixture = Fixture::new();
    fixture.files.hold();

    let (first, second) = tokio::join!(
        fixture.setup.start(local(LocalTier::Small)),
        fixture.setup.start(local(LocalTier::Large)),
    );

    one_started_and_one_was_refused(&[first, second]);
    fixture.files.at_gate().await;
    fixture.files.release_all();
    let state = fixture.settled().await;
    assert!(state.ready);
    each_model_downloaded_once(&fixture, 3);
}

/// The same from two threads at once, as two requests arrive.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_starts_on_two_threads_one_is_refused() {
    for _ in 0..25 {
        let fixture = Fixture::new();
        fixture.files.hold();
        let (one, other) = (Arc::clone(&fixture.setup), Arc::clone(&fixture.setup));

        let first = tokio::spawn(async move { one.start(local(LocalTier::Small)).await });
        let second = tokio::spawn(async move { other.start(local(LocalTier::Large)).await });
        let first = within("a start", first).await.unwrap();
        let second = within("a start", second).await.unwrap();

        one_started_and_one_was_refused(&[first, second]);
        fixture.files.at_gate().await;
        fixture.files.release_all();
        let state = fixture.settled().await;
        assert!(state.ready);
        each_model_downloaded_once(&fixture, 3);
    }
}

fn one_started_and_one_was_refused(outcomes: &[Result<SetupState, SetupError>; 2]) {
    let started = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
    let refused = outcomes
        .iter()
        .filter(
            |outcome| matches!(outcome, Err(SetupError::Refused(refused)) if refused.status == 409),
        )
        .count();
    assert_eq!((started, refused), (1, 1), "{outcomes:?}");
}

fn each_model_downloaded_once(fixture: &Fixture, count: usize) {
    let downloads = fixture.files.downloads();
    let unique: BTreeSet<_> = downloads.iter().collect();
    assert_eq!(
        (downloads.len(), unique.len()),
        (count, count),
        "{downloads:?}"
    );
}

// ---------------------------------------------------------------- audit: dropped requests

/// The api drops a request's work when its client goes away. A `POST /v1/setup` dropped while
/// it reads the state it answers (the folder already reserved, the queue not yet started) must
/// leave nothing behind: no queue that "runs" for ever, and the folder free.
#[tokio::test]
async fn a_start_dropped_while_it_reads_its_answer_leaves_nothing_held() {
    let fixture = Fixture::new();
    fixture.store.hold();
    let setup = Arc::clone(&fixture.setup);
    let starting = tokio::spawn(async move { setup.start(local(LocalTier::Small)).await });
    eventually("the start reading the settings", || {
        fixture.store.waiting() == 1
    })
    .await;

    starting.abort();
    let _ = starting.await;
    fixture.store.release();
    turns().await;

    assert_eq!(fixture.files.downloads(), Vec::<String>::new());
    assert!(!fixture.busy(), "the folder is still reserved");
    let state = fixture.state().await;
    assert!(
        !state.running,
        "a queue nobody started still runs: {state:?}"
    );
    assert!(
        state
            .items
            .iter()
            .all(|item| !matches!(item.state, Waiting | Downloading)),
        "{state:?}"
    );

    // The screen stays usable.
    let started = fixture.start(local(LocalTier::Small)).await;
    assert!(started.running);
    assert!(fixture.settled().await.ready);
}

/// A `DELETE /v1/setup` dropped at any point of its work (here while the engines restart, at
/// each of its first steps): once the queue no longer runs, nothing in it waits or downloads,
/// and the folder is free.
#[tokio::test]
async fn a_cancel_dropped_midway_leaves_nothing_waiting() {
    for steps in 0..20 {
        let fixture = Fixture::new();
        fixture.files.hold();
        fixture.engines.hold();
        fixture.start(local(LocalTier::Small)).await;
        assert_eq!(fixture.files.at_gate().await, SMALL_Q8);
        fixture.files.release();
        eventually("the engines being told", || fixture.engines.entered() == 1).await;

        // The request's work, taken `steps` steps forward and then dropped.
        let mut cancelling = Box::pin(fixture.setup.cancel());
        for _ in 0..steps {
            if futures::poll!(cancelling.as_mut()).is_ready() {
                break;
            }
            tokio::task::yield_now().await;
        }
        drop(cancelling);
        fixture.engines.release();
        eventually("the restart's end", || fixture.engines.settled()).await;
        turns().await;

        assert_eq!(fixture.engines.interrupted(), 0, "after {steps} steps");
        let state = fixture.state().await;
        if state.running {
            // The cancel was dropped before it reached the queue, which goes on.
            fixture.files.release_all();
            assert!(fixture.settled().await.ready, "after {steps} steps");
        } else {
            assert_eq!(
                states(&state),
                [
                    (SMALL_Q8_KEY, Done),
                    (KOKORO_KEY, Needed),
                    (small().key, Needed)
                ],
                "after {steps} steps"
            );
            assert!(!fixture.busy(), "after {steps} steps");
        }
    }
}

/// The learner's Cancel landing right after Start, before the queue has taken its first step:
/// the queue ends, nothing waits, and the folder is free for the next Start.
#[tokio::test]
async fn a_cancel_right_after_start_frees_the_folder() {
    let fixture = Fixture::new();
    fixture.files.hold();
    fixture.start(local(LocalTier::Small)).await;

    let cancelled = within("the cancel", fixture.setup.cancel())
        .await
        .expect("the state");
    turns().await;

    assert!(!cancelled.running);
    let state = fixture.state().await;
    assert!(!state.running);
    assert_eq!(
        states(&state),
        [
            (SMALL_Q8_KEY, Needed),
            (KOKORO_KEY, Needed),
            (small().key, Needed)
        ]
    );
    assert_eq!(fixture.files.downloading(), None);
    assert!(!fixture.busy(), "the folder is still reserved");

    fixture.files.release_all();
    let started = fixture.start(local(LocalTier::Small)).await;
    assert!(started.running);
    assert!(fixture.settled().await.ready);
}

/// The same for the app closing right after Start: the next launch finds the folder free.
#[tokio::test]
async fn a_close_right_after_start_frees_the_folder() {
    let fixture = Fixture::new();
    fixture.files.hold();
    fixture.start(local(LocalTier::Small)).await;

    within("the close", fixture.setup.close()).await;
    turns().await;

    let state = fixture.state().await;
    assert!(!state.running);
    assert!(
        state
            .items
            .iter()
            .all(|item| !matches!(item.state, Waiting | Downloading)),
        "{state:?}"
    );
    assert_eq!(fixture.files.downloading(), None);
    assert_eq!(fixture.files.cancels(), 0);
    assert!(!fixture.busy(), "the folder is still reserved");

    fixture.files.release_all();
    let relaunched = fixture.relaunched();
    relaunched
        .start(local(LocalTier::Small))
        .await
        .expect("the queue started");
    assert!(settled(&relaunched).await.ready);
}

// ---------------------------------------------------------------- audit: several threads

/// Starts and cancels arriving together on several threads: whatever order they land in, the
/// engines' restarts all finish, one model downloads at a time, the queue ends with nothing
/// waiting and the folder free, and Start still works.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn starts_and_cancels_on_several_threads_leave_the_setup_usable() {
    for round in 0..60 {
        let fixture = Fixture::new();
        let (one, other, canceller) = (
            Arc::clone(&fixture.setup),
            Arc::clone(&fixture.setup),
            Arc::clone(&fixture.setup),
        );

        let first = tokio::spawn(async move { one.start(local(LocalTier::Small)).await });
        let cancel = tokio::spawn(async move {
            for _ in 0..round % 7 {
                tokio::task::yield_now().await;
            }
            canceller.cancel().await
        });
        let second = tokio::spawn(async move { other.start(local(LocalTier::Large)).await });
        for outcome in [first, second] {
            match within("a start", outcome).await.unwrap() {
                Ok(_) | Err(SetupError::Refused(_)) => {}
                Err(other) => panic!("round {round}: {other:?}"),
            }
        }
        within("the cancel", cancel)
            .await
            .unwrap()
            .expect("the state");

        within("the last cancel", fixture.setup.cancel())
            .await
            .expect("the state");
        let state = fixture.settled().await;
        eventually("the restarts' end", || fixture.engines.settled()).await;
        assert!(
            state
                .items
                .iter()
                .all(|item| !matches!(item.state, Waiting | Downloading)),
            "round {round}: {state:?}"
        );
        assert!(!fixture.busy(), "round {round}");
        assert_eq!(fixture.engines.interrupted(), 0, "round {round}");
        assert_eq!(fixture.files.downloading(), None, "round {round}");
        // Panics if two models ever downloaded at once.
        fixture.files.downloads();

        fixture.start(local(LocalTier::Small)).await;
        assert!(fixture.settled().await.ready, "round {round}");
        fixture.files.downloads();
    }
}

/// Settings → Local models and the first-run screen asked at the same moment, on two threads,
/// through the one models folder: at least one of them is refused (409), and never do two
/// models download at once, which would lose the first one's Cancel in the real folder.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_local_models_download_and_a_start_at_once_never_download_together() {
    for round in 0..200 {
        let fixture = Fixture::new();
        fixture.files.hold();
        let local_models = LocalModelsService::new(
            fixture.files.shared(),
            Arc::clone(&fixture.llm),
            fixture.engines.shared(),
        );
        let (models, setup) = (Arc::clone(&local_models), Arc::clone(&fixture.setup));

        let downloading = tokio::spawn(async move { models.download(large().key).await });
        let starting = tokio::spawn(async move { setup.start(AN_API).await });
        let downloaded = within("the download's answer", downloading).await.unwrap();
        let started = within("the start's answer", starting).await.unwrap();

        let refused_download = match &downloaded {
            Ok(_) => false,
            Err(LocalModelsError::Refused(refused)) if refused.status == 409 => true,
            Err(other) => panic!("round {round}: {other:?}"),
        };
        let refused_start = match &started {
            Ok(_) => false,
            Err(SetupError::Refused(refused)) if refused.status == 409 => true,
            Err(other) => panic!("round {round}: {other:?}"),
        };
        assert!(
            refused_download || refused_start,
            "round {round}: both were let through the one folder: {downloaded:?} and \
             {started:?}"
        );

        // Let whatever runs end, then look at what the folder saw.
        fixture.files.release_all();
        fixture.settled().await;
        eventually("the folder idle", || {
            fixture.files.downloading().is_none() && !fixture.busy()
        })
        .await;
        fixture.files.downloads();
        local_models.close().await;
    }
}

/// The same for Settings → Voice: a download asked there and a Start, at the same moment on two
/// threads, never download together through the one folder. Both refused is fine.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_voice_download_and_a_start_at_once_never_download_together() {
    for round in 0..400 {
        let fixture = Fixture::new();
        fixture.files.hold();
        let (speech, setup) = (Arc::clone(&fixture.speech), Arc::clone(&fixture.setup));

        let downloading = tokio::spawn(async move { speech.download(BASE_Q8_KEY, false).await });
        // The download reads more before its look at the folder than the start does: the
        // start is held back by a few steps, more each round, so the two looks meet.
        let starting = tokio::spawn(async move {
            for _ in 0..round % 40 {
                tokio::task::yield_now().await;
            }
            setup.start(AN_API).await
        });
        let downloaded = within("the download's answer", downloading).await.unwrap();
        let started = within("the start's answer", starting).await.unwrap();

        let refused_download = match &downloaded {
            Ok(_) => false,
            Err(SpeechServiceError::Settings(refused)) if refused.status == 409 => true,
            Err(other) => panic!("round {round}: {other:?}"),
        };
        let refused_start = match &started {
            Ok(_) => false,
            Err(SetupError::Refused(refused)) if refused.status == 409 => true,
            Err(other) => panic!("round {round}: {other:?}"),
        };
        assert!(
            refused_download || refused_start,
            "round {round}: both were let through the one folder: {started:?}"
        );

        // Let whatever runs end, then look at what the folder saw.
        fixture.files.release_all();
        fixture.settled().await;
        eventually("the folder idle", || {
            fixture.files.downloading().is_none() && !fixture.busy()
        })
        .await;
        // Panics if two models ever downloaded at once.
        fixture.files.downloads();
        fixture.speech.close().await;
    }
}

// ---------------------------------------------------------------- audit: a refused Start

/// A queue that stopped on a failure, as the screen shows it: Kokoro failed with its message.
async fn a_queue_that_failed(fixture: &Fixture) -> SetupState {
    fixture
        .files
        .fail(KOKORO, refused(502, "Hugging Face is unavailable."));
    fixture.start(local(LocalTier::Small)).await;
    let failed = fixture.settled().await;
    assert_eq!(
        states(&failed),
        [
            (SMALL_Q8_KEY, Done),
            (KOKORO_KEY, Failed),
            (small().key, Needed)
        ]
    );
    assert_eq!(
        item(&failed, KOKORO_KEY).error.as_deref(),
        Some("Hugging Face is unavailable.")
    );
    failed
}

/// "Try again" refused because a download appeared meanwhile (the second look): the screen
/// keeps what the last queue left, the failed model and its message, as Python did.
#[tokio::test]
async fn a_start_refused_at_the_second_look_keeps_the_last_queues_items() {
    let fixture = Fixture::new();
    let failed = a_queue_that_failed(&fixture).await;
    let files = Arc::clone(&fixture.files);
    let once = AtomicBool::new(false);
    fixture.probe.on_disk_read(move || {
        if !once.swap(true, Ordering::SeqCst) {
            files.begin_elsewhere(large().model_id);
        }
    });

    let answer = refusal(fixture.setup.start(local(LocalTier::Small)).await);

    assert_eq!(answer, refused(409, BUSY));
    fixture.files.end_elsewhere();
    assert_eq!(fixture.state().await, failed);
    assert!(!fixture.busy());

    // And "Try again" then resumes it.
    fixture.start(local(LocalTier::Small)).await;
    assert!(fixture.settled().await.ready);
}

/// "Try again" whose answer could not be read (the settings failed): the same.
#[tokio::test]
async fn a_start_whose_answer_fails_keeps_the_last_queues_items() {
    let fixture = Fixture::new();
    let failed = a_queue_that_failed(&fixture).await;
    fixture.store.fail(true);

    let answer = fixture.setup.start(local(LocalTier::Small)).await;

    assert!(matches!(answer, Err(SetupError::Storage(_))), "{answer:?}");
    fixture.store.fail(false);
    turns().await;
    assert_eq!(fixture.state().await, failed);
    assert!(!fixture.busy());
    assert_eq!(fixture.files.downloads(), [SMALL_Q8, KOKORO]);

    fixture.start(local(LocalTier::Small)).await;
    assert!(fixture.settled().await.ready);
}
