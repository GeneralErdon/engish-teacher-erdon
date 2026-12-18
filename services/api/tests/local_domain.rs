//! Local mode's pure rules (`vt_api::domain::{engines, local_models, recommend}`) are the Python
//! api's (`services/api/src/vt_api/domain/{engines,local_models,recommend}.py`).
//!
//! They translate `tests/unit/test_domain_engines.py`, `test_domain_uma.py`,
//! `test_domain_local_models.py` and `test_recommend.py`, and compare with
//! `tests/golden/local_domain.json`, recorded from the Python api by
//! `tests/golden/record_local_domain.py`. The golden holds what an engine or the app reads: the
//! router's preset file and its two refusals, the engines' command lines, the GPUs read from
//! `llama-server --list-devices`, and the recommendation of the first-run screen; and Python's
//! numbers for restarts and giving up.
//!
//! **What is written by hand.** The cases the golden cannot hold, because Rust's answer is a
//! ruling of its own: a device line with a number past `i64`, or with digits beyond ASCII, is
//! skipped. Also one case of each rule spelled out here, so that a reader sees the expected text
//! without opening the golden.
//!
//! **What is not translated.** Python's `_read_preset` tests read the preset back as llama.cpp
//! does: the preset's text is compared whole with Python's here, which those tests passed.
//! `test_an_entry_is_frozen` and the signature check of `test_llama_argv_never_holds_the_key`
//! have no Rust form: a `const` cannot be assigned, and `llama_argv` takes no key. `backoff_s(-1)`
//! cannot be written: the count is unsigned. `test_system_report*` belong to the system service.

use std::collections::{BTreeSet, HashMap};
use std::error::Error;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use vt_api::domain::engines::{
    BACKOFF_S, EngineBinary, FailureWindow, GIVE_UP_FAILURES, GIVE_UP_WINDOW_S, GpuDevice,
    PresetPathError, RouterModel, START_TIMEOUT_S, backoff_s, executable, is_integrated,
    llama_argv, llama_env, parse_devices, parse_uma, router_preset, whisper_argv,
};
use vt_api::domain::local_models::{
    LOCAL_CHAT, LocalChatEntry, MARGIN_MB, chat_single_file_repos, local_chat_entry,
};
use vt_api::domain::recommend::recommend;
use vt_api::domain::speech::{KOKORO_ALIAS, split_model_id};
use vt_contracts::local::{ChatChoice, ChatRecommendation, GpuInfo, LocalTier};
use vt_contracts::validate::Literal;

const GOLDEN: &str = include_str!("golden/local_domain.json");

// ---------------------------------------------------------------- the golden

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Golden {
    constants: Constants,
    backoff_s: Vec<(u32, f64)>,
    failure_window: Vec<WindowScript>,
    router_preset: Vec<PresetCase>,
    llama_argv: Vec<LlamaArgv>,
    whisper_argv: Vec<WhisperArgv>,
    parse_devices: Vec<DevicesCase>,
    parse_uma: Vec<UmaCase>,
    is_integrated: Vec<IntegratedCase>,
    recommend: Vec<RecommendCase>,
    probe: Vec<ProbeCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(non_snake_case, reason = "Python's names for its constants")]
struct Constants {
    BACKOFF_S: Vec<f64>,
    GIVE_UP_FAILURES: usize,
    GIVE_UP_WINDOW_S: f64,
    START_TIMEOUT_S: f64,
    MARGIN_MB: i64,
    LOCAL_CHAT: Vec<Entry>,
    chat_single_file_repos: Vec<String>,
}

