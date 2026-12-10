//! Chat model (LLM) settings: the `/v1/llm/*` REST API between the UI and `api`.
//!
//! The user registers providers (a preset, a URL and an optional API key, entered once) and gives
//! each AI task a provider and a model. The environment's `VT_LLM_*` provider is a built-in,
//! read-only entry with the id [`ENVIRONMENT_PROVIDER_ID`].
//!
//! API keys travel only from the UI to the api ([`ProviderCreate`], [`ProviderUpdate`],
//! [`ProviderConnection`]). Nothing the api returns ever contains one: [`RegisteredProviderView`]
//! says whether a key is saved and shows its last characters.

use serde::{Deserialize, Serialize};

use crate::learner::Source;
use crate::validate::Loc;

literal_enum! {
    /// A preset: which wire protocol to speak, the default URL, and whether a key is needed.
    pub enum ProviderKind {
        Ollama = "ollama",
        OllamaCloud = "ollama_cloud",
        Openai = "openai",
        Anthropic = "anthropic",
        Gemini = "gemini",
        OpenaiCompatible = "openai_compatible",
        AnthropicCompatible = "anthropic_compatible",
    }
}

literal_enum! {
    /// `openai`: Chat Completions. `ollama`: Chat Completions under `/v1` plus Ollama's model
    /// list. `anthropic`: the Messages API.
    pub enum WireProtocol { Openai = "openai", Ollama = "ollama", Anthropic = "anthropic" }
}

literal_enum! {
    pub enum ApiKeyPolicy { Required = "required", Optional = "optional" }
}

literal_enum! {
    /// An AI task with its own provider and model. Ordered as [`LLM_TASKS`].
    pub enum LlmTask {
        Conversation = "conversation",
        Corrections = "corrections",
        Notes = "notes",
        Material = "material",
    }
}

/// Every task, in display order.
pub const LLM_TASKS: [LlmTask; 4] = [
    LlmTask::Conversation,
    LlmTask::Corrections,
    LlmTask::Notes,
    LlmTask::Material,
];

/// The id of the built-in provider made from the `VT_LLM_*` variables.
pub const ENVIRONMENT_PROVIDER_ID: &str = "environment";

/// One entry of `GET /v1/llm/presets`: what the settings form needs to render a preset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderInfo {
    pub kind: ProviderKind,
    pub label: String,
    pub description: String,
    pub protocol: WireProtocol,
    /// Empty when the user must type it (custom endpoints).
    pub default_base_url: String,
    pub base_url_hint: String,
    pub api_key: ApiKeyPolicy,
    /// Where to create a key, if the provider issues them.
    pub api_key_url: Option<String>,
    /// A sensible first choice; empty when it depends on what the user has installed.
    pub suggested_model: String,
}

/// A registered provider, without its key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisteredProviderView {
    pub id: String,
    pub name: String,
    pub kind: ProviderKind,
    pub base_url: String,
    pub api_key_set: bool,
    /// Last characters of the saved key (`…a1b2`), so the user can tell keys apart.
    pub api_key_hint: Option<String>,
    /// The built-in provider from the `VT_LLM_*` variables: read-only.
    pub from_environment: bool,
}

/// Which provider and model a task uses, or that it follows the conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskView {
    pub task: LlmTask,
    pub provider_id: Option<String>,
    pub model: Option<String>,
    pub same_as_conversation: bool,
}

/// Body of `GET`/`DELETE /v1/llm/settings` and of every settings change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LlmSettingsView {
    /// `environment`: nothing saved from the UI yet, the `VT_LLM_*` variables apply.
    pub source: Source,
    /// The environment's provider first, then the registered ones in creation order.
    pub providers: Vec<RegisteredProviderView>,
    /// Every task, in [`LLM_TASKS`] order.
    pub tasks: Vec<TaskView>,
}

/// Body of `POST /v1/llm/providers`: register a provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderCreate {
    pub name: String,
    pub kind: ProviderKind,
    pub base_url: String,
    /// `None` keeps (or reuses) the saved key, `""` removes it, anything else replaces it.
    #[serde(default)]
    pub api_key: Option<String>,
}

