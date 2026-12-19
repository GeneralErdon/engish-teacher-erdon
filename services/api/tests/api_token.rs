//! The api's per-launch token (Android milestone 1, Task 2; Review Focus 3): when the api runs
//! inside the phone app, another app on the phone can reach its loopback port, so every request
//! must carry the token the app made for this launch.
//!
//! With `Settings.api_token` set:
//! - HTTP needs `Authorization: Bearer <token>` (the scheme in any case); the token in the query
//!   string does not count, and nor do another scheme or a wrong token;
//! - the WebSocket (`/ws/session`) needs `token=<token>` in its query string, checked before the
//!   handshake;
//! - a CORS preflight needs no token, and allows the `Authorization` header;
//! - a refusal is `401`, `{"detail":"Not authenticated"}`, `WWW-Authenticate: Bearer`;
//! - `api.log` never holds the token: a `token` query value is written `token=<redacted>`.
//!
//! Without it nothing changes. The audit's additions pin the edges: the token from the
//! environment, a 401 the UI can read, every method guarded, near misses, the socket's query only,
//! and the log redacting the token however its parameter is spelled. Every api here is `server::start`'s, in this process, over real
//! sockets, with its logging in the test's folder.

mod process_support;
mod ws_support;

use std::collections::BTreeMap;
use std::fs;
use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use process_support::{Reply, request, settings_in};
use serde_json::json;
use tempfile::TempDir;
use vt_api::config::{LogLevel, Settings};
use vt_api::logs;
use vt_api::secret::Secret;
use vt_api::server;

/// This launch's token: obviously fake.
const TOKEN: &str = "fake-token-0123";

/// The phone app's web view, as the embedded api allows it.
const APP_ORIGIN: &str = "http://tauri.localhost";

/// The preflight's allowed headers today (`http/cors.rs`'s `ALLOW_HEADERS`).
const TODAYS_ALLOWED_HEADERS: &str = "Accept, Accept-Language, Content-Language, Content-Type";

/// The api as the phone app starts it, as far as these tests care: in `dir`, the app's origins,
/// no token yet.
fn app_settings(dir: &Path) -> Settings {
    Settings {
        cors_origins: vec![APP_ORIGIN.to_owned(), "https://tauri.localhost".to_owned()],
        ..settings_in(dir)
    }
}

/// [`app_settings`] guarded by [`TOKEN`].
fn guarded(dir: &Path) -> Settings {
    Settings {
        api_token: Some(Secret::new(TOKEN.to_owned())),
        ..app_settings(dir)
    }
}

/// A runtime whose every thread (workers and blocking ones) logs to `dispatch`.
fn runtime_logging_to(dispatch: &tracing::Dispatch) -> tokio::runtime::Runtime {
    let on_start = dispatch.clone();
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(move || {
            // For the thread's whole life: a guard dropped would restore the previous default.
            std::mem::forget(tracing::dispatcher::set_default(&on_start));
        })
        .build()
        .expect("a runtime")
}

/// Serves `settings` in-process with the logging of `folder/logs` at INFO on every thread, runs
/// `client` against it, shuts it down, and gives back what `client` returned and `api.log`.
fn serve<T, F, Fut>(folder: &Path, settings: Settings, client: F) -> (T, String)
where
    F: FnOnce(SocketAddr) -> Fut,
    Fut: Future<Output = T>,
{
    let log_dir = folder.join("logs");
    let output = {
        let (dispatch, _guard) = logs::build(Some(&log_dir), LogLevel::Info).expect("the logging");
        let runtime = runtime_logging_to(&dispatch);
        tracing::dispatcher::with_default(&dispatch, || {
            runtime.block_on(async move {
                let api = server::start(settings)
                    .await
                    .unwrap_or_else(|error| panic!("the api does not start: {error}"));
                let output = client(api.local_addr()).await;
                api.shutdown().await.expect("a clean shutdown");
                output
            })
        })
    }; // the runtime ends first (every thread done logging), then the guard flushes the file
    let log = fs::read_to_string(log_dir.join("api.log")).unwrap_or_default();
    (output, log)
}

