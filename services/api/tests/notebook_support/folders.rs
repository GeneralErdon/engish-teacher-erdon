//! Learning folders, settings, homes and a folder browser for the notebook service's tests (Task
//! 13, then the library's):
//! - `Folders`: a `FolderStoreFactory` over real folders, one recorded store per root, kept. A
//!   store fails as Python's `MemoryFolder` did when its folder is made unwritable or unreadable
//!   (a missing drive, a permission change), and runs hooks before and after each call (another
//!   app saving a file in that very instant).
//! - `MemorySettings`: the notebook settings in memory, whose loads can fail as a locked database.
//! - `FakeHomes`: the users' homes, given.
//! - `RecordingBrowser`: lists every folder asked for as empty, except those it refuses, and
//!   records what it was asked for, as spelled.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use vt_api::adapters::local_folder::LocalFolderStore;
use vt_api::ports::StorageError;
use vt_api::ports::notebook::{
    FolderBrowser, FolderError, FolderNotListable, FolderStore, FolderStoreFactory, Homes,
    NotebookSettingsRepository,
};
use vt_contracts::notebook::NotebookSettings;

use super::{Behaviour, Call, Double, Hook, lock};

// ---------------------------------------------------------------- folders

/// `FolderUnavailableError(f"The learning folder could not be {doing}: {reason}.", reason)`.
pub fn unavailable(doing: &str, reason: &str) -> FolderError {
    FolderError::Unavailable {
        message: format!("The learning folder could not be {doing}: {reason}."),
        reason: reason.to_owned(),
    }
}

/// [`FaultyStore`]'s behaviour: the folder's condition, and the hooks.
#[derive(Default)]
pub struct Faults {
    unwritable: Mutex<Option<String>>,
    unreadable: Mutex<Option<String>>,
    before: Mutex<Option<Hook>>,
    after: Mutex<Option<Hook>>,
}

#[async_trait]
impl Behaviour for Faults {
    async fn before(&self, call: &Call) -> Result<(), FolderError> {
        let unreadable = lock(&self.unreadable).clone();
        let unwritable = lock(&self.unwritable).clone();
        let failing = match call {
            Call::Ensure => unreadable
                .or(unwritable)
                .map(|reason| unavailable("used", &reason)),
            Call::Read(_) | Call::List(..) | Call::Scan(..) => {
                unreadable.map(|reason| unavailable("read", &reason))
            }
            Call::Write(_)
            | Call::WriteIfUnchanged(..)
            | Call::MakeFolder(_)
            | Call::Move(..)
            | Call::Trash(_) => unreadable
                .or(unwritable)
                .map(|reason| unavailable("written", &reason)),
        };
        if let Some(error) = failing {
            return Err(error);
        }
        let hook = lock(&self.before).clone();
        if let Some(hook) = hook {
            hook(call);
        }
        Ok(())
    }

    async fn after(&self, call: &Call) {
        let hook = lock(&self.after).clone();
        if let Some(hook) = hook {
            hook(call);
        }
    }
}

/// The local folder at a root, recorded, failing as its folder's condition says (Python's
/// `MemoryFolder`: `unwritable` fails `ensure` and every write; `unreadable` fails every call),
/// with hooks before and after each call.
pub type FaultyStore = Double<Faults>;

impl Double<Faults> {
    /// The local folder at `root`, as it is.
    pub fn new(root: &Path) -> Self {
        Self::over(
            Arc::new(LocalFolderStore::new(root.to_path_buf())),
            Faults::default(),
        )
    }

    /// The system's reason when writes fail (`None`: they work again).
    pub fn set_unwritable(&self, reason: Option<&str>) {
        *lock(&self.behaviour().unwritable) = reason.map(str::to_owned);
    }

    /// The system's reason when every call fails (`None`: they work again).
    pub fn set_unreadable(&self, reason: Option<&str>) {
        *lock(&self.behaviour().unreadable) = reason.map(str::to_owned);
    }

    /// Runs `hook` right before each later call reaches the folder (replacing any hook).
    pub fn run_before(&self, hook: impl Fn(&Call) + Send + Sync + 'static) {
        *lock(&self.behaviour().before) = Some(Arc::new(hook));
    }

