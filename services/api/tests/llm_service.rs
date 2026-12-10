//! `vt_api::services::llm` is the Python api's `LlmService`
//! (`services/api/src/vt_api/services/llm.py`).
//!
//! The first tests translate `tests/unit/test_llm_service.py` and keep its names (without the
//! `test_` prefix): a parametrised test checks each of its cases in turn, each on a fresh service.
//! The fakes are in `support`: Python's `ScriptedModel`, `ScriptedFactory`, `MemoryRepository`,
//! `YieldingRepository` (`Pace::Yielding`) and `WarmUps`. Where Python checks log records with
//! `caplog`, the logs are captured with `tracing-subscriber` while the call runs; the logger
//! `vt_api.services.llm` is the target `vt_api::services::llm`.
//!
//! Python shortens the connection test's timeout with `monkeypatch`; here the timeout is a
//! constant and the tests that wait for it run on tokio's paused clock instead. The rest are new:
//! the timeout's message and length, how a reply is trimmed, changes made on several threads at
//! once, a store that fails, and the service calls the Python tests leave to the domain tests.

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use support::{
    After, BROKEN_STORE, BrokenStore, MemoryRepository, Pace, ScriptedFactory, WarmUps, are_same,
    capture, capture_into, is_same, reply, sequential_ids,
};
use vt_api::domain::llm::{
    ChatMessage, LlmConfig, ProviderConfig, ProviderError, ProviderErrorReason, READ_ONLY_MESSAGE,
    ResolvedTask, Role, SavedLlmSettings, SettingsError, TaskAssignment, environment_config,
    presets,
};
use vt_api::ports::StorageError;
use vt_api::ports::llm::LlmConfigRepository;
use vt_api::secret::Secret;
use vt_api::services::ServiceError;
use vt_api::services::llm::{
    LlmDeps, LlmService, MAX_REPLY_CHARS, SessionModels, TEST_PROMPT, TEST_TIMEOUT, WarmUp, new_id,
};
use vt_contracts::learner::Source;
use vt_contracts::llm::LlmTask::{Conversation, Corrections, Material, Notes};
use vt_contracts::llm::ProviderKind::{Anthropic, OllamaCloud, Openai, OpenaiCompatible};
use vt_contracts::llm::{
    ConnectionTestResult, ENVIRONMENT_PROVIDER_ID, LlmSettingsView, LlmTask, ProviderConnection,
    ProviderCreate, ProviderKind, ProviderUpdate, RegisteredProviderView, TaskInput,
    TaskTestRequest, TaskView,
};

/// Where the service logs (Python's logger `vt_api.services.llm`).
const LLM_LOGS: &str = "vt_api::services::llm";

const ENV_URL: &str = "http://llm:8080/v1";
const ENV_MODEL: &str = "gemma-3-4b-it-q4";
const ANTHROPIC_URL: &str = "https://api.anthropic.com";
const OLLAMA_CLOUD_URL: &str = "https://ollama.com";

// Built, not literals: secret scanners flag key-like literals.
const KEY: &str = concat!("fake", "fake", "fake", "3456");
const OTHER_KEY: &str = concat!("fake", "fake", "fake", "7890");
const ENV_KEY: &str = concat!("envy", "envy", "envy", "2468");

/// What a connection test reports when the reply does not come in time.
const TIMED_OUT: &str = "No complete reply within 60 s.";

// ---------------------------------------------------------------- values

fn secret(value: &str) -> Secret {
    Secret::new(value.to_owned())
}

fn environment() -> LlmConfig {
    environment_config(
        OpenaiCompatible,
        ENV_URL,
        ENV_MODEL,
        Secret::default(),
        None,
    )
}

fn environment_provider() -> RegisteredProviderView {
    RegisteredProviderView {
        id: ENVIRONMENT_PROVIDER_ID.to_owned(),
        name: "OpenAI-compatible (environment)".to_owned(),
        kind: OpenaiCompatible,
        base_url: ENV_URL.to_owned(),
        api_key_set: false,
        api_key_hint: None,
        from_environment: true,
    }
}

