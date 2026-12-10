//! Liveness response shared by every voice-tutor service.

use serde::{Deserialize, Serialize};

literal_enum! {
    pub enum HealthStatus { Ok = "ok" }
}

literal_enum! {
    pub enum Service { Api = "api", Pron = "pron" }
}

/// Body of `GET /healthz`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HealthResponse {
    pub status: HealthStatus,
    pub service: Service,
    pub version: String,
}
