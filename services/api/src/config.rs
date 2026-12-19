//! Runtime configuration: the only module that reads the environment.
//!
//! Every variable uses the `VT_` prefix and is validated at startup, so a bad value stops the
//! service with a clear error. Reference: docs/configuration.md.

mod dotenv;

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use url::Url;
use vt_contracts::learner::{CefrLevel, ExplanationLanguage};
use vt_contracts::llm::ProviderKind;
use vt_contracts::speech::SttEngine;
use vt_contracts::validate::{self, Literal};

use crate::secret::Secret;

/// The whisper.cpp model until another is chosen (`VT_STT_GPU_MODEL`).
pub const DEFAULT_GPU_MODEL: &str = "ggerganov/whisper.cpp/ggml-small.en-q8_0.bin";

pub const DEFAULT_CORS_ORIGINS: [&str; 3] = [
    "tauri://localhost",      // desktop app on Linux and macOS
    "http://tauri.localhost", // desktop app on Windows
    "http://localhost:1420",  // Vite dev server (`just dev`, `just desktop`)
];

/// The Docker hardware profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Cpu,
    Nvidia,
    Amd,
    External,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    Debug,
    Info,
    Warning,
    Error,
    Critical,
}

#[derive(Debug, Clone)]
pub struct Settings {
    // Server
    pub profile: Profile,
    /// Loopback when run on the host; the Docker image sets 0.0.0.0 (published on 127.0.0.1).
    pub host: String,
    pub port: u16,
    pub cors_origins: Vec<String>,
    pub ui_dir: Option<PathBuf>,
    pub log_level: LogLevel,

    // Chat model. These apply until a provider is saved from the UI (in the database).
    pub llm_provider: ProviderKind,
    pub llm_base_url: Url,
    pub llm_model: String,
    pub llm_api_key: Secret,
    pub llm_temperature: f64,

    // Speech-to-text: Speaches (`openai`) or whisper.cpp on a Vulkan GPU (`whispercpp`).
    pub stt_backend: SttEngine,
    pub stt_base_url: Url,
    pub stt_model: String,
    pub stt_gpu_base_url: Url,
    /// The shared models folder (`speech_models_dir`) as the whisper.cpp server sees it.
    pub stt_gpu_models_root: String,
    /// The whisper.cpp model: one GGML file of a Hugging Face repository (`org/name/file`).
    pub stt_gpu_model: String,

    // Text-to-speech: Kokoro, served by the same Speaches as speech-to-text.
    pub tts_base_url: Url,
    pub tts_model: String,
    pub tts_voice: String,
    pub tts_speed: f64,
    /// Longest learner turn kept, in seconds (the rest is cut).
    pub max_turn_s: u32,
    /// The Hugging Face cache folder shared with Speaches. Unset: the model lists are read-only.
    pub speech_models_dir: Option<PathBuf>,

    // Pronunciation scoring
    pub pron_base_url: Url,

    // Learner
    pub learner_l1: String,
    pub learner_level: CefrLevel,
    /// Language of correction explanations: English or the native language above.
    pub learner_explanations: ExplanationLanguage,

    // Storage and privacy
    pub notes_dir: PathBuf,
    /// Settings saved from the UI, API keys included (sealed): SQLite (file mode 0600).
    pub database_url: String,
    /// Master key of the database (base64, 32 bytes). Unset: the key file below if it exists,
    /// else the OS keyring (desktop), else a new key file.
    pub secret_key: Option<Secret>,
    pub secret_key_file: PathBuf,
    /// Keep the key in the OS keyring when there is one. Off: always the key file.
    pub keyring: bool,
    pub keep_audio: bool,

