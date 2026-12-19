//! What the UI learns about the backend: `local_backend` and the `local-backend` event, from the
//! desktop's local backend and from the phone's embedded one alike.

use serde::{Deserialize, Serialize};

/// The local backend as the UI sees it (camelCase JSON).
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalBackend {
    pub choice: Choice,
    pub state: State,
    /// The api's URL once it answers (`Ready`).
    pub url: Option<String>,
    /// The other server, when that is the choice.
    pub server: Option<String>,
    /// Why it failed (`Failed`): what happened and the last lines of the api's log.
    pub message: Option<String>,
    pub log_dir: String,
    /// The per-launch token the UI sends with every request: the phone's api has one, since other
    /// apps on the phone can reach its port. `None` on desktop.
    pub token: Option<String>,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Another server is in use: nothing runs here.
    Off,
    Starting,
    Ready,
    Failed,
}

/// Where the app's backend runs, as the learner chose in Settings → Backend.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Choice {
    ThisComputer,
    /// The phone app's api, running inside the app.
    ThisPhone,
    AnotherServer,
}

#[cfg(test)]
#[path = "tests/state.rs"]
mod tests;
