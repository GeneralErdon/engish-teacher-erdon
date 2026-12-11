//! `vt_api::config` reads the `VT_*` variables exactly as the Python api's `Settings` does
//! (`services/api/src/vt_api/config.py`, pydantic-settings; reference: `docs/configuration.md`).
//!
//! The first tests translate `tests/unit/test_config.py` and keep its names. Exact values and
//! messages come from `tests/golden/config.json`, recorded from the Python `Settings` by
//! `tests/golden/record_config.py`: the defaults, environments with the settings they give,
//! environments with the problems pydantic reports (in its order, the fields'), boolean
//! spellings, and `.env` files.
//!
//! Every test builds its settings with the pure `Settings::from_sources`, never from the process
//! environment, since the tests run in parallel. Paths that must exist live in temporary folders.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use tempfile::TempDir;
use vt_api::config::{
    ConfigError, DEFAULT_CORS_ORIGINS, DEFAULT_GPU_MODEL, LogLevel, Profile, Settings,
};
use vt_api::secret::Secret;
use vt_contracts::learner::{CefrLevel, ExplanationLanguage};
use vt_contracts::llm::ProviderKind;
use vt_contracts::speech::SttEngine;

const GOLDEN: &str = include_str!("golden/config.json");

/// pydantic's message for a boolean it cannot read.
const NOT_A_BOOLEAN: &str = "Input should be a valid boolean, unable to interpret input";

fn golden() -> Value {
    serde_json::from_str(GOLDEN).expect("tests/golden/config.json is JSON")
}

/// An environment from `(name, value)` pairs.
fn environment(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

/// The settings from these variables alone, without a `.env` file.
fn read(pairs: &[(&str, &str)]) -> Result<Settings, ConfigError> {
    Settings::from_sources(&environment(pairs), None)
}

fn accepted(pairs: &[(&str, &str)]) -> Settings {
    read(pairs).unwrap_or_else(|error| panic!("{pairs:?} was refused:\n{error}"))
}

/// The problems these variables give, as `(variable, message)`.
fn problems(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    match read(pairs) {
        Ok(settings) => panic!("{pairs:?} was accepted: {settings:?}"),
        Err(error) => problems_of(&error),
    }
}

fn problems_of(error: &ConfigError) -> Vec<(String, String)> {
    error
        .problems
        .iter()
        .map(|problem| (problem.variable.clone(), problem.message.clone()))
        .collect()
}

fn owned(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(variable, message)| ((*variable).to_owned(), (*message).to_owned()))
        .collect()
}

fn variables(problems: &[(String, String)]) -> Vec<&str> {
    problems
        .iter()
        .map(|(variable, _)| variable.as_str())
        .collect()
}

/// `ConfigError`'s `Display` for these problems: one `VT_NAME: message` line each.
fn lines(problems: &[(String, String)]) -> Vec<String> {
    problems
        .iter()
        .map(|(variable, message)| format!("{variable}: {message}"))
        .collect()
}

fn text(path: &Path) -> &str {
    path.to_str().expect("a UTF-8 path")
}

fn cases<'a>(golden: &'a Value, section: &str) -> &'a [Value] {
    golden[section]
        .as_array()
        .unwrap_or_else(|| panic!("config.json has no {section}"))
}

fn recorded_environment(case: &Value) -> BTreeMap<String, String> {
    case["environment"]
        .as_object()
        .expect("a case's environment is an object")
        .iter()
        .map(|(name, value)| {
            let value = value.as_str().expect("a variable's value is a string");
            (name.clone(), value.to_owned())
        })
        .collect()
}

fn recorded_problems(case: &Value) -> Vec<(String, String)> {
    case["problems"]
        .as_array()
        .expect("a refused case lists its problems")
        .iter()
        .map(|problem| {
            let field = |key: &str| problem[key].as_str().expect("a problem field").to_owned();
            (field("variable"), field("message"))
        })
        .collect()
}

/// The problems pydantic reports for exactly these variables (a `refused` case of config.json).
fn recorded_refusal(golden: &Value, pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    let wanted = environment(pairs);
    let case = cases(golden, "refused")
        .iter()
        .find(|case| recorded_environment(case) == wanted)
        .unwrap_or_else(|| panic!("config.json has no refused case for {pairs:?}"));
    recorded_problems(case)
}

