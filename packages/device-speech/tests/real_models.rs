//! The real models, as the phone runs them, from `packages/device-speech/models`. Ignored by
//! default: fetch the models first (`--all` for the builds and recognizers only measured).
//!
//! ```text
//! uv run --no-project scripts/device_models.py packages/device-speech/models --all
//! cargo test --offline -p vt-device-speech --test real_models -- --ignored --test-threads=1
//! ```
//!
//! `VT_DEVICE_MODELS` names another folder laid out the same way, to try a build before it
//! replaces the one in `models/`.
//!
//! Kokoro says the test set's correct sentences (`measure/sentences.json`) and each recognizer
//! must hear them as said. A learner's mistakes are the measurement's business: every recognizer
//! tidies some of them. Whisper's int8 build is left out: its encoder gives garbage on `RTen`.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::StreamExt;
use loqui_g2p::{Dialect, G2p, OovFallback};
use rustfft::FftPlanner;
use rustfft::num_complex::Complex;
use serde_json::Value;
use vt_api::domain::audio::to_wav;
use vt_api::domain::speech::VoiceChoice;
use vt_api::ports::speech::{SpeechToText, TextToSpeech};
use vt_contracts::audio::{INPUT_SAMPLE_RATE_HZ, OUTPUT_SAMPLE_RATE_HZ};
use vt_device_speech::hearing::{DeviceHearing, RECOGNIZER_ID};
use vt_device_speech::kokoro::Kokoro;
use vt_device_speech::models::device_speech;
use vt_device_speech::moonshine::Moonshine;
use vt_device_speech::resample::to_16_khz;
use vt_device_speech::voice::{DeviceVoice, KOKORO_ID};
use vt_device_speech::wer::word_error_rate;
use vt_device_speech::{Folder, ModelSource, Recognizer, Speaker};

const SENTENCES: &str = include_str!("../measure/sentences.json");

/// Unvoiced stretches ("s", "f", "sh", pauses): where Kokoro's spectrum is empty.
const HISSING: &str = "Sit still, she said softly; the fish is fresh.";

/// What the tutor asks about a learner's weekend: the sentence the phone's whistle was heard in.
const WEEKEND: &str =
    "That sounds like a lovely weekend. What did you enjoy the most about the trip?";

/// `packages/device-speech/models`, or the folder `VT_DEVICE_MODELS` names.
fn folder() -> PathBuf {
    std::env::var_os("VT_DEVICE_MODELS").map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("models"),
        PathBuf::from,
    )
}

fn models() -> Arc<dyn ModelSource> {
    Arc::new(Folder(folder()))
}

fn correct_sentences() -> Vec<String> {
    let set: Value = serde_json::from_str(SENTENCES).expect("JSON");
    set["correct"]
        .as_array()
        .expect("the correct sentences")
        .iter()
        .map(|sentence| sentence.as_str().expect("a sentence").to_owned())
        .collect()
}

fn phonemes(text: &str) -> String {
    let g2p = G2p::new(Dialect::American, OovFallback::Neural).expect("loqui-g2p");
    g2p.phonemize(text)
}

#[allow(clippy::cast_precision_loss, reason = "seconds of audio")]
fn seconds(samples: &[f32], rate: usize) -> f32 {
    samples.len() as f32 / rate as f32
}

#[allow(clippy::cast_precision_loss, reason = "seconds of audio")]
fn rms(samples: &[f32]) -> f32 {
    (samples.iter().map(|sample| sample * sample).sum::<f32>() / samples.len() as f32).sqrt()
}

/// Kokoro's audio for a sentence: every sample a number, loud enough to hear, and about as long
/// as the sentence takes to say.
fn assert_audible(what: &str, samples: &[f32]) {
    assert!(
        samples.iter().all(|sample| sample.is_finite()),
        "{what}: not a number in the audio"
    );
    let length = seconds(samples, OUTPUT_SAMPLE_RATE_HZ);
    assert!((1.0..8.0).contains(&length), "{what}: {length} s");
    let peak = samples.iter().copied().map(f32::abs).fold(0.0, f32::max);
    assert!(peak > 0.05, "{what}: peak {peak}");
    assert!(rms(samples) > 0.01, "{what}: RMS {}", rms(samples));
}

/// What the phone's voice says for `text` with `voice`, as samples at 24 kHz.
async fn say(text: &str, voice: &str) -> Vec<f32> {
    say_at(text, voice, 1.0).await
}