fn on(task: LlmTask, provider_id: &str, model: &str) -> TaskView {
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

fn default_tasks() -> Vec<TaskView> {
    vec![
        on(Conversation, ENVIRONMENT_PROVIDER_ID, ENV_MODEL),
        following(Corrections),
        following(Notes),
        following(Material),
    ]
}

fn create(name: &str, kind: ProviderKind, base_url: &str, api_key: Option<&str>) -> ProviderCreate {
    ProviderCreate {
        name: name.to_owned(),
        kind,
        base_url: base_url.to_owned(),
        api_key: api_key.map(str::to_owned),
    }
}

fn anthropic_at_work() -> ProviderCreate {
    create("Anthropic at work", Anthropic, ANTHROPIC_URL, Some(KEY))
}

fn ollama_cloud() -> ProviderCreate {
    create(
        "Ollama Cloud",
        OllamaCloud,
        OLLAMA_CLOUD_URL,
        Some(OTHER_KEY),
    )
}

fn task_input(provider_id: &str, model: &str) -> TaskInput {
    TaskInput {
        provider_id: Some(provider_id.to_owned()),
        model: Some(model.to_owned()),
        same_as_conversation: false,
    }
}

fn same_as_conversation() -> TaskInput {
    TaskInput {
        provider_id: None,
        model: None,
        same_as_conversation: true,
    }
}

fn test_request(provider_id: &str, model: &str) -> TaskTestRequest {
    TaskTestRequest {
        provider_id: provider_id.to_owned(),
        model: model.to_owned(),
    }
}

fn reach(kind: ProviderKind, base_url: &str, model: &str, api_key: &str) -> ProviderConfig {
    ProviderConfig {
        kind,
        base_url: base_url.to_owned(),
        model: model.to_owned(),
        api_key: secret(api_key),
    }
}

fn resolved(provider_id: &str, provider_name: &str, config: ProviderConfig) -> ResolvedTask {
    ResolvedTask {
        provider_id: provider_id.to_owned(),
        provider_name: provider_name.to_owned(),
        config,
    }
}

fn assignment(provider_id: &str, model: &str) -> TaskAssignment {
    TaskAssignment {
        provider_id: provider_id.to_owned(),
        model: model.to_owned(),
    }
}

/// Settings saved past the service: no provider, `tasks` on providers that may be gone.
fn saved_tasks(tasks: &[(LlmTask, &str, &str)]) -> SavedLlmSettings {
    SavedLlmSettings {
        providers: Vec::new(),
        tasks: tasks
            .iter()
            .map(|(task, provider_id, model)| (*task, assignment(provider_id, model)))
            .collect(),
    }
}

fn provider_error(reason: ProviderErrorReason, message: &str) -> ProviderError {
    ProviderError {
        reason,
        message: message.to_owned(),
    }
}

fn test_prompt() -> ChatMessage {
    ChatMessage {
        role: Role::User,
        content: TEST_PROMPT.to_owned(),
    }
}

fn dangling_warning(task: LlmTask) -> String {
    format!(
        "The saved {task} task used a provider that no longer exists: it follows the defaults \
         until you choose another"
    )
}

fn ids(view: &LlmSettingsView) -> Vec<&str> {
    view.providers.iter().map(|p| p.id.as_str()).collect()
}

fn models_of(calls: &[ProviderConfig]) -> Vec<&str> {
    calls.iter().map(|config| config.model.as_str()).collect()
}

fn keys_of(calls: &[ProviderConfig]) -> Vec<&str> {
    calls.iter().map(|config| config.api_key.expose()).collect()
}

/// The settings error a call failed with.
fn settings_error<T: std::fmt::Debug>(result: Result<T, ServiceError>) -> SettingsError {
    match result {
        Err(ServiceError::Settings(error)) => error,
        other => panic!("a settings error, not {other:?}"),
    }
}

/// `future`, failing instead of hanging if the service never gives up on a reply: on the paused
/// clock, this guard's timer is the one the runtime jumps to.
async fn gives_up<F: std::future::Future>(future: F) -> F::Output {
    tokio::time::timeout(TEST_TIMEOUT * 2, future)
        .await
        .expect("the connection test gives up by itself")
}

fn assert_broken(error: &StorageError) {
    assert!(matches!(error, StorageError::Closed), "{error:?}");
    assert_eq!(error.to_string(), BROKEN_STORE);
}

fn assert_broken_service<T: std::fmt::Debug>(what: &str, result: Result<T, ServiceError>) {
    match result {
        Err(ServiceError::Storage(error)) => {
            assert_broken(&error);
            assert_eq!(
                ServiceError::Storage(error).to_string(),
                BROKEN_STORE,
                "{what}"
            );
        }
        other => panic!("{what}: a storage error, not {other:?}"),
    }
}

// ---------------------------------------------------------------- the service

fn deps(
    repository: Arc<dyn LlmConfigRepository>,
    factory: &Arc<ScriptedFactory>,
    environment: LlmConfig,
    warm_up: Option<WarmUp>,
) -> LlmDeps {
    LlmDeps {
        repository,
        chat_models: factory.clone(),
        environment,
        new_id: sequential_ids(),
        warm_up,
    }
}

/// Python's `_service`: ids `p1`, `p2`… in creation order.
fn service_over(
    repository: &Arc<MemoryRepository>,
    factory: &Arc<ScriptedFactory>,
    environment: LlmConfig,
    warm_up: Option<WarmUp>,
) -> LlmService {
    LlmService::new(deps(repository.clone(), factory, environment, warm_up))
}

/// The Python fixtures `repository`, `factory`, `warm_ups` and `service` (or `local_service`).
struct Fixture {
    repository: Arc<MemoryRepository>,
    factory: Arc<ScriptedFactory>,
    warm_ups: Arc<WarmUps>,
    service: LlmService,
}

impl Fixture {
    /// `service`: the environment's provider is `ENV_URL` with `ENV_MODEL` and no key.
    fn new() -> Self {
        Self::on(environment())
    }

    fn on(environment: LlmConfig) -> Self {
        Self::over(MemoryRepository::new(), environment, false)
    }

    /// `local_service`: "This computer" is the environment's provider, with warm-ups.
    fn local() -> Self {
        Self::over(MemoryRepository::new(), this_computer(), true)
    }

    fn over(repository: Arc<MemoryRepository>, environment: LlmConfig, warm: bool) -> Self {
        let factory = ScriptedFactory::new();
        let warm_ups = WarmUps::new();
        let warm_up = warm.then(|| warm_ups.warm_up());
        let service = service_over(&repository, &factory, environment, warm_up);
        Self {
            repository,
            factory,
            warm_ups,
            service,
        }
    }

    async fn add(&self, provider: &ProviderCreate) -> LlmSettingsView {
        self.service
            .add_provider(provider)
            .await
            .unwrap_or_else(|error| panic!("{} is added: {error}", provider.name))
    }

    async fn assign(&self, task: LlmTask, input: &TaskInput) -> LlmSettingsView {
        self.service
            .assign_task(task, input)
            .await
            .unwrap_or_else(|error| panic!("{task} is assigned: {error}"))
    }

    async fn view(&self) -> LlmSettingsView {
        self.service.view().await.expect("the view")
    }

    async fn session_models(&self) -> SessionModels {
        self.service
            .session_models()
            .await
            .expect("the session models")
    }

    async fn test(&self, provider_id: &str, model: &str) -> ConnectionTestResult {
        self.service
            .test(&test_request(provider_id, model))
            .await
            .expect("a test result")
    }

    /// The conversation's assignment as the repository holds it; `None` when it holds none.
    fn stored_conversation(&self) -> Option<TaskAssignment> {
        self.repository
            .saved()
            .and_then(|saved| saved.tasks.get(&Conversation).cloned())
    }

    /// What the next conversation runs on, and what the settings show, once the api starts again
    /// with `new_environment()` on the same saved settings.
    async fn conversation_after_a_restart(&self) -> (ResolvedTask, TaskView) {
        let restarted = service_over(&self.repository, &self.factory, new_environment(), None);
        let models = restarted
            .session_models()
            .await
            .expect("the session models");
        let shown = restarted.view().await.expect("the view").tasks[0].clone();
        (models.conversation_task, shown)
    }
}

// ---------------------------------------------------------------- test_llm_service.py

#[test]
fn presets_are_the_catalogue() {
    assert_eq!(LlmService::presets(), presets().to_vec());
}

#[tokio::test]
async fn environment_applies_until_something_is_saved() {
    let fixture = Fixture::new();

    let view = fixture.view().await;

    assert_eq!(view.source, Source::Environment);
    assert_eq!(view.providers, vec![environment_provider()]);
    assert_eq!(view.tasks, default_tasks());
}

/// The environment's key stays in the environment.
#[tokio::test]
async fn a_new_provider_is_saved_without_the_environment_provider() {
    let fixture = Fixture::on(environment_config(
        OpenaiCompatible,
        ENV_URL,
        ENV_MODEL,
        secret(ENV_KEY),
        None,
    ));

    let view = fixture.add(&anthropic_at_work()).await;

    assert_eq!(view.source, Source::Saved);
    assert_eq!(ids(&view), [ENVIRONMENT_PROVIDER_ID, "p1"]);
    assert_eq!(view, fixture.view().await);
    let saved = fixture.repository.saved().expect("saved settings");
    let stored: Vec<(&str, &str)> = saved
        .providers
        .iter()
        .map(|p| (p.id.as_str(), p.api_key.expose()))
        .collect();
    assert_eq!(stored, [("p1", KEY)]);
}

#[tokio::test]
async fn add_provider_rejects_a_missing_required_key() {
    let fixture = Fixture::new();
    let openai = create("OpenAI", Openai, "https://api.openai.com/v1", None);

    let error = fixture
        .service
        .add_provider(&openai)
        .await
        .expect_err("refused");

    assert_eq!(error.to_string(), "OpenAI needs an API key.");
    assert_eq!(
        settings_error::<()>(Err(error)),
        SettingsError::Invalid("OpenAI needs an API key.".to_owned())
    );
    assert_eq!(fixture.repository.saved(), None);
}

/// One key, entered once, serves two models of the same provider.
#[tokio::test]
async fn session_models_builds_one_model_per_task() {
    let fixture = Fixture::new();
    fixture.add(&anthropic_at_work()).await;
    fixture
        .assign(Conversation, &task_input("p1", "sonnet"))
        .await;
    fixture
        .assign(Corrections, &task_input("p1", "haiku"))
        .await;

    let models = fixture.session_models().await;

    let calls = fixture.factory.calls();
    let mut built = models_of(&calls);
    built.sort_unstable();
    assert_eq!(built, ["haiku", "sonnet"]);
    assert_eq!(keys_of(&calls), [KEY, KEY]);
    assert!(is_same(
        &models.conversation,
        &fixture.factory.built_for("sonnet")
    ));
    assert!(is_same(
        &models.corrections,
        &fixture.factory.built_for("haiku")
    ));
    assert_eq!(
        models.conversation_task,
        resolved(
            "p1",
            "Anthropic at work",
            reach(Anthropic, ANTHROPIC_URL, "sonnet", KEY)
        )
    );
    assert_eq!(
        models.corrections_task,
        resolved(
            "p1",
            "Anthropic at work",
            reach(Anthropic, ANTHROPIC_URL, "haiku", KEY)
        )
    );
    assert!(models.corrections_differs);
}

#[tokio::test]
async fn session_models_same_pair() {
    let cases = [
        ("same-as-conversation", Some(same_as_conversation())),
        ("same-pair-chosen", Some(task_input("p1", "sonnet"))),
        ("nothing-saved", None),
    ];
    for (case, corrections) in cases {
        let fixture = Fixture::new();
        if let Some(corrections) = corrections {
            fixture.add(&anthropic_at_work()).await;
            fixture
                .assign(Conversation, &task_input("p1", "sonnet"))
                .await;
            fixture.assign(Corrections, &corrections).await;
        }

        let models = fixture.session_models().await;

        assert!(!models.corrections_differs, "{case}");
        assert_eq!(models.corrections_task, models.conversation_task, "{case}");
        let calls = fixture.factory.calls();
        let built: BTreeSet<&str> = models_of(&calls).into_iter().collect();
        assert_eq!(
            built,
            BTreeSet::from([models.conversation_task.config.model.as_str()]),
            "{case}"
        );
        assert!(
            are_same(&models.corrections, &models.conversation),
            "{case}: one model serves both"
        );
    }
}

/// The same model name on two providers is two pairs.
#[tokio::test]
async fn session_models_differ_by_provider_alone() {
    let fixture = Fixture::new();
    fixture.add(&anthropic_at_work()).await;
    fixture.add(&ollama_cloud()).await;
    fixture
        .assign(Conversation, &task_input("p1", "shared"))
        .await;
    fixture
        .assign(Corrections, &task_input("p2", "shared"))
        .await;

    let models = fixture.session_models().await;

    assert!(models.corrections_differs);
    assert_eq!(models.corrections_task.provider_id, "p2");
}

// ---------------------------------------------------------------- local mode: the warm-up

const LOCAL_URL: &str = "http://127.0.0.1:41234/v1";
const LOCAL_KEY: &str = concat!("rout", "rout", "rout", "1357");
const LOCAL_MODEL: &str = "gemma-3-4b-it";

/// The environment's provider in local mode: the router, with chat-medium's alias.
fn this_computer() -> LlmConfig {
    environment_config(
        OpenaiCompatible,
        LOCAL_URL,
        LOCAL_MODEL,
        secret(LOCAL_KEY),
        Some("This computer"),
    )
}

/// Spec: "When a conversation starts on a local model, the api asks the router to load it, so
/// the first reply is not slowed by loading." Each start asks: the router may have dropped it for
/// another since.
#[tokio::test]
async fn session_models_warms_up_the_local_model() {
    let fixture = Fixture::local();

    let models = fixture.session_models().await;

    assert_eq!(fixture.warm_ups.models(), [LOCAL_MODEL]);
    assert_eq!(
        (
            models.conversation_task.provider_id.as_str(),
            models.conversation_task.provider_name.as_str()
        ),
        (ENVIRONMENT_PROVIDER_ID, "This computer")
    );

    fixture
        .assign(
            Conversation,
            &task_input(ENVIRONMENT_PROVIDER_ID, "gemma-3-12b-it"),
        )
        .await;
    fixture.session_models().await;
    fixture.session_models().await;

    assert_eq!(
        fixture.warm_ups.models(),
        [LOCAL_MODEL, "gemma-3-12b-it", "gemma-3-12b-it"]
    );
}

/// The learner picked an API at first run: no local model to load.
#[tokio::test]
async fn a_conversation_on_a_saved_provider_warms_up_nothing() {
    let fixture = Fixture::local();
    fixture.add(&anthropic_at_work()).await;
    fixture
        .assign(Conversation, &task_input("p1", "sonnet"))
        .await;

    let models = fixture.session_models().await;

    assert_eq!(models.conversation_task.provider_id, "p1");
    assert_eq!(fixture.warm_ups.models(), Vec::<String>::new());
}

/// Only a conversation's start loads ahead: the note-taker's calls load on demand.
#[tokio::test]
async fn other_tasks_do_not_warm_up() {
    let fixture = Fixture::local();

    fixture.service.task_model(Notes).await.expect("notes");

    assert_eq!(fixture.warm_ups.models(), Vec::<String>::new());
}

/// Review Focus 3: a model too big for the GPU, or a router that is down. The conversation still
/// starts, and its replies show the provider's error themselves; the warm-up's failure is logged,
/// never raised.
///
/// Python's third case raises a `RuntimeError`; a Rust warm-up reports every failure as its
/// `Err` reason, so all three are reasons.
#[tokio::test]
async fn warm_up_failure_does_not_block_the_conversation() {
    let cases = [
        (
            "load-error",
            "The provider failed (HTTP 500): model name=x failed to load",
        ),
        (
            "router-down",
            "router could not start (llama-server): Exec format error.",
        ),
        ("any-exception", "an unexpected failure"),
    ];
    for (case, reason) in cases {
        let fixture = Fixture::local();
        fixture.warm_ups.fail_with(reason);

        let (models, logs) = capture(fixture.service.session_models()).await;
        let models = models.unwrap_or_else(|error| panic!("{case}: the session starts: {error}"));

        assert_eq!(fixture.warm_ups.models(), [LOCAL_MODEL], "{case}");
        assert!(
            is_same(
                &models.conversation,
                &fixture.factory.built_for(LOCAL_MODEL)
            ),
            "{case}"
        );
        let text = reply(&models.conversation, vec![test_prompt()])
            .await
            .unwrap_or_else(|error| panic!("{case}: a reply: {error}"));
        assert!(!text.is_empty(), "{case}");
        let warnings = logs.warnings_from(LLM_LOGS);
        assert_eq!(warnings.len(), 1, "{case}: {warnings:?}");
        assert!(warnings[0].text.contains(LOCAL_MODEL), "{case}");
        let expected = format!(
            "Could not load the local model {LOCAL_MODEL} ahead of the conversation: {reason}"
        );
        assert!(
            warnings[0].text.contains(&expected),
            "{case}: {:?} holds {expected:?}",
            warnings[0].text
        );
    }
}

/// With nothing saved, Notes runs where the conversation runs: the environment's provider and
/// `VT_LLM_MODEL`. Assigned to a registered provider, it runs there, with that provider's key; the
/// change applies from the next call.
#[tokio::test]
async fn task_model_follows_conversation() {
    let fixture = Fixture::new();

    let default = fixture.service.task_model(Notes).await.expect("notes");

    assert_eq!(default.task.provider_id, ENVIRONMENT_PROVIDER_ID);
    assert_eq!(default.task.config.model, ENV_MODEL);
    assert!(is_same(
        &default.model,
        &fixture.factory.built_for(ENV_MODEL)
    ));

    fixture.add(&anthropic_at_work()).await;
    fixture.assign(Notes, &task_input("p1", "haiku")).await;
    let assigned = fixture.service.task_model(Notes).await.expect("notes");

    assert_eq!(
        assigned.task,
        resolved(
            "p1",
            "Anthropic at work",
            reach(Anthropic, ANTHROPIC_URL, "haiku", KEY)
        )
    );
    assert!(is_same(
        &assigned.model,
        &fixture.factory.built_for("haiku")
    ));
}

/// A task left on "Same as conversation" follows it wherever it goes, with one model.
#[tokio::test]
async fn task_model_follows_a_conversation_moved_elsewhere() {
    for task in [Notes, Material] {
        let fixture = Fixture::new();
        fixture.add(&anthropic_at_work()).await;
        fixture
            .assign(Conversation, &task_input("p1", "sonnet"))
            .await;

        let model = fixture.service.task_model(task).await.expect("the model");

        assert_eq!(
            model.task,
            resolved(
                "p1",
                "Anthropic at work",
                reach(Anthropic, ANTHROPIC_URL, "sonnet", KEY)
            ),
            "{task}"
        );
        assert_eq!(
            fixture.factory.calls(),
            std::slice::from_ref(&model.task.config),
            "{task}"
        );
        assert!(is_same(&model.model, &fixture.factory.built()[0]), "{task}");
    }
}

/// Material on its own provider does not move Notes, which still follows the conversation.
#[tokio::test]
async fn task_model_of_one_task_ignores_the_others() {
    let fixture = Fixture::new();
    fixture.add(&ollama_cloud()).await;
    fixture
        .assign(Material, &task_input("p1", "gpt-oss:120b"))
        .await;

    let notes = fixture.service.task_model(Notes).await.expect("notes");
    let material = fixture
        .service
        .task_model(Material)
        .await
        .expect("material");

    assert_eq!(
        (
            notes.task.provider_id.as_str(),
            notes.task.config.model.as_str()
        ),
        (ENVIRONMENT_PROVIDER_ID, ENV_MODEL)
    );
    assert_eq!(
        (
            material.task.provider_id.as_str(),
            material.task.config.model.as_str()
        ),
        ("p1", "gpt-oss:120b")
    );
}

/// A saved row pointing at a provider that is no longer there (deleted from another window, a
/// hand-edited database) is not an error for the worker: the task follows the conversation, with
/// the same warning every other read gives.
#[tokio::test]
async fn task_model_of_a_task_whose_provider_is_gone_follows_the_conversation() {
    for task in [Notes, Material] {
        let fixture = Fixture::new();
        fixture
            .repository
            .put(Some(saved_tasks(&[(task, "gone", "m")])));

        let (model, logs) = capture(fixture.service.task_model(task)).await;
        let model = model.expect("the model");

        assert_eq!(
            (
                model.task.provider_id.as_str(),
                model.task.config.model.as_str()
            ),
            (ENVIRONMENT_PROVIDER_ID, ENV_MODEL),
            "{task}"
        );
        let warnings = logs.warnings();
        assert_eq!(warnings.len(), 1, "{task}: {warnings:?}");
        assert!(warnings[0].text.contains(task.as_str()), "{task}");
        assert!(
            warnings[0].text.contains(&dangling_warning(task)),
            "{task}: {:?}",
            warnings[0].text
        );
    }
}

/// Deleting the provider Notes runs on is refused while Notes uses it; once Notes is back on
/// "Same as conversation", the provider can go and Notes runs on the conversation's.
#[tokio::test]
async fn a_provider_notes_runs_on_is_kept_until_notes_moves() {
    let fixture = Fixture::new();
    fixture.add(&anthropic_at_work()).await;
    fixture.assign(Notes, &task_input("p1", "haiku")).await;

    let refused = settings_error(fixture.service.remove_provider("p1").await);
    assert!(
        matches!(&refused, SettingsError::InUse { tasks, .. } if tasks == &[Notes]),
        "{refused:?}"
    );
    assert_eq!(
        fixture
            .service
            .task_model(Notes)
            .await
            .expect("notes")
            .task
            .provider_id,
        "p1"
    );

    fixture.assign(Notes, &same_as_conversation()).await;
    fixture
        .service
        .remove_provider("p1")
        .await
        .expect("removed");

    let moved = fixture.service.task_model(Notes).await.expect("notes");
    assert_eq!(
        (
            moved.task.provider_id.as_str(),
            moved.task.config.model.as_str()
        ),
        (ENVIRONMENT_PROVIDER_ID, ENV_MODEL)
    );
}

/// Which task of a conversation's models to look at.
type Pick = fn(&SessionModels) -> &ResolvedTask;

/// One rule resolves every task: what a conversation runs on is what `task_model` says.
#[tokio::test]
async fn task_model_agrees_with_session_models() {
    let cases: [(LlmTask, Pick); 2] = [
        (Conversation, |models| &models.conversation_task),
        (Corrections, |models| &models.corrections_task),
    ];
    for (task, pick) in cases {
        let fixture = Fixture::new();
        fixture.add(&anthropic_at_work()).await;
        fixture
            .assign(Conversation, &task_input("p1", "sonnet"))
            .await;
        fixture
            .assign(Corrections, &task_input("p1", "haiku"))
            .await;

        let model = fixture.service.task_model(task).await.expect("the model");
        let models = fixture.session_models().await;

        assert_eq!(&model.task, pick(&models), "{task}");
    }
}

/// Nothing is cached: a change in Settings reaches the worker's next call.
#[tokio::test]
async fn task_model_builds_a_model_on_each_call() {
    let fixture = Fixture::new();

    fixture.service.task_model(Notes).await.expect("notes");
    fixture.service.task_model(Notes).await.expect("notes");

    assert_eq!(fixture.factory.calls().len(), 2);
    let built = fixture.factory.built();
    assert!(!Arc::ptr_eq(&built[0], &built[1]));
}

/// The worker logs and reports what it ran on; the key must not come along.
#[tokio::test]
async fn task_model_never_shows_the_key() {
    let fixture = Fixture::new();
    fixture.add(&anthropic_at_work()).await;
    fixture.assign(Notes, &task_input("p1", "haiku")).await;

    let model = fixture.service.task_model(Notes).await.expect("notes");

    assert_eq!(model.task.config.api_key.expose(), KEY);
    assert!(!format!("{model:?}").contains(KEY));
    assert!(!format!("{model:#?}").contains(KEY));
    assert!(!format!("{:?}", model.task).contains(KEY));
}

#[tokio::test]
async fn provider_models_use_the_saved_key() {
    let fixture = Fixture::new();
    fixture.add(&anthropic_at_work()).await;

    let models = fixture
        .service
        .provider_models("p1")
        .await
        .expect("the models");

    assert_eq!(models, ["a", "b"]);
    assert_eq!(
        fixture.factory.calls(),
        [reach(Anthropic, ANTHROPIC_URL, "", KEY)]
    );
}

#[tokio::test]
async fn an_unsaved_connection_reuses_the_key_of_its_provider() {
    let fixture = Fixture::new();
    fixture.add(&anthropic_at_work()).await;

    fixture
        .service
        .list_models(&ProviderConnection {
            kind: Anthropic,
            base_url: ANTHROPIC_URL.to_owned(),
            api_key: None,
            provider_id: Some("p1".to_owned()),
        })
        .await
        .expect("the models");
    fixture
        .service
        .list_models(&ProviderConnection {
            kind: Anthropic,
            base_url: ANTHROPIC_URL.to_owned(),
            api_key: None,
            provider_id: None,
        })
        .await
        .expect("the models");

    assert_eq!(keys_of(&fixture.factory.calls()), [KEY, ""]);
}

#[tokio::test]
async fn test_uses_the_saved_key_of_that_provider() {
    let fixture = Fixture::new();
    fixture.add(&anthropic_at_work()).await;
    fixture.add(&ollama_cloud()).await;
    let before = fixture.view().await;
    let saves = fixture.repository.saves();

    let result = fixture.test("p2", "gpt-oss:120b").await;

    assert!(result.ok);
    assert_eq!(result.reply.as_deref(), Some("Hello there!"));
    assert!(result.latency_ms.is_some());
    assert_eq!(result.error, None);
    assert_eq!(
        fixture.factory.calls(),
        [reach(
            OllamaCloud,
            OLLAMA_CLOUD_URL,
            "gpt-oss:120b",
            OTHER_KEY
        )]
    );
    assert_eq!(fixture.view().await, before); // testing saves nothing
    assert_eq!(fixture.repository.saves(), saves);
}

#[tokio::test]
async fn test_of_an_unknown_provider_raises() {
    let fixture = Fixture::new();

    let error = fixture
        .service
        .test(&test_request("p9", "m"))
        .await
        .expect_err("an unknown provider");

    assert_eq!(error.to_string(), "No provider with id p9.");
    assert_eq!(
        settings_error::<()>(Err(error)),
        SettingsError::UnknownProvider("p9".to_owned())
    );
    assert_eq!(fixture.factory.calls(), []);
}

#[tokio::test]
async fn connection_test_reports_provider_errors() {
    let fixture = Fixture::new();
    fixture.factory.script(|script| {
        script.error = Some(provider_error(
            ProviderErrorReason::Auth,
            "The provider rejected the API key (HTTP 401).",
        ));
    });

    let result = fixture.test(ENVIRONMENT_PROVIDER_ID, "m").await;

    assert!(!result.ok);
    assert_eq!(
        result.error.as_deref(),
        Some("The provider rejected the API key (HTTP 401).")
    );
    assert_eq!(
        result,
        ConnectionTestResult {
            ok: false,
            latency_ms: None,
            reply: None,
            error: Some("The provider rejected the API key (HTTP 401).".to_owned()),
        }
    );
}

/// Python shortens the timeout to 10 ms; here the model takes longer than the real timeout, on
/// the paused clock.
#[tokio::test(start_paused = true)]
async fn connection_test_gives_up_on_slow_models() {
    let fixture = Fixture::new();
    fixture
        .factory
        .script(|script| script.delay = TEST_TIMEOUT + Duration::from_secs(1));

    let result = fixture.test(ENVIRONMENT_PROVIDER_ID, "m").await;

    assert!(!result.ok);
    let error = result.error.expect("an error");
    assert!(error.contains("No complete reply"), "{error:?}");
}

#[tokio::test]
async fn reset_forgets_providers_keys_and_tasks() {
    let fixture = Fixture::new();
    fixture.add(&anthropic_at_work()).await;
    fixture
        .assign(Conversation, &task_input("p1", "sonnet"))
        .await;
    fixture
        .assign(Corrections, &task_input("p1", "haiku"))
        .await;

    let reset = fixture.service.reset().await.expect("reset");

    assert_eq!(reset.source, Source::Environment);
    assert_eq!(reset.providers, vec![environment_provider()]);
    assert_eq!(reset.tasks, default_tasks());
    assert_eq!(fixture.repository.saved(), None);
    assert_eq!(fixture.view().await, reset);
    assert_eq!(
        settings_error(fixture.service.provider_models("p1").await),
        SettingsError::UnknownProvider("p1".to_owned())
    );
}

#[tokio::test]
async fn tasks_whose_provider_is_gone_are_dropped_with_a_warning() {
    let fixture = Fixture::new();
    fixture
        .repository
        .put(Some(saved_tasks(&[(Corrections, "gone", "haiku")])));

    let (config, logs) = capture(fixture.service.config()).await;
    let config = config.expect("the config");

    assert_eq!(config.tasks(), environment().tasks());
    let warnings: Vec<_> = logs
        .lines()
        .into_iter()
        .filter(|line| line.level == "WARN")
        .collect();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].text.to_lowercase().contains("corrections"));
}

