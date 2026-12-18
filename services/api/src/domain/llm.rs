//! Chat model providers: the catalogue of presets, the registry of providers the user set up,
//! and which provider and model each AI task uses.
//!
//! Pure: no I/O. Adapters speak the wire protocols, the repository stores the settings, and the
//! LLM service ties them together.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use unicase::UniCase;
use vt_contracts::learner::Source;
use vt_contracts::llm::{
    ApiKeyPolicy, ENVIRONMENT_PROVIDER_ID, LLM_TASKS, LlmSettingsView, LlmTask, ProviderConnection,
    ProviderCreate, ProviderInfo, ProviderKind, ProviderUpdate, RegisteredProviderView, TaskInput,
    TaskView, WireProtocol,
};

use crate::secret::Secret;

/// A provider the user registered (or the environment's): its key is entered once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredProvider {
    pub id: String,
    pub name: String,
    pub kind: ProviderKind,
    pub base_url: String,
    pub api_key: Secret,
    pub from_environment: bool,
}

/// The provider and model of one AI task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskAssignment {
    pub provider_id: String,
    pub model: String,
}

/// What the repository stores. Never holds the environment's provider (its key stays in the
/// environment); tasks may point at it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SavedLlmSettings {
    /// In creation order.
    pub providers: Vec<RegisteredProvider>,
    /// A missing task follows the conversation ("Same as conversation").
    pub tasks: BTreeMap<LlmTask, TaskAssignment>,
}

// ---------------------------------------------------------------- the rules

/// Shown when the environment's provider would be changed or removed.
pub const READ_ONLY_MESSAGE: &str =
    "The environment's provider comes from the VT_LLM_* variables and cannot be changed here.";

/// Keys shorter than this show no hint (its last four characters would give too much away).
pub const KEY_HINT_MIN_LENGTH: usize = 12;

static PRESETS: LazyLock<Vec<ProviderInfo>> = LazyLock::new(|| {
    let text = |value: &str| value.to_owned();
    vec![
        ProviderInfo {
            kind: ProviderKind::Ollama,
            label: text("Ollama"),
            description: text(
                "Open models running on this computer with Ollama. Free and private.",
            ),
            protocol: WireProtocol::Ollama,
            default_base_url: text("http://localhost:11434"),
            base_url_hint: text("From the Docker api, use http://host.docker.internal:11434"),
            api_key: ApiKeyPolicy::Optional,
            api_key_url: None,
            suggested_model: String::new(),
        },
        ProviderInfo {
            kind: ProviderKind::OllamaCloud,
            label: text("Ollama Cloud"),
            description: text("Large open models hosted by Ollama. Free tier with usage limits."),
            protocol: WireProtocol::Ollama,
            default_base_url: text("https://ollama.com"),
            base_url_hint: text("https://ollama.com"),
            api_key: ApiKeyPolicy::Required,
            api_key_url: Some(text("https://ollama.com/settings/keys")),
            suggested_model: String::new(),
        },
        ProviderInfo {
            kind: ProviderKind::Openai,
            label: text("OpenAI"),
            description: text("GPT models through the OpenAI API. Paid per token."),
            protocol: WireProtocol::Openai,
            default_base_url: text("https://api.openai.com/v1"),
            base_url_hint: text("Ends in /v1"),
            api_key: ApiKeyPolicy::Required,
            api_key_url: Some(text("https://platform.openai.com/api-keys")),
            suggested_model: String::new(),
        },
        ProviderInfo {
            kind: ProviderKind::Anthropic,
            label: text("Anthropic"),
            description: text("Claude models through the Anthropic API. Paid per token."),
            protocol: WireProtocol::Anthropic,
            default_base_url: text("https://api.anthropic.com"),
            base_url_hint: text("Without /v1"),
            api_key: ApiKeyPolicy::Required,
            api_key_url: Some(text("https://platform.claude.com/settings/keys")),
            suggested_model: text("claude-opus-5-5"),
        },
        ProviderInfo {
            kind: ProviderKind::Gemini,
            label: text("Google Gemini"),
            description: text(
                "Gemini models through Google AI Studio. Free tier with usage limits.",
            ),
            protocol: WireProtocol::Openai,
            default_base_url: text("https://generativelanguage.googleapis.com/v1beta/openai"),
            base_url_hint: text("Gemini's OpenAI-compatible endpoint"),
            api_key: ApiKeyPolicy::Required,
            api_key_url: Some(text("https://aistudio.google.com/apikey")),
            suggested_model: text("gemini-3.8-flash"),
        },
        ProviderInfo {
            kind: ProviderKind::OpenaiCompatible,
            label: text("OpenAI-compatible"),
            description: text(
                "Any server that speaks the OpenAI Chat Completions API: llama.cpp, LM Studio, \
                 vLLM, OpenRouter, Groq...",
            ),
            protocol: WireProtocol::Openai,
            default_base_url: String::new(),
            base_url_hint: text("Usually ends in /v1, e.g. http://localhost:1234/v1 for LM Studio"),
            api_key: ApiKeyPolicy::Optional,
            api_key_url: None,
            suggested_model: String::new(),
        },
        ProviderInfo {
            kind: ProviderKind::AnthropicCompatible,
            label: text("Anthropic-compatible"),
            description: text("Any server that speaks the Anthropic Messages API."),
            protocol: WireProtocol::Anthropic,
            default_base_url: String::new(),
            base_url_hint: text(
                "The base URL the provider gives for Anthropic clients, without /v1",
            ),
            api_key: ApiKeyPolicy::Optional,
            api_key_url: None,
            suggested_model: String::new(),
        },
    ]
});

