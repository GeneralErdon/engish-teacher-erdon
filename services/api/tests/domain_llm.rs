//! The chat providers' rules (`vt_api::domain::llm`) are the Python api's
//! (`services/api/src/vt_api/domain/llm.py`).
//!
//! The first tests translate `tests/unit/test_domain_llm.py` and keep its names: a parametrised
//! test checks each of its cases in turn, and the Hypothesis state machine becomes a seeded random
//! walk over the same rules, checked against the same plain model. Request bodies are built the
//! way the api receives them, through the contract's `FromJson`, which strips names and trailing
//! slashes as pydantic does.
//!
//! The rest compare with `tests/golden/domain_llm.json`, recorded from the Python api by
//! `tests/golden/record_domain_llm.py`: the presets, which names collide under `str.casefold`, the
//! hints of keys with multi-byte characters, and the base URLs the environment's provider keeps.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::panic::{self, AssertUnwindSafe};

use serde::Deserialize;
use serde_json::json;
use vt_api::domain::llm::{
    KEY_HINT_MIN_LENGTH, LlmConfig, ProviderConfig, READ_ONLY_MESSAGE, RegisteredProvider,
    ResolvedTask, SavedLlmSettings, SettingsError, TaskAssignment, add_provider, assign_task,
    environment_config, listing_connection, merge_saved, preset, presets, provider_config,
    remove_provider, resolve_task, to_view, update_provider,
};
use vt_api::secret::Secret;
use vt_contracts::learner::Source;
use vt_contracts::llm::LlmTask::{Conversation, Corrections, Material, Notes};
use vt_contracts::llm::ProviderKind::{
    Anthropic, AnthropicCompatible, Gemini, Ollama, OllamaCloud, Openai, OpenaiCompatible,
};
use vt_contracts::llm::{
    ApiKeyPolicy, ENVIRONMENT_PROVIDER_ID, LLM_TASKS, LlmSettingsView, LlmTask, ProviderConnection,
    ProviderCreate, ProviderInfo, ProviderKind, ProviderUpdate, RegisteredProviderView, TaskInput,
    TaskView, WireProtocol,
};
use vt_contracts::validate::{FromJson, Literal};

const GOLDEN: &str = include_str!("golden/domain_llm.json");

const ENV_URL: &str = "http://llm:8080/v1";
const ENV_MODEL: &str = "gemma-3-4b-it-q4";
const ANTHROPIC_URL: &str = "https://api.anthropic.com";
const OPENAI_URL: &str = "https://api.openai.com/v1";
const PROXY_URL: &str = "https://proxy.example";
const HOME_URL: &str = "http://localhost:8080/v1";
const LAN_URL: &str = "http://192.168.1.20:8080/v1";
const ROUTER_URL: &str = "https://openrouter.ai/api/v1";
const OLLAMA_URL: &str = "http://localhost:11434";
/// The all-in-one app's router (llama.cpp), on a random loopback port.
const LOCAL_ROUTER_URL: &str = "http://127.0.0.1:41234/v1";

// Built, not literals: secret scanners flag key-like literals.
const KEY: &str = concat!("fake", "fake", "fake", "3456");
const OTHER_KEY: &str = concat!("fake", "fake", "fake", "7890");
const ENV_KEY: &str = concat!("envy", "envy", "envy", "2468");
const SHORT_KEY: &str = concat!("fake", "123");

const READ_ONLY: &str =
    "The environment's provider comes from the VT_LLM_* variables and cannot be changed here.";

/// Every preset, in the order the settings screen lists them.
const KINDS: [ProviderKind; 7] = [
    Ollama,
    OllamaCloud,
    Openai,
    Anthropic,
    Gemini,
    OpenaiCompatible,
    AnthropicCompatible,
];

// ---------------------------------------------------------------- the golden

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Golden {
    /// Python's Unicode database, whose case folding the names follow.
    unicode_version: String,
    presets: Vec<ProviderInfo>,
    names: Vec<NamePair>,
    hints: Vec<HintCase>,
    environment_urls: Vec<EnvironmentUrl>,
}

/// What Python says once a provider named `first` is registered: the error (if any) for another
/// provider named `second`, added or renamed.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NamePair {
    first: String,
    second: String,
    casefold_equal: bool,
    on_add: Option<String>,
    on_rename: Option<String>,
    /// Set on letters new in this Unicode version, which Python's older tables leave unfolded:
    /// a deliberate, ledgered difference. Rust folds them, so the two names collide.
    #[serde(default)]
    rust_follows_unicode: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HintCase {
    value: String,
    api_key_set: bool,
    api_key_hint: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvironmentUrl {
    given: String,
    kept: String,
}

fn golden() -> Golden {
    serde_json::from_str(GOLDEN).expect("tests/golden/domain_llm.json matches its recorder")
}

/// Python's `PROVIDERS[kind]`, as recorded.
fn python_preset(kind: ProviderKind) -> ProviderInfo {
    golden()
        .presets
        .into_iter()
        .find(|info| info.kind == kind)
        .unwrap_or_else(|| panic!("no {kind} preset in the golden"))
}

// ---------------------------------------------------------------- helpers

fn secret(value: &str) -> Secret {
    Secret::new(value.to_owned())
}

fn environment(api_key: &str) -> LlmConfig {
    environment_config(OpenaiCompatible, ENV_URL, ENV_MODEL, secret(api_key), None)
}

/// A `ProviderCreate` as the api gets it: checked and normalised by the contract.
fn provider_create(
    name: &str,
    kind: ProviderKind,
    base_url: &str,
    api_key: Option<&str>,
) -> ProviderCreate {
    let body = json!({"name": name, "kind": kind, "base_url": base_url, "api_key": api_key});
    ProviderCreate::from_json(&body)
        .unwrap_or_else(|issues| panic!("{body} is not a ProviderCreate: {issues:?}"))
}

fn provider_update(name: &str, base_url: &str, api_key: Option<&str>) -> ProviderUpdate {
    let body = json!({"name": name, "base_url": base_url, "api_key": api_key});
    ProviderUpdate::from_json(&body)
        .unwrap_or_else(|issues| panic!("{body} is not a ProviderUpdate: {issues:?}"))
}

fn provider_connection(
    kind: ProviderKind,
    base_url: &str,
    provider_id: Option<&str>,
    api_key: Option<&str>,
) -> ProviderConnection {
    let body = json!({
        "kind": kind, "base_url": base_url, "provider_id": provider_id, "api_key": api_key
    });
    ProviderConnection::from_json(&body)
        .unwrap_or_else(|issues| panic!("{body} is not a ProviderConnection: {issues:?}"))
}

fn try_add(
    config: &LlmConfig,
    provider_id: &str,
    name: &str,
    kind: ProviderKind,
    base_url: &str,
    api_key: Option<&str>,
) -> Result<LlmConfig, SettingsError> {
    add_provider(
        config,
        &provider_create(name, kind, base_url, api_key),
        provider_id,
    )
}

fn add(
    config: &LlmConfig,
    provider_id: &str,
    name: &str,
    kind: ProviderKind,
    base_url: &str,
    api_key: Option<&str>,
) -> LlmConfig {
    try_add(config, provider_id, name, kind, base_url, api_key)
        .unwrap_or_else(|error| panic!("adding {provider_id}: {error}"))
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

/// Python's `_use`: `task` on a provider and a model.
fn use_task(config: &LlmConfig, task: LlmTask, provider_id: &str, model: &str) -> LlmConfig {
    assign_task(config, task, &task_input(provider_id, model))
        .unwrap_or_else(|error| panic!("{task} on {provider_id}: {error}"))
}

fn follow(config: &LlmConfig, task: LlmTask) -> LlmConfig {
    assign_task(config, task, &same_as_conversation())
        .unwrap_or_else(|error| panic!("{task} following the conversation: {error}"))
}

fn with_work() -> LlmConfig {
    add(
        &environment(""),
        "work",
        "Anthropic at work",
        Anthropic,
        ANTHROPIC_URL,
        Some(KEY),
    )
}

fn provider<'a>(config: &'a LlmConfig, provider_id: &str) -> &'a RegisteredProvider {
    config
        .provider(provider_id)
        .unwrap_or_else(|| panic!("no provider {provider_id}"))
}

/// The provider ids in registry order.
fn ids(config: &LlmConfig) -> Vec<&str> {
    config.providers().iter().map(|p| p.id.as_str()).collect()
}

fn task_order(tasks: &BTreeMap<LlmTask, TaskAssignment>) -> Vec<LlmTask> {
    tasks.keys().copied().collect()
}

fn secrets(providers: &[RegisteredProvider]) -> Vec<&str> {
    providers.iter().map(|p| p.api_key.expose()).collect()
}

fn registered(
    id: &str,
    name: &str,
    kind: ProviderKind,
    base_url: &str,
    api_key: &str,
) -> RegisteredProvider {
    RegisteredProvider {
        id: id.to_owned(),
        name: name.to_owned(),
        kind,
        base_url: base_url.to_owned(),
        api_key: secret(api_key),
        from_environment: false,
    }
}

fn assignment(provider_id: &str, model: &str) -> TaskAssignment {
    TaskAssignment {
        provider_id: provider_id.to_owned(),
        model: model.to_owned(),
    }
}

