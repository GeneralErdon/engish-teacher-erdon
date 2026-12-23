//! The learner's voice recognized on the phone (`vt_device_speech::hearing::DeviceHearing`), as
//! `vt-api`'s `SpeechToText`, with a stand-in for the recognizer behind it
//! (`vt_device_speech::Recognizer`).
//!
//! The stand-in answers from the samples it is given and the number of the call, and spends the
//! tokens it is told, checking its stop signal before each one as the greedy decoders do. It
//! keeps every sample it hears.

use std::collections::VecDeque;
use std::f32::consts::{SQRT_2, TAU};
use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use vt_api::domain::audio::to_wav;
use vt_api::domain::speech::SpeechError;
use vt_api::ports::speech::SpeechToText;
use vt_contracts::audio::INPUT_SAMPLE_RATE_HZ;
use vt_contracts::speech::ModelStatus;
use vt_device_speech::hearing::{DeviceHearing, RECOGNIZER_ID};
use vt_device_speech::{EngineError, ModelSource, Recognizer};

/// Samples per millisecond at 16 kHz.
const SAMPLES_PER_MS: usize = 16;

/// A Whisper model's window.
const WINDOW_S: f32 = 30.0;

/// Time enough for any turn here that is not meant to run out of it.
const LONG: Duration = Duration::from_secs(10);

const SAID: &str = "I goed to the park.";

/// What the recognizer says for the samples of one call, given the call's number from 0.
type Reply = fn(usize, &[f32]) -> String;

fn said(_call: usize, _samples: &[f32]) -> String {
    SAID.to_owned()
}

fn numbered(call: usize, _samples: &[f32]) -> String {
    format!("part{}", call + 1)
}

/// The recognizer's stand-in: see the module's comment.
struct FakeRecognizer {
    reply: Reply,
    /// The tokens and the time each takes, call by call; calls past the list take none.
    pace: Mutex<VecDeque<(usize, Duration)>>,
    heard: Mutex<Vec<Vec<f32>>>,
    running: AtomicUsize,
    stopped: AtomicUsize,
}

impl FakeRecognizer {
    fn new(reply: Reply) -> Arc<Self> {
        Self::paced(reply, [])
    }

    fn paced<const N: usize>(reply: Reply, pace: [(usize, Duration); N]) -> Arc<Self> {
        Arc::new(Self {
            reply,
            pace: Mutex::new(pace.into()),
            heard: Mutex::new(Vec::new()),
            running: AtomicUsize::new(0),
            stopped: AtomicUsize::new(0),
        })
    }

