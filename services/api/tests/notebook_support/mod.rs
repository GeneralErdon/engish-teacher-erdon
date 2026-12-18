//! Learning-folder doubles shared by the notebook tests (milestone 3, Tasks 12 to 18): a store
//! that records every call and can run a hook right before one reaches the folder, a store whose
//! calls fail, and a store whose calls hang until released. Each wraps a real store, usually the
//! local folder on a temporary directory, so what does reach the folder is real.
//!
//! They stand in for the Python tests' `CountingStore` and `CountingReads`
//! (`test_folder_cache.py`, `test_exercise_checks.py`), `SavedBeforeWrites`, and the worker's
//! `PassThrough` wrappers (`EditOnFirstWrite`, `AlwaysSaving`, `GoneOnFirstRead`, `Refusing`,
//! `HeldAfterWrite`). A new kind of double is a new [`Behaviour`] over [`Double`].
//!
//! Also here: temporary learning folders, files written as another app writes them, and stamps
//! read from the disk as Python's `os.stat` gives them.

#![allow(dead_code, reason = "each test target uses part of the doubles")]

pub mod folders;

use std::collections::BTreeMap;
use std::fs::{self, FileTimes};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use tempfile::TempDir;
use tokio::sync::watch;
use vt_api::adapters::local_folder::LocalFolderStore;
use vt_api::domain::notebook::paths::RelPath;
use vt_api::ports::notebook::{Entry, Expected, FileText, FolderError, FolderStore, Stamp};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().expect("a double's lock")
}

// ---------------------------------------------------------------- folders and files

/// A temporary directory holding the learning folder, `learning/`, empty (Python's `root`
/// fixture). Other folders can sit beside it.
pub struct Folder {
    temp: TempDir,
    pub root: PathBuf,
}

impl Folder {
    pub fn new() -> Self {
        let temp = TempDir::new().expect("a temporary folder");
        let root = temp.path().join("learning");
        fs::create_dir(&root).expect("the learning folder");
        Self { temp, root }
    }

    /// `name` beside the learning folder, in the same temporary directory (not created).
    pub fn beside(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }

    /// `relative` inside the learning folder.
    pub fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    /// A file the learner (or another app) wrote into the learning folder.
    pub fn put(&self, relative: &str, text: &str) -> PathBuf {
        put(&self.root, relative, text)
    }

    /// The local folder over the learning folder.
    pub fn store(&self) -> LocalFolderStore {
        LocalFolderStore::new(self.root.clone())
    }
}

/// `PurePosixPath(text)`.
pub fn rel(text: &str) -> RelPath {
    RelPath::new(text)
}

/// The learning folder itself, as a directory to list or scan (Python's `FOLDER_ROOT`).
pub fn top() -> RelPath {
    RelPath::new("")
}

/// A file the learner (or another app) wrote, making its folders: `write_text(text,
/// encoding="utf-8")`.
pub fn put(root: &Path, relative: &str, text: &str) -> PathBuf {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("the parent folders");
    }
    fs::write(&path, text).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    path
}

/// The file's text on disk now.
pub fn text_on_disk(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// Python's `Stamp(st_mtime_ns, st_size)` of `path`, links followed, computed here rather than
/// by the code under test.
pub fn disk_stamp(path: &Path) -> Stamp {
    let meta = fs::metadata(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    Stamp {
        mtime_ns: mtime_ns(&meta),
        size: meta.len(),
    }
}

#[cfg(unix)]
fn mtime_ns(meta: &fs::Metadata) -> i128 {
    use std::os::unix::fs::MetadataExt as _;
    i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec())
}

#[cfg(windows)]
fn mtime_ns(meta: &fs::Metadata) -> i128 {
    use std::os::windows::fs::MetadataExt as _;
    (i128::from(meta.last_write_time()) - 116_444_736_000_000_000) * 100
}

/// `os.utime(path, ns=(mtime_ns, mtime_ns))`: both times, in nanoseconds since the epoch.
pub fn touch(path: &Path, mtime_ns: i128) {
    let nanos = u64::try_from(mtime_ns).expect("a time after the epoch");
    let at = SystemTime::UNIX_EPOCH + Duration::from_nanos(nanos);
    let file = fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    file.set_times(FileTimes::new().set_accessed(at).set_modified(at))
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
}

// ---------------------------------------------------------------- errors

/// What the local folder says when it cannot read the folder (`EACCES`).
pub fn unreadable() -> FolderError {
    FolderError::Unavailable {
        message: "The learning folder could not be read: Permission denied.".to_owned(),
        reason: "Permission denied".to_owned(),
    }
}

/// What the local folder says when it cannot write there (`EACCES`).
pub fn unwritable() -> FolderError {
    FolderError::Unavailable {
        message: "The learning folder could not be written: Permission denied.".to_owned(),
        reason: "Permission denied".to_owned(),
    }
}

// ---------------------------------------------------------------- calls

/// One call a store was asked to make, with its arguments (a write's text left out).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    Ensure,
    Read(RelPath),
    Write(RelPath),
    WriteIfUnchanged(RelPath, Expected),
    List(RelPath, bool),
    Scan(RelPath, bool),
    MakeFolder(RelPath),
    Move(RelPath, RelPath),
    Trash(RelPath),
}