/// One warning each time the settings are read, whatever reads them: not one per task resolved,
/// and not zero after the first time.
#[tokio::test]
async fn a_dangling_task_warns_once_per_read() {
    let fixture = Fixture::new();
    fixture
        .repository
        .put(Some(saved_tasks(&[(Corrections, "gone", "haiku")])));
    let logs = support::Logs::default();

    capture_into(&logs, async {
        fixture.service.config().await.expect("the config");
        fixture.service.view().await.expect("the view");
        fixture
            .service
            .session_models()
            .await
            .expect("the session models");
        fixture
            .service
            .test(&test_request(ENVIRONMENT_PROVIDER_ID, "m"))
            .await
            .expect("a test result");
    })
    .await;

    let warnings = logs.warnings();
    assert_eq!(warnings.len(), 4, "{warnings:?}");
    assert!(
        warnings
            .iter()
            .all(|line| line.text.contains("corrections"))
    );
}

#[tokio::test]
async fn each_dangling_task_warns_on_its_own() {
    let fixture = Fixture::new();
    fixture.repository.put(Some(saved_tasks(&[
        (Conversation, "gone", "sonnet"),
        (Corrections, "gone", "haiku"),
    ])));

    let (config, logs) = capture(fixture.service.config()).await;
    let config = config.expect("the config");

    // The conversation is the environment's.
    assert_eq!(config.tasks(), environment().tasks());
    let messages: Vec<String> = logs.warnings().into_iter().map(|line| line.text).collect();
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert_eq!(
        messages
            .iter()
            .map(|m| m.contains("conversation"))
            .collect::<Vec<_>>(),
        [true, false]
    );
    assert_eq!(
        messages
            .iter()
            .map(|m| m.contains("corrections"))
            .collect::<Vec<_>>(),
        [false, true]
    );
}