    /// The samples of each call, in order.
    fn heard(&self) -> MutexGuard<'_, Vec<Vec<f32>>> {
        self.heard.lock().expect("the calls")
    }

    fn calls(&self) -> usize {
        self.heard().len()
    }

    fn running(&self) -> usize {
        self.running.load(Ordering::SeqCst)
    }

    /// Calls that ended at their stop signal.
    fn stopped(&self) -> usize {
        self.stopped.load(Ordering::SeqCst)
    }

    /// Wait, half a second at most, for the call in progress to end.
    async fn settle(&self) {
        let deadline = Instant::now() + Duration::from_millis(500);
        while self.running() > 0 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

impl Recognizer for FakeRecognizer {
    fn transcribe(&self, samples: &[f32], stop: &AtomicBool) -> Result<String, EngineError> {
        let call = {
            let mut heard = self.heard();
            heard.push(samples.to_vec());
            heard.len() - 1
        };
        let pace = self.pace.lock().expect("the pace").pop_front();
        let (tokens, each) = pace.unwrap_or_default();
        self.running.fetch_add(1, Ordering::SeqCst);
        let mut stopped = false;
        for _ in 0..tokens {
            if stop.load(Ordering::SeqCst) {
                stopped = true;
                break;
            }
            std::thread::sleep(each);
        }
        self.running.fetch_sub(1, Ordering::SeqCst);
        if stopped {
            self.stopped.fetch_add(1, Ordering::SeqCst);
            return Err(io::Error::other("stopped").into());
        }
        Ok((self.reply)(call, samples))
    }
}

/// How the recognition gets its engine: counted, and failing the first `failures` times.
struct Loader {
    engine: Arc<dyn Recognizer>,
    failures: usize,
    loads: AtomicUsize,
}

impl Loader {
    fn loads(&self) -> usize {
        self.loads.load(Ordering::SeqCst)
    }
}

fn device_hearing(
    engine: Arc<dyn Recognizer>,
    max_s: f32,
    failures: usize,
) -> (DeviceHearing, Arc<Loader>) {
    let loader = Arc::new(Loader {
        engine,
        failures,
        loads: AtomicUsize::new(0),
    });
    let load = Arc::clone(&loader);
    let hearing = DeviceHearing::with_engine(max_s, move || {
        let attempt = load.loads.fetch_add(1, Ordering::SeqCst);
        if attempt < load.failures {
            return Err(io::Error::new(io::ErrorKind::NotFound, "encoder_model.onnx").into());
        }
        Ok(Arc::clone(&load.engine))
    });
    (hearing, loader)
}

/// The recognition with a Whisper-sized window and an engine that loads.
fn hearing(engine: Arc<dyn Recognizer>) -> DeviceHearing {
    device_hearing(engine, WINDOW_S, 0).0
}

/// A 220 Hz tone at `amplitude` (1 is full scale) for `millis`, standing in for a voice.
#[allow(
    clippy::cast_possible_truncation,
    reason = "the amplitude is at most 1"
)]
fn tone(amplitude: f32, millis: usize) -> Vec<i16> {
    let step = TAU * 220.0 / 16_000.0;
    (0..millis * SAMPLES_PER_MS)
        .scan(0.0_f32, |phase, _| {
            let sample = amplitude * phase.sin();
            *phase = (*phase + step) % TAU;
            Some((sample * 32_767.0).round() as i16)
        })
        .collect()
}

fn silence(millis: usize) -> Vec<i16> {
    vec![0; millis * SAMPLES_PER_MS]
}

/// The amplitude of a tone whose RMS is `dbfs`.
fn amplitude(dbfs: f32) -> f32 {
    SQRT_2 * 10_f32.powf(dbfs / 20.0)
}

/// `seconds` of a voice: phrases of 800 ms, each followed by a pause of 200 ms.
fn speech(seconds: usize) -> Vec<i16> {
    (0..seconds)
        .flat_map(|_| [tone(0.3, 800), silence(200)].concat())
        .collect()
}

fn pcm(samples: &[i16]) -> Vec<u8> {
    samples
        .iter()
        .flat_map(|sample| sample.to_le_bytes())
        .collect()
}

/// A turn as the api sends it: a 16 kHz mono PCM16 WAV.
fn wav(samples: &[i16]) -> Vec<u8> {
    let rate = u32::try_from(INPUT_SAMPLE_RATE_HZ).expect("16 kHz");
    to_wav(&pcm(samples), rate)
}

/// A WAV of any format: `format` 1 is PCM and 3 is float.
fn wav_as(format: u16, channels: u16, rate: u32, bits: u16, data: &[u8]) -> Vec<u8> {
    let size = u32::try_from(data.len()).expect("a short clip");
    let block = channels * bits / 8;
    let mut wav = Vec::with_capacity(44 + data.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + size).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&format.to_le_bytes());
    wav.extend_from_slice(&channels.to_le_bytes());
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * u32::from(block)).to_le_bytes());
    wav.extend_from_slice(&block.to_le_bytes());
    wav.extend_from_slice(&bits.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&size.to_le_bytes());
    wav.extend_from_slice(data);
    wav
}

async fn hear_within(
    hearing: &DeviceHearing,
    samples: &[i16],
    limit: Duration,
) -> Result<String, SpeechError> {
    let turn = wav(samples);
    hearing.transcribe(turn, RECOGNIZER_ID, limit).await
}

