//! The real engines: the pinned `llama-server` and `whisper-server`, with small models. A port of
//! the Python suite's `engines/conftest.py`, for `engines_contract`, `engines_lifetime`,
//! `engines_probe` and `engines_local_api`.
//!
//! Every test that uses them is `#[ignore = "needs the pinned engines"]`: `just test-engines-rs`
//! runs them, after `just engines`.
//!
//! - **The binaries** come from `VT_TEST_ENGINES_DIR` (default `<repo>/.engines`, which
//!   `just engines` fills; a relative value is read against the repository):
//!   `llama/llama-server[.exe]` and `whisper/whisper-server[.exe]`.
//!   - A test whose binary is missing returns at once, and prints which file it looked for.
//!   - Under CI (`CI` set) it fails instead: a job whose every test returned would pass.
//! - **The models** are the Python suite's, at the same pinned revisions, in the same cache:
//!   `VT_TEST_MODELS_DIR` (default `~/.cache/voice-tutor-test-models`), a Hugging Face cache
//!   (`models--org--name/snapshots/<revision>/<file>`). Both suites share it: a file the cache
//!   holds is never fetched again. A missing one is fetched once, with reqwest, from
//!   `<HF_ENDPOINT or https://huggingface.co>/<repo>/resolve/<revision>/<file>`, into the same
//!   layout (`blobs/<sha256>`, linked from its snapshot). No token is sent: the repositories are
//!   public.
//! - **The models folder** sits under a user name with a space and accents, as in
//!   `C:\Users\José Pérez\…` (Review Focus 1). The preset and every model path go through it.
//! - **The engines** run on free `127.0.0.1` ports, each in a process group of its own.
//!   - Each is waited for on its health route.
//!   - It is always stopped with what it started (the router's model instances), even when its
//!     start or the test fails: [`Engine`]'s `Drop`.
//!   - Each writes a log; a failing test's output ends with the log's last lines.
//! - **The api in local mode** ([`LocalApi`], [`LocalApps`]) is the `vt-api` binary, started as
//!   the desktop app starts it: see "The api in local mode" below.
//! - **One engine test at a time** in a test binary ([`serial`]): the engines load models on
//!   the CPU, and several at once only slow each other down.

#![allow(dead_code, reason = "each test target uses part of the helpers")]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use futures::{SinkExt as _, StreamExt as _};
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use vt_api::domain::local_models::{LOCAL_CHAT, LocalChatEntry};
use vt_api::domain::speech::{
    KOKORO_MMPROJ_FILE, KOKORO_MODEL_FILE, LOCAL_VOICE, entry_for, split_model_id,
};
use vt_contracts::local::LocalTier;

/// The router's names for its two models in the contract tests: the `model` of each request.
pub const KOKORO_ALIAS: &str = "kokoro";
pub const CHAT_ALIAS: &str = "chat";

/// whisper-server loads its model before it listens; a CI runner is slow.
pub const START_TIMEOUT: Duration = Duration::from_secs(120);
pub const HEALTH_TIMEOUT: Duration = Duration::from_secs(2);
pub const STOP_TIMEOUT: Duration = Duration::from_secs(15);
pub const LOG_TAIL_LINES: usize = 80;
/// A request that loads a model (the first chat reply, Kokoro's first sentence) on a CI
/// runner's CPU.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(300);

// ---------------------------------------------------------------- where things are

/// The repository's root.
pub fn repo() -> PathBuf {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = manifest
        .parent()
        .and_then(Path::parent)
        .expect("services/api is two folders down");
    root.canonicalize().unwrap_or_else(|_| root.to_owned())
}

/// A variable's folder; a relative one is read against the repository.
fn folder_from(name: &str) -> Option<PathBuf> {
    let value = std::env::var_os(name).filter(|value| !value.is_empty())?;
    let path = PathBuf::from(value);
    Some(if path.is_absolute() {
        path
    } else {
        repo().join(path)
    })
}

/// `VT_TEST_ENGINES_DIR`, else `<repo>/.engines`.
pub static ENGINES_DIR: LazyLock<PathBuf> =
    LazyLock::new(|| folder_from("VT_TEST_ENGINES_DIR").unwrap_or_else(|| repo().join(".engines")));

/// `VT_TEST_MODELS_DIR`, else `~/.cache/voice-tutor-test-models`: the Python suite's cache.
pub static MODELS_DIR: LazyLock<PathBuf> = LazyLock::new(|| {
    folder_from("VT_TEST_MODELS_DIR").unwrap_or_else(|| {
        std::env::home_dir()
            .expect("a home folder for the test models' cache")
            .join(".cache")
            .join("voice-tutor-test-models")
    })
});

/// One engine test at a time in this test binary. Held for the whole test; a test that failed
/// releases it too (a tokio mutex is never poisoned).
pub async fn serial() -> tokio::sync::MutexGuard<'static, ()> {
    static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    SERIAL.lock().await
}

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------- binaries

/// `<engines>/<engine>/<engine>-server[.exe]`, or `None` (printed) when it is missing; under CI a
/// missing binary fails the test.
pub fn binary(engine: &str) -> Option<PathBuf> {
    let path = ENGINES_DIR
        .join(engine)
        .join(format!("{engine}-server{}", std::env::consts::EXE_SUFFIX));
    if path.is_file() {
        return Some(path);
    }
    let reason = format!(
        "{} is missing: `just engines` fetches it, or VT_TEST_ENGINES_DIR names a folder laid out \
         like .engines",
        path.display()
    );
    assert!(
        std::env::var_os("CI").is_none(),
        "{reason}. CI runs these tests, so they need it there"
    );
    println!("skipped: {reason}");
    None
}

pub fn llama_server() -> Option<PathBuf> {
    binary("llama")
}

pub fn whisper_server() -> Option<PathBuf> {
    binary("whisper")
}

// ---------------------------------------------------------------- models

/// A file on Hugging Face, at a commit: the same file on every run, and a cached one needs no
/// network.
#[derive(Debug, Clone, Copy)]
pub struct HubFile {
    pub repo: &'static str,
    pub revision: &'static str,
    pub filename: &'static str,
}

