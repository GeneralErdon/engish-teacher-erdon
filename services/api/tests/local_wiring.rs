//! Local mode's wiring: `vt_api::container::build_container_with` with `VT_LOCAL_ENGINES_DIR` set,
//! through its seams for tests (`Overrides`' launcher, probe, system and files), as Python's
//! `build_container(launcher=, probe=)` was tested.
//!
//! The tests translate `tests/unit/test_local_wiring.py`'s sections `build_container` (670-1017)
//! and `audit` (1018-1407), and keep their names without the `test_` prefix; a parametrised test
//! is one test per case. The fake launcher (`wiring_support`) "runs" `llama-server` as an HTTP
//! server of this process on the port of its argv, with the key of its environment, answering as
//! the pinned router (b12556) does. Nothing runs a real engine here. Docker's servers
//! (`VT_STT_*`, `VT_TTS_*`, `VT_LLM_*`) point at a port that counts connections: local mode must
//! never call them. A container ends as the server's shutdown ends it (`wiring_support::close`).
//!
//! Not translated:
//! - `test_health_questions_do_not_restart_a_given_up_engine` and
//!   `test_health_questions_answer_while_the_engine_starts`: `engine_requests` has them;
//! - `test_router_traffic_never_goes_through_a_proxy`: Task 12, through the binary;
//! - `test_local_wiring_isolates_the_download_worker` and
//!   `test_docker_wiring_leaves_the_download_worker_as_it_was` (ruling): the worker process is
//!   gone; `local_files_spec_is_the_models_folder_resumed` checks what the models folder is built
//!   with instead;
//! - `test_engines_stop_after_the_notebook`: Task 12's
//!   `the_engines_stop_after_the_conversations_notes` replaces it (ruling: the engines stop beside
//!   the notebook's close, not after it).
//!
//! Added: the start refused without `VT_SPEECH_MODELS_DIR` in `StartError::LocalModelsDir`'s
//! words, and engines that cannot start (`StartError::Engines`); then the audit's: a start that
//! fails after the engines started, an api dropped without its shutdown (its engines killed, its
//! spawner let go), the engines once the api is gone, the router's key in logs and messages, and
//! the warm-up's warnings. Task 12's audit, through `Resources::close()` itself (the shutdown's
//! step) over local mode's models folder fetching from a `FakeHub`: it stops the first run's
//! queue and a local model's download, keeping their partials for the next launch to resume; the
//! engines stop beside the downloads and outside their grace; and a dropped api stops its
//! downloads too.

mod http_support;
mod support;
mod wiring_support;

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::{FutureExt as _, StreamExt as _, future};
use http_support::{FakeHub, HUB_SENT, partial_files};
use serde_json::json;
use tempfile::TempDir;
use vt_api::adapters::model_files::HfModelFiles;
use vt_api::adapters::provider_errors::from_status;
use vt_api::config::Settings;
use vt_api::container::{
    Container, Overrides, StartError, build_container, build_container_with, local_files_spec,
};
use vt_api::domain::engines::{
    EngineBinary, executable, llama_argv, llama_env, router_preset, whisper_argv,
};
use vt_api::domain::llm::{ChatMessage, ProviderError, Role};
use vt_api::domain::speech::{
    DEFAULT_GPU_MODEL, KOKORO_ALIAS, LOCAL_VOICE, LOCAL_VOICE_SPEED_FACTOR,
};
use vt_api::ports::engines::{EngineProcess, LaunchError, ProcessLauncher};
use vt_api::ports::llm::ChatModel;
use vt_api::ports::notebook::SessionNotebook;
use vt_api::ports::speech::ModelFiles;
use vt_api::realtime::session::{Closed, ConversationSession, SendAudio, SendEvent, SessionDeps};
use vt_api::services::engines::{EngineSupervisor, PRESET_FILE, STOP_GRACE_S};
use vt_api::services::notebook_worker::WRITES_GRACE;
use vt_contracts::llm::{
    ENVIRONMENT_PROVIDER_ID, LlmTask, ProviderCreate, ProviderKind, RegisteredProviderView,
    TaskInput, TaskView,
};
use vt_contracts::local::{ChatChoice, EngineName, EngineState, SetupChoice};
use vt_contracts::speech::{ModelState, SpeechKind, SpeechMode, SttEngine, VoicePreview};
use vt_contracts::ws::{
    ClientEvent, ErrorCode, ErrorEvent, InputText, PROTOCOL_VERSION, ServerEvent, SessionEnd,
    SessionStart,
};
use wiring_support::{
    DISK_FREE_MB, FakeLauncher, FakeSystem, HINT, Homeless, LayingOut, MODELS_MAX, NobodyHome,
    RAM_AVAILABLE_MB, RAM_TOTAL_MB, REAL_TIMEOUT, RouterState, ThreadLogs, WhisperState, chat,
    close, data_dir, database_left_open, docker_settings, file_of, holds_within, kokoro, lay_out,
    llama_body, local_settings, local_single_file_repos, medium, models_dir, nobody, notes_under,
    overrides, start, the_one, within,
};

/// A local chat model too big for the GPU. (b12556 itself says only "failed to load": see
/// `memory_hint_for_the_routers_failed_to_load` in `chat_adapters`.)
const TOO_BIG: &str = "model name=gemma-3-4b-it failed to load: ggml_vulkan: Device memory \
                       allocation of size 2617245696 failed.";

/// Where the LLM service logs (Python's logger `vt_api.services.llm`).
const LLM_LOGS: &str = "vt_api::services::llm";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().expect("the test's lock")
}

fn temporary() -> TempDir {
    TempDir::new().expect("a temporary folder")
}

/// The engines of a container built in local mode.
fn engines_of(container: &Container) -> Arc<EngineSupervisor> {
    Arc::clone(
        container
            .engines
            .as_ref()
            .expect("local mode runs the engines"),
    )
}

/// The port of `http://127.0.0.1:<port>`.
fn port_in(base_url: &str) -> u16 {
    base_url
        .rsplit_once(':')
        .and_then(|(_, port)| port.parse().ok())
        .unwrap_or_else(|| panic!("no port in {base_url}"))
}

fn state_of(engines: &EngineSupervisor, engine: EngineName) -> EngineState {
    engines.engine_status(engine).state
}

/// Whether `bytes` holds `part`.
fn holds(bytes: &[u8], part: &[u8]) -> bool {
    bytes.windows(part.len()).any(|window| window == part)
}

/// The path of a model file as whisper-server is given it: relative to the models folder.
fn relative_to(models_dir: &Path, model_id: &str) -> std::path::PathBuf {
    file_of(models_dir, model_id)
        .strip_prefix(models_dir)
        .expect("a file of the models folder")
        .to_owned()
}

/// The whole reply of `model` to one learner's line.
async fn reply(model: &dyn ChatModel) -> Result<String, ProviderError> {
    let said = ChatMessage {
        role: Role::User,
        content: "Hi!".to_owned(),
    };
    let mut chunks = model.stream(vec![said], None);
    let mut text = String::new();
    while let Some(chunk) = chunks.next().await {
        text.push_str(&chunk?);
    }
    Ok(text)
}

// ---------------------------------------------------------------- build_container