async fn hear(hearing: &DeviceHearing, samples: &[i16]) -> Result<String, SpeechError> {
    hear_within(hearing, samples, LONG).await
}

/// A failure the call shows and survives. Not `EngineUnreachable`: that one sends a conversation
/// to another engine, and the phone has no other.
fn assert_shown(error: &SpeechError) {
    assert!(
        matches!(error, SpeechError::Provider(provider) if !provider.message.is_empty()),
        "{error:?}"
    );
}

/// A crash as the learner sees it: shown, without the words of the panic.
fn assert_crash_shown(error: &SpeechError) {
    assert_shown(error);
    let message = error.provider_error().message;
    for panic_text in [
        "panic",
        "assertion",
        "the recognizer crashed",
        "loading crashed",
    ] {
        assert!(!message.contains(panic_text), "{message:?}");
    }
}

/// A timeout as the learner sees it: it says that it took too long.
fn assert_timeout_shown(error: &SpeechError) {
    assert_shown(error);
    let message = error.provider_error().message;
    assert!(message.contains("too long"), "{message:?}");
}

fn ready() -> ModelStatus {
    ModelStatus {
        base_url: String::new(),
        model: RECOGNIZER_ID.to_owned(),
        reachable: true,
        model_ready: true,
        detail: None,
    }
}

// ------------------------------------------------------------ the model

#[tokio::test]
async fn the_recognizer_has_a_device_id_and_is_ready_without_loading() {
    let name = RECOGNIZER_ID.strip_prefix("device/");
    assert!(
        name.is_some_and(|model| !model.is_empty() && model != "kokoro"),
        "{RECOGNIZER_ID}"
    );
    let (hearing, loader) = device_hearing(FakeRecognizer::new(said), WINDOW_S, 0);

    assert_eq!(hearing.status(RECOGNIZER_ID).await, ready());
    assert_eq!(loader.loads(), 0, "loaded before it was needed");
}

#[tokio::test]
async fn the_model_loads_on_the_first_turn_and_only_once() {
    let (hearing, loader) = device_hearing(FakeRecognizer::new(said), WINDOW_S, 0);

    assert_eq!(hear(&hearing, &speech(2)).await.expect("text"), SAID);
    assert_eq!(hear(&hearing, &speech(2)).await.expect("text"), SAID);

    assert_eq!(loader.loads(), 1);
}

#[tokio::test]
async fn a_failed_load_fails_that_turn_and_the_next_one_tries_again() {
    let (hearing, loader) = device_hearing(FakeRecognizer::new(said), WINDOW_S, 1);

    let first = hear(&hearing, &speech(2)).await;
    assert_shown(&first.expect_err("the failed load is an error"));

    assert_eq!(hear(&hearing, &speech(2)).await.expect("text"), SAID);
    assert_eq!(loader.loads(), 2);
    hear(&hearing, &speech(2)).await.expect("a transcript");
    assert_eq!(loader.loads(), 2, "a loaded model is loaded again");
}

/// The app's assets without the models: what a broken APK would be.
#[derive(Default)]
struct NoModels {
    reads: AtomicUsize,
}

impl ModelSource for NoModels {
    fn read(&self, name: &str) -> io::Result<Vec<u8>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{name} is not in the app"),
        ))
    }
}

#[tokio::test]
async fn the_real_recognizer_reads_no_model_until_a_turn_and_retries_a_missing_one() {
    let source = Arc::new(NoModels::default());
    let hearing = DeviceHearing::new(source.clone());
    assert_eq!(hearing.status(RECOGNIZER_ID).await, ready());
    assert_eq!(source.reads.load(Ordering::SeqCst), 0, "read at start");

    let first = hear(&hearing, &speech(2)).await;
    assert_shown(&first.expect_err("no model"));
    let reads = source.reads.load(Ordering::SeqCst);
    assert!(reads > 0);

    let second = hear(&hearing, &speech(2)).await;
    assert_shown(&second.expect_err("still no model"));
    let again = source.reads.load(Ordering::SeqCst);
    assert!(again > reads, "not tried again");
}