fn tasks(entries: &[(LlmTask, &str, &str)]) -> BTreeMap<LlmTask, TaskAssignment> {
    entries
        .iter()
        .map(|&(task, provider_id, model)| (task, assignment(provider_id, model)))
        .collect()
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

fn invalid(message: &str) -> SettingsError {
    SettingsError::Invalid(message.to_owned())
}

fn unknown(provider_id: &str) -> SettingsError {
    SettingsError::UnknownProvider(provider_id.to_owned())
}

fn in_use(message: &str, tasks: &[LlmTask]) -> SettingsError {
    SettingsError::InUse {
        message: message.to_owned(),
        tasks: tasks.to_vec(),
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

fn the_only_provider(view: &LlmSettingsView) -> &RegisteredProviderView {
    let [entry] = view.providers.as_slice() else {
        panic!("not one provider: {:?}", view.providers)
    };
    entry
}

fn view_of<'a>(view: &'a LlmSettingsView, provider_id: &str) -> &'a RegisteredProviderView {
    view.providers
        .iter()
        .find(|p| p.id == provider_id)
        .unwrap_or_else(|| panic!("no provider {provider_id} in the view"))
}

fn json_of(view: &LlmSettingsView) -> String {
    serde_json::to_string(view).expect("a view serialises")
}

/// `"…" + key[-4:]`, in characters.
fn hint(key: &str) -> String {
    let characters: Vec<char> = key.chars().collect();
    let last: String = characters[characters.len() - 4..].iter().collect();
    format!("…{last}")
}

// ---------------------------------------------------------------- the catalogue

#[test]
fn catalogue_covers_every_kind_with_a_consistent_preset() {
    let declared: Vec<ProviderKind> = ProviderKind::VALUES
        .iter()
        .map(|value| ProviderKind::parse(value).expect("a declared kind"))
        .collect();
    assert_eq!(declared, KINDS, "a kind is missing from KINDS");

    let listed: Vec<ProviderKind> = presets().iter().map(|info| info.kind).collect();
    assert_eq!(listed, KINDS);
    for kind in KINDS {
        let info = preset(kind);
        assert_eq!(info.kind, kind);
        assert!(!info.default_base_url.ends_with('/'), "{kind}");
        // A provider that issues keys says where to get one.
        assert_eq!(
            info.api_key == ApiKeyPolicy::Required,
            info.api_key_url.is_some(),
            "{kind}"
        );
    }
}

// ---------------------------------------------------------------- the environment

#[test]
fn environment_config_is_a_read_only_registry_entry() {
    let config = environment_config(
        OpenaiCompatible,
        &format!("{ENV_URL}/"),
        ENV_MODEL,
        secret(ENV_KEY),
        None,
    );

    assert_eq!(ids(&config), [ENVIRONMENT_PROVIDER_ID]);
    assert_eq!(
        provider(&config, ENVIRONMENT_PROVIDER_ID),
        &RegisteredProvider {
            id: "environment".to_owned(),
            name: "OpenAI-compatible (environment)".to_owned(),
            kind: OpenaiCompatible,
            base_url: ENV_URL.to_owned(),
            api_key: secret(ENV_KEY),
            from_environment: true,
        }
    );
    assert_eq!(
        config.tasks(),
        &tasks(&[(Conversation, "environment", ENV_MODEL)])
    );
    assert_eq!(config.source(), Source::Environment);
    // Its key never reaches the database.
    assert_eq!(config.saved().providers, Vec::<RegisteredProvider>::new());
}

#[test]
fn environment_provider_is_read_only() {
    // Conversation uses the environment's provider here, yet the read-only rule wins: through
    // the API this is a 422, never a 409 (Review Focus 4).
    assert_eq!(READ_ONLY_MESSAGE, READ_ONLY);
    let config = environment(ENV_KEY);
    let unchanged = provider_update("OpenAI-compatible (environment)", ENV_URL, None);

    let updating = update_provider(&config, "environment", &unchanged);
    let removing = remove_provider(&config, "environment");

    for raised in [updating, removing] {
        assert_eq!(raised, Err(invalid(READ_ONLY)));
    }

    // Also when no task uses it.
    let moved = use_task(&with_work(), Conversation, "work", "sonnet");
    assert_eq!(
        remove_provider(&moved, "environment"),
        Err(invalid(READ_ONLY))
    );
}

#[test]
fn saved_settings_never_hold_the_environment_provider() {
    let environment = environment(ENV_KEY);
    let config = add(
        &environment,
        "work",
        "Anthropic at work",
        Anthropic,
        ANTHROPIC_URL,
        Some(KEY),
    );
    let config = use_task(&config, Corrections, "work", "haiku");

    let saved = config.saved();

    assert_eq!(saved.providers, [provider(&config, "work").clone()]);
    assert!(!secrets(&saved.providers).contains(&ENV_KEY));
    // Tasks may point at the environment's provider; only the provider itself stays out.
    assert_eq!(
        saved.tasks,
        tasks(&[
            (Conversation, "environment", ENV_MODEL),
            (Corrections, "work", "haiku"),
        ])
    );
    assert_eq!(merge_saved(&environment, &saved), (config, Vec::new()));
}

#[test]
fn environment_entry_is_named_after_any_preset() {
    for kind in KINDS {
        let config = environment_config(kind, ENV_URL, ENV_MODEL, secret(""), None);

        let view = to_view(&config);
        let entry = the_only_provider(&view);

        assert_eq!(entry.id, ENVIRONMENT_PROVIDER_ID);
        assert_eq!(
            entry.name,
            format!("{} (environment)", python_preset(kind).label)
        );
        assert_eq!(entry.kind, kind);
        assert!(entry.from_environment, "{kind}");
    }
}

/// Local mode names the environment's provider "This computer" (spec: "The chat model");
/// without a name it keeps today's "`<preset>` (environment)".
#[test]
fn environment_config_name() {
    let config = environment_config(
        OpenaiCompatible,
        &format!("{LOCAL_ROUTER_URL}/"),
        "gemma-3-4b-it",
        secret(ENV_KEY),
        Some("This computer"),
    );

    assert_eq!(
        config.providers(),
        [RegisteredProvider {
            id: ENVIRONMENT_PROVIDER_ID.to_owned(),
            name: "This computer".to_owned(),
            kind: OpenaiCompatible,
            base_url: LOCAL_ROUTER_URL.to_owned(),
            api_key: secret(ENV_KEY),
            from_environment: true,
        }]
    );
    assert_eq!(
        config.tasks(),
        &tasks(&[(Conversation, ENVIRONMENT_PROVIDER_ID, "gemma-3-4b-it")])
    );
    assert_eq!(config.source(), Source::Environment);
    let view = to_view(&config);
    let entry = the_only_provider(&view);
    assert_eq!(
        (entry.name.as_str(), entry.from_environment),
        ("This computer", true)
    );
    // Its key (the router's, new at every start) never reaches the database.
    assert_eq!(config.saved().providers, Vec::<RegisteredProvider>::new());

    // Names stay unique across the registry: no saved provider can take it.
    let adding = try_add(
        &config,
        "home",
        "this computer",
        OpenaiCompatible,
        HOME_URL,
        None,
    );
    assert_eq!(
        adding,
        Err(invalid("A provider named this computer already exists."))
    );

    let unnamed = environment_config(OpenaiCompatible, ENV_URL, ENV_MODEL, secret(""), None);
    assert_eq!(
        provider(&unnamed, ENVIRONMENT_PROVIDER_ID).name,
        "OpenAI-compatible (environment)"
    );
    assert_eq!(unnamed, environment(""));
}

#[test]
fn environment_view_has_conversation_on_it_and_corrections_following() {
    // Global Constraints: Corrections, Notes and Material default to "Same as conversation".
    let view = to_view(&environment(""));

    assert_eq!(view.source, Source::Environment);
    assert_eq!(
        view.tasks,
        [
            on(Conversation, "environment", ENV_MODEL),
            following(Corrections),
            following(Notes),
            following(Material),
        ]
    );
}

#[test]
fn to_view_lists_four_tasks_with_notes_and_material_following() {
    // Learning folder, Global Constraints: four tasks in display order; on a fresh config Notes
    // and Material follow the conversation until the learner gives them their own.
    for (case, config) in [("environment", environment("")), ("saved", with_work())] {
        let view = to_view(&config);

        let listed: Vec<LlmTask> = view.tasks.iter().map(|t| t.task).collect();
        assert_eq!(
            listed,
            [Conversation, Corrections, Notes, Material],
            "{case}"
        );
        let following_tasks: Vec<&TaskView> = view
            .tasks
            .iter()
            .filter(|t| matches!(t.task, Notes | Material))
            .collect();
        assert_eq!(
            following_tasks,
            [&following(Notes), &following(Material)],
            "{case}"
        );
    }
}

#[test]
fn notes_and_material_resolve_to_the_conversation_until_given_their_own() {
    let config = use_task(&with_work(), Conversation, "work", "sonnet");

    assert_eq!(
        resolve_task(&config, Notes),
        resolve_task(&config, Conversation)
    );
    assert_eq!(
        resolve_task(&config, Material),
        resolve_task(&config, Conversation)
    );

    let config = use_task(&config, Material, "environment", "gemma-small");

    assert_eq!(
        resolve_task(&config, Notes),
        resolve_task(&config, Conversation)
    );
    assert_eq!(resolve_task(&config, Material).provider_id, "environment");
    assert_eq!(resolve_task(&config, Material).config.model, "gemma-small");
    assert_eq!(
        to_view(&config).tasks[3],
        on(Material, "environment", "gemma-small")
    );
}

#[test]
fn environment_key_is_hinted_like_any_other() {
    // The spec gives every provider in the view an `api_key_hint`, the environment's included.
    let cases = [
        ("long key", ENV_KEY, (true, Some(hint(ENV_KEY)))),
        ("short key", SHORT_KEY, (true, None)),
        ("no key", "", (false, None)),
    ];
    for (case, api_key, shown) in cases {
        let view = to_view(&environment(api_key));

        let entry = the_only_provider(&view);
        assert_eq!(
            (entry.api_key_set, entry.api_key_hint.clone()),
            shown,
            "{case}"
        );
        if !api_key.is_empty() {
            assert!(!json_of(&view).contains(api_key), "{case}");
        }
    }
}

#[test]
fn a_new_provider_never_inherits_the_environment_key() {
    // Anti-goal: new copies of environment secrets. Today's code copies the environment key when
    // nothing is saved, the key field is left empty and a model is saved.
    let environment = environment(ENV_KEY);

    let same_server = add(
        &environment,
        "home",
        "Home",
        OpenaiCompatible,
        ENV_URL,
        None,
    );
    let model_only = use_task(&environment, Conversation, "environment", "gemma-3-12b");

    assert_eq!(provider(&same_server, "home").api_key.expose(), "");
    assert_eq!(
        model_only.saved(),
        SavedLlmSettings {
            providers: Vec::new(),
            tasks: tasks(&[(Conversation, "environment", "gemma-3-12b")]),
        }
    );
    for changed in [&same_server, &model_only] {
        assert!(!secrets(&changed.saved().providers).contains(&ENV_KEY));
    }
}

#[test]
fn a_provider_cannot_take_the_environment_name() {
    // Names are unique across the registry, and the environment entry is in it.
    let config = environment("");

    let adding = try_add(
        &config,
        "home",
        "openai-compatible (ENVIRONMENT)",
        OpenaiCompatible,
        HOME_URL,
        None,
    );
    assert_eq!(
        adding,
        Err(invalid(
            "A provider named openai-compatible (ENVIRONMENT) already exists."
        ))
    );

    let config = add(&config, "home", "Home", OpenaiCompatible, HOME_URL, None);
    let renaming = update_provider(
        &config,
        "home",
        &provider_update("OpenAI-compatible (environment)", HOME_URL, None),
    );
    assert_eq!(
        renaming,
        Err(invalid(
            "A provider named OpenAI-compatible (environment) already exists."
        ))
    );
}

#[test]
fn merge_saved_keeps_the_environment_entry_over_a_saved_one_with_its_id() {
    // Only a hand-edited database holds such a row. It must not make the environment's provider
    // editable or send its own key elsewhere.
    let impostor = registered("environment", "Impostor", Openai, PROXY_URL, KEY);
    let environment = environment(ENV_KEY);
    let saved = SavedLlmSettings {
        providers: vec![impostor],
        tasks: tasks(&[(Conversation, "environment", "m")]),
    };

    let (merged, dropped) = merge_saved(&environment, &saved);

    assert!(dropped.is_empty(), "{dropped:?}");
    assert_eq!(
        merged.providers(),
        [provider(&environment, "environment").clone()]
    );
    assert_eq!(
        resolve_task(&merged, Conversation).config,
        reach(OpenaiCompatible, ENV_URL, "m", ENV_KEY)
    );
    assert_eq!(merged.saved().providers, Vec::<RegisteredProvider>::new());
    let removing = remove_provider(&merged, "environment");
    assert!(
        matches!(&removing, Err(SettingsError::Invalid(message)) if message.contains("VT_LLM_")),
        "{removing:?}"
    );
}

#[test]
fn merge_saved_loads_a_name_that_now_clashes_with_the_environment() {
    // Saved as "Ollama (environment)" while VT_LLM_PROVIDER named another preset; then the
    // environment moved to Ollama. Loading must not fail, and the next edit needs another name.
    let laptop = registered("laptop", "Ollama (environment)", Ollama, OLLAMA_URL, "");
    let environment = environment_config(Ollama, OLLAMA_URL, "gemma3", secret(""), None);

    let (merged, dropped) = merge_saved(
        &environment,
        &SavedLlmSettings {
            providers: vec![laptop],
            tasks: BTreeMap::new(),
        },
    );

    assert!(dropped.is_empty(), "{dropped:?}");
    let names: Vec<&str> = merged.providers().iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["Ollama (environment)"; 2]);
    let raised = update_provider(
        &merged,
        "laptop",
        &provider_update("Ollama (environment)", OLLAMA_URL, None),
    );
    assert_eq!(
        raised,
        Err(invalid(
            "A provider named Ollama (environment) already exists."
        ))
    );
    let renamed = update_provider(
        &merged,
        "laptop",
        &provider_update("Laptop", OLLAMA_URL, None),
    )
    .expect("a free name");
    assert_eq!(provider(&renamed, "laptop").name, "Laptop");
}

