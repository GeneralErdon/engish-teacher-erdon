//! Folders on the machine that runs the api, for Settings' folder browser, as
//! `folder_browser.py` lists them: names only, never a file. The disk is touched only on a
//! blocking thread.

use std::fs;
use std::path::{Path, PathBuf};

use async_trait::async_trait;

use crate::ports::notebook::{FolderBrowser, FolderNotListable};
use crate::pystr::casefold;

/// The most names a listing gives.
pub const LISTED_MAX: usize = 500;

/// The local disk's folders.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalFolderBrowser;

/// The system's text for an error, without Rust's " (os error N)".
fn reason(error: &std::io::Error) -> String {
    let shown = error.to_string();
    match error.raw_os_error() {
        Some(code) => shown
            .strip_suffix(&format!(" (os error {code})"))
            .unwrap_or(&shown)
            .to_owned(),
        None => shown,
    }
}

/// `path.parent`, `None` where it is the path itself (a root, or `.`).
fn parent_of(path: &Path) -> Option<PathBuf> {
    let parent = path.parent()?;
    if parent.as_os_str().is_empty() {
        // Python's parent of `x` is `.`, and `.` is its own.
        return (path != Path::new(".")).then(|| PathBuf::from("."));
    }
    Some(parent.to_path_buf())
}

fn listing(path: &Path) -> Result<(PathBuf, Option<PathBuf>, Vec<String>), FolderNotListable> {
    let Ok(meta) = fs::metadata(path) else {
        return Err(FolderNotListable::new(path, "it does not exist"));
    };
    if !meta.is_dir() {
        return Err(FolderNotListable::new(path, "it is not a folder"));
    }
    let refused = |error: std::io::Error| FolderNotListable::new(path, &reason(&error));
    let mut names = Vec::new();
    for entry in fs::read_dir(path).map_err(refused)? {
        let entry = entry.map_err(refused)?;
        // A name that is not UTF-8 cannot be shown or sent back.
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        // `DirEntry.is_dir()`, links followed; an error is "no".
        let is_dir = entry.file_type().is_ok_and(|kind| {
            if kind.is_symlink() {
                fs::metadata(entry.path()).is_ok_and(|meta| meta.is_dir())
            } else {
                kind.is_dir()
            }
        });
        if is_dir {
            names.push(name);
        }
    }
    // Stable, as Python's `sort(key=str.casefold)`.
    names.sort_by_cached_key(|name| casefold(name));
    names.truncate(LISTED_MAX);
    Ok((path.to_path_buf(), parent_of(path), names))
}

#[async_trait]
impl FolderBrowser for LocalFolderBrowser {
    async fn listing(
        &self,
        path: &Path,
    ) -> Result<(PathBuf, Option<PathBuf>, Vec<String>), FolderNotListable> {
        let path = path.to_path_buf();
        match tokio::task::spawn_blocking(move || listing(&path)).await {
            Ok(outcome) => outcome,
            Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
            Err(_) => Err(FolderNotListable {
                message: "The api is stopping.".to_owned(),
            }),
        }
    }
}