// ------------------------------------------------------------ the audio

#[tokio::test]
async fn pcm16_reaches_the_recognizer_as_samples_from_minus_one_to_one() {
    let fake = FakeRecognizer::new(said);
    let hearing = hearing(fake.clone());
    // Half a second of the extremes, loud enough to be heard.
    let turn = [0, 16_384, -16_384, i16::MAX, i16::MIN].repeat(1_600);

    hear(&hearing, &turn).await.expect("a transcript");

    let heard = fake.heard();
    assert_eq!(heard.len(), 1);
    // As they are: padding to the model's window is the engine's business.
    assert_eq!(heard[0].len(), turn.len());
    for (sample, expected) in heard[0].iter().zip([0.0_f32, 0.5, -0.5, 1.0, -1.0]) {
        assert!((sample - expected).abs() < 1e-3, "{sample} for {expected}");
    }
}

#[tokio::test]
async fn silence_is_no_text_and_the_recognizer_is_not_run() {
    let fake = FakeRecognizer::new(said);
    let hearing = hearing(fake.clone());

    for (what, turn) in [
        ("digital silence", silence(2_000)),
        ("room noise at -60 dBFS", tone(amplitude(-60.0), 2_000)),
    ] {
        let text = hear(&hearing, &turn).await;
        assert_eq!(text.expect("not an error"), "", "{what}");
    }
    assert_eq!(fake.calls(), 0);
}

#[tokio::test]
async fn a_quiet_voice_is_heard() {
    let fake = FakeRecognizer::new(said);
    let hearing = hearing(fake.clone());
    let quiet = tone(amplitude(-45.0), 2_000);

    assert_eq!(hear(&hearing, &quiet).await.expect("a transcript"), SAID);
    assert_eq!(fake.calls(), 1);
}

#[tokio::test]
async fn the_loudest_30_ms_decide_not_the_whole_turn() {
    // A short word in a long silence: quiet as a whole (-62 dBFS), but not where the word is.
    let hearing = hearing(FakeRecognizer::new(said));
    let word = tone(amplitude(-45.0), 60);
    let turn = [silence(2_000), word, silence(1_000)].concat();

    assert_eq!(hear(&hearing, &turn).await.expect("a transcript"), SAID);
}

#[tokio::test]
async fn a_word_across_two_30_ms_frames_is_still_heard() {
    // 30 ms just above the threshold (-53 dBFS), from 2025 ms: half of it in the 30 ms frame that
    // ends at 2040 ms, half in the next, so each of those frames alone measures -56 dBFS. A window
    // that slides every 10 ms holds 25 ms of it: -53.8 dBFS.
    let fake = FakeRecognizer::new(said);
    let hearing = hearing(fake.clone());
    let word = tone(amplitude(-53.0), 30);
    let turn = [silence(2_025), word, silence(975)].concat();

    assert_eq!(hear(&hearing, &turn).await.expect("a transcript"), SAID);
    assert_eq!(fake.calls(), 1);
}

#[tokio::test]
async fn a_word_just_under_the_threshold_is_silence() {
    let fake = FakeRecognizer::new(said);
    let hearing = hearing(fake.clone());
    let word = tone(amplitude(-57.0), 30);
    let turn = [silence(2_025), word, silence(975)].concat();

    assert_eq!(hear(&hearing, &turn).await.expect("not an error"), "");
    assert_eq!(fake.calls(), 0);
}

#[tokio::test]
async fn an_empty_turn_is_no_text() {
    let fake = FakeRecognizer::new(said);
    let hearing = hearing(fake.clone());

    assert_eq!(hear(&hearing, &[]).await.expect("not an error"), "");
    assert_eq!(fake.calls(), 0);
}

