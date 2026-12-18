//! Low-delay short-time Fourier transform (weighted overlap-add).
//!
//! A symmetric 20 ms window with a 10 ms hop has an input-to-output delay of
//! 20 ms (one hop of framing plus one hop of overlap). That alone would use
//! the whole latency budget, so this STFT uses an asymmetric window pair in
//! the spirit of Mauler & Martin, "A low delay, variable resolution, perfect
//! reconstruction spectral analysis-synthesis system for speech enhancement"
//! (EUSIPCO 2007):
//!
//! * The **analysis** window spans the full `FFT_SIZE` (960 samples), so the
//!   frequency resolution is that of a 20 ms frame. It rises slowly (half a
//!   sqrt-Hann over `N - M` samples) and falls quickly (over `M` samples).
//! * The **synthesis** window is non-zero only on the last `R + M` samples.
//!   The product `analysis * synthesis` is a Tukey taper (flat top, raised
//!   cosine ramps of length `M`) that sums to exactly one at hop `R`.
//!
//! With hop `R = 480` and overlap `M = 120`, each output hop lags its input
//! hop by `M = 120` samples. In a real-time stream the block must also be
//! collected first (`R` samples), so the input-to-output latency is
//! `R + M = 600` samples (12.5 ms). Reconstruction is exact when the
//! spectrum is left unchanged.

use super::complex::Complex;
use super::fft::RealFft;
use crate::consts::{FFT_SIZE, FRAME_SIZE, NUM_BINS, SYNTH_OVERLAP};
use core::f64::consts::PI;

const N: usize = FFT_SIZE;
const R: usize = FRAME_SIZE;
const M: usize = SYNTH_OVERLAP;
/// Support of the synthesis window.
const L: usize = R + M;

/// Analysis and synthesis windows of the low-delay STFT.
pub struct LowDelayWindows {
    pub analysis: Vec<f32>,
    pub synthesis: Vec<f32>,
}

impl LowDelayWindows {
    pub fn new() -> Self {
        let mut analysis = vec![0.0f32; N];
        let mut synthesis = vec![0.0f32; N];
        let rise = N - M;
        for (n, w) in analysis.iter_mut().enumerate() {
            *w = if n < rise {
                (PI * n as f64 / (2.0 * rise as f64)).sin() as f32
            } else {
                let j = (n - rise) as f64;
                (PI * (j + 0.5) / (2.0 * M as f64)).cos() as f32
            };
        }
        // Product window: rising sin^2 ramp, flat top, falling cos^2 ramp.
        for (n, s) in synthesis.iter_mut().enumerate().skip(N - L) {
            let j = n - (N - L);
            let product = if j < M {
                let x = (PI * (j as f64 + 0.5) / (2.0 * M as f64)).sin();
                x * x
            } else if n < N - M {
                1.0
            } else {
                let k = (n - (N - M)) as f64;
                let x = (PI * (k + 0.5) / (2.0 * M as f64)).cos();
                x * x
            };
            let a = analysis[n] as f64;
            *s = if a > 1e-9 { (product / a) as f32 } else { 0.0 };
        }
        Self {
            analysis,
            synthesis,
        }
    }
}

impl Default for LowDelayWindows {
    fn default() -> Self {
        Self::new()
    }
}

/// Streaming STFT: call [`Stft::analyze`] with each new hop of input,
/// modify [`Stft::spectrum_mut`], then call [`Stft::synthesize`] to get one
/// hop of output, delayed by [`Stft::DELAY`] samples relative to the input.
pub struct Stft {
    fft: RealFft,
    win: LowDelayWindows,
    /// Last `N` input samples.
    history: Vec<f32>,
    /// Windowed frame / inverse-FFT output.
    time: Vec<f32>,
    spectrum: Vec<Complex>,
    /// Overlap-add accumulator covering the synthesis support.
    acc: Vec<f32>,
}

impl Stft {
    /// Delay of the output stream relative to the input stream, in samples
    /// (excludes the `R` samples of framing a real-time stream adds).
    pub const DELAY: usize = M;

