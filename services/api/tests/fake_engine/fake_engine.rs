//! `vt-fake-engine`: the program the local-mode tests start in place of an engine, as the Python
//! tests started Python scripts (`python -c ...`, `lifetime_child.py`, the fake `llama-server`
//! of `test_system_probe.py`).
//!
//! Its arguments are the engine's, so what it does is chosen another way:
//!
//! - **Named `llama-server`** (a link to this binary under that name): the hardware probe's
//!   fake. See [`llama_server`].
//! - **Else by `VT_FAKE_ENGINE`:**
//!   - `sleep` (also when unset): sleeps for a minute;
//!   - `env`: prints its environment, a JSON object;
//!   - `args`: prints its arguments, a JSON array;
//!   - `output <stdout> <stderr> <exit code>`: writes each text to its stream, and exits;
//!   - `where <file>`: prints `[its working folder, the file's text]` as JSON;
//!   - `pids`: prints its pid, then its parent's (Unix);
//!   - `stdin`: reads its stdin to the end, then prints `stdin: <n> bytes`;
//!   - `group` (Unix): prints its process group and its session;
//!   - `deathsig` (Linux): prints its parent-death signal's number, or `none`;
//!   - `touch <file>`: creates the file;
//!   - `child <pid file> [<exit code>]`: starts a sleeping child of its own and writes the
//!     child's pid to the file; then exits with the code, or without one sleeps for a minute
//!     (a router and a model instance that lives on);
//!   - `api <log file> [<engine argv, JSON> [<engine environment, JSON>]]`: a stand-in for the
//!     api (Python's `lifetime_child.py`). It starts one engine through `SubprocessLauncher`
//!     (by default this program, sleeping), prints the engine's pid, and exits abruptly when
//!     its stdin ends: no terminate, no drop, no wait;
//!   - `api-probe <llama-server>`: a stand-in api that asks `LocalSystemProbe` for the GPUs,
//!     prints them as JSON once it has them, and exits abruptly when its stdin ends, even
//!     while the probe still waits.
//!
//! An engine inherits the api's environment, `VT_FAKE_ENGINE` included: a stand-in api
//! therefore gives its engine a mode of its own (`sleep` by default).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio, exit};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use vt_api::adapters::local_processes::{Spawner, SubprocessLauncher};
use vt_api::adapters::system_probe::LocalSystemProbe;
use vt_api::ports::engines::ProcessLauncher as _;
use vt_api::ports::system::SystemProbe as _;

/// The variable that chooses what the program does.
const MODE: &str = "VT_FAKE_ENGINE";
/// How long a sleeping fake sleeps: longer than any test waits.
const SLEEP: Duration = Duration::from_secs(60);

/// `llama-server --verbose --list-devices` on the maintainer's laptop, pinned b12556, as the
/// Python tests recorded it (`test_domain_uma.py`'s `VERBOSE_OUTPUT`): the log on stderr.
const B12556_STDERR: &str = "\
0.00.000.912 I build: 12556 (4b1d3e7f) with cc (GCC) for x86_64-linux-gnu\n\
0.00.012.307 I load_backend: loaded RPC backend from /opt/voice tutor/llama/libggml-rpc.so\n\
0.00.055.103 I ggml_vulkan: Found 1 Vulkan devices:\n\
0.00.055.654 D ggml_vulkan: 0 = Intel(R) Graphics (LNL) (Intel open-source Mesa driver) \
| uma: 1 | rebar: 1 | fp16: 1 | bf16: 0 | warp size: 32 | shared memory: 65536 \
| int dot: 1 | matrix cores: none\n\
0.00.061.004 I load_backend: loaded Vulkan backend from /opt/voice tutor/llama/libggml-vulkan.so\n";
/// The same run's stdout.
const B12556_STDOUT: &str =
    "Available devices:\n  Vulkan0: Intel(R) Graphics (LNL) (23699 MiB, 15088 MiB free)\n";

/// llama-server's verbosity flags (b12556).
const VERBOSE_FLAGS: [&str; 6] = [
    "-v",
    "--verbose",
    "--log-verbose",
    "-lv",
    "--verbosity",
    "--log-verbosity",
];

fn main() {
    let mut arguments = std::env::args_os();
    let program = arguments.next().map(PathBuf::from);
    let arguments: Vec<OsString> = arguments.collect();
    if let Some(program) = &program
        && program
            .file_stem()
            .is_some_and(|stem| stem == "llama-server")
    {
        llama_server(program, &arguments);
    }
    let mode = std::env::var(MODE).unwrap_or_else(|_| "sleep".to_owned());
    match mode.as_str() {
        "sleep" => std::thread::sleep(SLEEP),
        "env" => println!("{}", json!(environment())),
        "args" => println!("{}", json!(texts(&arguments))),
        "output" => output(&arguments),
        "where" => print_where(&arguments),
        "pids" => print_pids(),
        "stdin" => println!("stdin: {} bytes", read_stdin_to_the_end()),
        "group" => print_group(),
        "deathsig" => print_death_signal(),
        "touch" => {
            std::fs::write(path(&arguments, 0), b"").expect("the file to create");
        }
        "child" => child_of_its_own(&arguments),
        "api" => stand_in_api(&arguments),
        "api-probe" => stand_in_api_probing(&arguments),
        other => {
            eprintln!("vt-fake-engine: unknown {MODE}={other}");
            exit(2);
        }
    }
}