/// pydantic's message for a `DirectoryPath` that is `"missing"` or `"a file"`.
fn directory_problem(golden: &Value, what: &str) -> String {
    golden["directory_problems"][what]
        .as_str()
        .unwrap_or_else(|| panic!("config.json has no directory problem for {what}"))
        .to_owned()
}

fn profile(settings: &Settings) -> &'static str {
    match settings.profile {
        Profile::Cpu => "cpu",
        Profile::Nvidia => "nvidia",
        Profile::Amd => "amd",
        Profile::External => "external",
    }
}

fn log_level(settings: &Settings) -> &'static str {
    match settings.log_level {
        LogLevel::Debug => "DEBUG",
        LogLevel::Info => "INFO",
        LogLevel::Warning => "WARNING",
        LogLevel::Error => "ERROR",
        LogLevel::Critical => "CRITICAL",
    }
}

/// A float as the golden writes it: Python's `repr`, which is Rust's `Debug` (`0.95`, `2.0`).
fn float(value: f64) -> Value {
    Value::from(format!("{value:?}"))
}

fn path(path: &Path) -> Value {
    Value::from(text(path))
}

fn optional_path(value: Option<&Path>) -> Value {
    value.map_or(Value::Null, path)
}

/// The settings as `record_config.py` writes them: every field by name, floats as their
/// shortest form, URLs and paths as text, secrets as their value.
fn dump(settings: &Settings) -> Map<String, Value> {
    let fields: [(&str, Value); 35] = [
        ("profile", profile(settings).into()),
        ("host", settings.host.as_str().into()),
        ("port", settings.port.into()),
        ("cors_origins", settings.cors_origins.clone().into()),
        ("ui_dir", optional_path(settings.ui_dir.as_deref())),
        ("log_level", log_level(settings).into()),
        ("llm_provider", settings.llm_provider.as_str().into()),
        ("llm_base_url", settings.llm_base_url.as_str().into()),
        ("llm_model", settings.llm_model.as_str().into()),
        ("llm_api_key", settings.llm_api_key.expose().into()),
        ("llm_temperature", float(settings.llm_temperature)),
        ("stt_backend", settings.stt_backend.as_str().into()),
        ("stt_base_url", settings.stt_base_url.as_str().into()),
        ("stt_model", settings.stt_model.as_str().into()),
        (
            "stt_gpu_base_url",
            settings.stt_gpu_base_url.as_str().into(),
        ),
        (
            "stt_gpu_models_root",
            settings.stt_gpu_models_root.as_str().into(),
        ),
        ("stt_gpu_model", settings.stt_gpu_model.as_str().into()),
        ("tts_base_url", settings.tts_base_url.as_str().into()),
        ("tts_model", settings.tts_model.as_str().into()),
        ("tts_voice", settings.tts_voice.as_str().into()),
        ("tts_speed", float(settings.tts_speed)),
        ("max_turn_s", settings.max_turn_s.into()),
        (
            "speech_models_dir",
            optional_path(settings.speech_models_dir.as_deref()),
        ),
        ("pron_base_url", settings.pron_base_url.as_str().into()),
        ("learner_l1", settings.learner_l1.as_str().into()),
        ("learner_level", settings.learner_level.as_str().into()),
        (
            "learner_explanations",
            settings.learner_explanations.as_str().into(),
        ),
        ("notes_dir", path(&settings.notes_dir)),
        ("database_url", settings.database_url.as_str().into()),
        (
            "secret_key",
            settings.secret_key.as_ref().map(Secret::expose).into(),
        ),
        ("secret_key_file", path(&settings.secret_key_file)),
        ("keyring", settings.keyring.into()),
        ("keep_audio", settings.keep_audio.into()),
        (
            "local_engines_dir",
            optional_path(settings.local_engines_dir.as_deref()),
        ),
        ("log_dir", optional_path(settings.log_dir.as_deref())),
    ];
    fields
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value))
        .collect()
}

/// Every field where `settings` differs from the recorded ones, one per line (empty if none).
fn differences(recorded: &Value, settings: &Settings) -> String {
    let recorded = recorded
        .as_object()
        .expect("recorded settings are an object");
    let actual = dump(settings);
    let mut lines = Vec::new();
    for (name, expected) in recorded {
        match actual.get(name) {
            Some(value) if value == expected => {}
            value => lines.push(format!("  {name}: expected {expected}, got {value:?}")),
        }
    }
    for name in actual.keys().filter(|name| !recorded.contains_key(*name)) {
        lines.push(format!("  {name}: not in config.json"));
    }
    lines.join("\n")
}

