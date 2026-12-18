//! The learning folder on the local disk, as `vt_api/adapters/local_folder.py` keeps it
//! (`vt_api::adapters::local_folder::LocalFolderStore`): every path is relative to the folder and
//! never leaves it, links included; files are written atomically (a temporary file beside the
//! target, then a replace); a write guarded by a stamp (modification time and size) never
//! overwrites what the learner changed meanwhile, nor brings back a file the learner deleted.
//!
//! The tests translate `6f457fd:services/api/tests/unit/test_local_folder.py` on real folders in a
//! temporary directory, with real links, and keep its names. The seven Python tests that
//! monkeypatched `os.replace`, `Path.resolve`, `Path.open` or `anyio.to_thread.run_sync` go through
//! the store's `FileOps` seam (`Spy`), which records the calls and can fail or delay them. They
//! also hold the tests that the plan's Review Focus 1, 2 and 4 name: coarse modification times,
//! linked and unreadable folders, and Windows' file semantics (`#[cfg(windows)]`, run in CI's
//! Windows leg).
//!
//! Errors compare as `FolderError`'s variant and `Display`, which is Python's `str(error)`:
//! - `Outside`: "{path} is not inside the learning folder." (the text alone refuses it) or "{path}
//!   leads outside the learning folder." (it resolves outside);
//! - `Unavailable { message, reason }`: "The learning folder could not be {used|read|written}:
//!   {reason}.", `reason` being the system's text without Rust's " (os error N)" (on Windows,
//!   without the period and spaces that end `FormatMessageW`'s text, as CPython strips them);
//! - `Exists`: "{path} already exists."; `Missing`: "{path} does not exist.".
//!
//! On Unix the reasons are compared with Python's `os.strerror` texts (glibc's and macOS's agree
//! on these). Tests that need permissions to apply skip themselves when run as root.
//!
//! The fix pass's finding: a write whose data cannot reach the disk (NFS's or CIFS's full quota,
//! told only when the file is flushed or closed) is refused as "could not be written" and never
//! replaces the note. Python's `with os.fdopen(...)` raised the close's error; here `FileOps::sync`
//! flushes the temporary file before the replace (`Spy` records each flush and can fail it).
//!
//! Python's behaviours pinned, and the rulings:
//! - A NUL in the folder's own path: Python 3.14's `mkdir` says "mkdir: embedded null character
//!   in path" (the plan's "embedded null byte" is `open()`'s text, which `ensure` never meets).
//! - `Expected::Never` matches no file, yet still checks the path and the file (Task 18).
//! - The stamp `read` gives is the opened handle's (`fstat`): a save that replaces the file
//!   between the open and the read leaves the old stamp with the old text, so a guarded write
//!   based on it is refused.
//!
//! Left out: Python's `test_write_replaces_lone_surrogates` (a Rust `&str` cannot hold one), and
//! `list` of names that are not UTF-8 (a `RelPath` cannot hold one; `scan` leaves them out).

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;
use std::time::{Duration, Instant, SystemTime};

use tempfile::TempDir;
use vt_api::adapters::local_folder::{FileOps, LocalFolderStore, StdFileOps};
use vt_api::domain::notebook::paths::RelPath;
use vt_api::ports::notebook::{
    Entry, EntryKind, Expected, FileText, FolderError, FolderStore, FolderStoreFactory, Stamp,
};

/// What the file next to the learning folder holds; the store must never change it.
const OUTSIDE_TEXT: &str = "not the learning folder's\n";

/// The bounded-time tests' budget.
const BUDGET: Duration = Duration::from_secs(1);

/// Set in the child process that runs a test from another working directory.
const CHILD: &str = "VT_LOCAL_FOLDER_CHILD";

// ---------------------------------------------------------------- folders

/// A temporary directory holding the learning folder, `learning/`, empty.
struct Folder {
    temp: TempDir,
    root: PathBuf,
}

impl Folder {
    fn new() -> Self {
        let temp = TempDir::new().expect("a temporary folder");
        let root = temp.path().join("learning");
        fs::create_dir(&root).expect("the learning folder");
        Self { temp, root }
    }

    fn store(&self) -> LocalFolderStore {
        LocalFolderStore::new(self.root.clone())
    }

    fn spied(&self, spy: &Arc<Spy>) -> LocalFolderStore {
        let ops: Arc<dyn FileOps> = Arc::clone(spy) as Arc<dyn FileOps>;
        LocalFolderStore::with_ops(self.root.clone(), ops)
    }

    /// A folder next to the learning folder, holding `secret.md`, and links inside the learning
    /// folder that point into it: `link/` (the folder), `secret.md` (the file) and `dangling.md`
    /// (a file that does not exist yet).
    fn outside(&self) -> PathBuf {
        let folder = self.temp.path().join("outside");
        fs::create_dir(&folder).expect("the outside folder");
        fs::write(folder.join("secret.md"), OUTSIDE_TEXT).expect("written");
        link_dir(&folder, &self.root.join("link"));
        link_file(&folder.join("secret.md"), &self.root.join("secret.md"));
        link_file(&folder.join("dangling.md"), &self.root.join("dangling.md"));
        folder
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }
}

/// A file the learner (or another app) wrote, byte for byte.
fn put(root: &Path, relative: &str, data: &[u8]) -> PathBuf {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("the parent folders");
    }
    fs::write(&path, data).expect("written");
    path
}

/// Every file under `folder`, hidden ones too, by relative `/` path, with its text: links to
/// files are read through, links to folders are not walked (as Python's `rglob` and `is_file`).
fn files(folder: &Path) -> BTreeMap<String, String> {
    fn walk(base: &Path, folder: &Path, found: &mut BTreeMap<String, String>) {
        let Ok(entries) = fs::read_dir(folder) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let linked =
                fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink());
            match fs::metadata(&path) {
                Ok(meta) if meta.is_dir() && !linked => walk(base, &path, found),
                Ok(meta) if meta.is_file() => {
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
                _ => {}
            }
        }
    }
    let mut found = BTreeMap::new();
    walk(folder, folder, &mut found);
    found
}

/// What `folder` holds directly, hidden entries too, sorted by name.
fn names(folder: &Path) -> Vec<String> {
    let mut found: Vec<String> = fs::read_dir(folder)
        .unwrap_or_else(|error| panic!("{}: {error}", folder.display()))
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    found.sort();
    found
}

fn owned(texts: &[&str]) -> Vec<String> {
    texts.iter().map(|text| (*text).to_owned()).collect()
}

fn expected_files(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(path, text)| ((*path).to_owned(), (*text).to_owned()))
        .collect()
}

fn rel(text: &str) -> RelPath {
    RelPath::new(text)
}

#[cfg(unix)]
fn link_dir(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link)
        .unwrap_or_else(|error| panic!("{}: {error}", link.display()));
}

#[cfg(windows)]
fn link_dir(target: &Path, link: &Path) {
    std::os::windows::fs::symlink_dir(target, link)
        .unwrap_or_else(|error| panic!("{} (developer mode?): {error}", link.display()));
}

#[cfg(unix)]
fn link_file(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link)
        .unwrap_or_else(|error| panic!("{}: {error}", link.display()));
}

#[cfg(windows)]
fn link_file(target: &Path, link: &Path) {
    std::os::windows::fs::symlink_file(target, link)
        .unwrap_or_else(|error| panic!("{} (developer mode?): {error}", link.display()));
}

/// A link that points at itself: opening or checking it fails ("Too many levels of symbolic
/// links") whoever runs the tests, root included.
#[cfg(unix)]
fn self_link(root: &Path, relative: &str) -> PathBuf {
    let link = root.join(relative);
    if let Some(parent) = link.parent() {
        fs::create_dir_all(parent).expect("the parent folders");
    }
    let name = link.file_name().expect("a name").to_owned();
    std::os::unix::fs::symlink(name, &link).expect("the link");
    link
}

// ---------------------------------------------------------------- stamps

/// Python's `st_mtime_ns` and `st_size` of `path`, links followed.
fn disk_stamp(path: &Path) -> (i128, u64) {
    let meta = fs::metadata(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    (mtime_ns(&meta), meta.len())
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

const fn pair(stamp: &Stamp) -> (i128, u64) {
    (stamp.mtime_ns, stamp.size)
}

const fn guard(stamp: &Stamp) -> Expected {
    Expected::Stamp(Stamp {
        mtime_ns: stamp.mtime_ns,
        size: stamp.size,
    })
}

/// A modification time in nanoseconds since the epoch, as a `SystemTime`.
fn at_ns(mtime_ns: i128) -> SystemTime {
    let nanos = u64::try_from(mtime_ns).expect("after the epoch");
    SystemTime::UNIX_EPOCH + Duration::from_nanos(nanos)
}

fn set_mtime(path: &Path, mtime_ns: i128) {
    let file = fs::OpenOptions::new()
        .write(true)
        .open(path)
        .expect("the file opens");
    file.set_modified(at_ns(mtime_ns))
        .expect("the mtime is set");
}

/// A read's text and stamp, for comparisons.
fn read_of(read: &FileText) -> (String, (i128, u64)) {
    (read.text.clone(), pair(&read.stamp))
}

const fn kind_name(kind: EntryKind) -> &'static str {
    match kind {
        EntryKind::File => "file",
        EntryKind::Folder => "folder",
    }
}

/// `scan`'s entries as `(path, kind, stamp)`.
fn scanned(entries: &[Entry]) -> Vec<(String, &'static str, (i128, u64))> {
    entries
        .iter()
        .map(|entry| {
            (
                entry.path.as_str().to_owned(),
                kind_name(entry.kind),
                pair(&entry.stamp),
            )
        })
        .collect()
}

/// What `scan` gives for `relative`: its path, its kind and its stamp on disk now.
fn entry(root: &Path, relative: &str, kind: &'static str) -> (String, &'static str, (i128, u64)) {
    (relative.to_owned(), kind, disk_stamp(&root.join(relative)))
}

fn listed(paths: &[RelPath]) -> Vec<String> {
    paths.iter().map(|path| path.as_str().to_owned()).collect()
}

// ---------------------------------------------------------------- errors

/// An error as its variant and `Display`, with `Unavailable`'s two fields.
fn described(error: &FolderError) -> String {
    match error {
        FolderError::Unavailable { message, reason } => {
            format!("Unavailable {{ message: {message:?}, reason: {reason:?} }} shown {error}")
        }
        FolderError::Outside(message) => format!("Outside({message:?}) shown {error}"),
        FolderError::Exists(path) => format!("Exists({path}) shown {error}"),
        FolderError::Missing(path) => format!("Missing({path}) shown {error}"),
    }
}

fn ok<T>(result: Result<T, FolderError>, what: &str) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("{what}: {}", described(&error)),
    }
}

fn refused<T>(result: Result<T, FolderError>, what: &str) -> FolderError {
    match result {
        Ok(_) => panic!("{what}: it went through where it must be refused"),
        Err(error) => error,
    }
}

/// `Outside` with this text, shown as it is.
fn assert_outside(error: &FolderError, text: &str, what: &str) {
    match error {
        FolderError::Outside(message) => {
            assert_eq!(message, text, "{what}");
            assert_eq!(error.to_string(), text, "{what}: Display");
        }
        other => panic!(
            "{what}: {} where Outside({text:?}) is due",
            described(other)
        ),
    }
}

fn not_inside(path: &str) -> String {
    format!("{path} is not inside the learning folder.")
}

fn leads_outside(path: &str) -> String {
    format!("{path} leads outside the learning folder.")
}

/// `Unavailable` while `doing` (`used`, `read`, `written`) for `reason`, shown as its message.
fn assert_unavailable(error: &FolderError, doing: &str, reason: &str, what: &str) {
    let message = format!("The learning folder could not be {doing}: {reason}.");
    match error {
        FolderError::Unavailable {
            message: found,
            reason: why,
        } => {
            assert_eq!(found, &message, "{what}: message");
            assert_eq!(why, reason, "{what}: reason");
            assert_eq!(error.to_string(), message, "{what}: Display");
        }
        other => panic!(
            "{what}: {} where Unavailable({message:?}) is due",
            described(other)
        ),
    }
}

#[cfg(unix)]
mod reason {
    //! `os.strerror` of the errors these tests meet (glibc and macOS agree on these texts).
    pub const ACCESS: &str = "Permission denied";
    pub const EXISTS: &str = "File exists";
    pub const LOOP: &str = "Too many levels of symbolic links";
    pub const IS_A_FOLDER: &str = "Is a directory";
    pub const NOT_A_FOLDER: &str = "Not a directory";
    pub const NO_SPACE: &str = "No space left on device";
}

// ---------------------------------------------------------------- permissions

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .unwrap_or_else(|error| panic!("chmod {}: {error}", path.display()));
}

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    fs::metadata(path).expect("the entry").permissions().mode() & 0o7777
}

