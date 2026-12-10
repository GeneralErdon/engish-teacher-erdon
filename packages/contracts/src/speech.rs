//! Speech: readiness (`GET /v1/speech/status`) and the settings (`/v1/speech/...`).

use serde::{Deserialize, Serialize};

use crate::learner::Source;

literal_enum! {
    pub enum SpeechKind { Recognition = "recognition", Voice = "voice" }
}

literal_enum! {
    /// Speech recognition engines: Speaches (CPU, or an NVIDIA GPU) and whisper.cpp (a Vulkan GPU).
    pub enum SttEngine { Openai = "openai", Whispercpp = "whispercpp" }
}

literal_enum! {
    pub enum ModelState { Installed = "installed", Downloading = "downloading", Available = "available" }
}

literal_enum! {
    pub enum SpeechMode { Services = "services", Local = "local" }
}

literal_enum! {
    pub enum Accent { American = "american", British = "british" }
}

literal_enum! {
    pub enum Gender { Female = "female", Male = "male" }
}

/// Whether one speech server answers and has its model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelStatus {
    pub base_url: String,
    pub model: String,
    /// The server answered.
    pub reachable: bool,
    /// `model` is downloaded and listed by the server.
    pub model_ready: bool,
    /// Why it is not ready, in words the learner can act on.
    #[serde(default)]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpeechStatus {
    /// Speech-to-text: the learner's voice.
    pub recognition: ModelStatus,
    /// The engine `recognition` is on: the chosen one, or Speaches when whisper.cpp (GPU) cannot
    /// transcribe now.
    pub recognition_engine: SttEngine,
    /// Text-to-speech: the tutor's voice.
    pub synthesis: ModelStatus,
}

/// Body of `PUT /v1/speech/settings`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpeechSettings {
    /// The Speaches model: a Hugging Face id, e.g. `Systran/faster-distil-whisper-small.en`.
    pub stt_model: String,
    /// The engine that transcribes the learner.
    pub stt_engine: SttEngine,
    /// The whisper.cpp model: a file of a Hugging Face repository, e.g.
    /// `ggerganov/whisper.cpp/ggml-small.en-q8_0.bin`. Each engine keeps its own choice.
    pub stt_gpu_model: String,
    pub tts_model: String,
    pub tts_voice: String,
    pub tts_speed: f64,
    /// Longest learner turn kept, in seconds.
    pub max_turn_s: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpeechSettingsView {
    pub stt_model: String,
    pub stt_engine: SttEngine,
    pub stt_gpu_model: String,
    pub tts_model: String,
    pub tts_voice: String,
    pub tts_speed: f64,
    pub max_turn_s: i64,
    pub source: Source,
    /// Kinds whose saved model is not installed: the default is used instead.
    #[serde(default)]
    pub missing: Vec<SpeechKind>,
    /// Model ids that become active when their download ends.
    #[serde(default)]
    pub pending: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DownloadProgress {
    pub done_bytes: i64,
    pub total_bytes: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "the wire shape of the contract"
)]
pub struct SpeechModel {
    /// Catalog slug, used in URLs.
    pub key: String,
    pub kind: SpeechKind,
    /// The engine that runs it; voice models are all `openai` (Speaches).
    pub engine: SttEngine,
    pub model_id: String,
    pub label: String,
    pub hint: String,
    pub approx_mb: i64,
    pub english_only: bool,
    pub state: ModelState,
    pub download: Option<DownloadProgress>,
    pub default: bool,
    pub selected: bool,
    /// The environment default is not in the curated list.
    pub from_configuration: bool,
    /// Measured transcription speed (recognition only).
    pub ms_per_audio_s: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpeechEngineState {
    pub engine: SttEngine,
    /// Its server answers: the engine can be chosen.
    pub running: bool,
    /// Its models can be downloaded and uninstalled from here.
    pub manageable: bool,
}

/// `GET /v1/speech/models`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpeechModels {
    pub models: Vec<SpeechModel>,
    /// Speaches' speech recognition models can be downloaded and uninstalled from here.
    pub recognition_manageable: bool,
    pub voice_manageable: bool,
    /// The speech recognition engines: `openai`, then `whispercpp`.
    pub engines: Vec<SpeechEngineState>,
    /// The last failed download, until the next one starts.
    pub last_error: Option<String>,
    /// `local`: the all-in-one app, where whisper.cpp and Kokoro run on this computer and the only
    /// engine is `whispercpp`. `services`: Speaches and whisper.cpp as separate servers.
    #[serde(default = "services_mode")]
    pub mode: SpeechMode,
}

fn services_mode() -> SpeechMode {
    SpeechMode::Services
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Voice {
    pub id: String,
    pub name: String,
    pub accent: Option<Accent>,
    pub gender: Option<Gender>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DownloadRequest {
    /// Make the model the active choice when the download ends.
    #[serde(default)]
    pub activate: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoicePreview {
    pub model: String,
    pub voice: String,
    pub speed: f64,
}