#[test]
fn changes_never_touch_the_environment_config_they_start_from() {
    // The service keeps one environment config for the process and builds every change and every
    // load on it: a change made in place would leak into the next request.
    let environment = environment(ENV_KEY);
    let before = environment.clone();

    let config = add(
        &environment,
        "home",
        "Home",
        OpenaiCompatible,
        HOME_URL,
        Some(KEY),
    );
    let config = use_task(&config, Corrections, "home", "small");
    let _ = merge_saved(&environment, &config.saved());
    let _ = use_task(&environment, Conversation, "environment", "other-model");
    let _ = follow(&environment, Corrections);
    let duplicate = try_add(
        &environment,
        "dup",
        "OpenAI-compatible (environment)",
        OpenaiCompatible,
        HOME_URL,
        None,
    );
    assert!(
        matches!(duplicate, Err(SettingsError::Invalid(_))),
        "{duplicate:?}"
    );

    assert_eq!(environment, before);
    assert_eq!(environment, self::environment(ENV_KEY));
}

// ---------------------------------------------------------------- the registry

#[test]
fn add_provider_keeps_the_key_once_and_reuses_it_for_two_tasks() {
    let config = with_work();
    let config = use_task(&config, Conversation, "work", "sonnet");
    let config = use_task(&config, Corrections, "work", "haiku");

    let conversation = resolve_task(&config, Conversation);
    let corrections = resolve_task(&config, Corrections);

    assert_eq!(
        conversation,
        resolved(
            "work",
            "Anthropic at work",
            reach(Anthropic, ANTHROPIC_URL, "sonnet", KEY)
        )
    );
    assert_eq!(
        corrections,
        resolved(
            "work",
            "Anthropic at work",
            reach(Anthropic, ANTHROPIC_URL, "haiku", KEY)
        )
    );
    assert_eq!(config.source(), Source::Saved);
    let keyed: Vec<String> = config
        .saved()
        .providers
        .into_iter()
        .filter(|p| !p.api_key.expose().is_empty())
        .map(|p| p.id)
        .collect();
    assert_eq!(keyed, ["work"]);
}

#[test]
fn same_preset_registered_twice() {
    let config = add(
        &environment(""),
        "home",
        "llama.cpp at home",
        OpenaiCompatible,
        HOME_URL,
        None,
    );
    let config = add(
        &config,
        "router",
        "OpenRouter",
        OpenaiCompatible,
        ROUTER_URL,
        Some(KEY),
    );

    assert_eq!(ids(&config), ["environment", "home", "router"]);
    assert_eq!(
        provider(&config, "home"),
        &registered("home", "llama.cpp at home", OpenaiCompatible, HOME_URL, "")
    );
    assert_eq!(
        provider(&config, "router"),
        &registered("router", "OpenRouter", OpenaiCompatible, ROUTER_URL, KEY)
    );
}

#[test]
fn two_keys_for_one_preset_and_url_stay_apart() {
    // A personal and a work OpenAI key: same preset, same URL, each task uses its own key.
    let config = add(
        &environment(""),
        "personal",
        "OpenAI personal",
        Openai,
        OPENAI_URL,
        Some(KEY),
    );
    let config = add(
        &config,
        "company",
        "OpenAI at work",
        Openai,
        OPENAI_URL,
        Some(OTHER_KEY),
    );
    let config = use_task(&config, Conversation, "personal", "gpt-a");
    let config = use_task(&config, Corrections, "company", "gpt-b");

    assert_eq!(
        resolve_task(&config, Conversation).config.api_key.expose(),
        KEY
    );
    assert_eq!(
        resolve_task(&config, Corrections).config.api_key.expose(),
        OTHER_KEY
    );
    let company = provider_connection(Openai, OPENAI_URL, Some("company"), None);
    assert_eq!(
        listing_connection(&config, &company).api_key.expose(),
        OTHER_KEY
    );
}

#[test]
fn names_are_unique_ignoring_case_and_spaces() {
    let config = add(
        &environment(""),
        "personal",
        "OpenAI",
        Openai,
        OPENAI_URL,
        Some(KEY),
    );

    let adding = try_add(
        &config,
        "other",
        " openai ",
        OpenaiCompatible,
        HOME_URL,
        None,
    );
    assert_eq!(
        adding,
        Err(invalid("A provider named openai already exists."))
    );

    let config = add(&config, "home", "Home", OpenaiCompatible, HOME_URL, None);
    let renaming = update_provider(&config, "home", &provider_update("OPENAI", HOME_URL, None));
    assert_eq!(
        renaming,
        Err(invalid("A provider named OPENAI already exists."))
    );

    // A provider may keep its own name, in any case.
    let renamed = update_provider(
        &config,
        "personal",
        &provider_update(" openai ", OPENAI_URL, None),
    )
    .expect("its own name");
    assert_eq!(provider(&renamed, "personal").name, "openai");
}

#[test]
fn a_provider_that_needs_a_key_cannot_be_added_without_one() {
    let gemini_url = python_preset(Gemini).default_base_url;
    for api_key in [None, Some("")] {
        let raised = try_add(
            &environment(""),
            "g",
            "Gemini",
            Gemini,
            &gemini_url,
            api_key,
        );

        assert_eq!(
            raised,
            Err(invalid("Google Gemini needs an API key.")),
            "{api_key:?}"
        );
    }
}

#[test]
fn url_change_without_key_drops_it() {
    let config = add(
        &environment(""),
        "home",
        "Home",
        OpenaiCompatible,
        HOME_URL,
        Some(KEY),
    );

    let moved = update_provider(&config, "home", &provider_update("Home", LAN_URL, None))
        .expect("an optional key");

    let view = to_view(&moved);
    let home = view_of(&view, "home");
    assert_eq!(home.base_url, LAN_URL);
    assert!(!home.api_key_set);
    assert_eq!(home.api_key_hint, None);
    assert_eq!(provider(&moved, "home").api_key.expose(), "");

    let config = add(
        &environment(""),
        "personal",
        "OpenAI",
        Openai,
        OPENAI_URL,
        Some(KEY),
    );
    let raised = update_provider(
        &config,
        "personal",
        &provider_update("OpenAI", PROXY_URL, None),
    );
    assert_eq!(raised, Err(invalid("OpenAI needs an API key.")));
}

#[test]
fn same_url_keeps_the_key_and_a_new_url_may_bring_a_new_one() {
    let config = add(
        &environment(""),
        "home",
        "Home",
        OpenaiCompatible,
        HOME_URL,
        Some(KEY),
    );

    let renamed = update_provider(
        &config,
        "home",
        &provider_update("Home server", HOME_URL, None),
    )
    .expect("renamed");
    let moved = update_provider(
        &config,
        "home",
        &provider_update("Home", LAN_URL, Some(OTHER_KEY)),
    )
    .expect("moved");

    assert_eq!(
        provider(&renamed, "home"),
        &registered("home", "Home server", OpenaiCompatible, HOME_URL, KEY)
    );
    assert_eq!(provider(&moved, "home").base_url, LAN_URL);
    assert_eq!(provider(&moved, "home").api_key.expose(), OTHER_KEY);
}

#[test]
fn an_empty_key_removes_the_saved_one() {
    let config = add(
        &environment(""),
        "proxy",
        "Proxy",
        AnthropicCompatible,
        PROXY_URL,
        Some(KEY),
    );

    let cleared = update_provider(
        &config,
        "proxy",
        &provider_update("Proxy", PROXY_URL, Some("")),
    )
    .expect("an optional key");

    assert_eq!(provider(&cleared, "proxy").api_key.expose(), "");
    let raised = update_provider(
        &with_work(),
        "work",
        &provider_update("Anthropic at work", ANTHROPIC_URL, Some("")),
    );
    assert_eq!(raised, Err(invalid("Anthropic needs an API key.")));
}

#[test]
fn remove_provider_in_use_names_the_tasks() {
    let config = add(
        &environment(""),
        "home",
        "Gemma at home",
        OpenaiCompatible,
        HOME_URL,
        None,
    );
    let config = use_task(&config, Corrections, "home", "gemma");

    let raised = remove_provider(&config, "home");

    assert_eq!(
        raised,
        Err(in_use(
            "Gemma at home is used by Corrections: choose another provider for it first.",
            &[Corrections],
        ))
    );
    assert_eq!(
        raised.expect_err("in use").to_string(),
        "Gemma at home is used by Corrections: choose another provider for it first."
    );

    let config = follow(&config, Corrections);
    let removed = remove_provider(&config, "home").expect("no task uses it");

    assert_eq!(ids(&removed), ["environment"]);
    assert_eq!(removed.source(), Source::Saved);
}

#[test]
fn provider_in_use_message_agrees_with_the_tasks() {
    let cases: [(&str, &str, &[LlmTask], &str); 2] = [
        (
            "one task",
            "environment",
            &[Conversation],
            "Home is used by Conversation: choose another provider for it first.",
        ),
        (
            "two tasks",
            "home",
            &[Conversation, Corrections],
            "Home is used by Conversation and Corrections: choose another provider for them first.",
        ),
    ];
    for (case, corrections_on, users, message) in cases {
        let config = add(
            &environment(""),
            "home",
            "Home",
            OpenaiCompatible,
            HOME_URL,
            None,
        );
        let config = use_task(&config, Conversation, "home", "gemma");
        let config = use_task(&config, Corrections, corrections_on, "gemma-small");

        let raised = remove_provider(&config, "home");

        assert_eq!(raised, Err(in_use(message, users)), "{case}");
    }
}

#[test]
fn provider_in_use_names_notes_and_material() {
    // Spec, Settings and API: the new tasks are labelled "Notes" and "Material" in the api too.
    let config = add(
        &environment(""),
        "home",
        "Home",
        OpenaiCompatible,
        HOME_URL,
        None,
    );
    let config = use_task(&config, Material, "home", "gemma-small");

    assert_eq!(
        remove_provider(&config, "home"),
        Err(in_use(
            "Home is used by Material: choose another provider for it first.",
            &[Material],
        ))
    );

    let config = use_task(&config, Notes, "home", "gemma-small");
    assert_eq!(
        remove_provider(&config, "home"),
        Err(in_use(
            "Home is used by Notes and Material: choose another provider for them first.",
            &[Notes, Material],
        ))
    );
}

