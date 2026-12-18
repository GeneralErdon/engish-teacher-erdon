use super::*;
use std::path::{Path, PathBuf};

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

fn value<'a>(environment: &'a [(String, String)], name: &str) -> &'a str {
    match environment.iter().find(|(key, _)| key == name) {
        Some((_, value)) => value,
        None => panic!("{name} is not set"),
    }
}

/// The OS's own spelling of a path, as the api receives it.
fn shown(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// The folders of a learner whose data folder is `data`: logs and notes inside it.
fn paths_in(data: &Path) -> ApiPaths {
    ApiPaths {
        data_dir: data.to_path_buf(),
        log_dir: data.join("logs"),
        notes_dir: data.join("notes"),
        engines_dir: data.join("engines"),
    }
}

#[cfg(unix)]
#[test]
fn linux_folders_become_the_api_environment_in_order() {
    let paths = ApiPaths {
        data_dir: PathBuf::from("/home/learner/.local/share/io.github.generalerdon.voicetutor"),
        log_dir: PathBuf::from("/home/learner/.local/share/io.github.generalerdon.voicetutor/logs"),
        notes_dir: PathBuf::from("/home/learner/Documents/voice-tutor"),
        engines_dir: PathBuf::from("/usr/lib/voice-tutor/engines"),
    };

    assert_eq!(
        api_environment(&paths, 49152),
        pairs(&[
            ("VT_HOST", "127.0.0.1"),
            ("VT_PORT", "49152"),
            ("VT_LOCAL_ENGINES_DIR", "/usr/lib/voice-tutor/engines"),
            (
                "VT_LOG_DIR",
                "/home/learner/.local/share/io.github.generalerdon.voicetutor/logs"
            ),
            ("VT_NOTES_DIR", "/home/learner/Documents/voice-tutor"),
            (
                "VT_DATABASE_URL",
                "sqlite:////home/learner/.local/share/io.github.generalerdon.voicetutor/voice-tutor.db"
            ),
            (
                "VT_SECRET_KEY_FILE",
                "/home/learner/.local/share/io.github.generalerdon.voicetutor/secret.key"
            ),
            (
                "VT_SPEECH_MODELS_DIR",
                "/home/learner/.local/share/io.github.generalerdon.voicetutor/models"
            ),
            ("VT_KEYRING", "true"),
        ])
    );
}

#[cfg(unix)]
#[test]
fn a_linux_home_with_spaces_and_accents_is_passed_as_is() {
    let data = PathBuf::from("/home/josé pérez/.local/share/io.github.generalerdon.voicetutor");
    let environment = api_environment(&paths_in(&data), 8080);

    assert_eq!(
        value(&environment, "VT_DATABASE_URL"),
        "sqlite:////home/josé pérez/.local/share/io.github.generalerdon.voicetutor/voice-tutor.db"
    );
    assert_eq!(
        value(&environment, "VT_SECRET_KEY_FILE"),
        "/home/josé pérez/.local/share/io.github.generalerdon.voicetutor/secret.key"
    );
    assert_eq!(
        value(&environment, "VT_SPEECH_MODELS_DIR"),
        "/home/josé pérez/.local/share/io.github.generalerdon.voicetutor/models"
    );
}

/// The api reads the database URL with `sqlalchemy.engine.make_url`, which percent-decodes the
/// path (`%25` → `%`), and its setting (`^sqlite:///[^?]+$`) refuses a `?`. So a literal `%` or
/// `?` in the folder must reach it escaped, or it opens another file (or refuses to start).
/// Checked against `sqlalchemy` 2.1.4:
/// `make_url("sqlite:////home/50%25off/what%3F/data/voice-tutor.db").database` is
/// `/home/50%off/what?/data/voice-tutor.db`.
#[cfg(unix)]
#[test]
fn characters_the_api_would_decode_are_escaped_in_the_database_url() {
    let data = PathBuf::from("/home/50%off/what?/data");
    let environment = api_environment(&paths_in(&data), 8080);

    assert_eq!(
        value(&environment, "VT_DATABASE_URL"),
        "sqlite:////home/50%25off/what%3F/data/voice-tutor.db"
    );
    // Only the URL is escaped: the other variables are plain paths.
    assert_eq!(
        value(&environment, "VT_SECRET_KEY_FILE"),
        "/home/50%off/what?/data/secret.key"
    );
}

#[cfg(windows)]
#[test]
fn a_windows_profile_with_spaces_and_accents_becomes_the_api_environment_in_order() {
    let data =
        PathBuf::from(r"C:\Users\José Pérez\AppData\Roaming\io.github.generalerdon.voicetutor");
    let paths = ApiPaths {
        log_dir: data.join("logs"),
        notes_dir: PathBuf::from(r"C:\Users\José Pérez\Documents\voice-tutor"),
        engines_dir: PathBuf::from(r"C:\Program Files\voice-tutor\engines"),
        data_dir: data,
    };

    assert_eq!(
        api_environment(&paths, 49152),
        pairs(&[
            ("VT_HOST", "127.0.0.1"),
            ("VT_PORT", "49152"),
            (
                "VT_LOCAL_ENGINES_DIR",
                r"C:\Program Files\voice-tutor\engines"
            ),
            (
                "VT_LOG_DIR",
                r"C:\Users\José Pérez\AppData\Roaming\io.github.generalerdon.voicetutor\logs"
            ),
            ("VT_NOTES_DIR", r"C:\Users\José Pérez\Documents\voice-tutor"),
            (
                "VT_DATABASE_URL",
                "sqlite:///C:/Users/José Pérez/AppData/Roaming/io.github.generalerdon.voicetutor/voice-tutor.db"
            ),
            (
                "VT_SECRET_KEY_FILE",
                r"C:\Users\José Pérez\AppData\Roaming\io.github.generalerdon.voicetutor\secret.key"
            ),
            (
                "VT_SPEECH_MODELS_DIR",
                r"C:\Users\José Pérez\AppData\Roaming\io.github.generalerdon.voicetutor\models"
            ),
            ("VT_KEYRING", "true"),
        ])
    );
}

/// Runs on every OS: a real absolute folder of this machine (`C:\…` on Windows, `/tmp/…` on
/// Linux) with spaces and accents.
#[test]
fn the_database_url_of_a_real_folder_uses_forward_slashes_and_keeps_spaces_and_accents() {
    let data = std::env::temp_dir()
        .join("José Pérez")
        .join("io.github.generalerdon.voicetutor");
    let environment = api_environment(&paths_in(&data), 8080);
    let url = value(&environment, "VT_DATABASE_URL");

    assert!(url.starts_with("sqlite:///"), "{url}");
    assert!(
        url.ends_with("/José Pérez/io.github.generalerdon.voicetutor/voice-tutor.db"),
        "{url}"
    );
    assert!(!url.contains('\\'), "{url}");
    // An absolute path after the three slashes: `/…` on POSIX, a drive (`C:/…`) on Windows.
    let path = &url["sqlite:///".len()..];
    assert!(
        path.starts_with('/') || path.as_bytes().get(1) == Some(&b':'),
        "{url}"
    );
}

#[test]
fn every_folder_comes_from_the_paths_given() {
    let data = std::env::temp_dir().join("voice tutor data");
    let paths = ApiPaths {
        data_dir: data.clone(),
        log_dir: std::env::temp_dir().join("elsewhere").join("logs"),
        notes_dir: std::env::temp_dir()
            .join("Mis documentos")
            .join("voice-tutor"),
        engines_dir: std::env::temp_dir().join("resources").join("engines"),
    };
    let environment = api_environment(&paths, 1);

    assert_eq!(value(&environment, "VT_PORT"), "1");
    assert_eq!(value(&environment, "VT_LOG_DIR"), shown(&paths.log_dir));
    assert_eq!(value(&environment, "VT_NOTES_DIR"), shown(&paths.notes_dir));
    assert_eq!(
        value(&environment, "VT_LOCAL_ENGINES_DIR"),
        shown(&paths.engines_dir)
    );
    assert_eq!(
        value(&environment, "VT_SECRET_KEY_FILE"),
        shown(&data.join("secret.key"))
    );
    assert_eq!(
        value(&environment, "VT_SPEECH_MODELS_DIR"),
        shown(&data.join("models"))
    );
}

#[test]
fn only_vt_port_depends_on_the_port() {
    let paths = paths_in(&std::env::temp_dir().join("voice-tutor"));
    let low = api_environment(&paths, 1);
    let high = api_environment(&paths, 65535);

    assert_eq!(value(&high, "VT_PORT"), "65535");
    let differing: Vec<&str> = low
        .iter()
        .zip(&high)
        .filter(|(a, b)| a != b)
        .map(|(a, _)| a.0.as_str())
        .collect();
    assert_eq!(differing, ["VT_PORT"]);
}

/// The api is no longer Python: `PYTHONUTF8` and `PYTHONDONTWRITEBYTECODE` are gone, and the
/// other variables keep their order.
#[test]
fn the_api_environment_names_no_python_variable() {
    let environment = api_environment(&paths_in(&std::env::temp_dir().join("voice-tutor")), 8080);
    let names: Vec<&str> = environment.iter().map(|(name, _)| name.as_str()).collect();

    assert_eq!(
        names,
        [
            "VT_HOST",
            "VT_PORT",
            "VT_LOCAL_ENGINES_DIR",
            "VT_LOG_DIR",
            "VT_NOTES_DIR",
            "VT_DATABASE_URL",
            "VT_SECRET_KEY_FILE",
            "VT_SPEECH_MODELS_DIR",
            "VT_KEYRING",
        ]
    );
    assert!(
        !names
            .iter()
            .any(|name| name.to_ascii_uppercase().starts_with("PYTHON")),
        "{names:?}"
    );
}

// --- database_url ---

#[cfg(unix)]
#[test]
fn an_absolute_posix_folder_gives_four_slashes() {
    assert_eq!(
        database_url(Path::new(
            "/home/learner/.local/share/io.github.generalerdon.voicetutor"
        )),
        "sqlite:////home/learner/.local/share/io.github.generalerdon.voicetutor/voice-tutor.db"
    );
}

#[cfg(unix)]
#[test]
fn a_posix_folder_with_spaces_and_accents_is_not_encoded() {
    assert_eq!(
        database_url(Path::new("/home/josé pérez/.local/share/voice tutor")),
        "sqlite:////home/josé pérez/.local/share/voice tutor/voice-tutor.db"
    );
}

/// `%` first, then `?`: the other order would turn `?` into `%253F`.
#[cfg(unix)]
#[test]
fn percent_and_question_mark_are_escaped_once() {
    assert_eq!(
        database_url(Path::new("/home/50%off/what?/%3F")),
        "sqlite:////home/50%25off/what%3F/%253F/voice-tutor.db"
    );
}

/// On POSIX a backslash is an ordinary character of a folder name: it stays as it is.
#[cfg(unix)]
#[test]
fn a_backslash_in_a_posix_folder_name_is_kept() {
    assert_eq!(
        database_url(Path::new(r"/home/learner/odd\name")),
        r"sqlite:////home/learner/odd\name/voice-tutor.db"
    );
}

#[cfg(windows)]
#[test]
fn a_windows_folder_uses_forward_slashes_after_the_drive() {
    assert_eq!(
        database_url(Path::new(
            r"C:\Users\José Pérez\AppData\Roaming\io.github.generalerdon.voicetutor"
        )),
        "sqlite:///C:/Users/José Pérez/AppData/Roaming/io.github.generalerdon.voicetutor/voice-tutor.db"
    );
}

/// Windows user names may hold a `%` (`?` cannot appear in a Windows path).
#[cfg(windows)]
#[test]
fn a_percent_in_a_windows_folder_is_escaped() {
    assert_eq!(
        database_url(Path::new(r"C:\Users\50%off\AppData\Roaming\voice-tutor")),
        "sqlite:///C:/Users/50%25off/AppData/Roaming/voice-tutor/voice-tutor.db"
    );
}

#[test]
fn the_api_environment_uses_database_url() {
    for data in [
        std::env::temp_dir().join("José Pérez").join("voice tutor"),
        std::env::temp_dir().join("50%off"),
    ] {
        let environment = api_environment(&paths_in(&data), 8080);

        assert_eq!(value(&environment, "VT_DATABASE_URL"), database_url(&data));
    }
}

// --- api_paths ---

#[test]
fn notes_go_in_the_documents_folder() {
    let data = std::env::temp_dir()
        .join("José Pérez")
        .join("io.github.generalerdon.voicetutor");
    let documents = std::env::temp_dir().join("José Pérez").join("Documentos");
    let engines = std::env::temp_dir().join("Program Files").join("engines");

    let paths = api_paths(&data, Some(&documents), engines.clone());

    assert_eq!(paths.data_dir, data);
    assert_eq!(paths.log_dir, data.join("logs"));
    assert_eq!(paths.notes_dir, documents.join("voice-tutor"));
    assert_eq!(paths.engines_dir, engines);
}

#[test]
fn without_a_documents_folder_notes_go_in_the_data_folder() {
    let data = std::env::temp_dir().join("io.github.generalerdon.voicetutor");
    let engines = std::env::temp_dir().join("engines");

    let paths = api_paths(&data, None, engines.clone());

    assert_eq!(paths.data_dir, data);
    assert_eq!(paths.log_dir, data.join("logs"));
    assert_eq!(paths.notes_dir, data.join("notes"));
    assert_eq!(paths.engines_dir, engines);
}

#[cfg(unix)]
#[test]
fn linux_folders_from_api_paths_reach_the_api() {
    let paths = api_paths(
        Path::new("/home/josé/.local/share/io.github.generalerdon.voicetutor"),
        Some(Path::new("/home/josé/Documentos")),
        PathBuf::from("/usr/lib/voice-tutor/engines"),
    );
    let environment = api_environment(&paths, 8080);

    assert_eq!(
        value(&environment, "VT_LOG_DIR"),
        "/home/josé/.local/share/io.github.generalerdon.voicetutor/logs"
    );
    assert_eq!(
        value(&environment, "VT_NOTES_DIR"),
        "/home/josé/Documentos/voice-tutor"
    );
    assert_eq!(
        value(&environment, "VT_LOCAL_ENGINES_DIR"),
        "/usr/lib/voice-tutor/engines"
    );
}

/// Folder redirection can put `AppData` on a server: `\\server\share\…` must reach the api as
/// `//server/share/…` after the three slashes, which `make_url` reads back as that UNC path
/// (checked: `sqlite://///fileserver/profiles$/…` → `//fileserver/profiles$/…`).
#[cfg(windows)]
#[test]
fn a_redirected_appdata_on_a_server_keeps_its_two_leading_slashes() {
    assert_eq!(
        database_url(Path::new(
            r"\\fileserver\profiles$\José\AppData\Roaming\io.github.generalerdon.voicetutor"
        )),
        "sqlite://///fileserver/profiles$/José/AppData/Roaming/io.github.generalerdon.voicetutor/voice-tutor.db"
    );
}
