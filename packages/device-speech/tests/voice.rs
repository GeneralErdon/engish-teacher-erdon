//! The tutor's voice on the phone (`vt_device_speech::voice::DeviceVoice`), as `vt-api`'s
//! `TextToSpeech`, with a stand-in for Kokoro behind it (`vt_device_speech::Speaker`).
//!
//! The stand-in behaves as Kokoro does where it matters here: it fails on phonemes with no Kokoro
//! token or with more than 510 (its context), it takes the time it is told per chunk, and its audio
//! has a length that tells which call made it. The phonemes are loqui-g2p's, for real.

use std::collections::BTreeSet;
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures::StreamExt;
use vt_api::domain::speech::{SpeechError, VoiceChoice};
use vt_api::ports::speech::TextToSpeech;
use vt_contracts::speech::{Accent, Gender, ModelStatus, Voice};
use vt_device_speech::phonemes::phoneme_ids;
use vt_device_speech::voice::{DeviceVoice, KOKORO_ID, VOICES};
use vt_device_speech::{EngineError, ModelSource, Speaker};

/// Kokoro's context, 512, less its two pads.
const LIMIT: usize = 510;

/// Samples the stand-in makes per Kokoro token.
const SAMPLES_PER_TOKEN: usize = 10;

/// One call to the stand-in.
#[derive(Debug, Clone)]
struct Spoken {
    phonemes: String,
    voice: String,
    speed: f32,
}

/// Kokoro's stand-in: see the module's comment.
#[derive(Default)]
struct FakeKokoro {
    delay: Duration,
    spoken: Mutex<Vec<Spoken>>,
    started: AtomicUsize,
    running: AtomicUsize,
    most_at_once: AtomicUsize,
}

impl FakeKokoro {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn taking(delay: Duration) -> Arc<Self> {
        Arc::new(Self {
            delay,
            ..Self::default()
        })
    }

    fn spoken(&self) -> Vec<Spoken> {
        self.spoken.lock().expect("the calls").clone()
    }

    fn started(&self) -> usize {
        self.started.load(Ordering::SeqCst)
    }

    fn most_at_once(&self) -> usize {
        self.most_at_once.load(Ordering::SeqCst)
    }
}

impl Speaker for FakeKokoro {
    fn speak(&self, phonemes: &str, voice: &str, speed: f32) -> Result<Vec<f32>, EngineError> {
        self.started.fetch_add(1, Ordering::SeqCst);
        let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.most_at_once.fetch_max(now, Ordering::SeqCst);
        std::thread::sleep(self.delay);
        self.running.fetch_sub(1, Ordering::SeqCst);
        self.spoken.lock().expect("the calls").push(Spoken {
            phonemes: phonemes.to_owned(),
            voice: voice.to_owned(),
            speed,
        });
        let tokens = phoneme_ids(phonemes).len();
        if tokens == 0 || tokens > LIMIT {
            return Err(io::Error::other(format!("{tokens} tokens: not Kokoro input")).into());
        }
        Ok(vec![0.25; tokens * SAMPLES_PER_TOKEN])
    }
}

/// A stand-in that always says the same samples.
struct Fixed(Vec<f32>);

impl Speaker for Fixed {
    fn speak(&self, _phonemes: &str, _voice: &str, _speed: f32) -> Result<Vec<f32>, EngineError> {
        Ok(self.0.clone())
    }
}

/// How the voice gets its engine: counted, and failing the first `failures` times.
struct Loader {
    engine: Arc<dyn Speaker>,
    failures: usize,
    loads: AtomicUsize,
}

impl Loader {
    fn loads(&self) -> usize {
        self.loads.load(Ordering::SeqCst)
    }
}

fn device_voice(engine: Arc<dyn Speaker>, failures: usize) -> (DeviceVoice, Arc<Loader>) {
    let loader = Arc::new(Loader {
        engine,
        failures,
        loads: AtomicUsize::new(0),
    });
    let load = Arc::clone(&loader);
    let voice = DeviceVoice::with_engine(move || {
        let attempt = load.loads.fetch_add(1, Ordering::SeqCst);
        if attempt < load.failures {
            return Err(io::Error::new(io::ErrorKind::NotFound, "model_quantized.onnx").into());
        }
        Ok(Arc::clone(&load.engine))
    });
    (voice, loader)
}

fn choice(voice: &str) -> VoiceChoice {
    VoiceChoice {
        model: KOKORO_ID.to_owned(),
        voice: voice.to_owned(),
        speed: 1.0,
        sample_rate_hz: None,
    }
}

async fn say(voice: &DeviceVoice, text: &str) -> Vec<Result<Bytes, SpeechError>> {
    voice.synthesize(text, &choice("af_heart")).collect().await
}

