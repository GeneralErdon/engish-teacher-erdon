//! Whisper (English-only) on `RTen`: it reads a log-mel spectrogram, always of 30 s.

use std::f32::consts::PI;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use rten::{Model, NodeId, Value};
use rten_tensor::NdTensor;
use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};

use vt_device_speech::seq2seq::{Decoder, load, token_limit};
use vt_device_speech::tokens::Detokenizer;
use vt_device_speech::{EngineError, ModelSource, Recognizer, model_error};

const END: u32 = 50_256;
/// Its text tokens and `END`; the languages, tasks and times follow.
const VOCABULARY: usize = 50_257;
/// `<|startoftranscript|><|notimestamps|>`
const START: [i32; 2] = [50_257, 50_362];
/// `<|startofprev|>`: what follows was said before.
const PREVIOUS: i32 = 50_360;

pub struct Whisper {
    encoder: Model,
    features: NodeId,
    hidden: NodeId,
    decoder: Decoder,
    detokenizer: Detokenizer,
    spectrogram: Spectrogram,
    prompt: Vec<i32>,
}

impl Whisper {
    /// The model in the folder `name`. `previous` is text (as tokens) it takes as already said,
    /// whose style it follows; it may be empty.
    ///
    /// # Errors
    /// `source` has no such model, or it is not Whisper.
    pub fn load(
        source: &dyn ModelSource,
        name: &str,
        previous: &[i32],
    ) -> Result<Self, EngineError> {
        let encoder = load(source, &format!("{name}/encoder.onnx"))?;
        let mut prompt = Vec::new();
        if !previous.is_empty() {
            prompt.push(PREVIOUS);
            prompt.extend(previous);
        }
        prompt.extend(START);
        Ok(Self {
            features: encoder.node_id("input_features").map_err(model_error)?,
            hidden: encoder.node_id("last_hidden_state").map_err(model_error)?,
            encoder,
            decoder: Decoder::load(source, &format!("{name}/decoder.onnx"))?,
            detokenizer: Detokenizer::from_json(&source.read(&format!("{name}/tokenizer.json"))?)?,
            spectrogram: Spectrogram::new(),
            prompt,
        })
    }
}

impl Recognizer for Whisper {
    fn transcribe(&self, samples: &[f32], stop: &AtomicBool) -> Result<String, EngineError> {
        let features = NdTensor::from_data([1, MELS, FRAMES], self.spectrogram.of(samples));
        let [hidden]: [Value; 1] = self
            .encoder
            .run_n(vec![(self.features, features.into())], [self.hidden], None)
            .map_err(model_error)?;
        let hidden = hidden.try_into().map_err(model_error)?;
        let limit = token_limit(samples);
        let tokens = self
            .decoder
            .decode(&hidden, &self.prompt, END, VOCABULARY, limit, stop)?;
        Ok(self.detokenizer.decode(&tokens))
    }
}

const MELS: usize = 80;
/// 30 s, a frame each 10 ms.
const FRAMES: usize = 3_000;
const HOP: usize = 160;
const WINDOW: usize = 400;
const BINS: usize = WINDOW / 2 + 1;

/// Whisper's features: the energy of 80 mel bands each 10 ms, in a squeezed logarithm.
struct Spectrogram {
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    /// `MELS` rows of `BINS` weights.
    bands: Vec<f32>,
}

impl Spectrogram {
    #[allow(clippy::cast_precision_loss, reason = "a few hundred bins")]
    fn new() -> Self {
        // Slaney's mel scale over 0-8 kHz: linear to 1 kHz, then logarithmic.
        let hertz = |mel: f32| {
            if mel < 15.0 {
                mel * 200.0 / 3.0
            } else {
                1_000.0 * ((mel - 15.0) * 6.4_f32.ln() / 27.0).exp()
            }
        };
        let top = 15.0 + 8.0_f32.ln() * 27.0 / 6.4_f32.ln();
        let edges: Vec<f32> = (0..MELS + 2)
            .map(|edge| hertz(top * edge as f32 / (MELS + 1) as f32))
            .collect();
        let bands = edges
            .windows(3)
            .flat_map(|band| {
                let (low, center, high) = (band[0], band[1], band[2]);
                (0..BINS).map(move |bin| {
                    let frequency = bin as f32 * 16_000.0 / WINDOW as f32;
                    let rise = (frequency - low) / (center - low);
                    let fall = (high - frequency) / (high - center);
                    rise.min(fall).max(0.0) * 2.0 / (high - low)
                })
            })
            .collect();
        Self {
            fft: FftPlanner::new().plan_fft_forward(WINDOW),
            window: (0..WINDOW)
                .map(|at| 0.5 - 0.5 * (2.0 * PI * at as f32 / WINDOW as f32).cos())
                .collect(),
            bands,
        }
    }

    /// `MELS` rows of `FRAMES`, of `samples` followed by silence.
    fn of(&self, samples: &[f32]) -> Vec<f32> {
        // Each frame is centred on its sample; before the first, the audio is mirrored.
        let at = |position: usize| {
            let index = position.abs_diff(WINDOW / 2);
            samples.get(index).copied().unwrap_or(0.0)
        };
        let mut features = vec![1e-10_f32.log10(); MELS * FRAMES];
        let mut spectrum = vec![Complex::default(); WINDOW];
        let sounding = (samples.len() + WINDOW / 2).div_ceil(HOP).min(FRAMES);
        for frame in 0..sounding {
            for (offset, (value, weight)) in spectrum.iter_mut().zip(&self.window).enumerate() {
                *value = Complex::new(at(frame * HOP + offset) * weight, 0.0);
            }
            self.fft.process(&mut spectrum);
            for (mel, band) in self.bands.as_chunks::<BINS>().0.iter().enumerate() {
                let energy: f32 = band
                    .iter()
                    .zip(&spectrum)
                    .map(|(weight, value)| weight * value.norm_sqr())
                    .sum();
                features[mel * FRAMES + frame] = energy.max(1e-10).log10();
            }
        }
        let floor = features.iter().copied().fold(f32::MIN, f32::max) - 8.0;
        for value in &mut features {
            *value = (value.max(floor) + 4.0) / 4.0;
        }
        features
    }
}