/// Body of `PUT /v1/llm/providers/{id}`: the whole provider again; its preset never changes.
///
/// A new `base_url` without a new key drops the saved key: a key is never sent to a server it
/// was not entered for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderUpdate {
    pub name: String,
    pub base_url: String,
    #[serde(default)]
    pub api_key: Option<String>,
}

/// Enough to reach a provider that may not be saved yet: body of `POST /v1/llm/models`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderConnection {
    pub kind: ProviderKind,
    pub base_url: String,
    /// `None` reuses the saved key of `provider_id`, but only for that same `base_url`.
    #[serde(default)]
    pub api_key: Option<String>,
    /// The registered provider being edited, if any.
    #[serde(default)]
    pub provider_id: Option<String>,
}

/// Body of `PUT /v1/llm/tasks/{task}`: a provider and a model, or follow the conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskInput {
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub same_as_conversation: bool,
}

/// Body of `POST /v1/llm/test`: try a registered provider with a model, before saving.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskTestRequest {
    pub provider_id: String,
    pub model: String,
}

/// A provider's model ids exactly as it expects them, sorted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelList {
    pub models: Vec<String>,
}

/// Body of `POST /v1/llm/test`. A failed test is a normal result (`ok=false`), not an error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionTestResult {
    pub ok: bool,
    /// Time to the complete reply.
    #[serde(default)]
    pub latency_ms: Option<i64>,
    #[serde(default)]
    pub reply: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

/// Error body (`{"detail": ...}`), as `FastAPI`'s `HTTPException` renders it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProblemDetail {
    pub detail: String,
}

/// One reason a request was refused before it reached the settings: where, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidationIssue {
    pub loc: Vec<Loc>,
    pub msg: String,
    #[serde(rename = "type")]
    pub kind: String,
}

/// 422 body for a request that is malformed. It never repeats the request (no `input`): a body
/// may carry an API key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidationProblem {
    pub detail: Vec<ValidationIssue>,
}

/// 409 body of `DELETE /v1/llm/providers/{id}`: the provider is used by these tasks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderInUse {
    pub detail: String,
    pub tasks: Vec<LlmTask>,
}

// ---------------------------------------------------------------- request bodies

mod bodies {
    use serde_json::Value;

    use super::{ProviderConnection, ProviderCreate, ProviderUpdate, TaskInput, TaskTestRequest};
    use crate::validate::{
        Fields, FromJson, Issue, Loc, boolean, http_url, literal, max_length, min_length, nullable,
        pattern, pydantic_strip, python_strip, string, value_error,
    };

    const API_KEY_MAX: usize = 500;

    /// `ProviderName`: stripped, 1 to 60 characters.
    fn provider_name(value: &Value, loc: Vec<Loc>) -> Result<String, Issue> {
        let text = pydantic_strip(&string(value, loc.clone())?).to_owned();
        let text = min_length(text, 1, loc.clone())?;
        max_length(text, 60, loc)
    }

    /// `BaseUrl`: an http(s) URL, without trailing slashes.
    fn base_url(value: &Value, loc: Vec<Loc>) -> Result<String, Issue> {
        let text = string(value, loc.clone())?;
        http_url(&text, loc)
    }

    /// `ModelName`: 1 to 200 characters, no white space.
    fn model_name(value: &Value, loc: Vec<Loc>) -> Result<String, Issue> {
        let text = min_length(string(value, loc.clone())?, 1, loc.clone())?;
        let text = max_length(text, 200, loc.clone())?;
        pattern(
            text,
            r"^\S+$",
            |t| !t.is_empty() && !t.chars().any(char::is_whitespace),
            loc,
        )
    }

    /// `ProviderId`: 1 to 40 of `A-Z a-z 0-9 _ -`.
    fn provider_id(value: &Value, loc: Vec<Loc>) -> Result<String, Issue> {
        let text = min_length(string(value, loc.clone())?, 1, loc.clone())?;
        let text = max_length(text, 40, loc.clone())?;
        pattern(
            text,
            "^[A-Za-z0-9_-]+$",
            |t| {
                !t.is_empty()
                    && t.chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            },
            loc,
        )
    }

