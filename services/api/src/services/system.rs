//! This computer, for the first-run screen: its GPUs, memory and disk, the chat model they
//! recommend, and the engines' state.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use vt_contracts::local::SystemReport;

use crate::domain::local_models::LOCAL_CHAT;
use crate::domain::recommend::recommend;
use crate::ports::engines::Engines;
use crate::ports::system::SystemProbe;

pub struct SystemService {
    probe: Arc<dyn SystemProbe>,
    engines: Arc<dyn Engines>,
    models_dir: PathBuf,
}

impl SystemService {
    #[must_use]
    pub fn new(
        probe: Arc<dyn SystemProbe>,
        engines: Arc<dyn Engines>,
        models_dir: PathBuf,
    ) -> Self {
        Self {
            probe,
            engines,
            models_dir,
        }
    }

    /// # Errors
    /// The disk's free space cannot be read.
    pub async fn report(&self) -> io::Result<SystemReport> {
        let gpus = self.probe.gpus().await;
        let probe = Arc::clone(&self.probe);
        let (ram_total_mb, ram_available_mb) = tokio::task::spawn_blocking(move || probe.ram_mb())
            .await
            .map_err(io::Error::other)?;
        let disk_free_mb = self.disk_free_mb().await?;
        Ok(SystemReport {
            recommendation: recommend(&gpus, &LOCAL_CHAT),
            gpus,
            ram_total_mb,
            ram_available_mb,
            disk_free_mb,
            engines: self.engines.status(),
        })
    }

    /// The free space on the models folder, in MiB.
    ///
    /// # Errors
    /// The space cannot be read.
    pub async fn disk_free_mb(&self) -> io::Result<i64> {
        let (probe, folder) = (Arc::clone(&self.probe), self.models_dir.clone());
        tokio::task::spawn_blocking(move || probe.disk_free_mb(&folder))
            .await
            .map_err(io::Error::other)?
    }
}
