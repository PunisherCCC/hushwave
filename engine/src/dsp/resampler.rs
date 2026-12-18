//! Streaming sample-rate converter: polyphase Kaiser-windowed sinc with
//! linear interpolation between phases.
//!
//! * Arbitrary rational ratios (44.1 kHz, 16 kHz, 96 kHz, 192 kHz, ...).
//! * Position is tracked as an exact rational number, so long streams never
//!   drift.
//! * ~80 dB stop-band, pass-band flat to ~0.88 of the lower Nyquist.
//! * When the rates are equal the converter is a zero-latency copy.
//! * No allocation after construction.

use core::f64::consts::PI;

/// Kernel half-length (taps per side) at a 1:1 cut-off.
const BASE_HALF_TAPS: usize = 32;
/// Number of tabulated filter phases (interpolated linearly in between).
const PHASES: usize = 256;
/// Kaiser window beta (~80 dB stop-band attenuation).
const KAISER_BETA: f64 = 8.0;
/// Cut-off relative to the lower of the two Nyquist frequencies.
const CUTOFF: f64 = 0.92;

/// Streaming resampler for one channel.
pub struct Resampler {
    in_rate: u64,
    out_rate: u64,
    passthrough: bool,
    half: usize,
    taps: usize,
    /// `(PHASES + 1) * taps` coefficients, one row per phase.
    table: Vec<f32>,
    /// Input history; `hist[pos]` is the sample at the current position.
    hist: Vec<f32>,
    len: usize,
    pos: usize,
    /// Fractional position numerator in units of `1 / out_rate`.
    frac: u64,
    dropped: u64,
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

/// Zeroth-order modified Bessel function of the first kind.
fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let q = x * x / 4.0;
    for k in 1..64 {
        term *= q / (k as f64 * k as f64);
        sum += term;
        if term < sum * 1e-17 {
            break;
        }
    }
    sum
}

impl Resampler {
    /// Create a converter from `in_rate` to `out_rate` Hz. `max_input_block`
    /// is the largest number of input samples passed to a single
    /// [`process`](Self::process) call without being consumed (it sizes the
    /// internal history; larger blocks are still accepted and split).
    pub fn new(in_rate: u32, out_rate: u32, max_input_block: usize) -> Self {
        let in_rate = in_rate.max(1) as u64;
        let out_rate = out_rate.max(1) as u64;
        let g = gcd(in_rate, out_rate);
        let (in_r, out_r) = (in_rate / g, out_rate / g);
        let passthrough = in_r == out_r;

        let ratio = (out_r as f64 / in_r as f64).min(1.0);
        let fc = CUTOFF * ratio;
        let half = if passthrough {
            1
        } else {
            ((BASE_HALF_TAPS as f64 / ratio).ceil() as usize).max(BASE_HALF_TAPS)
        };
        let taps = 2 * half;

        let mut table = vec![0.0f32; (PHASES + 1) * taps];
        if !passthrough {
            let i0_beta = bessel_i0(KAISER_BETA);
            for p in 0..=PHASES {
                let phi = p as f64 / PHASES as f64;
                let row = &mut table[p * taps..(p + 1) * taps];
                let mut sum = 0.0f64;
                let mut tmp = vec![0.0f64; taps];
                for (k, t) in tmp.iter_mut().enumerate() {
                    // Tap k multiplies x[pos - half + 1 + k].
                    let x = (k as f64 - (half as f64 - 1.0)) - phi;
                    let arg = PI * fc * x;
                    let sinc = if arg.abs() < 1e-12 {
                        1.0
                    } else {
                        arg.sin() / arg
                    };
                    let r = x / half as f64;
                    let win = if r.abs() >= 1.0 {
                        0.0
                    } else {
                        bessel_i0(KAISER_BETA * (1.0 - r * r).sqrt()) / i0_beta
                    };
                    *t = fc * sinc * win;
                    sum += *t;
                }
                for (dst, &v) in row.iter_mut().zip(&tmp) {
                    *dst = (v / sum) as f32;
                }
            }
        }

        let cap = taps + max_input_block.max(1) + 4;
        Self {
            in_rate: in_r,
            out_rate: out_r,
            passthrough,
            half,
            taps,
            table,
            hist: vec![0.0; cap],
            len: half - 1,
            pos: half - 1,
            frac: 0,
            dropped: 0,
        }
    }

    /// True if input and output rates are equal (plain copy).
    pub fn is_passthrough(&self) -> bool {
        self.passthrough
    }

    /// Delay introduced by the filter, in input samples.
    pub fn latency_input_samples(&self) -> usize {
        if self.passthrough {
            0
        } else {
            self.half
        }
    }

    /// Upper bound on the output produced from `n` input samples.
    pub fn max_output_for(&self, n: usize) -> usize {
        if self.passthrough {
            n
        } else {
            ((n as u64 * self.out_rate) / self.in_rate) as usize + 2
        }
    }

