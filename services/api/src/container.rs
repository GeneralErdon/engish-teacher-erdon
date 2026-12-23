//! Dependency wiring: the only place where ports are bound to adapters, as the Python
//! `container.py`: Docker and development (Speaches, whisper.cpp and the chat model are servers
//! of their own), or local mode (the all-in-one app runs the engines itself).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use url::Url;
use vt_contracts::learner::LearnerProfile;
use vt_contracts::llm::ProviderKind;
use vt_contracts::local::{EngineName, LocalTier};
use vt_contracts::speech::{SpeechMode, SpeechSettings, SttEngine};

use crate::adapters::chat_factory::{HidingChatModelFactory, HttpChatModelFactory};
use crate::adapters::folder_browser::LocalFolderBrowser;
use crate::adapters::hf_download::Hub;
use crate::adapters::home::OsHomes;
use crate::adapters::http_client;
use crate::adapters::llama_router::LlamaRouter;
use crate::adapters::local_folder::LocalFolderStore;
use crate::adapters::local_processes::{HttpHealthProbe, Spawner, SubprocessLauncher, free_port};
use crate::adapters::model_files::HfModelFiles;
use crate::adapters::openai_stt::OpenAiSpeechToText;
use crate::adapters::openai_tts::{OpenAiTextToSpeech, TtsOptions};
use crate::adapters::os_keyring::usable_keyring;
use crate::adapters::secret_key::{SecretKeyError, load_master_key};
use crate::adapters::speaches::SpeachesServer;
use crate::adapters::sql::database::{Database, DatabaseError, open_database};
use crate::adapters::sql::learner_profile::SqlLearnerProfileRepository;
use crate::adapters::sql::llm_config::SqlLlmConfigRepository;
use crate::adapters::sql::notebook_settings::SqlNotebookSettingsRepository;
use crate::adapters::sql::speech_settings::SqlSpeechSettingsRepository;
use crate::adapters::system_probe::LocalSystemProbe;
use crate::adapters::whispercpp::{self, WhisperCppSpeechToText};
use crate::config::Settings;
use crate::domain::engines::{EngineBinary, executable};
use crate::domain::llm::environment_config;
use crate::domain::local_models::{LOCAL_CHAT, chat_single_file_repos};
use crate::domain::speech::{
    CatalogEntry, DEFAULT_GPU_MODEL, KOKORO_ALIAS, LOCAL_VOICE, LOCAL_VOICE_SPEED_FACTOR,
    single_file_repos,
};
use crate::ports::StorageError;
use crate::ports::engines::{Engines, HealthProbe, ProcessLauncher};
use crate::ports::notebook::{
    FolderStore, FolderStoreFactory, Homes, NotebookSettingsRepository, ProviderWait,
};
use crate::ports::speech::{
    ModelFiles, SpeechMeasure, SpeechModelServer, SpeechToText, TextToSpeech,
};
use crate::ports::system::SystemProbe;
use crate::pydatetime::system_zone;
use crate::secret::Secret;
use crate::services::engines::{
    EngineSupervisor, EnsuredGpuSpeechToText, EnsuredTextToSpeech, ModelsError, ModelsSource,
    SupervisorDeps, local_engine_models, new_router_key,
};
use crate::services::folder_cache::FolderCache;
use crate::services::learner::LearnerService;
use crate::services::library::{LibraryService, LibraryWorker};
use crate::services::llm::{LlmDeps, LlmService, WarmUp, new_id};
use crate::services::local_models::LocalModelsService;
use crate::services::notebook::{
    NoteTaker, NotebookDeps, NotebookService, Running, absolute, expand_user,
};
use crate::services::notebook_worker::{NotebookWorker, WRITES_GRACE, WorkerDeps};
use crate::services::provider_gate::ProviderGate;
use crate::services::setup::SetupService;
use crate::services::speech::{Clock, SpeechDeps, SpeechService, SpeechServiceError};
use crate::services::speech_check::SpeechCheckService;
use crate::services::system::SystemService;

/// Per read for the speech servers (the first sentence loads the voice model if the server
/// unloaded it), as Python's `TTS_TIMEOUT_S`.
const SPEECH_TIMEOUT: Duration = Duration::from_secs(30);