/// `path` with `mode` until dropped, then `0o755` again so the temporary folder can go.
#[cfg(unix)]
struct Mode(PathBuf);

#[cfg(unix)]
impl Mode {
    fn set(path: &Path, mode: u32) -> Self {
        set_mode(path, mode);
        Self(path.to_path_buf())
    }
}

#[cfg(unix)]
impl Drop for Mode {
    fn drop(&mut self) {
        set_mode(&self.0, 0o755);
    }
}

/// Whether permissions stop this process (they do not stop root).
#[cfg(unix)]
fn permissions_apply() -> bool {
    let probe = TempDir::new().expect("a temporary folder");
    let locked = probe.path().join("locked");
    fs::create_dir(&locked).expect("made");
    let applies = {
        let _mode = Mode::set(&locked, 0o000);
        fs::read_dir(&locked).is_err()
    };
    if !applies {
        eprintln!("skipped: permissions do not apply to this user (root)");
    }
    applies
}

// ---------------------------------------------------------------- the FileOps seam

type Hook = Box<dyn FnOnce() + Send>;

/// The store's `FileOps`, recording what it is asked and running the test's hooks.
#[derive(Default)]
struct Spy {
    resolved_on: Mutex<Vec<ThreadId>>,
    replaced: Mutex<Vec<(PathBuf, PathBuf)>>,
    /// `sync` and `replace`, in the order asked: `sync <bytes written>`, `replace`.
    steps: Mutex<Vec<String>>,
    /// Makes every `replace` fail with this error.
    failure: Mutex<Option<fn() -> io::Error>>,
    /// Makes every `sync` fail with this error: the data never reached the disk (NFS's deferred
    /// EDQUOT or ENOSPC, which only the close would have told).
    sync_failure: Mutex<Option<fn() -> io::Error>>,
    /// Runs once, before the first `resolve` resolves.
    before_first_resolve: Mutex<Option<Hook>>,
    /// Runs once, after the first `open_read` has opened its file.
    after_first_open: Mutex<Option<Hook>>,
}

impl Spy {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn take(hook: &Mutex<Option<Hook>>) -> Option<Hook> {
        hook.lock().expect("the hook").take()
    }

    fn threads(&self) -> Vec<ThreadId> {
        self.resolved_on.lock().expect("the threads").clone()
    }

    fn replaced(&self) -> Vec<(PathBuf, PathBuf)> {
        self.replaced.lock().expect("the replaces").clone()
    }

    fn steps(&self) -> Vec<String> {
        self.steps.lock().expect("the steps").clone()
    }
}

impl FileOps for Spy {
    fn resolve(&self, path: &Path) -> PathBuf {
        if let Some(hook) = Self::take(&self.before_first_resolve) {
            hook();
        }
        self.resolved_on
            .lock()
            .expect("the threads")
            .push(std::thread::current().id());
        StdFileOps.resolve(path)
    }

    fn open_read(&self, path: &Path) -> io::Result<File> {
        let file = StdFileOps.open_read(path)?;
        if let Some(hook) = Self::take(&self.after_first_open) {
            hook();
        }
        Ok(file)
    }

    fn replace(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.steps
            .lock()
            .expect("the steps")
            .push("replace".to_owned());
        self.replaced
            .lock()
            .expect("the replaces")
            .push((from.to_path_buf(), to.to_path_buf()));
        if let Some(failure) = *self.failure.lock().expect("the failure") {
            return Err(failure());
        }
        StdFileOps.replace(from, to)
    }

    fn sync(&self, file: &File) -> io::Result<()> {
        // Where the handle stands is how much was written through it.
        let mut handle = file;
        let written = io::Seek::stream_position(&mut handle)?;
        self.steps
            .lock()
            .expect("the steps")
            .push(format!("sync {written}"));
        if let Some(failure) = *self.sync_failure.lock().expect("the sync failure") {
            return Err(failure());
        }
        file.sync_data()
    }
}

// ---------------------------------------------------------------- the store

#[test]
fn local_folder_store_is_a_folder_store_factory() {
    // The api wires the factory: it makes a store for a folder.
    let folder = Folder::new();
    let factory: FolderStoreFactory = Arc::new(|root: &Path| -> Arc<dyn FolderStore> {
        Arc::new(LocalFolderStore::new(root.to_path_buf()))
    });

    assert_eq!(factory(&folder.root).root(), folder.root.as_path());
    assert_eq!(folder.store().root(), folder.root.as_path());
}

#[test]
fn folder_errors_display_as_python_str() {
    let full = FolderError::Unavailable {
        message: "The learning folder could not be written: No space left on device.".to_owned(),
        reason: "No space left on device".to_owned(),
    };
    assert_eq!(
        full.to_string(),
        "The learning folder could not be written: No space left on device."
    );
    assert_eq!(
        FolderError::Outside("../x.md is not inside the learning folder.".to_owned()).to_string(),
        "../x.md is not inside the learning folder."
    );
    assert_eq!(
        FolderError::Exists(rel("guides/vocabulary/food")).to_string(),
        "guides/vocabulary/food already exists."
    );
    assert_eq!(
        FolderError::Missing(rel("notes/gone.md")).to_string(),
        "notes/gone.md does not exist."
    );
}

#[test]
fn a_stamp_is_pythons_st_mtime_ns_and_st_size() {
    let folder = Folder::new();
    let file = put(&folder.root, "progress.md", b"# My goals\n");
    set_mtime(&file, 1_764_603_012_123_456_789);
    let meta = fs::metadata(&file).expect("the file");

    let stamp = Stamp::of(&meta);

    assert_eq!(pair(&stamp), disk_stamp(&file));
    assert_eq!(stamp.size, 11);
    #[cfg(target_os = "linux")]
    assert_eq!(stamp.mtime_ns, 1_764_603_012_123_456_789);
    #[cfg(windows)]
    assert_eq!(stamp.mtime_ns, 1_764_603_012_123_456_700);
}

// ---------------------------------------------------------------- reading and writing

#[tokio::test]
async fn read_gives_the_text_and_its_stamp() {
    let folder = Folder::new();
    let store = folder.store();
    let path = rel("progress.md");
    let text = "---\ntype: progress\n---\n¡Ánimo! Keep going 💪\n";

    assert!(ok(store.read(&path).await, "read").is_none());
    assert!(
        ok(
            store.read(&rel("sessions/2026-12-01-1530.md")).await,
            "read"
        )
        .is_none(),
        "no folder"
    );

    ok(store.write(&path, "an older version\n").await, "write");
    ok(store.write(&path, text).await, "write");

    let read = ok(store.read(&path).await, "read").expect("the file");
    assert_eq!(
        read_of(&read),
        (text.to_owned(), disk_stamp(&folder.path("progress.md")))
    );
    assert_eq!(
        fs::read(folder.path("progress.md")).expect("read"),
        text.as_bytes(),
        "UTF-8, no BOM"
    );
}

#[tokio::test]
async fn reading_under_a_file_is_none() {
    // Python's `NotADirectoryError` is "not there", as `FileNotFoundError` is.
    let folder = Folder::new();
    put(&folder.root, "progress.md", b"# Goals\n");

    assert!(ok(folder.store().read(&rel("progress.md/x.md")).await, "read").is_none());
}

