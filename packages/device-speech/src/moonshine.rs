//! Moonshine on `RTen`: it reads the samples themselves, and takes as long as they last.

use std::sync::atomic::AtomicBool;

use rten::{Model, NodeId, Value};
use rten_tensor::NdTensorView;

use crate::seq2seq::{Decoder, load, token_limit};
use crate::tokens::Detokenizer;
use crate::{EngineError, ModelSource, Recognizer, model_error};

const START: i32 = 1;
const END: u32 = 2;
/// Its text tokens; the marks for other tasks follow.
const VOCABULARY: usize = 32_000;

pub struct Moonshine {
    encoder: Model,
    samples: NodeId,
    hidden: NodeId,
    decoder: Decoder,
    detokenizer: Detokenizer,
}

impl Moonshine {
    /// The longest audio it hears at once: it was trained on up to 30 s.
    pub const MAX_S: f32 = 30.0;

    /// The model in the folder `name`.
    ///
    /// # Errors
    /// `source` has no such model, or it is not Moonshine.
    pub fn load(source: &dyn ModelSource, name: &str) -> Result<Self, EngineError> {
        let encoder = load(source, &format!("{name}/encoder.onnx"))?;
        Ok(Self {
            samples: encoder.node_id("input_values").map_err(model_error)?,
            hidden: encoder.node_id("last_hidden_state").map_err(model_error)?,
            encoder,
            decoder: Decoder::load(source, &format!("{name}/decoder.onnx"))?,
            detokenizer: Detokenizer::from_json(&source.read(&format!("{name}/tokenizer.json"))?)?,
        })
    }
}

impl Recognizer for Moonshine {
    fn transcribe(&self, samples: &[f32], stop: &AtomicBool) -> Result<String, EngineError> {
        let input = NdTensorView::from_data([1, samples.len()], samples);
        let [hidden]: [Value; 1] = self
            .encoder
            .run_n(vec![(self.samples, input.into())], [self.hidden], None)
            .map_err(model_error)?;
        let hidden = hidden.try_into().map_err(model_error)?;
        let limit = token_limit(samples);
        let tokens = self
            .decoder
            .decode(&hidden, &[START], END, VOCABULARY, limit, stop)?;
        Ok(self.detokenizer.decode(&tokens))
    }
}
