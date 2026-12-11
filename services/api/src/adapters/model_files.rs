//! Speech models in the Hugging Face cache folder that Speaches and whisper.cpp read.
//!
//! A download runs in process (`hf_download`) and reports the model's bytes on disk as they
//! land. It marks the model's folder (`DOWNLOADING_MARKER`) from before it starts until it
//! succeeds; `cleanup()` removes a marked folder, or one with an unfinished blob, only once
//! nothing has written to it for `STALE_AFTER_S`, and until then `incomplete()` names it.
//!
//! A repository listed in `single_file_repos` (whisper.cpp's GGML files) holds models that are
//! single files, `org/name/file`, each fetched and removed alone: the marker then holds the model
//! id being downloaded (an empty one, from an older api, means the whole repository), and every
//! removal there spares the files that are complete.
//!
//! With `resume` (the all-in-one app), a download that fails, or that the api's shutdown cuts,
//! keeps what it wrote and its marker: the next download of that model continues it. Only the
//! learner's `cancel()` and `delete()` remove those files, and `cleanup()` leaves them.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use vt_contracts::speech::DownloadProgress;

use super::hf_download::{self, DownloadError, Hub, repo_folder_name, validate_repo_id};
use crate::domain::speech::{SpeechSettingsError, split_model_id};
use crate::ports::speech::{DownloadFailure, ModelFiles};

/// How long a half-written model must have gone unchanged before `cleanup()` removes it.
pub const STALE_AFTER_S: u64 = 600;
/// In the model's folder from before a download starts until it succeeds. It holds the model id
/// being downloaded; empty means the whole repository.
pub const DOWNLOADING_MARKER: &str = ".voice-tutor-downloading";

const MB: u64 = 1_000_000;

/// The download running, as `cancel()` reaches it.
struct Running {
    attempt: u64,
    cancel: CancellationToken,
    by_learner: Arc<AtomicBool>,
    done: watch::Receiver<bool>,
}

pub struct HfModelFiles {
    cache_dir: PathBuf,
    single_file_folders: BTreeSet<String>,
    hub: Hub,
    resume: bool,
    http: reqwest::Client,
    /// The latest download's progress, with the attempt it belongs to.
    progress: Mutex<Option<(u64, String, DownloadProgress)>>,
    running: Mutex<Option<Running>>,
    attempts: AtomicU64,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn settings_error(status: u16, message: impl Into<String>) -> SpeechSettingsError {
    SpeechSettingsError {
        status,
        message: message.into(),
    }
}

impl HfModelFiles {
    /// Downloads into `cache_dir` from `hub`, one model at a time. Building one does file I/O:
    /// it creates `cache_dir` and runs `cleanup()`.
    #[must_use]
    pub fn new(
        cache_dir: PathBuf,
        single_file_repos: BTreeSet<String>,
        hub: Hub,
        resume: bool,
    ) -> Self {
        if let Err(error) = fs::create_dir_all(&cache_dir) {
            tracing::warn!("Could not create {}: {error}", cache_dir.display());
        }
        let files = Self {
            cache_dir,
            single_file_folders: single_file_repos
                .into_iter()
                .map(|repo_id| repo_folder_name(&repo_id))
                .collect(),
            hub,
            resume,
            http: super::http_client::client(true),
            progress: Mutex::new(None),
            running: Mutex::new(None),
            attempts: AtomicU64::new(0),
        };
        files.cleanup();
        files
    }

    /// `models--{org}--{name}`, for an id the Hub would take: no id names a folder outside the
    /// cache, or another model's.
    fn repo(&self, model_id: &str) -> Result<PathBuf, String> {
        let (repo_id, _file) = split_model_id(model_id)?;
        validate_repo_id(&repo_id)?;
        Ok(self.cache_dir.join(repo_folder_name(&repo_id)))
    }

