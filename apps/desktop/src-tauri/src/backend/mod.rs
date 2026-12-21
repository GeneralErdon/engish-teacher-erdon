//! What the desktop's local backend and the phone's embedded backend share: the saved choice
//! (`choice`) and what the UI learns about the backend (`state`), so one Settings → Backend works
//! for both.

pub mod choice;
pub mod state;

use std::path::Path;

/// The event every change of the backend is announced with.
pub const EVENT: &str = "local-backend";

/// The settings database's file name, in the app's data folder.
pub const DATABASE: &str = "voice-tutor.db";

/// `VT_DATABASE_URL` for the settings database in `data_dir`: forward slashes on Windows, and
/// `%` and `?` escaped, which the api would otherwise decode or refuse. Absolute POSIX paths
/// give four slashes (`sqlite:////home/…`).
#[must_use]
pub fn database_url(data_dir: &Path) -> String {
    let path = data_dir.join(DATABASE).to_string_lossy().into_owned();
    #[cfg(windows)]
    let path = path.replace('\\', "/");
    format!("sqlite:///{}", path.replace('%', "%25").replace('?', "%3F"))
}
