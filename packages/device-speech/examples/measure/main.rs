//! Picks the phone's recognizer and Kokoro build, on the test set in `measure/sentences.json`.
//!
//! ```text
//! uv run --no-project scripts/device_models.py packages/device-speech/models --all
//! cargo run --release -p vt-device-speech --example measure -- generate [VOICE]
//! cargo run --release -p vt-device-speech --example measure -- recognizer NAME
//! cargo run --release -p vt-device-speech --example measure -- voice BUILD NAME
//! ```
//!
//! `generate` says every sentence with full-size Kokoro (one voice, or all). `recognizer` scores
//! one recognizer on that audio, `voice` one Kokoro build as the recognizer NAME hears it. One
//! per process, so the memory is its own. NAME is a folder of `models/`, with `+learner` for
//! Whisper told that the speaker makes mistakes.

#![allow(
    clippy::cast_precision_loss,
    reason = "counts of clips and samples, for display"
)]

mod whisper;

use std::error::Error;
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use loqui_g2p::{Dialect, G2p, OovFallback};
use serde::Deserialize;
use vt_device_speech::kokoro::Kokoro;
use vt_device_speech::moonshine::Moonshine;
use vt_device_speech::resample::to_16_khz;
use vt_device_speech::wer::{mistake_kept, word_error_rate};
use vt_device_speech::{Folder, ModelSource, Recognizer, Speaker};

use whisper::Whisper;

type Outcome<T = ()> = Result<T, Box<dyn Error>>;

const ENGLISH: [&str; 3] = ["af_heart", "am_michael", "bf_emma"];
/// A Spanish accent, more or less: Spanish voices given English phonemes.
const SPANISH: [&str; 3] = ["ef_dora", "em_alex", "em_santa"];

/// " Yesterday I goed to home. She don't like it. He have two childs."
const LEARNER: [i32; 19] = [
    34668, 314, 467, 276, 284, 1363, 13, 1375, 836, 470, 588, 340, 13, 679, 423, 734, 1200, 82, 13,
];

#[derive(Deserialize)]
struct TestSet {
    mistakes: Vec<Mistake>,
    correct: Vec<String>,
}

#[derive(Deserialize)]
struct Mistake {
    text: String,
    error: String,
}

fn main() -> Outcome {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let set: TestSet = serde_json::from_slice(&fs::read(here.join("measure/sentences.json"))?)?;
    let models: Arc<dyn ModelSource> = Arc::new(Folder(here.join("models")));
    let audio = here.join("models/audio");
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match arguments[..] {
        ["generate"] => [ENGLISH, SPANISH]
            .concat()
            .into_iter()
            .try_for_each(|voice| generate(&set, &models, &audio, voice)),
        ["generate", voice] => generate(&set, &models, &audio, voice),
        ["recognizer", name] => recognizer(&set, &*models, &audio, name),
        ["voice", build, name] => voice(&set, &models, build, name),
        _ => Err("generate [VOICE] | recognizer NAME | voice BUILD NAME".into()),
    }
}

fn clip(audio: &Path, voice: &str, kind: &str, number: usize) -> PathBuf {
    audio.join(format!("{voice}-{kind}{number:02}.f32"))
}

fn generate(set: &TestSet, models: &Arc<dyn ModelSource>, audio: &Path, voice: &str) -> Outcome {
    fs::create_dir_all(audio)?;
    let kokoro = Kokoro::load_build(models, "kokoro/f32.onnx")?;
    let g2p = phonemizer(voice)?;
    let mistakes = set.mistakes.iter().map(|mistake| &mistake.text);
    for (kind, texts) in [
        ("mistake", mistakes.collect::<Vec<_>>()),
        ("correct", set.correct.iter().collect()),
    ] {
        for (number, text) in texts.into_iter().enumerate() {
            let samples = to_16_khz(&kokoro.speak(&g2p.phonemize(text), voice, 1.0)?);
            let bytes: Vec<u8> = samples
                .iter()
                .flat_map(|sample| sample.to_le_bytes())
                .collect();
            fs::write(clip(audio, voice, kind, number), bytes)?;
        }
    }
    Ok(())
}

fn phonemizer(voice: &str) -> Outcome<G2p> {
    let dialect = Dialect::for_kokoro_voice(voice).unwrap_or(Dialect::American);
    Ok(G2p::new(dialect, OovFallback::Neural)?)
}

