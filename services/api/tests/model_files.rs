//! Speech model files in a Hugging Face cache folder (`vt_api::adapters::{hf_download,
//! model_files}`), and one download at a time per folder (`vt_api::services::downloads`).
//!
//! They translate `tests/unit/test_model_files.py` and `tests/unit/test_model_download.py`, and
//! keep their names where they can. Python downloaded in a worker process: `snapshot_download`
//! without resume, and with `--resume` `huggingface_hub` 2.2.0's resumable path, laid out by
//! hand. The Rust downloader is that resumable path, in process, in both modes. So the tests of
//! the worker's process (terminate then kill, `nice`, `-I`, dying with the api, Xet off, the
//! `snapshot_download` calls) have no counterpart here. The tests that read what a fake worker
//! wrote, and those that ran the real worker against `tests/hub_mirror.py`, do.
//!
//! wiremock stands in for the Hub: the main revision's commit and files (`/api/models/{repo}`,
//! with sizes for `?blobs=true` only, as the Hub answers), and `HEAD` and `GET` on
//! `/{repo}/resolve/{revision}/{file}` with `ETag`, `X-Linked-Etag`, `X-Linked-Size`,
//! `X-Repo-Commit` and ranges. As the Hub does, it may redirect an LFS file to a storage host:
//! here a raw HTTP server on threads of its own, which can cut a connection, hold an answer at a
//! gate, trickle the bytes or ignore a range. Its address differs from the Hub's by its port, as
//! a storage host's origin differs from the Hub's.
//!
//! `tests/golden/model_files.json`, recorded by `tests/golden/record_model_files.py`, holds the
//! folders the Python worker laid out (with symlinks; with the blobs moved into the snapshot, as
//! on Windows without developer mode; and by `snapshot_download`), and folders built as the
//! Python tests build them, with what `scan_cache_dir` and `HfModelFiles` read in each.
//!
//! tokio's paused clock does not mix with wiremock: its server runs on a thread of its own, so
//! the paused clock jumps to the next timeout while an answer is on its way. The retry tests wait
//! for real, a second or two per retry.
//!
//! The progress a download reports counts the bytes of the model on disk: its complete files and
//! the partial being written. The environment is read in a child process (the workspace forbids
//! `unsafe`, so a test cannot set variables in its own process).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::future::Future;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use url::Url;
use vt_api::adapters::hf_download::{self, DownloadError, Hub};
use vt_api::adapters::http_client;
use vt_api::adapters::model_files::{DOWNLOADING_MARKER, HfModelFiles, STALE_AFTER_S};
use vt_api::domain::speech::SpeechSettingsError;
use vt_api::ports::speech::{DownloadFailure, ModelFiles};
use vt_api::secret::Secret;
use vt_api::services::downloads;
use vt_contracts::speech::DownloadProgress;
use wiremock::matchers::{any, method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

mod support;

const GOLDEN: &str = include_str!("golden/model_files.json");

/// The Python tests' whole repository, its folder and its one file here.
const MODEL: &str = "org/m";
const REPO: &str = "models--org--m";
const MODEL_FILE: &str = "model.bin";
/// The size of most files here (Python's `TOTAL`).
const TOTAL: usize = 1000;
/// whisper.cpp's repository, whose files are separate models.
const GGML: &str = "ggerganov/whisper.cpp";
const GGML_REPO: &str = "models--ggerganov--whisper.cpp";
const BASE: &str = "ggerganov/whisper.cpp/ggml-base.en.bin";
const SMALL: &str = "ggerganov/whisper.cpp/ggml-small.en-q8_0.bin";
const MEDIUM: &str = "ggerganov/whisper.cpp/ggml-medium.en-q5_0.bin";
const BASE_FILE: &str = "ggml-base.en.bin";
const SMALL_FILE: &str = "ggml-small.en-q8_0.bin";
const MEDIUM_FILE: &str = "ggml-medium.en-q5_0.bin";
const SMALL_SIZE: usize = 1200;
/// llama.cpp's Kokoro: a whole repository of two files.
const KOKORO: &str = "ggml-org/Kokoro-82M-GGUF";
const KOKORO_REPO: &str = "models--ggml-org--Kokoro-82M-GGUF";
const KOKORO_MODEL: &str = "Kokoro-82M-F32.gguf";
const KOKORO_MMPROJ: &str = "mmproj-Kokoro-82M-F16.gguf";
const KOKORO_MODEL_SIZE: usize = 2048;
const KOKORO_MMPROJ_SIZE: usize = 1400;
/// The Hub's commit, and the revision the Python tests name their snapshots after.
const REV: &str = "c0ffee0000000000000000000000000000000000";
/// The Hub's commit once it moved on.
const NEXT_REV: &str = "d00d000000000000000000000000000000000000";
/// The Python tests' two whisper.cpp files, linked in revisions `r2` (`refs/main`) and `r1`.
const BASE_AND_SMALL: [(&str, &str, Option<&str>); 2] = [
    ("r2", BASE_FILE, Some("aaa")),
    ("r1", SMALL_FILE, Some("bbb")),
];
/// Kokoro's files as the Python tests link them.
const KOKORO_FILES: [(&str, Option<&str>); 2] =
    [(KOKORO_MODEL, Some("aaa")), (KOKORO_MMPROJ, Some("bbb"))];
/// A Hugging Face token for the tests, nothing like a real one.
const TOKEN: &str = concat!("test", "-hub-", "token-0000");
/// How long a test waits for anything before it calls it hung.
const LIMIT: Duration = Duration::from_secs(30);
const MB: u64 = 1_000_000;
/// No names.
const NONE: [&str; 0] = [];

// ---------------------------------------------------------------- small helpers

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().expect("a test lock")
}

async fn within<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(LIMIT, future)
        .await
        .expect("it finished in time")
}

async fn pause(milliseconds: u64) {
    tokio::time::sleep(Duration::from_millis(milliseconds)).await;
}

fn as_i64(value: usize) -> i64 {
    i64::try_from(value).expect("a small size")
}

fn as_u64(value: usize) -> u64 {
    u64::try_from(value).expect("a small size")
}

fn ids(model_ids: &[&str]) -> Vec<String> {
    model_ids.iter().map(|&id| id.to_owned()).collect()
}

fn set(model_ids: &[&str]) -> BTreeSet<String> {
    model_ids.iter().map(|&id| id.to_owned()).collect()
}

/// Distinct bytes for each seed.
fn pattern(seed: u8, len: usize) -> Vec<u8> {
    (0..=u8::MAX)
        .cycle()
        .take(len)
        .map(|byte| byte.wrapping_mul(seed | 1).wrapping_add(seed))
        .collect()
}

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .fold(String::new(), |mut hex, byte| {
            write!(hex, "{byte:02x}").expect("a String takes any text");
            hex
        })
}

fn unhex(text: &str) -> Vec<u8> {
    text.as_bytes()
        .chunks(2)
        .map(|pair| {
            let digits = std::str::from_utf8(pair).expect("ASCII hex");
            u8::from_str_radix(digits, 16).expect("hex digits")
        })
        .collect()
}

fn single_file_repos() -> BTreeSet<String> {
    BTreeSet::from([GGML.to_owned()])
}

fn http() -> reqwest::Client {
    http_client::client(false)
}

/// A base URL where nothing listens: connecting is refused.
fn refused_base() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let address = listener.local_addr().expect("an address");
    drop(listener);
    format!("http://{address}")
}

/// A Hub the test never reaches.
fn unused_hub() -> Hub {
    Hub {
        endpoint: Url::parse(&refused_base()).expect("a URL"),
        token: None,
    }
}

/// A temporary folder, and the cache folder in it (not created, as Python's `cache` fixture).
fn folder() -> (TempDir, PathBuf) {
    let dir = TempDir::new().expect("a temporary folder");
    let cache = dir.path().join("hub");
    (dir, cache)
}

/// Model files that only read the folder.
fn reader(cache: &Path) -> HfModelFiles {
    HfModelFiles::new(
        cache.to_path_buf(),
        single_file_repos(),
        unused_hub(),
        false,
    )
}

