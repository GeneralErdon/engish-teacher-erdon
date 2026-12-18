//! What the HTTP clients (`vt_api::adapters::http_client`) trust, and which proxy they take, as
//! Python's `default_ssl_context` and httpx did: the platform's verifier (on Linux the store
//! `SSL_CERT_FILE` and `SSL_CERT_DIR` name, else the system's bundle; on Windows the OS store),
//! and the system's proxy (the variables first, then on Windows the registry's Internet Settings).
//!
//! A server on `127.0.0.1` answers one Chat Completions model list (`GET /v1/models`), over TLS
//! with a certificate from a private CA, or in plain HTTP. Every case runs in a child process (this
//! test binary run again for one ignored `child_*` test), because the variables are process-wide
//! and the workspace forbids the `unsafe` that setting them would take.
//!
//! The registry cases are Windows', ignored: they point the user's proxy at a counting proxy for
//! a moment, and put the settings back when dropped. CI runs them on its Windows leg.
//!
//! The fixtures (`tests/fixtures/tls/`) are a throwaway CA, whose key was deleted once it had
//! signed, and a server certificate for `127.0.0.1` and `localhost`, both valid until 2126. They
//! were made once, from that folder, with OpenSSL 3.5 (bash):
//!
//! ```sh
//! openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
//!   -keyout ca-key.pem -out ca.pem -days 36500 -subj "/CN=voice-tutor test CA" \
//!   -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign"
//! openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
//!   -keyout server-key.pem -out server.csr -subj "/CN=localhost"
//! openssl x509 -req -in server.csr -CA ca.pem -CAkey ca-key.pem -days 36500 -out server.pem \
//!   -extfile <(printf '%s\n' 'subjectAltName=IP:127.0.0.1,DNS:localhost' \
//!     'basicConstraints=critical,CA:FALSE' 'keyUsage=critical,digitalSignature' \
//!     'extendedKeyUsage=serverAuth')
//! rm ca-key.pem server.csr
//! mkdir hashed && ln -s ../ca.pem hashed/ca.pem && openssl rehash hashed
//! ```
//!
//! `hashed/` is the CA as `/etc/ssl/certs` holds one: `dc2602d6.0 -> ca.pem -> ../ca.pem`.

use std::ffi::OsStr;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::future::join_all;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use vt_api::adapters::http_client::{
    client, client_with, long_answers, long_answers_without_redirects, without_redirects,
};
use vt_api::adapters::openai_chat::OpenAiChatModel;
use vt_api::adapters::provider_errors::connection_failed;
use vt_api::ports::llm::ChatModel as _;

/// The model the private CA's server lists.
const PRIVATE_MODEL: &str = "private-ca-model";
/// The model list's request, as the server reads it from a client that goes straight to it.
const MODEL_LIST: &str = "GET /v1/models HTTP/1.1";
/// Long enough for any answer of these servers.
const PATIENT: Duration = Duration::from_secs(10);
/// The key the model list is sent with: the providers' placeholder for none.
const NO_KEY: &str = "none";
/// Clients per `use_proxy` value: [`client`], [`client_with`], [`without_redirects`],
/// [`long_answers`] and [`long_answers_without_redirects`].
const BUILDERS: usize = 5;

// ---------------------------------------------------------------- the child process

/// Set in a child: its `child_*` test runs.
const CHILD: &str = "VT_HTTP_TRUST_CHILD";
/// The base URL the child lists the models of.
const BASE: &str = "VT_HTTP_TRUST_BASE";
/// The model the child must be given, or [`REFUSED`].
const EXPECTED: &str = "VT_HTTP_TRUST_EXPECTED";
/// The model list fails with `connection_failed`.
const REFUSED: &str = "connection_failed";
/// The `use_proxy` values the child builds every builder with, comma-separated. Its name must not
/// end in `_proxy`: that would make it a proxy variable ([`no_variable_of_the_child_is_a_proxy`]).
const USE_PROXIES: &str = "VT_HTTP_TRUST_USE_PROXIES";
/// The folder the child's `api.log` is written in ([`child_logs_the_store_once`]).
const LOG_DIR: &str = "VT_HTTP_TRUST_LOG_DIR";

