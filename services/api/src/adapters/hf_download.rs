//! Downloads one model, a whole repository or one file of it, into a Hugging Face cache folder,
//! in process: `huggingface_hub` 2.2.0's resumable path, as the Python api's worker laid it out
//! by hand (`model_download.py --resume`).
//!
//! 1. It reads the main revision's commit and file list (`/api/models/{repo}`).
//! 2. For each file not in the snapshot yet, a `HEAD` on `/{repo}/resolve/{commit}/{file}` gives
//!    its blob's name (`X-Linked-Etag`, else `ETag`), its size (`X-Linked-Size`, else a
//!    non-redirect's `Content-Length`) and where to fetch it (a redirect off the Hub, or the URL).
//! 3. It appends to `blobs/<etag>.incomplete` with a `Range` from what an earlier attempt wrote,
//!    resuming after a dropped connection, checks the size and (for an LFS file) the SHA-256,
//!    renames it to `blobs/<etag>`, and links `snapshots/<commit>/<file>` to it (or moves the
//!    blob there where links are not allowed, as on Windows without developer mode).
//! 4. It writes `refs/main`.
//!
//! The Hub's token goes to the Hub's origin only, never to the storage host a file redirects to.

use std::fmt::{self, Write as _};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Seek as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use futures::StreamExt as _;
use reqwest::header::{CONTENT_LENGTH, CONTENT_RANGE, LOCATION, RANGE, RETRY_AFTER};
use reqwest::{RequestBuilder, Response, StatusCode};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::domain::speech::split_model_id;
use crate::secret::Secret;

/// Hugging Face's own address, when `HF_ENDPOINT` names none.
pub const DEFAULT_ENDPOINT: &str = "https://huggingface.co";

/// `huggingface_hub`'s `HEAD` timeout, and its download's between reads.
const FILE_TIMEOUT: Duration = Duration::from_secs(10);
/// The API calls' timeout.
const API_TIMEOUT: Duration = Duration::from_secs(30);
/// A download resumes after a dropped connection this many times without a new byte.
const RESUMES: u32 = 5;
/// 408 and 429 are retried this many times, after 1, 2, 4, 8 and 8 s.
const STATUS_RETRIES: u32 = 5;
/// The most redirects a `HEAD` follows on the Hub.
const MAX_REDIRECTS: usize = 20;

/// Where models come from: `HF_ENDPOINT` and `HF_TOKEN`, as `huggingface_hub` read them.
#[derive(Clone)]
pub struct Hub {
    pub endpoint: Url,
    pub token: Option<Secret>,
}

impl fmt::Debug for Hub {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Hub")
            .field("endpoint", &self.endpoint.as_str())
            .field("token", &self.token.as_ref().map(|_| "[hidden]"))
            .finish()
    }
}

impl Hub {
    /// `HF_ENDPOINT` without its final slashes (default [`DEFAULT_ENDPOINT`] when unset or
    /// empty), and `HF_TOKEN` without line breaks and outer white space (`_clean_token`); an
    /// empty token is none.
    ///
    /// # Errors
    /// `HF_ENDPOINT` is not an `http://` or `https://` URL with a host. Python started and failed
    /// each download; the api refuses to start rather than send the learner's downloads to
    /// huggingface.co when another host was meant.
    ///
    /// # Panics
    /// Never: the default endpoint is a valid URL.
    pub fn from_env() -> Result<Self, String> {
        let set = std::env::var("HF_ENDPOINT").unwrap_or_default();
        let trimmed = set.trim_end_matches('/');
        let endpoint = if set.is_empty() {
            Url::parse(DEFAULT_ENDPOINT).expect("a valid default endpoint")
        } else {
            Url::parse(trimmed)
                .ok()
                .filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
                .ok_or_else(|| {
                    format!("HF_ENDPOINT must be an http:// or https:// URL: '{set}'.")
                })?
        };
        let token = std::env::var("HF_TOKEN")
            .ok()
            .map(|token| token.replace(['\r', '\n'], "").trim().to_owned())
            .filter(|token| !token.is_empty())
            .map(Secret::new);
        Ok(Self { endpoint, token })
    }

    /// The endpoint as URLs start with it: without its final slashes.
    fn base(&self) -> String {
        self.endpoint.as_str().trim_end_matches('/').to_owned()
    }

