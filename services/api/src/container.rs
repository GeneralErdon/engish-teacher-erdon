//! Dependency wiring: the only place where ports are bound to adapters. This is the Docker and
//! development wiring of the Python `container.py`; local mode arrives in milestone 4.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use vt_contracts::learner::LearnerProfile;
use vt_contracts::speech::{SpeechMode, SpeechSettings};

use crate::adapters::chat_factory::HttpChatModelFactory;
use crate::adapters::folder_browser::LocalFolderBrowser;
use crate::adapters::hf_download::Hub;
use crate::adapters::home::OsHomes;
use crate::adapters::http_client;
use crate::adapters::local_folder::LocalFolderStore;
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
use crate::adapters::whispercpp::{self, WhisperCppSpeechToText};
use crate::config::Settings;
use crate::domain::llm::environment_config;
use crate::domain::speech::single_file_repos;
use crate::ports::notebook::{
    FolderStore, FolderStoreFactory, Homes, NotebookSettingsRepository, ProviderWait,
};
use crate::ports::speech::ModelFiles;
use crate::pydatetime::system_zone;
use crate::secret::Secret;
use crate::services::engines::EngineSupervisor;
use crate::services::folder_cache::FolderCache;
use crate::services::learner::LearnerService;
use crate::services::library::{LibraryService, LibraryWorker};
use crate::services::llm::{LlmDeps, LlmService, new_id};
use crate::services::local_models::LocalModelsService;
use crate::services::notebook::{
    NoteTaker, NotebookDeps, NotebookService, Running, absolute, expand_user,
};
use crate::services::notebook_worker::{NotebookWorker, WRITES_GRACE, WorkerDeps};
use crate::services::provider_gate::ProviderGate;
use crate::services::setup::SetupService;
use crate::services::speech::{SpeechDeps, SpeechService};
use crate::services::system::SystemService;

/// Per read for the speech servers (the first sentence loads the voice model if the server
/// unloaded it), as Python's `TTS_TIMEOUT_S`.
const SPEECH_TIMEOUT: Duration = Duration::from_secs(30);

/// The services the routes use. Later milestones add theirs.
pub struct Container {
    pub llm: Arc<LlmService>,
    pub learner: Arc<LearnerService>,
    pub speech: Arc<SpeechService>,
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
}

impl Resources {
    /// Stops a model download and waits for its cleanup, for up to [`WRITES_GRACE`]: the
    /// shutdown runs it with `notebook.close()`, before the resources are dropped.
    pub async fn close(&self) {
        if tokio::time::timeout(WRITES_GRACE, self.speech.close())
            .await
            .is_err()
        {
            tracing::warn!("The model download did not stop in time; it is aborted.");
        }
    }
}

impl Drop for Resources {
    /// Without [`Resources::close`] (the api dropped), a running download is aborted (its files'
    /// drop guard removes what it wrote), and so are the note-taker and its recovery.
    fn drop(&mut self) {
        self.running.take();
        self.speech.abort_download();
        self.database.close();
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
    overrides: Overrides,
) -> Result<(Arc<Container>, Resources), StartError> {
    let opening = settings.clone();
    let database = tokio::task::spawn_blocking(move || open(&opening))
        .await
        .unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic()))?;

    let chat_models = Arc::new(HttpChatModelFactory::new(http_client::client(true), None));
    let environment = environment_config(
        settings.llm_provider,
        settings.llm_base_url.as_str(),
        &settings.llm_model,
        settings.llm_api_key.clone(),
        None,
    );
    let llm = LlmService::new(LlmDeps {
        repository: Arc::new(SqlLlmConfigRepository::new(Arc::clone(&database))),
        chat_models,
        environment,
        new_id: Arc::new(new_id),
        warm_up: None,
    });
    let learner = LearnerService::new(
        Arc::new(SqlLearnerProfileRepository::new(Arc::clone(&database))),
        LearnerProfile {
            level: settings.learner_level,
            explanations: settings.learner_explanations,
        },
        settings.learner_l1.clone(),
    );
    let speech = match speech_service(settings, &database).await {
        Ok(speech) => speech,
        Err(error) => {
            database.close();
            return Err(error);
        }
    };
    let mut resources = Resources {
        database: Arc::clone(&database),
        speech: Arc::clone(&speech),
        running: None,
    };
    let llm = Arc::new(llm);
    let learner = Arc::new(learner);
    let gate = Arc::new(ProviderGate::new());
    // Dropped on an error, the resources close the database again.
    let (notebook, library) = learning(settings, &database, &llm, &learner, &gate, overrides)
        .map_err(StartError::NotesDir)?;
    resources.running = Some(notebook.start().await);
    let container = Container {
        llm,
        learner,
        speech,
        gate,
        notebook,
        library,
        engines: None,
        system: None,
        setup: None,
        local_models: None,
    };
    Ok((Arc::new(container), resources))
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

/// The speech service as `container.py`'s `_services` wires it: Speaches, OpenAI-compatible
/// speech and whisper.cpp are servers of their own, and the models folder is managed when
/// `VT_SPEECH_MODELS_DIR` is set. Local mode wires the same until milestone 4, without the
/// models folder (its cleanup would delete the app's resumable partials).
async fn speech_service(
    settings: &Settings,
    database: &Arc<Database>,
) -> Result<Arc<SpeechService>, StartError> {
    let files: Option<Arc<dyn ModelFiles>> = match &settings.speech_models_dir {
        Some(folder) if !settings.local() => {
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
        _ => None,
    };
    // Speaches and whisper.cpp follow no redirect, as Python's httpx clients did not; the
    // OpenAI SDK's speech clients did.
    let speaches_http = http_client::without_redirects(true, SPEECH_TIMEOUT);
    let started = Instant::now();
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
        clock: Arc::new(move || started.elapsed().as_secs_f64()),
        mode: SpeechMode::Services,
        models_changed: None,
    }))
}
