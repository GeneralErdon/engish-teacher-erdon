//! Audio from the learner's microphone: PCM16 little-endian, mono (`vt_contracts::audio`).

use vt_contracts::audio::SAMPLE_WIDTH_BYTES;

/// Seconds of audio in `size_bytes` of PCM16 mono at `sample_rate_hz`.
#[must_use]
#[allow(
    clippy::cast_precision_loss,
    reason = "Python's true division of two ints; audio sizes are far below 2^52"
)]
pub fn duration_s(size_bytes: usize, sample_rate_hz: u32) -> f64 {
    size_bytes as f64 / (SAMPLE_WIDTH_BYTES as f64 * f64::from(sample_rate_hz))
}

/// Raw PCM wrapped in a WAV container, the format every speech-to-text server accepts: the
/// 44-byte header Python's `wave` writes, mono and 16-bit.
///
/// An odd byte count is written as `wave` writes it: the sizes count every byte, with no pad.
#[must_use]
pub fn to_wav(pcm: &[u8], sample_rate_hz: u32) -> Vec<u8> {
    const CHANNELS: u16 = 1;
    #[allow(clippy::cast_possible_truncation, reason = "SAMPLE_WIDTH_BYTES is 2")]
    const WIDTH: u16 = SAMPLE_WIDTH_BYTES as u16;
    // `wave` writes 32-bit sizes; a turn is far below 4 GiB.
    let data = u32::try_from(pcm.len()).unwrap_or(u32::MAX);
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&36_u32.saturating_add(data).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&CHANNELS.to_le_bytes());
    wav.extend_from_slice(&sample_rate_hz.to_le_bytes());
    let byte_rate = sample_rate_hz * u32::from(CHANNELS * WIDTH);
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&(CHANNELS * WIDTH).to_le_bytes());
    wav.extend_from_slice(&(WIDTH * 8).to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data.to_le_bytes());
    wav.extend_from_slice(pcm);
    wav
}