/// The variables the tests set to tell a child what to do.
const CONTROL: [&str; 5] = [CHILD, BASE, EXPECTED, USE_PROXIES, LOG_DIR];

/// A proxy variable as the api reads one on Windows, like urllib's `getproxies`: any name that
/// ends in `_proxy`, in any letter case. One that is set (not empty) keeps the registry's proxy
/// from being read.
fn is_proxy_variable(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with("_proxy")
}

/// The tests' own variables are not proxy variables: one that were would keep every child from
/// reading the registry's proxy, and the registry's cases would test nothing (they failed on
/// Windows while `USE_PROXIES` was `VT_HTTP_TRUST_USE_PROXY`).
#[test]
fn no_variable_of_the_child_is_a_proxy() {
    let proxies: Vec<&str> = CONTROL
        .into_iter()
        .filter(|name| is_proxy_variable(name))
        .collect();
    assert_eq!(proxies, [] as [&str; 0]);
}

/// Variables of this process that would change what a child trusts or where it connects.
const INHERITED: [&str; 12] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "RUST_LOG",
    "RUST_MIN_STACK",
];

fn is_child() -> bool {
    std::env::var_os(CHILD).is_some()
}

fn var(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("a child is given {name}"))
}

/// Runs the ignored test `test` of this binary in a child process, with `variables` set and none
/// of [`INHERITED`] nor any other proxy variable of this process but these. It must run and pass.
fn in_child(test: &str, variables: &[(&str, &OsStr)]) {
    let mut command = Command::new(std::env::current_exe().expect("the test binary"));
    command.args([test, "--exact", "--ignored", "--test-threads=1"]);
    for name in INHERITED {
        command.env_remove(name);
    }
    for (name, _) in std::env::vars_os() {
        if is_proxy_variable(&name.to_string_lossy()) {
            command.env_remove(name);
        }
    }
    command.env(CHILD, "1").envs(variables.iter().copied());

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

/// Every builder, once per `use_proxy` value.
fn clients(use_proxy: &[bool]) -> Vec<(String, reqwest::Client)> {
    use_proxy
        .iter()
        .flat_map(|&proxy| {
            let built: [(&str, reqwest::Client); BUILDERS] = [
                ("client", client(proxy)),
                ("client_with", client_with(proxy, PATIENT)),
                ("without_redirects", without_redirects(proxy, PATIENT)),
                ("long_answers", long_answers(proxy, PATIENT)),
                (
                    "long_answers_without_redirects",
                    long_answers_without_redirects(proxy, PATIENT),
                ),
            ];
            built.map(|(name, http)| (format!("{name}({proxy})"), http))
        })
        .collect()
}

/// In a child: the model list at [`BASE`] through every builder of [`USE_PROXIES`]; each gives
/// [`EXPECTED`].
async fn list_through_every_client() {
    let base = var(BASE);
    let expected = match var(EXPECTED).as_str() {
        REFUSED => Err(connection_failed(&base)),
        model => Ok(vec![model.to_owned()]),
    };
    let use_proxy: Vec<bool> = var(USE_PROXIES)
        .split(',')
        .map(|value| value.parse().expect("true or false"))
        .collect();
    let answers = join_all(clients(&use_proxy).into_iter().map(|(name, http)| {
        let model = OpenAiChatModel::new(http, &base, NO_KEY, "m", false);
        async move { (name, model.list_models().await) }
    }))
    .await;
    for (name, answer) in answers {
        assert_eq!(answer, expected, "{name}");
    }
}

#[tokio::test]
#[ignore = "run by the trust and proxy cases, in a child process"]
async fn child_lists_the_models() {
    if !is_child() {
        return;
    }
    list_through_every_client().await;
}

#[tokio::test]
#[ignore = "run by an_unreadable_ssl_cert_file_is_logged_once, in a child process"]
async fn child_logs_the_store_once() {
    if !is_child() {
        return;
    }
    let folder = PathBuf::from(var(LOG_DIR));
    let _logs = vt_api::logs::init(Some(&folder), vt_api::config::LogLevel::Warning)
        .expect("the api's logging");
    // Every builder twice, and a model list through each: the store may be read when a client is
    // built or when it first connects, and its errors are told once either way.
    list_through_every_client().await;
    list_through_every_client().await;
}

// ---------------------------------------------------------------- the servers

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/tls")
        .join(name)
}

