//! Launching the engines (`vt_api::adapters::local_processes`): each engine is a direct child of
//! the api, writes to its own log file, gets a clean environment, and never outlives the api,
//! even when the api crashes. Plus the one thread that forks them all, and the health probe that
//! tells the supervisor an engine is up.
//!
//! The tests translate `tests/unit/test_local_processes.py` and keep its order: ports and logs,
//! the child process, the environment, lifetime, the health probe. Where Python started
//! `python -c ...`, they start `vt-fake-engine` (`tests/fake_engine/fake_engine.rs`) in one of
//! its modes; where Python ran `lifetime_child.py`, they run the fake as a stand-in api.
//!
//! What differs from Python, by the milestone's rulings:
//! - **`LaunchError`'s text** names the program (or the working folder) and carries the OS's
//!   reason; Python's `[Errno N]` format is not required.
//! - **`monkeypatch.setenv`** is `SubprocessLauncher::with_environment`: a Rust test cannot set
//!   its own process's environment.
//! - **`launcher.close()`** is dropping the engine's last handle, which kills it.
//! - **A cancelled probe** has no translation: dropping a future is all there is to it.
//! - **`_join_job` refused** (Windows) has none either: process-wrap starts the child suspended
//!   inside its job, so it never runs outside it.
//!
//! Every engine a test starts is killed when its handle drops, and the stand-in apis when
//! theirs do.

mod fake_engine;

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use process_wrap::tokio::CommandWrap;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::runtime::Handle;
use tokio::time::timeout;
use vt_api::adapters::http_client::without_redirects;
use vt_api::adapters::local_processes::{
    ENGINE_LOG_MAX_BYTES, HEALTH_TIMEOUT_S, HttpHealthProbe, Spawner, SubprocessLauncher, free_port,
};
use vt_api::ports::engines::{EngineProcess, HealthProbe, LaunchError, ProcessLauncher};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use fake_engine::{
    DIE_WITHIN, FAKE, MODE, StandIn, WAIT, eventually, fake, gone_within, gone_within_async, mode,
    place, program, running, runs_for,
};

/// The router's per-launch key.
const KEY: &str = "router-key-0123";
/// `ENGINE_LOG_MAX_BYTES`, written out (`engine_logs_rotate_past_five_megabytes` pins it).
const LOG_LIMIT: u64 = 5 * 1024 * 1024;

// ---------------------------------------------------------------- helpers

/// A launcher on the test's runtime, and the folders of a learner whose name has spaces and
/// accents: the engines' home, and a log folder that does not exist yet (`start` creates it).
struct Bench {
    launcher: Arc<SubprocessLauncher>,
    spawner: Arc<Spawner>,
    folder: TempDir,
}