/// The provider presets, in the order the settings screen lists them.
#[must_use]
pub fn presets() -> &'static [ProviderInfo] {
    &PRESETS
}

/// The preset of one kind.
///
/// # Panics
/// Never: every kind has a preset.
#[must_use]
pub fn preset(kind: ProviderKind) -> &'static ProviderInfo {
    PRESETS
        .iter()
        .find(|info| info.kind == kind)
        .expect("every provider kind has a preset")
}

/// Why a provider call failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderErrorReason {
    Auth,
    NotFound,
    RateLimited,
    BadRequest,
    Unavailable,
    Connection,
}

/// A provider call failed. `message` is safe to show to the user (it never holds a key).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct ProviderError {
    pub reason: ProviderErrorReason,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    System,
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub role: Role,
    pub content: String,
}

/// How to reach one provider. `model` may be empty when only listing models.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderConfig {
    pub kind: ProviderKind,
    pub base_url: String,
    pub model: String,
    pub api_key: Secret,
}

impl ProviderConfig {
    /// The wire protocol of this kind's preset.
    #[must_use]
    pub fn protocol(&self) -> WireProtocol {
        preset(self.kind).protocol
    }
}

impl RegisteredProvider {
    /// This provider with `model`, and its key.
    #[must_use]
    pub fn config(&self, model: &str) -> ProviderConfig {
        ProviderConfig {
            kind: self.kind,
            base_url: self.base_url.clone(),
            model: model.to_owned(),
            api_key: self.api_key.clone(),
        }
    }
}

/// Every registered provider, the environment's first, and the task assignments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LlmConfig {
    providers: Vec<RegisteredProvider>,
    tasks: BTreeMap<LlmTask, TaskAssignment>,
    source: Source,
}

impl LlmConfig {
    /// A config whose tasks include the conversation and use registered providers only, and
    /// whose provider ids are unique.
    ///
    /// # Errors
    /// The first broken rule, in that order (tasks in `LLM_TASKS` order).
    pub fn new(
        providers: Vec<RegisteredProvider>,
        tasks: BTreeMap<LlmTask, TaskAssignment>,
        source: Source,
    ) -> Result<LlmConfig, String> {
        if !tasks.contains_key(&LlmTask::Conversation) {
            return Err("the conversation task needs a provider and a model".to_owned());
        }
        for (task, assignment) in &tasks {
            if !providers.iter().any(|p| p.id == assignment.provider_id) {
                return Err(format!(
                    "the {task} task uses an unknown provider '{}'",
                    assignment.provider_id
                ));
            }
        }
        for (index, provider) in providers.iter().enumerate() {
            if providers[..index].iter().any(|p| p.id == provider.id) {
                return Err(format!("the provider id '{}' is used twice", provider.id));
            }
        }
        Ok(LlmConfig {
            providers,
            tasks,
            source,
        })
    }

    /// In registry order: the environment's first, then creation order.
    #[must_use]
    pub fn providers(&self) -> &[RegisteredProvider] {
        &self.providers
    }

    #[must_use]
    pub fn provider(&self, id: &str) -> Option<&RegisteredProvider> {
        self.providers.iter().find(|provider| provider.id == id)
    }

    /// Always has the conversation; a missing task follows it.
    #[must_use]
    pub fn tasks(&self) -> &BTreeMap<LlmTask, TaskAssignment> {
        &self.tasks
    }