#[tokio::test]
async fn a_wav_that_is_not_16_khz_mono_pcm16_is_an_error() {
    let fake = FakeRecognizer::new(said);
    let hearing = hearing(fake.clone());
    let loud = pcm(&speech(1));
    let cut = wav(&speech(1))[..20].to_vec();

    for (what, bytes) in [
        ("8 kHz", wav_as(1, 1, 8_000, 16, &loud)),
        ("48 kHz", wav_as(1, 1, 48_000, 16, &loud)),
        ("stereo", wav_as(1, 2, 16_000, 16, &loud)),
        ("8-bit", wav_as(1, 1, 16_000, 8, &loud)),
        ("float", wav_as(3, 1, 16_000, 32, &loud)),
        ("a cut header", cut),
        ("not a WAV", b"not a wav, only some text".to_vec()),
        ("no bytes", Vec::new()),
    ] {
        let result = hearing.transcribe(bytes, RECOGNIZER_ID, LONG).await;
        let error = result.expect_err(what);
        assert_shown(&error);
    }
    assert_eq!(fake.calls(), 0);
}

// ------------------------------------------------------------ long turns

#[tokio::test]
async fn a_five_minute_turn_is_cut_and_every_part_transcribed() {
    let fake = FakeRecognizer::new(numbered);
    let hearing = hearing(fake.clone());
    let turn = speech(300);

    let text = hear(&hearing, &turn).await.expect("a transcript");

    let sizes: Vec<usize> = fake.heard().iter().map(Vec::len).collect();
    assert!(sizes.len() >= 10, "{} parts", sizes.len());
    let window = 30 * 1_000 * SAMPLES_PER_MS;
    for size in &sizes {
        assert!(*size <= window, "a part of {size} samples");
    }
    assert_eq!(sizes.iter().sum::<usize>(), turn.len(), "samples left out");
    let expected: Vec<String> = (1..=sizes.len())
        .map(|part| format!("part{part}"))
        .collect();
    assert_eq!(text, expected.join(" "));
}

/// What each of three phrases says, told apart by their loudness.
fn by_loudness(_call: usize, samples: &[f32]) -> String {
    let peak = samples.iter().copied().map(f32::abs).fold(0.0, f32::max);
    let words = if peak < 0.3 {
        " I goed "
    } else if peak < 0.5 {
        ""
    } else {
        "to the park. "
    };
    words.to_owned()
}

#[tokio::test]
async fn the_parts_are_joined_with_one_space() {
    // Three phrases a second apart, with a window of one second: each part holds one phrase.
    let fake = FakeRecognizer::new(by_loudness);
    let (hearing, _) = device_hearing(fake.clone(), 1.0, 0);
    let turn = [
        tone(0.2, 300),
        silence(700),
        tone(0.4, 300),
        silence(700),
        tone(0.6, 300),
    ]
    .concat();

    let text = hear(&hearing, &turn).await.expect("a transcript");

    assert_eq!(fake.calls(), 3);
    // The parts' own spaces go, and a part that says nothing leaves no gap.
    assert_eq!(text, "I goed to the park.");
}

/// What a recognizer says for a stretch of digital silence: Whisper and Moonshine make words up.
fn invents(_call: usize, samples: &[f32]) -> String {
    if samples.iter().all(|sample| *sample == 0.0) {
        "Thank you for watching.".to_owned()
    } else {
        SAID.to_owned()
    }
}

#[tokio::test]
async fn a_silent_part_of_a_long_turn_is_not_sent_to_the_recognizer() {
    // The learner says something, then nothing until the turn ends: the parts after the first are
    // silence, from which a recognizer makes words up.
    let fake = FakeRecognizer::new(invents);
    let (hearing, _) = device_hearing(fake.clone(), 1.0, 0);
    let turn = [tone(0.3, 600), silence(4_000)].concat();

    let text = hear(&hearing, &turn).await.expect("a transcript");

    assert_eq!(text, SAID);
    assert_eq!(fake.calls(), 1);
}

// ------------------------------------------------------------ a crashing engine

fn crashes_first(call: usize, _samples: &[f32]) -> String {
    assert_ne!(call, 0, "the recognizer crashed");
    SAID.to_owned()
}

fn crashes_second(call: usize, _samples: &[f32]) -> String {
    assert_ne!(call, 1, "the recognizer crashed");
    SAID.to_owned()
}