pub const WHISPER_REVISION: &str = "5359861c739e955e79d9a303bcbc70fb988958b1";
/// whisper.cpp's tiny English model, run directly by the contract tests.
pub const WHISPER_MODEL: HubFile = HubFile {
    repo: "ggerganov/whisper.cpp",
    revision: WHISPER_REVISION,
    filename: "ggml-tiny.en-q8_0.bin",
};
/// The api's lightest local recognition model: the one the api selects after the first run.
pub const BASE_Q8_MODEL: HubFile = HubFile {
    repo: "ggerganov/whisper.cpp",
    revision: WHISPER_REVISION,
    filename: "ggml-base.en-q8_0.bin",
};
/// The next lightest one, `whispercpp-base-en`: the other side of a model switch.
pub const BASE_MODEL: HubFile = HubFile {
    repo: "ggerganov/whisper.cpp",
    revision: WHISPER_REVISION,
    filename: "ggml-base.en.bin",
};
pub const KOKORO_REVISION: &str = "ed4a98eab16351c7d803ff011e88267a5b036666";
pub const KOKORO_MODEL: HubFile = HubFile {
    repo: "ggml-org/Kokoro-82M-GGUF",
    revision: KOKORO_REVISION,
    filename: "Kokoro-82M-F32.gguf",
};
pub const KOKORO_MMPROJ: HubFile = HubFile {
    repo: "ggml-org/Kokoro-82M-GGUF",
    revision: KOKORO_REVISION,
    filename: "mmproj-Kokoro-82M-F16.gguf",
};
/// `SmolLM2` 135M Instruct, `Q4_K_M`: a chat model with a chat template.
pub const CHAT_MODEL: HubFile = HubFile {
    repo: "bartowski/SmolLM2-135M-Instruct-GGUF",
    revision: "09816acd5d99df7be770d85ea30822623dab342c",
    filename: "SmolLM2-135M-Instruct-Q4_K_M.gguf",
};

/// One download at a time.
static DOWNLOADS: Mutex<()> = Mutex::new(());

impl HubFile {
    /// `models--org--name` in the cache.
    fn repo_folder(&self) -> PathBuf {
        MODELS_DIR.join(format!("models--{}", self.repo.replace('/', "--")))
    }

    /// Where the cache holds the file: `snapshots/<revision>/<file>`.
    pub fn cached(&self) -> PathBuf {
        self.repo_folder()
            .join("snapshots")
            .join(self.revision)
            .join(self.filename)
    }

    /// The file in the cache, fetched the first time.
    pub fn path(&self) -> PathBuf {
        let cached = self.cached();
        if cached.is_file() {
            return cached;
        }
        let _one = lock(&DOWNLOADS);
        if !cached.is_file() {
            let file = *self;
            // A runtime of its own, on a thread of its own: callable from any test.
            thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime for the download")
                    .block_on(file.download());
            })
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        }
        cached
    }

    /// Fetches the file into `blobs/<sha256>`, then links its snapshot to it (or, where no link
    /// can be made, moves it there).
    async fn download(self) {
        use sha2::Digest as _;
        let endpoint = std::env::var("HF_ENDPOINT")
            .ok()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "https://huggingface.co".to_owned());
        let url = format!(
            "{}/{}/resolve/{}/{}",
            endpoint.trim_end_matches('/'),
            self.repo,
            self.revision,
            self.filename
        );
        println!("fetching {url} into {}", MODELS_DIR.display());
        let client = vt_api::adapters::http_client::client_with(true, Duration::from_secs(60));
        let mut response = client
            .get(&url)
            .send()
            .await
            .unwrap_or_else(|error| panic!("{url}: {error}"));
        assert!(
            response.status().is_success(),
            "{url} answered {}",
            response.status()
        );
        let blobs = self.repo_folder().join("blobs");
        fs::create_dir_all(&blobs).expect("the cache's blobs folder");
        let partial = blobs.join(format!("{}.incomplete", self.filename));
        let mut out = File::create(&partial).expect("the partial download");
        let mut hasher = sha2::Sha256::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .unwrap_or_else(|error| panic!("{url}: {error}"))
        {
            hasher.update(&chunk);
            out.write_all(&chunk)
                .expect("the partial download, written");
        }
        out.sync_all().expect("the download, on disk");
        drop(out);
        let sha = hasher
            .finalize()
            .iter()
            .fold(String::new(), |mut hex, byte| {
                use std::fmt::Write as _;
                let _ = write!(hex, "{byte:02x}");
                hex
            });
        let blob = blobs.join(&sha);
        fs::rename(&partial, &blob).expect("the blob in place");
        let cached = self.cached();
        fs::create_dir_all(cached.parent().expect("a snapshot folder"))
            .expect("the snapshot folder");
        let relative = Path::new("..").join("..").join("blobs").join(&sha);
        if symlink(&relative, &cached).is_err() {
            fs::rename(&blob, &cached).expect("the file in its snapshot");
        }
    }
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_file(target, link)
}

/// `target` is `source`: a symbolic link where the OS allows one, else a hard link, else a copy
/// (Windows without the symlink privilege, another volume).
pub fn link(source: &Path, target: &Path) {
    let real = source.canonicalize().expect("the test model");
    if symlink(&real, target).is_ok() || fs::hard_link(&real, target).is_ok() {
        return;
    }
    fs::copy(&real, target).expect("the test model, copied");
}

/// `file` in `folder`, under its own name.
pub fn place(file: &Path, folder: &Path) -> PathBuf {
    let placed = folder.join(file.file_name().expect("a file name"));
    link(file, &placed);
    placed
}

// ---------------------------------------------------------------- scratch folders

/// A temporary folder, kept (and named) when the test fails, so its logs can be read.
pub struct Scratch {
    dir: Option<TempDir>,
    path: PathBuf,
}

impl Scratch {
    pub fn new(prefix: &str) -> Self {
        let dir = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("a folder of the test's own");
        let path = dir.path().to_owned();
        Self {
            dir: Some(dir),
            path,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if thread::panicking()
            && let Some(dir) = self.dir.take()
        {
            eprintln!("--- kept for the failure: {}", dir.keep().display());
        }
    }
}

/// A models folder under a user name with a space and accents; engine logs go next to it
/// (`.../José Pérez/voice-tutor/models`).
pub struct UserFolder {
    pub models: PathBuf,
    // Last: removed after everything that writes in it has stopped.
    _scratch: Scratch,
}

impl UserFolder {
    pub fn new() -> Self {
        let scratch = Scratch::new("vt-engines-");
        let models = scratch
            .path()
            .join("users")
            .join("José Pérez")
            .join("voice-tutor")
            .join("models");
        fs::create_dir_all(&models).expect("the models folder");
        Self {
            models,
            _scratch: scratch,
        }
    }

    /// Where the engines' logs and own folders go: `voice-tutor/`.
    pub fn scratch(&self) -> PathBuf {
        self.models.parent().expect("voice-tutor").to_owned()
    }
}

/// llama.cpp's preset file (tools/server/README.md, "Model presets"): a section per model, named
/// by the alias that requests use, whose keys are command-line options without dashes. A value
/// runs to the end of its line, unquoted; a path is written as it is.
pub fn preset(models: &[(&str, Vec<(&str, PathBuf)>)]) -> String {
    let mut lines = vec!["version = 1".to_owned()];
    for (alias, options) in models {
        lines.push(String::new());
        lines.push(format!("[{alias}]"));
        for (key, path) in options {
            let text = path.to_str().expect("a UTF-8 path");
            assert!(
                !text.contains([';', '#', '\r', '\n']),
                "a preset cannot hold {text}"
            );
            lines.push(format!("{key} = {text}"));
        }
    }
    lines.join("\n") + "\n"
}

// ---------------------------------------------------------------- engines

/// A port nothing listens on now. Another process could take it before the engine does; the
/// start then fails with the engine's own message.
pub fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|probe| probe.local_addr())
        .expect("a free port")
        .port()
}

