//! The note-taking worker as the notebook service sees it (`NoteTaker`), faked (Python's
//! `FakeWorker`, `UnrecoverableWorker` and `CountingWorker`): it records the jobs it is handed and
//! whether each note was on disk when queued, its recovery can fail or hang until released, and
//! its `run` loops wait for their stop token (or end by themselves when told), counted.
//!
//! It depends on `vt_api::services::notebook` (Task 13), so it is not declared in `mod.rs` yet:
//! a test target includes it with `#[path = "notebook_support/note_taker.rs"] mod note_taker;`.
//! Once Task 13 is in, `mod.rs` can declare it for every target.

#![allow(dead_code, reason = "each test target uses part of the fake")]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use vt_api::domain::notebook::paths::RelPath;
use vt_api::ports::notebook::FolderError;
use vt_api::services::notebook::{JobError, NoteTaker};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().expect("the fake's lock")
}

/// How `recover` ends.
#[derive(Clone)]
enum Recovery {
    Done,
    Fails(FolderError),
    Hangs,
}

/// Counts what is dropped before it ends (a task aborted, a future cancelled).
struct Dropped<'a> {
    counter: &'a AtomicUsize,
    ended: bool,
}

impl Drop for Dropped<'_> {
    fn drop(&mut self) {
        if !self.ended {
            self.counter.fetch_add(1, Ordering::SeqCst);
        }
    }
}

/// The worker, faked.
pub struct FakeNoteTaker {
    last_error: Mutex<Option<String>>,
    state_rebuilt: AtomicBool,
    notes: Mutex<Vec<(PathBuf, RelPath, bool)>>,
    requests: Mutex<Vec<PathBuf>>,
    recovered: Mutex<Vec<PathBuf>>,
    recovery: Mutex<Recovery>,
    released: watch::Sender<bool>,
    recoveries_dropped: AtomicUsize,
    started: watch::Sender<usize>,
    going: AtomicUsize,
    stopped: AtomicUsize,
    loops_dropped: AtomicUsize,
    /// Bumped to end every loop going (a worker that ends by itself).
    endings: watch::Sender<usize>,
    ended: AtomicUsize,
}