    #[must_use]
    pub fn source(&self) -> Source {
        self.source
    }

    /// What the repository stores: every provider but the environment's, and the tasks.
    #[must_use]
    pub fn saved(&self) -> SavedLlmSettings {
        SavedLlmSettings {
            providers: self
                .providers
                .iter()
                .filter(|provider| !provider.from_environment)
                .cloned()
                .collect(),
            tasks: self.tasks.clone(),
        }
    }

    /// The same registry and tasks (either replaced), as settings saved from the UI.
    fn edited(
        &self,
        providers: Option<Vec<RegisteredProvider>>,
        tasks: Option<BTreeMap<LlmTask, TaskAssignment>>,
    ) -> LlmConfig {
        LlmConfig {
            providers: providers.unwrap_or_else(|| self.providers.clone()),
            tasks: tasks.unwrap_or_else(|| self.tasks.clone()),
            source: Source::Saved,
        }
    }

    fn registered(&self, id: &str) -> Result<&RegisteredProvider, SettingsError> {
        self.provider(id)
            .ok_or_else(|| SettingsError::UnknownProvider(id.to_owned()))
    }

    fn editable(&self, id: &str) -> Result<&RegisteredProvider, SettingsError> {
        let provider = self.registered(id)?;
        if provider.from_environment {
            return Err(SettingsError::Invalid(READ_ONLY_MESSAGE.to_owned()));
        }
        Ok(provider)
    }

    fn check_name(&self, name: &str, except_id: Option<&str>) -> Result<(), SettingsError> {
        let taken = self
            .providers
            .iter()
            .filter(|provider| Some(provider.id.as_str()) != except_id)
            .any(|provider| UniCase::new(provider.name.as_str()) == UniCase::new(name));
        if taken {
            return Err(SettingsError::Invalid(format!(
                "A provider named {name} already exists."
            )));
        }
        Ok(())
    }
}

/// The provider and model a task uses, after following "Same as conversation".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTask {
    pub provider_id: String,
    pub provider_name: String,
    pub config: ProviderConfig,
}

/// Settings the user tried to save that cannot be.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SettingsError {
    /// Incomplete or contradictory (e.g. a required key is missing).
    #[error("{0}")]
    Invalid(String),
    /// No registered provider has this id.
    #[error("No provider with id {0}.")]
    UnknownProvider(String),
    /// A provider cannot be removed while tasks use it; `tasks` in `LLM_TASKS` order.
    #[error("{message}")]
    InUse {
        message: String,
        tasks: Vec<LlmTask>,
    },
}

fn task_label(task: LlmTask) -> &'static str {
    match task {
        LlmTask::Conversation => "Conversation",
        LlmTask::Corrections => "Corrections",
        LlmTask::Notes => "Notes",
        LlmTask::Material => "Material",
    }
}

fn check_key(kind: ProviderKind, api_key: &Secret) -> Result<(), SettingsError> {
    let info = preset(kind);
    if info.api_key == ApiKeyPolicy::Required && api_key.is_empty() {
        return Err(SettingsError::Invalid(format!(
            "{} needs an API key.",
            info.label
        )));
    }
    Ok(())
}

/// The `VT_LLM_*` variables as a config: a read-only provider the conversation uses until the
/// user saves something from the UI. Local mode names it "This computer".
#[must_use]
pub fn environment_config(
    kind: ProviderKind,
    base_url: &str,
    model: &str,
    api_key: Secret,
    name: Option<&str>,
) -> LlmConfig {
    let provider = RegisteredProvider {
        id: ENVIRONMENT_PROVIDER_ID.to_owned(),
        name: name.map_or_else(
            || format!("{} (environment)", preset(kind).label),
            str::to_owned,
        ),
        kind,
        base_url: base_url.trim_end_matches('/').to_owned(),
        api_key,
        from_environment: true,
    };
    let conversation = TaskAssignment {
        provider_id: provider.id.clone(),
        model: model.to_owned(),
    };
    LlmConfig {
        providers: vec![provider],
        tasks: BTreeMap::from([(LlmTask::Conversation, conversation)]),
        source: Source::Environment,
    }
}

