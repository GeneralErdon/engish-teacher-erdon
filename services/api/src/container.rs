//! Dependency wiring: the only place where ports are bound to adapters. This is the Docker and
//! development wiring of the Python `container.py`; local mode arrives in milestone 4.

use std::sync::Arc;

use vt_contracts::learner::LearnerProfile;

use crate::adapters::chat_factory::HttpChatModelFactory;
use crate::adapters::http_client;
use crate::adapters::os_keyring::usable_keyring;
use crate::adapters::secret_key::{SecretKeyError, load_master_key};
use crate::adapters::sql::database::{Database, DatabaseError, open_database};
use crate::adapters::sql::learner_profile::SqlLearnerProfileRepository;
use crate::adapters::sql::llm_config::SqlLlmConfigRepository;
use crate::config::Settings;
use crate::domain::llm::environment_config;
use crate::ports::notebook::SessionNotebook;
use crate::secret::Secret;
use crate::services::learner::LearnerService;
use crate::services::llm::{LlmDeps, LlmService, new_id};
use crate::services::provider_gate::ProviderGate;
use crate::services::session_notebook::GateOnlyNotebook;

/// The services the routes use. Later milestones add theirs.
pub struct Container {
    pub llm: Arc<LlmService>,
    pub learner: Arc<LearnerService>,
    /// Keeps the note-taker off a provider a conversation is using.
    pub gate: Arc<ProviderGate>,
    /// The learning folder as conversations see it (milestone 2's stand-in on `gate`).
    pub notebook: Arc<dyn SessionNotebook>,
}

/// What [`build_container`] opened (the database, the HTTP clients), closed when dropped.
pub struct Resources {
    database: Arc<Database>,
}

impl Drop for Resources {
    fn drop(&mut self) {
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
    let gate = Arc::new(ProviderGate::new());
    let notebook = Arc::new(GateOnlyNotebook::new(Arc::clone(&gate)));
    let container = Container {
        llm: Arc::new(llm),
        learner: Arc::new(learner),
        gate,
        notebook,
    };
    Ok((Arc::new(container), Resources { database }))
}
