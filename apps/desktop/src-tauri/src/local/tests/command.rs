use super::*;
use std::path::PathBuf;

fn resources() -> PathBuf {
    std::env::temp_dir()
        .join("José Pérez")
        .join("voice tutor")
        .join("resources")
}

fn work_dir() -> PathBuf {
    std::env::temp_dir()
        .join("José Pérez")
        .join("io.github.generalerdon.voicetutor")
}

fn repository() -> PathBuf {
    std::env::temp_dir()
        .join("José Pérez")
        .join("my projects")
        .join("voice-tutor")
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|name| (*name).to_owned()).collect()
}

// --- bundled ---

#[cfg(not(windows))]
#[test]
fn the_bundled_api_on_linux_is_backend_vt_api() {
    let command = bundled(&resources(), &work_dir());

    assert_eq!(command.program, resources().join("backend").join("vt-api"));
}

#[cfg(windows)]
#[test]
fn the_bundled_api_on_windows_is_backend_vt_api_exe() {
    let command = bundled(&resources(), &work_dir());

    assert_eq!(
        command.program,
        resources().join("backend").join("vt-api.exe")
    );
}

/// The api reads everything it needs from its `VT_*` variables: no interpreter flags, no
/// module to name.
#[test]
fn the_bundled_api_takes_no_arguments() {
    let command = bundled(&resources(), &work_dir());

    assert_eq!(command.args, Vec::<String>::new());
}

#[test]
fn the_bundled_api_runs_in_the_work_folder() {
    let command = bundled(&resources(), &work_dir());

    assert_eq!(command.current_dir, work_dir());
}

// --- from_repository ---

/// `cargo build -p vt-api` in the repository, when `just desktop-local` names no binary.
#[test]
fn the_debug_api_is_the_repositorys_debug_build() {
    let command = from_repository(&repository(), &work_dir(), None);

    let binary = if cfg!(windows) {
        "vt-api.exe"
    } else {
        "vt-api"
    };
    assert_eq!(
        command.program,
        repository().join("target").join("debug").join(binary)
    );
    assert_eq!(command.args, Vec::<String>::new());
}

/// `VT_DEV_API_BIN`, which `just desktop-local` takes from `cargo metadata`: a target folder
/// moved elsewhere (`CARGO_TARGET_DIR`) is followed, and the repository's own is not looked at.
#[test]
fn the_debug_api_is_the_configured_binary_when_given() {
    let configured = std::env::temp_dir()
        .join("José Pérez")
        .join("cargo target")
        .join("debug")
        .join("vt-api");

    let command = from_repository(&repository(), &work_dir(), Some(configured.clone()));

    assert_eq!(command.program, configured);
    assert_eq!(command.args, Vec::<String>::new());
}

/// Not the repository: its `.env` (with a developer's `VT_SECRET_KEY`) would be read by the
/// api, and the app's data folder would end up encrypted with that key.
#[test]
fn the_debug_api_runs_in_the_work_folder_not_the_repository() {
    let configured = repository().join("target").join("debug").join("vt-api");

    for given in [None, Some(configured)] {
        let command = from_repository(&repository(), &work_dir(), given);

        assert_eq!(command.current_dir, work_dir());
        assert_ne!(command.current_dir, repository());
    }
}

// --- foreign_variables ---

#[test]
fn inherited_vt_variables_are_foreign() {
    let inherited = names(&[
        "PATH",
        "HOME",
        "VT_SECRET_KEY",
        "LANG",
        "VT_LLM_BASE_URL",
        "VT_DATABASE_URL",
    ]);

    assert_eq!(
        foreign_variables(inherited),
        names(&["VT_SECRET_KEY", "VT_LLM_BASE_URL", "VT_DATABASE_URL"])
    );
}

#[test]
fn other_variables_are_kept() {
    let inherited = names(&[
        "PATH",
        "VTX",
        "MY_VT_SECRET",
        "PYTHONPATH",
        "LLAMA_CACHE",
        "V_T_",
        "",
    ]);

    assert_eq!(foreign_variables(inherited), Vec::<String>::new());
}

#[test]
fn nothing_inherited_means_nothing_to_remove() {
    assert_eq!(foreign_variables(Vec::new()), Vec::<String>::new());
}

/// Windows variable names ignore case, so `vt_secret_key` is the same variable as
/// `VT_SECRET_KEY` there.
#[cfg(windows)]
#[test]
fn on_windows_vt_variables_of_any_case_are_foreign() {
    let inherited = names(&["Path", "vt_secret_key", "Vt_Llm_Model", "VT_PORT"]);

    assert_eq!(
        foreign_variables(inherited),
        names(&["vt_secret_key", "Vt_Llm_Model", "VT_PORT"])
    );
}

/// Beyond the ruling (case-sensitive on Unix), on evidence: the api's settings ignore case on
/// every OS (`Settings::from_sources` in `services/api/src/config.rs` lower-cases every name and
/// reads `vt_<field>`, as pydantic-settings did), so an inherited `vt_log_level=DEBUG` reaches
/// the api's log level on Linux.
#[test]
fn vt_variables_of_any_case_are_foreign_because_the_api_reads_them_all() {
    let inherited = names(&["vt_secret_key", "Vt_Llm_Model", "HOME"]);

    assert_eq!(
        foreign_variables(inherited),
        names(&["vt_secret_key", "Vt_Llm_Model"])
    );
}