/// `VT_LOCAL_ENGINES_DIR` set: the router runs as the plan says (its argv, its key in its
/// environment, its log), the environment's provider is "This computer" on the router, the
/// speech settings are local ones, the voices come from the router, and neither Speaches nor
/// `VT_LLM_*` is ever called. No engine outlives the container.
#[allow(clippy::too_many_lines, reason = "one Python test, step by step")]
async fn local_wiring_builds_without_speaches(own_log_dir: bool) {
    let tmp = temporary();
    let router = Arc::new(RouterState::default());
    let launcher = Arc::new(FakeLauncher::default().with_router(&router));
    let system = Arc::new(FakeSystem::default());
    let data = data_dir(tmp.path());
    let docker = NobodyHome::start().await;
    let settings = Settings {
        log_dir: own_log_dir.then(|| tmp.path().join("api logs")),
        ..local_settings(tmp.path(), &docker.url)
    };
    let log_dir = settings
        .log_dir
        .as_deref()
        .map_or_else(|| data.join("logs"), Path::to_owned);

    let (container, resources) = start(&settings, overrides(&launcher, &system)).await;
    let engines = engines_of(&container);
    within("the router's start", engines.ensure(EngineName::Router))
        .await
        .expect("the router runs");
    let port = port_in(&engines.base_url(EngineName::Router));

    // No recognition model: whisper-server waits.
    let started = the_one(launcher.started(), "launch");
    assert_eq!(started.engine, EngineName::Router);
    let binary = executable(
        &tmp.path().join("engines"),
        EngineBinary::Llama,
        cfg!(windows),
    );
    let preset = data.join("run").join(PRESET_FILE);
    assert_eq!(started.argv, llama_argv(&binary, port, &preset, MODELS_MAX));
    assert!(
        started.env == llama_env(engines.router_key()),
        "the router's environment is its key, and nothing else"
    );
    assert_eq!(started.log_file, log_dir.join("router.log"));
    assert!(preset.is_file(), "{}", preset.display());
    assert_eq!(
        engines
            .status()
            .iter()
            .map(|s| (s.engine, s.state))
            .collect::<Vec<_>>(),
        [
            (EngineName::Router, EngineState::Running),
            (EngineName::Recognition, EngineState::Stopped)
        ]
    );

    // The first-run screen's services: this computer as the probe reports it, on the models
    // folder, with the engines' state.
    assert!(container.setup.is_some(), "no first run in local mode");
    assert!(container.local_models.is_some(), "no local models");
    let system_service = container.system.as_ref().expect("this computer's report");
    let report = within("the report", system_service.report())
        .await
        .expect("the report");
    assert_eq!(
        (
            report.ram_total_mb,
            report.ram_available_mb,
            report.disk_free_mb
        ),
        (RAM_TOTAL_MB, RAM_AVAILABLE_MB, DISK_FREE_MB)
    );
    assert_eq!(report.engines, engines.status());
    assert_eq!(system.disks(), [models_dir(tmp.path())]);

    // The provider the UI shows, at exactly the router's loopback address.
    let llm = container.llm.view().await.expect("the LLM settings");
    let provider = the_one(llm.providers, "provider");
    let router_v1 = format!("http://127.0.0.1:{port}/v1");
    assert_eq!(
        (
            provider.id.as_str(),
            provider.name.as_str(),
            provider.kind,
            provider.base_url.as_str(),
            provider.api_key_set,
            provider.from_environment
        ),
        (
            ENVIRONMENT_PROVIDER_ID,
            "This computer",
            ProviderKind::OpenaiCompatible,
            router_v1.as_str(),
            true,
            true
        )
    );
    assert_eq!(
        llm.tasks[0],
        TaskView {
            task: LlmTask::Conversation,
            provider_id: Some(ENVIRONMENT_PROVIDER_ID.to_owned()),
            model: Some(medium().alias.to_owned()),
            same_as_conversation: false,
        }
    );
    // The installed local chat models, without the voice the router also serves.
    assert_eq!(
        container
            .llm
            .provider_models(ENVIRONMENT_PROVIDER_ID)
            .await
            .expect("the local chat models"),
        [medium().alias]
    );

    let speech = container.speech.view().await.expect("the speech settings");
    assert_eq!(
        (
            speech.stt_engine,
            speech.stt_gpu_model.as_str(),
            speech.tts_model.as_str(),
            speech.tts_voice.as_str()
        ),
        (
            SttEngine::Whispercpp,
            DEFAULT_GPU_MODEL,
            LOCAL_VOICE.model_id.as_str(),
            "af_heart"
        )
    );
    let models = container.speech.models().await.expect("the speech models");
    assert_eq!(models.mode, SpeechMode::Local);
    assert_eq!(
        models
            .engines
            .iter()
            .map(|engine| engine.engine)
            .collect::<Vec<_>>(),
        [SttEngine::Whispercpp]
    );
    let voices = container.speech.voices(&LOCAL_VOICE.model_id).await;
    assert_eq!(
        voices
            .iter()
            .map(|voice| voice.id.as_str())
            .collect::<Vec<_>>(),
        ["af_heart", "bm_george"]
    );
    let preview = VoicePreview {
        model: LOCAL_VOICE.model_id.clone(),
        voice: "af_heart".to_owned(),
        speed: 0.95,
    };
    let wav = within("the preview", container.speech.preview(&preview))
        .await
        .expect("the preview");
    assert!(wav.starts_with(b"RIFF"));

    close(&container, resources).await;
    assert!(!launcher.processes().is_empty());
    assert_eq!(launcher.alive(), 0, "an engine outlived the container");
    assert_eq!(
        docker.connections(),
        0,
        "local mode called Docker's servers"
    );
    let spoken = the_one(router.speech(), "speech request");
    assert_eq!(
        (&spoken["model"], &spoken["voice"], &spoken["stream_format"]),
        (&json!(KOKORO_ALIAS), &json!("af_heart"), &json!("audio"))
    );
    assert_eq!(
        spoken["speed"].as_f64(),
        Some(0.95 * LOCAL_VOICE_SPEED_FACTOR)
    );
    assert_eq!(router.refused(), Vec::<String>::new());
}

#[tokio::test]
async fn local_wiring_builds_without_speaches_logs_in_the_data_folder() {
    local_wiring_builds_without_speaches(false).await;
}

#[tokio::test]
async fn local_wiring_builds_without_speaches_own_log_dir() {
    local_wiring_builds_without_speaches(true).await;
}

/// Tauri always sets `VT_SPEECH_MODELS_DIR`; without it the api stops at once with a message
/// that names it, before any engine starts.
#[tokio::test]
async fn local_wiring_needs_a_models_dir() {
    let tmp = temporary();
    let launcher = Arc::new(FakeLauncher::default());
    let settings = Settings {
        speech_models_dir: None,
        ..local_settings(tmp.path(), &nobody())
    };

    let started = within(
        "the start",
        build_container_with(&settings, overrides(&launcher, &Arc::default())),
    )
    .await;

    let Err(error) = started else {
        panic!("the api started without VT_SPEECH_MODELS_DIR");
    };
    assert!(matches!(error, StartError::LocalModelsDir), "{error:?}");
    assert_eq!(
        error.to_string(),
        "Local mode (VT_LOCAL_ENGINES_DIR) needs VT_SPEECH_MODELS_DIR, the app's models folder."
    );
    assert_eq!(launcher.started().len(), 0, "an engine started");
    assert!(
        !database_left_open(tmp.path()),
        "the database is still open"
    );
}

