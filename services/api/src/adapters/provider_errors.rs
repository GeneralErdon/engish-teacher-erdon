//! Turns HTTP failures from any provider into `ProviderError`s a user can act on, with the
//! messages the Python api gave (the official SDKs' wording included).

use vt_contracts::validate::python_strip;

use super::python_json;
use crate::domain::llm::{ProviderError, ProviderErrorReason};

/// The longest part of a provider's error body a message quotes, in characters.
pub const MAX_DETAIL_CHARS: usize = 300;

/// Shorter "keys" are placeholders (`none` for local servers), not secrets: replacing them would
/// mangle the message.
pub const MIN_REDACTED_CHARS: usize = 8;

/// `text` without `secret`: some providers repeat the key they rejected in their error body.
#[must_use]
pub fn redact(text: &str, secret: Option<&str>) -> String {
    match secret {
        Some(secret) if secret.chars().count() >= MIN_REDACTED_CHARS => {
            text.replace(secret, "[API key]")
        }
        _ => text.to_owned(),
    }
}

/// The error for an HTTP status. `secret` is the key the request carried, removed from the
/// provider's `detail` before it reaches a message (shown to the user, maybe logged).
#[must_use]
pub fn from_status(status: u16, detail: &str, secret: Option<&str>) -> ProviderError {
    let redacted = redact(detail, secret);
    let detail: String = python_strip(&redacted)
        .chars()
        .take(MAX_DETAIL_CHARS)
        .collect();
    let (reason, message) = match status {
        401 | 403 => (
            ProviderErrorReason::Auth,
            format!("The provider rejected the API key (HTTP {status})."),
        ),
        404 => (
            ProviderErrorReason::NotFound,
            "Not found (HTTP 404): check the base URL and the model name.".to_owned(),
        ),
        429 => (
            ProviderErrorReason::RateLimited,
            "Rate limit or quota reached (HTTP 429). Try again later.".to_owned(),
        ),
        _ if status < 500 => (
            ProviderErrorReason::BadRequest,
            format!("The provider refused the request: {detail}"),
        ),
        _ => (
            ProviderErrorReason::Unavailable,
            format!("The provider failed (HTTP {status}): {detail}"),
        ),
    };
    ProviderError { reason, message }
}

#[must_use]
pub fn connection_failed(base_url: &str) -> ProviderError {
    ProviderError {
        reason: ProviderErrorReason::Connection,
        message: format!("Could not connect to {base_url}."),
    }
}

#[must_use]
pub fn timed_out(base_url: &str) -> ProviderError {
    ProviderError {
        reason: ProviderErrorReason::Connection,
        message: format!("{base_url} did not answer in time."),
    }
}

/// The message the SDKs gave a non-2xx answer: `Error code: <status> - <the body as Python prints
/// it once parsed>` for a JSON body, the stripped text for any other, `Error code: <status>` for
/// none.
pub(crate) fn sdk_status_message(status: u16, body: &str) -> String {
    let text = python_strip(body);
    match python_json::loads(text) {
        Some(parsed) => format!("Error code: {status} - {}", python_json::str_of(&parsed)),
        None if text.is_empty() => format!("Error code: {status}"),
        None => text.to_owned(),
    }
}

/// The error the `openai` SDK raised for a request that got no 2xx, as Python mapped it:
/// the SDK's `Error code: …` text in the detail, `secret` kept out of it.
pub(crate) fn sdk_error(
    refusal: super::http_client::Refusal,
    secret: Option<&str>,
) -> ProviderError {
    match refusal {
        super::http_client::Refusal::Transport(error) => error,
        super::http_client::Refusal::Status(status, text) => {
            from_status(status, &sdk_status_message(status, &text), secret)
        }
    }
}

/// A body as Python's `json.loads` read it, in `serde_json`'s terms; `None` when it raised.
pub(crate) fn python_json_body(text: &str) -> Option<serde_json::Value> {
    python_json::loads(text).map(|value| python_json::to_serde(&value))
}
