//! The HTTP client the api calls providers with: rustls with ring, trusting what the computer
//! trusts (the platform's verifier: `SSL_CERT_FILE`, `SSL_CERT_DIR` or the system bundle on Linux,
//! the OS store on Windows, where antivirus and corporate roots go), as Python's httpx2 did; the
//! system's proxy, as urllib's `getproxies` found it; `voice-tutor/<version>` as its user agent.
//! And the one retry the SDKs made before the first byte of an answer.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use rand::RngExt;
use reqwest::{RequestBuilder, Response};

use super::provider_errors::{connection_failed, timed_out};
use crate::domain::llm::ProviderError;

/// How long to wait for a connection, and then between two reads.
pub const TIMEOUT: Duration = Duration::from_secs(30);

/// The longest `retry-after` honoured, in seconds; past it the default wait applies.
const MAX_RETRY_AFTER_S: f64 = 60.0;

/// A client with [`TIMEOUT`]. `use_proxy = false` ignores the proxy variables: the local router
/// is on this computer, and its key must not leave it.
#[must_use]
pub fn client(use_proxy: bool) -> reqwest::Client {
    client_with(use_proxy, TIMEOUT)
}

/// [`client`] with another timeout (tests).
///
/// # Panics
/// Never: the TLS configuration is built from constants.
#[must_use]
pub fn client_with(use_proxy: bool, timeout: Duration) -> reqwest::Client {
    builder(use_proxy)
        .connect_timeout(timeout)
        .read_timeout(timeout)
        .build()
        .expect("a client from a valid TLS configuration")
}

/// A client with only a connect timeout: for answers that take as long as their own request's
/// total timeout says (transcriptions, model loads), past the 30 s other clients wait between
/// reads.
///
/// # Panics
/// Never: the TLS configuration is built from constants.
#[must_use]
pub fn long_answers(use_proxy: bool, connect: Duration) -> reqwest::Client {
    builder(use_proxy)
        .connect_timeout(connect)
        .build()
        .expect("a client from a valid TLS configuration")
}

/// [`long_answers`] that follows no redirect, as the Python api's httpx clients did not (the
/// local engines).
///
/// # Panics
/// Never: the TLS configuration is built from constants.
#[must_use]
pub fn long_answers_without_redirects(use_proxy: bool, connect: Duration) -> reqwest::Client {
    builder(use_proxy)
        .connect_timeout(connect)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("a client from a valid TLS configuration")
}

/// [`client_with`] that follows no redirect: the caller decides where an answer leads.
///
/// # Panics
/// Never: the TLS configuration is built from constants.
#[must_use]
pub fn without_redirects(use_proxy: bool, timeout: Duration) -> reqwest::Client {
    builder(use_proxy)
        .connect_timeout(timeout)
        .read_timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("a client from a valid TLS configuration")
}

/// What every client trusts, made once: the store is read (and an error in it told) once per
/// process.
static TLS: LazyLock<rustls::ClientConfig> = LazyLock::new(tls_config);

/// rustls with ring and the platform's verifier, `voice-tutor/<version>` as the user agent, no
/// `Referer`, and the system's proxy only with `use_proxy`: the proxy variables, or on Windows
/// when none is set the registry's Internet Settings, as httpx2 took urllib's `getproxies`.
/// Without it, none: the local engines are never reached through a proxy.
fn builder(use_proxy: bool) -> reqwest::ClientBuilder {
    let builder = reqwest::Client::builder()
        .tls_backend_preconfigured(TLS.clone())
        .user_agent(concat!("voice-tutor/", env!("CARGO_PKG_VERSION")))
        // httpx sent no `Referer` when it followed a redirect.
        .referer(false);
    if !use_proxy {
        return builder.no_proxy();
    }
    // reqwest reads the variables by itself, after the proxies given here.
    #[cfg(windows)]
    let builder = registry::proxies()
        .into_iter()
        .fold(builder, reqwest::ClientBuilder::proxy);
    builder
}

/// The registry's proxy, read as urllib's `getproxies_registry` read it, and only when no
/// `*_proxy` variable is set (its `getproxies`: the variables, else the registry).
#[cfg(windows)]
mod registry {
    const SETTINGS: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";

    /// This machine, never reached through the system's proxy: a provider on `localhost`
    /// (LM Studio, Ollama) must answer, whatever the proxy is.
    const LOOPBACK: &str = "localhost, 127.0.0.0/8, ::1";