impl Bench {
    fn new() -> Self {
        let folder = fake_engine::folder();
        let spawner = Spawner::new(Handle::current());
        let home = folder.path().join("José Pérez").join("engine home");
        let launcher = Arc::new(SubprocessLauncher::new(Arc::clone(&spawner), Some(home)));
        Self {
            launcher,
            spawner,
            folder,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    fn home(&self) -> PathBuf {
        self.folder.path().join("José Pérez").join("engine home")
    }

    fn logs(&self) -> PathBuf {
        self.folder.path().join("José Pérez").join("logs and more")
    }

    fn log(&self, name: &str) -> PathBuf {
        self.logs().join(name)
    }

    /// Starts the fake in `mode` with `arguments`.
    async fn start(
        &self,
        fake_mode: &str,
        arguments: &[&str],
        log_file: &Path,
    ) -> Arc<dyn EngineProcess> {
        started(
            self.launcher
                .start(&fake(arguments), log_file, &mode(fake_mode), None)
                .await,
        )
    }

    /// Starts the fake in `mode` with `arguments`, waits for it, and returns its exit status
    /// and its log.
    async fn run(&self, fake_mode: &str, arguments: &[&str], log_file: &Path) -> (i64, String) {
        let engine = self.start(fake_mode, arguments, log_file).await;
        (ended(&engine).await, text(log_file))
    }
}

fn started(result: Result<Arc<dyn EngineProcess>, LaunchError>) -> Arc<dyn EngineProcess> {
    match result {
        Ok(engine) => engine,
        Err(error) => panic!("the engine did not start: {error}"),
    }
}

fn refused(result: Result<Arc<dyn EngineProcess>, LaunchError>) -> String {
    match result {
        Ok(engine) => panic!("an engine started (pid {})", engine.pid()),
        Err(error) => error.to_string(),
    }
}

/// The engine's exit status, once it has exited.
async fn ended(engine: &Arc<dyn EngineProcess>) -> i64 {
    timeout(WAIT, engine.wait())
        .await
        .expect("the engine ends in time")
}

fn text(file: &Path) -> String {
    fs::read_to_string(file).unwrap_or_else(|error| panic!("{}: {error}", file.display()))
}

fn lines(log: &str) -> Vec<&str> {
    log.lines().collect()
}

/// A log of `size` bytes that starts with `first_line` (the rest a hole: nothing to write).
fn grown_log(log_file: &Path, first_line: &str, size: u64) {
    fs::create_dir_all(log_file.parent().expect("the log's folder")).expect("the log's folder");
    let mut log = File::create(log_file).expect("the log");
    writeln!(log, "{first_line}").expect("the log's first line");
    log.set_len(size).expect("the log's size");
}

fn first_line(log_file: &Path) -> String {
    let mut line = Vec::new();
    BufReader::new(File::open(log_file).expect("the log"))
        .read_until(b'\n', &mut line)
        .expect("the log's first line");
    String::from_utf8_lossy(&line).into_owned()
}

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .expect("the folder")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

fn same_folder(reported: &str, folder: &Path) -> bool {
    fs::canonicalize(reported).expect("the reported folder")
        == fs::canonicalize(folder).expect("the expected folder")
}

// ---------------------------------------------------------------- ports and logs

#[test]
fn free_port_is_bindable() {
    let port = free_port().expect("a free port");

    assert_ne!(port, 0);
    // Nothing holds it: an engine can take it.
    std::net::TcpListener::bind(("127.0.0.1", port)).expect("the port is free");
}

#[tokio::test]
async fn start_writes_output_to_the_log_file() {
    let bench = Bench::new();

    let (status, log) = bench
        .run(
            "output",
            &["hi\n", "trouble\n", "0"],
            &bench.log("router.log"),
        )
        .await;

    assert_eq!(status, 0);
    let mut written = lines(&log);
    written.sort_unstable();
    assert_eq!(written, ["hi", "trouble"], "stdout and stderr both");
}

/// A restarted engine keeps the log of the run that failed: the failure message points at that
/// file.
#[tokio::test]
async fn start_appends_to_the_log_file() {
    let bench = Bench::new();
    let log_file = bench.log("recognition.log");
    fs::create_dir_all(bench.logs()).expect("the logs' folder");
    fs::write(&log_file, "the run that crashed\n").expect("the earlier log");

    let (_, log) = bench
        .run("output", &["the next run\n", "", "0"], &log_file)
        .await;

    assert_eq!(lines(&log), ["the run that crashed", "the next run"]);
}

/// `router.log` and `recognition.log` must not grow without bound.
#[test]
fn engine_logs_rotate_past_five_megabytes() {
    assert_eq!(ENGINE_LOG_MAX_BYTES, LOG_LIMIT);
}

/// At the engine's start, the log is renamed `<name>.1`, whole, and the new run writes a fresh
/// one.
#[tokio::test]
async fn start_rotates_a_log_larger_than_the_limit() {
    let bench = Bench::new();
    let log_file = bench.log("router.log");
    grown_log(&log_file, "the runs before", LOG_LIMIT + 1);

    let (_, log) = bench
        .run("output", &["the next run\n", "", "0"], &log_file)
        .await;

    assert_eq!(lines(&log), ["the next run"]);
    let rotated = bench.log("router.log.1");
    assert_eq!(
        fs::metadata(&rotated).expect("the rotated log").len(),
        LOG_LIMIT + 1
    );
    assert_eq!(first_line(&rotated), "the runs before\n");
}

/// One old log is kept, no more: at most about twice the limit per engine.
#[tokio::test]
async fn rotation_replaces_an_older_rotated_log() {
    let bench = Bench::new();
    let log_file = bench.log("recognition.log");
    grown_log(&log_file, "the runs before", LOG_LIMIT + 1);
    fs::write(bench.log("recognition.log.1"), "the runs long before\n").expect("the older log");

    let (_, log) = bench
        .run("output", &["the next run\n", "", "0"], &log_file)
        .await;

    assert_eq!(lines(&log), ["the next run"]);
    assert_eq!(
        first_line(&bench.log("recognition.log.1")),
        "the runs before\n"
    );
    assert_eq!(
        names(&bench.logs()),
        ["recognition.log", "recognition.log.1"]
    );
}

/// Only a log larger than the limit rotates.
#[tokio::test]
async fn start_appends_to_a_log_of_the_limit() {
    let bench = Bench::new();
    let log_file = bench.log("router.log");
    grown_log(&log_file, "the runs before", LOG_LIMIT);

    bench
        .run("output", &["the next run\n", "", "0"], &log_file)
        .await;

    assert_eq!(first_line(&log_file), "the runs before\n");
    let log = fs::read(&log_file).expect("the log");
    assert!(
        String::from_utf8_lossy(&log)
            .trim_end()
            .ends_with("the next run")
    );
    assert!(log.len() as u64 > LOG_LIMIT);
    assert!(!bench.log("router.log.1").exists());
}

/// argv is a list, never a shell string. A binary in a folder with spaces and accents starts,
/// and each argument arrives as it was given.
#[tokio::test]
async fn start_keeps_each_argument_whole() {
    let bench = Bench::new();
    let binary = place(&bench.path("José Pérez").join("engines dir"), "echo args");
    let arguments = [
        r"C:\Users\José Pérez\models\a model.gguf",
        "two words",
        "a;b",
        "$HOME",
        "*",
        "&& echo no",
        "'single'",
        "\"double\"",
        "",
    ];
    let log_file = bench.log("router.log");

    let engine = started(
        bench
            .launcher
            .start(
                &program(&binary, &arguments),
                &log_file,
                &mode("args"),
                None,
            )
            .await,
    );

    assert_eq!(ended(&engine).await, 0, "{}", text(&log_file));
    let printed: Vec<String> = serde_json::from_str(&text(&log_file)).expect("the arguments");
    assert_eq!(printed, arguments);
}

/// The official `whisper-server.exe` reads its arguments in the ANSI code page, so it runs in
/// the models folder with a path relative to it. A working folder with spaces and accents: the
/// child runs there, and a relative path in its arguments opens the file in it.
#[tokio::test]
async fn start_runs_the_child_in_its_working_folder() {
    let bench = Bench::new();
    let models = bench.path("José Pérez").join("voice tutor").join("models");
    let relative: PathBuf = [
        "models--ggerganov--whisper.cpp",
        "snapshots",
        "5359861c",
        "ggml-small.bin",
    ]
    .iter()
    .collect();
    fs::create_dir_all(models.join(&relative).parent().expect("the snapshot"))
        .expect("the snapshot");
    fs::write(models.join(&relative), "the model").expect("the model");
    let log_file = bench.log("recognition.log");

    let engine = started(
        bench
            .launcher
            .start(
                &fake(&[&relative.to_string_lossy()]),
                &log_file,
                &mode("where"),
                Some(&models),
            )
            .await,
    );

    assert_eq!(ended(&engine).await, 0, "{}", text(&log_file));
    let (here, read): (String, String) =
        serde_json::from_str(&text(&log_file)).expect("where it ran");
    assert!(same_folder(&here, &models), "{here}");
    assert_eq!(read, "the model");
}

/// The router: its paths are absolute, and it runs where the api runs.
#[tokio::test]
async fn start_without_a_working_folder_keeps_the_apis() {
    let bench = Bench::new();
    let here = bench.path("here.txt");
    fs::write(&here, "found").expect("the file");
    let log_file = bench.log("router.log");

    let (status, log) = bench
        .run("where", &[&here.to_string_lossy()], &log_file)
        .await;

    assert_eq!(status, 0, "{log}");
    let (reported, _): (String, String) = serde_json::from_str(&log).expect("where it ran");
    assert!(same_folder(
        &reported,
        &std::env::current_dir().expect("the test's folder")
    ));
}

/// As a binary that cannot start: the supervisor counts a failure, with its message. The
/// message names the folder, not the program.
#[tokio::test]
async fn start_in_a_missing_working_folder_fails() {
    let bench = Bench::new();
    let gone = bench.path("gone");

    let error = refused(
        bench
            .launcher
            .start(
                &fake(&[]),
                &bench.log("recognition.log"),
                &mode("sleep"),
                Some(&gone),
            )
            .await,
    );

    assert!(error.contains(&*gone.to_string_lossy()), "{error}");
    #[cfg(target_os = "linux")]
    assert!(error.contains("No such file or directory"), "{error}");
}

fn missing(folder: &Path) -> PathBuf {
    folder.join(format!("llama-server{}", std::env::consts::EXE_SUFFIX))
}

/// The supervisor turns this error into a failure that names the binary and the log file.
async fn assert_cannot_start(binary: &Path, bench: &Bench) -> String {
    let error = refused(
        bench
            .launcher
            .start(
                &program(binary, &["--port", "1"]),
                &bench.log("router.log"),
                &[],
                None,
            )
            .await,
    );
    let name = binary.to_string_lossy();
    assert!(error.contains(&*name), "{error}");
    assert!(
        error.len() > name.len() + 5,
        "the OS's reason is missing: {error}"
    );
    error
}

#[tokio::test]
async fn start_fails_when_the_binary_is_missing() {
    let bench = Bench::new();
    let folder = bench.path("José Pérez").join("engines");
    fs::create_dir_all(&folder).expect("the engines' folder");

    let error = assert_cannot_start(&missing(&folder), &bench).await;

    if cfg!(target_os = "linux") {
        assert!(error.contains("No such file or directory"), "{error}");
    }
}

/// Quarantined by an antivirus, or half downloaded: a file with the exec bit that is no program.
///
/// Python's `execve` refused it (`Exec format error`), and so does Windows. On Unix, Rust's
/// `Command` calls `execvp`, which hands such a file to `/bin/sh` instead: a launcher built on
/// it starts a shell that fails at once. Either way the supervisor must count a failure: the
/// start is refused, or what started ends at once with a status that is not 0.
#[tokio::test]
async fn start_fails_when_the_binary_is_not_a_program() {
    let bench = Bench::new();
    let folder = bench.path("José Pérez").join("engines");
    fs::create_dir_all(&folder).expect("the engines' folder");
    let binary = missing(&folder);
    fs::write(
        &binary,
        "quarantined by an antivirus, or half downloaded\n".repeat(8),
    )
    .expect("the file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).expect("the exec bit");
    }

    let result = bench
        .launcher
        .start(
            &program(&binary, &["--port", "1"]),
            &bench.log("router.log"),
            &[],
            None,
        )
        .await;

    match result {
        Err(error) => {
            let error = error.to_string();
            assert!(error.contains(&*binary.to_string_lossy()), "{error}");
        }
        Ok(shell) => {
            let status = ended(&shell).await;
            assert!(
                cfg!(unix) && status != 0,
                "what started is no engine, and Windows starts no such file (status {status})"
            );
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn start_fails_when_the_binary_has_no_exec_bit() {
    use std::os::unix::fs::PermissionsExt as _;

    let bench = Bench::new();
    let folder = bench.path("José Pérez").join("engines");
    fs::create_dir_all(&folder).expect("the engines' folder");
    // A file of its own: the placed fake is a hard link, whose mode is the fake's.
    let binary = missing(&folder);
    fs::write(&binary, "#!/bin/sh\necho never\n").expect("the file");
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o644)).expect("no exec bit");

    let error = assert_cannot_start(&binary, &bench).await;

    if cfg!(target_os = "linux") {
        assert!(error.contains("Permission denied"), "{error}");
    }
}

/// A start that failed costs the launcher nothing: the next one works.
#[tokio::test]
async fn start_works_after_a_start_that_failed() {
    let bench = Bench::new();
    refused(
        bench
            .launcher
            .start(
                &program(&bench.path("no such engine"), &[]),
                &bench.log("router.log"),
                &[],
                None,
            )
            .await,
    );

    let (status, log) = bench
        .run("output", &["up\n", "", "0"], &bench.log("router.log"))
        .await;

    assert_eq!((status, log.as_str()), (0, "up\n"));
}

// ---------------------------------------------------------------- the child process

/// No shell or wrapper in between: `pid` is the engine's, and the engine is the api's own
/// child, so stopping it stops the engine.
#[tokio::test]
async fn the_child_is_the_engine_itself() {
    let bench = Bench::new();
    let log_file = bench.log("router.log");

    let engine = bench.start("pids", &[], &log_file).await;
    ended(&engine).await;

    let log = text(&log_file);
    let mut printed = log.split_whitespace();
    assert_eq!(printed.next(), Some(engine.pid().to_string().as_str()));
    if cfg!(unix) {
        assert_eq!(
            printed.next(),
            Some(std::process::id().to_string().as_str())
        );
    }
}

#[tokio::test]
async fn the_exit_code_is_the_status() {
    let bench = Bench::new();

    let (status, _) = bench
        .run("output", &["", "", "3"], &bench.log("router.log"))
        .await;

    assert_eq!(status, 3);
}

/// Python's `returncode` on Windows: the exit code as an unsigned `DWORD`, never negative.
#[cfg(windows)]
#[tokio::test]
async fn a_crash_code_is_an_unsigned_status_on_windows() {
    let bench = Bench::new();

    // 0xC0000005, an access violation.
    let (status, _) = bench
        .run("output", &["", "", "-1073741819"], &bench.log("router.log"))
        .await;

    assert_eq!(status, 3_221_225_477);
}

/// The status of an engine that `stop` ended: minus the signal on Unix, as Python's
/// `returncode`.
async fn assert_stops(stop: fn(&dyn EngineProcess), signal: i64) {
    let bench = Bench::new();
    let engine = bench.start("sleep", &[], &bench.log("router.log")).await;
    assert!(engine.pid() > 0);
    assert!(running(engine.pid()));

    stop(&*engine);
    let status = ended(&engine).await;

    if cfg!(unix) {
        assert_eq!(status, -signal);
    } else {
        assert_ne!(status, 0);
    }
    assert_eq!(engine.wait().await, status, "asked again: the same answer");
    assert!(!running(engine.pid()));
}

#[tokio::test]
async fn terminate_ends_the_child() {
    assert_stops(|engine| engine.terminate(), 15).await;
}

#[tokio::test]
async fn kill_ends_the_child() {
    assert_stops(|engine| engine.kill(), 9).await;
}

/// An engine can crash just before the supervisor stops it (its close terminates all, then
/// kills the rest): that must not fail the api's shutdown, nor reach another process.
#[tokio::test]
async fn stopping_a_child_that_has_ended_is_harmless() {
    let bench = Bench::new();
    let engine = bench
        .start("output", &["", "", "0"], &bench.log("router.log"))
        .await;
    assert_eq!(ended(&engine).await, 0);

    engine.terminate();
    engine.kill();
    engine.terminate();

    assert_eq!(engine.wait().await, 0);
}

/// The supervisor's watcher and its close both wait for the same engine.
#[tokio::test]
async fn any_number_of_callers_may_wait() {
    let bench = Bench::new();
    let engine = bench.start("sleep", &[], &bench.log("router.log")).await;
    let waiters: Vec<_> = (0..3)
        .map(|_| {
            let engine = Arc::clone(&engine);
            tokio::spawn(async move { engine.wait().await })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(50)).await;

    engine.kill();

    for waiter in waiters {
        let status = timeout(WAIT, waiter)
            .await
            .expect("each waiter is answered")
            .expect("a waiter");
        assert_eq!(status, ended(&engine).await);
    }
}

/// The supervisor races `wait` against its own events: a wait given up changes nothing.
#[tokio::test]
async fn a_wait_given_up_leaves_the_engine_running() {
    let bench = Bench::new();
    let engine = bench.start("sleep", &[], &bench.log("router.log")).await;

    let given_up = timeout(Duration::from_millis(100), engine.wait()).await;

    assert!(given_up.is_err(), "a sleeping engine has no status yet");
    assert!(running(engine.pid()));
    engine.kill();
    let status = ended(&engine).await;
    assert_ne!(status, 0);
}

/// An engine never shares the api's stdin: it would take the lifeline's bytes, or hang on them.
/// The stand-in api's stdin is a pipe the test holds open, with something waiting in it, as the
/// desktop app's lifeline.
#[test]
fn children_read_nothing_from_stdin() {
    let folder = fake_engine::folder();
    let log_file = folder.path().join("logs").join("router.log");
    let arguments = [
        log_file.clone().into_os_string(),
        OsString::from(json!([FAKE]).to_string()),
        OsString::from(json!({ MODE: "stdin" }).to_string()),
    ];
    let mut api = StandIn::start("api", &arguments, &[]);
    api.write(b"the desktop app's line\n");
    api.engine_pid();

    let read = eventually(WAIT, || {
        fs::read_to_string(&log_file).is_ok_and(|log| log.contains("bytes"))
    });

    assert!(read, "the engine waits on the api's stdin");
    assert_eq!(text(&log_file).trim(), "stdin: 0 bytes");
}

// ---------------------------------------------------------------- the environment

/// The test's own environment with `variables` set in it: what the api was started with.
fn the_apis_environment(variables: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
    let mut environment: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(name, _)| variables.iter().all(|(set, _)| name != set))
        .collect();
    environment.extend(
        variables
            .iter()
            .map(|(name, value)| (OsString::from(name), OsString::from(value))),
    );
    environment
}

fn environment_of(log: &str) -> serde_json::Map<String, Value> {
    serde_json::from_str(log).unwrap_or_else(|error| panic!("the environment ({error}): {log}"))
}

/// The variables llama.cpp would read, whatever their case.
fn llama_names(environment: &serde_json::Map<String, Value>) -> Vec<&str> {
    let mut names: Vec<&str> = environment
        .keys()
        .map(String::as_str)
        .filter(|name| name.to_uppercase().starts_with("LLAMA_"))
        .collect();
    names.sort_unstable();
    names
}

fn given(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

/// The router's key goes in the environment, so that its children inherit it. Nothing else of
/// llama.cpp's reaches the engines from the api's environment (`LLAMA_*` variables set
/// llama-server's options), nor from the learner's own llama.cpp config file and model cache:
/// those point into the engines' home.
#[tokio::test]
async fn start_passes_a_clean_environment() {
    let bench = Bench::new();
    let launcher = SubprocessLauncher::with_environment(
        Arc::clone(&bench.spawner),
        Some(bench.home()),
        the_apis_environment(&[
            ("LLAMA_API_KEY", "a key the api was started with"),
            ("LLAMA_ARG_MODEL", "/elsewhere/model.gguf"),
            ("LLAMA_ARG_PORT", "8080"),
            ("LLAMA_CACHE", "/home/someone/.cache/llama.cpp"),
            ("XDG_CONFIG_HOME", "/home/someone/.config"),
            ("APPDATA", r"C:\Users\someone\AppData\Roaming"),
            ("VOICE_TUTOR_TEST_INHERITED", "kept"),
        ]),
    );
    let mut env = given(&[
        ("LLAMA_API_KEY", "per-launch key"),
        ("VOICE_TUTOR_TEST_GIVEN", "given"),
    ]);
    env.extend(mode("env"));
    let log_file = bench.log("router.log");

    let engine = started(launcher.start(&fake(&[]), &log_file, &env, None).await);
    ended(&engine).await;

    let environment = environment_of(&text(&log_file));
    assert_eq!(environment["LLAMA_API_KEY"], "per-launch key");
    assert_eq!(llama_names(&environment), ["LLAMA_API_KEY", "LLAMA_CACHE"]);
    let cache = bench.home().join("llama-cache");
    let config = bench.home().join("config");
    assert_eq!(environment["LLAMA_CACHE"], *cache.to_string_lossy());
    assert_eq!(environment["XDG_CONFIG_HOME"], *config.to_string_lossy());
    if cfg!(windows) {
        // llama.cpp's config.ini there.
        assert_eq!(environment["APPDATA"], *config.to_string_lossy());
    } else {
        assert_eq!(environment["APPDATA"], r"C:\Users\someone\AppData\Roaming");
    }
    assert!(cache.is_dir() && config.is_dir(), "both folders are made");
    assert_eq!(environment["VOICE_TUTOR_TEST_GIVEN"], "given");
    assert_eq!(
        environment["VOICE_TUTOR_TEST_INHERITED"], "kept",
        "the rest is the api's own"
    );
    if let Ok(path) = std::env::var("PATH") {
        assert_eq!(*os_variable(&environment, "PATH"), path);
    }
}

/// A variable the OS names, as the engine logged it. On Windows a name's letter case is the
/// OS's (`Path`, not `PATH`) and is not part of it: any case matches, but only one may.
fn os_variable<'a>(environment: &'a serde_json::Map<String, Value>, name: &str) -> &'a Value {
    if !cfg!(windows) {
        return &environment[name];
    }
    let found: Vec<&Value> = environment
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value)
        .collect();
    match found.as_slice() {
        [value] => value,
        _ => panic!("{name} once in the engine's environment, in any case: {found:?}"),
    }
}

/// In place of Python's `monkeypatch.setenv("LLAMA_...")`: whatever the case of its name, with
/// or without a value, no variable of llama.cpp's is inherited. Without a home, none is set
/// either, and the api's own config folder is left as it is.
#[tokio::test]
async fn llama_variables_never_reach_an_engine() {
    let bench = Bench::new();
    let launcher = SubprocessLauncher::with_environment(
        Arc::clone(&bench.spawner),
        None,
        the_apis_environment(&[
            ("LLAMA_API_KEY", "a key the api was started with"),
            ("LLAMA_CACHE", "/home/someone/.cache/llama.cpp"),
            ("LLAMA_ARG_N_GPU_LAYERS", "0"),
            ("LLAMA_", ""),
            ("llama_arg_threads", "1"),
            ("Llama_Arg_Ctx_Size", "512"),
            ("LLAMAS_ARE_ANIMALS", "true"),
            ("NOT_LLAMA_ARG_PORT", "8080"),
            ("XDG_CONFIG_HOME", "/home/someone/.config"),
        ]),
    );
    let log_file = bench.log("whisper.log");

    let engine = started(
        launcher
            .start(&fake(&[]), &log_file, &mode("env"), None)
            .await,
    );
    ended(&engine).await;

    let environment = environment_of(&text(&log_file));
    assert_eq!(llama_names(&environment), [] as [&str; 0]);
    assert_eq!(environment["LLAMAS_ARE_ANIMALS"], "true");
    assert_eq!(environment["NOT_LLAMA_ARG_PORT"], "8080");
    assert_eq!(environment["XDG_CONFIG_HOME"], "/home/someone/.config");
}

/// `SubprocessLauncher::new` reads the api's real environment: the test's own, here.
#[tokio::test]
async fn the_apis_own_environment_reaches_an_engine() {
    let bench = Bench::new();
    let log_file = bench.log("router.log");

    let (_, log) = bench.run("env", &[], &log_file).await;

    let environment = environment_of(&log);
    let inherited: Vec<String> = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(name, _)| {
            !name.to_uppercase().starts_with("LLAMA_")
                && !["XDG_CONFIG_HOME", "APPDATA", MODE].contains(&name.as_str())
        })
        .filter(|(name, value)| environment.get(name).and_then(Value::as_str) != Some(value))
        .map(|(name, _)| name)
        .collect();
    assert_eq!(
        inherited,
        [] as [&str; 0],
        "variables of the api's that the engine did not get as they are"
    );
    assert_eq!(llama_names(&environment), ["LLAMA_CACHE"]);
}