/// The fixtures' server certificate, with ring. The key is never printed, nor any error that could
/// quote it.
fn acceptor() -> TlsAcceptor {
    let certificates: Vec<CertificateDer<'static>> =
        CertificateDer::pem_file_iter(fixture("server.pem"))
            .expect("the server's certificate")
            .collect::<Result<_, _>>()
            .expect("the server's certificate");
    let Ok(key) = PrivateKeyDer::from_pem_file(fixture("server-key.pem")) else {
        panic!("the server's key in tests/fixtures/tls/server-key.pem does not load");
    };
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("ring supports the default TLS versions")
    .with_no_client_auth()
    .with_single_cert(certificates, key);
    let Ok(config) = config else {
        panic!("the fixtures' certificate and key do not make a server");
    };
    TlsAcceptor::from(Arc::new(config))
}

/// What a server saw.
#[derive(Default)]
struct Seen {
    /// Connections accepted, before any TLS handshake.
    connections: AtomicUsize,
    /// The first line of each request answered.
    requests: Mutex<Vec<String>>,
}

/// A server on `127.0.0.1` that answers every request with one model list: over TLS with the
/// fixtures' certificate, or in plain HTTP. As a proxy, it answers the requests sent to it in
/// absolute form the same way, and forwards nothing.
struct ModelList {
    address: SocketAddr,
    scheme: &'static str,
    seen: Arc<Seen>,
    /// Stops the server when dropped.
    _runtime: tokio::runtime::Runtime,
}

impl ModelList {
    fn tls(model: &str) -> Self {
        Self::start(Some(acceptor()), model)
    }

    #[cfg_attr(not(windows), allow(dead_code, reason = "the registry cases' servers"))]
    fn plain(model: &str) -> Self {
        Self::start(None, model)
    }

    fn start(tls: Option<TlsAcceptor>, model: &str) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("the server's runtime");
        let listener = runtime
            .block_on(TcpListener::bind("127.0.0.1:0"))
            .expect("a port on 127.0.0.1");
        let address = listener.local_addr().expect("the server's address");
        let scheme = if tls.is_some() { "https" } else { "http" };
        let body: Arc<str> = serde_json::json!({
            "object": "list",
            "data": [{"id": model, "object": "model", "owned_by": "test"}],
        })
        .to_string()
        .into();
        let seen = Arc::new(Seen::default());
        runtime.spawn(serve(listener, tls, body, Arc::clone(&seen)));
        Self {
            address,
            scheme,
            seen,
            _runtime: runtime,
        }
    }

    /// The Chat Completions base URL the model list is asked at.
    fn base_url(&self) -> String {
        format!("{}://{}/v1", self.scheme, self.address)
    }

    fn connections(&self) -> usize {
        self.seen.connections.load(Ordering::SeqCst)
    }

    fn requests(&self) -> Vec<String> {
        self.seen
            .requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

async fn serve(listener: TcpListener, tls: Option<TlsAcceptor>, body: Arc<str>, seen: Arc<Seen>) {
    while let Ok((stream, _)) = listener.accept().await {
        seen.connections.fetch_add(1, Ordering::SeqCst);
        let tls = tls.clone();
        let body = Arc::clone(&body);
        let seen = Arc::clone(&seen);
        tokio::spawn(async move {
            // A client that refuses the certificate ends the handshake: there is nothing to answer.
            let _ = match tls {
                Some(acceptor) => match acceptor.accept(stream).await {
                    Ok(stream) => answer(stream, &body, &seen).await,
                    Err(_) => Ok(()),
                },
                None => answer(stream, &body, &seen).await,
            };
        });
    }
}

/// Reads a request's head, records its first line, and answers `body`.
async fn answer<S>(mut stream: S, body: &str, seen: &Seen) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut head = Vec::new();
    let mut chunk = [0; 1024];
    while !head.windows(4).any(|end| end == b"\r\n\r\n") {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Ok(());
        }
        head.extend_from_slice(&chunk[..read]);
    }
    let first = String::from_utf8_lossy(&head)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned();
    seen.requests
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(first);
    let reply = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
         connection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(reply.as_bytes()).await?;
    stream.shutdown().await
}