#[tokio::test]
async fn the_next_change_saves_the_settings_without_the_dangling_task() {
    let fixture = Fixture::new();
    fixture
        .repository
        .put(Some(saved_tasks(&[(Corrections, "gone", "haiku")])));
    fixture.add(&anthropic_at_work()).await; // warns once, then saves without the task

    let (view, logs) = capture(fixture.service.view()).await;
    let view = view.expect("the view");

    let saved = fixture.repository.saved().expect("saved settings");
    assert!(!saved.tasks.contains_key(&Corrections));
    assert!(view.tasks[1].same_as_conversation);
    assert_eq!(logs.warnings(), []);
}

#[tokio::test]
async fn changes_made_at_once_are_all_kept() {
    let repository = MemoryRepository::paced(Pace::Yielding);
    let fixture = Fixture::over(repository, environment(), false);
    let (anthropic, ollama) = (anthropic_at_work(), ollama_cloud());
    let corrections = task_input(ENVIRONMENT_PROVIDER_ID, "m");

    let (anthropic, ollama, corrections) = tokio::join!(
        fixture.service.add_provider(&anthropic),
        fixture.service.add_provider(&ollama),
        fixture.service.assign_task(Corrections, &corrections),
    );
    anthropic.expect("added");
    ollama.expect("added");
    corrections.expect("assigned");

    let view = fixture.view().await;
    let mut names: Vec<&str> = view
        .providers
        .iter()
        .filter(|p| !p.from_environment)
        .map(|p| p.name.as_str())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["Anthropic at work", "Ollama Cloud"]);
    assert_eq!(view.tasks[1], on(Corrections, ENVIRONMENT_PROVIDER_ID, "m"));
}