#[tokio::test]
async fn a_crash_fails_that_turn_and_the_next_turn_is_heard() {
    let hearing = hearing(FakeRecognizer::new(crashes_first));

    let first = hear(&hearing, &speech(2)).await;
    assert_crash_shown(&first.expect_err("the crash is an error"));

    assert_eq!(hear(&hearing, &speech(2)).await.expect("text"), SAID);
}

#[tokio::test]
async fn a_crash_in_a_later_part_fails_the_turn_and_the_next_is_heard() {
    let (hearing, _) = device_hearing(FakeRecognizer::new(crashes_second), 1.0, 0);

    let first = hear(&hearing, &tone(0.3, 3_000)).await;
    assert_crash_shown(&first.expect_err("the crash is an error"));

    assert_eq!(hear(&hearing, &speech(1)).await.expect("text"), SAID);
}

#[tokio::test]
async fn a_crash_while_loading_fails_that_turn_and_the_next_one_loads() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&attempts);
    let hearing = DeviceHearing::with_engine(WINDOW_S, move || {
        let attempt = counted.fetch_add(1, Ordering::SeqCst);
        assert_ne!(attempt, 0, "loading crashed");
        Ok(FakeRecognizer::new(said))
    });

    let first = hear(&hearing, &speech(2)).await;
    assert_crash_shown(&first.expect_err("the crash is an error"));

    assert_eq!(hear(&hearing, &speech(2)).await.expect("text"), SAID);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
}

// ------------------------------------------------------------ running out of time

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn past_the_timeout_the_recognizer_stops_at_the_next_token() {
    // Two seconds of decoding, for a turn allowed 200 ms.
    let fake = FakeRecognizer::paced(said, [(100, Duration::from_millis(20))]);
    let hearing = hearing(fake.clone());
    let turn = speech(1);

    let asked = Instant::now();
    let result = hear_within(&hearing, &turn, Duration::from_millis(200)).await;
    let waited = asked.elapsed();

    assert_timeout_shown(&result.expect_err("past the timeout"));
    assert!(waited < Duration::from_millis(1_000), "waited {waited:?}");
    fake.settle().await;
    assert_eq!(fake.running(), 0, "still decoding");
    assert_eq!(fake.stopped(), 1);

    // The next turn does not wait for the rest of the first.
    let asked = Instant::now();
    assert_eq!(hear(&hearing, &turn).await.expect("a transcript"), SAID);
    let waited = asked.elapsed();
    assert!(waited < Duration::from_millis(600), "waited {waited:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_turn_stops_the_recognizer_too() {
    let fake = FakeRecognizer::paced(said, [(100, Duration::from_millis(20))]);
    let hearing = hearing(fake.clone());

    let turn = hearing.transcribe(wav(&speech(1)), RECOGNIZER_ID, LONG);
    let cut_short = tokio::time::timeout(Duration::from_millis(200), turn).await;

    assert!(cut_short.is_err(), "the turn ended on its own");
    assert_eq!(fake.calls(), 1, "the recognizer never started");
    fake.settle().await;
    assert_eq!(fake.running(), 0, "still decoding");
    assert_eq!(fake.stopped(), 1);

    let asked = Instant::now();
    assert_eq!(hear(&hearing, &speech(1)).await.expect("text"), SAID);
    let waited = asked.elapsed();
    assert!(waited < Duration::from_millis(600), "waited {waited:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn past_the_timeout_no_further_part_is_started() {
    // Three parts or more; the first alone takes half a second, for a turn allowed 200 ms.
    let fake = FakeRecognizer::paced(numbered, [(5, Duration::from_millis(100))]);
    let (hearing, _) = device_hearing(fake.clone(), 1.0, 0);
    let turn = tone(0.3, 3_000);

    let result = hear_within(&hearing, &turn, Duration::from_millis(200)).await;

    assert_timeout_shown(&result.expect_err("past the timeout"));
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(fake.calls(), 1, "a part started after the timeout");
}