/// The audio of a reply that must not fail, as one buffer.
fn audio(items: Vec<Result<Bytes, SpeechError>>) -> Vec<u8> {
    items
        .into_iter()
        .flat_map(|item| item.expect("audio, not an error").to_vec())
        .collect()
}

/// `count` sentences, each a chunk of its own.
fn sentences(count: usize) -> String {
    vec!["We talked about the weather."; count].join(" ")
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
    for panic_text in ["panic", "assertion", "Kokoro crashed", "loading crashed"] {
        assert!(!message.contains(panic_text), "{message:?}");
    }
}

fn ready() -> ModelStatus {
    ModelStatus {
        base_url: String::new(),
        model: KOKORO_ID.to_owned(),
        reachable: true,
        model_ready: true,
        detail: None,
    }
}

// ------------------------------------------------------------ loading

#[tokio::test]
async fn kokoro_loads_on_the_first_reply_and_only_once() {
    let (voice, loader) = device_voice(FakeKokoro::new(), 0);
    assert_eq!(voice.status(KOKORO_ID).await, ready());
    assert_eq!(loader.loads(), 0, "loaded before it was needed");

    audio(say(&voice, "Hello there.").await);
    audio(say(&voice, "Hello again.").await);

    assert_eq!(loader.loads(), 1);
}