#[tokio::test]
async fn a_name_taken_at_the_same_moment_is_a_duplicate() {
    let repository = MemoryRepository::paced(Pace::Yielding);
    let fixture = Fixture::over(repository, environment(), false);
    let again = ProviderCreate {
        name: "ANTHROPIC AT WORK".to_owned(),
        ..anthropic_at_work()
    };

    let first = anthropic_at_work();

    let (first, second) = tokio::join!(
        fixture.service.add_provider(&first),
        fixture.service.add_provider(&again),
    );

    let results = [first, second];
    let duplicates = results
        .iter()
        .filter(|result| {
            matches!(
                result,
                Err(ServiceError::Settings(SettingsError::Invalid(_)))
            )
        })
        .count();
    assert_eq!(duplicates, 1, "{results:?}");
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(fixture.view().await.providers.len(), 2);
}

// ---------------------------------------------------------------- the environment's default

/// `VT_LLM_MODEL` after the learner changes `.env` and starts the api again.
const NEW_ENV_MODEL: &str = "qwen3-8b-q4";

fn new_environment() -> LlmConfig {
    environment_config(
        OpenaiCompatible,
        ENV_URL,
        NEW_ENV_MODEL,
        Secret::default(),
        None,
    )
}

fn on_the_new_environment() -> (ResolvedTask, TaskView) {
    (
        resolved(
            ENVIRONMENT_PROVIDER_ID,
            "OpenAI-compatible (environment)",
            reach(OpenaiCompatible, ENV_URL, NEW_ENV_MODEL, ""),
        ),
        on(Conversation, ENVIRONMENT_PROVIDER_ID, NEW_ENV_MODEL),
    )
}

/// The first changes of `a_first_change_stores_no_conversation_task`.
#[derive(Debug, Clone, Copy)]
enum FirstChange {
    AddAProvider,
    CorrectionsOnAnotherModel,
    CorrectionsFollow,
}

impl FirstChange {
    async fn apply(self, fixture: &Fixture) -> LlmSettingsView {
        match self {
            FirstChange::AddAProvider => fixture.add(&anthropic_at_work()).await,
            FirstChange::CorrectionsOnAnotherModel => {
                fixture
                    .assign(Corrections, &task_input(ENVIRONMENT_PROVIDER_ID, "small"))
                    .await
            }
            FirstChange::CorrectionsFollow => {
                fixture.assign(Corrections, &same_as_conversation()).await
            }
        }
    }
}

/// With nothing saved, the conversation runs on the environment's provider and model. A first
/// change of any other kind leaves it there: it does not tie the conversation to today's
/// `VT_LLM_MODEL`, so a new one in `.env` applies after a restart.
#[tokio::test]
async fn a_first_change_stores_no_conversation_task() {
    for first_change in [
        FirstChange::AddAProvider,
        FirstChange::CorrectionsOnAnotherModel,
        FirstChange::CorrectionsFollow,
    ] {
        let fixture = Fixture::new();

        let view = first_change.apply(&fixture).await;

        assert_eq!(view.tasks[0], default_tasks()[0], "{first_change:?}"); // shown as before
        assert!(fixture.repository.saved().is_some(), "{first_change:?}");
        assert_eq!(fixture.stored_conversation(), None, "{first_change:?}");
        assert_eq!(
            fixture.conversation_after_a_restart().await,
            on_the_new_environment(),
            "{first_change:?}"
        );
    }
}

/// The spec's GPU-offload case: Conversation stays on the environment's provider, Corrections go
/// to the cloud. When `VT_LLM_MODEL` changes, the conversation runs on the new model, not on the
/// old one (which the local server may no longer serve); Corrections stay where they were put.
#[tokio::test]
async fn the_conversation_follows_vt_llm_model_with_corrections_in_the_cloud() {
    let fixture = Fixture::new();
    fixture.add(&ollama_cloud()).await;
    let view = fixture
        .assign(Corrections, &task_input("p1", "gpt-oss:120b"))
        .await;

    assert_eq!(view.tasks[0], default_tasks()[0]);
    let saved = fixture.repository.saved().expect("saved settings");
    assert_eq!(
        saved.tasks,
        BTreeMap::from([(Corrections, assignment("p1", "gpt-oss:120b"))])
    );

    let restarted = service_over(
        &fixture.repository,
        &fixture.factory,
        new_environment(),
        None,
    );
    let models = restarted
        .session_models()
        .await
        .expect("the session models");
    assert_eq!(models.conversation_task, on_the_new_environment().0);
    assert_eq!(models.corrections_task.provider_id, "p1");
    assert_eq!(models.corrections_task.config.model, "gpt-oss:120b");
    let mut expected = vec![
        on_the_new_environment().1,
        on(Corrections, "p1", "gpt-oss:120b"),
    ];
    expected.extend_from_slice(&default_tasks()[2..]);
    assert_eq!(restarted.view().await.expect("the view").tasks, expected);
}

/// Choosing the environment's provider with `VT_LLM_MODEL` is choosing the default: what is saved
/// holds no conversation task, so the default keeps following the environment.
#[tokio::test]
async fn choosing_the_environment_default_for_the_conversation_stores_no_conversation_task() {
    let cases = [
        ("nothing-saved", None),
        ("from-another-provider", Some(assignment("p1", "sonnet"))),
        (
            "from-another-environment-model",
            Some(assignment(ENVIRONMENT_PROVIDER_ID, "qwen3:8b")),
        ),
    ];
    for (case, before) in cases {
        let fixture = Fixture::new();
        if let Some(before) = before {
            fixture.add(&anthropic_at_work()).await;
            fixture
                .assign(
                    Conversation,
                    &task_input(&before.provider_id, &before.model),
                )
                .await;
            assert_eq!(fixture.stored_conversation(), Some(before), "{case}");
        }

        let view = fixture
            .assign(
                Conversation,
                &task_input(ENVIRONMENT_PROVIDER_ID, ENV_MODEL),
            )
            .await;

        assert_eq!(view.tasks[0], default_tasks()[0], "{case}");
        assert_eq!(view, fixture.view().await, "{case}");
        assert_eq!(fixture.stored_conversation(), None, "{case}");
        assert_eq!(
            fixture.conversation_after_a_restart().await,
            on_the_new_environment(),
            "{case}"
        );
    }
}

/// Another model on the environment's provider is a choice: it stays after `VT_LLM_MODEL`
/// changes.
#[tokio::test]
async fn the_environment_provider_with_another_model_is_stored() {
    let fixture = Fixture::new();

    let view = fixture
        .assign(
            Conversation,
            &task_input(ENVIRONMENT_PROVIDER_ID, "qwen3:8b"),
        )
        .await;

    let chosen = on(Conversation, ENVIRONMENT_PROVIDER_ID, "qwen3:8b");
    assert_eq!(view.tasks[0], chosen);
    assert_eq!(
        fixture.stored_conversation(),
        Some(assignment(ENVIRONMENT_PROVIDER_ID, "qwen3:8b"))
    );
    let (task, shown) = fixture.conversation_after_a_restart().await;
    assert_eq!(
        (task.provider_id.as_str(), task.config.model.as_str()),
        (ENVIRONMENT_PROVIDER_ID, "qwen3:8b")
    );
    assert_eq!(shown, chosen);
}

/// Only the conversation is left out at the default. Corrections left out would follow the
/// conversation instead, here on another provider.
#[tokio::test]
async fn corrections_on_the_environment_default_are_stored() {
    let fixture = Fixture::new();
    fixture.add(&anthropic_at_work()).await;
    fixture
        .assign(Conversation, &task_input("p1", "sonnet"))
        .await;

    let view = fixture
        .assign(Corrections, &task_input(ENVIRONMENT_PROVIDER_ID, ENV_MODEL))
        .await;

    assert_eq!(
        view.tasks[1],
        on(Corrections, ENVIRONMENT_PROVIDER_ID, ENV_MODEL)
    );
    let saved = fixture.repository.saved().expect("saved settings");
    assert_eq!(
        saved.tasks,
        BTreeMap::from([
            (Conversation, assignment("p1", "sonnet")),
            (Corrections, assignment(ENVIRONMENT_PROVIDER_ID, ENV_MODEL)),
        ])
    );
}