    /// `ApiKey`: `None`, or a key without surrounding white space (as a paste brings), at most
    /// 500 characters, printable ASCII only. The length check is pydantic's generic one on the
    /// union, hence `too_long` and its wording.
    fn api_key(value: &Value, loc: Vec<Loc>) -> Result<Option<String>, Issue> {
        nullable(|value: &Value, loc: Vec<Loc>| {
            let text = python_strip(&string(value, loc.clone())?).to_owned();
            let length = text.chars().count();
            if length > API_KEY_MAX {
                return Err(Issue::new(
                    loc,
                    "too_long",
                    format!(
                        "Value should have at most {API_KEY_MAX} items after validation, not {length}"
                    ),
                ));
            }
            if text.chars().any(|c| !('!'..='~').contains(&c)) {
                return Err(value_error(
                    loc,
                    "An API key has no spaces or special characters inside: paste it again.",
                ));
            }
            Ok(text)
        })(value, loc)
    }

    fn done<T>(fields: Fields<'_>, build: impl FnOnce() -> T) -> Result<T, Vec<Issue>> {
        fields.finish()?;
        Ok(build())
    }

    impl FromJson for ProviderCreate {
        fn from_json(value: &Value) -> Result<Self, Vec<Issue>> {
            let mut fields = Fields::of(value, &["name", "kind", "base_url", "api_key"])?;
            let name = fields.required("name", provider_name);
            let kind = fields.required("kind", literal);
            let base_url = fields.required("base_url", base_url);
            let api_key = fields.optional("api_key", None, api_key);
            done(fields, || Self {
                name: name.expect("checked"),
                kind: kind.expect("checked"),
                base_url: base_url.expect("checked"),
                api_key: api_key.expect("checked"),
            })
        }
    }

    impl FromJson for ProviderUpdate {
        fn from_json(value: &Value) -> Result<Self, Vec<Issue>> {
            let mut fields = Fields::of(value, &["name", "base_url", "api_key"])?;
            let name = fields.required("name", provider_name);
            let base_url = fields.required("base_url", base_url);
            let api_key = fields.optional("api_key", None, api_key);
            done(fields, || Self {
                name: name.expect("checked"),
                base_url: base_url.expect("checked"),
                api_key: api_key.expect("checked"),
            })
        }
    }

    impl FromJson for ProviderConnection {
        fn from_json(value: &Value) -> Result<Self, Vec<Issue>> {
            let mut fields = Fields::of(value, &["kind", "base_url", "api_key", "provider_id"])?;
            let kind = fields.required("kind", literal);
            let base_url = fields.required("base_url", base_url);
            let api_key = fields.optional("api_key", None, api_key);
            let provider_id = fields.optional("provider_id", None, nullable(provider_id));
            done(fields, || Self {
                kind: kind.expect("checked"),
                base_url: base_url.expect("checked"),
                api_key: api_key.expect("checked"),
                provider_id: provider_id.expect("checked"),
            })
        }
    }

    impl FromJson for TaskInput {
        fn from_json(value: &Value) -> Result<Self, Vec<Issue>> {
            let mut fields = Fields::of(value, &["provider_id", "model", "same_as_conversation"])?;
            let provider_id = fields.optional("provider_id", None, nullable(provider_id));
            let model = fields.optional("model", None, nullable(model_name));
            let same = fields.optional("same_as_conversation", false, boolean);
            let input = done(fields, || Self {
                provider_id: provider_id.expect("checked"),
                model: model.expect("checked"),
                same_as_conversation: same.expect("checked"),
            })?;
            // The model validator `_one_form`, which runs once every field is valid.
            if input.same_as_conversation {
                if input.provider_id.is_some() || input.model.is_some() {
                    return Err(vec![value_error(
                        Vec::new(),
                        "same_as_conversation takes no provider_id or model",
                    )]);
                }
            } else if input.provider_id.is_none() || input.model.is_none() {
                return Err(vec![value_error(
                    Vec::new(),
                    "give both provider_id and model, or same_as_conversation",
                )]);
            }
            Ok(input)
        }
    }

    impl FromJson for TaskTestRequest {
        fn from_json(value: &Value) -> Result<Self, Vec<Issue>> {
            let mut fields = Fields::of(value, &["provider_id", "model"])?;
            let provider_id = fields.required("provider_id", provider_id);
            let model = fields.required("model", model_name);
            done(fields, || Self {
                provider_id: provider_id.expect("checked"),
                model: model.expect("checked"),
            })
        }
    }
}