    /// Every `models--*` folder.
    fn repos(&self) -> Vec<PathBuf> {
        fs::read_dir(&self.cache_dir)
            .map(|listing| {
                listing
                    .filter_map(Result::ok)
                    .filter(|entry| entry.file_name().to_string_lossy().starts_with("models--"))
                    .map(|entry| entry.path())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Whether the folder's models are single files: its siblings must survive a removal.
    fn holds_files(&self, repo: &Path) -> bool {
        repo.file_name()
            .is_some_and(|name| self.single_file_folders.contains(&*name.to_string_lossy()))
            || marked_model(repo).is_some()
    }

    fn remove_partial(&self, repo: &Path) {
        if self.holds_files(repo) {
            remove_partial_files(repo);
        } else {
            let _ = fs::remove_dir_all(repo);
        }
    }

    /// The folder's bytes that are not this download's, and the bytes of it already there.
    /// With `resume`, an earlier attempt's partial of this model counts; another's does not.
    fn baseline(&self, repo: &Path, model_id: &str, previous: Option<&str>) -> (u64, u64) {
        let on_disk = bytes_on_disk(repo, false);
        let whole = split_model_id(model_id).is_ok_and(|(_, file)| file.is_none());
        if !self.resume {
            return (if whole { 0 } else { on_disk }, 0);
        }
        if whole {
            return (0, on_disk);
        }
        if previous.is_some_and(|previous| previous != model_id) {
            return (on_disk, 0);
        }
        let baseline = bytes_on_disk(repo, true);
        (baseline, on_disk.saturating_sub(baseline))
    }

    /// After a success: a sibling's kept partial keeps its marker; else what is left unfinished
    /// is an older version's, of no use now (with `resume`).
    fn finish(&self, repo: &Path, model_id: &str, previous: Option<&str>) {
        if self.resume
            && let Some(previous) = previous.filter(|previous| *previous != model_id)
            && !orphan_partials(repo).is_empty()
        {
            let _ = mark_downloading(repo, previous);
            return;
        }
        let _ = fs::remove_file(repo.join(DOWNLOADING_MARKER));
        if self.resume {
            for part in orphan_partials(repo) {
                let _ = fs::remove_file(part);
            }
        }
    }

    /// The bytes of every file in the model's main revision, or of its one file (`?blobs=true`).
    async fn total_size(&self, model_id: &str) -> Result<u64, SpeechSettingsError> {
        let (repo_id, only) =
            split_model_id(model_id).map_err(|error| settings_error(422, error))?;
        let cannot = |error: String| {
            settings_error(
                502,
                format!("Could not get the size of {model_id} from Hugging Face: {error}"),
            )
        };
        let response = self
            .hub
            .model_info(&self.http, &repo_id, true)
            .send()
            .await
            .map_err(|error| cannot(error.without_url().to_string()))?;
        let status = response.status();
        if !status.is_success() {
            return Err(cannot(format!("{status} for url: {}", response.url())));
        }
        let info: Value = response
            .json()
            .await
            .map_err(|error| cannot(error.without_url().to_string()))?;
        let siblings: Vec<&Value> = info
            .get("siblings")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|file| {
                only.as_deref()
                    .is_none_or(|only| file.get("rfilename").and_then(Value::as_str) == Some(only))
            })
            .collect();
        if let Some(only) = &only
            && siblings.is_empty()
        {
            // Absent, not merely empty: the listing says.
            return Err(settings_error(
                502,
                format!("Hugging Face has no file {only} in {repo_id}."),
            ));
        }
        Ok(siblings
            .iter()
            .map(|file| file.get("size").and_then(Value::as_u64).unwrap_or(0))
            .sum())
    }

    /// Refuse a download whose missing bytes would not fit with 10 % to spare.
    fn check_space(&self, model_id: &str, missing: u64) -> Result<(), SpeechSettingsError> {
        let needed = missing + missing / 10;
        let free = fs4::available_space(&self.cache_dir).unwrap_or(u64::MAX);
        if free < needed {
            return Err(settings_error(
                507,
                format!(
                    "Not enough disk space to download {model_id}: it needs {} MB and {} MB are \
                     free.",
                    needed.div_ceil(MB),
                    free / MB
                ),
            ));
        }
        Ok(())
    }

    fn set_progress(&self, attempt: u64, model_id: &str, total: Option<u64>) {
        *locked(&self.progress) = Some((
            attempt,
            model_id.to_owned(),
            DownloadProgress {
                done_bytes: 0,
                total_bytes: total.map(saturating_i64),
            },
        ));
    }

    /// The model's bytes on disk, never backwards and never past the total; only while the
    /// progress shown is this attempt's.
    fn advance(&self, attempt: u64, total: u64, on_disk: u64) {
        if let Some((_, _, progress)) = locked(&self.progress)
            .as_mut()
            .filter(|(shown, _, _)| *shown == attempt)
        {
            let done = saturating_i64(on_disk.min(total));
            progress.done_bytes = progress.done_bytes.max(done);
        }
    }

    /// The download, from its size to its last file. `attempt` learns when the folder is marked.
    async fn run(
        &self,
        model_id: &str,
        repo: &Path,
        attempt: &Attempt<'_>,
        cancel: &CancellationToken,
    ) -> Result<(), DownloadFailure> {
        let total = self
            .total_size(model_id)
            .await
            .map_err(DownloadFailure::Settings)?;
        self.set_progress(attempt.id, model_id, Some(total));
        // Whose partial the folder keeps now: another file's stays that file's.
        let previous = marked_model(repo);
        let (_baseline, already) = self.baseline(repo, model_id, previous.as_deref());
        self.check_space(model_id, total.saturating_sub(already))
            .map_err(DownloadFailure::Settings)?;
        mark_downloading(repo, model_id).map_err(|error| {
            DownloadFailure::Settings(settings_error(
                502,
                format!("Downloading {model_id} failed: {error}"),
            ))
        })?;
        attempt.marked.store(true, Ordering::SeqCst);
        let fetched = hf_download::download(
            &self.http,
            &self.hub,
            &self.cache_dir,
            model_id,
            cancel,
            |on_disk| self.advance(attempt.id, total, on_disk),
        )
        .await;
        let failure = match fetched {
            Ok(()) => {
                self.finish(repo, model_id, previous.as_deref());
                attempt.handled.store(true, Ordering::SeqCst);
                return Ok(());
            }
            Err(DownloadError::Cancelled) => return Err(DownloadFailure::Cancelled),
            Err(DownloadError::DiskFull) => {
                tracing::warn!("Downloading {model_id} filled the disk");
                settings_error(
                    507,
                    format!(
                        "Not enough disk space to finish {model_id}: free some space, then try \
                         again{}",
                        if self.resume { " to continue it." } else { "." }
                    ),
                )
            }
            Err(error) => {
                tracing::warn!("Downloading {model_id} failed: {error}");
                settings_error(502, format!("Downloading {model_id} failed: {error}"))
            }
        };
        if !self.resume {
            self.remove_partial(repo);
        }
        attempt.handled.store(true, Ordering::SeqCst);
        Err(DownloadFailure::Settings(failure))
    }

    fn snapshot_dir_of(&self, model_id: &str) -> Option<String> {
        if split_model_id(model_id).ok()?.1.is_some() {
            return None;
        }
        let repo = self.repo(model_id).ok()?;
        if is_partial(&repo) {
            return None;
        }
        let revision = read_revision(&repo)?;
        if revision.is_empty() {
            return None;
        }
        let snapshot = repo.join("snapshots").join(&revision);
        let mut entries = Vec::new();
        files_under(&snapshot, &mut entries);
        if entries.is_empty() || entries.iter().any(|entry| !entry.exists()) {
            return None;
        }
        relative_posix(&self.cache_dir, &snapshot)
    }

    fn snapshot_path_of(&self, model_id: &str) -> Option<String> {
        let file = split_model_id(model_id).ok()?.1?;
        let repo = self.repo(model_id).ok()?;
        let snapshots = repo.join("snapshots");
        if let Some(revision) = read_revision(&repo) {
            let path = snapshots.join(revision).join(&file);
            if path.is_file() {
                return relative_posix(&self.cache_dir, &path);
            }
        }
        // The revision moved since it was fetched.
        let mut revisions: Vec<PathBuf> = fs::read_dir(&snapshots)
            .map(|listing| {
                listing
                    .filter_map(Result::ok)
                    .map(|entry| entry.path())
                    .collect()
            })
            .unwrap_or_default();
        revisions.sort();
        revisions
            .iter()
            .map(|snapshot| snapshot.join(&file))
            .find(|path| path.is_file())
            .and_then(|path| relative_posix(&self.cache_dir, &path))
    }
}

/// One download's lifetime: when it ends however it ends (a cancel, or its future dropped), it
/// removes what it wrote unless `resume` keeps it for the next start, clears the progress, and
/// tells the cancels waiting.
struct Attempt<'a> {
    id: u64,
    files: &'a HfModelFiles,
    repo: PathBuf,
    marked: AtomicBool,
    handled: AtomicBool,
    by_learner: Arc<AtomicBool>,
    done: watch::Sender<bool>,
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        let interrupted = !self.handled.load(Ordering::SeqCst);
        if interrupted && self.marked.load(Ordering::SeqCst) {
            // The api's shutdown keeps a resumable download's files; the learner's cancel not.
            let keep = self.files.resume && !self.by_learner.load(Ordering::SeqCst);
            if !keep {
                self.files.remove_partial(&self.repo);
            }
        }
        // Another download started since shows its own progress, and stays cancellable.
        let mut progress = locked(&self.files.progress);
        if progress
            .as_ref()
            .is_some_and(|(shown, _, _)| *shown == self.id)
        {
            *progress = None;
        }
        drop(progress);
        let mut running = locked(&self.files.running);
        if running
            .as_ref()
            .is_some_and(|running| running.attempt == self.id)
        {
            *running = None;
        }
        drop(running);
        let _ = self.done.send(true);
    }
}

#[async_trait]
impl ModelFiles for HfModelFiles {
    fn progress(&self) -> Option<(String, DownloadProgress)> {
        locked(&self.progress)
            .as_ref()
            .map(|(_, model_id, progress)| (model_id.clone(), progress.clone()))
    }