/// What a start is given comes last: it wins over the api's own and over the home's.
#[tokio::test]
async fn the_given_environment_comes_last() {
    let bench = Bench::new();
    let launcher = SubprocessLauncher::with_environment(
        Arc::clone(&bench.spawner),
        Some(bench.home()),
        the_apis_environment(&[("VOICE_TUTOR_TEST_INHERITED", "the api's")]),
    );
    let mut env = given(&[
        ("VOICE_TUTOR_TEST_INHERITED", "the start's"),
        ("LLAMA_CACHE", "/given/cache"),
    ]);
    env.extend(mode("env"));
    let log_file = bench.log("router.log");

    let engine = started(launcher.start(&fake(&[]), &log_file, &env, None).await);
    ended(&engine).await;

    let environment = environment_of(&text(&log_file));
    assert_eq!(environment["VOICE_TUTOR_TEST_INHERITED"], "the start's");
    assert_eq!(environment["LLAMA_CACHE"], "/given/cache");
}

/// A variable that is not UTF-8 is the api's too: it neither stops the start nor hides the
/// others, and a `LLAMA_*` one is still left out.
#[cfg(unix)]
#[tokio::test]
async fn a_variable_that_is_not_utf8_does_not_stop_the_start() {
    use std::os::unix::ffi::OsStringExt as _;

    let bench = Bench::new();
    let mut environment = the_apis_environment(&[("VOICE_TUTOR_TEST_INHERITED", "kept")]);
    environment.push((
        OsString::from("VOICE_TUTOR_TEST_BYTES"),
        OsString::from_vec(b"caf\xe9".to_vec()),
    ));
    environment.push((
        OsString::from_vec(b"LLAMA_ARG_\xff".to_vec()),
        OsString::from("1"),
    ));
    let launcher =
        SubprocessLauncher::with_environment(Arc::clone(&bench.spawner), None, environment);
    let log_file = bench.log("router.log");

    let engine = started(
        launcher
            .start(&fake(&[]), &log_file, &mode("env"), None)
            .await,
    );
    ended(&engine).await;

    let environment = environment_of(&text(&log_file));
    assert_eq!(environment["VOICE_TUTOR_TEST_INHERITED"], "kept");
    assert_eq!(environment["VOICE_TUTOR_TEST_BYTES"], "caf\u{fffd}");
    assert_eq!(llama_names(&environment), [] as [&str; 0]);
}

