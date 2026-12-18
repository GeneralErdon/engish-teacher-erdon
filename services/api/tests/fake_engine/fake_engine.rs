//! `vt-fake-engine`: the program the local-mode tests start in place of an engine, as the Python
//! tests started Python scripts (`python -c ...`, `lifetime_child.py`, the fake `llama-server`
//! of `test_system_probe.py`).
//!
//! Its arguments are the engine's, so what it does is chosen another way:
//!
//! - **Named `llama-server` or `whisper-server` and started as the api starts an engine** (with
//!   `--port`, without `--list-devices`), **with `VT_FAKE_ENGINE=router` or an `engine.json`
//!   beside it:** the engine itself, serving the routes and the key check of the pinned b12556
//!   with axum (an api in a test's own process cannot be given a variable: the file stands in
//!   for it). See [`serve_engine`].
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
//!     while the probe still waits;
//!   - `catalog`: prints the models a first run in local mode downloads, from the api's own
//!     catalog, as one JSON line: `{"recognition": <DEFAULT_GPU_MODEL>, "voice": {"model_id":
//!     <LOCAL_VOICE's>, "files": [<KOKORO_MODEL_FILE>, <KOKORO_MMPROJ_FILE>]}, "chat": [<each
//!     LOCAL_CHAT model id, in order>]}`. The local-mode flows' Hugging Face mirror
//!     (`apps/desktop/e2e/local/hf-mirror.ts`) serves its test models under these names.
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
use vt_api::domain::local_models::LOCAL_CHAT;
use vt_api::domain::speech::{
    DEFAULT_GPU_MODEL, KOKORO_MMPROJ_FILE, KOKORO_MODEL_FILE, LOCAL_VOICE,
};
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
    let mode = std::env::var(MODE).unwrap_or_else(|_| "sleep".to_owned());
    if let Some(program) = &program
        && let Some(engine) = serves_as(program, &mode, &arguments)
    {
        serve_engine(program, engine, &arguments);
    }
    if let Some(program) = &program
        && program
            .file_stem()
            .is_some_and(|stem| stem == "llama-server")
    {
        llama_server(program, &arguments);
    }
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
        "catalog" => println!("{}", catalog()),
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