#[test]
fn provider_config_uses_the_saved_key_with_any_model() {
    let config = with_work();

    let tested = provider_config(&config, "work", "opus").expect("registered");

    assert_eq!(tested, reach(Anthropic, ANTHROPIC_URL, "opus", KEY));
    assert_eq!(tested.protocol(), WireProtocol::Anthropic);
    // Python's default model is "".
    assert_eq!(
        provider_config(&config, "work", "")
            .expect("registered")
            .model,
        ""
    );
    assert_eq!(
        provider(&config, "work").config("haiku"),
        reach(Anthropic, ANTHROPIC_URL, "haiku", KEY)
    );
    assert_eq!(
        provider_config(&config, "environment", ENV_MODEL)
            .expect("registered")
            .protocol(),
        WireProtocol::Openai
    );
}

/// The service makes the ids, so a clash is a bug (500 in Python, a `ValueError` that is not an
/// `InvalidSettingsError`), not the user's input. It must never replace a provider and its key.
/// Rust has no separate variant for it: `SettingsError::Invalid` with Python's message.
#[test]
fn add_provider_with_a_taken_id_is_a_programming_error() {
    for taken in ["work", "environment"] {
        let create = provider_create("Fresh", Openai, OPENAI_URL, Some(OTHER_KEY));
        let config = with_work();

        let raised = add_provider(&config, &create, taken);

        assert_eq!(
            raised,
            Err(invalid(&format!("provider id '{taken}' is already taken")))
        );
        assert!(!raised.expect_err("taken").to_string().contains(OTHER_KEY));
        assert_eq!(config, with_work());
    }
}

#[test]
fn names_compare_under_casefold() {
    // Global Constraints say `str.casefold()`, not `lower()`: "ß".lower() is still "ß".
    let config = add(
        &environment(""),
        "a",
        "Straße",
        OpenaiCompatible,
        HOME_URL,
        None,
    );

    let raised = try_add(&config, "b", "STRASSE", OpenaiCompatible, LAN_URL, None);

    assert_eq!(
        raised,
        Err(invalid("A provider named STRASSE already exists."))
    );
}

#[test]
fn a_dropped_key_does_not_come_back_with_the_old_url() {
    let config = add(
        &environment(""),
        "home",
        "Home",
        OpenaiCompatible,
        HOME_URL,
        Some(KEY),
    );

    let moved =
        update_provider(&config, "home", &provider_update("Home", LAN_URL, None)).expect("moved");
    let back =
        update_provider(&moved, "home", &provider_update("Home", HOME_URL, None)).expect("back");

    assert_eq!(provider(&back, "home").api_key.expose(), "");
    assert!(!secrets(&back.saved().providers).contains(&KEY));
}

#[test]
fn a_trailing_slash_is_the_same_url_and_keeps_the_key() {
    // Anti-goal: losing a saved key. URLs are compared after the contract's normalisation.
    let config = add(
        &environment(""),
        "home",
        "Home",
        OpenaiCompatible,
        HOME_URL,
        Some(KEY),
    );

    let edited = update_provider(
        &config,
        "home",
        &provider_update("Home", &format!("{HOME_URL}/"), None),
    )
    .expect("edited");

    assert_eq!(provider(&edited, "home").base_url, HOME_URL);
    assert_eq!(provider(&edited, "home").api_key.expose(), KEY);
}

#[test]
fn a_required_key_lost_on_upgrade_must_be_given_on_the_next_edit() {
    // The migration turns a key it cannot decrypt into "no key" (spec, Migration v0004). Such a
    // provider still loads and can be deleted, and a preset that requires a key must end up with
    // one when it is edited.
    let lost = registered("work", "Anthropic", Anthropic, ANTHROPIC_URL, "");
    let (merged, dropped) = merge_saved(
        &environment(""),
        &SavedLlmSettings {
            providers: vec![lost],
            tasks: BTreeMap::new(),
        },
    );
    assert!(dropped.is_empty(), "{dropped:?}");

    let raised = update_provider(
        &merged,
        "work",
        &provider_update("Anthropic", ANTHROPIC_URL, None),
    );
    assert_eq!(raised, Err(invalid("Anthropic needs an API key.")));

    let fixed = update_provider(
        &merged,
        "work",
        &provider_update("Anthropic", ANTHROPIC_URL, Some(KEY)),
    )
    .expect("a key given");
    assert_eq!(provider(&fixed, "work").api_key.expose(), KEY);
    assert_eq!(
        ids(&remove_provider(&merged, "work").expect("no task uses it")),
        ["environment"]
    );
}

#[test]
fn following_conversation_is_not_using_its_provider() {
    // Ledger ruling: only direct assignments count, so the message never asks the user to move a
    // task that only follows Conversation.
    let config = add(
        &environment(""),
        "home",
        "Home",
        OpenaiCompatible,
        HOME_URL,
        None,
    );
    let config = use_task(&config, Conversation, "home", "gemma");
    assert!(!config.tasks().contains_key(&Corrections));

    assert_eq!(
        remove_provider(&config, "home"),
        Err(in_use(
            "Home is used by Conversation: choose another provider for it first.",
            &[Conversation],
        ))
    );
}

#[test]
fn registry_order_survives_edits_removals_and_reloads() {
    // Ids that do not sort in creation order: the registry is a list, compare it as one.
    let environment = environment("");
    let mut config = environment.clone();
    for (provider_id, name) in [("zeta", "Zeta"), ("alpha", "Alpha"), ("mid", "Mid")] {
        config = add(&config, provider_id, name, OpenaiCompatible, HOME_URL, None);
    }
    let config =
        update_provider(&config, "zeta", &provider_update("Last", LAN_URL, None)).expect("edited");
    let config = remove_provider(&config, "alpha").expect("removed");

    let (merged, _) = merge_saved(&environment, &config.saved());

    let saved: Vec<String> = config.saved().providers.into_iter().map(|p| p.id).collect();
    assert_eq!(saved, ["zeta", "mid"]);
    for loaded in [&config, &merged] {
        assert_eq!(ids(loaded), ["environment", "zeta", "mid"]);
        let view = to_view(loaded);
        let listed: Vec<&str> = view.providers.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(listed, ["environment", "zeta", "mid"]);
    }
}

#[test]
fn error_types_keep_their_status_codes_apart() {
    // 404 comes from an unknown provider, 409 from one in use, 422 from invalid settings: an
    // unknown id must never come out as invalid input.
    let unknown_id = remove_provider(&with_work(), "ghost").expect_err("no such provider");
    let config = add(
        &environment(""),
        "home",
        "Home",
        OpenaiCompatible,
        HOME_URL,
        None,
    );
    let config = use_task(&config, Conversation, "home", "gemma");
    let still_used = remove_provider(&config, "home").expect_err("in use");

    assert_eq!(unknown_id, unknown("ghost"));
    assert_eq!(unknown_id.to_string(), "No provider with id ghost.");
    assert!(
        matches!(still_used, SettingsError::InUse { .. }),
        "{still_used:?}"
    );
    assert_eq!(
        still_used.to_string(),
        "Home is used by Conversation: choose another provider for it first."
    );
}

// ---------------------------------------------------------------- tasks

#[test]
fn corrections_follow_conversation() {
    let config = use_task(&with_work(), Corrections, "work", "haiku");
    let config = follow(&config, Corrections);

    assert!(!config.tasks().contains_key(&Corrections));
    assert_eq!(
        resolve_task(&config, Corrections),
        resolve_task(&config, Conversation)
    );
    assert_eq!(
        resolve_task(&config, Corrections),
        resolved(
            "environment",
            "OpenAI-compatible (environment)",
            reach(OpenaiCompatible, ENV_URL, ENV_MODEL, "")
        )
    );

    let config = use_task(&config, Conversation, "work", "sonnet");

    assert_eq!(
        resolve_task(&config, Corrections),
        resolve_task(&config, Conversation)
    );
    assert_eq!(resolve_task(&config, Corrections).config.model, "sonnet");
}

#[test]
fn assign_task_on_the_environment_config_saves() {
    let config = use_task(&environment(""), Corrections, "environment", "gemma-small");

    assert_eq!(config.source(), Source::Saved);
    assert_eq!(
        config.tasks(),
        &tasks(&[
            (Conversation, "environment", ENV_MODEL),
            (Corrections, "environment", "gemma-small"),
        ])
    );
}

#[test]
fn conversation_cannot_be_same_as_conversation() {
    let raised = assign_task(&environment(""), Conversation, &same_as_conversation());

    assert_eq!(
        raised,
        Err(invalid("Conversation needs its own provider and model."))
    );
}

#[test]
fn assign_task_to_unknown_provider() {
    let raised = assign_task(&environment(""), Corrections, &task_input("ghost", "m"));

    assert_eq!(raised, Err(unknown("ghost")));
    assert_eq!(
        raised.expect_err("unknown").to_string(),
        "No provider with id ghost."
    );
}

#[test]
fn unknown_provider_ids_are_lookup_errors() {
    let config = with_work();
    let raised = [
        (
            "update_provider",
            update_provider(&config, "ghost", &provider_update("Ghost", HOME_URL, None)).err(),
        ),
        ("remove_provider", remove_provider(&config, "ghost").err()),
        (
            "provider_config",
            provider_config(&config, "ghost", "m").err(),
        ),
    ];

    for (case, error) in raised {
        assert_eq!(error, Some(unknown("ghost")), "{case}");
        assert_eq!(
            error.as_ref().map(ToString::to_string).as_deref(),
            Some("No provider with id ghost."),
            "{case}"
        );
    }
}

#[test]
fn the_common_case_is_one_provider_and_one_model() {
    // Anti-goal "a harder common case": register the provider, pick the model, save. Corrections
    // needs nothing and follows.
    let config = use_task(&with_work(), Conversation, "work", "sonnet");

    let expected = resolved(
        "work",
        "Anthropic at work",
        reach(Anthropic, ANTHROPIC_URL, "sonnet", KEY),
    );
    assert_eq!(resolve_task(&config, Conversation), expected);
    assert_eq!(resolve_task(&config, Corrections), expected);
    assert_eq!(
        config.saved(),
        SavedLlmSettings {
            providers: vec![provider(&config, "work").clone()],
            tasks: tasks(&[(Conversation, "work", "sonnet")]),
        }
    );
    let same: Vec<bool> = to_view(&config)
        .tasks
        .iter()
        .map(|t| t.same_as_conversation)
        .collect();
    assert_eq!(same, [false, true, true, true]);
}

#[test]
fn tasks_come_out_in_display_order_whatever_the_mapping_order() {
    // The repository may load the rows in any order.
    let config = add(
        &environment(""),
        "home",
        "Home",
        OpenaiCompatible,
        HOME_URL,
        None,
    );
    let mut rows = BTreeMap::new();
    rows.insert(Material, assignment("home", "small"));
    rows.insert(Notes, assignment("home", "small"));
    rows.insert(Corrections, assignment("home", "small"));
    rows.insert(Conversation, assignment("home", "big"));
    let last_first =
        LlmConfig::new(config.providers().to_vec(), rows, Source::Saved).expect("a valid config");

    let listed: Vec<LlmTask> = to_view(&last_first).tasks.iter().map(|t| t.task).collect();
    assert_eq!(listed, [Conversation, Corrections, Notes, Material]);
    assert_eq!(
        remove_provider(&last_first, "home"),
        Err(in_use(
            "Home is used by Conversation, Corrections, Notes and Material: \
             choose another provider for them first.",
            &[Conversation, Corrections, Notes, Material],
        ))
    );
}