/// The services the routes use. Later milestones add theirs.
pub struct Container {
    pub llm: Arc<LlmService>,
    pub learner: Arc<LearnerService>,
    pub speech: Arc<SpeechService>,
    /// On the phone: its speed check.
    pub speech_check: Option<Arc<SpeechCheckService>>,
    /// Keeps the note-taker off a provider a conversation is using.
    pub gate: Arc<ProviderGate>,
    /// The learning folder's settings, status and requests; conversations save their notes
    /// through it.
    pub notebook: Arc<NotebookService>,
    /// The learning folder as the app shows it.
    pub library: Arc<LibraryService>,
    /// Local mode (the all-in-one app): the engines it runs. Elsewhere `None`, and so are the
    /// three below; a local route without them is a 500, as Python's missing attribute was.
    pub engines: Option<Arc<EngineSupervisor>>,
    /// Local mode: this computer, for the first-run screen.
    pub system: Option<Arc<SystemService>>,
    /// Local mode: the first run.
    pub setup: Option<Arc<SetupService>>,
    /// Local mode: the chat tiers "This computer" serves.
    pub local_models: Option<Arc<LocalModelsService>>,
}

/// What [`build_container`] opened (the database, the HTTP clients) and started (the
/// note-taker and its recovery), closed when dropped.
pub struct Resources {
    database: Arc<Database>,
    speech: Arc<SpeechService>,
    /// The note-taker and its recovery: aborted when dropped.
    running: Option<Running>,
    /// Local mode: the engines, killed when dropped.
    engines: Option<Arc<EngineSupervisor>>,
    /// Local mode: the first run's downloads.
    setup: Option<Arc<SetupService>>,
    /// Local mode: a local chat model's download.
    local_models: Option<Arc<LocalModelsService>>,
    /// Local mode: what forks the engines, dropped last (on Linux its end kills what it forked).
    _spawner: Option<Arc<Spawner>>,
}

impl Resources {
    /// The shutdown's step beside the notebook's close. The model downloads (Settings → Voice,
    /// the first run's, a local chat model's) stop together within [`WRITES_GRACE`]; local mode
    /// keeps a resumable partial. The engines stop beside them: terminated, killed after their
    /// grace and reaped, which ends by itself, so no timeout cuts it short before its kill.
    pub async fn close(&self) {
        let engines = async {
            if let Some(engines) = &self.engines {
                engines.close().await;
            }
        };
        tokio::join!(
            self.stop_downloads_by(tokio::time::Instant::now() + WRITES_GRACE),
            engines
        );
    }

    /// The model downloads stop together, by `deadline` (then they are aborted, and their drop
    /// guards run); local mode keeps a resumable partial.
    pub async fn stop_downloads_by(&self, deadline: tokio::time::Instant) {
        let stopping = async {
            tokio::join!(
                self.speech.close(),
                async {
                    if let Some(setup) = &self.setup {
                        setup.close().await;
                    }
                },
                async {
                    if let Some(local_models) = &self.local_models {
                        local_models.close().await;
                    }
                }
            );
        };
        if tokio::time::timeout_at(deadline, stopping).await.is_err() {
            tracing::warn!("The model downloads did not stop in time; they are aborted.");
        }
    }

    /// Local mode: the engines are terminated now, killed after their grace or at `deadline`,
    /// whichever comes first, and reaped (by `deadline`: a process that will not be reaped is
    /// left to the spawner's end).
    pub async fn stop_engines_by(&self, deadline: tokio::time::Instant) {
        if let Some(engines) = &self.engines
            && tokio::time::timeout_at(deadline, engines.close())
                .await
                .is_err()
        {
            engines.abort();
        }
    }

    /// The database's close, waiting for the operation in progress no later than `deadline`.
    pub async fn close_database_by(&self, deadline: tokio::time::Instant) {
        self.database.close_by(deadline).await;
    }
}

impl Drop for Resources {
    /// Without [`Resources::close`] (the api dropped), the running downloads are aborted (their
    /// files' drop guard removes what they wrote, but a resumable partial in local mode), and so
    /// are the note-taker and its recovery; the engines are killed. The database closes without
    /// waiting: an operation in progress (one waiting out a busy timeout) closes it as it ends.
    fn drop(&mut self) {
        self.running.take();
        self.speech.abort_download();
        if let Some(setup) = &self.setup {
            setup.abort();
        }
        if let Some(local_models) = &self.local_models {
            local_models.abort();
        }
        if let Some(engines) = &self.engines {
            engines.abort();
        }
        self.database.close_soon();
    }
}

