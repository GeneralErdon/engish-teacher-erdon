//! Speech models: the curated catalog and the rules for choosing them.
//!
//! Pure: no I/O. The Speaches adapter downloads and lists models, and `services::speech` ties
//! them to the saved settings.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use vt_contracts::python::{points, string_repr};
use vt_contracts::speech::{SpeechKind, SttEngine};

use crate::domain::llm::{ProviderError, ProviderErrorReason};

/// Piper makes 22.05 kHz audio. Speaches resamples when asked, so every voice streams at the rate
/// the UI player expects.
pub const PIPER_SAMPLE_RATE_HZ: u32 = 24_000;

const GGML_REPO: &str = "ggerganov/whisper.cpp";

/// The whisper.cpp model until another is chosen (`VT_STT_GPU_MODEL`).
pub const DEFAULT_GPU_MODEL: &str = "ggerganov/whisper.cpp/ggml-small.en-q8_0.bin";

/// Local mode (the all-in-one app): Kokoro on llama.cpp, one entry of two files.
pub const KOKORO_MODEL_FILE: &str = "Kokoro-82M-F32.gguf";
pub const KOKORO_MMPROJ_FILE: &str = "mmproj-Kokoro-82M-F16.gguf";
/// Kokoro's name in requests to the local router (`"model": "kokoro"`).
pub const KOKORO_ALIAS: &str = "kokoro";

/// Kokoro on llama.cpp speaks slower than on Speaches at the same `speed`: the speed sent is the
/// learner's setting times this, so the setting keeps Speaches' pace.
pub const LOCAL_VOICE_SPEED_FACTOR: f64 = 1.2;

/// Why whisper.cpp (GPU), the chosen engine, cannot transcribe a conversation: its server does
/// not answer (or there is none), `VT_SPEECH_MODELS_DIR` is unset, neither the chosen nor the
/// default GGML file is downloaded, or the server could not load the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuProblem {
    Stopped,
    NoModelsDir,
    NoModel,
    LoadFailed,
}

/// One model the learner can choose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogEntry {
    pub key: String,
    pub kind: SpeechKind,
    pub model_id: String,
    pub label: String,
    pub hint: String,
    pub approx_mb: u32,
    pub english_only: bool,
    /// The output rate to request. Set only for Piper.
    pub sample_rate_hz: Option<u32>,
    /// The engine that runs it: whisper.cpp models are single GGML files.
    pub engine: SttEngine,
}

/// How the tutor speaks.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceChoice {
    pub model: String,
    pub voice: String,
    pub speed: f64,
    pub sample_rate_hz: Option<u32>,
}

/// The engine and model that transcribe the learner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recognition {
    pub engine: SttEngine,
    /// The catalog id, which measured speed and warnings name.
    pub model: String,
    /// What the server is asked for: the model id on Speaches; on whisper.cpp, the file's path
    /// relative to the models folder (`ModelFiles::snapshot_path`).
    pub server_model: String,
}

/// What one conversation uses, fixed when it starts.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionSpeech {
    pub recognition: Recognition,
    pub voice: VoiceChoice,
    pub max_turn_s: u32,
    /// Kinds whose saved model was not installed: the default stands in.
    pub missing: Vec<SpeechKind>,
    /// Speaches, while the GPU transcribes: it takes over if the GPU server stops answering.
    pub fallback: Option<Recognition>,
    /// Why whisper.cpp (GPU), the chosen engine, cannot transcribe this conversation: Speaches
    /// stands in.
    pub gpu_problem: Option<GpuProblem>,
    /// With `LoadFailed`: the model that did not load, by its catalog label (else its id).
    pub gpu_model_label: Option<String>,
}

fn new_entry(
    key: &str,
    kind: SpeechKind,
    model_id: &str,
    label: &str,
    hint: &str,
    approx_mb: u32,
    english_only: bool,
) -> CatalogEntry {
    CatalogEntry {
        key: key.to_owned(),
        kind,
        model_id: model_id.to_owned(),
        label: label.to_owned(),
        hint: hint.to_owned(),
        approx_mb,
        english_only,
        sample_rate_hz: None,
        engine: SttEngine::Openai,
    }
}

