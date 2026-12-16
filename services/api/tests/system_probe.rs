//! `LocalSystemProbe` (`vt_api::adapters::system_probe`): the hardware of the computer the
//! all-in-one app runs on, for the first-run screen's report.
//!
//! The GPUs are exactly the devices the engine will use: `<llama-server> --verbose
//! --list-devices`, where b12556 prints `Vulkan0: <name> (<total> MiB, <free> MiB free)` on
//! stdout and, on stderr at debug level, `ggml_vulkan`'s `uma` flag. A GPU is integrated by that
//! flag; with no flag printed for it, by the `is_integrated` heuristic against the RAM.
//!
//! **The order of the arguments matters.** `--list-devices` lists and exits as soon as it is
//! read, so a verbosity flag after it is never seen. The fake does the same.
//!
//! The tests translate `tests/unit/test_system_probe.py`. Its fake `llama-server` was a Python
//! script; here it is `vt-fake-engine` linked under that name
//! (`tests/fake_engine/fake_engine.rs`), which records its arguments, its environment and its
//! pid beside itself, and prints the recorded b12556 output or what a `fake.json` beside it
//! says. The probe never fails: a binary that is missing, cannot run, fails, prints nothing
//! useful, or hangs past the timeout (killed) gives no GPUs, and a warning in the log (its
//! wording is not pinned).
//!
//! Added to Python's: output that is not text, a lot of output on both streams, a call dropped
//! mid-wait and an api killed mid-wait (Review Focus 4), and the probe's own process getting
//! neither a `LLAMA_*` variable nor the api's stdin. The last three run the fake as a stand-in
//! api, a real process whose environment, stdin and death the test controls.

mod fake_engine;
mod support;

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::runtime::Handle;
use tokio::time::timeout;
use vt_api::adapters::local_processes::Spawner;
use vt_api::adapters::system_probe::{LIST_DEVICES_TIMEOUT_S, LocalSystemProbe};
use vt_api::ports::system::SystemProbe as _;
use vt_contracts::local::GpuInfo;

use fake_engine::{
    DIE_WITHIN, StandIn, WAIT, eventually, eventually_async, llama_server, llama_server_argv,
    llama_server_environment, running_as, stop_strays,
};

/// How long a probe of a fake that answers at once may take.
const REAL_TIMEOUT: Duration = Duration::from_secs(20);

const LUNAR_LAKE_DEVICE: &str = "  Vulkan0: Intel(R) Graphics (LNL) (23699 MiB, 15088 MiB free)\n";
/// More than half of any computer's RAM: the heuristic calls such a GPU integrated.
const HUGE_MB: i64 = 10_000_000;
/// Less than half of any computer's RAM: the heuristic calls such a GPU discrete.
const TINY_MB: i64 = 1024;
const MIB: u64 = 1024 * 1024;

// ---------------------------------------------------------------- helpers

/// The app's data folder, which may hold spaces and accents, and the thread that forks.
struct Bench {
    spawner: Arc<Spawner>,
    folder: TempDir,
}

impl Bench {
    fn new() -> Self {
        Self {
            spawner: Spawner::new(Handle::current()),
            folder: fake_engine::folder(),
        }
    }

    fn engines(&self) -> PathBuf {
        engines_in(self.folder.path())
    }

    fn probe(&self, binary: &Path) -> LocalSystemProbe {
        LocalSystemProbe::new(binary.to_owned(), Arc::clone(&self.spawner))
    }

    /// The GPUs a fake `llama-server` with `config` gives, and what the probe logged.
    async fn gpus(&self, config: Option<&Value>) -> (Vec<GpuInfo>, support::Logs) {
        let binary = llama_server(&self.engines(), config);
        self.gpus_of(&binary).await
    }

    async fn gpus_of(&self, binary: &Path) -> (Vec<GpuInfo>, support::Logs) {
        let probe = self.probe(binary);
        timeout(REAL_TIMEOUT, support::capture(probe.gpus()))
            .await
            .expect("the probe answers in time")
    }
}

fn engines_in(folder: &Path) -> PathBuf {
    folder
        .join("José Pérez")
        .join("voice tutor")
        .join("engines")
        .join("llama")
}

fn device(index: u32, name: &str, total_mb: i64, free_mb: i64) -> String {
    format!("  Vulkan{index}: {name} ({total_mb} MiB, {free_mb} MiB free)\n")
}

fn uma(index: u32, name: &str, uma: u8) -> String {
    format!(
        "0.00.055.654 D ggml_vulkan: {index} = {name} (Mesa driver) | uma: {uma} | rebar: 1 \
         | fp16: 1\n"
    )
}