/// `method path` with `headers`, on a connection of its own (off the runtime's threads); panics
/// when there is no answer.
async fn call(address: SocketAddr, method: &str, path: &str, headers: &[(&str, &str)]) -> Reply {
    send(address, method, path, headers, None).await
}

/// [`call`] with a body (its `Content-Length` added).
async fn send(
    address: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<Vec<u8>>,
) -> Reply {
    let method = method.to_owned();
    let path = path.to_owned();
    let headers: Vec<(String, String)> = headers
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    tokio::task::spawn_blocking(move || {
        let headers: Vec<(&str, &str)> = headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        request(
            address,
            &method,
            &path,
            &headers,
            body.as_deref(),
            Duration::from_secs(30),
        )
        .unwrap_or_else(|error| panic!("{method} {path}: no answer: {error}"))
    })
    .await
    .expect("the client's thread")
}

/// `GET path` with `headers`.
async fn get(address: SocketAddr, path: &str, headers: &[(&str, &str)]) -> Reply {
    call(address, "GET", path, headers).await
}

/// The `Authorization` header carrying [`TOKEN`].
fn bearer() -> String {
    format!("Bearer {TOKEN}")
}

/// The refusal: `401`, the body and the challenge.
fn assert_refused(reply: &Reply, what: &str) {
    assert_eq!(reply.status, 401, "{what}: {}", reply.text());
    assert_eq!(
        reply.json(),
        json!({"detail": "Not authenticated"}),
        "{what}"
    );
    assert_eq!(
        reply.header("www-authenticate").as_deref(),
        Some("Bearer"),
        "{what}"
    );
}

/// The names in a preflight's `access-control-allow-headers`.
fn allowed_headers(reply: &Reply) -> Vec<String> {
    reply
        .header("access-control-allow-headers")
        .unwrap_or_default()
        .split(',')
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .collect()
}

/// A preflight from the app for `GET /v1/learner` asking for `requested` headers.
async fn preflight(address: SocketAddr, requested: &str) -> Reply {
    call(
        address,
        "OPTIONS",
        "/v1/learner",
        &[
            ("Origin", APP_ORIGIN),
            ("Access-Control-Request-Method", "GET"),
            ("Access-Control-Request-Headers", requested),
        ],
    )
    .await
}

fn session_url(address: SocketAddr, query: &str) -> String {
    format!("ws://{address}/ws/session{query}")
}

#[test]
fn requests_without_the_token_get_401() {
    let folder = TempDir::new().expect("a temporary folder");

    let ((health, learner), _) = serve(
        folder.path(),
        guarded(folder.path()),
        |address| async move {
            (
                get(address, "/healthz", &[]).await,
                get(address, "/v1/learner", &[]).await,
            )
        },
    );

    assert_refused(&health, "GET /healthz without the token");
    assert_refused(&learner, "GET /v1/learner without the token");
}

#[test]
fn a_wrong_or_misplaced_token_gets_401() {
    let folder = TempDir::new().expect("a temporary folder");

    let (replies, _) = serve(
        folder.path(),
        guarded(folder.path()),
        |address| async move {
            let lowercase = format!("bearer {TOKEN}");
            vec![
                (
                    "a wrong token",
                    get(address, "/healthz", &[("Authorization", "Bearer wrong")]).await,
                ),
                (
                    "the lowercase scheme",
                    get(address, "/healthz", &[("Authorization", &lowercase)]).await,
                ),
                (
                    "the token in the query string",
                    get(address, &format!("/healthz?token={TOKEN}"), &[]).await,
                ),
                (
                    "another scheme",
                    get(
                        address,
                        "/healthz",
                        &[("Authorization", "Basic dXNlcjpmYWtlLXRva2VuLTAxMjM=")],
                    )
                    .await,
                ),
                (
                    "the token without a scheme",
                    get(address, "/healthz", &[("Authorization", TOKEN)]).await,
                ),
            ]
        },
    );

    for (what, reply) in &replies {
        if *what == "the lowercase scheme" {
            // The scheme is case-insensitive (RFC 9110, 11.1).
            assert_eq!(reply.status, 200, "{what}: {}", reply.text());
        } else {
            assert_refused(reply, what);
        }
    }
}

