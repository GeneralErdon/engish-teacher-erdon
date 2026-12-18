//! The learning folder, as `services/notebook.py` keeps it: its settings, the note a conversation
//! leaves when it ends, the tutor's memory, the learner's material requests and the status
//! Settings shows. The note-taking itself (models, files beyond the note) is the worker's; this
//! service hands it the jobs.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, FixedOffset};
use tokio::task::{AbortHandle, JoinHandle};
use tokio_util::sync::CancellationToken;
use tracing::instrument::WithSubscriber as _;
use vt_contracts::library::FolderListing;
use vt_contracts::notebook::{FailedRequestView, FolderSource, NotebookSettings, NotebookView};

use crate::config::python_path;
use crate::domain::notebook::frontmatter::FrontMatterError;
use crate::domain::notebook::memory::memory_block;
use crate::domain::notebook::mistakes::key_counts;
use crate::domain::notebook::paths::{
    PROGRESS_FILE, RelPath, SESSIONS_DIR, STATE_FILE, session_path,
};
use crate::domain::notebook::progress::read_progress;
use crate::domain::notebook::session::{
    NoteStatus, SessionMeta, SessionRecord, render_session_note,
};
use crate::domain::notebook::state::{
    NotebookState, QueuedRequest, RequestSource, dump_state, parse_state,
};
use crate::ports::StorageError;
use crate::ports::notebook::{
    Expected, FolderBrowser, FolderError, FolderNotListable, FolderStore, FolderStoreFactory,
    Homes, NotebookSettingsRepository, SessionNotebook,
};
use crate::services::folder_cache::FolderCache;
use crate::services::provider_gate::ProviderGate;

/// How long the api's start waits for pending notes to be queued; past it they are queued in the
/// background (a sleeping network share).
pub const RECOVERY_WAIT: Duration = Duration::from_secs(1);

/// Fresh names tried for a note when the one chosen appears in the meantime.
const NAME_ATTEMPTS: usize = 20;

