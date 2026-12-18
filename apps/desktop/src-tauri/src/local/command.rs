//! How the api is started: the bundled `vt-api` in release builds, the repository's debug build
//! in debug builds (`just desktop-local`). Either way it runs in the app's data folder, so
//! nothing of the folder the app was opened from (a `.env`) reaches it.

use std::path::{Path, PathBuf};

pub struct ApiCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub current_dir: PathBuf,
}

/// `<resources>/backend/vt-api` (`vt-api.exe` on Windows), with no arguments.
#[must_use]
pub fn bundled(resource_dir: &Path, work_dir: &Path) -> ApiCommand {
    ApiCommand {
        program: resource_dir.join("backend").join(executable()),
        args: Vec::new(),
        current_dir: work_dir.to_path_buf(),
    }
}

/// `configured` (`VT_DEV_API_BIN`, which `just desktop-local` sets from `cargo metadata` after
/// building it), else `<repo>/target/debug/vt-api`, with no arguments.
#[must_use]
pub fn from_repository(repo: &Path, work_dir: &Path, configured: Option<PathBuf>) -> ApiCommand {
    ApiCommand {
        program: configured.unwrap_or_else(|| repo.join("target").join("debug").join(executable())),
        args: Vec::new(),
        current_dir: work_dir.to_path_buf(),
    }
}

fn executable() -> &'static str {
    if cfg!(windows) {
        "vt-api.exe"
    } else {
        "vt-api"
    }
}

/// The inherited variables the api must not see: every `VT_*`, in any case (its settings read them
/// case-insensitively). The app gives it its own.
#[must_use]
pub fn foreign_variables(inherited: impl IntoIterator<Item = String>) -> Vec<String> {
    inherited
        .into_iter()
        .filter(|name| {
            name.get(..3)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("VT_"))
        })
        .collect()
}

#[cfg(test)]
#[path = "tests/command.rs"]
mod tests;