// ---------------------------------------------------------------- the connection test (new)

/// A server that never answers: after the whole 60 s, and no sooner, the test is a failure with
/// the Python api's message.
#[tokio::test(start_paused = true)]
async fn a_test_that_never_finishes_reports_the_60_s_message() {
    let fixture = Fixture::new();
    fixture.factory.script(|script| {
        script.chunks.clear();
        script.after = After::Hang;
    });
    let started = tokio::time::Instant::now();

    let result = gives_up(fixture.test(ENVIRONMENT_PROVIDER_ID, "m")).await;

    assert_eq!(
        result,
        ConnectionTestResult {
            ok: false,
            latency_ms: None,
            reply: None,
            error: Some(TIMED_OUT.to_owned()),
        }
    );
    let waited = started.elapsed();
    assert!(waited >= TEST_TIMEOUT, "gave up after {waited:?}");
    assert!(
        waited < TEST_TIMEOUT + Duration::from_secs(1),
        "gave up after {waited:?}"
    );
}

/// The timeout is for the whole reply, not its first word: a stream that stops midway fails too.
#[tokio::test(start_paused = true)]
async fn a_reply_that_stops_midway_times_out() {
    let fixture = Fixture::new();
    fixture.factory.script(|script| {
        script.chunks = vec!["Hello".to_owned()];
        script.after = After::Hang;
    });

    let result = gives_up(fixture.test(ENVIRONMENT_PROVIDER_ID, "m")).await;

    assert!(!result.ok);
    assert_eq!(result.error.as_deref(), Some(TIMED_OUT));
    assert_eq!(result.reply, None);
}

/// A reasoning model that thinks for most of the minute still passes.
#[tokio::test(start_paused = true)]
async fn a_reply_just_within_the_time_limit_passes() {
    let fixture = Fixture::new();
    fixture
        .factory
        .script(|script| script.delay = TEST_TIMEOUT.saturating_sub(Duration::from_secs(1)));

    let result = fixture.test(ENVIRONMENT_PROVIDER_ID, "m").await;

    assert!(result.ok, "{result:?}");
    assert_eq!(result.reply.as_deref(), Some("Hello there!"));
    assert_eq!(result.error, None);
}

#[tokio::test]
async fn a_provider_error_midway_is_the_result() {
    let fixture = Fixture::new();
    fixture.factory.script(|script| {
        script.chunks = vec!["Hel".to_owned()];
        script.after = After::Fail(provider_error(
            ProviderErrorReason::Connection,
            "The connection to the provider was lost.",
        ));
    });

    let result = fixture.test(ENVIRONMENT_PROVIDER_ID, "m").await;

    assert_eq!(
        result,
        ConnectionTestResult {
            ok: false,
            latency_ms: None,
            reply: None,
            error: Some("The connection to the provider was lost.".to_owned()),
        }
    );
}

/// `reply.strip()[:300]`: whitespace off both ends, then 300 characters (not bytes).
#[tokio::test]
async fn a_reply_is_stripped_and_cut_to_300_characters() {
    let fixture = Fixture::new();
    fixture.factory.script(|script| {
        script.chunks = vec![
            " \n\t".to_owned(),
            "é".repeat(200),
            "ß".repeat(200),
            " \n".to_owned(),
        ];
    });

    let result = fixture.test(ENVIRONMENT_PROVIDER_ID, "m").await;

    assert!(result.ok, "{result:?}");
    let reply = result.reply.expect("a reply");
    assert_eq!(MAX_REPLY_CHARS, 300);
    assert_eq!(reply.chars().count(), MAX_REPLY_CHARS);
    assert_eq!(reply, format!("{}{}", "é".repeat(200), "ß".repeat(100)));
}

#[tokio::test]
async fn a_short_reply_is_kept_whole_once_stripped() {
    let fixture = Fixture::new();
    fixture.factory.script(|script| {
        script.chunks = vec!["  Hi".to_owned(), ", I'm your tutor.\n".to_owned()];
    });

    let result = fixture.test(ENVIRONMENT_PROVIDER_ID, "m").await;

    assert_eq!(result.reply.as_deref(), Some("Hi, I'm your tutor."));
}

/// One user message, `TEST_PROMPT`, with no token limit (Python's `model.stream(TEST_PROMPT)`).
#[tokio::test]
async fn a_test_asks_for_one_short_sentence() {
    let fixture = Fixture::new();

    fixture.test(ENVIRONMENT_PROVIDER_ID, "m").await;

    assert_eq!(
        TEST_PROMPT,
        "Say hello to an English learner in one short sentence."
    );
    let built = fixture.factory.built();
    assert_eq!(built.len(), 1);
    assert_eq!(built[0].streams(), [(vec![test_prompt()], None)]);
}

/// The latency is the time to the complete reply, in milliseconds.
#[tokio::test]
async fn latency_is_the_time_to_the_whole_reply() {
    let fixture = Fixture::new();
    fixture
        .factory
        .script(|script| script.delay = Duration::from_millis(50));

    let result = fixture.test(ENVIRONMENT_PROVIDER_ID, "m").await;

    let latency = result.latency_ms.expect("a latency");
    assert!((50..10_000).contains(&latency), "{latency} ms");
}

#[test]
fn the_test_timeout_is_a_minute() {
    assert_eq!(TEST_TIMEOUT, Duration::from_secs(60));
}

// ---------------------------------------------------------------- ids (new)

/// Python's `uuid4().hex`: 32 lower-case hex digits, version 4, a new one each time.
#[test]
fn new_id_is_32_lower_case_hex_digits() {
    let ids: Vec<String> = (0..100).map(|_| new_id()).collect();

    for id in &ids {
        assert_eq!(id.len(), 32, "{id}");
        assert!(
            id.chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
            "{id}"
        );
        assert_eq!(&id[12..13], "4", "{id}: version 4");
        assert!("89ab".contains(&id[16..17]), "{id}: the RFC 4122 variant");
    }
    assert_eq!(ids.iter().collect::<BTreeSet<_>>().len(), ids.len());
}

// ---------------------------------------------------------------- changes (new)

#[test]
fn the_service_can_be_shared_across_threads() {
    fn shared<T: Send + Sync + 'static>() {}
    shared::<LlmService>();
    shared::<SessionModels>();
}

/// Two requests on two threads, each reading the settings, adding its provider and saving them
/// whole, with the store pausing between: the changes go one at a time, so neither is lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_concurrent_changes_both_persist() {
    let repository = MemoryRepository::paced(Pace::Pausing(Duration::from_millis(20)));
    let factory = ScriptedFactory::new();
    let service = Arc::new(service_over(&repository, &factory, environment(), None));
    let start = Arc::new(tokio::sync::Barrier::new(2));

    let changes: Vec<_> = [anthropic_at_work(), ollama_cloud()]
        .into_iter()
        .map(|provider| {
            let service = Arc::clone(&service);
            let start = Arc::clone(&start);
            tokio::spawn(async move {
                start.wait().await;
                service.add_provider(&provider).await
            })
        })
        .collect();
    for change in changes {
        change
            .await
            .expect("the request ends")
            .expect("the provider is added");
    }

    let saved = repository.saved().expect("saved settings");
    let mut stored: Vec<(&str, &str)> = saved
        .providers
        .iter()
        .map(|p| (p.name.as_str(), p.id.as_str()))
        .collect();
    stored.sort_unstable();
    let names: Vec<&str> = stored.iter().map(|(name, _)| *name).collect();
    assert_eq!(names, ["Anthropic at work", "Ollama Cloud"]);
    let mut ids: Vec<&str> = stored.iter().map(|(_, id)| *id).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["p1", "p2"]);
    assert_eq!(service.view().await.expect("the view").providers.len(), 3);
}

#[tokio::test]
async fn update_provider_changes_it_in_place_and_keeps_its_key() {
    let fixture = Fixture::new();
    fixture.add(&anthropic_at_work()).await;
    fixture.add(&ollama_cloud()).await;

    let view = fixture
        .service
        .update_provider(
            "p1",
            &ProviderUpdate {
                name: "Anthropic at home".to_owned(),
                base_url: ANTHROPIC_URL.to_owned(),
                api_key: None,
            },
        )
        .await
        .expect("updated");

    assert_eq!(ids(&view), [ENVIRONMENT_PROVIDER_ID, "p1", "p2"]);
    assert_eq!(view.providers[1].name, "Anthropic at home");
    assert_eq!(view, fixture.view().await);
    let saved = fixture.repository.saved().expect("saved settings");
    assert_eq!(saved.providers[0].name, "Anthropic at home");
    assert_eq!(saved.providers[0].api_key.expose(), KEY);
}