fn assert_recorded(what: &str, recorded: &Value, settings: &Settings) {
    let differences = differences(recorded, settings);
    assert!(differences.is_empty(), "{what}:\n{differences}");
}

#[test]
fn defaults_match_docs() {
    let settings = Settings::defaults();

    assert_eq!(settings.port, 8080);
    assert_eq!(settings.llm_base_url.as_str(), "http://llm:8080/v1");
    assert_eq!(settings.learner_level, CefrLevel::B1);
    assert_eq!(settings.llm_api_key.expose(), "");
    assert_eq!(settings.llm_provider, ProviderKind::OpenaiCompatible);
    assert_eq!(settings.database_url, "sqlite:////data/voice-tutor.db");
    assert!(settings.secret_key.is_none());
    assert_eq!(settings.secret_key_file, Path::new("/data/secret.key"));
    assert!(settings.keyring);
    assert_eq!(settings.learner_explanations, ExplanationLanguage::Native);
    assert_eq!(settings.pron_base_url.as_str(), "http://pron:8001/");

    // Every field, as the Python `Settings(_env_file=None)` gives it with nothing set.
    let golden = golden();
    assert_recorded("defaults()", &golden["defaults"], &settings);
    let empty = Settings::from_sources(&BTreeMap::new(), None)
        .unwrap_or_else(|error| panic!("an empty environment was refused:\n{error}"));
    assert_recorded("an empty environment", &golden["defaults"], &empty);
}

#[test]
fn reads_vt_prefixed_environment() {
    let settings = accepted(&[
        ("VT_LLM_MODEL", "qwen3-14b"),
        ("VT_KEEP_AUDIO", "true"),
        ("VT_LLM_PROVIDER", "ollama_cloud"),
    ]);

    assert_eq!(settings.llm_model, "qwen3-14b");
    assert_eq!(settings.llm_provider, ProviderKind::OllamaCloud);
    assert!(settings.keep_audio);
}

#[test]
fn invalid_values_fail_at_startup() {
    const INVALID: [(&str, &str); 10] = [
        ("VT_LEARNER_LEVEL", "D1"),
        ("VT_PROFILE", "tpu"),
        ("VT_TTS_SPEED", "3"),
        ("VT_LLM_BASE_URL", "not a url"),
        ("VT_LLM_PROVIDER", "mistral"),
        ("VT_UI_DIR", "/does/not/exist"),
        ("VT_DATABASE_URL", "postgresql://db/voice"),
        ("VT_STT_BACKEND", "whisper"),
        ("VT_STT_GPU_MODEL", "ggml-small.bin"), // not a file of a repository
        ("VT_STT_GPU_MODELS_ROOT", "models"),   // a path in the server's container: absolute
    ];
    let golden = golden();

    for (name, value) in INVALID {
        let found = problems(&[(name, value)]);

        assert_eq!(variables(&found), [name], "{name}={value:?}");
        assert_eq!(
            found,
            recorded_refusal(&golden, &[(name, value)]),
            "{name}={value:?}"
        );
    }
}

#[test]
fn empty_values_mean_default() {
    let settings = accepted(&[("VT_UI_DIR", ""), ("VT_PORT", "")]);

    assert!(settings.ui_dir.is_none());
    assert_eq!(settings.port, 8080);
}

#[test]
fn speech_limits_are_enforced() {
    const OUT_OF_RANGE: [(&str, &str); 3] = [
        ("VT_MAX_TURN_S", "20"),
        ("VT_MAX_TURN_S", "301"),
        ("VT_TTS_SPEED", "1.5"),
    ];
    let golden = golden();

    for (name, value) in OUT_OF_RANGE {
        let found = problems(&[(name, value)]);

        assert_eq!(variables(&found), [name], "{name}={value:?}");
        assert_eq!(
            found,
            recorded_refusal(&golden, &[(name, value)]),
            "{name}={value:?}"
        );
    }
}

#[test]
fn speech_models_dir_and_turn_length() {
    assert!(Settings::defaults().speech_models_dir.is_none());
    assert_eq!(Settings::defaults().max_turn_s, 120);

    let settings = accepted(&[("VT_SPEECH_MODELS_DIR", "data/models")]);

    assert_eq!(
        settings.speech_models_dir,
        Some(PathBuf::from("data/models"))
    );
}

