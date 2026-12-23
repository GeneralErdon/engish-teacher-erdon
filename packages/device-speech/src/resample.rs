//! Kokoro's 24 kHz to the recognizers' 16 kHz, for the measurement and the speed check.

use std::f32::consts::PI;

/// Input samples on each side of an output sample that shape it.
const REACH: usize = 24;
/// The low-pass filter's cutoff, over the input's rate: just under 16 kHz's own limit.
const CUTOFF: f32 = 7_600.0 / 24_000.0;

/// `samples` at 24 kHz, at 16 kHz.
#[must_use]
pub fn to_16_khz(samples: &[f32]) -> Vec<f32> {
    // Two outputs for every three inputs: on a sample, then halfway between two.
    let filters = [filter(0.0), filter(0.5)];
    (0..samples.len() * 2 / 3)
        .map(|output| {
            let center = output * 3 / 2;
            filters[output % 2]
                .iter()
                .enumerate()
                .filter_map(|(tap, weight)| {
                    let at = (center + tap).checked_sub(REACH)?;
                    Some(samples.get(at)? * weight)
                })
                .sum()
        })
        .collect()
}

/// A Hann-windowed sinc centred `offset` samples after its middle tap, its weights adding up to 1.
fn filter(offset: f32) -> Vec<f32> {
    #[allow(clippy::cast_precision_loss, reason = "a few dozen taps")]
    let weights: Vec<f32> = (0..=2 * REACH)
        .map(|tap| {
            let x = tap as f32 - REACH as f32 - offset;
            let window = 0.5 + 0.5 * (PI * x / (REACH as f32 + 1.0)).cos();
            let angle = 2.0 * PI * CUTOFF * x;
            let sinc = if angle.abs() < 1e-6 {
                1.0
            } else {
                angle.sin() / angle
            };
            sinc * window
        })
        .collect();
    let total: f32 = weights.iter().sum();
    weights.into_iter().map(|weight| weight / total).collect()
}