// ---------------------------------------------------------------- the spawner

fn quiet(command: &mut tokio::process::Command) {
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
}

#[tokio::test]
async fn the_spawner_starts_a_command() {
    let spawner = Spawner::new(Handle::current());
    let command = CommandWrap::with_new(FAKE, |command| {
        quiet(command.env(MODE, "output").args(["", "", "7"]));
    });

    let mut child = spawner.spawn(command).await.expect("the child");

    assert!(child.id().is_some_and(|pid| pid > 0));
    let status = timeout(WAIT, child.wait())
        .await
        .expect("the child ends in time")
        .expect("its status");
    assert_eq!(status.code(), Some(7));
}

#[tokio::test]
async fn the_spawner_gives_the_start_error() {
    let folder = fake_engine::folder();
    let spawner = Spawner::new(Handle::current());
    let command = CommandWrap::with_new(folder.path().join("no such program"), quiet);

    let error = spawner.spawn(command).await.expect_err("nothing to start");

    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
}

/// Every start goes through the one thread, from whichever task asks: none is lost, none waits
/// for another's child to end.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_spawner_serves_many_tasks_at_once() {
    let spawner = Spawner::new(Handle::current());
    let sleeper = spawner
        .spawn(CommandWrap::with_new(FAKE, |command| {
            quiet(command.env(MODE, "sleep").kill_on_drop(true));
        }))
        .await
        .expect("a sleeping child");
    let tasks: Vec<_> = (0..16)
        .map(|code| {
            let spawner = Arc::clone(&spawner);
            tokio::spawn(async move {
                let command = CommandWrap::with_new(FAKE, |command| {
                    quiet(
                        command
                            .env(MODE, "output")
                            .args(["", "", &code.to_string()]),
                    );
                });
                let mut child = spawner.spawn(command).await.expect("a child");
                child.wait().await.expect("its status").code()
            })
        })
        .collect();

    for (code, task) in (0..16).zip(tasks) {
        let status = timeout(WAIT, task)
            .await
            .expect("each start is served")
            .expect("a task");
        assert_eq!(status, Some(code));
    }
    drop(sleeper);
}