// ---------------------------------------------------------------- the private CA

#[test]
fn a_private_ca_is_refused_without_ssl_cert_file() {
    let server = ModelList::tls(PRIVATE_MODEL);

    in_child(
        "child_lists_the_models",
        &[
            (BASE, OsStr::new(&server.base_url())),
            (EXPECTED, OsStr::new(REFUSED)),
            (USE_PROXIES, OsStr::new("true,false")),
        ],
    );

    assert!(
        server.connections() > 0,
        "no client reached the server: the refusal says nothing about its certificate"
    );
    assert_eq!(server.requests(), Vec::<String>::new());
}

#[cfg(target_os = "linux")]
#[test]
fn a_private_ca_in_ssl_cert_file_is_trusted() {
    let server = ModelList::tls(PRIVATE_MODEL);

    in_child(
        "child_lists_the_models",
        &[
            ("SSL_CERT_FILE", fixture("ca.pem").as_os_str()),
            (BASE, OsStr::new(&server.base_url())),
            (EXPECTED, OsStr::new(PRIVATE_MODEL)),
            (USE_PROXIES, OsStr::new("true,false")),
        ],
    );

    assert_eq!(server.requests(), vec![MODEL_LIST; 2 * BUILDERS]);
}

#[cfg(target_os = "linux")]
#[test]
fn a_private_ca_in_ssl_cert_dir_is_trusted() {
    let server = ModelList::tls(PRIVATE_MODEL);

    in_child(
        "child_lists_the_models",
        &[
            ("SSL_CERT_DIR", fixture("hashed").as_os_str()),
            (BASE, OsStr::new(&server.base_url())),
            (EXPECTED, OsStr::new(PRIVATE_MODEL)),
            (USE_PROXIES, OsStr::new("true,false")),
        ],
    );

    assert_eq!(server.requests(), vec![MODEL_LIST; 2 * BUILDERS]);
}

/// The ruling: on Windows the OS store is trusted, as truststore used it, and `SSL_CERT_FILE` is
/// not read.
#[cfg(windows)]
#[test]
fn a_private_ca_in_ssl_cert_file_is_refused_on_windows() {
    let server = ModelList::tls(PRIVATE_MODEL);

    in_child(
        "child_lists_the_models",
        &[
            ("SSL_CERT_FILE", fixture("ca.pem").as_os_str()),
            (BASE, OsStr::new(&server.base_url())),
            (EXPECTED, OsStr::new(REFUSED)),
            (USE_PROXIES, OsStr::new("true,false")),
        ],
    );

    assert!(server.connections() > 0, "no client reached the server");
    assert_eq!(server.requests(), Vec::<String>::new());
}