/// [`say`] at the learner's `speed`.
async fn say_at(text: &str, voice: &str, speed: f64) -> Vec<f32> {
    let device = DeviceVoice::new(models());
    let choice = VoiceChoice {
        model: KOKORO_ID.to_owned(),
        voice: voice.to_owned(),
        speed,
        sample_rate_hz: None,
    };
    let mut audio = device.synthesize(text, &choice);
    let mut samples = Vec::new();
    while let Some(chunk) = audio.next().await {
        let chunk = chunk.expect("audio");
        let (pairs, rest) = chunk.as_chunks::<2>();
        assert!(rest.is_empty(), "half a sample");
        samples.extend(
            pairs
                .iter()
                .map(|pair| f32::from(i16::from_le_bytes(*pair)) / 32_768.0),
        );
    }
    samples
}

/// 24 kHz samples as the WAV of a turn.
#[allow(clippy::cast_possible_truncation, reason = "clamped to 16 bits")]
fn turn(samples: &[f32]) -> Vec<u8> {
    let pcm: Vec<u8> = to_16_khz(samples)
        .iter()
        .flat_map(|sample| ((sample.clamp(-1.0, 1.0) * 32_767.0) as i16).to_le_bytes())
        .collect();
    to_wav(&pcm, u32::try_from(INPUT_SAMPLE_RATE_HZ).expect("16 kHz"))
}

// ------------------------------------------------------------ Kokoro

#[test]
#[ignore = "needs the models: scripts/device_models.py --all"]
fn every_kokoro_build_fetched_speaks_numbers_you_can_hear() {
    let source = models();
    let phonemes = phonemes(HISSING);
    let mut builds = 0;
    for build in ["quantized", "q8f16", "f32"] {
        let name = format!("kokoro/{build}.onnx");
        if source.read(&name).is_err() {
            continue;
        }
        builds += 1;
        let kokoro = Kokoro::load_build(&source, &name).expect("Kokoro");
        let samples = kokoro
            .speak(&phonemes, "af_heart", 1.0)
            .unwrap_or_else(|error| panic!("{build}: {error}"));
        assert_audible(build, &samples);
    }
    assert!(builds > 0, "no Kokoro build in models/");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the models: scripts/device_models.py"]
async fn the_phones_voice_speaks_american_and_british() {
    for voice in ["af_heart", "bf_emma", "am_michael", "bm_george"] {
        let samples = say(HISSING, voice).await;
        assert_audible(voice, &samples);
    }
}

/// The spectrum's frame and hop, in samples, and the bins on each side a bin is compared with.
const FRAME: usize = 2048;
const HOP: usize = 512;
const AROUND: usize = 20;

/// The middle value; the mean of the two middle ones for an even count.
fn median(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    let middle = values.len() / 2;
    if values.len().is_multiple_of(2) {
        f64::midpoint(values[middle - 1], values[middle])
    } else {
        values[middle]
    }
}

/// How far a steady tone near `hz` (within 30 Hz) stands above the spectrum around it, in dB.
///
/// Each bin's level over the whole sentence is its median over time: speech comes and goes, a
/// tone stays. That level is compared with the median of the 41 bins around it. A Hann window of
/// 2048 samples every 512, padded as `scipy.signal.stft` pads.
#[allow(clippy::cast_precision_loss, reason = "sample and bin counts")]
fn steady_tone_db(samples: &[f32], hz: f64) -> f64 {
    let mut padded = vec![0.0; FRAME / 2];
    padded.extend(samples.iter().copied().map(f64::from));
    padded.resize(padded.len() + FRAME / 2, 0.0);
    let short = (padded.len() - FRAME) % HOP;
    if short > 0 {
        padded.resize(padded.len() + HOP - short, 0.0);
    }
    let hann: Vec<f64> = (0..FRAME)
        .map(|n| 0.5 - 0.5 * (std::f64::consts::TAU * n as f64 / FRAME as f64).cos())
        .collect();
    let scale: f64 = hann.iter().sum();
    let fft = FftPlanner::new().plan_fft_forward(FRAME);
    let bins = FRAME / 2 + 1;
    let mut levels = vec![Vec::new(); bins];
    let mut spectrum = vec![Complex::default(); FRAME];
    for frame in padded.windows(FRAME).step_by(HOP) {
        for ((value, sample), weight) in spectrum.iter_mut().zip(frame).zip(&hann) {
            *value = Complex::new(sample * weight, 0.0);
        }
        fft.process(&mut spectrum);
        for (level, value) in levels.iter_mut().zip(&spectrum) {
            level.push(20.0 * (value.norm() / scale + 1e-9).log10());
        }
    }
    let typical: Vec<f64> = levels.iter_mut().map(|level| median(level)).collect();
    let bin_hz = OUTPUT_SAMPLE_RATE_HZ as f64 / FRAME as f64;
    (AROUND..bins - AROUND)
        .filter(|&bin| (bin as f64 * bin_hz - hz).abs() < 30.0)
        .map(|bin| typical[bin] - median(&mut typical[bin - AROUND..=bin + AROUND].to_vec()))
        .fold(f64::NEG_INFINITY, f64::max)
}

#[test]
fn a_steady_tone_stands_out_of_noise_and_nothing_else_does() {
    // Noise, and a tone at 4800 Hz 6 dB under it, for 3 s: the tone stands out, 9600 Hz does not.
    let mut seed = 0x2545_f491_u32;
    let samples: Vec<f32> = (0..3 * OUTPUT_SAMPLE_RATE_HZ)
        .map(|n| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            #[allow(clippy::cast_precision_loss, reason = "a test signal")]
            let (noise, t) = (
                seed as f32 / u32::MAX as f32 - 0.5,
                n as f32 / OUTPUT_SAMPLE_RATE_HZ as f32,
            );
            0.2 * noise + 0.04 * (std::f32::consts::TAU * 4_800.0 * t).sin()
        })
        .collect();

    let tone = steady_tone_db(&samples, 4_800.0);
    let none = steady_tone_db(&samples, 9_600.0);

    assert!(
        tone > WHISTLE_DB + 3.0,
        "the tone stands {tone:.1} dB above the noise"
    );
    assert!(none.abs() < 3.0, "nothing at 9600 Hz, yet {none:.1} dB");
}