#[tokio::test]
async fn update_provider_refuses_an_unknown_or_the_environment_provider() {
    let fixture = Fixture::new();
    let update = ProviderUpdate {
        name: "Mine".to_owned(),
        base_url: ENV_URL.to_owned(),
        api_key: None,
    };

    assert_eq!(
        settings_error(fixture.service.update_provider("p9", &update).await),
        SettingsError::UnknownProvider("p9".to_owned())
    );
    assert_eq!(
        settings_error(
            fixture
                .service
                .update_provider(ENVIRONMENT_PROVIDER_ID, &update)
                .await
        ),
        SettingsError::Invalid(READ_ONLY_MESSAGE.to_owned())
    );
    assert_eq!(fixture.repository.saves(), 0);
}

/// Removing the only provider saves nothing but the environment's assignment, which is left
/// out: the settings read as the environment's again.
#[tokio::test]
async fn removing_the_last_provider_shows_the_environment_again() {
    let fixture = Fixture::new();
    fixture.add(&anthropic_at_work()).await;

    let view = fixture
        .service
        .remove_provider("p1")
        .await
        .expect("removed");

    assert_eq!(view.source, Source::Environment);
    assert_eq!(view.providers, vec![environment_provider()]);
    assert_eq!(view.tasks, default_tasks());
    assert_eq!(view, fixture.view().await);
    assert_eq!(
        fixture.repository.saved(),
        Some(SavedLlmSettings::default())
    );
}

#[tokio::test]
async fn the_conversation_cannot_follow_itself() {
    let fixture = Fixture::new();

    assert_eq!(
        settings_error(
            fixture
                .service
                .assign_task(Conversation, &same_as_conversation())
                .await
        ),
        SettingsError::Invalid("Conversation needs its own provider and model.".to_owned())
    );
    assert_eq!(
        settings_error(
            fixture
                .service
                .assign_task(Notes, &task_input("p9", "m"))
                .await
        ),
        SettingsError::UnknownProvider("p9".to_owned())
    );
    assert_eq!(fixture.repository.saves(), 0);
}

/// Python raises the `ProviderError` itself; here it is `ServiceError::Provider`, with the same
/// message.
#[tokio::test]
async fn model_lists_report_provider_errors() {
    let fixture = Fixture::new();
    fixture.add(&anthropic_at_work()).await;
    let refused = provider_error(
        ProviderErrorReason::Auth,
        "The provider rejected the API key (HTTP 401).",
    );
    fixture
        .factory
        .script(|script| script.error = Some(refused.clone()));

    let results = [
        fixture.service.provider_models("p1").await,
        fixture
            .service
            .list_models(&ProviderConnection {
                kind: Anthropic,
                base_url: ANTHROPIC_URL.to_owned(),
                api_key: Some(KEY.to_owned()),
                provider_id: None,
            })
            .await,
    ];

    for result in results {
        match result {
            Err(ServiceError::Provider(error)) => {
                assert_eq!(error, refused);
                assert_eq!(
                    ServiceError::Provider(error).to_string(),
                    "The provider rejected the API key (HTTP 401)."
                );
            }
            other => panic!("a provider error, not {other:?}"),
        }
    }
}

/// In local mode a conversation's start loads its own model only, not the corrections' one.
#[tokio::test]
async fn only_the_conversation_model_is_warmed_up() {
    let fixture = Fixture::local();
    fixture
        .assign(
            Corrections,
            &task_input(ENVIRONMENT_PROVIDER_ID, "gemma-3-1b-it"),
        )
        .await;

    let models = fixture.session_models().await;

    assert!(models.corrections_differs);
    assert_eq!(fixture.warm_ups.models(), [LOCAL_MODEL]);
}

// ---------------------------------------------------------------- a store that fails (new)

#[tokio::test]
async fn a_store_that_fails_is_a_storage_error() {
    let factory = ScriptedFactory::new();
    let service = LlmService::new(deps(Arc::new(BrokenStore), &factory, environment(), None));

    assert_broken(&service.config().await.expect_err("config"));
    assert_broken(&service.view().await.expect_err("view"));
    assert_broken(&service.reset().await.expect_err("reset"));
    assert_broken(&service.task_model(Notes).await.expect_err("task_model"));
    assert_broken(&service.session_models().await.expect_err("session_models"));
    assert_broken_service(
        "add_provider",
        service.add_provider(&anthropic_at_work()).await,
    );
    assert_broken_service(
        "update_provider",
        service
            .update_provider(
                "p1",
                &ProviderUpdate {
                    name: "Mine".to_owned(),
                    base_url: ANTHROPIC_URL.to_owned(),
                    api_key: None,
                },
            )
            .await,
    );
    assert_broken_service("remove_provider", service.remove_provider("p1").await);
    assert_broken_service(
        "assign_task",
        service.assign_task(Notes, &same_as_conversation()).await,
    );
    assert_broken_service(
        "list_models",
        service
            .list_models(&ProviderConnection {
                kind: Anthropic,
                base_url: ANTHROPIC_URL.to_owned(),
                api_key: Some(KEY.to_owned()),
                provider_id: None,
            })
            .await,
    );
    assert_broken_service("provider_models", service.provider_models("p1").await);
    assert_broken_service(
        "test",
        service
            .test(&test_request(ENVIRONMENT_PROVIDER_ID, "m"))
            .await,
    );
    assert!(factory.calls().is_empty(), "no model is built");
}

/// A save that fails is an error, and the next read sees what was there before.
#[tokio::test]
async fn a_save_that_fails_keeps_what_was_saved() {
    let fixture = Fixture::over(MemoryRepository::failing_saves(None), environment(), false);

    assert_broken_service(
        "add_provider",
        fixture.service.add_provider(&anthropic_at_work()).await,
    );
    assert_broken(&fixture.service.reset().await.expect_err("reset"));

    let view = fixture.view().await;
    assert_eq!(view.source, Source::Environment);
    assert_eq!(view.providers, vec![environment_provider()]);
    assert_eq!(fixture.repository.saved(), None);
}

// ---------------------------------------------------------------- audit (Task 7)

/// Settings saved with no provider and no task (what removing the last provider leaves) read as
/// nothing saved: the environment's, quietly.
#[tokio::test]
async fn empty_saved_settings_are_the_environment() {
    let fixture = Fixture::new();
    fixture.repository.put(Some(SavedLlmSettings::default()));

    let (config, logs) = capture(fixture.service.config()).await;

    assert_eq!(config.expect("the config"), environment());
    assert_eq!(logs.warnings(), []);
    assert_eq!(fixture.view().await.source, Source::Environment);
}

/// Python merges any settings that hold a task, even one whose provider is gone: the tasks go
/// back to the defaults, but the settings still read as saved.
#[tokio::test]
async fn settings_left_with_only_dangling_tasks_still_read_as_saved() {
    let fixture = Fixture::new();
    fixture
        .repository
        .put(Some(saved_tasks(&[(Notes, "gone", "m")])));

    let view = fixture.view().await;

    assert_eq!(view.source, Source::Saved);
    assert_eq!(view.providers, vec![environment_provider()]);
    assert_eq!(view.tasks, default_tasks());
}

/// Ids are drawn for providers only, each time the rules are asked to add one: a refused add
/// uses one up too (Python calls `new_id()` before `add_provider` checks anything).
#[tokio::test]
async fn ids_are_drawn_only_when_a_provider_is_added() {
    let fixture = Fixture::new();
    fixture.add(&anthropic_at_work()).await;
    fixture.assign(Notes, &task_input("p1", "haiku")).await;
    fixture
        .service
        .update_provider(
            "p1",
            &ProviderUpdate {
                name: "Anthropic at home".to_owned(),
                base_url: ANTHROPIC_URL.to_owned(),
                api_key: None,
            },
        )
        .await
        .expect("updated");
    let duplicate = create("ANTHROPIC AT HOME", Anthropic, ANTHROPIC_URL, Some(KEY));
    assert_eq!(
        settings_error(fixture.service.add_provider(&duplicate).await),
        SettingsError::Invalid("A provider named ANTHROPIC AT HOME already exists.".to_owned())
    );

    let view = fixture.add(&ollama_cloud()).await;

    assert_eq!(ids(&view), [ENVIRONMENT_PROVIDER_ID, "p1", "p3"]);
}

/// A reset that comes while a change is between reading and saving waits for it: what the reset
/// forgot never comes back with the change's save.
#[tokio::test]
async fn a_reset_during_a_change_does_not_bring_back_what_it_forgot() {
    let fixture = Fixture::over(
        MemoryRepository::paced(Pace::Yielding),
        environment(),
        false,
    );
    fixture.add(&anthropic_at_work()).await;
    let ollama = ollama_cloud();

    let (added, reset) = tokio::join!(
        fixture.service.add_provider(&ollama),
        fixture.service.reset(),
    );
    added.expect("added");
    reset.expect("reset");

    let names: Vec<String> = fixture
        .repository
        .saved()
        .map(|saved| saved.providers.into_iter().map(|p| p.name).collect())
        .unwrap_or_default();
    assert!(
        names.is_empty() || names == ["Ollama Cloud"],
        "one change after the other, not {names:?}"
    );
}

