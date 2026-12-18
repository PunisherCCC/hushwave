//! Classical spectral noise suppression: OM-LSA gain with an unbiased
//! speech-presence-driven noise estimate.
//!
//! * **Noise power** per bin: Gerkmann & Hendriks, "Unbiased MMSE-based noise
//!   power estimation with low complexity and low tracking delay" (IEEE TASLP
//!   2012). Each frame updates the estimate in proportion to the probability
//!   that the bin holds no speech, so a voice is not learned as noise. A
//!   sliding minimum (about 1 s) is its lower bound, so a sudden louder noise
//!   cannot lock the estimate.
//! * **Gain**: optimally-modified log-spectral amplitude estimator of Cohen &
//!   Berdugo, "Speech enhancement for non-stationary noise environments"
//!   (Signal Processing 2001). The log-spectral amplitude gain (Ephraim &
//!   Malah 1985) is blended, in the log domain, with the gain floor according
//!   to the probability of speech. That probability uses the neighbouring
//!   bins, the wider band and the whole frame, so isolated noise peaks
//!   ("musical noise") stay at the floor.
//! * **A-priori SNR**: the decision-directed estimate (Ephraim & Malah 1984)
//!   blended with selective cepstral smoothing (Breithaupt, Gerkmann &
//!   Martin, ICASSP 2008), which keeps the spectral envelope and the pitch of
//!   a voice and averages out random peaks.
//!
//! The constants were tuned with `hushwave-bench --quality`.
//!
//! Adds no delay and never allocates after construction.

use super::complex::Complex;
use super::fft::RealFft;
use super::strength::Strength;
use crate::consts::{FFT_SIZE, NUM_BINS, SAMPLE_RATE};

const POWER_FLOOR: f32 = 1e-20;
/// Frames during which the noise estimate adapts quickly at start-up.
const WARMUP_FRAMES: u32 = 20;

// Noise estimator (100 frames per second).
/// A-priori SNR assumed when a bin holds speech (15 dB).
const XI_H1: f32 = 31.622_776;
/// Smoothing of the noise estimate.
const NOISE_ALPHA: f32 = 0.9;
/// The estimator reads low by about 1 dB on steady noise (measured).
const NOISE_BIAS: f32 = 1.26;
/// Smoothing of the speech-presence probability used against lock-up.
const PRESENCE_ALPHA: f32 = 0.9;
const PRESENCE_MAX: f32 = 0.99;
/// Sliding minimum: `MIN_BLOCKS` blocks of `MIN_BLOCK_FRAMES` frames.
const MIN_BLOCKS: usize = 8;
const MIN_BLOCK_FRAMES: u32 = 14;
/// Smoothing of the power whose minimum is tracked.
const MIN_SMOOTH: f32 = 0.7;

// Gain.
/// Weight of the previous frame in the a-priori SNR.
const DD_ALPHA: f32 = 0.88;
const XI_MIN: f32 = 3e-3; // -25 dB
/// Smoothing of the a-priori SNR behind the speech-absence estimate.
const ZETA_SMOOTH: f32 = 0.7;
/// Smoothed a-priori SNR where speech is taken as absent / present.
const ZETA_MIN: f32 = 0.1; // -10 dB
const ZETA_MAX: f32 = 0.316_227_77; // -5 dB
                                    // A-priori SNR from cepstral smoothing.
/// Smoothing per cepstral region: envelope, its details, fine structure.
const CEPS_ENVELOPE: f32 = 0.2;
const CEPS_DETAIL: f32 = 0.5;
const CEPS_FINE: f32 = 0.92;
/// Smoothing at the pitch peak of a voice.
const CEPS_PITCH: f32 = 0.2;
/// How slowly the smoothing itself returns to `CEPS_FINE`.
const CEPS_HOLD: f32 = 0.9;
/// Height of a cepstral peak that counts as pitch.
const PITCH_PEAK: f32 = 0.2;
/// Floor of the instantaneous speech power relative to the noise.
const ML_MIN: f32 = 0.03;
/// Correction for averaging logarithms.
const LOG_BIAS: f32 = 0.5;
/// Share of the cepstral estimate in the a-priori SNR (rest: decision-directed).
const CEPS_MIX: f32 = 0.7;