    /// `GET {endpoint}/api/models/{repo}`.
    pub(crate) fn model_info(
        &self,
        http: &reqwest::Client,
        repo_id: &str,
        blobs: bool,
    ) -> RequestBuilder {
        let query = if blobs { "?blobs=true" } else { "" };
        let request = http
            .get(format!("{}/api/models/{repo_id}{query}", self.base()))
            .timeout(API_TIMEOUT);
        self.authorized(request, &self.endpoint)
    }

    /// The request with the token, if it goes to the Hub's origin.
    fn authorized(&self, request: RequestBuilder, url: &Url) -> RequestBuilder {
        match &self.token {
            Some(token) if same_origin(url, &self.endpoint) => request.bearer_auth(token.expose()),
            _ => request,
        }
    }
}

/// Scheme, host and port, the default port of the scheme filled in.
fn origin(url: &Url) -> (String, Option<String>, Option<u16>) {
    (
        url.scheme().to_owned(),
        url.host_str().map(str::to_lowercase),
        url.port_or_known_default(),
    )
}

fn same_origin(a: &Url, b: &Url) -> bool {
    origin(a) == origin(b)
}

/// A redirect stays on the Hub: the same origin, or one of Hugging Face's own.
fn on_the_hub(from: &Url, to: &Url, hub: &Hub) -> bool {
    same_origin(from, to)
        || same_origin(to, &hub.endpoint)
        || ["https://huggingface.co", "https://hf.co"]
            .iter()
            .filter_map(|known| Url::parse(known).ok())
            .any(|known| same_origin(to, &known))
}

/// Why a download did not finish.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DownloadError {
    /// The disk filled up (`ENOSPC`, Windows' disk-full errors).
    #[error("not enough disk space")]
    DiskFull,
    /// Its token was cancelled.
    #[error("the download was cancelled")]
    Cancelled,
    /// An LFS file's bytes are not the ones its SHA-256 names; the partial file is removed.
    #[error("{file} does not match its checksum.")]
    Checksum { file: String },
    /// Anything else, in words for the learner (never the token).
    #[error("{0}")]
    Failed(String),
}

impl From<io::Error> for DownloadError {
    fn from(error: io::Error) -> Self {
        if error.kind() == io::ErrorKind::StorageFull {
            Self::DiskFull
        } else {
            Self::Failed(error.to_string())
        }
    }
}

/// An error answer's words: `401 Unauthorized for url: …`.
fn status_error(status: StatusCode, url: &str) -> DownloadError {
    DownloadError::Failed(format!("{status} for url: {url}"))
}

/// A request that got no answer, in words without its URL: a storage host's URL is signed, and
/// these words reach the learner and the logs (httpx's transport errors named no URL).
fn transport_error(error: reqwest::Error) -> DownloadError {
    DownloadError::Failed(error.without_url().to_string())
}

/// `future`, or `Cancelled` as soon as `cancel` is.
async fn cancellable<T>(
    cancel: &CancellationToken,
    future: impl Future<Output = T>,
) -> Result<T, DownloadError> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(DownloadError::Cancelled),
        value = future => Ok(value),
    }
}

/// `models--{org}--{name}`: the folder a repository's files live in.
#[must_use]
pub fn repo_folder_name(repo_id: &str) -> String {
    format!("models--{}", repo_id.replace('/', "--"))
}

/// `huggingface_hub`'s `validate_repo_id`: `name` or `namespace/name`, each of 1 to 96 ASCII
/// letters, digits, `_`, `-` and `.`, starting and ending with a letter, digit or `_`; no `--`
/// or `..`; not ending in `.git`.
///
/// # Errors
/// `huggingface_hub`'s message.
pub fn validate_repo_id(repo_id: &str) -> Result<(), String> {
    if repo_id.matches('/').count() > 1 {
        return Err(format!(
            "Repo id must be in the form 'repo_name' or 'namespace/repo_name': '{repo_id}'. Use \
             `repo_type` argument if needed."
        ));
    }
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let part = |part: &str| {
        (1..=96).contains(&part.chars().count())
            && part.chars().all(|c| word(c) || c == '-' || c == '.')
            && part.chars().next().is_some_and(word)
            && part.chars().last().is_some_and(word)
    };
    if !repo_id.split('/').all(part) {
        return Err(format!(
            "Repo id must use alphanumeric chars, '-', '_' or '.'. The name cannot start or end \
             with '-' or '.' and the maximum length is 96: '{repo_id}'."
        ));
    }
    if repo_id.contains("--") || repo_id.contains("..") {
        return Err(format!("Cannot have -- or .. in repo_id: '{repo_id}'."));
    }
    // `str.endswith`, which is case-sensitive.
    #[allow(
        clippy::case_sensitive_file_extension_comparisons,
        reason = "huggingface_hub's check is case-sensitive"
    )]
    if repo_id.ends_with(".git") {
        return Err(format!("Repo_id cannot end by '.git': '{repo_id}'."));
    }
    Ok(())
}