/// What the OS says when `path` is opened: the reason an unreadable file is not read, without
/// Rust's ` (os error N)`.
#[cfg(target_os = "linux")]
fn reason_unreadable(path: &Path) -> String {
    let error = std::fs::File::open(path).expect_err("the file is unreadable");
    let text = error.to_string();
    text.split(" (os error ").next().unwrap_or(&text).to_owned()
}

#[cfg(target_os = "linux")]
#[test]
fn an_unreadable_ssl_cert_file_is_logged_once() {
    let server = ModelList::tls(PRIVATE_MODEL);
    let folder = tempfile::tempdir().expect("a temporary folder");
    let missing = folder.path().join("no-such-bundle.pem");
    let reason = reason_unreadable(&missing);

    in_child(
        "child_logs_the_store_once",
        &[
            ("SSL_CERT_FILE", missing.as_os_str()),
            (LOG_DIR, folder.path().as_os_str()),
            (BASE, OsStr::new(&server.base_url())),
            // An empty store trusts nothing; building a client still never panics.
            (EXPECTED, OsStr::new(REFUSED)),
            (USE_PROXIES, OsStr::new("true,false")),
        ],
    );

    assert_told_once(folder.path(), &missing, &reason);
    assert_eq!(server.requests(), Vec::<String>::new());
}

/// `<folder>/api.log` mentions `unreadable` (or `reason`) on one line only: a WARNING that says
/// `reason`.
#[cfg(target_os = "linux")]
fn assert_told_once(folder: &Path, unreadable: &Path, reason: &str) {
    let log = std::fs::read_to_string(folder.join("api.log")).unwrap_or_default();
    let unreadable = unreadable.to_string_lossy();
    let told: Vec<&str> = log
        .lines()
        .filter(|line| line.contains(unreadable.as_ref()) || line.contains(reason))
        .collect();
    assert_eq!(
        told.len(),
        1,
        "{unreadable} told once, at WARNING; api.log:\n{log}"
    );
    // `2026-12-16 10:00:00,123 WARNING target: message`
    assert_eq!(
        told[0].split_whitespace().nth(2),
        Some("WARNING"),
        "{}",
        told[0]
    );
    assert!(
        told[0].contains(reason),
        "the warning says why ({reason}): {}",
        told[0]
    );
}

/// The store still loads (from the folder), so the verifier is made: the file it could not read is
/// told all the same. Else a private CA in a bundle that is not there fails with nothing to say
/// why.
#[cfg(target_os = "linux")]
#[test]
fn an_unreadable_ssl_cert_file_beside_a_readable_ssl_cert_dir_is_logged_once() {
    let server = ModelList::tls(PRIVATE_MODEL);
    let folder = tempfile::tempdir().expect("a temporary folder");
    let missing = folder.path().join("no-such-bundle.pem");
    let reason = reason_unreadable(&missing);

    in_child(
        "child_logs_the_store_once",
        &[
            ("SSL_CERT_FILE", missing.as_os_str()),
            ("SSL_CERT_DIR", fixture("hashed").as_os_str()),
            (LOG_DIR, folder.path().as_os_str()),
            (BASE, OsStr::new(&server.base_url())),
            (EXPECTED, OsStr::new(PRIVATE_MODEL)),
            (USE_PROXIES, OsStr::new("true,false")),
        ],
    );

    assert_told_once(folder.path(), &missing, &reason);
}

/// The brief's "a folder that cannot be read", while `SSL_CERT_FILE` loads.
#[cfg(target_os = "linux")]
#[test]
fn an_unreadable_ssl_cert_dir_beside_a_readable_ssl_cert_file_is_logged_once() {
    let server = ModelList::tls(PRIVATE_MODEL);
    let folder = tempfile::tempdir().expect("a temporary folder");
    let missing = folder.path().join("no-such-folder");
    let reason = reason_unreadable(&missing);

    in_child(
        "child_logs_the_store_once",
        &[
            ("SSL_CERT_FILE", fixture("ca.pem").as_os_str()),
            ("SSL_CERT_DIR", missing.as_os_str()),
            (LOG_DIR, folder.path().as_os_str()),
            (BASE, OsStr::new(&server.base_url())),
            (EXPECTED, OsStr::new(PRIVATE_MODEL)),
            (USE_PROXIES, OsStr::new("true,false")),
        ],
    );

    assert_told_once(folder.path(), &missing, &reason);
}