/// What [`build_container_with`] takes instead of the production pieces; `None` keeps each.
#[derive(Default)]
pub struct Overrides {
    /// The learning folders (the local disk's, `LocalFolderStore`).
    pub folders: Option<FolderStoreFactory>,
    /// The users' homes (the system's).
    pub homes: Option<Arc<dyn Homes>>,
    /// The api's working folder (the process's).
    pub cwd: Option<PathBuf>,
    /// Local mode: what starts the engines (`SubprocessLauncher`).
    pub launcher: Option<Arc<dyn ProcessLauncher>>,
    /// Local mode: what asks whether an engine answers (`HttpHealthProbe`).
    pub probe: Option<Arc<dyn HealthProbe>>,
    /// Local mode: this computer's hardware (`LocalSystemProbe`).
    pub system: Option<Arc<dyn SystemProbe>>,
    /// Local mode: the models folder (`HfModelFiles` over `local_files_spec`).
    pub files: Option<Arc<dyn ModelFiles>>,
    /// The phone: speech that runs inside the api, in place of the speech servers.
    pub device_speech: Option<DeviceSpeech>,
}

/// Speech inside the api's own process, with models that come with the app. This crate has none:
/// the phone's app gives them (`packages/device-speech`).
pub struct DeviceSpeech {
    pub stt: Arc<dyn SpeechToText>,
    pub tts: Arc<dyn TextToSpeech>,
    /// Lists both models and Kokoro's voices.
    pub models: Arc<dyn SpeechModelServer>,
    /// Times both models, for the speed check.
    pub measure: Arc<dyn SpeechMeasure>,
    pub recognizer: CatalogEntry,
    pub voice: CatalogEntry,
}

/// The api cannot start. The message says what to fix.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    /// The master key is malformed, the keyring failed, or the key file cannot be read.
    #[error(transparent)]
    Key(#[from] SecretKeyError),
    /// The database cannot be opened.
    #[error(transparent)]
    Database(#[from] DatabaseError),
    /// `HF_ENDPOINT` cannot be downloaded from (with `VT_SPEECH_MODELS_DIR` set).
    #[error("{0}")]
    Hub(String),
    /// `VT_NOTES_DIR` cannot be made absolute: it is in a home that cannot be found (`~`,
    /// `~name`; Python's `expanduser()` message), or it is relative and the working folder cannot
    /// be read.
    #[error("{0}")]
    NotesDir(String),
    /// Local mode without `VT_SPEECH_MODELS_DIR`.
    #[error(
        "Local mode (VT_LOCAL_ENGINES_DIR) needs VT_SPEECH_MODELS_DIR, the app's models folder."
    )]
    LocalModelsDir,
    /// The engines cannot start: no free port, or their models or preset at start.
    #[error("{0}")]
    Engines(String),
    /// The address cannot be served on (taken, not this machine's, no permission).
    #[error("cannot serve on {address}: {error}")]
    Bind {
        address: String,
        error: std::io::Error,
    },
    /// Serving stopped with an error.
    #[error("the server stopped: {0}")]
    Serve(std::io::Error),
}

/// Local mode's models folder: the folder, the repositories of one file each (the recognition
/// models and the local chat tiers), and whether a partial download is resumed (always: the
/// app continues it at the next launch).
#[must_use]
pub fn local_files_spec(settings: &Settings) -> (PathBuf, BTreeSet<String>, bool) {
    let mut repos = single_file_repos(DEFAULT_GPU_MODEL);
    repos.extend(chat_single_file_repos());
    (
        settings.speech_models_dir.clone().unwrap_or_default(),
        repos,
        true,
    )
}

/// The master key, then the database. Blocking: files, D-Bus, SQLite.
fn open(settings: &Settings) -> Result<Arc<Database>, StartError> {
    let keyring = if settings.keyring {
        usable_keyring()
    } else {
        None
    };
    let master = load_master_key(
        settings.secret_key.as_ref().map(Secret::expose),
        &settings.secret_key_file,
        keyring.as_deref(),
    )?;
    let database = open_database(&settings.database_url, &master)?;
    tracing::info!(
        "Settings database ready; its key comes from {}",
        master.location
    );
    Ok(database)
}

/// Opens the database (master key first, on a blocking thread), builds the services and starts
/// the note-taker.
///
/// # Errors
/// The master key or the database cannot be used, or `VT_NOTES_DIR` cannot be made absolute.
///
/// # Panics
/// When opening panicked (the panic goes on).
pub async fn build_container(
    settings: &Settings,
) -> Result<(Arc<Container>, Resources), StartError> {
    build_container_with(settings, Overrides::default()).await
}