    /// Runs `hook` right after the folder answered each later call (replacing any hook).
    pub fn run_after(&self, hook: impl Fn(&Call) + Send + Sync + 'static) {
        *lock(&self.behaviour().after) = Some(Arc::new(hook));
    }
}

/// The `FolderStoreFactory` over real folders (Python's `Folders`): one [`FaultyStore`] per
/// root, made on first use and kept. Roots are told apart by their spelling, so a store made for
/// a root spelled otherwise than expected is another store.
#[derive(Default)]
pub struct Folders {
    made: Mutex<Vec<(OsString, Arc<FaultyStore>)>>,
}

impl Folders {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// The factory to hand the service.
    pub fn factory(self: &Arc<Self>) -> FolderStoreFactory {
        let folders = Arc::clone(self);
        Arc::new(move |root: &Path| -> Arc<dyn FolderStore> { folders.at(root) })
    }

    /// The store for `root`, made on first use.
    pub fn at(&self, root: &Path) -> Arc<FaultyStore> {
        let mut made = lock(&self.made);
        if let Some((_, store)) = made.iter().find(|(made, _)| made == root.as_os_str()) {
            return Arc::clone(store);
        }
        let store = Arc::new(FaultyStore::new(root));
        made.push((root.as_os_str().to_owned(), Arc::clone(&store)));
        store
    }

    /// Every root a store was made for, as spelled, in the order made.
    pub fn roots(&self) -> Vec<PathBuf> {
        lock(&self.made)
            .iter()
            .map(|(root, _)| PathBuf::from(root))
            .collect()
    }

    /// The roots whose store was asked to `ensure` the folder, in the order made.
    pub fn ensured(&self) -> Vec<PathBuf> {
        lock(&self.made)
            .iter()
            .filter(|(_, store)| store.calls().all().contains(&Call::Ensure))
            .map(|(root, _)| PathBuf::from(root))
            .collect()
    }

    /// Every file on disk under each root a store was made for (hidden ones too, by relative `/`
    /// path, with its text); roots holding none are left out.
    pub fn every_file(&self) -> BTreeMap<PathBuf, BTreeMap<String, String>> {
        self.roots()
            .into_iter()
            .map(|root| {
                let found = files_under(&root);
                (root, found)
            })
            .filter(|(_, found)| !found.is_empty())
            .collect()
    }
}

/// The local folder at each root, as the api makes it (`folders=LocalFolderStore`).
pub fn local_folders() -> FolderStoreFactory {
    Arc::new(|root: &Path| -> Arc<dyn FolderStore> {
        Arc::new(LocalFolderStore::new(root.to_path_buf()))
    })
}

/// Every file under `folder`, hidden ones too, by relative `/` path, with its text; links to
/// folders are not walked.
pub fn files_under(folder: &Path) -> BTreeMap<String, String> {
    fn walk(base: &Path, folder: &Path, found: &mut BTreeMap<String, String>) {
        let Ok(entries) = fs::read_dir(folder) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                walk(base, &path, found);
            } else if kind.is_file() {
                let relative = path
                    .strip_prefix(base)
                    .expect("under the folder")
                    .components()
                    .map(|part| part.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                let text = fs::read(&path).map_or_else(
                    |error| format!("<unreadable: {error}>"),
                    |bytes| String::from_utf8_lossy(&bytes).into_owned(),
                );
                found.insert(relative, text);
            }
        }
    }
    let mut found = BTreeMap::new();
    walk(folder, folder, &mut found);
    found
}

// ---------------------------------------------------------------- settings

/// What a locked settings database says (`sqlite3.OperationalError`'s words).
pub const LOCKED: &str = "database is locked";

/// The settings database, locked: `the settings database failed: database is locked`.
pub fn locked() -> StorageError {
    StorageError::Database(Box::new(std::io::Error::other(LOCKED)))
}

/// The notebook settings in memory (Python's `MemorySettings`); the next loads can be made to
/// fail as a locked database does (`SettingsThatFail`).
#[derive(Default)]
pub struct MemorySettings {
    saved: Mutex<Option<NotebookSettings>>,
    failing: Mutex<usize>,
    saves: AtomicUsize,
}

