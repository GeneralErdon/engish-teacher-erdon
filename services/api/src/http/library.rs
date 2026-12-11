//! `/v1/library`: the learning folder as the app shows it. Paths are relative to the folder in
//! use; hidden entries (`.tutor/`, `.trash/`) are never reachable.

use axum::extract::{FromRequest, Request};
use axum::response::{IntoResponse, Response};
use http::StatusCode;
use vt_contracts::library::{CheckRequest, FileWrite, LibraryConflict, MoveRequest, NewFolder};
use vt_contracts::validate::FromJson;

use super::body::{Body, required_query};
use super::errors::{ApiError, json_response};
use crate::container::Container;
use crate::services::library::LibraryError;

/// The library's refusals, as `_refused` maps them: `NotFound` 404, `Exists` and `Protected`
/// 409, a path the library refuses 422, the folder's as [`FolderError`]'s; a note that changed
/// since it was read is a 409 `LibraryConflict`; the settings database's failure a bare 500.
///
/// [`FolderError`]: crate::ports::notebook::FolderError
impl From<LibraryError> for ApiError {
    fn from(error: LibraryError) -> Self {
        match error {
            LibraryError::NotFound(message) => ApiError::Detail(StatusCode::NOT_FOUND, message),
            LibraryError::Exists(message) | LibraryError::Protected(message) => {
                ApiError::Detail(StatusCode::CONFLICT, message)
            }
            LibraryError::Path(error) => {
                ApiError::Detail(StatusCode::UNPROCESSABLE_ENTITY, error.0)
            }
            LibraryError::Folder(error) => error.into(),
            LibraryError::Conflict(current) => ApiError::Body(
                StatusCode::CONFLICT,
                serde_json::to_value(LibraryConflict { current: *current }).unwrap_or_default(),
            ),
            LibraryError::Storage(error) => error.into(),
        }
    }
}

fn answer<T: serde::Serialize>(status: StatusCode, result: Result<T, LibraryError>) -> Response {
    match result {
        Ok(value) => json_response(status, &value),
        Err(error) => ApiError::from(error).into_response(),
    }
}

async fn body<T: FromJson>(request: Request) -> Result<T, ApiError> {
    Body::<T>::from_request(request, &())
        .await
        .map(|Body(value)| value)
}

/// Every folder and note, as a flat list.
pub(crate) async fn get_tree(container: &Container) -> Response {
    answer(StatusCode::OK, container.library.tree().await)
}

/// The note at `?path=`; the parameter is required.
pub(crate) async fn get_file(container: &Container, query: Option<&str>) -> Response {
    match required_query(query, "path") {
        Ok(path) => answer(StatusCode::OK, container.library.file(&path).await),
        Err(error) => error.into_response(),
    }
}

/// Writes a note over the version it was based on (`version: null` creates it). When the note
/// changed meanwhile, nothing is written and the 409 carries it as it is now.
pub(crate) async fn put_file(container: &Container, request: Request) -> Response {
    match body::<FileWrite>(request).await {
        Ok(write) => answer(StatusCode::OK, container.library.write(write).await),
        Err(error) => error.into_response(),
    }
}

/// Makes a folder: 201, body `null`.
pub(crate) async fn post_folder(container: &Container, request: Request) -> Response {
    match body::<NewFolder>(request).await {
        Ok(folder) => answer(
            StatusCode::CREATED,
            container.library.make_folder(&folder.path).await,
        ),
        Err(error) => error.into_response(),
    }
}

/// Renames a note or a folder within its folder.
pub(crate) async fn post_move(container: &Container, request: Request) -> Response {
    match body::<MoveRequest>(request).await {
        Ok(moving) => answer(StatusCode::OK, container.library.move_entry(moving).await),
        Err(error) => error.into_response(),
    }
}

/// Moves the note or folder at `?path=` to `.trash/` in the learning folder.
pub(crate) async fn delete_entry(container: &Container, query: Option<&str>) -> Response {
    match required_query(query, "path") {
        Ok(path) => answer(StatusCode::OK, container.library.delete(&path).await),
        Err(error) => error.into_response(),
    }
}

/// The notes that match `?q=`; the parameter is required.
pub(crate) async fn get_search(container: &Container, query: Option<&str>) -> Response {
    match required_query(query, "q") {
        Ok(text) => answer(StatusCode::OK, container.library.search(&text).await),
        Err(error) => error.into_response(),
    }
}

/// The progress panel's figures, computed from the folder.
pub(crate) async fn get_dashboard(container: &Container) -> Response {
    answer(StatusCode::OK, container.library.dashboard().await)
}

/// Grades the exact answers now (202); the Notes model judges the rest when it is free.
pub(crate) async fn post_check(container: &Container, request: Request) -> Response {
    match body::<CheckRequest>(request).await {
        Ok(check) => answer(
            StatusCode::ACCEPTED,
            container.library.check(&check.path).await,
        ),
        Err(error) => error.into_response(),
    }
}