    pub fn new() -> Self {
        // FFT_SIZE is a compile-time constant that factors into 2, 3, 5.
        let fft = match RealFft::new(N) {
            Ok(f) => f,
            Err(e) => unreachable!("{e}"),
        };
        Self {
            fft,
            win: LowDelayWindows::new(),
            history: vec![0.0; N],
            time: vec![0.0; N],
            spectrum: vec![Complex::ZERO; NUM_BINS],
            acc: vec![0.0; L],
        }
    }

    /// Clear all internal state.
    pub fn reset(&mut self) {
        self.history.fill(0.0);
        self.time.fill(0.0);
        self.spectrum.fill(Complex::ZERO);
        self.acc.fill(0.0);
    }

    /// Push one hop (`FRAME_SIZE` samples) and compute its spectrum.
    pub fn analyze(&mut self, hop: &[f32]) {
        debug_assert_eq!(hop.len(), R);
        if hop.len() != R {
            return;
        }
        self.history.copy_within(R.., 0);
        self.history[N - R..].copy_from_slice(hop);
        for ((t, &x), &w) in self
            .time
            .iter_mut()
            .zip(&self.history)
            .zip(&self.win.analysis)
        {
            *t = x * w;
        }
        self.fft.forward(&self.time, &mut self.spectrum);
    }

    /// Spectrum of the most recent frame (`NUM_BINS` bins).
    pub fn spectrum(&self) -> &[Complex] {
        &self.spectrum
    }

    /// Mutable spectrum of the most recent frame.
    pub fn spectrum_mut(&mut self) -> &mut [Complex] {
        &mut self.spectrum
    }

    /// Inverse-transform the (possibly modified) spectrum, overlap-add it,
    /// and write one hop of finished output.
    pub fn synthesize(&mut self, out: &mut [f32]) {
        debug_assert_eq!(out.len(), R);
        if out.len() != R {
            return;
        }
        self.fft.inverse(&self.spectrum, &mut self.time);
        let tail = &self.time[N - L..];
        let ws = &self.win.synthesis[N - L..];
        for ((a, &t), &w) in self.acc.iter_mut().zip(tail).zip(ws) {
            *a += t * w;
        }
        out.copy_from_slice(&self.acc[..R]);
        self.acc.copy_within(R.., 0);
        self.acc[M..].fill(0.0);
    }
}

impl Default for Stft {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn product_window_sums_to_one() {
        let w = LowDelayWindows::new();
        let p: Vec<f32> = w
            .analysis
            .iter()
            .zip(&w.synthesis)
            .map(|(a, s)| a * s)
            .collect();
        // The samples finalised after each frame are positions N-L..N-M of
        // that frame, which overlap positions N-L+R..N of the previous frame.
        for n in (N - L)..(N - M) {
            let prev = if n + R < N { p[n + R] } else { 0.0 };
            let s = p[n] + prev;
            assert!((s - 1.0).abs() < 1e-5, "n={n} s={s}");
        }
        // Nothing outside the synthesis support contributes.
        assert!(p[..N - L].iter().all(|&v| v == 0.0));
    }

    #[test]
    fn synthesis_gain_is_bounded() {
        let w = LowDelayWindows::new();
        let max = w.synthesis.iter().cloned().fold(0.0f32, f32::max);
        assert!(max < 2.0, "synthesis window peak {max}");
    }

    #[test]
    fn perfect_reconstruction_with_exact_delay() {
        let mut stft = Stft::new();
        let total = R * 40;
        let mut s = 12345u32;
        let input: Vec<f32> = (0..total)
            .map(|_| {
                s = s.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                ((s >> 9) as f32 / (1u32 << 23) as f32) - 0.5
            })
            .collect();
        let mut output = vec![0.0f32; total];
        for (i, o) in input.chunks(R).zip(output.chunks_mut(R)) {
            stft.analyze(i);
            stft.synthesize(o);
        }
        let d = Stft::DELAY;
        assert_eq!(d, 120);
        for n in (d + N)..total {
            assert!(
                (output[n] - input[n - d]).abs() < 1e-5,
                "n={n} out={} in={}",
                output[n],
                input[n - d]
            );
        }
    }
}