impl Call {
    /// The path the call is about (a move's source); `None` for `ensure`.
    pub fn path(&self) -> Option<&RelPath> {
        match self {
            Self::Ensure => None,
            Self::Read(path)
            | Self::Write(path)
            | Self::WriteIfUnchanged(path, _)
            | Self::List(path, _)
            | Self::Scan(path, _)
            | Self::MakeFolder(path)
            | Self::Move(path, _)
            | Self::Trash(path) => Some(path),
        }
    }

    /// A `read` of `path`.
    pub fn is_read_of(&self, path: &str) -> bool {
        matches!(self, Self::Read(read) if read.as_str() == path)
    }

    /// A `write_if_unchanged` of `path`.
    pub fn is_guarded_write_of(&self, path: &str) -> bool {
        matches!(self, Self::WriteIfUnchanged(written, _) if written.as_str() == path)
    }
}

/// The calls a double was asked to make, in order: those that failed or hung too.
#[derive(Default)]
pub struct Calls(Mutex<Vec<Call>>);

impl Calls {
    fn push(&self, call: Call) {
        lock(&self.0).push(call);
    }

    pub fn all(&self) -> Vec<Call> {
        lock(&self.0).clone()
    }

    /// Reads per path (Python's `Counter`), as `str(path)`.
    pub fn reads(&self) -> BTreeMap<String, usize> {
        let mut counted = BTreeMap::new();
        for path in self.read_paths() {
            *counted.entry(path).or_insert(0) += 1;
        }
        counted
    }

    /// Every path read, in order.
    pub fn read_paths(&self) -> Vec<String> {
        lock(&self.0)
            .iter()
            .filter_map(|call| match call {
                Call::Read(path) => Some(path.as_str().to_owned()),
                _ => None,
            })
            .collect()
    }

    /// Every scan, as `(str(directory), recursive)`.
    pub fn scans(&self) -> Vec<(String, bool)> {
        lock(&self.0)
            .iter()
            .filter_map(|call| match call {
                Call::Scan(path, recursive) => Some((path.as_str().to_owned(), *recursive)),
                _ => None,
            })
            .collect()
    }

    /// Every `write_if_unchanged`, as `(str(path), expected)`.
    pub fn guarded_writes(&self) -> Vec<(String, Expected)> {
        lock(&self.0)
            .iter()
            .filter_map(|call| match call {
                Call::WriteIfUnchanged(path, expected) => {
                    Some((path.as_str().to_owned(), *expected))
                }
                _ => None,
            })
            .collect()
    }

    /// Forgets the calls made so far.
    pub fn clear(&self) {
        lock(&self.0).clear();
    }
}

// ---------------------------------------------------------------- the doubles

/// What a [`Double`] does around each call, besides recording it.
#[async_trait]
pub trait Behaviour: Send + Sync {
    /// Runs once the call is recorded, before it reaches the folder; an error stops it there.
    async fn before(&self, call: &Call) -> Result<(), FolderError>;

    /// Runs once the folder answered the call, whatever it answered.
    async fn after(&self, call: &Call) {
        let _ = call;
    }
}

