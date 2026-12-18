//! The learning folder on the local disk, as `local_folder.py` keeps it. Writes are atomic (a
//! temporary file beside the target, then a replace), so the learner's editor never sees half a
//! file, and no path may resolve outside the folder, links included. The disk is touched only on
//! a blocking thread: a hung drive cannot freeze the conversations.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use rand::RngExt as _;

use crate::domain::library::paths::{TRASH_DIR, trash_target};
use crate::domain::notebook::paths::RelPath;
use crate::ports::notebook::{
    Entry, EntryKind, Expected, FileText, FolderError, FolderStore, Stamp,
};

/// The files `list` and `scan` give: notes and JSON.
const LISTED: [&str; 2] = [".md", ".json"];

/// The disk operations a test may watch or fail.
pub trait FileOps: Send + Sync {
    /// `os.path.realpath(path, strict=False)`.
    fn resolve(&self, path: &Path) -> PathBuf;

    /// Opens a file for reading.
    ///
    /// # Errors
    /// The system's.
    fn open_read(&self, path: &Path) -> io::Result<File>;

    /// `os.replace(from, to)`.
    ///
    /// # Errors
    /// The system's.
    fn replace(&self, from: &Path, to: &Path) -> io::Result<()>;

    /// Waits until what was written to `file` is on the disk. A network share or a full quota
    /// reports a failed write only then (Python's `close()` raised it; dropping a `File` does
    /// not), so a temporary file is synced before it replaces a note.
    ///
    /// # Errors
    /// The system's.
    fn sync(&self, file: &File) -> io::Result<()>;
}

/// The disk itself.
#[derive(Debug, Clone, Copy, Default)]
pub struct StdFileOps;

impl FileOps for StdFileOps {
    fn resolve(&self, path: &Path) -> PathBuf {
        realpath(path)
    }

    fn open_read(&self, path: &Path) -> io::Result<File> {
        File::open(path)
    }

    fn replace(&self, from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
    }

    fn sync(&self, file: &File) -> io::Result<()> {
        file.sync_data()
    }
}

/// `posixpath.realpath(path, strict=False)`: links followed; a part that cannot be checked (a
/// missing tail, a loop) is kept as written and the rest appended.
#[cfg(not(windows))]
fn realpath(path: &Path) -> PathBuf {
    use std::collections::HashMap;
    use std::os::unix::ffi::OsStrExt as _;

    /// A part still to resolve, or the mark that a link's target is now resolved.
    enum Part {
        Name(OsString),
        Resolved(PathBuf),
    }

    fn parts(text: &OsStr) -> impl DoubleEndedIterator<Item = Part> + '_ {
        text.as_bytes()
            .split(|byte| *byte == b'/')
            .map(|part| Part::Name(OsStr::from_bytes(part).to_owned()))
    }

    let mut rest: Vec<Part> = parts(path.as_os_str()).rev().collect();
    let mut resolved = if path.has_root() {
        PathBuf::from("/")
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
    };
    // A link's fully resolved target, or `None` while it is being resolved (a loop).
    let mut seen: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
    while let Some(part) = rest.pop() {
        let name = match part {
            Part::Resolved(link) => {
                seen.insert(link, Some(resolved.clone()));
                continue;
            }
            Part::Name(name) => name,
        };
        if name.is_empty() || name == "." {
            continue;
        }
        if name == ".." {
            resolved.pop();
            continue;
        }
        let next = resolved.join(&name);
        let Ok(meta) = fs::symlink_metadata(&next) else {
            resolved = next;
            continue;
        };
        let is_link = meta.file_type().is_symlink();
        if !is_link {
            resolved = next;
            continue;
        }
        if let Some(target) = seen.get(&next) {
            resolved = target.clone().unwrap_or(next);
            continue;
        }
        let Ok(target) = fs::read_link(&next) else {
            resolved = next;
            continue;
        };
        if target.has_root() {
            resolved = PathBuf::from("/");
        }
        seen.insert(next.clone(), None);
        rest.push(Part::Resolved(next));
        rest.extend(parts(target.as_os_str()).rev());
    }
    resolved
}