/// What stops a note-taker job or the recovery. `Display` is Python's `str(error)`.
#[derive(Debug, thiserror::Error)]
pub enum JobError {
    #[error(transparent)]
    Folder(#[from] FolderError),
    #[error(transparent)]
    Storage(#[from] StorageError),
    /// A front matter that cannot be written outside the Notes pass's own steps.
    #[error(transparent)]
    FrontMatter(#[from] FrontMatterError),
}

/// What the service needs from the note-taking worker.
#[async_trait]
pub trait NoteTaker: Send + Sync {
    fn last_error(&self) -> Option<String>;

    fn state_rebuilt(&self) -> bool;

    fn enqueue_notes(&self, root: &Path, path: RelPath);

    fn enqueue_requests(&self, root: &Path);

    /// Queues what an earlier run left pending in the folder `root`.
    async fn recover(&self, root: &Path) -> Result<(), JobError>;

    /// The worker's loop, until `stop` fires.
    async fn run(self: Arc<Self>, stop: CancellationToken);
}

/// Why a request of the service was refused.
#[derive(Debug, thiserror::Error)]
pub enum NotebookError {
    /// The folder cannot be used: not absolute, or not creatable and writable (422).
    #[error("{0}")]
    InvalidFolder(String),
    /// No failed request has this id (404).
    #[error("No failed request with id {0}.")]
    UnknownRequest(String),
    #[error(transparent)]
    Folder(#[from] FolderError),
    #[error(transparent)]
    NotListable(#[from] FolderNotListable),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

/// What the service is built from.
#[derive(Clone)]
pub struct NotebookDeps {
    pub repository: Arc<dyn NotebookSettingsRepository>,
    pub folders: FolderStoreFactory,
    pub default_folder: PathBuf,
    pub worker: Arc<dyn NoteTaker>,
    pub gate: Arc<ProviderGate>,
    pub now: Arc<dyn Fn() -> DateTime<FixedOffset> + Send + Sync>,
    pub new_id: Arc<dyn Fn() -> String + Send + Sync>,
    /// Held by whoever changes `state.json` (this service and the worker).
    pub state_lock: Arc<tokio::sync::Mutex<()>>,
    /// The read cache every reader of the folder shares.
    pub cache: Arc<FolderCache>,
    pub browser: Option<Arc<dyn FolderBrowser>>,
    pub homes: Arc<dyn Homes>,
    /// The api's working folder, read once at start (ruling: Python read it on each call).
    pub cwd: PathBuf,
}

/// The worker and the recovery a start spawned; dropping it aborts them.
pub struct Running {
    handles: Vec<AbortHandle>,
}

impl Drop for Running {
    fn drop(&mut self) {
        for handle in &self.handles {
            handle.abort();
        }
    }
}

impl fmt::Debug for Running {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Running")
            .field("tasks", &self.handles.len())
            .finish()
    }
}

#[derive(Default)]
struct Tasks {
    worker: Option<(JoinHandle<()>, CancellationToken)>,
    recovery: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct Status {
    /// The latest note that could not be saved where it belongs.
    error: Option<String>,
    start_error: Option<String>,
}

pub struct NotebookService {
    deps: NotebookDeps,
    status: Mutex<Status>,
    rebuilt: AtomicBool,
    /// Conversations closing together (shutdown, two windows) pick names one at a time.
    saving: tokio::sync::Mutex<()>,
    tasks: Mutex<Tasks>,
}

/// A home as `Path` re-reads it: `expanduser` parses the home it finds again.
fn tidy(home: &Path) -> PathBuf {
    python_path(home)
}

/// `Path(text).expanduser()`, normalised as `Path` writes it; Python's `RuntimeError` text
/// when the home cannot be found. A path that is not UTF-8 is expanded all the same; a user name
/// that is not has no home.
///
/// # Errors
/// "Could not determine home directory." for a `~` or `~name` with no home.
pub fn expand_user(text: impl AsRef<OsStr>, homes: &dyn Homes) -> Result<PathBuf, String> {
    let path = python_path(text);
    let mut parts = path.iter();
    let Some(first) = parts.next() else {
        return Ok(path);
    };
    let Some(name) = first.as_encoded_bytes().strip_prefix(b"~") else {
        return Ok(path);
    };
    let home = if name.is_empty() {
        homes.home()
    } else {
        std::str::from_utf8(name)
            .ok()
            .and_then(|name| homes.user_home(name))
    };
    let Some(home) = home else {
        return Err("Could not determine home directory.".to_owned());
    };
    let mut home = tidy(&home);
    for part in parts {
        home.push(part);
    }
    Ok(home)
}

/// `Path.absolute()`: a relative path taken from the api's working folder `cwd`.
#[must_use]
pub fn absolute(path: &Path, cwd: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else if path == Path::new(".") {
        cwd.to_path_buf()
    } else {
        cwd.join(path)
    }
}

/// `text` ending in exactly one full stop, however the reason it quotes ended.
#[must_use]
pub fn sentence(text: &str) -> String {
    format!("{}.", text.trim_end_matches(['.', ' ']))
}

fn cannot_read(folder: &Path, reason: &str) -> String {
    format!(
        "The learning folder {} cannot be read ({}).",
        folder.display(),
        reason.trim_end_matches(['.', ' '])
    )
}

/// `state.json` and whether it was broken (then a fresh state, to rebuild and report).
///
/// # Errors
/// The store's.
pub async fn read_state(store: &dyn FolderStore) -> Result<(NotebookState, bool), FolderError> {
    let Some(read) = store.read(&RelPath::new(STATE_FILE)).await? else {
        return Ok((NotebookState::default(), false));
    };
    Ok(match parse_state(&read.text) {
        Ok(state) => (state, false),
        Err(_) => (NotebookState::default(), true),
    })
}

/// `state.json`, or a fresh state when it is missing or broken.
///
/// # Errors
/// The store's.
pub async fn load_state(store: &dyn FolderStore) -> Result<NotebookState, FolderError> {
    Ok(read_state(store).await?.0)
}

/// `PathOutsideFolderError` made the folder's unavailability, as `_write_note` does.
fn outside_unavailable(error: FolderError) -> FolderError {
    match error {
        FolderError::Outside(message) => FolderError::Unavailable {
            reason: message.clone(),
            message,
        },
        other => other,
    }
}

/// `_write_note`: the note under a free name in `sessions/`, never over a file that appears in
/// the meantime.
async fn write_note(
    store: &dyn FolderStore,
    record: &SessionRecord,
    text: &str,
) -> Result<RelPath, FolderError> {
    let listed = store
        .list(&RelPath::new(SESSIONS_DIR), false)
        .await
        .map_err(outside_unavailable)?;
    let mut taken: HashSet<String> = listed.iter().map(ToString::to_string).collect();
    for _ in 0..NAME_ATTEMPTS {
        let path = session_path(record.started(), &taken);
        if store
            .write_if_unchanged(&path, text, Expected::Absent)
            .await
            .map_err(outside_unavailable)?
        {
            return Ok(path);
        }
        // Someone wrote that name in the meantime: never overwrite.
        taken.insert(path.to_string());
    }
    let message = "No free name for the note".to_owned();
    Err(FolderError::Unavailable {
        reason: message.clone(),
        message,
    })
}

/// The newest done note's summary; on a tie of start times, the first one (Python's `max`).
fn last_summary(metas: &[SessionMeta]) -> Option<&str> {
    let mut newest: Option<&SessionMeta> = None;
    for meta in metas {
        if meta.notes != NoteStatus::Done || meta.summary.as_deref().is_none_or(str::is_empty) {
            continue;
        }
        if newest.is_none_or(|best| meta.started > best.started) {
            newest = Some(meta);
        }
    }
    newest.and_then(|meta| meta.summary.as_deref())
}

impl NotebookService {
    #[must_use]
    pub fn new(deps: NotebookDeps) -> Arc<Self> {
        Arc::new(Self {
            deps,
            status: Mutex::new(Status::default()),
            rebuilt: AtomicBool::new(false),
            saving: tokio::sync::Mutex::new(()),
            tasks: Mutex::new(Tasks::default()),
        })
    }

    fn status(&self) -> MutexGuard<'_, Status> {
        self.status.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn tasks(&self) -> MutexGuard<'_, Tasks> {
        self.tasks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set_error(&self, error: Option<String>) {
        self.status().error = error;
    }

    /// The lock whoever changes `state.json` holds.
    #[must_use]
    pub fn state_lock(&self) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(&self.deps.state_lock)
    }

    /// The read cache every reader of the folder shares.
    #[must_use]
    pub fn cache(&self) -> Arc<FolderCache> {
        Arc::clone(&self.deps.cache)
    }

    async fn saved_folder(&self) -> Result<Option<PathBuf>, StorageError> {
        let settings = self.deps.repository.load().await?;
        Ok(settings
            .and_then(|settings| settings.folder)
            .filter(|folder| !folder.is_empty())
            .map(|folder| python_path(&folder)))
    }

    async fn folder(&self) -> Result<PathBuf, StorageError> {
        Ok(self
            .saved_folder()
            .await?
            .unwrap_or_else(|| self.deps.default_folder.clone()))
    }

    /// The folder in use: the saved one, else `VT_NOTES_DIR`.
    ///
    /// # Errors
    /// The settings database's.
    pub async fn store(&self) -> Result<Arc<dyn FolderStore>, StorageError> {
        Ok((self.deps.folders)(&self.folder().await?))
    }

    /// Whether material is made unasked.
    ///
    /// # Errors
    /// The settings database's.
    pub async fn auto_material(&self) -> Result<bool, StorageError> {
        let settings = self.deps.repository.load().await?;
        Ok(settings.is_some_and(|settings| settings.auto_material))
    }

    fn expand_user(&self, text: &str) -> Result<PathBuf, String> {
        expand_user(text, &*self.deps.homes)
    }

    fn absolute(&self, path: &Path) -> PathBuf {
        absolute(path, &self.deps.cwd)
    }

    /// `_absolute_folder`: `~` is the api user's home; anything still relative is refused.
    fn absolute_folder(&self, folder: &str) -> Result<PathBuf, NotebookError> {
        let path = self.expand_user(folder).map_err(|error| {
            NotebookError::InvalidFolder(sentence(&format!("The folder cannot be used: {error}")))
        })?;
        if !path.is_absolute() {
            return Err(NotebookError::InvalidFolder(
                "The folder must be an absolute path.".to_owned(),
            ));
        }
        Ok(path)
    }

    /// Saves the settings, the folder made and checked first.
    ///
    /// # Errors
    /// `InvalidFolder` for a folder that cannot be used, the settings database's.
    pub async fn save(&self, settings: NotebookSettings) -> Result<NotebookView, NotebookError> {
        let folder = match settings.folder.as_deref() {
            Some(folder) => {
                let path = self.absolute_folder(folder)?;
                match (self.deps.folders)(&path).ensure().await {
                    Ok(()) => {}
                    Err(FolderError::Unavailable { message, .. }) => {
                        return Err(NotebookError::InvalidFolder(message));
                    }
                    Err(other) => return Err(other.into()),
                }
                Some(path.to_string_lossy().into_owned())
            }
            None => None,
        };
        self.deps
            .repository
            .save(&NotebookSettings {
                folder,
                auto_material: settings.auto_material,
            })
            .await?;
        Ok(self.view().await?)
    }

    /// What Settings shows.
    ///
    /// # Errors
    /// The settings database's.
    pub async fn view(&self) -> Result<NotebookView, StorageError> {
        let saved = self.saved_folder().await?;
        let folder = saved
            .clone()
            .unwrap_or_else(|| self.deps.default_folder.clone());
        let store = (self.deps.folders)(&folder);
        let mut pending_notes = 0;
        let mut state = NotebookState::default();
        let mut unreadable = None;
        let read: Result<(), FolderError> = async {
            let metas = self.deps.cache.session_metas(&*store).await?;
            pending_notes = metas
                .iter()
                .filter(|meta| meta.notes == NoteStatus::Pending)
                .count();
            state = load_state(&*store).await?;
            Ok(())
        }
        .await;
        match read {
            Ok(()) => {}
            Err(FolderError::Unavailable { reason, .. }) => {
                unreadable = Some(cannot_read(&folder, &reason));
            }
            Err(other) => unreadable = Some(cannot_read(&folder, &other.to_string())),
        }
        let auto_material = self.auto_material().await?;
        let (error, start_error) = {
            let status = self.status();
            (status.error.clone(), status.start_error.clone())
        };
        Ok(NotebookView {
            folder: folder.to_string_lossy().into_owned(),
            folder_source: if saved.is_some() {
                FolderSource::Saved
            } else {
                FolderSource::Environment
            },
            auto_material,
            pending_notes: i64::try_from(pending_notes).unwrap_or(i64::MAX),
            pending_requests: i64::try_from(state.requests.len()).unwrap_or(i64::MAX),
            failed_requests: state
                .failed
                .iter()
                .map(|failed| FailedRequestView {
                    id: failed.id.clone(),
                    text: failed.text.clone(),
                    error: failed.error.clone(),
                })
                .collect(),
            last_error: error
                .or(unreadable)
                .or(start_error)
                .or_else(|| self.deps.worker.last_error()),
            state_rebuilt: self.rebuilt.load(Ordering::SeqCst) || self.deps.worker.state_rebuilt(),
        })
    }

    /// Folders on the machine that runs the api, for choosing the learning folder: inside
    /// `path`, or else the folder in use, or else the api user's home.
    ///
    /// # Errors
    /// `NotListable` for a path that is not a readable folder (or no browser), the settings
    /// database's.
    pub async fn folders(&self, path: Option<&str>) -> Result<FolderListing, NotebookError> {
        let Some(browser) = &self.deps.browser else {
            let shown = python_path(path.filter(|path| !path.is_empty()).unwrap_or("."));
            return Err(
                FolderNotListable::new(&shown, "Browsing folders is not available.").into(),
            );
        };
        let (place, parent, names) = if let Some(path) = path {
            let browsable = self
                .expand_user(path)
                .map(|expanded| self.absolute(&expanded))
                .map_err(|error| FolderNotListable::new(&python_path(path), &error))?;
            browser.listing(&browsable).await?
        } else {
            let folder = self.absolute(&self.folder().await?);
            match browser.listing(&folder).await {
                Ok(listed) => listed,
                Err(error) => match self.deps.homes.home() {
                    Some(home) => browser.listing(&tidy(&home)).await?,
                    None => return Err(error.into()),
                },
            }
        };
        Ok(FolderListing {
            path: place.to_string_lossy().into_owned(),
            parent: parent.map(|parent| parent.to_string_lossy().into_owned()),
            folders: names,
        })
    }

    /// Queues a material request from the learner.
    ///
    /// # Errors
    /// The folder's, the settings database's.
    pub async fn request_material(&self, text: &str) -> Result<NotebookView, NotebookError> {
        let store = self.store().await?;
        {
            let _changing = self.deps.state_lock.lock().await;
            let (mut state, broken) = read_state(&*store).await?;
            if broken {
                tracing::warn!("{STATE_FILE} was broken: rebuilt to queue a request");
                self.rebuilt.store(true, Ordering::SeqCst);
            }
            state.requests.push(QueuedRequest {
                id: (self.deps.new_id)(),
                text: text.to_owned(),
                source: RequestSource::Api,
                attempts: 0,
                error: None,
            });
            store
                .write(&RelPath::new(STATE_FILE), &dump_state(&state))
                .await?;
        }
        self.deps.worker.enqueue_requests(store.root());
        Ok(self.view().await?)
    }

    /// Drops a failed request.
    ///
    /// # Errors
    /// `UnknownRequest` when no failed request has `id`; the folder's, the database's.
    pub async fn dismiss(&self, id: &str) -> Result<NotebookView, NotebookError> {
        let store = self.store().await?;
        {
            let _changing = self.deps.state_lock.lock().await;
            let mut state = load_state(&*store).await?;
            let before = state.failed.len();
            state.failed.retain(|failed| failed.id != id);
            if state.failed.len() == before {
                return Err(NotebookError::UnknownRequest(id.to_owned()));
            }
            store
                .write(&RelPath::new(STATE_FILE), &dump_state(&state))
                .await?;
        }
        Ok(self.view().await?)
    }

    /// Queues what an earlier run left pending, then lets the worker run; waits for the first
    /// part up to [`RECOVERY_WAIT`]. A second start runs no second worker.
    pub async fn start(self: &Arc<Self>) -> Running {
        let (running, done) = {
            let mut tasks = self.tasks();
            if tasks
                .worker
                .as_ref()
                .is_some_and(|(handle, _)| !handle.is_finished())
            {
                return Running {
                    handles: Vec::new(),
                };
            }
            let (finished, done) = tokio::sync::oneshot::channel::<()>();
            let this = Arc::clone(self);
            let recovery = tokio::spawn(
                async move {
                    this.recover().await;
                    let _ = finished.send(());
                }
                .with_current_subscriber(),
            );
            let stop = CancellationToken::new();
            let worker = tokio::spawn(
                Arc::clone(&self.deps.worker)
                    .run(stop.clone())
                    .with_current_subscriber(),
            );
            let running = Running {
                handles: vec![recovery.abort_handle(), worker.abort_handle()],
            };
            tasks.recovery = Some(recovery);
            tasks.worker = Some((worker, stop));
            (running, done)
        };
        // Usually at once.
        let _ = tokio::time::timeout(RECOVERY_WAIT, done).await;
        running
    }

    async fn recover(&self) {
        let outcome = match self.folder().await {
            Ok(folder) => self
                .deps
                .worker
                .recover(&folder)
                .await
                .map_err(|error| error.to_string()),
            Err(error) => Err(error.to_string()),
        };
        if let Err(error) = outcome {
            // The api still runs: Settings is where to fix the folder.
            tracing::warn!("Pending notes could not be queued at start: {error}");
            self.status().start_error = Some(sentence(&format!(
                "Pending notes could not be queued at start: {error}"
            )));
        }
    }

    /// Aborts the recovery, then stops the worker and waits for it. Harmless before a start, or
    /// twice.
    pub async fn close(&self) {
        let (recovery, worker) = {
            let mut tasks = self.tasks();
            (tasks.recovery.take(), tasks.worker.take())
        };
        if let Some(recovery) = recovery {
            recovery.abort();
            let _ = recovery.await;
        }
        if let Some((worker, stop)) = worker {
            stop.cancel();
            let _ = worker.await;
        }
    }

    async fn save_session_now(&self, record: &SessionRecord) -> Result<(), FolderError> {
        let text = render_session_note(record, (self.deps.now)());
        let default = &self.deps.default_folder;
        let saved = match self.saved_folder().await {
            Ok(saved) => saved,
            Err(error) => {
                // The settings database: the note still has a home.
                tracing::warn!("The saved learning folder could not be read: {error}");
                let path = write_note(&*(self.deps.folders)(default), record, &text).await?;
                self.set_error(Some(format!(
                    "The saved settings could not be read ({}); the note was saved in {}.",
                    error.to_string().trim_end_matches(['.', ' ']),
                    default.display()
                )));
                self.deps.worker.enqueue_notes(default, path);
                return Ok(());
            }
        };
        let mut folder = saved.clone().unwrap_or_else(|| default.clone());
        let path = match write_note(&*(self.deps.folders)(&folder), record, &text).await {
            Ok(path) => {
                self.set_error(None);
                path
            }
            Err(FolderError::Unavailable { message, reason }) => {
                // Compared as spelled, as Python compares paths (`//srv` is not `/srv`).
                let Some(saved) = saved.filter(|saved| saved.as_os_str() != default.as_os_str())
                else {
                    tracing::warn!(
                        "A conversation could not be saved in {}: {message}",
                        folder.display()
                    );
                    self.set_error(Some(sentence(&format!(
                        "A conversation could not be saved: {reason}"
                    ))));
                    return Ok(());
                };
                let path = match write_note(&*(self.deps.folders)(default), record, &text).await {
                    Ok(path) => path,
                    Err(FolderError::Unavailable {
                        message: fallback,
                        reason: fallback_reason,
                    }) => {
                        tracing::warn!(
                            "A conversation could not be saved in {} nor {}: {fallback}",
                            saved.display(),
                            default.display()
                        );
                        self.set_error(Some(sentence(&format!(
                            "A conversation could not be saved: {fallback_reason}"
                        ))));
                        return Ok(());
                    }
                    Err(other) => return Err(other),
                };
                tracing::warn!(
                    "{} could not be written ({message}); saved in {}",
                    saved.display(),
                    default.display()
                );
                self.set_error(Some(format!(
                    "The learning folder {} could not be written ({}); the note was saved in {} \
                     instead.",
                    saved.display(),
                    reason.trim_end_matches(['.', ' ']),
                    default.display()
                )));
                folder.clone_from(default);
                path
            }
            Err(other) => return Err(other),
        };
        self.deps.worker.enqueue_notes(&folder, path);
        Ok(())
    }

    async fn memory_now(&self) -> Result<String, String> {
        let store = self.store().await.map_err(|error| error.to_string())?;
        let read = store
            .read(&RelPath::new(PROGRESS_FILE))
            .await
            .map_err(|error| error.to_string())?;
        let progress = match read {
            None => None,
            Some(read) => match read_progress(Some(&read.text)) {
                Ok(progress) => Some(progress),
                // An exception Python let past `read_progress` ends the memory.
                Err(error) if error.escaped => return Err(error.to_string()),
                Err(_) => None,
            },
        };
        let metas = self
            .deps
            .cache
            .session_metas(&*store)
            .await
            .map_err(|error| error.to_string())?;
        Ok(memory_block(
            progress.as_ref(),
            &key_counts(&metas),
            last_summary(&metas),
        ))
    }
}

#[async_trait]
impl SessionNotebook for NotebookService {
    async fn memory(&self) -> String {
        // Never stop a conversation from starting.
        self.memory_now().await.unwrap_or_else(|error| {
            tracing::warn!("The tutor starts without the learning folder's memory: {error}");
            String::new()
        })
    }

    async fn save_session(&self, record: SessionRecord) {
        if record.turns().is_empty() {
            return;
        }
        let _saving = self.saving.lock().await;
        if let Err(error) = self.save_session_now(&record).await {
            // The conversation is over; nothing may surface there.
            tracing::error!("A conversation could not be saved: {error}");
            self.set_error(Some(sentence(&format!(
                "A conversation could not be saved: {error}"
            ))));
        }
    }

    fn conversation_opened(&self, provider_id: &str) {
        self.deps.gate.opened(provider_id);
    }

    fn conversation_closed(&self, provider_id: &str) {
        self.deps.gate.closed(provider_id);
    }
}