    async fn download(&self, model_id: &str) -> Result<(), DownloadFailure> {
        let repo = self
            .repo(model_id)
            .map_err(|error| DownloadFailure::Settings(settings_error(422, error)))?;
        let id = self.attempts.fetch_add(1, Ordering::SeqCst);
        let cancel = CancellationToken::new();
        let by_learner = Arc::new(AtomicBool::new(false));
        let (done, waiting) = watch::channel(false);
        *locked(&self.running) = Some(Running {
            attempt: id,
            cancel: cancel.clone(),
            by_learner: Arc::clone(&by_learner),
            done: waiting,
        });
        self.set_progress(id, model_id, None);
        let attempt = Attempt {
            id,
            files: self,
            repo: repo.clone(),
            marked: AtomicBool::new(false),
            handled: AtomicBool::new(false),
            by_learner,
            done,
        };
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(DownloadFailure::Cancelled),
            result = self.run(model_id, &repo, &attempt, &cancel) => result,
        }
    }

    async fn cancel(&self) {
        let running = locked(&self.running).as_ref().map(|running| {
            (
                running.cancel.clone(),
                Arc::clone(&running.by_learner),
                running.done.clone(),
            )
        });
        let Some((cancel, by_learner, mut done)) = running else {
            return;
        };
        // Its partial files go, even with resume.
        by_learner.store(true, Ordering::SeqCst);
        cancel.cancel();
        let _ = done.wait_for(|done| *done).await;
    }

