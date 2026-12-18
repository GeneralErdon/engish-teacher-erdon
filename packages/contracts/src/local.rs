//! Local mode (the all-in-one desktop app): the engines the api runs, and the first-run setup.

use serde::{Deserialize, Serialize};

use crate::llm::LlmTask;
use crate::speech::ModelState;

literal_enum! {
    /// The sizes of the local chat models.
    pub enum LocalTier { Small = "small", Medium = "medium", Large = "large" }
}

literal_enum! {
    pub enum EngineName { Recognition = "recognition", Router = "router" }
}

literal_enum! {
    pub enum EngineState { Stopped = "stopped", Starting = "starting", Running = "running", Failed = "failed" }
}

literal_enum! {
    pub enum ChatChoice { Local = "local", Api = "api" }
}

literal_enum! {
    pub enum SetupItemState {
        Needed = "needed",
        Waiting = "waiting",
        Downloading = "downloading",
        Done = "done",
        Failed = "failed",
    }
}

/// One engine the api runs: `llama-server` (the router: the voice and the local chat models) or
/// `whisper-server` (speech recognition).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineStatus {
    pub engine: EngineName,
    pub state: EngineState,
    /// When failed: what happened, the engine's binary and its log file.
    #[serde(default)]
    pub message: Option<String>,
}

/// A GPU the engines can use, as `llama-server --list-devices` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GpuInfo {
    pub name: String,
    pub total_mb: i64,
    pub free_mb: i64,
    /// It shares the system's memory (Intel Lunar Lake, AMD 780M): ggml's `uma` flag.
    pub integrated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatRecommendation {
    pub choice: ChatChoice,
    /// The local tier on offer: the one that fits, or `small` when the advice is an API.
    pub tier: LocalTier,
}

/// `GET /v1/system`: this computer, for the first-run screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SystemReport {
    pub gpus: Vec<GpuInfo>,
    pub ram_total_mb: i64,
    pub ram_available_mb: i64,
    /// On the models folder.
    pub disk_free_mb: i64,
    pub recommendation: ChatRecommendation,
    pub engines: Vec<EngineStatus>,
}

/// One model the first run downloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetupItem {
    pub key: String,
    pub label: String,
    pub approx_mb: i64,
    pub state: SetupItemState,
    #[serde(default)]
    pub done_bytes: i64,
    #[serde(default)]
    pub total_bytes: Option<i64>,
    #[serde(default)]
    pub error: Option<String>,
}

/// `GET /v1/setup`: derived from the models folder and the settings, never stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "the wire shape of the contract"
)]
pub struct SetupState {
    /// The selected speech recognition model and Kokoro are installed.
    pub voice_ready: bool,
    /// The conversation has a usable provider: "This computer" with its model installed, or a
    /// saved provider.
    pub chat_ready: bool,
    pub ready: bool,
    /// The download queue runs.
    pub running: bool,
    pub items: Vec<SetupItem>,
}

/// `POST /v1/setup`: the chat model chosen on the first-run screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetupChoice {
    pub chat: ChatChoice,
    /// Required with `local`.
    #[serde(default)]
    pub tier: Option<LocalTier>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalChatModel {
    pub key: String,
    pub tier: LocalTier,
    pub label: String,
    pub alias: String,
    pub approx_mb: i64,
    pub state: ModelState,
    #[serde(default)]
    pub done_bytes: Option<i64>,
    #[serde(default)]
    pub total_bytes: Option<i64>,
    #[serde(default)]
    pub in_use_by: Vec<LlmTask>,
}

/// `GET /v1/llm/local-models`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalChatModels {
    pub models: Vec<LocalChatModel>,
    #[serde(default)]
    pub last_error: Option<String>,
}

mod validation {
    use serde_json::Value;

    use super::SetupChoice;
    use crate::validate::{Fields, FromJson, Issue, literal, nullable};

    impl FromJson for SetupChoice {
        fn from_json(value: &Value) -> Result<Self, Vec<Issue>> {
            let mut fields = Fields::of(value, &["chat", "tier"])?;
            let chat = fields.required("chat", literal);
            let tier = fields.optional("tier", None, nullable(literal));
            fields.finish()?;
            match (chat, tier) {
                (Some(chat), Some(tier)) => Ok(Self { chat, tier }),
                // `finish` reports every field that did not read.
                _ => Err(Vec::new()),
            }
        }
    }
}