/// A Speaches recognition model, English-only unless said.
fn recognition(key: &str, model_id: &str, label: &str, hint: &str, approx_mb: u32) -> CatalogEntry {
    new_entry(
        key,
        SpeechKind::Recognition,
        model_id,
        label,
        hint,
        approx_mb,
        true,
    )
}

fn multilingual(entry: CatalogEntry) -> CatalogEntry {
    CatalogEntry {
        english_only: false,
        ..entry
    }
}

fn piper(key: &str, model_id: &str, label: &str, hint: &str) -> CatalogEntry {
    CatalogEntry {
        sample_rate_hz: Some(PIPER_SAMPLE_RATE_HZ),
        ..new_entry(key, SpeechKind::Voice, model_id, label, hint, 63, true)
    }
}

/// A whisper.cpp model: one GGML file of `ggerganov/whisper.cpp`.
fn ggml(key: &str, file: &str, label: &str, hint: &str, approx_mb: u32) -> CatalogEntry {
    CatalogEntry {
        engine: SttEngine::Whispercpp,
        ..recognition(key, &format!("{GGML_REPO}/{file}"), label, hint, approx_mb)
    }
}

/// The curated models, in the order the UI lists them.
static CATALOG: LazyLock<Vec<CatalogEntry>> = LazyLock::new(|| {
    vec![
        recognition(
            "whisper-tiny-en",
            "Systran/faster-whisper-tiny.en",
            "Whisper tiny (English)",
            "Fastest, least accurate",
            78,
        ),
        recognition(
            "whisper-base-en",
            "Systran/faster-whisper-base.en",
            "Whisper base (English)",
            "Very fast",
            148,
        ),
        recognition(
            "distil-whisper-small-en",
            "Systran/faster-distil-whisper-small.en",
            "Distil-Whisper small (English)",
            "Fast, good for most accents",
            336,
        ),
        recognition(
            "whisper-small-en",
            "Systran/faster-whisper-small.en",
            "Whisper small (English)",
            "A bit slower, a bit more accurate",
            486,
        ),
        recognition(
            "distil-whisper-medium-en",
            "Systran/faster-distil-whisper-medium.en",
            "Distil-Whisper medium (English)",
            "More accurate; slower on CPU",
            792,
        ),
        recognition(
            "whisper-medium-en",
            "Systran/faster-whisper-medium.en",
            "Whisper medium (English)",
            "Accurate; slow on CPU",
            1530,
        ),
        multilingual(recognition(
            "distil-whisper-large-v3",
            "Systran/faster-distil-whisper-large-v3",
            "Distil-Whisper large v3",
            "Very accurate; GPU recommended",
            1516,
        )),
        multilingual(recognition(
            "whisper-large-v3-turbo",
            "deepdml/faster-whisper-large-v3-turbo-ct2",
            "Whisper large v3 turbo",
            "Most accurate; GPU recommended (multilingual)",
            1622,
        )),
        new_entry(
            "kokoro",
            SpeechKind::Voice,
            "speaches-ai/Kokoro-82M-v1.0-ONNX",
            "Kokoro",
            "Natural; 28 English voices (American and British, female and male)",
            354,
            true,
        ),
        new_entry(
            "kokoro-int8",
            SpeechKind::Voice,
            "speaches-ai/Kokoro-82M-v1.0-ONNX-int8",
            "Kokoro (compact)",
            "Same voices, smaller and faster on CPU, slightly lower quality",
            121,
            true,
        ),
        piper(
            "piper-lessac",
            "speaches-ai/piper-en_US-lessac-medium",
            "Piper Lessac (American)",
            "Very light and fast, more robotic; one voice",
        ),
        piper(
            "piper-ryan",
            "speaches-ai/piper-en_US-ryan-medium",
            "Piper Ryan (American, male)",
            "Very light and fast, more robotic; one male voice",
        ),
        piper(
            "piper-alba",
            "speaches-ai/piper-en_GB-alba-medium",
            "Piper Alba (British)",
            "Very light and fast, more robotic; one British female voice",
        ),
        piper(
            "piper-alan",
            "speaches-ai/piper-en_GB-alan-medium",
            "Piper Alan (British, male)",
            "Very light and fast, more robotic; one British male voice",
        ),
        ggml(
            "whispercpp-base-en",
            "ggml-base.en.bin",
            "Whisper base (English)",
            "Fastest, least accurate",
            148,
        ),
        ggml(
            "whispercpp-small-en-q8",
            "ggml-small.en-q8_0.bin",
            "Whisper small (English, 8-bit)",
            "Fast and accurate on a GPU",
            264,
        ),
        ggml(
            "whispercpp-medium-en-q5",
            "ggml-medium.en-q5_0.bin",
            "Whisper medium (English, 5-bit)",
            "More accurate",
            539,
        ),
        multilingual(ggml(
            "whispercpp-large-v3-turbo-q5",
            "ggml-large-v3-turbo-q5_0.bin",
            "Whisper large v3 turbo (5-bit)",
            "The accurate choice (multilingual)",
            574,
        )),
        multilingual(ggml(
            "whispercpp-large-v3-turbo-q8",
            "ggml-large-v3-turbo-q8_0.bin",
            "Whisper large v3 turbo (8-bit)",
            "Most accurate; more GPU memory (multilingual)",
            874,
        )),
        multilingual(ggml(
            "whispercpp-large-v3-turbo",
            "ggml-large-v3-turbo.bin",
            "Whisper large v3 turbo (full)",
            "Full precision; the most GPU memory (multilingual)",
            1625,
        )),
    ]
});