/// The `HEAD` client: it follows no redirect itself (those on the Hub are followed by hand, the
/// token with them; one to a storage host carries the file's metadata). One per download, not
/// one per process: a pooled connection belongs to the runtime that opened it, and two runtimes
/// alive at once (an embedding app, or tests) must not hand each other a connection that dies
/// with its runtime.
fn head_client() -> reqwest::Client {
    super::http_client::without_redirects(true, FILE_TIMEOUT)
}

/// `model_id` (`org/name`, or `org/name/file`) from `hub` into `cache_dir`, with `progress`
/// told the model's bytes on disk (its complete files and the partial being written) as they
/// land, the model's total last. A cancelled `cancel` stops it at once; what it wrote stays, as
/// a killed worker's did.
///
/// # Errors
/// [`DownloadError`]: a full disk, a cancel, a checksum that does not match, or a failure.
pub async fn download(
    http: &reqwest::Client,
    hub: &Hub,
    cache_dir: &Path,
    model_id: &str,
    cancel: &CancellationToken,
    progress: impl Fn(u64) + Send + Sync,
) -> Result<(), DownloadError> {
    let (repo_id, only) = split_model_id(model_id).map_err(DownloadError::Failed)?;
    validate_repo_id(&repo_id).map_err(DownloadError::Failed)?;
    let (commit, siblings) = cancellable(cancel, revision(http, hub, &repo_id)).await??;
    let names = match only {
        Some(file) => vec![file],
        None => siblings,
    };
    let storage = cache_dir.join(repo_folder_name(&repo_id));
    let head = head_client();
    if let Some(name) = names
        .iter()
        .find(|name| !inside_the_snapshot(&commit, name))
    {
        return Err(DownloadError::Failed(format!(
            "Invalid pointer path: cannot create pointer path in snapshot folder if \
             `storage_folder='{}'`, `revision='{commit}'` and `relative_filename='{name}'`.",
            storage.display()
        )));
    }
    let mut done = 0;
    for name in &names {
        let pointer = storage.join("snapshots").join(&commit).join(name);
        if pointer.is_file() {
            // Complete already: a link to its blob, or the file itself.
            done += fs::metadata(&pointer).map_or(0, |metadata| metadata.len());
            continue;
        }
        let url = format!("{}/{repo_id}/resolve/{commit}/{name}", hub.base());
        let metadata = cancellable(cancel, file_metadata(&head, hub, &url)).await??;
        let blob = storage.join("blobs").join(&metadata.etag);
        if !blob.is_file() {
            fs::create_dir_all(blob.parent().unwrap_or(&storage))?;
            let partial = blob.with_file_name(format!("{}.incomplete", metadata.etag));
            if let (Ok(written), Some(size)) = (fs::metadata(&partial), metadata.size)
                && written.is_file()
                && written.len() > size
            {
                // Longer than the file: no range continues it (416).
                fs::remove_file(&partial)?;
            }
            // Written from its end, not in append mode: on Windows append mode cannot truncate,
            // and a server that ignores the range makes the partial start over.
            let mut out = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(&partial)?;
            let start = out.seek(io::SeekFrom::End(0))?;
            progress(done + start);
            let location = Url::parse(&metadata.location)
                .map_err(|error| DownloadError::Failed(error.to_string()))?;
            let token = hub.token.as_ref().filter(|_| {
                location.host_str() == hub.endpoint.host_str()
                    && location.port_or_known_default() == hub.endpoint.port_or_known_default()
            });
            let fetch = Fetch {
                http,
                url: &metadata.location,
                token,
                name,
                cancel,
            };
            fetch
                .write_to(&mut out, start, metadata.size, &|written| {
                    progress(done + written);
                })
                .await?;
            drop(out);
            if is_sha256(&metadata.etag)
                && !cancellable(cancel, matches_sha256(&partial, &metadata.etag, cancel)).await??
            {
                let _ = fs::remove_file(&partial);
                return Err(DownloadError::Checksum { file: name.clone() });
            }
            fs::rename(&partial, &blob)?;
        }
        done += fs::metadata(&blob).map_or(0, |metadata| metadata.len());
        link(&blob, &pointer, &metadata.etag, name)?;
        progress(done);
    }
    let refs = storage.join("refs");
    fs::create_dir_all(&refs)?;
    fs::write(refs.join("main"), &commit)?;
    progress(done);
    Ok(())
}