/// Half-widths in bins of the local and wide frequency averages.
const LOCAL_BINS: usize = 1;
const WIDE_BINS: usize = 9;
/// Largest a-priori probability of speech absence.
const ABSENCE_MAX: f32 = 0.95;
/// Weight of both neighbours in the evidence for speech in a bin.
const NEIGHBOURS: f32 = 0.67;

/// Voice-band SNR (dB) at which the voice probability is 0.5, and the
/// width of the transition (dB per logistic unit).
const VAD_CENTER_DB: f32 = 3.5;
/// The same for the average over some 50 ms, which varies less and so can
/// tell a weaker voice from noise.
const VAD_SMOOTH_CENTER_DB: f32 = 2.0;
const VAD_SMOOTH: f32 = 0.8;
const VAD_SLOPE_DB: f32 = 0.5;
/// Each bin counts relative to its own noise, at most this much (20 dB), so
/// neither loud low-frequency noise nor a single tone decides alone.
const BIN_SNR_MAX: f32 = 100.0;

/// Lookup table of `½·E1(v)` over `v` in dB (the log of the factor by which
/// the log-spectral amplitude gain exceeds the Wiener gain).
struct HalfE1 {
    table: Vec<f32>,
}

impl HalfE1 {
    const MIN_DB: f32 = -40.0;
    const MAX_DB: f32 = 12.0;
    const PER_DB: f32 = 4.0;

    fn new() -> Self {
        let n = ((Self::MAX_DB - Self::MIN_DB) * Self::PER_DB) as usize + 2;
        let table = (0..n)
            .map(|i| {
                let db = Self::MIN_DB as f64 + i as f64 / Self::PER_DB as f64;
                (0.5 * exp_integral(10f64.powf(db / 10.0))) as f32
            })
            .collect();
        Self { table }
    }

    /// `½·E1(e^ln_v)`.
    #[inline]
    fn at_ln(&self, ln_v: f32) -> f32 {
        let db = ln_v * (10.0 / core::f32::consts::LN_10);
        let x = (db.clamp(Self::MIN_DB, Self::MAX_DB) - Self::MIN_DB) * Self::PER_DB;
        let i = (x as usize).min(self.table.len() - 2);
        let f = x - i as f32;
        self.table[i] + (self.table[i + 1] - self.table[i]) * f
    }
}

/// Exponential integral `E1(x)` for `x > 0`: power series below 1, continued
/// fraction (modified Lentz) above.
fn exp_integral(x: f64) -> f64 {
    const EULER: f64 = 0.577_215_664_901_532_9;
    if x <= 1.0 {
        let mut sum = -EULER - x.ln();
        let mut term = 1.0;
        for n in 1..40 {
            term *= -x / n as f64;
            sum -= term / n as f64;
        }
        sum
    } else {
        let mut b = x + 1.0;
        let mut c = 1e300;
        let mut d = 1.0 / b;
        let mut h = d;
        for i in 1..200 {
            let a = -((i * i) as f64);
            b += 2.0;
            d = 1.0 / (a * d + b);
            c = b + a / c;
            h *= c * d;
        }
        h * (-x).exp()
    }
}