    /// Input samples that must still be supplied so that the next
    /// `n_out` outputs can be produced.
    pub fn input_needed_for(&self, n_out: usize) -> usize {
        if self.passthrough {
            return n_out;
        }
        if n_out == 0 {
            return 0;
        }
        let advance = self.frac + (n_out as u64 - 1) * self.in_rate;
        let last = self.pos + (advance / self.out_rate) as usize;
        (last + self.half + 1).saturating_sub(self.len)
    }

    /// Samples dropped because the caller's output buffer was too small.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Clear the history (the next output starts from silence).
    pub fn reset(&mut self) {
        self.hist.fill(0.0);
        self.len = self.half - 1;
        self.pos = self.half - 1;
        self.frac = 0;
    }

    /// Convert `input`, writing at most `output.len()` samples. Returns the
    /// number written. All input is consumed; if `output` is too small to
    /// hold everything it produces, the excess input is dropped and counted.
    pub fn process(&mut self, input: &[f32], output: &mut [f32]) -> usize {
        if self.passthrough {
            let n = input.len().min(output.len());
            output[..n].copy_from_slice(&input[..n]);
            self.dropped += (input.len() - n) as u64;
            return n;
        }
        let mut input = input;
        let mut produced = 0;
        loop {
            while produced < output.len() && self.pos + self.half < self.len {
                output[produced] = self.interpolate();
                produced += 1;
                self.frac += self.in_rate;
                self.pos += (self.frac / self.out_rate) as usize;
                self.frac %= self.out_rate;
            }
            self.compact();
            if input.is_empty() {
                break;
            }
            let room = self.hist.len() - self.len;
            if room == 0 {
                self.dropped += input.len() as u64;
                break;
            }
            let n = room.min(input.len());
            self.hist[self.len..self.len + n].copy_from_slice(&input[..n]);
            self.len += n;
            input = &input[n..];
        }
        produced
    }

    #[inline]
    fn interpolate(&self) -> f32 {
        let num = self.frac * PHASES as u64;
        let idx = (num / self.out_rate) as usize;
        let t = (num % self.out_rate) as f32 / self.out_rate as f32;
        let start = self.pos + 1 - self.half;
        let x = &self.hist[start..start + self.taps];
        let r0 = &self.table[idx * self.taps..(idx + 1) * self.taps];
        let r1 = &self.table[(idx + 1) * self.taps..(idx + 2) * self.taps];
        let mut y0 = 0.0f32;
        let mut y1 = 0.0f32;
        for ((&xv, &a), &b) in x.iter().zip(r0).zip(r1) {
            y0 += xv * a;
            y1 += xv * b;
        }
        y0 + t * (y1 - y0)
    }

    /// Drop history that is no longer needed.
    fn compact(&mut self) {
        let keep_from = self.pos + 1 - self.half;
        if keep_from == 0 {
            return;
        }
        let keep_from = keep_from.min(self.len);
        self.hist.copy_within(keep_from..self.len, 0);
        self.len -= keep_from;
        self.pos -= keep_from;
    }
}