#[test]
fn a_task_body_built_without_validation_is_still_invalid_input() {
    // `TaskInput` rules these out; one that skipped validation still gets a 422, not a crash.
    let cases = [
        (
            "no model",
            TaskInput {
                provider_id: Some("environment".to_owned()),
                model: None,
                same_as_conversation: false,
            },
        ),
        (
            "no provider",
            TaskInput {
                provider_id: None,
                model: Some("m".to_owned()),
                same_as_conversation: false,
            },
        ),
    ];
    for (case, unchecked) in cases {
        let raised = assign_task(&environment(""), Corrections, &unchecked);

        assert_eq!(
            raised,
            Err(invalid("Choose a provider and a model.")),
            "{case}"
        );
    }
}

#[test]
fn config_needs_a_conversation_and_known_providers() {
    let environment = provider(&environment(""), "environment").clone();

    assert_eq!(
        LlmConfig::new(vec![environment.clone()], BTreeMap::new(), Source::Saved),
        Err("the conversation task needs a provider and a model".to_owned())
    );
    assert_eq!(
        LlmConfig::new(
            vec![environment],
            tasks(&[
                (Conversation, "environment", ENV_MODEL),
                (Corrections, "ghost", "m"),
            ]),
            Source::Saved,
        ),
        Err("the corrections task uses an unknown provider 'ghost'".to_owned())
    );
}

/// Not in the Python tests: there, `LlmConfig.__post_init__` checks the conversation first,
/// then the tasks in their mapping's order (always `LLM_TASKS` order in the domain).
#[test]
fn config_reports_the_first_broken_rule() {
    let environment = provider(&environment(""), "environment").clone();

    assert_eq!(
        LlmConfig::new(
            vec![environment.clone()],
            tasks(&[(Corrections, "ghost", "m")]),
            Source::Saved,
        ),
        Err("the conversation task needs a provider and a model".to_owned())
    );
    assert_eq!(
        LlmConfig::new(
            vec![environment],
            tasks(&[
                (Conversation, "environment", ENV_MODEL),
                (Material, "ghost-b", "m"),
                (Notes, "ghost-a", "m"),
            ]),
            Source::Saved,
        ),
        Err("the notes task uses an unknown provider 'ghost-a'".to_owned())
    );
}

/// Not in the Python tests: Python's providers are a `dict`, so an id cannot appear twice. Rust's
/// are a list, and the config refuses a second provider with an id it already has.
#[test]
fn config_needs_unique_provider_ids() {
    let config = add(
        &environment(""),
        "home",
        "Home",
        OpenaiCompatible,
        HOME_URL,
        None,
    );
    let environment = provider(&config, "environment").clone();
    let home = provider(&config, "home").clone();
    let twin = RegisteredProvider {
        name: "Other home".to_owned(),
        ..home.clone()
    };
    let impostor = RegisteredProvider {
        name: "Impostor".to_owned(),
        from_environment: false,
        ..environment.clone()
    };

    for (case, providers, id) in [
        (
            "home twice",
            vec![environment.clone(), home.clone(), twin],
            "home",
        ),
        (
            "environment twice",
            vec![environment, home, impostor],
            "environment",
        ),
    ] {
        let built = LlmConfig::new(providers, config.tasks().clone(), Source::Saved);

        let error = built.expect_err(case);
        assert!(error.contains(id), "{case}: {error}");
    }
}

/// Not in the Python tests (whose state machine accepts any of the broken rules' errors): when
/// several rules break at once, the error is the one the Python api raises, its checks running
/// in this order. Each outcome was checked against the Python api.
#[test]
fn several_broken_rules_give_pythons_first_error() {
    let work = with_work();
    // add_provider: the id, then the name, then the key.
    let clashing = provider_create("anthropic AT WORK", Openai, OPENAI_URL, None);
    assert_eq!(
        add_provider(&work, &clashing, "work"),
        Err(invalid("provider id 'work' is already taken"))
    );
    assert_eq!(
        add_provider(&work, &clashing, "new"),
        Err(invalid(
            "A provider named anthropic AT WORK already exists."
        ))
    );

    // update_provider: an unknown id, then the read-only provider, then the name, then the key.
    let taken_name = provider_update("Anthropic at work", HOME_URL, None);
    assert_eq!(
        update_provider(&work, "ghost", &taken_name),
        Err(unknown("ghost"))
    );
    assert_eq!(
        update_provider(&work, "environment", &taken_name),
        Err(invalid(READ_ONLY))
    );
    let config = add(&work, "home", "Home", Openai, OPENAI_URL, Some(KEY));
    // A taken name and a required key dropped by the new URL.
    assert_eq!(
        update_provider(
            &config,
            "home",
            &provider_update("ANTHROPIC AT WORK", HOME_URL, None)
        ),
        Err(invalid(
            "A provider named ANTHROPIC AT WORK already exists."
        ))
    );

    // assign_task: following the conversation, then a missing provider or model, then an unknown
    // provider. Following ignores any provider and model given with it.
    let environment = environment("");
    let ghost_without_model = TaskInput {
        provider_id: Some("ghost".to_owned()),
        model: None,
        same_as_conversation: false,
    };
    assert_eq!(
        assign_task(&environment, Corrections, &ghost_without_model),
        Err(invalid("Choose a provider and a model."))
    );
    let following_with_a_provider = TaskInput {
        provider_id: Some("environment".to_owned()),
        model: Some("x".to_owned()),
        same_as_conversation: true,
    };
    assert_eq!(
        assign_task(&environment, Conversation, &following_with_a_provider),
        Err(invalid("Conversation needs its own provider and model."))
    );
    let followed = assign_task(&environment, Corrections, &following_with_a_provider)
        .expect("Corrections follows");
    assert_eq!(followed.tasks(), environment.tasks());
}

/// Not in the Python tests: three tasks, as Python joins them.
#[test]
fn provider_in_use_names_three_tasks() {
    let mut config = add(
        &environment(""),
        "home",
        "Home",
        OpenaiCompatible,
        HOME_URL,
        None,
    );
    for task in [Conversation, Notes, Material] {
        config = use_task(&config, task, "home", "m");
    }

    assert_eq!(
        remove_provider(&config, "home"),
        Err(in_use(
            "Home is used by Conversation, Notes and Material: \
             choose another provider for them first.",
            &[Conversation, Notes, Material],
        ))
    );
}

/// Not in the Python tests: every change that goes through gives settings saved from the UI,
/// whatever the source of the config it starts from (Python's `_saved`), and so does a load.
#[test]
fn every_change_is_saved_settings() {
    let environment = environment(ENV_KEY);
    let home = registered("home", "Home", OpenaiCompatible, HOME_URL, "");
    // A config still on the environment's source, with a provider to edit and remove.
    let unsaved = LlmConfig::new(
        vec![provider(&environment, "environment").clone(), home],
        environment.tasks().clone(),
        Source::Environment,
    )
    .expect("a valid config");
    let edits = [
        (
            "add_provider",
            try_add(&unsaved, "new", "New", Ollama, OLLAMA_URL, None),
        ),
        (
            "update_provider",
            update_provider(&unsaved, "home", &provider_update("Home", HOME_URL, None)),
        ),
        ("remove_provider", remove_provider(&unsaved, "home")),
        (
            "assign_task",
            assign_task(&unsaved, Corrections, &task_input("home", "m")),
        ),
        (
            "assign_task, following",
            assign_task(&unsaved, Notes, &same_as_conversation()),
        ),
    ];

    for (case, outcome) in edits {
        let changed = outcome.unwrap_or_else(|error| panic!("{case}: {error}"));
        assert_eq!(changed.source(), Source::Saved, "{case}");
    }
    let (loaded, _) = merge_saved(&environment, &SavedLlmSettings::default());
    assert_eq!(loaded.source(), Source::Saved);
    assert_eq!(loaded.providers(), environment.providers());
    assert_eq!(loaded.tasks(), environment.tasks());
}

/// Not in the Python tests: a name given is kept as it is, even an empty one (Python tests
/// `name is not None`).
#[test]
fn environment_config_keeps_any_name_given() {
    let config = environment_config(Ollama, OLLAMA_URL, "gemma3", secret(""), Some(""));

    assert_eq!(provider(&config, ENVIRONMENT_PROVIDER_ID).name, "");
}

// ---------------------------------------------------------------- loading

#[test]
fn merge_saved_drops_dangling_tasks() {
    let work = registered("work", "Anthropic at work", Anthropic, ANTHROPIC_URL, KEY);
    let saved = SavedLlmSettings {
        providers: vec![work.clone()],
        tasks: tasks(&[
            (Conversation, "work", "sonnet"),
            (Corrections, "gone", "haiku"),
        ]),
    };

    let (merged, dropped) = merge_saved(&environment(""), &saved);

    assert_eq!(dropped, [Corrections]);
    assert_eq!(merged.source(), Source::Saved);
    assert_eq!(ids(&merged), ["environment", "work"]);
    assert_eq!(merged.tasks(), &tasks(&[(Conversation, "work", "sonnet")]));
    assert_eq!(
        resolve_task(&merged, Corrections),
        resolve_task(&merged, Conversation)
    );

    // A dangling Conversation falls back to the environment's.
    let saved = SavedLlmSettings {
        providers: vec![work],
        tasks: tasks(&[(Conversation, "gone", "x")]),
    };

    let (merged, dropped) = merge_saved(&environment(""), &saved);

    assert_eq!(dropped, [Conversation]);
    assert_eq!(
        merged.tasks(),
        &tasks(&[(Conversation, "environment", ENV_MODEL)])
    );
}

#[test]
fn merge_saved_without_a_conversation_uses_the_environment_silently() {
    // A missing Conversation is not a dangling one: nothing was dropped, nothing to warn about.
    let cases = [
        ("no tasks", BTreeMap::new()),
        ("only corrections", tasks(&[(Corrections, "work", "haiku")])),
    ];
    for (case, saved_tasks) in cases {
        let environment = environment("");
        let work = provider(&with_work(), "work").clone();

        let (merged, dropped) = merge_saved(
            &environment,
            &SavedLlmSettings {
                providers: vec![work],
                tasks: saved_tasks.clone(),
            },
        );

        assert!(dropped.is_empty(), "{case}: {dropped:?}");
        assert_eq!(merged.source(), Source::Saved, "{case}");
        let mut expected = saved_tasks;
        expected.insert(Conversation, environment.tasks()[&Conversation].clone());
        assert_eq!(merged.tasks(), &expected, "{case}");
        assert_eq!(ids(&merged), ["environment", "work"], "{case}");
    }
}

#[test]
fn merge_saved_drops_notes_and_material_on_a_gone_provider_and_they_follow_again() {
    // A provider deleted outside the api (or a broken row): the new tasks fall back like
    // Corrections does, to "Same as conversation", and are reported as dropped in task order.
    let work = provider(&with_work(), "work").clone();
    let mut rows = BTreeMap::new();
    rows.insert(Material, assignment("gone", "small"));
    rows.insert(Notes, assignment("gone", "small"));
    rows.insert(Conversation, assignment("work", "sonnet"));
    let saved = SavedLlmSettings {
        providers: vec![work],
        tasks: rows,
    };

    let (merged, dropped) = merge_saved(&environment(""), &saved);

    assert_eq!(dropped, [Notes, Material]);
    assert_eq!(merged.tasks(), &tasks(&[(Conversation, "work", "sonnet")]));
    for task in [Notes, Material] {
        assert_eq!(
            resolve_task(&merged, task),
            resolve_task(&merged, Conversation),
            "{task}"
        );
    }
}

