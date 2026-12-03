//! What the api is given: its folders and port, as `VT_*` variables (docs/configuration.md).

use std::path::{Path, PathBuf};

/// The api's folders in the app's data folder (Tauri's `app_data_dir`).
#[expect(
    clippy::struct_field_names,
    reason = "each is a folder: the names say which, as the VT_* variables do"
)]
pub struct ApiPaths {
    pub data_dir: PathBuf,
    pub log_dir: PathBuf,
    pub notes_dir: PathBuf,
    pub engines_dir: PathBuf,
}

/// The folders of the app: logs in the data folder; notes in `Documents/voice-tutor`, so
/// Obsidian can open them, or in the data folder when the system has no Documents folder.
#[must_use]
pub fn api_paths(data_dir: &Path, documents: Option<&Path>, engines_dir: PathBuf) -> ApiPaths {
    ApiPaths {
        data_dir: data_dir.to_path_buf(),
        log_dir: data_dir.join("logs"),
        notes_dir: documents.map_or_else(|| data_dir.join("notes"), |d| d.join("voice-tutor")),
        engines_dir,
    }
}

/// `VT_DATABASE_URL` for the settings database in `data_dir`: forward slashes on Windows, and
/// `%` and `?` escaped, which the api would otherwise decode or refuse. Absolute POSIX paths
/// give four slashes (`sqlite:////home/…`).
#[must_use]
pub fn database_url(data_dir: &Path) -> String {
    let path = data_dir
        .join("voice-tutor.db")
        .to_string_lossy()
        .into_owned();
    #[cfg(windows)]
    let path = path.replace('\\', "/");
    format!("sqlite:///{}", path.replace('%', "%25").replace('?', "%3F"))
}

/// The environment the api starts with, in a fixed order.
#[must_use]
pub fn api_environment(paths: &ApiPaths, port: u16) -> Vec<(String, String)> {
    let shown = |path: &Path| path.to_string_lossy().into_owned();
    [
        ("VT_HOST", "127.0.0.1".to_owned()),
        ("VT_PORT", port.to_string()),
        ("VT_LOCAL_ENGINES_DIR", shown(&paths.engines_dir)),
        ("VT_LOG_DIR", shown(&paths.log_dir)),
        ("VT_NOTES_DIR", shown(&paths.notes_dir)),
        ("VT_DATABASE_URL", database_url(&paths.data_dir)),
        (
            "VT_SECRET_KEY_FILE",
            shown(&paths.data_dir.join("secret.key")),
        ),
        (
            "VT_SPEECH_MODELS_DIR",
            shown(&paths.data_dir.join("models")),
        ),
        ("VT_KEYRING", "true".to_owned()),
        ("PYTHONUTF8", "1".to_owned()),
        ("PYTHONDONTWRITEBYTECODE", "1".to_owned()),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value))
    .collect()
}

#[cfg(test)]
#[path = "tests/env.rs"]
mod tests;