/// Convert a complete signal. The output is time-aligned with the input
/// (sample 0 maps to sample 0) and has `round(len * out_rate / in_rate)`
/// samples.
pub fn resample_offline(input: &[f32], in_rate: u32, out_rate: u32) -> Vec<f32> {
    let block = 4096;
    let mut r = Resampler::new(in_rate, out_rate, block);
    let target = ((input.len() as u64 * out_rate as u64 + in_rate as u64 / 2)
        / in_rate.max(1) as u64) as usize;
    let mut out = Vec::with_capacity(target + 8);
    let mut buf = vec![0.0f32; r.max_output_for(block)];
    for chunk in input.chunks(block) {
        let n = r.process(chunk, &mut buf);
        out.extend_from_slice(&buf[..n]);
    }
    // Flush the filter look-ahead with silence.
    let tail = vec![0.0f32; r.latency_input_samples() + 2];
    let n = r.process(&tail, &mut buf);
    out.extend_from_slice(&buf[..n]);
    out.resize(target, 0.0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_resample_is_time_aligned() {
        let x = tone(44_100, 1000.0, 44_100);
        let y = resample_offline(&x, 44_100, 48_000);
        assert_eq!(y.len(), 48_000);
        let ideal = tone(48_000, 1000.0, 48_000);
        let err: f64 = y[1000..47_000]
            .iter()
            .zip(&ideal[1000..47_000])
            .map(|(a, b)| (*a as f64 - *b as f64).powi(2))
            .sum();
        let sig: f64 = ideal[1000..47_000]
            .iter()
            .map(|v| (*v as f64).powi(2))
            .sum();
        let snr = 10.0 * (sig / err).log10();
        assert!(snr > 70.0, "alignment SNR {snr:.1} dB");
    }

    fn tone(rate: u32, freq: f64, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| (2.0 * PI * freq * i as f64 / rate as f64).sin() as f32)
            .collect()
    }

    fn convert(r: &mut Resampler, input: &[f32], block: usize) -> Vec<f32> {
        let mut out = Vec::new();
        let mut buf = vec![0.0f32; r.max_output_for(block)];
        for chunk in input.chunks(block) {
            let n = r.process(chunk, &mut buf);
            out.extend_from_slice(&buf[..n]);
        }
        out
    }

    fn rms(x: &[f32]) -> f64 {
        (x.iter().map(|&v| v as f64 * v as f64).sum::<f64>() / x.len() as f64).sqrt()
    }

    /// Residual after removing the best-fit sinusoid at `freq`.
    fn tone_snr_db(x: &[f32], rate: u32, freq: f64) -> f64 {
        let (mut c, mut s) = (0.0f64, 0.0f64);
        for (i, &v) in x.iter().enumerate() {
            let a = 2.0 * PI * freq * i as f64 / rate as f64;
            c += v as f64 * a.cos();
            s += v as f64 * a.sin();
        }
        let n = x.len() as f64;
        let (c, s) = (2.0 * c / n, 2.0 * s / n);
        let mut err = 0.0f64;
        let mut sig = 0.0f64;
        for (i, &v) in x.iter().enumerate() {
            let a = 2.0 * PI * freq * i as f64 / rate as f64;
            let fit = c * a.cos() + s * a.sin();
            err += (v as f64 - fit).powi(2);
            sig += fit * fit;
        }
        10.0 * (sig / err).log10()
    }

    #[test]
    fn passthrough_is_exact() {
        let mut r = Resampler::new(48_000, 48_000, 512);
        assert!(r.is_passthrough());
        let x = tone(48_000, 1000.0, 4800);
        let y = convert(&mut r, &x, 480);
        assert_eq!(x, y);
    }

    #[test]
    fn output_count_follows_ratio_without_drift() {
        for &(i, o) in &[
            (44_100u32, 48_000u32),
            (48_000, 44_100),
            (16_000, 48_000),
            (96_000, 48_000),
        ] {
            let mut r = Resampler::new(i, o, 1024);
            let n_in = i as usize * 10;
            let y = convert(&mut r, &vec![0.0; n_in], 441);
            let expected =
                (n_in as f64 * o as f64 / i as f64) as i64 - r.half as i64 * o as i64 / i as i64;
            assert!(
                (y.len() as i64 - expected).abs() <= 2,
                "{i}->{o}: {} vs {expected}",
                y.len()
            );
        }
    }

    #[test]
    fn clean_tone_conversion() {
        for &(i, o, f) in &[
            (44_100u32, 48_000u32, 1000.0),
            (48_000, 44_100, 3000.0),
            (16_000, 48_000, 440.0),
            (96_000, 48_000, 5000.0),
            (48_000, 16_000, 1000.0),
        ] {
            let mut r = Resampler::new(i, o, 1024);
            let x = tone(i, f, i as usize * 2);
            let y = convert(&mut r, &x, 300);
            let tail = &y[y.len() / 4..y.len() - 200];
            let snr = tone_snr_db(tail, o, f);
            assert!(snr > 70.0, "{i}->{o} @ {f} Hz: SNR {snr:.1} dB");
            assert!((rms(tail) - core::f64::consts::FRAC_1_SQRT_2).abs() < 0.01);
        }
    }

    #[test]
    fn passband_is_flat_for_voice() {
        for (f, tol_db) in [
            (100.0, 0.05),
            (1000.0, 0.05),
            (8000.0, 0.05),
            (16_000.0, 0.05),
            (19_000.0, 0.25),
        ] {
            let mut r = Resampler::new(44_100, 48_000, 1024);
            let x = tone(44_100, f, 44_100);
            let y = convert(&mut r, &x, 441);
            let g = rms(&y[4000..y.len() - 4000]) / core::f64::consts::FRAC_1_SQRT_2;
            assert!((20.0 * g.log10()).abs() < tol_db, "{f} Hz gain {g}");
        }
    }

    #[test]
    fn rejects_aliases_when_downsampling() {
        // 30 kHz at 96 kHz would alias to 18 kHz at 48 kHz.
        let mut r = Resampler::new(96_000, 48_000, 1024);
        let x = tone(96_000, 30_000.0, 96_000);
        let y = convert(&mut r, &x, 960);
        let level =
            20.0 * (rms(&y[2000..y.len() - 2000]) / core::f64::consts::FRAC_1_SQRT_2).log10();
        assert!(level < -70.0, "alias level {level:.1} dB");
    }

    #[test]
    fn pull_mode_produces_exact_counts() {
        let mut r = Resampler::new(48_000, 44_100, 2048);
        let src = tone(48_000, 1000.0, 48_000);
        let mut cursor = 0;
        let mut out = vec![0.0f32; 1024];
        for want in [441usize, 128, 1000, 1, 517, 300] {
            let need = r.input_needed_for(want);
            let chunk = &src[cursor..cursor + need];
            cursor += need;
            let got = r.process(chunk, &mut out[..want]);
            assert_eq!(got, want);
            // The request was exact: one more output needs more input.
            assert!(r.input_needed_for(1) >= 1);
        }
        assert_eq!(r.dropped(), 0);
    }
}