/// [`build_container`], with `overrides` in place of the production pieces it names.
///
/// # Errors
/// As [`build_container`].
///
/// # Panics
/// When opening panicked (the panic goes on).
pub async fn build_container_with(
    settings: &Settings,
    mut overrides: Overrides,
) -> Result<(Arc<Container>, Resources), StartError> {
    if settings.local() && settings.speech_models_dir.is_none() {
        return Err(StartError::LocalModelsDir);
    }
    let opening = settings.clone();
    let database = tokio::task::spawn_blocking(move || open(&opening))
        .await
        .unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic()))?;

    let learner = LearnerService::new(
        Arc::new(SqlLearnerProfileRepository::new(Arc::clone(&database))),
        LearnerProfile {
            level: settings.learner_level,
            explanations: settings.learner_explanations,
        },
        settings.learner_l1.clone(),
    );
    let wired = match (&settings.local_engines_dir, &settings.speech_models_dir) {
        (Some(engines_dir), Some(models_dir)) => {
            local(settings, engines_dir, models_dir, &database, &mut overrides).await
        }
        _ => services(settings, &database, overrides.device_speech.take()).await,
    };
    let Wired {
        llm,
        speech,
        speech_check,
        local,
    } = match wired {
        Ok(wired) => wired,
        Err(error) => {
            database.close();
            return Err(error);
        }
    };
    let (engines, system, setup, local_models, spawner) = match local {
        Some(LocalServices {
            engines,
            system,
            setup,
            local_models,
            spawner,
        }) => (
            Some(engines),
            Some(system),
            Some(setup),
            Some(local_models),
            spawner,
        ),
        None => (None, None, None, None, None),
    };
    let mut resources = Resources {
        database: Arc::clone(&database),
        speech: Arc::clone(&speech),
        running: None,
        engines: engines.clone(),
        setup: setup.clone(),
        local_models: local_models.clone(),
        _spawner: spawner,
    };
    let learner = Arc::new(learner);
    let gate = Arc::new(ProviderGate::new());
    // Dropped on an error, the resources close the database again, and kill the engines.
    let (notebook, library) = learning(settings, &database, &llm, &learner, &gate, overrides)
        .map_err(StartError::NotesDir)?;
    resources.running = Some(notebook.start().await);
    let container = Container {
        llm,
        learner,
        speech,
        speech_check,
        gate,
        notebook,
        library,
        engines,
        system,
        setup,
        local_models,
    };
    Ok((Arc::new(container), resources))
}

/// The speech and chat services, and in local mode what runs the engines.
struct Wired {
    llm: Arc<LlmService>,
    speech: Arc<SpeechService>,
    speech_check: Option<Arc<SpeechCheckService>>,
    local: Option<LocalServices>,
}

/// Local mode's own services.
struct LocalServices {
    engines: Arc<EngineSupervisor>,
    system: Arc<SystemService>,
    setup: Arc<SetupService>,
    local_models: Arc<LocalModelsService>,
    /// What forks the engines, unless the launcher and the hardware probe were given.
    spawner: Option<Arc<Spawner>>,
}

/// Seconds since the start, for the speech service.
fn clock() -> Clock {
    let started = Instant::now();
    Arc::new(move || started.elapsed().as_secs_f64())
}

/// Docker, the client's backend and development, as `container.py`'s `_services`; and the phone,
/// which only brings its own speech.
async fn services(
    settings: &Settings,
    database: &Arc<Database>,
    device: Option<DeviceSpeech>,
) -> Result<Wired, StartError> {
    let (speech, speech_check) = match device {
        Some(device) => {
            let (speech, check) = device_speech(settings, database, device);
            (speech, Some(check))
        }
        None => (speech_service(settings, database).await?, None),
    };
    let llm = LlmService::new(LlmDeps {
        repository: Arc::new(SqlLlmConfigRepository::new(Arc::clone(database))),
        chat_models: Arc::new(HttpChatModelFactory::new(http_client::client(true), None)),
        environment: environment_config(
            settings.llm_provider,
            settings.llm_base_url.as_str(),
            &settings.llm_model,
            settings.llm_api_key.clone(),
            None,
        ),
        new_id: Arc::new(new_id),
        warm_up: None,
    });
    Ok(Wired {
        llm: Arc::new(llm),
        speech,
        speech_check,
        local: None,
    })
}

/// An engine's address, `path` appended.
fn engine_url(
    supervisor: &EngineSupervisor,
    engine: EngineName,
    path: &str,
) -> Result<Url, StartError> {
    let url = format!("{}{path}", supervisor.base_url(engine));
    Url::parse(&url).map_err(|error| StartError::Engines(format!("{url}: {error}")))
}

