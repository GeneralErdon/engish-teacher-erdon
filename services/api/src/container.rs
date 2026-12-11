//! Dependency wiring: the only place where ports are bound to adapters. This is the Docker and
//! development wiring of the Python `container.py`; local mode arrives in milestone 4.

use std::sync::Arc;
use std::time::{Duration, Instant};

use vt_contracts::learner::LearnerProfile;
use vt_contracts::speech::{SpeechMode, SpeechSettings};

use crate::adapters::chat_factory::HttpChatModelFactory;
use crate::adapters::hf_download::Hub;
use crate::adapters::http_client;
use crate::adapters::model_files::HfModelFiles;
use crate::adapters::openai_stt::OpenAiSpeechToText;
use crate::adapters::openai_tts::{OpenAiTextToSpeech, TtsOptions};
use crate::adapters::os_keyring::usable_keyring;
use crate::adapters::secret_key::{SecretKeyError, load_master_key};
use crate::adapters::speaches::SpeachesServer;
use crate::adapters::sql::database::{Database, DatabaseError, open_database};
use crate::adapters::sql::learner_profile::SqlLearnerProfileRepository;
use crate::adapters::sql::llm_config::SqlLlmConfigRepository;
use crate::adapters::sql::speech_settings::SqlSpeechSettingsRepository;
use crate::adapters::whispercpp::{self, WhisperCppSpeechToText};
use crate::config::Settings;
use crate::domain::llm::environment_config;
use crate::domain::speech::single_file_repos;
use crate::ports::notebook::SessionNotebook;
use crate::ports::speech::ModelFiles;
use crate::secret::Secret;
use crate::services::learner::LearnerService;
use crate::services::llm::{LlmDeps, LlmService, new_id};
use crate::services::provider_gate::ProviderGate;
use crate::services::session_notebook::GateOnlyNotebook;
use crate::services::speech::{SpeechDeps, SpeechService};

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
    /// The learning folder as conversations see it (milestone 2's stand-in on `gate`).
    pub notebook: Arc<dyn SessionNotebook>,
}

/// What [`build_container`] opened (the database, the HTTP clients), closed when dropped.
pub struct Resources {
    database: Arc<Database>,
    speech: Arc<SpeechService>,
}

impl Resources {
    /// Stops what still runs in the background (a model download) and waits for its cleanup:
    /// the shutdown's step before the resources are dropped.
    pub async fn close(&self) {
        self.speech.close().await;
    }
}

impl Drop for Resources {
    /// Without [`Resources::close`] (the api dropped), a running download is aborted: its files'
    /// drop guard removes what it wrote.
    fn drop(&mut self) {
        self.speech.abort_download();
        self.database.close();
    }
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

/// Opens the database (master key first, on a blocking thread) and builds the services.
///
/// # Errors
/// The master key or the database cannot be used.
///
/// # Panics
/// When opening panicked (the panic goes on).
pub async fn build_container(
    settings: &Settings,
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
    let gate = Arc::new(ProviderGate::new());
    let notebook = Arc::new(GateOnlyNotebook::new(Arc::clone(&gate)));
    let container = Container {
        llm: Arc::new(llm),
        learner: Arc::new(learner),
        speech: Arc::clone(&speech),
        gate,
        notebook,
    };
    Ok((Arc::new(container), Resources { database, speech }))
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