impl MemorySettings {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// What is saved now.
    pub fn saved(&self) -> Option<NotebookSettings> {
        lock(&self.saved).clone()
    }

    /// Saved by hand (another api run, an earlier version).
    pub fn set(&self, settings: Option<NotebookSettings>) {
        *lock(&self.saved) = settings;
    }

    /// The next `times` loads fail with [`locked`].
    pub fn fail_loads(&self, times: usize) {
        *lock(&self.failing) = times;
    }

    /// How many times `save` was called.
    pub fn saves(&self) -> usize {
        self.saves.load(Ordering::SeqCst)
    }
}

/// `folder`, saved with `auto_material` off.
pub fn saved_folder(folder: &Path) -> NotebookSettings {
    NotebookSettings {
        folder: Some(folder.display().to_string()),
        auto_material: false,
    }
}

#[async_trait]
impl NotebookSettingsRepository for MemorySettings {
    async fn load(&self) -> Result<Option<NotebookSettings>, StorageError> {
        let failing = {
            let mut left = lock(&self.failing);
            left.checked_sub(1).map(|fewer| *left = fewer).is_some()
        };
        if failing {
            return Err(locked());
        }
        Ok(self.saved())
    }

    async fn save(&self, settings: &NotebookSettings) -> Result<(), StorageError> {
        self.saves.fetch_add(1, Ordering::SeqCst);
        *lock(&self.saved) = Some(settings.clone());
        Ok(())
    }
}

// ---------------------------------------------------------------- homes

/// The users' homes: `~` is `home`, `~name` one of `users`; anyone else has none.
pub struct FakeHomes {
    home: Option<PathBuf>,
    users: BTreeMap<String, PathBuf>,
}

impl FakeHomes {
    pub fn new(home: Option<PathBuf>) -> Self {
        Self {
            home,
            users: BTreeMap::new(),
        }
    }

    /// `~name` is `home`.
    #[must_use]
    pub fn with_user(mut self, name: &str, home: PathBuf) -> Self {
        self.users.insert(name.to_owned(), home);
        self
    }
}

impl Homes for FakeHomes {
    fn home(&self) -> Option<PathBuf> {
        self.home.clone()
    }

    fn user_home(&self, name: &str) -> Option<PathBuf> {
        self.users.get(name).cloned()
    }
}

// ---------------------------------------------------------------- the folder browser

/// The folder browser (Python's `RecordingBrowser`): lists every folder asked for as empty,
/// echoing its spelling, except those it refuses ("Permission denied"). Records what it was
/// asked for, as spelled.
#[derive(Default)]
pub struct RecordingBrowser {
    asked: Mutex<Vec<PathBuf>>,
    refused: Vec<PathBuf>,
}

impl RecordingBrowser {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// One that cannot read `refused`.
    pub fn refusing(refused: &[PathBuf]) -> Arc<Self> {
        Arc::new(Self {
            asked: Mutex::new(Vec::new()),
            refused: refused.to_vec(),
        })
    }

    /// The folders asked for, as spelled.
    pub fn asked(&self) -> Vec<String> {
        lock(&self.asked)
            .iter()
            .map(|path| path.display().to_string())
            .collect()
    }
}

/// `str(PurePosixPath(path).parent)`, from the spelling (`//tmp` has `//`).
fn parent_spelled(path: &Path) -> PathBuf {
    let text = path.display().to_string();
    PathBuf::from(match text.rfind('/') {
        Some(0) => "/",
        Some(1) if text.starts_with("//") => "//",
        Some(at) => &text[..at],
        None => ".",
    })
}

#[async_trait]
impl FolderBrowser for RecordingBrowser {
    async fn listing(
        &self,
        path: &Path,
    ) -> Result<(PathBuf, Option<PathBuf>, Vec<String>), FolderNotListable> {
        lock(&self.asked).push(path.to_path_buf());
        if self.refused.iter().any(|refused| refused == path) {
            return Err(FolderNotListable::new(path, "Permission denied"));
        }
        Ok((path.to_path_buf(), Some(parent_spelled(path)), Vec::new()))
    }
}