/// The main revision's commit, and its files in the listing's order.
async fn revision(
    http: &reqwest::Client,
    hub: &Hub,
    repo_id: &str,
) -> Result<(String, Vec<String>), DownloadError> {
    let request = hub.model_info(http, repo_id, false);
    let response = request.send().await.map_err(transport_error)?;
    let url = response.url().to_string();
    if !response.status().is_success() {
        return Err(status_error(response.status(), &url));
    }
    let info: Value = response.json().await.map_err(transport_error)?;
    let Some(commit) = info.get("sha").and_then(Value::as_str) else {
        return Err(DownloadError::Failed(format!(
            "Hugging Face names no commit for {repo_id}."
        )));
    };
    let names = info
        .get("siblings")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|sibling| sibling.get("rfilename").and_then(Value::as_str))
        .map(str::to_owned)
        .collect();
    Ok((commit.to_owned(), names))
}

/// What a `HEAD` says of a file.
struct Metadata {
    etag: String,
    size: Option<u64>,
    location: String,
}

/// `get_hf_file_metadata`: a `HEAD` asking for the bytes as they are, following the redirects
/// that stay on the Hub (its token with them).
async fn file_metadata(
    head: &reqwest::Client,
    hub: &Hub,
    url: &str,
) -> Result<Metadata, DownloadError> {
    let mut url = Url::parse(url).map_err(|error| DownloadError::Failed(error.to_string()))?;
    for _ in 0..MAX_REDIRECTS {
        let request = head
            .head(url.clone())
            .header("accept-encoding", "identity")
            .timeout(FILE_TIMEOUT);
        let response = hub
            .authorized(request, &url)
            .send()
            .await
            .map_err(transport_error)?;
        let status = response.status();
        if status.is_client_error() || status.is_server_error() {
            return Err(status_error(status, url.as_str()));
        }
        let redirect = status.is_redirection();
        if redirect
            && let Some(target) =
                header(&response, LOCATION.as_str()).and_then(|location| url.join(&location).ok())
            && on_the_hub(&url, &target, hub)
        {
            url = target;
            continue;
        }
        return metadata_of(&response, &url, redirect);
    }
    Err(DownloadError::Failed(format!(
        "Exceeded {MAX_REDIRECTS} redirects while resolving '{url}'."
    )))
}

fn header(response: &Response, name: &str) -> Option<String> {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

fn metadata_of(response: &Response, url: &Url, redirect: bool) -> Result<Metadata, DownloadError> {
    // Python's `or`: an empty value counts as none.
    let given = |name: &str| header(response, name).filter(|value| !value.is_empty());
    let etag = given("x-linked-etag")
        .or_else(|| given("etag"))
        .map(|etag| {
            // `_normalize_etag`: `lstrip("W/")` takes any leading `W` and `/`.
            etag.trim_start_matches(['W', '/'])
                .trim_matches('"')
                .to_owned()
        })
        .ok_or_else(|| DownloadError::Failed(format!("Hugging Face sent no ETag for {url}.")))?;
    // It names the blob's file: nothing may be written outside `blobs/`.
    if !plain_name(&etag) {
        return Err(DownloadError::Failed(format!(
            "Hugging Face sent an ETag that cannot name a file for {url}."
        )));
    }
    let size = given("x-linked-size")
        .or_else(|| {
            (!redirect)
                .then(|| given(CONTENT_LENGTH.as_str()))
                .flatten()
        })
        .and_then(|size| size.trim().parse().ok());
    let location = header(response, LOCATION.as_str())
        .and_then(|location| url.join(&location).ok())
        .map_or_else(|| url.to_string(), |location| location.to_string());
    Ok(Metadata {
        etag,
        size,
        location,
    })
}

/// One file's bytes into its partial file: `http_get`.
struct Fetch<'a> {
    http: &'a reqwest::Client,
    url: &'a str,
    token: Option<&'a Secret>,
    name: &'a str,
    cancel: &'a CancellationToken,
}

