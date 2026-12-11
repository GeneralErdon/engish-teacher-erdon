//! Error answers: `FastAPI`'s `{"detail": …}` bodies, a 422 that says where and why but never
//! repeats the request (a body may carry an API key), and a bare 500 for the unexpected.

use axum::response::{IntoResponse, Response};
use http::header::CONTENT_TYPE;
use http::{HeaderValue, StatusCode};
use serde_json::json;
use vt_contracts::llm::ProviderInUse;
use vt_contracts::validate::Issue;

use crate::domain::llm::SettingsError;
use crate::ports::StorageError;
use crate::ports::notebook::FolderError;
use crate::services::ServiceError;

/// What a route answers when it does not succeed.
#[derive(Debug)]
pub enum ApiError {
    /// `{"detail": "<message>"}` with this status.
    Detail(StatusCode, String),
    /// 422 `{"detail": [{"loc", "msg", "type"}, …]}`.
    Validation(Vec<Issue>),
    /// This JSON body with this status (e.g. a 409 `ProviderInUse`), written as Starlette's
    /// `JSONResponse` writes one ([`dumps_response`]).
    Body(StatusCode, serde_json::Value),
    /// 500, text `Internal Server Error`; the cause is logged, never sent.
    Internal,
}

/// Marks the bare 500: answered as Starlette's outermost error middleware answers it, without
/// CORS headers.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Unhandled;

/// A JSON answer, compact as Starlette writes it.
pub(crate) fn json_response(status: StatusCode, body: &impl serde::Serialize) -> Response {
    let bytes = serde_json::to_vec(body).unwrap_or_default();
    let mut response = (status, bytes).into_response();
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

/// A JSON answer as Starlette's `JSONResponse` writes one (`json.dumps`, compact): as
/// [`json_response`], but a float in exponent form as Python's `repr()` writes it, its exponent
/// signed and at least two digits long (`1e-07`, where pydantic writes `1e-7`).
pub(crate) fn dumps_response(status: StatusCode, body: &impl serde::Serialize) -> Response {
    let mut bytes = Vec::new();
    let mut serializer = serde_json::Serializer::with_formatter(&mut bytes, PythonFloats);
    if body.serialize(&mut serializer).is_err() {
        bytes.clear();
    }
    let mut response = (status, bytes).into_response();
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

/// `json.dumps`' floats: `float.__repr__`.
struct PythonFloats;

impl serde_json::ser::Formatter for PythonFloats {
    fn write_f64<W: ?Sized + std::io::Write>(
        &mut self,
        writer: &mut W,
        value: f64,
    ) -> std::io::Result<()> {
        let mut text = Vec::new();
        serde_json::ser::CompactFormatter.write_f64(&mut text, value)?;
        let Some(at) = text.iter().position(|byte| matches!(byte, b'e' | b'E')) else {
            return writer.write_all(&text);
        };
        let (mantissa, exponent) = (&text[..at], &text[at + 1..]);
        let (sign, digits) = match exponent.split_first() {
            Some((b'-', digits)) => (b'-', digits),
            Some((b'+', digits)) => (b'+', digits),
            _ => (b'+', exponent),
        };
        writer.write_all(mantissa)?;
        writer.write_all(&[b'e', sign])?;
        if digits.len() < 2 {
            writer.write_all(b"0")?;
        }
        writer.write_all(digits)
    }
}

/// A plain text answer.
pub(crate) fn text_response(status: StatusCode, text: &'static str) -> Response {
    let mut response = (status, text).into_response();
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        match self {
            ApiError::Detail(status, detail) => json_response(status, &json!({ "detail": detail })),
            ApiError::Validation(issues) => json_response(
                StatusCode::UNPROCESSABLE_ENTITY,
                &json!({ "detail": issues }),
            ),
            ApiError::Body(status, body) => dumps_response(status, &body),
            ApiError::Internal => {
                let mut response =
                    text_response(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error");
                response.extensions_mut().insert(Unhandled);
                response
            }
        }
    }
}

/// `UnknownProvider` → 404, `Invalid` → 422 `{"detail"}`, `InUse` → 409 `ProviderInUse`,
/// `Provider` → 502 `{"detail"}`, `Storage` → 500.
impl From<ServiceError> for ApiError {
    fn from(error: ServiceError) -> Self {
        match error {
            ServiceError::Settings(SettingsError::UnknownProvider(id)) => ApiError::Detail(
                StatusCode::NOT_FOUND,
                SettingsError::UnknownProvider(id).to_string(),
            ),
            ServiceError::Settings(SettingsError::Invalid(message)) => {
                ApiError::Detail(StatusCode::UNPROCESSABLE_ENTITY, message)
            }
            ServiceError::Settings(SettingsError::InUse { message, tasks }) => {
                let body = ProviderInUse {
                    detail: message,
                    tasks,
                };
                ApiError::Body(
                    StatusCode::CONFLICT,
                    serde_json::to_value(body).unwrap_or_default(),
                )
            }
            ServiceError::Provider(error) => {
                ApiError::Detail(StatusCode::BAD_GATEWAY, error.message)
            }
            ServiceError::Storage(error) => error.into(),
        }
    }
}

/// The settings store failed: 500, the cause logged.
impl From<StorageError> for ApiError {
    fn from(error: StorageError) -> Self {
        tracing::error!("A request failed: {error}");
        ApiError::Internal
    }
}

/// The learning folder refused: `Unavailable` (its message) and `Outside` are 422, as
/// `http/library.py` and `http/notebook.py` answered them; `Exists` is 409 and `Missing` 404
/// (ruling: Python answered 500 in those races).
impl From<FolderError> for ApiError {
    fn from(error: FolderError) -> Self {
        let status = match &error {
            FolderError::Unavailable { .. } | FolderError::Outside(_) => {
                StatusCode::UNPROCESSABLE_ENTITY
            }
            FolderError::Exists(_) => StatusCode::CONFLICT,
            FolderError::Missing(_) => StatusCode::NOT_FOUND,
        };
        let detail = match error {
            FolderError::Unavailable { message, .. } => message,
            other => other.to_string(),
        };
        ApiError::Detail(status, detail)
    }
}
