//! How the api is started: the bundled `CPython` in release builds, the repository's own
//! environment (`uv run`) in debug builds. Either way it runs in the app's data folder, so
//! nothing of the folder the app was opened from (a `.env`, a stray `random.py`) reaches it.

use std::path::{Path, PathBuf};

pub struct ApiCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub current_dir: PathBuf,
}

/// `<resources>/backend/python/…/python -I -X utf8 -B -m vt_api`: isolated from the user's
/// Python settings and site-packages (`-I`), UTF-8 (`-X utf8`), no bytecode written (`-B`).
#[must_use]
pub fn bundled(resource_dir: &Path, work_dir: &Path) -> ApiCommand {
    let python = resource_dir.join("backend").join("python");
    let program = if cfg!(windows) {
        python.join("python.exe")
    } else {
        python.join("bin").join("python3")
    };
    ApiCommand {
        program,
        args: ["-I", "-X", "utf8", "-B", "-m", "vt_api"]
            .map(str::to_owned)
            .to_vec(),
        current_dir: work_dir.to_path_buf(),
    }
}

/// `uv run --project <repo> vt-api` (`just desktop-local`).
#[must_use]
pub fn from_repository(repo: &Path, work_dir: &Path) -> ApiCommand {
    ApiCommand {
        program: PathBuf::from("uv"),
        args: vec![
            "run".to_owned(),
            "--project".to_owned(),
            repo.to_string_lossy().into_owned(),
            "vt-api".to_owned(),
        ],
        current_dir: work_dir.to_path_buf(),
    }
}

/// The inherited variables the api must not see: every `VT_*`, in any case (its settings read
/// them case-insensitively). The app gives it its own.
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