/// Without `VT_LOCAL_ENGINES_DIR`: no engines, Speaches asked for the speech models, and the
/// environment's provider named as today.
#[tokio::test]
async fn docker_wiring_is_unchanged() {
    let tmp = temporary();
    let speaches = NobodyHome::start().await;
    let settings = docker_settings(tmp.path(), &speaches.url);
    assert!(!settings.local());

    let (container, resources) = within("the api's start", build_container(&settings))
        .await
        .unwrap_or_else(|error| panic!("the api does not start: {error}"));
    let local = (
        container.engines.is_some(),
        container.system.is_some(),
        container.setup.is_some(),
        container.local_models.is_some(),
    );
    let models = within("the speech models", container.speech.models())
        .await
        .expect("the speech models");
    let llm = container.llm.view().await.expect("the LLM settings");
    close(&container, resources).await;

    assert!(speaches.connections() > 0, "Speaches was never asked");
    assert_eq!(local, (false, false, false, false));
    assert_eq!(models.mode, SpeechMode::Services);
    assert_eq!(
        models
            .engines
            .iter()
            .map(|engine| (engine.engine, engine.running))
            .collect::<Vec<_>>(),
        [(SttEngine::Openai, false), (SttEngine::Whispercpp, false)]
    );
    let voices: BTreeSet<&str> = models
        .models
        .iter()
        .filter(|model| model.kind == SpeechKind::Voice)
        .map(|model| model.model_id.as_str())
        .collect();
    assert!(
        voices.contains("speaches-ai/Kokoro-82M-v1.0-ONNX"),
        "{voices:?}"
    );
    assert!(
        !voices.contains(LOCAL_VOICE.model_id.as_str()),
        "{voices:?}"
    );
    assert_eq!(
        llm.providers,
        [RegisteredProviderView {
            id: ENVIRONMENT_PROVIDER_ID.to_owned(),
            name: "OpenAI-compatible (environment)".to_owned(),
            kind: ProviderKind::OpenaiCompatible,
            base_url: nobody().to_string(),
            api_key_set: false,
            api_key_hint: None,
            from_environment: true,
        }]
    );
    assert_eq!(
        llm.tasks[0].model.as_deref(),
        Some(settings.llm_model.as_str())
    );
}

/// In place of the download worker's tests (ruling): local mode's models folder is the app's
/// (`VT_SPEECH_MODELS_DIR`), fetches the whisper.cpp files and the local chat tiers one file at a
/// time (by `DEFAULT_GPU_MODEL`, whatever `VT_STT_GPU_MODEL` says, as Python's `_local`), keeps
/// Kokoro as a whole repository, and resumes a partial download at the next launch.
#[test]
fn local_files_spec_is_the_models_folder_resumed() {
    let tmp = temporary();
    let settings = Settings {
        stt_gpu_model: "acme/whisper-custom/ggml-custom.bin".to_owned(),
        ..local_settings(tmp.path(), &nobody())
    };

    let (folder, repos, resume) = local_files_spec(&settings);

    assert_eq!(folder, models_dir(tmp.path()));
    assert_eq!(repos, local_single_file_repos());
    for repo in [
        "ggerganov/whisper.cpp",
        "ggml-org/gemma-3-1b-it-GGUF",
        "ggml-org/gemma-3-4b-it-GGUF",
        "ggml-org/gemma-3-12b-it-GGUF",
    ] {
        assert!(repos.contains(repo), "{repo} is missing from {repos:?}");
    }
    assert!(!repos.contains("acme/whisper-custom"), "{repos:?}");
    assert!(!repos.contains(LOCAL_VOICE.model_id.as_str()), "{repos:?}");
    assert!(resume, "a partial download is not resumed");
}

/// Review Focus 3: the conversation still starts (the warm-up's failure, if any, is logged, not
/// raised); its reply fails with a `ProviderError` that says what happened and to pick a smaller
/// model; the router itself stays running.
async fn a_too_big_model_shows_the_provider_error(load_refused: bool) {
    let tmp = temporary();
    let router = Arc::new(RouterState::answering_chats(500, llama_body(500, TOO_BIG)));
    if load_refused {
        router.answer_loads(500, llama_body(500, TOO_BIG));
    }
    let launcher = Arc::new(FakeLauncher::default().with_router(&router));
    let docker = NobodyHome::start().await;
    let settings = local_settings(tmp.path(), &docker.url);

    let (container, resources) = start(&settings, overrides(&launcher, &Arc::default())).await;
    let engines = engines_of(&container);
    let (models, logs) = support::capture(within(
        "the conversation's models",
        container.llm.session_models(),
    ))
    .await;
    let models = models.expect("the conversation's models");
    let failed = within("the reply", reply(models.conversation.as_ref()))
        .await
        .expect_err("a reply from a model that did not load");
    let router_state = state_of(&engines, EngineName::Router);
    close(&container, resources).await;

    assert_eq!(
        docker.connections(),
        0,
        "local mode called Docker's servers"
    );
    // The warm-up asked for the conversation's model. (Its warnings say why when it did not: a
    // router whose port was taken does not start.)
    assert_eq!(
        router.loads(),
        [medium().alias],
        "{:?}",
        logs.warnings_from(LLM_LOGS)
            .into_iter()
            .map(|line| line.text)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        router.chats().first().map(String::as_str),
        Some(medium().alias)
    );
    assert_eq!(router.refused(), Vec::<String>::new());
    assert!(failed.message.contains("memory"), "{}", failed.message);
    assert!(failed.message.ends_with(HINT), "{}", failed.message);
    assert_eq!(router_state, EngineState::Running);
    assert_eq!(
        logs.warnings_from(LLM_LOGS).len(),
        usize::from(load_refused),
        "{:?}",
        logs.warnings_from(LLM_LOGS)
    );
}

#[tokio::test]
async fn a_too_big_model_shows_the_provider_error_load_accepted() {
    a_too_big_model_shows_the_provider_error(false).await;
}

#[tokio::test]
async fn a_too_big_model_shows_the_provider_error_load_refused() {
    a_too_big_model_shows_the_provider_error(true).await;
}

// ---------------------------------------------------------------- audit

/// At start, from the models folder under "José Pérez/voice tutor" (Review Focus 1): the router's
/// preset lists Kokoro (model and `mmproj`) and the installed local chat model, and whisper.cpp
/// starts on the recognition file a conversation would use.
#[tokio::test]
async fn local_wiring_serves_what_the_models_folder_holds() {
    let tmp = temporary();
    let settings = local_settings(tmp.path(), &nobody());
    let models_dir = models_dir(tmp.path());
    for model_id in [
        LOCAL_VOICE.model_id.as_str(),
        medium().model_id,
        DEFAULT_GPU_MODEL,
    ] {
        lay_out(&models_dir, model_id);
    }
    let router = Arc::new(RouterState::default());
    let launcher = Arc::new(FakeLauncher::default().with_router(&router));

    let (container, resources) = start(&settings, overrides(&launcher, &Arc::default())).await;
    let engines = engines_of(&container);
    within("the router's start", engines.ensure(EngineName::Router))
        .await
        .expect("the router runs");
    within(
        "recognition's start",
        engines.ensure(EngineName::Recognition),
    )
    .await
    .expect("recognition runs");
    let recognition_port = port_in(&engines.base_url(EngineName::Recognition));
    let preset = std::fs::read_to_string(data_dir(tmp.path()).join("run").join(PRESET_FILE))
        .expect("the preset");
    close(&container, resources).await;

    assert_eq!(
        preset,
        router_preset(&[kokoro(&models_dir), chat(&models_dir, medium())]).expect("a preset")
    );
    let whisper = the_one(
        launcher.started_of(EngineName::Recognition),
        "recognition launch",
    );
    let binary = executable(
        &tmp.path().join("engines"),
        EngineBinary::Whisper,
        cfg!(windows),
    );
    // Task 9 ruling: whisper-server runs in the models folder, on a path relative to it.
    assert_eq!(whisper.cwd.as_deref(), Some(models_dir.as_path()));
    assert_eq!(
        whisper.argv,
        whisper_argv(
            &binary,
            recognition_port,
            &relative_to(&models_dir, DEFAULT_GPU_MODEL)
        )
    );
}