/// The saved settings on top of the environment's provider, and the tasks dropped because their
/// provider is gone (a dropped conversation goes back to the environment's).
#[must_use]
pub fn merge_saved(environment: &LlmConfig, saved: &SavedLlmSettings) -> (LlmConfig, Vec<LlmTask>) {
    let mut providers = environment.providers.clone();
    let mut added: Vec<RegisteredProvider> = Vec::new();
    for provider in &saved.providers {
        if environment.provider(&provider.id).is_some() {
            continue;
        }
        // A repeated id keeps its first place and its last value, as Python's dict does.
        match added.iter_mut().find(|known| known.id == provider.id) {
            Some(known) => known.clone_from(provider),
            None => added.push(provider.clone()),
        }
    }
    providers.extend(added);

    let mut tasks = BTreeMap::new();
    let mut dropped = Vec::new();
    for task in LLM_TASKS {
        let Some(assignment) = saved.tasks.get(&task) else {
            continue;
        };
        if providers.iter().any(|p| p.id == assignment.provider_id) {
            tasks.insert(task, assignment.clone());
        } else {
            dropped.push(task);
        }
    }
    if let Some(conversation) = environment.tasks.get(&LlmTask::Conversation) {
        tasks
            .entry(LlmTask::Conversation)
            .or_insert_with(|| conversation.clone());
    }
    let config = LlmConfig {
        providers,
        tasks,
        source: Source::Saved,
    };
    (config, dropped)
}

/// `config` with a new provider.
///
/// # Errors
/// A taken name or id, or a missing required key.
pub fn add_provider(
    config: &LlmConfig,
    create: &ProviderCreate,
    new_id: &str,
) -> Result<LlmConfig, SettingsError> {
    if config.provider(new_id).is_some() {
        return Err(SettingsError::Invalid(format!(
            "provider id '{new_id}' is already taken"
        )));
    }
    config.check_name(&create.name, None)?;
    let api_key = Secret::new(create.api_key.clone().unwrap_or_default());
    check_key(create.kind, &api_key)?;
    let mut providers = config.providers.clone();
    providers.push(RegisteredProvider {
        id: new_id.to_owned(),
        name: create.name.clone(),
        kind: create.kind,
        base_url: create.base_url.clone(),
        api_key,
        from_environment: false,
    });
    Ok(config.edited(Some(providers), None))
}

/// `config` with one provider changed, in place. A new URL without a new key drops the saved
/// key: a key is never sent to a server it was not entered for.
///
/// # Errors
/// An unknown or read-only provider, a taken name, or a missing required key.
pub fn update_provider(
    config: &LlmConfig,
    id: &str,
    update: &ProviderUpdate,
) -> Result<LlmConfig, SettingsError> {
    let current = config.editable(id)?;
    config.check_name(&update.name, Some(id))?;
    let api_key = match &update.api_key {
        Some(key) => Secret::new(key.clone()),
        None if update.base_url == current.base_url => current.api_key.clone(),
        None => Secret::default(),
    };
    check_key(current.kind, &api_key)?;
    let updated = RegisteredProvider {
        name: update.name.clone(),
        base_url: update.base_url.clone(),
        api_key,
        ..current.clone()
    };
    let providers = config
        .providers
        .iter()
        .map(|provider| {
            if provider.id == id {
                updated.clone()
            } else {
                provider.clone()
            }
        })
        .collect();
    Ok(config.edited(Some(providers), None))
}

/// `config` without a provider.
///
/// # Errors
/// An unknown or read-only provider, or one that tasks still use.
pub fn remove_provider(config: &LlmConfig, id: &str) -> Result<LlmConfig, SettingsError> {
    let provider = config.editable(id)?;
    let users: Vec<LlmTask> = LLM_TASKS
        .into_iter()
        .filter(|task| {
            config
                .tasks
                .get(task)
                .is_some_and(|assignment| assignment.provider_id == id)
        })
        .collect();
    if !users.is_empty() {
        return Err(SettingsError::InUse {
            message: in_use_message(&provider.name, &users),
            tasks: users,
        });
    }
    let providers = config
        .providers
        .iter()
        .filter(|provider| provider.id != id)
        .cloned()
        .collect();
    Ok(config.edited(Some(providers), None))
}