/// OM-LSA suppressor state.
pub struct OmLsa {
    half_e1: HalfE1,
    fft: RealFft,
    log_spectrum: Vec<Complex>,
    cepstrum: Vec<f32>,
    smooth_cepstrum: Vec<f32>,
    smooth_alpha: Vec<f32>,
    noise: Vec<f32>,
    presence: Vec<f32>,
    smoothed: Vec<f32>,
    block_min: Vec<f32>,
    /// `MIN_BLOCKS` rows of finished block minima.
    past_min: Vec<f32>,
    block_row: usize,
    block_frame: u32,
    /// `G_H1² · |Y|²` of the previous frame.
    prev_clean: Vec<f32>,
    xi: Vec<f32>,
    gamma: Vec<f32>,
    zeta: Vec<f32>,
    /// Running sum of `zeta`: `zeta_sum[k]` = Σ zeta[..k].
    zeta_sum: Vec<f32>,
    gains: Vec<f32>,
    vad_range: (usize, usize),
    ln_floor: f32,
    frames: u32,
    /// Smoothed mean signal-to-noise ratio of the voice band.
    band_snr: f32,
    speech_probability: f32,
}

impl OmLsa {
    pub fn new(strength: Strength) -> Self {
        let bin_hz = SAMPLE_RATE as f32 / FFT_SIZE as f32;
        let lo = (300.0 / bin_hz).round() as usize;
        let hi = ((3400.0 / bin_hz).round() as usize).min(NUM_BINS - 1);
        // FFT_SIZE is a compile-time constant that factors into 2, 3, 5.
        let fft = match RealFft::new(FFT_SIZE) {
            Ok(f) => f,
            Err(e) => unreachable!("{e}"),
        };
        let mut s = Self {
            half_e1: HalfE1::new(),
            fft,
            log_spectrum: vec![Complex::ZERO; NUM_BINS],
            cepstrum: vec![0.0; FFT_SIZE],
            smooth_cepstrum: vec![0.0; NUM_BINS],
            smooth_alpha: vec![CEPS_FINE; NUM_BINS],
            noise: vec![POWER_FLOOR; NUM_BINS],
            presence: vec![0.0; NUM_BINS],
            smoothed: vec![0.0; NUM_BINS],
            block_min: vec![f32::MAX; NUM_BINS],
            past_min: vec![f32::MAX; NUM_BINS * MIN_BLOCKS],
            block_row: 0,
            block_frame: 0,
            prev_clean: vec![0.0; NUM_BINS],
            xi: vec![0.0; NUM_BINS],
            gamma: vec![0.0; NUM_BINS],
            zeta: vec![0.0; NUM_BINS],
            zeta_sum: vec![0.0; NUM_BINS + 1],
            gains: vec![1.0; NUM_BINS],
            vad_range: (lo, hi),
            ln_floor: 0.0,
            frames: 0,
            band_snr: 0.0,
            speech_probability: 0.0,
        };
        s.set_strength(strength);
        s
    }

    /// Change strength. Takes effect on the next frame; never allocates.
    pub fn set_strength(&mut self, strength: Strength) {
        self.ln_floor = strength.dsp_floor_db() * (core::f32::consts::LN_10 / 20.0);
    }

    /// Clear all adaptive state (e.g. after switching microphones).
    pub fn reset(&mut self) {
        self.noise.fill(POWER_FLOOR);
        self.presence.fill(0.0);
        self.smoothed.fill(0.0);
        self.block_min.fill(f32::MAX);
        self.past_min.fill(f32::MAX);
        self.block_row = 0;
        self.block_frame = 0;
        self.prev_clean.fill(0.0);
        self.smooth_cepstrum.fill(0.0);
        self.smooth_alpha.fill(CEPS_FINE);
        self.zeta.fill(0.0);
        self.gains.fill(1.0);
        self.frames = 0;
        self.band_snr = 0.0;
        self.speech_probability = 0.0;
    }

    /// Gains computed for the last frame.
    pub fn gains(&self) -> &[f32] {
        &self.gains
    }

    /// Current noise power estimate per bin.
    pub fn noise(&self) -> &[f32] {
        &self.noise
    }

    /// Probability (0..1) that the last frame contains speech: a logistic
    /// function of the mean signal-to-noise ratio of the bins from 300 Hz to
    /// 3.4 kHz.
    pub fn speech_probability(&self) -> f32 {
        self.speech_probability
    }