/// Kokoro on llama.cpp, local mode's voice: one entry of two files, the model and its `mmproj`.
pub static LOCAL_VOICE: LazyLock<CatalogEntry> = LazyLock::new(|| {
    new_entry(
        "kokoro",
        SpeechKind::Voice,
        "ggml-org/Kokoro-82M-GGUF",
        "Kokoro",
        "The tutor's voice, on this computer",
        258,
        true,
    )
});

/// Offered only in local mode: Docker's list stays as it is.
static LOCAL_BASE_Q8: LazyLock<CatalogEntry> = LazyLock::new(|| {
    ggml(
        "whispercpp-base-en-q8",
        "ggml-base.en-q8_0.bin",
        "Whisper base (English, q8)",
        "Lightest, for slow computers",
        78,
    )
});

/// whisper.cpp may run on the CPU in the all-in-one app: its hints do not promise a GPU.
fn local_hint(key: &str) -> Option<&'static str> {
    match key {
        "whispercpp-small-en-q8" => Some("Fast and accurate"),
        "whispercpp-large-v3-turbo-q8" => Some("Most accurate; needs more memory (multilingual)"),
        "whispercpp-large-v3-turbo" => Some("Full precision; needs the most memory (multilingual)"),
        _ => None,
    }
}

/// `catalog`'s models of one kind on one engine, plus the configured default when it is not
/// among them. Local mode: whisper.cpp's entries plus base.en q8 for recognition, and Kokoro on
/// llama.cpp for the voice.
#[must_use]
pub fn catalog(
    kind: SpeechKind,
    default_model_id: &str,
    engine: SttEngine,
    local: bool,
) -> Vec<CatalogEntry> {
    let mut engine = engine;
    let mut entries: Vec<CatalogEntry> = if local && kind == SpeechKind::Voice {
        vec![LOCAL_VOICE.clone()]
    } else if local {
        engine = SttEngine::Whispercpp;
        let mut entries: Vec<CatalogEntry> = CATALOG
            .iter()
            .filter(|e| e.kind == kind && e.engine == SttEngine::Whispercpp)
            .map(|e| CatalogEntry {
                hint: local_hint(&e.key).map_or_else(|| e.hint.clone(), str::to_owned),
                ..e.clone()
            })
            .collect();
        entries.push(LOCAL_BASE_Q8.clone());
        entries
    } else {
        CATALOG
            .iter()
            .filter(|e| e.kind == kind && e.engine == engine)
            .cloned()
            .collect()
    };
    if entries.iter().any(|e| e.model_id == default_model_id) {
        return entries;
    }
    let name = default_model_id.rsplit('/').next().unwrap_or_default();
    let slug = name.to_lowercase().replace(['.', '_'], "-");
    entries.push(CatalogEntry {
        key: format!("configured-{slug}"),
        kind,
        model_id: default_model_id.to_owned(),
        label: name.to_owned(),
        hint: "Set in the configuration".to_owned(),
        approx_mb: 0,
        english_only: false,
        sample_rate_hz: None,
        engine,
    });
    entries
}

