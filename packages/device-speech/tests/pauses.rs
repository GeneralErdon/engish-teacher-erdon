//! Where a long turn is cut before the recognizer hears it (`vt_device_speech::pauses`).
//!
//! The recognizers were trained on 30 s or less, and a turn may last 300 s. `cut_at_pauses` gives
//! ranges of 16 kHz samples that cover the turn in order, each at most `max_s` long, each cut at
//! the quietest 200 ms of the last third of the stretch it could take: a pause, when the learner
//! made one there.

use std::f32::consts::TAU;
use std::ops::Range;

use vt_device_speech::pauses::cut_at_pauses;

/// Samples per second (`vt_contracts::audio::INPUT_SAMPLE_RATE_HZ`).
const RATE: usize = 16_000;

/// The sample `millis` milliseconds in.
fn ms(millis: usize) -> usize {
    millis * RATE / 1000
}

/// A steady 220 Hz tone at `amplitude` for `millis`, standing in for a voice.
fn tone(amplitude: f32, millis: usize) -> Vec<f32> {
    let step = TAU * 220.0 / 16_000.0;
    let mut phase = 0.0_f32;
    let mut samples = Vec::with_capacity(ms(millis));
    for _ in 0..ms(millis) {
        samples.push(amplitude * phase.sin());
        phase = (phase + step) % TAU;
    }
    samples
}

fn silence(millis: usize) -> Vec<f32> {
    vec![0.0; ms(millis)]
}

/// The ranges start at 0, follow each other, end at `len`, and none is empty or over `max`.
fn assert_covers(ranges: &[Range<usize>], len: usize, max: usize) {
    let mut next = 0;
    for range in ranges {
        assert_eq!(range.start, next, "{ranges:?}");
        assert!(range.end > range.start, "an empty range in {ranges:?}");
        assert!(range.len() <= max, "{range:?} is over {max} samples");
        next = range.end;
    }
    assert_eq!(next, len, "{ranges:?} leave samples out");
}

#[test]
fn a_turn_within_the_window_is_one_range() {
    let samples = tone(0.3, 10_000);
    let ranges = cut_at_pauses(&samples, 30.0);
    assert_eq!(ranges.len(), 1, "{ranges:?}");
    assert_eq!(ranges[0], 0..samples.len());
}

#[test]
fn a_turn_of_exactly_the_window_is_one_range() {
    let samples = tone(0.3, 3_000);
    let ranges = cut_at_pauses(&samples, 3.0);
    assert_eq!(ranges.len(), 1, "{ranges:?}");
    assert_eq!(ranges[0], 0..samples.len());
}

#[test]
fn no_samples_is_no_range() {
    let ranges = cut_at_pauses(&[], 30.0);
    assert!(ranges.is_empty(), "{ranges:?}");
}

#[test]
fn a_long_turn_is_covered_in_order_by_ranges_within_the_window() {
    // 95 s of speech in phrases of varied loudness, with short pauses between.
    let samples: Vec<f32> = (0..95_u16)
        .flat_map(|second| {
            let amplitude = 0.1 + f32::from(second % 7) * 0.1;
            [tone(amplitude, 800), silence(200)].concat()
        })
        .collect();

    let ranges = cut_at_pauses(&samples, 30.0);

    assert_covers(&ranges, samples.len(), ms(30_000));
    assert!(ranges.len() >= 4, "{ranges:?}");
}

#[test]
fn the_cut_is_at_the_quietest_200_ms_of_the_last_third() {
    // A 3 s window: its last third is 2.0-3.0 s. A pause before that does not count; a softer
    // stretch inside it is not as quiet as the true pause at 2.55-2.85 s.
    let samples = [
        tone(0.5, 500),
        silence(300),
        tone(0.5, 1_300),
        tone(0.1, 200),
        tone(0.5, 250),
        silence(300),
        tone(0.5, 2_150),
    ]
    .concat();

    let ranges = cut_at_pauses(&samples, 3.0);

    assert_covers(&ranges, samples.len(), ms(3_000));
    assert_eq!(ranges.len(), 2, "{ranges:?}");
    let cut = ranges[0].end;
    assert!(
        (ms(2_550)..=ms(2_850)).contains(&cut),
        "cut at sample {cut}, outside the pause"
    );
}

#[test]
fn without_a_pause_the_cut_still_falls_in_the_last_third() {
    let samples = tone(0.4, 7_000);

    let ranges = cut_at_pauses(&samples, 3.0);

    assert_covers(&ranges, samples.len(), ms(3_000));
    // Every range but the last ends at a cut.
    let (_, cut) = ranges.split_last().expect("ranges");
    assert!(!cut.is_empty(), "{ranges:?}");
    for range in cut {
        assert!(
            range.len() >= ms(2_000),
            "{range:?} was cut before its last third"
        );
    }
}

#[test]
fn a_five_minute_turn_fits_a_thirty_second_window() {
    // `max_turn_s` allows 300 s.
    let samples = tone(0.3, 300_000);

    let ranges = cut_at_pauses(&samples, 30.0);

    assert_covers(&ranges, samples.len(), ms(30_000));
    assert!(ranges.len() >= 10, "{} ranges", ranges.len());
}