#[test]
fn the_token_opens_every_route() {
    let folder = TempDir::new().expect("a temporary folder");

    let ((health, learner), _) = serve(
        folder.path(),
        guarded(folder.path()),
        |address| async move {
            let bearer = bearer();
            let header = [("Authorization", bearer.as_str())];
            (
                get(address, "/healthz", &header).await,
                get(address, "/v1/learner", &header).await,
            )
        },
    );

    assert_eq!(health.status, 200, "/healthz: {}", health.text());
    assert_eq!(learner.status, 200, "/v1/learner: {}", learner.text());
    assert!(
        learner.json().is_object(),
        "the learner's profile: {}",
        learner.text()
    );
}

#[test]
fn a_preflight_needs_no_token_and_allows_authorization() {
    let folder = TempDir::new().expect("a temporary folder");

    let (reply, _) = serve(
        folder.path(),
        guarded(folder.path()),
        |address| async move { preflight(address, "authorization, content-type").await },
    );

    assert_eq!(reply.status, 200, "the preflight: {}", reply.text());
    assert_eq!(
        reply.header("access-control-allow-origin").as_deref(),
        Some(APP_ORIGIN)
    );
    let allowed = allowed_headers(&reply);
    assert!(
        allowed
            .iter()
            .any(|name| name.eq_ignore_ascii_case("authorization")),
        "Authorization is allowed: {allowed:?}"
    );
    assert!(
        allowed
            .iter()
            .any(|name| name.eq_ignore_ascii_case("content-type")),
        "Content-Type is still allowed: {allowed:?}"
    );
}

#[test]
fn a_websocket_needs_the_token_in_its_query() {
    let folder = TempDir::new().expect("a temporary folder");

    let ((without, wrong, with), _) = serve(
        folder.path(),
        guarded(folder.path()),
        |address| async move {
            let without = ws_support::connect(&session_url(address, ""), &[]).await;
            let wrong = ws_support::connect(&session_url(address, "?token=wrong"), &[]).await;
            let with =
                ws_support::connect(&session_url(address, &format!("?token={TOKEN}")), &[]).await;
            let upgraded = match with {
                Ok(socket) => {
                    socket.leave().await;
                    Ok(())
                }
                Err(refused) => Err(refused),
            };
            (without, wrong, upgraded)
        },
    );

    for (what, answer) in [("without a token", without), ("a wrong token", wrong)] {
        let Err(refused) = answer else {
            panic!("{what}: the upgrade was accepted");
        };
        // An HTTP answer, not a handshake closed afterwards.
        assert_eq!(
            refused.status,
            401,
            "{what}: {}",
            String::from_utf8_lossy(&refused.body)
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&refused.body).ok(),
            Some(json!({"detail": "Not authenticated"})),
            "{what}: {}",
            String::from_utf8_lossy(&refused.body)
        );
        assert_eq!(
            refused
                .headers
                .get("www-authenticate")
                .and_then(|value| value.to_str().ok()),
            Some("Bearer"),
            "{what}"
        );
    }
    if let Err(refused) = with {
        panic!(
            "the token in the query: refused with {}: {}",
            refused.status,
            String::from_utf8_lossy(&refused.body)
        );
    }
}

