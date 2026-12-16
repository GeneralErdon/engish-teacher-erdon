//! The port for this computer's hardware, for the first-run screen's report.

use std::io;
use std::path::Path;

use async_trait::async_trait;
use vt_contracts::local::GpuInfo;

#[async_trait]
pub trait SystemProbe: Send + Sync {
    /// The GPUs the engines can use; none when they cannot be read. Never fails.
    async fn gpus(&self) -> Vec<GpuInfo>;

    /// `(total, available)` memory in MiB. Blocking: the services call it on `spawn_blocking`.
    fn ram_mb(&self) -> (i64, i64);

    /// The free space under `path`, in MiB. Blocking.
    ///
    /// # Errors
    /// The space cannot be read.
    fn disk_free_mb(&self, path: &Path) -> io::Result<i64>;
}
