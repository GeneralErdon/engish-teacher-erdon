//! The learning folder as a conversation sees it: the memory it starts from, the record it
//! leaves, and the provider it holds while it runs (`services/notebook.py`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use vt_contracts::notebook::NotebookSettings;

use super::StorageError;
use crate::domain::notebook::paths::RelPath;
use crate::domain::notebook::session::SessionRecord;

#[async_trait]
pub trait SessionNotebook: Send + Sync {
    /// What the tutor should know at the start of a conversation; `""` on any problem.
    async fn memory(&self) -> String;

    /// Keeps the conversation's record. It never fails: a problem is logged.
    async fn save_session(&self, record: SessionRecord);

    /// A conversation started on `provider_id`: the note-taker keeps off it. Synchronous, so a
    /// drop guard can call it.
    fn conversation_opened(&self, provider_id: &str);

    /// A conversation on `provider_id` ended.
    fn conversation_closed(&self, provider_id: &str);
}

// ---------------------------------------------------------------- the learning folder

/// A file's version, as `os.stat` gives it: any write changes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Stamp {
    pub mtime_ns: i128,
    pub size: u64,
}

impl Stamp {
    /// Python's `st_mtime_ns` and `st_size`.
    #[must_use]
    pub fn of(meta: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            Self {
                mtime_ns: i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec()),
                size: meta.size(),
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt as _;
            // A FILETIME counts 100 ns from 1601.
            Self {
                mtime_ns: (i128::from(meta.last_write_time()) - 116_444_736_000_000_000) * 100,
                size: meta.file_size(),
            }
        }
    }
}

/// What a guarded write expects to find.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expected {
    /// No file.
    Absent,
    /// The file at this version.
    Stamp(Stamp),
    /// Nothing matches: the version given did not read (Python's `Stamp(-1, -1)`).
    Never,
}

impl Expected {
    /// Whether a file found at `current` (`None`: no file) is what was expected.
    #[must_use]
    pub fn is(self, current: Option<Stamp>) -> bool {
        match self {
            Self::Absent => current.is_none(),
            Self::Stamp(stamp) => current == Some(stamp),
            Self::Never => false,
        }
    }
}

/// A file's text and the version it was read at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileText {
    pub text: String,
    pub stamp: Stamp,
}

pub use vt_contracts::library::EntryKind;

/// A file or folder of the learning folder, for the library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub path: RelPath,
    pub kind: EntryKind,
    pub stamp: Stamp,
}

/// Why the learning folder could not do something. `Display` is Python's `str(error)`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FolderError {
    /// The folder cannot be used, read or written: the message, and the system's reason.
    #[error("{message}")]
    Unavailable { message: String, reason: String },
    /// The path would leave the folder.
    #[error("{0}")]
    Outside(String),
    /// Something already exists there: nothing changed.
    #[error("{0} already exists.")]
    Exists(RelPath),
    /// The entry to move or delete is not there.
    #[error("{0} does not exist.")]
    Missing(RelPath),
}

/// The learning folder: every path is relative to it and never leaves it, links included.
#[async_trait]
pub trait FolderStore: Send + Sync {
    /// The folder, as configured.
    fn root(&self) -> &Path;

    /// Creates the folder if needed, and checks a file can be written there.
    async fn ensure(&self) -> Result<(), FolderError>;

    /// The file's text and version; `None` when there is no file.
    async fn read(&self, path: &RelPath) -> Result<Option<FileText>, FolderError>;

    /// Writes the file atomically, making its folders.
    async fn write(&self, path: &RelPath, text: &str) -> Result<(), FolderError>;

    /// Writes the file only when it is as `expected`; whether it was written.
    async fn write_if_unchanged(
        &self,
        path: &RelPath,
        text: &str,
        expected: Expected,
    ) -> Result<bool, FolderError>;

    /// The Markdown and JSON files under `directory`, relative to the folder, sorted.
    async fn list(&self, directory: &RelPath, recursive: bool)
    -> Result<Vec<RelPath>, FolderError>;

    /// The folders and notes under `directory`, with their versions, sorted.
    async fn scan(&self, directory: &RelPath, recursive: bool) -> Result<Vec<Entry>, FolderError>;

    /// Makes a folder (and the ones above it); `Exists` when something is there.
    async fn make_folder(&self, path: &RelPath) -> Result<(), FolderError>;

    /// Renames a file or folder; never replaces anything.
    async fn move_entry(&self, source: &RelPath, target: &RelPath) -> Result<(), FolderError>;

    /// Moves the entry into `.trash/`, numbered when the name is taken; where it went.
    async fn trash(&self, path: &RelPath) -> Result<RelPath, FolderError>;
}

/// Makes the store for a folder.
pub type FolderStoreFactory = Arc<dyn Fn(&Path) -> Arc<dyn FolderStore> + Send + Sync>;

/// The folder browser was asked for something that is not a readable folder.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct FolderNotListable {
    pub message: String,
}

impl FolderNotListable {
    /// "{path} is not a folder that can be read ({reason})."
    #[must_use]
    pub fn new(path: &Path, reason: &str) -> Self {
        Self {
            message: format!(
                "{} is not a folder that can be read ({}).",
                path.display(),
                reason.trim_end_matches(['.', ' '])
            ),
        }
    }
}

/// Folders on the machine that runs the api, for Settings' folder browser.
#[async_trait]
pub trait FolderBrowser: Send + Sync {
    /// The folder, its parent (`None` at a root) and its subfolders' names.
    async fn listing(
        &self,
        path: &Path,
    ) -> Result<(PathBuf, Option<PathBuf>, Vec<String>), FolderNotListable>;
}

/// The notebook settings saved from the UI.
#[async_trait]
pub trait NotebookSettingsRepository: Send + Sync {
    /// `None` when nothing usable is saved: `VT_NOTES_DIR`, switch off.
    async fn load(&self) -> Result<Option<NotebookSettings>, StorageError>;

    async fn save(&self, settings: &NotebookSettings) -> Result<(), StorageError>;
}

/// The users' home folders, as `expanduser` finds them.
pub trait Homes: Send + Sync {
    /// `~`.
    fn home(&self) -> Option<PathBuf>;

    /// `~name`.
    fn user_home(&self, name: &str) -> Option<PathBuf>;
}

/// Waiting for the conversations on a provider to end, as the note-taker does before each model
/// call.
#[async_trait]
pub trait ProviderWait: Send + Sync {
    /// Whether an open conversation uses the provider.
    fn busy(&self, provider_id: &str) -> bool;

    /// Returns once no open conversation uses the provider.
    async fn wait_free(&self, provider_id: &str);
}
