//! The hardware probe on the pinned `llama-server` (spec: "The hardware report"; Task 8 ruling):
//! a port of the Python suite's `engines/test_hardware_probe.py`. The GPUs `GET /v1/system`
//! reports are the devices this engine build lists, and where its Vulkan backend prints the
//! `uma` flag, the flag decides "integrated", never the memory heuristic.
//!
//! On the maintainer's laptop (Intel Lunar Lake) that is `Vulkan0`, integrated (`uma: 1`). A CI
//! runner may have no Vulkan device at all; then both sides list none.
//!
//! Python made the heuristic wrong (a monkeypatch) so that only the flag could be right; Rust
//! cannot swap `is_integrated`, so a flagged device is checked against its flag, and an
//! unflagged one against the heuristic.

mod engines_support;

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use engines_support::{kill_process, llama_server, serial};
use vt_api::adapters::local_processes::Spawner;
use vt_api::adapters::system_probe::LocalSystemProbe;
use vt_api::domain::engines::{is_integrated, parse_devices, parse_uma};
use vt_api::ports::system::SystemProbe as _;

const LIST_TIMEOUT: Duration = Duration::from_secs(60);

/// The engine's own answer, asked as the ruling says: verbose first, since `--list-devices`
/// lists and exits as soon as it is parsed. Its stdout, then its stderr (Python merged them;
/// both are parsed line by line).
fn list_devices(llama_server: &Path) -> String {
    let child = Command::new(llama_server)
        .args(["--verbose", "--list-devices"])
        .env_clear()
        .envs(std::env::vars_os().filter(|(name, _)| {
            !name
                .to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("LLAMA_")
        }))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("llama-server starts");
    let pid = child.id();
    // Both pipes drained while it runs, on a thread of their own, so the wait has a deadline.
    let (sender, finished) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(child.wait_with_output());
    });
    let Ok(output) = finished.recv_timeout(LIST_TIMEOUT) else {
        kill_process(pid);
        panic!("llama-server --list-devices still runs after {LIST_TIMEOUT:?}");
    };
    let output = output.expect("its output");
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "{}:\n{text}", output.status);
    text
}

/// The contract the probe relies on: if a later pin stops printing it, the recommendation falls
/// back to the heuristic without anyone noticing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn the_engine_prints_a_uma_flag_for_each_vulkan_device() {
    let _serial = serial().await;
    let Some(llama) = llama_server() else { return };
    let text = list_devices(&llama);
    let uma = parse_uma(&text);

    let unflagged: Vec<String> = parse_devices(&text)
        .into_iter()
        .map(|device| device.device_id)
        .filter(|id| id.starts_with("Vulkan") && !uma.contains_key(id))
        .collect();

    assert!(
        unflagged.is_empty(),
        "{unflagged:?} without a uma flag:\n{text}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the pinned engines"]
async fn the_probe_reports_the_engine_devices_by_their_uma_flag() {
    let _serial = serial().await;
    let Some(llama) = llama_server() else { return };
    let text = list_devices(&llama);
    let devices = parse_devices(&text);
    let uma = parse_uma(&text);
    let probe = LocalSystemProbe::new(llama, Spawner::new(tokio::runtime::Handle::current()));

    let gpus = probe.gpus().await;

    let reported: Vec<(&str, i64)> = gpus
        .iter()
        .map(|gpu| (gpu.name.as_str(), gpu.total_mb))
        .collect();
    let listed: Vec<(&str, i64)> = devices
        .iter()
        .map(|device| (device.name.as_str(), device.total_mb))
        .collect();
    assert_eq!(reported, listed, "{text}");
    let ram_total = probe.ram_mb().0;
    for (gpu, device) in gpus.iter().zip(&devices) {
        let expected = uma
            .get(&device.device_id)
            .copied()
            .unwrap_or_else(|| is_integrated(device, ram_total));
        assert_eq!(
            gpu.integrated, expected,
            "{gpu:?} ({}):\n{text}",
            device.device_id
        );
    }
    // The maintainer's laptop: uma: 1.
    let lunar_lake: Vec<_> = gpus
        .iter()
        .filter(|gpu| gpu.name.starts_with("Intel(R) Graphics (LNL)"))
        .collect();
    assert!(
        lunar_lake.iter().all(|gpu| gpu.integrated),
        "{lunar_lake:?}"
    );
}
