//! Second-order IIR section (transposed direct form II) and the
//! DC-removal high-pass filter.

use core::f64::consts::PI;

/// Normalised biquad coefficients (`a0 == 1`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BiquadCoeffs {
    pub b0: f32,
    pub b1: f32,
    pub b2: f32,
    pub a1: f32,
    pub a2: f32,
}

impl BiquadCoeffs {
    /// RBJ cookbook high-pass with quality factor `q`.
    /// `q = 1/sqrt(2)` gives a 2nd-order Butterworth response.
    pub fn highpass(cutoff_hz: f32, sample_rate: f32, q: f32) -> Self {
        let w0 = 2.0 * PI * cutoff_hz as f64 / sample_rate as f64;
        let (s, c) = w0.sin_cos();
        let alpha = s / (2.0 * q as f64);
        let a0 = 1.0 + alpha;
        Self {
            b0: (((1.0 + c) / 2.0) / a0) as f32,
            b1: (-(1.0 + c) / a0) as f32,
            b2: (((1.0 + c) / 2.0) / a0) as f32,
            a1: ((-2.0 * c) / a0) as f32,
            a2: ((1.0 - alpha) / a0) as f32,
        }
    }

    /// RBJ cookbook low shelf (slope 1): `gain_db` below `hz`.
    pub fn low_shelf(hz: f32, sample_rate: f32, gain_db: f32) -> Self {
        Self::shelf(hz, sample_rate, gain_db, 1.0)
    }

    /// RBJ cookbook high shelf (slope 1): `gain_db` above `hz`.
    pub fn high_shelf(hz: f32, sample_rate: f32, gain_db: f32) -> Self {
        Self::shelf(hz, sample_rate, gain_db, -1.0)
    }

    /// Both shelves; `side` is 1 for low and -1 for high, the only difference
    /// in their formulas.
    fn shelf(hz: f32, sample_rate: f32, gain_db: f32, side: f64) -> Self {
        let w0 = 2.0 * PI * hz as f64 / sample_rate as f64;
        let (s, c) = w0.sin_cos();
        let a = 10f64.powf(gain_db as f64 / 40.0);
        let alpha = s / 2.0 * core::f64::consts::SQRT_2;
        let root = 2.0 * a.sqrt() * alpha;
        let (up, down) = (a + 1.0, (a - 1.0) * side);
        let a0 = up + down * c + root;
        Self {
            b0: (a * (up - down * c + root) / a0) as f32,
            b1: (2.0 * a * side * ((a - 1.0) - (a + 1.0) * side * c) / a0) as f32,
            b2: (a * (up - down * c - root) / a0) as f32,
            a1: (-2.0 * side * ((a - 1.0) + (a + 1.0) * side * c) / a0) as f32,
            a2: ((up + down * c - root) / a0) as f32,
        }
    }

    /// Magnitude response at `freq_hz` (used by tests and diagnostics).
    pub fn magnitude_at(&self, freq_hz: f32, sample_rate: f32) -> f32 {
        let w = 2.0 * PI * freq_hz as f64 / sample_rate as f64;
        let (s1, c1) = w.sin_cos();
        let (s2, c2) = (2.0 * w).sin_cos();
        let (b0, b1, b2) = (self.b0 as f64, self.b1 as f64, self.b2 as f64);
        let (a1, a2) = (self.a1 as f64, self.a2 as f64);
        let nr = b0 + b1 * c1 + b2 * c2;
        let ni = -(b1 * s1 + b2 * s2);
        let dr = 1.0 + a1 * c1 + a2 * c2;
        let di = -(a1 * s1 + a2 * s2);
        (((nr * nr + ni * ni) / (dr * dr + di * di)).sqrt()) as f32
    }
}

/// Biquad filter state. State is kept in `f64` so very low cut-off
/// frequencies stay numerically clean at 48 kHz.
#[derive(Clone, Debug)]
pub struct Biquad {
    c: BiquadCoeffs,
    z1: f64,
    z2: f64,
}

impl Biquad {
    pub fn new(c: BiquadCoeffs) -> Self {
        Self {
            c,
            z1: 0.0,
            z2: 0.0,
        }
    }