    async fn delete(&self, model_id: &str) -> Result<(), SpeechSettingsError> {
        let repo = self
            .repo(model_id)
            .map_err(|error| settings_error(422, error))?;
        let file = split_model_id(model_id)
            .map_err(|error| settings_error(422, error))?
            .1;
        let removed = match file {
            None => match fs::remove_dir_all(&repo) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                other => other,
            },
            Some(file) => delete_file(&repo, &file).map(|()| {
                if self.resume && marked_model(&repo).as_deref() == Some(model_id) {
                    // A kept partial of it.
                    remove_partial_files(&repo);
                }
            }),
        };
        removed.map_err(|error| {
            settings_error(
                500,
                format!("Could not delete {model_id}: {}", strerror(&error)),
            )
        })
    }

    async fn incomplete(&self) -> BTreeSet<String> {
        self.repos()
            .iter()
            .filter(|repo| is_partial(repo))
            .map(|repo| marked_model(repo).unwrap_or_else(|| model_id_of(repo)))
            .collect()
    }

    async fn present(&self, model_ids: &[String]) -> BTreeSet<String> {
        let downloading: BTreeSet<String> = self
            .repos()
            .iter()
            .filter_map(|repo| marked_model(repo))
            .collect();
        model_ids
            .iter()
            .filter(|model_id| !downloading.contains(*model_id))
            .filter(|model_id| match split_model_id(model_id) {
                Ok((_, Some(_))) => self.snapshot_path_of(model_id).is_some(),
                Ok((_, None)) => self.snapshot_dir_of(model_id).is_some(),
                Err(_) => false,
            })
            .cloned()
            .collect()
    }

    async fn snapshot_path(&self, model_id: &str) -> Option<String> {
        self.snapshot_path_of(model_id)
    }

    async fn snapshot_dir(&self, model_id: &str) -> Option<String> {
        self.snapshot_dir_of(model_id)
    }

    fn cleanup(&self) {
        if self.resume {
            // What an interrupted download left is where the next one continues.
            return;
        }
        let quiet_since = SystemTime::now() - Duration::from_secs(STALE_AFTER_S);
        for repo in self.repos() {
            if is_partial(&repo) && last_change(&repo) < quiet_since {
                self.remove_partial(&repo);
            }
        }
    }
}