// ---------------------------------------------------------------- the registry's proxy

/// The user's Internet Settings, pointed at a proxy by `reg add` and put back when dropped.
#[cfg(windows)]
mod registry {
    use std::net::SocketAddr;
    use std::process::Command;
    use std::sync::{Mutex, MutexGuard, PoisonError};

    const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings";
    /// The values a test changes. `ProxyOverride` is emptied, so that no exception the user keeps
    /// (`<local>`, `127.0.0.1`) lets a request past the proxy.
    const VALUES: [&str; 3] = ["ProxyEnable", "ProxyServer", "ProxyOverride"];

    /// One test at a time changes the settings.
    static SETTINGS: Mutex<()> = Mutex::new(());

    /// A value as it was before the test: its type and data, or none.
    struct Saved {
        name: &'static str,
        value: Option<(String, String)>,
    }

    /// The registry's proxy, `ProxyEnable` = 1 and `ProxyServer` = the proxy's `host:port`, until
    /// dropped.
    pub struct RegistryProxy {
        saved: Vec<Saved>,
        _one_at_a_time: MutexGuard<'static, ()>,
    }

    impl RegistryProxy {
        pub fn set(proxy: SocketAddr) -> Self {
            Self::set_server(&proxy.to_string())
        }

        /// `ProxyServer` = `server` as written: `host:port`, or one proxy per protocol
        /// (`http=host:port;https=host:port`), as the Internet Options dialog writes it when "Use
        /// the same proxy server for all protocols" is unticked.
        pub fn set_server(server: &str) -> Self {
            let lock = SETTINGS.lock().unwrap_or_else(PoisonError::into_inner);
            let saved = VALUES
                .into_iter()
                .map(|name| Saved {
                    name,
                    value: query(name),
                })
                .collect();
            // Made before the first change, so that a change that fails is put back too.
            let settings = Self {
                saved,
                _one_at_a_time: lock,
            };
            assert!(add("ProxyEnable", "REG_DWORD", "1"), "ProxyEnable is set");
            assert!(add("ProxyServer", "REG_SZ", server), "ProxyServer is set");
            assert!(add("ProxyOverride", "REG_SZ", ""), "ProxyOverride is set");
            settings
        }
    }

    impl Drop for RegistryProxy {
        fn drop(&mut self) {
            let unrestored: Vec<&str> = self
                .saved
                .iter()
                .filter(|saved| !match &saved.value {
                    Some((kind, data)) => add(saved.name, kind, data),
                    None => delete(saved.name),
                })
                .map(|saved| saved.name)
                .collect();
            if unrestored.is_empty() {
                return;
            }
            let message = format!("{KEY}: {unrestored:?} not put back as they were");
            // A second panic while a failed test unwinds would abort the run: tell it instead.
            if std::thread::panicking() {
                eprintln!("{message}");
            } else {
                panic!("{message}");
            }
        }
    }

    /// `name`'s type and data, as `reg query` shows them (`    ProxyEnable    REG_DWORD    0x0`);
    /// `None` when there is no such value.
    fn query(name: &str) -> Option<(String, String)> {
        let output = Command::new("reg")
            .args(["query", KEY, "/v", name])
            .output()
            .expect("reg runs");
        if !output.status.success() {
            return None;
        }
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .find_map(|line| {
                let mut columns = line.trim().splitn(3, "    ");
                if columns.next()? != name {
                    return None;
                }
                let kind = columns.next()?.trim().to_owned();
                let data = columns.next().unwrap_or_default().trim().to_owned();
                Some((kind, data))
            })
    }

