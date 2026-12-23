//! The real models, as the phone runs them, from `packages/device-speech/models`. Ignored by
//! default: fetch the models first (`--all` for the builds and recognizers only measured).
//!
//! ```text
//! uv run --no-project scripts/device_models.py packages/device-speech/models --all
//! cargo test --offline -p vt-device-speech --test real_models -- --ignored --test-threads=1
//! ```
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

fn models() -> Arc<dyn ModelSource> {
    Arc::new(Folder(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("models"),
    ))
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
        folder: Folder(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("models")),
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