fn lunar_lake() -> GpuInfo {
    GpuInfo {
        name: "Intel(R) Graphics (LNL)".to_owned(),
        total_mb: 23699,
        free_mb: 15088,
        integrated: true,
    }
}

/// A fake that lists the Lunar Lake GPU, then hangs for a minute.
fn hanging() -> Value {
    json!({"stdout": LUNAR_LAKE_DEVICE, "sleep_s": 60})
}

/// Whether one GPU of `total_mb`, with `uma_line` on stderr, is read as integrated.
async fn integrated(total_mb: i64, uma_line: &str) -> Vec<bool> {
    let bench = Bench::new();
    let config = json!({
        "stdout": device(0, "GPU", total_mb, 512),
        "verbose_stderr": uma_line,
    });
    let (gpus, _) = bench.gpus(Some(&config)).await;
    gpus.iter().map(|gpu| gpu.integrated).collect()
}

// ---------------------------------------------------------------- the GPUs

/// The recorded b12556 output, which the fake prints for `--verbose --list-devices` only.
#[tokio::test]
async fn system_probe_reads_the_devices_and_the_uma_flag() {
    let bench = Bench::new();

    let (gpus, logs) = bench.gpus(None).await;

    assert_eq!(gpus, [lunar_lake()]);
    assert_eq!(logs.warnings(), [], "nothing went wrong");
}

/// Else the `uma` flag is never printed, and a 16 GB discrete card in a 32 GB PC is capped as an
/// integrated one by the heuristic.
#[tokio::test]
async fn system_probe_asks_for_verbose_before_list_devices() {
    let bench = Bench::new();

    bench.gpus(None).await;

    assert_eq!(
        llama_server_argv(&bench.engines()),
        ["--verbose", "--list-devices"]
    );
}

#[tokio::test]
async fn system_probe_the_uma_flag_wins_over_the_heuristic() {
    assert_eq!(
        integrated(TINY_MB, &uma(0, "GPU", 1)).await,
        [true],
        "uma: 1 beats a small total"
    );
    assert_eq!(
        integrated(HUGE_MB, &uma(0, "GPU", 0)).await,
        [false],
        "uma: 0 beats a large total"
    );
}

#[tokio::test]
async fn no_uma_line_falls_back_to_the_heuristic() {
    assert_eq!(
        integrated(HUGE_MB, "").await,
        [true],
        "no flag: the heuristic says integrated"
    );
    assert_eq!(
        integrated(TINY_MB, "").await,
        [false],
        "no flag: the heuristic says discrete"
    );
}

/// Two GPUs, a flag for the second only: the first falls back to the heuristic.
#[tokio::test]
async fn system_probe_matches_each_flag_to_its_device() {
    let bench = Bench::new();
    let config = json!({
        "stdout": format!(
            "Available devices:\n{}{}",
            device(0, "NVIDIA GeForce RTX 4070", TINY_MB, 900),
            device(1, "AMD Radeon(TM) 780M Graphics", TINY_MB, 800),
        ),
        "verbose_stderr": uma(1, "AMD Radeon(TM) 780M Graphics", 1),
    });

    let (gpus, _) = bench.gpus(Some(&config)).await;

    assert_eq!(
        gpus,
        [
            GpuInfo {
                name: "NVIDIA GeForce RTX 4070".to_owned(),
                total_mb: TINY_MB,
                free_mb: 900,
                integrated: false,
            },
            GpuInfo {
                name: "AMD Radeon(TM) 780M Graphics".to_owned(),
                total_mb: TINY_MB,
                free_mb: 800,
                integrated: true,
            },
        ]
    );
}

#[tokio::test]
async fn system_probe_without_gpus() {
    let bench = Bench::new();

    let (gpus, logs) = bench
        .gpus(Some(&json!({"stdout": "Available devices:\n"})))
        .await;

    assert_eq!(gpus, []);
    assert_eq!(
        logs.warnings(),
        [],
        "a computer without a GPU is no failure"
    );
}

/// Output that is not text, and text that lists nothing.
#[tokio::test]
async fn garbage_output_gives_no_gpu() {
    let bench = Bench::new();
    let config = json!({
        "stdout": "Vulkan0: (MiB, MiB free)\nVulkan: nothing (1 MiB)\n\u{0}\u{1b}[0m\n",
        "stdout_bytes": [0xff, 0xfe, 0x00, 0xc3, 0x28, 0x0a, 0x80, 0x0a],
        "verbose_stderr": "ggml_vulkan: uma: maybe\n| uma: 1 |\n",
    });

    let (gpus, _) = bench.gpus(Some(&config)).await;

    assert_eq!(gpus, []);
}