    /// Update the noise model from `spectrum` and apply the gains in place.
    /// `click`: the frame holds a click, which says nothing about speech; the
    /// voice probability then never rises.
    pub fn process(&mut self, spectrum: &mut [Complex], click: bool) {
        if spectrum.len() != NUM_BINS {
            return;
        }
        self.update_noise(spectrum, click);
        self.update_gains(spectrum);
        for (x, &g) in spectrum.iter_mut().zip(&self.gains) {
            *x = x.scale(g);
        }
    }

    fn update_noise(&mut self, spectrum: &[Complex], click: bool) {
        let first = self.frames == 0;
        let warmup = self.frames < WARMUP_FRAMES;
        self.frames = self.frames.saturating_add(1);
        let end_block = self.block_frame + 1 >= MIN_BLOCK_FRAMES;
        let exponent = XI_H1 / (1.0 + XI_H1);
        let mut band_snr = 0.0f32;

        for (k, x) in spectrum.iter().enumerate() {
            let p = x.norm_sqr();
            let s = if first {
                p
            } else {
                MIN_SMOOTH * self.smoothed[k] + (1.0 - MIN_SMOOTH) * p
            };
            self.smoothed[k] = s;
            let current = self.block_min[k].min(s);
            self.block_min[k] = current;

            let noise = if warmup {
                // No reference yet: follow the input, downwards faster.
                let n = self.noise[k];
                let a = if first {
                    0.0
                } else if p < n {
                    0.7
                } else {
                    0.9
                };
                a * n + (1.0 - a) * p
            } else {
                let n = self.noise[k];
                let post = p / n;
                let mut h1 = 1.0 / (1.0 + (1.0 + XI_H1) * (-post * exponent).exp());
                let avg = PRESENCE_ALPHA * self.presence[k] + (1.0 - PRESENCE_ALPHA) * h1;
                self.presence[k] = avg;
                if avg > PRESENCE_MAX {
                    h1 = h1.min(PRESENCE_MAX);
                }
                let periodogram = h1 * n + (1.0 - h1) * p;
                let n = NOISE_ALPHA * n + (1.0 - NOISE_ALPHA) * periodogram;
                // The minimum of the last second cannot be speech.
                let mut floor = current;
                for row in 0..MIN_BLOCKS {
                    floor = floor.min(self.past_min[row * NUM_BINS + k]);
                }
                n.max(floor)
            }
            .max(POWER_FLOOR);
            self.noise[k] = noise;

            if end_block {
                self.past_min[self.block_row * NUM_BINS + k] = current;
                self.block_min[k] = s;
            }
            if k >= self.vad_range.0 && k <= self.vad_range.1 {
                band_snr += (p / noise).min(BIN_SNR_MAX);
            }
        }
        if end_block {
            self.block_row = (self.block_row + 1) % MIN_BLOCKS;
            self.block_frame = 0;
        } else {
            self.block_frame += 1;
        }

        let speech = if warmup {
            0.0
        } else {
            let bins = (self.vad_range.1 - self.vad_range.0 + 1) as f32;
            let snr = band_snr / (bins * NOISE_BIAS);
            if !click {
                self.band_snr = VAD_SMOOTH * self.band_snr + (1.0 - VAD_SMOOTH) * snr;
            }
            let voice = |snr: f32, center: f32| {
                let snr_db = 10.0 * snr.max(1e-3).log10();
                1.0 / (1.0 + (-(snr_db - center) / VAD_SLOPE_DB).exp())
            };
            voice(snr, VAD_CENTER_DB).max(voice(self.band_snr, VAD_SMOOTH_CENTER_DB))
        };
        self.speech_probability = if click {
            speech.min(self.speech_probability)
        } else {
            speech
        };
    }