#[tokio::test]
async fn a_failed_load_fails_that_reply_and_the_next_one_tries_again() {
    let (voice, loader) = device_voice(FakeKokoro::new(), 1);

    let first = say(&voice, "Hello there.").await;
    let error = first.iter().find_map(|item| item.as_ref().err());
    assert_shown(error.expect("the failed load is an error"));
    assert!(
        first.iter().flatten().all(Bytes::is_empty),
        "audio without a model"
    );

    let second = audio(say(&voice, "Hello there.").await);
    assert!(!second.is_empty(), "no audio once loaded");
    assert_eq!(loader.loads(), 2);

    audio(say(&voice, "Hello again.").await);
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
async fn the_real_voice_reads_no_model_until_a_reply_and_retries_a_missing_one() {
    let source = Arc::new(NoModels::default());
    let voice = DeviceVoice::new(source.clone());
    assert_eq!(voice.status(KOKORO_ID).await, ready());
    assert_eq!(source.reads.load(Ordering::SeqCst), 0, "read at start");

    let first = say(&voice, "Hello there.").await;
    let error = first.iter().find_map(|item| item.as_ref().err());
    assert_shown(error.expect("no model"));
    let reads = source.reads.load(Ordering::SeqCst);
    assert!(reads > 0);

    let second = say(&voice, "Hello there.").await;
    let error = second.iter().find_map(|item| item.as_ref().err());
    assert_shown(error.expect("still no model"));
    let again = source.reads.load(Ordering::SeqCst);
    assert!(again > reads, "not tried again");
}

// ------------------------------------------------------------ the audio

#[tokio::test]
async fn the_reply_streams_chunk_by_chunk_as_whole_pcm16_samples() {
    let fake = FakeKokoro::new();
    let (voice, _) = device_voice(fake.clone(), 0);

    let items = say(&voice, "Good morning, Ana. How are you today? I am fine.").await;

    let spoken = fake.spoken();
    assert_eq!(spoken.len(), 4, "{spoken:?}");
    // One item per chunk, in order, each that chunk's samples as PCM16.
    let sizes: Vec<usize> = items
        .into_iter()
        .map(|item| item.expect("audio").len())
        .collect();
    let expected: Vec<usize> = spoken
        .iter()
        .map(|call| phoneme_ids(&call.phonemes).len() * SAMPLES_PER_TOKEN * 2)
        .collect();
    assert_eq!(sizes, expected);
    // Kokoro hears each chunk's closing mark: it shapes the intonation.
    let ends: Vec<Option<char>> = spoken
        .iter()
        .map(|call| call.phonemes.chars().next_back())
        .collect();
    assert_eq!(ends, [Some(','), Some('.'), Some('?'), Some('.')]);
}

#[tokio::test]
async fn samples_become_pcm16_little_endian_clipped_at_full_scale() {
    let samples = vec![0.0, 0.5, -0.5, 1.0, -1.0, 1.5, -1.5];
    let (voice, _) = device_voice(Arc::new(Fixed(samples)), 0);

    let pcm = audio(say(&voice, "Hello there.").await);

    let (pairs, rest) = pcm.as_chunks::<2>();
    assert!(rest.is_empty(), "half a sample");
    let values: Vec<i16> = pairs.iter().map(|pair| i16::from_le_bytes(*pair)).collect();
    assert_eq!(values.len(), 7, "{pcm:?}");
    assert_eq!(values[0], 0);
    assert!((16_383..=16_384).contains(&values[1]), "{values:?}");
    assert!((-16_384..=-16_383).contains(&values[2]), "{values:?}");
    assert_eq!(values[3], i16::MAX);
    assert!(values[4] <= -32_767, "{values:?}");
    assert_eq!(values[5], i16::MAX);
    assert!(values[6] <= -32_767, "{values:?}");
}

#[tokio::test]
async fn the_chosen_voice_and_speed_reach_kokoro() {
    let fake = FakeKokoro::new();
    let (voice, _) = device_voice(fake.clone(), 0);
    let slower = VoiceChoice {
        speed: 0.8,
        ..choice("am_michael")
    };

    let items: Vec<_> = voice.synthesize("Hello there.", &slower).collect().await;
    audio(items);

    let spoken = fake.spoken();
    assert_eq!(spoken.len(), 1);
    assert_eq!(spoken[0].voice, "am_michael");
    assert!((spoken[0].speed - 0.8).abs() < 1e-6, "{}", spoken[0].speed);
}

#[tokio::test]
async fn a_british_voice_speaks_british_phonemes() {
    let fake = FakeKokoro::new();
    let (voice, _) = device_voice(fake.clone(), 0);

    for id in ["af_heart", "bf_emma"] {
        let items: Vec<_> = voice
            .synthesize("Better water.", &choice(id))
            .collect()
            .await;
        audio(items);
    }

    let spoken = fake.spoken();
    assert_eq!(spoken.len(), 2);
    assert_eq!(spoken[1].voice, "bf_emma");
    // American "bˈɛɾəɹ wˈɔɾəɹ.", British "bˈɛtə wˈɔːtə.": not the same.
    assert_ne!(spoken[0].phonemes, spoken[1].phonemes);
}

// ------------------------------------------------------------ text Kokoro cannot say

#[tokio::test]
async fn an_emoji_only_reply_is_no_audio_and_no_error() {
    let fake = FakeKokoro::new();
    let (voice, _) = device_voice(fake.clone(), 0);

    let pcm = audio(say(&voice, "😀🎉👍").await);

    assert!(pcm.is_empty(), "{} bytes", pcm.len());
    // Nothing Kokoro can say, so Kokoro is not asked.
    assert!(fake.spoken().is_empty(), "{:?}", fake.spoken());
}

#[tokio::test]
async fn words_around_an_emoji_are_still_said() {
    let (voice, _) = device_voice(FakeKokoro::new(), 0);

    let pcm = audio(say(&voice, "Great job 👍 really.").await);

    assert!(!pcm.is_empty(), "the words were dropped with the emoji");
}

#[tokio::test]
async fn hard_text_gives_short_or_no_audio_never_an_error() {
    let fake = FakeKokoro::new();
    let (voice, _) = device_voice(fake.clone(), 0);
    let endless = ["and then we walked to the river"; 40].join(" ");
    let hard = [
        "Vale, me gusta mucho la paella valenciana de mi abuela.",
        "Look at https://example.com/a/very/long/path?with=query&and=more#end now.",
        endless.as_str(),
        "...",
        "—",
        "1,000,000,000",
        "",
    ];

    for text in hard {
        let items = say(&voice, text).await;
        assert!(items.iter().all(Result::is_ok), "{text:?}: {items:?}");
    }
    // The long one was cut to fit Kokoro's context, not refused.
    for call in fake.spoken() {
        assert!(phoneme_ids(&call.phonemes).len() <= LIMIT, "{call:?}");
    }
}

#[tokio::test]
async fn a_sentence_over_kokoros_context_is_said_in_parts() {
    let fake = FakeKokoro::new();
    let (voice, _) = device_voice(fake.clone(), 0);
    let endless = ["and then we walked to the river"; 40].join(" ");

    let pcm = audio(say(&voice, &endless).await);

    assert!(!pcm.is_empty(), "the long sentence was refused");
    let spoken = fake.spoken();
    assert!(spoken.len() >= 2, "{} parts", spoken.len());
}

// ------------------------------------------------------------ interrupting and overlapping

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_reply_stops_after_the_chunk_being_computed() {
    let fake = FakeKokoro::taking(Duration::from_millis(100));
    let (voice, _) = device_voice(fake.clone(), 0);

    let mut reply = voice.synthesize(&sentences(10), &choice("af_heart"));
    reply.next().await.expect("a chunk").expect("audio");
    drop(reply);

    tokio::time::sleep(Duration::from_millis(700)).await;
    let started = fake.started();
    // The chunk handed over, at most one waiting in the channel, and the one being computed.
    assert!(started <= 3, "{started} chunks started");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(fake.started(), started, "went on after the drop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_reply_holds_up_the_next_by_one_chunk_at_most() {
    let fake = FakeKokoro::taking(Duration::from_millis(200));
    let (voice, _) = device_voice(fake, 0);

    let mut interrupted = voice.synthesize(&sentences(12), &choice("af_heart"));
    let first = interrupted.next().await;
    first.expect("a chunk").expect("audio");
    drop(interrupted);
    let asked = Instant::now();
    let mut following = voice.synthesize("Hello there.", &choice("af_heart"));
    following.next().await.expect("a chunk").expect("audio");

    // The rest of the interrupted reply would take eleven chunks of 200 ms.
    let waited = asked.elapsed();
    assert!(waited < Duration::from_millis(1_000), "waited {waited:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_replies_never_run_kokoro_at_once() {
    let fake = FakeKokoro::taking(Duration::from_millis(30));
    let (voice, _) = device_voice(fake.clone(), 0);
    let text = sentences(4);

    let first = voice.synthesize(&text, &choice("af_heart"));
    let second = voice.synthesize(&text, &choice("bf_emma"));
    let (first, second) = tokio::join!(first.collect::<Vec<_>>(), second.collect::<Vec<_>>());

    assert_eq!(fake.most_at_once(), 1);
    assert_eq!(first.len(), 4);
    assert_eq!(second.len(), 4);
    audio(first);
    audio(second);
}

// ------------------------------------------------------------ a crashing engine

/// A Kokoro that panics on its call number `at` (from 0), and speaks otherwise.
struct Crashing {
    at: usize,
    calls: AtomicUsize,
}

impl Crashing {
    fn at(at: usize) -> Arc<Self> {
        Arc::new(Self {
            at,
            calls: AtomicUsize::new(0),
        })
    }
}

impl Speaker for Crashing {
    fn speak(&self, _phonemes: &str, _voice: &str, _speed: f32) -> Result<Vec<f32>, EngineError> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        assert_ne!(call, self.at, "Kokoro crashed");
        Ok(vec![0.25; 100])
    }
}

#[tokio::test]
async fn a_crash_ends_the_reply_with_an_error_and_the_next_reply_is_said() {
    let (voice, _) = device_voice(Crashing::at(0), 0);

    let first = say(&voice, "Hello there.").await;
    let last = first.last().expect("something, at least the error");
    assert_crash_shown(last.as_ref().expect_err("the crash is an error"));

    let second = audio(say(&voice, "Hello there.").await);
    assert!(!second.is_empty(), "no audio after a crash");
}

#[tokio::test]
async fn a_crash_midway_keeps_what_was_said_and_ends_with_an_error() {
    let (voice, _) = device_voice(Crashing::at(1), 0);

    let items = say(&voice, "Good morning, Ana. How are you today? I am fine.").await;

    assert!(items[0].is_ok(), "{items:?}");
    let last = items.last().expect("the error");
    assert_crash_shown(last.as_ref().expect_err("the crash is an error"));
    // Nothing is said after the crash.
    assert_eq!(items.len(), 2, "{items:?}");
}

#[tokio::test]
async fn a_crash_while_loading_fails_that_reply_and_the_next_one_loads() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&attempts);
    let voice = DeviceVoice::with_engine(move || {
        let attempt = counted.fetch_add(1, Ordering::SeqCst);
        assert_ne!(attempt, 0, "loading crashed");
        Ok(Arc::new(Fixed(vec![0.25; 100])))
    });

    let first = say(&voice, "Hello there.").await;
    let error = first.iter().find_map(|item| item.as_ref().err());
    assert_crash_shown(error.expect("the crash is an error"));

    let second = audio(say(&voice, "Hello there.").await);
    assert!(!second.is_empty(), "no audio after a crash");
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
}

// ------------------------------------------------------------ the voices

#[test]
fn the_voices_are_kokoros_english_ones() {
    let voices: Vec<&Voice> = VOICES.iter().collect();
    let ids: BTreeSet<&str> = voices.iter().map(|voice| voice.id.as_str()).collect();
    assert_eq!(ids.len(), voices.len(), "a voice is listed twice");
    for id in ["af_heart", "am_michael", "bf_emma"] {
        assert!(ids.contains(id), "{id} is missing");
    }
    for voice in voices {
        let (accent, gender) = match voice.id.split_once('_') {
            Some(("af", _)) => (Accent::American, Gender::Female),
            Some(("am", _)) => (Accent::American, Gender::Male),
            Some(("bf", _)) => (Accent::British, Gender::Female),
            Some(("bm", _)) => (Accent::British, Gender::Male),
            _ => panic!("{} is not an English Kokoro voice", voice.id),
        };
        assert_eq!(voice.accent, Some(accent), "{}", voice.id);
        assert_eq!(voice.gender, Some(gender), "{}", voice.id);
        assert!(!voice.name.is_empty(), "{}", voice.id);
    }
}

#[test]
fn the_voice_model_has_a_device_id() {
    assert_eq!(KOKORO_ID, "device/kokoro");
}