impl FakeNoteTaker {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            last_error: Mutex::new(None),
            state_rebuilt: AtomicBool::new(false),
            notes: Mutex::new(Vec::new()),
            requests: Mutex::new(Vec::new()),
            recovered: Mutex::new(Vec::new()),
            recovery: Mutex::new(Recovery::Done),
            released: watch::Sender::new(false),
            recoveries_dropped: AtomicUsize::new(0),
            started: watch::Sender::new(0),
            going: AtomicUsize::new(0),
            stopped: AtomicUsize::new(0),
            loops_dropped: AtomicUsize::new(0),
            endings: watch::Sender::new(0),
            ended: AtomicUsize::new(0),
        })
    }

    /// The worker's own latest error, which the status shows last.
    pub fn set_last_error(&self, error: Option<&str>) {
        *lock(&self.last_error) = error.map(str::to_owned);
    }

    pub fn set_state_rebuilt(&self, rebuilt: bool) {
        self.state_rebuilt.store(rebuilt, Ordering::SeqCst);
    }

    /// The Notes jobs queued: the folder and the note.
    pub fn notes(&self) -> Vec<(PathBuf, RelPath)> {
        lock(&self.notes)
            .iter()
            .map(|(root, path, _)| (root.clone(), path.clone()))
            .collect()
    }

    /// The notes queued before they were on disk (none, when the service writes first).
    pub fn queued_before_written(&self) -> Vec<(PathBuf, RelPath)> {
        lock(&self.notes)
            .iter()
            .filter(|(_, _, on_disk)| !on_disk)
            .map(|(root, path, _)| (root.clone(), path.clone()))
            .collect()
    }

    /// The folders whose material requests were queued.
    pub fn requests(&self) -> Vec<PathBuf> {
        lock(&self.requests).clone()
    }

    /// The folders recovered (the call made, however it ended).
    pub fn recovered(&self) -> Vec<PathBuf> {
        lock(&self.recovered).clone()
    }

    /// Recovery fails with `error` (a folder that cannot be read when the api starts).
    pub fn fail_recovery(&self, error: FolderError) {
        *lock(&self.recovery) = Recovery::Fails(error);
    }

    /// Recovery hangs until [`release_recovery`](Self::release_recovery) (a sleeping network
    /// share).
    pub fn hang_recovery(&self) {
        *lock(&self.recovery) = Recovery::Hangs;
    }

    /// A hanging recovery ends now, done.
    pub fn release_recovery(&self) {
        self.released.send_replace(true);
    }

    /// Recoveries dropped before they ended (aborted).
    pub fn recoveries_dropped(&self) -> usize {
        self.recoveries_dropped.load(Ordering::SeqCst)
    }

    /// `run` loops started so far.
    pub fn started(&self) -> usize {
        *self.started.borrow()
    }

    /// `run` loops going now.
    pub fn going(&self) -> usize {
        self.going.load(Ordering::SeqCst)
    }

    /// `run` loops that ended on their stop token.
    pub fn stopped(&self) -> usize {
        self.stopped.load(Ordering::SeqCst)
    }

    /// `run` loops dropped before their stop token (aborted).
    pub fn loops_dropped(&self) -> usize {
        self.loops_dropped.load(Ordering::SeqCst)
    }

    /// Every loop going now ends by itself (not on its stop token).
    pub fn end_running_loops(&self) {
        self.endings.send_modify(|endings| *endings += 1);
    }

    /// Loops that ended by themselves.
    pub fn ended(&self) -> usize {
        self.ended.load(Ordering::SeqCst)
    }

    /// Waits until `count` loops started.
    pub async fn running(&self, count: usize) {
        let mut started = self.started.subscribe();
        let _ = started.wait_for(|started| *started >= count).await;
    }
}

/// Counts a loop going while it lives.
struct Going<'a>(&'a AtomicUsize);

impl Drop for Going<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl NoteTaker for FakeNoteTaker {
    fn last_error(&self) -> Option<String> {
        lock(&self.last_error).clone()
    }

    fn state_rebuilt(&self) -> bool {
        self.state_rebuilt.load(Ordering::SeqCst)
    }

    fn enqueue_notes(&self, root: &Path, path: RelPath) {
        let on_disk = root.join(path.as_str()).is_file();
        lock(&self.notes).push((root.to_path_buf(), path, on_disk));
    }

    fn enqueue_requests(&self, root: &Path) {
        lock(&self.requests).push(root.to_path_buf());
    }

    async fn recover(&self, root: &Path) -> Result<(), JobError> {
        lock(&self.recovered).push(root.to_path_buf());
        let recovery = lock(&self.recovery).clone();
        match recovery {
            Recovery::Done => Ok(()),
            Recovery::Fails(error) => Err(JobError::Folder(error)),
            Recovery::Hangs => {
                let mut guard = Dropped {
                    counter: &self.recoveries_dropped,
                    ended: false,
                };
                let mut released = self.released.subscribe();
                let _ = released.wait_for(|released| *released).await;
                guard.ended = true;
                Ok(())
            }
        }
    }

    async fn run(self: Arc<Self>, stop: CancellationToken) {
        self.going.fetch_add(1, Ordering::SeqCst);
        let going = Going(&self.going);
        self.started.send_modify(|started| *started += 1);
        let mut guard = Dropped {
            counter: &self.loops_dropped,
            ended: false,
        };
        let mut endings = self.endings.subscribe();
        let ending = *endings.borrow_and_update();
        tokio::select! {
            () = stop.cancelled() => {
                self.stopped.fetch_add(1, Ordering::SeqCst);
            }
            _ = endings.wait_for(|endings| *endings > ending) => {
                self.ended.fetch_add(1, Ordering::SeqCst);
            }
        }
        guard.ended = true;
        drop(going);
    }
}