    /// Clear the filter memory.
    pub fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }

    /// Filter a block in place.
    #[inline]
    pub fn process(&mut self, buf: &mut [f32]) {
        let (b0, b1, b2) = (self.c.b0 as f64, self.c.b1 as f64, self.c.b2 as f64);
        let (a1, a2) = (self.c.a1 as f64, self.c.a2 as f64);
        let (mut z1, mut z2) = (self.z1, self.z2);
        for s in buf.iter_mut() {
            let x = *s as f64;
            let y = b0 * x + z1;
            z1 = b1 * x - a1 * y + z2;
            z2 = b2 * x - a2 * y;
            *s = y as f32;
        }
        // Flush tiny values so silence never produces denormals.
        if z1.abs() < 1e-30 {
            z1 = 0.0;
        }
        if z2.abs() < 1e-30 {
            z2 = 0.0;
        }
        self.z1 = z1;
        self.z2 = z2;
    }
}

/// 80 Hz (configurable) 2nd-order Butterworth high-pass: removes DC offset,
/// rumble and handling noise below the voice band.
pub struct HighPass {
    stage: Biquad,
}

impl HighPass {
    pub fn new(cutoff_hz: f32, sample_rate: f32) -> Self {
        Self {
            stage: Biquad::new(BiquadCoeffs::highpass(
                cutoff_hz,
                sample_rate,
                core::f32::consts::FRAC_1_SQRT_2,
            )),
        }
    }

    pub fn reset(&mut self) {
        self.stage.reset();
    }

    #[inline]
    pub fn process(&mut self, buf: &mut [f32]) {
        self.stage.process(buf);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone_gain(hp: &mut HighPass, freq: f32) -> f32 {
        let sr = 48_000.0f32;
        let n = 48_000;
        let mut buf: Vec<f32> = (0..n)
            .map(|i| (2.0 * core::f32::consts::PI * freq * i as f32 / sr).sin())
            .collect();
        hp.reset();
        hp.process(&mut buf);
        // Ignore the first half second (transient).
        let tail = &buf[n / 2..];
        let rms = (tail.iter().map(|v| v * v).sum::<f32>() / tail.len() as f32).sqrt();
        rms * core::f32::consts::SQRT_2
    }

    #[test]
    fn removes_dc() {
        let mut hp = HighPass::new(80.0, 48_000.0);
        let mut buf = vec![0.5f32; 48_000];
        hp.process(&mut buf);
        assert!(buf[47_999].abs() < 1e-4);
    }

    #[test]
    fn butterworth_response() {
        let mut hp = HighPass::new(80.0, 48_000.0);
        let g80 = tone_gain(&mut hp, 80.0);
        let g20 = tone_gain(&mut hp, 20.0);
        let g1k = tone_gain(&mut hp, 1000.0);
        // -3 dB at cut-off, ~-24 dB two octaves below, flat in the voice band.
        assert!((20.0 * g80.log10() + 3.01).abs() < 0.3, "80 Hz: {g80}");
        assert!(20.0 * g20.log10() < -22.0, "20 Hz: {g20}");
        assert!((g1k - 1.0).abs() < 0.01, "1 kHz: {g1k}");
    }

    #[test]
    fn shelves_lift_one_side_only() {
        let db = |c: BiquadCoeffs, hz| 20.0 * c.magnitude_at(hz, 48_000.0).log10();
        let low = BiquadCoeffs::low_shelf(220.0, 48_000.0, 4.5);
        assert!((db(low, 10.0) - 4.5).abs() < 0.1, "{}", db(low, 10.0));
        assert!(db(low, 8000.0).abs() < 0.1, "{}", db(low, 8000.0));
        let high = BiquadCoeffs::high_shelf(3800.0, 48_000.0, -3.0);
        assert!((db(high, 20_000.0) + 3.0).abs() < 0.1);
        assert!(db(high, 100.0).abs() < 0.1);
    }

    #[test]
    fn analytic_magnitude_matches() {
        let c = BiquadCoeffs::highpass(80.0, 48_000.0, core::f32::consts::FRAC_1_SQRT_2);
        assert!((c.magnitude_at(80.0, 48_000.0) - core::f32::consts::FRAC_1_SQRT_2).abs() < 1e-3);
        assert!(c.magnitude_at(0.0, 48_000.0) < 1e-6);
    }
}