/// The thread ends when the last `Spawner` is dropped, and not before: a child with the death
/// signal lives while a clone of the `Arc` does, then gets the signal.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_spawners_thread_ends_when_it_is_dropped() {
    use std::os::unix::process::ExitStatusExt as _;

    let spawner = Spawner::new(Handle::current());
    let kept = Arc::clone(&spawner);
    let mut command = CommandWrap::with_new(FAKE, |command| {
        quiet(command.env(MODE, "sleep").kill_on_drop(true));
    });
    command.wrap(vt_os::DieWithParent::default());
    let mut child = spawner.spawn(command).await.expect("the child");
    let pid = child.id().expect("its pid");

    drop(spawner);
    assert!(
        runs_for(pid, Duration::from_millis(300)).await,
        "the thread ended while a Spawner was held"
    );
    drop(kept);

    let status = timeout(DIE_WITHIN, child.wait())
        .await
        .expect("the thread ends, and its child with it")
        .expect("its status");
    assert_eq!(status.signal(), Some(9));
}

// ---------------------------------------------------------------- lifetime

/// The api dies without stopping its engine: the engine goes with it. The death signal on
/// Linux, the kill-on-close job on Windows.
fn assert_dies_with_its_api(end: fn(&mut StandIn)) {
    let folder = fake_engine::folder();
    let log_file = folder
        .path()
        .join("José Pérez")
        .join("logs")
        .join("router.log");
    let mut api = StandIn::start("api", &[log_file.into_os_string()], &[]);
    let engine = api.engine_pid();
    assert!(running(engine), "the engine runs while the api does");
    assert_eq!(fake_engine::parent_of(engine), Some(api.pid()));

    end(&mut api);
    assert!(api.ended(WAIT).is_some(), "the stand-in api ends");

    let gone = gone_within(engine, DIE_WITHIN);
    if !gone {
        fake_engine::stop(engine);
    }
    assert!(gone, "the engine outlived the api");
}

