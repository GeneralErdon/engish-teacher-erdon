//! The settings of the api inside the phone app: everything under the app's data folder, a
//! loopback port the system picks, the app's web view as the only origin, and this launch's token.

use std::path::Path;

use vt_api::config::Settings;
use vt_api::secret::Secret;

use crate::backend::database_url;

/// The origins of the app's web view (Android serves the UI from `tauri.localhost`).
const ORIGINS: [&str; 2] = ["http://tauri.localhost", "https://tauri.localhost"];

/// The api's settings on the phone. `key` is the master key (standard base64), `token` the
/// per-launch token every request must carry. No engines and no speech models: the phone runs no
/// local model in this milestone.
#[must_use]
pub fn embedded_settings(data_dir: &Path, key: Secret, token: Secret) -> Settings {
    Settings {
        host: "127.0.0.1".to_owned(),
        port: 0,
        cors_origins: ORIGINS.map(str::to_owned).to_vec(),
        ui_dir: None,
        notes_dir: data_dir.join("notes"),
        database_url: database_url(data_dir),
        secret_key: Some(key),
        // Unused while the key is given; kept inside the app's folder all the same.
        secret_key_file: data_dir.join("secret.key"),
        keyring: false,
        log_dir: Some(data_dir.join("logs")),
        api_token: Some(token),
        local_engines_dir: None,
        speech_models_dir: None,
        ..Settings::defaults()
    }
}

#[cfg(test)]
#[path = "tests/settings.rs"]
mod tests;
