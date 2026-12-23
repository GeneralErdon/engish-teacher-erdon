//! Kokoro's 24 kHz down to the recognizers' 16 kHz (`vt_device_speech::resample::to_16_khz`), for
//! the measurement and the speed check: two samples out for every three in, with what 16 kHz
//! cannot hold (above 8 kHz) filtered out first rather than folded back as a false tone.

use std::f32::consts::TAU;

use vt_device_speech::resample::to_16_khz;

const IN_RATE: f32 = 24_000.0;
const OUT_RATE: f32 = 16_000.0;

/// One second of a tone at `frequency`, at 24 kHz.
fn tone(frequency: f32, amplitude: f32, seconds: usize) -> Vec<f32> {
    let step = TAU * frequency / IN_RATE;
    let mut phase = 0.0_f32;
    let mut samples = Vec::with_capacity(seconds * 24_000);
    for _ in 0..seconds * 24_000 {
        samples.push(amplitude * phase.sin());
        phase = (phase + step) % TAU;
    }
    samples
}

/// The middle of `samples`, clear of the filter's start and end.
fn middle(samples: &[f32]) -> &[f32] {
    let edge = samples.len() / 10;
    &samples[edge..samples.len() - edge]
}

#[allow(clippy::cast_precision_loss, reason = "thousands of samples")]
fn rms(samples: &[f32]) -> f32 {
    (samples.iter().map(|sample| sample * sample).sum::<f32>() / samples.len() as f32).sqrt()
}

/// The tone's frequency, from how often it rises through zero.
#[allow(clippy::cast_precision_loss, reason = "thousands of samples")]
fn frequency(samples: &[f32], rate: f32) -> f32 {
    let rises = samples
        .windows(2)
        .filter(|pair| pair[0] < 0.0 && pair[1] >= 0.0)
        .count();
    rises as f32 * rate / samples.len() as f32
}

#[test]
fn two_samples_come_out_for_every_three() {
    for (input, output) in [(24_000, 16_000), (48_000, 32_000), (3, 2), (300, 200)] {
        let resampled = to_16_khz(&vec![0.1; input]);
        assert_eq!(resampled.len(), output, "{input} samples in");
    }
    // A length that is not a multiple of three loses at most the part of a sample it cannot make.
    for input in [24_001, 24_002] {
        let resampled = to_16_khz(&vec![0.1; input]);
        assert!(
            resampled.len().abs_diff(16_001) <= 1,
            "{input} in, {} out",
            resampled.len()
        );
    }
}

#[test]
fn nothing_in_is_nothing_out() {
    let resampled = to_16_khz(&[]);
    assert!(resampled.is_empty(), "{resampled:?}");
}

#[test]
fn a_steady_level_stays_the_same() {
    let resampled = to_16_khz(&vec![0.5; 2_400]);
    for sample in middle(&resampled) {
        assert!((sample - 0.5).abs() < 1e-3, "{sample}");
    }
}

#[test]
fn a_tone_in_the_voice_range_keeps_its_level_and_frequency() {
    let input = tone(1_000.0, 0.5, 1);

    let output = to_16_khz(&input);

    let (level_in, level_out) = (rms(middle(&input)), rms(middle(&output)));
    assert!(
        (level_out / level_in - 1.0).abs() < 0.03,
        "{level_in} in, {level_out} out"
    );
    let heard = frequency(middle(&output), OUT_RATE);
    assert!((heard - 1_000.0).abs() < 10.0, "{heard} Hz");
}

#[test]
fn a_tone_16_khz_cannot_hold_is_filtered_out_not_folded_back() {
    // 10 kHz is above 16 kHz's limit of 8 kHz. Dropping every third sample would turn it into a
    // 6 kHz tone as loud as the original.
    let input = tone(10_000.0, 0.5, 1);

    let output = to_16_khz(&input);

    let ratio = rms(middle(&output)) / rms(middle(&input));
    // At least 30 dB down.
    assert!(ratio < 0.031_6, "{ratio} of the level is left");
}

#[test]
fn speech_frequencies_near_the_top_still_pass() {
    // 4 kHz: consonants such as "s" and "f" live here.
    let input = tone(4_000.0, 0.5, 1);

    let output = to_16_khz(&input);

    let ratio = rms(middle(&output)) / rms(middle(&input));
    assert!((ratio - 1.0).abs() < 0.05, "{ratio} of the level is left");
}