/// Spec: "The preset is rewritten, and the router restarted, when the set of installed local
/// models changes"; whisper.cpp starts on the recognition model. A model downloaded from Settings
/// → Voice (where both tracks are downloadable in local mode, not only the first-run queue) must
/// reach its engine without restarting the app: else the voice, or recognition, stays
/// unavailable until the next start.
async fn a_download_from_settings_reaches_the_engines(
    key: &str,
    model_id: &str,
    engine: EngineName,
) {
    let tmp = temporary();
    let settings = local_settings(tmp.path(), &nobody());
    let models_dir = models_dir(tmp.path());
    let router = Arc::new(RouterState::default());
    let launcher = Arc::new(FakeLauncher::default().with_router(&router));
    let overrides = Overrides {
        files: Some(Arc::new(LayingOut::new(&models_dir))),
        ..overrides(&launcher, &Arc::default())
    };
    let preset = data_dir(tmp.path()).join("run").join(PRESET_FILE);
    let whisper = relative_to(&models_dir, DEFAULT_GPU_MODEL);
    let served = || match engine {
        EngineName::Router => {
            let restarted = launcher.started_of(EngineName::Router).len() > 1;
            restarted
                && std::fs::read_to_string(&preset)
                    .is_ok_and(|text| text.contains(&format!("[{KOKORO_ALIAS}]")))
        }
        EngineName::Recognition => {
            launcher
                .started_of(EngineName::Recognition)
                .iter()
                .any(|started| {
                    started
                        .argv
                        .iter()
                        .any(|argument| argument == whisper.as_os_str())
                        && started.cwd.as_deref() == Some(models_dir.as_path())
                })
        }
    };

    let (container, resources) = start(&settings, overrides).await;
    let engines = engines_of(&container);
    within("the router's start", engines.ensure(EngineName::Router))
        .await
        .expect("the router runs");
    assert!(!served(), "nothing is installed at start");

    within("the download", container.speech.download(key, true))
        .await
        .expect("the download starts");
    within("the model installed", async {
        loop {
            let models = container.speech.models().await.expect("the speech models");
            let row = models
                .models
                .iter()
                .find(|model| model.model_id == model_id)
                .expect("the model's row");
            if row.state == ModelState::Installed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let reached = holds_within(Duration::from_secs(3), served).await;
    let state = state_of(&engines, engine);
    let started: Vec<(EngineName, OsString)> = launcher
        .started()
        .iter()
        .map(|started| {
            (
                started.engine,
                started.argv.last().cloned().unwrap_or_default(),
            )
        })
        .collect();
    close(&container, resources).await;

    assert!(reached, "launched: {started:?}");
    assert_eq!(state, EngineState::Running);
}

#[tokio::test]
async fn a_download_from_settings_reaches_the_engines_the_voice() {
    a_download_from_settings_reaches_the_engines(
        &LOCAL_VOICE.key,
        &LOCAL_VOICE.model_id,
        EngineName::Router,
    )
    .await;
}

#[tokio::test]
async fn a_download_from_settings_reaches_the_engines_recognition() {
    a_download_from_settings_reaches_the_engines(
        "whispercpp-small-en-q8",
        DEFAULT_GPU_MODEL,
        EngineName::Recognition,
    )
    .await;
}

/// Words for a Docker setup, wrong in the all-in-one app.
fn off_topic(message: &str) -> Vec<&'static str> {
    ["Speaches", "GPU", "VT_", "just "]
        .into_iter()
        .filter(|word| message.contains(word))
        .collect()
}

/// A conversation over the container's services, as the conversation's socket opens one; what it
/// sends goes to `events`.
fn conversation(
    container: &Container,
    events: &Arc<Mutex<Vec<ServerEvent>>>,
) -> Arc<ConversationSession> {
    let events = Arc::clone(events);
    let send: SendEvent = Arc::new(move |event: ServerEvent| {
        lock(&events).push(event);
        future::ready(Ok::<(), Closed>(())).boxed()
    });
    let send_audio: SendAudio = Arc::new(|_| future::ready(Ok::<(), Closed>(())).boxed());
    let begun = std::time::Instant::now();
    ConversationSession::new(SessionDeps {
        send,
        send_audio,
        llm: Arc::clone(&container.llm),
        learner: Arc::clone(&container.learner),
        speech: Arc::clone(&container.speech),
        notebook: Arc::clone(&container.notebook) as Arc<dyn SessionNotebook>,
        clock: Arc::new(move || begun.elapsed().as_secs_f64()),
        now: Arc::new(|| chrono::Local::now().fixed_offset()),
    })
}

/// Review Focus 3 through the realtime session, with b12556's own words for a model that died
/// while it loaded: the conversation starts on "This computer" (its model asked to load), the
/// reply shows the router's error with the hint, nothing speaks of Speaches or a GPU, the note is
/// written when it ends, and the router stays running.
#[tokio::test]
async fn a_too_big_model_in_a_conversation() {
    let tmp = temporary();
    let died = format!("model name={} failed to load", medium().alias);
    let router = Arc::new(RouterState::answering_chats(500, llama_body(500, &died)));
    let launcher = Arc::new(FakeLauncher::default().with_router(&router));
    let docker = NobodyHome::start().await;
    let settings = local_settings(tmp.path(), &docker.url);
    let events: Arc<Mutex<Vec<ServerEvent>>> = Arc::default();
    let reply_failed = || {
        lock(&events).iter().any(|event| {
            matches!(event, ServerEvent::ErrorEvent(error) if error.code == ErrorCode::LlmFailed)
        })
    };

    let (container, resources) = start(&settings, overrides(&launcher, &Arc::default())).await;
    let engines = engines_of(&container);
    let session = conversation(&container, &events);
    let begin = ClientEvent::SessionStart(SessionStart {
        v: PROTOCOL_VERSION,
        topic: None,
        speak: false,
    });
    assert!(
        within("the conversation's start", session.handle(begin))
            .await
            .expect("the conversation starts")
    );
    let typed = ClientEvent::InputText(InputText {
        v: PROTOCOL_VERSION,
        text: "Yesterday I goed to the park.".to_owned(),
    });
    assert!(
        within("the turn", session.handle(typed))
            .await
            .expect("the turn")
    );
    assert!(
        holds_within(REAL_TIMEOUT, reply_failed).await,
        "the reply never failed"
    );
    let end = ClientEvent::SessionEnd(SessionEnd {
        v: PROTOCOL_VERSION,
    });
    assert!(
        !within("the conversation's end", session.handle(end))
            .await
            .expect("the conversation ends")
    );
    let router_state = state_of(&engines, EngineName::Router);
    close(&container, resources).await;
    let notes = notes_under(&tmp.path().join("notes"));

    assert_eq!(
        docker.connections(),
        0,
        "local mode called Docker's servers"
    );
    let events = std::mem::take(&mut *lock(&events));
    let ready = the_one(
        events
            .iter()
            .filter_map(|event| match event {
                ServerEvent::SessionReady(ready) => Some(ready),
                _ => None,
            })
            .collect(),
        "session.ready",
    );
    assert_eq!(
        (ready.provider.as_str(), ready.model.as_str()),
        ("This computer", medium().alias)
    );
    let errors: Vec<&ErrorEvent> = events
        .iter()
        .filter_map(|event| match event {
            ServerEvent::ErrorEvent(error) => Some(error),
            _ => None,
        })
        .collect();
    let failed = the_one(
        errors
            .iter()
            .filter(|error| error.code == ErrorCode::LlmFailed)
            .collect(),
        "llm_failed",
    );
    assert!(
        failed.message.contains("failed to load"),
        "{}",
        failed.message
    );
    assert!(failed.message.ends_with(HINT), "{}", failed.message);
    for error in &errors {
        assert_eq!(
            off_topic(&error.message),
            Vec::<&str>::new(),
            "{}",
            error.message
        );
    }
    assert_eq!(router.loads(), [medium().alias]);
    assert_eq!(router_state, EngineState::Running);
    assert!(!notes.is_empty(), "the conversation's note was not written");
}

/// A saved provider on this computer too (LM Studio): the conversation on it sends its own key,
/// never the router's, and no local model is loaded for it.
#[tokio::test]
async fn the_router_key_goes_to_the_router_only() {
    let tmp = temporary();
    let router = Arc::new(RouterState::default());
    let launcher = Arc::new(FakeLauncher::default().with_router(&router));
    let lm_studio = NobodyHome::start().await;
    let settings = local_settings(tmp.path(), &nobody());

    let (container, resources) = start(&settings, overrides(&launcher, &Arc::default())).await;
    let engines = engines_of(&container);
    within("the router's start", engines.ensure(EngineName::Router))
        .await
        .expect("the router runs");
    let studio = ProviderCreate {
        name: "LM Studio".to_owned(),
        kind: ProviderKind::OpenaiCompatible,
        base_url: lm_studio.url.to_string(),
        api_key: None,
    };
    let view = container
        .llm
        .add_provider(&studio)
        .await
        .expect("LM Studio saved");
    let studio_id = the_one(
        view.providers
            .into_iter()
            .filter(|provider| provider.name == "LM Studio")
            .map(|provider| provider.id)
            .collect(),
        "LM Studio",
    );
    let on_studio = TaskInput {
        provider_id: Some(studio_id),
        model: Some("qwen3-4b".to_owned()),
        same_as_conversation: false,
    };
    container
        .llm
        .assign_task(LlmTask::Conversation, &on_studio)
        .await
        .expect("the conversation on LM Studio");
    let models = container
        .llm
        .session_models()
        .await
        .expect("the conversation's models");
    within("the reply", reply(models.conversation.as_ref()))
        .await
        .expect_err("LM Studio hangs up");
    close(&container, resources).await;

    assert!(lm_studio.connections() > 0, "LM Studio was never asked");
    assert!(lm_studio.received_holds(b"/v1/chat/completions"));
    assert!(
        !lm_studio.received_holds(engines.router_key().as_bytes()),
        "the router's key reached LM Studio"
    );
    assert_eq!(
        (router.loads(), router.chats()),
        (Vec::<String>::new(), Vec::<String>::new())
    );
}

// ---------------------------------------------------------------- Task 9 ruling: ASCII for whisper

/// The official whisper-server.exe reads its arguments in the ANSI code page: a model path under
/// "José Pérez" reached it as "Jos? P?rez", and it exited (0xC0000409, Windows CI). So it runs in
/// the models folder and is only ever given paths relative to it, which are Hugging Face cache
/// names (ASCII): on start (`-m`) and on `/load`, which a conversation's start asks for. Its
/// transcriptions then work as before.
#[tokio::test]
async fn recognition_gets_ascii_paths_from_the_models_folder() {
    let tmp = temporary();
    let settings = local_settings(tmp.path(), &nobody());
    let models_dir = models_dir(tmp.path());
    for model_id in [LOCAL_VOICE.model_id.as_str(), DEFAULT_GPU_MODEL] {
        lay_out(&models_dir, model_id);
    }
    let router = Arc::new(RouterState::default());
    let whisper = Arc::new(WhisperState::default());
    let launcher = Arc::new(
        FakeLauncher::default()
            .with_router(&router)
            .with_whisper(&whisper),
    );
    let relative = relative_to(&models_dir, DEFAULT_GPU_MODEL);

    let (container, resources) = start(&settings, overrides(&launcher, &Arc::default())).await;
    let engines = engines_of(&container);
    within(
        "recognition's start",
        engines.ensure(EngineName::Recognition),
    )
    .await
    .expect("recognition runs");
    let session = within("the conversation's speech", container.speech.for_session())
        .await
        .expect("the conversation's speech");
    let text = within(
        "the transcription",
        container
            .speech
            .transcribe(b"RIFF....WAVE".to_vec(), 1.0, &session.recognition),
    )
    .await
    .expect("a transcription");
    close(&container, resources).await;

    let started = the_one(
        launcher.started_of(EngineName::Recognition),
        "recognition launch",
    );
    assert_eq!(started.cwd.as_deref(), Some(models_dir.as_path()));
    assert!(
        started
            .argv
            .iter()
            .any(|argument| argument == relative.as_os_str()),
        "{:?}",
        started.argv
    );
    let not_ascii: Vec<&OsString> = started.argv[1..]
        .iter()
        .filter(|argument| !argument.to_str().is_some_and(str::is_ascii))
        .collect();
    assert_eq!(not_ascii, Vec::<&OsString>::new());
    let load = the_one(whisper.loads(), "load");
    let posix = relative.to_str().expect("an ASCII path").replace('\\', "/");
    assert!(
        holds(&load, format!("./{posix}").as_bytes()),
        "{}",
        String::from_utf8_lossy(&load)
    );
    // Nor the absolute path.
    assert!(
        !holds(&load, "José".as_bytes()),
        "{}",
        String::from_utf8_lossy(&load)
    );
    assert_eq!(
        (text.as_str(), whisper.transcriptions()),
        ("Hello there.", 1)
    );
}

// ---------------------------------------------------------------- the start refused

/// The engines cannot start (here the router's preset cannot be written: `run/` is a file): the
/// api does not start, with the supervisor's reason, before any engine is launched; the
/// database is closed again.
#[tokio::test]
async fn engines_that_cannot_start_stop_the_start() {
    let tmp = temporary();
    let launcher = Arc::new(FakeLauncher::default());
    let settings = local_settings(tmp.path(), &nobody());
    let run = data_dir(tmp.path()).join("run");
    std::fs::write(&run, "not a folder").expect("a file in run/'s place");

    let started = within(
        "the start",
        build_container_with(&settings, overrides(&launcher, &Arc::default())),
    )
    .await;

    let Err(error) = started else {
        panic!("the api started though the router's preset cannot be written");
    };
    let StartError::Engines(message) = &error else {
        panic!("not an engines error: {error:?}");
    };
    let written = format!("{} could not be written (", run.join(PRESET_FILE).display());
    assert!(message.starts_with(&written), "{message}");
    assert_eq!(&error.to_string(), message);
    assert_eq!(launcher.started().len(), 0, "an engine started");
    assert!(
        !database_left_open(tmp.path()),
        "the database is still open"
    );
}

// ---------------------------------------------------------------- Task 11 audit

/// The start fails after the engines started (`VT_NOTES_DIR` is in a home that cannot be found,
/// which the learning folder finds out last): no engine outlives it, whether its launch had
/// begun or not, and the database is closed again. On two workers, the router's launch may run
/// meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_that_fails_after_the_engines_started_leaves_none_running() {
    let tmp = temporary();
    let router = Arc::new(RouterState::default());
    let launcher = Arc::new(FakeLauncher::default().with_router(&router));
    let settings = Settings {
        notes_dir: "~/notes".into(),
        ..local_settings(tmp.path(), &nobody())
    };
    let overrides = Overrides {
        homes: Some(Arc::new(Homeless)),
        ..overrides(&launcher, &Arc::default())
    };

    let started = within("the start", build_container_with(&settings, overrides)).await;

    let Err(error) = started else {
        panic!("the api started without a learning folder");
    };
    assert!(matches!(error, StartError::NotesDir(_)), "{error:?}");
    // Whatever was still launching had time to go on.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(launcher.alive(), 0, "an engine outlived the failed start");
    assert!(
        !database_left_open(tmp.path()),
        "the database is still open"
    );
}

/// An api dropped without its shutdown kills its engines at once, both of them (`Resources`'
/// drop aborts the supervisor), on every system (the real launcher's own test below is
/// Linux's).
#[tokio::test]
async fn a_dropped_api_kills_its_engines() {
    let tmp = temporary();
    let settings = local_settings(tmp.path(), &nobody());
    let models_dir = models_dir(tmp.path());
    for model_id in [LOCAL_VOICE.model_id.as_str(), DEFAULT_GPU_MODEL] {
        lay_out(&models_dir, model_id);
    }
    let router = Arc::new(RouterState::default());
    let whisper = Arc::new(WhisperState::default());
    let launcher = Arc::new(
        FakeLauncher::default()
            .with_router(&router)
            .with_whisper(&whisper),
    );

    let (container, resources) = start(&settings, overrides(&launcher, &Arc::default())).await;
    let engines = engines_of(&container);
    for engine in [EngineName::Router, EngineName::Recognition] {
        within("an engine's start", engines.ensure(engine))
            .await
            .unwrap_or_else(|error| panic!("the {engine} does not run: {}", error.message));
    }
    assert_eq!(launcher.alive(), 2);
    drop(container);
    drop(resources);

    assert_eq!(launcher.alive(), 0, "an engine outlived the dropped api");
    assert_eq!(
        engines.status().iter().map(|s| s.state).collect::<Vec<_>>(),
        [EngineState::Stopped, EngineState::Stopped]
    );
}

/// The threads named `engine-spawner` in this process. Only this binary's test with the real
/// launcher makes one.
#[cfg(target_os = "linux")]
fn spawner_threads() -> usize {
    std::fs::read_dir("/proc/self/task").map_or(0, |tasks| {
        tasks
            .filter_map(Result::ok)
            .filter(|task| {
                std::fs::read_to_string(task.path().join("comm"))
                    .is_ok_and(|name| name.trim_end() == "engine-spawner")
            })
            .count()
    })
}

/// Whether `pid` has ended: gone, or a zombie nobody reaped yet.
#[cfg(target_os = "linux")]
fn ended(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |stat| {
        stat.rsplit_once(") ")
            .is_some_and(|(_, rest)| rest.starts_with('Z') || rest.starts_with('X'))
    })
}