/// The output is read as UTF-8 with replacement: bytes that are not text do not hide the
/// devices listed beside them.
#[tokio::test]
async fn bytes_that_are_not_text_do_not_hide_the_devices() {
    let bench = Bench::new();
    let mut bytes = vec![0xff_u8, 0xfe, 0x0a];
    bytes.extend_from_slice(LUNAR_LAKE_DEVICE.as_bytes());
    bytes.extend_from_slice(&[0xc3, 0x28, 0x0a]);
    let config = json!({
        "stdout_bytes": bytes,
        "verbose_stderr": uma(0, "Intel(R) Graphics (LNL)", 1),
    });

    let (gpus, _) = bench.gpus(Some(&config)).await;

    assert_eq!(gpus, [lunar_lake()]);
}

/// stdout and stderr are read together: a `llama-server` that fills one pipe before it writes
/// to the other is not left waiting for a reader (it would then hang until the timeout, and
/// list nothing).
#[tokio::test]
async fn a_lot_of_output_on_both_streams_is_read() {
    let bench = Bench::new();
    let noise = "load_backend: nothing to see here\n".repeat(8 * 1024);
    let config = json!({
        "stderr_noise_kib": 512,
        "verbose_stderr": uma(0, "Intel(R) Graphics (LNL)", 1),
        "stdout": format!("{noise}{LUNAR_LAKE_DEVICE}{noise}"),
    });
    let started = Instant::now();

    let (gpus, _) = bench.gpus(Some(&config)).await;

    assert_eq!(gpus, [lunar_lake()]);
    assert!(started.elapsed() < Duration::from_secs(8), "it waited");
}

/// The first-run screen and Settings may ask at the same moment.
#[tokio::test]
async fn two_calls_at_once_both_answer() {
    let bench = Bench::new();
    let binary = llama_server(&bench.engines(), None);
    let probe = bench.probe(&binary);

    let (first, second) = timeout(REAL_TIMEOUT, async {
        tokio::join!(probe.gpus(), probe.gpus())
    })
    .await
    .expect("both answer in time");

    assert_eq!(first, [lunar_lake()]);
    assert_eq!(second, [lunar_lake()]);
}

// ---------------------------------------------------------------- failures

#[tokio::test]
async fn system_probe_with_a_missing_binary_gives_no_gpus() {
    let bench = Bench::new();

    let (gpus, logs) = bench.gpus_of(&bench.engines().join("llama-server")).await;

    assert_eq!(gpus, []);
    assert!(!logs.warnings().is_empty(), "a warning says why");
}

/// A lost exec bit (or an antivirus quarantine).
#[cfg(unix)]
#[tokio::test]
async fn system_probe_with_a_binary_that_cannot_run_gives_no_gpus() {
    use std::os::unix::fs::PermissionsExt as _;

    let bench = Bench::new();
    fs::create_dir_all(bench.engines()).expect("the engines' folder");
    // A file of its own: the placed fake is a hard link, whose mode is the fake's.
    let binary = bench.engines().join("llama-server");
    fs::write(
        &binary,
        "#!/bin/sh\necho '  Vulkan0: GPU (1024 MiB, 512 MiB free)'\n",
    )
    .expect("the file");
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o644)).expect("no exec bit");

    let (gpus, logs) = bench.gpus_of(&binary).await;

    assert_eq!(gpus, []);
    assert!(!logs.warnings().is_empty(), "a warning says why");
}

#[tokio::test]
async fn system_probe_with_a_binary_that_fails_gives_no_gpus() {
    let bench = Bench::new();
    let config = json!({
        "stdout": "error while loading shared libraries: libgomp.so.1\n",
        "exit_code": 127,
    });

    let (gpus, logs) = bench.gpus(Some(&config)).await;

    assert_eq!(gpus, []);
    assert!(!logs.warnings().is_empty(), "a warning says why");
}

/// A run that failed lists nothing, whatever it printed first.
#[tokio::test]
async fn a_failed_run_that_listed_devices_gives_no_gpus() {
    let bench = Bench::new();
    let config = json!({
        "stdout": LUNAR_LAKE_DEVICE,
        "verbose_stderr": uma(0, "Intel(R) Graphics (LNL)", 1),
        "exit_code": 1,
    });

    let (gpus, logs) = bench.gpus(Some(&config)).await;

    assert_eq!(gpus, []);
    assert!(!logs.warnings().is_empty(), "a warning says why");
}