/// A steady tone this far above its neighbours is a whistle. In these three voices, Kokoro on
/// `RTen` with the export's `atan2` stood 18.5 to 24.6 dB above them; with torch's, 2.4 to 9.6.
const WHISTLE_DB: f64 = 14.0;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the models: scripts/device_models.py"]
async fn the_phones_voice_has_no_whistle() {
    let mut whistles = Vec::new();
    for voice in ["af_heart", "am_michael", "bf_emma"] {
        let samples = say(WEEKEND, voice).await;
        assert_audible(voice, &samples);
        // Kokoro's last STFT steps 5 samples at a time, 4800 times a second: a phase wrong at
        // every step is a tone at 4800 Hz, and its harmonic at 9600.
        for hz in [4_800.0, 9_600.0] {
            let tone = steady_tone_db(&samples, hz);
            println!("{voice}: {tone:.1} dB at {hz} Hz");
            if tone > WHISTLE_DB {
                whistles.push(format!("{voice}: {tone:.1} dB at {hz} Hz"));
            }
        }
    }
    assert!(
        whistles.is_empty(),
        "a steady tone in the phone's voice: {whistles:#?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the models: scripts/device_models.py"]
async fn the_learners_speed_changes_the_pace_of_the_phones_voice() {
    // The settings' bounds: 0.7 to 1.3.
    let slow = say_at(HISSING, "af_heart", 0.8).await;
    let fast = say_at(HISSING, "af_heart", 1.2).await;

    let (slow_s, fast_s) = (
        seconds(&slow, OUTPUT_SAMPLE_RATE_HZ),
        seconds(&fast, OUTPUT_SAMPLE_RATE_HZ),
    );
    assert!(slow_s > fast_s * 1.25, "0.8: {slow_s} s, 1.2: {fast_s} s");
}

// ------------------------------------------------------------ the recognizers

/// Each correct sentence said by the shipped Kokoro, at 16 kHz.
fn spoken_sentences() -> Vec<(String, Vec<f32>)> {
    let kokoro = Kokoro::load(&models()).expect("Kokoro");
    let g2p = G2p::new(Dialect::American, OovFallback::Neural).expect("loqui-g2p");
    correct_sentences()
        .into_iter()
        .map(|sentence| {
            let samples = kokoro
                .speak(&g2p.phonemize(&sentence), "af_heart", 1.0)
                .expect("Kokoro's audio");
            (sentence, to_16_khz(&samples))
        })
        .collect()
}

/// The recognizer in the folder `name` hears every correct sentence as said, or nearly.
fn assert_hears_correct_sentences(name: &str) {
    let recognizer = Moonshine::load(&*models(), name).expect("the recognizer");
    let stop = AtomicBool::new(false);
    let mut errors = Vec::new();
    let mut total = 0.0;
    for (sentence, samples) in spoken_sentences() {
        let text = recognizer
            .transcribe(&samples, &stop)
            .expect("a transcript");
        let error_rate = word_error_rate(&sentence, &text);
        total += error_rate;
        // One word wrong in a short sentence, at most.
        if error_rate > 0.0 {
            println!("{name}: {sentence:?} heard as {text:?}: {error_rate:.2}");
        }
        if error_rate > 0.2 {
            errors.push(format!("{sentence:?} heard as {text:?}: {error_rate:.2}"));
        }
    }
    assert!(errors.is_empty(), "{name}: {errors:#?}");
    #[allow(clippy::cast_precision_loss, reason = "30 sentences")]
    let mean = total / correct_sentences().len() as f64;
    println!("{name}: a mean word error rate of {mean:.3}");
    assert!(mean < 0.05, "{name}: a mean word error rate of {mean:.3}");
}

#[test]
#[ignore = "needs the models: scripts/device_models.py --all"]
fn moonshine_tiny_hears_kokoro_as_said() {
    assert_hears_correct_sentences("moonshine-tiny");
}

#[test]
#[ignore = "needs the models: scripts/device_models.py"]
fn moonshine_base_hears_kokoro_as_said() {
    assert_hears_correct_sentences("moonshine-base");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the models: scripts/device_models.py"]
async fn the_phone_hears_what_it_says() {
    let hearing = DeviceHearing::new(models());
    for sentence in correct_sentences().iter().take(5) {
        let samples = say(sentence, "af_heart").await;

        let heard = hearing.transcribe(turn(&samples), RECOGNIZER_ID, Duration::from_secs(60));
        let text = heard.await.expect("a transcript");

        let error_rate = word_error_rate(sentence, &text);
        assert!(
            error_rate <= 0.2,
            "{sentence:?} heard as {text:?}: {error_rate}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the models: scripts/device_models.py"]
async fn silence_is_heard_as_nothing() {
    let hearing = DeviceHearing::new(models());
    let silence = vec![0.0; 3 * OUTPUT_SAMPLE_RATE_HZ];

    let heard = hearing.transcribe(turn(&silence), RECOGNIZER_ID, Duration::from_secs(60));

    assert_eq!(heard.await.expect("not an error"), "");
}

// ------------------------------------------------------------ the speed check

/// The models folder, with every read kept.
struct Counted {
    folder: Folder,
    read: Mutex<Vec<String>>,
}

impl Counted {
    fn times(&self, name: &str) -> usize {
        self.read
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|read| *read == name)
            .count()
    }
}

impl ModelSource for Counted {
    fn read(&self, name: &str) -> std::io::Result<Vec<u8>> {
        self.read
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(name.to_owned());
        self.folder.read(name)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the models: scripts/device_models.py"]
async fn the_speed_check_loads_both_models_again_after_a_call() {
    let counted = Arc::new(Counted {
        folder: Folder(folder()),
        read: Mutex::default(),
    });
    let source = Arc::clone(&counted) as Arc<dyn ModelSource>;
    let speech = device_speech(&source);
    let sentence = "What did you enjoy the most about the trip?";
    // A call: the tutor speaks, the learner is heard.
    let choice = VoiceChoice {
        model: KOKORO_ID.to_owned(),
        voice: "af_heart".to_owned(),
        speed: 1.0,
        sample_rate_hz: None,
    };
    let mut spoken = Vec::new();
    let mut audio = speech.tts.synthesize(sentence, &choice);
    while let Some(chunk) = audio.next().await {
        spoken.extend_from_slice(&chunk.expect("audio"));
    }
    let rate = u32::try_from(INPUT_SAMPLE_RATE_HZ).expect("16 kHz");
    let wav = to_wav(&speech.measure.for_hearing(&spoken), rate);
    let heard = speech
        .stt
        .transcribe(wav.clone(), RECOGNIZER_ID, Duration::from_secs(60))
        .await
        .expect("a transcript");
    assert!(word_error_rate(sentence, &heard) <= 0.2, "{heard:?}");

    speech.measure.unload();
    let loaded = speech.measure.load("af_heart").await.expect("both models");

    assert!(loaded.voice > Duration::ZERO && loaded.recognition > Duration::ZERO);
    // Read again: the times are of real loads.
    assert_eq!(counted.times("kokoro/q8f16.onnx"), 2);
    assert_eq!(counted.times("moonshine-base/encoder.onnx"), 2);
    let again = speech
        .stt
        .transcribe(wav, RECOGNIZER_ID, Duration::from_secs(60))
        .await
        .expect("a transcript");
    assert_eq!(again, heard, "the reloaded recognizer hears the same");
    assert_eq!(
        counted.times("moonshine-base/encoder.onnx"),
        2,
        "no third load"
    );
}
