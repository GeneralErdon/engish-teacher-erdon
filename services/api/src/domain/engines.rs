//! The rules of the engines that local mode runs: how they are started, restarted and given up,
//! and how the GPUs they report are read. Pure: no I/O.
//!
//! - **The router:** `llama-server` in router mode. It serves the tutor's voice (Kokoro) and the
//!   local chat models listed in a preset file, loading them on demand.
//! - **Recognition:** `whisper-server`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use vt_contracts::python::{points, string_repr};

use crate::pystr;

/// The wait before each restart of a crashed engine, then 30 s for every later one.
pub const BACKOFF_S: [f64; 6] = [1.0, 2.0, 4.0, 8.0, 16.0, 30.0];
/// An engine that fails this many times within `GIVE_UP_WINDOW_S` is given up.
pub const GIVE_UP_FAILURES: usize = 5;
pub const GIVE_UP_WINDOW_S: f64 = 600.0;
/// How long a started engine may take to answer its health check (it may load a model).
pub const START_TIMEOUT_S: f64 = 120.0;

/// The wait before the restart that follows the `failures`-th failure in a row.
#[must_use]
pub fn backoff_s(failures: u32) -> f64 {
    let step =
        usize::try_from(failures).map_or(BACKOFF_S.len(), |count| count.clamp(1, BACKOFF_S.len()));
    BACKOFF_S[step - 1]
}

/// The failures of the last ten minutes, in seconds.
#[derive(Debug, Clone, Default)]
pub struct FailureWindow {
    times: VecDeque<f64>,
}

impl FailureWindow {
    pub fn record(&mut self, now: f64) {
        self.times.push_back(now);
    }

    /// Forgets the failures older than the window, then says whether the rest give it up.
    pub fn given_up(&mut self, now: f64) -> bool {
        while self
            .times
            .front()
            .is_some_and(|first| now - first > GIVE_UP_WINDOW_S)
        {
            self.times.pop_front();
        }
        self.times.len() >= GIVE_UP_FAILURES
    }

    pub fn reset(&mut self) {
        self.times.clear();
    }
}

/// The two engine programs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineBinary {
    Llama,
    Whisper,
}

impl EngineBinary {
    const fn name(self) -> &'static str {
        match self {
            Self::Llama => "llama",
            Self::Whisper => "whisper",
        }
    }
}

/// Each engine in its own folder: the two copies of `ggml` share file names, not versions.
#[must_use]
pub fn executable(engines_dir: &Path, engine: EngineBinary, windows: bool) -> PathBuf {
    let name = engine.name();
    let extension = if windows { ".exe" } else { "" };
    engines_dir
        .join(name)
        .join(format!("{name}-server{extension}"))
}

// ---------------------------------------------------------------- the router's preset

/// One model the router serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouterModel {
    /// The model's name in requests (`"model": "kokoro"`).
    pub alias: String,
    pub model: PathBuf,
    pub mmproj: Option<PathBuf>,
    pub ctx_size: Option<u32>,
}

/// A value the preset file cannot hold: llama.cpp reads a value up to `;`, `#` or the end of the
/// line, with no quoting or escaping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetPathError(pub String);

impl std::fmt::Display for PresetPathError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for PresetPathError {}

/// `llama-server --models-preset` (llama.cpp `common/preset.cpp`): a section per alias.
///
/// # Errors
/// A path or an alias the file cannot hold.
pub fn router_preset(models: &[RouterModel]) -> Result<String, PresetPathError> {
    let mut lines = vec!["version = 1".to_owned()];
    let mut seen = HashSet::new();
    for model in models {
        let alias = model.alias.as_str();
        // llama.cpp trims a leading blank from a section name: requests would not find it.
        if pystr::strip(alias).is_empty()
            || alias.starts_with([' ', '\t'])
            || alias.contains(CUTS_A_SECTION)
            || !seen.insert(alias)
        {
            return Err(PresetPathError(format!(
                "The router cannot serve a model named {}.",
                python_repr(alias)
            )));
        }
        lines.push(String::new());
        lines.push(format!("[{alias}]"));
        lines.push(format!("model = {}", preset_value(&model.model, alias)?));
        if let Some(mmproj) = &model.mmproj {
            lines.push(format!("mmproj = {}", preset_value(mmproj, alias)?));
        }
        if let Some(ctx_size) = model.ctx_size {
            lines.push(format!("ctx-size = {ctx_size}"));
        }
    }
    lines.push(String::new());
    Ok(lines.join("\n"))
}

