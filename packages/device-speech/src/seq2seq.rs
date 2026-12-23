//! What the recognizers share: an encoder's output turned into tokens by a decoder that keeps
//! what it already computed (Hugging Face's merged decoder export).

use std::sync::atomic::{AtomicBool, Ordering};

use rten::{Dimension, Model, NodeId, Value, ValueOrView};
use rten_tensor::prelude::*;
use rten_tensor::{NdTensor, Tensor};
use vt_contracts::audio::INPUT_SAMPLE_RATE_HZ;

use crate::{EngineError, ModelSource, model_error};

/// Speech holds fewer tokens than this per second; more of them means the model is repeating
/// itself.
const TOKENS_PER_SECOND: usize = 6;
const SPARE_TOKENS: usize = 10;

/// The decoder and what it needs to run.
pub struct Decoder {
    model: Model,
    input_ids: NodeId,
    hidden: NodeId,
    use_cache: NodeId,
    logits: NodeId,
    cache: Vec<Layer>,
}

/// One tensor of the cache: where it goes in and comes out.
struct Layer {
    past: NodeId,
    present: NodeId,
    /// Before the first token: no positions.
    empty: [usize; 4],
    /// Computed from the audio alone, on the first run; later runs give nothing for it.
    of_encoder: bool,
}

impl Decoder {
    /// The decoder in the file `name`.
    ///
    /// # Errors
    /// `source` has no such file, or it is not a merged decoder.
    pub fn load(source: &dyn ModelSource, name: &str) -> Result<Self, EngineError> {
        let model = load(source, name)?;
        let node = |name: &str| model.node_id(name).map_err(model_error);
        let mut cache = Vec::new();
        for &past in model.input_ids() {
            let Some(info) = model.node_info(past) else {
                continue;
            };
            let Some(layer) = info
                .name()
                .and_then(|name| name.strip_prefix("past_key_values."))
            else {
                continue;
            };
            let [heads, size] = match info.shape().as_deref() {
                Some([_, Dimension::Fixed(heads), _, Dimension::Fixed(size)]) => [*heads, *size],
                _ => return Err(EngineError::Model(format!("the cache of {layer}"))),
            };
            cache.push(Layer {
                past,
                present: node(&format!("present.{layer}"))?,
                empty: [1, heads, 0, size],
                of_encoder: layer.contains(".encoder."),
            });
        }
        Ok(Self {
            input_ids: node("input_ids")?,
            hidden: node("encoder_hidden_states")?,
            use_cache: node("use_cache_branch")?,
            logits: node("logits")?,
            cache,
            model,
        })
    }

    /// The likeliest tokens after `prompt`, one by one, until `end` or `limit` of them. Only the
    /// first `vocabulary` tokens are chosen from: the rest are the model's own marks.
    ///
    /// # Errors
    /// `stop` was set, or the model failed.
    pub fn decode(
        &self,
        hidden: &Tensor<f32>,
        prompt: &[i32],
        end: u32,
        vocabulary: usize,
        limit: usize,
        stop: &AtomicBool,
    ) -> Result<Vec<u32>, EngineError> {
        let mut tokens = Vec::new();
        let mut input = prompt.to_vec();
        let mut cache: Vec<Value> = self
            .cache
            .iter()
            .map(|layer| NdTensor::<f32, 4>::zeros(layer.empty).into())
            .collect();
        while tokens.len() < limit {
            if stop.load(Ordering::Relaxed) {
                return Err(EngineError::Stopped);
            }
            let token = self.next(hidden, input, &mut cache, tokens.is_empty(), vocabulary)?;
            if token == end {
                break;
            }
            tokens.push(token);
            input = vec![token.cast_signed()];
        }
        Ok(tokens)
    }

    fn next(
        &self,
        hidden: &Tensor<f32>,
        input: Vec<i32>,
        cache: &mut [Value],
        first: bool,
        vocabulary: usize,
    ) -> Result<u32, EngineError> {
        let renewed = |layer: &Layer| first || !layer.of_encoder;
        let mut inputs: Vec<(NodeId, ValueOrView)> = vec![
            (
                self.input_ids,
                NdTensor::from_data([1, input.len()], input).into(),
            ),
            (self.hidden, hidden.view().into()),
            (self.use_cache, NdTensor::from([i32::from(!first)]).into()),
        ];
        inputs.extend(
            self.cache
                .iter()
                .zip(&*cache)
                .map(|(layer, value)| (layer.past, value.into())),
        );
        let outputs: Vec<NodeId> = [self.logits]
            .into_iter()
            .chain(
                self.cache
                    .iter()
                    .filter(|layer| renewed(layer))
                    .map(|layer| layer.present),
            )
            .collect();
        let mut outputs = self
            .model
            .run(inputs, &outputs, None)
            .map_err(model_error)?
            .into_iter();
        let logits: Tensor<f32> = outputs
            .next()
            .ok_or_else(|| EngineError::Model("no logits".to_owned()))?
            .try_into()
            .map_err(model_error)?;
        for (slot, value) in self
            .cache
            .iter()
            .zip(cache)
            .filter(|(layer, _)| renewed(layer))
            .map(|(_, slot)| slot)
            .zip(outputs)
        {
            *slot = value;
        }
        likeliest(&logits, vocabulary)
    }
}

/// The likeliest of the first `vocabulary` tokens at the last position.
fn likeliest(logits: &Tensor<f32>, vocabulary: usize) -> Result<u32, EngineError> {
    let all = logits.shape().last().copied().unwrap_or_default();
    let logits = logits.to_vec();
    logits[logits.len() - all..]
        .iter()
        .take(vocabulary)
        .zip(0..)
        .max_by(|(a, _), (b, _)| a.total_cmp(b))
        .map(|(_, token)| token)
        .ok_or_else(|| EngineError::Model("no logits".to_owned()))
}

/// The model in the file `name`.
///
/// # Errors
/// `source` has no such file, or it is not a model.
pub fn load(source: &dyn ModelSource, name: &str) -> Result<Model, EngineError> {
    Model::load(source.read(name)?).map_err(model_error)
}

/// The most tokens `samples` can say.
#[must_use]
pub fn token_limit(samples: &[f32]) -> usize {
    samples.len() * TOKENS_PER_SECOND / INPUT_SAMPLE_RATE_HZ + SPARE_TOKENS
}