#[test]
fn list_devices_gets_ten_seconds() {
    assert!((LIST_DEVICES_TIMEOUT_S - 10.0).abs() < f64::EPSILON);
}

/// `--list-devices` gets 10 s (1 s here). Past that the probe gives no GPUs, and the process is
/// killed: nothing the api starts outlives it.
#[tokio::test]
async fn system_probe_cuts_a_binary_that_hangs() {
    let bench = Bench::new();
    let binary = llama_server(&bench.engines(), Some(&hanging()));
    let probe = LocalSystemProbe::with_timeout(
        binary.clone(),
        Arc::clone(&bench.spawner),
        Duration::from_secs(1),
    );
    let started = Instant::now();

    let (gpus, logs) = timeout(REAL_TIMEOUT, support::capture(probe.gpus()))
        .await
        .expect("the probe answers in time");

    let took = started.elapsed();
    assert_eq!(gpus, []);
    assert!(
        Duration::from_millis(900) <= took && took < Duration::from_secs(8),
        "{took:?}"
    );
    assert!(!logs.warnings().is_empty(), "a warning says why");
    let gone = eventually_async(DIE_WITHIN, || running_as(&binary).is_empty()).await;
    stop_strays(&binary);
    assert!(gone, "the hung llama-server still runs");
}

/// Review Focus 4: a `/v1/system` request dropped while the probe waits. The hung
/// `llama-server` is gone.
#[tokio::test]
async fn a_dropped_gpus_call_leaves_no_process() {
    let bench = Bench::new();
    let binary = llama_server(&bench.engines(), Some(&hanging()));
    let probe = bench.probe(&binary);

    tokio::select! {
        gpus = probe.gpus() => panic!("a hung llama-server answered: {gpus:?}"),
        runs = eventually_async(WAIT, || !running_as(&binary).is_empty()) => {
            assert!(runs, "the probe starts llama-server");
        }
    }
    // The call is dropped here, mid-wait.

    let gone = eventually_async(DIE_WITHIN, || running_as(&binary).is_empty()).await;
    stop_strays(&binary);
    assert!(gone, "the hung llama-server still runs");
}

/// The probe still works after a call was dropped.
#[tokio::test]
async fn a_call_after_a_dropped_one_answers() {
    let bench = Bench::new();
    let binary = llama_server(&bench.engines(), Some(&hanging()));
    let probe = bench.probe(&binary);
    let dropped = timeout(Duration::from_millis(200), probe.gpus()).await;
    assert!(dropped.is_err(), "a hung llama-server answered");
    fs::write(
        bench.engines().join("fake.json"),
        json!({"stdout": LUNAR_LAKE_DEVICE, "verbose_stderr": uma(0, "GPU", 0)}).to_string(),
    )
    .expect("fake.json");

    let gpus = timeout(REAL_TIMEOUT, probe.gpus())
        .await
        .expect("the probe answers in time");

    assert_eq!(
        gpus,
        [GpuInfo {
            integrated: false,
            ..lunar_lake()
        }]
    );
    stop_strays(&binary);
}

// ---------------------------------------------------------------- through a stand-in api

/// Review Focus 4: the api dies while the probe waits. The hung `llama-server` goes with it:
/// the death signal on Linux, the kill-on-close job on Windows.
fn assert_no_list_devices_process_outlives(end: fn(&mut StandIn)) {
    let folder = fake_engine::folder();
    let binary = llama_server(&engines_in(folder.path()), Some(&hanging()));
    let mut api = StandIn::start("api-probe", &[binary.clone().into_os_string()], &[]);
    eventually(WAIT, || !running_as(&binary).is_empty() || api.has_ended());
    assert!(
        !running_as(&binary).is_empty(),
        "the stand-in api started no llama-server:\n{}",
        api.stderr()
    );

    end(&mut api);
    assert!(api.ended(WAIT).is_some(), "the stand-in api ends");

    let gone = eventually(DIE_WITHIN, || running_as(&binary).is_empty());
    stop_strays(&binary);
    assert!(gone, "the hung llama-server outlived the api");
}

#[cfg(any(target_os = "linux", windows))]
#[test]
fn a_killed_api_leaves_no_list_devices_process() {
    assert_no_list_devices_process_outlives(StandIn::kill);
}

