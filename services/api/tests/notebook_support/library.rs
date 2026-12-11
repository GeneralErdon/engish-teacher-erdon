//! The note-taking worker as the library sees it (`vt_api::services::library::LibraryWorker`),
//! faked (Python's `FakeWorker` in `test_library_service.py`): it records the Notes jobs and the
//! checks it is handed, `checking` lists the checks handed for a folder (it never runs them), and
//! `check_error` answers what it was told.
//!
//! It depends on `vt_api::services::library` (Task 17), so it is not declared in `mod.rs` yet: a
//! test target includes it with `#[path = "notebook_support/library.rs"] mod library_worker;`.

#![allow(dead_code, reason = "each test target uses part of the fake")]

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use vt_api::domain::notebook::paths::RelPath;
use vt_api::services::library::LibraryWorker;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().expect("the fake's lock")
}

/// The worker, faked.
#[derive(Default)]
pub struct FakeLibraryWorker {
    notes: Mutex<Vec<(PathBuf, RelPath)>>,
    checks: Mutex<Vec<(PathBuf, RelPath)>>,
    errors: Mutex<Vec<(PathBuf, RelPath, String)>>,
}

impl FakeLibraryWorker {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// The Notes jobs queued: the folder and the note.
    pub fn notes(&self) -> Vec<(PathBuf, RelPath)> {
        lock(&self.notes).clone()
    }

    /// The checks queued: the folder and the note.
    pub fn checks(&self) -> Vec<(PathBuf, RelPath)> {
        lock(&self.checks).clone()
    }

    /// A check of `path` in `root` was handed over (and is still going).
    pub fn add_check(&self, root: &Path, path: &str) {
        lock(&self.checks).push((root.to_path_buf(), RelPath::new(path)));
    }

    /// What `check_error` answers for `path` in `root`.
    pub fn set_check_error(&self, root: &Path, path: &str, error: &str) {
        lock(&self.errors).push((root.to_path_buf(), RelPath::new(path), error.to_owned()));
    }
}

impl LibraryWorker for FakeLibraryWorker {
    fn enqueue_notes(&self, root: &Path, path: RelPath) {
        lock(&self.notes).push((root.to_path_buf(), path));
    }

    fn enqueue_check(&self, root: &Path, path: RelPath) {
        lock(&self.checks).push((root.to_path_buf(), path));
    }

    fn checking(&self, root: &Path) -> HashSet<RelPath> {
        lock(&self.checks)
            .iter()
            .filter(|(where_, _)| where_ == root)
            .map(|(_, path)| path.clone())
            .collect()
    }

    fn check_error(&self, root: &Path, path: &RelPath) -> Option<String> {
        lock(&self.errors)
            .iter()
            .rev()
            .find(|(where_, at, _)| where_ == root && at == path)
            .map(|(_, _, error)| error.clone())
    }
}