// ---------------------------------------------------------------- the plain modes

fn texts(values: &[OsString]) -> Vec<String> {
    values
        .iter()
        .map(|value| value.to_string_lossy().into_owned())
        .collect()
}

/// The environment, with what is not UTF-8 replaced: this program never fails on it.
fn environment() -> BTreeMap<String, String> {
    std::env::vars_os()
        .map(|(name, value)| {
            (
                name.to_string_lossy().into_owned(),
                value.to_string_lossy().into_owned(),
            )
        })
        .collect()
}

fn text(arguments: &[OsString], index: usize) -> String {
    arguments
        .get(index)
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn path(arguments: &[OsString], index: usize) -> PathBuf {
    let Some(value) = arguments.get(index) else {
        eprintln!("vt-fake-engine: argument {index} is missing");
        exit(2);
    };
    PathBuf::from(value)
}

fn output(arguments: &[OsString]) {
    write_all(&mut io::stdout().lock(), text(arguments, 0).as_bytes());
    write_all(&mut io::stderr().lock(), text(arguments, 1).as_bytes());
    exit(text(arguments, 2).parse().unwrap_or(0));
}

/// Writes and flushes; a closed pipe (the reader gave up) is not this program's failure.
fn write_all(stream: &mut dyn io::Write, bytes: &[u8]) {
    let _ = stream.write_all(bytes);
    let _ = stream.flush();
}

fn print_where(arguments: &[OsString]) {
    let here = std::env::current_dir().expect("a working folder");
    let read = match std::fs::read_to_string(path(arguments, 0)) {
        Ok(read) => read,
        Err(error) => {
            eprintln!("vt-fake-engine: {error}");
            exit(1);
        }
    };
    println!("{}", json!([here.to_string_lossy(), read]));
}

#[cfg(unix)]
fn print_pids() {
    println!("{} {}", std::process::id(), nix::unistd::getppid());
}

#[cfg(not(unix))]
fn print_pids() {
    println!("{}", std::process::id());
}

fn read_stdin_to_the_end() -> usize {
    let mut read = Vec::new();
    let _ = io::stdin().lock().read_to_end(&mut read);
    read.len()
}

#[cfg(unix)]
fn print_group() {
    let group = nix::unistd::getpgid(None).expect("a process group");
    let session = nix::unistd::getsid(None).expect("a session");
    println!("{group} {session}");
}

#[cfg(not(unix))]
fn print_group() {
    eprintln!("vt-fake-engine: process groups are POSIX's");
    exit(2);
}

#[cfg(target_os = "linux")]
fn print_death_signal() {
    match nix::sys::prctl::get_pdeathsig().expect("PR_GET_PDEATHSIG") {
        Some(signal) => println!("{}", signal as i32),
        None => println!("none"),
    }
}

#[cfg(not(target_os = "linux"))]
fn print_death_signal() {
    eprintln!("vt-fake-engine: PR_GET_PDEATHSIG is Linux's");
    exit(2);
}

/// A router with a model instance: the child inherits whatever holds this process (on Windows,
/// its job), and lives on when this process exits.
fn child_of_its_own(arguments: &[OsString]) {
    let pid_file = path(arguments, 0);
    let mut child = Command::new(std::env::current_exe().expect("this program's path"))
        .env(MODE, "sleep")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("a child of its own");
    write_whole(&pid_file, child.id().to_string().as_bytes());
    if let Some(code) = arguments.get(1) {
        // The child lives on, unwaited: that is the point.
        exit(code.to_string_lossy().parse().unwrap_or(0));
    }
    std::thread::sleep(SLEEP);
    let _ = child.kill();
    let _ = child.wait();
}

/// Writes `path` so that a reader never sees half of it: beside it, then renamed.
fn write_whole(path: &Path, bytes: &[u8]) {
    let mut partial = path.as_os_str().to_owned();
    partial.push(".partial");
    std::fs::write(&partial, bytes).expect("the file beside it");
    std::fs::rename(&partial, path).expect("the file in place");
}

// ---------------------------------------------------------------- the stand-in apis

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("a runtime")
}

/// Waits until the test closes this process's stdin.
async fn stdin_ends() {
    let _ = tokio::task::spawn_blocking(read_stdin_to_the_end).await;
}