fn saturating_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// An OS error's own words, as Python's `strerror` (no "(os error N)").
fn strerror(error: &io::Error) -> String {
    let text = error.to_string();
    match text.find(" (os error ") {
        Some(at) => text[..at].to_owned(),
        None => text,
    }
}

fn mark_downloading(repo: &Path, model_id: &str) -> io::Result<()> {
    fs::create_dir_all(repo)?;
    fs::write(repo.join(DOWNLOADING_MARKER), model_id)
}

/// The single-file model id the marker names; `None` for no marker or a whole repository.
fn marked_model(repo: &Path) -> Option<String> {
    let text = fs::read_to_string(repo.join(DOWNLOADING_MARKER)).ok()?;
    let text = text.trim();
    matches!(split_model_id(text), Ok((_, Some(_)))).then(|| text.to_owned())
}

/// `refs/main`, stripped.
fn read_revision(repo: &Path) -> Option<String> {
    fs::read_to_string(repo.join("refs").join("main"))
        .ok()
        .map(|revision| revision.trim().to_owned())
}

/// The size of the repo's blobs, those still being written included unless `complete_only`.
fn bytes_on_disk(repo: &Path, complete_only: bool) -> u64 {
    let Ok(listing) = fs::read_dir(repo.join("blobs")) else {
        return 0;
    };
    listing
        .filter_map(Result::ok)
        .filter(|blob| {
            !(complete_only && blob.file_name().to_string_lossy().ends_with(".incomplete"))
        })
        .filter_map(|blob| fs::metadata(blob.path()).ok())
        .map(|metadata| metadata.len())
        .sum()
}

/// The unfinished blobs (`<etag>.incomplete`, or an older `<etag>.<uuid8>.incomplete`) that no
/// finished blob of the same etag stands beside.
fn orphan_partials(repo: &Path) -> Vec<PathBuf> {
    let blobs = repo.join("blobs");
    let Ok(listing) = fs::read_dir(&blobs) else {
        return Vec::new();
    };
    listing
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".incomplete") {
                return None;
            }
            let etag = name.split('.').next().unwrap_or_default();
            (!blobs.join(etag).exists()).then(|| entry.path())
        })
        .collect()
}

