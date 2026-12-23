//! Kokoro 82M on `RTen`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use rten::{DataType, Model, NodeId, Value, ValueOrView, ValueType};
use rten_tensor::NdTensor;
use rten_tensor::prelude::*;

use crate::chunks::MAX_TOKENS;
use crate::phonemes::phoneme_ids;
use crate::{EngineError, ModelSource, Speaker, model_error};

/// The build the app carries.
const SHIPPED: &str = "kokoro/q8f16.onnx";
/// Numbers in one row of a voice: its style for one length of input.
const STYLE: usize = 256;
/// The token at each end of the input.
const PAD: i32 = 0;

/// The model, and the voices used so far.
pub struct Kokoro {
    model: Model,
    input_ids: NodeId,
    style: NodeId,
    speed: NodeId,
    /// Exports differ: some take the speed as a whole number.
    whole_speed: bool,
    waveform: NodeId,
    source: Arc<dyn ModelSource>,
    voices: Mutex<HashMap<String, Arc<[f32]>>>,
}

impl Kokoro {
    /// The build the app carries.
    ///
    /// # Errors
    /// `source` has no such model, or it is not Kokoro.
    pub fn load(source: &Arc<dyn ModelSource>) -> Result<Self, EngineError> {
        Self::load_build(source, SHIPPED)
    }

    /// The build in the file `name`.
    ///
    /// # Errors
    /// As [`Kokoro::load`].
    pub fn load_build(source: &Arc<dyn ModelSource>, name: &str) -> Result<Self, EngineError> {
        let model = Model::load(source.read(name)?).map_err(model_error)?;
        let node = |name| model.node_id(name).map_err(model_error);
        let speed = node("speed")?;
        let whole_speed = model.node_info(speed).and_then(|info| info.dtype())
            == Some(ValueType::Tensor(DataType::Int32));
        Ok(Self {
            input_ids: node("input_ids")?,
            style: node("style")?,
            waveform: node("waveform")?,
            speed,
            whole_speed,
            model,
            source: Arc::clone(source),
            voices: Mutex::default(),
        })
    }

    fn voice(&self, id: &str) -> Result<Arc<[f32]>, EngineError> {
        let mut voices = self.voices.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(voice) = voices.get(id) {
            return Ok(Arc::clone(voice));
        }
        // The id names a file, and may come from a saved setting.
        if !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(EngineError::Model(format!("no voice {id:?}")));
        }
        let voice: Arc<[f32]> = self
            .source
            .read(&format!("kokoro/voices/{id}.bin"))?
            .as_chunks()
            .0
            .iter()
            .map(|bytes| f32::from_le_bytes(*bytes))
            .collect();
        if voice.len() < STYLE {
            return Err(EngineError::Model(format!("the voice {id} is empty")));
        }
        voices.insert(id.to_owned(), Arc::clone(&voice));
        Ok(voice)
    }
}

impl Speaker for Kokoro {
    fn speak(&self, phonemes: &str, voice: &str, speed: f32) -> Result<Vec<f32>, EngineError> {
        let phonemes = phoneme_ids(phonemes);
        if phonemes.is_empty() || phonemes.len() > MAX_TOKENS {
            let count = phonemes.len();
            return Err(EngineError::Model(format!("{count} phonemes at once")));
        }
        let voice = self.voice(voice)?;
        // The row for this length; the last one serves anything longer.
        let row = phonemes.len().min(voice.len() / STYLE - 1);
        let style = voice[row * STYLE..][..STYLE].to_vec();
        let ids: Vec<i32> = [PAD].into_iter().chain(phonemes).chain([PAD]).collect();
        #[allow(clippy::cast_possible_truncation, reason = "a speed around 1")]
        let speed: ValueOrView = if self.whole_speed {
            NdTensor::from([speed.round().max(1.0) as i32]).into()
        } else {
            NdTensor::from([speed]).into()
        };
        let [audio]: [Value; 1] = self
            .model
            .run_n(
                vec![
                    (
                        self.input_ids,
                        NdTensor::from_data([1, ids.len()], ids).into(),
                    ),
                    (self.style, NdTensor::from_data([1, STYLE], style).into()),
                    (self.speed, speed),
                ],
                [self.waveform],
                None,
            )
            .map_err(model_error)?;
        let audio: rten_tensor::Tensor<f32> = audio.try_into().map_err(model_error)?;
        let audio = audio.to_vec();
        // One bad number spreads to the whole chunk, which would play as silence.
        if audio.iter().any(|sample| !sample.is_finite()) {
            return Err(EngineError::Model(
                "Kokoro's audio is not a sound".to_owned(),
            ));
        }
        Ok(audio)
    }
}
