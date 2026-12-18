//! Lock-free statistics shared between the real-time threads and the UI /
//! control thread. Real-time code only performs relaxed atomic stores.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// `f32` stored in an `AtomicU32`.
#[derive(Default)]
pub struct AtomicF32(AtomicU32);

impl AtomicF32 {
    pub const fn zero() -> Self {
        AtomicF32(AtomicU32::new(0))
    }

    #[inline]
    pub fn load(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }

    #[inline]
    pub fn store(&self, v: f32) {
        self.0.store(v.to_bits(), Ordering::Relaxed);
    }
}

/// Live engine statistics.
#[derive(Default)]
pub struct EngineStats {
    /// Fraction (0..1+) of the real-time budget used by the DSP chain,
    /// smoothed. 0.01 means 1% of one core.
    pub dsp_load: AtomicF32,
    /// Peak DSP load over the last reporting interval (reset by the reader).
    pub dsp_load_peak: AtomicF32,
    /// Current noise attenuation in dB.
    pub attenuation_db: AtomicF32,
    /// Speech-presence probability of the latest frame.
    pub speech_probability: AtomicF32,
    /// Running suppressor, a [`crate::suppressor::SuppressorKind`] as `u32`.
    pub suppressor: AtomicU32,
    /// Current auto-volume gain in dB.
    pub agc_gain_db: AtomicF32,
    /// Current noise-gate gain in dB.
    pub gate_gain_db: AtomicF32,
    /// Input level (RMS, dBFS) of the latest frame.
    pub input_dbfs: AtomicF32,
    /// Output level (RMS, dBFS) of the latest frame.
    pub output_dbfs: AtomicF32,
    /// Frames processed since start.
    pub frames: AtomicU64,
    /// Capture packets flagged as discontinuous by the OS (input glitches).
    pub capture_glitches: AtomicU64,
    /// Samples the processed stream could not deliver (ring full).
    pub overruns: AtomicU64,
    /// Render periods that had to be padded with silence.
    pub underruns: AtomicU64,
    /// Samples dropped by the render side to bound latency.
    pub latency_trims: AtomicU64,
    /// Samples currently buffered between processing and playback.
    pub ring_fill: AtomicU32,
    /// How long a completed frame waited for the capture packet that
    /// carried its last sample to be delivered (smoothed), in ms. Zero when
    /// capture packets line up with 10 ms frames.
    pub capture_wait_ms: AtomicF32,
    /// Look-ahead of the capture resampler in ms (0 for 48 kHz devices).
    pub capture_resampler_ms: AtomicF32,
    /// Capture device period in milliseconds.
    pub capture_period_ms: AtomicF32,
    /// Render device period in milliseconds.
    pub render_period_ms: AtomicF32,
    /// Audio queued inside the render device buffer, in milliseconds.
    pub render_queued_ms: AtomicF32,
    /// Input / output waveform history for the UI.
    pub scope: crate::scope::Scope,
}

impl EngineStats {
    pub fn new() -> Self {
        Self::default()
    }

    /// Estimated latency added by the engine between the microphone driver
    /// and the processed output, in ms: algorithmic delay + capture
    /// alignment wait + resampler look-ahead.
    pub fn engine_latency_ms(&self) -> f32 {
        crate::consts::ALGORITHMIC_DELAY_MS
            + self.capture_wait_ms.load()
            + self.capture_resampler_ms.load()
    }

    /// Read and reset the peak DSP load.
    pub fn take_peak_load(&self) -> f32 {
        let v = self.dsp_load_peak.load();
        self.dsp_load_peak.store(0.0);
        v
    }

    #[inline]
    pub fn add(counter: &AtomicU64, n: u64) {
        counter.fetch_add(n, Ordering::Relaxed);
    }

    #[inline]
    pub fn get(counter: &AtomicU64) -> u64 {
        counter.load(Ordering::Relaxed)
    }
}

/// RMS level of a block in dBFS (floored at -120).
#[inline]
pub fn rms_dbfs(x: &[f32]) -> f32 {
    if x.is_empty() {
        return -120.0;
    }
    let e = x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32;
    if e <= 1e-12 {
        -120.0
    } else {
        10.0 * e.log10()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_f32_round_trip() {
        let a = AtomicF32::zero();
        a.store(-3.25);
        assert_eq!(a.load(), -3.25);
    }

    #[test]
    fn dbfs_levels() {
        assert_eq!(rms_dbfs(&[0.0; 10]), -120.0);
        assert!((rms_dbfs(&[1.0; 10])).abs() < 1e-6);
        assert!((rms_dbfs(&[0.1; 10]) + 20.0).abs() < 1e-4);
    }
}