    // Local mode (the all-in-one desktop app): the folder holding the pinned engines. Set: the
    // api starts and watches them itself, and answers only to its loopback names.
    pub local_engines_dir: Option<PathBuf>,
    /// Where the api writes api.log and one log per engine. Unset: console logging only.
    pub log_dir: Option<PathBuf>,
    /// The per-launch token (the api inside the phone app, on a loopback port other apps can
    /// reach): set, every request must carry it. Unset: no token, as in Docker and on desktop.
    pub api_token: Option<Secret>,
}

/// One unusable variable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigProblem {
    /// The `VT_…` name.
    pub variable: String,
    pub message: String,
}

/// Every unusable variable, found at startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    pub problems: Vec<ConfigProblem>,
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let lines: Vec<String> = self
            .problems
            .iter()
            .map(|problem| format!("{}: {}", problem.variable, problem.message))
            .collect();
        f.write_str(&lines.join("\n"))
    }
}

impl std::error::Error for ConfigError {}

impl Settings {
    /// Python's `Settings(_env_file=None)` with an empty environment.
    ///
    /// # Panics
    /// Never: the default URLs are valid.
    #[must_use]
    pub fn defaults() -> Settings {
        let url = |text: &str| Url::parse(text).expect("a valid default URL");
        Settings {
            profile: Profile::Cpu,
            host: "127.0.0.1".to_owned(),
            port: 8080,
            cors_origins: DEFAULT_CORS_ORIGINS.map(str::to_owned).to_vec(),
            ui_dir: None,
            log_level: LogLevel::Info,
            llm_provider: ProviderKind::OpenaiCompatible,
            llm_base_url: url("http://llm:8080/v1"),
            llm_model: "gemma-3-4b-it-q4".to_owned(),
            llm_api_key: Secret::default(),
            llm_temperature: 0.6,
            stt_backend: SttEngine::Openai,
            stt_base_url: url("http://stt:8000/v1"),
            stt_model: "Systran/faster-distil-whisper-small.en".to_owned(),
            stt_gpu_base_url: url("http://stt-gpu:8080/v1"),
            stt_gpu_models_root: "/models".to_owned(),
            stt_gpu_model: DEFAULT_GPU_MODEL.to_owned(),
            tts_base_url: url("http://tts:8000/v1"),
            tts_model: "speaches-ai/Kokoro-82M-v1.0-ONNX".to_owned(),
            tts_voice: "af_heart".to_owned(),
            tts_speed: 0.95,
            max_turn_s: 120,
            speech_models_dir: None,
            pron_base_url: url("http://pron:8001"),
            learner_l1: "es".to_owned(),
            learner_level: CefrLevel::B1,
            learner_explanations: ExplanationLanguage::Native,
            notes_dir: PathBuf::from("/data/notes"),
            database_url: "sqlite:////data/voice-tutor.db".to_owned(),
            secret_key: None,
            secret_key_file: PathBuf::from("/data/secret.key"),
            keyring: true,
            keep_audio: false,
            local_engines_dir: None,
            log_dir: None,
            api_token: None,
        }
    }

    /// `environment` over the `.env` file at `dotenv` (if it exists). Only `VT_` keys count, in
    /// any letter case; an empty value is not there (so an empty variable leaves the file's).
    ///
    /// # Errors
    /// Every unusable variable, in the fields' order.
    pub fn from_sources(
        environment: &BTreeMap<String, String>,
        dotenv: Option<&Path>,
    ) -> Result<Settings, ConfigError> {
        let mut values = match dotenv {
            Some(path) => read_dotenv(path, environment).map_err(|problem| ConfigError {
                problems: vec![problem],
            })?,
            None => BTreeMap::new(),
        };
        for (name, value) in environment {
            if !value.is_empty() {
                values.insert(name.to_lowercase(), value.clone());
            }
        }
        Self::from_values(values)
    }

