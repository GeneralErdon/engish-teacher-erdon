//! The HTTP client the api calls providers with: rustls with ring and the Mozilla roots (no C
//! but ring's, no OS certificate store), `voice-tutor/<version>` as its user agent. And the one
//! retry the SDKs made before the first byte of an answer.

use std::sync::Arc;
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
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("ring supports the default TLS versions")
    .with_root_certificates(roots)
    .with_no_client_auth();
    let mut builder = reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .user_agent(concat!("voice-tutor/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(timeout)
        .read_timeout(timeout)
        // httpx sent no `Referer` when it followed a redirect.
        .referer(false);
    if !use_proxy {
        builder = builder.no_proxy();
    }
    builder
        .build()
        .expect("a client from a valid TLS configuration")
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

/// The answer to the request `make` builds (retried once as the SDKs did), if it is a 2xx.
pub(crate) async fn successful(
    make: impl Fn() -> RequestBuilder,
    base_url: &str,
) -> Result<Response, Refusal> {
    let response = send_with_retry(make)
        .await
        .map_err(|error| Refusal::Transport(transport_error(&error, base_url)))?;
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