/// This environment plus `extra`, without what would change the engines behind the tests'
/// back: `LLAMA_*` variables (`LLAMA_ARG_PORT`, `LLAMA_API_KEY`…), the developer's llama.cpp
/// cache (`LLAMA_CACHE`), and their llama.cpp config file.
pub fn engine_environment(scratch: &Path, extra: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
    let mut environment: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(name, _)| {
            !name
                .to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("LLAMA_")
        })
        .collect();
    environment.push(("LLAMA_CACHE".into(), scratch.join("llama-cache").into()));
    if !cfg!(windows) {
        environment.push(("XDG_CONFIG_HOME".into(), scratch.join("config").into()));
    }
    environment.extend(
        extra
            .iter()
            .map(|(name, value)| (OsString::from(name), OsString::from(value))),
    );
    environment
}

/// The last `lines` lines of `path`, or `(no <name>)`.
pub fn tail(path: &Path, lines: usize) -> String {
    let Ok(bytes) = fs::read(path) else {
        return format!(
            "(no {})",
            path.file_name().unwrap_or_default().to_string_lossy()
        );
    };
    let text = String::from_utf8_lossy(&bytes);
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

/// A running engine: `pid` is its process (the leader of its group), `base_url` its root, and its
/// key, if it requires one. Dropped, it is stopped with every process it started, and a failing
/// test's output gets its log's tail.
pub struct Engine {
    pub name: &'static str,
    pub pid: u32,
    pub base_url: String,
    pub log: PathBuf,
    key: Option<String>,
    child: Child,
}

impl Engine {
    /// Starts `argv` in a process group of its own, with `extra` added to its environment, its
    /// output in `<scratch>/<name>.log`, and waits until `health` answers 200.
    pub async fn start(
        name: &'static str,
        argv: &[OsString],
        port: u16,
        health: &str,
        scratch: &Path,
        key: Option<String>,
        extra: &[(&str, &str)],
    ) -> Self {
        let log = scratch.join(format!("{name}.log"));
        let out = File::create(&log).expect("the engine's log");
        let errors = out.try_clone().expect("the engine's log, twice");
        let mut command = Command::new(&argv[0]);
        command
            .args(&argv[1..])
            .env_clear()
            .envs(engine_environment(scratch, extra))
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(errors);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            command.process_group(0);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            command.creation_flags(CREATE_NEW_PROCESS_GROUP);
        }
        let child = command
            .spawn()
            .unwrap_or_else(|error| panic!("{name} does not start: {error}"));
        let mut engine = Self {
            name,
            pid: child.id(),
            base_url: format!("http://127.0.0.1:{port}"),
            log,
            key,
            child,
        };
        engine.wait_until_healthy(health).await;
        engine
    }

    async fn wait_until_healthy(&mut self, health: &str) {
        let client = vt_api::adapters::http_client::client_with(false, HEALTH_TIMEOUT);
        let url = format!("{}{health}", self.base_url);
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            if let Ok(Some(status)) = self.child.try_wait() {
                panic!(
                    "{} exited with {status} before it was healthy. Its log, {}:\n{}",
                    self.name,
                    self.log.display(),
                    self.log_tail()
                );
            }
            let answer = client.get(&url).timeout(HEALTH_TIMEOUT).send().await;
            if answer.is_ok_and(|answer| answer.status() == reqwest::StatusCode::OK) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "{} was not healthy on {health} after {START_TIMEOUT:?}. Its log, {}:\n{}",
                self.name,
                self.log.display(),
                self.log_tail()
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// The key it requires, if any.
    pub fn key(&self) -> Option<&str> {
        self.key.as_deref()
    }

    /// `request` with the key, if it requires one.
    pub fn auth(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.key {
            Some(key) => request.bearer_auth(key),
            None => request,
        }
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }

    pub fn log_tail(&self) -> String {
        tail(&self.log, LOG_TAIL_LINES)
    }

    /// Stops the engine and every process it started, even one that does not answer.
    fn stop(&mut self) {
        #[cfg(unix)]
        {
            use nix::sys::signal::{Signal, killpg};
            use nix::unistd::Pid;
            let group = Pid::from_raw(i32::try_from(self.pid).expect("a pid"));
            // The router stops its model instances.
            let _ = killpg(group, Signal::SIGTERM);
            let deadline = Instant::now() + STOP_TIMEOUT;
            while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(50));
            }
            // Whatever is left of its group.
            let _ = killpg(group, Signal::SIGKILL);
        }
        #[cfg(windows)]
        {
            let _ = Command::new("taskkill")
                .args(["/F", "/T", "/PID", &self.pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if thread::panicking() {
            eprintln!(
                "--- {} log ({}):\n{}",
                self.name,
                self.log.display(),
                self.log_tail()
            );
        }
        self.stop();
    }
}

/// The models the router serves in the contract tests: Kokoro and its `mmproj`, and the chat
/// model, from the cache.
pub fn kokoro_files() -> (PathBuf, PathBuf) {
    (KOKORO_MODEL.path(), KOKORO_MMPROJ.path())
}

pub fn chat_file() -> PathBuf {
    CHAT_MODEL.path()
}

pub fn whisper_file() -> PathBuf {
    WHISPER_MODEL.path()
}

/// `llama-server` in router mode, with a preset in `folder`: Kokoro as `kokoro` and the chat
/// model as `chat`, loaded on their first request.
///
/// It requires a new random key, given in its environment (`LLAMA_API_KEY`) and not as
/// `--api-key`: its model instances inherit the variable and require the key too, where
/// `--api-key` leaves them open (the Task 1 ruling).
pub async fn router(llama_server: &Path, folder: &UserFolder) -> Engine {
    let (kokoro, mmproj) = kokoro_files();
    let preset_file = folder.models.join("models.ini");
    let text = preset(&[
        (
            KOKORO_ALIAS,
            vec![
                ("model", place(&kokoro, &folder.models)),
                ("mmproj", place(&mmproj, &folder.models)),
            ],
        ),
        (
            CHAT_ALIAS,
            vec![("model", place(&chat_file(), &folder.models))],
        ),
    ]);
    fs::write(&preset_file, text).expect("the preset");
    let key = vt_api::services::engines::new_router_key();
    let port = free_port();
    let argv: Vec<OsString> = vec![
        llama_server.into(),
        "--host".into(),
        "127.0.0.1".into(),
        "--port".into(),
        port.to_string().into(),
        "--models-preset".into(),
        preset_file.into(),
    ];
    let environment = [("LLAMA_API_KEY", key.as_str())];
    Engine::start(
        "llama-server",
        &argv,
        port,
        "/health",
        &folder.scratch(),
        Some(key.clone()),
        &environment,
    )
    .await
}

/// `whisper-server` with the tiny English model, under the routes the api's adapter uses:
/// `/v1/audio/transcriptions`, `/v1/load` and `/v1/health`. whisper-server has no API key.
pub async fn whisper(whisper_server: &Path, folder: &UserFolder) -> Engine {
    let model = place(&whisper_file(), &folder.models);
    let port = free_port();
    let argv: Vec<OsString> = vec![
        whisper_server.into(),
        "--host".into(),
        "127.0.0.1".into(),
        "--port".into(),
        port.to_string().into(),
        "--request-path".into(),
        "/v1".into(),
        "--inference-path".into(),
        "/audio/transcriptions".into(),
        "--model".into(),
        model.into(),
    ];
    Engine::start(
        "whisper-server",
        &argv,
        port,
        "/v1/health",
        &folder.scratch(),
        None,
        &[],
    )
    .await
}

/// A client for the engines and the api: never through a proxy, with [`REQUEST_TIMEOUT`].
pub fn http() -> reqwest::Client {
    vt_api::adapters::http_client::client_with(false, REQUEST_TIMEOUT)
}

// ---------------------------------------------------------------- audio

/// Signed 16-bit little-endian samples.
pub fn samples(pcm: &[u8]) -> Vec<i16> {
    pcm.as_chunks::<2>()
        .0
        .iter()
        .map(|pair| i16::from_le_bytes(*pair))
        .collect()
}

/// The loudest sample, as a magnitude.
pub fn peak(pcm: &[u8]) -> u16 {
    samples(pcm)
        .into_iter()
        .map(i16::unsigned_abs)
        .max()
        .unwrap_or(0)
}

/// Mono PCM16 in a WAV file, as the api sends recordings to whisper.cpp.
pub fn wav(pcm: &[u8], rate: u32) -> Vec<u8> {
    let data = u32::try_from(pcm.len()).expect("a short recording");
    let mut out = Vec::with_capacity(pcm.len() + 44);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1_u16.to_le_bytes()); // mono
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2_u16.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

/// A WAV file's format: channels, bits per sample, rate; and its samples.
pub fn read_wav(file: &[u8]) -> (u16, u16, u32, Vec<u8>) {
    assert!(
        file.len() >= 12 && &file[..4] == b"RIFF" && &file[8..12] == b"WAVE",
        "not a WAV file: {} bytes",
        file.len()
    );
    let mut at = 12;
    let mut format = None;
    while at + 8 <= file.len() {
        let id = &file[at..at + 4];
        let size = u32::from_le_bytes(file[at + 4..at + 8].try_into().expect("4 bytes"));
        let size = usize::try_from(size).expect("a chunk's size");
        let body = &file[at + 8..file.len().min(at + 8 + size)];
        if id == b"fmt " {
            let channels = u16::from_le_bytes([body[2], body[3]]);
            let rate = u32::from_le_bytes(body[4..8].try_into().expect("4 bytes"));
            let bits = u16::from_le_bytes([body[14], body[15]]);
            format = Some((channels, bits, rate));
        } else if id == b"data" {
            let (channels, bits, rate) = format.expect("fmt before data");
            return (channels, bits, rate, body.to_vec());
        }
        at += 8 + size + size % 2;
    }
    panic!("a WAV file without data");
}

// ---------------------------------------------------------------- processes, on Linux and Windows

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    pub pid: u32,
    pub parent: u32,
    /// The program, without `.exe`: `llama-server`, `whisper-server`.
    pub name: String,
    /// Its command line.
    pub argv: Vec<String>,
}

/// Every process, from `/proc`.
#[cfg(not(windows))]
pub fn all_processes() -> HashMap<u32, ProcessInfo> {
    let Ok(entries) = fs::read_dir("/proc") else {
        return HashMap::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter_map(|pid| {
            // One that ended meanwhile is skipped.
            let stat = fs::read(format!("/proc/{pid}/stat")).ok()?;
            let stat = String::from_utf8_lossy(&stat);
            let (head, rest) = stat.rsplit_once(')')?;
            let parent = rest.split_whitespace().nth(1)?.parse().ok()?;
            let command = head.split_once('(')?.1.to_owned();
            let raw = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            let argv: Vec<String> = raw
                .split(|byte| *byte == 0)
                .filter(|arg| !arg.is_empty())
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .collect();
            let name = argv
                .first()
                .and_then(|first| Path::new(first).file_name())
                .map_or(command, |name| name.to_string_lossy().into_owned());
            Some((
                pid,
                ProcessInfo {
                    pid,
                    parent,
                    name,
                    argv,
                },
            ))
        })
        .collect()
}

/// Every process, from sysinfo.
#[cfg(windows)]
pub fn all_processes() -> HashMap<u32, ProcessInfo> {
    let mut system = sysinfo::System::new();
    system.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
    system
        .processes()
        .values()
        .map(|process| {
            let name = process.name().to_string_lossy();
            let name = name
                .strip_suffix(".exe")
                .or_else(|| name.strip_suffix(".EXE"))
                .unwrap_or(&name)
                .to_owned();
            let pid = process.pid().as_u32();
            let info = ProcessInfo {
                pid,
                parent: process.parent().map_or(0, sysinfo::Pid::as_u32),
                name,
                argv: process
                    .cmd()
                    .iter()
                    .map(|arg| arg.to_string_lossy().into_owned())
                    .collect(),
            };
            (pid, info)
        })
        .collect()
}

/// Whether `pid` is a live process. A zombie (ended, not yet reaped) is not.
#[cfg(not(windows))]
pub fn alive(pid: u32) -> bool {
    let Ok(stat) = fs::read(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let stat = String::from_utf8_lossy(&stat);
    let state = stat
        .rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().next());
    !matches!(state, None | Some("Z" | "X"))
}

#[cfg(windows)]
pub fn alive(pid: u32) -> bool {
    let pid = sysinfo::Pid::from_u32(pid);
    let mut system = sysinfo::System::new();
    system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    system.process(pid).is_some()
}

/// Every process `pid` started, and those they started.
pub fn descendants(pid: u32) -> Vec<ProcessInfo> {
    let table = all_processes();
    let mut found: BTreeMap<u32, ProcessInfo> = BTreeMap::new();
    let mut frontier = BTreeSet::from([pid]);
    while !frontier.is_empty() {
        let children: Vec<&ProcessInfo> = table
            .values()
            .filter(|process| {
                frontier.contains(&process.parent)
                    && process.pid != pid
                    && !found.contains_key(&process.pid)
            })
            .collect();
        frontier = children.iter().map(|process| process.pid).collect();
        found.extend(
            children
                .into_iter()
                .map(|process| (process.pid, process.clone())),
        );
    }
    found.into_values().collect()
}

/// The TCP ports that `pid` listens on (Linux: its sockets in /proc/net/tcp and tcp6).
#[cfg(target_os = "linux")]
pub fn listening_ports(pid: u32) -> std::collections::BTreeSet<u16> {
    let mut sockets = std::collections::BTreeSet::new();
    if let Ok(descriptors) = std::fs::read_dir(format!("/proc/{pid}/fd")) {
        for descriptor in descriptors.filter_map(Result::ok) {
            if let Ok(target) = std::fs::read_link(descriptor.path()) {
                let target = target.to_string_lossy().into_owned();
                if let Some(inode) = target
                    .strip_prefix("socket:[")
                    .and_then(|rest| rest.strip_suffix(']'))
                {
                    sockets.insert(inode.to_owned());
                }
            }
        }
    }
    let mut ports = std::collections::BTreeSet::new();
    for table in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let Ok(text) = std::fs::read_to_string(table) else {
            continue;
        };
        for line in text.lines().skip(1) {
            let fields: Vec<&str> = line.split_whitespace().collect();
            // 0A: LISTEN.
            if fields.len() > 9 && fields[3] == "0A" && sockets.contains(fields[9]) {
                let port = fields[1].rsplit(':').next().unwrap_or_default();
                if let Ok(port) = u16::from_str_radix(port, 16) {
                    ports.insert(port);
                }
            }
        }
    }
    ports
}

/// `pid`'s environment (Linux: `/proc/<pid>/environ`). Its values are never shown: a test
/// compares them.
#[cfg(target_os = "linux")]
pub fn environment_of(pid: u32) -> BTreeMap<String, String> {
    let raw = fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
    raw.split(|byte| *byte == 0)
        .filter_map(|entry| {
            let entry = String::from_utf8_lossy(entry);
            let (name, value) = entry.split_once('=')?;
            Some((name.to_owned(), value.to_owned()))
        })
        .collect()
}

/// SIGKILL on Unix, `TerminateProcess` on Windows: no chance to clean up.
pub fn kill_process(pid: u32) {
    #[cfg(unix)]
    if let Ok(pid) = i32::try_from(pid) {
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(pid),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
    #[cfg(windows)]
    {
        let pid = sysinfo::Pid::from_u32(pid);
        let mut system = sysinfo::System::new();
        system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
        if let Some(process) = system.process(pid) {
            process.kill();
        }
    }
}

/// The processes of `pids` still alive after `within` (or sooner, once none is).
pub fn left_after(pids: impl IntoIterator<Item = u32>, within: Duration) -> BTreeSet<u32> {
    let pids: BTreeSet<u32> = pids.into_iter().collect();
    let deadline = Instant::now() + within;
    loop {
        let left: BTreeSet<u32> = pids.iter().copied().filter(|pid| alive(*pid)).collect();
        if left.is_empty() || Instant::now() >= deadline {
            return left;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// Kills, when dropped, whichever of its processes still run: what a failed test leaves.
#[derive(Default)]
pub struct Strays(pub Vec<u32>);

impl Drop for Strays {
    fn drop(&mut self) {
        for pid in &self.0 {
            if alive(*pid) {
                kill_process(*pid);
            }
        }
    }
}

// ---------------------------------------------------------------- the api in local mode
//
// The `vt-api` binary in a child process, as the desktop app starts it (spec: "Tauri: the local
// backend"): its stdin a pipe (the lifeline), loopback on a free port, the engines from
// `ENGINES_DIR`, and every path under the app's data folder, which sits under "José Pérez"
// (Review Focus 1). Its environment is this one without any `VT_*`, `LLAMA_*` or `HF_*`
// variable (nor `RUST_LOG`), and its working folder holds no `.env`. `HF_ENDPOINT` names a
// loopback port nothing listens on, so any download fails at once instead of fetching hundreds
// of megabytes behind the test's back (Python's `HF_HUB_OFFLINE`, which the Rust api does not
// read): every model is installed beforehand.
//
// The models are laid out in the data folder's `models/` as the Hugging Face cache holds them
// (`models--org--name/refs/main`, `snapshots/<commit>/<file>`), linked from the test models:
// - recognition: `ggml-base.en-q8_0.bin` and `ggml-base.en.bin`. The api's local catalog has no
//   tiny model, and the default (small.en q8, 252 MiB) is not installed: the api runs the model
//   chosen through `PUT /v1/speech/settings`, as a learner chooses it;
// - the voice: Kokoro, the whole repository at its commit;
// - the chat model: `SmolLM2` 135M, under the small tier's id
//   (`ggml-org/gemma-3-1b-it-GGUF/gemma-3-1b-it-Q4_K_M.gguf`). The api serves only the chat
//   models of its list, each under its tier's alias: there is no other way in.
//
// `LocalApps::ready()` is an api after its first run: a first launch chooses base.en q8 and then
// "On this computer", small tier (`POST /v1/setup`: nothing to download, so it only assigns the
// conversation to the tier), and exits as the app closes it. A second launch on the same folder
// is the api the tests use: the app's next start, on the saved choices, so both engines are the
// ones the api started by itself.

/// The api's binary, built by Cargo for the integration tests.
pub const API_BINARY: &str = env!("CARGO_BIN_EXE_vt-api");

/// Until `/healthz` answers: the api opens its database, then starts the engines in the
/// background.
pub const API_START: Duration = Duration::from_secs(60);
/// What the desktop app waits after closing the api's stdin, before it kills the process tree.
pub const API_EXIT: Duration = Duration::from_secs(15);
pub const SETUP_TIMEOUT: Duration = Duration::from_secs(30);
pub const POLL: Duration = Duration::from_millis(250);
/// 100 ms of microphone audio (PCM16, mono, 16 kHz), as the app sends it.
pub const MIC_FRAME_BYTES: usize = 3200;
/// Error events that end a turn (or say a model is missing). `corrections_failed` is not one: a
/// 135M chat model may well fail to correct.
pub const TURN_ERRORS: [&str; 9] = [
    "bad_event",
    "not_started",
    "llm_failed",
    "stt_failed",
    "tts_failed",
    "no_speech",
    "audio_too_short",
    "speech_model_missing",
    "speech_engine_unavailable",
];

/// `model_id`, checked against the api's catalog: the layout follows it.
fn catalog_id(model_id: &str) -> String {
    assert!(
        entry_for(model_id).is_some(),
        "{model_id} is not in the api's catalog"
    );
    model_id.to_owned()
}

/// Recognition after the first run: base.en q8, the lightest model of the local catalog.
pub static RECOGNITION: LazyLock<String> = LazyLock::new(|| {
    catalog_id(&format!(
        "{}/{}",
        BASE_Q8_MODEL.repo, BASE_Q8_MODEL.filename
    ))
});
/// base.en: the other side of a model switch (`whispercpp-base-en`).
pub static OTHER_RECOGNITION: LazyLock<String> =
    LazyLock::new(|| catalog_id(&format!("{}/{}", BASE_MODEL.repo, BASE_MODEL.filename)));

/// The tier `SmolLM2` stands in for; the router serves it as its alias.
pub fn small_chat() -> &'static LocalChatEntry {
    LOCAL_CHAT
        .iter()
        .find(|entry| entry.tier == LocalTier::Small)
        .expect("a small tier")
}

/// The test models' files the api is given.
#[derive(Debug, Clone)]
pub struct AppModels {
    pub recognition: PathBuf,
    pub other_recognition: PathBuf,
    pub kokoro: PathBuf,
    pub mmproj: PathBuf,
    pub chat: PathBuf,
}

impl AppModels {
    pub fn get() -> Self {
        let (kokoro, mmproj) = kokoro_files();
        Self {
            recognition: BASE_Q8_MODEL.path(),
            other_recognition: BASE_MODEL.path(),
            kokoro,
            mmproj,
            chat: chat_file(),
        }
    }
}

/// The app's data folder (Tauri's `app_data_dir`), laid out as the desktop app sets it.
#[derive(Debug, Clone)]
pub struct DataFolder {
    pub root: PathBuf,
}

impl DataFolder {
    pub fn models(&self) -> PathBuf {
        self.root.join("models")
    }

    pub fn logs(&self) -> PathBuf {
        self.root.join("logs")
    }

    pub fn notes(&self) -> PathBuf {
        self.root.join("notes")
    }

    /// Where the api writes the router's preset (`<models>/../run`).
    pub fn run(&self) -> PathBuf {
        self.root.join("run")
    }

    pub fn database(&self) -> PathBuf {
        self.root.join("voice-tutor.db")
    }

    pub fn secret_key(&self) -> PathBuf {
        self.root.join("secret.key")
    }

    /// The api's stdout and stderr (the app keeps them nowhere; the tests keep them here).
    pub fn console(&self) -> PathBuf {
        self.root.join("console.log")
    }
}

/// `files` (name → test model) as the Hugging Face cache holds `repo_id` at `revision`.
pub fn install(models: &Path, repo_id: &str, revision: &str, files: &[(&str, &Path)]) {
    let folder = models.join(format!("models--{}", repo_id.replace('/', "--")));
    fs::create_dir_all(folder.join("refs")).expect("refs/");
    fs::write(folder.join("refs").join("main"), revision).expect("refs/main");
    let snapshot = folder.join("snapshots").join(revision);
    fs::create_dir_all(&snapshot).expect("the snapshot folder");
    for (name, source) in files {
        link(source, &snapshot.join(name));
    }
}

fn single_file(model_id: &str) -> (String, String) {
    let (repo_id, file) = split_model_id(model_id).expect("a model id");
    (repo_id, file.expect("a single-file model id"))
}

/// The api's environment: this machine's without `VT_*`, `LLAMA_*`, `HF_*` and `RUST_LOG`, plus
/// what the desktop app gives it.
fn api_environment(data: &DataFolder, port: u16) -> Vec<(String, String)> {
    let mut environment: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(name, _)| {
            let upper = name.to_ascii_uppercase();
            !(upper.starts_with("VT_")
                || upper.starts_with("LLAMA_")
                || upper.starts_with("HF_")
                || upper == "RUST_LOG")
        })
        .collect();
    let text = |path: PathBuf| path.to_str().expect("a UTF-8 path").to_owned();
    // Three slashes and the path: four on POSIX (`/tmp/…`), `sqlite:///C:/…` on Windows.
    let database = text(data.database()).replace('\\', "/");
    environment.extend([
        ("VT_HOST".to_owned(), "127.0.0.1".to_owned()),
        ("VT_PORT".to_owned(), port.to_string()),
        ("VT_LOCAL_ENGINES_DIR".to_owned(), text(ENGINES_DIR.clone())),
        ("VT_SPEECH_MODELS_DIR".to_owned(), text(data.models())),
        ("VT_LOG_DIR".to_owned(), text(data.logs())),
        (
            "VT_DATABASE_URL".to_owned(),
            format!("sqlite:///{database}"),
        ),
        ("VT_SECRET_KEY_FILE".to_owned(), text(data.secret_key())),
        ("VT_KEYRING".to_owned(), "false".to_owned()),
        ("VT_NOTES_DIR".to_owned(), text(data.notes())),
        (
            "HF_ENDPOINT".to_owned(),
            format!("http://127.0.0.1:{}", free_port()),
        ),
    ]);
    environment
}

/// `/ws/session` from the app's side: JSON events in text frames, audio in binary ones.
pub struct Conversation {
    socket: WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>,
    /// Every event received so far, for failure messages.
    pub events: Vec<Value>,
}

impl Conversation {
    pub async fn send(&mut self, kind: &str, fields: Value) {
        let mut event =
            Map::from_iter([("v".to_owned(), json!(1)), ("type".to_owned(), json!(kind))]);
        if let Value::Object(fields) = fields {
            event.extend(fields);
        }
        self.socket
            .send(Message::text(Value::Object(event).to_string()))
            .await
            .expect("an event sent");
    }

    /// Microphone audio (PCM16, mono, 16 kHz) in 100 ms frames, then the end of the turn.
    pub async fn say(&mut self, pcm: &[u8]) {
        for frame in pcm.chunks(MIC_FRAME_BYTES) {
            self.socket
                .send(Message::binary(frame.to_vec()))
                .await
                .expect("audio sent");
        }
        self.send("input.commit", json!({})).await;
    }

    /// Reads until the event `kind`: returns it and the audio frames received before it. An
    /// error event that ends the turn fails the test.
    pub async fn wait_for(&mut self, kind: &str, timeout: Duration) -> (Value, Vec<Vec<u8>>) {
        let mut frames = Vec::new();
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let Ok(next) = tokio::time::timeout_at(deadline, self.socket.next()).await else {
                panic!("no {kind:?} in {timeout:?}; events: {:?}", self.events);
            };
            let message = match next {
                Some(Ok(message)) => message,
                Some(Err(error)) => panic!(
                    "the conversation broke while waiting for {kind:?}: {error}; events: {:?}",
                    self.events
                ),
                None => panic!(
                    "the conversation ended while waiting for {kind:?}; events: {:?}",
                    self.events
                ),
            };
            let event: Value = match message {
                Message::Binary(bytes) => {
                    frames.push(bytes.to_vec());
                    continue;
                }
                Message::Text(text) => serde_json::from_str(text.as_str()).expect("a JSON event"),
                Message::Close(frame) => panic!(
                    "the api closed the conversation ({frame:?}) while waiting for {kind:?}; \
                     events: {:?}",
                    self.events
                ),
                _ => continue,
            };
            self.events.push(event.clone());
            if event["type"] == "error"
                && TURN_ERRORS.contains(&event["code"].as_str().unwrap_or_default())
            {
                panic!(
                    "error event while waiting for {kind:?}: {event}; all: {:?}",
                    self.events
                );
            }
            if event["type"] == kind {
                return (event, frames);
            }
        }
    }

    /// Closes the conversation as the app's socket does on leaving.
    pub async fn close(mut self) {
        let _ = tokio::time::timeout(Duration::from_secs(5), self.socket.close(None)).await;
    }
}

/// One api process in local mode, on its data folder. Dropped, it is closed as the app closes
/// it (killed if that fails), then whatever it started that still runs; a failing test's output
/// gets the tails of its logs.
pub struct LocalApi {
    pub data: DataFolder,
    pub port: u16,
    pub base_url: String,
    pid: u32,
    child: Mutex<Child>,
    stdin: Mutex<Option<ChildStdin>>,
    http: reqwest::Client,
    /// Every engine pid seen: whatever of them a failed test leaves running is killed.
    seen: Mutex<BTreeSet<u32>>,
}

impl LocalApi {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    // ------------------------------------------------------------ requests

    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }

    pub async fn get(&self, path: &str) -> reqwest::Response {
        self.http
            .get(self.url(path))
            .send()
            .await
            .unwrap_or_else(|error| panic!("GET {path}: {error}\n{}", self.log_text()))
    }

    pub async fn send_json(
        &self,
        method: reqwest::Method,
        path: &str,
        body: &Value,
    ) -> reqwest::Response {
        self.http
            .request(method.clone(), self.url(path))
            .json(body)
            .send()
            .await
            .unwrap_or_else(|error| panic!("{method} {path}: {error}\n{}", self.log_text()))
    }

    pub async fn post(&self, path: &str, body: &Value) -> reqwest::Response {
        self.send_json(reqwest::Method::POST, path, body).await
    }

    pub async fn put(&self, path: &str, body: &Value) -> reqwest::Response {
        self.send_json(reqwest::Method::PUT, path, body).await
    }

    pub async fn delete(&self, path: &str) -> reqwest::Response {
        self.http
            .delete(self.url(path))
            .send()
            .await
            .unwrap_or_else(|error| panic!("DELETE {path}: {error}\n{}", self.log_text()))
    }

    /// The answer's status and its JSON (`null` when it is not JSON), the text kept for
    /// messages.
    pub async fn json_of(response: reqwest::Response) -> (u16, Value, String) {
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        let value = serde_json::from_str(&text).unwrap_or(Value::Null);
        (status, value, text)
    }

    /// `GET /v1/system`'s engines, by name: `router` and `recognition`.
    pub async fn engine_states(&self) -> BTreeMap<String, Value> {
        let (status, body, text) = Self::json_of(self.get("/v1/system").await).await;
        assert_eq!(status, 200, "{text}");
        body["engines"]
            .as_array()
            .expect("engines")
            .iter()
            .map(|engine| {
                (
                    engine["engine"].as_str().expect("a name").to_owned(),
                    engine.clone(),
                )
            })
            .collect()
    }

    /// Its exit status, if it has ended.
    pub fn exited(&self) -> Option<ExitStatus> {
        lock(&self.child).try_wait().ok().flatten()
    }

    pub async fn wait_until_up(&self) {
        let deadline = Instant::now() + API_START;
        loop {
            if let Some(status) = self.exited() {
                panic!(
                    "the api exited with {status} before it answered:\n{}",
                    self.log_text()
                );
            }
            let answer = self
                .http
                .get(self.url("/healthz"))
                .timeout(HEALTH_TIMEOUT)
                .send()
                .await;
            if answer.is_ok_and(|answer| answer.status() == reqwest::StatusCode::OK) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "the api did not answer in {API_START:?}:\n{}",
                self.log_text()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Until every engine of `engines` is `running`; fails at once on `failed`.
    pub async fn wait_until_running(&self, engines: &[&str], timeout: Duration) {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.exited() {
                panic!("the api exited with {status}:\n{}", self.log_text());
            }
            let states = self.engine_states().await;
            let state = |name: &str| {
                states[name]["state"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned()
            };
            if engines.iter().all(|name| state(name) == "running") {
                return;
            }
            let failed = engines.iter().any(|name| state(name) == "failed");
            assert!(
                !failed && Instant::now() < deadline,
                "engines not running: {states:?}\n{}",
                self.log_text()
            );
            tokio::time::sleep(POLL).await;
        }
    }

    // ------------------------------------------------------------ the first run

    /// Settings → Voice: `model_id` becomes the recognition model.
    pub async fn choose_recognition(&self, model_id: &str) {
        let (status, view, text) = Self::json_of(self.get("/v1/speech/settings").await).await;
        assert_eq!(status, 200, "{text}");
        let mut body = Map::new();
        for name in [
            "stt_model",
            "stt_engine",
            "stt_gpu_model",
            "tts_model",
            "tts_voice",
            "tts_speed",
            "max_turn_s",
        ] {
            body.insert(name.to_owned(), view[name].clone());
        }
        body.insert("stt_gpu_model".to_owned(), json!(model_id));
        let (status, saved, text) =
            Self::json_of(self.put("/v1/speech/settings", &Value::Object(body)).await).await;
        assert_eq!(status, 200, "{text}");
        assert_eq!(saved["stt_gpu_model"], json!(model_id), "{saved}");
    }

    /// The first run, as the learner goes through it: base.en q8 for recognition, then "On this
    /// computer", small tier. Every model is there, so nothing downloads: the setup only gives
    /// the conversation to the tier.
    pub async fn finish_first_run(&self) {
        self.choose_recognition(&RECOGNITION).await;
        let (status, _, text) = Self::json_of(
            self.post("/v1/setup", &json!({"chat": "local", "tier": "small"}))
                .await,
        )
        .await;
        assert_eq!(status, 202, "{text}");
        let deadline = Instant::now() + SETUP_TIMEOUT;
        let state = loop {
            let (_, state, _) = Self::json_of(self.get("/v1/setup").await).await;
            if state["running"] != json!(true) {
                break state;
            }
            assert!(Instant::now() < deadline, "the setup still runs: {state}");
            tokio::time::sleep(POLL).await;
        };
        assert_eq!(
            state["ready"],
            json!(true),
            "not ready after the setup (a model was not found?): {state}\n{}",
            self.log_text()
        );
    }

    // ------------------------------------------------------------ processes

    /// The api's engines now, the router's model instances included: every process it started
    /// but a `--list-devices` run, the hardware report's, which ends before `/v1/system`
    /// answers.
    pub fn engines(&self) -> Vec<ProcessInfo> {
        let found: Vec<ProcessInfo> = descendants(self.pid)
            .into_iter()
            .filter(|process| !process.argv.iter().any(|arg| arg == "--list-devices"))
            .collect();
        lock(&self.seen).extend(found.iter().map(|process| process.pid));
        found
    }

    /// The engine `name` (`whisper-server`, `llama-server`) that the api itself started.
    pub fn engine_pid(&self, name: &str) -> Option<u32> {
        let pids: Vec<u32> = self
            .engines()
            .into_iter()
            .filter(|process| process.name == name && process.parent == self.pid)
            .map(|process| process.pid)
            .collect();
        assert!(pids.len() <= 1, "more than one {name}: {pids:?}");
        pids.first().copied()
    }

    /// The desktop app closes: it closes the api's stdin and waits for its exit. `None` if it
    /// still runs after [`API_EXIT`].
    pub fn close(&self) -> Option<ExitStatus> {
        lock(&self.stdin).take();
        let deadline = Instant::now() + API_EXIT;
        loop {
            if let Some(status) = self.exited() {
                return Some(status);
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// A crash of the api: SIGKILL on Unix, `TerminateProcess` on Windows.
    pub fn kill(&self) {
        let _ = lock(&self.child).kill();
    }

    /// Its exit status once it has ended, within `within`.
    pub fn ended(&self, within: Duration) -> Option<ExitStatus> {
        let deadline = Instant::now() + within;
        loop {
            if let Some(status) = self.exited() {
                return Some(status);
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    // ------------------------------------------------------------ conversations and logs

    /// An open conversation (`session.start`, then `session.ready`), as the app opens one: no
    /// `Origin` (not a browser), the api's loopback name.
    pub async fn conversation(&self, speak: bool) -> Conversation {
        let url = format!("ws://127.0.0.1:{}/ws/session", self.port);
        let (socket, _) = tokio::time::timeout(
            Duration::from_secs(30),
            tokio_tungstenite::connect_async(url.as_str()),
        )
        .await
        .expect("the conversation opens in time")
        .unwrap_or_else(|error| panic!("{url}: {error}\n{}", self.log_text()));
        let mut talk = Conversation {
            socket,
            events: Vec::new(),
        };
        talk.send("session.start", json!({"speak": speak})).await;
        talk.wait_for("session.ready", REQUEST_TIMEOUT).await;
        talk
    }

    pub fn log_files(&self) -> Vec<PathBuf> {
        let logs = self.data.logs();
        vec![
            self.data.console(),
            logs.join("api.log"),
            logs.join("router.log"),
            logs.join("recognition.log"),
        ]
    }

    pub fn log_text(&self) -> String {
        self.log_files()
            .iter()
            .map(|path| {
                format!(
                    "--- {} ({})\n{}",
                    path.file_name().unwrap_or_default().to_string_lossy(),
                    path.display(),
                    tail(path, LOG_TAIL_LINES)
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// `api.log`'s lines that say an error or a panic: none after a test that went through (a
    /// killed engine is a warning, not an error).
    pub fn unhandled_errors(&self) -> Vec<String> {
        let log = fs::read(self.data.logs().join("api.log")).unwrap_or_default();
        String::from_utf8_lossy(&log)
            .lines()
            .filter(|line| line.contains(" ERROR ") || line.contains("panicked"))
            .map(str::to_owned)
            .collect()
    }

    /// Teardown: close it as the app does, kill it if that fails, then whatever it started
    /// that still runs (a test that failed halfway).
    fn stop(&self) {
        if self.exited().is_none() {
            self.engines();
        }
        if self.exited().is_none() && self.close().is_none() {
            self.kill();
            let _ = lock(&self.child).wait();
        }
        for pid in lock(&self.seen).iter() {
            if alive(*pid) {
                kill_process(*pid);
            }
        }
    }
}

impl Drop for LocalApi {
    fn drop(&mut self) {
        if thread::panicking() {
            eprintln!("{}", self.log_text());
        }
        self.stop();
    }
}

/// Starts apis in local mode, each on a data folder of its own under one scratch folder.
/// Drop the apis first: each is stopped when dropped.
pub struct LocalApps {
    pub models: AppModels,
    scratch: Scratch,
    folders: Mutex<usize>,
}

impl LocalApps {
    /// `None` (printed) when an engine binary is missing; the models come from the cache.
    pub fn new() -> Option<Self> {
        llama_server()?;
        whisper_server()?;
        Some(Self {
            models: AppModels::get(),
            scratch: Scratch::new("vt-local-api-"),
            folders: Mutex::new(0),
        })
    }

    /// A new data folder under "José Pérez", with every model installed and nothing chosen.
    pub fn data_folder(&self) -> DataFolder {
        let number = {
            let mut folders = lock(&self.folders);
            *folders += 1;
            *folders
        };
        let data = DataFolder {
            root: self
                .scratch
                .path()
                .join(format!("app{number}"))
                .join("José Pérez")
                .join("data"),
        };
        fs::create_dir_all(data.models()).expect("the models folder");
        let (whisper_repo, base_q8) = single_file(&RECOGNITION);
        let (_, base) = single_file(&OTHER_RECOGNITION);
        install(
            &data.models(),
            &whisper_repo,
            WHISPER_REVISION,
            &[
                (&base_q8, &self.models.recognition),
                (&base, &self.models.other_recognition),
            ],
        );
        install(
            &data.models(),
            &LOCAL_VOICE.model_id,
            KOKORO_REVISION,
            &[
                (KOKORO_MODEL_FILE, &self.models.kokoro),
                (KOKORO_MMPROJ_FILE, &self.models.mmproj),
            ],
        );
        let (chat_repo, chat) = single_file(small_chat().model_id);
        install(
            &data.models(),
            &chat_repo,
            CHAT_MODEL.revision,
            &[(&chat, &self.models.chat)],
        );
        data
    }

    /// `vt-api` on `data`, as the desktop app starts it; returns once `/healthz` answers.
    pub async fn launch(&self, data: &DataFolder) -> LocalApi {
        let port = free_port();
        let console = OpenOptions::new()
            .create(true)
            .append(true)
            .open(data.console())
            .expect("the console log");
        let errors = console.try_clone().expect("the console log, twice");
        let mut child = Command::new(API_BINARY)
            .stdin(Stdio::piped())
            .stdout(console)
            .stderr(errors)
            // No `.env` there.
            .current_dir(data.root.parent().expect("José Pérez"))
            .env_clear()
            .envs(api_environment(data, port))
            .spawn()
            .expect("vt-api starts");
        let stdin = child.stdin.take();
        let api = LocalApi {
            data: data.clone(),
            port,
            base_url: format!("http://127.0.0.1:{port}"),
            pid: child.id(),
            child: Mutex::new(child),
            stdin: Mutex::new(stdin),
            http: http(),
            seen: Mutex::new(BTreeSet::new()),
        };
        api.wait_until_up().await;
        api
    }

    /// A first launch: every model installed, nothing chosen.
    pub async fn fresh(&self) -> LocalApi {
        self.launch(&self.data_folder()).await
    }

    /// An api after its first run, both engines running (see the section's comment).
    pub async fn ready(&self) -> LocalApi {
        let data = {
            let first = self.fresh().await;
            first.finish_first_run().await;
            let status = first.close();
            assert!(
                status.is_some_and(|status| status.success()),
                "the first launch exited with {status:?}:\n{}",
                first.log_text()
            );
            first.data.clone()
        };
        let api = self.launch(&data).await;
        api.wait_until_running(&["router", "recognition"], START_TIMEOUT)
            .await;
        api
    }
}
