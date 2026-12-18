//! Local mode only (the all-in-one app): `/v1/system` (this computer's hardware and the chat
//! model it is fit for), `/v1/setup` (the first run) and `/v1/llm/local-models` (the chat tiers
//! "This computer" serves). Docker mounts none of them.

use std::io;
use std::sync::Arc;

use axum::extract::{FromRequest, Request};
use axum::response::{IntoResponse, Response};
use http::header::CONTENT_TYPE;
use http::{HeaderValue, StatusCode};
use vt_contracts::local::SetupChoice;

use super::body::{Body, PathParams};
use super::errors::{ApiError, json_response};
use crate::container::Container;
use crate::domain::speech::SpeechSettingsError;
use crate::services::local_models::LocalModelsError;
use crate::services::setup::SetupError;

/// A service's refusal answers its own status and message, as `_LocalRoute` did.
fn refused(error: SpeechSettingsError) -> ApiError {
    ApiError::Detail(
        StatusCode::from_u16(error.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        error.message,
    )
}

/// The disk could not be read: 500, the cause logged.
fn disk(error: &io::Error) -> ApiError {
    tracing::error!("A request failed: {error}");
    ApiError::Internal
}

impl From<SetupError> for ApiError {
    fn from(error: SetupError) -> Self {
        match error {
            SetupError::Refused(error) => refused(error),
            SetupError::Storage(error) => error.into(),
            SetupError::Disk(error) => disk(&error),
        }
    }
}

impl From<LocalModelsError> for ApiError {
    fn from(error: LocalModelsError) -> Self {
        match error {
            LocalModelsError::Refused(error) => refused(error),
            LocalModelsError::Storage(error) => error.into(),
        }
    }
}

/// The local-mode service a route needs. A container without it is a bare 500, as Python's
/// missing attribute was.
fn service<T>(service: Option<&Arc<T>>) -> Result<&Arc<T>, ApiError> {
    service.ok_or_else(|| {
        tracing::error!("A local-mode route was asked of an api without local mode.");
        ApiError::Internal
    })
}

fn key(params: &PathParams) -> &str {
    params
        .0
        .iter()
        .find(|(name, _)| *name == "key")
        .map_or("", |(_, value)| value)
}

/// A 204 with no body, as `FastAPI` answers one (its JSON content type kept).
fn no_content() -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

/// This computer: its GPUs, memory and disk, the chat model it is fit for, and the engines.
pub(crate) async fn get_system(container: &Container) -> Result<Response, ApiError> {
    let report = service(container.system.as_ref())?
        .report()
        .await
        .map_err(|error| disk(&error))?;
    Ok(json_response(StatusCode::OK, &report))
}

/// What the first run still needs, and its downloads.
pub(crate) async fn get_setup(container: &Container) -> Result<Response, ApiError> {
    let state = service(container.setup.as_ref())?.state().await?;
    Ok(json_response(StatusCode::OK, &state))
}

/// Download what is missing, one model at a time, for the chat model chosen.
pub(crate) async fn start_setup(
    container: &Container,
    request: Request,
) -> Result<Response, ApiError> {
    // FastAPI read and checked the body before the route ran.
    let Body(choice) = Body::<SetupChoice>::from_request(request, &()).await?;
    let state = service(container.setup.as_ref())?.start(choice).await?;
    Ok(json_response(StatusCode::ACCEPTED, &state))
}

/// The learner's Cancel: the downloads stop; Start begins again.
pub(crate) async fn cancel_setup(container: &Container) -> Result<Response, ApiError> {
    let state = service(container.setup.as_ref())?.cancel().await?;
    Ok(json_response(StatusCode::OK, &state))
}

pub(crate) async fn get_local_models(container: &Container) -> Result<Response, ApiError> {
    let models = service(container.local_models.as_ref())?.view().await?;
    Ok(json_response(StatusCode::OK, &models))
}

pub(crate) async fn download_local_model(
    container: &Container,
    params: &PathParams,
) -> Result<Response, ApiError> {
    let models = service(container.local_models.as_ref())?
        .download(key(params))
        .await?;
    Ok(json_response(StatusCode::ACCEPTED, &models))
}

pub(crate) async fn cancel_local_model_download(
    container: &Container,
    params: &PathParams,
) -> Result<Response, ApiError> {
    service(container.local_models.as_ref())?
        .cancel(key(params))
        .await?;
    Ok(no_content())
}

/// Refused (409) while a task uses it.
pub(crate) async fn uninstall_local_model(
    container: &Container,
    params: &PathParams,
) -> Result<Response, ApiError> {
    service(container.local_models.as_ref())?
        .uninstall(key(params))
        .await?;
    Ok(no_content())
}
