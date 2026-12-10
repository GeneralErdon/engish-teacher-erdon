//! The learning folder: the `/v1/notebook` REST API between the UI and `api`.
//!
//! Every conversation is saved as a Markdown note in the learning folder, and a note-taking agent
//! completes it, keeps the learner's goals and writes exercises and guides. The folder is wherever
//! the api runs: `VT_NOTES_DIR`, unless another one is saved from Settings.

use serde::{Deserialize, Serialize};

literal_enum! {
    pub enum FolderSource { Saved = "saved", Environment = "environment" }
}

/// What the learner can change from Settings. Body of `PUT /v1/notebook`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotebookSettings {
    /// An absolute path on the machine that runs the api; `None` (or blank): `VT_NOTES_DIR`.
    #[serde(default)]
    pub folder: Option<String>,
    /// Also create material unasked: exercises for a recurring mistake, a guide per new goal.
    #[serde(default)]
    pub auto_material: bool,
}

/// A material request that failed too often to be retried; the learner may dismiss it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedRequestView {
    pub id: String,
    pub text: String,
    pub error: String,
}

/// Body of `GET`/`PUT /v1/notebook` and of the `202` that queues a request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotebookView {
    /// The folder in use, absolute.
    pub folder: String,
    pub folder_source: FolderSource,
    pub auto_material: bool,
    /// Saved conversations the note-taker has not completed yet.
    pub pending_notes: i64,
    pub pending_requests: i64,
    pub failed_requests: Vec<FailedRequestView>,
    /// The latest problem the note-taker or the folder reported, if any.
    pub last_error: Option<String>,
    /// The agent's records (`.tutor/state.json`) were missing or broken and were rebuilt.
    pub state_rebuilt: bool,
}

/// Body of `POST /v1/notebook/requests`: exercises or a guide, in the learner's words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaterialRequest {
    pub text: String,
}
