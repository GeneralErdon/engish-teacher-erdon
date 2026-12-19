//! The saved backend choice (`<app_config_dir>/backend.json`), read before the window opens so
//! the api is not started for nothing when another server is used.

use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::backend::state::Choice;

#[derive(Serialize, Deserialize, PartialEq, Eq, Debug)]
pub struct SavedChoice {
    pub choice: Choice,
    pub server: Option<String>,
}

/// The saved choice; `default` (this computer on desktop, this phone on the phone) when there is
/// none or it cannot be read.
#[must_use]
pub fn load(path: &Path, default: Choice) -> SavedChoice {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(SavedChoice {
            choice: default,
            server: None,
        })
}

/// Saves atomically: a temporary file beside it, then a rename, so a crash never leaves half a
/// file. Creates the folder.
///
/// # Errors
///
/// When the folder or the file cannot be written.
pub fn save(path: &Path, saved: &SavedChoice) -> io::Result<()> {
    // Each save its own temporary file: two saves at once (two quick switches) never share one.
    static SAVES: AtomicU64 = AtomicU64::new(0);
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let mut temp = path.as_os_str().to_owned();
    temp.push(format!(
        ".{}-{}.tmp",
        std::process::id(),
        SAVES.fetch_add(1, Ordering::Relaxed)
    ));
    let temp = Path::new(&temp);
    let written = (|| {
        let mut file = fs::File::create(temp)?;
        file.write_all(&serde_json::to_vec(saved).map_err(io::Error::other)?)?;
        file.sync_all()?;
        fs::rename(temp, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(temp);
    }
    written
}

#[cfg(test)]
#[path = "tests/choice.rs"]
mod tests;
