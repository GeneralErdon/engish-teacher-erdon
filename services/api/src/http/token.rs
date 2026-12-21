//! The per-launch token (`VT_API_TOKEN`): inside the phone app the api listens on a loopback port
//! that any other app on the phone can reach, so every request must carry the token the app made
//! at launch. HTTP sends it as `Authorization: Bearer <token>`; a WebSocket, which a browser opens
//! without custom headers, as `token=<token>` in its query string. The comparison takes the same
//! time wherever the two differ.

use std::borrow::Cow;

use axum::response::Response;
use http::header::{AUTHORIZATION, WWW_AUTHENTICATE};
use http::{HeaderMap, HeaderValue, StatusCode};
use subtle::ConstantTimeEq;

use super::errors::json_response;
use crate::secret::Secret;

/// The query parameter a WebSocket carries the token in.
const PARAMETER: &str = "token";

/// Whether the request carries `expected`: in the `Authorization` header (scheme `Bearer`, in any
/// letter case) for HTTP, in the query string for a WebSocket. Each only where it belongs: a token
/// in an HTTP request's query string does not count.
pub(crate) fn allowed(
    expected: &Secret,
    headers: &HeaderMap,
    query: Option<&str>,
    websocket: bool,
) -> bool {
    let given = if websocket {
        query.and_then(|query| {
            url::form_urlencoded::parse(query.as_bytes())
                .find(|(name, _)| name == PARAMETER)
                .map(|(_, value)| value)
        })
    } else {
        bearer(headers).map(Cow::Borrowed)
    };
    given.is_some_and(|given| same(expected, &given))
}

/// The credentials of an `Authorization: Bearer …` header.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let (scheme, credentials) = value.trim().split_once(char::is_whitespace)?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then(|| credentials.trim())
}

fn same(expected: &Secret, given: &str) -> bool {
    expected.expose().as_bytes().ct_eq(given.as_bytes()).into()
}

/// The answer without the token: 401 `{"detail":"Not authenticated"}`, as `FastAPI`'s
/// `HTTPBearer` answers, with `WWW-Authenticate: Bearer`.
pub(crate) fn refused() -> Response {
    let mut response = json_response(
        StatusCode::UNAUTHORIZED,
        &serde_json::json!({"detail": "Not authenticated"}),
    );
    response
        .headers_mut()
        .insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
}

/// `target` (a path and query) for a log line: a `token` parameter's value becomes `<redacted>`,
/// the rest is kept as sent. A parameter is the token by its decoded name, as [`allowed`] finds
/// it (`%74oken` is `token`).
pub(crate) fn redacted(target: &str) -> Cow<'_, str> {
    let Some((path, query)) = target.split_once('?') else {
        return Cow::Borrowed(target);
    };
    let is_token = |pair: &str| {
        url::form_urlencoded::parse(pair.as_bytes())
            .next()
            .is_some_and(|(name, _)| name == PARAMETER)
    };
    if !query.split('&').any(is_token) {
        return Cow::Borrowed(target);
    }
    let pairs: Vec<&str> = query
        .split('&')
        .map(|pair| {
            if is_token(pair) {
                "token=<redacted>"
            } else {
                pair
            }
        })
        .collect();
    Cow::Owned(format!("{path}?{}", pairs.join("&")))
}
