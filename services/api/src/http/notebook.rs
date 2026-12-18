//! `/v1/notebook`: the learning folder's settings and status, and the learner's material
//! requests. Every answer is the whole notebook view.

use axum::extract::{FromRequest, Request};
use axum::response::{IntoResponse, Response};
use http::StatusCode;
use vt_contracts::notebook::{MaterialRequest, NotebookSettings};
use vt_contracts::validate::FromJson;

use super::body::{Body, PathParams, query_value};
use super::errors::{ApiError, json_response};
use crate::container::Container;
use crate::services::notebook::NotebookError;

/// The notebook's refusals, as `http/notebook.py` maps them: a folder that cannot be used or
/// listed is 422, an unknown request 404, the folder's as [`FolderError`]'s, and the settings
/// database's failure a bare 500.
///
/// [`FolderError`]: crate::ports::notebook::FolderError
impl From<NotebookError> for ApiError {
    fn from(error: NotebookError) -> Self {
        match error {
            NotebookError::InvalidFolder(message) => {
                ApiError::Detail(StatusCode::UNPROCESSABLE_ENTITY, message)
            }
            NotebookError::UnknownRequest(_) => {
                ApiError::Detail(StatusCode::NOT_FOUND, error.to_string())
            }
            NotebookError::Folder(error) => error.into(),
            NotebookError::NotListable(error) => {
                ApiError::Detail(StatusCode::UNPROCESSABLE_ENTITY, error.message)
            }
            NotebookError::Storage(error) => error.into(),
        }
    }
}

fn answer<T: serde::Serialize, E: Into<ApiError>>(
    status: StatusCode,
    result: Result<T, E>,
) -> Response {
    match result {
        Ok(value) => json_response(status, &value),
        Err(error) => error.into().into_response(),
    }
}

async fn body<T: FromJson>(request: Request) -> Result<T, ApiError> {
    Body::<T>::from_request(request, &())
        .await
        .map(|Body(value)| value)
}

pub(crate) async fn get_notebook(container: &Container) -> Response {
    answer(StatusCode::OK, container.notebook.view().await)
}

pub(crate) async fn save_notebook(container: &Container, request: Request) -> Response {
    match body::<NotebookSettings>(request).await {
        Ok(settings) => answer(StatusCode::OK, container.notebook.save(settings).await),
        Err(error) => error.into_response(),
    }
}

/// Queues exercises or a guide (202); the note-taker makes it when it is free.
pub(crate) async fn request_material(container: &Container, request: Request) -> Response {
    match body::<MaterialRequest>(request).await {
        Ok(material) => answer(
            StatusCode::ACCEPTED,
            container.notebook.request_material(&material.text).await,
        ),
        Err(error) => error.into_response(),
    }
}

/// Forgets a request that failed too often.
pub(crate) async fn dismiss_request(container: &Container, params: &PathParams) -> Response {
    let id = params
        .0
        .iter()
        .find(|(name, _)| *name == "request_id")
        .map_or("", |(_, value)| value.as_str());
    answer(StatusCode::OK, container.notebook.dismiss(id).await)
}

/// Folders on the machine that runs the api, for choosing the learning folder: inside `?path=`,
/// or where the browser starts without one (`path=` is the empty path, not none).
pub(crate) async fn list_folders(container: &Container, query: Option<&str>) -> Response {
    let path = query_value(query, "path");
    answer(
        StatusCode::OK,
        container.notebook.folders(path.as_deref()).await,
    )
}