#[test]
fn merge_saved_puts_the_environments_conversation_first() {
    // The service leaves out a conversation still on the environment's own assignment, so the
    // rows come back without it and it is restored last: the config still lists it first.
    let environment = environment("");
    let work = provider(&with_work(), "work").clone();
    let saved = SavedLlmSettings {
        providers: vec![work],
        tasks: tasks(&[(Material, "work", "haiku"), (Corrections, "work", "haiku")]),
    };

    let (merged, _) = merge_saved(&environment, &saved);

    assert_eq!(
        task_order(merged.tasks()),
        [Conversation, Corrections, Material]
    );
}

/// Not in the Python tests: every task on a gone provider, and a mix. The dropped tasks come in
/// `LLM_TASKS` order, and a dropped conversation goes back to the environment's.
#[test]
fn merge_saved_reports_dropped_tasks_in_task_order() {
    let environment = environment(ENV_KEY);
    let work = provider(&with_work(), "work").clone();
    let all_gone = SavedLlmSettings {
        providers: vec![work.clone()],
        tasks: tasks(&[
            (Material, "gone", "m"),
            (Notes, "lost", "m"),
            (Corrections, "gone", "m"),
            (Conversation, "lost", "m"),
        ]),
    };

    let (merged, dropped) = merge_saved(&environment, &all_gone);

    assert_eq!(dropped, LLM_TASKS);
    assert_eq!(merged.tasks(), environment.tasks());
    assert_eq!(ids(&merged), ["environment", "work"]);
    assert_eq!(merged.source(), Source::Saved);

    let some_gone = SavedLlmSettings {
        providers: vec![work],
        tasks: tasks(&[
            (Conversation, "gone", "x"),
            (Corrections, "work", "haiku"),
            (Material, "gone", "y"),
        ]),
    };

    let (merged, dropped) = merge_saved(&environment, &some_gone);

    assert_eq!(dropped, [Conversation, Material]);
    assert_eq!(
        merged.tasks(),
        &tasks(&[
            (Conversation, "environment", ENV_MODEL),
            (Corrections, "work", "haiku"),
        ])
    );
}

#[test]
fn tasks_stay_in_display_order_whichever_is_assigned_first() {
    // Two configs with the same assignments are the same config, and save the same rows in the
    // same order, however the learner got there.
    let config = with_work();
    let config = use_task(&config, Material, "work", "haiku");
    let config = use_task(&config, Notes, "environment", ENV_MODEL);
    let config = use_task(&config, Corrections, "work", "haiku");

    assert_eq!(task_order(config.tasks()), LLM_TASKS);
    assert_eq!(task_order(&config.saved().tasks), LLM_TASKS);

    // Following the conversation again and choosing a provider anew keeps the order.
    let config = follow(&config, Notes);
    assert_eq!(
        task_order(config.tasks()),
        [Conversation, Corrections, Material]
    );
    let config = use_task(&config, Notes, "work", "sonnet");
    assert_eq!(task_order(config.tasks()), LLM_TASKS);

    // A change that is not about tasks leaves them as they are.
    let config = add(&config, "home", "Home", OpenaiCompatible, HOME_URL, None);
    let removed = remove_provider(&config, "home").expect("no task uses it");
    assert_eq!(task_order(removed.tasks()), task_order(config.tasks()));
}

/// Not in the Python tests: only a hand-edited database repeats an id. Python's dict keeps the
/// id in its first place with its last row; a row with the environment's id is still skipped.
#[test]
fn merge_saved_keeps_a_repeated_id_in_its_first_place_with_its_last_value() {
    let environment = environment("");
    let first = registered("a", "A one", OpenaiCompatible, HOME_URL, "");
    let other = registered("b", "B", OpenaiCompatible, HOME_URL, "");
    let impostor = registered("environment", "Impostor", Openai, OPENAI_URL, KEY);
    let last = registered("a", "A two", Ollama, "http://other:1", "");
    let saved = SavedLlmSettings {
        providers: vec![first, other.clone(), impostor, last.clone()],
        tasks: tasks(&[(Notes, "a", "n")]),
    };

    let (merged, dropped) = merge_saved(&environment, &saved);

    assert!(dropped.is_empty(), "{dropped:?}");
    assert_eq!(
        merged.providers(),
        [
            provider(&environment, "environment").clone(),
            last.clone(),
            other
        ]
    );
    assert_eq!(
        merged.tasks(),
        &tasks(&[(Conversation, "environment", ENV_MODEL), (Notes, "a", "n")])
    );
    assert_eq!(resolve_task(&merged, Notes).config, last.config("n"));
}

// ---------------------------------------------------------------- model lists

#[test]
fn listing_connection_reuses_key_only_for_same_provider_and_url() {
    let config = add(
        &with_work(),
        "proxy",
        "Proxy",
        Anthropic,
        PROXY_URL,
        Some(OTHER_KEY),
    );

    let key_for = |base_url: &str, provider_id: Option<&str>, api_key: Option<&str>| {
        let connection = provider_connection(Anthropic, base_url, provider_id, api_key);
        listing_connection(&config, &connection)
            .api_key
            .expose()
            .to_owned()
    };

    let same = provider_connection(Anthropic, ANTHROPIC_URL, Some("work"), None);
    assert_eq!(
        listing_connection(&config, &same),
        reach(Anthropic, ANTHROPIC_URL, "", KEY)
    );
    assert_eq!(key_for(PROXY_URL, Some("proxy"), None), OTHER_KEY);
    assert_eq!(key_for(PROXY_URL, Some("work"), None), ""); // another URL
    assert_eq!(key_for(ANTHROPIC_URL, Some("proxy"), None), ""); // another provider
    assert_eq!(key_for(ANTHROPIC_URL, None, None), ""); // no provider
    assert_eq!(key_for(ANTHROPIC_URL, Some("ghost"), None), ""); // no such provider
    // A key typed in the form wins; an empty one means no key.
    assert_eq!(
        key_for(ANTHROPIC_URL, Some("work"), Some(OTHER_KEY)),
        OTHER_KEY
    );
    assert_eq!(key_for(ANTHROPIC_URL, Some("work"), Some("")), "");
}

#[test]
fn listing_connection_needs_the_same_preset_and_url() {
    // A provider's preset never changes (`ProviderUpdate` has no kind), so another preset is
    // another provider, and it would send the key in another protocol's header. The environment
    // entry follows the same rule: its key only goes to the server it was configured for. An
    // unsaved connection never borrows the environment's key.
    let cases = [
        (
            "environment, its own server",
            Some("environment"),
            OpenaiCompatible,
            ENV_URL.to_owned(),
            ENV_KEY,
        ),
        (
            "environment, another URL",
            Some("environment"),
            OpenaiCompatible,
            HOME_URL.to_owned(),
            "",
        ),
        (
            "environment, another preset",
            Some("environment"),
            Openai,
            ENV_URL.to_owned(),
            "",
        ),
        (
            "same URL with a trailing slash",
            Some("work"),
            Anthropic,
            format!("{ANTHROPIC_URL}/"),
            KEY,
        ),
        (
            "another preset at the same URL",
            Some("work"),
            AnthropicCompatible,
            ANTHROPIC_URL.to_owned(),
            "",
        ),
        (
            "unsaved connection to the environment's server",
            None,
            OpenaiCompatible,
            ENV_URL.to_owned(),
            "",
        ),
    ];
    for (case, provider_id, kind, base_url, expected) in cases {
        let config = add(
            &environment(ENV_KEY),
            "work",
            "Work",
            Anthropic,
            ANTHROPIC_URL,
            Some(KEY),
        );
        let connection = provider_connection(kind, &base_url, provider_id, None);

        let listed = listing_connection(&config, &connection);

        assert_eq!(listed.api_key.expose(), expected, "{case}");
        assert_eq!((listed.kind, listed.model.as_str()), (kind, ""), "{case}");
    }
}

/// Not in the Python tests: the saved key is reused only when both the kind and the URL are the
/// provider's own, and the result always reaches the connection's kind and URL.
#[test]
fn listing_connection_needs_both_the_kind_and_the_url() {
    let config = with_work();
    let cases = [
        (Anthropic, ANTHROPIC_URL, KEY),
        (Anthropic, PROXY_URL, ""),
        (AnthropicCompatible, ANTHROPIC_URL, ""),
        (AnthropicCompatible, PROXY_URL, ""),
    ];
    for (kind, base_url, expected) in cases {
        let connection = provider_connection(kind, base_url, Some("work"), None);

        let listed = listing_connection(&config, &connection);

        assert_eq!(
            listed,
            reach(kind, base_url, "", expected),
            "{kind} at {base_url}"
        );
    }
}

/// Not in the Python tests: the URLs are compared as they are, with no normalisation of their
/// own. A connection the contract did not check keeps a trailing slash or a host in capitals,
/// and a saved URL with a trailing slash (only a hand-edited database holds one) matches no
/// checked connection. Python gives no key in each case.
#[test]
fn listing_connection_compares_urls_exactly() {
    let config = with_work();
    for base_url in [
        format!("{ANTHROPIC_URL}/"),
        "https://API.anthropic.com".to_owned(),
    ] {
        let unchecked = ProviderConnection {
            kind: Anthropic,
            base_url: base_url.clone(),
            api_key: None,
            provider_id: Some("work".to_owned()),
        };

        let listed = listing_connection(&config, &unchecked);

        assert_eq!(listed, reach(Anthropic, &base_url, "", ""), "{base_url}");
    }

    let slashed = registered("s", "S", Anthropic, &format!("{ANTHROPIC_URL}/"), KEY);
    let (merged, _) = merge_saved(
        &environment(""),
        &SavedLlmSettings {
            providers: vec![slashed],
            tasks: BTreeMap::new(),
        },
    );
    let checked = provider_connection(Anthropic, &format!("{ANTHROPIC_URL}/"), Some("s"), None);
    assert_eq!(checked.base_url, ANTHROPIC_URL);

    assert_eq!(listing_connection(&merged, &checked).api_key.expose(), "");
}

// ---------------------------------------------------------------- the view

#[test]
fn to_view_never_contains_a_key() {
    let config = add(
        &environment(ENV_KEY),
        "work",
        "Work",
        Anthropic,
        ANTHROPIC_URL,
        Some(KEY),
    );
    let config = add(
        &config,
        "home",
        "Home",
        OpenaiCompatible,
        HOME_URL,
        Some(SHORT_KEY),
    );
    let config = add(&config, "laptop", "Laptop", Ollama, OLLAMA_URL, None);

    let view = to_view(&config);

    let body = json_of(&view);
    for key in [ENV_KEY, KEY, SHORT_KEY] {
        assert!(!body.contains(key), "{body}");
    }
    let hints: HashMap<&str, (bool, Option<&str>)> = view
        .providers
        .iter()
        .map(|p| (p.id.as_str(), (p.api_key_set, p.api_key_hint.as_deref())))
        .collect();
    assert_eq!(hints["work"], (true, Some(hint(KEY).as_str())));
    assert_eq!(hints["home"], (true, None)); // too short to hint safely
    assert_eq!(hints["laptop"], (false, None));
}