#[tokio::test]
async fn write_is_atomic_and_creates_parents() {
    // A temporary `.{name}.XXXXXXXX` file in the same folder, then a replace: a reader (Obsidian,
    // the learner's editor) never sees half a file. No temporary file remains.
    let folder = Folder::new();
    let spy = Spy::new();
    let store = folder.spied(&spy);

    ok(
        store.write(&rel("guides/a/b.md"), "# A guide\n").await,
        "write",
    );

    let target = folder.path("guides/a/b.md");
    assert_eq!(fs::read_to_string(&target).expect("read"), "# A guide\n");
    assert_eq!(
        files(&folder.root),
        expected_files(&[("guides/a/b.md", "# A guide\n")])
    );
    let replaced = spy.replaced();
    let [(temporary, destination)] = replaced.as_slice() else {
        panic!("one replace, not {replaced:?}");
    };
    let real_target = target.canonicalize().expect("the target");
    assert_eq!(
        destination.canonicalize().expect("the destination"),
        real_target
    );
    let parent = temporary.parent().expect("a parent");
    assert_eq!(
        parent.canonicalize().expect("the parent"),
        real_target.parent().expect("a parent"),
        "the temporary file is a sibling of the target"
    );
    let name = temporary
        .file_name()
        .expect("a name")
        .to_string_lossy()
        .into_owned();
    assert!(name.starts_with(".b.md."), "{name}");
    assert_eq!(name.chars().count(), ".b.md.".len() + 8, "{name}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_failed_write_keeps_the_old_file_when_the_disk_is_full() {
    // The disk fills up at the rename: the learner's file is still whole, and no temporary file
    // is left in their folder. The reason is the system's own words.
    fn no_space() -> io::Error {
        io::Error::from_raw_os_error(28)
    }
    let folder = Folder::new();
    let spy = Spy::new();
    let store = folder.spied(&spy);
    ok(
        store.write(&rel("progress.md"), "my goals\n").await,
        "write",
    );
    *spy.failure.lock().expect("the failure") = Some(no_space);

    let error = refused(
        store
            .write(&rel("progress.md"), "the agent's version\n")
            .await,
        "write",
    );

    assert_unavailable(&error, "written", reason::NO_SPACE, "a full disk");
    assert_eq!(
        files(&folder.root),
        expected_files(&[("progress.md", "my goals\n")])
    );
}

#[tokio::test]
async fn a_failed_write_keeps_the_old_file_when_the_error_has_no_errno() {
    // An error with no OS code: its text is the reason.
    fn gone() -> io::Error {
        io::Error::other("The drive went away")
    }
    let folder = Folder::new();
    let spy = Spy::new();
    let store = folder.spied(&spy);
    ok(
        store.write(&rel("progress.md"), "my goals\n").await,
        "write",
    );
    *spy.failure.lock().expect("the failure") = Some(gone);

    let error = refused(
        store
            .write(&rel("progress.md"), "the agent's version\n")
            .await,
        "write",
    );
    let guarded = refused(
        store
            .write_if_unchanged(&rel("notes.md"), "x\n", Expected::Absent)
            .await,
        "write_if_unchanged",
    );

    assert_unavailable(&error, "written", "The drive went away", "write");
    assert_unavailable(
        &guarded,
        "written",
        "The drive went away",
        "write_if_unchanged",
    );
    assert_eq!(
        files(&folder.root),
        expected_files(&[("progress.md", "my goals\n")])
    );
}

/// The disk (or the learner's quota) is full: ENOSPC, Windows' `ERROR_DISK_FULL`.
fn disk_full() -> io::Error {
    io::Error::from_raw_os_error(if cfg!(windows) { 112 } else { 28 })
}

/// The reason the store gives for [`disk_full`]: Python's `strerror`.
#[cfg(not(windows))]
fn disk_full_reason() -> String {
    "No space left on device".to_owned()
}

#[cfg(windows)]
fn disk_full_reason() -> String {
    system_text(112)
}

#[tokio::test]
async fn a_write_whose_data_cannot_reach_the_disk_keeps_the_old_file() {
    // On NFS or CIFS a full quota or disk shows only when the data is flushed, at the close:
    // Python's `with os.fdopen(...)` raised it there, so `_write` refused the write with the
    // system's reason, removed its temporary file and left the note alone. Here the flush fails:
    // the write is refused the same way, and the note is never replaced by the truncated
    // temporary file. Nothing else is left in the folder (`files` lists hidden ones too).
    let folder = Folder::new();
    put(&folder.root, "progress.md", b"my goals\n");
    let spy = Spy::new();
    *spy.sync_failure.lock().expect("the sync failure") = Some(disk_full);
    let store = folder.spied(&spy);

    let error = refused(
        store
            .write(&rel("progress.md"), "the agent's version\n")
            .await,
        "write",
    );

    assert_unavailable(&error, "written", &disk_full_reason(), "the flush failed");
    assert_eq!(
        files(&folder.root),
        expected_files(&[("progress.md", "my goals\n")])
    );
    assert_eq!(spy.replaced(), Vec::new(), "the note was replaced");
    assert_eq!(
        spy.steps(),
        owned(&["sync 20"]),
        "the whole text is flushed"
    );
}

#[tokio::test]
async fn a_guarded_write_whose_data_cannot_reach_the_disk_keeps_the_old_file() {
    // The same through `write_if_unchanged`, the guarded write the note-taker and the session
    // notes go through: a rewrite of a note read before, and a new note.
    let folder = Folder::new();
    put(&folder.root, "progress.md", b"my goals\n");
    let spy = Spy::new();
    let store = folder.spied(&spy);
    let read = ok(store.read(&rel("progress.md")).await, "read").expect("the note");
    *spy.sync_failure.lock().expect("the sync failure") = Some(disk_full);

    let rewrite = refused(
        store
            .write_if_unchanged(
                &rel("progress.md"),
                "the agent's version\n",
                guard(&read.stamp),
            )
            .await,
        "a rewrite",
    );
    let new = refused(
        store
            .write_if_unchanged(
                &rel("sessions/2026-12-01-1530.md"),
                "# A session\n",
                Expected::Absent,
            )
            .await,
        "a new note",
    );

    assert_unavailable(&rewrite, "written", &disk_full_reason(), "a rewrite");
    assert_unavailable(&new, "written", &disk_full_reason(), "a new note");
    assert_eq!(
        files(&folder.root),
        expected_files(&[("progress.md", "my goals\n")])
    );
    assert_eq!(spy.replaced(), Vec::new(), "a note was replaced");
    assert_eq!(spy.steps(), owned(&["sync 20", "sync 12"]));
}

#[tokio::test]
async fn a_write_reaches_the_disk_before_it_replaces_the_note() {
    // The whole text is flushed, and its error seen, before the temporary file takes the note's
    // place: a replace first could put data the disk never got where the note was.
    let folder = Folder::new();
    put(&folder.root, "progress.md", b"my goals\n");
    let spy = Spy::new();
    let store = folder.spied(&spy);

    ok(
        store
            .write(&rel("progress.md"), "the agent's version\n")
            .await,
        "write",
    );

    assert_eq!(spy.steps(), owned(&["sync 20", "replace"]));
    assert_eq!(
        files(&folder.root),
        expected_files(&[("progress.md", "the agent's version\n")])
    );
}

#[tokio::test]
async fn read_drops_a_byte_order_mark() {
    // Some Windows editors start a file with a BOM. It must not hide the front matter, which has
    // to open on the very first character.
    let folder = Folder::new();
    let file = put(
        &folder.root,
        "progress.md",
        "\u{feff}---\ntype: progress\n---\n# Mine\n".as_bytes(),
    );

    let read = ok(folder.store().read(&rel("progress.md")).await, "read").expect("the file");

    assert_eq!(
        read_of(&read),
        (
            "---\ntype: progress\n---\n# Mine\n".to_owned(),
            disk_stamp(&file)
        )
    );
}

#[tokio::test]
async fn read_replaces_bytes_that_are_not_utf8() {
    // A note saved as Latin-1 by another app still reads; the odd byte becomes U+FFFD. Only one
    // BOM goes, at the very start.
    let folder = Folder::new();
    put(
        &folder.root,
        "sessions/2026-12-01-1530.md",
        b"caf\xe9 con leche\n",
    );
    put(
        &folder.root,
        "two.md",
        "\u{feff}\u{feff}x\u{feff}".as_bytes(),
    );

    let store = folder.store();
    let read = ok(
        store.read(&rel("sessions/2026-12-01-1530.md")).await,
        "read",
    )
    .expect("a file");
    let two = ok(store.read(&rel("two.md")).await, "read").expect("a file");

    assert_eq!(read.text, "caf\u{fffd} con leche\n");
    assert_eq!(two.text, "\u{feff}x\u{feff}");
}

// ---------------------------------------------------------------- writes guarded by a stamp

#[tokio::test]
async fn write_if_unchanged() {
    let folder = Folder::new();
    let store = folder.store();
    let path = rel("sessions/2026-12-01-1530.md");
    let file = folder.path("sessions/2026-12-01-1530.md");

    // A new file: nothing expected, nothing there.
    assert!(ok(
        store
            .write_if_unchanged(&path, "notes: pending\n", Expected::Absent)
            .await,
        "new"
    ));
    assert_eq!(fs::read_to_string(&file).expect("read"), "notes: pending\n");

    // The stamp just read: the write goes through.
    let first = ok(store.read(&path).await, "read").expect("the file");
    assert!(ok(
        store
            .write_if_unchanged(&path, "notes: done\n", guard(&first.stamp))
            .await,
        "same"
    ));
    assert_eq!(fs::read_to_string(&file).expect("read"), "notes: done\n");

    // Another write since (the learner's, a different size): the old stamp is refused.
    let second = ok(store.read(&path).await, "read").expect("the file");
    ok(
        store
            .write(&path, "notes: done\n\nMy own paragraph.\n")
            .await,
        "write",
    );
    assert!(!ok(
        store
            .write_if_unchanged(
                &path,
                "notes: done\ntitle: Interview\n",
                guard(&second.stamp)
            )
            .await,
        "an old stamp"
    ));
    assert_eq!(
        fs::read_to_string(&file).expect("read"),
        "notes: done\n\nMy own paragraph.\n"
    );

    // Nothing expected, but the file exists: refused, untouched.
    assert!(!ok(
        store
            .write_if_unchanged(&path, "notes: pending\n", Expected::Absent)
            .await,
        "absent"
    ));
    assert_eq!(
        files(&folder.root),
        expected_files(&[(
            "sessions/2026-12-01-1530.md",
            "notes: done\n\nMy own paragraph.\n"
        )])
    );
}

#[tokio::test]
async fn write_if_unchanged_never_brings_a_deleted_file_back() {
    // Anti-goal: "A deleted file comes back". The learner deletes a file between the agent's read
    // and its write: the write is refused and the file stays gone.
    let folder = Folder::new();
    let store = folder.store();
    let path = rel("exercises/past-simple-irregular.md");
    ok(store.write(&path, "1. I ____ (go) home.\n").await, "write");
    let read = ok(store.read(&path).await, "read").expect("the file");

    fs::remove_file(folder.path("exercises/past-simple-irregular.md")).expect("deleted");

    assert!(!ok(
        store
            .write_if_unchanged(&path, "1. I went home. ✓\n", guard(&read.stamp))
            .await,
        "write_if_unchanged"
    ));
    assert!(!folder.path("exercises/past-simple-irregular.md").exists());
}

#[tokio::test]
async fn never_matches_no_file_yet_checks_the_path_and_the_file() {
    // `Expected::Never` is a version that does not read (Task 18): nothing is written, whether
    // the file is there or not, but a path leading out, or a file that cannot be checked, is
    // still reported.
    let folder = Folder::new();
    let outside = folder.outside();
    let store = folder.store();
    put(&folder.root, "progress.md", b"# Goals\n");

    assert!(!ok(
        store
            .write_if_unchanged(&rel("progress.md"), "x\n", Expected::Never)
            .await,
        "there"
    ));
    assert!(!ok(
        store
            .write_if_unchanged(&rel("new.md"), "x\n", Expected::Never)
            .await,
        "absent"
    ));
    let error = refused(
        store
            .write_if_unchanged(&rel("secret.md"), "x\n", Expected::Never)
            .await,
        "a link leading out",
    );

    assert_outside(&error, &leads_outside("secret.md"), "a link leading out");
    assert_eq!(
        fs::read_to_string(folder.path("progress.md")).expect("read"),
        "# Goals\n"
    );
    assert!(!folder.path("new.md").exists());
    assert_eq!(
        files(&outside),
        expected_files(&[("secret.md", OUTSIDE_TEXT)])
    );
}

#[cfg(unix)]
#[tokio::test]
async fn never_still_reports_a_file_that_cannot_be_checked() {
    let folder = Folder::new();
    self_link(&folder.root, "progress.md");

    let error = refused(
        folder
            .store()
            .write_if_unchanged(&rel("progress.md"), "x\n", Expected::Never)
            .await,
        "a link to itself",
    );

    assert_unavailable(&error, "read", reason::LOOP, "a link to itself");
}

// ---------------------------------------------------------------- the folder's bounds

#[tokio::test]
async fn paths_cannot_escape() {
    // Anti-goal: "Something is written outside the chosen folder". An absolute path, a `..` part,
    // or a path that resolves outside the folder through a link is refused, and nothing outside
    // changes. The absolute case names a file of the test's own, never a real system file.
    let folder = Folder::new();
    let outside = folder.outside();
    let store = folder.store();
    let absolute = outside
        .join("secret.md")
        .to_string_lossy()
        .replace('\\', "/");
    let absolute = if absolute.starts_with('/') {
        absolute
    } else {
        format!("/{absolute}")
    };
    for (name, expected) in [
        ("../x.md", not_inside("../x.md")),
        (absolute.as_str(), not_inside(&absolute)),
        ("guides/../progress.md", not_inside("guides/../progress.md")),
        ("link/secret.md", leads_outside("link/secret.md")),
        ("secret.md", leads_outside("secret.md")),
        ("dangling.md", leads_outside("dangling.md")),
    ] {
        let path = rel(name);
        assert_outside(
            &refused(store.read(&path).await, name),
            &expected,
            &format!("read {name}"),
        );
        assert_outside(
            &refused(store.write(&path, "overwritten\n").await, name),
            &expected,
            &format!("write {name}"),
        );
        assert_outside(
            &refused(
                store
                    .write_if_unchanged(&path, "overwritten\n", Expected::Absent)
                    .await,
                name,
            ),
            &expected,
            &format!("write_if_unchanged {name}"),
        );
    }

    assert_eq!(
        files(&outside),
        expected_files(&[("secret.md", OUTSIDE_TEXT)])
    );
    assert!(!folder.temp.path().join("x.md").exists());
}

#[tokio::test]
async fn list_cannot_escape() {
    let folder = Folder::new();
    folder.outside();
    let store = folder.store();
    for (name, expected) in [
        ("..", not_inside("..")),
        ("/etc", not_inside("/etc")),
        ("guides/..", not_inside("guides/..")),
        ("link", leads_outside("link")),
    ] {
        assert_outside(
            &refused(store.list(&rel(name), true).await, name),
            &expected,
            &format!("list {name}"),
        );
    }
}

#[tokio::test]
async fn paths_are_resolved_only_in_the_worker_thread() {
    // The folder may sit on a network share that hangs: resolving follows links, so on the
    // runtime's thread it would stall every open conversation. On a current-thread runtime, no
    // `resolve` runs on the test's own thread.
    for method in ["read", "write", "write_if_unchanged", "list"] {
        let folder = Folder::new();
        put(
            &folder.root,
            "sessions/2026-12-01-1530.md",
            b"notes: pending\n",
        );
        let spy = Spy::new();
        let store = folder.spied(&spy);
        let here = std::thread::current().id();

        match method {
            "read" => {
                ok(
                    store.read(&rel("sessions/2026-12-01-1530.md")).await,
                    method,
                );
            }
            "write" => ok(store.write(&rel("guides/new.md"), "# New\n").await, method),
            "write_if_unchanged" => {
                ok(
                    store
                        .write_if_unchanged(&rel("guides/new.md"), "# New\n", Expected::Absent)
                        .await,
                    method,
                );
            }
            _ => {
                ok(store.list(&rel("sessions"), true).await, method);
            }
        }

        let threads = spy.threads();
        assert!(
            !threads.is_empty(),
            "{method}: the containment check resolved nothing"
        );
        assert!(
            !threads.contains(&here),
            "{method}: resolved on the runtime's thread"
        );
    }
}

#[tokio::test]
async fn a_symlinked_learning_folder_is_used_as_is() {
    // The folder itself may be a link (a vault kept on another drive): only what resolves outside
    // its real path is refused.
    let temp = TempDir::new().expect("a temporary folder");
    let vault = temp.path().join("vault");
    fs::create_dir(&vault).expect("made");
    let link = temp.path().join("vault-link");
    link_dir(&vault, &link);
    let store = LocalFolderStore::new(link.clone());
    let path = rel("sessions/2026-12-01-1530.md");

    ok(store.ensure().await, "ensure");
    ok(store.write(&path, "notes: pending\n").await, "write");

    assert_eq!(
        files(&vault),
        expected_files(&[("sessions/2026-12-01-1530.md", "notes: pending\n")])
    );
    let read = ok(store.read(&path).await, "read").expect("the file");
    assert_eq!(read.text, "notes: pending\n");
    assert_eq!(
        listed(&ok(store.list(&rel("sessions"), false).await, "list")),
        owned(&["sessions/2026-12-01-1530.md"])
    );
    assert_eq!(store.root(), link.as_path());
}

// ---------------------------------------------------------------- ensure

#[tokio::test]
async fn ensure_creates_the_folder_and_leaves_nothing_behind() {
    // `mkdir -p`, then a write probe that is cleaned up: the learner's new folder is empty.
    let temp = TempDir::new().expect("a temporary folder");
    let root = temp
        .path()
        .join("home")
        .join("learner")
        .join("English notes");
    let store = LocalFolderStore::new(root.clone());

    ok(store.ensure().await, "ensure");
    ok(store.ensure().await, "an existing folder is fine");

    assert!(root.is_dir());
    assert_eq!(names(&root), Vec::<String>::new());
}

#[cfg(unix)]
#[tokio::test]
async fn ensure_reports_unwritable_folder() {
    if !permissions_apply() {
        return;
    }
    for missing in [false, true] {
        let temp = TempDir::new().expect("a temporary folder");
        let locked = temp.path().join("locked");
        fs::create_dir(&locked).expect("made");
        let root = if missing {
            locked.join("notes")
        } else {
            locked.clone()
        };
        let (error, left) = {
            let _mode = Mode::set(&locked, 0o555);
            let error = refused(LocalFolderStore::new(root).ensure().await, "ensure");
            (error, names(&locked))
        };

        assert_unavailable(
            &error,
            "used",
            reason::ACCESS,
            &format!("missing: {missing}"),
        );
        assert_eq!(left, Vec::<String>::new(), "no probe left behind");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn ensure_reports_a_file_in_the_way() {
    // The saved path is a file, not a folder: the folder is unavailable, whoever runs the api.
    let temp = TempDir::new().expect("a temporary folder");
    let root = temp.path().join("notes");
    fs::write(&root, "not a folder\n").expect("written");

    let error = refused(LocalFolderStore::new(root.clone()).ensure().await, "ensure");

    assert_unavailable(&error, "used", reason::EXISTS, "a file in the way");
    assert_eq!(fs::read_to_string(&root).expect("read"), "not a folder\n");
}

#[cfg(unix)]
#[tokio::test]
async fn ensure_reports_a_nul_in_the_folder_as_python_does() {
    // A folder saved with a NUL (JSON can carry one): Python 3.14's `os.mkdir` refuses it with
    // "mkdir: embedded null character in path", which `ensure` reports as the folder unusable.
    let temp = TempDir::new().expect("a temporary folder");
    let mut root = temp.path().as_os_str().to_owned();
    root.push("/a\0b");

    let error = refused(
        LocalFolderStore::new(PathBuf::from(root)).ensure().await,
        "ensure",
    );

    assert_unavailable(
        &error,
        "used",
        "mkdir: embedded null character in path",
        "a NUL in the folder",
    );
    assert_eq!(names(temp.path()), Vec::<String>::new());
}

// ---------------------------------------------------------------- listing

#[tokio::test]
async fn list_skips_dot_folders() {
    // The agent's `.tutor/` and Obsidian's `.obsidian/` are not learning material.
    let folder = Folder::new();
    for relative in [
        ".tutor/state.json",
        ".obsidian/workspace.json",
        "guides/.trash/old.md",
        "guides/job/talking-about-experience.md",
        "progress.md",
        "sessions/2026-12-01-1530.md",
    ] {
        put(&folder.root, relative, b"x\n");
    }

    let found = ok(folder.store().list(&rel("."), true).await, "list");

    assert_eq!(
        listed(&found),
        owned(&[
            "guides/job/talking-about-experience.md",
            "progress.md",
            "sessions/2026-12-01-1530.md",
        ])
    );
}

#[tokio::test]
async fn list_gives_markdown_and_json_files_sorted() {
    // Paths come back relative to the folder, as `read` takes them, not to the listed directory.
    // A missing directory lists nothing.
    let folder = Folder::new();
    for relative in [
        "sessions/2026-12-02-0900.md",
        "sessions/2026-12-01-1530.md",
        "sessions/draft.txt",
        "sessions/old/2025-01-01-0800.md",
        "progress.md",
        "picture.png",
        "data.json",
        ".tutor/state.json",
    ] {
        put(&folder.root, relative, b"x\n");
    }
    let store = folder.store();

    assert_eq!(
        listed(&ok(store.list(&rel("."), false).await, "list")),
        owned(&["data.json", "progress.md"])
    );
    assert_eq!(
        listed(&ok(store.list(&rel("sessions"), false).await, "list")),
        owned(&["sessions/2026-12-01-1530.md", "sessions/2026-12-02-0900.md"])
    );
    assert_eq!(
        listed(&ok(store.list(&rel("sessions"), true).await, "list")),
        owned(&[
            "sessions/2026-12-01-1530.md",
            "sessions/2026-12-02-0900.md",
            "sessions/old/2025-01-01-0800.md",
        ])
    );
    assert_eq!(
        listed(&ok(store.list(&rel(".tutor"), false).await, "list")),
        owned(&[".tutor/state.json"])
    );
    assert!(
        ok(store.list(&rel("exercises"), true).await, "list").is_empty(),
        "nothing is due"
    );
}

#[tokio::test]
async fn list_leaves_out_links_that_lead_outside() {
    // A file whose link leads out of the folder (or to a file that does not exist out there) is
    // not listed, so nothing goes on to read it. A link to a file inside is listed. A temporary
    // file an interrupted write left behind is not material either.
    let folder = Folder::new();
    let outside = folder.outside();
    put(&folder.root, "sessions/2026-12-01-1530.md", b"x\n");
    link_file(
        &outside.join("secret.md"),
        &folder.path("sessions/elsewhere.md"),
    );
    link_file(
        &folder.path("sessions/2026-12-01-1530.md"),
        &folder.path("sessions/latest.md"),
    );
    put(
        &folder.root,
        "sessions/.2026-12-02-0900.md.k2j3h4ab",
        b"half a no",
    );
    let store = folder.store();

    let found = ok(store.list(&rel("."), true).await, "list");

    // `secret.md`, `dangling.md` and the `link/` folder at the top lead outside too.
    let expected = owned(&["sessions/2026-12-01-1530.md", "sessions/latest.md"]);
    assert_eq!(listed(&found), expected);
    assert_eq!(
        listed(&ok(store.list(&rel("sessions"), false).await, "list")),
        expected
    );
}

#[tokio::test]
async fn list_of_a_file_or_a_missing_folder_is_empty() {
    // Only a folder that exists and cannot be read is reported: a missing one, or a file where
    // the folder would be, lists nothing.
    let folder = Folder::new();
    put(&folder.root, "exercises", b"my own file\n");
    let store = folder.store();

    assert!(
        ok(store.list(&rel("exercises"), true).await, "a file").is_empty(),
        "nothing is due"
    );
    assert!(
        ok(store.list(&rel("guides/job"), true).await, "missing").is_empty(),
        "nothing is due"
    );
    assert!(
        ok(
            store.list(&rel("exercises/sub"), false).await,
            "under a file"
        )
        .is_empty(),
        "nothing is due"
    );
}

// ---------------------------------------------------------------- a folder that fails

#[cfg(unix)]
#[tokio::test]
async fn an_unreadable_start_folder_is_reported() {
    // Review Focus 2. A folder that exists but cannot be read (mode 0o000: the permissions
    // changed) is not "no notes": `list` and `scan` report the folder unavailable, with the
    // reason, from the probe of its first entry. The folder is left as it was.
    if !permissions_apply() {
        return;
    }
    for directory in ["sessions", "."] {
        for recursive in [false, true] {
            let folder = Folder::new();
            put(
                &folder.root,
                "sessions/2026-12-01-1530.md",
                b"notes: pending\n",
            );
            let store = folder.store();
            let what = format!("{directory}, recursive: {recursive}");
            let (listing, scanning) = {
                // `learning/.` cannot be changed back once `learning` is 0o000: the folder itself.
                let locked = if directory == "." {
                    folder.root.clone()
                } else {
                    folder.path(directory)
                };
                let _mode = Mode::set(&locked, 0o000);
                (
                    refused(store.list(&rel(directory), recursive).await, &what),
                    refused(store.scan(&rel(directory), recursive).await, &what),
                )
            };

            assert_unavailable(&listing, "read", reason::ACCESS, &format!("list {what}"));
            assert_unavailable(&scanning, "read", reason::ACCESS, &format!("scan {what}"));
            assert_eq!(
                files(&folder.root),
                expected_files(&[("sessions/2026-12-01-1530.md", "notes: pending\n")])
            );
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn an_unreadable_subfolder_is_skipped_silently() {
    // Review Focus 2. Only the folder asked for must be readable: a subfolder that cannot be read
    // is skipped, as `os.walk` skips it without `onerror`, and the rest of the walk lists
    // everything else. `scan` still lists the locked folder itself (its stamp can be taken).
    if !permissions_apply() {
        return;
    }
    let folder = Folder::new();
    for relative in [
        "guides/grammar/past-simple.md",
        "guides/job/interviews.md",
        "progress.md",
        "sessions/2026-12-01-1530.md",
    ] {
        put(&folder.root, relative, b"x\n");
    }
    let store = folder.store();

    let _job = Mode::set(&folder.path("guides/job"), 0o000);
    let _sessions = Mode::set(&folder.path("sessions"), 0o000);
    let everything = ok(store.list(&rel("."), true).await, "list");
    let guides = ok(store.list(&rel("guides"), true).await, "list");
    let top = ok(store.list(&rel("."), false).await, "list");
    let scanned_all = scanned(&ok(store.scan(&rel("."), true).await, "scan"));
    let scanned_guides = scanned(&ok(store.scan(&rel("guides"), true).await, "scan"));
    let expected_all = vec![
        entry(&folder.root, "guides", "folder"),
        entry(&folder.root, "guides/grammar", "folder"),
        entry(&folder.root, "guides/grammar/past-simple.md", "file"),
        entry(&folder.root, "guides/job", "folder"),
        entry(&folder.root, "progress.md", "file"),
        entry(&folder.root, "sessions", "folder"),
    ];

    assert_eq!(
        listed(&everything),
        owned(&["guides/grammar/past-simple.md", "progress.md"])
    );
    assert_eq!(listed(&guides), owned(&["guides/grammar/past-simple.md"]));
    assert_eq!(listed(&top), owned(&["progress.md"]));
    assert_eq!(scanned_all, expected_all);
    assert_eq!(scanned_guides, expected_all[1..4].to_vec());
}

#[cfg(unix)]
#[tokio::test]
async fn a_file_that_cannot_be_read_makes_the_folder_unavailable() {
    // Anything but "not there" surfaces as `Unavailable`, with the reason, so the caller can
    // report it (and fall back to `VT_NOTES_DIR`). The file is left as it was.
    let applies = permissions_apply();
    for (case, expected) in [
        ("a link to itself", reason::LOOP),
        ("a folder where the file goes", reason::IS_A_FOLDER),
        ("a file nobody may read", reason::ACCESS),
    ] {
        if case == "a file nobody may read" && !applies {
            continue;
        }
        let folder = Folder::new();
        let file = folder.path("progress.md");
        match case {
            "a link to itself" => {
                self_link(&folder.root, "progress.md");
            }
            "a folder where the file goes" => fs::create_dir(&file).expect("made"),
            _ => {
                put(&folder.root, "progress.md", b"# My goals\n");
            }
        }
        let error = {
            let _mode = (case == "a file nobody may read").then(|| Mode::set(&file, 0o000));
            refused(folder.store().read(&rel("progress.md")).await, case)
        };

        assert_unavailable(&error, "read", expected, case);
        if case == "a file nobody may read" {
            assert_eq!(fs::read(&file).expect("read"), b"# My goals\n");
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_guarded_write_that_cannot_check_the_file_makes_the_folder_unavailable() {
    // `write_if_unchanged` cannot tell whether the learner changed the file: it writes nothing
    // and reports the folder unavailable, rather than guessing either way.
    let applies = permissions_apply();
    for (case, expected) in [
        ("a link to itself", reason::LOOP),
        ("a folder nobody may enter", reason::ACCESS),
    ] {
        if case == "a folder nobody may enter" && !applies {
            continue;
        }
        let folder = Folder::new();
        let sessions = folder.path("sessions");
        if case == "a link to itself" {
            self_link(&folder.root, "sessions/2026-12-01-1530.md");
        } else {
            put(
                &folder.root,
                "sessions/2026-12-01-1530.md",
                b"notes: pending\n",
            );
        }
        let error = {
            // Listable, but nothing inside can be reached.
            let _mode = (case == "a folder nobody may enter").then(|| Mode::set(&sessions, 0o600));
            refused(
                folder
                    .store()
                    .write_if_unchanged(
                        &rel("sessions/2026-12-01-1530.md"),
                        "notes: done\n",
                        Expected::Absent,
                    )
                    .await,
                case,
            )
        };

        assert_unavailable(&error, "read", expected, case);
        if case == "a link to itself" {
            assert!(
                fs::symlink_metadata(sessions.join("2026-12-01-1530.md"))
                    .expect("the link")
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(names(&sessions), owned(&["2026-12-01-1530.md"]));
        } else {
            assert_eq!(
                files(&folder.root),
                expected_files(&[("sessions/2026-12-01-1530.md", "notes: pending\n")])
            );
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_write_that_fails_makes_the_folder_unavailable() {
    // The learner made a file called `guides`, or a folder read-only: the write reports the
    // folder unavailable, with the reason, and leaves no temporary file behind.
    let applies = permissions_apply();
    for (case, expected) in [
        ("a file where a folder goes", reason::NOT_A_FOLDER),
        ("a read-only folder", reason::ACCESS),
    ] {
        if case == "a read-only folder" && !applies {
            continue;
        }
        let folder = Folder::new();
        let (path, before, _mode) = if case == "a file where a folder goes" {
            put(&folder.root, "guides", b"my own file\n");
            (
                rel("guides/grammar/past-simple.md"),
                expected_files(&[("guides", "my own file\n")]),
                None,
            )
        } else {
            put(
                &folder.root,
                "exercises/past-simple-irregular.md",
                b"1. I ____ (go) home.\n",
            );
            (
                rel("exercises/articles.md"),
                expected_files(&[(
                    "exercises/past-simple-irregular.md",
                    "1. I ____ (go) home.\n",
                )]),
                Some(Mode::set(&folder.path("exercises"), 0o555)),
            )
        };
        let store = folder.store();

        let written = refused(store.write(&path, "1. ____ apple a day.\n").await, case);
        let guarded = refused(
            store
                .write_if_unchanged(&path, "1. ____ apple a day.\n", Expected::Absent)
                .await,
            case,
        );

        assert_unavailable(&written, "written", expected, &format!("write, {case}"));
        assert_unavailable(
            &guarded,
            "written",
            expected,
            &format!("write_if_unchanged, {case}"),
        );
        assert_eq!(files(&folder.root), before, "{case}");
    }
}

// ---------------------------------------------------------------- never outside, deeper

#[tokio::test]
async fn a_new_folder_under_a_link_is_never_created_outside() {
    // Anti-goal: "Something is written outside the chosen folder". A path that goes through a
    // linked folder into folders that do not exist yet is refused before any folder is made: not
    // under `link/` (a link to a real folder outside), nor under `drafts/` (a link to a folder
    // outside that does not exist yet).
    let folder = Folder::new();
    let outside = folder.outside();
    link_dir(&outside.join("missing"), &folder.path("drafts"));
    let store = folder.store();

    for name in ["link/new/deeper.md", "drafts/a.md", "drafts/b/c.md"] {
        let path = rel(name);
        assert_outside(
            &refused(store.write(&path, "overwritten\n").await, name),
            &leads_outside(name),
            &format!("write {name}"),
        );
        assert_outside(
            &refused(
                store
                    .write_if_unchanged(&path, "overwritten\n", Expected::Absent)
                    .await,
                name,
            ),
            &leads_outside(name),
            &format!("write_if_unchanged {name}"),
        );
        let parent = path.parent();
        assert_outside(
            &refused(store.list(&parent, true).await, name),
            &leads_outside(parent.as_str()),
            &format!("list {parent}"),
        );
    }

    assert_eq!(names(&outside), owned(&["secret.md"]));
}

#[tokio::test]
async fn a_folder_linked_in_before_the_write_lands_is_not_written_through() {
    // Anti-goal: "Something is written outside the chosen folder". The path passes the text check,
    // and the write goes to a worker thread. Meanwhile `guides/` appears as a link to a folder
    // outside (another app, a sync tool, a script of the learner's): here, just before the
    // worker's first `resolve`. Where the file lands is checked when it lands: the write is
    // refused and nothing reaches the folder outside.
    for method in ["write", "write_if_unchanged"] {
        let folder = Folder::new();
        let outside = folder.outside();
        let spy = Spy::new();
        let (target, link) = (outside.clone(), folder.path("guides"));
        *spy.before_first_resolve.lock().expect("the hook") =
            Some(Box::new(move || link_dir(&target, &link)));
        let store = folder.spied(&spy);
        let path = rel("guides/grammar/past-simple.md");

        let error = if method == "write" {
            refused(store.write(&path, "# Past simple\n").await, method)
        } else {
            refused(
                store
                    .write_if_unchanged(&path, "# Past simple\n", Expected::Absent)
                    .await,
                method,
            )
        };

        assert_outside(
            &error,
            &leads_outside("guides/grammar/past-simple.md"),
            method,
        );
        assert!(
            fs::symlink_metadata(folder.path("guides")).is_ok(),
            "{method}: the link did appear"
        );
        assert_eq!(names(&outside), owned(&["secret.md"]), "{method}");
        assert_eq!(
            files(&outside),
            expected_files(&[("secret.md", OUTSIDE_TEXT)])
        );
    }
}

#[tokio::test]
async fn the_folder_itself_is_never_written_from_beside_it() {
    // Anti-goal: "Something is written outside the chosen folder". `.` is the folder itself,
    // whose parent is outside it: a write there must not put a temporary file beside the learning
    // folder, even for a moment. It is refused on its text alone.
    for name in [".", ""] {
        let folder = Folder::new();
        let spy = Spy::new();
        let store = folder.spied(&spy);

        let error = refused(store.write(&rel(name), "x\n").await, name);

        assert_outside(&error, &not_inside("."), &format!("{name:?}"));
        assert_eq!(spy.replaced(), Vec::new(), "{name:?}");
        assert_eq!(names(folder.temp.path()), owned(&["learning"]), "{name:?}");
        assert!(files(&folder.root).is_empty(), "{name:?}");
    }
}

#[tokio::test]
async fn windows_style_names_stay_inside() {
    // On a Unix host a backslash is part of a file name, not a separator, and `C:` is an ordinary
    // folder name; on Windows both lead elsewhere. Whatever such a path becomes (a file with an
    // odd name, or a refusal), it stays inside the learning folder.
    for name in [
        "..\\..\\x.md",
        "guides\\..\\..\\x.md",
        "C:\\Windows\\x.md",
        "C:/Users/learner/x.md",
        "\\\\server\\share\\x.md",
    ] {
        let folder = Folder::new();
        let outcome = folder.store().write(&rel(name), "x\n").await;

        if let Err(error) = &outcome {
            assert!(
                matches!(error, FolderError::Outside(_)),
                "{name}: {}",
                described(error)
            );
        }
        assert_eq!(names(folder.temp.path()), owned(&["learning"]), "{name}");
        let written: Vec<String> = files(&folder.root).into_values().collect();
        assert!(
            written.is_empty() || written == owned(&["x\n"]),
            "{name}: {written:?}"
        );
    }
}

// ---------------------------------------------------------------- the learner, at the same time

#[tokio::test]
async fn a_same_size_edit_with_a_later_mtime_is_seen() {
    // Review Focus 1. The learner fixes a typo ("teh" → "the"): same size, a later modification
    // time (here a second later, as on a 2 s FAT clock). The agent's write guarded by the stamp it
    // read before is refused.
    let folder = Folder::new();
    let store = folder.store();
    let file = put(
        &folder.root,
        "progress.md",
        b"# My goals\n- teh interview\n",
    );
    let read = ok(store.read(&rel("progress.md")).await, "read").expect("the file");

    fs::write(&file, b"# My goals\n- the interview\n").expect("the learner's edit");
    set_mtime(&file, read.stamp.mtime_ns + 1_000_000_000);

    let text = format!("{}- Phrasal verbs\n", read.text);
    assert!(!ok(
        store
            .write_if_unchanged(&rel("progress.md"), &text, guard(&read.stamp))
            .await,
        "write_if_unchanged"
    ));
    assert_eq!(
        fs::read(&file).expect("read"),
        b"# My goals\n- the interview\n"
    );
}

#[tokio::test]
async fn an_edit_keeping_size_and_mtime_is_not_seen_as_in_python() {
    // Review Focus 1: Python's own limit, kept and pinned so it never gets worse. An edit that
    // keeps both the size and the modification time (a coarse clock, a sync tool restoring times)
    // has the stamp read before: the guarded write goes through over it, as in Python.
    let folder = Folder::new();
    let store = folder.store();
    let file = put(
        &folder.root,
        "progress.md",
        b"# My goals\n- teh interview\n",
    );
    let read = ok(store.read(&rel("progress.md")).await, "read").expect("the file");

    fs::write(&file, b"# My goals\n- the interview\n").expect("the learner's edit");
    set_mtime(&file, read.stamp.mtime_ns);
    assert_eq!(
        disk_stamp(&file),
        pair(&read.stamp),
        "the stamp is the one read"
    );

    let text = format!("{}- Phrasal verbs\n", read.text);
    assert!(ok(
        store
            .write_if_unchanged(&rel("progress.md"), &text, guard(&read.stamp))
            .await,
        "write_if_unchanged"
    ));
    assert_eq!(fs::read_to_string(&file).expect("read"), text);
}

#[tokio::test]
async fn the_stamp_read_never_belongs_to_a_newer_version() {
    // Anti-goal: "The learner's edits get overwritten". The learner's editor saves `progress.md`
    // (a new file replacing the old) just after the agent opened it and before the bytes are read.
    // The stamp `read` gives must be the read text's, the opened handle's, never the new
    // version's: otherwise the agent's change to the old text, guarded by that stamp, would go
    // through and replace what the learner just wrote.
    let folder = Folder::new();
    let old = "---\ngoals: [Phrasal verbs]\n---\n";
    let learners = "---\ngoals: [Phrasal verbs, Job interview]\n---\n";
    let file = put(&folder.root, "progress.md", old.as_bytes());
    let spy = Spy::new();
    let saved = Arc::new(Mutex::new(false));
    let (path, flag) = (file.clone(), Arc::clone(&saved));
    *spy.after_first_open.lock().expect("the hook") = Some(Box::new(move || {
        let fresh = path.with_file_name(".progress.md.editor");
        fs::write(&fresh, learners).expect("the editor's file");
        fs::rename(&fresh, &path).expect("the editor's save");
        *flag.lock().expect("the flag") = true;
    }));
    let store = folder.spied(&spy);

    let read = ok(store.read(&rel("progress.md")).await, "read").expect("the file");

    assert!(
        *saved.lock().expect("the flag"),
        "the learner saved while the agent was reading"
    );
    assert_eq!(read.text, old, "the text of the file opened");
    let text = format!("{}focus: articles\n", read.text);
    assert!(!ok(
        store
            .write_if_unchanged(&rel("progress.md"), &text, guard(&read.stamp))
            .await,
        "write_if_unchanged"
    ));
    assert_eq!(fs::read_to_string(&file).expect("read"), learners);
}

// ---------------------------------------------------------------- names a person uses

/// The process's umask, from `/proc/self/status`.
#[cfg(target_os = "linux")]
fn umask() -> u32 {
    let status = fs::read_to_string("/proc/self/status").expect("/proc/self/status");
    let line = status
        .lines()
        .find_map(|line| line.strip_prefix("Umask:"))
        .expect("a Umask line");
    u32::from_str_radix(line.trim(), 8).expect("an octal umask")
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn written_files_get_the_learners_usual_permissions() {
    // The folder is the learner's, opened by their editor, sync tool or backup. A new file gets
    // what any new file gets (0o666 less the umask, as the folders the store makes get 0o777 less
    // it), and a rewritten file keeps its own permissions: not the temporary file's private 0o600.
    let folder = Folder::new();
    let store = folder.store();
    let mask = umask();
    let session = rel("sessions/2026-12-01-1530.md");
    ok(store.write(&session, "notes: pending\n").await, "write");
    let mine = put(&folder.root, "progress.md", b"# My goals\n");
    set_mode(&mine, 0o664);
    let read = ok(store.read(&rel("progress.md")).await, "read").expect("the file");

    assert!(ok(
        store
            .write_if_unchanged(
                &rel("progress.md"),
                "# My goals\n- Interviews\n",
                guard(&read.stamp)
            )
            .await,
        "write_if_unchanged"
    ));

    assert_eq!(mode_of(&folder.path("sessions")), 0o777 & !mask);
    assert_eq!(
        mode_of(&folder.path("sessions/2026-12-01-1530.md")),
        0o666 & !mask
    );
    assert_eq!(mode_of(&mine), 0o664);
}

#[tokio::test]
async fn spaces_and_accents_in_folder_and_file_names() {
    // A Spanish speaker's folder and a learner-made guide: spaces, accents, `ñ`, parentheses.
    let temp = TempDir::new().expect("a temporary folder");
    let root = temp.path().join("Mis notas").join("Inglés con Ñoño");
    let store = LocalFolderStore::new(root.clone());
    let path = rel("guides/gramática/pasado simple (irregular).md");
    let text = "# Pasado simple\n¿Qué hiciste ayer?\n";

    ok(store.ensure().await, "ensure");
    ok(store.write(&path, "# Borrador\n").await, "write");
    let read = ok(store.read(&path).await, "read").expect("the file");
    assert!(ok(
        store
            .write_if_unchanged(&path, text, guard(&read.stamp))
            .await,
        "guarded"
    ));

    assert_eq!(
        listed(&ok(store.list(&rel("guides"), true).await, "list")),
        owned(&["guides/gramática/pasado simple (irregular).md"])
    );
    assert_eq!(
        listed(&ok(
            store.list(&rel("guides/gramática"), false).await,
            "list"
        )),
        owned(&["guides/gramática/pasado simple (irregular).md"])
    );
    assert_eq!(
        files(&root),
        expected_files(&[("guides/gramática/pasado simple (irregular).md", text)])
    );
}

#[test]
fn a_relative_folder_is_taken_from_where_the_api_runs() {
    // `just dev-api` sets `VT_NOTES_DIR=data/notes`, relative to the working directory: paths
    // still come back relative to the folder, and the bounds still hold. Run in a child process
    // whose working directory is a temporary folder, as no test may change this process's.
    let temp = TempDir::new().expect("a temporary folder");
    let output = Command::new(std::env::current_exe().expect("the test binary"))
        .args([
            "child_relative_folder",
            "--exact",
            "--ignored",
            "--test-threads=1",
        ])
        .env(CHILD, "1")
        .env_remove("RUST_MIN_STACK")
        .current_dir(temp.path())
        .output()
        .expect("the test binary runs");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        output.status.success(),
        "the child failed:\n{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("1 passed"),
        "the child did not run:\n{stdout}"
    );
    assert_eq!(
        files(temp.path()),
        expected_files(&[("data/notes/sessions/2026-12-01-1530.md", "notes: pending\n")])
    );
}

#[test]
#[ignore = "run by a_relative_folder_is_taken_from_where_the_api_runs, in a child process"]
fn child_relative_folder() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    runtime.block_on(async {
        let store = LocalFolderStore::new(PathBuf::from("data/notes"));
        let path = rel("sessions/2026-12-01-1530.md");

        ok(store.ensure().await, "ensure");
        ok(store.write(&path, "notes: pending\n").await, "write");

        assert_eq!(
            listed(&ok(store.list(&rel("."), true).await, "list")),
            owned(&["sessions/2026-12-01-1530.md"])
        );
        let read = ok(store.read(&path).await, "read").expect("the file");
        assert_eq!(read.text, "notes: pending\n");
        assert_outside(
            &refused(store.write(&rel("../escaped.md"), "x\n").await, "escape"),
            &not_inside("../escaped.md"),
            "a relative folder",
        );
    });
}

// ---------------------------------------------------------------- the library: scan

#[tokio::test]
async fn scan_lists_folders_and_notes() {
    // Every folder and every `.md` and `.json` file, each with its stamp (a folder's own mtime and
    // size), relative to the learning folder and sorted by path. Dot-entries, other files, and
    // links leading out of the folder are left out. `recursive: false` lists one level; a missing
    // folder lists nothing.
    let folder = Folder::new();
    let outside = folder.outside();
    for relative in [
        "progress.md",
        "data.json",
        "picture.png",
        "sessions/2026-12-01-1530.md",
        "sessions/.2026-12-02-0900.md.k2j3h4ab",
        "guides/grammar/past-simple.md",
        "guides/.drafts/idea.md",
        ".tutor/state.json",
        ".trash/notes/a.md",
        ".obsidian/workspace.json",
    ] {
        put(&folder.root, relative, b"x\n");
    }
    fs::create_dir(folder.path("exercises")).expect("an empty folder of the tree");
    link_dir(&outside, &folder.path("guides/elsewhere"));
    link_file(
        &outside.join("secret.md"),
        &folder.path("sessions/secret.md"),
    );
    let store = folder.store();
    let root = folder.root.as_path();

    let everything = scanned(&ok(store.scan(&rel(""), true).await, "scan"));
    let top = scanned(&ok(store.scan(&rel(""), false).await, "scan"));
    let guides = scanned(&ok(store.scan(&rel("guides"), true).await, "scan"));
    let guides_top = scanned(&ok(store.scan(&rel("guides"), false).await, "scan"));

    assert_eq!(
        everything,
        vec![
            entry(root, "data.json", "file"),
            entry(root, "exercises", "folder"),
            entry(root, "guides", "folder"),
            entry(root, "guides/grammar", "folder"),
            entry(root, "guides/grammar/past-simple.md", "file"),
            entry(root, "progress.md", "file"),
            entry(root, "sessions", "folder"),
            entry(root, "sessions/2026-12-01-1530.md", "file"),
        ]
    );
    assert_eq!(
        scanned(&ok(store.scan(&rel("."), true).await, "scan")),
        everything
    );
    assert_eq!(
        top,
        vec![
            entry(root, "data.json", "file"),
            entry(root, "exercises", "folder"),
            entry(root, "guides", "folder"),
            entry(root, "progress.md", "file"),
            entry(root, "sessions", "folder"),
        ]
    );
    assert_eq!(
        guides,
        vec![
            entry(root, "guides/grammar", "folder"),
            entry(root, "guides/grammar/past-simple.md", "file"),
        ]
    );
    assert_eq!(guides_top, vec![entry(root, "guides/grammar", "folder")]);
    assert!(
        ok(store.scan(&rel("exercises"), true).await, "scan").is_empty(),
        "nothing is due"
    );
    assert!(
        ok(store.scan(&rel("vocabulary/food"), true).await, "scan").is_empty(),
        "nothing is due"
    );
}

#[tokio::test]
async fn scan_cannot_escape() {
    let folder = Folder::new();
    folder.outside();
    let store = folder.store();
    for (name, expected) in [
        ("..", not_inside("..")),
        ("/etc", not_inside("/etc")),
        ("guides/..", not_inside("guides/..")),
        ("link", leads_outside("link")),
    ] {
        assert_outside(
            &refused(store.scan(&rel(name), true).await, name),
            &expected,
            &format!("scan {name}"),
        );
    }
}

// ---------------------------------------------------------------- the library: new folders

#[tokio::test]
async fn make_folder() {
    // A new folder, with the folders it needs on the way (`mkdir -p`). An entry already there,
    // folder or file, is refused with `Exists` and left as it was. A folder under a link leading
    // out is never made.
    let folder = Folder::new();
    let outside = folder.outside();
    let store = folder.store();

    ok(
        store.make_folder(&rel("guides/vocabulary/food")).await,
        "make_folder",
    );

    assert!(folder.path("guides/vocabulary/food").is_dir());
    assert!(
        names(&folder.path("guides/vocabulary/food")).is_empty(),
        "nothing is due"
    );

    let again = refused(
        store.make_folder(&rel("guides/vocabulary/food")).await,
        "again",
    );
    assert!(
        matches!(again, FolderError::Exists(_)),
        "{}",
        described(&again)
    );
    assert_eq!(again.to_string(), "guides/vocabulary/food already exists.");

    put(&folder.root, "notes.md", b"my notes\n");
    let file = refused(store.make_folder(&rel("notes.md")).await, "a file");
    assert!(
        matches!(file, FolderError::Exists(_)),
        "{}",
        described(&file)
    );
    assert_eq!(
        fs::read(folder.path("notes.md")).expect("read"),
        b"my notes\n"
    );

    assert_outside(
        &refused(store.make_folder(&rel("link/new")).await, "link/new"),
        &leads_outside("link/new"),
        "make_folder under a link",
    );
    assert_eq!(names(&outside), owned(&["secret.md"]));
}

// ---------------------------------------------------------------- the library: moves

#[tokio::test]
async fn move_entry() {
    // A rename, a move into another folder, and a folder moved with everything in it.
    let folder = Folder::new();
    put(&folder.root, "notes/a.md", b"# A\n");
    put(&folder.root, "guides/job/interviews.md", b"# Interviews\n");
    put(&folder.root, "guides/job/cv/tips.md", b"# Tips\n");
    fs::create_dir(folder.path("archive")).expect("made");
    let store = folder.store();

    ok(
        store
            .move_entry(&rel("notes/a.md"), &rel("notes/b.md"))
            .await,
        "rename",
    );
    ok(
        store
            .move_entry(&rel("notes/b.md"), &rel("archive/b.md"))
            .await,
        "move",
    );
    ok(
        store
            .move_entry(&rel("guides/job"), &rel("guides/work"))
            .await,
        "folder",
    );

    assert_eq!(
        files(&folder.root),
        expected_files(&[
            ("archive/b.md", "# A\n"),
            ("guides/work/cv/tips.md", "# Tips\n"),
            ("guides/work/interviews.md", "# Interviews\n"),
        ])
    );
    assert!(names(&folder.path("notes")).is_empty(), "nothing is due");
    assert_eq!(names(&folder.path("guides")), owned(&["work"]));
}

#[tokio::test]
async fn move_of_a_missing_entry() {
    // The learner deleted it in Obsidian a moment ago: `Missing`, and nothing appears at the
    // target.
    let folder = Folder::new();
    put(&folder.root, "notes/a.md", b"# A\n");

    let error = refused(
        folder
            .store()
            .move_entry(&rel("notes/gone.md"), &rel("notes/b.md"))
            .await,
        "move",
    );

    assert!(
        matches!(error, FolderError::Missing(_)),
        "{}",
        described(&error)
    );
    assert_eq!(error.to_string(), "notes/gone.md does not exist.");
    assert_eq!(names(&folder.path("notes")), owned(&["a.md"]));
}

#[tokio::test]
async fn move_never_overwrites() {
    // Anti-goal: "Text the learner typed is lost". A move onto an existing entry is refused with
    // `Exists`, and both are left as they were. A plain rename would replace a file, and an
    // empty folder, without a word.
    for (source, target) in [
        ("notes/a.md", "notes/b.md"),
        ("notes/a.md", "guides"),
        ("guides/job", "exercises"),
        ("guides/job", "notes/b.md"),
    ] {
        let folder = Folder::new();
        put(&folder.root, "notes/a.md", b"# A\n");
        put(&folder.root, "notes/b.md", b"# B, the learner's\n");
        put(&folder.root, "guides/job/interviews.md", b"# Interviews\n");
        fs::create_dir(folder.path("exercises")).expect("made");
        let before = files(&folder.root);

        let error = refused(
            folder.store().move_entry(&rel(source), &rel(target)).await,
            source,
        );

        assert!(
            matches!(error, FolderError::Exists(_)),
            "{}",
            described(&error)
        );
        assert_eq!(error.to_string(), format!("{target} already exists."));
        assert_eq!(files(&folder.root), before, "{source} → {target}");
        assert_eq!(
            names(&folder.root),
            owned(&["exercises", "guides", "notes"])
        );
        assert!(
            names(&folder.path("exercises")).is_empty(),
            "nothing is due"
        );
    }
}

#[tokio::test]
async fn move_never_leads_outside() {
    // Anti-goal: "Something outside the folder can be read or written through the library api".
    // Both ends are checked where the move happens: a target through a linked folder, or a source
    // that is a link leading out, is refused, and nothing moves, inside or outside.
    for (source, target, refused_path) in [
        ("notes/a.md", "link/a.md", "link/a.md"),
        ("secret.md", "notes/secret.md", "secret.md"),
        ("link", "notes/link", "link"),
    ] {
        let folder = Folder::new();
        let outside = folder.outside();
        put(&folder.root, "notes/a.md", b"# A\n");
        let inside = names(&folder.root);

        let error = refused(
            folder.store().move_entry(&rel(source), &rel(target)).await,
            source,
        );

        assert_outside(
            &error,
            &leads_outside(refused_path),
            &format!("{source} → {target}"),
        );
        assert_eq!(
            files(&outside),
            expected_files(&[("secret.md", OUTSIDE_TEXT)])
        );
        assert_eq!(names(&folder.root), inside);
        assert_eq!(names(&folder.path("notes")), owned(&["a.md"]));
    }
}

#[tokio::test]
async fn a_move_onto_itself_is_refused() {
    // A rename that keeps the name: the target is there (it is the source), so the move is
    // refused with `Exists` (the api's 409) and nothing changes.
    for name in ["notes/a.md", "notes"] {
        let folder = Folder::new();
        put(&folder.root, "notes/a.md", b"# A\n");

        let error = refused(
            folder.store().move_entry(&rel(name), &rel(name)).await,
            name,
        );

        assert!(
            matches!(error, FolderError::Exists(_)),
            "{}",
            described(&error)
        );
        assert_eq!(
            files(&folder.root),
            expected_files(&[("notes/a.md", "# A\n")])
        );
    }
}

#[tokio::test]
async fn a_folder_is_never_moved_into_itself() {
    // A folder moved under itself cannot be done. The move is refused before any folder on the
    // way is made, with `Unavailable` whose message and reason are both "A folder cannot be
    // moved into itself." (the route's 422), and the folder is left exactly as it was.
    for target in ["guides/job/inner", "guides/job/inner/deeper"] {
        let folder = Folder::new();
        put(&folder.root, "guides/job/interviews.md", b"# Interviews\n");
        put(&folder.root, "guides/job/cv/tips.md", b"# Tips\n");
        let before = files(&folder.root);

        let error = refused(
            folder
                .store()
                .move_entry(&rel("guides/job"), &rel(target))
                .await,
            target,
        );

        match &error {
            FolderError::Unavailable { message, reason } => {
                assert_eq!(message, "A folder cannot be moved into itself.", "{target}");
                assert_eq!(reason, "A folder cannot be moved into itself.", "{target}");
            }
            other => panic!("{target}: {}", described(other)),
        }
        assert_eq!(error.to_string(), "A folder cannot be moved into itself.");
        assert_eq!(files(&folder.root), before, "{target}");
        assert_eq!(
            names(&folder.path("guides/job")),
            owned(&["cv", "interviews.md"])
        );
    }
}

fn case_sensitive(folder: &Path) -> bool {
    let probe = folder.join("case-probe");
    fs::write(&probe, b"").expect("the probe");
    let sensitive = !folder.join("CASE-PROBE").exists();
    fs::remove_file(probe).expect("the probe goes");
    sensitive
}

#[tokio::test]
async fn a_rename_that_changes_only_capitals() {
    // On a file system that tells capitals apart (Linux), `a.md` → `A.md` and `job/` → `Job/` are
    // renames like any other: the target is not there, so nothing is refused.
    let folder = Folder::new();
    if !case_sensitive(&folder.root) {
        eprintln!("skipped: this file system does not tell capitals apart");
        return;
    }
    put(&folder.root, "notes/a.md", b"# A\n");
    put(&folder.root, "guides/job/interviews.md", b"# Interviews\n");
    let store = folder.store();

    ok(
        store
            .move_entry(&rel("notes/a.md"), &rel("notes/A.md"))
            .await,
        "a file",
    );
    ok(
        store
            .move_entry(&rel("guides/job"), &rel("guides/Job"))
            .await,
        "a folder",
    );

    assert_eq!(
        files(&folder.root),
        expected_files(&[
            ("guides/Job/interviews.md", "# Interviews\n"),
            ("notes/A.md", "# A\n")
        ])
    );
}

// ---------------------------------------------------------------- the library: trash

#[tokio::test]
async fn trash() {
    // Deleting moves the entry to `.trash/<its path>`, as Obsidian does: nothing is ever erased.
    // A path already in the trash gets ` 2`, then ` 3`, before the file's extension (at the end of
    // a folder's name). A folder goes with everything in it, and the folder a deleted file was in
    // stays. `trash` answers where the entry went.
    let folder = Folder::new();
    let store = folder.store();
    let mut went = Vec::new();
    for text in ["first\n", "second\n", "third\n"] {
        put(&folder.root, "notes/a.md", text.as_bytes());
        went.push(ok(store.trash(&rel("notes/a.md")).await, text));
    }
    put(&folder.root, "guides/job/interviews.md", b"# Interviews\n");
    put(&folder.root, "guides/job/cv/tips.md", b"# Tips\n");
    let first_folder = ok(store.trash(&rel("guides/job")).await, "a folder");
    put(&folder.root, "guides/job/new.md", b"# New\n");
    let second_folder = ok(store.trash(&rel("guides/job")).await, "a folder again");

    assert_eq!(
        listed(&went),
        owned(&[
            ".trash/notes/a.md",
            ".trash/notes/a 2.md",
            ".trash/notes/a 3.md"
        ])
    );
    assert_eq!(first_folder.as_str(), ".trash/guides/job");
    assert_eq!(second_folder.as_str(), ".trash/guides/job 2");
    assert_eq!(
        files(&folder.root),
        expected_files(&[
            (".trash/guides/job 2/new.md", "# New\n"),
            (".trash/guides/job/cv/tips.md", "# Tips\n"),
            (".trash/guides/job/interviews.md", "# Interviews\n"),
            (".trash/notes/a 2.md", "second\n"),
            (".trash/notes/a 3.md", "third\n"),
            (".trash/notes/a.md", "first\n"),
        ])
    );
    assert!(names(&folder.path("notes")).is_empty(), "nothing is due");
    assert!(names(&folder.path("guides")).is_empty(), "nothing is due");
}

#[tokio::test]
async fn trash_of_a_missing_entry() {
    // `Missing`, and the folder is left as it was: no `.trash/` made for nothing.
    let folder = Folder::new();
    put(&folder.root, "notes/a.md", b"# A\n");

    let error = refused(folder.store().trash(&rel("notes/gone.md")).await, "trash");

    assert!(
        matches!(error, FolderError::Missing(_)),
        "{}",
        described(&error)
    );
    assert_eq!(error.to_string(), "notes/gone.md does not exist.");
    assert_eq!(names(&folder.root), owned(&["notes"]));
    assert_eq!(
        files(&folder.root),
        expected_files(&[("notes/a.md", "# A\n")])
    );
}

#[tokio::test]
async fn trash_never_leads_outside() {
    // A link leading out of the folder, or a path through one, is refused; nothing outside moves.
    for name in ["secret.md", "link", "link/secret.md"] {
        let folder = Folder::new();
        let outside = folder.outside();
        let inside = names(&folder.root);

        let error = refused(folder.store().trash(&rel(name)).await, name);

        assert_outside(&error, &leads_outside(name), name);
        assert_eq!(
            files(&outside),
            expected_files(&[("secret.md", OUTSIDE_TEXT)])
        );
        assert_eq!(names(&folder.root), inside);
    }
}

#[tokio::test]
async fn trash_never_moves_a_note_out_through_a_linked_trash() {
    // `.trash` itself is a link to a folder outside (made by hand, or by a sync tool): the trash
    // target is checked too, so the note is not moved out of the learning folder.
    let folder = Folder::new();
    let outside = folder.outside();
    put(&folder.root, "notes/a.md", b"# A\n");
    link_dir(&outside, &folder.path(".trash"));

    let error = refused(folder.store().trash(&rel("notes/a.md")).await, "trash");

    assert!(
        matches!(error, FolderError::Outside(_)),
        "{}",
        described(&error)
    );
    assert_eq!(fs::read(folder.path("notes/a.md")).expect("read"), b"# A\n");
    assert_eq!(names(&outside), owned(&["secret.md"]));
}

#[tokio::test]
async fn the_library_operations_resolve_paths_only_in_the_worker_thread() {
    // As for reading and writing: links are followed only in the worker thread, never on the
    // runtime's thread that every open conversation shares.
    for method in ["scan", "make_folder", "move_entry", "trash"] {
        let folder = Folder::new();
        put(&folder.root, "notes/a.md", b"# A\n");
        let spy = Spy::new();
        let store = folder.spied(&spy);
        let here = std::thread::current().id();

        match method {
            "scan" => {
                ok(store.scan(&rel(""), true).await, method);
            }
            "make_folder" => ok(store.make_folder(&rel("guides/new")).await, method),
            "move_entry" => ok(
                store
                    .move_entry(&rel("notes/a.md"), &rel("notes/b.md"))
                    .await,
                method,
            ),
            _ => {
                ok(store.trash(&rel("notes/a.md")).await, method);
            }
        }

        let threads = spy.threads();
        assert!(
            !threads.is_empty(),
            "{method}: the containment check resolved nothing"
        );
        assert!(
            !threads.contains(&here),
            "{method}: resolved on the runtime's thread"
        );
    }
}

// ---------------------------------------------------------------- the library: audit

#[cfg(unix)]
#[tokio::test]
async fn scan_skips_links_that_lead_nowhere() {
    // A link inside the folder to a note or a folder that is gone, and a link to itself, are no
    // entries: `scan` leaves them out and goes on.
    let folder = Folder::new();
    put(&folder.root, "notes/a.md", b"# A\n");
    link_file(
        &folder.path("notes/deleted.md"),
        &folder.path("notes/gone.md"),
    );
    link_dir(&folder.path("old"), &folder.path("notes/gone-folder"));
    self_link(&folder.root, "notes/loop.md");
    self_link(&folder.root, "notes/loop-folder");
    let store = folder.store();
    let root = folder.root.as_path();

    assert_eq!(
        scanned(&ok(store.scan(&rel(""), true).await, "scan")),
        vec![
            entry(root, "notes", "folder"),
            entry(root, "notes/a.md", "file")
        ]
    );
    assert_eq!(
        scanned(&ok(store.scan(&rel("notes"), false).await, "scan")),
        vec![entry(root, "notes/a.md", "file")]
    );
}

#[tokio::test]
async fn a_linked_folder_inside_is_listed_once_and_not_entered() {
    // Review Focus 2. A link to a folder inside the learning folder (`shortcut/` → `notes/`, or
    // `notes/up/` → the learning folder itself) is listed by `scan` as the folder it is, but is not
    // walked: its notes are listed once, where they are. A link to a note inside is a note.
    // `list` lists files only, and never through a linked folder.
    let folder = Folder::new();
    put(&folder.root, "notes/a.md", b"# A\n");
    link_dir(&folder.path("notes"), &folder.path("shortcut"));
    link_dir(&folder.root, &folder.path("notes/up"));
    link_file(&folder.path("notes/a.md"), &folder.path("latest.md"));
    let store = folder.store();
    let root = folder.root.as_path();

    let started = Instant::now();
    let everything = scanned(&ok(store.scan(&rel(""), true).await, "scan"));
    let files_listed = listed(&ok(store.list(&rel(""), true).await, "list"));
    let elapsed = started.elapsed();

    assert_eq!(
        everything,
        vec![
            entry(root, "latest.md", "file"),
            entry(root, "notes", "folder"),
            entry(root, "notes/a.md", "file"),
            entry(root, "notes/up", "folder"),
            entry(root, "shortcut", "folder"),
        ]
    );
    assert_eq!(files_listed, owned(&["latest.md", "notes/a.md"]));
    assert!(elapsed < BUDGET, "the walks took {elapsed:?}");
}

#[tokio::test]
async fn a_loop_link_inside_the_root_ends_the_walk() {
    // Review Focus 2. `sub/loop -> ..` leads back to the learning folder: the walk lists the link
    // as a folder and goes no further, within a second, and nothing is listed twice.
    let folder = Folder::new();
    put(&folder.root, "sub/note.md", b"# Note\n");
    put(&folder.root, "top.md", b"# Top\n");
    link_dir(Path::new(".."), &folder.path("sub/loop"));
    let store = folder.store();
    let root = folder.root.as_path();

    let started = Instant::now();
    let everything = scanned(&ok(store.scan(&rel(""), true).await, "scan"));
    let files_listed = listed(&ok(store.list(&rel(""), true).await, "list"));
    let under_sub = scanned(&ok(store.scan(&rel("sub"), true).await, "scan"));
    let elapsed = started.elapsed();

    assert_eq!(
        everything,
        vec![
            entry(root, "sub", "folder"),
            entry(root, "sub/loop", "folder"),
            entry(root, "sub/note.md", "file"),
            entry(root, "top.md", "file"),
        ]
    );
    assert_eq!(files_listed, owned(&["sub/note.md", "top.md"]));
    assert_eq!(
        under_sub,
        vec![
            entry(root, "sub/loop", "folder"),
            entry(root, "sub/note.md", "file")
        ]
    );
    assert!(elapsed < BUDGET, "the walks took {elapsed:?}");
}

#[tokio::test]
async fn scan_of_a_file_lists_nothing() {
    // A file where the folder would be (or under it) lists nothing, and is no error. A folder
    // whose name ends in `.md` is a folder, never a note to read.
    let folder = Folder::new();
    put(&folder.root, "exercises", b"my own file\n");
    put(&folder.root, "progress.md", b"# Goals\n");
    put(&folder.root, "archive.md/old.md", b"# Old\n");
    let store = folder.store();

    assert!(
        ok(store.scan(&rel("exercises"), true).await, "a file").is_empty(),
        "nothing is due"
    );
    assert!(
        ok(
            store.scan(&rel("exercises/sub"), false).await,
            "under a file"
        )
        .is_empty(),
        "nothing is due"
    );
    assert!(
        ok(store.scan(&rel("progress.md"), true).await, "a note").is_empty(),
        "nothing is due"
    );
    assert_eq!(
        scanned(&ok(store.scan(&rel("archive.md"), true).await, "scan")),
        vec![entry(&folder.root, "archive.md/old.md", "file")]
    );
    assert!(
        scanned(&ok(store.scan(&rel(""), true).await, "scan")).contains(&entry(
            &folder.root,
            "archive.md",
            "folder"
        ))
    );
}

#[tokio::test]
async fn the_learning_folder_itself_is_never_trashed() {
    // The folder itself is no entry of the library: deleting it is refused before the disk is
    // touched, and nothing moves.
    for name in ["", "."] {
        let folder = Folder::new();
        put(&folder.root, "notes/a.md", b"# A\n");

        let error = refused(folder.store().trash(&rel(name)).await, name);

        assert_outside(&error, &not_inside("."), &format!("{name:?}"));
        assert_eq!(
            files(&folder.root),
            expected_files(&[("notes/a.md", "# A\n")])
        );
        assert_eq!(names(&folder.root), owned(&["notes"]));
    }
}

#[tokio::test]
async fn the_trash_is_never_trashed_into_itself() {
    // `.trash` is out of the library's reach, but the store must not lose it either if asked:
    // its place in the trash is `.trash/.trash`, a folder moved into itself, which Python refused
    // with that message. Everything in it stays where it was.
    let folder = Folder::new();
    put(&folder.root, ".trash/notes/a.md", b"first\n");
    put(&folder.root, "notes/a.md", b"# A\n");
    let before = files(&folder.root);

    let error = refused(folder.store().trash(&rel(".trash")).await, "trash");

    match &error {
        FolderError::Unavailable { message, reason } => {
            assert_eq!(message, "A folder cannot be moved into itself.");
            assert_eq!(reason, "A folder cannot be moved into itself.");
        }
        other => panic!("{}", described(other)),
    }
    assert_eq!(files(&folder.root), before);
    assert_eq!(names(&folder.path(".trash")), owned(&["notes"]));
}

#[tokio::test]
async fn trashing_a_link_moves_the_link_not_what_it_leads_to() {
    // A link inside the folder to a folder (or a note) inside: deleting the link moves the link to
    // `.trash/`, and the notes it led to stay where they are.
    let folder = Folder::new();
    put(&folder.root, "notes/a.md", b"# A\n");
    link_dir(&folder.path("notes"), &folder.path("shortcut"));
    link_file(&folder.path("notes/a.md"), &folder.path("latest.md"));
    let store = folder.store();

    let folder_link = ok(store.trash(&rel("shortcut")).await, "a folder link");
    let note_link = ok(store.trash(&rel("latest.md")).await, "a note link");

    assert_eq!(folder_link.as_str(), ".trash/shortcut");
    assert_eq!(note_link.as_str(), ".trash/latest.md");
    for moved in [".trash/shortcut", ".trash/latest.md"] {
        assert!(
            fs::symlink_metadata(folder.path(moved))
                .expect("moved")
                .file_type()
                .is_symlink(),
            "{moved} is the link itself"
        );
    }
    assert_eq!(fs::read(folder.path("notes/a.md")).expect("read"), b"# A\n");
    assert_eq!(names(&folder.root), owned(&[".trash", "notes"]));
}

/// "café" as an older system wrote it, in Latin-1: not UTF-8.
#[cfg(unix)]
fn latin_1(prefix: &Path, suffix: &str) -> PathBuf {
    use std::os::unix::ffi::OsStrExt as _;
    let mut name = b"caf\xe9".to_vec();
    name.extend_from_slice(suffix.as_bytes());
    prefix.join(std::ffi::OsStr::from_bytes(&name))
}

#[cfg(unix)]
#[tokio::test]
async fn scan_leaves_out_names_that_are_not_utf8() {
    // Ruling (Python's Task 2 audit): a file or folder whose name is not UTF-8 cannot be sent to
    // the UI. `scan` leaves it out, and with a folder, everything inside it; the rest is listed.
    let folder = Folder::new();
    put(&folder.root, "notes/a.md", b"# A\n");
    let notes = folder.path("notes");
    if fs::write(latin_1(&notes, ".md"), b"# Caf\xe9\n").is_err() {
        eprintln!("skipped: this file system refuses names that are not UTF-8");
        return;
    }
    fs::write(latin_1(&notes, ".json"), b"{}\n").expect("written");
    let odd_folder = latin_1(&folder.root, "");
    fs::create_dir_all(odd_folder.join("deeper")).expect("made");
    fs::write(odd_folder.join("inside.md"), b"# Inside\n").expect("written");
    fs::write(odd_folder.join("deeper").join("x.md"), b"# X\n").expect("written");
    let odd_in_notes = latin_1(&notes, "");
    fs::create_dir(&odd_in_notes).expect("made");
    fs::write(odd_in_notes.join("y.md"), b"# Y\n").expect("written");
    let store = folder.store();
    let root = folder.root.as_path();

    assert_eq!(
        scanned(&ok(store.scan(&rel(""), true).await, "scan")),
        vec![
            entry(root, "notes", "folder"),
            entry(root, "notes/a.md", "file")
        ]
    );
    assert_eq!(
        scanned(&ok(store.scan(&rel("notes"), false).await, "scan")),
        vec![entry(root, "notes/a.md", "file")]
    );
}

// ---------------------------------------------------------------- Windows (Review Focus 4)

/// The system's text for `code` as CPython gives it (`OSError.strerror`): `FormatMessageW`'s,
/// its trailing periods, spaces and line ends stripped (`PyErr_SetExcFromWindowsErr...`), so
/// "Access is denied." is "Access is denied".
#[cfg(windows)]
fn system_text(code: i32) -> String {
    let shown = io::Error::from_raw_os_error(code).to_string();
    let suffix = format!(" (os error {code})");
    shown
        .strip_suffix(&suffix)
        .unwrap_or(&shown)
        .trim_end_matches(|c: char| c <= ' ' || c == '.')
        .to_owned()
}

#[cfg(windows)]
#[tokio::test]
async fn a_windows_reason_ends_the_message_with_one_period() {
    // `FormatMessageW` ends its text with a period, which CPython strips: Python said "The
    // learning folder could not be written: Access is denied.", never "…denied..".
    fn access_denied() -> io::Error {
        io::Error::from_raw_os_error(5)
    }
    let folder = Folder::new();
    put(&folder.root, "progress.md", b"my goals\n");
    let spy = Spy::new();
    *spy.failure.lock().expect("the failure") = Some(access_denied);

    let error = refused(
        folder
            .spied(&spy)
            .write(&rel("progress.md"), "the agent's version\n")
            .await,
        "write",
    );

    let FolderError::Unavailable { message, reason } = &error else {
        panic!("{}", described(&error));
    };
    assert!(
        !reason.ends_with(|c: char| c <= ' ' || c == '.'),
        "{reason:?}"
    );
    assert!(
        message.ends_with('.') && !message.ends_with(".."),
        "{message:?}"
    );
    assert_unavailable(&error, "written", &system_text(5), "access denied");
    assert_eq!(
        files(&folder.root),
        expected_files(&[("progress.md", "my goals\n")])
    );
}

#[cfg(windows)]
#[tokio::test]
async fn a_note_held_open_fails_with_the_windows_reason() {
    // An editor holds the note open without sharing it: the replace is refused, and the write
    // reports the folder unavailable with the system's own text (the route's 422). The note is
    // left whole and no temporary file stays.
    use std::os::windows::fs::OpenOptionsExt as _;
    let folder = Folder::new();
    let store = folder.store();
    ok(
        store.write(&rel("progress.md"), "my goals\n").await,
        "write",
    );
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(folder.path("progress.md"))
        .expect("held open");

    let error = refused(
        store
            .write(&rel("progress.md"), "the agent's version\n")
            .await,
        "write",
    );
    drop(held);

    let texts = [system_text(32), system_text(5)];
    match &error {
        FolderError::Unavailable { message, reason } => {
            assert!(texts.contains(reason), "{reason:?} is none of {texts:?}");
            assert_eq!(
                message,
                &format!("The learning folder could not be written: {reason}.")
            );
            assert!(!reason.contains("os error"), "{reason}");
            assert!(!message.ends_with(".."), "{message}");
        }
        other => panic!("{}", described(other)),
    }
    assert_eq!(
        files(&folder.root),
        expected_files(&[("progress.md", "my goals\n")])
    );
}

#[cfg(windows)]
#[tokio::test]
async fn a_case_only_rename_already_exists() {
    // Windows does not tell capitals apart: `a.md` is already `A.md`, so the move is refused with
    // `Exists` (the api's 409), as Python's `exists()` found it, and nothing changes.
    let folder = Folder::new();
    put(&folder.root, "notes/a.md", b"# A\n");

    let error = refused(
        folder
            .store()
            .move_entry(&rel("notes/a.md"), &rel("notes/A.md"))
            .await,
        "move",
    );

    assert!(
        matches!(error, FolderError::Exists(_)),
        "{}",
        described(&error)
    );
    assert_eq!(error.to_string(), "notes/A.md already exists.");
    assert_eq!(names(&folder.path("notes")), owned(&["a.md"]));
}

#[cfg(windows)]
#[tokio::test]
async fn a_reserved_name_is_reported_not_written() {
    // `CON.md` names the console on Windows: the write is refused (it leads to a device, outside
    // the folder, or the system refuses it), and no file of that name appears.
    let folder = Folder::new();

    let error = refused(folder.store().write(&rel("CON.md"), "x\n").await, "CON.md");

    assert!(
        matches!(
            error,
            FolderError::Outside(_) | FolderError::Unavailable { .. }
        ),
        "{}",
        described(&error)
    );
    assert!(names(&folder.root).is_empty(), "nothing is due");
}

#[cfg(windows)]
#[tokio::test]
async fn no_verbatim_prefix_leaves_the_store() {
    // Canonicalising gives `\\?\C:\…` paths: none reaches a message, a path or a listing.
    let folder = Folder::new();
    let outside = folder.outside();
    put(&folder.root, "notes/a.md", b"# A\n");
    let store = folder.store();

    let messages = [
        refused(store.read(&rel("secret.md")).await, "read").to_string(),
        refused(store.write(&rel("link/x.md"), "x\n").await, "write").to_string(),
        refused(store.make_folder(&rel("notes")).await, "make_folder").to_string(),
        refused(store.trash(&rel("notes/gone.md")).await, "trash").to_string(),
    ];
    let paths = listed(&ok(store.list(&rel(""), true).await, "list"));
    let entries = scanned(&ok(store.scan(&rel(""), true).await, "scan"));
    let trashed = ok(store.trash(&rel("notes/a.md")).await, "trash");

    for text in messages.iter().chain(&paths) {
        assert!(!text.contains("\\\\?\\"), "{text}");
    }
    for (path, _, _) in &entries {
        assert!(!path.contains("\\\\?\\") && !path.contains('\\'), "{path}");
    }
    assert_eq!(trashed.as_str(), ".trash/notes/a.md");
    assert_eq!(store.root(), folder.root.as_path());
    assert_eq!(names(&outside), owned(&["secret.md"]));
}

#[cfg(windows)]
#[tokio::test]
async fn a_dangling_link_leading_out_is_read_as_ntpath_reads_it() {
    // `ntpath.realpath` (strict=False) reads a link the system cannot finish resolving
    // (`_readlink_deep`): a dangling link to a file outside resolves outside, and is refused, as
    // a dangling link to a folder outside is, before any folder is made through it.
    let folder = Folder::new();
    let outside = folder.outside();
    link_dir(&outside.join("missing"), &folder.path("drafts"));
    let store = folder.store();

    assert_outside(
        &refused(store.read(&rel("dangling.md")).await, "read"),
        &leads_outside("dangling.md"),
        "read through a dangling link",
    );
    assert_outside(
        &refused(store.write(&rel("dangling.md"), "x\n").await, "write"),
        &leads_outside("dangling.md"),
        "write through a dangling link",
    );
    assert_outside(
        &refused(store.write(&rel("drafts/a.md"), "x\n").await, "write"),
        &leads_outside("drafts/a.md"),
        "write under a dangling folder link",
    );
    assert!(
        fs::symlink_metadata(folder.path("dangling.md"))
            .expect("the link")
            .file_type()
            .is_symlink(),
        "the link is left as it was"
    );
    assert_eq!(names(&outside), owned(&["secret.md"]));
}

#[cfg(windows)]
#[tokio::test]
async fn a_root_spelled_in_other_capitals_is_still_inside() {
    // Containment compares components without regard to capitals, as `PureWindowsPath` does
    // (ruling): the learning folder given in other capitals is still the learning folder.
    let folder = Folder::new();
    let shouted = PathBuf::from(folder.root.to_string_lossy().to_uppercase());
    let store = LocalFolderStore::new(shouted);

    ok(store.write(&rel("notes/a.md"), "# A\n").await, "write");

    assert_eq!(
        listed(&ok(store.list(&rel(""), true).await, "list")),
        owned(&["notes/a.md"])
    );
    assert_eq!(
        files(&folder.root),
        expected_files(&[("notes/a.md", "# A\n")])
    );
}