impl Fetch<'_> {
    /// Appends to `out` from `position`, resuming after a dropped connection (5 times without a
    /// new byte, 1 s apart) and retrying a 408 or a 429; checks the size at the end.
    async fn write_to(
        &self,
        out: &mut File,
        mut position: u64,
        mut expected: Option<u64>,
        progress: &(dyn Fn(u64) + Sync),
    ) -> Result<(), DownloadError> {
        if expected == Some(position) {
            return Ok(());
        }
        let mut resumes = RESUMES;
        let mut status_retries = 0;
        loop {
            let mut request = self.http.get(self.url);
            if position > 0 {
                request = request.header(RANGE, format!("bytes={position}-"));
            }
            if let Some(token) = self.token {
                request = request.bearer_auth(token.expose());
            }
            // httpx's read timeout covered the wait for the answer too.
            let sent = cancellable(
                self.cancel,
                tokio::time::timeout(FILE_TIMEOUT, request.send()),
            )
            .await?;
            let answer = match sent {
                Err(_elapsed) => Err(self.unanswered()),
                Ok(Err(error)) => Err(transport_error(error)),
                Ok(Ok(response)) => {
                    let status = response.status();
                    if matches!(status.as_u16(), 408 | 429) && status_retries < STATUS_RETRIES {
                        let wait = (status == StatusCode::TOO_MANY_REQUESTS)
                            .then(|| rate_limit_reset(&response))
                            .flatten()
                            .or_else(|| retry_after(&response))
                            .unwrap_or_else(|| backoff(status_retries));
                        status_retries += 1;
                        cancellable(self.cancel, tokio::time::sleep(wait)).await?;
                        continue;
                    }
                    if !status.is_success() {
                        return Err(status_error(status, self.url));
                    }
                    if position > 0 && status == StatusCode::OK {
                        // The server ignored the range: start the partial over.
                        out.set_len(0)?;
                        out.seek(io::SeekFrom::Start(0))?;
                        position = 0;
                    }
                    if expected.is_none() {
                        expected = length_of(&response, position);
                    }
                    self.body(response, out, &mut position, &mut resumes, progress)
                        .await
                }
            };
            match answer {
                Ok(()) => break,
                Err(error @ (DownloadError::DiskFull | DownloadError::Cancelled)) => {
                    return Err(error);
                }
                Err(error) => {
                    if resumes == 0 {
                        return Err(error);
                    }
                    resumes -= 1;
                    // Each resume was a new `http_get`, with its own status retries.
                    status_retries = 0;
                    cancellable(self.cancel, tokio::time::sleep(Duration::from_secs(1))).await?;
                }
            }
        }
        if let Some(expected) = expected
            && expected != position
        {
            return Err(DownloadError::Failed(format!(
                "Consistency check failed: file should be of size {expected} but has size \
                 {position} ({}).",
                self.name
            )));
        }
        Ok(())
    }

    fn unanswered(&self) -> DownloadError {
        DownloadError::Failed(format!("{} did not answer in time.", self.url))
    }

    /// The answer's bytes into `out`; a new byte restores the resumes.
    async fn body(
        &self,
        response: Response,
        out: &mut File,
        position: &mut u64,
        resumes: &mut u32,
        progress: &(dyn Fn(u64) + Sync),
    ) -> Result<(), DownloadError> {
        let mut chunks = response.bytes_stream();
        loop {
            let next = cancellable(
                self.cancel,
                tokio::time::timeout(FILE_TIMEOUT, chunks.next()),
            )
            .await?;
            match next {
                Err(_elapsed) => return Err(self.unanswered()),
                Ok(None) => return Ok(()),
                Ok(Some(Err(error))) => return Err(transport_error(error)),
                Ok(Some(Ok(chunk))) if chunk.is_empty() => {}
                Ok(Some(Ok(chunk))) => {
                    out.write_all(&chunk)?;
                    *position += chunk.len() as u64;
                    *resumes = RESUMES;
                    progress(*position);
                }
            }
        }
    }
}

/// `Retry-After: N` (seconds, digits only) waits a second more.
fn retry_after(response: &Response) -> Option<Duration> {
    let value = header(response, RETRY_AFTER.as_str())?;
    let value = value.trim();
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let seconds: u64 = value.parse().ok()?;
    Some(Duration::from_secs(seconds.saturating_add(1)))
}