    fn add(name: &str, kind: &str, data: &str) -> bool {
        Command::new("reg")
            .args(["add", KEY, "/v", name, "/t", kind, "/d", data, "/f"])
            .output()
            .is_ok_and(|output| output.status.success())
    }

    fn delete(name: &str) -> bool {
        Command::new("reg")
            .args(["delete", KEY, "/v", name, "/f"])
            .output()
            .is_ok_and(|output| output.status.success())
    }
}

/// The model the server the clients are sent to lists, when they come straight.
#[cfg(windows)]
const DIRECT_MODEL: &str = "direct-model";
/// The model the registry's proxy lists.
#[cfg(windows)]
const REGISTRY_MODEL: &str = "registry-proxy-model";
/// The model the variable's proxy lists.
#[cfg(windows)]
const VARIABLE_MODEL: &str = "variable-proxy-model";
/// The model the registry's `https=` proxy lists.
#[cfg(windows)]
const REGISTRY_HTTPS_MODEL: &str = "registry-https-proxy-model";

/// A provider that is not on this machine. Its name is never looked up: a client sends its
/// requests to the proxy, in absolute form, and the proxy answers them itself. The registry's
/// proxy is not taken for a provider on the loopback
/// ([`a_loopback_provider_bypasses_the_registry_proxy`]).
#[cfg(windows)]
const REMOTE_BASE: &str = "http://provider.example/v1";

/// The model list's request as a proxy reads it: in absolute form, for the provider at `base`.
#[cfg(windows)]
fn proxied_model_list(base: &str) -> String {
    format!("GET {base}/models HTTP/1.1")
}

#[cfg(windows)]
#[test]
#[ignore = "changes the user's proxy settings"]
fn the_registry_proxy_is_used_when_no_variable_is_set() {
    let proxy = ModelList::plain(REGISTRY_MODEL);
    let _settings = registry::RegistryProxy::set(proxy.address);

    in_child(
        "child_lists_the_models",
        &[
            (BASE, OsStr::new(REMOTE_BASE)),
            (EXPECTED, OsStr::new(REGISTRY_MODEL)),
            (USE_PROXIES, OsStr::new("true")),
        ],
    );

    assert_eq!(
        proxy.requests(),
        vec![proxied_model_list(REMOTE_BASE); BUILDERS]
    );
}

#[cfg(windows)]
#[test]
#[ignore = "changes the user's proxy settings"]
fn a_proxy_variable_wins_over_the_registry() {
    let direct = ModelList::plain(DIRECT_MODEL);
    let registry_proxy = ModelList::plain(REGISTRY_MODEL);
    let variable_proxy = ModelList::plain(VARIABLE_MODEL);
    let _settings = registry::RegistryProxy::set(registry_proxy.address);
    let variable = format!("http://{}", variable_proxy.address);

    in_child(
        "child_lists_the_models",
        &[
            ("HTTP_PROXY", OsStr::new(&variable)),
            (BASE, OsStr::new(&direct.base_url())),
            (EXPECTED, OsStr::new(VARIABLE_MODEL)),
            (USE_PROXIES, OsStr::new("true")),
        ],
    );

    assert_eq!(
        variable_proxy.requests(),
        vec![proxied_model_list(&direct.base_url()); BUILDERS]
    );
    assert_eq!(registry_proxy.requests(), Vec::<String>::new());
    assert_eq!(direct.requests(), Vec::<String>::new());
}