/// What a first run in local mode downloads, by the api's catalog: the recognition default, the
/// voice's two files, and every chat tier.
fn catalog() -> Value {
    json!({
        "recognition": DEFAULT_GPU_MODEL,
        "voice": {
            "model_id": LOCAL_VOICE.model_id,
            "files": [KOKORO_MODEL_FILE, KOKORO_MMPROJ_FILE],
        },
        "chat": LOCAL_CHAT.iter().map(|entry| entry.model_id).collect::<Vec<_>>(),
    })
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

/// Writes `path` so that a reader never sees half of it: beside it, then renamed. The file beside
/// it is this process's own: two fakes writing the same file at once (two probes at once) would
/// otherwise share it, and the second rename would find it gone.
fn write_whole(path: &Path, bytes: &[u8]) {
    let mut partial = path.as_os_str().to_owned();
    partial.push(format!(".{}.partial", std::process::id()));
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

// ---------------------------------------------------------------- the engines, serving

/// The file beside a serving engine that configures it, and turns serving on for an api that
/// runs in a test's own process (whose environment a test cannot change).
const ENGINE_CONFIG: &str = "engine.json";
/// In the corrections task's system prompt, never in the reply's.
const CORRECTION_MARKER: &str = "corrections as JSON";
/// The voices the router's Kokoro has (b12556's `/props`), English or not.
const VOICES: [&str; 4] = ["af_heart", "bm_george", "jf_alpha", "zf_xiaobei"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Engine {
    /// `llama-server` in router mode.
    Router,
    /// `whisper-server`.
    Recognition,
}

/// The engine this program serves as, if it does: named as one, started as the api starts it,
/// and asked to by `VT_FAKE_ENGINE=router` or an `engine.json` beside it.
fn serves_as(program: &Path, mode: &str, arguments: &[OsString]) -> Option<Engine> {
    let engine = match program.file_stem()?.to_str()? {
        "llama-server" => Engine::Router,
        "whisper-server" => Engine::Recognition,
        _ => return None,
    };
    let started = arguments.iter().any(|argument| argument == "--port")
        && !arguments
            .iter()
            .any(|argument| argument == "--list-devices");
    let here = program.parent().unwrap_or(Path::new("."));
    (started && (mode == "router" || here.join(ENGINE_CONFIG).exists())).then_some(engine)
}

/// What a serving engine knows.
struct Served {
    engine: Engine,
    /// The program's folder: what it records goes there.
    here: PathBuf,
    /// `engine.json`, or `{}`.
    config: Value,
    /// The router's `LLAMA_API_KEY`: every route but `/health` asks for it. Empty: none asked.
    key: String,
}

impl Served {
    fn authorized(&self, headers: &http::HeaderMap) -> bool {
        self.key.is_empty()
            || headers
                .get(http::header::AUTHORIZATION)
                .is_some_and(|sent| sent.as_bytes() == format!("Bearer {}", self.key).as_bytes())
    }

    /// One line of `requests.jsonl`: the route, whether it had the key, the model asked for, and
    /// whether it asked for corrections.
    fn record(&self, route: &str, authorized: bool, body: &[u8]) {
        let model = serde_json::from_slice::<Value>(body)
            .ok()
            .and_then(|body| body.get("model").cloned())
            .unwrap_or(Value::Null);
        let line = json!({
            "route": route,
            "authorized": authorized,
            "model": model,
            "corrections": contains(body, CORRECTION_MARKER.as_bytes()),
        });
        append_line(&self.here.join("requests.jsonl"), &line.to_string());
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// Appends `line` and a newline in one write: a reader never sees half of it.
fn append_line(path: &Path, line: &str) {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .expect("a file to append to");
    file.write_all(format!("{line}\n").as_bytes())
        .expect("a line appended");
}

/// The engine, until it is terminated (or killed). Beside itself it records:
/// - `pids.txt`: its pid, one line per start, once it listens;
/// - `requests.jsonl`: each request but the health checks ([`Served::record`]);
/// - `key.json` (the router): the length and a fingerprint of its key, never the key itself, so
///   that a test can look for it in what something else received ([`fingerprint`]);
/// - `terminated.jsonl`: one line per SIGTERM, `{"notes": [...], "at_ms": ...}`, the notes being
///   the `.md` files in `engine.json`'s `notes` folder at that moment.
///
/// `engine.json` (all optional): `notes`; `deaf` (true: a SIGTERM is recorded, and the engine
/// runs on until it is killed); `hold_corrections_s` (a chat that asks for corrections is
/// answered that much later) and `correction` (its answer, else `Hello!`, every chat's).
fn serve_engine(program: &Path, engine: Engine, arguments: &[OsString]) -> ! {
    let here = program.parent().unwrap_or(Path::new(".")).to_path_buf();
    let config = std::fs::read(here.join(ENGINE_CONFIG))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .unwrap_or_else(|| json!({}));
    let port: u16 = arguments
        .iter()
        .position(|argument| argument == "--port")
        .and_then(|at| arguments.get(at + 1))
        .and_then(|port| port.to_str()?.parse().ok())
        .unwrap_or_else(|| {
            eprintln!("vt-fake-engine: no port in {:?}", texts(arguments));
            exit(2);
        });
    let key = match engine {
        Engine::Router => std::env::var("LLAMA_API_KEY").unwrap_or_default(),
        Engine::Recognition => String::new(),
    };
    runtime().block_on(async move {
        // Before anything shows it runs: a SIGTERM is never the default's death.
        let terminate = Terminate::new();
        let listener = match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
            Ok(listener) => listener,
            Err(error) => {
                eprintln!("vt-fake-engine: cannot listen on {port}: {error}");
                exit(1);
            }
        };
        if !key.is_empty() {
            write_whole(
                &here.join("key.json"),
                fingerprint(&key).to_string().as_bytes(),
            );
        }
        append_line(&here.join("pids.txt"), &std::process::id().to_string());
        println!("vt-fake-engine: {engine:?} listening on 127.0.0.1:{port}");
        let deaf = config["deaf"].as_bool() == Some(true);
        let notes = config["notes"].as_str().map(PathBuf::from);
        let served = Arc::new(Served {
            engine,
            here: here.clone(),
            config,
            key,
        });
        let app = axum::Router::new().fallback(answer).with_state(served);
        tokio::select! {
            served = axum::serve(listener, app).into_future() => {
                eprintln!("vt-fake-engine: serving stopped: {served:?}");
                exit(1);
            }
            () = terminate.until_obeyed(&here, notes.as_deref(), deaf) => {}
        }
        println!("vt-fake-engine: terminated");
        exit(0);
    })
}

/// The length of `key` and `SipHash`'s fingerprint of it (`DefaultHasher::new`, the same in every
/// program this build made).
fn fingerprint(key: &str) -> Value {
    use std::hash::Hasher as _;
    let mut hasher = std::hash::DefaultHasher::new();
    hasher.write(key.as_bytes());
    json!({"len": key.len(), "hash": hasher.finish()})
}

/// SIGTERM, where there is one.
struct Terminate {
    #[cfg(unix)]
    signal: Option<tokio::signal::unix::Signal>,
}

impl Terminate {
    fn new() -> Self {
        Self {
            #[cfg(unix)]
            signal: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok(),
        }
    }

    /// Records each SIGTERM; returns at the first, unless `deaf`. Never, without SIGTERM.
    #[cfg(unix)]
    async fn until_obeyed(mut self, here: &Path, notes: Option<&Path>, deaf: bool) {
        let Some(signal) = self.signal.as_mut() else {
            return std::future::pending().await;
        };
        while signal.recv().await.is_some() {
            let notes: Vec<String> = notes.map(session_notes).unwrap_or_default();
            let at_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| {
                    u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
                });
            append_line(
                &here.join("terminated.jsonl"),
                &json!({"notes": notes, "at_ms": at_ms}).to_string(),
            );
            if !deaf {
                return;
            }
        }
        std::future::pending::<()>().await;
    }

    #[cfg(not(unix))]
    async fn until_obeyed(self, _here: &Path, _notes: Option<&Path>, _deaf: bool) {
        std::future::pending::<()>().await;
    }
}

/// The `.md` files in `folder`, sorted: the session notes written so far.
#[cfg(unix)]
fn session_notes(folder: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut notes: Vec<String> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "md"))
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    notes.sort();
    notes
}

fn respond(status: http::StatusCode, body: &Value) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    (status, axum::Json(body.clone())).into_response()
}