/// The all-in-one app, as `container.py`'s `_local`: the api runs llama.cpp (the voice and the
/// local chat models) and whisper.cpp itself, on loopback ports, and nothing else is asked.
/// Takes the local pieces `overrides` gives.
async fn local(
    settings: &Settings,
    engines_dir: &Path,
    models_dir: &Path,
    database: &Arc<Database>,
    overrides: &mut Overrides,
) -> Result<Wired, StartError> {
    let data_dir = models_dir.parent().unwrap_or(models_dir);
    let run_dir = data_dir.join("run");
    let files = match overrides.files.take() {
        Some(files) => files,
        None => models_folder(settings).await?,
    };
    let mut spawner: Option<Arc<Spawner>> = None;
    let mut spawner_for = || {
        Arc::clone(spawner.get_or_insert_with(|| Spawner::new(tokio::runtime::Handle::current())))
    };
    let launcher = match overrides.launcher.take() {
        Some(launcher) => launcher,
        None => Arc::new(SubprocessLauncher::new(
            spawner_for(),
            Some(run_dir.join("home")),
        )),
    };
    let system_probe = match overrides.system.take() {
        Some(system) => system,
        None => Arc::new(LocalSystemProbe::new(
            executable(engines_dir, EngineBinary::Llama, cfg!(windows)),
            spawner_for(),
        )),
    };
    // The engines are on loopback: never through a proxy.
    let engine_http = http_client::without_redirects(false, SPEECH_TIMEOUT);
    let probe = overrides
        .probe
        .take()
        .unwrap_or_else(|| Arc::new(HttpHealthProbe::new(engine_http.clone())));

    // Set once the speech service exists; the engines read the selected recognition model
    // through it.
    let speech_link: Arc<OnceLock<Weak<SpeechService>>> = Arc::default();
    let supervisor = EngineSupervisor::new(SupervisorDeps {
        engines_dir: engines_dir.to_path_buf(),
        run_dir,
        log_dir: settings
            .log_dir
            .clone()
            .unwrap_or_else(|| data_dir.join("logs")),
        models: engine_models(&files, models_dir, &speech_link),
        launcher,
        probe,
        port: Arc::new(free_port),
        new_key: Arc::new(new_router_key),
        windows: cfg!(windows),
        // whisper-server gets ASCII paths relative to it.
        recognition_root: Some(models_dir.to_path_buf()),
    })
    .map_err(|error| StartError::Engines(format!("The engines get no free port: {error}")))?;
    let router = Arc::new(LlamaRouter::new(
        engine_http,
        engine_url(&supervisor, EngineName::Router, "")?,
        supervisor.router_key().to_owned(),
    ));
    let speech = local_speech(settings, database, &supervisor, &router, &files)?;
    // Unset until now: nothing read the models before the speech service existed.
    let _ = speech_link.set(Arc::downgrade(&speech));
    let llm = local_llm(database, &supervisor, router)?;
    let engines: Arc<dyn Engines> = Arc::clone(&supervisor) as _;
    let system = Arc::new(SystemService::new(
        system_probe,
        Arc::clone(&engines),
        models_dir.to_path_buf(),
    ));
    let setup = SetupService::new(
        Arc::clone(&files),
        Arc::clone(&llm),
        Arc::clone(&speech),
        Arc::clone(&engines),
        Arc::clone(&system),
    );
    let local_models = LocalModelsService::new(files, Arc::clone(&llm), engines);
    // Last: nothing after it fails, so no engine outlives a refused start.
    if let Err(reason) = supervisor.start().await {
        supervisor.abort();
        return Err(StartError::Engines(reason));
    }
    Ok(Wired {
        llm,
        speech,
        speech_check: None,
        local: Some(LocalServices {
            engines: supervisor,
            system,
            setup,
            local_models,
            spawner,
        }),
    })
}

/// Local mode's models folder: `HfModelFiles` over [`local_files_spec`].
async fn models_folder(settings: &Settings) -> Result<Arc<dyn ModelFiles>, StartError> {
    let hub = Hub::from_env().map_err(StartError::Hub)?;
    let (folder, repos, resume) = local_files_spec(settings);
    // It creates the folder: file I/O.
    let files = tokio::task::spawn_blocking(move || HfModelFiles::new(folder, repos, hub, resume))
        .await
        .unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic()));
    Ok(Arc::new(files))
}

