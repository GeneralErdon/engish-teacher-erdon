//! This computer's hardware, for the first-run screen: the GPUs `llama-server --list-devices`
//! reports, the memory, and the free disk space.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncReadExt};
use vt_contracts::local::GpuInfo;

use crate::adapters::local_processes::{Spawner, bound_command, return_code, without_llama};
use crate::domain::engines::{is_integrated, parse_devices, parse_uma};
use crate::ports::system::SystemProbe;

/// How long `llama-server --list-devices` may take.
pub const LIST_DEVICES_TIMEOUT_S: f64 = 10.0;

const MIB: u64 = 1024 * 1024;

pub struct LocalSystemProbe {
    llama_server: PathBuf,
    spawner: Arc<Spawner>,
    timeout: Duration,
}

impl LocalSystemProbe {
    #[must_use]
    pub fn new(llama_server: PathBuf, spawner: Arc<Spawner>) -> Self {
        Self::with_timeout(
            llama_server,
            spawner,
            Duration::from_secs_f64(LIST_DEVICES_TIMEOUT_S),
        )
    }

    /// For tests: another timeout for `--list-devices`.
    #[must_use]
    pub fn with_timeout(llama_server: PathBuf, spawner: Arc<Spawner>, timeout: Duration) -> Self {
        Self {
            llama_server,
            spawner,
            timeout,
        }
    }

    /// What `--list-devices` printed, or `None` with a warning when it could not say. Dropped
    /// mid-wait, the process is killed with its handle.
    async fn list_devices(&self) -> Option<String> {
        let binary = self.llama_server.display();
        // `--verbose` first: `--list-devices` exits as soon as it is read.
        let command = bound_command(self.llama_server.as_os_str(), |command| {
            command
                .args(["--verbose", "--list-devices"])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .env_clear()
                .envs(without_llama(std::env::vars_os()));
        });
        let mut child = match self.spawner.spawn(command).await {
            Ok(child) => child,
            Err(error) => {
                tracing::warn!("Could not list the GPUs with {binary}: {error}");
                return None;
            }
        };
        let (stdout, stderr) = (child.stdout().take(), child.stderr().take());
        let finished = tokio::time::timeout(self.timeout, async {
            // Both pipes are drained while it runs, so neither can fill and block it.
            let (stdout, stderr, status) =
                tokio::join!(read_all(stdout), read_all(stderr), child.wait());
            (stdout, stderr, status)
        })
        .await;
        let Ok((stdout, stderr, status)) = finished else {
            tracing::warn!("{binary} --list-devices did not finish: no GPU listed");
            let _ = Box::into_pin(child.kill()).await;
            return None;
        };
        match status {
            Ok(status) if status.success() => Some(format!("{stdout}\n{stderr}")),
            Ok(status) => {
                let code = return_code(status);
                tracing::warn!("{binary} --list-devices exited with {code}");
                None
            }
            Err(error) => {
                tracing::warn!("Could not list the GPUs with {binary}: {error}");
                None
            }
        }
    }
}

/// Everything a pipe gives, as text: an engine's bytes that are not UTF-8 are replaced.
async fn read_all(pipe: Option<impl AsyncRead + Unpin>) -> String {
    let mut bytes = Vec::new();
    if let Some(mut pipe) = pipe {
        // What was read before a failure is still worth parsing.
        let _ = pipe.read_to_end(&mut bytes).await;
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// `MemTotal` and `MemAvailable` of `/proc/meminfo`, in MiB.
#[cfg(not(windows))]
fn meminfo() -> Option<(i64, i64)> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let value = |wanted: &str| {
        text.lines().find_map(|line| {
            let (key, rest) = line.split_once(':')?;
            let kilobytes: i64 = (key == wanted)
                .then(|| rest.split_whitespace().next())??
                .parse()
                .ok()?;
            Some(kilobytes / 1024)
        })
    };
    let total = value("MemTotal")?;
    Some((total, value("MemAvailable").unwrap_or(total)))
}

#[cfg(windows)]
fn meminfo() -> Option<(i64, i64)> {
    None
}

#[async_trait]
impl SystemProbe for LocalSystemProbe {
    async fn gpus(&self) -> Vec<GpuInfo> {
        let Some(text) = self.list_devices().await else {
            return Vec::new();
        };
        let uma = parse_uma(&text);
        let ram_total = self.ram_mb().0;
        parse_devices(&text)
            .into_iter()
            .map(|device| GpuInfo {
                integrated: uma
                    .get(&device.device_id)
                    .copied()
                    .unwrap_or_else(|| is_integrated(&device, ram_total)),
                name: device.name,
                total_mb: device.total_mb,
                free_mb: device.free_mb,
            })
            .collect()
    }

    fn ram_mb(&self) -> (i64, i64) {
        let megabytes = |value: u64| i64::try_from(value).unwrap_or(i64::MAX);
        meminfo()
            .or_else(|| {
                vt_os::physical_memory_mb()
                    .map(|(total, available)| (megabytes(total), megabytes(available)))
            })
            .unwrap_or((0, 0))
    }

    fn disk_free_mb(&self, path: &Path) -> io::Result<i64> {
        let free = fs4::available_space(path)? / MIB;
        Ok(i64::try_from(free).unwrap_or(i64::MAX))
    }
}