    /// The process environment over `./.env`.
    ///
    /// # Errors
    /// Every unusable variable.
    pub fn from_env() -> Result<Settings, ConfigError> {
        let environment: BTreeMap<String, String> = std::env::vars_os()
            .map(|(name, value)| {
                (
                    name.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
            .collect();
        Self::from_sources(&environment, Some(Path::new(".env")))
    }

    /// The settings from the variables found, by lower-case name.
    fn from_values(values: BTreeMap<String, String>) -> Result<Settings, ConfigError> {
        let defaults = Settings::defaults();
        let mut found = Variables {
            values,
            problems: Vec::new(),
        };
        // Read in the fields' order, which is the order pydantic reports problems in.
        let settings = Settings {
            profile: found.read("profile", defaults.profile, literal),
            host: found.read("host", defaults.host, |text| Ok(text.to_owned())),
            port: found.read("port", defaults.port, |text| integer(text, 1, 65_535)),
            cors_origins: found
                .read_all("cors_origins", None, origins)
                .unwrap_or(defaults.cors_origins),
            ui_dir: found.read("ui_dir", None, |text| directory(text).map(Some)),
            log_level: found.read("log_level", defaults.log_level, literal),
            llm_provider: found.read("llm_provider", defaults.llm_provider, literal),
            llm_base_url: found.read("llm_base_url", defaults.llm_base_url, http_url),
            llm_model: found.read("llm_model", defaults.llm_model, |text| Ok(text.to_owned())),
            llm_api_key: found.read("llm_api_key", defaults.llm_api_key, |text| {
                Ok(Secret::new(text.to_owned()))
            }),
            llm_temperature: found.read("llm_temperature", defaults.llm_temperature, |text| {
                float(text, 0.0, 2.0)
            }),
            stt_backend: found.read("stt_backend", defaults.stt_backend, literal),
            stt_base_url: found.read("stt_base_url", defaults.stt_base_url, http_url),
            stt_model: found.read("stt_model", defaults.stt_model, |text| Ok(text.to_owned())),
            stt_gpu_base_url: found.read("stt_gpu_base_url", defaults.stt_gpu_base_url, http_url),
            stt_gpu_models_root: found.read(
                "stt_gpu_models_root",
                defaults.stt_gpu_models_root,
                |text| matching(text, "^/", text.starts_with('/')),
            ),
            stt_gpu_model: found.read("stt_gpu_model", defaults.stt_gpu_model, |text| {
                let parts: Vec<&str> = text.split('/').collect();
                let file = parts.len() == 3 && parts.iter().all(|part| !part.is_empty());
                matching(text, "^[^/]+/[^/]+/[^/]+$", file)
            }),
            tts_base_url: found.read("tts_base_url", defaults.tts_base_url, http_url),
            tts_model: found.read("tts_model", defaults.tts_model, |text| Ok(text.to_owned())),
            tts_voice: found.read("tts_voice", defaults.tts_voice, |text| Ok(text.to_owned())),
            tts_speed: found.read("tts_speed", defaults.tts_speed, |text| {
                float(text, 0.7, 1.3)
            }),
            max_turn_s: found.read("max_turn_s", defaults.max_turn_s, |text| {
                integer(text, 30, 300)
            }),
            speech_models_dir: found.read("speech_models_dir", None, |text| {
                Ok(Some(python_path(text)))
            }),
            pron_base_url: found.read("pron_base_url", defaults.pron_base_url, http_url),
            learner_l1: found.read("learner_l1", defaults.learner_l1, |text| {
                let language = (2..=3).contains(&text.chars().count())
                    && text.chars().all(|c| c.is_ascii_lowercase());
                matching(text, "^[a-z]{2,3}$", language)
            }),
            learner_level: found.read("learner_level", defaults.learner_level, literal),
            learner_explanations: found.read(
                "learner_explanations",
                defaults.learner_explanations,
                literal,
            ),
            notes_dir: found.read("notes_dir", defaults.notes_dir, |text| {
                Ok(python_path(text))
            }),
            database_url: found.read("database_url", defaults.database_url, |text| {
                let sqlite = text
                    .strip_prefix("sqlite:///")
                    .is_some_and(|file| !file.is_empty() && !file.contains('?'));
                matching(text, "^sqlite:///[^?]+$", sqlite)
            }),
            secret_key: found.read("secret_key", None, |text| {
                Ok(Some(Secret::new(text.to_owned())))
            }),
            secret_key_file: found.read("secret_key_file", defaults.secret_key_file, |text| {
                Ok(python_path(text))
            }),
            keyring: found.read("keyring", defaults.keyring, boolean),
            keep_audio: found.read("keep_audio", defaults.keep_audio, boolean),
            local_engines_dir: found
                .read("local_engines_dir", None, |text| directory(text).map(Some)),
            log_dir: found.read("log_dir", None, |text| Ok(Some(python_path(text)))),
            api_token: found.read("api_token", None, |text| {
                Ok(Some(Secret::new(text.to_owned())))
            }),
        };
        if found.problems.is_empty() {
            Ok(settings)
        } else {
            Err(ConfigError {
                problems: found.problems,
            })
        }
    }

    /// Local mode: the api runs the engines.
    #[must_use]
    pub fn local(&self) -> bool {
        self.local_engines_dir.is_some()
    }
}

impl Literal for Profile {
    const VALUES: &'static [&'static str] = &["cpu", "nvidia", "amd", "external"];

    fn parse(text: &str) -> Option<Self> {
        match text {
            "cpu" => Some(Self::Cpu),
            "nvidia" => Some(Self::Nvidia),
            "amd" => Some(Self::Amd),
            "external" => Some(Self::External),
            _ => None,
        }
    }
}

impl Literal for LogLevel {
    const VALUES: &'static [&'static str] = &["DEBUG", "INFO", "WARNING", "ERROR", "CRITICAL"];

    fn parse(text: &str) -> Option<Self> {
        match text {
            "DEBUG" => Some(Self::Debug),
            "INFO" => Some(Self::Info),
            "WARNING" => Some(Self::Warning),
            "ERROR" => Some(Self::Error),
            "CRITICAL" => Some(Self::Critical),
            _ => None,
        }
    }
}

/// The variables found, by lower-case name, and the problems met reading them.
struct Variables {
    values: BTreeMap<String, String>,
    problems: Vec<ConfigProblem>,
}

impl Variables {
    /// `VT_<field>` read by `parse`, else `default`.
    fn read<T>(
        &mut self,
        field: &str,
        default: T,
        parse: impl FnOnce(&str) -> Result<T, String>,
    ) -> T {
        self.read_all(field, default, |text| {
            parse(text).map_err(|message| vec![message])
        })
    }

