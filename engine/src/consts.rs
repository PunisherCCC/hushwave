//! Fixed parameters of the processing pipeline.
//!
//! Everything downstream of capture runs at a single internal format:
//! 48 kHz, mono, `f32`, processed in 10 ms frames.

/// Internal sample rate in Hz.
pub const SAMPLE_RATE: u32 = 48_000;

/// Samples per processing frame (10 ms at 48 kHz). This is also the STFT hop.
pub const FRAME_SIZE: usize = 480;

/// STFT analysis window / FFT length (20 ms at 48 kHz).
pub const FFT_SIZE: usize = 960;

/// Number of non-redundant spectrum bins for a real signal of `FFT_SIZE`.
pub const NUM_BINS: usize = FFT_SIZE / 2 + 1;

/// Length of the cross-fade between consecutive synthesis frames
/// (2.5 ms). Smaller values lower latency; larger values smooth gain changes.
pub const SYNTH_OVERLAP: usize = 120;

/// Real-time algorithmic latency in samples: one frame of collection
/// (`FRAME_SIZE`) plus the STFT synthesis overlap. Device buffers come on
/// top of this.
pub const ALGORITHMIC_DELAY_SAMPLES: usize = FRAME_SIZE + SYNTH_OVERLAP;

/// Algorithmic delay in milliseconds.
pub const ALGORITHMIC_DELAY_MS: f32 =
    ALGORITHMIC_DELAY_SAMPLES as f32 * 1000.0 / SAMPLE_RATE as f32;

/// Duration of one frame in seconds.
pub const FRAME_SECONDS: f64 = FRAME_SIZE as f64 / SAMPLE_RATE as f64;

/// Cut-off frequency of the DC-removal high-pass filter in Hz.
pub const HIGHPASS_HZ: f32 = 80.0;
