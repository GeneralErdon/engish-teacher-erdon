//! `/v1/llm/*`: the provider presets, the registry of providers, the provider and model of each
//! task, model lists and connection tests. Every change answers with the whole settings view.

use axum::extract::{FromRequest, Request};
use axum::response::{IntoResponse, Response};
use http::StatusCode;
use vt_contracts::llm::{
    LlmTask, ModelList, ProviderConnection, ProviderCreate, ProviderUpdate, TaskInput,
    TaskTestRequest,
};
use vt_contracts::validate::FromJson;

use super::body::{Body, PathParams, path_literal, read_body, validate_body};
use super::errors::{ApiError, json_response};
use crate::container::Container;
use crate::services::llm::LlmService;

/// A 200 with `value`, or the error's answer.
fn answer<T: serde::Serialize, E: Into<ApiError>>(result: Result<T, E>) -> Response {
    match result {
        Ok(value) => json_response(StatusCode::OK, &value),
        Err(error) => error.into().into_response(),
    }
}

async fn body<T: FromJson>(request: Request) -> Result<T, ApiError> {
    Body::<T>::from_request(request, &())
        .await
        .map(|Body(value)| value)
}

fn param(params: &PathParams, name: &str) -> String {
    params
        .0
        .iter()
        .find(|(param, _)| *param == name)
        .map(|(_, value)| value.clone())
        .unwrap_or_default()
}

/// Every provider preset, in display order.
pub(crate) fn list_presets() -> Response {
    json_response(StatusCode::OK, &LlmService::presets())
}

pub(crate) async fn get_settings(container: &Container) -> Response {
    answer(container.llm.view().await)
}

/// Forget every saved provider, key and task: the environment applies again.
pub(crate) async fn reset_settings(container: &Container) -> Response {
    answer(container.llm.reset().await)
}

/// Register a provider; its key is entered once and used by every task that picks it.
pub(crate) async fn add_provider(container: &Container, request: Request) -> Response {
    match body::<ProviderCreate>(request).await {
        Ok(create) => answer(container.llm.add_provider(&create).await),
        Err(error) => error.into_response(),
    }
}

/// Change a provider's name, URL or key. A new URL without a new key drops the saved key.
pub(crate) async fn update_provider(
    container: &Container,
    params: &PathParams,
    request: Request,
) -> Response {
    match body::<ProviderUpdate>(request).await {
        Ok(update) => answer(
            container
                .llm
                .update_provider(&param(params, "provider_id"), &update)
                .await,
        ),
        Err(error) => error.into_response(),
    }
}

/// Delete a provider and its key. Refused (409) while a task uses it.
pub(crate) async fn remove_provider(container: &Container, params: &PathParams) -> Response {
    answer(
        container
            .llm
            .remove_provider(&param(params, "provider_id"))
            .await,
    )
}

/// A registered provider's models, asked with its saved key.
pub(crate) async fn provider_models(container: &Container, params: &PathParams) -> Response {
    answer(
        container
            .llm
            .provider_models(&param(params, "provider_id"))
            .await
            .map(|models| ModelList { models }),
    )
}

/// The models of a connection that may not be saved yet, to check a key before saving. POST
/// because the body may carry an API key.
pub(crate) async fn list_models(container: &Container, request: Request) -> Response {
    match body::<ProviderConnection>(request).await {
        Ok(connection) => answer(
            container
                .llm
                .list_models(&connection)
                .await
                .map(|models| ModelList { models }),
        ),
        Err(error) => error.into_response(),
    }
}

/// Give a task a provider and a model, or make it follow the conversation. A bad task and a bad
/// body are reported together, the path's first (broken JSON alone, as `FastAPI` stops there).
pub(crate) async fn assign_task(
    container: &Container,
    params: &PathParams,
    request: Request,
) -> Response {
    let input = match read_body(request).await {
        Ok(input) => input,
        Err(error) => return error.into_response(),
    };
    let task = path_literal::<LlmTask>(params, "task");
    let update = validate_body::<TaskInput>(input);
    match (task, update) {
        (Ok(task), Ok(update)) => answer(container.llm.assign_task(task, &update).await),
        (task, update) => {
            let mut issues: Vec<_> = task.err().into_iter().collect();
            issues.extend(update.err().unwrap_or_default());
            ApiError::Validation(issues).into_response()
        }
    }
}

/// Ask a registered provider's model for one short sentence and time it.
pub(crate) async fn test_connection(container: &Container, request: Request) -> Response {
    match body::<TaskTestRequest>(request).await {
        Ok(test) => answer(container.llm.test(&test).await),
        Err(error) => error.into_response(),
    }
}
