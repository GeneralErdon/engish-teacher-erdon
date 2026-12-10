//! Audio formats on the wire (docs/architecture.md, "Realtime protocol").

/// PCM16 little-endian, mono, in both directions.
pub const SAMPLE_WIDTH_BYTES: usize = 2;

/// Client to server (microphone).
pub const INPUT_SAMPLE_RATE_HZ: usize = 16_000;

pub const INPUT_FRAME_MS: usize = 20;
pub const INPUT_FRAME_SAMPLES: usize = INPUT_SAMPLE_RATE_HZ * INPUT_FRAME_MS / 1000;
pub const INPUT_FRAME_BYTES: usize = INPUT_FRAME_SAMPLES * SAMPLE_WIDTH_BYTES;

/// Server to client (the tutor's voice, Kokoro's native rate), chunked as produced.
pub const OUTPUT_SAMPLE_RATE_HZ: usize = 24_000;