/// Python's `lifetime_child.py`. The engine's home folder is `home` next to the log file.
fn stand_in_api(arguments: &[OsString]) {
    let log_file = path(arguments, 0);
    let argv: Vec<OsString> = match arguments.get(1) {
        Some(given) => {
            let given: Vec<String> =
                serde_json::from_str(&given.to_string_lossy()).expect("the engine's argv, JSON");
            given.into_iter().map(OsString::from).collect()
        }
        None => vec![
            std::env::current_exe()
                .expect("this program's path")
                .into_os_string(),
        ],
    };
    let env: Vec<(String, String)> = match arguments.get(2) {
        Some(given) => {
            let given: BTreeMap<String, String> = serde_json::from_str(&given.to_string_lossy())
                .expect("the engine's environment, JSON");
            given.into_iter().collect()
        }
        None => vec![(MODE.to_owned(), "sleep".to_owned())],
    };
    let home = log_file.parent().map(|folder| folder.join("home"));
    runtime().block_on(async {
        let spawner = Spawner::new(tokio::runtime::Handle::current());
        let launcher = SubprocessLauncher::new(Arc::clone(&spawner), home);
        let engine = match launcher.start(&argv, &log_file, &env, None).await {
            Ok(engine) => engine,
            Err(error) => {
                eprintln!("vt-fake-engine: the stand-in api started no engine: {error}");
                exit(3);
            }
        };
        println!("{}", engine.pid());
        stdin_ends().await;
        // No cleanup at all, as a crashed api: the engine, the launcher and the spawner are
        // still alive here, and `exit` runs no destructor.
        exit(0);
    });
}

fn stand_in_api_probing(arguments: &[OsString]) {
    let llama_server = path(arguments, 0);
    runtime().block_on(async {
        let spawner = Spawner::new(tokio::runtime::Handle::current());
        let probe = LocalSystemProbe::new(llama_server, spawner);
        tokio::select! {
            gpus = probe.gpus() => {
                println!("{}", serde_json::to_string(&gpus).expect("the GPUs as JSON"));
                stdin_ends().await;
            }
            () = stdin_ends() => {}
        }
        exit(0);
    });
}

// ---------------------------------------------------------------- llama-server

/// The hardware probe's `llama-server`. It writes its arguments to `argv.txt` (one per line),
/// its environment to `env.json` and its pid to `pid.txt`, all beside itself, then:
///
/// - **Without a `fake.json` beside it:** it prints the recorded b12556 output, only for
///   exactly `--verbose --list-devices`, in that order. Anything else is an error (exit 2).
/// - **With one,** as the Python tests' fake:
///   - `stderr_noise_kib`: that much on stderr first;
///   - `verbose_stderr`: written to stderr when a verbosity flag comes before
///     `--list-devices` (b12556 logs the `uma` flag at debug level, and lists the devices and
///     exits as soon as it reads `--list-devices`);
///   - `read_stdin`: it reads its stdin to the end before it prints the devices;
///   - `stdout`, then `stdout_bytes` (numbers): written to stdout;
///   - `sleep_s`: then it sleeps;
///   - `exit_code`: and exits.
fn llama_server(program: &Path, arguments: &[OsString]) -> ! {
    let here = program.parent().unwrap_or(Path::new("."));
    let arguments = texts(arguments);
    write_whole(&here.join("argv.txt"), arguments.join("\n").as_bytes());
    write_whole(
        &here.join("env.json"),
        json!(environment()).to_string().as_bytes(),
    );
    write_whole(
        &here.join("pid.txt"),
        std::process::id().to_string().as_bytes(),
    );

    let Ok(config) = std::fs::read(here.join("fake.json")) else {
        if arguments != ["--verbose", "--list-devices"] {
            eprintln!("error: invalid argument: {arguments:?}");
            exit(2);
        }
        write_all(&mut io::stderr().lock(), B12556_STDERR.as_bytes());
        write_all(&mut io::stdout().lock(), B12556_STDOUT.as_bytes());
        exit(0);
    };
    let config: Value = serde_json::from_slice(&config).expect("fake.json");

    if let Some(kib) = config["stderr_noise_kib"].as_u64() {
        let line = format!("0.00.000.000 I {}\n", "x".repeat(1009));
        let mut stderr = io::stderr().lock();
        for _ in 0..kib {
            let _ = stderr.write_all(line.as_bytes());
        }
        let _ = stderr.flush();
    }
    let listed_at = arguments
        .iter()
        .position(|argument| argument == "--list-devices")
        .unwrap_or(arguments.len());
    let verbose = arguments[..listed_at]
        .iter()
        .any(|argument| VERBOSE_FLAGS.contains(&argument.as_str()));
    if verbose && let Some(text) = config["verbose_stderr"].as_str() {
        write_all(&mut io::stderr().lock(), text.as_bytes());
    }
    if config["read_stdin"].as_bool() == Some(true) {
        read_stdin_to_the_end();
    }
    let mut stdout = config["stdout"].as_str().unwrap_or("").as_bytes().to_vec();
    if let Some(bytes) = config["stdout_bytes"].as_array() {
        stdout.extend(
            bytes
                .iter()
                .filter_map(Value::as_u64)
                .filter_map(|byte| u8::try_from(byte).ok()),
        );
    }
    write_all(&mut io::stdout().lock(), &stdout);
    if let Some(seconds) = config["sleep_s"].as_f64() {
        std::thread::sleep(Duration::from_secs_f64(seconds));
    }
    let code = config["exit_code"].as_i64().unwrap_or(0);
    exit(i32::try_from(code).unwrap_or(1));
}