/// Killed outright, as by a crash or the task manager.
#[cfg(any(target_os = "linux", windows))]
#[test]
fn an_engine_dies_with_a_killed_api() {
    assert_dies_with_its_api(StandIn::kill);
}

/// The api exits (`std::process::exit`) without stopping anything.
#[cfg(any(target_os = "linux", windows))]
#[test]
fn an_engine_dies_with_an_api_that_exits() {
    assert_dies_with_its_api(StandIn::close_stdin);
}

/// The mechanism behind `an_engine_dies_with_a_killed_api` on Linux.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn children_get_sigkill_when_the_api_dies() {
    let bench = Bench::new();

    let (status, log) = bench.run("deathsig", &[], &bench.log("router.log")).await;

    assert_eq!((status, log.trim()), (0, "9"));
}

/// The api can die between the fork and the child's `prctl`: the death signal would then never
/// come, and the engine would run on as an orphan. The child checks that its parent is still
/// the api, and ends itself if not. The race cannot be provoked from outside, so the wrapper is
/// given a parent that has already gone.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_child_whose_api_died_before_its_death_signal_was_set_ends() {
    use std::os::unix::process::ExitStatusExt as _;

    let folder = fake_engine::folder();
    let ran = folder.path().join("ran");
    let mut earlier = std::process::Command::new(FAKE)
        .env(MODE, "output")
        .spawn()
        .expect("a process that ends");
    let gone = earlier.id();
    earlier.wait().expect("it ended");
    let spawner = Spawner::new(Handle::current());
    let mut command = CommandWrap::with_new(FAKE, |command| {
        quiet(command.env(MODE, "touch").arg(&ran).kill_on_drop(true));
    });
    command.wrap(vt_os::DieWithParent::for_parent(gone));

    let mut child = spawner.spawn(command).await.expect("the fork");
    let status = timeout(WAIT, child.wait())
        .await
        .expect("the child ends")
        .expect("its status");

    assert_eq!(status.signal(), Some(9));
    assert!(!ran.exists(), "it never ran the engine");
}

