use super::*;
use std::path::{Path, PathBuf};

const RELEASE_ARGS: [&str; 6] = ["-I", "-X", "utf8", "-B", "-m", "vt_api"];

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

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|name| (*name).to_owned()).collect()
}

// --- bundled ---

#[cfg(not(windows))]
#[test]
fn the_bundled_python_on_linux_is_bin_python3() {
    let command = bundled(&resources(), &work_dir());

    assert_eq!(
        command.program,
        resources()
            .join("backend")
            .join("python")
            .join("bin")
            .join("python3")
    );
}

#[cfg(windows)]
#[test]
fn the_bundled_python_on_windows_is_python_exe() {
    let command = bundled(&resources(), &work_dir());

    assert_eq!(
        command.program,
        resources()
            .join("backend")
            .join("python")
            .join("python.exe")
    );
}

/// `-I`: the working folder is not put on `sys.path` (a `secrets.py` there would be imported
/// instead of the standard library's), and `PYTHON*` variables and the user's site-packages are
/// ignored. `-I` also ignores `PYTHONUTF8` and `PYTHONDONTWRITEBYTECODE`, hence `-X utf8` and
/// `-B`.
#[test]
fn the_bundled_api_runs_isolated_in_utf8_without_bytecode() {
    let command = bundled(&resources(), &work_dir());

    assert_eq!(command.args, RELEASE_ARGS);
}

#[test]
fn the_bundled_api_runs_in_the_work_folder() {
    let command = bundled(&resources(), &work_dir());

    assert_eq!(command.current_dir, work_dir());
}

// --- from_repository ---

#[test]
fn the_debug_api_is_uv_run_on_the_repository() {
    let repo = std::env::temp_dir().join("my projects").join("voice-tutor");

    let command = from_repository(&repo, &work_dir());

    assert_eq!(command.program, PathBuf::from("uv"));
    assert_eq!(
        command.args,
        names(&["run", "--project", &repo.to_string_lossy(), "vt-api"])
    );
}

/// Not the repository: its `.env` (with a developer's `VT_SECRET_KEY`) would be read by the
/// api, and the app's data folder would end up encrypted with that key.
#[test]
fn the_debug_api_runs_in_the_work_folder_not_the_repository() {
    let repo = std::env::temp_dir().join("my projects").join("voice-tutor");

    let command = from_repository(&repo, &work_dir());

    assert_eq!(command.current_dir, work_dir());
    assert_ne!(command.current_dir, repo);
}

#[test]
fn the_repository_path_is_one_argument_even_with_spaces() {
    let repo = Path::new("/home/josé pérez/my projects/voice-tutor");

    let command = from_repository(repo, &work_dir());

    assert_eq!(command.args.len(), 4);
    assert_eq!(command.args[2], repo.to_string_lossy());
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
/// every OS (pydantic-settings' default `case_sensitive=False` lower-cases the environment), so
/// an inherited `vt_log_level=DEBUG` reaches `Settings().log_level` on Linux. Checked with the
/// repo's api: `env -i … vt_log_level=DEBUG python -c "Settings().log_level"` → `DEBUG`.
#[test]
fn vt_variables_of_any_case_are_foreign_because_the_api_reads_them_all() {
    let inherited = names(&["vt_secret_key", "Vt_Llm_Model", "HOME"]);

    assert_eq!(
        foreign_variables(inherited),
        names(&["vt_secret_key", "Vt_Llm_Model"])
    );
}