/// The repositories whose models are single files: those of the whisper.cpp catalog and of the
/// configured GPU default (`org/name/file`).
#[must_use]
///
/// A default that names no model adds no repository (Python raised at startup).
pub fn single_file_repos(gpu_default: &str) -> BTreeSet<String> {
    CATALOG
        .iter()
        .filter(|e| e.engine == SttEngine::Whispercpp)
        .map(|e| e.model_id.as_str())
        .chain([gpu_default])
        .filter_map(|model_id| split_model_id(model_id).ok())
        .map(|(repo, _file)| repo)
        .collect()
}

/// The curated entry with this key.
#[must_use]
pub fn entry(key: &str) -> Option<CatalogEntry> {
    CATALOG.iter().find(|e| e.key == key).cloned()
}

/// The entry, curated or local-only, of this model id.
#[must_use]
pub fn entry_for(model_id: &str) -> Option<CatalogEntry> {
    CATALOG
        .iter()
        .chain([&*LOCAL_BASE_Q8, &*LOCAL_VOICE])
        .find(|e| e.model_id == model_id)
        .cloned()
}

/// `org/name` is a whole repository; `org/name/file.bin` is one file of one.
///
/// # Errors
/// More than three segments, fewer than two, or an empty one: Python's `ValueError` text.
pub fn split_model_id(model_id: &str) -> Result<(String, Option<String>), String> {
    let parts: Vec<&str> = model_id.split('/').collect();
    if !(2..=3).contains(&parts.len()) || parts.iter().any(|part| part.is_empty()) {
        return Err(format!(
            "Not a repo id (org/name) or a file of one (org/name/file): {}",
            string_repr(&points(model_id))
        ));
    }
    Ok((
        format!("{}/{}", parts[0], parts[1]),
        parts.get(2).map(|file| (*file).to_owned()),
    ))
}

/// Time allowed to transcribe a turn: a fixed allowance plus 3x the audio (slow CPUs).
#[must_use]
pub fn transcription_timeout_s(audio_s: f64) -> f64 {
    // Python's sum rounds twice (the product, then the sum); a fused multiply-add once.
    #[allow(clippy::suboptimal_flops, reason = "Python's rounding")]
    let timeout = 30.0 + 3.0 * audio_s;
    timeout
}

/// A speech settings request the api refuses, in words the learner can act on. `status` is the
/// HTTP status the route answers with: 404 (unknown model), 409 (busy), 422 (invalid choice),
/// 500 (model files that cannot be removed), 502 (the speech server or Hugging Face failed) or
/// 507 (no disk space).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct SpeechSettingsError {
    pub status: u16,
    pub message: String,
}

impl SpeechSettingsError {
    #[must_use]
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
}

/// A speech server failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeechError {
    Provider(ProviderError),
    /// The GPU speech server refused or dropped the connection: it is not running, or has just
    /// died. Unlike a timeout or an error answer, it tells a conversation to fall back to the
    /// CPU engine.
    EngineUnreachable {
        base_url: String,
    },
}

impl SpeechError {
    /// The failure as the provider error Python raised.
    #[must_use]
    pub fn provider_error(&self) -> ProviderError {
        match self {
            Self::Provider(error) => error.clone(),
            Self::EngineUnreachable { base_url } => ProviderError {
                reason: ProviderErrorReason::Connection,
                message: format!("Could not connect to {base_url}."),
            },
        }
    }
}
