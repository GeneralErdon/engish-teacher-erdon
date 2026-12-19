//! `embedded_settings`: the api inside the phone app writes only under the app's data folder,
//! listens on a loopback port the system picks, and is guarded by this launch's token.

use std::path::Path;

use vt_api::secret::Secret;

use crate::embedded::settings::embedded_settings;

const KEY: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
const TOKEN: &str = "fake-token-0123";

fn under(path: &Path, data_dir: &Path, what: &str) {
    assert!(
        path.starts_with(data_dir),
        "{what} is under the data folder: {}",
        path.display()
    );
}

#[test]
fn the_settings_put_everything_under_the_data_dir() {
    let folder = tempfile::TempDir::new().expect("a temporary folder");
    let data_dir = folder.path().join("io.github.generalerdon.voicetutor");

    let settings = embedded_settings(
        &data_dir,
        Secret::new(KEY.to_owned()),
        Secret::new(TOKEN.to_owned()),
    );

    // Every path the api writes.
    assert_eq!(settings.notes_dir, data_dir.join("notes"));
    assert_eq!(
        settings.database_url,
        format!("sqlite:///{}", data_dir.join("voice-tutor.db").display())
    );
    assert!(
        settings.database_url.starts_with("sqlite:////"),
        "an absolute path, four slashes: {}",
        settings.database_url
    );
    assert_eq!(
        settings.log_dir.as_deref(),
        Some(data_dir.join("logs").as_path())
    );
    under(&settings.notes_dir, &data_dir, "notes_dir");
    // Unused while the key is given, but never a path outside the app's own folder (the
    // default is `/data/secret.key`).
    under(&settings.secret_key_file, &data_dir, "secret_key_file");

    // Loopback, a port the system picks, the app's web view only.
    assert_eq!(settings.host, "127.0.0.1");
    assert_eq!(settings.port, 0);
    assert_eq!(
        settings.cors_origins,
        ["http://tauri.localhost", "https://tauri.localhost"]
    );

    // The key and the token as given; never the OS keyring.
    assert_eq!(settings.secret_key, Some(Secret::new(KEY.to_owned())));
    assert_eq!(settings.api_token, Some(Secret::new(TOKEN.to_owned())));
    assert!(!settings.keyring);

    // No engines on the phone, and the UI is the app's own (not served by the api).
    assert_eq!(settings.local_engines_dir, None);
    assert_eq!(settings.speech_models_dir, None);
    assert_eq!(settings.ui_dir, None);
}

#[test]
fn a_data_dir_with_spaces_and_accents_stays_whole() {
    let folder = tempfile::TempDir::new().expect("a temporary folder");
    let data_dir = folder.path().join("José Pérez").join("files");

    let settings = embedded_settings(
        &data_dir,
        Secret::new(KEY.to_owned()),
        Secret::new(TOKEN.to_owned()),
    );

    assert_eq!(
        settings.database_url,
        format!("sqlite:///{}", data_dir.join("voice-tutor.db").display())
    );
    assert_eq!(settings.notes_dir, data_dir.join("notes"));
}