#[test]
fn without_a_token_setting_nothing_changes() {
    let folder = TempDir::new().expect("a temporary folder");
    let settings = app_settings(folder.path());
    assert!(settings.api_token.is_none(), "no token by default");

    let ((health, learner, options, socket), _) =
        serve(folder.path(), settings, |address| async move {
            let socket = match ws_support::connect(&session_url(address, ""), &[]).await {
                Ok(socket) => {
                    socket.leave().await;
                    None
                }
                Err(refused) => Some(refused.status),
            };
            (
                get(address, "/healthz", &[]).await,
                get(address, "/v1/learner", &[]).await,
                preflight(address, "content-type").await,
                socket,
            )
        });

    assert_eq!(health.status, 200, "/healthz: {}", health.text());
    assert_eq!(learner.status, 200, "/v1/learner: {}", learner.text());
    assert_eq!(socket, None, "the socket opens without a token");
    assert_eq!(options.status, 200, "the preflight: {}", options.text());
    assert_eq!(
        options.header("access-control-allow-headers").as_deref(),
        Some(TODAYS_ALLOWED_HEADERS)
    );
    assert!(
        !allowed_headers(&options)
            .iter()
            .any(|name| name.eq_ignore_ascii_case("authorization")),
        "Authorization is not allowed without a token"
    );
}

#[test]
fn the_token_is_never_logged() {
    let folder = TempDir::new().expect("a temporary folder");

    let (statuses, log) = serve(
        folder.path(),
        guarded(folder.path()),
        |address| async move {
            let bearer = bearer();
            let refused = get(address, "/healthz", &[]).await.status;
            let accepted = get(address, "/healthz", &[("Authorization", bearer.as_str())])
                .await
                .status;
            let in_query = get(address, &format!("/healthz?token={TOKEN}"), &[])
                .await
                .status;
            let beside = get(
                address,
                &format!("/healthz?probe=1&token={TOKEN}"),
                &[("Authorization", bearer.as_str())],
            )
            .await
            .status;
            let socket =
                ws_support::open(&session_url(address, &format!("?token={TOKEN}")), &[]).await;
            socket.leave().await;
            (refused, accepted, in_query, beside)
        },
    );

    let (refused, accepted, in_query, _) = statuses;
    assert_eq!((refused, accepted, in_query), (401, 200, 401));
    assert!(
        log.contains("vt_api::access"),
        "the access lines are in api.log:\n{log}"
    );
    assert!(!log.contains(TOKEN), "api.log holds the token:\n{log}");
    assert!(
        log.contains("/healthz?token=<redacted>"),
        "the HTTP query's token is redacted:\n{log}"
    );
    assert!(
        log.contains("/healthz?probe=1&token=<redacted>"),
        "only the token's value is redacted:\n{log}"
    );
    assert!(
        log.contains("WebSocket /ws/session?token=<redacted>"),
        "the socket's token is redacted:\n{log}"
    );
}

// ---------------------------------------------------------------- the audit's additions