/// "X is used by Conversation, Notes and Material: choose another provider for them first."
fn in_use_message(name: &str, tasks: &[LlmTask]) -> String {
    let labels: Vec<&str> = tasks.iter().map(|task| task_label(*task)).collect();
    let listed = match labels.split_last() {
        Some((last, [])) => (*last).to_owned(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
        None => String::new(),
    };
    let them = if labels.len() == 1 { "it" } else { "them" };
    format!("{name} is used by {listed}: choose another provider for {them} first.")
}

/// `config` with a task on a provider and model, or following the conversation.
///
/// # Errors
/// The conversation following itself, a missing provider or model, or an unknown provider.
pub fn assign_task(
    config: &LlmConfig,
    task: LlmTask,
    update: &TaskInput,
) -> Result<LlmConfig, SettingsError> {
    let mut tasks = config.tasks.clone();
    if update.same_as_conversation {
        if task == LlmTask::Conversation {
            return Err(SettingsError::Invalid(
                "Conversation needs its own provider and model.".to_owned(),
            ));
        }
        tasks.remove(&task);
        return Ok(config.edited(None, Some(tasks)));
    }
    let (Some(provider_id), Some(model)) = (&update.provider_id, &update.model) else {
        return Err(SettingsError::Invalid(
            "Choose a provider and a model.".to_owned(),
        ));
    };
    config.registered(provider_id)?;
    tasks.insert(
        task,
        TaskAssignment {
            provider_id: provider_id.clone(),
            model: model.clone(),
        },
    );
    Ok(config.edited(None, Some(tasks)))
}

/// The provider and model `task` uses, following the conversation where it does.
///
/// # Panics
/// Never: [`LlmConfig::new`] and the functions here keep a conversation task on a registered
/// provider.
#[must_use]
pub fn resolve_task(config: &LlmConfig, task: LlmTask) -> ResolvedTask {
    let assignment = config
        .tasks
        .get(&task)
        .or_else(|| config.tasks.get(&LlmTask::Conversation))
        .expect("a config always has the conversation task");
    let provider = config
        .provider(&assignment.provider_id)
        .expect("a task's provider is registered");
    ResolvedTask {
        provider_id: provider.id.clone(),
        provider_name: provider.name.clone(),
        config: provider.config(&assignment.model),
    }
}

/// A registered provider with its saved key.
///
/// # Errors
/// [`SettingsError::UnknownProvider`].
pub fn provider_config(
    config: &LlmConfig,
    id: &str,
    model: &str,
) -> Result<ProviderConfig, SettingsError> {
    Ok(config.registered(id)?.config(model))
}

/// What to call to list models from a connection that may not be saved yet. With no key given,
/// the saved key of `connection.provider_id` is reused, but only for that provider's own kind
/// and URL.
#[must_use]
pub fn listing_connection(config: &LlmConfig, connection: &ProviderConnection) -> ProviderConfig {
    let api_key = match &connection.api_key {
        Some(key) => Secret::new(key.clone()),
        None => config
            .provider(connection.provider_id.as_deref().unwrap_or(""))
            .filter(|saved| saved.kind == connection.kind && saved.base_url == connection.base_url)
            .map(|saved| saved.api_key.clone())
            .unwrap_or_default(),
    };
    ProviderConfig {
        kind: connection.kind,
        base_url: connection.base_url.clone(),
        model: String::new(),
        api_key,
    }
}

/// "…" and the key's last four characters, for keys long enough to spare them.
fn key_hint(api_key: &Secret) -> Option<String> {
    let chars: Vec<char> = api_key.expose().chars().collect();
    (chars.len() >= KEY_HINT_MIN_LENGTH).then(|| {
        let last: String = chars[chars.len() - 4..].iter().collect();
        format!("…{last}")
    })
}

fn task_view(task: LlmTask, assignment: Option<&TaskAssignment>) -> TaskView {
    match assignment {
        None => TaskView {
            task,
            provider_id: None,
            model: None,
            same_as_conversation: true,
        },
        Some(assignment) => TaskView {
            task,
            provider_id: Some(assignment.provider_id.clone()),
            model: Some(assignment.model.clone()),
            same_as_conversation: false,
        },
    }
}

/// The settings as the UI sees them: no keys; providers in registry order, every task.
#[must_use]
pub fn to_view(config: &LlmConfig) -> LlmSettingsView {
    let providers = config
        .providers
        .iter()
        .map(|provider| RegisteredProviderView {
            id: provider.id.clone(),
            name: provider.name.clone(),
            kind: provider.kind,
            base_url: provider.base_url.clone(),
            api_key_set: !provider.api_key.is_empty(),
            api_key_hint: key_hint(&provider.api_key),
            from_environment: provider.from_environment,
        })
        .collect();
    let tasks = LLM_TASKS
        .into_iter()
        .map(|task| task_view(task, config.tasks.get(&task)))
        .collect();
    LlmSettingsView {
        source: config.source,
        providers,
        tasks,
    }
}