fn llama_error(status: http::StatusCode, message: &str, kind: &str) -> axum::response::Response {
    respond(
        status,
        &json!({"error": {"code": status.as_u16(), "message": message, "type": kind}}),
    )
}

/// One streamed chunk with `text`, then `[DONE]`.
fn sse_reply(text: &str) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    let chunk = json!({
        "id": "c1",
        "object": "chat.completion.chunk",
        "created": 0,
        "model": "m",
        "choices": [
            {"index": 0, "delta": {"role": "assistant", "content": text}, "finish_reason": null}
        ],
    });
    (
        [(http::header::CONTENT_TYPE, "text/event-stream")],
        format!("data: {chunk}\n\ndata: [DONE]\n\n"),
    )
        .into_response()
}

async fn answer(
    axum::extract::State(served): axum::extract::State<Arc<Served>>,
    request: axum::extract::Request,
) -> axum::response::Response {
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, usize::MAX)
        .await
        .unwrap_or_default();
    let route = format!("{} {}", parts.method, parts.uri.path());
    match served.engine {
        Engine::Router => router(&served, &parts, &route, &body).await,
        Engine::Recognition => whisper(&served, &route, &body),
    }
}

/// `llama-server` in router mode, as far as the api uses it (b12556).
async fn router(
    served: &Served,
    parts: &http::request::Parts,
    route: &str,
    body: &[u8],
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    if route == "GET /health" {
        return respond(http::StatusCode::OK, &json!({"status": "ok"}));
    }
    let authorized = served.authorized(&parts.headers);
    served.record(route, authorized, body);
    if !authorized {
        return llama_error(
            http::StatusCode::UNAUTHORIZED,
            "Invalid API Key",
            "authentication_error",
        );
    }
    let medium = vt_api::domain::local_models::local_chat_entry("chat-medium")
        .map_or("chat-medium", |entry| entry.alias);
    let models = [vt_api::domain::speech::KOKORO_ALIAS, medium];
    match route {
        "GET /props" => {
            let model = url::form_urlencoded::parse(parts.uri.query().unwrap_or("").as_bytes())
                .find(|(name, _)| name == "model")
                .map(|(_, value)| value.into_owned())
                .unwrap_or_default();
            if !models.contains(&model.as_str()) {
                return llama_error(
                    http::StatusCode::BAD_REQUEST,
                    &format!("model '{model}' not found"),
                    "invalid_request_error",
                );
            }
            let voices: &[&str] = if model == vt_api::domain::speech::KOKORO_ALIAS {
                &VOICES
            } else {
                &[]
            };
            respond(
                http::StatusCode::OK,
                &json!({"model_alias": model, "voices": voices}),
            )
        }
        "GET /v1/models" => {
            let listed: Vec<Value> = models
                .iter()
                .map(|model| json!({"id": model, "object": "model", "created": 0, "owned_by": "llamacpp"}))
                .collect();
            respond(
                http::StatusCode::OK,
                &json!({"object": "list", "data": listed}),
            )
        }
        // b12556 says success at once, and loads in the background.
        "POST /models/load" => respond(http::StatusCode::OK, &json!({"success": true})),
        "POST /v1/chat/completions" => {
            if contains(body, CORRECTION_MARKER.as_bytes()) {
                if let Some(seconds) = served.config["hold_corrections_s"].as_f64() {
                    tokio::time::sleep(Duration::from_secs_f64(seconds)).await;
                }
                sse_reply(served.config["correction"].as_str().unwrap_or("Hello!"))
            } else {
                sse_reply("Hello!")
            }
        }
        "POST /v1/audio/speech" => (
            [(http::header::CONTENT_TYPE, "audio/pcm")],
            [1_u8, 0].repeat(240),
        )
            .into_response(),
        _ => llama_error(
            http::StatusCode::NOT_FOUND,
            "File Not Found",
            "not_found_error",
        ),
    }
}

/// `whisper-server --request-path /v1 --inference-path /audio/transcriptions`, as far as the
/// recognition adapter uses it (no key: whisper-server has none).
fn whisper(served: &Served, route: &str, body: &[u8]) -> axum::response::Response {
    match route {
        "GET /v1/health" => respond(http::StatusCode::OK, &json!({"status": "ok"})),
        "POST /v1/load" => {
            served.record(route, true, body);
            respond(http::StatusCode::OK, &json!({"status": "ok"}))
        }
        "POST /v1/audio/transcriptions" => {
            served.record(route, true, body);
            respond(http::StatusCode::OK, &json!({"text": " Hello there."}))
        }
        _ => respond(
            http::StatusCode::NOT_FOUND,
            &json!({"error": "File Not Found"}),
        ),
    }
}