/// `"<resource>";r=<remaining>;t=<reset>`, anywhere in a `RateLimit` header.
static RATE_LIMIT: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r#""\w+"\s*;\s*r\s*=\s*(\d+)\s*;\s*t\s*=\s*(\d+)"#).expect("a valid pattern")
});

/// A 429's spent rate limit (`r=0`) waits its reset and a second more
/// (`parse_ratelimit_headers`).
fn rate_limit_reset(response: &Response) -> Option<Duration> {
    let value = header(response, "ratelimit").filter(|value| !value.is_empty())?;
    let found = RATE_LIMIT.captures(&value)?;
    let remaining: u64 = found[1].parse().ok()?;
    let reset: u64 = found[2].parse().ok()?;
    (remaining == 0).then(|| Duration::from_secs(reset.saturating_add(1)))
}

/// 1, 2, 4, 8, 8 s.
fn backoff(retry: u32) -> Duration {
    Duration::from_secs((1_u64 << retry.min(3)).min(8))
}

/// The whole file's length an answer gives: `Content-Range`'s total, else what is already
/// there and the `Content-Length`.
fn length_of(response: &Response, position: u64) -> Option<u64> {
    if let Some(range) = header(response, CONTENT_RANGE.as_str()) {
        return range.rsplit_once('/')?.1.trim().parse().ok();
    }
    let length: u64 = header(response, CONTENT_LENGTH.as_str())?
        .trim()
        .parse()
        .ok()?;
    Some(position + length)
}

/// `snapshots/<commit>/<name>` stays in its commit's folder: the commit is one plain name, and
/// the file's name plain names joined by `/`. `_get_pointer_path` refused a pointer outside
/// `snapshots/`; this refuses any `..`, `.`, empty or absolute part, which no Hub file name has.
fn inside_the_snapshot(commit: &str, name: &str) -> bool {
    plain_name(commit) && name.split('/').all(plain_name)
}

/// One plain file or folder name on this system: not empty, `.`, `..`, a root or a drive, and
/// no separator (`\` too on Windows).
fn plain_name(part: &str) -> bool {
    let mut components = Path::new(part).components();
    matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none()
}

/// An LFS file's `ETag`: its SHA-256, 64 hexadecimal digits (a git id has 40).
fn is_sha256(etag: &str) -> bool {
    etag.len() == 64 && etag.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Whether the file's SHA-256 is `expected`, read on a blocking thread that a cancel stops.
async fn matches_sha256(
    path: &Path,
    expected: &str,
    cancel: &CancellationToken,
) -> Result<bool, DownloadError> {
    let path = path.to_path_buf();
    let expected = expected.to_ascii_lowercase();
    let cancel = cancel.clone();
    tokio::task::spawn_blocking(move || -> io::Result<bool> {
        let mut file = File::open(path)?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0; 1 << 16];
        loop {
            if cancel.is_cancelled() {
                // Its caller has stopped waiting: the answer no longer matters.
                return Ok(false);
            }
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
        }
        let digest = hasher.finalize();
        let hex = digest.iter().fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        });
        Ok(hex == expected)
    })
    .await
    .map_err(|error| DownloadError::Failed(error.to_string()))?
    .map_err(DownloadError::from)
}

/// `snapshots/<commit>/<file>` linked to its blob, relatively (`../../blobs/<etag>`, one more
/// `../` per nested folder); where links fail, the blob is moved there.
fn link(blob: &Path, pointer: &Path, etag: &str, name: &str) -> Result<(), DownloadError> {
    if let Some(parent) = pointer.parent() {
        fs::create_dir_all(parent)?;
    }
    if fs::symlink_metadata(pointer).is_ok() {
        fs::remove_file(pointer)?;
    }
    let up = "../".repeat(2 + name.matches('/').count());
    let target = PathBuf::from(format!("{up}blobs/{etag}"));
    if symlink(&target, pointer).is_err() {
        fs::rename(blob, pointer)?;
    }
    Ok(())
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn symlink(target: &Path, link: &Path) -> io::Result<()> {
    let target = PathBuf::from(target.to_string_lossy().replace('/', "\\"));
    std::os::windows::fs::symlink_file(target, link)
}

#[cfg(not(any(unix, windows)))]
fn symlink(_target: &Path, _link: &Path) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}
