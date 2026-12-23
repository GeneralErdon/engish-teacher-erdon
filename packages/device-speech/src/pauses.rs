//! Cutting a long turn into parts a recognizer's window holds, where the learner paused.

use std::ops::Range;

use vt_contracts::audio::INPUT_SAMPLE_RATE_HZ;

/// 10 ms: how finely a pause is looked for.
const FRAME: usize = INPUT_SAMPLE_RATE_HZ / 100;
/// 200 ms, in frames: how long a stretch is compared.
const PAUSE_FRAMES: usize = 20;

/// The ranges of `samples` (16 kHz) to recognize one by one: all of them, in order, each at most
/// `max_s` long, cut in the middle of the quietest 200 ms of the last third it could reach.
#[must_use]
pub fn cut_at_pauses(samples: &[f32], max_s: f32) -> Vec<Range<usize>> {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss,
        reason = "a window of seconds: a small positive number of samples"
    )]
    let window = ((max_s * INPUT_SAMPLE_RATE_HZ as f32) as usize).max(1);
    let mut ranges = Vec::new();
    let mut start = 0;
    while samples.len() - start > window {
        let from = start + window - window / 3;
        let end = from + quietest(&samples[from..start + window]);
        ranges.push(start..end);
        start = end;
    }
    if start < samples.len() {
        ranges.push(start..samples.len());
    }
    ranges
}

/// The middle of the quietest 200 ms of `stretch`; its end when it is shorter than that.
fn quietest(stretch: &[f32]) -> usize {
    let energy: Vec<f32> = stretch
        .as_chunks::<FRAME>()
        .0
        .iter()
        .map(|frame| frame.iter().map(|sample| sample * sample).sum())
        .collect();
    energy
        .windows(PAUSE_FRAMES)
        .map(|frames| frames.iter().sum::<f32>())
        .enumerate()
        .min_by(|(_, a), (_, b)| a.total_cmp(b))
        .map_or(stretch.len(), |(frame, _)| {
            (frame + PAUSE_FRAMES / 2) * FRAME
        })
}
