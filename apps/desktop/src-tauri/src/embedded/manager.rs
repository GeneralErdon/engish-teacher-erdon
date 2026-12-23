//! The api inside the phone app: started, stopped and switched as Settings → Backend asks, one
//! switch at a time, so two apis never share the database.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use vt_api::config::LogLevel;
use vt_api::container::Overrides;
use vt_api::logs::LogGuard;
use vt_api::server::RunningApi;
use vt_device_speech::ModelSource;
use vt_device_speech::models::device_speech;

use crate::backend::choice::{self, SavedChoice};
use crate::backend::state::{Choice, LocalBackend, State};

use super::key::{self, KeyVault, MasterKey};
use super::settings::embedded_settings;

/// What the learner reads when the saved master key could not be opened.
const REPLACED: &str = "This phone's saved settings could not be unlocked, so they were reset: \
                        enter your AI provider's key again. Your notes are kept.";

/// How long the api gets to end the open conversation (and write its note) when it stops.
const STOP_GRACE: Duration = Duration::from_secs(14);

/// The api's logger, installed by the first start for the life of the process.
static LOGGER: OnceLock<Option<LogGuard>> = OnceLock::new();

/// The phone's backend: the api it runs, and what the UI is told about it.
pub struct EmbeddedManager {
    data_dir: PathBuf,
    choice_file: PathBuf,
    vault: Arc<dyn KeyVault>,
    emit: Box<dyn Fn(&LocalBackend) + Send + Sync>,
    models: Arc<dyn ModelSource>,
    backend: Mutex<LocalBackend>,
    /// The running api. Held for a whole switch: a start never overlaps the stop before it.
    api: tokio::sync::Mutex<Option<RunningApi>>,
}

impl EmbeddedManager {
    /// The manager for the data folder `data_dir` and the saved choice in `choice_file`; `emit`
    /// tells the UI each change. The api speaks and listens with `models`. Until [`start`](Self::start) runs, "This phone" reads as
    /// starting, since it is about to.
    #[must_use]
    pub fn new(
        data_dir: PathBuf,
        choice_file: PathBuf,
        vault: Arc<dyn KeyVault>,
        emit: Box<dyn Fn(&LocalBackend) + Send + Sync>,
        models: Arc<dyn ModelSource>,
    ) -> Self {
        let saved = saved_choice(&choice_file);
        let backend = LocalBackend {
            state: if saved.choice == Choice::ThisPhone {
                State::Starting
            } else {
                State::Off
            },
            choice: saved.choice,
            server: saved.server,
            url: None,
            message: None,
            log_dir: data_dir.join("logs").to_string_lossy().into_owned(),
            token: None,
        };
        Self {
            data_dir,
            choice_file,
            vault,
            emit,
            models,
            backend: Mutex::new(backend),
            api: tokio::sync::Mutex::new(None),
        }
    }

    /// At launch: the api starts, unless another server is the saved choice.
    pub async fn start(&self) {
        let mut api = self.api.lock().await;
        let saved = saved_choice(&self.choice_file);
        if saved.choice == Choice::ThisPhone {
            self.run(&mut api).await;
        } else {
            self.announce(|backend| off(backend, saved.server));
        }
    }

    /// Settings → Backend, "This phone": saved for the next launch, and the api starts unless it
    /// already runs.
    pub async fn use_this_phone(&self) -> LocalBackend {
        let mut api = self.api.lock().await;
        let saved = SavedChoice {
            choice: Choice::ThisPhone,
            server: None,
        };
        if let Err(error) = choice::save(&self.choice_file, &saved) {
            tracing::warn!("The backend choice could not be saved: {error}");
        }
        self.run(&mut api).await;
        self.current()
    }

    /// Settings → Backend, another server: saved for the next launch, and the api stops.
    ///
    /// # Errors
    /// The choice cannot be saved; nothing changes then.
    pub async fn use_another_server(&self, server: String) -> Result<LocalBackend, String> {
        let mut api = self.api.lock().await;
        let saved = SavedChoice {
            choice: Choice::AnotherServer,
            server: Some(server),
        };
        choice::save(&self.choice_file, &saved).map_err(|error| error.to_string())?;
        stop(&mut api).await;
        self.announce(|backend| off(backend, saved.server));
        Ok(self.current())
    }