/// The same wrapper with the real parent lets the engine run.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_child_whose_api_lives_runs() {
    let folder = fake_engine::folder();
    let ran = folder.path().join("ran");
    let spawner = Spawner::new(Handle::current());
    let mut command = CommandWrap::with_new(FAKE, |command| {
        quiet(command.env(MODE, "touch").arg(&ran).kill_on_drop(true));
    });
    command.wrap(vt_os::DieWithParent::for_parent(std::process::id()));

    let mut child = spawner.spawn(command).await.expect("the child");
    let status = timeout(WAIT, child.wait())
        .await
        .expect("the child ends")
        .expect("its status");

    assert_eq!(status.code(), Some(0));
    assert!(ran.exists());
}

/// On Linux the desktop app stops everything through the api's process group: an engine in a
/// session or group of its own would escape it.
#[cfg(unix)]
#[tokio::test]
async fn children_stay_in_the_apis_process_group() {
    let bench = Bench::new();

    let (_, log) = bench.run("group", &[], &bench.log("router.log")).await;

    let group = nix::unistd::getpgid(None).expect("the test's group");
    let session = nix::unistd::getsid(None).expect("the test's session");
    assert_eq!(log.trim(), format!("{group} {session}"));
}

/// Python's `launcher.close()`: an engine nobody holds any more is killed.
#[tokio::test]
async fn dropping_the_handle_kills_the_engine() {
    let bench = Bench::new();
    let engine = bench.start("sleep", &[], &bench.log("router.log")).await;
    let pid = engine.pid();
    assert!(running(pid));

    drop(engine);

    assert!(gone_within_async(pid, DIE_WITHIN).await);
}

/// Only the last handle's drop kills it.
#[tokio::test]
async fn the_engine_runs_while_a_handle_is_held() {
    let bench = Bench::new();
    let engine = bench.start("sleep", &[], &bench.log("router.log")).await;
    let pid = engine.pid();
    let kept = Arc::clone(&engine);

    drop(engine);

    assert!(runs_for(pid, Duration::from_millis(300)).await);
    drop(kept);
    assert!(gone_within_async(pid, DIE_WITHIN).await);
}

/// Review Focus 1. On Linux the death signal fires when the *thread* that forked the child
/// ends. Started from inside `spawn_blocking`, on a runtime that retires its blocking threads
/// after 100 ms idle, the engine still runs a second later: the launcher's one long-lived
/// thread forked it.
#[test]
fn an_engine_outlives_the_thread_that_started_it() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_keep_alive(Duration::from_millis(100))
        .enable_all()
        .build()
        .expect("a runtime");

    runtime.block_on(async {
        let bench = Bench::new();
        let launcher = Arc::clone(&bench.launcher);
        let log_file = bench.log("router.log");
        let engine = tokio::task::spawn_blocking(move || {
            Handle::current().block_on(async {
                launcher
                    .start(&fake(&[]), &log_file, &mode("sleep"), None)
                    .await
            })
        })
        .await
        .expect("the blocking task");
        let engine = started(engine);

        assert!(
            runs_for(engine.pid(), Duration::from_secs(1)).await,
            "the engine ended with the thread that started it"
        );
        engine.kill();
        assert_ne!(ended(&engine).await, 0);
    });
}

/// The same with a thread that is known to have ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_engine_outlives_a_plain_thread_that_started_it() {
    let bench = Bench::new();
    let launcher = Arc::clone(&bench.launcher);
    let log_file = bench.log("router.log");
    let handle = Handle::current();
    let thread = std::thread::spawn(move || {
        handle.block_on(async {
            launcher
                .start(&fake(&[]), &log_file, &mode("sleep"), None)
                .await
        })
    });

    let engine = tokio::task::spawn_blocking(move || thread.join())
        .await
        .expect("the join")
        .expect("the starting thread");
    let engine = started(engine);

    assert!(
        runs_for(engine.pid(), Duration::from_millis(500)).await,
        "the engine ended with the thread that started it"
    );
}

/// Review Focus 2. A router that exits while a model instance it started lives on in its job:
/// its exit is seen at once, not when the instance ends. The instance goes when the handle is
/// dropped, not before: seeing the router's exit must not close its job (whose close kills what
/// is left in it). It is watched for a while, as a kill on the job's close takes a moment to
/// show.
#[cfg(windows)]
#[tokio::test]
async fn a_router_whose_children_live_on_is_seen_to_exit() {
    let bench = Bench::new();
    let pid_file = bench.path("instance.pid");

    let router = bench
        .start(
            "child",
            &[&pid_file.to_string_lossy(), "7"],
            &bench.log("router.log"),
        )
        .await;
    let status = timeout(WAIT, router.wait())
        .await
        .expect("the router's exit is seen while its child lives");

    assert_eq!(status, 7);
    let instance: u32 = text(&pid_file).trim().parse().expect("the instance's pid");
    assert!(
        runs_for(instance, Duration::from_millis(500)).await,
        "the instance lives on while the router's handle is held"
    );
    drop(router);
    assert!(gone_within_async(instance, DIE_WITHIN).await);
}

/// Terminate and kill end the whole job: the router and its model instances.
#[cfg(windows)]
async fn assert_stops_the_routers_children(stop: fn(&dyn EngineProcess)) {
    let bench = Bench::new();
    let pid_file = bench.path("instance.pid");
    let router = bench
        .start(
            "child",
            &[&pid_file.to_string_lossy()],
            &bench.log("router.log"),
        )
        .await;
    assert!(
        fake_engine::eventually_async(WAIT, || pid_file.exists()).await,
        "the router starts its instance"
    );
    let instance: u32 = text(&pid_file).trim().parse().expect("the instance's pid");
    assert!(running(instance));

    stop(&*router);

    assert_ne!(ended(&router).await, 0);
    assert!(gone_within_async(instance, DIE_WITHIN).await);
}