/// What the engines serve, read from the models folder and the speech service's selected
/// recognition model (`speech`, once set). A speech service already gone is the api closing.
fn engine_models(
    files: &Arc<dyn ModelFiles>,
    models_dir: &Path,
    speech: &Arc<OnceLock<Weak<SpeechService>>>,
) -> ModelsSource {
    let (files, speech) = (Arc::clone(files), Arc::clone(speech));
    let models_dir: Arc<Path> = Arc::from(models_dir);
    Arc::new(move || {
        let (files, models_dir) = (Arc::clone(&files), Arc::clone(&models_dir));
        let speech = speech.get().and_then(Weak::upgrade);
        Box::pin(async move {
            let recognition = speech
                .ok_or(ModelsError::Closing)?
                .recognition_model()
                .await
                .map_err(|error| match error {
                    SpeechServiceError::Storage(error) => ModelsError::Storage(error),
                    other => ModelsError::Storage(StorageError::Database(Box::new(other))),
                })?;
            Ok(local_engine_models(&*files, &models_dir, &recognition).await)
        })
    })
}

/// Local mode's speech: whisper.cpp and the router's Kokoro, each started on demand, the router
/// managing both tracks' models.
fn local_speech(
    settings: &Settings,
    database: &Arc<Database>,
    supervisor: &Arc<EngineSupervisor>,
    router: &Arc<LlamaRouter>,
    files: &Arc<dyn ModelFiles>,
) -> Result<Arc<SpeechService>, StartError> {
    let voice = OpenAiTextToSpeech::new(
        http_client::client_with(false, SPEECH_TIMEOUT),
        engine_url(supervisor, EngineName::Router, "/v1")?,
        supervisor.router_key().to_owned(),
        TtsOptions {
            extra_body: Map::from_iter([("stream_format".to_owned(), Value::from("audio"))]),
            speed_factor: LOCAL_VOICE_SPEED_FACTOR,
            model_aliases: BTreeMap::from([(
                LOCAL_VOICE.model_id.clone(),
                KOKORO_ALIAS.to_owned(),
            )]),
        },
    );
    let recognition = Arc::new(EnsuredGpuSpeechToText::new(
        // Relative to whisper-server's working folder, the models folder.
        Arc::new(WhisperCppSpeechToText::new(
            http_client::long_answers_without_redirects(
                false,
                Duration::from_secs(whispercpp::CONNECT_TIMEOUT_S),
            ),
            engine_url(supervisor, EngineName::Recognition, "/v1")?,
            ".".to_owned(),
        )),
        Arc::clone(supervisor),
    ));
    let models_changed = Arc::clone(supervisor);
    Ok(SpeechService::new(SpeechDeps {
        repository: Arc::new(SqlSpeechSettingsRepository::new(Arc::clone(database))),
        stt: Arc::clone(&recognition) as _,
        tts: Arc::new(EnsuredTextToSpeech::new(
            Arc::new(voice),
            Arc::clone(supervisor),
        )),
        recognition_server: Arc::clone(router) as _,
        voice_server: Arc::clone(router) as _,
        files: Some(Arc::clone(files)),
        defaults: SpeechSettings {
            stt_model: settings.stt_model.clone(),
            stt_engine: SttEngine::Whispercpp,
            stt_gpu_model: DEFAULT_GPU_MODEL.to_owned(),
            tts_model: LOCAL_VOICE.model_id.clone(),
            tts_voice: "af_heart".to_owned(),
            tts_speed: settings.tts_speed,
            max_turn_s: i64::from(settings.max_turn_s),
        },
        gpu_stt: Some(recognition),
        clock: clock(),
        mode: SpeechMode::Local,
        models_changed: Some(Arc::new(move || {
            let supervisor = Arc::clone(&models_changed);
            Box::pin(async move { supervisor.models_changed().await })
        })),
    }))
}