#[cfg(any(target_os = "linux", windows))]
#[test]
fn an_api_that_exits_leaves_no_list_devices_process() {
    assert_no_list_devices_process_outlives(StandIn::close_stdin);
}

/// The GPUs a stand-in api prints once its probe has them.
fn gpus_from(api: &mut StandIn) -> Vec<GpuInfo> {
    let Some(line) = api.line(REAL_TIMEOUT) else {
        let status = api.ended(Duration::from_secs(1));
        panic!(
            "the stand-in api listed no GPU ({status:?}):\n{}",
            api.stderr()
        );
    };
    serde_json::from_str(&line).expect("the GPUs")
}

/// `LLAMA_*` variables set llama-server's options: none of the api's reaches the probe's
/// process, whatever its case, and the rest does.
#[test]
fn the_list_devices_process_gets_no_llama_variable() {
    let folder = fake_engine::folder();
    let engines = engines_in(folder.path());
    let binary = llama_server(&engines, None);
    let mut api = StandIn::start(
        "api-probe",
        &[binary.into_os_string()],
        &[
            ("LLAMA_ARG_N_GPU_LAYERS", "0"),
            ("LLAMA_API_KEY", "a key the api was started with"),
            ("LLAMA_CACHE", "/home/someone/.cache/llama.cpp"),
            ("llama_log_verbosity", "0"),
            ("VOICE_TUTOR_TEST_INHERITED", "kept"),
        ],
    );

    let gpus = gpus_from(&mut api);

    assert_eq!(gpus, [lunar_lake()]);
    let environment = llama_server_environment(&engines);
    let llama: Vec<&String> = environment
        .keys()
        .filter(|name| name.to_uppercase().starts_with("LLAMA_"))
        .collect();
    assert_eq!(llama, [] as [&String; 0]);
    assert_eq!(environment["VOICE_TUTOR_TEST_INHERITED"], "kept");
}

/// The probe's process never shares the api's stdin, the desktop app's lifeline: a
/// `llama-server` that reads its stdin finds it empty, instead of waiting on a pipe the app
/// holds open.
#[test]
fn the_list_devices_process_reads_nothing_from_stdin() {
    let folder = fake_engine::folder();
    let config = json!({
        "read_stdin": true,
        "stdout": LUNAR_LAKE_DEVICE,
        "verbose_stderr": uma(0, "Intel(R) Graphics (LNL)", 1),
    });
    let binary = llama_server(&engines_in(folder.path()), Some(&config));
    let mut api = StandIn::start("api-probe", &[OsString::from(&binary)], &[]);
    api.write(b"the desktop app's line\n");
    let started = Instant::now();

    let gpus = gpus_from(&mut api);

    assert_eq!(gpus, [lunar_lake()]);
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "it waited on the api's stdin until the timeout"
    );
    stop_strays(&binary);
}

// ---------------------------------------------------------------- memory and disk

#[tokio::test]
async fn system_probe_ram() {
    let bench = Bench::new();
    let probe = bench.probe(&bench.engines().join("llama-server"));

    let (total, available) = probe.ram_mb();

    assert!(total > 0);
    assert!(
        0 < available && available <= total,
        "{available} of {total}"
    );
    if let Ok(meminfo) = fs::read_to_string("/proc/meminfo") {
        let total_kib: i64 = meminfo
            .lines()
            .find_map(|line| line.strip_prefix("MemTotal:"))
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|value| value.parse().ok())
            .expect("MemTotal");
        assert_eq!(total, total_kib / 1024, "kB to MiB, rounded down");
    }
}

#[tokio::test]
async fn system_probe_disk() {
    let bench = Bench::new();
    let models = bench.folder.path().join("José Pérez").join("models");
    fs::create_dir_all(&models).expect("the models' folder");
    let probe = bench.probe(&bench.engines().join("llama-server"));

    let free_mb = probe.disk_free_mb(&models).expect("the free space");

    let free = fs4::available_space(&models).expect("the free space");
    let expected = i64::try_from(free / MIB).expect("MiB");
    assert!(free_mb > 0);
    // Other programs write meanwhile.
    assert!((free_mb - expected).abs() <= 256, "{free_mb} of {expected}");
}

/// As Python's `shutil.disk_usage` of a folder that is not there: an error, for the service to
/// answer with.
#[tokio::test]
async fn system_probe_disk_of_a_missing_folder_is_an_error() {
    let bench = Bench::new();
    let probe = bench.probe(&bench.engines().join("llama-server"));

    let free = probe.disk_free_mb(&bench.folder.path().join("gone"));

    assert!(free.is_err(), "{free:?}");
}