#[cfg(windows)]
#[tokio::test]
async fn terminate_ends_the_routers_children_too() {
    assert_stops_the_routers_children(|router| router.terminate()).await;
}

#[cfg(windows)]
#[tokio::test]
async fn kill_ends_the_routers_children_too() {
    assert_stops_the_routers_children(|router| router.kill()).await;
}

// ---------------------------------------------------------------- the health probe

/// An engine's health routes:
/// - `/health`: 200 with the key (the router), 401 without it or with another one;
/// - `/v1/health`: 200 without a key (whisper-server has none);
/// - `/loading`: 503, as llama-server answers while it loads a model;
/// - `/hang`: no answer before the test ends;
/// - `/moved`: a redirect to `/v1/health`;
/// - anything else: 404.
async fn engine() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(|request: &Request| {
            let authorization = request
                .headers
                .get("authorization")
                .and_then(|value| value.to_str().ok());
            if authorization == Some(format!("Bearer {KEY}").as_str()) {
                ResponseTemplate::new(200).set_body_json(json!({"status": "ok"}))
            } else {
                ResponseTemplate::new(401).set_body_json(json!({"error": {"code": 401}}))
            }
        })
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "ok"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/loading"))
        .respond_with(ResponseTemplate::new(503).set_body_json(json!({"error": {"code": 503}})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/hang"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(30)))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/moved"))
        .respond_with(ResponseTemplate::new(302).insert_header("Location", "/v1/health"))
        .mount(&server)
        .await;
    server
}

/// The probe as the api builds it, over a client whose own timeout is longer than the probe's.
fn probe() -> HttpHealthProbe {
    HttpHealthProbe::new(without_redirects(false, Duration::from_secs(5)))
}

fn url(server: &MockServer, route: &str) -> String {
    format!("{}{route}", server.uri())
}

/// A server that accepts a connection, reads the request, and closes without an answer.
async fn dropping_server() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a listener");
    let address = listener.local_addr().expect("its address");
    tokio::spawn(async move {
        while let Ok((mut connection, _)) = listener.accept().await {
            use tokio::io::AsyncReadExt as _;
            let mut request = [0_u8; 1024];
            let _ = connection.read(&mut request).await;
        }
    });
    format!("http://{address}/health")
}

#[test]
fn the_health_timeout_is_two_seconds() {
    assert!((HEALTH_TIMEOUT_S - 2.0).abs() < f64::EPSILON);
}

#[tokio::test]
async fn health_probe_is_true_for_200() {
    let engine = engine().await;
    let probe = probe();

    assert!(probe.healthy(&url(&engine, "/health"), Some(KEY)).await);
    assert!(probe.healthy(&url(&engine, "/v1/health"), None).await);
}

#[tokio::test]
async fn health_probe_is_false_for_anything_else() {
    let engine = engine().await;
    let probe = probe();
    let cases = [
        ("/health", None, "401 without the key"),
        ("/health", Some("another key"), "401 with another key"),
        ("/loading", Some(KEY), "503 while a model loads"),
        ("/missing", Some(KEY), "404"),
        ("/moved", None, "a redirect to a healthy route"),
    ];

    for (route, key, case) in cases {
        assert!(!probe.healthy(&url(&engine, route), key).await, "{case}");
    }
    assert!(
        !probe.healthy(&dropping_server().await, Some(KEY)).await,
        "no answer"
    );
}

#[tokio::test]
async fn health_probe_sends_the_key_as_a_bearer_token() {
    let engine = engine().await;
    let probe = probe();

    probe.healthy(&url(&engine, "/health"), Some(KEY)).await;
    probe.healthy(&url(&engine, "/v1/health"), None).await;

    let authorizations: Vec<Option<String>> = engine
        .received_requests()
        .await
        .expect("the requests")
        .iter()
        .map(|request| {
            request
                .headers
                .get("authorization")
                .map(|value| value.to_str().expect("a header").to_owned())
        })
        .collect();
    // No key: no header at all.
    assert_eq!(authorizations, [Some(format!("Bearer {KEY}")), None]);
}

#[tokio::test]
async fn health_probe_asks_with_get() {
    let engine = engine().await;

    probe().healthy(&url(&engine, "/v1/health"), None).await;

    let requests = engine.received_requests().await.expect("the requests");
    let asked: Vec<(String, &str)> = requests
        .iter()
        .map(|request| (request.method.to_string(), request.url.path()))
        .collect();
    assert_eq!(asked, [("GET".to_owned(), "/v1/health")]);
}

#[tokio::test]
async fn health_probe_is_false_on_a_closed_port() {
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
        listener.local_addr().expect("its address").port()
    };
    // Nothing listens there now.

    let healthy = probe()
        .healthy(&format!("http://127.0.0.1:{port}/health"), Some(KEY))
        .await;

    assert!(!healthy);
}

/// An engine that accepts the connection but never answers (stuck loading a model) is not
/// healthy, and the probe says so in its own 2 s, not the client's (5 s here).
#[tokio::test]
async fn health_probe_gives_up_after_two_seconds() {
    let engine = engine().await;
    let started = Instant::now();

    let healthy = timeout(WAIT, probe().healthy(&url(&engine, "/hang"), Some(KEY)))
        .await
        .expect("the probe answers in time");

    assert!(!healthy);
    let took = started.elapsed();
    assert!(
        Duration::from_millis(1500) <= took && took < Duration::from_secs(4),
        "{took:?}"
    );
}

#[tokio::test]
async fn health_probe_never_fails() {
    let engine = engine().await;
    let probe = probe();

    for url in [
        "not a url",
        "ftp://127.0.0.1/health",
        "http://[::1/health",
        "",
    ] {
        assert!(!probe.healthy(url, Some(KEY)).await, "{url:?}");
    }
    // A key no header can hold.
    assert!(
        !probe
            .healthy(&url(&engine, "/v1/health"), Some("two\nlines"))
            .await
    );
}