    /// The Failed screen's "Try again": the api stops and starts again, on "This phone".
    pub async fn restart(&self) -> LocalBackend {
        let mut api = self.api.lock().await;
        if self.current().choice == Choice::ThisPhone {
            stop(&mut api).await;
            self.run(&mut api).await;
        }
        self.current()
    }

    /// The backend as the UI sees it now.
    #[must_use]
    pub fn current(&self) -> LocalBackend {
        self.backend().clone()
    }

    /// Where the api writes its log.
    #[must_use]
    pub fn log_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }

    /// Starts the api unless it already runs; the UI hears "starting", then "ready" or "failed".
    async fn run(&self, api: &mut Option<RunningApi>) {
        if api.is_some() {
            return;
        }
        self.announce(|backend| {
            backend.choice = Choice::ThisPhone;
            backend.state = State::Starting;
            backend.server = None;
            backend.url = None;
            backend.token = None;
            backend.message = None;
        });
        match self.launch().await {
            Ok(Launched {
                running,
                token,
                message,
            }) => {
                let url = format!("http://{}", running.local_addr());
                *api = Some(running);
                self.announce(|backend| {
                    backend.state = State::Ready;
                    backend.url = Some(url);
                    backend.token = Some(token);
                    backend.message = message;
                });
            }
            Err(message) => self.announce(|backend| {
                backend.state = State::Failed;
                backend.message = Some(message);
            }),
        }
    }

    async fn launch(&self) -> Result<Launched, String> {
        std::fs::create_dir_all(&self.data_dir)
            .map_err(|error| format!("The app's data folder could not be made: {error}"))?;
        install_logger(&self.log_dir());
        let master = key::master_key(&self.data_dir, self.vault.as_ref())
            .map_err(|error| format!("This phone's key could not be opened or made: {error}"))?;
        let message = matches!(master, MasterKey::Replaced { .. }).then(|| REPLACED.to_owned());
        let token = key::new_token();
        let shown = token.expose().to_owned();
        let settings = embedded_settings(&self.data_dir, master.into_key(), token);
        let overrides = Overrides {
            device_speech: Some(device_speech(&self.models)),
            ..Overrides::default()
        };
        let running = vt_api::server::start_with(settings, overrides)
            .await
            .map_err(|error| format!("The tutor could not start: {error}"))?;
        Ok(Launched {
            running,
            token: shown,
            message,
        })
    }

    /// Changes what the UI sees, then tells it.
    fn announce(&self, change: impl FnOnce(&mut LocalBackend)) {
        let backend = {
            let mut backend = self.backend();
            change(&mut backend);
            backend.clone()
        };
        (self.emit)(&backend);
    }

    fn backend(&self) -> MutexGuard<'_, LocalBackend> {
        self.backend.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A started api and what the UI learns with it.
struct Launched {
    running: RunningApi,
    token: String,
    message: Option<String>,
}

/// The saved choice; on the phone, anything but another server is this phone.
fn saved_choice(choice_file: &Path) -> SavedChoice {
    let saved = choice::load(choice_file, Choice::ThisPhone);
    match saved.choice {
        Choice::AnotherServer => saved,
        Choice::ThisComputer | Choice::ThisPhone => SavedChoice {
            choice: Choice::ThisPhone,
            server: None,
        },
    }
}

fn off(backend: &mut LocalBackend, server: Option<String>) {
    backend.choice = Choice::AnotherServer;
    backend.state = State::Off;
    backend.server = server;
    backend.url = None;
    backend.token = None;
    backend.message = None;
}

/// Stops the api, if it runs: its open conversation ends and writes its note.
async fn stop(api: &mut Option<RunningApi>) {
    if let Some(running) = api.take()
        && let Err(error) = running
            .shutdown_by(tokio::time::Instant::now() + STOP_GRACE)
            .await
    {
        tracing::warn!("The tutor did not stop cleanly: {error}");
    }
}

/// The api's log (`api.log` in `log_dir`), once per process.
fn install_logger(log_dir: &Path) {
    LOGGER.get_or_init(|| {
        vt_api::logs::init(Some(log_dir), LogLevel::Info)
            .inspect_err(|error| eprintln!("voice-tutor: the api cannot log: {error}"))
            .ok()
    });
}