/// `ALL_PROXY` is a proxy variable too: urllib's `getproxies` read the registry only when no
/// `*_proxy` variable was set, and httpx2 sent every scheme through `ALL_PROXY`.
#[cfg(windows)]
#[test]
#[ignore = "changes the user's proxy settings"]
fn all_proxy_wins_over_the_registry() {
    let direct = ModelList::plain(DIRECT_MODEL);
    let registry_proxy = ModelList::plain(REGISTRY_MODEL);
    let variable_proxy = ModelList::plain(VARIABLE_MODEL);
    let _settings = registry::RegistryProxy::set(registry_proxy.address);
    let variable = format!("http://{}", variable_proxy.address);

    in_child(
        "child_lists_the_models",
        &[
            ("ALL_PROXY", OsStr::new(&variable)),
            (BASE, OsStr::new(&direct.base_url())),
            (EXPECTED, OsStr::new(VARIABLE_MODEL)),
            (USE_PROXIES, OsStr::new("true")),
        ],
    );

    assert_eq!(
        variable_proxy.requests(),
        vec![proxied_model_list(&direct.base_url()); BUILDERS]
    );
    assert_eq!(registry_proxy.requests(), Vec::<String>::new());
    assert_eq!(direct.requests(), Vec::<String>::new());
}

/// `ProxyServer` with one proxy per protocol, as urllib's `getproxies_registry` read it: the
/// `http=` one for `http://`.
#[cfg(windows)]
#[test]
#[ignore = "changes the user's proxy settings"]
fn the_registry_proxy_per_protocol_is_used() {
    let for_http = ModelList::plain(REGISTRY_MODEL);
    let for_https = ModelList::plain(REGISTRY_HTTPS_MODEL);
    let _settings = registry::RegistryProxy::set_server(&format!(
        "http={};https={}",
        for_http.address, for_https.address
    ));

    in_child(
        "child_lists_the_models",
        &[
            (BASE, OsStr::new(REMOTE_BASE)),
            (EXPECTED, OsStr::new(REGISTRY_MODEL)),
            (USE_PROXIES, OsStr::new("true")),
        ],
    );

    assert_eq!(
        for_http.requests(),
        vec![proxied_model_list(REMOTE_BASE); BUILDERS]
    );
    assert_eq!(for_https.requests(), Vec::<String>::new());
}

#[cfg(windows)]
#[test]
#[ignore = "changes the user's proxy settings"]
fn a_client_without_proxy_ignores_the_registry() {
    let direct = ModelList::plain(DIRECT_MODEL);
    let proxy = ModelList::plain(REGISTRY_MODEL);
    let _settings = registry::RegistryProxy::set(proxy.address);

    in_child(
        "child_lists_the_models",
        &[
            (BASE, OsStr::new(&direct.base_url())),
            (EXPECTED, OsStr::new(DIRECT_MODEL)),
            (USE_PROXIES, OsStr::new("false")),
        ],
    );

    assert_eq!(direct.requests(), vec![MODEL_LIST; BUILDERS]);
    assert_eq!(proxy.requests(), Vec::<String>::new());
}

/// A provider on this machine (LM Studio at `http://localhost:1234/v1`, Ollama) is reached
/// directly, never through the registry's proxy, which cannot reach this machine's loopback: by
/// `127.0.0.1` and by `localhost`. Windows' own clients do the same (`WinINet` never sends the
/// loopback through the proxy), whatever `ProxyOverride` holds; it is emptied here.
#[cfg(windows)]
#[test]
#[ignore = "changes the user's proxy settings"]
fn a_loopback_provider_bypasses_the_registry_proxy() {
    let direct = ModelList::plain(DIRECT_MODEL);
    let proxy = ModelList::plain(REGISTRY_MODEL);
    let _settings = registry::RegistryProxy::set(proxy.address);
    let by_name = format!("http://localhost:{}/v1", direct.address.port());

    for base in [direct.base_url(), by_name] {
        in_child(
            "child_lists_the_models",
            &[
                (BASE, OsStr::new(&base)),
                (EXPECTED, OsStr::new(DIRECT_MODEL)),
                (USE_PROXIES, OsStr::new("true")),
            ],
        );
    }

    assert_eq!(proxy.requests(), Vec::<String>::new());
    assert_eq!(direct.requests(), vec![MODEL_LIST; 2 * BUILDERS]);
}
