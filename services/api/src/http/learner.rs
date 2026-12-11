//! `/v1/learner`: the learner's level and the language of correction explanations.

use axum::extract::{FromRequest, Request};
use axum::response::{IntoResponse, Response};
use http::StatusCode;
use vt_contracts::learner::LearnerProfile;

use super::body::Body;
use super::errors::{ApiError, json_response};
use crate::container::Container;

pub(crate) async fn get_learner(container: &Container) -> Response {
    match container.learner.view().await {
        Ok(view) => json_response(StatusCode::OK, &view),
        Err(error) => ApiError::from(error).into_response(),
    }
}

pub(crate) async fn save_learner(container: &Container, request: Request) -> Response {
    let profile = match Body::<LearnerProfile>::from_request(request, &()).await {
        Ok(Body(profile)) => profile,
        Err(error) => return error.into_response(),
    };
    match container.learner.save(profile).await {
        Ok(view) => json_response(StatusCode::OK, &view),
        Err(error) => ApiError::from(error).into_response(),
    }
}
