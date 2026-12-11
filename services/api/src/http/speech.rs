//! `/v1/speech`: the voice settings, the models that can be downloaded, and whether speech
//! recognition and the tutor's voice are ready.

use axum::extract::{FromRequest, Request};
use axum::response::{IntoResponse, Response};
use http::header::CONTENT_TYPE;
use http::{HeaderValue, StatusCode};
use vt_contracts::speech::{DownloadRequest, SpeechSettings, VoicePreview};
use vt_contracts::validate::{FromJson, Issue, Loc};

use super::body::{Body, PathParams};
use super::errors::{ApiError, json_response};
use crate::container::Container;
use crate::services::speech::SpeechServiceError;

/// A `SpeechSettingsError` answers with its own status and message; the store's failure, and a
/// speech server's failure Python let escape, a bare 500.
impl From<SpeechServiceError> for ApiError {
    fn from(error: SpeechServiceError) -> Self {
        match error {
            SpeechServiceError::Settings(error) => ApiError::Detail(
                StatusCode::from_u16(error.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                error.message,
            ),
            SpeechServiceError::Storage(error) => error.into(),
            SpeechServiceError::Provider(error) => {
                tracing::error!("A request failed: {}", error.message);
                ApiError::Internal
            }
        }
    }
}

fn answer<T: serde::Serialize>(
    status: StatusCode,
    result: Result<T, SpeechServiceError>,
) -> Response {
    match result {
        Ok(value) => json_response(status, &value),
        Err(error) => ApiError::from(error).into_response(),
    }
}

/// A 204 with no body, as `FastAPI` answers one (its JSON content type kept).
fn no_content(result: Result<(), SpeechServiceError>) -> Response {
    match result {
        Ok(()) => {
            let mut response = StatusCode::NO_CONTENT.into_response();
            response
                .headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            response
        }
        Err(error) => ApiError::from(error).into_response(),
    }
}

async fn body<T: FromJson>(request: Request) -> Result<T, ApiError> {
    Body::<T>::from_request(request, &())
        .await
        .map(|Body(value)| value)
}

fn key(params: &PathParams) -> String {
    params
        .0
        .iter()
        .find(|(name, _)| *name == "key")
        .map(|(_, value)| value.clone())
        .unwrap_or_default()
}

pub(crate) async fn get_settings(container: &Container) -> Response {
    answer(StatusCode::OK, container.speech.view().await)
}

pub(crate) async fn save_settings(container: &Container, request: Request) -> Response {
    match body::<SpeechSettings>(request).await {
        Ok(settings) => answer(StatusCode::OK, container.speech.save(settings).await),
        Err(error) => error.into_response(),
    }
}

pub(crate) async fn get_models(container: &Container) -> Response {
    answer(StatusCode::OK, container.speech.models().await)
}

/// Starts the download in the background; poll `GET /models` for its progress.
pub(crate) async fn download_model(
    container: &Container,
    params: &PathParams,
    request: Request,
) -> Response {
    match body::<DownloadRequest>(request).await {
        Ok(download) => answer(
            StatusCode::ACCEPTED,
            container
                .speech
                .download(&key(params), download.activate)
                .await,
        ),
        Err(error) => error.into_response(),
    }
}

/// Stops the download of `key`; nothing to do once it has ended, and 409 while another model
/// downloads.
pub(crate) async fn cancel_download(container: &Container, params: &PathParams) -> Response {
    no_content(container.speech.cancel_download(&key(params)).await)
}

pub(crate) async fn uninstall_model(container: &Container, params: &PathParams) -> Response {
    no_content(container.speech.uninstall(&key(params)).await)
}

/// The English voices of `?model=`; the parameter is required.
pub(crate) async fn get_voices(container: &Container, query: Option<&str>) -> Response {
    let Some(model) = query_value(query, "model") else {
        return ApiError::Validation(vec![Issue::new(
            vec![Loc::from("query"), Loc::from("model")],
            "missing",
            "Field required",
        )])
        .into_response();
    };
    json_response(StatusCode::OK, &container.speech.voices(&model).await)
}

/// A short sentence in the chosen voice, as a WAV.
pub(crate) async fn preview_voice(container: &Container, request: Request) -> Response {
    let preview = match body::<VoicePreview>(request).await {
        Ok(preview) => preview,
        Err(error) => return error.into_response(),
    };
    match container.speech.preview(&preview).await {
        Ok(wav) => {
            let mut response = (StatusCode::OK, wav).into_response();
            response
                .headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static("audio/wav"));
            response
        }
        Err(error) => ApiError::from(error).into_response(),
    }
}

/// Whether each speech server answers and has the model a conversation would use.
pub(crate) async fn speech_status(container: &Container) -> Response {
    answer(StatusCode::OK, container.speech.status().await)
}

/// The last value of `name` in a query string, as Starlette reads one (`parse_qsl` keeping
/// blank values): `&`-separated pairs, `+` a space, `%XX` decoded as UTF-8 (bad bytes as
/// U+FFFD), and a name with no `=` an empty value.
fn query_value(query: Option<&str>, name: &str) -> Option<String> {
    let mut found = None;
    for pair in query.unwrap_or_default().split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if form_decoded(key) == name {
            found = Some(form_decoded(value));
        }
    }
    found
}

/// `unquote(text.replace("+", " "))`.
fn form_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escape = (bytes[index] == b'%')
            .then(|| bytes.get(index + 1..index + 3))
            .flatten()
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .filter(|hex| hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        if let Some(byte) = escape {
            decoded.push(byte);
            index += 3;
        } else {
            decoded.push(if bytes[index] == b'+' {
                b' '
            } else {
                bytes[index]
            });
            index += 1;
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}