/// What ends a value in the preset file.
const CUTS_A_VALUE: [char; 4] = [';', '#', '\r', '\n'];
/// Besides cutting the line: `[*]` is llama.cpp's global section, and it rewrites a `:` in a
/// section name.
const CUTS_A_SECTION: [char; 8] = [';', '#', '\r', '\n', '[', ']', ':', '*'];

fn python_repr(text: &str) -> String {
    string_repr(&points(text))
}

/// A path as the preset holds it: as it is, since spaces, accents and backslashes need no
/// escaping.
fn preset_value(path: &Path, alias: &str) -> Result<String, PresetPathError> {
    let text = path.to_string_lossy();
    if text.contains(CUTS_A_VALUE) {
        return Err(PresetPathError(format!(
            "The model file {} ({alias}) is in a folder whose name holds ';', '#' or a line \
             break, which llama.cpp cannot read. Move the app's data folder to another path.",
            python_repr(&text)
        )));
    }
    Ok(text.into_owned())
}

// ---------------------------------------------------------------- command lines

/// The router. Its key is not here but in its environment (`llama_env`).
#[must_use]
pub fn llama_argv(binary: &Path, port: u16, preset: &Path, models_max: u32) -> Vec<OsString> {
    vec![
        binary.into(),
        "--host".into(),
        "127.0.0.1".into(),
        "--port".into(),
        port.to_string().into(),
        "--models-preset".into(),
        preset.into(),
        "--models-max".into(),
        models_max.to_string().into(),
    ]
}

/// The router's environment: its key. A plain `String`, so nothing that holds it derives `Debug`.
#[must_use]
pub fn llama_env(api_key: &str) -> Vec<(String, String)> {
    vec![("LLAMA_API_KEY".to_owned(), api_key.to_owned())]
}

/// `whisper-server` with the routes the recognition adapter uses (it has no key option).
#[must_use]
pub fn whisper_argv(binary: &Path, port: u16, model: &Path) -> Vec<OsString> {
    vec![
        binary.into(),
        "--host".into(),
        "127.0.0.1".into(),
        "--port".into(),
        port.to_string().into(),
        "--request-path".into(),
        "/v1".into(),
        "--inference-path".into(),
        "/audio/transcriptions".into(),
        "-m".into(),
        model.into(),
    ]
}

// ---------------------------------------------------------------- the GPUs

/// A device of `llama-server --list-devices`. Equality ignores `device_id`.
#[derive(Debug, Clone, Eq)]
pub struct GpuDevice {
    pub name: String,
    pub total_mb: i64,
    pub free_mb: i64,
    /// llama.cpp's name for it (`Vulkan0`): `parse_uma` keys its flags by it.
    pub device_id: String,
}

impl PartialEq for GpuDevice {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.total_mb == other.total_mb && self.free_mb == other.free_mb
    }
}

/// The devices of `llama-server --list-devices`. Every other line is skipped.
#[must_use]
pub fn parse_devices(text: &str) -> Vec<GpuDevice> {
    static DEVICE: LazyLock<Regex> = LazyLock::new(|| {
        // Python's `\s` also matches `\x1c` to `\x1f`; an engine prints ASCII digits only.
        Regex::new(
            r"^[\s\x1C-\x1F]*([A-Za-z][A-Za-z_-]*[0-9]+): (.+) \(([0-9]+) MiB, ([0-9]+) MiB free\)[\s\x1C-\x1F]*$",
        )
        .expect("a valid device pattern")
    });
    pystr::splitlines(text, false)
        .into_iter()
        .filter_map(|line| {
            let found = DEVICE.captures(line)?;
            Some(GpuDevice {
                name: found[2].to_owned(),
                // A number past `i64` skips its line.
                total_mb: found[3].parse().ok()?,
                free_mb: found[4].parse().ok()?,
                device_id: found[1].to_owned(),
            })
        })
        .collect()
}

/// ggml's `uma` flag per Vulkan device, from `llama-server --list-devices --verbose`.
#[must_use]
pub fn parse_uma(text: &str) -> HashMap<String, bool> {
    static UMA: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"ggml_vulkan: ([0-9]+) = .*\| uma: ([01]) \|").expect("a valid uma pattern")
    });
    pystr::splitlines(text, false)
        .into_iter()
        .filter_map(|line| {
            let found = UMA.captures(line)?;
            Some((format!("Vulkan{}", &found[1]), &found[2] == "1"))
        })
        .collect()
}

/// A GPU that reports half the system's memory or more shares it.
#[must_use]
pub fn is_integrated(device: &GpuDevice, ram_total_mb: i64) -> bool {
    // Past `i64`, the double is more than any memory: integrated, as Python's integers say.
    device
        .total_mb
        .checked_mul(2)
        .is_none_or(|double| double >= ram_total_mb)
}