fn load(models: &dyn ModelSource, name: &str) -> Outcome<Box<dyn Recognizer>> {
    let (folder, learner) = match name.strip_suffix("+learner") {
        Some(folder) => (folder, true),
        None => (name, false),
    };
    Ok(if folder.starts_with("whisper") {
        let previous: &[i32] = if learner { &LEARNER } else { &[] };
        Box::new(Whisper::load(models, folder, previous)?)
    } else {
        Box::new(Moonshine::load(models, folder)?)
    })
}

/// Hears clips, and adds up how long they and it took.
struct Listener {
    recognizer: Box<dyn Recognizer>,
    audio: Duration,
    spent: Duration,
}

impl Listener {
    fn hear(&mut self, samples: &[f32]) -> Outcome<String> {
        let start = Instant::now();
        let text = self
            .recognizer
            .transcribe(samples, &AtomicBool::new(false))?;
        self.spent += start.elapsed();
        self.audio += Duration::from_secs_f64(samples.len() as f64 / 16_000.0);
        Ok(text)
    }
}

fn recognizer(set: &TestSet, models: &dyn ModelSource, audio: &Path, name: &str) -> Outcome {
    let mut listener = Listener {
        recognizer: load(models, name)?,
        audio: Duration::ZERO,
        spent: Duration::ZERO,
    };
    let read = |path: PathBuf| -> Outcome<Vec<f32>> {
        let bytes = fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        Ok(bytes
            .as_chunks()
            .0
            .iter()
            .map(|sample| f32::from_le_bytes(*sample))
            .collect())
    };
    let mut row = format!("| {name} |");
    for voices in [ENGLISH, SPANISH] {
        let (mut kept, mut errors) = (0, 0.0);
        for voice in voices {
            for (number, mistake) in set.mistakes.iter().enumerate() {
                let text = listener.hear(&read(clip(audio, voice, "mistake", number))?)?;
                if mistake_kept(&mistake.error, &text) {
                    kept += 1;
                } else {
                    eprintln!("{voice} lost {:?}: {text}", mistake.error);
                }
            }
            for (number, sentence) in set.correct.iter().enumerate() {
                let text = listener.hear(&read(clip(audio, voice, "correct", number))?)?;
                errors += word_error_rate(sentence, &text);
            }
        }
        let share = 100.0 * f64::from(kept) / (voices.len() * set.mistakes.len()) as f64;
        let rate = 100.0 * errors / (voices.len() * set.correct.len()) as f64;
        write!(row, " {share:.0} % | {rate:.1} % |")?;
    }
    let factor = listener.spent.as_secs_f64() / listener.audio.as_secs_f64();
    println!("{row} {} | {factor:.3} |", memory()?);
    Ok(())
}

fn voice(set: &TestSet, models: &Arc<dyn ModelSource>, build: &str, name: &str) -> Outcome {
    let kokoro = Kokoro::load_build(models, &format!("kokoro/{build}.onnx"))?;
    let (mut spent, mut length) = (Duration::ZERO, 0);
    let mut clips = Vec::new();
    for voice in ENGLISH {
        let g2p = phonemizer(voice)?;
        for sentence in set.correct.iter().step_by(3) {
            let phonemes = g2p.phonemize(sentence);
            let start = Instant::now();
            let samples = kokoro.speak(&phonemes, voice, 1.0)?;
            spent += start.elapsed();
            length += samples.len();
            clips.push((sentence, to_16_khz(&samples)));
        }
    }
    // Before the recognizer loads: Kokoro's memory, not both.
    let memory = memory()?;
    let recognizer = load(&**models, name)?;
    let mut errors = 0.0;
    for (sentence, samples) in &clips {
        let text = recognizer.transcribe(samples, &AtomicBool::new(false))?;
        errors += word_error_rate(sentence, &text);
    }
    let rate = 100.0 * errors / clips.len() as f64;
    let factor = spent.as_secs_f64() / (length as f64 / 24_000.0);
    println!("| {build} | {rate:.1} % | {memory} | {factor:.3} |");
    Ok(())
}

/// This process's memory now and at its highest, from Linux.
fn memory() -> Outcome<String> {
    let status = fs::read_to_string("/proc/self/status")?;
    let megabytes = |field: &str| -> Option<u64> {
        let line = status.lines().find_map(|line| line.strip_prefix(field))?;
        Some(line.split_whitespace().next()?.parse::<u64>().ok()? / 1024)
    };
    match (megabytes("VmRSS:"), megabytes("VmHWM:")) {
        (Some(now), Some(most)) => Ok(format!("{now} MB ({most} MB)")),
        _ => Err("no memory figures".into()),
    }
}