#[test]
fn the_gpu_engine_defaults() {
    let settings = Settings::defaults();

    assert_eq!(settings.stt_backend, SttEngine::Openai);
    assert_eq!(settings.stt_gpu_base_url.as_str(), "http://stt-gpu:8080/v1");
    assert_eq!(settings.stt_gpu_models_root, "/models");
    assert_eq!(settings.stt_gpu_model, DEFAULT_GPU_MODEL);
    assert_eq!(
        DEFAULT_GPU_MODEL,
        "ggerganov/whisper.cpp/ggml-small.en-q8_0.bin"
    );

    let settings = accepted(&[
        ("VT_STT_BACKEND", "whispercpp"),
        ("VT_STT_GPU_MODEL", "ggerganov/whisper.cpp/ggml-base.en.bin"),
    ]);

    assert_eq!(
        (settings.stt_backend, settings.stt_gpu_model.as_str()),
        (
            SttEngine::Whispercpp,
            "ggerganov/whisper.cpp/ggml-base.en.bin"
        ),
    );
}

/// `VT_LOCAL_ENGINES_DIR` switches local mode on (the all-in-one app, which also passes
/// `VT_LOG_DIR`); unset or empty, the api is wired as in Docker.
#[test]
fn local_mode_settings() {
    let docker = Settings::defaults();
    assert!(!docker.local());
    assert_eq!((docker.local_engines_dir, docker.log_dir), (None, None));

    assert!(!accepted(&[("VT_LOCAL_ENGINES_DIR", "")]).local());

    let folder = TempDir::new().expect("a temporary folder");
    // The log folder need not exist yet: the api creates it.
    let logs = folder.path().join("logs");
    let local = accepted(&[
        ("VT_LOCAL_ENGINES_DIR", text(folder.path())),
        ("VT_LOG_DIR", text(&logs)),
    ]);
    assert!(local.local());
    assert_eq!(local.local_engines_dir.as_deref(), Some(folder.path()));
    assert_eq!(local.log_dir.as_deref(), Some(logs.as_path()));

    // The engines ship inside the installer: a folder that is not there is a broken install.
    let missing = folder.path().join("missing");
    assert_eq!(
        problems(&[("VT_LOCAL_ENGINES_DIR", text(&missing))]),
        [(
            "VT_LOCAL_ENGINES_DIR".to_owned(),
            directory_problem(&golden(), "missing")
        )],
    );
}

/// The app's folders are under the user's (`C:\Users\José Pérez\AppData\…`).
#[test]
fn local_mode_paths_may_hold_spaces_and_accents() {
    let folder = TempDir::new().expect("a temporary folder");
    let engines = folder
        .path()
        .join("José Pérez")
        .join("Program Files")
        .join("voice-tutor")
        .join("engines");
    fs::create_dir_all(&engines).expect("the engines folder is created");
    let logs = folder
        .path()
        .join("José Pérez")
        .join("App Data")
        .join("logs");

    let settings = accepted(&[
        ("VT_LOCAL_ENGINES_DIR", text(&engines)),
        ("VT_LOG_DIR", text(&logs)),
    ]);

    assert_eq!(
        (settings.local_engines_dir, settings.log_dir),
        (Some(engines), Some(logs))
    );
}

#[test]
fn the_engines_dir_must_be_a_folder() {
    let folder = TempDir::new().expect("a temporary folder");
    let not_a_folder = folder.path().join("engines");
    fs::write(&not_a_folder, "").expect("the file is written");

    assert_eq!(
        problems(&[("VT_LOCAL_ENGINES_DIR", text(&not_a_folder))]),
        [(
            "VT_LOCAL_ENGINES_DIR".to_owned(),
            directory_problem(&golden(), "a file")
        )],
    );
}

#[test]
fn an_empty_log_dir_means_none() {
    assert!(accepted(&[("VT_LOG_DIR", "")]).log_dir.is_none());
}

/// The variables a dotenv file sets, as `just` (`set dotenv-load`) reads it: `NAME=value` lines;
/// blank lines and `#` comments set nothing.
fn assigned(dotenv: &str) -> BTreeMap<String, String> {
    dotenv
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let (name, value) = line.split_once('=').unwrap_or((line, ""));
            (name.trim().to_owned(), value.trim().to_owned())
        })
        .collect()
}

fn env_example() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.env.example")
}

