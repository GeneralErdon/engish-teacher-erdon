//! The speech domain (`vt_api::domain::speech`) and the learner's audio (`vt_api::domain::audio`)
//! are the Python api's (`services/api/src/vt_api/domain/{speech,audio}.py`).
//!
//! The first tests translate `tests/unit/test_speech_domain.py` and
//! `tests/unit/test_domain_audio.py` and keep their names, except `test_split_model_id`, which
//! would shadow the function it tests. Python's `is` (the very same entry) becomes equal fields,
//! and Python's `CATALOG` is the three lists of services mode together. Python's tests call
//! `catalog` with its defaults (`engine="openai"`, `local=False`) where Rust names them.
//!
//! The rest compare with `tests/golden/speech_domain.json`, recorded from the Python api by
//! `tests/golden/record_speech_domain.py`: the constants, every catalog (each kind, engine and
//! mode, with listed and unknown defaults) entry by entry, the keys of configured entries (Python's
//! `str.lower()`, final sigma included), what `entry` and `entry_for` find, `single_file_repos`,
//! `split_model_id` with its error texts, the timeouts, the durations, and the WAV bytes `to_wav`
//! writes. Floats are recorded as their `repr` and compared bit for bit.
//!
//! Two rulings are pinned here, not Python's behaviour:
//! - Letters whose case is new in Unicode 17 lowercase with Rust's Unicode 17 tables, where
//!   Python's Unicode 16 leaves them (`unicode_17_keys`), as the provider names of milestone 1 do.
//! - `single_file_repos` skips a GPU default that names no model, where Python raised; the
//!   config's pattern (`org/name/file`) keeps such defaults out in both.
//!
//! Last, the ports (`vt_api::ports::speech`): a fake of each trait shows that it can be shared
//! behind an `Arc` between tasks, that the GPU recognizer serves where a recognizer is asked for,
//! and that a voice's stream outlives the text it speaks.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::stream::{self, BoxStream, StreamExt as _};
use serde::Deserialize;
use serde_json::{Value, json};
use vt_api::domain::audio::{duration_s, to_wav};
use vt_api::domain::llm::{ProviderError, ProviderErrorReason};
use vt_api::domain::speech::{
    CatalogEntry, DEFAULT_GPU_MODEL, GpuProblem, KOKORO_ALIAS, KOKORO_MMPROJ_FILE,
    KOKORO_MODEL_FILE, LOCAL_VOICE, LOCAL_VOICE_SPEED_FACTOR, PIPER_SAMPLE_RATE_HZ, Recognition,
    SessionSpeech, SpeechError, SpeechSettingsError, VoiceChoice, catalog, entry, entry_for,
    single_file_repos, split_model_id, transcription_timeout_s,
};
use vt_api::ports::StorageError;
use vt_api::ports::speech::{
    DownloadFailure, GpuSpeechToText, ModelFiles, SpeechModelServer, SpeechSettingsRepository,
    SpeechToText, TextToSpeech,
};
use vt_contracts::speech::{
    DownloadProgress, ModelStatus, SpeechKind, SpeechSettings, SttEngine, Voice,
};

const GOLDEN: &str = include_str!("golden/speech_domain.json");

const DEFAULT_STT: &str = "Systran/faster-distil-whisper-small.en";
const DEFAULT_TTS: &str = "speaches-ai/Kokoro-82M-v1.0-ONNX";
const SMALL_Q8: &str = "ggerganov/whisper.cpp/ggml-small.en-q8_0.bin";
const LOCAL_KOKORO: &str = "ggml-org/Kokoro-82M-GGUF";
/// Python's `LOCAL_BASE_Q8`: offered only in local mode.
const BASE_Q8: &str = "ggerganov/whisper.cpp/ggml-base.en-q8_0.bin";

const GPU_KEYS: [&str; 6] = [
    "whispercpp-base-en",
    "whispercpp-small-en-q8",
    "whispercpp-medium-en-q5",
    "whispercpp-large-v3-turbo-q5",
    "whispercpp-large-v3-turbo-q8",
    "whispercpp-large-v3-turbo",
];

// ---------------------------------------------------------------- the golden

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Golden {
    /// Each constant by its Python name; the entries as [`json_of`] writes them.
    constants: Value,
    catalogs: Vec<CatalogCase>,
    configured_keys: Vec<ConfiguredKeyCase>,
    unicode_17_keys: Vec<Unicode17Case>,
    entry: Vec<EntryCase>,
    entry_for: Vec<EntryForCase>,
    single_file_repos: Vec<ReposCase>,
    single_file_repos_refused: Vec<RefusedReposCase>,
    split_model_id: Vec<SplitCase>,
    transcription_timeout_s: Vec<TimeoutCase>,
    duration_s: Vec<DurationCase>,
    to_wav: Vec<WavCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogCase {
    kind: SpeechKind,
    engine: SttEngine,
    local: bool,
    default_model_id: String,
    entries: Vec<Value>,
}

/// The key and label of the entry `catalog` adds for an unknown default.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfiguredKeyCase {
    default_model_id: String,
    key: String,
    label: String,
}