#[test]
fn key_hint_needs_twelve_characters() {
    assert_eq!(KEY_HINT_MIN_LENGTH, 12);
    for (length, hinted) in [(11, false), (12, true)] {
        let api_key = format!("{}wxyz", "k".repeat(length - 4));
        let config = add(
            &environment(""),
            "home",
            "Home",
            OpenaiCompatible,
            HOME_URL,
            Some(&api_key),
        );

        let view = to_view(&config);

        let [_, home] = view.providers.as_slice() else {
            panic!("not two providers: {:?}", view.providers)
        };
        assert!(home.api_key_set, "{length}");
        assert_eq!(
            home.api_key_hint.as_deref(),
            hinted.then_some("…wxyz"),
            "{length}"
        );
    }
}

#[test]
fn view_lists_providers_in_registry_order_and_every_task() {
    let config = with_work();
    let config = add(&config, "laptop", "Laptop", Ollama, OLLAMA_URL, None);
    let config = use_task(&config, Conversation, "work", "sonnet");
    // An edit keeps the provider in its place.
    let config = update_provider(
        &config,
        "work",
        &provider_update("Work", ANTHROPIC_URL, None),
    )
    .expect("edited");

    let view = to_view(&config);

    assert_eq!(view.source, Source::Saved);
    assert_eq!(
        view.providers,
        [
            RegisteredProviderView {
                id: "environment".to_owned(),
                name: "OpenAI-compatible (environment)".to_owned(),
                kind: OpenaiCompatible,
                base_url: ENV_URL.to_owned(),
                api_key_set: false,
                api_key_hint: None,
                from_environment: true,
            },
            RegisteredProviderView {
                id: "work".to_owned(),
                name: "Work".to_owned(),
                kind: Anthropic,
                base_url: ANTHROPIC_URL.to_owned(),
                api_key_set: true,
                api_key_hint: Some(hint(KEY)),
                from_environment: false,
            },
            RegisteredProviderView {
                id: "laptop".to_owned(),
                name: "Laptop".to_owned(),
                kind: Ollama,
                base_url: OLLAMA_URL.to_owned(),
                api_key_set: false,
                api_key_hint: None,
                from_environment: false,
            },
        ]
    );
    assert_eq!(
        view.tasks,
        [
            on(Conversation, "work", "sonnet"),
            following(Corrections),
            following(Notes),
            following(Material),
        ]
    );
    assert_eq!(to_view(&environment("")).source, Source::Environment);
}

#[test]
fn reprs_never_show_a_key() {
    // Domain objects end up in log lines and panics.
    let config = add(
        &environment(ENV_KEY),
        "work",
        "Work",
        Anthropic,
        ANTHROPIC_URL,
        Some(KEY),
    );
    let config = use_task(&config, Corrections, "work", "haiku");
    let listed = provider_connection(Anthropic, ANTHROPIC_URL, Some("work"), None);
    let shown = [
        format!("{config:?} {config:#?}"),
        format!("{:?}", config.saved()),
        format!("{:?}", merge_saved(&environment(ENV_KEY), &config.saved())),
        format!("{:?}", provider(&config, "work")),
        format!("{:?}", resolve_task(&config, Corrections)),
        format!("{:?}", provider_config(&config, "environment", "")),
        format!("{:?}", listing_connection(&config, &listed)),
    ];

    let text = shown.join("\n");

    assert!(!text.contains(KEY), "{text}");
    assert!(!text.contains(ENV_KEY), "{text}");
}

// ---------------------------------------------------------------- against the Python api

#[test]
fn presets_match_python() {
    let python = golden().presets;

    assert_eq!(presets(), python.as_slice());
    for info in &python {
        assert_eq!(preset(info.kind), info);
        let reached = ProviderConfig {
            kind: info.kind,
            base_url: info.default_base_url.clone(),
            model: String::new(),
            api_key: Secret::default(),
        };
        assert_eq!(reached.protocol(), info.protocol, "{}", info.kind);
    }
}

/// Names collide as Python's `str.casefold` says, with one deliberate, ledgered difference: the
/// pairs marked `rust_follows_unicode` hold letters new in Unicode 17, which Python's Unicode 16
/// leaves unfolded. The rule is "names compare without regard to case" and the Rust api folds
/// with Unicode 17's tables, so those names must collide here (and the test fails if a future
/// table stops folding them).
#[test]
fn names_compare_with_unicode_case_folding() {
    let Golden {
        unicode_version,
        names: pairs,
        ..
    } = golden();
    assert!(pairs.iter().any(|pair| pair.casefold_equal));
    assert!(pairs.iter().any(|pair| !pair.casefold_equal));

    assert!(pairs.iter().any(|pair| pair.rust_follows_unicode.is_some()));

    // Every pair, so a failure lists all the names that compare unlike the golden.
    let mut disagreements = Vec::new();
    for pair in &pairs {
        let case = format!("{:?} then {:?}", pair.first, pair.second);
        assert_eq!(pair.on_add.is_some(), pair.casefold_equal, "{case}");
        // The contract leaves these names as they are.
        assert_eq!(
            provider_create(&pair.second, OpenaiCompatible, LAN_URL, None).name,
            pair.second,
            "{case}"
        );
        let config = add(
            &environment(""),
            "a",
            &pair.first,
            OpenaiCompatible,
            LAN_URL,
            None,
        );

        let added = try_add(&config, "b", &pair.second, OpenaiCompatible, LAN_URL, None);
        let other = add(&config, "b", "Placeholder", OpenaiCompatible, LAN_URL, None);
        let renamed = update_provider(&other, "b", &provider_update(&pair.second, LAN_URL, None));

        let (expected, by) = match &pair.rust_follows_unicode {
            // The ruling: Python's Unicode keeps these apart, Rust's newer one folds them.
            Some(version) => {
                assert!(!pair.casefold_equal, "{case}: Python folds them already");
                let collision = format!("A provider named {} already exists.", pair.second);
                (
                    (Some(invalid(&collision)), Some(invalid(&collision))),
                    format!("Unicode {version}, the ruling"),
                )
            }
            None => (
                (
                    pair.on_add.as_deref().map(invalid),
                    pair.on_rename.as_deref().map(invalid),
                ),
                format!("Python's str.casefold, Unicode {unicode_version}"),
            ),
        };
        let got = (added.err(), renamed.err());
        if got != expected {
            disagreements.push(format!("{case}: {by} {expected:?}, Rust {got:?}"));
        }
    }
    assert!(
        disagreements.is_empty(),
        "names that compare unlike the golden:\n{}",
        disagreements.join("\n")
    );
}

#[test]
fn key_hints_count_characters_as_python_does() {
    for case in golden().hints {
        let expected = (case.api_key_set, case.api_key_hint.as_deref());

        // The environment's key, which no contract checks.
        let view = to_view(&environment(&case.value));
        let entry = the_only_provider(&view);
        assert_eq!(
            (entry.api_key_set, entry.api_key_hint.as_deref()),
            expected,
            "the environment's {:?}",
            case.value
        );

        // An added provider's key, unchecked (the contract lets only printable ASCII in).
        let unchecked = ProviderCreate {
            name: "Home".to_owned(),
            kind: OpenaiCompatible,
            base_url: HOME_URL.to_owned(),
            api_key: Some(case.value.clone()),
        };
        let config = add_provider(&environment(""), &unchecked, "home").expect("an optional key");
        let view = to_view(&config);
        let home = view_of(&view, "home");
        assert_eq!(
            (home.api_key_set, home.api_key_hint.as_deref()),
            expected,
            "an added {:?}",
            case.value
        );
    }
}

#[test]
fn environment_config_strips_every_trailing_slash() {
    for case in golden().environment_urls {
        let config = environment_config(OpenaiCompatible, &case.given, ENV_MODEL, secret(""), None);

        assert_eq!(
            provider(&config, ENVIRONMENT_PROVIDER_ID).base_url,
            case.kept,
            "{:?}",
            case.given
        );
    }
}

// ---------------------------------------------------------------- any sequence

/// Runs and steps per run, as the Python test's Hypothesis settings.
const RUNS: u64 = 150;
const STEPS: usize = 40;

const NAMES: [&str; 6] = [
    "Home",
    " HOME ",
    "Work",
    "Straße",
    "STRASSE",
    "OpenAI-compatible (environment)",
];
/// The user never types the environment's key, so it must never show up in the saved settings.
const KEYS: [Option<&str>; 5] = [None, Some(""), Some(KEY), Some(OTHER_KEY), Some(SHORT_KEY)];
const MODELS: [&str; 2] = ["big", "small"];
const EVERY_KEY: [&str; 4] = [ENV_KEY, KEY, OTHER_KEY, SHORT_KEY];

type Outcome = Result<LlmConfig, SettingsError>;

/// `SplitMix64`: a seeded stream, so a failing walk can be replayed.
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        let bound = u64::try_from(bound).expect("a small bound");
        usize::try_from(self.next_u64() % bound).expect("below a usize bound")
    }

    fn pick<T: Clone>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())].clone()
    }
}

/// `str.casefold` for the machine's names: lower case, and `ß` as `ss`
/// (`names_compare_with_unicode_case_folding` covers the rest).
fn fold(name: &str) -> String {
    name.to_lowercase().replace('ß', "ss")
}

fn one(message: &str) -> BTreeSet<String> {
    BTreeSet::from([message.to_owned()])
}

/// Whether the change went through. With `errors`, it must fail with one of them (when several
/// rules break at once, the spec does not say which one wins).
fn went_through(outcome: &Outcome, errors: &BTreeSet<String>) -> bool {
    if errors.is_empty() {
        assert!(
            outcome.is_ok(),
            "expected the change to go through: {outcome:?}"
        );
        return true;
    }
    match outcome {
        Err(SettingsError::Invalid(message)) => {
            assert!(
                errors.contains(message),
                "{message:?} is not one of {errors:?}"
            );
        }
        other => panic!("expected one of {errors:?}, got {other:?}"),
    }
    false
}

fn expect_unknown(outcome: &Outcome, provider_id: &str) {
    assert_eq!(outcome.as_ref().err(), Some(&unknown(provider_id)));
    assert_eq!(
        outcome.as_ref().err().map(ToString::to_string),
        Some(format!("No provider with id {provider_id}."))
    );
}

/// Any sequence of adds, edits, removals, assignments and reloads, checked against a plain model
/// of the spec's rules.
struct Machine<'a> {
    environment: LlmConfig,
    environment_before: LlmConfig,
    config: LlmConfig,
    changed: bool,
    next_id: u32,
    // The model: providers in registry order, the task table, and per provider the (URL, key)
    // pairs the user typed together.
    providers: Vec<RegisteredProvider>,
    tasks: BTreeMap<LlmTask, TaskAssignment>,
    entered: HashMap<String, BTreeSet<(String, String)>>,
    presets: Vec<ProviderInfo>,
    urls: [String; 5],
    log: &'a RefCell<Vec<String>>,
}

impl<'a> Machine<'a> {
    fn new(log: &'a RefCell<Vec<String>>) -> Self {
        let start = environment(ENV_KEY);
        Self {
            environment_before: start.clone(),
            config: start.clone(),
            changed: false,
            next_id: 0,
            providers: start.providers().to_vec(),
            tasks: start.tasks().clone(),
            entered: HashMap::new(),
            presets: golden().presets,
            urls: [
                HOME_URL.to_owned(),
                format!("{HOME_URL}/"),
                LAN_URL.to_owned(),
                ANTHROPIC_URL.to_owned(),
                ENV_URL.to_owned(),
            ],
            environment: start,
            log,
        }
    }