fn environment(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

/// The answer of a refused upgrade, or a panic when it was accepted.
fn refused_upgrade(
    answer: Result<ws_support::Socket, ws_support::Refused>,
    what: &str,
) -> ws_support::Refused {
    match answer {
        Ok(_) => panic!("{what}: the upgrade was accepted"),
        Err(refused) => refused,
    }
}

#[test]
fn vt_api_token_is_read_from_the_environment() {
    let set = Settings::from_sources(&environment(&[("VT_API_TOKEN", TOKEN)]), None)
        .expect("valid settings");
    assert_eq!(set.api_token.as_ref().map(Secret::expose), Some(TOKEN));
    assert!(
        !format!("{set:?}").contains(TOKEN),
        "the settings' Debug never shows the token"
    );

    let unset = Settings::from_sources(&BTreeMap::new(), None).expect("valid settings");
    assert!(unset.api_token.is_none(), "no variable: no token");

    // An empty token would be no guard at all (`?token=` would match it): it is no token.
    let empty = Settings::from_sources(&environment(&[("VT_API_TOKEN", "")]), None)
        .expect("valid settings");
    assert!(empty.api_token.is_none(), "an empty variable: no token");
}

#[test]
fn vt_api_token_is_read_from_a_dotenv_and_empty_is_none() {
    let folder = TempDir::new().expect("a temporary folder");
    let dotenv = folder.path().join(".env");

    fs::write(&dotenv, format!("VT_API_TOKEN={TOKEN}\n")).expect("the .env");
    let set = Settings::from_sources(&BTreeMap::new(), Some(&dotenv)).expect("valid settings");
    assert_eq!(set.api_token.as_ref().map(Secret::expose), Some(TOKEN));

    fs::write(&dotenv, "VT_API_TOKEN=\n").expect("the .env");
    let empty = Settings::from_sources(&BTreeMap::new(), Some(&dotenv)).expect("valid settings");
    assert!(empty.api_token.is_none(), "an empty value: no token");
}

#[test]
fn a_refusal_to_the_app_carries_its_cors_headers() {
    // The UI reads the 401 itself (to show what went wrong): the browser hides an answer to a
    // cross-origin request without `Access-Control-Allow-Origin`.
    let folder = TempDir::new().expect("a temporary folder");

    let ((app, evil), _) = serve(
        folder.path(),
        guarded(folder.path()),
        |address| async move {
            (
                get(address, "/v1/learner", &[("Origin", APP_ORIGIN)]).await,
                get(
                    address,
                    "/v1/learner",
                    &[("Origin", "https://evil.example")],
                )
                .await,
            )
        },
    );

    assert_refused(&app, "the app's origin");
    assert_eq!(
        app.header("access-control-allow-origin").as_deref(),
        Some(APP_ORIGIN)
    );
    assert!(
        app.header("vary")
            .unwrap_or_default()
            .to_ascii_lowercase()
            .contains("origin"),
        "Vary: Origin: {:?}",
        app.header("vary")
    );
    assert_refused(&evil, "another origin");
    assert_eq!(evil.header("access-control-allow-origin"), None);
}

#[test]
fn every_method_needs_the_token() {
    let folder = TempDir::new().expect("a temporary folder");

    let ((head, put, after), _) = serve(
        folder.path(),
        guarded(folder.path()),
        |address| async move {
            let bearer = bearer();
            let body = json!({"level": "C1", "explanations": "english"}).to_string();
            (
                call(address, "HEAD", "/healthz", &[]).await,
                send(
                    address,
                    "PUT",
                    "/v1/learner",
                    &[("Content-Type", "application/json")],
                    Some(body.into_bytes()),
                )
                .await,
                get(
                    address,
                    "/v1/learner",
                    &[("Authorization", bearer.as_str())],
                )
                .await,
            )
        },
    );

    assert_eq!(head.status, 401, "HEAD /healthz without the token");
    assert_eq!(head.header("www-authenticate").as_deref(), Some("Bearer"));
    assert_refused(&put, "PUT /v1/learner without the token");
    assert_eq!(after.status, 200, "{}", after.text());
    assert_ne!(
        after.json()["level"],
        json!("C1"),
        "the refused PUT changed nothing: {}",
        after.text()
    );
}

#[test]
fn near_misses_of_the_token_are_refused() {
    let folder = TempDir::new().expect("a temporary folder");
    let misses = [
        "Bearer fake-token-012",
        "Bearer fake-token-01234",
        "Bearer FAKE-TOKEN-0123",
        "Bearer fake-token-0123 extra",
        "Bearerfake-token-0123",
        "Bearer",
        "Token fake-token-0123",
    ];

    let (replies, _) = serve(
        folder.path(),
        guarded(folder.path()),
        |address| async move {
            let mut replies = Vec::new();
            for miss in misses {
                replies.push((
                    miss,
                    get(address, "/healthz", &[("Authorization", miss)]).await,
                ));
            }
            replies
        },
    );

    for (miss, reply) in &replies {
        assert_refused(reply, &format!("Authorization: {miss}"));
    }
}

#[test]
fn a_websocket_counts_only_the_token_parameter() {
    let folder = TempDir::new().expect("a temporary folder");

    let (answers, _) = serve(
        folder.path(),
        guarded(folder.path()),
        |address| async move {
            let bearer = bearer();
            let mut answers = vec![(
                "the header alone",
                ws_support::connect(
                    &session_url(address, ""),
                    &[("Authorization", bearer.as_str())],
                )
                .await,
            )];
            for (what, query) in [
                (
                    "another parameter's name ending in token",
                    "?xtoken=fake-token-0123",
                ),
                ("a prefix of the token", "?token=fake-token-012"),
                ("an empty token", "?token="),
                ("a bare parameter", "?token"),
                ("the name in capitals", "?TOKEN=fake-token-0123"),
            ] {
                answers.push((
                    what,
                    ws_support::connect(&session_url(address, query), &[]).await,
                ));
            }
            answers
        },
    );

    for (what, answer) in answers {
        let refused = refused_upgrade(answer, what);
        assert_eq!(
            refused.status,
            401,
            "{what}: {}",
            String::from_utf8_lossy(&refused.body)
        );
    }
}

#[test]
fn a_percent_encoded_token_opens_the_socket_and_stays_out_of_the_log() {
    // The query is URL-encoded: `%2D` is `-`. Neither spelling reaches the log.
    let folder = TempDir::new().expect("a temporary folder");

    let (opened, log) = serve(
        folder.path(),
        guarded(folder.path()),
        |address| async move {
            match ws_support::connect(&session_url(address, "?token=fake%2Dtoken%2D0123"), &[])
                .await
            {
                Ok(socket) => {
                    socket.leave().await;
                    Ok(())
                }
                Err(refused) => Err(refused.status),
            }
        },
    );

    assert_eq!(opened, Ok(()), "the encoded token opens the socket");
    assert!(!log.contains(TOKEN), "api.log holds the token:\n{log}");
    assert!(
        !log.contains("fake%2Dtoken%2D0123"),
        "api.log holds the encoded token:\n{log}"
    );
    assert!(
        log.contains("WebSocket /ws/session?token=<redacted>"),
        "the socket's line, redacted:\n{log}"
    );
}

#[test]
fn an_encoded_parameter_name_never_leaks_the_token() {
    // `%74oken` decodes to `token`: whether or not the api takes it, the log must not show the
    // value, or the redaction and the check disagree on what the token parameter is.
    let folder = TempDir::new().expect("a temporary folder");

    let ((socket, http), log) = serve(
        folder.path(),
        guarded(folder.path()),
        |address| async move {
            let socket =
                match ws_support::connect(&session_url(address, "?%74oken=fake-token-0123"), &[])
                    .await
                {
                    Ok(socket) => {
                        socket.leave().await;
                        101
                    }
                    Err(refused) => refused.status,
                };
            let http = get(address, "/healthz?%74oken=fake-token-0123", &[]).await;
            (socket, http.status)
        },
    );

    assert!(matches!(socket, 101 | 401), "the socket: {socket}");
    assert_eq!(http, 401, "the token in an HTTP query does not count");
    assert!(!log.contains(TOKEN), "api.log holds the token:\n{log}");
}

#[test]
fn only_the_token_parameter_is_redacted() {
    let folder = TempDir::new().expect("a temporary folder");

    let (status, log) = serve(
        folder.path(),
        guarded(folder.path()),
        |address| async move {
            let bearer = bearer();
            get(
                address,
                "/healthz?xtoken=abc&token_hint=1&tokens=2",
                &[("Authorization", bearer.as_str())],
            )
            .await
            .status
        },
    );

    assert_eq!(status, 200);
    assert!(
        log.contains("/healthz?xtoken=abc&token_hint=1&tokens=2"),
        "other parameters are kept as sent:\n{log}"
    );
    assert!(!log.contains("<redacted>"), "nothing to redact:\n{log}");
}

#[test]
fn an_options_without_an_origin_is_no_preflight() {
    // A browser's preflight always has an `Origin` (cors.rs answers only those): without one the
    // request is not a preflight, and needs the token like any other.
    let folder = TempDir::new().expect("a temporary folder");

    let (reply, _) = serve(
        folder.path(),
        guarded(folder.path()),
        |address| async move {
            call(
                address,
                "OPTIONS",
                "/v1/learner",
                &[("Access-Control-Request-Method", "GET")],
            )
            .await
        },
    );

    assert_refused(&reply, "OPTIONS with no Origin");
}