/// The same, for letters whose case is new in Unicode 17: Python's key, and Rust's.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Unicode17Case {
    default_model_id: String,
    python_key: String,
    rust_key: String,
    label: String,
    rust_follows_unicode: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EntryCase {
    /// The key looked up.
    slug: String,
    entry: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EntryForCase {
    model_id: String,
    entry: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReposCase {
    gpu_default: String,
    /// Sorted.
    repos: Vec<String>,
}

/// A GPU default that names no model, and the `ValueError` Python raised for it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RefusedReposCase {
    gpu_default: String,
    error: String,
}

/// The repository and the file, or the `ValueError`'s message.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SplitCase {
    model_id: String,
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    file: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

impl SplitCase {
    fn expected(&self) -> Result<(String, Option<String>), String> {
        match (&self.error, &self.repo) {
            (Some(error), None) => Err(error.clone()),
            (None, Some(repo)) => Ok((repo.clone(), self.file.clone())),
            _ => panic!("{:?} has a repo or an error, not both", self.model_id),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TimeoutCase {
    audio_s: String,
    timeout_s: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DurationCase {
    size_bytes: usize,
    sample_rate_hz: u32,
    seconds: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WavCase {
    name: String,
    sample_rate_hz: u32,
    pcm_hex: String,
    wav_hex: String,
}

fn golden() -> Golden {
    serde_json::from_str(GOLDEN).expect("tests/golden/speech_domain.json matches its recorder")
}

// ---------------------------------------------------------------- helpers

/// An entry as the golden writes it: every field of Python's dataclass, `key` as `slug` (a
/// secret scanner takes a quoted `key` before a text for a credential).
fn json_of(entry: &CatalogEntry) -> Value {
    json!({
        "slug": entry.key,
        "kind": entry.kind,
        "model_id": entry.model_id,
        "label": entry.label,
        "hint": entry.hint,
        "approx_mb": entry.approx_mb,
        "english_only": entry.english_only,
        "sample_rate_hz": entry.sample_rate_hz,
        "engine": entry.engine,
    })
}

fn projections(entries: &[CatalogEntry]) -> Vec<Value> {
    entries.iter().map(json_of).collect()
}

fn keys(entries: &[CatalogEntry]) -> Vec<&str> {
    entries.iter().map(|entry| entry.key.as_str()).collect()
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|&item| item.to_owned()).collect()
}

/// Python's `CATALOG`: the curated lists of services mode, each with its listed default.
fn curated() -> Vec<CatalogEntry> {
    [
        catalog(
            SpeechKind::Recognition,
            DEFAULT_STT,
            SttEngine::Openai,
            false,
        ),
        catalog(SpeechKind::Voice, DEFAULT_TTS, SttEngine::Openai, false),
        catalog(
            SpeechKind::Recognition,
            SMALL_Q8,
            SttEngine::Whispercpp,
            false,
        ),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Python's `LOCAL_BASE_Q8`, field by field.
fn base_q8() -> Value {
    json!({
        "slug": "whispercpp-base-en-q8",
        "kind": "recognition",
        "model_id": BASE_Q8,
        "label": "Whisper base (English, q8)",
        "hint": "Lightest, for slow computers",
        "approx_mb": 78,
        "english_only": true,
        "sample_rate_hz": null,
        "engine": "whispercpp",
    })
}

/// A float as the golden writes it: Python's `repr`, which parses back to the same bits.
fn float(repr: &str) -> f64 {
    repr.parse()
        .unwrap_or_else(|error| panic!("{repr:?} is not a float: {error}"))
}

fn assert_same_float(actual: f64, expected: f64, what: &str) {
    assert_eq!(
        actual.to_bits(),
        expected.to_bits(),
        "{what}: {actual:?}, not {expected:?}"
    );
}

fn unhex(text: &str) -> Vec<u8> {
    assert!(text.len().is_multiple_of(2), "odd hex {text:?}");
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hex"))
        .collect()
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes[at..at + 2].try_into().expect("two bytes"))
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
}

/// What Python's `wave` reads from a WAV file: its format and its frames.
struct Wav<'a> {
    channels: u16,
    sample_width: u16,
    frame_rate: u32,
    frames: &'a [u8],
}

/// Reads the 44-byte header `wave` writes (RIFF, a 16-byte PCM `fmt ` chunk, then `data`).
fn read_wav(bytes: &[u8]) -> Wav<'_> {
    assert!(bytes.len() >= 44, "{} bytes is no WAV header", bytes.len());
    assert_eq!(&bytes[0..4], b"RIFF");
    assert_eq!(&bytes[8..16], b"WAVEfmt ");
    assert_eq!(u32_at(bytes, 16), 16, "the fmt chunk's size");
    assert_eq!(u16_at(bytes, 20), 1, "PCM");
    assert_eq!(&bytes[36..40], b"data");
    let size = usize::try_from(u32_at(bytes, 40)).expect("a size");
    Wav {
        channels: u16_at(bytes, 22),
        sample_width: u16_at(bytes, 34) / 8,
        frame_rate: u32_at(bytes, 24),
        frames: &bytes[44..44 + size],
    }
}

/// One second of silence from the microphone: 16 kHz, 2 bytes a sample.
fn one_second() -> Vec<u8> {
    vec![0; 32_000]
}

// ---------------------------------------------------------------- test_speech_domain.py

#[test]
fn catalog_lists_the_curated_models_in_order() {
    let recognition = catalog(
        SpeechKind::Recognition,
        DEFAULT_STT,
        SttEngine::Openai,
        false,
    );
    assert_eq!(
        keys(&recognition),
        [
            "whisper-tiny-en",
            "whisper-base-en",
            "distil-whisper-small-en",
            "whisper-small-en",
            "distil-whisper-medium-en",
            "whisper-medium-en",
            "distil-whisper-large-v3",
            "whisper-large-v3-turbo",
        ]
    );
    let voices = catalog(SpeechKind::Voice, DEFAULT_TTS, SttEngine::Openai, false);
    assert_eq!(
        keys(&voices),
        [
            "kokoro",
            "kokoro-int8",
            "piper-lessac",
            "piper-ryan",
            "piper-alba",
            "piper-alan",
        ]
    );
    let model_ids: Vec<&str> = voices.iter().map(|e| e.model_id.as_str()).collect();
    assert_eq!(
        model_ids,
        [
            "speaches-ai/Kokoro-82M-v1.0-ONNX",
            "speaches-ai/Kokoro-82M-v1.0-ONNX-int8",
            "speaches-ai/piper-en_US-lessac-medium",
            "speaches-ai/piper-en_US-ryan-medium",
            "speaches-ai/piper-en_GB-alba-medium",
            "speaches-ai/piper-en_GB-alan-medium",
        ]
    );
}

#[test]
fn piper_entries_ask_for_the_output_rate() {
    let curated = curated();
    let piper: Vec<&CatalogEntry> = curated
        .iter()
        .filter(|e| e.key.starts_with("piper-"))
        .collect();

    assert_eq!(piper.len(), 4);
    assert!(piper.iter().all(|e| e.sample_rate_hz == Some(24_000)));
    assert!(
        curated
            .iter()
            .filter(|e| e.key.starts_with("kokoro"))
            .all(|e| e.sample_rate_hz.is_none())
    );
    assert_eq!(Some(PIPER_SAMPLE_RATE_HZ), piper[0].sample_rate_hz);
}

#[test]
fn an_unknown_default_is_added_from_configuration() {
    let models = catalog(
        SpeechKind::Recognition,
        "acme/whisper-x",
        SttEngine::Openai,
        false,
    );

    let last = models.last().expect("an entry");
    assert_eq!(last.model_id, "acme/whisper-x");
    assert!(last.key.starts_with("configured-"), "{}", last.key);
    let unique: BTreeSet<&str> = keys(&models).into_iter().collect();
    assert_eq!(unique.len(), models.len());
    assert!(entry(&last.key).is_none());
}

#[test]
fn a_listed_default_is_not_duplicated() {
    let models = catalog(
        SpeechKind::Recognition,
        DEFAULT_STT,
        SttEngine::Openai,
        false,
    );

    assert_eq!(models.len(), 8);
}

#[test]
fn speaches_lists_only_its_own_models() {
    let speaches = [
        catalog(
            SpeechKind::Recognition,
            DEFAULT_STT,
            SttEngine::Openai,
            false,
        ),
        catalog(SpeechKind::Voice, DEFAULT_TTS, SttEngine::Openai, false),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();

    let engines: BTreeSet<SttEngine> = speaches.iter().map(|e| e.engine).collect();
    assert_eq!(engines, BTreeSet::from([SttEngine::Openai]));
}

#[test]
fn the_gpu_catalog_lists_whisper_cpp_files() {
    let gpu = catalog(
        SpeechKind::Recognition,
        SMALL_Q8,
        SttEngine::Whispercpp,
        false,
    );

    let listed: Vec<(&str, &str, &str, &str, u32, bool)> = gpu
        .iter()
        .map(|e| {
            (
                e.key.as_str(),
                e.model_id.as_str(),
                e.label.as_str(),
                e.hint.as_str(),
                e.approx_mb,
                e.english_only,
            )
        })
        .collect();
    assert_eq!(
        listed,
        [
            (
                "whispercpp-base-en",
                "ggerganov/whisper.cpp/ggml-base.en.bin",
                "Whisper base (English)",
                "Fastest, least accurate",
                148,
                true,
            ),
            (
                "whispercpp-small-en-q8",
                SMALL_Q8,
                "Whisper small (English, 8-bit)",
                "Fast and accurate on a GPU",
                264,
                true,
            ),
            (
                "whispercpp-medium-en-q5",
                "ggerganov/whisper.cpp/ggml-medium.en-q5_0.bin",
                "Whisper medium (English, 5-bit)",
                "More accurate",
                539,
                true,
            ),
            (
                "whispercpp-large-v3-turbo-q5",
                "ggerganov/whisper.cpp/ggml-large-v3-turbo-q5_0.bin",
                "Whisper large v3 turbo (5-bit)",
                "The accurate choice (multilingual)",
                574,
                false,
            ),
            (
                "whispercpp-large-v3-turbo-q8",
                "ggerganov/whisper.cpp/ggml-large-v3-turbo-q8_0.bin",
                "Whisper large v3 turbo (8-bit)",
                "Most accurate; more GPU memory (multilingual)",
                874,
                false,
            ),
            (
                "whispercpp-large-v3-turbo",
                "ggerganov/whisper.cpp/ggml-large-v3-turbo.bin",
                "Whisper large v3 turbo (full)",
                "Full precision; the most GPU memory (multilingual)",
                1625,
                false,
            ),
        ]
    );
    let kinds: BTreeSet<(SpeechKind, SttEngine)> = gpu.iter().map(|e| (e.kind, e.engine)).collect();
    assert_eq!(
        kinds,
        BTreeSet::from([(SpeechKind::Recognition, SttEngine::Whispercpp)])
    );
    assert_eq!(DEFAULT_GPU_MODEL, SMALL_Q8);
}

#[test]
fn an_unknown_gpu_default_is_added_for_its_engine() {
    let models = catalog(
        SpeechKind::Recognition,
        "acme/ggml/ggml-tiny.bin",
        SttEngine::Whispercpp,
        false,
    );

    let last = models.last().expect("an entry");
    assert_eq!(
        (last.key.as_str(), last.model_id.as_str(), last.engine),
        (
            "configured-ggml-tiny-bin",
            "acme/ggml/ggml-tiny.bin",
            SttEngine::Whispercpp,
        )
    );
    assert_eq!(models.len(), 7);
}

#[test]
fn single_file_repos_hold_the_gpu_models() {
    assert_eq!(
        single_file_repos(DEFAULT_GPU_MODEL),
        set(&["ggerganov/whisper.cpp"])
    );
    assert_eq!(
        single_file_repos("acme/ggml/ggml-tiny.bin"),
        set(&["ggerganov/whisper.cpp", "acme/ggml"])
    );
}

#[test]
fn entries_are_found_by_key_and_by_model_id() {
    let by_key = entry("piper-alan").expect("piper-alan is listed");
    let by_model_id = entry_for("speaches-ai/piper-en_GB-alan-medium").expect("it is listed");

    assert_eq!(json_of(&by_key), json_of(&by_model_id));
    assert!(entry("nope").is_none());
    assert!(entry_for("nope/nope").is_none());
}

#[test]
fn transcription_timeout_grows_with_the_audio() {
    assert_same_float(transcription_timeout_s(10.0), 60.0, "10 s of audio");
    assert_same_float(transcription_timeout_s(300.0), 930.0, "300 s of audio");
}

#[test]
fn the_timeout_rounds_as_python_s_sum_does() {
    // Python computes `30 + 3 * audio_s`: the product is rounded, then the sum. One fused
    // multiply-add rounds once, and differs by a bit for some turns shorter than 16 s, as this
    // one of 8,028 bytes (0.250875 s).
    let audio_s = duration_s(8_028, 16_000);

    assert_same_float(audio_s, 0.250_875, "the turn's length");
    assert_same_float(
        transcription_timeout_s(audio_s),
        30.752_625_000_000_002,
        "Python's 30 + 3 * 0.250875",
    );
}

#[test]
fn a_settings_error_carries_status_and_message() {
    let error = SpeechSettingsError {
        status: 409,
        message: "Another download is running.".to_owned(),
    };

    assert_eq!(
        (error.status, error.message.as_str()),
        (409, "Another download is running.")
    );
    assert_eq!(error.to_string(), "Another download is running.");
}

#[test]
fn split_model_id_tells_a_repository_from_one_file_of_it() {
    // `org/name` is a whole repository, `org/name/file.bin` one file of it.
    assert_eq!(
        split_model_id("org/name"),
        Ok(("org/name".to_owned(), None))
    );
    assert_eq!(
        split_model_id("org/name/file.bin"),
        Ok(("org/name".to_owned(), Some("file.bin".to_owned())))
    );
}

#[test]
fn split_model_id_refuses_what_names_no_model() {
    for model_id in ["a/b/c/d", "a//b", "a", "", "a/b/"] {
        let error = split_model_id(model_id).expect_err(model_id);

        assert!(error.contains("Not a repo id"), "{model_id:?}: {error}");
    }
}

#[test]
fn local_catalog() {
    // Local recognition: today's whisper.cpp files, plus base q8 for slow computers.
    let local = catalog(
        SpeechKind::Recognition,
        DEFAULT_GPU_MODEL,
        SttEngine::Whispercpp,
        true,
    );

    let mut listed = keys(&local);
    listed.sort_unstable();
    let mut expected = GPU_KEYS.to_vec();
    expected.push("whispercpp-base-en-q8");
    expected.sort_unstable();
    assert_eq!(listed, expected);
    assert_eq!(
        local.len(),
        7,
        "the default is listed, so no configured- entry"
    );
    assert_eq!(local.iter().filter(|e| json_of(e) == base_q8()).count(), 1);
    let kinds: BTreeSet<(SpeechKind, SttEngine)> =
        local.iter().map(|e| (e.kind, e.engine)).collect();
    assert_eq!(
        kinds,
        BTreeSet::from([(SpeechKind::Recognition, SttEngine::Whispercpp)])
    );
    let default = local
        .iter()
        .find(|e| e.model_id == DEFAULT_GPU_MODEL)
        .expect("the default is listed");
    assert_eq!(default.key, "whispercpp-small-en-q8");
    assert_eq!(
        DEFAULT_GPU_MODEL,
        "ggerganov/whisper.cpp/ggml-small.en-q8_0.bin"
    );

    // Local voice: Kokoro on llama.cpp, one entry for its two files.
    let voices = catalog(SpeechKind::Voice, LOCAL_KOKORO, SttEngine::Openai, true);
    assert_eq!(projections(&voices), [json_of(&LOCAL_VOICE)]);

    // Docker: the lists of today, without the local entries.
    let docker_gpu = catalog(
        SpeechKind::Recognition,
        DEFAULT_GPU_MODEL,
        SttEngine::Whispercpp,
        false,
    );
    assert_eq!(keys(&docker_gpu), GPU_KEYS);
    let docker_voices = catalog(
        SpeechKind::Voice,
        "speaches-ai/Kokoro-82M-v1.0-ONNX",
        SttEngine::Openai,
        false,
    );
    assert!(docker_voices.iter().all(|e| e.model_id != LOCAL_KOKORO));
}

#[test]
fn local_catalog_entries() {
    let voice = json!({
        "slug": "kokoro",
        "kind": "voice",
        "model_id": LOCAL_KOKORO,
        "label": "Kokoro",
        "hint": "The tutor's voice, on this computer",
        "approx_mb": 258,
        "english_only": true,
        "sample_rate_hz": null,
        "engine": "openai",
    });

    let found = entry_for(BASE_Q8).expect("base q8 is found by its model id");
    assert_eq!((json_of(&found), json_of(&LOCAL_VOICE)), (base_q8(), voice));
    // A whole repository, not one file: the voice is two files.
    assert_eq!(
        split_model_id(&LOCAL_VOICE.model_id),
        Ok((LOCAL_KOKORO.to_owned(), None))
    );
    assert_eq!(
        (KOKORO_MODEL_FILE, KOKORO_MMPROJ_FILE),
        ("Kokoro-82M-F32.gguf", "mmproj-Kokoro-82M-F16.gguf")
    );
    assert_eq!(KOKORO_ALIAS, "kokoro");
}

#[test]
fn the_local_base_model_is_a_single_file_of_a_known_repository() {
    // HfModelFiles must download and remove it as one file, beside its siblings.
    let base = entry_for(BASE_Q8).expect("base q8 is found by its model id");
    let (repo, file) = split_model_id(&base.model_id).expect("a file of a repository");

    assert_eq!(file.as_deref(), Some("ggml-base.en-q8_0.bin"));
    assert!(
        single_file_repos(DEFAULT_GPU_MODEL).contains(&repo),
        "{repo}"
    );
}

#[test]
fn local_entries_are_found_by_model_id_but_docker_keys_stay_docker_s() {
    assert_eq!(
        entry_for(&LOCAL_VOICE.model_id).map(|e| json_of(&e)),
        Some(json_of(&LOCAL_VOICE))
    );
    assert_eq!(entry_for(BASE_Q8).map(|e| json_of(&e)), Some(base_q8()));
    // The key "kokoro" names both voices; looked up alone it is still Docker's (Speaches).
    let kokoro = entry("kokoro").expect("kokoro is listed");
    assert_eq!(kokoro.model_id, "speaches-ai/Kokoro-82M-v1.0-ONNX");
}

#[test]
fn an_unknown_local_default_is_added_for_whisper_cpp() {
    // Python's call leaves `engine` at its default, "openai": local mode makes it whisper.cpp.
    let models = catalog(
        SpeechKind::Recognition,
        "acme/ggml/ggml-tiny.bin",
        SttEngine::Openai,
        true,
    );

    let last = models.last().expect("an entry");
    assert_eq!(
        (last.model_id.as_str(), last.engine),
        ("acme/ggml/ggml-tiny.bin", SttEngine::Whispercpp)
    );
    assert_eq!(models.len(), 8);
    assert!(models.iter().all(|e| e.engine == SttEngine::Whispercpp));
}

// ---------------------------------------------------------------- test_domain_audio.py

#[test]
fn duration() {
    assert_same_float(duration_s(one_second().len(), 16_000), 1.0, "at 16 kHz");
    assert_same_float(duration_s(48_000, 24_000), 1.0, "at 24 kHz");
}

#[test]
fn wav_wraps_the_pcm() {
    let pcm = one_second();
    let bytes = to_wav(&pcm, 16_000);

    let wav = read_wav(&bytes);
    assert_eq!(
        (wav.channels, wav.sample_width, wav.frame_rate),
        (1, 2, 16_000)
    );
    assert_eq!(wav.frames, pcm);
}

// ---------------------------------------------------------------- the WAV header

#[test]
fn no_samples_make_the_header_alone() {
    let bytes = to_wav(&[], 16_000);

    assert_eq!(bytes.len(), 44);
    assert_eq!(u32_at(&bytes, 4), 36, "the RIFF size");
    assert_eq!(u32_at(&bytes, 40), 0, "the data size");
}

#[test]
fn an_odd_byte_count_is_written_as_python_s_wave_writes_it() {
    // `wave` writes its first header for whole frames (2 bytes), writes every byte it is given,
    // then patches both sizes to the bytes written: no pad byte follows.
    let bytes = to_wav(&[1, 2, 3], 16_000);

    assert_eq!(bytes.len(), 47);
    assert_eq!(u32_at(&bytes, 4), 39, "the RIFF size: 36 + 3");
    assert_eq!(u32_at(&bytes, 40), 3, "the data size");
    assert_eq!(&bytes[44..], [1, 2, 3]);
}

#[test]
fn the_byte_rate_follows_the_sample_rate() {
    let bytes = to_wav(&[0, 0], 24_000);

    let wav = read_wav(&bytes);
    assert_eq!(wav.frame_rate, 24_000);
    assert_eq!(u32_at(&bytes, 28), 48_000, "bytes per second");
    assert_eq!(u16_at(&bytes, 32), 2, "bytes per frame");
}

// ---------------------------------------------------------------- the golden

#[test]
fn the_constants_are_python_s() {
    let golden = golden();
    let constants = &golden.constants;

    assert_eq!(
        json!(PIPER_SAMPLE_RATE_HZ),
        constants["PIPER_SAMPLE_RATE_HZ"]
    );
    assert_eq!(json!(DEFAULT_GPU_MODEL), constants["DEFAULT_GPU_MODEL"]);
    assert_eq!(json!(KOKORO_MODEL_FILE), constants["KOKORO_MODEL_FILE"]);
    assert_eq!(json!(KOKORO_MMPROJ_FILE), constants["KOKORO_MMPROJ_FILE"]);
    assert_eq!(json!(KOKORO_ALIAS), constants["KOKORO_ALIAS"]);
    let factor = constants["LOCAL_VOICE_SPEED_FACTOR"]
        .as_str()
        .expect("a repr");
    assert_same_float(
        LOCAL_VOICE_SPEED_FACTOR,
        float(factor),
        "LOCAL_VOICE_SPEED_FACTOR",
    );
    assert_same_float(LOCAL_VOICE_SPEED_FACTOR, 1.2, "LOCAL_VOICE_SPEED_FACTOR");
    assert_eq!(json_of(&LOCAL_VOICE), constants["LOCAL_VOICE"]);
    assert_eq!(
        entry_for(BASE_Q8).map(|e| json_of(&e)).as_ref(),
        Some(&constants["LOCAL_BASE_Q8"])
    );
}

#[test]
fn every_catalog_is_python_s_entry_by_entry() {
    let golden = golden();
    let combinations: BTreeSet<(SpeechKind, SttEngine, bool)> = golden
        .catalogs
        .iter()
        .map(|case| (case.kind, case.engine, case.local))
        .collect();
    assert_eq!(combinations.len(), 8, "every kind, engine and mode");

    for case in &golden.catalogs {
        let made = catalog(case.kind, &case.default_model_id, case.engine, case.local);

        let what = format!(
            "catalog({}, {:?}, {}, local={})",
            case.kind, case.default_model_id, case.engine, case.local
        );
        for (at, (listed, recorded)) in made.iter().zip(&case.entries).enumerate() {
            assert_eq!(&json_of(listed), recorded, "{what}, entry {at}");
        }
        assert_eq!(
            made.len(),
            case.entries.len(),
            "{what}: {:#?}",
            projections(&made)
        );
    }
}

/// The entry `catalog` adds for `default_model_id`: recognition, Speaches, services mode.
fn configured(default_model_id: &str) -> CatalogEntry {
    let added = catalog(
        SpeechKind::Recognition,
        default_model_id,
        SttEngine::Openai,
        false,
    )
    .pop()
    .expect("an entry");
    assert_eq!(added.model_id, default_model_id, "not a configured entry");
    added
}

#[test]
fn configured_keys_lowercase_as_python_s_str_lower_does() {
    // Full case mapping beyond ASCII: the final sigma in its contexts (`.` and `'` are
    // case-ignorable, `_` and `-` are not, and the key lowercases before it replaces `.` and
    // `_`), the dotted capital I (two code points), titlecase digraphs and other scripts.
    let cases = golden().configured_keys;
    assert!(!cases.is_empty());

    for case in cases {
        let added = configured(&case.default_model_id);

        assert_eq!(
            (added.key.as_str(), added.label.as_str()),
            (case.key.as_str(), case.label.as_str()),
            "{:?}",
            case.default_model_id
        );
    }
}

#[test]
fn configured_keys_follow_unicode_17_where_python_s_tables_are_older() {
    // The ruling: Rust lowercases with its own tables (Unicode 17), where Python's Unicode 16
    // knows no case for these letters, or a different one.
    let cases = golden().unicode_17_keys;
    assert!(!cases.is_empty());

    for case in cases {
        let added = configured(&case.default_model_id);

        assert_ne!(
            case.python_key, case.rust_key,
            "no difference left to rule on"
        );
        assert_eq!(
            (added.key.as_str(), added.label.as_str()),
            (case.rust_key.as_str(), case.label.as_str()),
            "{:?}: Unicode {}, the ruling",
            case.default_model_id,
            case.rust_follows_unicode
        );
    }
}

#[test]
fn entry_finds_what_python_finds() {
    for case in golden().entry {
        let found = entry(&case.slug).map(|e| json_of(&e));

        assert_eq!(found, case.entry, "entry({:?})", case.slug);
    }
}

#[test]
fn entry_for_finds_what_python_finds() {
    for case in golden().entry_for {
        let found = entry_for(&case.model_id).map(|e| json_of(&e));

        assert_eq!(found, case.entry, "entry_for({:?})", case.model_id);
    }
}

#[test]
fn single_file_repos_are_python_s() {
    for case in golden().single_file_repos {
        let repos: Vec<String> = single_file_repos(&case.gpu_default).into_iter().collect();

        assert_eq!(
            repos, case.repos,
            "single_file_repos({:?})",
            case.gpu_default
        );
    }
}

#[test]
fn a_gpu_default_that_names_no_model_adds_no_repository() {
    // The ruling: Python raised (at startup, had the config let such a default through); Rust
    // keeps the catalog's repositories.
    let cases = golden().single_file_repos_refused;
    assert!(!cases.is_empty());

    for case in cases {
        assert_eq!(
            split_model_id(&case.gpu_default),
            Err(case.error.clone()),
            "{:?}",
            case.gpu_default
        );
        assert_eq!(
            single_file_repos(&case.gpu_default),
            set(&["ggerganov/whisper.cpp"]),
            "{:?}",
            case.gpu_default
        );
    }
}

#[test]
fn split_model_id_splits_as_python_does() {
    let cases: Vec<SplitCase> = golden()
        .split_model_id
        .into_iter()
        .filter(|case| case.error.is_none())
        .collect();
    assert!(!cases.is_empty());

    for case in cases {
        assert_eq!(
            split_model_id(&case.model_id),
            case.expected(),
            "{:?}",
            case.model_id
        );
    }
}

#[test]
fn split_model_id_refuses_with_python_s_message() {
    // The message ends with the id's `repr`: quotes, escapes (of characters Python's Unicode 16
    // does not print: controls, separators, format characters, private use, unassigned ones)
    // and all.
    let cases: Vec<SplitCase> = golden()
        .split_model_id
        .into_iter()
        .filter(|case| case.error.is_some())
        .collect();
    assert!(!cases.is_empty());

    // Every case, so a failure lists every message that differs.
    let disagreements: Vec<String> = cases
        .iter()
        .filter_map(|case| {
            let made = split_model_id(&case.model_id);
            (made != case.expected()).then(|| {
                format!(
                    "{:?}: Python {:?}, Rust {made:?}",
                    case.model_id,
                    case.expected()
                )
            })
        })
        .collect();
    assert!(
        disagreements.is_empty(),
        "{} of {}:\n{}",
        disagreements.len(),
        cases.len(),
        disagreements.join("\n")
    );
}

#[test]
fn transcription_timeout_is_python_s() {
    for case in golden().transcription_timeout_s {
        assert_same_float(
            transcription_timeout_s(float(&case.audio_s)),
            float(&case.timeout_s),
            &format!("transcription_timeout_s({})", case.audio_s),
        );
    }
}

#[test]
fn duration_is_python_s() {
    for case in golden().duration_s {
        assert_same_float(
            duration_s(case.size_bytes, case.sample_rate_hz),
            float(&case.seconds),
            &format!("duration_s({}, {})", case.size_bytes, case.sample_rate_hz),
        );
    }
}

#[test]
fn to_wav_writes_python_s_bytes() {
    // 0, 1 and 16,000 samples, odd byte counts, and other sample rates.
    for case in golden().to_wav {
        let written = to_wav(&unhex(&case.pcm_hex), case.sample_rate_hz);

        let expected = unhex(&case.wav_hex);
        assert_eq!(written.len(), expected.len(), "{}: the length", case.name);
        assert_eq!(written[..44], expected[..44], "{}: the header", case.name);
        assert!(written == expected, "{}: the samples", case.name);
    }
}

// ---------------------------------------------------------------- errors

#[test]
fn an_unreachable_engine_is_a_connection_failure() {
    for (base_url, message) in [
        (
            "http://whispercpp:8080",
            "Could not connect to http://whispercpp:8080.",
        ),
        (
            "http://127.0.0.1:41234/",
            "Could not connect to http://127.0.0.1:41234/.",
        ),
    ] {
        let error = SpeechError::EngineUnreachable {
            base_url: base_url.to_owned(),
        };

        assert_eq!(
            error.provider_error(),
            ProviderError {
                reason: ProviderErrorReason::Connection,
                message: message.to_owned(),
            }
        );
    }
}

#[test]
fn a_provider_error_stays_what_it_was() {
    let failure = ProviderError {
        reason: ProviderErrorReason::Unavailable,
        message: "The speech server answered 503.".to_owned(),
    };

    let error = SpeechError::Provider(failure.clone());

    assert_eq!(error.provider_error(), failure);
}

// ---------------------------------------------------------------- one conversation's speech

#[test]
fn session_speech_holds_what_one_conversation_uses() {
    let speaches = Recognition {
        engine: SttEngine::Openai,
        model: DEFAULT_STT.to_owned(),
        server_model: DEFAULT_STT.to_owned(),
    };
    let gpu = Recognition {
        engine: SttEngine::Whispercpp,
        model: SMALL_Q8.to_owned(),
        server_model: "models--ggerganov--whisper.cpp/snapshots/0123/ggml-small.en-q8_0.bin"
            .to_owned(),
    };

    let speech = SessionSpeech {
        recognition: gpu,
        voice: VoiceChoice {
            model: "speaches-ai/piper-en_GB-alan-medium".to_owned(),
            voice: "en_GB-alan-medium".to_owned(),
            speed: 0.95,
            sample_rate_hz: Some(PIPER_SAMPLE_RATE_HZ),
        },
        max_turn_s: 120,
        missing: vec![SpeechKind::Voice],
        fallback: Some(speaches),
        gpu_problem: None,
        gpu_model_label: None,
    };

    assert_eq!(speech.recognition.engine, SttEngine::Whispercpp);
    assert_eq!(
        speech.fallback.as_ref().map(|r| r.engine),
        Some(SttEngine::Openai)
    );
    assert_eq!(speech.voice.sample_rate_hz, Some(24_000));
    assert_eq!(speech.missing, [SpeechKind::Voice]);
    assert_eq!(speech.max_turn_s, 120);
}

#[test]
fn a_gpu_problem_is_one_of_python_s_four() {
    // Python's `GpuProblem` literal. The match has no wildcard: a variant added or missing does
    // not compile.
    let problems = [
        GpuProblem::Stopped,
        GpuProblem::NoModelsDir,
        GpuProblem::NoModel,
        GpuProblem::LoadFailed,
    ];

    let names: Vec<&str> = problems
        .iter()
        .map(|problem| match problem {
            GpuProblem::Stopped => "stopped",
            GpuProblem::NoModelsDir => "no_models_dir",
            GpuProblem::NoModel => "no_model",
            GpuProblem::LoadFailed => "load_failed",
        })
        .collect();

    assert_eq!(
        names,
        ["stopped", "no_models_dir", "no_model", "load_failed"]
    );
}

// ---------------------------------------------------------------- the ports

const SERVER_URL: &str = "http://speaches:8000";

fn ready(model: &str) -> ModelStatus {
    ModelStatus {
        base_url: SERVER_URL.to_owned(),
        model: model.to_owned(),
        reachable: true,
        model_ready: true,
        detail: None,
    }
}

/// Hears `heard` in any audio; fails as a server that is not running does on empty audio.
struct FakeRecognizer {
    heard: String,
}

#[async_trait]
impl SpeechToText for FakeRecognizer {
    async fn transcribe(
        &self,
        wav: Vec<u8>,
        _model: &str,
        _timeout: Duration,
    ) -> Result<String, SpeechError> {
        if wav.is_empty() {
            return Err(SpeechError::EngineUnreachable {
                base_url: SERVER_URL.to_owned(),
            });
        }
        Ok(self.heard.clone())
    }

    async fn status(&self, model: &str) -> ModelStatus {
        ready(model)
    }
}

#[async_trait]
impl GpuSpeechToText for FakeRecognizer {
    async fn running(&self) -> bool {
        true
    }

    async fn load(&self, model: &str) -> Result<(), SpeechError> {
        if model.is_empty() {
            return Err(SpeechError::Provider(ProviderError {
                reason: ProviderErrorReason::BadRequest,
                message: "No model to load.".to_owned(),
            }));
        }
        Ok(())
    }
}

/// Speaks two bytes per letter, then the voice's name: owned copies of both.
struct FakeVoice;

#[async_trait]
impl TextToSpeech for FakeVoice {
    fn synthesize(
        &self,
        text: &str,
        voice: &VoiceChoice,
    ) -> BoxStream<'static, Result<Bytes, SpeechError>> {
        let samples = Bytes::from(vec![0_u8; 2 * text.chars().count()]);
        let name = Bytes::from(voice.voice.clone().into_bytes());
        stream::iter([Ok(samples), Ok(name)]).boxed()
    }

    async fn status(&self, model: &str) -> ModelStatus {
        ready(model)
    }
}

/// Nothing saved, and saves forgotten.
struct NoSettings;

#[async_trait]
impl SpeechSettingsRepository for NoSettings {
    async fn load(&self) -> Result<Option<SpeechSettings>, StorageError> {
        Ok(None)
    }

    async fn save(&self, _settings: &SpeechSettings) -> Result<(), StorageError> {
        Ok(())
    }
}

/// Speaches with the default voice installed.
struct FakeServer;

#[async_trait]
impl SpeechModelServer for FakeServer {
    async fn is_speaches(&self) -> bool {
        true
    }

    async fn installed(&self) -> Result<BTreeSet<String>, SpeechError> {
        Ok(set(&[DEFAULT_TTS]))
    }

    async fn voices(&self, model_id: &str) -> Result<Vec<Voice>, SpeechError> {
        if model_id != DEFAULT_TTS {
            return Ok(Vec::new());
        }
        Ok(vec![Voice {
            id: "af_heart".to_owned(),
            name: "Heart".to_owned(),
            accent: None,
            gender: None,
        }])
    }

    async fn unload(&self, _model_id: &str) -> Result<(), SpeechError> {
        Ok(())
    }
}

const TOO_BIG: &str = "acme/too-big";
const CANCELLED: &str = "acme/cancelled";

/// A models folder that holds the default recognizer, and refuses or loses some downloads.
struct FakeFiles;

#[async_trait]
impl ModelFiles for FakeFiles {
    fn progress(&self) -> Option<(String, DownloadProgress)> {
        Some((
            DEFAULT_TTS.to_owned(),
            DownloadProgress {
                done_bytes: 1,
                total_bytes: Some(2),
            },
        ))
    }

    async fn download(&self, model_id: &str) -> Result<(), DownloadFailure> {
        match model_id {
            TOO_BIG => Err(DownloadFailure::Settings(SpeechSettingsError {
                status: 507,
                message: "Not enough disk space.".to_owned(),
            })),
            CANCELLED => Err(DownloadFailure::Cancelled),
            _ => Ok(()),
        }
    }

    async fn cancel(&self) {}

    async fn delete(&self, _model_id: &str) -> Result<(), SpeechSettingsError> {
        Ok(())
    }

    async fn incomplete(&self) -> BTreeSet<String> {
        BTreeSet::new()
    }

    async fn present(&self, model_ids: &[String]) -> BTreeSet<String> {
        model_ids
            .iter()
            .filter(|id| *id == DEFAULT_STT)
            .cloned()
            .collect()
    }

    async fn snapshot_path(&self, model_id: &str) -> Option<String> {
        split_model_id(model_id).ok().and_then(|(_repo, file)| file)
    }

    async fn snapshot_dir(&self, _model_id: &str) -> Option<String> {
        None
    }

    fn cleanup(&self) {}
}

/// The port can be shared between tasks, as the services share it.
fn shareable<T: ?Sized + Send + Sync + 'static>(_port: &Arc<T>) {}

#[tokio::test]
async fn every_port_is_a_shareable_trait_object() {
    let recognizer: Arc<dyn SpeechToText> = Arc::new(FakeRecognizer {
        heard: "hello".to_owned(),
    });
    let gpu: Arc<dyn GpuSpeechToText> = Arc::new(FakeRecognizer {
        heard: "hello".to_owned(),
    });
    let voice: Arc<dyn TextToSpeech> = Arc::new(FakeVoice);
    let settings: Arc<dyn SpeechSettingsRepository> = Arc::new(NoSettings);
    let server: Arc<dyn SpeechModelServer> = Arc::new(FakeServer);
    let files: Arc<dyn ModelFiles> = Arc::new(FakeFiles);
    shareable(&recognizer);
    shareable(&gpu);
    shareable(&voice);
    shareable(&settings);
    shareable(&server);
    shareable(&files);

    // Their futures are `Send`: each is awaited on another task.
    let answers = tokio::spawn(async move {
        (
            recognizer.status(DEFAULT_STT).await.model_ready,
            gpu.running().await,
            voice.status(DEFAULT_TTS).await.reachable,
            settings.load().await.expect("loads").is_none(),
            server.installed().await.expect("lists").len(),
            files.present(&[DEFAULT_STT.to_owned()]).await.len(),
        )
    })
    .await
    .expect("not cancelled");

    assert_eq!(answers, (true, true, true, true, 1, 1));
}

#[tokio::test]
async fn a_gpu_recognizer_serves_where_a_recognizer_is_asked_for() {
    let gpu: Arc<dyn GpuSpeechToText> = Arc::new(FakeRecognizer {
        heard: "hello".to_owned(),
    });
    gpu.load("ggerganov/whisper.cpp/ggml-small.en-q8_0.bin")
        .await
        .expect("loads");

    let recognizer: Arc<dyn SpeechToText> = gpu;
    let heard = recognizer
        .transcribe(
            to_wav(&[0; 3_200], 16_000),
            SMALL_Q8,
            Duration::from_secs(30),
        )
        .await
        .expect("transcribes");

    assert_eq!(heard, "hello");
}

#[tokio::test]
async fn a_voice_stream_outlives_its_text_and_voice() {
    let speaker: Arc<dyn TextToSpeech> = Arc::new(FakeVoice);

    let stream = {
        let text = String::from("Hi!");
        let choice = VoiceChoice {
            model: DEFAULT_TTS.to_owned(),
            voice: "af_heart".to_owned(),
            speed: 1.0,
            sample_rate_hz: None,
        };
        speaker.synthesize(&text, &choice)
    };
    let chunks: Vec<Bytes> = stream.map(|chunk| chunk.expect("a chunk")).collect().await;

    assert_eq!(
        chunks,
        [Bytes::from(vec![0_u8; 6]), Bytes::from_static(b"af_heart")]
    );
}