/// A download of ours did not finish, or a blob was never finished.
fn is_partial(repo: &Path) -> bool {
    repo.join(DOWNLOADING_MARKER).exists() || !orphan_partials(repo).is_empty()
}

/// `models--{org}--{name}` back to `{org}/{name}`: the Hub refuses `--` in an id.
fn model_id_of(repo: &Path) -> String {
    let name = repo
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    name.strip_prefix("models--")
        .unwrap_or(&name)
        .replace("--", "/")
}

/// When a file under `repo` was last modified (the epoch when there is none).
fn last_change(repo: &Path) -> SystemTime {
    fn walk(folder: &Path, newest: &mut SystemTime) {
        let Ok(listing) = fs::read_dir(folder) else {
            return;
        };
        for entry in listing.filter_map(Result::ok) {
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.is_dir() {
                walk(&path, newest);
            } else if let Ok(modified) = metadata.modified() {
                *newest = (*newest).max(modified);
            }
        }
    }
    let mut newest = SystemTime::UNIX_EPOCH;
    walk(repo, &mut newest);
    newest
}

/// Every file of every snapshot, one level deep, dangling links included.
fn snapshot_links(repo: &Path) -> Vec<PathBuf> {
    let Ok(snapshots) = fs::read_dir(repo.join("snapshots")) else {
        return Vec::new();
    };
    snapshots
        .filter_map(Result::ok)
        .filter_map(|snapshot| fs::read_dir(snapshot.path()).ok())
        .flat_map(|listing| listing.filter_map(Result::ok).map(|entry| entry.path()))
        .collect()
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_symlink())
}

/// Every entry under `folder` that is not a folder (links followed), recursively.
fn files_under(folder: &Path, entries: &mut Vec<PathBuf>) {
    let Ok(listing) = fs::read_dir(folder) else {
        return;
    };
    for entry in listing.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            if !is_symlink(&path) {
                files_under(&path, entries);
            }
        } else {
            entries.push(path);
        }
    }
}

/// Remove what an unfinished single-file download left, sparing the complete files: the orphan
/// blobs, the links to them, the marker, and the folder when nothing else is in it.
fn remove_partial_files(repo: &Path) {
    for part in orphan_partials(repo) {
        let _ = fs::remove_file(part);
    }
    for link in snapshot_links(repo) {
        if is_symlink(&link) && !link.exists() {
            let _ = fs::remove_file(link);
        }
    }
    let _ = fs::remove_file(repo.join(DOWNLOADING_MARKER));
    remove_if_empty(repo);
}

/// Remove the folder once no snapshot file is left, unless our marker says a download writes
/// into it: the file it fetches has no link yet.
fn remove_if_empty(repo: &Path) {
    if repo.join(DOWNLOADING_MARKER).exists() {
        return;
    }
    if !snapshot_links(repo).iter().any(|link| link.is_file()) {
        let _ = fs::remove_dir_all(repo);
    }
}

/// Remove one file's links in every snapshot and the blobs no other link uses.
fn delete_file(repo: &Path, file: &str) -> io::Result<()> {
    let mut blob_names = BTreeSet::new();
    for link in snapshot_links(repo) {
        if link.file_name().is_some_and(|name| name == file) {
            if is_symlink(&link)
                && let Some(blob) = fs::read_link(&link)?.file_name()
            {
                blob_names.insert(blob.to_os_string());
            }
            fs::remove_file(&link)?;
        }
    }
    let in_use: BTreeSet<_> = snapshot_links(repo)
        .iter()
        .filter(|link| is_symlink(link))
        .filter_map(|link| fs::read_link(link).ok())
        .filter_map(|target| target.file_name().map(std::ffi::OsStr::to_os_string))
        .collect();
    for name in blob_names.difference(&in_use) {
        match fs::remove_file(repo.join("blobs").join(name)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    remove_if_empty(repo);
    Ok(())
}

/// `path` relative to `root`, with `/` between its parts.
fn relative_posix(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    Some(
        relative
            .components()
            .map(|component| component.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/"),
    )
}