/// `ntpath.realpath(path, strict=False)`: the longest prefix that exists, canonicalised without
/// its `\\?\` prefix, then the rest as written; a link the system cannot finish resolving (a
/// dangling one) is read as `_readlink_deep` reads it.
#[cfg(windows)]
fn realpath(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut head = absolute.clone();
    let mut tail: Vec<OsString> = Vec::new();
    let joined = |mut base: PathBuf, tail: &[OsString]| {
        for part in tail.iter().rev() {
            base.push(part);
        }
        base
    };
    loop {
        if let Ok(real) = fs::canonicalize(&head) {
            return joined(without_verbatim(&real), &tail);
        }
        let read = readlink_deep(&head);
        if read != head {
            return joined(read, &tail);
        }
        match (head.parent(), head.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_owned());
                head = parent.to_path_buf();
            }
            _ => return absolute,
        }
    }
}

/// `ntpath.normpath`: `.` parts dropped, `..` taking the part before it, lexically.
#[cfg(windows)]
fn normpath(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `_readlink_deep`: the link followed while it is one and its target can be read; relative
/// targets against the link's folder; a loop stops it.
#[cfg(windows)]
fn readlink_deep(path: &Path) -> PathBuf {
    let mut seen = HashSet::new();
    let mut path = path.to_path_buf();
    while seen.insert(path.to_string_lossy().to_lowercase()) {
        let Ok(target) = fs::read_link(&path) else {
            break;
        };
        let target = without_verbatim(&target);
        path = if target.is_absolute() {
            target
        } else {
            let folder = path.parent().map(Path::to_path_buf).unwrap_or_default();
            normpath(&folder.join(target))
        };
    }
    path
}

/// `\\?\C:\…` as `C:\…`, `\\?\UNC\server\…` as `\\server\…`.
#[cfg(windows)]
fn without_verbatim(path: &Path) -> PathBuf {
    let text = path.as_os_str().to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}

/// Whether `path` is `root` or under it. On Windows, without regard to capitals, as
/// `PureWindowsPath` compares (ruling).
fn within(path: &Path, root: &Path) -> bool {
    #[cfg(windows)]
    {
        let folded = |path: &Path| -> Vec<String> {
            path.components()
                .map(|part| part.as_os_str().to_string_lossy().to_lowercase())
                .collect()
        };
        folded(path).starts_with(&folded(root))
    }
    #[cfg(not(windows))]
    {
        path.starts_with(root)
    }
}

/// Whether `path` is under `root`, not `root` itself.
fn strictly_within(path: &Path, root: &Path) -> bool {
    within(path, root) && !within(root, path)
}

/// The system's text for an error, without Rust's " (os error N)"; on Windows without the
/// message's trailing period and spaces, which CPython strips from `FormatMessageW`'s text.
fn reason(error: &io::Error) -> String {
    let shown = error.to_string();
    if let Some(code) = error.raw_os_error() {
        let suffix = format!(" (os error {code})");
        let text = shown.strip_suffix(&suffix).unwrap_or(&shown);
        #[cfg(windows)]
        let text = text.trim_end_matches(|character: char| character <= ' ' || character == '.');
        return text.to_owned();
    }
    if error.kind() == io::ErrorKind::InvalidInput && shown.contains("NUL byte") {
        return "embedded null byte".to_owned();
    }
    shown
}

/// "The learning folder could not be {doing}: {reason}."
fn unavailable(doing: &str, reason: String) -> FolderError {
    FolderError::Unavailable {
        message: format!("The learning folder could not be {doing}: {reason}."),
        reason,
    }
}

fn failed(doing: &'static str) -> impl Fn(io::Error) -> FolderError {
    move |error| unavailable(doing, reason(&error))
}

/// Python's `FileNotFoundError` and `NotADirectoryError`: nothing there.
fn not_there(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// `exists() or is_symlink()`.
fn present(path: &Path) -> bool {
    fs::metadata(path).is_ok()
        || fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

/// `Path(name).suffix` (3.14): from the last dot of the name without its leading dots.
fn suffix(name: &str) -> &str {
    let name = name.trim_start_matches('.');
    name.rfind('.').map_or("", |at| &name[at..])
}

/// The native path of a relative library path below `base`, one part at a time.
fn native(base: &Path, path: &RelPath) -> PathBuf {
    let mut native = base.to_path_buf();
    for part in path.parts() {
        native.push(part);
    }
    native
}

/// What can be refused from the text alone, before any disk access: an absolute path, `..`, an
/// empty file path; on Windows also a part holding a backslash or a colon, which Windows reads
/// as a separator, a drive or a stream (ruling).
fn check(path: &RelPath, file: bool) -> Result<(), FolderError> {
    let parts = path.parts();
    let windows_only = cfg!(windows)
        && parts
            .iter()
            .any(|part| part.contains('\\') || part.contains(':'));
    if path.is_absolute() || parts.contains(&"..") || (file && parts.is_empty()) || windows_only {
        return Err(FolderError::Outside(format!(
            "{path} is not inside the learning folder."
        )));
    }
    Ok(())
}

/// A temporary file's random part, as `tempfile` names them.
fn random_name() -> String {
    const CHARACTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789_";
    let mut rng = rand::rng();
    (0..8)
        .map(|_| char::from(CHARACTERS[rng.random_range(0..CHARACTERS.len())]))
        .collect()
}

/// `tempfile.mkstemp(dir, prefix)`: a new file of that prefix in `folder`, created with `mode`
/// (less the umask) where modes exist.
fn make_temporary(folder: &Path, prefix: &str, mode: u32) -> io::Result<(File, PathBuf)> {
    let mut last = None;
    for _ in 0..100 {
        let path = folder.join(format!("{prefix}{}", random_name()));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, mode);
        #[cfg(not(unix))]
        let _ = mode;
        match options.open(&path) {
            Ok(file) => return Ok((file, path)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => last = Some(error),
            Err(error) => return Err(error),
        }
    }
    Err(last.unwrap_or_else(|| io::Error::from(io::ErrorKind::AlreadyExists)))
}

/// The folder and the operations it goes through.
struct Folder {
    root: PathBuf,
    ops: Arc<dyn FileOps>,
}

impl Folder {
    /// `_target`: the entry on disk for `path` (`file: false` allows the folder itself), refused
    /// when it resolves outside. Called right before each disk access, so a folder swapped for a
    /// link in between is caught.
    fn target(&self, path: &RelPath, file: bool) -> Result<PathBuf, FolderError> {
        check(path, file)?;
        let target = native(&self.root, path);
        let root = self.ops.resolve(&self.root);
        let resolved = self.ops.resolve(&target);
        if !within(&resolved, &root) {
            return Err(FolderError::Outside(format!(
                "{path} leads outside the learning folder."
            )));
        }
        Ok(target)
    }

    fn ensure(&self) -> Result<(), FolderError> {
        #[cfg(unix)]
        let nul = std::os::unix::ffi::OsStrExt::as_bytes(self.root.as_os_str()).contains(&0);
        #[cfg(not(unix))]
        let nul = self.root.as_os_str().to_string_lossy().contains('\0');
        if nul {
            return Err(unavailable(
                "used",
                "mkdir: embedded null character in path".to_owned(),
            ));
        }
        fs::create_dir_all(&self.root).map_err(failed("used"))?;
        let (file, probe) = make_temporary(&self.root, ".probe-", 0o600).map_err(failed("used"))?;
        drop(file);
        fs::remove_file(probe).map_err(failed("used"))
    }

    fn read(&self, path: &RelPath) -> Result<Option<FileText>, FolderError> {
        let target = self.target(path, true)?;
        let mut file = match self.ops.open_read(&target) {
            Ok(file) => file,
            Err(error) if not_there(&error) => return Ok(None),
            Err(error) => return Err(failed("read")(error)),
        };
        // The stamp of the very bytes read: one taken after could belong to a newer version,
        // and a guarded write would then replace the learner's edit.
        let stamp = Stamp::of(&file.metadata().map_err(failed("read"))?);
        let mut data = Vec::new();
        file.read_to_end(&mut data).map_err(failed("read"))?;
        let body = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&data);
        Ok(Some(FileText {
            text: String::from_utf8_lossy(body).into_owned(),
            stamp,
        }))
    }

    fn write_if_unchanged(
        &self,
        path: &RelPath,
        text: &str,
        expected: Expected,
    ) -> Result<bool, FolderError> {
        let target = self.target(path, true)?;
        let current = match fs::metadata(&target) {
            Ok(meta) => Some(Stamp::of(&meta)),
            Err(error) if not_there(&error) => None,
            Err(error) => return Err(failed("read")(error)),
        };
        if !expected.is(current) {
            return Ok(false);
        }
        self.write(path, text)?;
        Ok(true)
    }

    fn write(&self, path: &RelPath, text: &str) -> Result<(), FolderError> {
        let target = self.target(path, true)?;
        let parent = target.parent().unwrap_or(&self.root).to_path_buf();
        fs::create_dir_all(&parent).map_err(failed("written"))?;
        self.target(path, true)?; // the folders just made (or found) still lead inside
        let existing = match fs::metadata(&target) {
            Ok(meta) => Some(meta.permissions()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(failed("written")(error)),
        };
        let name = target
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        // A new file gets what `open()` would give it (0o666 less the umask); a rewrite keeps
        // the file's own mode, set once the private temporary file exists.
        let mode = if existing.is_some() { 0o600 } else { 0o666 };
        let (mut file, temporary) =
            make_temporary(&parent, &format!(".{name}."), mode).map_err(failed("written"))?;
        let outcome = (|| {
            #[cfg(unix)]
            if let Some(permissions) = existing {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = permissions.mode() & 0o7777;
                file.set_permissions(fs::Permissions::from_mode(mode))?;
            }
            #[cfg(not(unix))]
            let _ = existing;
            file.write_all(text.as_bytes())?;
            self.ops.sync(&file)?;
            drop(file);
            self.ops.replace(&temporary, &target)
        })();
        if let Err(error) = outcome {
            let _ = fs::remove_file(&temporary);
            return Err(failed("written")(error));
        }
        Ok(())
    }

    /// The start of `list` and `scan`: the folder on disk, `None` when it is not a folder; a
    /// folder that cannot be read is reported, not listed empty.
    fn start(&self, directory: &RelPath) -> Result<Option<PathBuf>, FolderError> {
        let start = self.target(directory, false)?;
        if !fs::metadata(&start).is_ok_and(|meta| meta.is_dir()) {
            return Ok(None);
        }
        // `iterdir()` (3.14) reads the whole listing at once.
        for entry in fs::read_dir(&start).map_err(failed("read"))? {
            entry.map_err(failed("read"))?;
        }
        Ok(Some(start))
    }

    /// `os.walk(start)` without following linked folders: each folder's subfolders and other
    /// entries, by name; a folder that cannot be read is skipped. `enter` picks the subfolders
    /// to walk into, among those not links.
    fn walk(
        start: &Path,
        directory: &RelPath,
        mut visit: impl FnMut(&Path, &RelPath, Vec<OsString>, Vec<OsString>) -> Vec<OsString>,
    ) {
        let mut stack = vec![(start.to_path_buf(), directory.clone())];
        while let Some((folder, relative)) = stack.pop() {
            let Ok(entries) = fs::read_dir(&folder) else {
                continue;
            };
            let (mut folders, mut others) = (Vec::new(), Vec::new());
            let mut whole = true;
            for entry in entries {
                let Ok(entry) = entry else {
                    whole = false;
                    break;
                };
                // `DirEntry.is_dir()`, links followed.
                let is_dir = entry.file_type().is_ok_and(|kind| {
                    if kind.is_symlink() {
                        fs::metadata(entry.path()).is_ok_and(|meta| meta.is_dir())
                    } else {
                        kind.is_dir()
                    }
                });
                if is_dir {
                    folders.push(entry.file_name());
                } else {
                    others.push(entry.file_name());
                }
            }
            if !whole {
                continue;
            }
            for name in visit(&folder, &relative, folders, others) {
                let path = folder.join(&name);
                let linked =
                    fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink());
                if let (false, Some(name)) = (linked, name.to_str()) {
                    stack.push((path, relative.join(name)));
                }
            }
        }
    }

    fn listed(name: &OsStr) -> Option<&str> {
        let name = name.to_str()?;
        (!name.starts_with('.') && LISTED.contains(&suffix(name))).then_some(name)
    }

    fn list(&self, directory: &RelPath, recursive: bool) -> Result<Vec<RelPath>, FolderError> {
        let Some(start) = self.start(directory)? else {
            return Ok(Vec::new());
        };
        let root = self.ops.resolve(&self.root);
        let mut found = Vec::new();
        Self::walk(&start, directory, |folder, relative, folders, others| {
            for name in &others {
                let Some(name) = Self::listed(name) else {
                    continue;
                };
                // A link leading out of the folder is not listed, so never read.
                if strictly_within(&self.ops.resolve(&folder.join(name)), &root) {
                    found.push(relative.join(name));
                }
            }
            if !recursive {
                return Vec::new();
            }
            // Dot-folders (`.tutor`, `.obsidian`, `.git`) are not the learner's material.
            folders
                .into_iter()
                .filter(|name| !name.as_encoded_bytes().starts_with(b"."))
                .collect()
        });
        found.sort();
        Ok(found)
    }

    /// `_entry`: the entry's version, `None` when it is gone or a dangling link.
    fn entry(path: &Path, relative: RelPath, kind: EntryKind) -> Option<Entry> {
        let meta = fs::metadata(path).ok()?;
        Some(Entry {
            path: relative,
            kind,
            stamp: Stamp::of(&meta),
        })
    }

    fn scan(&self, directory: &RelPath, recursive: bool) -> Result<Vec<Entry>, FolderError> {
        let Some(start) = self.start(directory)? else {
            return Ok(Vec::new());
        };
        let root = self.ops.resolve(&self.root);
        let inside = |path: &Path| within(&self.ops.resolve(path), &root);
        let mut found = Vec::new();
        Self::walk(
            &start,
            directory,
            |folder, relative, mut folders, others| {
                folders.sort();
                let mut kept = Vec::new();
                for name in folders {
                    let path = folder.join(&name);
                    let Some(text) = name.to_str() else {
                        continue;
                    };
                    if text.starts_with('.') || !inside(&path) {
                        continue;
                    }
                    if let Some(entry) = Self::entry(&path, relative.join(text), EntryKind::Folder)
                    {
                        found.push(entry);
                    }
                    kept.push(name);
                }
                for name in &others {
                    let Some(name) = Self::listed(name) else {
                        continue;
                    };
                    let path = folder.join(name);
                    if !inside(&path) {
                        continue;
                    }
                    if let Some(entry) = Self::entry(&path, relative.join(name), EntryKind::File) {
                        found.push(entry);
                    }
                }
                if recursive { kept } else { Vec::new() }
            },
        );
        found.sort_by(|first, second| first.path.cmp(&second.path));
        Ok(found)
    }

    fn make_folder(&self, path: &RelPath) -> Result<(), FolderError> {
        let target = self.target(path, false)?;
        if present(&target) {
            return Err(FolderError::Exists(path.clone()));
        }
        let made = match fs::create_dir(&target) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let parent = target.parent().unwrap_or(&self.root);
                fs::create_dir_all(parent).and_then(|()| fs::create_dir(&target))
            }
            other => other,
        };
        match made {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                return Err(FolderError::Exists(path.clone()));
            }
            Err(error) => return Err(failed("written")(error)),
        }
        self.target(path, false)?; // the folders made still lead inside
        Ok(())
    }

    fn move_entry(&self, source: &RelPath, target: &RelPath) -> Result<(), FolderError> {
        if target.is_within(source) {
            // Refused before any folder on the way is made.
            let message = "A folder cannot be moved into itself.".to_owned();
            return Err(FolderError::Unavailable {
                reason: message.clone(),
                message,
            });
        }
        let origin = self.target(source, true)?;
        let destination = self.target(target, true)?;
        if !present(&origin) {
            return Err(FolderError::Missing(source.clone()));
        }
        if present(&destination) {
            // A rename would replace a file or an empty folder.
            return Err(FolderError::Exists(target.clone()));
        }
        let parent = destination.parent().unwrap_or(&self.root);
        fs::create_dir_all(parent).map_err(failed("written"))?;
        self.target(target, true)?; // the folders made (or found) still lead inside
        fs::rename(&origin, &destination).map_err(failed("written"))
    }

    fn trash(&self, path: &RelPath) -> Result<RelPath, FolderError> {
        let origin = self.target(path, true)?;
        if !present(&origin) {
            return Err(FolderError::Missing(path.clone()));
        }
        let kind = if fs::metadata(&origin).is_ok_and(|meta| meta.is_dir()) {
            EntryKind::Folder
        } else {
            EntryKind::File
        };
        let place = RelPath::new(TRASH_DIR).join(path.parent().as_str());
        let here = self.target(&place, false)?; // a `.trash` leading out is refused, not made
        let mut taken = HashSet::new();
        if fs::metadata(&here).is_ok_and(|meta| meta.is_dir()) {
            for child in fs::read_dir(&here).map_err(failed("read"))? {
                let child = child.map_err(failed("read"))?;
                if let Some(name) = child.file_name().to_str() {
                    taken.insert(place.join(name).to_string());
                }
            }
        }
        let destination = trash_target(path, kind, &taken);
        self.move_entry(path, &destination)?;
        Ok(destination)
    }
}

