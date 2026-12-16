//! Ports for the engines of local mode: starting a process, and asking whether it answers.

use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;

/// A started engine. Stopping one that has already exited does nothing. Dropping the last
/// `Arc<dyn EngineProcess>` kills it.
#[async_trait]
pub trait EngineProcess: Send + Sync {
    fn pid(&self) -> u32;

    /// Its exit status once it has exited, as Python's `returncode`: the code; minus the signal
    /// number when a Unix process was killed by a signal; the unsigned `DWORD` on Windows. Any
    /// number of callers may await it.
    async fn wait(&self) -> i64;

    /// Ask it to stop. Does nothing once it has exited.
    fn terminate(&self);

    /// Does nothing once it has exited.
    fn kill(&self);
}

/// An engine that could not start. Its text is what the engine's status shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchError(pub String);

impl std::fmt::Display for LaunchError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for LaunchError {}

#[async_trait]
pub trait ProcessLauncher: Send + Sync {
    /// Start `argv` in `cwd` (default: the api's), with its output appended to `log_file` and
    /// `env` added to its environment. It never outlives the api.
    ///
    /// # Errors
    /// It cannot start.
    async fn start(
        &self,
        argv: &[OsString],
        log_file: &Path,
        env: &[(String, String)],
        cwd: Option<&Path>,
    ) -> Result<Arc<dyn EngineProcess>, LaunchError>;
}

#[async_trait]
pub trait HealthProbe: Send + Sync {
    /// Whether `GET url` answers 200; never fails.
    async fn healthy(&self, url: &str, key: Option<&str>) -> bool;
}

/// The engine supervisor as the local-mode services see it.
#[async_trait]
pub trait Engines: Send + Sync {
    /// The installed or selected models changed: restart what serves them, only if it must.
    async fn models_changed(&self);

    /// The router, then recognition.
    fn status(&self) -> Vec<vt_contracts::local::EngineStatus>;
}
