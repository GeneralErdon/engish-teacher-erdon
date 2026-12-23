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
    pub enum SpeechMode { Services = "services", Local = "local", Device = "device" }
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
    /// engine is `whispercpp`. `device`: the phone app, whose two models run inside the api and come
    /// with the app. `services`: Speaches and whisper.cpp as separate servers.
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

/// `POST /v1/speech/check`: how fast the phone speaks and listens, both models freshly loaded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpeechCheck {
    pub voice_load_ms: i64,
    /// From the text to the first sound.
    pub first_audio_ms: i64,
    /// Time to speak, over the length of what was said: under 1 keeps up.
    pub voice_real_time_factor: f64,
    pub recognition_load_ms: i64,
    pub recognition_ms: i64,
    /// Length of what was said and then recognized.
    pub clip_s: f64,
    pub heard: String,
    /// The app's memory with both models loaded, when the system tells.
    pub resident_mb: Option<i64>,
}

/// `POST /v1/speech/heard`: what the recognizer made of a recording.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeardSpeech {
    pub text: String,
}

mod validation {
    use serde_json::Value;

    use super::{DownloadRequest, SpeechSettings, VoicePreview};
    use crate::validate::{
        Fields, FromJson, Issue, Loc, boolean, float_between, int_between, literal, string,
    };

    /// `tts_speed` and `speed`: `Field(ge=0.7, le=1.3)`.
    fn speed(value: &Value, loc: Vec<Loc>) -> Result<f64, Issue> {
        float_between(value, loc, 0.7, 1.3)
    }

    /// `max_turn_s`: `Field(ge=30, le=300)`.
    fn max_turn_s(value: &Value, loc: Vec<Loc>) -> Result<i64, Issue> {
        int_between(value, loc, 30, 300)
    }

    fn done<T>(fields: Fields<'_>, build: impl FnOnce() -> T) -> Result<T, Vec<Issue>> {
        fields.finish()?;
        Ok(build())
    }

    impl FromJson for SpeechSettings {
        fn from_json(value: &Value) -> Result<Self, Vec<Issue>> {
            let mut fields = Fields::of(
                value,
                &[
                    "stt_model",
                    "stt_engine",
                    "stt_gpu_model",
                    "tts_model",
                    "tts_voice",
                    "tts_speed",
                    "max_turn_s",
                ],
            )?;
            let stt_model = fields.required("stt_model", string);
            let stt_engine = fields.required("stt_engine", literal);
            let stt_gpu_model = fields.required("stt_gpu_model", string);
            let tts_model = fields.required("tts_model", string);
            let tts_voice = fields.required("tts_voice", string);
            let tts_speed = fields.required("tts_speed", speed);
            let max_turn_s = fields.required("max_turn_s", max_turn_s);
            done(fields, || Self {
                stt_model: stt_model.expect("checked"),
                stt_engine: stt_engine.expect("checked"),
                stt_gpu_model: stt_gpu_model.expect("checked"),
                tts_model: tts_model.expect("checked"),
                tts_voice: tts_voice.expect("checked"),
                tts_speed: tts_speed.expect("checked"),
                max_turn_s: max_turn_s.expect("checked"),
            })
        }
    }

    impl FromJson for DownloadRequest {
        fn from_json(value: &Value) -> Result<Self, Vec<Issue>> {
            let mut fields = Fields::of(value, &["activate"])?;
            let activate = fields.optional("activate", false, boolean);
            done(fields, || Self {
                activate: activate.expect("checked"),
            })
        }
    }

    impl FromJson for VoicePreview {
        fn from_json(value: &Value) -> Result<Self, Vec<Issue>> {
            let mut fields = Fields::of(value, &["model", "voice", "speed"])?;
            let model = fields.required("model", string);
            let voice = fields.required("voice", string);
            let speed = fields.required("speed", speed);
            done(fields, || Self {
                model: model.expect("checked"),
                voice: voice.expect("checked"),
                speed: speed.expect("checked"),
            })
        }
    }
}