/// An api dropped without its shutdown (a panic, its task aborted) kills its engines at once
/// (`Resources`' drop aborts the supervisor), and lets go of what forked them: the spawner's
/// thread ends once nothing holds the engines. The real launcher runs a script in
/// `llama-server`'s place, which writes its pid and sleeps; the probe says it answers.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_dropped_api_kills_its_engines_and_lets_its_spawner_go() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = temporary();
    let settings = local_settings(tmp.path(), &nobody());
    let binary = executable(&tmp.path().join("engines"), EngineBinary::Llama, false);
    let folder = binary.parent().expect("the binary's folder");
    std::fs::create_dir_all(folder).expect("the binary's folder");
    std::fs::write(
        &binary,
        "#!/bin/sh\necho $$ > \"$(dirname \"$0\")/router.pid\"\nexec sleep 60\n",
    )
    .expect("the fake llama-server");
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755))
        .expect("an executable");
    let pid_file = folder.join("router.pid");
    let before = spawner_threads();
    let overrides = Overrides {
        probe: Some(Arc::new(wiring_support::FakeProbe)),
        system: Some(Arc::new(FakeSystem::default())),
        ..Overrides::default()
    };

    let (container, resources) = start(&settings, overrides).await;
    let engines = engines_of(&container);
    within("the router's start", engines.ensure(EngineName::Router))
        .await
        .expect("the router runs");
    let pid: u32 = within("the router's pid", async {
        loop {
            let written = std::fs::read_to_string(&pid_file).ok();
            if let Some(pid) = written.and_then(|text| text.trim().parse().ok()) {
                break pid;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(!ended(pid), "the router did not run");
    assert_eq!(spawner_threads(), before + 1, "not one spawner");
    drop(engines);
    drop(container);
    drop(resources);

    assert!(
        holds_within(Duration::from_secs(5), || ended(pid)).await,
        "the router outlived the api"
    );
    assert!(
        holds_within(Duration::from_secs(5), || spawner_threads() == before).await,
        "the spawner outlived the api: something still holds the engines"
    );
}

/// Once the api is dropped, the speech service the engines read the selected recognition model
/// through is gone: the engines read no models any more (the api is closing), so a supervisor
/// something still holds rewrites no preset and starts nothing, even with a new model in the
/// folder.
#[tokio::test]
async fn the_engines_read_no_models_once_the_api_is_dropped() {
    let tmp = temporary();
    let settings = local_settings(tmp.path(), &nobody());
    let models_dir = models_dir(tmp.path());
    let router = Arc::new(RouterState::default());
    let launcher = Arc::new(FakeLauncher::default().with_router(&router));
    let preset = data_dir(tmp.path()).join("run").join(PRESET_FILE);

    let (container, resources) = start(&settings, overrides(&launcher, &Arc::default())).await;
    let engines = engines_of(&container);
    let speech = Arc::downgrade(&container.speech);
    drop(container);
    drop(resources);
    assert!(
        holds_within(Duration::from_secs(3), || speech.upgrade().is_none()).await,
        "the speech service outlived the api"
    );
    let tried = launcher.started().len();
    std::fs::remove_file(&preset).expect("the preset");
    lay_out(&models_dir, medium().model_id);
    lay_out(&models_dir, DEFAULT_GPU_MODEL);

    within("a start", engines.start())
        .await
        .expect("nothing to start");
    within("the models' change", engines.models_changed()).await;

    assert!(
        !preset.exists(),
        "the engines read their models after the api was dropped"
    );
    assert_eq!(
        launcher.started().len(),
        tried,
        "an engine started after the api was dropped"
    );
    assert_eq!(launcher.alive(), 0);
}

/// The router's key, new at each start, reaches the router and nothing else: no log line (at
/// the debug level the api can log at, every target), no message for the learner, no settings
/// view, even when the router repeats it in its errors. Everything this thread logs is read:
/// the engines' runners, the warm-up, the conversation's model, the fake router.
#[tokio::test]
async fn the_router_key_reaches_no_log_and_no_message() {
    let logs = ThreadLogs::start();
    let tmp = temporary();
    let router = Arc::new(RouterState::answering_chats(500, llama_body(500, TOO_BIG)));
    router.answer_loads(500, llama_body(500, TOO_BIG));
    router.echo_the_key();
    let launcher = Arc::new(FakeLauncher::default().with_router(&router));
    let settings = local_settings(tmp.path(), &nobody());

    let (container, resources) = start(&settings, overrides(&launcher, &Arc::default())).await;
    let engines = engines_of(&container);
    let key = engines.router_key().to_owned();
    let models = within("the conversation's models", container.llm.session_models())
        .await
        .expect("the conversation's models");
    let failed = within("the reply", reply(models.conversation.as_ref()))
        .await
        .expect_err("a reply from a model that did not load");
    let view = container.llm.view().await.expect("the LLM settings");
    close(&container, resources).await;

    assert!(key.len() >= 32, "a short key");
    assert!(logs.lines() > 0, "nothing was logged");
    assert!(
        logs.hold("failed to load"),
        "the warm-up's refusal was not logged"
    );
    assert!(!logs.hold(&key), "the router's key is in the logs");
    assert!(
        failed.message.contains("failed to load"),
        "the reply's error lost the router's words"
    );
    assert!(
        !failed.message.contains(&key),
        "the router's key is in the reply's error"
    );
    let shown = serde_json::to_string(&view).expect("the view as JSON");
    assert!(!shown.contains(&key), "the router's key is in the settings");
}

/// The warm-up's warning says what the router said when it refused the model, in the words a
/// provider's failure has (Python's `getattr(error, "message", error)`), nothing more.
#[tokio::test]
async fn the_warm_up_warns_with_the_routers_refusal() {
    let tmp = temporary();
    let router = Arc::new(RouterState::default());
    router.answer_loads(500, llama_body(500, TOO_BIG));
    let launcher = Arc::new(FakeLauncher::default().with_router(&router));
    let settings = local_settings(tmp.path(), &nobody());

    let (container, resources) = start(&settings, overrides(&launcher, &Arc::default())).await;
    let (models, logs) = support::capture(within(
        "the conversation's models",
        container.llm.session_models(),
    ))
    .await;
    close(&container, resources).await;

    models.expect("the conversation still starts");
    let body = serde_json::to_string(&llama_body(500, TOO_BIG)).expect("the router's answer");
    let expected = format!(
        "Could not load the local model {} ahead of the conversation: {}",
        medium().alias,
        from_status(500, &body, None).message
    );
    let warned: Vec<String> = logs
        .warnings_from(LLM_LOGS)
        .into_iter()
        .map(|line| line.text)
        .collect();
    assert_eq!(warned, [expected]);
}

/// The router cannot start (its binary is not there): the conversation still starts, and the
/// warm-up's warning says why, in the supervisor's words for the failed start.
#[tokio::test]
async fn the_warm_up_warns_why_the_router_cannot_start() {
    const NOT_THERE: &str = "No such file or directory";
    let tmp = temporary();
    let launcher = Arc::new(FakeLauncher::refusing(NOT_THERE));
    let settings = local_settings(tmp.path(), &nobody());

    let (container, resources) = start(&settings, overrides(&launcher, &Arc::default())).await;
    let (models, logs) = support::capture(within(
        "the conversation's models",
        container.llm.session_models(),
    ))
    .await;
    close(&container, resources).await;

    models.expect("the conversation still starts");
    let binary = executable(
        &tmp.path().join("engines"),
        EngineBinary::Llama,
        cfg!(windows),
    );
    let log = data_dir(tmp.path()).join("logs").join("router.log");
    let expected = format!(
        "Could not load the local model {} ahead of the conversation: router could not start \
         ({}): {NOT_THERE}. See {}.",
        medium().alias,
        binary.display(),
        log.display()
    );
    let warned: Vec<String> = logs
        .warnings_from(LLM_LOGS)
        .into_iter()
        .map(|line| line.text)
        .collect();
    assert_eq!(warned, [expected]);
    assert!(!launcher.started().is_empty(), "the router was never tried");
}

// ---------------------------------------------------------------- Task 12's audit: the shutdown

/// Local mode's models folder as the container builds it (`local_files_spec`), fetching from
/// `hub`, whose downloads run until they are stopped.
fn hub_files(settings: &Settings, hub: &FakeHub) -> Arc<HfModelFiles> {
    let (folder, repos, resume) = local_files_spec(settings);
    Arc::new(HfModelFiles::new(folder, repos, hub.hub(), resume))
}

/// What a download, one of each, starts from: Settings → Language model's (a local chat tier)
/// or the first run's queue (the voice: recognition and Kokoro).
#[derive(Clone, Copy, Debug)]
enum Started {
    LocalModel,
    FirstRun,
}

impl Started {
    /// Starts the download in `container`.
    async fn start(self, container: &Container) {
        match self {
            Self::LocalModel => {
                let local_models = container.local_models.as_ref().expect("local mode");
                within("the download's start", local_models.download(medium().key))
                    .await
                    .expect("the download starts");
            }
            Self::FirstRun => {
                let setup = container.setup.as_ref().expect("local mode");
                let choice = SetupChoice {
                    chat: ChatChoice::Api,
                    tier: None,
                };
                let state = within("the queue's start", setup.start(choice))
                    .await
                    .expect("the queue starts");
                assert!(state.running, "the queue does not run");
            }
        }
    }

    /// Whether its service still says it downloads.
    async fn still_downloading(self, container: &Container) -> bool {
        match self {
            Self::LocalModel => {
                let local_models = container.local_models.as_ref().expect("local mode");
                let view = within("the local models", local_models.view())
                    .await
                    .expect("the local models");
                view.models
                    .iter()
                    .any(|model| model.state == ModelState::Downloading)
            }
            Self::FirstRun => {
                let setup = container.setup.as_ref().expect("local mode");
                within("the first run's state", setup.state())
                    .await
                    .expect("the first run's state")
                    .running
            }
        }
    }
}

/// The partial file of the download in progress in `models_dir`, and its size, once it has one
/// of at least `size` bytes: the medium tier's, Kokoro's or the recognition model's.
async fn partial_of(models_dir: &Path, size: u64) -> (PathBuf, u64) {
    let model_ids = [
        medium().model_id,
        LOCAL_VOICE.model_id.as_str(),
        DEFAULT_GPU_MODEL,
    ];
    let mut found = None;
    let seen = holds_within(REAL_TIMEOUT, || {
        found = model_ids
            .iter()
            .flat_map(|model_id| partial_files(models_dir, model_id))
            .find(|(_, written)| *written >= size);
        found.is_some()
    })
    .await;
    assert!(
        seen,
        "no partial file of {size} bytes in {}",
        models_dir.display()
    );
    found.expect("a partial file")
}

/// `RunningApi::shutdown`'s `Resources::close()`, alone (not `wiring_support::close`, which also
/// closes the setup and the local models itself), stops a download in progress, whichever
/// service started it, before it returns: the folder's download has ended and the service no
/// longer says it downloads. Its partial stays, and the next launch resumes it: the Hub is asked
/// for the rest (a `Range`), so the partial grows on from where it was.
async fn the_shutdown_stops_a_download_and_the_next_launch_resumes_it(started: Started) {
    let tmp = temporary();
    let settings = local_settings(tmp.path(), &nobody());
    let models_dir = models_dir(tmp.path());
    let hub = FakeHub::start();
    let router = Arc::new(RouterState::default());
    let launcher = Arc::new(FakeLauncher::default().with_router(&router));

    let files = hub_files(&settings, &hub);
    let wired = Overrides {
        files: Some(Arc::clone(&files) as Arc<dyn ModelFiles>),
        ..overrides(&launcher, &Arc::default())
    };
    let (container, resources) = start(&settings, wired).await;
    started.start(&container).await;
    let (partial, written) = partial_of(&models_dir, HUB_SENT as u64).await;
    assert!(files.progress().is_some(), "nothing downloads");
    within("the resources' close", resources.close()).await;

    // Before anything is dropped.
    assert!(
        files.progress().is_none(),
        "{started:?}: the download still runs after the shutdown's close"
    );
    assert!(
        !started.still_downloading(&container).await,
        "{started:?}: the service still downloads after the shutdown's close"
    );
    let kept = std::fs::metadata(&partial).map(|metadata| metadata.len());
    assert_eq!(kept.ok(), Some(written), "{started:?}: the partial is gone");
    drop(container);
    drop(resources);

    // The next launch.
    let files = hub_files(&settings, &hub);
    let wired = Overrides {
        files: Some(Arc::clone(&files) as Arc<dyn ModelFiles>),
        ..overrides(&launcher, &Arc::default())
    };
    let (container, resources) = start(&settings, wired).await;
    started.start(&container).await;
    let resumed = partial_of(&models_dir, written + HUB_SENT as u64).await;
    close(&container, resources).await;

    assert_eq!(
        resumed.0, partial,
        "{started:?}: the next launch did not continue the same partial"
    );
}

#[tokio::test]
async fn the_shutdown_stops_a_download_and_the_next_launch_resumes_it_a_local_model() {
    the_shutdown_stops_a_download_and_the_next_launch_resumes_it(Started::LocalModel).await;
}

#[tokio::test]
async fn the_shutdown_stops_a_download_and_the_next_launch_resumes_it_the_first_run() {
    the_shutdown_stops_a_download_and_the_next_launch_resumes_it(Started::FirstRun).await;
}

/// An api dropped without its shutdown (a panic, its task aborted, the embedding app letting it
/// go) stops a download in progress too, whichever service started it: nothing keeps writing
/// the models folder for an api that is gone (a next api in the same process would resume the
/// same partial file beside it). The partial stays, as local mode keeps it.
async fn a_dropped_api_stops_its_download(started: Started) {
    let tmp = temporary();
    let settings = local_settings(tmp.path(), &nobody());
    let models_dir = models_dir(tmp.path());
    let hub = FakeHub::start();
    let router = Arc::new(RouterState::default());
    let launcher = Arc::new(FakeLauncher::default().with_router(&router));
    let files = hub_files(&settings, &hub);
    let wired = Overrides {
        files: Some(Arc::clone(&files) as Arc<dyn ModelFiles>),
        ..overrides(&launcher, &Arc::default())
    };

    let (container, resources) = start(&settings, wired).await;
    started.start(&container).await;
    let (partial, written) = partial_of(&models_dir, HUB_SENT as u64).await;
    drop(container);
    drop(resources);

    assert!(
        holds_within(Duration::from_secs(3), || files.progress().is_none()).await,
        "{started:?}: the download still runs 3 s after the api was dropped"
    );
    let kept = std::fs::metadata(&partial).map(|metadata| metadata.len());
    assert_eq!(kept.ok(), Some(written), "{started:?}: the partial is gone");
    assert_eq!(launcher.alive(), 0, "an engine outlived the dropped api");
}

#[tokio::test]
async fn a_dropped_api_stops_its_download_a_local_model() {
    a_dropped_api_stops_its_download(Started::LocalModel).await;
}

#[tokio::test]
async fn a_dropped_api_stops_its_download_the_first_run() {
    a_dropped_api_stops_its_download(Started::FirstRun).await;
}

/// What the router deaf to terminate went through, and when.
#[derive(Default)]
struct DeafBook {
    terminated: Vec<Instant>,
    killed: Option<Instant>,
    /// When its exit was first seen, after the kill.
    reaped: Option<Instant>,
}

/// The router's process, deaf to terminate; once killed, its exit shows only after `reap` (a
/// slow reap), so its stop takes longer than the downloads' grace.
struct DeafProcess {
    process: Arc<dyn EngineProcess>,
    book: Arc<Mutex<DeafBook>>,
    reap: Duration,
}

#[async_trait]
impl EngineProcess for DeafProcess {
    fn pid(&self) -> u32 {
        self.process.pid()
    }

    async fn wait(&self) -> i64 {
        let code = self.process.wait().await;
        let killed = lock(&self.book).killed;
        if let Some(killed) = killed {
            tokio::time::sleep_until((killed + self.reap).into()).await;
            lock(&self.book).reaped.get_or_insert_with(Instant::now);
        }
        code
    }

    fn terminate(&self) {
        lock(&self.book).terminated.push(Instant::now());
    }

    fn kill(&self) {
        lock(&self.book).killed.get_or_insert_with(Instant::now);
        self.process.kill();
    }
}

/// The fake launcher, its router deaf to terminate.
struct DeafRouter {
    launcher: Arc<FakeLauncher>,
    book: Arc<Mutex<DeafBook>>,
    reap: Duration,
}

#[async_trait]
impl ProcessLauncher for DeafRouter {
    async fn start(
        &self,
        argv: &[OsString],
        log_file: &Path,
        env: &[(String, String)],
        cwd: Option<&Path>,
    ) -> Result<Arc<dyn EngineProcess>, LaunchError> {
        let process = self.launcher.start(argv, log_file, env, cwd).await?;
        let router = Path::new(&argv[0])
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("llama-server"));
        if !router {
            return Ok(process);
        }
        Ok(Arc::new(DeafProcess {
            process,
            book: Arc::clone(&self.book),
            reap: self.reap,
        }))
    }
}

/// The engines stop beside the downloads, outside their grace: with a download in progress and a
/// router deaf to terminate whose kill takes a while to show, `Resources::close()` stops the
/// download at once (not after the engines), then waits the router's whole stop (terminated,
/// killed after `STOP_GRACE_S`, reaped) past `WRITES_GRACE`, and the router is killed and reaped
/// by the close itself, before anything is dropped. No warning says the downloads overran.
#[tokio::test]
async fn the_engines_stop_beside_the_downloads_outside_their_grace() {
    const REAP: Duration = Duration::from_millis(1500);
    let grace = Duration::from_secs_f64(STOP_GRACE_S);
    let tmp = temporary();
    let settings = local_settings(tmp.path(), &nobody());
    let models_dir = models_dir(tmp.path());
    let hub = FakeHub::start();
    let router = Arc::new(RouterState::default());
    let launcher = Arc::new(FakeLauncher::default().with_router(&router));
    let book = Arc::new(Mutex::new(DeafBook::default()));
    let deaf = Arc::new(DeafRouter {
        launcher: Arc::clone(&launcher),
        book: Arc::clone(&book),
        reap: REAP,
    });
    let files = hub_files(&settings, &hub);
    let wired = Overrides {
        launcher: Some(deaf as Arc<dyn ProcessLauncher>),
        files: Some(Arc::clone(&files) as Arc<dyn ModelFiles>),
        ..overrides(&launcher, &Arc::default())
    };
    assert!(grace + REAP > WRITES_GRACE + Duration::from_secs(1));

    let (container, resources) = start(&settings, wired).await;
    let engines = engines_of(&container);
    within("the router's start", engines.ensure(EngineName::Router))
        .await
        .expect("the router runs");
    Started::LocalModel.start(&container).await;
    let (partial, written) = partial_of(&models_dir, HUB_SENT as u64).await;
    let closing = Instant::now();
    let download_ended = {
        let files = Arc::clone(&files);
        tokio::spawn(async move {
            while files.progress().is_some() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Instant::now()
        })
    };
    let ((), logs) = support::capture(within("the resources' close", resources.close())).await;
    let closed = Instant::now();
    let router_state = state_of(&engines, EngineName::Router);
    let download_ended = within("the download's end", download_ended)
        .await
        .expect("the watch");
    drop(engines);
    drop(container);
    drop(resources);

    let book = lock(&book);
    assert_eq!(
        book.terminated.len(),
        1,
        "terminated {} times",
        book.terminated.len()
    );
    let terminated = book.terminated[0];
    let killed = book.killed.expect("the close never killed the deaf router");
    let reaped = book.reaped.expect("the close never reaped the deaf router");
    assert!(
        killed.duration_since(terminated) >= grace.saturating_sub(Duration::from_millis(100)),
        "killed {:?} after its terminate",
        killed.duration_since(terminated)
    );
    assert!(
        reaped <= closed,
        "the router was reaped after the close returned"
    );
    assert!(
        closed.duration_since(closing) >= (grace + REAP).saturating_sub(Duration::from_millis(300)),
        "the close returned after {:?}, before the router's stop ended",
        closed.duration_since(closing)
    );
    assert_eq!(router_state, EngineState::Stopped);
    assert!(
        download_ended.duration_since(closing) < Duration::from_secs(2),
        "the download ended {:?} into the close: after the engines, not beside them",
        download_ended.duration_since(closing)
    );
    let overran: Vec<String> = logs
        .warnings_from("vt_api::container")
        .into_iter()
        .map(|line| line.text)
        .collect();
    assert!(overran.is_empty(), "{overran:?}");
    let kept = std::fs::metadata(&partial).map(|metadata| metadata.len());
    assert_eq!(kept.ok(), Some(written), "the partial is gone");
}