    /// The proxies for http and https URLs, none when a proxy variable is set, the proxy is off
    /// or the registry cannot be read; this machine is always reached directly. The rest of
    /// `ProxyOverride` is not read: urllib's `getproxies` did not, so httpx2 never bypassed a
    /// host for it.
    pub(super) fn proxies() -> Vec<reqwest::Proxy> {
        let variable = std::env::vars_os().any(|(name, value)| {
            !value.is_empty()
                && name
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .ends_with("_proxy")
        });
        if variable {
            return Vec::new();
        }
        let Ok(settings) = windows_registry::CURRENT_USER.open(SETTINGS) else {
            return Vec::new();
        };
        if settings.get_u32("ProxyEnable").unwrap_or(0) == 0 {
            return Vec::new();
        }
        let Ok(server) = settings.get_string("ProxyServer") else {
            return Vec::new();
        };
        let (http, https) = addresses(&server);
        let made = [
            http.map(|address| (reqwest::Proxy::http(&address), address)),
            https.map(|address| (reqwest::Proxy::https(&address), address)),
        ];
        made.into_iter()
            .flatten()
            .filter_map(|(proxy, address)| {
                proxy
                    .inspect_err(|error| {
                        tracing::warn!("The system's proxy {address} is not usable: {error}");
                    })
                    .ok()
            })
            .map(|proxy| proxy.no_proxy(reqwest::NoProxy::from_string(LOOPBACK)))
            .collect()
    }

    /// `ProxyServer`'s addresses for http and https: one `host:port` for every protocol, or
    /// `http=…;https=…;ftp=…`; an address without a scheme is an HTTP proxy, Windows' default.
    /// A `socks=` entry serves either when it has none (as SOCKS4, which this client cannot
    /// speak: it is left out).
    fn addresses(server: &str) -> (Option<String>, Option<String>) {
        let mut http = None;
        let mut https = None;
        if !server.contains('=') && !server.contains(';') {
            let address = with_scheme(server.trim());
            return (Some(address.clone()), Some(address));
        }
        for entry in server.split(';') {
            let Some((protocol, address)) = entry.split_once('=') else {
                continue;
            };
            match protocol.trim() {
                "http" => http = Some(with_scheme(address.trim())),
                "https" => https = Some(with_scheme(address.trim())),
                _ => {}
            }
        }
        (http, https)
    }

    fn with_scheme(address: &str) -> String {
        if address.contains("://") {
            address.to_owned()
        } else {
            format!("http://{address}")
        }
    }
}

fn ring() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn versions() -> rustls::ConfigBuilder<rustls::ClientConfig, rustls::WantsVerifier> {
    rustls::ClientConfig::builder_with_provider(ring())
        .with_safe_default_protocol_versions()
        .expect("ring supports the default TLS versions")
}

/// Linux: the store the platform's verifier would read (rustls-native-certs: `SSL_CERT_FILE`,
/// `SSL_CERT_DIR`, else the system bundle), read once here so that every file or folder that
/// cannot be read is told, once, at WARN, with its reason; then rustls' webpki verifier over it,
/// which is what the platform's verifier is on Linux. A store that holds nothing trusts nothing:
/// every provider then fails to connect, as no client build ever panics.
#[cfg(all(unix, not(target_os = "android"), not(target_vendor = "apple")))]
fn tls_config() -> rustls::ClientConfig {
    let loaded = rustls_native_certs::load_native_certs();
    let mut roots = rustls::RootCertStore::empty();
    let (_, ignored) = roots.add_parsable_certificates(loaded.certs);
    let mut problems: Vec<String> = loaded.errors.iter().map(ToString::to_string).collect();
    if ignored > 0 {
        problems.push(format!("{ignored} certificate(s) could not be parsed"));
    }
    if !problems.is_empty() {
        let consequence = if roots.is_empty() {
            "; no provider can be reached over HTTPS"
        } else {
            ""
        };
        tracing::warn!(
            "The system's certificates could not all be loaded ({}){consequence}.",
            problems.join("; ")
        );
    } else if roots.is_empty() {
        tracing::warn!("The system holds no certificates; no provider can be reached over HTTPS.");
    }
    versions()
        .with_root_certificates(roots)
        .with_no_client_auth()
}

/// Windows and macOS: the platform's verifier, over the OS store (where antivirus and corporate
/// roots are installed). One that cannot be made is told once, at WARN, and trusts nothing.
#[cfg(any(windows, target_vendor = "apple"))]
fn tls_config() -> rustls::ClientConfig {
    match rustls_platform_verifier::Verifier::new(ring()) {
        Ok(verifier) => versions()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier)),
        Err(error) => {
            tracing::warn!(
                "The system's certificates could not be loaded ({error}); no provider can be \
                 reached over HTTPS."
            );
            versions().with_root_certificates(rustls::RootCertStore::empty())
        }
    }
    .with_no_client_auth()
}