/// Local mode's chat: "This computer" (the router, the medium tier first) is the environment's
/// provider, its voice hidden from the models, and a conversation loads its model ahead.
///
/// # Panics
/// Never: `LOCAL_CHAT` has a medium tier.
fn local_llm(
    database: &Arc<Database>,
    supervisor: &Arc<EngineSupervisor>,
    router: Arc<LlamaRouter>,
) -> Result<Arc<LlmService>, StartError> {
    let router_v1 = engine_url(supervisor, EngineName::Router, "/v1")?;
    let key = supervisor.router_key();
    let medium = LOCAL_CHAT
        .iter()
        .find(|entry| entry.tier == LocalTier::Medium)
        .expect("LOCAL_CHAT has a medium tier");
    let warm_up: WarmUp = {
        let supervisor = Arc::clone(supervisor);
        Arc::new(move |alias: String| {
            let (supervisor, router) = (Arc::clone(&supervisor), Arc::clone(&router));
            Box::pin(async move {
                supervisor
                    .ensure(EngineName::Router)
                    .await
                    .map_err(|error| error.message)?;
                router
                    .load(&alias)
                    .await
                    .map_err(|error| error.provider_error().message)
            })
        })
    };
    let chat_models = HttpChatModelFactory::new(
        http_client::client(true),
        // The loopback router, never through a proxy (with the router's key).
        Some((router_v1.to_string(), http_client::client(false))),
    );
    Ok(Arc::new(LlmService::new(LlmDeps {
        repository: Arc::new(SqlLlmConfigRepository::new(Arc::clone(database))),
        chat_models: Arc::new(HidingChatModelFactory::new(
            Arc::new(chat_models),
            router_v1.as_str(),
            HashSet::from([KOKORO_ALIAS.to_owned()]),
        )),
        environment: environment_config(
            ProviderKind::OpenaiCompatible,
            router_v1.as_str(),
            medium.alias,
            Secret::new(key.to_owned()),
            Some("This computer"),
        ),
        new_id: Arc::new(new_id),
        warm_up: Some(warm_up),
    })))
}

/// The learning folder as `container.py`'s `_notebook` wires it: one gate, one `state.json` lock
/// and one read cache, shared by the service (which saves conversations and queues requests),
/// the note-taker and the library. The folder in use until another is saved is `VT_NOTES_DIR`
/// as `Path` reads it, `~` expanded, made absolute.
///
/// # Errors
/// `VT_NOTES_DIR` cannot be made absolute: the [`StartError::NotesDir`] message.
fn learning(
    settings: &Settings,
    database: &Arc<Database>,
    llm: &Arc<LlmService>,
    learner: &Arc<LearnerService>,
    gate: &Arc<ProviderGate>,
    overrides: Overrides,
) -> Result<(Arc<NotebookService>, Arc<LibraryService>), String> {
    let homes = overrides.homes.unwrap_or_else(|| Arc::new(OsHomes));
    let cwd = overrides.cwd.map_or_else(std::env::current_dir, Ok);
    let notes_dir = expand_user(&settings.notes_dir, &*homes)?;
    // `Path.absolute()` read the working folder only for a relative path, and its failure
    // stopped the start.
    let default_folder = if notes_dir.is_absolute() {
        notes_dir
    } else {
        let cwd = cwd.as_ref().map_err(|error| {
            format!(
                "VT_NOTES_DIR ({}) is relative, and the working folder cannot be read: {error}",
                notes_dir.display()
            )
        })?;
        absolute(&notes_dir, cwd)
    };
    let cwd = cwd.unwrap_or_default();
    let repository: Arc<dyn NotebookSettingsRepository> =
        Arc::new(SqlNotebookSettingsRepository::new(Arc::clone(database)));
    let folders: FolderStoreFactory = overrides.folders.unwrap_or_else(|| {
        Arc::new(|root: &Path| -> Arc<dyn FolderStore> {
            Arc::new(LocalFolderStore::new(root.to_path_buf()))
        })
    });
    let state_lock = Arc::new(tokio::sync::Mutex::new(()));
    let cache = Arc::new(FolderCache::new(system_zone()));
    let now: Arc<dyn Fn() -> chrono::DateTime<chrono::FixedOffset> + Send + Sync> =
        Arc::new(|| chrono::Local::now().fixed_offset());
    let saved = Arc::clone(&repository);
    let worker = NotebookWorker::new(WorkerDeps {
        llm: Arc::clone(llm),
        learner: Arc::clone(learner),
        folders: Arc::clone(&folders),
        gate: Arc::clone(gate) as Arc<dyn ProviderWait>,
        auto_material: Arc::new(move || {
            let saved = Arc::clone(&saved);
            Box::pin(async move {
                Ok(saved
                    .load()
                    .await?
                    .is_some_and(|settings| settings.auto_material))
            })
        }),
        now: Arc::clone(&now),
        new_id: Arc::new(new_id),
        state_lock: Arc::clone(&state_lock),
        cache: Arc::clone(&cache),
    });
    let notebook = NotebookService::new(NotebookDeps {
        repository,
        folders,
        default_folder,
        worker: Arc::clone(&worker) as Arc<dyn NoteTaker>,
        gate: Arc::clone(gate),
        now: Arc::clone(&now),
        new_id: Arc::new(new_id),
        state_lock,
        cache: Arc::clone(&cache),
        browser: Some(Arc::new(LocalFolderBrowser)),
        homes,
        cwd,
    });
    let library = LibraryService::new(
        Arc::clone(&notebook),
        worker as Arc<dyn LibraryWorker>,
        cache,
        now,
    );
    Ok((notebook, library))
}

