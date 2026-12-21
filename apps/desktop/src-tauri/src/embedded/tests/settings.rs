//! `embedded_settings`: the api inside the phone app writes only under the app's data folder,
//! listens on a loopback port the system picks, and is guarded by this launch's token.

use std::path::Path;

use vt_api::secret::Secret;

use crate::backend::database_url;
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

/// An absolute path in the URL, as the api reads it: `sqlite:////home/…` on POSIX, and
/// `sqlite:///C:/Users/…` with forward slashes on Windows.
fn assert_absolute_url(url: &str) {
    assert!(url.ends_with("/voice-tutor.db"), "{url}");
    #[cfg(unix)]
    assert!(url.starts_with("sqlite:////"), "four slashes: {url}");
    #[cfg(windows)]
    {
        let path = url
            .strip_prefix("sqlite:///")
            .unwrap_or_else(|| panic!("{url}"));
        assert!(
            path.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                && path.get(1..3) == Some(":/"),
            "a drive letter, then the path: {url}"
        );
        assert!(!url.contains('\\'), "forward slashes only: {url}");
    }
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
    assert_eq!(settings.database_url, database_url(&data_dir));
    assert_absolute_url(&settings.database_url);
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
fn a_data_dir_with_spaces_accents_and_percents_stays_whole() {
    let folder = tempfile::TempDir::new().expect("a temporary folder");
    let data_dir = folder.path().join("José Pérez 50%off").join("files");

    let settings = embedded_settings(
        &data_dir,
        Secret::new(KEY.to_owned()),
        Secret::new(TOKEN.to_owned()),
    );

    assert_eq!(settings.database_url, database_url(&data_dir));
    assert_absolute_url(&settings.database_url);
    assert!(
        settings
            .database_url
            .contains("José Pérez 50%25off/files/voice-tutor.db"),
        "spaces and accents kept, `%` escaped (the api decodes it): {}",
        settings.database_url
    );
    assert_eq!(settings.notes_dir, data_dir.join("notes"));
}