/// `cp .env.example .env` must not change behaviour by itself. `just` loads `.env`, and an empty
/// `TZ` is not "unset": the C library reads it as UTC, so `just dev-api` would date the learning
/// folder's notes and "today" in UTC instead of the computer's own zone. The example shows the
/// variable commented out.
#[test]
fn the_example_env_leaves_the_time_zone_to_the_system() {
    let example = fs::read_to_string(env_example()).expect(".env.example is readable");

    assert!(!assigned(&example).contains_key("TZ"));
    assert!(example.lines().any(|line| line == "# TZ=Europe/Madrid"));
}

// ---------------------------------------------------------------- beyond test_config.py

/// The example lists the defaults, next to variables that are not the api's (`VT_LLM_HF_REPO`,
/// `VT_PRON_LOG_LEVEL`): copied to `.env`, it changes nothing.
#[test]
fn the_example_env_gives_the_defaults() {
    let settings = Settings::from_sources(&BTreeMap::new(), Some(&env_example()))
        .unwrap_or_else(|error| panic!(".env.example was refused:\n{error}"));

    assert_recorded(".env.example", &golden()["defaults"], &settings);
}

/// A tuple is a "complex" field for pydantic-settings: its variable is JSON.
#[test]
fn cors_origins_parse_from_a_json_list() {
    assert_eq!(
        DEFAULT_CORS_ORIGINS,
        [
            "tauri://localhost",
            "http://tauri.localhost",
            "http://localhost:1420"
        ]
    );
    assert_eq!(Settings::defaults().cors_origins, DEFAULT_CORS_ORIGINS);

    assert_eq!(
        accepted(&[("VT_CORS_ORIGINS", r#"["a","b"]"#)]).cors_origins,
        ["a", "b"]
    );
    assert_eq!(
        accepted(&[("VT_CORS_ORIGINS", "[]")]).cors_origins,
        Vec::<String>::new()
    );

    // Not JSON: pydantic-settings stops at startup with a `SettingsError` naming the field
    // (error parsing value for field "cors_origins"), which has no pydantic message. The api's
    // message is the maintainer's ruling.
    for not_json in ["tauri://localhost,http://localhost:1420", r#"["a",]"#, "["] {
        assert_eq!(
            problems(&[("VT_CORS_ORIGINS", not_json)]),
            owned(&[("VT_CORS_ORIGINS", "Input should be a JSON list of strings")]),
            "{not_json}"
        );
    }
    // JSON, but not a list of strings.
    let not_a_list = r#""http://a.example""#;
    assert_eq!(
        problems(&[("VT_CORS_ORIGINS", not_a_list)]),
        recorded_refusal(&golden(), &[("VT_CORS_ORIGINS", not_a_list)]),
    );
    assert_eq!(
        variables(&problems(&[("VT_CORS_ORIGINS", "[1]")])),
        ["VT_CORS_ORIGINS"]
    );
}

#[test]
fn booleans_accept_pydantic_spellings() {
    for (spelling, value) in [
        ("true", true),
        ("false", false),
        ("1", true),
        ("0", false),
        ("yes", true),
        ("no", false),
        ("on", true),
        ("off", false),
        ("TRUE", true),
        ("No", false),
        ("oN", true),
        ("OFF", false),
    ] {
        let settings = accepted(&[("VT_KEYRING", spelling), ("VT_KEEP_AUDIO", spelling)]);

        assert_eq!(
            (settings.keyring, settings.keep_audio),
            (value, value),
            "{spelling}"
        );
    }
    assert_eq!(
        problems(&[("VT_KEEP_AUDIO", "enabled")]),
        owned(&[("VT_KEEP_AUDIO", NOT_A_BOOLEAN)])
    );

    // Every spelling recorded from pydantic, the refused ones included.
    let golden = golden();
    let mut failures = Vec::new();
    for case in cases(&golden, "booleans") {
        let spelling = case["spelling"].as_str().expect("a spelling");
        let outcome = read(&[("VT_KEYRING", spelling), ("VT_KEEP_AUDIO", spelling)]);
        match (outcome, case["value"].as_bool()) {
            (Ok(settings), Some(value)) => {
                if (settings.keyring, settings.keep_audio) != (value, value) {
                    failures.push(format!(
                        "{spelling:?}: expected {value}, got keyring {} and keep_audio {}",
                        settings.keyring, settings.keep_audio
                    ));
                }
            }
            (Err(error), None) => {
                if problems_of(&error) != recorded_problems(case) {
                    failures.push(format!("{spelling:?}: other problems:\n{error}"));
                }
            }
            (Ok(_), None) => failures.push(format!("{spelling:?}: accepted, pydantic refuses it")),
            (Err(error), Some(_)) => failures.push(format!("{spelling:?}: refused:\n{error}")),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn a_dotenv_file_is_read_and_the_environment_wins() {
    let folder = TempDir::new().expect("a temporary folder");
    let dotenv = folder.path().join(".env");
    fs::write(
        &dotenv,
        "VT_PORT=9000\nVT_LLM_MODEL=from-the-file\nVT_TTS_VOICE=bf_emma\n\
         HOST=0.0.0.0\nLLM_API_KEY=not-prefixed\n",
    )
    .expect("the .env file is written");
    let environment = environment(&[("VT_PORT", "9001"), ("VT_TTS_VOICE", "")]);

    let settings = Settings::from_sources(&environment, Some(&dotenv))
        .unwrap_or_else(|error| panic!("refused:\n{error}"));

    assert_eq!(settings.port, 9001, "set in both: the environment wins");
    assert_eq!(settings.llm_model, "from-the-file", "set in the file only");
    assert_eq!(
        settings.tts_voice, "bf_emma",
        "empty in the environment: the file's"
    );
    assert_eq!(settings.host, "127.0.0.1", "HOST has no VT_ prefix");
    assert_eq!(
        settings.llm_api_key.expose(),
        "",
        "LLM_API_KEY has no VT_ prefix"
    );

    // No file there: the environment alone.
    let settings = Settings::from_sources(&environment, Some(&folder.path().join("missing.env")))
        .unwrap_or_else(|error| panic!("refused without a file:\n{error}"));

    assert_eq!(
        (
            settings.port,
            settings.llm_model.as_str(),
            settings.tts_voice.as_str()
        ),
        (9001, "gemma-3-4b-it-q4", "af_heart")
    );
}

/// The `.env` files of config.json, read as python-dotenv reads them: quotes, `export`,
/// comments, Windows line endings, a `$` kept, `${NAME}` from an earlier line.
#[test]
fn dotenv_files_are_read_as_python_dotenv_reads_them() {
    let golden = golden();
    let folder = TempDir::new().expect("a temporary folder");
    let mut failures = Vec::new();

    for (index, case) in cases(&golden, "dotenv").iter().enumerate() {
        let name = case["name"].as_str().expect("a case has a name");
        let dotenv = folder.path().join(format!("{index}.env"));
        fs::write(&dotenv, case["dotenv"].as_str().expect("the file's text"))
            .expect("the .env file is written");

        let outcome = Settings::from_sources(&recorded_environment(case), Some(&dotenv));
        if let Some(failure) = mismatch(case, outcome) {
            failures.push(format!("{name}: {failure}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// How `outcome` differs from a recorded case's `settings` or `problems`, if it does.
fn mismatch(case: &Value, outcome: Result<Settings, ConfigError>) -> Option<String> {
    match (outcome, case.get("settings")) {
        (Ok(settings), Some(recorded)) => {
            let differences = differences(recorded, &settings);
            (!differences.is_empty()).then(|| format!("other settings:\n{differences}"))
        }
        (Err(error), None) => {
            let expected = recorded_problems(case);
            if problems_of(&error) != expected {
                return Some(format!("other problems:\n{error}"));
            }
            let display: Vec<_> = error.to_string().lines().map(str::to_owned).collect();
            (display != lines(&expected)).then(|| format!("other Display:\n{error}"))
        }
        (Ok(_), None) => Some("accepted, pydantic refuses it".to_owned()),
        (Err(error), Some(_)) => Some(format!("refused:\n{error}")),
    }
}

/// Runs every environment of a config.json section without a `.env` file; one line per case
/// that differs from Python.
fn recorded_failures(section: &str) -> Vec<String> {
    let golden = golden();
    let mut failures = Vec::new();

    for case in cases(&golden, section) {
        let name = case["name"].as_str().expect("a case has a name");
        let outcome = Settings::from_sources(&recorded_environment(case), None);
        if let Some(failure) = mismatch(case, outcome) {
            failures.push(format!("{name}: {failure}"));
        }
    }
    failures
}

/// Every accepted environment of config.json gives the settings Python gives, field by field.
#[test]
fn values_are_read_as_pydantic_reads_them() {
    let failures = recorded_failures("accepted");

    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Every refused environment of config.json gives pydantic's problems, in its order, and
/// `ConfigError` shows them one `VT_NAME: message` line each.
#[test]
fn values_are_refused_with_pydantic_messages() {
    let failures = recorded_failures("refused");

    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The spellings at the edge of what pydantic reads, accepted or refused as there:
/// - numbers: spaces around (Unicode ones too), signs, `_` between digits (and, in a float, next
///   to `.`, `e` or a sign, but never doubled or at an end), a fraction of zeros in an integer,
///   integers past `i64`, `inf` and `nan` in any case, digits that are not ASCII;
/// - URLs: at most 2083 bytes as given (not characters, not once encoded), then the url crate's
///   normalization and its error messages;
/// - patterns and literals, which trim nothing;
/// - paths, written as Python's `Path` writes them;
/// - the origins: JSON `null` is the default, and each item that is not a string is a problem.
#[test]
fn edge_values_match_pydantic() {
    let failures = recorded_failures("edges");

    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A folder at the `.env` path is no file: pydantic-settings skips it, as a missing one.
#[test]
fn a_dotenv_path_that_is_a_folder_is_skipped() {
    let folder = TempDir::new().expect("a temporary folder");
    let environment = environment(&[("VT_PORT", "9001")]);

    let settings = Settings::from_sources(&environment, Some(folder.path()))
        .unwrap_or_else(|error| panic!("refused:\n{error}"));

    let mut expected = golden()["defaults"].clone();
    expected["port"] = Value::from(9001);
    assert_recorded("a folder as .env", &expected, &settings);
}

/// Python stops with a `UnicodeDecodeError`; the api reports one problem named by the file's path
/// (as ruled).
#[test]
fn a_dotenv_file_that_is_not_utf8_is_reported_by_its_path() {
    let folder = TempDir::new().expect("a temporary folder");
    let dotenv = folder.path().join(".env");
    fs::write(&dotenv, b"VT_PORT=9000\nVT_LLM_MODEL=caf\xe9\n").expect("the .env file is written");

    let error = Settings::from_sources(&BTreeMap::new(), Some(&dotenv))
        .expect_err("a .env file that is not UTF-8 is refused");

    assert_eq!(variables(&problems_of(&error)), [text(&dotenv)]);
}

/// `DirectoryPath` keeps the path as Python's `Path` writes it: without `.` parts or a trailing
/// separator.
#[test]
fn folders_are_written_as_python_writes_them() {
    let folder = TempDir::new().expect("a temporary folder");
    let written = |given: &str| {
        let settings = accepted(&[("VT_UI_DIR", given), ("VT_LOCAL_ENGINES_DIR", given)]);
        let ui_dir = settings.ui_dir.expect("a UI folder");
        let engines = settings.local_engines_dir.expect("an engines folder");
        (text(&ui_dir).to_owned(), text(&engines).to_owned())
    };
    let plain = text(folder.path()).to_owned();

    for given in [
        format!("{plain}/"),
        format!("{plain}/."),
        format!("{plain}/./"),
        format!("{plain}//"),
    ] {
        assert_eq!(written(&given), (plain.clone(), plain.clone()), "{given}");
    }
}

#[test]
fn every_problem_is_reported_with_its_variable() {
    let golden = golden();
    let bad = [("VT_PORT", "0"), ("VT_LEARNER_LEVEL", "D1")];
    let expected = owned(&[
        ("VT_PORT", "Input should be greater than or equal to 1"),
        (
            "VT_LEARNER_LEVEL",
            "Input should be 'A1', 'A2', 'B1', 'B2', 'C1' or 'C2'",
        ),
    ]);
    assert_eq!(recorded_refusal(&golden, &bad), expected, "config.json");

    let error = read(&bad).expect_err("two bad variables are refused");

    assert_eq!(problems_of(&error), expected);
    assert_eq!(
        error.to_string().lines().collect::<Vec<_>>(),
        [
            "VT_PORT: Input should be greater than or equal to 1",
            "VT_LEARNER_LEVEL: Input should be 'A1', 'A2', 'B1', 'B2', 'C1' or 'C2'",
        ]
    );
    let _: &dyn std::error::Error = &error;

    // In the fields' order, as pydantic reports them, not the variables' (alphabetical) one.
    let three = [
        ("VT_TTS_SPEED", "3"),
        ("VT_PROFILE", "tpu"),
        ("VT_KEEP_AUDIO", "maybe"),
    ];
    let found = problems(&three);
    assert_eq!(
        variables(&found),
        ["VT_PROFILE", "VT_TTS_SPEED", "VT_KEEP_AUDIO"]
    );
    assert_eq!(found, recorded_refusal(&golden, &three));
}

/// The desktop app removes inherited `VT_*` variables "in any letter case, since the api reads
/// them that way" (docs/configuration.md): pydantic-settings matches names case-insensitively.
#[test]
fn variable_names_ignore_case() {
    let settings = accepted(&[("vt_port", "9000"), ("Vt_Llm_Model", "lower-case")]);

    assert_eq!(settings.port, 9000);
    assert_eq!(settings.llm_model, "lower-case");
    // A problem names the variable in capitals.
    assert_eq!(variables(&problems(&[("vt_port", "abc")])), ["VT_PORT"]);
}

#[test]
fn the_ui_dir_must_be_an_existing_folder() {
    let folder = TempDir::new().expect("a temporary folder");

    let settings = accepted(&[("VT_UI_DIR", text(folder.path()))]);
    assert_eq!(settings.ui_dir.as_deref(), Some(folder.path()));

    let a_file = folder.path().join("index.html");
    fs::write(&a_file, "").expect("the file is written");
    assert_eq!(
        problems(&[("VT_UI_DIR", text(&a_file))]),
        [(
            "VT_UI_DIR".to_owned(),
            directory_problem(&golden(), "a file")
        )],
    );
}

#[test]
fn secrets_never_show_in_debug() {
    const API_KEY: &str = "sk-live-4f9a1c7e2b8d";
    const MASTER_KEY: &str = "q7Lm2Xv9Rt4Kp8Wz3Nb6Hc1Yd5Fg0Js7Ae2Ui4Oo9Pk=";
    let settings = accepted(&[("VT_LLM_API_KEY", API_KEY), ("VT_SECRET_KEY", MASTER_KEY)]);
    assert_eq!(settings.llm_api_key.expose(), API_KEY);
    assert_eq!(
        settings.secret_key.as_ref().map(Secret::expose),
        Some(MASTER_KEY)
    );

    for debug in [format!("{settings:?}"), format!("{settings:#?}")] {
        // The messages leave the output out: it would print the secret if one leaked.
        assert!(!debug.contains(API_KEY), "Debug shows VT_LLM_API_KEY");
        assert!(
            !debug.contains("4f9a1c7e2b8d"),
            "Debug shows part of VT_LLM_API_KEY"
        );
        assert!(!debug.contains(MASTER_KEY), "Debug shows VT_SECRET_KEY");
        assert!(
            !debug.contains("Ui4Oo9Pk"),
            "Debug shows part of VT_SECRET_KEY"
        );
        assert!(
            debug.contains("**********"),
            "Debug shows the secrets redacted"
        );
    }
}

#[test]
fn a_secret_shows_only_stars() {
    let secret = Secret::new("sk-live-123".to_owned());

    assert_eq!(format!("{secret:?}"), r#"Secret("**********")"#);
    assert_eq!(format!("{secret:#?}"), r#"Secret("**********")"#);
    assert_eq!(secret.expose(), "sk-live-123");
    assert!(!secret.is_empty());
    assert!(Secret::new(String::new()).is_empty());
    assert_eq!(
        format!("{:?}", Secret::new(String::new())),
        r#"Secret("**********")"#
    );
    assert_eq!(secret.clone(), secret);
    assert_ne!(secret, Secret::new("sk-live-456".to_owned()));
}

/// Paths are spelled as `PurePosixPath` spells them, pinned from Python 3.14.10's `Settings`
/// (`str(Settings().notes_dir)`): `.` parts and a trailing or repeated `/` dropped, a leading
/// `//` (exactly two) and `..` kept.
#[cfg(unix)]
#[test]
fn paths_are_spelled_as_pure_posix_path_spells_them() {
    for (given, expected) in [
        ("///x", "/x"),
        ("//", "//"),
        ("/", "/"),
        (".", "."),
        ("./", "."),
        ("a/./b/", "a/b"),
        ("~", "~"),
        ("//a//b/", "//a/b"),
        ("/a/../b", "/a/../b"),
    ] {
        let settings = Settings::from_sources(&environment(&[("VT_NOTES_DIR", given)]), None)
            .unwrap_or_else(|error| panic!("{given}: {error}"));

        assert_eq!(text(&settings.notes_dir), expected, "{given}");
    }
}