    /// Probability that speech is present given a smoothed a-priori SNR.
    #[inline]
    fn likelihood(zeta: f32) -> f32 {
        if zeta <= ZETA_MIN {
            0.0
        } else if zeta >= ZETA_MAX {
            1.0
        } else {
            (zeta / ZETA_MIN).ln() / (ZETA_MAX / ZETA_MIN).ln()
        }
    }

    /// Cepstral smoothing of the speech power (Breithaupt, Gerkmann & Martin,
    /// ICASSP 2008); leaves `ln` of the a-priori SNR in `log_spectrum[..].re`.
    fn smooth_snr(&mut self, spectrum: &[Complex], first: bool) {
        for ((l, x), &n) in self.log_spectrum.iter_mut().zip(spectrum).zip(&self.noise) {
            let lambda = n * NOISE_BIAS;
            let s = (x.norm_sqr() - lambda).max(ML_MIN * lambda);
            *l = Complex::new(s.max(POWER_FLOOR).ln(), 0.0);
        }
        self.fft.inverse(&self.log_spectrum, &mut self.cepstrum);
        // Pitch between 100 and 400 Hz.
        let (lo, hi) = (SAMPLE_RATE as usize / 400, NUM_BINS - 2);
        let mut peak = lo;
        for q in lo..=hi {
            if self.cepstrum[q] > self.cepstrum[peak] {
                peak = q;
            }
        }
        let voiced = self.cepstrum[peak] > PITCH_PEAK;
        for q in 0..NUM_BINS {
            let target = match q {
                0..=2 => CEPS_ENVELOPE,
                3..=40 => CEPS_DETAIL,
                _ => CEPS_FINE,
            };
            let a = if voiced && q.abs_diff(peak) <= 3 {
                CEPS_PITCH
            } else {
                CEPS_HOLD * self.smooth_alpha[q] + (1.0 - CEPS_HOLD) * target
            };
            let a = a.min(target);
            self.smooth_alpha[q] = a;
            let a = if first { 0.0 } else { a };
            let c = a * self.smooth_cepstrum[q] + (1.0 - a) * self.cepstrum[q];
            self.smooth_cepstrum[q] = c;
            self.cepstrum[q] = c;
            if q > 0 && q < NUM_BINS - 1 {
                self.cepstrum[FFT_SIZE - q] = c;
            }
        }
        self.fft.forward(&self.cepstrum, &mut self.log_spectrum);
        for (l, &n) in self.log_spectrum.iter_mut().zip(&self.noise) {
            l.re += LOG_BIAS - (n * NOISE_BIAS).ln();
        }
    }