    /// `read` for a value that may have several problems (one per item of a list).
    fn read_all<T>(
        &mut self,
        field: &str,
        default: T,
        parse: impl FnOnce(&str) -> Result<T, Vec<String>>,
    ) -> T {
        let Some(text) = self.values.get(&format!("vt_{field}")) else {
            return default;
        };
        match parse(text) {
            Ok(value) => value,
            Err(messages) => {
                let variable = format!("VT_{}", field.to_ascii_uppercase());
                self.problems
                    .extend(messages.into_iter().map(|message| ConfigProblem {
                        variable: variable.clone(),
                        message,
                    }));
                default
            }
        }
    }
}

/// The `.env` file's variables, by lower-case name, as pydantic-settings takes them: the last of
/// a repeated name, without empty values. No file there: none.
fn read_dotenv(
    path: &Path,
    environment: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, ConfigProblem> {
    let problem = |message: String| ConfigProblem {
        variable: path.display().to_string(),
        message,
    };
    if fs::metadata(path).map_or(true, |metadata| metadata.is_dir()) {
        return Ok(BTreeMap::new());
    }
    let bytes = fs::read(path).map_err(|error| problem(format!("cannot be read: {error}")))?;
    let text = String::from_utf8(bytes).map_err(|_| problem("is not UTF-8 text".to_owned()))?;

    // python-dotenv's mapping: a repeated name keeps its first place and its last value.
    let mut assigned: Vec<(String, Option<String>)> = Vec::new();
    for (name, value) in dotenv::assignments(&text, environment) {
        match assigned.iter_mut().find(|(known, _)| *known == name) {
            Some(slot) => slot.1 = value,
            None => assigned.push((name, value)),
        }
    }
    // Then pydantic-settings': lower-case names, empty values dropped. A name without a value
    // is not there.
    let mut values = BTreeMap::new();
    for (name, value) in assigned {
        if value.as_deref() != Some("") {
            values.insert(name.to_lowercase(), value);
        }
    }
    Ok(values
        .into_iter()
        .filter_map(|(name, value)| value.map(|value| (name, value)))
        .collect())
}

fn literal<T: Literal>(text: &str) -> Result<T, String> {
    T::parse(text).ok_or_else(|| validate::literal_issue(T::VALUES, Vec::new()).msg)
}

/// pydantic's lax boolean, from a string (not trimmed).
fn boolean(text: &str) -> Result<bool, String> {
    validate::boolean(&Value::String(text.to_owned()), Vec::new()).map_err(|issue| issue.msg)
}

fn matching(text: &str, pattern: &str, matches: bool) -> Result<String, String> {
    if matches {
        Ok(text.to_owned())
    } else {
        Err(format!("String should match pattern '{pattern}'"))
    }
}

/// Python's digit grouping: an underscore only between two digits (`1_000`), dropped.
fn without_underscores(text: &str) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut kept = String::with_capacity(text.len());
    for (index, &c) in chars.iter().enumerate() {
        if c == '_' {
            let between = index > 0
                && chars[index - 1].is_ascii_digit()
                && chars.get(index + 1).is_some_and(char::is_ascii_digit);
            if !between {
                return None;
            }
        } else {
            kept.push(c);
        }
    }
    Some(kept)
}

/// A whole number as pydantic reads one from a string.
enum Whole {
    Fits(i64),
    /// Too large for an i64: past any limit here.
    Above,
    Below,
}

/// Spaces around, a sign, grouped digits and a fraction of zeros only (`" +9_000.00 "`).
fn whole(text: &str) -> Option<Whole> {
    let text = text.trim();
    let grouped = match text.split_once('.') {
        Some((grouped, zeros)) if !zeros.is_empty() && zeros.chars().all(|c| c == '0') => grouped,
        Some(_) => return None,
        None => text,
    };
    let number = without_underscores(grouped)?;
    let number = number.as_str();
    let (negative, digits) = match number.strip_prefix('-') {
        Some(digits) => (true, digits),
        None => (false, number.strip_prefix('+').unwrap_or(number)),
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(match number.parse::<i64>() {
        Ok(value) => Whole::Fits(value),
        Err(_) if negative => Whole::Below,
        Err(_) => Whole::Above,
    })
}

/// An integer within `min..=max`, with pydantic's messages (the upper limit checked first).
fn integer<T: TryFrom<i64>>(text: &str, min: i64, max: i64) -> Result<T, String> {
    let above = || format!("Input should be less than or equal to {max}");
    let below = || format!("Input should be greater than or equal to {min}");
    let value = match whole(text) {
        None => {
            return Err(
                "Input should be a valid integer, unable to parse string as an integer".to_owned(),
            );
        }
        Some(Whole::Above) => return Err(above()),
        Some(Whole::Below) => return Err(below()),
        Some(Whole::Fits(value)) => value,
    };
    if value > max {
        return Err(above());
    }
    if value < min {
        return Err(below());
    }
    T::try_from(value).map_err(|_| above())
}

/// A float within `min..=max`, with pydantic's messages: `nan` fails the upper limit, as there.
fn float(text: &str, min: f64, max: f64) -> Result<f64, String> {
    // pydantic refuses an underscore at either end or two in a row, and drops the others.
    let text = text.trim();
    let grouped = !text.starts_with('_') && !text.ends_with('_') && !text.contains("__");
    let value = grouped
        .then(|| text.replace('_', ""))
        .and_then(|text| text.parse::<f64>().ok())
        .ok_or("Input should be a valid number, unable to parse string as a number")?;
    if value.is_nan() || value > max {
        return Err(format!("Input should be less than or equal to {max}"));
    }
    if value < min {
        return Err(format!("Input should be greater than or equal to {min}"));
    }
    Ok(value)
}

/// pydantic's `HttpUrl`: at most 2083 bytes, a URL, http or https.
fn http_url(text: &str) -> Result<Url, String> {
    const MAX: usize = 2083;
    if text.len() > MAX {
        return Err(format!("URL should have at most {MAX} characters"));
    }
    let url = Url::parse(text).map_err(|error| format!("Input should be a valid URL, {error}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("URL scheme should be 'http' or 'https'".to_owned());
    }
    if url.host().is_none() {
        return Err("Input should be a valid URL, empty host".to_owned());
    }
    Ok(url)
}

/// A path as Python's `Path` writes it: no `.` parts, no trailing or repeated separators; on
/// Unix, as `PurePosixPath`, a leading `//` (exactly two) stays. Bytes that are not UTF-8 are
/// kept, as Python keeps them (escaped).
pub(crate) fn python_path(text: impl AsRef<OsStr>) -> PathBuf {
    let text = text.as_ref();
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let bytes = text.as_bytes();
        let mut written: Vec<u8> = if bytes.starts_with(b"//") && !bytes.starts_with(b"///") {
            b"//".to_vec()
        } else if bytes.starts_with(b"/") {
            b"/".to_vec()
        } else {
            Vec::new()
        };
        let root = written.len();
        for part in bytes
            .split(|byte| *byte == b'/')
            .filter(|part| !part.is_empty() && *part != b".")
        {
            if written.len() > root {
                written.push(b'/');
            }
            written.extend_from_slice(part);
        }
        if written.is_empty() {
            PathBuf::from(".")
        } else {
            PathBuf::from(OsStr::from_bytes(&written))
        }
    }
    #[cfg(not(unix))]
    {
        windows_path(text)
    }
}

/// `PureWindowsPath`'s spelling, near enough: no `.` parts, no trailing or repeated separators.
#[cfg(not(unix))]
fn windows_path(text: &OsStr) -> PathBuf {
    use std::path::Component;
    let path: PathBuf = Path::new(text)
        .components()
        .filter(|part| *part != Component::CurDir)
        .collect();
    if path.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        path
    }
}

/// pydantic's `DirectoryPath`: a folder that exists.
fn directory(text: &str) -> Result<PathBuf, String> {
    let path = python_path(text);
    if path.is_dir() {
        Ok(path)
    } else {
        Err("Path does not point to a directory".to_owned())
    }
}

/// A JSON list of strings (a tuple is a "complex" field for pydantic-settings). JSON `null` is
/// `None`: pydantic-settings takes it as unset.
fn origins(text: &str) -> Result<Option<Vec<String>>, Vec<String>> {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return Err(vec!["Input should be a JSON list of strings".to_owned()]);
    };
    let items = match value {
        Value::Null => return Ok(None),
        Value::Array(items) => items,
        _ => return Err(vec!["Input should be a valid tuple".to_owned()]),
    };
    let mut origins = Vec::with_capacity(items.len());
    let mut problems = Vec::new();
    for item in items {
        match item {
            Value::String(origin) => origins.push(origin),
            _ => problems.push("Input should be a valid string".to_owned()),
        }
    }
    if problems.is_empty() {
        Ok(Some(origins))
    } else {
        Err(problems)
    }
}