/// A store over `inner` that records every call and runs its [`Behaviour`] around it.
pub struct Double<B> {
    inner: Arc<dyn FolderStore>,
    calls: Calls,
    behaviour: B,
}

impl<B: Behaviour> Double<B> {
    pub fn over(inner: Arc<dyn FolderStore>, behaviour: B) -> Self {
        Self {
            inner,
            calls: Calls::default(),
            behaviour,
        }
    }

    /// The calls made so far.
    pub fn calls(&self) -> &Calls {
        &self.calls
    }

    pub fn behaviour(&self) -> &B {
        &self.behaviour
    }

    async fn enter(&self, call: &Call) -> Result<(), FolderError> {
        self.calls.push(call.clone());
        self.behaviour.before(call).await
    }
}

#[async_trait]
impl<B: Behaviour> FolderStore for Double<B> {
    fn root(&self) -> &Path {
        self.inner.root()
    }

    async fn ensure(&self) -> Result<(), FolderError> {
        let call = Call::Ensure;
        self.enter(&call).await?;
        let answer = self.inner.ensure().await;
        self.behaviour.after(&call).await;
        answer
    }

    async fn read(&self, path: &RelPath) -> Result<Option<FileText>, FolderError> {
        let call = Call::Read(path.clone());
        self.enter(&call).await?;
        let answer = self.inner.read(path).await;
        self.behaviour.after(&call).await;
        answer
    }

    async fn write(&self, path: &RelPath, text: &str) -> Result<(), FolderError> {
        let call = Call::Write(path.clone());
        self.enter(&call).await?;
        let answer = self.inner.write(path, text).await;
        self.behaviour.after(&call).await;
        answer
    }

    async fn write_if_unchanged(
        &self,
        path: &RelPath,
        text: &str,
        expected: Expected,
    ) -> Result<bool, FolderError> {
        let call = Call::WriteIfUnchanged(path.clone(), expected);
        self.enter(&call).await?;
        let answer = self.inner.write_if_unchanged(path, text, expected).await;
        self.behaviour.after(&call).await;
        answer
    }

    async fn list(
        &self,
        directory: &RelPath,
        recursive: bool,
    ) -> Result<Vec<RelPath>, FolderError> {
        let call = Call::List(directory.clone(), recursive);
        self.enter(&call).await?;
        let answer = self.inner.list(directory, recursive).await;
        self.behaviour.after(&call).await;
        answer
    }

    async fn scan(&self, directory: &RelPath, recursive: bool) -> Result<Vec<Entry>, FolderError> {
        let call = Call::Scan(directory.clone(), recursive);
        self.enter(&call).await?;
        let answer = self.inner.scan(directory, recursive).await;
        self.behaviour.after(&call).await;
        answer
    }

    async fn make_folder(&self, path: &RelPath) -> Result<(), FolderError> {
        let call = Call::MakeFolder(path.clone());
        self.enter(&call).await?;
        let answer = self.inner.make_folder(path).await;
        self.behaviour.after(&call).await;
        answer
    }

    async fn move_entry(&self, source: &RelPath, target: &RelPath) -> Result<(), FolderError> {
        let call = Call::Move(source.clone(), target.clone());
        self.enter(&call).await?;
        let answer = self.inner.move_entry(source, target).await;
        self.behaviour.after(&call).await;
        answer
    }

    async fn trash(&self, path: &RelPath) -> Result<RelPath, FolderError> {
        let call = Call::Trash(path.clone());
        self.enter(&call).await?;
        let answer = self.inner.trash(path).await;
        self.behaviour.after(&call).await;
        answer
    }
}

fn local(root: &Path) -> Arc<dyn FolderStore> {
    Arc::new(LocalFolderStore::new(root.to_path_buf()))
}

// ---------------------------------------------------------------- recording

/// A hook run right before a call reaches the folder: another app saving or deleting a file in
/// that very instant. It runs on the caller's task, so it may touch the disk directly.
pub type Hook = Arc<dyn Fn(&Call) + Send + Sync>;

/// [`RecordingStore`]'s behaviour: an optional hook before each call.
#[derive(Default)]
pub struct Hooks {
    before: Mutex<Option<Hook>>,
}