    fn update_gains(&mut self, spectrum: &[Complex]) {
        self.smooth_snr(spectrum, self.frames <= 1);
        let mut sum = 0.0f32;
        for (k, x) in spectrum.iter().enumerate() {
            let lambda = self.noise[k] * NOISE_BIAS;
            let gamma = (x.norm_sqr() / lambda).min(1e4);
            let dd =
                DD_ALPHA * self.prev_clean[k] / lambda + (1.0 - DD_ALPHA) * (gamma - 1.0).max(0.0);
            let cs = self.log_spectrum[k].re.min(10.0).exp();
            let xi = (CEPS_MIX * cs + (1.0 - CEPS_MIX) * dd).clamp(XI_MIN, 1e4);
            self.gamma[k] = gamma;
            self.xi[k] = xi;
            let z = ZETA_SMOOTH * self.zeta[k] + (1.0 - ZETA_SMOOTH) * xi;
            self.zeta[k] = z;
            sum += z.min(10.0);
            self.zeta_sum[k + 1] = sum;
        }
        let (lo, hi) = self.vad_range;
        let frame = (self.zeta_sum[hi + 1] - self.zeta_sum[lo]) / (hi + 1 - lo) as f32;
        let p_frame = Self::likelihood(frame);

        for (k, x) in spectrum.iter().enumerate() {
            let mean = |half: usize| {
                let a = k.saturating_sub(half);
                let b = (k + half + 1).min(NUM_BINS);
                (self.zeta_sum[b] - self.zeta_sum[a]) / (b - a) as f32
            };
            let present =
                Self::likelihood(mean(LOCAL_BINS)) * Self::likelihood(mean(WIDE_BINS)) * p_frame;
            let absent = (1.0 - present).min(ABSENCE_MAX);

            let xi = self.xi[k];
            let wiener = xi / (1.0 + xi);
            let v = (self.gamma[k] * wiener).max(1e-10);
            let a = k.saturating_sub(1);
            let b = (k + 1).min(NUM_BINS - 1);
            let around = 0.5 * (self.gamma[a] + self.gamma[b]);
            let evidence = wiener * ((1.0 - NEIGHBOURS) * self.gamma[k] + NEIGHBOURS * around);
            let p = 1.0 / (1.0 + absent / (1.0 - absent) * (1.0 + xi) * (-evidence).exp());
            let ln_h1 = (wiener.ln() + self.half_e1.at_ln(v.ln())).min(0.0);
            let g = (p * ln_h1.max(self.ln_floor) + (1.0 - p) * self.ln_floor).exp();
            self.gains[k] = g;
            self.prev_clean[k] = (2.0 * ln_h1).exp() * x.norm_sqr();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consts::FRAME_SIZE;
    use crate::dsp::stft::Stft;
    use crate::quality::{mix, score, synthetic_voice, NoiseKind};

    /// Run the filter; returns the aligned output and the voice probability
    /// of every frame.
    fn run(strength: Strength, input: &[f32]) -> (Vec<f32>, Vec<f32>) {
        let mut stft = Stft::new();
        let mut filter = OmLsa::new(strength);
        let mut out = Vec::new();
        let mut speech = Vec::new();
        let mut hop = vec![0.0f32; FRAME_SIZE];
        for frame in input.chunks_exact(FRAME_SIZE) {
            stft.analyze(frame);
            filter.process(stft.spectrum_mut(), false);
            stft.synthesize(&mut hop);
            out.extend_from_slice(&hop);
            speech.push(filter.speech_probability());
        }
        out.drain(..Stft::DELAY);
        (out, speech)
    }

    fn noise(kind: NoiseKind, seconds: usize, level: f32) -> Vec<f32> {
        let mut x = kind.generate(SAMPLE_RATE as usize * seconds, 9);
        x.iter_mut().for_each(|v| *v *= level);
        x
    }

    fn level_db(x: &[f32]) -> f32 {
        10.0 * (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32 + 1e-20).log10()
    }

    #[test]
    fn exponential_integral_matches_tables() {
        // Abramowitz & Stegun, table 5.1.
        for (x, e1) in [(0.01, 4.037_929_6), (0.5, 0.559_773_6), (1.0, 0.219_383_9)] {
            assert!((exp_integral(x) - e1).abs() < 1e-6, "E1({x})");
        }
        assert!((exp_integral(2.0) - 0.048_900_5).abs() < 1e-6);
        let t = HalfE1::new();
        for x in [0.003f64, 0.2, 1.7, 9.0] {
            let want = 0.5 * exp_integral(x) as f32;
            assert!((t.at_ln(x.ln() as f32) - want).abs() < 2e-3, "table at {x}");
        }
    }

    #[test]
    fn noise_estimate_is_unbiased_and_recovers_from_a_jump() {
        let quiet = noise(NoiseKind::Hiss, 4, 0.003);
        let loud = noise(NoiseKind::Hiss, 4, 0.03);
        let mut stft = Stft::new();
        let mut filter = OmLsa::new(Strength::Balanced);
        for part in [quiet, loud] {
            let (mut truth, mut estimate) = (0.0f32, 0.0f32);
            for (f, frame) in part.chunks_exact(FRAME_SIZE).enumerate() {
                stft.analyze(frame);
                let p: f32 = stft.spectrum().iter().map(|c| c.norm_sqr()).sum();
                filter.process(stft.spectrum_mut(), false);
                if f >= 200 {
                    truth += p;
                    estimate += filter.noise().iter().sum::<f32>() * NOISE_BIAS;
                }
            }
            let error = 10.0 * (estimate / truth).log10();
            assert!(error.abs() < 1.0, "estimate off by {error} dB");
        }
    }

    #[test]
    fn removes_steady_noise_and_keeps_the_voice() {
        let clean = synthetic_voice(8.0);
        for kind in [NoiseKind::Hiss, NoiseKind::Fan] {
            let noisy = mix(&clean, &kind.generate(clean.len(), 2), 10.0);
            let before = score(&clean, &noisy, &noisy);
            let (out, _) = run(Strength::Balanced, &noisy);
            let after = score(&clean, &noisy, &out);
            let name = kind.name();
            assert!(after.noise_removed_db > 12.0, "{name}: {after:?}");
            assert!(after.voice_change_db > -2.0, "{name}: {after:?}");
            assert!(
                after.fwsegsnr_db > before.fwsegsnr_db + 1.0,
                "{name}: {before:?} -> {after:?}"
            );
            assert!(after.estoi > before.estoi - 0.01, "{name}: {after:?}");
        }
    }

    #[test]
    fn clean_voice_is_barely_touched() {
        let clean = synthetic_voice(8.0);
        let (out, _) = run(Strength::Balanced, &clean);
        let s = score(&clean, &clean, &out);
        assert!(s.estoi > 0.95, "{s:?}");
        assert!(s.voice_change_db.abs() < 0.5, "{s:?}");
    }

    #[test]
    fn stronger_modes_remove_more() {
        let x = noise(NoiseKind::Hiss, 4, 0.01);
        let tail = SAMPLE_RATE as usize * 2;
        let level = |s| level_db(&run(s, &x).0[tail..]);
        let (l, b, m) = (
            level(Strength::Light),
            level(Strength::Balanced),
            level(Strength::Max),
        );
        assert!(l > b + 5.0 && b > m + 5.0, "{l} {b} {m}");
    }

    #[test]
    fn voice_probability_separates_voice_from_noise() {
        let clean = synthetic_voice(10.0);
        let noisy = mix(&clean, &NoiseKind::Fan.generate(clean.len(), 4), 15.0);
        let (_, speech) = run(Strength::Balanced, &noisy);
        let level: Vec<f32> = clean.chunks_exact(FRAME_SIZE).map(level_db).collect();
        let peak = level.iter().fold(-200.0f32, |m, &v| m.max(v));
        let (mut on, mut on_n, mut off, mut off_n) = (0.0, 0, 0.0, 0);
        for f in 160..level.len() {
            if level[f] > peak - 20.0 {
                on += speech[f];
                on_n += 1;
            } else if level[f - 20..=f].iter().all(|&l| l < peak - 60.0) {
                off += speech[f];
                off_n += 1;
            }
        }
        let (on, off) = (on / on_n as f32, off / off_n as f32);
        assert!(on > 0.9, "voice frames: {on}");
        assert!(off < 0.1, "noise frames: {off}");
    }

    #[test]
    fn silence_and_extremes_stay_finite() {
        let mut filter = OmLsa::new(Strength::Max);
        let mut spec = vec![Complex::ZERO; NUM_BINS];
        for _ in 0..300 {
            filter.process(&mut spec, false);
        }
        assert!(spec.iter().all(|c| c.re == 0.0 && c.im == 0.0));
        for f in 0..300 {
            let a = if f % 50 < 25 { 1e4 } else { 1e-12 };
            spec.fill(Complex::new(a, -a));
            filter.process(&mut spec, false);
            assert!(spec.iter().all(|c| c.re.is_finite() && c.re.abs() <= a));
            assert!(filter.speech_probability().is_finite());
        }
    }
}