/// The phone's speech: no server, no models folder.
fn device_speech(
    settings: &Settings,
    database: &Arc<Database>,
    device: DeviceSpeech,
) -> (Arc<SpeechService>, Arc<SpeechCheckService>) {
    let deps = SpeechDeps {
        repository: Arc::new(SqlSpeechSettingsRepository::new(Arc::clone(database))),
        stt: Arc::clone(&device.stt),
        tts: Arc::clone(&device.tts),
        recognition_server: Arc::clone(&device.models),
        voice_server: device.models,
        files: None,
        defaults: SpeechSettings {
            stt_model: device.recognizer.model_id.clone(),
            stt_engine: SttEngine::Openai,
            stt_gpu_model: settings.stt_gpu_model.clone(),
            tts_model: device.voice.model_id.clone(),
            tts_voice: settings.tts_voice.clone(),
            tts_speed: settings.tts_speed,
            max_turn_s: i64::from(settings.max_turn_s),
        },
        gpu_stt: None,
        clock: clock(),
        mode: SpeechMode::Device,
        models_changed: None,
    };
    let recognizer = device.recognizer.model_id.clone();
    let speech = SpeechService::with_shipped(deps, vec![device.recognizer, device.voice]);
    let check = SpeechCheckService::new(
        device.stt,
        device.tts,
        device.measure,
        Arc::clone(&speech),
        recognizer,
    );
    (speech, Arc::new(check))
}

/// The speech service as `container.py`'s `_services` wires it: Speaches, OpenAI-compatible
/// speech and whisper.cpp are servers of their own, and the models folder is managed when
/// `VT_SPEECH_MODELS_DIR` is set.
async fn speech_service(
    settings: &Settings,
    database: &Arc<Database>,
) -> Result<Arc<SpeechService>, StartError> {
    let files: Option<Arc<dyn ModelFiles>> = match &settings.speech_models_dir {
        Some(folder) => {
            let hub = Hub::from_env().map_err(StartError::Hub)?;
            let folder = folder.clone();
            let repos = single_file_repos(&settings.stt_gpu_model);
            // It creates the folder and cleans up after a killed api: file I/O.
            let files =
                tokio::task::spawn_blocking(move || HfModelFiles::new(folder, repos, hub, false))
                    .await
                    .unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic()));
            Some(Arc::new(files))
        }
        None => None,
    };
    // Speaches and whisper.cpp follow no redirect, as Python's httpx clients did not; the
    // OpenAI SDK's speech clients did.
    let speaches_http = http_client::without_redirects(true, SPEECH_TIMEOUT);
    Ok(SpeechService::new(SpeechDeps {
        repository: Arc::new(SqlSpeechSettingsRepository::new(Arc::clone(database))),
        stt: Arc::new(OpenAiSpeechToText::new(
            http_client::long_answers(true, SPEECH_TIMEOUT),
            settings.stt_base_url.clone(),
        )),
        tts: Arc::new(OpenAiTextToSpeech::new(
            http_client::client_with(true, SPEECH_TIMEOUT),
            settings.tts_base_url.clone(),
            "none".to_owned(),
            TtsOptions::default(),
        )),
        recognition_server: Arc::new(SpeachesServer::new(
            speaches_http.clone(),
            settings.stt_base_url.clone(),
        )),
        voice_server: Arc::new(SpeachesServer::new(
            speaches_http,
            settings.tts_base_url.clone(),
        )),
        files,
        defaults: SpeechSettings {
            stt_model: settings.stt_model.clone(),
            stt_engine: settings.stt_backend,
            stt_gpu_model: settings.stt_gpu_model.clone(),
            tts_model: settings.tts_model.clone(),
            tts_voice: settings.tts_voice.clone(),
            tts_speed: settings.tts_speed,
            max_turn_s: i64::from(settings.max_turn_s),
        },
        gpu_stt: Some(Arc::new(WhisperCppSpeechToText::new(
            http_client::long_answers_without_redirects(
                true,
                Duration::from_secs(whispercpp::CONNECT_TIMEOUT_S),
            ),
            settings.stt_gpu_base_url.clone(),
            settings.stt_gpu_models_root.clone(),
        ))),
        clock: clock(),
        mode: SpeechMode::Services,
        models_changed: None,
    }))
}