/// Android: the platform's verifier, so the api trusts what the phone trusts (user-installed
/// roots included), once the phone app has set it up (`vt_os::android::init_trust`, before the api
/// starts: this config is built once, at the first request). Otherwise, or if it cannot be made,
/// the bundled Mozilla roots, told at WARN: the verifier panics at its first handshake when it was
/// never set up.
#[cfg(target_os = "android")]
fn tls_config() -> rustls::ClientConfig {
    if vt_os::android::trust_ready() {
        match rustls_platform_verifier::Verifier::new(ring()) {
            Ok(verifier) => {
                return versions()
                    .dangerous()
                    .with_custom_certificate_verifier(Arc::new(verifier))
                    .with_no_client_auth();
            }
            Err(error) => tracing::warn!(
                "The phone's certificate store could not be used ({error}); the bundled roots \
                 are trusted instead."
            ),
        }
    } else {
        tracing::warn!(
            "The phone's certificate store is not set up; the bundled roots are trusted instead."
        );
    }
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    versions()
        .with_root_certificates(roots)
        .with_no_client_auth()
}

/// The base URL as messages and paths use it: without its final slashes.
pub(crate) fn trimmed(base_url: &url::Url) -> String {
    base_url.as_str().trim_end_matches('/').to_owned()
}

/// [`trimmed`], taking the URL.
pub(crate) fn into_base(base_url: url::Url) -> String {
    without_final_slashes(String::from(base_url))
}

/// `text` without its final slashes.
pub(crate) fn without_final_slashes(mut text: String) -> String {
    let length = text.trim_end_matches('/').len();
    text.truncate(length);
    text
}

/// Sends the request `make` builds, once more on a connection error, a timeout, or an HTTP 408,
/// 409, 429 or 5xx (or whatever `x-should-retry` says), as the SDKs did with `max_retries=1`.
pub(crate) async fn send_with_retry(
    make: impl Fn() -> RequestBuilder,
) -> Result<Response, reqwest::Error> {
    match make().send().await {
        Ok(response) if should_retry(&response) => {
            tokio::time::sleep(retry_delay(&response)).await;
            make().send().await
        }
        Ok(response) => Ok(response),
        Err(error) if !error.is_builder() => {
            tokio::time::sleep(default_delay()).await;
            make().send().await
        }
        Err(error) => Err(error),
    }
}

/// The SDKs asked only about an answer `raise_for_status` refused: a success is never sent again,
/// whatever its `x-should-retry` says.
fn should_retry(response: &Response) -> bool {
    if response.status().is_success() {
        return false;
    }
    match response
        .headers()
        .get("x-should-retry")
        .and_then(|value| value.to_str().ok())
    {
        Some("true") => true,
        Some("false") => false,
        _ => {
            let status = response.status().as_u16();
            matches!(status, 408 | 409 | 429) || status >= 500
        }
    }
}

/// `retry-after-ms`, else `retry-after` (seconds), when between 0 and 60 s; else the default.
fn retry_delay(response: &Response) -> Duration {
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<f64>().ok())
    };
    let seconds = header("retry-after-ms")
        .map(|ms| ms / 1000.0)
        .or_else(|| header("retry-after"));
    match seconds {
        Some(seconds) if seconds > 0.0 && seconds <= MAX_RETRY_AFTER_S => {
            Duration::from_secs_f64(seconds)
        }
        _ => default_delay(),
    }
}

/// Half a second, less up to a quarter of it at random.
fn default_delay() -> Duration {
    let jitter: f64 = rand::rng().random();
    Duration::from_secs_f64(0.5 * (1.0 - 0.25 * jitter))
}

/// A request or a body that failed on its way: a timeout, or no connection.
pub(crate) fn transport_error(error: &reqwest::Error, base_url: &str) -> ProviderError {
    if error.is_timeout() {
        timed_out(base_url)
    } else {
        connection_failed(base_url)
    }
}

/// Why a provider did not answer with a 2xx.
pub(crate) enum Refusal {
    /// No answer: a timeout or no connection, already a `ProviderError`.
    Transport(ProviderError),
    /// An answer with this status and body text.
    Status(u16, String),
}

/// The answer to `request`, sent once (the speech clients never retried), if it is a 2xx.
pub(crate) async fn successful_once(
    request: RequestBuilder,
    base_url: &str,
) -> Result<Response, Refusal> {
    let response = request
        .send()
        .await
        .map_err(|error| Refusal::Transport(transport_error(&error, base_url)))?;
    refused_unless_success(response, base_url).await
}

/// The answer to the request `make` builds (retried once as the SDKs did), if it is a 2xx.
pub(crate) async fn successful(
    make: impl Fn() -> RequestBuilder,
    base_url: &str,
) -> Result<Response, Refusal> {
    let response = send_with_retry(make)
        .await
        .map_err(|error| Refusal::Transport(transport_error(&error, base_url)))?;
    refused_unless_success(response, base_url).await
}

async fn refused_unless_success(response: Response, base_url: &str) -> Result<Response, Refusal> {
    if response.status().is_success() {
        return Ok(response);
    }
    let status = response.status().as_u16();
    let text = response
        .text()
        .await
        .map_err(|error| Refusal::Transport(transport_error(&error, base_url)))?;
    Err(Refusal::Status(status, text))
}