/// The learning folder on the local disk.
pub struct LocalFolderStore {
    folder: Arc<Folder>,
}

impl LocalFolderStore {
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        Self::with_ops(root, Arc::new(StdFileOps))
    }

    /// The store, its disk operations going through `ops`.
    #[must_use]
    pub fn with_ops(root: PathBuf, ops: Arc<dyn FileOps>) -> Self {
        Self {
            folder: Arc::new(Folder { root, ops }),
        }
    }

    /// Runs `work` on a blocking thread.
    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Folder) -> Result<T, FolderError> + Send + 'static,
    ) -> Result<T, FolderError> {
        let folder = Arc::clone(&self.folder);
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let blocking = move || tracing::dispatcher::with_default(&dispatch, || work(&folder));
        match tokio::task::spawn_blocking(blocking).await {
            Ok(outcome) => outcome,
            Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
            Err(_) => Err(unavailable("used", "the api is stopping".to_owned())),
        }
    }
}

#[async_trait]
impl FolderStore for LocalFolderStore {
    fn root(&self) -> &Path {
        &self.folder.root
    }

    async fn ensure(&self) -> Result<(), FolderError> {
        self.run(Folder::ensure).await
    }

    async fn read(&self, path: &RelPath) -> Result<Option<FileText>, FolderError> {
        check(path, true)?;
        let path = path.clone();
        self.run(move |folder| folder.read(&path)).await
    }