    fn note(&self, step: String) {
        self.log.borrow_mut().push(step);
    }

    fn apply(&mut self, change: impl FnOnce(&LlmConfig) -> Outcome) -> Outcome {
        let before = self.config.clone();
        let outcome = change(&self.config);
        assert_eq!(
            self.config, before,
            "a change mutated the config it was given"
        );
        match &outcome {
            Ok(config) => {
                self.config = config.clone();
                self.changed = true;
            }
            Err(error) => {
                let shown = format!("{error} {error:?}");
                assert!(EVERY_KEY.iter().all(|&key| !shown.contains(key)), "{shown}");
            }
        }
        outcome
    }

    fn model(&self, provider_id: &str) -> Option<&RegisteredProvider> {
        self.providers.iter().find(|p| p.id == provider_id)
    }

    fn pick_id(&self, rng: &mut Rng) -> String {
        let mut ids: Vec<&str> = self.providers.iter().map(|p| p.id.as_str()).collect();
        ids.push("ghost");
        rng.pick(&ids).to_owned()
    }

    fn name_taken(&self, name: &str, except_id: Option<&str>) -> BTreeSet<String> {
        let taken = self
            .providers
            .iter()
            .filter(|p| Some(p.id.as_str()) != except_id)
            .any(|p| fold(&p.name) == fold(name));
        if taken {
            one(&format!("A provider named {name} already exists."))
        } else {
            BTreeSet::new()
        }
    }

    fn needs_key(&self, kind: ProviderKind, api_key: &str) -> BTreeSet<String> {
        let info = self
            .presets
            .iter()
            .find(|info| info.kind == kind)
            .expect("a preset");
        if info.api_key == ApiKeyPolicy::Required && api_key.is_empty() {
            one(&format!("{} needs an API key.", info.label))
        } else {
            BTreeSet::new()
        }
    }

    fn step(&mut self, rng: &mut Rng) {
        let rules = if self.changed { 6 } else { 5 };
        match rng.below(rules) {
            0 => self.add(rng),
            1 => self.update(rng),
            2 => self.remove(rng),
            3 => self.assign(rng),
            4 => self.follow_conversation(rng),
            _ => self.reload(),
        }
        self.check();
    }

    fn add(&mut self, rng: &mut Rng) {
        let (name, kind) = (rng.pick(&NAMES), rng.pick(&KINDS));
        let (base_url, api_key) = (rng.pick(&self.urls), rng.pick(&KEYS));
        let new_id = format!("p{}", self.next_id);
        self.next_id += 1;
        self.note(format!(
            "add {new_id}: {name:?}, {kind}, {base_url}, key {api_key:?}"
        ));
        let create = provider_create(name, kind, &base_url, api_key);

        let outcome = self.apply(|config| add_provider(config, &create, &new_id));

        let mut errors = self.name_taken(&create.name, None);
        errors.extend(self.needs_key(kind, api_key.unwrap_or("")));
        if went_through(&outcome, &errors) {
            self.providers.push(RegisteredProvider {
                id: new_id.clone(),
                name: create.name.clone(),
                kind,
                base_url: create.base_url.clone(),
                api_key: secret(api_key.unwrap_or("")),
                from_environment: false,
            });
            if let Some(key) = api_key.filter(|key| !key.is_empty()) {
                self.entered
                    .insert(new_id, BTreeSet::from([(create.base_url, key.to_owned())]));
            }
        }
    }

    fn update(&mut self, rng: &mut Rng) {
        let provider_id = self.pick_id(rng);
        let (name, base_url, api_key) = (rng.pick(&NAMES), rng.pick(&self.urls), rng.pick(&KEYS));
        self.note(format!(
            "update {provider_id}: {name:?}, {base_url}, key {api_key:?}"
        ));
        let update = provider_update(name, &base_url, api_key);

        let outcome = self.apply(|config| update_provider(config, &provider_id, &update));

        let Some(current) = self.model(&provider_id).cloned() else {
            expect_unknown(&outcome, &provider_id);
            return;
        };
        if current.from_environment {
            went_through(&outcome, &one(READ_ONLY));
            return;
        }
        let new_key = match api_key {
            Some(key) => key.to_owned(),
            None if update.base_url == current.base_url => current.api_key.expose().to_owned(),
            None => String::new(),
        };
        let mut errors = self.name_taken(&update.name, Some(&provider_id));
        errors.extend(self.needs_key(current.kind, &new_key));
        if went_through(&outcome, &errors) {
            let entry = self
                .providers
                .iter_mut()
                .find(|p| p.id == provider_id)
                .expect("in the model");
            entry.name.clone_from(&update.name);
            entry.base_url.clone_from(&update.base_url);
            entry.api_key = secret(&new_key);
            if let Some(key) = api_key.filter(|key| !key.is_empty()) {
                self.entered
                    .entry(provider_id)
                    .or_default()
                    .insert((update.base_url, key.to_owned()));
            }
        }
    }

    fn remove(&mut self, rng: &mut Rng) {
        let provider_id = self.pick_id(rng);
        self.note(format!("remove {provider_id}"));

        let outcome = self.apply(|config| remove_provider(config, &provider_id));

        let Some(current) = self.model(&provider_id) else {
            expect_unknown(&outcome, &provider_id);
            return;
        };
        if current.from_environment {
            // Read-only wins over in use.
            went_through(&outcome, &one(READ_ONLY));
            return;
        }
        let users: Vec<LlmTask> = LLM_TASKS
            .into_iter()
            .filter(|task| {
                self.tasks
                    .get(task)
                    .is_some_and(|assigned| assigned.provider_id == provider_id)
            })
            .collect();
        if !users.is_empty() {
            match &outcome {
                Err(SettingsError::InUse { tasks, .. }) => assert_eq!(tasks, &users),
                other => panic!("expected {provider_id} in use by {users:?}, got {other:?}"),
            }
            return;
        }
        assert!(outcome.is_ok(), "{outcome:?}");
        self.providers.retain(|p| p.id != provider_id);
        self.entered.remove(&provider_id);
    }

    fn assign(&mut self, rng: &mut Rng) {
        let provider_id = self.pick_id(rng);
        let (task, model) = (rng.pick(&LLM_TASKS), rng.pick(&MODELS));
        self.note(format!("assign {task} to {provider_id}, {model}"));

        let outcome =
            self.apply(|config| assign_task(config, task, &task_input(&provider_id, model)));

        if self.model(&provider_id).is_none() {
            expect_unknown(&outcome, &provider_id);
            return;
        }
        assert!(outcome.is_ok(), "{outcome:?}");
        self.tasks.insert(task, assignment(&provider_id, model));
    }

    fn follow_conversation(&mut self, rng: &mut Rng) {
        let task = rng.pick(&LLM_TASKS);
        self.note(format!("{task} follows the conversation"));

        let outcome = self.apply(|config| assign_task(config, task, &same_as_conversation()));

        let own = if task == Conversation {
            one("Conversation needs its own provider and model.")
        } else {
            BTreeSet::new()
        };
        if went_through(&outcome, &own) {
            self.tasks.remove(&task);
        }
    }

    /// What the service does between requests: save, then load on top of the environment.
    fn reload(&mut self) {
        self.note("reload".to_owned());
        let (config, dropped) = merge_saved(&self.environment, &self.config.saved());
        assert!(dropped.is_empty(), "{dropped:?}");
        self.config = config;
    }

    fn check(&self) {
        self.follows_the_model();
        self.tasks_are_in_display_order();
        self.the_view_never_holds_a_key();
        self.keys_only_go_where_they_were_entered();
        self.saving_keeps_environment_secrets_out_and_reloads_as_it_was();
    }

    fn follows_the_model(&self) {
        assert_eq!(self.config.providers(), self.providers.as_slice());
        assert_eq!(self.config.tasks(), &self.tasks);
        let source = if self.changed {
            Source::Saved
        } else {
            Source::Environment
        };
        assert_eq!(self.config.source(), source);
        for task in LLM_TASKS {
            let assigned = self.tasks.get(&task).unwrap_or(&self.tasks[&Conversation]);
            let entry = self
                .model(&assigned.provider_id)
                .expect("a task on a provider of the model");
            let expected = resolved(
                &entry.id,
                &entry.name,
                ProviderConfig {
                    kind: entry.kind,
                    base_url: entry.base_url.clone(),
                    model: assigned.model.clone(),
                    api_key: entry.api_key.clone(),
                },
            );
            assert_eq!(resolve_task(&self.config, task), expected, "{task}");
        }
    }

    fn tasks_are_in_display_order(&self) {
        // The domain keeps every config it builds in `LLM_TASKS` order, so equal settings are
        // equal configs and save equal rows, whatever order the learner assigned the tasks in.
        let tasks = self.config.tasks();
        let in_order: Vec<LlmTask> = LLM_TASKS
            .into_iter()
            .filter(|task| tasks.contains_key(task))
            .collect();
        assert_eq!(task_order(tasks), in_order);
    }

    fn the_view_never_holds_a_key(&self) {
        let view = to_view(&self.config);

        let body = json_of(&view);

        assert!(EVERY_KEY.iter().all(|&key| !body.contains(key)), "{body}");
        let listed: Vec<&str> = view.providers.iter().map(|p| p.id.as_str()).collect();
        let modelled: Vec<&str> = self.providers.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(listed, modelled);
        let listed_tasks: Vec<LlmTask> = view.tasks.iter().map(|t| t.task).collect();
        assert_eq!(listed_tasks, LLM_TASKS);
    }

    fn keys_only_go_where_they_were_entered(&self) {
        let from_environment = provider(&self.environment, ENVIRONMENT_PROVIDER_ID);
        for entry in self.config.providers() {
            if entry.from_environment {
                assert_eq!(entry, from_environment);
                continue;
            }
            let key = entry.api_key.expose();
            let entered = self
                .entered
                .get(&entry.id)
                .is_some_and(|pairs| pairs.contains(&(entry.base_url.clone(), key.to_owned())));
            assert!(
                key.is_empty() || entered,
                "{}'s key at {} was never entered there",
                entry.id,
                entry.base_url
            );
        }
    }

    fn saving_keeps_environment_secrets_out_and_reloads_as_it_was(&self) {
        let saved = self.config.saved();
        assert!(saved.providers.iter().all(|p| !p.from_environment));
        assert!(!secrets(&saved.providers).contains(&ENV_KEY));

        let (merged, dropped) = merge_saved(&self.environment, &saved);

        assert!(dropped.is_empty(), "{dropped:?}");
        assert_eq!(merged.providers(), self.config.providers());
        assert_eq!(merged.tasks(), self.config.tasks());
        assert_eq!(self.environment, self.environment_before);
    }
}

fn walk(seed: u64, log: &RefCell<Vec<String>>) {
    let mut rng = Rng(seed);
    let mut machine = Machine::new(log);
    machine.check();
    for _ in 0..STEPS {
        machine.step(&mut rng);
    }
}

#[test]
fn any_sequence_of_changes_keeps_the_rules() {
    for seed in 0..RUNS {
        let log = RefCell::new(Vec::new());
        let walked = panic::catch_unwind(AssertUnwindSafe(|| walk(seed, &log)));
        if let Err(cause) = walked {
            eprintln!(
                "seed {seed} broke a rule after:\n  {}",
                log.borrow().join("\n  ")
            );
            panic::resume_unwind(cause);
        }
    }
}