/// A `LocalChatEntry`. Its `key` is recorded as `slug`: secret scanners take a `"key"` for one.
#[derive(Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Entry {
    slug: String,
    tier: LocalTier,
    model_id: String,
    alias: String,
    label: String,
    approx_mb: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WindowScript {
    name: String,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Step {
    Record { now: f64 },
    GivenUp { now: f64, expected: bool },
    Reset,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PresetCase {
    name: String,
    models: Vec<Served>,
    ok: Option<String>,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Served {
    alias: String,
    model: String,
    mmproj: Option<String>,
    ctx_size: Option<u32>,
}

impl Served {
    fn router_model(&self) -> RouterModel {
        RouterModel {
            alias: self.alias.clone(),
            model: PathBuf::from(&self.model),
            mmproj: self.mmproj.as_ref().map(PathBuf::from),
            ctx_size: self.ctx_size,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LlamaArgv {
    binary: String,
    port: u16,
    preset: String,
    models_max: u32,
    argv: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WhisperArgv {
    binary: String,
    port: u16,
    model: String,
    argv: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DevicesCase {
    name: String,
    text: String,
    devices: Vec<Listed>,
}

/// Every field of a `GpuDevice`: its `==` leaves `device_id` out.
#[derive(Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Listed {
    name: String,
    total_mb: i64,
    free_mb: i64,
    device_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UmaCase {
    name: String,
    text: String,
    uma: HashMap<String, bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IntegratedCase {
    name: String,
    total_mb: i64,
    ram_total_mb: i64,
    integrated: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecommendCase {
    name: String,
    gpus: Vec<GpuInfo>,
    /// The tiers on offer, by key.
    tiers: Vec<String>,
    recommendation: ChatRecommendation,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProbeCase {
    name: String,
    text: String,
    ram_total_mb: i64,
    gpus: Vec<GpuInfo>,
    recommendation: ChatRecommendation,
}

fn golden() -> Golden {
    serde_json::from_str(GOLDEN).expect("tests/golden/local_domain.json reads")
}

/// Fails with every difference at once, after checking that the golden held `count` cases or more.
fn check(what: &str, count: usize, at_least: usize, failures: &[String]) {
    assert!(
        count >= at_least,
        "{what}: the golden holds {count} cases, fewer than the {at_least} it was recorded with"
    );
    assert!(
        failures.is_empty(),
        "{} of {count} {what} cases differ from Python:\n\n{}",
        failures.len(),
        failures.join("\n\n")
    );
}

fn seconds(left: f64, right: f64) -> bool {
    left.to_bits() == right.to_bits()
}

fn os(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

fn fields(devices: &[GpuDevice]) -> Vec<Listed> {
    devices
        .iter()
        .map(|device| Listed {
            name: device.name.clone(),
            total_mb: device.total_mb,
            free_mb: device.free_mb,
            device_id: device.device_id.clone(),
        })
        .collect()
}

fn device(id: &str, name: &str, total_mb: i64, free_mb: i64) -> Listed {
    Listed {
        name: name.to_owned(),
        total_mb,
        free_mb,
        device_id: id.to_owned(),
    }
}

fn gpu_device(name: &str, total_mb: i64, free_mb: i64, device_id: &str) -> GpuDevice {
    GpuDevice {
        name: name.to_owned(),
        total_mb,
        free_mb,
        device_id: device_id.to_owned(),
    }
}

// ---------------------------------------------------------------- names and numbers

/// `test_lifecycle_numbers`: restarts back off 1, 2, 4, 8, 16, 30 s, and are given up after 5
/// failures in 10 minutes. A start may take 2 minutes (a model loads).
#[test]
fn lifecycle_numbers() {
    assert_eq!(
        BACKOFF_S.map(f64::to_bits),
        [1.0, 2.0, 4.0, 8.0, 16.0, 30.0_f64].map(f64::to_bits)
    );
    assert_eq!(GIVE_UP_FAILURES, 5);
    assert!(seconds(GIVE_UP_WINDOW_S, 600.0), "{GIVE_UP_WINDOW_S}");
    assert!(seconds(START_TIMEOUT_S, 120.0), "{START_TIMEOUT_S}");

    let python = golden().constants;
    assert_eq!(
        BACKOFF_S.map(f64::to_bits).to_vec(),
        python
            .BACKOFF_S
            .iter()
            .map(|s| s.to_bits())
            .collect::<Vec<_>>()
    );
    assert_eq!(GIVE_UP_FAILURES, python.GIVE_UP_FAILURES);
    assert!(seconds(GIVE_UP_WINDOW_S, python.GIVE_UP_WINDOW_S));
    assert!(seconds(START_TIMEOUT_S, python.START_TIMEOUT_S));
}

// ---------------------------------------------------------------- backoff and giving up

#[test]
fn backoff_sequence() {
    let waits: Vec<f64> = (1..8).map(backoff_s).collect();
    assert_eq!(
        waits.iter().map(|s| s.to_bits()).collect::<Vec<_>>(),
        [1.0, 2.0, 4.0, 8.0, 16.0, 30.0, 30.0_f64].map(f64::to_bits)
    );
    assert!(seconds(backoff_s(1000), 30.0));
    assert!(seconds(backoff_s(u32::MAX), 30.0));
}

/// Python's case of `-1` has no unsigned form.
#[test]
fn backoff_before_any_failure_is_the_first_step() {
    assert!(seconds(backoff_s(0), 1.0), "{}", backoff_s(0));
}

#[test]
fn backoff_is_pythons() {
    let cases = golden().backoff_s;
    let failures: Vec<String> = cases
        .iter()
        .filter(|(failures, expected)| !seconds(backoff_s(*failures), *expected))
        .map(|(failures, expected)| {
            format!(
                "backoff_s({failures}): expected {expected}, got {}",
                backoff_s(*failures)
            )
        })
        .collect();
    check("backoff_s", cases.len(), 13, &failures);
}

fn window(times: &[f64]) -> FailureWindow {
    let mut window = FailureWindow::default();
    for now in times {
        window.record(*now);
    }
    window
}

#[test]
fn failure_window_gives_up_after_five_in_ten_minutes() {
    let mut window = FailureWindow::default();
    for now in [0.0, 60.0, 120.0, 180.0] {
        window.record(now);
        assert!(!window.given_up(now), "{now}");
    }

    window.record(240.0);

    assert!(window.given_up(240.0));
    assert!(window.given_up(300.0));
}

#[test]
fn failure_window_needs_the_five_within_ten_minutes() {
    let mut window = window(&[0.0, 150.0, 300.0, 450.0, 601.0]);

    // The first one is more than 10 minutes old.
    assert!(!window.given_up(601.0));

    window.record(610.0);
    // 150 … 610: five within 10 minutes.
    assert!(window.given_up(610.0));
}

#[test]
fn failure_window_forgets_failures_older_than_ten_minutes() {
    let mut window = window(&[0.0, 60.0, 120.0, 180.0, 240.0]);

    // 0 and 60 are more than 10 minutes old by then.
    assert!(!window.given_up(700.0));
    assert!(!window.given_up(10_000.0));
}

#[test]
fn failure_window_reset_starts_over() {
    let mut window = window(&[0.0, 60.0, 120.0, 180.0, 240.0]);

    window.reset();

    assert!(!window.given_up(240.0));
    for now in [250.0, 260.0, 270.0, 280.0] {
        window.record(now);
    }
    // Four since the reset.
    assert!(!window.given_up(280.0));
    window.record(290.0);
    assert!(window.given_up(290.0));
}

/// A failure exactly ten minutes old still counts: Python forgets one only when older.
#[test]
fn a_failure_exactly_ten_minutes_old_still_counts() {
    let mut window = window(&[0.0, 1.0, 2.0, 3.0, 4.0]);

    assert!(window.given_up(600.0));
    assert!(!window.given_up(600.5));
}

#[test]
fn a_new_window_has_not_given_up() {
    let mut window = FailureWindow::default();

    assert!(!window.given_up(0.0));
    window.reset();
    assert!(!window.given_up(1e12));
}

/// The scripts of `record`, `given_up` and `reset`, each on one window.
#[test]
fn failure_windows_are_pythons() {
    let scripts = golden().failure_window;
    let mut failures = Vec::new();
    let mut answers = 0;
    for script in &scripts {
        let mut window = FailureWindow::default();
        for (index, step) in script.steps.iter().enumerate() {
            match step {
                Step::Record { now } => window.record(*now),
                Step::Reset => window.reset(),
                Step::GivenUp { now, expected } => {
                    answers += 1;
                    let actual = window.given_up(*now);
                    if actual != *expected {
                        failures.push(format!(
                            "{} / step {index}: given_up({now}) is {actual}, Python's {expected}",
                            script.name
                        ));
                    }
                }
            }
        }
    }
    check("failure window", scripts.len(), 10, &failures);
    assert!(answers >= 30, "only {answers} answers were recorded");
}

// ---------------------------------------------------------------- binaries

/// Each engine in its own folder: the two `ggml` copies share file names, not versions.
#[test]
fn executable_names() {
    let engines_dir = Path::new("/tmp/José Pérez/voice tutor/engines");
    for (engine, windows, folder, file) in [
        (EngineBinary::Llama, false, "llama", "llama-server"),
        (EngineBinary::Whisper, false, "whisper", "whisper-server"),
        (EngineBinary::Llama, true, "llama", "llama-server.exe"),
        (EngineBinary::Whisper, true, "whisper", "whisper-server.exe"),
    ] {
        assert_eq!(
            executable(engines_dir, engine, windows),
            engines_dir.join(folder).join(file),
            "{engine:?}, windows: {windows}"
        );
    }
}

/// The folder is taken as it is given: relative, or empty.
#[test]
fn executable_keeps_the_folder_it_is_given() {
    assert_eq!(
        executable(Path::new("engines"), EngineBinary::Llama, false),
        Path::new("engines").join("llama").join("llama-server")
    );
    assert_eq!(
        executable(Path::new(""), EngineBinary::Whisper, true),
        Path::new("whisper").join("whisper-server.exe")
    );
}

// ---------------------------------------------------------------- the router's preset

const WINDOWS_DATA: &str = r"C:\Users\José Pérez\AppData\Roaming\voice-tutor";
const LINUX_DATA: &str = "/home/josé pérez/.local/share/voice-tutor";

fn kokoro() -> RouterModel {
    let snapshot =
        format!(r"{WINDOWS_DATA}\models\models--ggml-org--Kokoro-82M-GGUF\snapshots\0a1b");
    RouterModel {
        alias: "kokoro".to_owned(),
        model: PathBuf::from(format!(r"{snapshot}\Kokoro-82M-F32.gguf")),
        mmproj: Some(PathBuf::from(format!(
            r"{snapshot}\mmproj-Kokoro-82M-F16.gguf"
        ))),
        ctx_size: None,
    }
}

fn chat() -> RouterModel {
    RouterModel {
        alias: "chat-medium".to_owned(),
        model: PathBuf::from(format!(
            "{LINUX_DATA}/models/models--ggml-org--gemma-3-4b-it-GGUF/snapshots/9f8e/\
             gemma-3-4b-it-Q4_K_M.gguf"
        )),
        mmproj: None,
        ctx_size: Some(8192),
    }
}

fn model(alias: &str, path: &str) -> RouterModel {
    RouterModel {
        alias: alias.to_owned(),
        model: PathBuf::from(path),
        mmproj: None,
        ctx_size: None,
    }
}

/// `test_router_preset_sections`: the file llama.cpp reads, as it is: no escapes, no quotes.
#[test]
fn router_preset_sections() {
    let expected = "version = 1\n\
        \n\
        [kokoro]\n\
        model = C:\\Users\\José Pérez\\AppData\\Roaming\\voice-tutor\\models\\models--ggml-org--Kokoro-82M-GGUF\\snapshots\\0a1b\\Kokoro-82M-F32.gguf\n\
        mmproj = C:\\Users\\José Pérez\\AppData\\Roaming\\voice-tutor\\models\\models--ggml-org--Kokoro-82M-GGUF\\snapshots\\0a1b\\mmproj-Kokoro-82M-F16.gguf\n\
        \n\
        [chat-medium]\n\
        model = /home/josé pérez/.local/share/voice-tutor/models/models--ggml-org--gemma-3-4b-it-GGUF/snapshots/9f8e/gemma-3-4b-it-Q4_K_M.gguf\n\
        ctx-size = 8192\n";

    assert_eq!(router_preset(&[kokoro(), chat()]).as_deref(), Ok(expected));
}

#[test]
fn router_preset_without_models() {
    assert_eq!(router_preset(&[]).as_deref(), Ok("version = 1\n"));
}

/// `test_router_preset_refuses_paths_it_cannot_hold`: `;` and `#` start a comment anywhere in a
/// value, and a line break ends it, so such a path would reach llama.cpp cut short. The message
/// is Python's, the path quoted as Python's `repr` quotes it.
#[test]
fn router_preset_refuses_paths_it_cannot_hold() {
    for (character, quoted) in [(";", ";"), ("#", "#"), ("\r", "\\r"), ("\n", "\\n")] {
        let path = format!("{LINUX_DATA}/data{character}folder/models/the-model.gguf");
        let message = format!(
            "The model file '{LINUX_DATA}/data{quoted}folder/models/the-model.gguf' (kokoro) is \
             in a folder whose name holds ';', '#' or a line break, which llama.cpp cannot read. \
             Move the app's data folder to another path."
        );
        let as_model = RouterModel {
            model: PathBuf::from(&path),
            ..kokoro()
        };
        let as_mmproj = RouterModel {
            mmproj: Some(PathBuf::from(&path)),
            ..kokoro()
        };
        for (field, refused) in [("model", as_model), ("mmproj", as_mmproj)] {
            assert_eq!(
                router_preset(&[chat(), refused]),
                Err(PresetPathError(message.clone())),
                "{character:?} in the {field}"
            );
        }
    }
}

/// `test_router_preset_refuses_aliases_it_cannot_hold`: besides cutting the line, `[*]` is
/// llama.cpp's global section, a tag after `:` is rewritten, and blanks after `[` are dropped, so
/// a request for the alias would find no model.
#[test]
fn router_preset_refuses_aliases_it_cannot_hold() {
    for (alias, quoted) in [
        ("", "''"),
        ("chat]medium", "'chat]medium'"),
        ("chat\nmedium", "'chat\\nmedium'"),
        ("chat\rmedium", "'chat\\rmedium'"),
        ("chat;medium", "'chat;medium'"),
        ("chat#medium", "'chat#medium'"),
        ("chat[medium", "'chat[medium'"),
        ("*", "'*'"),
        ("chat*", "'chat*'"),
        ("gemma-3-4b-it:Q4_K_M", "'gemma-3-4b-it:Q4_K_M'"),
        ("   ", "'   '"),
        (" chat-medium", "' chat-medium'"),
        ("\tchat-medium", "'\\tchat-medium'"),
        // Python's `repr` turns to double quotes around an apostrophe.
        ("chat'o]", "\"chat'o]\""),
    ] {
        assert_eq!(
            router_preset(&[kokoro(), model(alias, "/models/chat.gguf")]),
            Err(PresetPathError(format!(
                "The router cannot serve a model named {quoted}."
            ))),
            "{alias:?}"
        );
    }
}

/// llama.cpp would merge the two sections into one model.
#[test]
fn router_preset_refuses_an_alias_twice() {
    let again = RouterModel {
        alias: chat().alias,
        ..kokoro()
    };

    assert_eq!(
        router_preset(&[kokoro(), chat(), again]),
        Err(PresetPathError(
            "The router cannot serve a model named 'chat-medium'.".to_owned()
        ))
    );
}

/// `test_router_preset_keeps_ordinary_aliases`. `default` is an ordinary name to b12556.
#[test]
fn router_preset_keeps_ordinary_aliases() {
    for alias in [
        "chat-medium",
        "gemma-3-4b-it",
        "ggml-org/gemma-3-4b-it-GGUF",
        "Qwen2.5_7B.instruct",
        "voz española",
        "default",
    ] {
        let text = router_preset(&[kokoro(), model(alias, "/models/chat.gguf")])
            .unwrap_or_else(|error| panic!("{alias}: {error}"));
        assert!(
            text.ends_with(&format!("\n[{alias}]\nmodel = /models/chat.gguf\n")),
            "{alias}: {text}"
        );
    }
}

/// `test_preset_path_error_is_a_value_error`, as far as Rust goes: an error that reads as its
/// message.
#[test]
fn a_preset_path_error_reads_as_its_message() {
    let error = router_preset(&[model("*", "/models/chat.gguf")]).expect_err("the global section");
    let as_error: &dyn Error = &error;

    assert_eq!(
        as_error.to_string(),
        "The router cannot serve a model named '*'."
    );
    assert_eq!(error.0, as_error.to_string());
}

/// Every preset: paths with spaces, accents, backslashes, quotes and other scripts, kept as they
/// are; each refused character in the model and in the `mmproj`; every refused shape of alias;
/// and the order of the checks.
#[test]
fn router_presets_are_pythons() {
    let cases = golden().router_preset;
    let mut failures = Vec::new();
    let mut refused = 0;
    for case in &cases {
        let expected = match (&case.ok, &case.error) {
            (Some(text), None) => Ok(text.clone()),
            (None, Some(message)) => {
                refused += 1;
                Err(PresetPathError(message.clone()))
            }
            _ => panic!("{}: a case has either ok or error", case.name),
        };
        let models: Vec<RouterModel> = case.models.iter().map(Served::router_model).collect();
        let actual = router_preset(&models);
        if actual != expected {
            failures.push(format!(
                "{}\n  expected: {expected:?}\n  actual:   {actual:?}",
                case.name
            ));
        }
    }
    check("router_preset", cases.len(), 135, &failures);
    assert!(refused >= 62, "only {refused} refusals were recorded");
}

// ---------------------------------------------------------------- command lines

/// `test_llama_argv`: a path with spaces stays one element (nothing is joined into a shell
/// string). Loopback only.
#[test]
fn llama_argv_is_one_element_per_argument() {
    for (binary, preset) in [
        (
            format!(r"{WINDOWS_DATA}\engines\llama\llama-server.exe"),
            format!(r"{WINDOWS_DATA}\run\models.ini"),
        ),
        (
            "/opt/voice tutor/engines/llama/llama-server".to_owned(),
            format!("{LINUX_DATA}/run/models.ini"),
        ),
    ] {
        assert_eq!(
            llama_argv(Path::new(&binary), 41234, Path::new(&preset), 2),
            os(&[
                &binary,
                "--host",
                "127.0.0.1",
                "--port",
                "41234",
                "--models-preset",
                &preset,
                "--models-max",
                "2",
            ])
        );
    }
}

#[test]
fn llama_argv_sets_how_many_models_stay_loaded() {
    let argv = llama_argv(
        Path::new("/e/llama-server"),
        1,
        Path::new("/r/models.ini"),
        1,
    );

    assert_eq!(argv[argv.len() - 2..], os(&["--models-max", "1"]));
}

/// With `--api-key` the router's children listen without a key, and any local user can read a
/// command line (`/proc/<pid>/cmdline`). The key goes in the environment (`llama_env`), which the
/// router's children inherit. `llama_argv` takes no key at all.
#[test]
fn llama_argv_never_holds_the_key() {
    let mut command_lines = vec![llama_argv(
        Path::new("/e/llama-server"),
        1,
        Path::new("/r/models.ini"),
        2,
    )];
    for case in golden().llama_argv {
        command_lines.push(llama_argv(
            Path::new(&case.binary),
            case.port,
            Path::new(&case.preset),
            case.models_max,
        ));
    }
    for argv in command_lines {
        // The binary and the preset are the caller's paths: only the options are the rule's.
        for (index, argument) in argv.iter().enumerate() {
            let argument = argument.to_string_lossy().to_lowercase();
            assert!(
                index == 0
                    || !(argument.contains("api-key")
                        || argument.contains("api_key")
                        || argument.contains("llama_api")),
                "{argv:?}"
            );
        }
    }
}

#[test]
fn llama_env_holds_the_key() {
    // Built, not a literal: secret scanners flag key-like literals.
    let key = ["per", "launch", "key"].join("-");

    assert_eq!(llama_env(&key), [("LLAMA_API_KEY".to_owned(), key.clone())]);
    assert_eq!(llama_env(""), [("LLAMA_API_KEY".to_owned(), String::new())]);
}

/// `test_whisper_argv`: the routes the api already uses. No key: whisper-server v1.9.5 has no
/// such option; it listens on loopback, on a random port.
#[test]
fn whisper_argv_is_one_element_per_argument() {
    let binary = "/opt/voice tutor/engines/whisper/whisper-server";
    for model in [
        format!(r"{WINDOWS_DATA}\models\ggml-small.en-q8_0.bin"),
        format!("{LINUX_DATA}/models/ggml-small.en-q8_0.bin"),
    ] {
        assert_eq!(
            whisper_argv(Path::new(binary), 41235, Path::new(&model)),
            os(&[
                binary,
                "--host",
                "127.0.0.1",
                "--port",
                "41235",
                "--request-path",
                "/v1",
                "--inference-path",
                "/audio/transcriptions",
                "-m",
                &model,
            ])
        );
    }
}

/// Every command line: binaries, presets and models with spaces, accents, backslashes, quotes,
/// `;`, `#` and line breaks (a command line holds what the preset cannot), each one element; and
/// the ports and `--models-max` at their edges.
#[test]
fn command_lines_are_pythons() {
    let golden = golden();
    let mut failures = Vec::new();
    for case in &golden.llama_argv {
        let actual = llama_argv(
            Path::new(&case.binary),
            case.port,
            Path::new(&case.preset),
            case.models_max,
        );
        let expected: Vec<OsString> = case.argv.iter().map(OsString::from).collect();
        if actual != expected {
            failures.push(format!(
                "llama_argv\n  expected: {expected:?}\n  actual:   {actual:?}"
            ));
        }
    }
    for case in &golden.whisper_argv {
        let actual = whisper_argv(Path::new(&case.binary), case.port, Path::new(&case.model));
        let expected: Vec<OsString> = case.argv.iter().map(OsString::from).collect();
        if actual != expected {
            failures.push(format!(
                "whisper_argv\n  expected: {expected:?}\n  actual:   {actual:?}"
            ));
        }
    }
    assert!(golden.whisper_argv.len() >= 20, "the whisper command lines");
    check("command line", golden.llama_argv.len(), 38, &failures);
}

// ---------------------------------------------------------------- the GPUs

/// `llama-server --list-devices` on the maintainer's laptop, pinned b12556.
const LUNAR_LAKE_OUTPUT: &str =
    "Available devices:\n  Vulkan0: Intel(R) Graphics (LNL) (23699 MiB, 15088 MiB free)\n";
const LUNAR_LAKE_UMA: &str = "0.00.055.654 D ggml_vulkan: 0 = Intel(R) Graphics (LNL) (Intel \
    open-source Mesa driver) | uma: 1 | rebar: 1 | fp16: 1 | bf16: 0 | warp size: 32 | shared \
    memory: 65536 | int dot: 1 | matrix cores: none";
const TWO_GPUS: &str = "Available devices:\n  Vulkan0: NVIDIA GeForce RTX 4070 Laptop GPU (8188 \
    MiB, 7800 MiB free)\n  Vulkan1: AMD Radeon(TM) 780M Graphics (16384 MiB, 15000 MiB free)\n";
const CUDA: &str =
    "Available devices:\n  CUDA0: NVIDIA GeForce RTX 3060 (12288 MiB, 11000 MiB free)\n";

fn lunar_lake() -> Listed {
    device("Vulkan0", "Intel(R) Graphics (LNL)", 23699, 15088)
}

/// `--verbose --list-devices`: the backends' log, the `uma` line, then the listing.
fn verbose_output() -> String {
    format!(
        "0.00.000.912 I build: 12556 (4b1d3e7f) with cc (GCC) for x86_64-linux-gnu\n\
         0.00.012.307 I load_backend: loaded RPC backend from /opt/voice tutor/llama/libggml-rpc.so\n\
         0.00.055.103 I ggml_vulkan: Found 1 Vulkan devices:\n\
         {LUNAR_LAKE_UMA}\n\
         0.00.061.004 I load_backend: loaded Vulkan backend from /opt/voice tutor/llama/libggml-vulkan.so\n\
         {LUNAR_LAKE_OUTPUT}"
    )
}

/// `test_parse_devices` and `test_parse_devices_fills_the_device_id`.
#[test]
fn parse_devices_reads_the_listing() {
    let two = vec![
        device("Vulkan0", "NVIDIA GeForce RTX 4070 Laptop GPU", 8188, 7800),
        device("Vulkan1", "AMD Radeon(TM) 780M Graphics", 16384, 15000),
    ];
    let cuda = vec![device("CUDA0", "NVIDIA GeForce RTX 3060", 12288, 11000)];
    for (name, text, expected) in [
        (
            "Lunar Lake",
            LUNAR_LAKE_OUTPUT.to_owned(),
            vec![lunar_lake()],
        ),
        (
            "with the backends' log lines",
            verbose_output(),
            vec![lunar_lake()],
        ),
        (
            "Windows line endings",
            LUNAR_LAKE_OUTPUT.replace('\n', "\r\n"),
            vec![lunar_lake()],
        ),
        ("none", "Available devices:\n  (none)\n".to_owned(), vec![]),
        ("no output", String::new(), vec![]),
        ("two GPUs", TWO_GPUS.to_owned(), two),
        ("another backend", CUDA.to_owned(), cuda),
    ] {
        assert_eq!(fields(&parse_devices(&text)), expected, "{name}");
    }
}

#[test]
fn parse_devices_skips_malformed_lines() {
    for garbage in [
        "  Vulkan1: Broken GPU (lots MiB, 10 MiB free)",
        "  Vulkan1: Broken GPU (8192 MiB)",
        "  Vulkan1 Broken GPU (8192 MiB, 10 MiB free)",
        "  Vulkan: Broken GPU (8192 MiB, 10 MiB free)",
        "  Vulkan1: Broken GPU 8192 MiB, 10 MiB free",
        "ggml_vulkan: Found 2 Vulkan devices:",
    ] {
        let text = LUNAR_LAKE_OUTPUT.replacen('\n', &format!("\n{garbage}\n"), 1);

        assert_eq!(fields(&parse_devices(&text)), [lunar_lake()], "{garbage}");
    }
}

/// Every listing: the pinned b12556's own output, as the probe joins it and as Python's merged
/// stream had it; and lines around the edges of Python's regex: its `\s`, the line breaks of
/// `str.splitlines()`, a greedy name, the ids of other backends, leading zeros and `i64::MAX`.
#[test]
fn devices_are_pythons() {
    let cases = golden().parse_devices;
    let mut failures = Vec::new();
    let mut found = 0;
    for case in &cases {
        let actual = fields(&parse_devices(&case.text));
        found += case.devices.len();
        if actual != case.devices {
            failures.push(format!(
                "{}\n  text:     {:?}\n  expected: {:?}\n  actual:   {actual:?}",
                case.name, case.text, case.devices
            ));
        }
    }
    check("parse_devices", cases.len(), 76, &failures);
    assert!(found >= 40, "only {found} devices were recorded");
}

/// A ruling, where Python's unbounded integers read the line: a number past `i64` skips its
/// line, and only its line.
#[test]
fn a_device_line_with_a_number_past_i64_is_skipped() {
    let one_past = "9223372036854775808";
    assert_eq!(one_past.parse::<i128>(), Ok(i128::from(i64::MAX) + 1));
    let largest = i64::MAX;
    for (name, line) in [
        (
            "the total",
            format!("  Vulkan1: Big ({one_past} MiB, 1 MiB free)"),
        ),
        (
            "the free memory",
            format!("  Vulkan1: Big (1 MiB, {one_past} MiB free)"),
        ),
        (
            "both",
            format!("  Vulkan1: Big ({one_past} MiB, {one_past} MiB free)"),
        ),
        (
            "far past",
            "  Vulkan1: Big (99999999999999999999999999999999999999999 MiB, 1 MiB free)".to_owned(),
        ),
        (
            "past i64 behind leading zeros",
            format!("  Vulkan1: Big (000{one_past} MiB, 1 MiB free)"),
        ),
    ] {
        let text = format!(
            "Available devices:\n{line}\n  Vulkan0: Intel(R) Graphics (LNL) (23699 MiB, 15088 MiB \
             free)\n  Vulkan2: Largest ({largest} MiB, {largest} MiB free)\n"
        );

        assert_eq!(
            fields(&parse_devices(&text)),
            [
                lunar_lake(),
                device("Vulkan2", "Largest", i64::MAX, i64::MAX)
            ],
            "{name}"
        );
    }
}

/// The largest `i64` is still read, leading zeros and all.
#[test]
fn a_device_line_with_the_largest_i64_is_read() {
    let text = "  Vulkan0: GPU (0009223372036854775807 MiB, 9223372036854775807 MiB free)";

    assert_eq!(
        fields(&parse_devices(text)),
        [device("Vulkan0", "GPU", i64::MAX, i64::MAX)]
    );
}

/// A ruling: digits are ASCII only, in the id and in the numbers, where Python's `\d` takes any
/// Unicode digit. An engine prints no other.
#[test]
fn a_device_line_with_digits_beyond_ascii_is_skipped() {
    for (name, line) in [
        (
            "Arabic-Indic digits in the total",
            "  Vulkan1: GPU (٨١٩٢ MiB, 1 MiB free)",
        ),
        (
            "a full-width digit in the free memory",
            "  Vulkan1: GPU (1 MiB, ４ MiB free)",
        ),
        (
            "a Devanagari digit in the id",
            "  Vulkan१: GPU (1 MiB, 1 MiB free)",
        ),
        ("a mixed number", "  Vulkan1: GPU (81٩2 MiB, 1 MiB free)"),
    ] {
        let text = format!("{line}\n{LUNAR_LAKE_OUTPUT}");

        assert_eq!(fields(&parse_devices(&text)), [lunar_lake()], "{name}");
    }
}

/// The same ruling for the `uma` line's index and flag.
#[test]
fn a_uma_line_with_digits_beyond_ascii_is_skipped() {
    for line in [
        "ggml_vulkan: ١ = Other | uma: 1 | fp16: 1",
        "ggml_vulkan: 1 = Other | uma: ١ | fp16: 1",
        "ggml_vulkan: １ = Other | uma: 0 | fp16: 1",
    ] {
        let text = format!("{line}\n{LUNAR_LAKE_UMA}");

        assert_eq!(
            parse_uma(&text),
            HashMap::from([("Vulkan0".to_owned(), true)]),
            "{line}"
        );
    }
}

/// `test_parse_uma`.
#[test]
fn parse_uma_reads_the_flags() {
    let uma_line = |index: u32, name: &str, uma: &str| {
        format!(
            "0.00.055.654 D ggml_vulkan: {index} = {name} (Mesa driver) | uma: {uma} | rebar: 1 \
             | fp16: 1 | warp size: 32"
        )
    };
    let flags = |flags: &[(&str, bool)]| -> HashMap<String, bool> {
        flags
            .iter()
            .map(|(id, uma)| ((*id).to_owned(), *uma))
            .collect()
    };
    for (name, text, expected) in [
        (
            "the laptop's line",
            LUNAR_LAKE_UMA.to_owned(),
            flags(&[("Vulkan0", true)]),
        ),
        (
            "the whole verbose output",
            verbose_output(),
            flags(&[("Vulkan0", true)]),
        ),
        (
            "Windows line endings",
            verbose_output().replace('\n', "\r\n"),
            flags(&[("Vulkan0", true)]),
        ),
        (
            "uma: 0",
            uma_line(0, "AMD Radeon RX 7800 XT", "0"),
            flags(&[("Vulkan0", false)]),
        ),
        (
            "two GPUs, matched by index",
            format!(
                "{}\n{}",
                uma_line(0, "NVIDIA GeForce RTX 4070 Laptop GPU", "0"),
                uma_line(1, "AMD Radeon(TM) 780M Graphics", "1")
            ),
            flags(&[("Vulkan0", false), ("Vulkan1", true)]),
        ),
        (
            "only the second GPU's line",
            uma_line(1, "AMD Radeon(TM) 780M Graphics", "1"),
            flags(&[("Vulkan1", true)]),
        ),
        (
            "without the verbose time stamp",
            "ggml_vulkan: 0 = Intel(R) Graphics (LNL) (Mesa driver) | uma: 1 | rebar: 1".to_owned(),
            flags(&[("Vulkan0", true)]),
        ),
        (
            "no uma line (a CUDA or ROCm build)",
            LUNAR_LAKE_OUTPUT.to_owned(),
            flags(&[]),
        ),
        ("no output", String::new(), flags(&[])),
    ] {
        assert_eq!(parse_uma(&text), expected, "{name}");
    }
}

#[test]
fn parse_uma_ignores_anything_else() {
    for garbage in [
        "ggml_vulkan: Found 1 Vulkan devices:",
        "0.00.055.654 D ggml_vulkan: 0 = Intel(R) Graphics (LNL) | uma: 2 | fp16: 1",
        "0.00.055.654 D ggml_vulkan: 0 = Intel(R) Graphics (LNL) | uma: yes | fp16: 1",
        "0.00.055.654 D ggml_vulkan: x = Intel(R) Graphics (LNL) | uma: 1 | fp16: 1",
        "0.00.055.654 D ggml_vulkan: 0 = Intel(R) Graphics (LNL) | fp16: 1",
        "uma: 1",
        "  Vulkan0: Intel(R) Graphics (LNL) (23699 MiB, 15088 MiB free) | uma: 1",
    ] {
        assert_eq!(parse_uma(garbage), HashMap::new(), "{garbage}");
        assert_eq!(
            parse_uma(&format!("{garbage}\n{LUNAR_LAKE_UMA}\n{garbage}")),
            HashMap::from([("Vulkan0".to_owned(), true)]),
            "{garbage}"
        );
    }
}

/// Every text: b12556's own output, and lines around the edges of Python's regex, searched in
/// each line: the last line and the last flag win, an index keeps its digits as written.
#[test]
fn uma_flags_are_pythons() {
    let cases = golden().parse_uma;
    let mut failures = Vec::new();
    let mut found = 0;
    for case in &cases {
        let actual = parse_uma(&case.text);
        found += case.uma.len();
        if actual != case.uma {
            failures.push(format!(
                "{}\n  text:     {:?}\n  expected: {:?}\n  actual:   {actual:?}",
                case.name, case.text, case.uma
            ));
        }
    }
    check("parse_uma", cases.len(), 41, &failures);
    assert!(found >= 20, "only {found} flags were recorded");
}

/// `test_the_device_id_takes_no_part_in_equality`: devices compare without it.
#[test]
fn the_device_id_takes_no_part_in_equality() {
    assert_eq!(
        parse_devices(LUNAR_LAKE_OUTPUT),
        [gpu_device("Intel(R) Graphics (LNL)", 23699, 15088, "")]
    );
    assert_eq!(
        gpu_device("GPU", 1, 1, "Vulkan0"),
        gpu_device("GPU", 1, 1, "CUDA0")
    );
    assert_ne!(
        gpu_device("GPU", 1, 1, "Vulkan0"),
        gpu_device("Other", 1, 1, "Vulkan0")
    );
    assert_ne!(
        gpu_device("GPU", 1, 1, "Vulkan0"),
        gpu_device("GPU", 2, 1, "Vulkan0")
    );
    assert_ne!(
        gpu_device("GPU", 1, 1, "Vulkan0"),
        gpu_device("GPU", 1, 2, "Vulkan0")
    );
}

/// What the probe does with the two: the flag of each device, by its id.
#[test]
fn a_parsed_device_and_its_uma_flag_meet_by_id() {
    let text = verbose_output();
    let uma = parse_uma(&text);

    let flags: Vec<Option<bool>> = parse_devices(&text)
        .iter()
        .map(|device| uma.get(&device.device_id).copied())
        .collect();
    assert_eq!(flags, [Some(true)]);
}

/// `test_is_integrated`: a GPU that reports half the system's memory or more shares it.
#[test]
fn is_integrated_from_half_the_memory() {
    for (name, total_mb, ram_total_mb, integrated) in [
        ("the maintainer's Lunar Lake", 23699, 31599, true),
        ("Lunar Lake, 32 GiB", 23699, 32768, true),
        ("a discrete 8 GiB card", 8192, 32768, false),
        ("most of the RAM", 12288, 16384, true),
        ("exactly half", 16384, 32768, true),
        ("just under half", 16383, 32768, false),
    ] {
        let device = gpu_device("GPU", total_mb, 1024, "Vulkan0");

        assert_eq!(is_integrated(&device, ram_total_mb), integrated, "{name}");
    }
}

/// A `total_mb` whose double overflows `i64` reads as integrated, as Python's unbounded integers
/// make it: the double is past any `i64` of RAM.
#[test]
fn a_total_whose_double_overflows_is_integrated() {
    for total_mb in [i64::MAX, i64::MAX / 2 + 1, 1 << 62] {
        for ram_total_mb in [0, 32768, i64::MAX] {
            let device = gpu_device("GPU", total_mb, 1024, "Vulkan0");

            assert!(
                is_integrated(&device, ram_total_mb),
                "{total_mb} of {ram_total_mb}"
            );
        }
    }
    // The largest total whose double fits: 2^63 - 2, one less than the largest RAM.
    let device = gpu_device("GPU", i64::MAX / 2, 1024, "Vulkan0");
    assert!(!is_integrated(&device, i64::MAX));
    assert!(is_integrated(&device, i64::MAX - 1));
}

#[test]
fn integrated_is_pythons() {
    let cases = golden().is_integrated;
    let mut failures = Vec::new();
    for case in &cases {
        let device = gpu_device("GPU", case.total_mb, 1024, "");
        let actual = is_integrated(&device, case.ram_total_mb);
        if actual != case.integrated {
            failures.push(format!(
                "{}: {} MiB of {} is {actual}, Python's {}",
                case.name, case.total_mb, case.ram_total_mb, case.integrated
            ));
        }
    }
    check("is_integrated", cases.len(), 18, &failures);
}

// ---------------------------------------------------------------- the local chat models

fn entry(entry: &LocalChatEntry) -> Entry {
    Entry {
        slug: entry.key.to_owned(),
        tier: entry.tier,
        model_id: entry.model_id.to_owned(),
        alias: entry.alias.to_owned(),
        label: entry.label.to_owned(),
        approx_mb: entry.approx_mb,
    }
}

/// `test_local_chat_tiers`, with the labels the first-run screen shows.
#[test]
fn local_chat_tiers() {
    let tiers: Vec<_> = LOCAL_CHAT
        .iter()
        .map(|e| (e.key, e.tier, e.model_id, e.alias, e.label, e.approx_mb))
        .collect();
    assert_eq!(
        tiers,
        [
            (
                "chat-small",
                LocalTier::Small,
                "ggml-org/gemma-3-1b-it-GGUF/gemma-3-1b-it-Q4_K_M.gguf",
                "gemma-3-1b-it",
                "Gemma 3 1B (small)",
                769,
            ),
            (
                "chat-medium",
                LocalTier::Medium,
                "ggml-org/gemma-3-4b-it-GGUF/gemma-3-4b-it-Q4_K_M.gguf",
                "gemma-3-4b-it",
                "Gemma 3 4B (medium)",
                2374,
            ),
            (
                "chat-large",
                LocalTier::Large,
                "ggml-org/gemma-3-12b-it-GGUF/gemma-3-12b-it-Q4_K_M.gguf",
                "gemma-3-12b-it",
                "Gemma 3 12B (large)",
                6962,
            ),
        ]
    );
    assert_eq!(MARGIN_MB, 1536);

    let python = golden().constants;
    assert_eq!(
        LOCAL_CHAT.iter().map(entry).collect::<Vec<_>>(),
        python.LOCAL_CHAT
    );
    assert_eq!(MARGIN_MB, python.MARGIN_MB);
}

#[test]
#[allow(
    clippy::case_sensitive_file_extension_comparisons,
    reason = "Python's check: the files are named in lower case"
)]
fn every_tier_is_one_file_with_its_own_alias() {
    for entry in &LOCAL_CHAT {
        let (_, file) = split_model_id(entry.model_id).expect(entry.model_id);
        assert!(
            file.is_some_and(|file| file.ends_with(".gguf")),
            "{}",
            entry.model_id
        );
    }
    let distinct = |values: Vec<&str>| values.iter().collect::<BTreeSet<_>>().len();
    let aliases: Vec<&str> = LOCAL_CHAT.iter().map(|e| e.alias).collect();
    // One router serves the voice and the chat models.
    assert!(!aliases.contains(&KOKORO_ALIAS));
    assert_eq!(distinct(aliases), LOCAL_CHAT.len());
    assert_eq!(
        distinct(LOCAL_CHAT.iter().map(|e| e.key).collect()),
        LOCAL_CHAT.len()
    );
    assert_eq!(
        distinct(LOCAL_CHAT.iter().map(|e| e.label).collect()),
        LOCAL_CHAT.len()
    );
}

#[test]
fn the_tiers_are_the_contract_tiers() {
    let tiers: Vec<&str> = LOCAL_CHAT.iter().map(|e| e.tier.as_str()).collect();

    assert_eq!(tiers, <LocalTier as Literal>::VALUES);
}

#[test]
fn local_chat_entry_finds_a_tier_by_its_key() {
    assert_eq!(local_chat_entry("chat-medium"), Some(&LOCAL_CHAT[1]));
    assert_eq!(local_chat_entry("chat-small"), Some(&LOCAL_CHAT[0]));
    assert_eq!(local_chat_entry("chat-large"), Some(&LOCAL_CHAT[2]));
    // A tier is not a key, nor is an alias.
    assert_eq!(local_chat_entry("medium"), None);
    assert_eq!(local_chat_entry("gemma-3-4b-it"), None);
    assert_eq!(local_chat_entry(""), None);
    assert_eq!(local_chat_entry("Chat-Medium"), None);
    assert_eq!(local_chat_entry(" chat-medium"), None);
}

#[test]
fn chat_single_file_repos_are_the_tiers_repositories() {
    let expected: BTreeSet<String> = [
        "ggml-org/gemma-3-1b-it-GGUF",
        "ggml-org/gemma-3-4b-it-GGUF",
        "ggml-org/gemma-3-12b-it-GGUF",
    ]
    .map(str::to_owned)
    .into();

    assert_eq!(chat_single_file_repos(), expected);
    let python: BTreeSet<String> = golden()
        .constants
        .chat_single_file_repos
        .into_iter()
        .collect();
    assert_eq!(chat_single_file_repos(), python);
}

// ---------------------------------------------------------------- the recommendation

fn discrete(free_mb: i64) -> GpuInfo {
    GpuInfo {
        name: "Discrete GPU".to_owned(),
        total_mb: 16384,
        free_mb,
        integrated: false,
    }
}

fn integrated(free_mb: i64, total_mb: i64) -> GpuInfo {
    GpuInfo {
        name: "Intel(R) Graphics (LNL)".to_owned(),
        total_mb,
        free_mb,
        integrated: true,
    }
}

fn local(tier: LocalTier) -> ChatRecommendation {
    ChatRecommendation {
        choice: ChatChoice::Local,
        tier,
    }
}

/// No GPU fits even the small tier: an API, with the small tier on offer.
const AN_API: ChatRecommendation = ChatRecommendation {
    choice: ChatChoice::Api,
    tier: LocalTier::Small,
};

/// The least free memory the tier fits in.
fn fits(tier: &LocalChatEntry) -> i64 {
    tier.approx_mb + MARGIN_MB
}

/// The entries with these keys, in this order. It reads `LOCAL_CHAT` itself, not
/// `local_chat_entry`.
fn tiers(keys: &[String]) -> Vec<LocalChatEntry> {
    keys.iter()
        .map(|key| {
            LOCAL_CHAT
                .iter()
                .find(|entry| entry.key == key)
                .unwrap_or_else(|| panic!("no tier with the key {key}"))
                .clone()
        })
        .collect()
}

/// `test_recommend`'s table, written against 769, 2374 and 6962 MiB and a margin of 1536.
#[test]
fn recommend_the_largest_tier_that_fits() {
    use LocalTier::{Large, Medium, Small};
    let [small, medium, large] = &LOCAL_CHAT;
    assert_eq!((fits(small), fits(medium), fits(large)), (2305, 3910, 8498));
    for (name, gpus, expected) in [
        ("discrete 8192 free", vec![discrete(8192)], local(Medium)),
        ("discrete 12000 free", vec![discrete(12000)], local(Large)),
        (
            "integrated: capped",
            vec![integrated(13000, 23699)],
            local(Medium),
        ),
        ("discrete 2000 free", vec![discrete(2000)], AN_API),
        ("no GPU", vec![], AN_API),
        (
            "the best of two",
            vec![discrete(3000), discrete(8192)],
            local(Medium),
        ),
        (
            "discrete 3000 and 9000",
            vec![discrete(3000), discrete(9000)],
            local(Large),
        ),
        (
            "order does not matter",
            vec![discrete(8192), discrete(3000)],
            local(Medium),
        ),
        (
            "integrated, room for small",
            vec![integrated(3000, 23699)],
            local(Small),
        ),
        (
            "integrated, room for nothing",
            vec![integrated(2000, 23699)],
            AN_API,
        ),
        (
            "integrated with lots",
            vec![integrated(64000, 65536)],
            local(Medium),
        ),
        (
            "discrete wins",
            vec![integrated(13000, 23699), discrete(12000)],
            local(Large),
        ),
        (
            "integrated wins",
            vec![integrated(13000, 23699), discrete(2000)],
            local(Medium),
        ),
        (
            "small fits exactly",
            vec![discrete(fits(small))],
            local(Small),
        ),
        (
            "small misses by one",
            vec![discrete(fits(small) - 1)],
            AN_API,
        ),
        (
            "medium fits exactly",
            vec![discrete(fits(medium))],
            local(Medium),
        ),
        (
            "medium misses by one",
            vec![discrete(fits(medium) - 1)],
            local(Small),
        ),
        (
            "large fits exactly",
            vec![discrete(fits(large))],
            local(Large),
        ),
        (
            "large misses by one",
            vec![discrete(fits(large) - 1)],
            local(Medium),
        ),
    ] {
        assert_eq!(recommend(&gpus, &LOCAL_CHAT), expected, "{name}");
    }
}

/// The plan's three computers: no GPU, the Lunar Lake laptop (an integrated GPU of 23,699 MiB in
/// 32 GB, with room for the large tier but capped), and a 16 GB discrete card.
#[test]
fn recommend_for_the_three_computers() {
    assert_eq!(recommend(&[], &LOCAL_CHAT), AN_API);
    for free_mb in [11301, 15088] {
        assert_eq!(
            recommend(&[integrated(free_mb, 23699)], &LOCAL_CHAT),
            local(LocalTier::Medium),
            "{free_mb} MiB free"
        );
    }
    let card = GpuInfo {
        name: "AMD Radeon RX 7800 XT".to_owned(),
        total_mb: 16384,
        free_mb: 15800,
        integrated: false,
    };
    assert_eq!(recommend(&[card], &LOCAL_CHAT), local(LocalTier::Large));
}

#[test]
fn recommend_takes_the_tiers_it_is_given() {
    let [small, medium, large] = LOCAL_CHAT;
    for (name, tiers, gpus, expected) in [
        (
            "no large on offer",
            vec![small, medium],
            vec![discrete(12000)],
            local(LocalTier::Medium),
        ),
        (
            "only large, which does not fit",
            vec![large.clone()],
            vec![discrete(8192)],
            AN_API,
        ),
        (
            "only large, capped away",
            vec![large],
            vec![integrated(64000, 65536)],
            AN_API,
        ),
        ("no tiers", vec![], vec![discrete(12000)], AN_API),
    ] {
        assert_eq!(recommend(&gpus, &tiers), expected, "{name}");
    }
}

#[test]
fn recommend_ignores_the_order_of_the_tiers() {
    let [small, medium, large] = LOCAL_CHAT;

    assert_eq!(
        recommend(&[discrete(12000)], &[large, medium, small]),
        local(LocalTier::Large)
    );
}

/// Every recommendation: Python's table, each tier's edge by one MiB on a discrete and on an
/// integrated GPU, tiers left out, reversed or repeated, and free memory up to `i64::MAX`.
#[test]
fn recommendations_are_pythons() {
    let cases = golden().recommend;
    let mut failures = Vec::new();
    for case in &cases {
        let actual = recommend(&case.gpus, &tiers(&case.tiers));
        if actual != case.recommendation {
            failures.push(format!(
                "{}\n  gpus:     {:?}\n  tiers:    {:?}\n  expected: {:?}\n  actual:   {actual:?}",
                case.name, case.gpus, case.tiers, case.recommendation
            ));
        }
    }
    check("recommend", cases.len(), 49, &failures);
}

/// From a listing to the advice, as the system probe joins the rules: each device's `uma` flag,
/// else `is_integrated`, then the recommendation over `LOCAL_CHAT`. The listings are no GPU, the
/// Lunar Lake laptop on b12556, and a 16 GB discrete card, with and without its `uma` line.
#[test]
fn a_listing_is_read_and_advised_as_python_does() {
    let cases = golden().probe;
    let mut failures = Vec::new();
    for case in &cases {
        let uma = parse_uma(&case.text);
        let gpus: Vec<GpuInfo> = parse_devices(&case.text)
            .into_iter()
            .map(|device| GpuInfo {
                integrated: uma
                    .get(&device.device_id)
                    .copied()
                    .unwrap_or_else(|| is_integrated(&device, case.ram_total_mb)),
                name: device.name,
                total_mb: device.total_mb,
                free_mb: device.free_mb,
            })
            .collect();
        let advice = recommend(&gpus, &LOCAL_CHAT);
        if gpus != case.gpus || advice != case.recommendation {
            failures.push(format!(
                "{}\n  expected: {:?}, {:?}\n  actual:   {gpus:?}, {advice:?}",
                case.name, case.gpus, case.recommendation
            ));
        }
    }
    check("listing", cases.len(), 14, &failures);
}