#[async_trait]
impl Behaviour for Hooks {
    async fn before(&self, call: &Call) -> Result<(), FolderError> {
        let hook = lock(&self.before).clone();
        if let Some(hook) = hook {
            hook(call);
        }
        Ok(())
    }
}

/// The folder as it is, counting what is asked of it (Python's `CountingStore`); a hook can
/// change the folder right before a call reaches it (`before_read`, `SavedBeforeWrites`).
pub type RecordingStore = Double<Hooks>;

impl Double<Hooks> {
    /// The local folder at `root`, recorded.
    pub fn new(root: &Path) -> Self {
        Self::over(local(root), Hooks::default())
    }

    /// Runs `hook` right before each later call reaches the folder (replacing any hook).
    pub fn set_before(&self, hook: impl Fn(&Call) + Send + Sync + 'static) {
        *lock(&self.behaviour.before) = Some(Arc::new(hook));
    }

    /// No hook any more.
    pub fn clear_before(&self) {
        *lock(&self.behaviour.before) = None;
    }
}

// ---------------------------------------------------------------- failing

/// Which calls fail, and with what.
type Fault = Box<dyn Fn(&Call) -> Option<FolderError> + Send + Sync>;

/// [`FailingStore`]'s behaviour.
pub struct Failures(Fault);

#[async_trait]
impl Behaviour for Failures {
    async fn before(&self, call: &Call) -> Result<(), FolderError> {
        (self.0)(call).map_or(Ok(()), Err)
    }
}

/// A folder whose calls fail (a drive gone, permissions taken away), recorded.
pub type FailingStore = Double<Failures>;

impl Double<Failures> {
    /// Every call fails with `error`; nothing reaches the folder at `root`.
    pub fn new(root: &Path, error: FolderError) -> Self {
        Self::over(
            local(root),
            Failures(Box::new(move |_| Some(error.clone()))),
        )
    }

    /// The calls `fails` picks fail with its error; the others reach the local folder at
    /// `root`.
    pub fn when(
        root: &Path,
        fails: impl Fn(&Call) -> Option<FolderError> + Send + Sync + 'static,
    ) -> Self {
        Self::over(local(root), Failures(Box::new(fails)))
    }
}

// ---------------------------------------------------------------- hung

/// [`HungStore`]'s behaviour: the calls it picks wait until released.
pub struct Holds {
    hangs: Box<dyn Fn(&Call) -> bool + Send + Sync>,
    held: watch::Sender<usize>,
    released: watch::Sender<bool>,
}

#[async_trait]
impl Behaviour for Holds {
    async fn before(&self, call: &Call) -> Result<(), FolderError> {
        if (self.hangs)(call) {
            let mut released = self.released.subscribe();
            self.held.send_modify(|held| *held += 1);
            // The sender lives as long as the store.
            let _ = released.wait_for(|released| *released).await;
        }
        Ok(())
    }
}

/// A folder that stops answering (a network share that hangs): the calls it picks wait, before
/// reaching the folder, until `release`; recorded.
pub type HungStore = Double<Holds>;

impl Double<Holds> {
    /// Every call hangs; nothing reaches the folder at `root` unless released.
    pub fn new(root: &Path) -> Self {
        Self::when(root, |_| true)
    }

    /// The calls `hangs` picks hang; the others reach the local folder at `root`.
    pub fn when(root: &Path, hangs: impl Fn(&Call) -> bool + Send + Sync + 'static) -> Self {
        Self::over(
            local(root),
            Holds {
                hangs: Box::new(hangs),
                held: watch::Sender::new(0),
                released: watch::Sender::new(false),
            },
        )
    }

    /// How many calls reached the hold so far (released or not).
    pub fn held(&self) -> usize {
        *self.behaviour.held.borrow()
    }

    /// Waits until `count` calls reached the hold.
    pub async fn holding(&self, count: usize) {
        let mut held = self.behaviour.held.subscribe();
        let _ = held.wait_for(|held| *held >= count).await;
    }

    /// Lets the held calls, and every later one, go on to the folder.
    pub fn release(&self) {
        self.behaviour.released.send_replace(true);
    }
}