/// A change dropped halfway (the request went away) lets the next one through, and saves
/// nothing of its own.
#[tokio::test(start_paused = true)]
async fn a_change_dropped_midway_frees_the_way_for_the_next() {
    let repository = MemoryRepository::paced(Pace::Pausing(Duration::from_secs(1)));
    let fixture = Fixture::over(repository, environment(), false);

    let dropped = tokio::time::timeout(
        Duration::from_millis(10),
        fixture.service.add_provider(&anthropic_at_work()),
    )
    .await;
    assert!(dropped.is_err(), "the change was still reading");

    let view = tokio::time::timeout(
        Duration::from_secs(10),
        fixture.service.add_provider(&ollama_cloud()),
    )
    .await
    .expect("the next change is not held up")
    .expect("added");

    let names: Vec<&str> = view
        .providers
        .iter()
        .filter(|p| !p.from_environment)
        .map(|p| p.name.as_str())
        .collect();
    assert_eq!(names, ["Ollama Cloud"]);
}

/// A reset forgets without reading: no warning for a dangling task it is about to forget.
#[tokio::test]
async fn reset_reads_nothing_and_warns_nothing() {
    let fixture = Fixture::new();
    fixture
        .repository
        .put(Some(saved_tasks(&[(Corrections, "gone", "haiku")])));

    let (reset, logs) = capture(fixture.service.reset()).await;

    assert_eq!(reset.expect("reset").source, Source::Environment);
    assert_eq!(logs.warnings(), []);
    assert_eq!(fixture.repository.saved(), None);
}

/// `round((perf_counter() - started) * 1000)` on the paused clock, moved forward to the
/// nanosecond: below half a millisecond rounds down, above it up. (Python rounds an exact half
/// to even, the Rust service up; a tie to the nanosecond is not tested.)
#[tokio::test(start_paused = true)]
async fn latency_is_rounded_to_the_nearest_millisecond() {
    let cases = [
        (Duration::ZERO, 0),
        (Duration::from_micros(400), 0),
        (Duration::from_micros(600), 1),
        (Duration::from_nanos(1_499_499_999), 1499),
        (Duration::from_nanos(1_499_500_001), 1500),
        (Duration::from_micros(59_999_400), 59_999),
    ];
    for (taken, expected) in cases {
        let fixture = Fixture::new();
        fixture.factory.script(|script| script.advance = taken);

        let result = fixture.test(ENVIRONMENT_PROVIDER_ID, "m").await;

        assert!(result.ok, "{taken:?}: {result:?}");
        assert_eq!(result.latency_ms, Some(expected), "{taken:?}");
    }
}

/// Python's `str.strip()`: Unicode white space and the separators U+001C to U+001F go; a
/// zero-width space, which Python does not count as white space, stays.
#[tokio::test]
async fn a_reply_is_stripped_as_python_strips() {
    let cases = [
        ("\u{1c}\u{1f}\u{85}\u{a0}Hi\u{3000}\u{2029}\u{1d}", "Hi"),
        ("\u{200b}Hi\u{200b}", "\u{200b}Hi\u{200b}"),
        ("\r\n\u{b}\u{c}Hi there\t\u{1e}", "Hi there"),
    ];
    for (sent, shown) in cases {
        let fixture = Fixture::new();
        fixture
            .factory
            .script(|script| script.chunks = vec![sent.to_owned()]);

        let result = fixture.test(ENVIRONMENT_PROVIDER_ID, "m").await;

        assert_eq!(result.reply.as_deref(), Some(shown), "{sent:?}");
    }
}

/// The cut comes after the strip: 300 characters of the reply itself, never of the white space
/// in front of it.
#[tokio::test]
async fn the_cut_comes_after_the_strip() {
    let fixture = Fixture::new();
    fixture.factory.script(|script| {
        script.chunks = vec![" ".repeat(MAX_REPLY_CHARS), "a".repeat(MAX_REPLY_CHARS + 1)];
    });

    let result = fixture.test(ENVIRONMENT_PROVIDER_ID, "m").await;

    assert_eq!(result.reply, Some("a".repeat(MAX_REPLY_CHARS)));
}

/// A model that answers nothing, or only white space, still answered: the test passes with an
/// empty reply (Python's `ConnectionTestResult(ok=True, reply="")`).
#[tokio::test]
async fn an_empty_reply_still_passes() {
    for chunks in [vec![], vec![" \n ".to_owned()]] {
        let fixture = Fixture::new();
        fixture
            .factory
            .script(|script| script.chunks = chunks.clone());

        let result = fixture.test(ENVIRONMENT_PROVIDER_ID, "m").await;

        assert!(result.ok, "{chunks:?}");
        assert_eq!(result.reply.as_deref(), Some(""), "{chunks:?}");
        assert!(result.latency_ms.is_some(), "{chunks:?}");
        assert_eq!(result.error, None, "{chunks:?}");
    }
}

/// A connection test in local mode loads nothing ahead: only a conversation's start does.
#[tokio::test]
async fn a_connection_test_warms_up_nothing() {
    let fixture = Fixture::local();

    let result = fixture.test(ENVIRONMENT_PROVIDER_ID, LOCAL_MODEL).await;

    assert!(result.ok, "{result:?}");
    assert_eq!(fixture.warm_ups.models(), Vec::<String>::new());
}

/// Python's order: the conversation's model is built, its local model loaded, then the
/// corrections' model built.
#[tokio::test]
async fn the_warm_up_comes_between_the_two_models() {
    let fixture = Fixture::local();
    fixture
        .assign(
            Corrections,
            &task_input(ENVIRONMENT_PROVIDER_ID, "gemma-3-1b-it"),
        )
        .await;
    fixture.warm_ups.watch(&fixture.factory);

    fixture.session_models().await;

    assert_eq!(fixture.warm_ups.built_before(), [vec![LOCAL_MODEL]]);
    assert_eq!(
        models_of(&fixture.factory.calls()),
        [LOCAL_MODEL, "gemma-3-1b-it"]
    );
}

#[tokio::test]
async fn a_warm_up_that_works_logs_nothing() {
    let fixture = Fixture::local();

    let (models, logs) = capture(fixture.service.session_models()).await;

    models.expect("the session models");
    assert_eq!(fixture.warm_ups.models(), [LOCAL_MODEL]);
    assert_eq!(logs.warnings(), []);
}

/// A saved conversation whose provider is gone goes back to "This computer", which is loaded
/// ahead like any conversation on it; the dangling task is the only warning.
#[tokio::test]
async fn a_conversation_whose_provider_is_gone_warms_up_the_local_model() {
    let fixture = Fixture::local();
    fixture
        .repository
        .put(Some(saved_tasks(&[(Conversation, "gone", "sonnet")])));

    let (models, logs) = capture(fixture.service.session_models()).await;
    let models = models.expect("the session models");

    assert_eq!(
        models.conversation_task.provider_id,
        ENVIRONMENT_PROVIDER_ID
    );
    assert_eq!(fixture.warm_ups.models(), [LOCAL_MODEL]);
    let warnings = logs.warnings_from(LLM_LOGS);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].text.contains(&dangling_warning(Conversation)),
        "{warnings:?}"
    );
}

/// The warm-up asks for the conversation's model as assigned, not the environment's default.
#[tokio::test]
async fn a_failed_warm_up_names_the_model_it_tried() {
    let fixture = Fixture::local();
    fixture
        .assign(
            Conversation,
            &task_input(ENVIRONMENT_PROVIDER_ID, "gemma-3-12b-it"),
        )
        .await;
    fixture.warm_ups.fail_with("out of memory");

    let (models, logs) = capture(fixture.service.session_models()).await;

    models.expect("the session models");
    let warnings = logs.warnings_from(LLM_LOGS);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].text.contains(
            "Could not load the local model gemma-3-12b-it ahead of the conversation: \
             out of memory"
        ),
        "{warnings:?}"
    );
}

/// The warnings name the task and nothing secret: no key of any provider.
#[tokio::test]
async fn warnings_never_hold_a_key() {
    let fixture = Fixture::local();
    fixture.add(&anthropic_at_work()).await;
    let saved = fixture.repository.saved().expect("saved settings");
    fixture.repository.put(Some(SavedLlmSettings {
        providers: saved.providers,
        tasks: BTreeMap::from([(Corrections, assignment("gone", "haiku"))]),
    }));
    fixture.warm_ups.fail_with("the router is down");

    let (models, logs) = capture(fixture.service.session_models()).await;

    models.expect("the session models");
    let lines = logs.lines();
    assert_eq!(logs.warnings().len(), 2, "{lines:?}");
    for line in &lines {
        assert!(!line.text.contains(KEY), "{line:?}");
        assert!(!line.text.contains(LOCAL_KEY), "{line:?}");
    }
}