    async fn write(&self, path: &RelPath, text: &str) -> Result<(), FolderError> {
        check(path, true)?;
        let (path, text) = (path.clone(), text.to_owned());
        self.run(move |folder| folder.write(&path, &text)).await
    }

    async fn write_if_unchanged(
        &self,
        path: &RelPath,
        text: &str,
        expected: Expected,
    ) -> Result<bool, FolderError> {
        check(path, true)?;
        let (path, text) = (path.clone(), text.to_owned());
        self.run(move |folder| folder.write_if_unchanged(&path, &text, expected))
            .await
    }

    async fn list(
        &self,
        directory: &RelPath,
        recursive: bool,
    ) -> Result<Vec<RelPath>, FolderError> {
        check(directory, false)?;
        let directory = directory.clone();
        self.run(move |folder| folder.list(&directory, recursive))
            .await
    }

    async fn scan(&self, directory: &RelPath, recursive: bool) -> Result<Vec<Entry>, FolderError> {
        check(directory, false)?;
        let directory = directory.clone();
        self.run(move |folder| folder.scan(&directory, recursive))
            .await
    }

    async fn make_folder(&self, path: &RelPath) -> Result<(), FolderError> {
        check(path, true)?;
        let path = path.clone();
        self.run(move |folder| folder.make_folder(&path)).await
    }

    async fn move_entry(&self, source: &RelPath, target: &RelPath) -> Result<(), FolderError> {
        check(source, true)?;
        check(target, true)?;
        let (source, target) = (source.clone(), target.clone());
        self.run(move |folder| folder.move_entry(&source, &target))
            .await
    }

    async fn trash(&self, path: &RelPath) -> Result<RelPath, FolderError> {
        check(path, true)?;
        let path = path.clone();
        self.run(move |folder| folder.trash(&path)).await
    }
}