fn size(path: &Path) -> u64 {
    std::fs::metadata(path).map_or_else(
        |error| panic!("{}: {error}", path.display()),
        |metadata| metadata.len(),
    )
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn read_text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The names in the folder's `blobs`, sorted.
fn blob_names(repo: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(repo.join("blobs"))
        .map(|listing| {
            listing
                .map(|entry| {
                    entry
                        .expect("a blob")
                        .file_name()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn incompletes(repo: &Path) -> Vec<String> {
    blob_names(repo)
        .into_iter()
        .filter(|name| name.ends_with(".incomplete"))
        .collect()
}

/// `message` names a repository id, as Python's
/// `pytest.raises(ValueError, match=r"(?i)repo.?id")` asked.
fn names_a_repo_id(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.match_indices("repo").any(|(at, _)| {
        let rest = &lower[at + "repo".len()..];
        let mut after_one = rest.chars();
        after_one.next();
        rest.starts_with("id") || after_one.as_str().starts_with("id")
    })
}

#[cfg(unix)]
fn symlink(target: &str, link: &Path) {
    std::os::unix::fs::symlink(target, link)
        .unwrap_or_else(|error| panic!("{}: {error}", link.display()));
}

#[cfg(windows)]
fn symlink(target: &str, link: &Path) {
    std::os::windows::fs::symlink_file(target.replace('/', "\\"), link)
        .unwrap_or_else(|error| panic!("{} (developer mode?): {error}", link.display()));
}

// ---------------------------------------------------------------- the Hub's files

/// What `?blobs=true` lists as a file's size.
#[derive(Clone, Copy)]
enum Listed {
    Real,
    Null,
    Bytes(u64),
}

#[derive(Clone)]
struct HubFile {
    name: String,
    data: Vec<u8>,
    /// Its blob's name in the cache: the `ETag` the downloader must take.
    blob: String,
    /// `ETag`, as sent.
    etag: String,
    /// `X-Linked-Etag` and `X-Linked-Size`, as sent; `None` for a file kept in git, not LFS.
    linked: Option<(String, Option<String>)>,
    listed: Listed,
}

impl HubFile {
    /// An LFS file, as the Hub serves one: its SHA-256 as `X-Linked-Etag`, its size as
    /// `X-Linked-Size`, and the git id of its pointer as `ETag`.
    fn lfs(name: &str, data: Vec<u8>) -> Self {
        let sha256 = sha256_hex(&data);
        Self {
            name: name.to_owned(),
            blob: sha256.clone(),
            etag: format!("\"{}\"", git_id(&[b"pointer ".as_slice(), &data].concat())),
            linked: Some((format!("\"{sha256}\""), Some(data.len().to_string()))),
            listed: Listed::Real,
            data,
        }
    }

    /// A small file kept in git: its git id as `ETag`, and no linked headers.
    fn in_git(name: &str, data: Vec<u8>) -> Self {
        let id = git_id(&data);
        Self {
            name: name.to_owned(),
            blob: id.clone(),
            etag: format!("\"{id}\""),
            linked: None,
            listed: Listed::Real,
            data,
        }
    }
}

/// 40 hex digits, as a git object id (not a SHA-256).
fn git_id(data: &[u8]) -> String {
    sha256_hex(&[b"blob ".as_slice(), data].concat())[..40].to_owned()
}

#[derive(Clone)]
struct HubRepo {
    id: String,
    commit: String,
    files: Vec<HubFile>,
}

impl HubRepo {
    fn new(id: &str, commit: &str, files: Vec<HubFile>) -> Self {
        Self {
            id: id.to_owned(),
            commit: commit.to_owned(),
            files,
        }
    }

    fn file(&self, name: &str) -> &HubFile {
        self.files
            .iter()
            .find(|file| file.name == name)
            .unwrap_or_else(|| panic!("{} has no file {name}", self.id))
    }
}

fn model_repo() -> HubRepo {
    HubRepo::new(
        MODEL,
        REV,
        vec![HubFile::lfs(MODEL_FILE, pattern(1, TOTAL))],
    )
}

fn ggml_hub() -> HubRepo {
    HubRepo::new(
        GGML,
        REV,
        vec![
            HubFile::lfs(BASE_FILE, pattern(2, TOTAL)),
            HubFile::lfs(SMALL_FILE, pattern(3, SMALL_SIZE)),
            HubFile::lfs(MEDIUM_FILE, pattern(4, TOTAL)),
        ],
    )
}

fn kokoro_hub() -> HubRepo {
    HubRepo::new(
        KOKORO,
        REV,
        vec![
            HubFile::lfs(KOKORO_MODEL, pattern(5, KOKORO_MODEL_SIZE)),
            HubFile::lfs(KOKORO_MMPROJ, pattern(6, KOKORO_MMPROJ_SIZE)),
        ],
    )
}

/// What the Hub serves, shared with its storage host. A test changes it when the Hub moves on.
#[derive(Default)]
struct HubState {
    repos: Mutex<BTreeMap<String, HubRepo>>,
    /// How long `/api/models/...` takes to answer.
    info_delay: Mutex<Duration>,
}

impl HubState {
    fn publish(&self, repo: HubRepo) {
        lock(&self.repos).insert(repo.id.clone(), repo);
    }

    fn blob(&self, blob: &str) -> Option<Vec<u8>> {
        lock(&self.repos)
            .values()
            .flat_map(|repo| &repo.files)
            .find(|file| file.blob == blob)
            .map(|file| file.data.clone())
    }
}

// ---------------------------------------------------------------- the Hub (wiremock)

/// The Hub, under `prefix`. With `cdn`, an LFS file's `resolve` answers 302 to it.
struct HubResponder {
    state: Arc<HubState>,
    prefix: String,
    cdn: Option<String>,
}

impl Respond for HubResponder {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let Some(path) = request.url.path().strip_prefix(self.prefix.as_str()) else {
            return hub_error(404, "RepoNotFound", None);
        };
        let repos = lock(&self.state.repos);
        if let Some(rest) = path.strip_prefix("/api/models/") {
            let blobs = request
                .url
                .query_pairs()
                .any(|(name, value)| name == "blobs" && value == "true");
            return info(&repos, rest, blobs).set_delay(*lock(&self.state.info_delay));
        }
        // The path the Hub redirects a renamed repository's files to (relative, same origin).
        if let Some(rest) = path.strip_prefix("/api/resolve-cache/models/") {
            let parts: Vec<&str> = rest.splitn(4, '/').collect();
            if let [org, name, revision, file] = parts[..] {
                return self.resolve(&repos, &format!("{org}/{name}"), revision, file, request);
            }
        }
        let parts: Vec<&str> = path.trim_start_matches('/').splitn(5, '/').collect();
        match parts[..] {
            [org, name, "resolve", revision, file] => {
                self.resolve(&repos, &format!("{org}/{name}"), revision, file, request)
            }
            _ => hub_error(404, "RepoNotFound", None),
        }
    }
}

impl HubResponder {
    fn resolve(
        &self,
        repos: &BTreeMap<String, HubRepo>,
        repo_id: &str,
        revision: &str,
        name: &str,
        request: &Request,
    ) -> ResponseTemplate {
        let Some(repo) = repos.get(repo_id) else {
            return hub_error(401, "RepoNotFound", None);
        };
        if revision != "main" && revision != repo.commit {
            return hub_error(404, "RevisionNotFound", None);
        }
        let Some(file) = repo.files.iter().find(|file| file.name == name) else {
            return hub_error(404, "EntryNotFound", Some(&repo.commit));
        };
        let template = match (&self.cdn, &file.linked) {
            (Some(cdn), Some(_)) => {
                let location = format!("{cdn}/blobs/{}", file.blob);
                ResponseTemplate::new(302)
                    .insert_header("Location", location.as_str())
                    .set_body_string(format!("Found. Redirecting to {location}"))
            }
            _ if request.method.as_str() == "HEAD" => ResponseTemplate::new(200)
                .insert_header("Content-Length", file.data.len().to_string().as_str())
                .set_body_bytes(file.data.clone()),
            _ => ranged(&file.data, header(request, "range").as_deref()),
        };
        let mut template = template
            .insert_header("X-Repo-Commit", repo.commit.as_str())
            .insert_header("ETag", file.etag.as_str());
        if let Some((etag, linked_size)) = &file.linked {
            template = template.insert_header("X-Linked-Etag", etag.as_str());
            if let Some(linked_size) = linked_size {
                template = template.insert_header("X-Linked-Size", linked_size.as_str());
            }
        }
        template
    }
}

/// `GET /api/models/{repo}` (`model_info`): the commit, and the files with their sizes only for
/// `?blobs=true`, as the Hub answers.
fn info(repos: &BTreeMap<String, HubRepo>, rest: &str, blobs: bool) -> ResponseTemplate {
    let (repo_id, revision) = rest
        .split_once("/revision/")
        .map_or((rest, None), |(id, revision)| (id, Some(revision)));
    let Some(repo) = repos.get(repo_id) else {
        return hub_error(401, "RepoNotFound", None);
    };
    if revision.is_some_and(|revision| revision != "main" && revision != repo.commit) {
        return hub_error(404, "RevisionNotFound", None);
    }
    let siblings: Vec<Value> = repo
        .files
        .iter()
        .map(|file| {
            if !blobs {
                return json!({ "rfilename": file.name });
            }
            let size = match file.listed {
                Listed::Real => json!(file.data.len()),
                Listed::Null => Value::Null,
                Listed::Bytes(bytes) => json!(bytes),
            };
            let mut sibling =
                json!({ "rfilename": file.name, "size": size, "blobId": git_id(&file.data) });
            if file.linked.is_some() {
                sibling["lfs"] = json!({ "size": size, "sha256": file.blob, "pointerSize": 134 });
            }
            sibling
        })
        .collect();
    ResponseTemplate::new(200).set_body_json(
        json!({ "id": repo.id, "modelId": repo.id, "sha": repo.commit, "siblings": siblings }),
    )
}

/// A file's bytes, from `Range: bytes=N-` when there is one.
fn ranged(data: &[u8], range: Option<&str>) -> ResponseTemplate {
    let total = data.len();
    match range.and_then(range_start) {
        Some(start) if start >= total => ResponseTemplate::new(416)
            .insert_header("Content-Range", format!("bytes */{total}").as_str()),
        Some(start) => ResponseTemplate::new(206)
            .insert_header("Accept-Ranges", "bytes")
            .insert_header(
                "Content-Range",
                format!("bytes {start}-{}/{total}", total - 1).as_str(),
            )
            .set_body_bytes(data[start..].to_vec()),
        None => ResponseTemplate::new(200)
            .insert_header("Accept-Ranges", "bytes")
            .set_body_bytes(data.to_vec()),
    }
}

fn range_start(range: &str) -> Option<usize> {
    range
        .strip_prefix("bytes=")?
        .strip_suffix('-')?
        .parse()
        .ok()
}

/// The Hub's errors: a status and its `X-Error-Code`.
fn hub_error(status: u16, code: &str, commit: Option<&str>) -> ResponseTemplate {
    let template = ResponseTemplate::new(status)
        .insert_header("X-Error-Code", code)
        .set_body_json(json!({ "error": code }));
    match commit {
        Some(commit) => template.insert_header("X-Repo-Commit", commit),
        None => template,
    }
}

fn header(request: &Request, name: &str) -> Option<String> {
    request
        .headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

#[derive(Debug, Clone)]
struct HubRequest {
    method: String,
    path: String,
    query: String,
    range: Option<String>,
    authorization: Option<String>,
    accept_encoding: Option<String>,
}

fn hub_request(request: &Request) -> HubRequest {
    HubRequest {
        method: request.method.to_string(),
        path: request.url.path().to_owned(),
        query: request.url.query().unwrap_or_default().to_owned(),
        range: header(request, "range"),
        authorization: header(request, "authorization"),
        accept_encoding: header(request, "accept-encoding"),
    }
}

// ---------------------------------------------------------------- the storage host (raw)

/// Where an answer of the storage host waits until the test lets it go on (10 s at most, as the
/// Python fakes' gates).
#[derive(Clone, Default)]
struct Gate(Arc<(Mutex<GateState>, Condvar)>);

#[derive(Default)]
struct GateState {
    reached: bool,
    open: bool,
}

impl Gate {
    fn state(&self) -> MutexGuard<'_, GateState> {
        lock(&self.0.0)
    }

    fn open(&self) {
        self.state().open = true;
        self.0.1.notify_all();
    }

    fn is_reached(&self) -> bool {
        self.state().reached
    }

    /// The server's side: tells the test it is there, then waits for the gate to open.
    fn pass(&self) {
        let mut state = self.state();
        state.reached = true;
        drop(
            self.0
                .1
                .wait_timeout_while(state, Duration::from_secs(10), |state| !state.open)
                .expect("the gate's lock"),
        );
    }

    /// The test's side: returns once an answer waits at the gate.
    async fn reached(&self) {
        within(async {
            while !self.is_reached() {
                pause(5).await;
            }
        })
        .await;
    }
}

/// How the storage host answers one `GET`. The default answers it whole, from its range.
#[derive(Clone, Default)]
struct Step {
    ignore_range: bool,
    /// Closes the connection after this many bytes of the body.
    cut: Option<usize>,
    /// Waits at the gate once this many bytes of the body are sent.
    hold: Option<(usize, Gate)>,
    /// Sends the body this many bytes at a time, pausing after each.
    trickle: Option<(usize, Duration)>,
    /// Answers this status, with these headers and no body.
    status: Option<(u16, Vec<(String, String)>)>,
    /// Answers 200 with only the first bytes of the file, as if that were all of it.
    short: Option<usize>,
    /// Closes the connection without an answer.
    close: bool,
    /// Leaves the request unread, so that closing the connection resets it (a RST, not a FIN).
    reset: bool,
    /// Waits this long before any answer, then closes the connection without one.
    stall: Option<Duration>,
    /// Sends this many bytes of the body, then nothing for this long, then closes.
    stall_after: Option<(usize, Duration)>,
}

impl Step {
    #[must_use]
    fn ignoring_range(self) -> Self {
        Self {
            ignore_range: true,
            ..self
        }
    }

    fn cut_after(bytes: usize) -> Self {
        Self {
            cut: Some(bytes),
            ..Self::default()
        }
    }

    fn held_after(bytes: usize, gate: &Gate) -> Self {
        Self {
            hold: Some((bytes, gate.clone())),
            ..Self::default()
        }
    }

    fn trickling(chunk: usize, every: Duration) -> Self {
        Self {
            trickle: Some((chunk, every)),
            ..Self::default()
        }
    }

    fn status(code: u16) -> Self {
        Self::status_with(code, &[])
    }

    fn status_with(code: u16, headers: &[(&str, &str)]) -> Self {
        let headers = headers
            .iter()
            .map(|&(name, value)| (name.to_owned(), value.to_owned()))
            .collect();
        Self {
            status: Some((code, headers)),
            ..Self::default()
        }
    }

    fn short(bytes: usize) -> Self {
        Self {
            short: Some(bytes),
            ..Self::default()
        }
    }

    fn closed() -> Self {
        Self {
            close: true,
            ..Self::default()
        }
    }

    /// Resets the connection after this many bytes of the body.
    fn reset_after(bytes: usize) -> Self {
        Self {
            cut: Some(bytes),
            reset: true,
            ..Self::default()
        }
    }

    fn stalled(wait: Duration) -> Self {
        Self {
            stall: Some(wait),
            ..Self::default()
        }
    }

    fn stalled_after(bytes: usize, wait: Duration) -> Self {
        Self {
            stall_after: Some((bytes, wait)),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone)]
struct CdnRequest {
    method: String,
    path: String,
    range: Option<String>,
    authorization: Option<String>,
    at: Instant,
}

/// A storage host on its own threads: `GET /blobs/{blob}` answered by the scripted steps in
/// order, then whole.
struct Cdn {
    base: String,
    script: Arc<Mutex<VecDeque<Step>>>,
    log: Arc<Mutex<Vec<CdnRequest>>>,
}

impl Cdn {
    fn start(state: Arc<HubState>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
        let base = format!("http://{}", listener.local_addr().expect("an address"));
        let script = Arc::new(Mutex::new(VecDeque::new()));
        let log = Arc::new(Mutex::new(Vec::new()));
        let (shared_script, shared_log) = (Arc::clone(&script), Arc::clone(&log));
        std::thread::spawn(move || {
            for connection in listener.incoming().flatten() {
                let script = Arc::clone(&shared_script);
                let log = Arc::clone(&shared_log);
                let state = Arc::clone(&state);
                std::thread::spawn(move || serve_cdn(connection, &script, &log, &state));
            }
        });
        Self { base, script, log }
    }

    fn script(&self, steps: impl IntoIterator<Item = Step>) {
        lock(&self.script).extend(steps);
    }

    fn requests(&self) -> Vec<CdnRequest> {
        lock(&self.log).clone()
    }

    fn gets(&self) -> Vec<CdnRequest> {
        self.requests()
            .into_iter()
            .filter(|request| request.method == "GET")
            .collect()
    }

    fn ranges(&self) -> Vec<Option<String>> {
        self.gets()
            .into_iter()
            .map(|request| request.range)
            .collect()
    }
}

fn serve_cdn(
    mut connection: TcpStream,
    script: &Mutex<VecDeque<Step>>,
    log: &Mutex<Vec<CdnRequest>>,
    state: &HubState,
) {
    let Some((request, length)) = peek_head(&connection) else {
        return;
    };
    let step = if request.method == "GET" {
        lock(script).pop_front().unwrap_or_default()
    } else {
        Step::default()
    };
    if !step.reset && connection.read_exact(&mut vec![0; length]).is_err() {
        return;
    }
    let range = request.range.clone();
    let data = request
        .path
        .strip_prefix("/blobs/")
        .and_then(|blob| state.blob(blob));
    lock(log).push(request);
    // Write errors are the client's leaving: nothing to do.
    let _ = answer(&mut connection, &step, range.as_deref(), data.as_deref());
    if !step.reset {
        let _ = connection.shutdown(Shutdown::Both);
    }
    // A reset step drops the connection with its request unread: the system sends a RST.
}

/// The request's head, peeked (left in the socket), and its length.
fn peek_head(connection: &TcpStream) -> Option<(CdnRequest, usize)> {
    connection
        .set_read_timeout(Some(Duration::from_secs(10)))
        .ok()?;
    let mut buffer = vec![0_u8; 16 * 1024];
    let started = Instant::now();
    let end = loop {
        let seen = connection.peek(&mut buffer).ok()?;
        if seen == 0 || started.elapsed() > Duration::from_secs(10) {
            return None;
        }
        if let Some(end) = buffer[..seen]
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
        {
            break end;
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    let head = String::from_utf8_lossy(&buffer[..end]).into_owned();
    let mut start = head.split("\r\n").next()?.split(' ');
    let method = start.next()?.to_owned();
    let path = start.next()?.split('?').next()?.to_owned();
    let field = |wanted: &str| {
        head.split("\r\n")
            .skip(1)
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.trim().eq_ignore_ascii_case(wanted))
            .map(|(_, value)| value.trim().to_owned())
    };
    let request = CdnRequest {
        method,
        path,
        range: field("range"),
        authorization: field("authorization"),
        at: Instant::now(),
    };
    Some((request, end + 4))
}

fn answer(
    connection: &mut TcpStream,
    step: &Step,
    range: Option<&str>,
    data: Option<&[u8]>,
) -> std::io::Result<()> {
    if step.close {
        return Ok(());
    }
    if let Some(wait) = step.stall {
        std::thread::sleep(wait);
        return Ok(());
    }
    if let Some((code, headers)) = &step.status {
        return write_head(connection, *code, headers, 0);
    }
    let Some(data) = data else {
        return write_head(connection, 404, &[], 0);
    };
    let total = data.len();
    let (status, start, body) = match (step.short, range.and_then(range_start)) {
        (Some(bytes), _) => (200, 0, &data[..bytes.min(total)]),
        (None, Some(start)) if !step.ignore_range && start >= total => {
            let unsatisfiable = [("Content-Range".to_owned(), format!("bytes */{total}"))];
            return write_head(connection, 416, &unsatisfiable, 0);
        }
        (None, Some(start)) if !step.ignore_range => (206, start, &data[start..]),
        (None, _) => (200, 0, data),
    };
    let mut headers = vec![("Accept-Ranges".to_owned(), "bytes".to_owned())];
    if status == 206 {
        let last = total - 1;
        headers.push((
            "Content-Range".to_owned(),
            format!("bytes {start}-{last}/{total}"),
        ));
    }
    write_head(connection, status, &headers, body.len())?;
    send_body(connection, step, body)
}

fn write_head(
    connection: &mut TcpStream,
    status: u16,
    headers: &[(String, String)],
    length: usize,
) -> std::io::Result<()> {
    let mut head = format!("HTTP/1.1 {status} Status\r\n");
    for (name, value) in headers {
        write!(head, "{name}: {value}\r\n").expect("a String takes any text");
    }
    write!(
        head,
        "Content-Length: {length}\r\nContent-Type: application/octet-stream\r\n\
         Connection: close\r\n\r\n"
    )
    .expect("a String takes any text");
    connection.write_all(head.as_bytes())?;
    connection.flush()
}

fn send_body(connection: &mut TcpStream, step: &Step, body: &[u8]) -> std::io::Result<()> {
    let end = step.cut.map_or(body.len(), |cut| cut.min(body.len()));
    let chunk = step.trickle.map_or(body.len(), |(chunk, _)| chunk).max(1);
    let mut hold = step.hold.clone();
    let mut sent = 0;
    loop {
        if let Some((at, gate)) = &hold
            && sent >= *at
        {
            connection.flush()?;
            gate.pass();
            hold = None;
        }
        if let Some((at, wait)) = step.stall_after
            && sent >= at
        {
            connection.flush()?;
            std::thread::sleep(wait);
            return Ok(());
        }
        if sent >= end {
            return Ok(());
        }
        let mut next = (sent + chunk).min(end);
        if let Some((at, _)) = &hold {
            next = next.min(*at);
        }
        if let Some((at, _)) = step.stall_after {
            next = next.min(at);
        }
        connection.write_all(&body[sent..next])?;
        connection.flush()?;
        sent = next;
        if let Some((_, every)) = step.trickle {
            std::thread::sleep(every);
        }
    }
}

/// Each two requests at least this many seconds apart.
fn assert_apart(requests: &[CdnRequest], seconds: &[u64]) {
    assert_eq!(requests.len(), seconds.len() + 1, "{requests:?}");
    for (pair, &wait) in requests.windows(2).zip(seconds) {
        let gap = pair[1].at.duration_since(pair[0].at);
        assert!(
            gap >= Duration::from_secs(wait),
            "{gap:?} between two tries, not {wait} s"
        );
    }
}

// ---------------------------------------------------------------- the fixture

struct Fixture {
    _dir: TempDir,
    cache: PathBuf,
    state: Arc<HubState>,
    server: MockServer,
    prefix: String,
    cdn: Cdn,
}

impl Fixture {
    /// The Hub serves every file itself.
    async fn serving(repos: &[HubRepo]) -> Self {
        Self::start(repos, false, "").await
    }

    /// The Hub redirects LFS files to the storage host.
    async fn redirecting(repos: &[HubRepo]) -> Self {
        Self::start(repos, true, "").await
    }

    async fn start(repos: &[HubRepo], redirect: bool, prefix: &str) -> Self {
        let dir = TempDir::new().expect("a temporary folder");
        let state = Arc::new(HubState::default());
        for repo in repos {
            state.publish(repo.clone());
        }
        let cdn = Cdn::start(Arc::clone(&state));
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(HubResponder {
                state: Arc::clone(&state),
                prefix: prefix.to_owned(),
                cdn: redirect.then(|| cdn.base.clone()),
            })
            .mount(&server)
            .await;
        Self {
            cache: dir.path().join("hub"),
            _dir: dir,
            state,
            server,
            prefix: prefix.to_owned(),
            cdn,
        }
    }

    fn endpoint(&self) -> Url {
        Url::parse(&format!("{}{}", self.server.uri(), self.prefix)).expect("the Hub's URL")
    }

    fn hub(&self) -> Hub {
        Hub {
            endpoint: self.endpoint(),
            token: None,
        }
    }

    fn hub_with_token(&self) -> Hub {
        Hub {
            endpoint: self.endpoint(),
            token: Some(Secret::new(TOKEN.to_owned())),
        }
    }

    /// Model files on this Hub, with whisper.cpp's repository as one of single files.
    fn files(&self, resume: bool) -> Arc<HfModelFiles> {
        Arc::new(HfModelFiles::new(
            self.cache.clone(),
            single_file_repos(),
            self.hub(),
            resume,
        ))
    }

    fn repo(&self, folder: &str) -> PathBuf {
        self.cache.join(folder)
    }

    fn file(&self, repo_id: &str, name: &str) -> HubFile {
        lock(&self.state.repos)[repo_id].file(name).clone()
    }

    fn publish(&self, repo: HubRepo) {
        self.state.publish(repo);
    }

    fn delay_info(&self, delay: Duration) {
        *lock(&self.state.info_delay) = delay;
    }

    async fn requests(&self) -> Vec<HubRequest> {
        self.server
            .received_requests()
            .await
            .expect("wiremock records requests")
            .iter()
            .map(hub_request)
            .collect()
    }

    /// The Hub's `HEAD` and `GET` of files (`/resolve/`, and the `resolve-cache` a redirect
    /// leads to).
    async fn resolves(&self) -> Vec<HubRequest> {
        self.requests()
            .await
            .into_iter()
            .filter(|request| request.path.contains("/resolve"))
            .collect()
    }

    /// The Hub's `GET` of files' bytes.
    async fn file_gets(&self) -> Vec<HubRequest> {
        self.resolves()
            .await
            .into_iter()
            .filter(|request| request.method == "GET")
            .collect()
    }

    /// `hf_download::download` into this cache, from this Hub, with no token.
    async fn fetch(&self, model_id: &str) -> Result<(), DownloadError> {
        self.fetch_with(&self.hub(), model_id, &CancellationToken::new(), |_| {})
            .await
    }

    async fn fetch_with(
        &self,
        hub: &Hub,
        model_id: &str,
        cancel: &CancellationToken,
        progress: impl Fn(u64) + Send + Sync + 'static,
    ) -> Result<(), DownloadError> {
        std::fs::create_dir_all(&self.cache).expect("the cache folder");
        Box::pin(hf_download::download(
            &http(),
            hub,
            &self.cache,
            model_id,
            cancel,
            progress,
        ))
        .await
    }
}

/// The values a download's progress was called with.
fn recorder() -> (Arc<Mutex<Vec<u64>>>, impl Fn(u64) + Send + Sync + 'static) {
    let values = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&values);
    (values, move |done| lock(&log).push(done))
}

fn start(files: &Arc<HfModelFiles>, model_id: &str) -> JoinHandle<Result<(), DownloadFailure>> {
    let files = Arc::clone(files);
    let model_id = model_id.to_owned();
    tokio::spawn(async move { files.download(&model_id).await })
}

async fn finish(download: JoinHandle<Result<(), DownloadFailure>>) -> Result<(), DownloadFailure> {
    within(download).await.expect("the download did not panic")
}

/// The error a download was refused with.
fn refusal(result: Result<(), DownloadFailure>) -> SpeechSettingsError {
    match result {
        Err(DownloadFailure::Settings(error)) => error,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// A download whose first `GET` the storage host holds after `at` bytes, once it is held.
async fn held(
    fixture: &Fixture,
    files: &Arc<HfModelFiles>,
    model_id: &str,
    at: usize,
) -> (JoinHandle<Result<(), DownloadFailure>>, Gate) {
    let gate = Gate::default();
    fixture.cdn.script([Step::held_after(at, &gate)]);
    let download = start(files, model_id);
    gate.reached().await;
    (download, gate)
}

/// The first progress reading with at least `at_least` bytes done.
async fn until_done(files: &HfModelFiles, at_least: usize) -> DownloadProgress {
    let at_least = as_i64(at_least);
    within(async {
        loop {
            if let Some((_, progress)) = files.progress()
                && progress.done_bytes >= at_least
            {
                return progress;
            }
            pause(5).await;
        }
    })
    .await
}

/// Every progress reading with `total` known, until the download ends.
async fn watch(
    files: &HfModelFiles,
    download: &JoinHandle<Result<(), DownloadFailure>>,
    total: usize,
) -> Vec<i64> {
    let total = Some(as_i64(total));
    within(async {
        let mut seen = Vec::new();
        while !download.is_finished() {
            if let Some((_, progress)) = files.progress()
                && progress.total_bytes == total
            {
                seen.push(progress.done_bytes);
            }
            pause(5).await;
        }
        seen
    })
    .await
}

// ---------------------------------------------------------------- folders as Python builds them

/// `make_repo`: 10-byte blobs, `refs/main`, and an empty marker when `marked`.
fn make_repo(cache: &Path, model_id: &str, blobs: &[&str], marked: bool) -> PathBuf {
    let repo = cache.join(format!("models--{}", model_id.replace('/', "--")));
    std::fs::create_dir_all(repo.join("blobs")).expect("blobs");
    for name in blobs {
        std::fs::write(repo.join("blobs").join(name), b"xxxxxxxxxx").expect("a blob");
    }
    std::fs::create_dir_all(repo.join("refs")).expect("refs");
    std::fs::write(repo.join("refs/main"), "0".repeat(40)).expect("refs/main");
    if marked {
        std::fs::write(repo.join(DOWNLOADING_MARKER), b"").expect("the marker");
    }
    repo
}

/// `link`: `snapshots/<revision>/<file>` to `../../blobs/<etag>`, a 10-byte blob, as
/// `huggingface_hub` writes them; dangling for `None`.
fn link(repo: &Path, revision: &str, file: &str, etag: Option<&str>) {
    let snapshot = repo.join("snapshots").join(revision);
    std::fs::create_dir_all(&snapshot).expect("a snapshot");
    symlink(
        &format!("../../blobs/{}", etag.unwrap_or("missing")),
        &snapshot.join(file),
    );
    if let Some(etag) = etag {
        std::fs::create_dir_all(repo.join("blobs")).expect("blobs");
        std::fs::write(repo.join("blobs").join(etag), b"xxxxxxxxxx").expect("a blob");
    }
}

/// whisper.cpp's folder with `refs/main` at `r2`, and these `(revision, file, blob)` links.
fn ggml_repo(cache: &Path, files: &[(&str, &str, Option<&str>)]) -> PathBuf {
    let repo = cache.join(GGML_REPO);
    std::fs::create_dir_all(repo.join("refs")).expect("refs");
    std::fs::write(repo.join("refs/main"), "r2").expect("refs/main");
    for &(revision, file, etag) in files {
        link(&repo, revision, file, etag);
    }
    repo
}

/// Kokoro as `huggingface_hub` leaves it: its files linked in the snapshot `refs/main` names.
fn kokoro_repo(cache: &Path, files: &[(&str, Option<&str>)], refs: bool) -> PathBuf {
    let repo = cache.join(KOKORO_REPO);
    std::fs::create_dir_all(repo.join("refs")).expect("refs");
    if refs {
        std::fs::write(repo.join("refs/main"), REV).expect("refs/main");
    }
    for &(file, etag) in files {
        link(&repo, REV, file, etag);
    }
    repo
}

fn mark(repo: &Path, model_id: &str) {
    std::fs::create_dir_all(repo).expect("the repository's folder");
    std::fs::write(repo.join(DOWNLOADING_MARKER), model_id).expect("the marker");
}

fn partial_of(repo: &Path, file: &HubFile) -> PathBuf {
    repo.join("blobs").join(format!("{}.incomplete", file.blob))
}

/// What an earlier attempt left of `file`: its first `len` bytes, where the downloader appends.
fn write_partial(repo: &Path, file: &HubFile, len: usize) -> PathBuf {
    std::fs::create_dir_all(repo.join("blobs")).expect("blobs");
    let partial = partial_of(repo, file);
    std::fs::write(&partial, &file.data[..len]).expect("a partial blob");
    partial
}

/// Dates every entry of `repo` (links themselves included) back `seconds`, as Python's
/// `gone_quiet` does with `os.utime(..., follow_symlinks=False)`.
#[cfg(target_os = "linux")]
fn gone_quiet(repo: &Path, seconds: u64) -> PathBuf {
    fn entries(folder: &Path, paths: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(folder).expect("a folder") {
            let path = entry.expect("an entry").path();
            paths.push(path.clone());
            if std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_dir()) {
                entries(&path, paths);
            }
        }
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after 1970")
        .as_secs();
    let mut paths = vec![repo.to_path_buf()];
    entries(repo, &mut paths);
    let status = Command::new("touch")
        .arg("-h")
        .arg("-d")
        .arg(format!("@{}", now - seconds))
        .args(&paths)
        .status()
        .expect("touch runs");
    assert!(status.success(), "touch failed");
    repo.to_path_buf()
}

/// Older than `cleanup` waits for.
#[cfg(target_os = "linux")]
fn stale() -> u64 {
    STALE_AFTER_S + 60
}

// ---------------------------------------------------------------- trees

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    path: String,
    kind: String,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(default)]
    text: Option<String>,
}

/// Every entry under `root`, sorted by POSIX path, as the recorder lists them.
fn tree(root: &Path) -> Vec<Entry> {
    let mut entries = Vec::new();
    walk(root, root, &mut entries);
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    entries
}

fn walk(root: &Path, folder: &Path, entries: &mut Vec<Entry>) {
    let Ok(listing) = std::fs::read_dir(folder) else {
        return;
    };
    for item in listing {
        let path = item.expect("a folder entry").path();
        let relative = posix(path.strip_prefix(root).expect("under the root"));
        let metadata = std::fs::symlink_metadata(&path).expect("an entry's metadata");
        let entry = if metadata.is_symlink() {
            let target = std::fs::read_link(&path).expect("a link's target");
            Entry {
                target: Some(posix(&target)),
                ..entry(relative, "symlink")
            }
        } else if metadata.is_dir() {
            walk(root, &path, entries);
            entry(relative, "dir")
        } else {
            let data = read(&path);
            Entry {
                size: Some(as_u64(data.len())),
                sha256: Some(sha256_hex(&data)),
                text: text_of(&data),
                ..entry(relative, "file")
            }
        };
        entries.push(entry);
    }
}

fn entry(path: String, kind: &str) -> Entry {
    Entry {
        path,
        kind: kind.to_owned(),
        target: None,
        size: None,
        sha256: None,
        text: None,
    }
}

fn posix(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// The recorder's rule: short printable ASCII is kept as text.
fn text_of(data: &[u8]) -> Option<String> {
    let printable =
        data.len() <= 1024 && data.iter().all(|&byte| matches!(byte, 9 | 10 | 32..=126));
    printable.then(|| String::from_utf8(data.to_vec()).expect("ASCII"))
}

// ---------------------------------------------------------------- the golden

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Golden {
    huggingface_hub: String,
    marker: String,
    single_file_repos: Vec<String>,
    ids: Vec<String>,
    hub: BTreeMap<String, GoldenRepo>,
    downloads: BTreeMap<String, GoldenDownload>,
    layouts: BTreeMap<String, Readings>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GoldenRepo {
    commit: String,
    files: BTreeMap<String, GoldenFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GoldenFile {
    hex: String,
    sha256: String,
    size: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GoldenDownload {
    models: Vec<String>,
    resumable: bool,
    symlinks: bool,
    tree: Vec<Entry>,
    scan: Vec<Value>,
    answers: Answers,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Readings {
    tree: Vec<Entry>,
    scan: Vec<Value>,
    answers: Answers,
}

/// What `HfModelFiles` answers about a folder.
#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Answers {
    present: Vec<String>,
    incomplete: Vec<String>,
    snapshot_path: BTreeMap<String, Option<String>>,
    snapshot_dir: BTreeMap<String, Option<String>>,
}

fn golden() -> &'static Golden {
    static PARSED: LazyLock<Golden> =
        LazyLock::new(|| serde_json::from_str(GOLDEN).expect("model_files.json parses"));
    &PARSED
}

/// The golden's Hub, as the local Hub of the recorder served it.
fn golden_repos(golden: &Golden) -> Vec<HubRepo> {
    golden
        .hub
        .iter()
        .map(|(id, repo)| {
            let files = repo
                .files
                .iter()
                .map(|(name, file)| HubFile::lfs(name, unhex(&file.hex)))
                .collect();
            HubRepo::new(id, &repo.commit, files)
        })
        .collect()
}

fn golden_single_file_repos(golden: &Golden) -> BTreeSet<String> {
    golden.single_file_repos.iter().cloned().collect()
}

/// Lays out `entries` under `cache`: a file's bytes are its text, or the hub file with its
/// SHA-256.
fn build(cache: &Path, entries: &[Entry], golden: &Golden) {
    std::fs::create_dir_all(cache).expect("the cache folder");
    for entry in entries {
        let path = cache.join(&entry.path);
        match entry.kind.as_str() {
            "dir" => std::fs::create_dir_all(&path).expect("a folder"),
            "symlink" => symlink(entry.target.as_deref().expect("a target"), &path),
            "file" => std::fs::write(&path, contents(entry, golden)).expect("a file"),
            other => panic!("an entry of kind {other}"),
        }
    }
}

fn contents(entry: &Entry, golden: &Golden) -> Vec<u8> {
    if let Some(text) = &entry.text {
        return text.clone().into_bytes();
    }
    let sha256 = entry.sha256.as_deref().expect("a file's SHA-256");
    golden
        .hub
        .values()
        .flat_map(|repo| repo.files.values())
        .find(|file| file.sha256 == sha256)
        .map_or_else(
            || panic!("no hub file holds {}", entry.path),
            |file| unhex(&file.hex),
        )
}

async fn read_back(files: &HfModelFiles, model_ids: &[String]) -> Answers {
    let mut snapshot_path = BTreeMap::new();
    let mut snapshot_dir = BTreeMap::new();
    for model_id in model_ids {
        snapshot_path.insert(model_id.clone(), files.snapshot_path(model_id).await);
        snapshot_dir.insert(model_id.clone(), files.snapshot_dir(model_id).await);
    }
    Answers {
        present: files.present(model_ids).await.into_iter().collect(),
        incomplete: files.incomplete().await.into_iter().collect(),
        snapshot_path,
        snapshot_dir,
    }
}

/// Every file `scan_cache_dir` listed in Python's folder is in `cache`, the same size, and a
/// link to the blob it named.
fn assert_scanned(cache: &Path, scan: &[Value], name: &str) {
    let files = scan
        .iter()
        .flat_map(|folder| folder["revisions"].as_array().into_iter().flatten())
        .flat_map(|revision| revision["files"].as_array().into_iter().flatten());
    for file in files {
        let path = cache.join(file["file_path"].as_str().expect("a file path"));
        let blob = cache.join(file["blob_path"].as_str().expect("a blob path"));
        assert_eq!(
            Some(size(&path)),
            file["size_on_disk"].as_u64(),
            "{name}: {}",
            path.display()
        );
        assert_eq!(
            path.canonicalize().expect("a file"),
            blob.canonicalize().expect("a blob"),
            "{name}: {}",
            path.display()
        );
    }
}

#[test]
fn the_golden_was_recorded_from_huggingface_hub_2_2_0() {
    let golden = golden();
    assert_eq!(golden.huggingface_hub, "2.2.0");
    assert_eq!(golden.marker, DOWNLOADING_MARKER);
    assert_eq!(golden.single_file_repos, [GGML]);
    for repo in golden.hub.values() {
        for file in repo.files.values() {
            let data = unhex(&file.hex);
            assert_eq!(data.len(), file.size);
            assert_eq!(sha256_hex(&data), file.sha256);
        }
    }
}

#[tokio::test]
async fn golden_layouts_read_as_python_reads_them() {
    let golden = golden();
    assert!(golden.layouts.len() >= 20);
    for (name, layout) in &golden.layouts {
        let (_dir, cache) = folder();
        build(&cache, &layout.tree, golden);

        let files = HfModelFiles::new(
            cache.clone(),
            golden_single_file_repos(golden),
            unused_hub(),
            false,
        );

        assert_eq!(
            tree(&cache),
            layout.tree,
            "{name}: building it changed the folder"
        );
        assert_scanned(&cache, &layout.scan, name);
        assert_eq!(
            read_back(&files, &golden.ids).await,
            layout.answers,
            "{name}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn golden_downloads_lay_out_the_cache_as_the_python_worker_did() {
    // Python's resumable worker, with symlinks: the Rust downloader writes the same folder, so
    // `scan_cache_dir` reads it as it read Python's.
    let golden = golden();
    let fixture = Fixture::serving(&golden_repos(golden)).await;
    let laid_out = golden
        .downloads
        .iter()
        .filter(|(_, download)| download.resumable && download.symlinks);
    for (name, download) in laid_out {
        let (_dir, cache) = folder();
        std::fs::create_dir_all(&cache).expect("the cache folder");
        for model_id in &download.models {
            Box::pin(hf_download::download(
                &http(),
                &fixture.hub(),
                &cache,
                model_id,
                &CancellationToken::new(),
                |_| {},
            ))
            .await
            .unwrap_or_else(|error| panic!("{name}: {model_id}: {error:?}"));
        }

        assert_eq!(tree(&cache), download.tree, "{name}");
        assert_scanned(&cache, &download.scan, name);
        let files = HfModelFiles::new(
            cache.clone(),
            golden_single_file_repos(golden),
            unused_hub(),
            false,
        );
        assert_eq!(
            read_back(&files, &golden.ids).await,
            download.answers,
            "{name}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn golden_moved_blobs_are_complete_and_never_fetched_again() {
    // Windows without developer mode: huggingface_hub moved each new blob into the snapshot.
    // The models are present, a download fetches no file, and a delete removes them.
    let golden = golden();
    let moved = golden
        .downloads
        .iter()
        .filter(|(_, download)| !download.symlinks);
    for (name, download) in moved {
        let fixture = Fixture::serving(&golden_repos(golden)).await;
        build(&fixture.cache, &download.tree, golden);
        let files = Arc::new(HfModelFiles::new(
            fixture.cache.clone(),
            golden_single_file_repos(golden),
            fixture.hub(),
            true,
        ));
        assert_eq!(
            read_back(&files, &golden.ids).await,
            download.answers,
            "{name}"
        );

        for model_id in &download.models {
            files
                .download(model_id)
                .await
                .unwrap_or_else(|error| panic!("{name}: {error:?}"));
        }

        assert_eq!(
            fixture.resolves().await.len(),
            0,
            "{name}: a file was fetched again"
        );
        assert_eq!(tree(&fixture.cache), download.tree, "{name}");
        for model_id in &download.models {
            files.delete(model_id).await.expect("the delete");
            assert!(
                files
                    .present(std::slice::from_ref(model_id))
                    .await
                    .is_empty(),
                "{name}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn golden_a_snapshot_download_folder_is_never_fetched_again() {
    // Docker's worker filled the folder with `snapshot_download` (its `.locks`, `CACHEDIR.TAG`
    // and `trees` included): complete for the Rust downloader, which fetches no file.
    let golden = golden();
    let download = &golden.downloads["snapshot_download"];
    assert!(!download.resumable);
    let fixture = Fixture::serving(&golden_repos(golden)).await;
    build(&fixture.cache, &download.tree, golden);
    let files = HfModelFiles::new(
        fixture.cache.clone(),
        golden_single_file_repos(golden),
        fixture.hub(),
        false,
    );
    assert_eq!(read_back(&files, &golden.ids).await, download.answers);

    for model_id in &download.models {
        files
            .download(model_id)
            .await
            .expect("a download of a complete model");
    }

    assert_eq!(
        fixture.resolves().await.len(),
        0,
        "a file was fetched again"
    );
    assert_eq!(tree(&fixture.cache), download.tree);
}

// ---------------------------------------------------------------- the Hub and its token

const CHILD: &str = "VT_MODEL_FILES_CHILD";
const HUB_VARIABLES: [&str; 5] = [
    "HF_ENDPOINT",
    "HF_TOKEN",
    "HUGGING_FACE_HUB_TOKEN",
    "HF_HUB_OFFLINE",
    "HF_HUB_DISABLE_IMPLICIT_TOKEN",
];
const PROXY_VARIABLES: [&str; 8] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
];

fn is_child() -> bool {
    std::env::var_os(CHILD).is_some()
}

/// Runs the ignored test `test` of this binary in a child process with `variables` set, and no
/// Hugging Face or proxy variables but these (and an empty `HF_HOME`). It must run and pass.
fn in_child(test: &str, variables: &[(&str, String)]) {
    let home = TempDir::new().expect("a temporary folder");
    let mut command = Command::new(std::env::current_exe().expect("the test binary"));
    command.args([test, "--exact", "--ignored", "--test-threads=1"]);
    command.env_remove("RUST_MIN_STACK");
    for name in HUB_VARIABLES.iter().chain(&PROXY_VARIABLES) {
        command.env_remove(name);
    }
    command.env(CHILD, "1").env("HF_HOME", home.path()).envs(
        variables
            .iter()
            .map(|(name, value)| (*name, value.as_str())),
    );

    let output = command.output().expect("the test binary runs");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "{test} failed in a child process:\n{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("1 passed"),
        "{test} did not run in the child process:\n{stdout}"
    );
}

#[test]
fn hub_from_env_defaults_to_huggingface_co_without_a_token() {
    in_child("child_hub_defaults", &[]);
}

#[test]
#[ignore = "run by hub_from_env_defaults_to_huggingface_co_without_a_token, in a child process"]
fn child_hub_defaults() {
    if !is_child() {
        return;
    }
    let hub = Hub::from_env().expect("the default endpoint");
    assert_eq!(
        hub.endpoint.as_str().trim_end_matches('/'),
        "https://huggingface.co"
    );
    assert!(hub.token.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn hub_from_env_reads_hf_endpoint_and_hf_token() {
    // `HF_ENDPOINT` loses its final slashes and keeps its path; `HF_TOKEN` loses its
    // whitespace and line breaks (`_clean_token`).
    let fixture = Fixture::start(&[model_repo()], false, "/mirror").await;
    let variables = [
        ("HF_ENDPOINT", format!("{}/mirror//", fixture.server.uri())),
        ("HF_TOKEN", format!(" \t{TOKEN}\r\n")),
    ];

    tokio::task::spawn_blocking(move || {
        in_child("child_downloads_from_the_environments_hub", &variables);
    })
    .await
    .expect("the child ran");

    let requests = fixture.requests().await;
    let resolve = format!("/mirror/{MODEL}/resolve/{REV}/{MODEL_FILE}");
    assert!(
        requests.iter().any(|request| request.path == resolve),
        "{requests:?}"
    );
    let bearer = format!("Bearer {TOKEN}");
    for request in &requests {
        assert!(request.path.starts_with("/mirror/") && !request.path.starts_with("/mirror//"));
        assert_eq!(
            request.authorization.as_deref(),
            Some(bearer.as_str()),
            "{request:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_hf_token_is_no_token() {
    let fixture = Fixture::serving(&[model_repo()]).await;
    let variables = [
        ("HF_ENDPOINT", fixture.server.uri()),
        ("HF_TOKEN", String::new()),
    ];

    tokio::task::spawn_blocking(move || {
        in_child("child_downloads_from_the_environments_hub", &variables);
    })
    .await
    .expect("the child ran");

    let requests = fixture.requests().await;
    assert!(!requests.is_empty());
    assert!(
        requests
            .iter()
            .all(|request| request.authorization.is_none()),
        "{requests:?}"
    );
}

#[tokio::test]
#[ignore = "run by hub_from_env_reads_hf_endpoint_and_hf_token, in a child process"]
async fn child_downloads_from_the_environments_hub() {
    if !is_child() {
        return;
    }
    let (_dir, cache) = folder();
    let hub = Hub::from_env().expect("the environment's endpoint");
    let files = HfModelFiles::new(cache, BTreeSet::new(), hub, false);

    files
        .download(MODEL)
        .await
        .expect("a download from the environment's Hub");
}

#[test]
fn hub_debug_never_shows_the_token() {
    let hub = Hub {
        endpoint: Url::parse("http://127.0.0.1:9").expect("a URL"),
        token: Some(Secret::new(TOKEN.to_owned())),
    };

    assert!(!format!("{hub:?}").contains(TOKEN));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_endpoint_with_a_path_keeps_it() {
    // A mirror under a path, as `HF_ENDPOINT` may name one: every URL starts with it.
    for written in ["/mirror", "/mirror/"] {
        let fixture = Fixture::start(&[model_repo()], false, "/mirror").await;
        let endpoint = Url::parse(&format!("{}{written}", fixture.server.uri())).expect("a URL");
        let hub = Hub {
            endpoint,
            token: None,
        };
        let files = HfModelFiles::new(fixture.cache.clone(), single_file_repos(), hub, false);

        files.download(MODEL).await.expect("the download");

        let requests = fixture.requests().await;
        assert!(
            requests
                .iter()
                .all(|request| request.path.starts_with("/mirror/")
                    && !request.path.starts_with("/mirror//")),
            "{written}: {requests:?}"
        );
        assert_eq!(files.present(&ids(&[MODEL])).await, set(&[MODEL]));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_token_goes_to_the_hub_and_never_to_the_storage_host() {
    // `test_a_token_is_not_sent_to_the_cdn`: a signed storage URL gets no Hugging Face
    // credential, and the `HEAD` follows no redirect there.
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    let files = HfModelFiles::new(
        fixture.cache.clone(),
        single_file_repos(),
        fixture.hub_with_token(),
        false,
    );

    files.download(MODEL).await.expect("the download");

    let bearer = format!("Bearer {TOKEN}");
    let hub = fixture.requests().await;
    assert!(
        hub.iter()
            .any(|request| request.path.starts_with("/api/models/"))
    );
    assert!(hub.iter().any(|request| request.method == "HEAD"));
    for request in &hub {
        assert_eq!(
            request.authorization.as_deref(),
            Some(bearer.as_str()),
            "{request:?}"
        );
    }
    let storage = fixture.cdn.requests();
    assert_eq!(storage.len(), 1, "{storage:?}");
    assert_eq!(storage[0].method, "GET");
    assert_eq!(storage[0].authorization, None);
    let file = fixture.file(MODEL, MODEL_FILE);
    assert_eq!(
        read(&fixture.repo(REPO).join("blobs").join(&file.blob)),
        file.data
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_token_goes_with_a_file_the_hub_serves_itself() {
    let fixture = Fixture::serving(&[model_repo()]).await;

    fixture
        .fetch_with(
            &fixture.hub_with_token(),
            MODEL,
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .expect("the download");

    let gets = fixture.file_gets().await;
    assert_eq!(gets.len(), 1);
    assert_eq!(gets[0].authorization, Some(format!("Bearer {TOKEN}")));
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_token_no_authorization_is_sent() {
    let fixture = Fixture::redirecting(&[model_repo()]).await;

    fixture
        .files(false)
        .download(MODEL)
        .await
        .expect("the download");

    assert!(
        fixture
            .requests()
            .await
            .iter()
            .all(|request| request.authorization.is_none())
    );
    assert!(
        fixture
            .cdn
            .requests()
            .iter()
            .all(|request| request.authorization.is_none())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_request_never_shows_the_token() {
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    let files = Arc::new(HfModelFiles::new(
        fixture.cache.clone(),
        single_file_repos(),
        fixture.hub_with_token(),
        false,
    ));

    let unknown = refusal(files.download("org/unknown").await);
    fixture.cdn.script([Step::status(403)]);
    let refused = refusal(files.download(MODEL).await);

    assert_eq!(unknown.status, 502);
    assert!(
        unknown
            .message
            .starts_with("Could not get the size of org/unknown from Hugging Face: ")
    );
    assert_eq!(refused.status, 502);
    assert!(refused.message.starts_with("Downloading org/m failed: "));
    for message in [&unknown.message, &refused.message] {
        assert!(!message.contains(TOKEN), "{message}");
    }
}

// ---------------------------------------------------------------- the HEAD and the GET

#[tokio::test(flavor = "multi_thread")]
async fn downloads_a_whole_repository_into_the_cache_layout() {
    // `test_worker_downloads_a_whole_repository_with_resume`.
    let fixture = Fixture::serving(&[kokoro_hub()]).await;
    let (values, progress) = recorder();

    fixture
        .fetch_with(&fixture.hub(), KOKORO, &CancellationToken::new(), progress)
        .await
        .expect("the download");

    let repo = fixture.repo(KOKORO_REPO);
    let model = fixture.file(KOKORO, KOKORO_MODEL);
    let mmproj = fixture.file(KOKORO, KOKORO_MMPROJ);
    for file in [&model, &mmproj] {
        let pointer = repo.join("snapshots").join(REV).join(&file.name);
        assert_eq!(
            std::fs::read_link(&pointer).expect("a link"),
            Path::new("../../blobs").join(&file.blob)
        );
        assert_eq!(read(&pointer), file.data);
    }
    assert_eq!(read_text(&repo.join("refs/main")), REV);
    assert_eq!(incompletes(&repo), NONE);
    let gets = fixture.file_gets().await;
    assert_eq!(gets.len(), 2);
    assert!(gets.iter().all(|request| request.range.is_none()));
    let total = as_u64(KOKORO_MODEL_SIZE + KOKORO_MMPROJ_SIZE);
    let values = lock(&values).clone();
    assert!(
        values.is_sorted() && values.iter().all(|&done| done <= total),
        "{values:?}"
    );
    assert_eq!(values.last(), Some(&total));

    fixture.fetch(KOKORO).await.expect("again");

    assert_eq!(
        fixture.resolves().await.len(),
        4,
        "complete: no HEAD, no GET"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_head_asks_for_identity_at_the_commit_and_takes_the_linked_etag() {
    let fixture = Fixture::serving(&[model_repo()]).await;

    fixture.fetch(MODEL).await.expect("the download");

    let heads: Vec<HubRequest> = fixture
        .requests()
        .await
        .into_iter()
        .filter(|request| request.method == "HEAD")
        .collect();
    assert_eq!(heads.len(), 1);
    assert_eq!(
        heads[0].path,
        format!("/{MODEL}/resolve/{REV}/{MODEL_FILE}")
    );
    assert_eq!(heads[0].accept_encoding.as_deref(), Some("identity"));
    // `ETag` is the pointer's git id, `X-Linked-Etag` the file's SHA-256: the blob is the latter.
    assert_eq!(
        blob_names(&fixture.repo(REPO)),
        [fixture.file(MODEL, MODEL_FILE).blob]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_weak_etag_loses_its_prefix_and_its_quotes() {
    let mut file = HubFile::in_git("config.json", b"{}".to_vec());
    file.etag = format!("W/\"{}\"", file.blob);
    let fixture = Fixture::serving(&[HubRepo::new(MODEL, REV, vec![file.clone()])]).await;

    fixture.fetch(MODEL).await.expect("the download");

    assert_eq!(blob_names(&fixture.repo(REPO)), [file.blob]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_kept_in_git_is_named_by_its_etag_and_sized_by_its_content_length() {
    // No linked headers: the `ETag` (a git id, not a SHA-256, so never hashed) names the blob,
    // and the `HEAD`'s Content-Length is the size: a partial that long needs no `GET`.
    let file = HubFile::in_git("config.json", pattern(7, 300));
    let fixture = Fixture::serving(&[HubRepo::new(MODEL, REV, vec![file.clone()])]).await;
    let partial = write_partial(&fixture.repo(REPO), &file, 300);

    fixture.fetch(MODEL).await.expect("the download");

    assert!(fixture.file_gets().await.is_empty());
    assert!(!partial.exists());
    assert_eq!(
        read(&fixture.repo(REPO).join("blobs").join(&file.blob)),
        file.data
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_redirects_content_length_is_never_the_size() {
    // No `X-Linked-Size`: the 302's own Content-Length (its text's) is not the file's.
    let mut file = HubFile::lfs(MODEL_FILE, pattern(1, TOTAL));
    file.linked = Some((format!("\"{}\"", file.blob), None));
    let fixture = Fixture::redirecting(&[HubRepo::new(MODEL, REV, vec![file.clone()])]).await;

    fixture.fetch(MODEL).await.expect("the download");

    assert_eq!(
        read(&fixture.repo(REPO).join("blobs").join(&file.blob)),
        file.data
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_head_follows_a_relative_redirect_and_the_token_goes_with_it() {
    let fixture = Fixture::serving(&[model_repo()]).await;
    let resolve = format!("/{MODEL}/resolve/{REV}/{MODEL_FILE}");
    let moved = format!("/api/resolve-cache/models/{MODEL}/{REV}/{MODEL_FILE}");
    Mock::given(method("HEAD"))
        .and(path(resolve.as_str()))
        .respond_with(ResponseTemplate::new(307).insert_header("Location", moved.as_str()))
        .with_priority(1)
        .mount(&fixture.server)
        .await;

    fixture
        .fetch_with(
            &fixture.hub_with_token(),
            MODEL,
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .expect("the download");

    let seen: Vec<(String, String)> = fixture
        .resolves()
        .await
        .into_iter()
        .map(|request| (request.method, request.path))
        .collect();
    let expected = [("HEAD", &resolve), ("HEAD", &moved), ("GET", &moved)]
        .map(|(verb, at)| (verb.to_owned(), at.clone()));
    assert_eq!(seen, expected);
    let gets = fixture.file_gets().await;
    assert_eq!(gets[0].authorization, Some(format!("Bearer {TOKEN}")));
    let file = fixture.file(MODEL, MODEL_FILE);
    assert_eq!(
        read(&fixture.repo(REPO).join("blobs").join(&file.blob)),
        file.data
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn resumes_a_partial_blob_with_a_range() {
    // `test_worker_resumes_a_partial_blob`.
    let fixture = Fixture::serving(&[ggml_hub()]).await;
    let base = fixture.file(GGML, BASE_FILE);
    let repo = fixture.repo(GGML_REPO);
    let half = base.data.len() / 2;
    write_partial(&repo, &base, half);
    let (values, progress) = recorder();

    fixture
        .fetch_with(&fixture.hub(), BASE, &CancellationToken::new(), progress)
        .await
        .expect("the download");

    let ranges: Vec<Option<String>> = fixture
        .file_gets()
        .await
        .into_iter()
        .map(|request| request.range)
        .collect();
    assert_eq!(ranges, [Some(format!("bytes={half}-"))]);
    assert_eq!(read(&repo.join("blobs").join(&base.blob)), base.data);
    assert_eq!(incompletes(&repo), NONE);
    assert_eq!(read_text(&repo.join("refs/main")), REV);
    let pointer = repo.join("snapshots").join(REV).join(BASE_FILE);
    assert_eq!(read(&pointer), base.data);
    let values = lock(&values).clone();
    assert!(
        values.iter().all(|&done| done >= as_u64(half)),
        "{values:?}"
    );
    assert_eq!(values.last(), Some(&as_u64(TOTAL)));
    let files = reader(&fixture.cache);
    assert_eq!(files.present(&ids(&[BASE, SMALL])).await, set(&[BASE]));
    assert_eq!(
        files.snapshot_path(BASE).await,
        Some(format!("{GGML_REPO}/snapshots/{REV}/{BASE_FILE}"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn keeps_complete_blobs_and_continues_the_rest() {
    // `test_worker_keeps_complete_blobs_and_continues_the_rest`: killed between Kokoro's two
    // files, its model's blob complete (not yet linked), its mmproj's half-written.
    let fixture = Fixture::serving(&[kokoro_hub()]).await;
    let repo = fixture.repo(KOKORO_REPO);
    let model = fixture.file(KOKORO, KOKORO_MODEL);
    let mmproj = fixture.file(KOKORO, KOKORO_MMPROJ);
    std::fs::create_dir_all(repo.join("blobs")).expect("blobs");
    std::fs::write(repo.join("blobs").join(&model.blob), &model.data).expect("a blob");
    let half = mmproj.data.len() / 2;
    write_partial(&repo, &mmproj, half);
    let (values, progress) = recorder();

    fixture
        .fetch_with(&fixture.hub(), KOKORO, &CancellationToken::new(), progress)
        .await
        .expect("the download");

    let gets: Vec<(String, Option<String>)> = fixture
        .file_gets()
        .await
        .into_iter()
        .map(|request| (request.path, request.range))
        .collect();
    let mmproj_path = format!("/{KOKORO}/resolve/{REV}/{KOKORO_MMPROJ}");
    assert_eq!(gets, [(mmproj_path, Some(format!("bytes={half}-")))]);
    for file in [&model, &mmproj] {
        assert_eq!(
            read(&repo.join("snapshots").join(REV).join(&file.name)),
            file.data
        );
    }
    let values = lock(&values).clone();
    assert_eq!(
        values.last(),
        Some(&as_u64(KOKORO_MODEL_SIZE + KOKORO_MMPROJ_SIZE)),
        "the model's bytes on disk, its complete file included: {values:?}"
    );
    assert_eq!(
        reader(&fixture.cache).present(&ids(&[KOKORO])).await,
        set(&[KOKORO])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_partial_that_is_already_complete_needs_no_get() {
    let fixture = Fixture::serving(&[model_repo()]).await;
    let file = fixture.file(MODEL, MODEL_FILE);
    let repo = fixture.repo(REPO);
    write_partial(&repo, &file, TOTAL);

    fixture.fetch(MODEL).await.expect("the download");

    let resolves = fixture.resolves().await;
    assert_eq!(resolves.len(), 1, "a HEAD and no GET: {resolves:?}");
    assert_eq!(resolves[0].method, "HEAD");
    assert_eq!(blob_names(&repo), std::slice::from_ref(&file.blob));
    assert_eq!(
        read(&repo.join("snapshots").join(REV).join(MODEL_FILE)),
        file.data
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_partial_longer_than_the_file_is_started_over() {
    // `test_a_partial_longer_than_the_file_is_started_over`: no range continues it (416).
    let fixture = Fixture::serving(&[ggml_hub()]).await;
    let base = fixture.file(GGML, BASE_FILE);
    let repo = fixture.repo(GGML_REPO);
    std::fs::create_dir_all(repo.join("blobs")).expect("blobs");
    std::fs::write(
        partial_of(&repo, &base),
        [base.data.as_slice(), b"junk"].concat(),
    )
    .expect("a partial");

    fixture.fetch(BASE).await.expect("the download");

    let gets = fixture.file_gets().await;
    assert_eq!(gets.len(), 1);
    assert_eq!(gets[0].range, None);
    assert_eq!(blob_names(&repo), std::slice::from_ref(&base.blob));
    assert_eq!(read(&repo.join("blobs").join(&base.blob)), base.data);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_200_answer_to_a_range_starts_the_partial_over() {
    // `test_worker_starts_over_when_the_server_ignores_the_range`: some storage hosts answer a
    // range with the whole file; the partial must not stay in front of it.
    let fixture = Fixture::redirecting(&[ggml_hub()]).await;
    let base = fixture.file(GGML, BASE_FILE);
    let repo = fixture.repo(GGML_REPO);
    let half = base.data.len() / 2;
    write_partial(&repo, &base, half);
    fixture.cdn.script([Step::default().ignoring_range()]);

    fixture.fetch(BASE).await.expect("the download");

    assert_eq!(fixture.cdn.ranges(), [Some(format!("bytes={half}-"))]);
    assert_eq!(read(&repo.join("blobs").join(&base.blob)), base.data);
}

#[tokio::test(flavor = "multi_thread")]
async fn fetches_only_the_one_file_of_a_single_file_repository() {
    // `test_worker_with_resume_fetches_only_the_one_file`.
    let fixture = Fixture::serving(&[ggml_hub()]).await;

    fixture.fetch(BASE).await.expect("the download");

    let gets: Vec<String> = fixture
        .file_gets()
        .await
        .into_iter()
        .map(|request| request.path)
        .collect();
    assert_eq!(gets, [format!("/{GGML}/resolve/{REV}/{BASE_FILE}")]);
    let snapshot = fixture.repo(GGML_REPO).join("snapshots").join(REV);
    assert!(!snapshot.join(SMALL_FILE).exists());
    assert!(!snapshot.join(MEDIUM_FILE).exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_file_is_never_fetched() {
    // `http_get` returns at once when the partial already has the expected size: an empty file
    // is an empty blob, and no `GET`.
    let repo_files = vec![
        HubFile::in_git("empty.txt", Vec::new()),
        HubFile::lfs(MODEL_FILE, pattern(1, TOTAL)),
    ];
    let fixture = Fixture::serving(&[HubRepo::new(MODEL, REV, repo_files)]).await;

    fixture.fetch(MODEL).await.expect("the download");

    let gets: Vec<String> = fixture
        .file_gets()
        .await
        .into_iter()
        .map(|request| request.path)
        .collect();
    assert_eq!(gets, [format!("/{MODEL}/resolve/{REV}/{MODEL_FILE}")]);
    let snapshot = fixture.repo(REPO).join("snapshots").join(REV);
    assert_eq!(size(&snapshot.join("empty.txt")), 0);
    assert_eq!(
        reader(&fixture.cache).present(&ids(&[MODEL])).await,
        set(&[MODEL])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_complete_model_is_never_fetched_again() {
    // Anti-goal: an update or a reinstall repeats no download. A new instance on the same
    // folder finds both models present, and downloading them again fetches no byte.
    let fixture = Fixture::serving(&[kokoro_hub(), ggml_hub()]).await;
    let first = fixture.files(true);
    first.download(KOKORO).await.expect("Kokoro");
    first.download(BASE).await.expect("base");
    let fetched = fixture.resolves().await.len();

    let again = fixture.files(true);
    assert_eq!(
        again.present(&ids(&[KOKORO, BASE])).await,
        set(&[KOKORO, BASE])
    );
    again.download(KOKORO).await.expect("Kokoro again");
    again.download(BASE).await.expect("base again");

    assert_eq!(
        fixture.resolves().await.len(),
        fetched,
        "no HEAD, no GET of a file"
    );
    assert_eq!(
        again.present(&ids(&[KOKORO, BASE])).await,
        set(&[KOKORO, BASE])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_commit_with_the_same_file_continues_the_partial() {
    let fixture = Fixture::serving(&[ggml_hub()]).await;
    let base = fixture.file(GGML, BASE_FILE);
    let repo = fixture.repo(GGML_REPO);
    let half = base.data.len() / 2;
    write_partial(&repo, &base, half);
    mark(&repo, BASE);
    let mut moved_on = ggml_hub();
    moved_on.commit = NEXT_REV.to_owned();
    moved_on
        .files
        .push(HubFile::in_git("README.md", b"A new commit.".to_vec()));
    fixture.publish(moved_on);
    let files = fixture.files(true);

    files.download(BASE).await.expect("the download");

    let ranges: Vec<Option<String>> = fixture
        .file_gets()
        .await
        .into_iter()
        .map(|request| request.range)
        .collect();
    assert_eq!(ranges, [Some(format!("bytes={half}-"))]);
    assert_eq!(read_text(&repo.join("refs/main")), NEXT_REV);
    assert_eq!(
        files.snapshot_path(BASE).await,
        Some(format!("{GGML_REPO}/snapshots/{NEXT_REV}/{BASE_FILE}"))
    );
}

// ---------------------------------------------------------------- retries

#[tokio::test(flavor = "multi_thread")]
async fn dropped_connections_are_resumed_one_second_apart() {
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    fixture
        .cdn
        .script([Step::cut_after(300), Step::cut_after(300)]);

    fixture.fetch(MODEL).await.expect("resumed to the end");

    assert_eq!(
        fixture.cdn.ranges(),
        [
            None,
            Some("bytes=300-".to_owned()),
            Some("bytes=600-".to_owned())
        ]
    );
    assert_apart(&fixture.cdn.gets(), &[1, 1]);
    let file = fixture.file(MODEL, MODEL_FILE);
    assert_eq!(
        read(&fixture.repo(REPO).join("blobs").join(&file.blob)),
        file.data
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn gives_up_after_five_retries_without_new_bytes() {
    // Connections closed before an answer, then answers whose body never comes: six tries.
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    fixture.cdn.script([
        Step::closed(),
        Step::closed(),
        Step::closed(),
        Step::cut_after(0),
        Step::cut_after(0),
        Step::cut_after(0),
    ]);

    let error = fixture
        .fetch(MODEL)
        .await
        .expect_err("five retries, then the error");

    assert!(!matches!(error, DownloadError::DiskFull));
    let gets = fixture.cdn.gets();
    assert_eq!(gets.len(), 6, "{gets:?}");
    assert!(gets.iter().all(|request| request.range.is_none()));
    assert_apart(&gets, &[1; 5]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_retry_count_starts_over_whenever_bytes_arrive() {
    // Each try brings 100 bytes: more than five tries, and the download still ends.
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    fixture
        .cdn
        .script(std::iter::repeat_n(Step::cut_after(100), 6));

    fixture.fetch(MODEL).await.expect("resumed to the end");

    let expected: Vec<Option<String>> = (0..7)
        .map(|attempt| (attempt > 0).then(|| format!("bytes={}-", attempt * 100)))
        .collect();
    assert_eq!(fixture.cdn.ranges(), expected);
    let file = fixture.file(MODEL, MODEL_FILE);
    assert_eq!(
        read(&fixture.repo(REPO).join("blobs").join(&file.blob)),
        file.data
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_408_and_a_429_are_retried_one_then_two_seconds_later() {
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    fixture.cdn.script([Step::status(408), Step::status(429)]);

    fixture.fetch(MODEL).await.expect("retried to the end");

    let gets = fixture.cdn.gets();
    assert!(gets.iter().all(|request| request.range.is_none()));
    assert_apart(&gets, &[1, 2]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_429_waits_its_retry_after_and_a_second_more() {
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    fixture
        .cdn
        .script([Step::status_with(429, &[("Retry-After", "1")])]);

    fixture.fetch(MODEL).await.expect("retried to the end");

    assert_apart(&fixture.cdn.gets(), &[2]);
}

#[tokio::test(flavor = "multi_thread")]
async fn other_error_answers_are_not_retried() {
    // `test_worker_reports_other_errors_as_they_are`: an error, and not a full disk.
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    fixture.cdn.script([Step::status(500), Step::default()]);

    let error = fixture
        .fetch(MODEL)
        .await
        .expect_err("a 500 is not retried");

    assert!(!matches!(error, DownloadError::DiskFull));
    assert_eq!(fixture.cdn.gets().len(), 1);

    let hub_down = Fixture::serving(&[model_repo()]).await;
    Mock::given(method("HEAD"))
        .respond_with(ResponseTemplate::new(503))
        .with_priority(1)
        .mount(&hub_down.server)
        .await;
    hub_down
        .fetch(MODEL)
        .await
        .expect_err("a failed HEAD is not retried");
    let resolves = hub_down.resolves().await;
    assert_eq!(resolves.len(), 1, "{resolves:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_size_is_checked_at_the_end() {
    // The answer is shorter than `X-Linked-Size`: `huggingface_hub`'s consistency check.
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    fixture.cdn.script([Step::short(600)]);

    let error = refusal(fixture.files(false).download(MODEL).await);

    assert_eq!(error.status, 502);
    assert!(
        error.message.starts_with("Downloading org/m failed: "),
        "{}",
        error.message
    );
    assert!(
        error
            .message
            .contains("Consistency check failed: file should be of size 1000 but has size 600"),
        "{}",
        error.message
    );
    assert!(!fixture.repo(REPO).exists());
}

// ---------------------------------------------------------------- the SHA-256 check

fn mismatched_repo() -> (HubRepo, HubFile) {
    let mut file = HubFile::lfs(MODEL_FILE, pattern(1, TOTAL));
    let other = sha256_hex(b"other bytes");
    file.blob.clone_from(&other);
    file.linked = Some((format!("\"{other}\""), Some(TOTAL.to_string())));
    (HubRepo::new(MODEL, REV, vec![file.clone()]), file)
}

const MISMATCH: &str = "Downloading org/m failed: model.bin does not match its checksum.";

#[tokio::test(flavor = "multi_thread")]
async fn an_lfs_blob_that_does_not_match_its_sha256_is_removed() {
    let (repo, _file) = mismatched_repo();
    let fixture = Fixture::redirecting(&[repo]).await;

    let error = refusal(fixture.files(false).download(MODEL).await);

    assert_eq!(
        error,
        SpeechSettingsError {
            status: 502,
            message: MISMATCH.to_owned()
        }
    );
    assert!(!fixture.repo(REPO).exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn with_resume_a_blob_that_does_not_match_is_started_over() {
    let (repo, file) = mismatched_repo();
    let fixture = Fixture::redirecting(&[repo]).await;
    let files = fixture.files(true);

    let first = refusal(files.download(MODEL).await);

    assert_eq!(first.message, MISMATCH);
    let folder = fixture.repo(REPO);
    assert!(!partial_of(&folder, &file).exists());
    assert!(!folder.join("blobs").join(&file.blob).exists());

    let second = refusal(files.download(MODEL).await);

    assert_eq!(second.message, MISMATCH);
    assert_eq!(
        fixture.cdn.ranges(),
        [None, None],
        "nothing left to continue"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_corrupt_partial_fails_the_checksum_and_is_removed() {
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    let file = fixture.file(MODEL, MODEL_FILE);
    let repo = fixture.repo(REPO);
    std::fs::create_dir_all(repo.join("blobs")).expect("blobs");
    std::fs::write(partial_of(&repo, &file), vec![b'?'; 500]).expect("a corrupt partial");
    mark(&repo, MODEL);
    let files = fixture.files(true);

    let error = refusal(files.download(MODEL).await);

    assert_eq!(error.message, MISMATCH);
    assert!(!partial_of(&repo, &file).exists());

    files.download(MODEL).await.expect("started over");

    assert_eq!(fixture.cdn.ranges(), [Some("bytes=500-".to_owned()), None]);
    assert_eq!(read(&repo.join("blobs").join(&file.blob)), file.data);
}

// ---------------------------------------------------------------- progress and the marker

#[tokio::test(flavor = "multi_thread")]
async fn progress_counts_bytes_as_they_land() {
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    fixture
        .cdn
        .script([Step::trickling(100, Duration::from_millis(50))]);
    let files = fixture.files(false);
    let download = start(&files, MODEL);

    let seen = within(async {
        let mut seen = Vec::new();
        while !download.is_finished() {
            if let Some((model_id, progress)) = files.progress() {
                assert_eq!(model_id, MODEL);
                assert!(
                    matches!(progress.total_bytes, None | Some(1000)),
                    "{progress:?}"
                );
                seen.push(progress.done_bytes);
            }
            pause(5).await;
        }
        seen
    })
    .await;
    finish(download).await.expect("the download");

    assert!(files.progress().is_none());
    assert!(seen.is_sorted(), "{seen:?}");
    assert!(seen.iter().collect::<BTreeSet<_>>().len() >= 3, "{seen:?}");
    assert!(seen.iter().all(|&done| done <= as_i64(TOTAL)));
    let file = fixture.file(MODEL, MODEL_FILE);
    assert_eq!(
        size(&fixture.repo(REPO).join("blobs").join(&file.blob)),
        as_u64(TOTAL)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn progress_is_known_before_the_size() {
    let fixture = Fixture::serving(&[model_repo()]).await;
    fixture.delay_info(Duration::from_millis(500));
    let files = fixture.files(false);
    let download = start(&files, MODEL);

    let first = within(async {
        loop {
            if let Some(current) = files.progress() {
                return current;
            }
            pause(1).await;
        }
    })
    .await;

    let unknown = DownloadProgress {
        done_bytes: 0,
        total_bytes: None,
    };
    assert_eq!(first, (MODEL.to_owned(), unknown));
    finish(download).await.expect("the download");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_marks_its_folder_until_it_succeeds() {
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    let files = fixture.files(false);
    let (download, gate) = held(&fixture, &files, MODEL, 0).await;
    let marker = fixture.repo(REPO).join(DOWNLOADING_MARKER);

    assert_eq!(read_text(&marker), MODEL);
    gate.open();
    finish(download).await.expect("the download");

    assert!(!marker.exists());
    let file = fixture.file(MODEL, MODEL_FILE);
    assert!(fixture.repo(REPO).join("blobs").join(&file.blob).exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_total_of_one_file_is_that_file() {
    // `test_total_size_of_one_file_is_that_file`: `?blobs=true` lists the sizes; a single file
    // is its own, a whole repository the sum of its files.
    let fixture = Fixture::redirecting(&[ggml_hub(), kokoro_hub()]).await;
    let files = fixture.files(false);

    for (model_id, total) in [
        (BASE, TOTAL),
        (KOKORO, KOKORO_MODEL_SIZE + KOKORO_MMPROJ_SIZE),
    ] {
        let (download, gate) = held(&fixture, &files, model_id, 0).await;
        let (_, progress) = files.progress().expect("a download runs");
        gate.open();
        finish(download).await.expect("the download");

        assert_eq!(progress.total_bytes, Some(as_i64(total)), "{model_id}");
    }
    let sized = fixture.requests().await.into_iter().any(|request| {
        request.path == format!("/api/models/{GGML}") && request.query.contains("blobs=true")
    });
    assert!(sized, "the sizes come from ?blobs=true");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_listed_empty_size_counts_as_zero() {
    // `test_total_size_of_a_listed_empty_file_is_zero`.
    for listed in [Listed::Null, Listed::Bytes(0)] {
        let mut repo = model_repo();
        repo.files[0].listed = listed;
        let fixture = Fixture::redirecting(&[repo]).await;
        let files = fixture.files(false);
        let (download, gate) = held(&fixture, &files, MODEL, 0).await;
        let (_, progress) = files.progress().expect("a download runs");
        gate.open();
        finish(download).await.expect("the download");

        assert_eq!(progress.total_bytes, Some(0));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn single_file_progress_counts_only_the_new_file() {
    // The folder holds a complete 1 000-byte sibling: base's progress is its own bytes.
    let fixture = Fixture::redirecting(&[ggml_hub()]).await;
    let repo = ggml_repo(&fixture.cache, &[("r2", SMALL_FILE, Some("bbb"))]);
    std::fs::write(repo.join("blobs/bbb"), vec![b'x'; 1000]).expect("a blob");
    let files = fixture.files(false);
    let (download, gate) = held(&fixture, &files, BASE, 100).await;

    assert_eq!(until_done(&files, 100).await.done_bytes, 100);
    gate.open();
    finish(download).await.expect("the download");

    assert_eq!(size(&repo.join("blobs/bbb")), 1000);
}

#[tokio::test(flavor = "multi_thread")]
async fn progress_never_goes_backwards() {
    // The storage host ignores the range: the 500-byte partial is cut back, and the reading
    // stays at 500 until the new bytes pass it.
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    let file = fixture.file(MODEL, MODEL_FILE);
    let repo = fixture.repo(REPO);
    write_partial(&repo, &file, 500);
    mark(&repo, MODEL);
    let files = fixture.files(true);
    let gate = Gate::default();
    fixture
        .cdn
        .script([Step::held_after(100, &gate).ignoring_range()]);
    let download = start(&files, MODEL);
    gate.reached().await;
    pause(300).await;

    let (_, progress) = files.progress().expect("a download runs");

    assert_eq!(progress.done_bytes, 500);
    gate.open();
    finish(download).await.expect("the download");
    assert_eq!(read(&repo.join("blobs").join(&file.blob)), file.data);
}

// ---------------------------------------------------------------- failures

#[tokio::test(flavor = "multi_thread")]
async fn refuses_when_the_disk_is_too_small() {
    let mut repo = model_repo();
    repo.files[0].listed = Listed::Bytes(1_000_000_000_000_000);
    let fixture = Fixture::serving(&[repo]).await;
    let files = fixture.files(false);
    let free = fs4::available_space(&fixture.cache).expect("the free space") / MB;

    let error = refusal(files.download(MODEL).await);

    assert_eq!(error.status, 507);
    let prefix = "Not enough disk space to download org/m: it needs 1100000000 MB and ";
    let said = error
        .message
        .strip_prefix(prefix)
        .and_then(|rest| rest.strip_suffix(" MB are free."))
        .and_then(|number| number.parse::<u64>().ok())
        .unwrap_or_else(|| panic!("{}", error.message));
    assert!(
        said.abs_diff(free) <= 64,
        "{said} MB free, not about {free}"
    );
    assert!(!fixture.repo(REPO).exists(), "nothing started");
    assert!(fixture.resolves().await.is_empty());
    assert!(files.progress().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_download_is_an_error_and_leaves_nothing() {
    // `test_a_failing_worker_is_an_error`, and without resume a failure leaves nothing.
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    fixture.cdn.script([Step::short(500)]);
    let files = fixture.files(false);

    let error = refusal(files.download(MODEL).await);

    assert_eq!(error.status, 502);
    assert!(
        error.message.starts_with("Downloading org/m failed: "),
        "{}",
        error.message
    );
    assert!(!fixture.repo(REPO).exists());
    assert!(files.progress().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreachable_hub_is_an_error() {
    let (_dir, cache) = folder();
    let files = HfModelFiles::new(cache, single_file_repos(), unused_hub(), false);

    let error = refusal(files.download(MODEL).await);

    assert_eq!(error.status, 502);
    assert!(
        error
            .message
            .starts_with("Could not get the size of org/m from Hugging Face: "),
        "{}",
        error.message
    );
    assert!(files.progress().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_hugging_face_does_not_have_is_not_downloaded() {
    // Refused before it starts: it would fetch nothing, and count as downloaded without its
    // file.
    let mut repo = ggml_hub();
    repo.files.retain(|file| file.name != MEDIUM_FILE);
    let fixture = Fixture::serving(&[repo]).await;
    let files = fixture.files(false);

    let error = refusal(files.download(MEDIUM).await);

    let message = "Hugging Face has no file ggml-medium.en-q5_0.bin in ggerganov/whisper.cpp.";
    assert_eq!(
        error,
        SpeechSettingsError {
            status: 502,
            message: message.to_owned()
        }
    );
    assert!(!fixture.repo(GGML_REPO).exists());
    assert!(fixture.resolves().await.is_empty());
    assert!(files.progress().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_single_file_download_keeps_its_siblings() {
    let fixture = Fixture::redirecting(&[ggml_hub()]).await;
    let repo = ggml_repo(&fixture.cache, &BASE_AND_SMALL);
    fixture.cdn.script([Step::short(500)]);
    let files = fixture.files(false);

    refusal(files.download(MEDIUM).await);

    assert_eq!(incompletes(&repo), NONE);
    assert!(!repo.join(DOWNLOADING_MARKER).exists());
    assert_eq!(
        files.present(&ids(&[BASE, SMALL])).await,
        set(&[BASE, SMALL])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_first_file_download_leaves_no_folder() {
    let fixture = Fixture::redirecting(&[ggml_hub()]).await;
    fixture.cdn.script([Step::short(500)]);

    refusal(fixture.files(false).download(BASE).await);

    assert!(!fixture.repo(GGML_REPO).exists());
}

/// The partial of `file` written to `/dev/full`: every write fails with `ENOSPC`, as on a full
/// disk.
#[cfg(target_os = "linux")]
fn full_disk_partial(repo: &Path, file: &HubFile) -> Option<PathBuf> {
    if !Path::new("/dev/full").exists() {
        return None;
    }
    std::fs::create_dir_all(repo.join("blobs")).expect("blobs");
    let partial = partial_of(repo, file);
    symlink("/dev/full", &partial);
    Some(partial)
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_full_disk_is_disk_full_for_the_downloader() {
    // `test_worker_reports_a_real_full_disk`.
    let fixture = Fixture::serving(&[model_repo()]).await;
    let file = fixture.file(MODEL, MODEL_FILE);
    if full_disk_partial(&fixture.repo(REPO), &file).is_none() {
        return;
    }

    let error = fixture.fetch(MODEL).await.expect_err("no room");

    assert!(matches!(error, DownloadError::DiskFull), "{error:?}");
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_full_disk_without_resume_removes_the_partial() {
    let fixture = Fixture::serving(&[model_repo()]).await;
    let file = fixture.file(MODEL, MODEL_FILE);
    if full_disk_partial(&fixture.repo(REPO), &file).is_none() {
        return;
    }

    let error = refusal(fixture.files(false).download(MODEL).await);

    let message = "Not enough disk space to finish org/m: free some space, then try again.";
    assert_eq!(
        error,
        SpeechSettingsError {
            status: 507,
            message: message.to_owned()
        }
    );
    assert!(!fixture.repo(REPO).exists());
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_full_disk_with_resume_keeps_the_partial_and_try_again_continues() {
    let fixture = Fixture::serving(&[model_repo()]).await;
    let file = fixture.file(MODEL, MODEL_FILE);
    let repo = fixture.repo(REPO);
    let Some(partial) = full_disk_partial(&repo, &file) else {
        return;
    };
    let files = fixture.files(true);

    let error = refusal(files.download(MODEL).await);

    let message =
        "Not enough disk space to finish org/m: free some space, then try again to continue it.";
    assert_eq!(
        error,
        SpeechSettingsError {
            status: 507,
            message: message.to_owned()
        }
    );
    assert!(
        std::fs::symlink_metadata(&partial).is_ok(),
        "the partial is kept"
    );
    assert_eq!(read_text(&repo.join(DOWNLOADING_MARKER)), MODEL);
    assert!(files.progress().is_none());
    assert!(files.present(&ids(&[MODEL])).await.is_empty());

    std::fs::remove_file(&partial).expect("room freed");
    files.download(MODEL).await.expect("try again");

    assert_eq!(files.present(&ids(&[MODEL])).await, set(&[MODEL]));
    assert_eq!(read(&repo.join("blobs").join(&file.blob)), file.data);
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_full_disk_between_the_files_of_kokoro_keeps_the_first() {
    // The model file fits, its mmproj does not: the next try fetches only the mmproj.
    let fixture = Fixture::serving(&[kokoro_hub()]).await;
    let repo = fixture.repo(KOKORO_REPO);
    let mmproj = fixture.file(KOKORO, KOKORO_MMPROJ);
    let Some(partial) = full_disk_partial(&repo, &mmproj) else {
        return;
    };
    let files = fixture.files(true);

    assert_eq!(refusal(files.download(KOKORO).await).status, 507);

    assert!(files.present(&ids(&[KOKORO])).await.is_empty());
    assert_eq!(files.snapshot_dir(KOKORO).await, None);
    let fetched = fixture.file_gets().await.len();

    std::fs::remove_file(&partial).expect("room freed");
    files.download(KOKORO).await.expect("try again");

    let again: Vec<HubRequest> = fixture.file_gets().await.split_off(fetched);
    assert_eq!(
        again.len(),
        1,
        "the model file is not fetched again: {again:?}"
    );
    assert!(again[0].path.ends_with(KOKORO_MMPROJ));
    assert_eq!(files.present(&ids(&[KOKORO])).await, set(&[KOKORO]));
}

// ---------------------------------------------------------------- cancellation

#[tokio::test(flavor = "multi_thread")]
async fn cancel_stops_the_download_and_removes_partial_files() {
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    fixture
        .cdn
        .script([Step::trickling(10, Duration::from_millis(50))]);
    let files = fixture.files(false);
    let download = start(&files, MODEL);
    until_done(&files, 1).await;

    within(files.cancel()).await;

    assert!(
        !fixture.repo(REPO).exists(),
        "cancel returns once the files are gone"
    );
    assert_eq!(finish(download).await, Err(DownloadFailure::Cancelled));
    assert!(files.progress().is_none());
    pause(300).await; // six steps: a download still running would bring the folder back
    assert!(!fixture.repo(REPO).exists());
    within(files.cancel()).await; // nothing left to cancel
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_before_the_size_is_known_leaves_nothing() {
    let fixture = Fixture::serving(&[model_repo()]).await;
    fixture.delay_info(Duration::from_secs(5));
    let files = fixture.files(false);
    let download = start(&files, MODEL);
    within(async {
        while files.progress().is_none() {
            pause(1).await;
        }
    })
    .await;
    let asked = Instant::now();

    within(files.cancel()).await;

    assert!(
        asked.elapsed() < Duration::from_secs(3),
        "it waited for the Hub"
    );
    assert_eq!(finish(download).await, Err(DownloadFailure::Cancelled));
    assert!(!fixture.repo(REPO).exists());
    assert!(files.progress().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_cancel_waits_for_the_first() {
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    let files = fixture.files(false);
    let (download, gate) = held(&fixture, &files, MODEL, 100).await;
    until_done(&files, 100).await;
    let first = {
        let files = Arc::clone(&files);
        tokio::spawn(async move { files.cancel().await })
    };
    pause(50).await;

    within(files.cancel()).await;

    assert!(
        !fixture.repo(REPO).exists(),
        "the second cancel waited for the cleanup"
    );
    assert_eq!(finish(download).await, Err(DownloadFailure::Cancelled));
    within(first).await.expect("the first cancel");
    gate.open();
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_with_nothing_running_returns_at_once() {
    let (_dir, cache) = folder();
    let files = reader(&cache);

    tokio::time::timeout(Duration::from_secs(1), files.cancel())
        .await
        .expect("nothing to wait for");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_download_leaves_no_files() {
    // `test_a_shutdown_cancellation_without_resume_removes_the_partial`: the future is dropped
    // (its task aborted), not cancelled; its guard still removes what it wrote.
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    let files = fixture.files(false);
    let (download, gate) = held(&fixture, &files, MODEL, 100).await;
    until_done(&files, 100).await;

    download.abort();

    assert!(within(download).await.expect_err("aborted").is_cancelled());
    assert!(files.progress().is_none());
    assert!(!fixture.repo(REPO).exists());
    gate.open();
    pause(300).await; // the rest of the file is sent: nothing may write it
    assert!(!fixture.repo(REPO).exists());
    tokio::time::timeout(Duration::from_secs(1), files.cancel())
        .await
        .expect("nothing left to cancel");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_download_keeps_its_partial_with_resume() {
    // `test_a_shutdown_cancellation_keeps_partials_with_resume`: the api shutting down drops the
    // download; the partial and its marker stay for the next start, which continues it.
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    let file = fixture.file(MODEL, MODEL_FILE);
    let repo = fixture.repo(REPO);
    let files = fixture.files(true);
    let (download, gate) = held(&fixture, &files, MODEL, 100).await;
    until_done(&files, 100).await;

    download.abort();

    assert!(within(download).await.expect_err("aborted").is_cancelled());
    assert!(files.progress().is_none());
    let partial = partial_of(&repo, &file);
    assert_eq!(
        size(&partial),
        100,
        "the bytes progress counted are on disk"
    );
    assert!(repo.join(DOWNLOADING_MARKER).exists());
    gate.open();
    pause(300).await;
    assert_eq!(size(&partial), 100, "nothing writes to it any more");

    files
        .download(MODEL)
        .await
        .expect("the next start continues it");

    assert_eq!(
        fixture.cdn.ranges().last(),
        Some(&Some("bytes=100-".to_owned()))
    );
    assert_eq!(files.present(&ids(&[MODEL])).await, set(&[MODEL]));
}

#[tokio::test(flavor = "multi_thread")]
async fn hf_download_stops_when_its_token_is_cancelled() {
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    let gate = Gate::default();
    fixture.cdn.script([Step::held_after(100, &gate)]);
    let cancel = CancellationToken::new();
    std::fs::create_dir_all(&fixture.cache).expect("the cache folder");
    let task = {
        let (hub, cache, cancel) = (fixture.hub(), fixture.cache.clone(), cancel.clone());
        tokio::spawn(async move {
            Box::pin(hf_download::download(
                &http(),
                &hub,
                &cache,
                MODEL,
                &cancel,
                |_| {},
            ))
            .await
        })
    };
    gate.reached().await;
    let asked = Instant::now();

    cancel.cancel();

    let result = within(task).await.expect("no panic");
    assert!(
        asked.elapsed() < Duration::from_secs(5),
        "it waited for the bytes"
    );
    assert!(result.is_err());
    assert!(!matches!(result, Err(DownloadError::DiskFull)));
    gate.open();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_single_file_download_keeps_its_siblings() {
    let fixture = Fixture::redirecting(&[ggml_hub()]).await;
    let repo = ggml_repo(&fixture.cache, &BASE_AND_SMALL);
    let files = fixture.files(false);
    let (download, gate) = held(&fixture, &files, MEDIUM, 100).await;
    until_done(&files, 100).await;

    within(files.cancel()).await;

    assert_eq!(finish(download).await, Err(DownloadFailure::Cancelled));
    assert_eq!(incompletes(&repo), NONE);
    assert_eq!(
        files.present(&ids(&[BASE, SMALL])).await,
        set(&[BASE, SMALL])
    );
    gate.open();
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_removes_partials_even_with_resume() {
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    let files = fixture.files(true);
    fixture.cdn.script([Step::short(500)]);
    refusal(files.download(MODEL).await);
    let (download, gate) = held(&fixture, &files, MODEL, 100).await;
    until_done(&files, 600).await;

    within(files.cancel()).await;

    assert_eq!(finish(download).await, Err(DownloadFailure::Cancelled));
    assert!(files.progress().is_none());
    assert!(!fixture.repo(REPO).exists());
    gate.open();
    pause(300).await;
    assert!(!fixture.repo(REPO).exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_of_a_single_file_download_with_resume_keeps_its_siblings() {
    let fixture = Fixture::redirecting(&[ggml_hub()]).await;
    let repo = ggml_repo(&fixture.cache, &BASE_AND_SMALL);
    let files = fixture.files(true);
    let (download, gate) = held(&fixture, &files, MEDIUM, 100).await;
    until_done(&files, 100).await;

    within(files.cancel()).await;

    assert_eq!(finish(download).await, Err(DownloadFailure::Cancelled));
    let medium = fixture.file(GGML, MEDIUM_FILE);
    assert!(!partial_of(&repo, &medium).exists());
    assert!(!repo.join(DOWNLOADING_MARKER).exists());
    assert_eq!(
        files.present(&ids(&[BASE, SMALL])).await,
        set(&[BASE, SMALL])
    );
    gate.open();
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_removes_the_partial_of_an_older_file_too() {
    // The Hub moved on since an earlier attempt wrote half of the old base.
    let fixture = Fixture::redirecting(&[ggml_hub()]).await;
    let repo = fixture.repo(GGML_REPO);
    let old = fixture.file(GGML, BASE_FILE);
    write_partial(&repo, &old, old.data.len() / 2);
    mark(&repo, BASE);
    let mut moved_on = ggml_hub();
    moved_on.commit = NEXT_REV.to_owned();
    moved_on.files[0] = HubFile::lfs(BASE_FILE, pattern(8, 1100));
    fixture.publish(moved_on);
    let files = fixture.files(true);
    let (download, gate) = held(&fixture, &files, BASE, 100).await;

    within(files.cancel()).await;

    assert_eq!(finish(download).await, Err(DownloadFailure::Cancelled));
    assert!(!repo.exists());
    gate.open();
}

// ---------------------------------------------------------------- downloads that resume

#[tokio::test(flavor = "multi_thread")]
async fn resume_keeps_partial_blobs_after_a_failure() {
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    let file = fixture.file(MODEL, MODEL_FILE);
    let repo = fixture.repo(REPO);
    let files = fixture.files(true);
    fixture.cdn.script([Step::short(500)]);

    let error = refusal(files.download(MODEL).await);

    assert_eq!(error.status, 502);
    assert!(
        error.message.starts_with("Downloading org/m failed: "),
        "{}",
        error.message
    );
    assert_eq!(size(&partial_of(&repo, &file)), 500, "kept, to continue");
    assert!(repo.join(DOWNLOADING_MARKER).exists());
    assert!(files.progress().is_none());
    assert!(files.present(&ids(&[MODEL])).await.is_empty());
    assert_eq!(files.incomplete().await, set(&[MODEL]));

    let (download, gate) = held(&fixture, &files, MODEL, 0).await;
    let first_reading = until_done(&files, 1).await.done_bytes;
    gate.open();
    let seen = watch(&files, &download, TOTAL).await;
    finish(download).await.expect("continued");

    assert_eq!(first_reading, 500, "the partial counts");
    assert_eq!(fixture.cdn.ranges(), [None, Some("bytes=500-".to_owned())]);
    assert!(seen.is_sorted() && seen.iter().all(|&done| (500..=1000).contains(&done)));
    assert_eq!(size(&repo.join("blobs").join(&file.blob)), as_u64(TOTAL));
    assert!(!repo.join(DOWNLOADING_MARKER).exists());
    assert_eq!(files.present(&ids(&[MODEL])).await, set(&[MODEL]));
    assert_eq!(
        files.snapshot_dir(MODEL).await,
        Some(format!("{REPO}/snapshots/{REV}"))
    );
    assert!(files.incomplete().await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn downloads_resume_and_count_the_partial_from_the_start() {
    // `test_downloads_resume_through_the_worker_process`.
    let fixture = Fixture::redirecting(&[ggml_hub()]).await;
    let base = fixture.file(GGML, BASE_FILE);
    let repo = fixture.repo(GGML_REPO);
    let half = base.data.len() / 2;
    write_partial(&repo, &base, half);
    mark(&repo, BASE);
    let files = fixture.files(true);
    let (download, gate) = held(&fixture, &files, BASE, 0).await;

    assert_eq!(until_done(&files, half).await.done_bytes, as_i64(half));
    gate.open();
    finish(download).await.expect("the download");

    assert_eq!(fixture.cdn.ranges(), [Some(format!("bytes={half}-"))]);
    assert_eq!(files.present(&ids(&[BASE])).await, set(&[BASE]));
    assert!(files.incomplete().await.is_empty());
    let path = files.snapshot_path(BASE).await.expect("a snapshot path");
    assert_eq!(read(&fixture.cache.join(path)), base.data);
}

#[tokio::test(flavor = "multi_thread")]
async fn progress_with_resume_counts_only_the_partial_beyond_complete_blobs() {
    // A complete 1 000-byte sibling, and a 300-byte partial of base's.
    let fixture = Fixture::redirecting(&[ggml_hub()]).await;
    let repo = ggml_repo(&fixture.cache, &[("r2", SMALL_FILE, Some("bbb"))]);
    std::fs::write(repo.join("blobs/bbb"), vec![b'x'; 1000]).expect("a blob");
    let base = fixture.file(GGML, BASE_FILE);
    write_partial(&repo, &base, 300);
    mark(&repo, BASE);
    let files = fixture.files(true);
    let (download, gate) = held(&fixture, &files, BASE, 0).await;

    let first_reading = until_done(&files, 300).await.done_bytes;
    gate.open();
    let seen = watch(&files, &download, TOTAL).await;
    finish(download).await.expect("the download");

    assert_eq!(first_reading, 300);
    assert!(
        seen.iter().all(|&done| (300..=1000).contains(&done)),
        "{seen:?}"
    );
    assert_eq!(fixture.cdn.ranges(), [Some("bytes=300-".to_owned())]);
    assert_eq!(size(&repo.join("blobs/bbb")), 1000);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn try_again_needs_room_only_for_what_is_left() {
    // `test_try_again_needs_room_only_for_what_is_left`. The model is a megabyte larger than the
    // disk's free space, and an earlier try left all but that megabyte (a sparse file: it takes
    // no room). With resume the check asks room for the megabyte only; without, for the whole.
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    let repo = fixture.repo(REPO);
    std::fs::create_dir_all(repo.join("blobs")).expect("blobs");
    let free = fs4::available_space(&fixture.cache).expect("the free space");
    let total = free + MB;
    let mut file = fixture.file(MODEL, MODEL_FILE);
    file.listed = Listed::Bytes(total);
    file.linked = Some((format!("\"{}\"", file.blob), Some(total.to_string())));
    fixture.publish(HubRepo::new(MODEL, REV, vec![file.clone()]));
    std::fs::File::create(partial_of(&repo, &file))
        .and_then(|partial| partial.set_len(free))
        .expect("a sparse partial");
    mark(&repo, MODEL);
    fixture.cdn.script([Step::status(403)]);

    let whole = refusal(fixture.files(false).download(MODEL).await);
    let rest = refusal(fixture.files(true).download(MODEL).await);

    assert_eq!(whole.status, 507, "{}", whole.message);
    assert_eq!(rest.status, 502, "it started: {}", rest.message);
    assert_eq!(fixture.cdn.ranges(), [Some(format!("bytes={free}-"))]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sibling_download_does_not_count_another_files_partial() {
    // Medium failed and kept 500 bytes; base, in the same folder, then downloads. Its progress
    // is its own bytes; medium's partial survives it, and continues later.
    let fixture = Fixture::redirecting(&[ggml_hub()]).await;
    let repo = ggml_repo(&fixture.cache, &[("r2", SMALL_FILE, Some("bbb"))]);
    let medium = fixture.file(GGML, MEDIUM_FILE);
    let files = fixture.files(true);
    let gate = Gate::default();
    fixture
        .cdn
        .script([Step::short(500), Step::held_after(100, &gate)]);
    refusal(files.download(MEDIUM).await);
    let download = start(&files, BASE);
    gate.reached().await;

    assert_eq!(until_done(&files, 100).await.done_bytes, 100);
    gate.open();
    finish(download).await.expect("base");

    assert_eq!(size(&partial_of(&repo, &medium)), 500);
    assert_eq!(
        read_text(&repo.join(DOWNLOADING_MARKER)),
        MEDIUM,
        "medium's, to continue"
    );
    files.download(MEDIUM).await.expect("medium continues");
    assert_eq!(
        fixture.cdn.ranges(),
        [None, None, Some("bytes=500-".to_owned())]
    );
    assert_eq!(
        files.present(&ids(&[BASE, SMALL, MEDIUM])).await,
        set(&[BASE, SMALL, MEDIUM])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn delete_removes_a_resumable_partial() {
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    let files = fixture.files(true);
    fixture.cdn.script([Step::short(500)]);
    refusal(files.download(MODEL).await);

    files.delete(MODEL).await.expect("the delete");

    assert!(!fixture.repo(REPO).exists());
    assert!(files.incomplete().await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn delete_removes_the_resumable_partial_of_a_single_file() {
    let fixture = Fixture::redirecting(&[ggml_hub()]).await;
    let repo = ggml_repo(&fixture.cache, &BASE_AND_SMALL);
    let medium = fixture.file(GGML, MEDIUM_FILE);
    let files = fixture.files(true);
    fixture.cdn.script([Step::short(500)]);
    refusal(files.download(MEDIUM).await);
    assert!(partial_of(&repo, &medium).exists());

    files.delete(MEDIUM).await.expect("the delete");

    assert!(!partial_of(&repo, &medium).exists());
    assert!(!repo.join(DOWNLOADING_MARKER).exists());
    assert!(files.incomplete().await.is_empty());
    assert_eq!(
        files.present(&ids(&[BASE, SMALL])).await,
        set(&[BASE, SMALL])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn delete_frees_a_kept_partial_after_a_sibling_download() {
    let fixture = Fixture::redirecting(&[ggml_hub()]).await;
    let repo = ggml_repo(&fixture.cache, &[("r2", SMALL_FILE, Some("bbb"))]);
    let medium = fixture.file(GGML, MEDIUM_FILE);
    let files = fixture.files(true);
    fixture.cdn.script([Step::short(500)]);
    refusal(files.download(MEDIUM).await);
    files.download(BASE).await.expect("base");

    files.delete(MEDIUM).await.expect("the delete");

    assert!(!partial_of(&repo, &medium).exists());
    assert_eq!(
        files.present(&ids(&[BASE, SMALL])).await,
        set(&[BASE, SMALL])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_whole_repository_whose_file_changed_is_present_once_downloaded() {
    // The mmproj changed on the Hub since an earlier attempt wrote half of the old one: that
    // partial can never be continued, and nothing unfinished is left once the new files are in.
    let fixture = Fixture::serving(&[kokoro_hub()]).await;
    let repo = fixture.repo(KOKORO_REPO);
    let old = fixture.file(KOKORO, KOKORO_MMPROJ);
    write_partial(&repo, &old, old.data.len() / 2);
    mark(&repo, KOKORO);
    let mut moved_on = kokoro_hub();
    moved_on.commit = NEXT_REV.to_owned();
    moved_on.files[1] = HubFile::lfs(KOKORO_MMPROJ, pattern(9, 1500));
    fixture.publish(moved_on);
    let files = fixture.files(true);

    files.download(KOKORO).await.expect("the download");

    assert_eq!(files.present(&ids(&[KOKORO])).await, set(&[KOKORO]));
    assert_eq!(
        files.snapshot_dir(KOKORO).await,
        Some(format!("{KOKORO_REPO}/snapshots/{NEXT_REV}"))
    );
    assert!(files.incomplete().await.is_empty());
    assert_eq!(incompletes(&repo), NONE);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_single_file_whose_content_changed_leaves_no_partial_behind() {
    let fixture = Fixture::serving(&[ggml_hub()]).await;
    let repo = fixture.repo(GGML_REPO);
    let files = fixture.files(true);
    files.download(SMALL).await.expect("small");
    let old = fixture.file(GGML, BASE_FILE);
    write_partial(&repo, &old, old.data.len() / 2);
    mark(&repo, BASE);
    let mut moved_on = ggml_hub();
    moved_on.commit = NEXT_REV.to_owned();
    moved_on.files[0] = HubFile::lfs(BASE_FILE, pattern(8, 1100));
    fixture.publish(moved_on);

    files.download(BASE).await.expect("the new base");

    assert_eq!(
        files.present(&ids(&[BASE, SMALL])).await,
        set(&[BASE, SMALL])
    );
    assert_eq!(incompletes(&repo), NONE);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_ignores_the_range_still_gives_the_right_file() {
    let fixture = Fixture::redirecting(&[ggml_hub()]).await;
    let base = fixture.file(GGML, BASE_FILE);
    let repo = fixture.repo(GGML_REPO);
    let half = base.data.len() / 2;
    write_partial(&repo, &base, half);
    mark(&repo, BASE);
    fixture.cdn.script([Step::default().ignoring_range()]);
    let files = fixture.files(true);

    files.download(BASE).await.expect("the download");

    assert_eq!(
        fixture.cdn.ranges(),
        [Some(format!("bytes={half}-"))],
        "asked, and ignored"
    );
    assert_eq!(blob_names(&repo), std::slice::from_ref(&base.blob));
    assert_eq!(read(&repo.join("blobs").join(&base.blob)), base.data);
    assert_eq!(files.present(&ids(&[BASE])).await, set(&[BASE]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_whole_repository_through_hf_model_files() {
    // `test_a_whole_repository_through_the_worker_process`.
    let fixture = Fixture::serving(&[kokoro_hub()]).await;
    let files = fixture.files(true);

    files.download(KOKORO).await.expect("the download");

    let snapshot = files.snapshot_dir(KOKORO).await.expect("a snapshot folder");
    for name in [KOKORO_MODEL, KOKORO_MMPROJ] {
        let file = fixture.file(KOKORO, name);
        assert_eq!(read(&fixture.cache.join(&snapshot).join(name)), file.data);
    }
    assert_eq!(files.present(&ids(&[KOKORO])).await, set(&[KOKORO]));
    assert!(!fixture.repo(KOKORO_REPO).join(DOWNLOADING_MARKER).exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn present_during_a_download_names_only_what_is_complete() {
    // Asked while Kokoro downloads, `present` never names it and keeps naming base, complete
    // beforehand. An answer counts when the marker is still there after it.
    let fixture = Fixture::redirecting(&[kokoro_hub()]).await;
    ggml_repo(&fixture.cache, &BASE_AND_SMALL);
    fixture.cdn.script([
        Step::trickling(100, Duration::from_millis(20)),
        Step::trickling(100, Duration::from_millis(20)),
    ]);
    let files = fixture.files(true);
    let marker = fixture.repo(KOKORO_REPO).join(DOWNLOADING_MARKER);
    let download = start(&files, KOKORO);
    let mut answers = Vec::new();
    let mut folders = Vec::new();

    within(async {
        while !download.is_finished() {
            let answer = files.present(&ids(&[KOKORO, BASE])).await;
            let folder = files.snapshot_dir(KOKORO).await;
            if marker.exists() {
                answers.push(answer);
                folders.push(folder);
            }
            pause(10).await;
        }
    })
    .await;
    finish(download).await.expect("the download");

    assert!(answers.len() >= 3, "{answers:?}");
    assert!(
        answers.iter().all(|answer| *answer == set(&[BASE])),
        "{answers:?}"
    );
    assert!(folders.iter().all(Option::is_none), "{folders:?}");
    assert_eq!(
        files.present(&ids(&[KOKORO, BASE])).await,
        set(&[KOKORO, BASE])
    );
}

// ---------------------------------------------------------------- cleanup and staleness

#[test]
fn stale_after_s_is_ten_minutes() {
    assert_eq!(STALE_AFTER_S, 600);
}

#[test]
fn new_creates_the_folder() {
    let (_dir, cache) = folder();
    let nested = cache.join("deeper");

    drop(reader(&nested));

    assert!(nested.is_dir());
}

#[cfg(target_os = "linux")]
#[test]
fn cleanup_removes_half_written_repos_once_quiet() {
    let (_dir, cache) = folder();
    let writing = make_repo(
        &cache,
        "org/writing",
        &["f00d", "beef.1a2b.incomplete"],
        false,
    );
    let killed = make_repo(&cache, "org/killed", &["f00d"], true); // killed between files
    let complete = make_repo(&cache, "org/complete", &["f00d"], false);
    for repo in [&writing, &killed, &complete] {
        gone_quiet(repo, stale());
    }

    drop(HfModelFiles::new(
        cache,
        BTreeSet::new(),
        unused_hub(),
        false,
    ));

    assert!(!writing.exists());
    assert!(!killed.exists());
    assert!(complete.exists());
}

#[cfg(target_os = "linux")]
#[test]
fn cleanup_waits_for_stale_after_s() {
    let (_dir, cache) = folder();
    let writing = make_repo(&cache, "org/writing", &["beef.1a2b.incomplete"], true);
    gone_quiet(&writing, STALE_AFTER_S - 60);

    drop(HfModelFiles::new(
        cache,
        BTreeSet::new(),
        unused_hub(),
        false,
    ));

    assert!(writing.exists(), "nine minutes is not stale yet");
}

#[cfg(target_os = "linux")]
#[test]
fn cleanup_keeps_a_complete_repo_with_a_stray_incomplete() {
    // An attempt killed by `huggingface_hub` left its uniquely named partial beside the blob a
    // later attempt finished.
    let (_dir, cache) = folder();
    let stray = make_repo(
        &cache,
        "org/stray",
        &["f00d", "f00d.1a2b3c4d.incomplete"],
        false,
    );
    gone_quiet(&stray, stale());

    drop(HfModelFiles::new(
        cache,
        BTreeSet::new(),
        unused_hub(),
        false,
    ));

    assert!(stray.exists());
}

#[test]
fn cleanup_keeps_a_download_still_being_written() {
    let (_dir, cache) = folder();
    let preloading = make_repo(&cache, "org/preloading", &["beef.1a2b.incomplete"], false);

    drop(HfModelFiles::new(
        cache,
        BTreeSet::new(),
        unused_hub(),
        false,
    ));

    assert!(preloading.exists());
}

#[cfg(target_os = "linux")]
#[test]
fn cleanup_of_a_stale_single_file_download_keeps_siblings() {
    // A marker naming medium (so the folder holds single files), and an orphan partial.
    let (_dir, cache) = folder();
    let repo = ggml_repo(
        &cache,
        &[
            BASE_AND_SMALL[0],
            BASE_AND_SMALL[1],
            ("r2", MEDIUM_FILE, None),
        ],
    );
    std::fs::write(repo.join("blobs/ccc.1a2b3c4d.incomplete"), b"x").expect("a partial");
    mark(&repo, MEDIUM);
    gone_quiet(&repo, stale());

    drop(HfModelFiles::new(
        cache,
        BTreeSet::new(),
        unused_hub(),
        false,
    ));

    assert!(!repo.join("blobs/ccc.1a2b3c4d.incomplete").exists());
    assert!(!repo.join(DOWNLOADING_MARKER).exists());
    assert!(std::fs::symlink_metadata(repo.join("snapshots/r2").join(MEDIUM_FILE)).is_err());
    assert!(repo.join("snapshots/r2").join(BASE_FILE).exists());
    assert!(repo.join("snapshots/r1").join(SMALL_FILE).exists());
}

#[cfg(target_os = "linux")]
#[test]
fn cleanup_without_a_marker_in_a_single_file_repo_keeps_siblings() {
    let (_dir, cache) = folder();
    let repo = ggml_repo(&cache, &BASE_AND_SMALL);
    std::fs::write(repo.join("blobs/ccc.incomplete"), b"x").expect("a partial");
    gone_quiet(&repo, stale());

    drop(reader(&cache));

    assert!(!repo.join("blobs/ccc.incomplete").exists());
    assert!(repo.join("snapshots/r2").join(BASE_FILE).exists());
    assert!(repo.join("snapshots/r1").join(SMALL_FILE).exists());
}

#[cfg(target_os = "linux")]
#[test]
fn cleanup_removes_a_single_file_repo_with_nothing_complete() {
    let (_dir, cache) = folder();
    let repo = ggml_repo(&cache, &[]);
    std::fs::create_dir_all(repo.join("blobs")).expect("blobs");
    std::fs::write(repo.join("blobs/ccc.1a2b.incomplete"), b"x").expect("a partial");
    gone_quiet(&repo, stale());

    drop(reader(&cache));

    assert!(!repo.exists());
}

/// Half-written folders a killed api left, all quiet for long: a whole repository, a single
/// file's, and a whole repository with an unfinished blob and no marker.
#[cfg(target_os = "linux")]
fn stale_partials(cache: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let killed = make_repo(cache, "org/killed", &["f00d.incomplete"], true);
    let ggml = ggml_repo(cache, &BASE_AND_SMALL);
    std::fs::write(ggml.join("blobs/f00d.incomplete"), b"xxxxxxxxxx").expect("a partial");
    mark(&ggml, MEDIUM);
    let unmarked = make_repo(cache, "org/unmarked", &["aaa", "f00d.incomplete"], false);
    (
        gone_quiet(&killed, stale()),
        gone_quiet(&ggml, stale()),
        gone_quiet(&unmarked, stale()),
    )
}

#[cfg(target_os = "linux")]
#[test]
fn cleanup_spares_resumable_partials() {
    let (_dir, cache) = folder();
    let (killed, ggml, unmarked) = stale_partials(&cache);

    let files = HfModelFiles::new(cache, single_file_repos(), unused_hub(), true);
    files.cleanup();

    assert_eq!(size(&killed.join("blobs/f00d.incomplete")), 10);
    assert!(killed.join(DOWNLOADING_MARKER).exists());
    assert_eq!(size(&ggml.join("blobs/f00d.incomplete")), 10);
    assert_eq!(read_text(&ggml.join(DOWNLOADING_MARKER)), MEDIUM);
    assert!(unmarked.join("blobs/f00d.incomplete").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn cleanup_without_resume_still_removes_stale_partials() {
    let (_dir, cache) = folder();
    let (killed, ggml, unmarked) = stale_partials(&cache);

    drop(reader(&cache));

    assert!(!killed.exists());
    assert!(!unmarked.exists());
    assert!(!ggml.join("blobs/f00d.incomplete").exists());
    assert!(!ggml.join(DOWNLOADING_MARKER).exists());
    assert!(ggml.join("snapshots/r2").join(BASE_FILE).exists());
}

// ---------------------------------------------------------------- reading the folder

#[tokio::test]
async fn incomplete_names_half_written_models_however_recent() {
    // A quick restart after a hard kill: `cleanup` keeps these folders for now, and the server
    // may list them, but they are not installed.
    let (_dir, cache) = folder();
    make_repo(
        &cache,
        "org/writing",
        &["f00d", "beef.1a2b.incomplete"],
        false,
    );
    make_repo(&cache, "org/killed", &["f00d"], true);
    make_repo(&cache, "org/complete", &["f00d"], false);
    make_repo(
        &cache,
        "org/stray",
        &["f00d", "f00d.1a2b3c4d.incomplete"],
        false,
    );
    let files = HfModelFiles::new(cache, BTreeSet::new(), unused_hub(), false);

    assert_eq!(
        files.incomplete().await,
        set(&["org/writing", "org/killed"])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn downloading_again_completes_a_killed_download() {
    let fixture = Fixture::serving(&[model_repo()]).await;
    make_repo(&fixture.cache, MODEL, &[], true);
    let files = fixture.files(false);
    assert_eq!(files.incomplete().await, set(&[MODEL]));

    files.download(MODEL).await.expect("the download");

    assert!(files.incomplete().await.is_empty());
    let file = fixture.file(MODEL, MODEL_FILE);
    assert_eq!(
        size(&fixture.repo(REPO).join("blobs").join(&file.blob)),
        as_u64(TOTAL)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn incomplete_names_the_file_being_downloaded() {
    // The marker holds the model id while the download runs.
    let fixture = Fixture::redirecting(&[ggml_hub()]).await;
    let repo = ggml_repo(&fixture.cache, &BASE_AND_SMALL[1..]);
    let files = fixture.files(false);
    let (download, gate) = held(&fixture, &files, BASE, 0).await;

    assert_eq!(files.incomplete().await, set(&[BASE]));
    assert_eq!(read_text(&repo.join(DOWNLOADING_MARKER)), BASE);

    gate.open();
    finish(download).await.expect("the download");
    assert!(files.incomplete().await.is_empty());
}

#[tokio::test]
async fn an_empty_marker_still_means_the_whole_repository() {
    // Written by an older api.
    let (_dir, cache) = folder();
    make_repo(&cache, MODEL, &["f00d"], true);

    assert_eq!(reader(&cache).incomplete().await, set(&[MODEL]));
}

#[tokio::test]
async fn present_and_snapshot_path() {
    // refs/main is r2; base is linked in r2, small only in the older r1; medium's link dangles.
    let (_dir, cache) = folder();
    ggml_repo(
        &cache,
        &[
            BASE_AND_SMALL[0],
            BASE_AND_SMALL[1],
            ("r2", MEDIUM_FILE, None),
        ],
    );
    let files = reader(&cache);

    let asked = ids(&[BASE, SMALL, MEDIUM, "Systran/faster-whisper-tiny.en"]);
    assert_eq!(files.present(&asked).await, set(&[BASE, SMALL]));
    assert_eq!(
        files.snapshot_path(BASE).await,
        Some(format!("{GGML_REPO}/snapshots/r2/{BASE_FILE}"))
    );
    assert_eq!(
        files.snapshot_path(SMALL).await,
        Some(format!("{GGML_REPO}/snapshots/r1/{SMALL_FILE}"))
    );
    assert_eq!(files.snapshot_path(MEDIUM).await, None);
    assert_eq!(
        files.snapshot_path("Systran/faster-whisper-tiny.en").await,
        None
    );
    assert_eq!(
        files.snapshot_path(&format!("{GGML}/ggml-none.bin")).await,
        None
    );
    assert_eq!(files.snapshot_path("other/repo/file.bin").await, None);
}

#[tokio::test]
async fn snapshot_path_is_relative_to_the_cache_and_prefers_refs_main() {
    let (_dir, cache) = folder();
    ggml_repo(
        &cache,
        &[
            ("r1", BASE_FILE, Some("aaa")),
            ("r2", BASE_FILE, Some("aaa")),
        ],
    );

    assert_eq!(
        reader(&cache).snapshot_path(BASE).await,
        Some(format!("{GGML_REPO}/snapshots/r2/{BASE_FILE}"))
    );
}

#[tokio::test]
async fn present_leaves_out_the_file_being_downloaded() {
    let (_dir, cache) = folder();
    let repo = ggml_repo(&cache, &BASE_AND_SMALL);
    mark(&repo, BASE);
    let files = reader(&cache);

    assert!(
        files.present(&ids(&[BASE])).await.is_empty(),
        "its link resolves, yet it is being replaced"
    );
    assert_eq!(files.present(&ids(&[BASE, SMALL])).await, set(&[SMALL]));
}

#[tokio::test]
async fn present_accepts_whole_repositories() {
    let (_dir, cache) = folder();
    let repo = kokoro_repo(&cache, &KOKORO_FILES, true);
    let files = HfModelFiles::new(cache, BTreeSet::new(), unused_hub(), false);

    assert_eq!(
        files.present(&ids(&[KOKORO, "org/absent"])).await,
        set(&[KOKORO])
    );
    let unfinished = repo.join("blobs/ccc.incomplete"); // a third file, not finished
    std::fs::write(&unfinished, b"x").expect("a partial");
    assert!(files.present(&ids(&[KOKORO])).await.is_empty());
    std::fs::remove_file(&unfinished).expect("removed");
    mark(&repo, KOKORO); // a download of ours writes into it
    assert!(files.present(&ids(&[KOKORO])).await.is_empty());
    mark(&repo, ""); // an older api's marker
    assert!(files.present(&ids(&[KOKORO])).await.is_empty());
    std::fs::remove_file(repo.join(DOWNLOADING_MARKER)).expect("removed");
    assert_eq!(files.present(&ids(&[KOKORO])).await, set(&[KOKORO]));
    std::fs::remove_file(repo.join("refs/main")).expect("removed");
    assert!(files.present(&ids(&[KOKORO])).await.is_empty());
}

#[tokio::test]
async fn a_finished_blob_beside_a_stray_incomplete_is_present() {
    let (_dir, cache) = folder();
    let repo = kokoro_repo(&cache, &KOKORO_FILES, true);
    std::fs::write(repo.join("blobs/aaa.1a2b3c4d.incomplete"), b"x").expect("a stray");
    std::fs::write(repo.join("blobs/bbb.incomplete"), b"x").expect("our fixed name");

    assert_eq!(
        reader(&cache).present(&ids(&[KOKORO])).await,
        set(&[KOKORO])
    );
}

#[tokio::test]
async fn a_whole_repository_that_is_not_complete_is_absent() {
    type Breaking = fn(&Path);
    let cases: [(&str, Breaking); 4] = [
        ("a dangling link", |cache| {
            kokoro_repo(cache, &[KOKORO_FILES[0], (KOKORO_MMPROJ, None)], true);
        }),
        ("no snapshot of refs/main", |cache| {
            let repo = kokoro_repo(cache, &KOKORO_FILES, true);
            std::fs::write(repo.join("refs/main"), "d".repeat(40)).expect("refs/main");
        }),
        ("an empty snapshot", |cache| {
            let repo = kokoro_repo(cache, &[], true);
            std::fs::create_dir_all(repo.join("snapshots").join(REV)).expect("a snapshot");
        }),
        ("no snapshots", |cache| {
            kokoro_repo(cache, &[], true);
        }),
    ];
    for (broken, build) in cases {
        let (_dir, cache) = folder();
        build(&cache);
        let files = reader(&cache);

        assert!(files.present(&ids(&[KOKORO])).await.is_empty(), "{broken}");
        assert_eq!(files.snapshot_dir(KOKORO).await, None, "{broken}");
    }
}

#[tokio::test]
async fn a_whole_repository_of_copies_is_present() {
    // Where symlinks are not allowed, `huggingface_hub` moves the blob into the snapshot.
    let (_dir, cache) = folder();
    let repo = kokoro_repo(&cache, &[], true);
    let snapshot = repo.join("snapshots").join(REV);
    std::fs::create_dir_all(&snapshot).expect("a snapshot");
    for (file, _blob) in KOKORO_FILES {
        std::fs::write(snapshot.join(file), b"xxxxxxxxxx").expect("a copy");
    }

    assert_eq!(
        reader(&cache).present(&ids(&[KOKORO])).await,
        set(&[KOKORO])
    );
}

#[tokio::test]
async fn present_mixes_whole_repositories_and_single_files() {
    let (_dir, cache) = folder();
    kokoro_repo(&cache, &KOKORO_FILES, true);
    ggml_repo(&cache, &BASE_AND_SMALL);

    let asked = ids(&[KOKORO, BASE, SMALL, MEDIUM, "org/absent"]);
    assert_eq!(
        reader(&cache).present(&asked).await,
        set(&[KOKORO, BASE, SMALL])
    );
}

#[tokio::test]
async fn snapshot_dir_is_posix_and_relative_to_the_cache() {
    let (_dir, cache) = folder();
    let repo = kokoro_repo(&cache, &KOKORO_FILES, true);
    let files = reader(&cache);

    let snapshot = files.snapshot_dir(KOKORO).await.expect("a snapshot folder");

    assert_eq!(snapshot, format!("{KOKORO_REPO}/snapshots/{REV}"));
    for (file, _blob) in KOKORO_FILES {
        assert!(cache.join(&snapshot).join(file).is_file());
    }
    assert_eq!(files.snapshot_dir("org/absent").await, None);
    assert_eq!(
        files.snapshot_dir(BASE).await,
        None,
        "a single file has no snapshot folder"
    );
    mark(&repo, KOKORO);
    assert_eq!(files.snapshot_dir(KOKORO).await, None);
    std::fs::remove_file(repo.join(DOWNLOADING_MARKER)).expect("removed");
    std::fs::write(repo.join("blobs/ccc.incomplete"), b"x").expect("a partial");
    assert_eq!(files.snapshot_dir(KOKORO).await, None);
}

// ---------------------------------------------------------------- deleting

#[tokio::test]
async fn delete_removes_the_repo_folder() {
    let (_dir, cache) = folder();
    let doomed = make_repo(&cache, MODEL, &["f00d"], false);
    let kept = make_repo(&cache, "org/other", &["f00d"], false);
    let files = reader(&cache);

    files.delete(MODEL).await.expect("the delete");
    files
        .delete(MODEL)
        .await
        .expect("already gone: nothing to do");

    assert!(!doomed.exists());
    assert!(kept.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn a_delete_that_fails_says_why() {
    use std::os::unix::fs::PermissionsExt as _;

    let (_dir, cache) = folder();
    let repo = make_repo(&cache, MODEL, &["f00d"], false);
    let files = reader(&cache);
    std::fs::set_permissions(&repo, std::fs::Permissions::from_mode(0o555)).expect("read-only");
    let probe = repo.join("probe");
    let root = std::fs::write(&probe, b"").is_ok(); // root writes anyway: nothing to test

    let result = files.delete(MODEL).await;

    std::fs::set_permissions(&repo, std::fs::Permissions::from_mode(0o755)).expect("writable");
    if !root {
        let message = "Could not delete org/m: Permission denied";
        assert_eq!(
            result,
            Err(SpeechSettingsError {
                status: 500,
                message: message.to_owned()
            })
        );
    }
}

#[tokio::test]
async fn delete_one_file_keeps_its_siblings() {
    let (_dir, cache) = folder();
    let repo = ggml_repo(
        &cache,
        &[
            BASE_AND_SMALL[0],
            BASE_AND_SMALL[1],
            ("r1", BASE_FILE, Some("aaa")),
            ("r3", "x.bin", Some("aaa")),
        ],
    );
    let files = reader(&cache);

    files.delete(BASE).await.expect("the delete");

    // The link of `x.bin` (another model) still uses blob aaa, so the blob stays.
    assert!(std::fs::symlink_metadata(repo.join("snapshots/r2").join(BASE_FILE)).is_err());
    assert!(std::fs::symlink_metadata(repo.join("snapshots/r1").join(BASE_FILE)).is_err());
    assert!(repo.join("blobs/aaa").exists());
    files
        .delete(&format!("{GGML}/x.bin"))
        .await
        .expect("the delete");
    assert!(!repo.join("blobs/aaa").exists());
    assert!(repo.join("snapshots/r1").join(SMALL_FILE).exists());
    assert!(repo.join("blobs/bbb").exists());

    files.delete(SMALL).await.expect("the delete");

    assert!(!repo.exists());
}

#[tokio::test]
async fn deleting_the_last_file_spares_a_download_into_the_folder() {
    // Medium is downloading into the folder and has no link yet: removing base, the only
    // complete file, must not remove the folder under it.
    let (_dir, cache) = folder();
    let repo = ggml_repo(&cache, &BASE_AND_SMALL[..1]);
    std::fs::write(repo.join("blobs/ccc.1a2b3c4d.incomplete"), b"x").expect("a partial");
    mark(&repo, MEDIUM);
    let files = reader(&cache);

    files.delete(BASE).await.expect("the delete");

    assert!(std::fs::symlink_metadata(repo.join("snapshots/r2").join(BASE_FILE)).is_err());
    assert!(!repo.join("blobs/aaa").exists());
    assert_eq!(read_text(&repo.join(DOWNLOADING_MARKER)), MEDIUM);
    assert!(repo.join("blobs/ccc.1a2b3c4d.incomplete").exists());
}

#[tokio::test]
async fn a_delete_of_a_file_that_is_not_there_is_fine() {
    let (_dir, cache) = folder();

    reader(&cache)
        .delete(BASE)
        .await
        .expect("nothing to delete");
}

// ---------------------------------------------------------------- repository ids

#[tokio::test]
async fn a_model_id_cannot_name_another_folder() {
    let (dir, cache) = folder();
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&outside).expect("a folder");
    std::fs::write(outside.join("kept"), b"").expect("a file");
    let files = reader(&cache);

    for model_id in ["..", "org/../..", "org\\..\\..", "org--x/y"] {
        let error = files.delete(model_id).await.expect_err(model_id);

        assert!(
            names_a_repo_id(&error.message),
            "{model_id}: {}",
            error.message
        );
    }
    assert!(outside.join("kept").exists());
    assert!(cache.exists());
}

/// Repository ids `validate_repo_id` refuses that `split_model_id` lets through.
fn refused_repo_ids() -> Vec<String> {
    let mut refused: Vec<String> = [
        "-org/m",
        "org-/m",
        ".org/m",
        "org./m",
        "org/-m",
        "org/m-",
        "org/.m",
        "org/m.",
        "org/m.git",
        "org/m..x",
        "o..rg/m",
        "or--g/m",
        "org/m--x",
        "org/m n",
        "org/m+x",
    ]
    .map(str::to_owned)
    .into();
    refused.push(format!("org/caf{}", char::from(0xE9_u8)));
    refused.push(format!("org/{}", "m".repeat(97)));
    refused.push(format!("{}/m", "o".repeat(97)));
    refused
}

#[tokio::test(flavor = "multi_thread")]
async fn repository_ids_are_refused_as_validate_repo_id_refuses_them() {
    let fixture = Fixture::serving(&[model_repo()]).await;
    let files = fixture.files(false);

    for repo_id in refused_repo_ids() {
        for model_id in [repo_id.clone(), format!("{repo_id}/{MODEL_FILE}")] {
            let error = refusal(files.download(&model_id).await);

            assert!(
                names_a_repo_id(&error.message),
                "{model_id}: {}",
                error.message
            );
            assert!(
                files
                    .present(std::slice::from_ref(&model_id))
                    .await
                    .is_empty(),
                "{model_id}"
            );
            assert_eq!(files.snapshot_path(&model_id).await, None, "{model_id}");
            assert_eq!(files.snapshot_dir(&model_id).await, None, "{model_id}");
            assert!(files.delete(&model_id).await.is_err(), "{model_id}");
        }
    }
    assert!(
        fixture.requests().await.is_empty(),
        "a refused id reached the Hub"
    );
    assert!(files.progress().is_none());
}

#[tokio::test]
async fn repository_ids_at_the_limits_are_accepted() {
    let (_dir, cache) = folder();
    let files = reader(&cache);
    let accepted = [
        "org/m".to_owned(),
        "Org_1.x/Name-2.y_z".to_owned(),
        "o/m.gitx".to_owned(),
        "1/2".to_owned(),
        format!("{}/{}", "o".repeat(96), "m".repeat(96)),
        "org/m/file..name--x.bin".to_owned(),
    ];

    for model_id in &accepted {
        files
            .delete(model_id)
            .await
            .unwrap_or_else(|error| panic!("{model_id}: {}", error.message));
    }
}

// ---------------------------------------------------------------- one download per folder

#[derive(Default)]
struct FakeFiles {
    downloading: Mutex<Option<String>>,
}

#[async_trait]
impl ModelFiles for FakeFiles {
    fn progress(&self) -> Option<(String, DownloadProgress)> {
        lock(&self.downloading).clone().map(|model_id| {
            let progress = DownloadProgress {
                done_bytes: 0,
                total_bytes: None,
            };
            (model_id, progress)
        })
    }

    async fn download(&self, _model_id: &str) -> Result<(), DownloadFailure> {
        Ok(())
    }

    async fn cancel(&self) {}

    async fn delete(&self, _model_id: &str) -> Result<(), SpeechSettingsError> {
        Ok(())
    }

    async fn incomplete(&self) -> BTreeSet<String> {
        BTreeSet::new()
    }

    async fn present(&self, _model_ids: &[String]) -> BTreeSet<String> {
        BTreeSet::new()
    }

    async fn snapshot_path(&self, _model_id: &str) -> Option<String> {
        None
    }

    async fn snapshot_dir(&self, _model_id: &str) -> Option<String> {
        None
    }

    fn cleanup(&self) {}
}

fn fake_files() -> Arc<dyn ModelFiles> {
    Arc::new(FakeFiles::default())
}

#[test]
fn a_reserved_folder_is_busy_until_its_owner_releases_it() {
    let files = fake_files();
    assert!(!downloads::busy(&files));

    downloads::reserve(&files, "first-run queue");
    assert!(downloads::busy(&files));
    downloads::release(&files, "someone else");
    assert!(downloads::busy(&files), "only its owner releases it");
    downloads::release(&files, "first-run queue");

    assert!(!downloads::busy(&files));
}

#[test]
fn a_running_download_makes_its_folder_busy() {
    let fake = Arc::new(FakeFiles::default());
    let files: Arc<dyn ModelFiles> = Arc::clone(&fake) as Arc<dyn ModelFiles>;

    *lock(&fake.downloading) = Some(MODEL.to_owned());
    assert!(downloads::busy(&files));
    *lock(&fake.downloading) = None;

    assert!(!downloads::busy(&files));
}

#[test]
fn each_folder_is_reserved_on_its_own() {
    let (first, second) = (fake_files(), fake_files());

    downloads::reserve(&first, "queue");

    assert!(downloads::busy(&first));
    assert!(!downloads::busy(&second));
    downloads::release(&first, "queue");
}

#[test]
fn a_new_reservation_takes_the_folder_over() {
    let files = fake_files();
    downloads::reserve(&files, "first");
    downloads::reserve(&files, "second");

    downloads::release(&files, "first");
    assert!(downloads::busy(&files));
    downloads::release(&files, "second");

    assert!(!downloads::busy(&files));
}

#[test]
fn a_release_without_a_reservation_is_fine() {
    let files = fake_files();

    downloads::release(&files, "nobody");

    assert!(!downloads::busy(&files));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_of_hf_model_files_makes_its_folder_busy() {
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    let files = fixture.files(false);
    let shared: Arc<dyn ModelFiles> = Arc::clone(&files) as Arc<dyn ModelFiles>;
    let (download, gate) = held(&fixture, &files, MODEL, 0).await;

    assert!(downloads::busy(&shared));
    gate.open();
    finish(download).await.expect("the download");

    assert!(!downloads::busy(&shared));
}

// ---------------------------------------------------------------- audit: rulings and edges

/// The Hub, answering as the fixture's does but this much later.
struct Slow {
    hub: HubResponder,
    delay: Duration,
}

impl Respond for Slow {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        self.hub.respond(request).set_delay(self.delay)
    }
}

/// Every file and link under `root` that is not in the repository's `blobs`, `snapshots` or
/// `refs`, nor its marker.
fn strays(root: &Path, repo: &Path) -> Vec<String> {
    let allowed = [
        repo.join("blobs"),
        repo.join("snapshots"),
        repo.join("refs"),
        repo.join(DOWNLOADING_MARKER),
    ];
    tree(root)
        .into_iter()
        .filter(|entry| entry.kind != "dir")
        .filter(|entry| {
            let path = root.join(&entry.path);
            !allowed.iter().any(|allowed| path.starts_with(allowed))
        })
        .map(|entry| entry.path)
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn failure_texts_name_the_status_and_the_url() {
    // Ruling: the Rust error's words stand where Python embedded an exception's.
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    let files = fixture.files(false);
    let file = fixture.file(MODEL, MODEL_FILE);
    let hub = fixture.server.uri();

    let unknown = refusal(files.download("org/unknown").await);
    fixture.cdn.script([Step::status(403)]);
    let refused = refusal(files.download(MODEL).await);
    Mock::given(method("HEAD"))
        .respond_with(ResponseTemplate::new(404))
        .with_priority(1)
        .mount(&fixture.server)
        .await;
    let missing = refusal(files.download(MODEL).await);

    assert_eq!(
        unknown.message,
        format!(
            "Could not get the size of org/unknown from Hugging Face: 401 Unauthorized for url: \
             {hub}/api/models/org/unknown?blobs=true"
        )
    );
    assert_eq!(
        refused.message,
        format!(
            "Downloading org/m failed: 403 Forbidden for url: {}/blobs/{}",
            fixture.cdn.base, file.blob
        )
    );
    assert_eq!(
        missing.message,
        format!(
            "Downloading org/m failed: 404 Not Found for url: {hub}/{MODEL}/resolve/{REV}/{MODEL_FILE}"
        )
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn only_hf_token_is_read() {
    // Ruling: neither `HUGGING_FACE_HUB_TOKEN` nor `$HF_HOME/token`, which `huggingface_hub`
    // also read.
    let fixture = Fixture::serving(&[model_repo()]).await;
    let home = TempDir::new().expect("a temporary folder");
    std::fs::write(
        home.path().join("token"),
        concat!("file", "-token-", "1111"),
    )
    .expect("a token file");
    let variables = [
        ("HF_ENDPOINT", fixture.server.uri()),
        (
            "HUGGING_FACE_HUB_TOKEN",
            concat!("legacy", "-token-", "2222").to_owned(),
        ),
        ("HF_HOME", home.path().to_string_lossy().into_owned()),
    ];

    tokio::task::spawn_blocking(move || {
        in_child("child_downloads_from_the_environments_hub", &variables);
    })
    .await
    .expect("the child ran");

    let requests = fixture.requests().await;
    assert!(!requests.is_empty());
    assert!(
        requests
            .iter()
            .all(|request| request.authorization.is_none()),
        "{requests:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_head_gives_up_after_twenty_redirects() {
    // `_httpx2_follow_hub_redirects_with_backoff`: `_MAX_REDIRECTS` is 20.
    let fixture = Fixture::serving(&[model_repo()]).await;
    let resolve = format!("/{MODEL}/resolve/{REV}/{MODEL_FILE}");
    Mock::given(method("HEAD"))
        .respond_with(ResponseTemplate::new(307).insert_header("Location", resolve.as_str()))
        .with_priority(1)
        .mount(&fixture.server)
        .await;

    let error = refusal(fixture.files(false).download(MODEL).await);

    assert_eq!(error.status, 502);
    assert!(
        error
            .message
            .starts_with("Downloading org/m failed: Exceeded 20 redirects while resolving"),
        "{}",
        error.message
    );
    let resolves = fixture.resolves().await;
    assert_eq!(resolves.len(), 20, "{resolves:?}");
    assert!(resolves.iter().all(|request| request.method == "HEAD"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_head_without_an_answer_fails_after_ten_seconds() {
    // `HF_HUB_ETAG_TIMEOUT`, and no retry of a `HEAD`.
    let fixture = Fixture::serving(&[model_repo()]).await;
    Mock::given(method("HEAD"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(20)))
        .with_priority(1)
        .mount(&fixture.server)
        .await;
    let asked = Instant::now();

    fixture.fetch(MODEL).await.expect_err("no answer");

    let waited = asked.elapsed();
    assert!(
        waited >= Duration::from_millis(9500) && waited < Duration::from_secs(15),
        "{waited:?}"
    );
    assert_eq!(fixture.resolves().await.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_storage_host_that_does_not_answer_is_left_after_ten_seconds() {
    // `HF_HUB_DOWNLOAD_TIMEOUT` covers the wait for the answer too (httpx's read timeout): after
    // 10 s without one, the download resumes a second later.
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    fixture.cdn.script([Step::stalled(Duration::from_secs(20))]);

    fixture.fetch(MODEL).await.expect("resumed");

    let gets = fixture.cdn.gets();
    assert_eq!(gets.len(), 2, "{gets:?}");
    let gap = gets[1].at.duration_since(gets[0].at);
    assert!(
        gap >= Duration::from_millis(10_500) && gap < Duration::from_secs(15),
        "{gap:?}: 10 s without an answer, then 1 s"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_body_that_stops_coming_is_resumed_after_ten_seconds() {
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    fixture
        .cdn
        .script([Step::stalled_after(300, Duration::from_secs(20))]);

    fixture.fetch(MODEL).await.expect("resumed");

    let gets = fixture.cdn.gets();
    assert_eq!(fixture.cdn.ranges(), [None, Some("bytes=300-".to_owned())]);
    let gap = gets[1].at.duration_since(gets[0].at);
    assert!(
        gap >= Duration::from_millis(10_500) && gap < Duration::from_secs(15),
        "{gap:?}"
    );
    let file = fixture.file(MODEL, MODEL_FILE);
    assert_eq!(
        read(&fixture.repo(REPO).join("blobs").join(&file.blob)),
        file.data
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connection_reset_midway_is_resumed() {
    // Ruling: every transport failure is resumed. Python resumed connect, timeout and protocol
    // errors only; a reset was a `ReadError`, and ended the download.
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    fixture.cdn.script([Step::reset_after(300)]);

    fixture.fetch(MODEL).await.expect("resumed");

    let gets = fixture.cdn.gets();
    assert_eq!(gets.len(), 2, "{gets:?}");
    assert_apart(&gets, &[1]);
    let file = fixture.file(MODEL, MODEL_FILE);
    assert_eq!(
        read(&fixture.repo(REPO).join("blobs").join(&file.blob)),
        file.data
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_storage_host_that_refuses_connections_is_tried_six_times() {
    // A connect error is resumed too: five times, a second apart, then the error.
    let fixture = Fixture::serving(&[model_repo()]).await;
    let file = fixture.file(MODEL, MODEL_FILE);
    let location = format!("{}/blobs/{}", refused_base(), file.blob);
    Mock::given(method("HEAD"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("Location", location.as_str())
                .insert_header("X-Linked-Etag", format!("\"{}\"", file.blob).as_str())
                .insert_header("X-Linked-Size", TOTAL.to_string().as_str()),
        )
        .with_priority(1)
        .mount(&fixture.server)
        .await;
    let asked = Instant::now();

    let error = refusal(fixture.files(false).download(MODEL).await);

    assert!(
        asked.elapsed() >= Duration::from_secs(5),
        "{:?}",
        asked.elapsed()
    );
    assert_eq!(error.status, 502);
    assert!(
        error.message.starts_with("Downloading org/m failed: "),
        "{}",
        error.message
    );
    assert!(!fixture.repo(REPO).exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_name_cannot_lead_out_of_the_snapshot() {
    // `snapshot_download` (services mode's downloader in Python) refused a pointer outside
    // `snapshots/` (`_get_pointer_path`'s "Invalid pointer path"): a listed name or a commit with
    // `..` writes nothing outside the repository's own folders.
    let cases = [
        ("../../escaped.bin", REV),
        ("../../../../escaped.bin", REV),
        ("escaped.bin", "../.."),
    ];
    for (name, commit) in cases {
        let file = HubFile::lfs(name, pattern(1, TOTAL));
        let fixture = Fixture::serving(&[HubRepo::new(MODEL, commit, vec![file.clone()])]).await;
        // A URL's dot segments are resolved before it is sent: answer where it lands.
        let sent = format!("{}/{MODEL}/resolve/{commit}/{name}", fixture.server.uri());
        let landed = Url::parse(&sent).expect("a URL").path().to_owned();
        let headers = ResponseTemplate::new(200)
            .insert_header("X-Repo-Commit", commit)
            .insert_header("X-Linked-Etag", format!("\"{}\"", file.blob).as_str())
            .insert_header("X-Linked-Size", TOTAL.to_string().as_str());
        Mock::given(path(landed.as_str()))
            .respond_with(headers.set_body_bytes(file.data.clone()))
            .with_priority(1)
            .mount(&fixture.server)
            .await;
        let root = fixture
            .cache
            .parent()
            .expect("the temporary folder")
            .to_path_buf();

        let result = fixture.fetch(MODEL).await;

        let outside = strays(&root, &fixture.repo(REPO));
        assert!(
            outside.is_empty(),
            "{name} at {commit}: {outside:?} ({result:?})"
        );
        assert!(result.is_err(), "{name} at {commit}");
    }
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn where_a_link_cannot_be_made_the_blob_is_moved_into_the_snapshot() {
    // A link whose target is longer than the system takes (4 095 bytes: one `../` per nested
    // folder) cannot be made, as no link can on Windows without developer mode: the blob is
    // moved into the snapshot, and the model is complete.
    let name = format!("{}{MODEL_FILE}", "d/".repeat(1400));
    let file = HubFile::lfs(&name, pattern(1, TOTAL));
    let fixture = Fixture::serving(&[HubRepo::new(MODEL, REV, vec![file.clone()])]).await;

    fixture.fetch(MODEL).await.expect("the download");

    let pointer = fixture.repo(REPO).join("snapshots").join(REV).join(&name);
    let metadata = std::fs::symlink_metadata(&pointer).expect("the file");
    assert!(metadata.is_file(), "moved, not linked");
    assert_eq!(read(&pointer), file.data);
    assert!(!fixture.repo(REPO).join("blobs").join(&file.blob).exists());

    fixture.fetch(MODEL).await.expect("again");

    assert_eq!(
        fixture.file_gets().await.len(),
        1,
        "complete: not fetched again"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn nested_files_are_linked_from_as_deep_as_they_are() {
    let deep = HubFile::lfs("voices/en/af.bin", pattern(10, 600));
    let repo_files = vec![HubFile::lfs(MODEL_FILE, pattern(1, TOTAL)), deep.clone()];
    let fixture = Fixture::serving(&[HubRepo::new(MODEL, REV, repo_files)]).await;
    let files = fixture.files(false);

    files.download(MODEL).await.expect("the download");

    let pointer = fixture
        .repo(REPO)
        .join("snapshots")
        .join(REV)
        .join("voices/en/af.bin");
    assert_eq!(
        std::fs::read_link(&pointer).expect("a link"),
        Path::new("../../../../blobs").join(&deep.blob)
    );
    assert_eq!(read(&pointer), deep.data);
    assert_eq!(
        files.snapshot_dir(MODEL).await,
        Some(format!("{REPO}/snapshots/{REV}"))
    );
    assert_eq!(files.present(&ids(&[MODEL])).await, set(&[MODEL]));

    files.delete(MODEL).await.expect("the delete");

    assert!(!fixture.repo(REPO).exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_between_two_files_stops_at_once_and_leaves_nothing() {
    // Kokoro's model file is in; its mmproj's `HEAD` takes 5 s. The learner's cancel removes
    // the whole repository, the finished file too, even with resume.
    let fixture = Fixture::serving(&[kokoro_hub()]).await;
    let slow = Slow {
        hub: HubResponder {
            state: Arc::clone(&fixture.state),
            prefix: String::new(),
            cdn: None,
        },
        delay: Duration::from_secs(5),
    };
    Mock::given(method("HEAD"))
        .and(path(format!("/{KOKORO}/resolve/{REV}/{KOKORO_MMPROJ}")))
        .respond_with(slow)
        .with_priority(1)
        .mount(&fixture.server)
        .await;
    let files = fixture.files(true);
    let download = start(&files, KOKORO);
    let first = fixture
        .repo(KOKORO_REPO)
        .join("snapshots")
        .join(REV)
        .join(KOKORO_MODEL);
    within(async {
        while !first.exists() {
            pause(5).await;
        }
    })
    .await;
    let asked = Instant::now();

    within(files.cancel()).await;

    assert!(
        asked.elapsed() < Duration::from_secs(2),
        "it waited for the HEAD"
    );
    assert_eq!(finish(download).await, Err(DownloadFailure::Cancelled));
    assert!(!fixture.repo(KOKORO_REPO).exists());
}

/// The size of a partial that is complete already, and sparse: its download goes straight to
/// the checksum, which takes seconds in a debug build.
const CHECKSUMMED: u64 = 128 << 20;

/// A model whose partial is complete (sparse, `CHECKSUMMED` bytes) and marked, and whose
/// `X-Linked-Etag` is not its SHA-256.
async fn checksummed() -> (Fixture, HubFile) {
    let mut file = HubFile::lfs(MODEL_FILE, pattern(1, TOTAL));
    let other = sha256_hex(b"other bytes");
    file.blob.clone_from(&other);
    file.linked = Some((format!("\"{other}\""), Some(CHECKSUMMED.to_string())));
    file.listed = Listed::Bytes(CHECKSUMMED);
    let fixture = Fixture::serving(&[HubRepo::new(MODEL, REV, vec![file.clone()])]).await;
    let repo = fixture.repo(REPO);
    std::fs::create_dir_all(repo.join("blobs")).expect("blobs");
    std::fs::File::create(partial_of(&repo, &file))
        .and_then(|partial| partial.set_len(CHECKSUMMED))
        .expect("a sparse partial");
    mark(&repo, MODEL);
    (fixture, file)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_during_the_checksum_leaves_nothing() {
    let (fixture, file) = checksummed().await;
    let files = fixture.files(true);
    let download = start(&files, MODEL);
    until_done(&files, usize::try_from(CHECKSUMMED).expect("a size")).await;
    let asked = Instant::now();

    within(files.cancel()).await;

    assert!(
        asked.elapsed() < Duration::from_secs(1),
        "it waited for the checksum"
    );
    assert_eq!(finish(download).await, Err(DownloadFailure::Cancelled));
    assert!(!fixture.repo(REPO).exists());
    pause(300).await;
    assert!(!fixture.repo(REPO).join("blobs").join(&file.blob).exists());
    assert!(!fixture.repo(REPO).exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn hf_download_stops_at_once_when_cancelled_during_the_checksum() {
    // Its own promise: a cancelled token stops it at once, and nothing is renamed after.
    let (fixture, file) = checksummed().await;
    let (values, progress) = recorder();
    let cancel = CancellationToken::new();
    let task = {
        let (hub, cache, cancel) = (fixture.hub(), fixture.cache.clone(), cancel.clone());
        tokio::spawn(async move {
            Box::pin(hf_download::download(
                &http(),
                &hub,
                &cache,
                MODEL,
                &cancel,
                progress,
            ))
            .await
        })
    };
    within(async {
        while lock(&values).last() != Some(&CHECKSUMMED) {
            pause(1).await;
        }
    })
    .await;
    let asked = Instant::now();

    cancel.cancel();

    let result = within(task).await.expect("no panic");
    assert!(
        asked.elapsed() < Duration::from_secs(1),
        "it waited for the checksum"
    );
    assert!(
        matches!(result, Err(DownloadError::Cancelled)),
        "{result:?}"
    );
    assert!(!fixture.repo(REPO).join("blobs").join(&file.blob).exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_id_leaves_a_running_download_alone() {
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    let files = fixture.files(false);
    let (download, gate) = held(&fixture, &files, MODEL, 0).await;
    let before = files.progress();
    assert!(before.is_some());

    let error = refusal(files.download("org/m..x").await);

    assert!(names_a_repo_id(&error.message), "{}", error.message);
    assert_eq!(files.progress(), before);
    within(files.cancel()).await;
    assert_eq!(finish(download).await, Err(DownloadFailure::Cancelled));
    assert!(!fixture.repo(REPO).exists());
    gate.open();
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_sibling_while_a_file_downloads_spares_the_folder() {
    // The service refuses to delete the model downloading, not its siblings.
    let fixture = Fixture::redirecting(&[ggml_hub()]).await;
    let repo = ggml_repo(&fixture.cache, &BASE_AND_SMALL[..1]);
    let files = fixture.files(false);
    let (download, gate) = held(&fixture, &files, MEDIUM, 100).await;
    until_done(&files, 100).await;

    files.delete(BASE).await.expect("the delete");

    assert!(
        repo.join(DOWNLOADING_MARKER).exists(),
        "medium writes into it"
    );
    gate.open();
    finish(download).await.expect("medium");
    assert_eq!(files.present(&ids(&[BASE, MEDIUM])).await, set(&[MEDIUM]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_that_ends_leaves_another_one_shown_and_cancellable() {
    // Two downloads on one folder object (the service never starts two): the first's end must
    // not hide the second's progress, nor keep a cancel from reaching it.
    let fixture = Fixture::redirecting(&[model_repo(), kokoro_hub()]).await;
    let files = fixture.files(false);
    let (first, first_gate) = held(&fixture, &files, MODEL, 0).await;
    let (second, second_gate) = held(&fixture, &files, KOKORO, 0).await;

    first_gate.open();
    finish(first).await.expect("the first download");

    let shown = within(async {
        loop {
            if let Some((model_id, _)) = files.progress() {
                return model_id;
            }
            pause(5).await;
        }
    });
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), shown)
            .await
            .ok(),
        Some(KOKORO.to_owned())
    );
    within(files.cancel()).await;
    assert_eq!(finish(second).await, Err(DownloadFailure::Cancelled));
    assert!(!fixture.repo(KOKORO_REPO).exists());
    second_gate.open();
}

// ---------------------------------------------------------------- audit: second rulings

/// Each two requests `seconds` apart, and not much more (the system adds well under 1.5 s).
fn assert_waited(requests: &[CdnRequest], seconds: &[u64]) {
    assert_eq!(requests.len(), seconds.len() + 1, "{requests:?}");
    for (pair, &wait) in requests.windows(2).zip(seconds) {
        let gap = pair[1].at.duration_since(pair[0].at);
        let least = Duration::from_secs(wait);
        assert!(
            gap >= least && gap < least + Duration::from_millis(1500),
            "{gap:?} between two tries, not {wait} s"
        );
    }
}

/// `HF_ENDPOINT` values that are not an `http://` or `https://` URL with a host.
const NOT_HTTP_ENDPOINTS: [&str; 6] = [
    "hf-mirror.example",
    "localhost:8080",
    "ftp://x",
    "ftp://x/",
    "file:///srv/hub",
    "http://",
];

#[test]
fn hub_from_env_refuses_an_endpoint_that_is_not_an_http_url() {
    // Ruling: it stops the api's start (Python failed each download; using huggingface.co
    // instead of the endpoint asked for was worse).
    for endpoint in NOT_HTTP_ENDPOINTS {
        in_child(
            "child_hub_refuses_its_endpoint",
            &[("HF_ENDPOINT", endpoint.to_owned())],
        );
    }
}

#[test]
#[ignore = "run by hub_from_env_refuses_an_endpoint_that_is_not_an_http_url, in a child process"]
fn child_hub_refuses_its_endpoint() {
    if !is_child() {
        return;
    }
    let endpoint = std::env::var("HF_ENDPOINT").expect("an endpoint");

    let error = Hub::from_env().expect_err("not an http(s) URL");

    assert_eq!(
        error,
        format!("HF_ENDPOINT must be an http:// or https:// URL: '{endpoint}'.")
    );
}

#[test]
fn an_empty_hf_endpoint_is_huggingface_co() {
    in_child("child_hub_defaults", &[("HF_ENDPOINT", String::new())]);
}

#[tokio::test(flavor = "multi_thread")]
async fn status_retries_start_over_with_each_resume() {
    // Each resumed `http_get` had an `http_stream_backoff` of its own: after a dropped
    // connection, a 429 waits 1 s again, not the 4 s the count had reached.
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    fixture.cdn.script([
        Step::status(429),
        Step::status(429),
        Step::cut_after(300),
        Step::status(429),
    ]);

    fixture
        .fetch(MODEL)
        .await
        .expect("retried and resumed to the end");

    let gets = fixture.cdn.gets();
    assert_waited(&gets, &[1, 2, 1, 1]);
    let file = fixture.file(MODEL, MODEL_FILE);
    assert_eq!(
        read(&fixture.repo(REPO).join("blobs").join(&file.blob)),
        file.data
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_resume_gives_408_and_429_their_five_retries_again() {
    // Five 429s use up one backoff's retries; after the dropped connection, another 429 is
    // retried still. `Retry-After: 0` keeps each wait to a second.
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    let limited = || Step::status_with(429, &[("Retry-After", "0")]);
    fixture.cdn.script(std::iter::repeat_with(limited).take(5));
    fixture.cdn.script([Step::cut_after(300), limited()]);

    fixture
        .fetch(MODEL)
        .await
        .expect("retried and resumed to the end");

    let gets = fixture.cdn.gets();
    assert_eq!(gets.len(), 8, "{gets:?}");
    let file = fixture.file(MODEL, MODEL_FILE);
    assert_eq!(
        read(&fixture.repo(REPO).join("blobs").join(&file.blob)),
        file.data
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_spent_rate_limit_waits_its_reset_and_a_second_more() {
    // `parse_ratelimit_headers`: on a 429, `RateLimit: "api";r=0;t=2` waits t + 1 s.
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    fixture
        .cdn
        .script([Step::status_with(429, &[("RateLimit", "\"api\";r=0;t=2")])]);

    fixture.fetch(MODEL).await.expect("retried to the end");

    assert_waited(&fixture.cdn.gets(), &[3]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_spent_rate_limit_comes_before_retry_after() {
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    fixture.cdn.script([Step::status_with(
        429,
        &[("RateLimit", "\"api\";r=0;t=2"), ("Retry-After", "6")],
    )]);

    fixture.fetch(MODEL).await.expect("retried to the end");

    assert_waited(&fixture.cdn.gets(), &[3]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rate_limit_is_found_anywhere_in_its_header_and_the_backoff_still_doubles() {
    // `_RATELIMIT_REGEX.search`, spaces allowed: 3 s. The backoff doubled after that wait, so
    // a bare 429 then waits 2 s.
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    fixture.cdn.script([
        Step::status_with(
            429,
            &[("RateLimit", "\"x\" ; junk, \"api\" ; r = 0 ; t = 2")],
        ),
        Step::status(429),
    ]);

    fixture.fetch(MODEL).await.expect("retried to the end");

    assert_waited(&fixture.cdn.gets(), &[3, 2]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rate_limit_with_requests_left_or_unreadable_is_not_waited_for() {
    // `r` is not 0: `Retry-After` decides (2 s). Its resource type unquoted: no match, so the
    // backoff (2 s, doubled once) decides.
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    fixture.cdn.script([
        Step::status_with(
            429,
            &[("RateLimit", "\"api\";r=4;t=9"), ("Retry-After", "1")],
        ),
        Step::status_with(429, &[("RateLimit", "api;r=0;t=9")]),
    ]);

    fixture.fetch(MODEL).await.expect("retried to the end");

    assert_waited(&fixture.cdn.gets(), &[2, 2]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_408_waits_its_retry_after_but_not_a_rate_limit() {
    // A rate limit counts on a 429 only; `Retry-After` on either.
    let fixture = Fixture::redirecting(&[model_repo()]).await;
    fixture.cdn.script([
        Step::status_with(408, &[("RateLimit", "\"api\";r=0;t=5")]),
        Step::status_with(408, &[("Retry-After", "3")]),
    ]);

    fixture.fetch(MODEL).await.expect("retried to the end");

    assert_waited(&fixture.cdn.gets(), &[1, 4]);
}

/// `X-Linked-Etag` values, as sent, that name no plain file once normalised.
const UNNAMING_ETAGS: [&str; 7] = [
    "\"\"",
    "\".\"",
    "\"..\"",
    "W/\"..\"",
    "\"../../escaped\"",
    "\"a/b\"",
    "\"/\"",
];

#[tokio::test(flavor = "multi_thread")]
async fn an_etag_that_cannot_name_a_file_is_refused_before_anything_is_written() {
    for etag in UNNAMING_ETAGS {
        let mut file = HubFile::lfs(MODEL_FILE, pattern(1, TOTAL));
        file.linked = Some((etag.to_owned(), Some(TOTAL.to_string())));
        let fixture = Fixture::serving(&[HubRepo::new(MODEL, REV, vec![file])]).await;
        let url = format!(
            "{}/{MODEL}/resolve/{REV}/{MODEL_FILE}",
            fixture.server.uri()
        );
        let root = fixture
            .cache
            .parent()
            .expect("the temporary folder")
            .to_path_buf();

        let fetched = fixture.fetch(MODEL).await;

        let written: Vec<Entry> = tree(&root)
            .into_iter()
            .filter(|entry| entry.kind != "dir")
            .collect();
        assert!(written.is_empty(), "{etag}: {written:?}");
        let expected = format!("Hugging Face sent an ETag that cannot name a file for {url}.");
        assert_eq!(
            fetched,
            Err(DownloadError::Failed(expected.clone())),
            "{etag}"
        );

        let error = refusal(fixture.files(false).download(MODEL).await);

        let message = format!("Downloading org/m failed: {expected}");
        assert_eq!(
            error,
            SpeechSettingsError {
                status: 502,
                message
            },
            "{etag}"
        );
        assert!(!fixture.repo(REPO).exists(), "{etag}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_etag_kept_in_git_that_cannot_name_a_file_is_refused_too() {
    let mut file = HubFile::in_git("config.json", b"{}".to_vec());
    file.etag = "\"..\"".to_owned();
    let fixture = Fixture::serving(&[HubRepo::new(MODEL, REV, vec![file])]).await;
    let url = format!("{}/{MODEL}/resolve/{REV}/config.json", fixture.server.uri());

    let fetched = fixture.fetch(MODEL).await;

    let expected = format!("Hugging Face sent an ETag that cannot name a file for {url}.");
    assert_eq!(fetched, Err(DownloadError::Failed(expected)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backslash_names_no_file_on_windows_only() {
    // On Linux `a\b` is one file name; on Windows it is a folder and a file.
    let mut file = HubFile::in_git("config.json", b"{}".to_vec());
    file.etag = "\"a\\b\"".to_owned();
    let fixture = Fixture::serving(&[HubRepo::new(MODEL, REV, vec![file])]).await;

    let fetched = fixture.fetch(MODEL).await;

    if cfg!(windows) {
        assert!(
            matches!(fetched, Err(DownloadError::Failed(_))),
            "{fetched:?}"
        );
    } else {
        fetched.expect("a file name on this system");
        assert_eq!(blob_names(&fixture.repo(REPO)), ["a\\b"]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn empty_linked_headers_fall_back_as_python_s_or_did() {
    // `X-Linked-Etag or ETag` and `X-Linked-Size or Content-Length`: an empty value counts as
    // none, so the `ETag` names the blob and the `Content-Length` is the size.
    let mut file = HubFile::lfs(MODEL_FILE, pattern(1, TOTAL));
    file.linked = Some((String::new(), Some(String::new())));
    let fixture = Fixture::serving(&[HubRepo::new(MODEL, REV, vec![file.clone()])]).await;
    let named = file.etag.trim_matches('"').to_owned();
    let repo = fixture.repo(REPO);
    std::fs::create_dir_all(repo.join("blobs")).expect("blobs");
    std::fs::write(
        repo.join("blobs").join(format!("{named}.incomplete")),
        &file.data,
    )
    .expect("a partial that is complete already");

    fixture.fetch(MODEL).await.expect("the download");

    assert!(
        fixture.file_gets().await.is_empty(),
        "the Content-Length said it was complete"
    );
    assert_eq!(blob_names(&repo), [named]);
}

// ---------------------------------------------------------------- audit: one runtime after another

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("a runtime")
}

/// The Hub, serving `state` from `listener`.
async fn hub_on(listener: TcpListener, state: &Arc<HubState>) -> MockServer {
    let server = MockServer::builder().listener(listener).start().await;
    Mock::given(any())
        .respond_with(HubResponder {
            state: Arc::clone(state),
            prefix: String::new(),
            cdn: None,
        })
        .mount(&server)
        .await;
    server
}

/// `MODEL` from the Hub at `uri` into `cache`, with a client of its own for the `GET`.
async fn fetch_from(uri: String, cache: PathBuf) -> Result<(), DownloadError> {
    std::fs::create_dir_all(&cache).expect("the cache folder");
    let hub = Hub {
        endpoint: Url::parse(&uri).expect("the Hub's URL"),
        token: None,
    };
    Box::pin(hf_download::download(
        &http(),
        &hub,
        &cache,
        MODEL,
        &CancellationToken::new(),
        |_| {},
    ))
    .await
}

/// A listener on `address` again, once its last server has let it go.
fn bind_again(address: std::net::SocketAddr) -> TcpListener {
    let started = Instant::now();
    loop {
        match TcpListener::bind(address) {
            Ok(listener) => return listener,
            Err(error) if started.elapsed() > Duration::from_secs(5) => {
                panic!("{address} is still taken: {error}")
            }
            Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

#[test]
fn a_download_on_a_new_runtime_after_another_ended_gets_through() {
    // The api stopped and started again in one process (an embedding app): the second start's
    // first download, to the same Hub, on a runtime of its own.
    let dir = TempDir::new().expect("a temporary folder");
    let state = Arc::new(HubState::default());
    state.publish(model_repo());
    let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let address = listener.local_addr().expect("an address");

    let first = runtime();
    first.block_on(async {
        let server = hub_on(listener, &state).await;
        fetch_from(server.uri(), dir.path().join("first"))
            .await
            .expect("the first download");
    });
    drop(first);
    let listener = bind_again(address);
    let second = runtime();

    second.block_on(async {
        let server = hub_on(listener, &state).await;
        fetch_from(server.uri(), dir.path().join("second"))
            .await
            .expect("the second download, from the same address");
    });
}

#[test]
fn a_download_outlives_the_runtime_of_the_one_before_it() {
    // Two runtimes at once, as each test has its own: a download starts on one while another
    // runtime, whose download went to the same Hub, ends. Nothing pooled may tie the second
    // download to the first runtime.
    let dir = TempDir::new().expect("a temporary folder");
    let state = Arc::new(HubState::default());
    state.publish(model_repo());
    let first = runtime();
    let server = first.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
        let server = hub_on(listener, &state).await;
        fetch_from(server.uri(), dir.path().join("first"))
            .await
            .expect("the first download");
        // From now on a `HEAD` is answered 2 s late: the first runtime ends meanwhile.
        let slow = Slow {
            hub: HubResponder {
                state: Arc::clone(&state),
                prefix: String::new(),
                cdn: None,
            },
            delay: Duration::from_secs(2),
        };
        Mock::given(method("HEAD"))
            .respond_with(slow)
            .with_priority(1)
            .mount(&server)
            .await;
        server
    });
    let second = runtime();
    let download = second.spawn(fetch_from(server.uri(), dir.path().join("second")));
    second.block_on(within(async {
        while hub_heads(&server).await < 2 {
            pause(5).await;
        }
    }));

    drop(first);

    second
        .block_on(within(download))
        .expect("the download did not panic")
        .expect("the second download, after the first runtime ended");
}

async fn hub_heads(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .expect("wiremock records requests")
        .iter()
        .filter(|request| request.method.as_str() == "HEAD")
        .count()
}

// ---------------------------------------------------------------- audit: signed storage URLs

/// A storage host's signed query: a credential for whoever holds the URL (nothing real).
const SIGNED: &str = concat!(
    "X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Signature=",
    "feedfacefeedfacefeedfacefeedface",
    "&Expires=1700000000"
);

/// A download whose `HEAD` sends it to a signed URL on the storage host, where each of its six
/// tries fails as `step` says. Its refusal, and every line it logged.
async fn signed_failure(step: fn() -> Step) -> (SpeechSettingsError, Vec<support::Line>) {
    let fixture = Fixture::serving(&[model_repo()]).await;
    let file = fixture.file(MODEL, MODEL_FILE);
    let signed = format!("{}/blobs/{}?{SIGNED}", fixture.cdn.base, file.blob);
    Mock::given(method("HEAD"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("Location", signed.as_str())
                .insert_header("X-Linked-Etag", format!("\"{}\"", file.blob).as_str())
                .insert_header("X-Linked-Size", TOTAL.to_string().as_str()),
        )
        .with_priority(1)
        .mount(&fixture.server)
        .await;
    fixture.cdn.script(std::iter::repeat_with(step).take(6));
    let files = fixture.files(false);

    let (result, logs) = support::capture(files.download(MODEL)).await;

    assert_eq!(
        fixture.cdn.gets().len(),
        6,
        "every try reached the storage host"
    );
    (refusal(result), logs.lines())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_transport_failure_never_shows_a_signed_url() {
    // The 502 is what the speech service keeps as `last_error` and shows; it and the log say
    // what failed, without the signed query. Python's httpx transport errors named no URL.
    let (closed, cut) = tokio::join!(
        signed_failure(Step::closed),
        signed_failure(|| Step::cut_after(0)),
    );

    for (case, (error, lines)) in [("closed", closed), ("cut", cut)] {
        assert_eq!(error.status, 502, "{case}");
        assert!(
            error.message.starts_with("Downloading org/m failed: "),
            "{case}: {}",
            error.message
        );
        for leak in ["?", "X-Amz", "feedface", "Expires="] {
            assert!(!error.message.contains(leak), "{case}: {}", error.message);
        }
        assert!(
            lines
                .iter()
                .any(|line| line.text.contains("Downloading org/m failed")),
            "{case}: the failure is logged: {lines:?}"
        );
        for line in &lines {
            for leak in ["X-Amz", "feedface", "Expires="] {
                assert!(!line.text.contains(leak), "{case}: {}", line.text);
            }
        }
    }
}
