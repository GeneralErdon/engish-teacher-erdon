//! `GET /healthz`: liveness only.

use axum::response::Response;
use http::StatusCode;
use vt_contracts::health::{HealthResponse, HealthStatus, Service};

use super::errors::json_response;

pub(crate) fn healthz() -> Response {
    json_response(
        StatusCode::OK,
        &HealthResponse {
            status: HealthStatus::Ok,
            service: Service::Api,
            version: env!("CARGO_PKG_VERSION").to_owned(),
        },
    )
}
