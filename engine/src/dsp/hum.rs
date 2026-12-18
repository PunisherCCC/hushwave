//! Mains-hum remover: learns the hum's waveform and subtracts it.
//!
//! Hum from the power line repeats exactly with the mains frequency (50 Hz,
//! or 60 Hz in some countries), overtones included. The remover folds the
//! input onto one mains cycle, which separates the hum from everything that
//! does not repeat with it, and keeps the overtones that stay the same from
//! block to block. Their sum is subtracted from the signal. Unlike a notch
//! filter this leaves the voice alone, also where a voice harmonic crosses
//! an overtone of the hum, and it adds no delay.
//!
//! * Learning happens in pauses. While someone speaks, only the phase is
//!   followed, using the overtones the voice does not cover.
//! * The true mains frequency wanders by some hundredths of a hertz; a phase
//!   loop over all known overtones follows it.
//! * Without hum nothing is found and the signal passes unchanged.

use super::complex::Complex;
use super::fft::RealFft;
use crate::consts::{FRAME_SIZE, SAMPLE_RATE};

/// Points of the folded mains cycle.
const CYCLE: usize = 960;
/// Highest overtone handled (3 kHz at 50 Hz).
const OVERTONES: usize = 60;
/// Frames per measurement: 100 ms, a whole number of 50 Hz and 60 Hz cycles.
const BLOCK_FRAMES: u32 = 10;
/// Mains frequencies tried, in Hz.
const MAINS_HZ: [f64; 2] = [50.0, 60.0];
/// For each, the first overtone it shares with the other one (300 Hz).
const SHARED_OVERTONE: [usize; 2] = [6, 5];
/// Largest deviation from the nominal frequency in Hz.
const MAX_DEVIATION: f64 = 0.5;
/// Voice probability above which a block is not a pause.
const PAUSE_SPEECH: f32 = 0.5;
/// Weight of a new measurement.
const LEARN: f32 = 0.2;
/// Largest squared distance between a measurement and the known overtone,
/// relative to the overtone's power, for the two to agree.
const AGREEMENT: f32 = 0.25;
/// Steadiness (0..1) an overtone needs to be removed, and to be kept.
const STEADY_ON: f32 = 0.8;
const STEADY_OFF: f32 = 0.6;
/// Pause blocks needed before anything is removed.
const MIN_BLOCKS: u32 = 6;
/// Pause blocks without any hum before the other mains frequency is tried.
const GIVE_UP_BLOCKS: u32 = 25;
/// Blocks in a row an overtone may disagree during speech before it is
/// dropped: a voice can cover one for seconds.
const MAX_MISSES: u32 = 80;
/// The same for all overtones at once: then the hum itself has changed.
const MAX_ALL_MISSES: u32 = 15;
/// Share of the measured frequency error corrected per block.
const LOOP_GAIN: f64 = 0.3;
/// The same during speech, and the share of the phase error corrected.
const SPEECH_LOOP_GAIN: f64 = 0.02;
const SPEECH_PHASE_GAIN: f64 = 0.3;
/// Overtones weaker than this power are ignored (about -110 dBFS).
const MIN_POWER: f32 = 1e-11;

/// Hum remover state.
pub struct HumRemover {
    fft: RealFft,
    nominal: usize,
    frequency: f64,
    /// Position in the mains cycle, 0..1.
    phase: f64,
    folded: Vec<f32>,
    frames: u32,
    paused: bool,
    blocks: u32,
    spectrum: Vec<Complex>,
    previous: Vec<Complex>,
    have_previous: bool,
    estimate: Vec<Complex>,
    power: Vec<f32>,
    active: Vec<bool>,
    misses: Vec<u32>,
    all_misses: u32,
    /// One cycle of the hum to subtract, and the one used before.
    waveform: Vec<f32>,
    old_waveform: Vec<f32>,
    fading: bool,
    removing: bool,
}

impl HumRemover {
    pub fn new() -> Self {
        // CYCLE is a compile-time constant that factors into 2, 3, 5.
        let fft = match RealFft::new(CYCLE) {
            Ok(f) => f,
            Err(e) => unreachable!("{e}"),
        };
        Self {
            fft,
            nominal: 0,
            frequency: MAINS_HZ[0],
            phase: 0.0,
            folded: vec![0.0; CYCLE],
            frames: 0,
            paused: true,
            blocks: 0,
            spectrum: vec![Complex::ZERO; CYCLE / 2 + 1],
            previous: vec![Complex::ZERO; OVERTONES + 1],
            have_previous: false,
            estimate: vec![Complex::ZERO; OVERTONES + 1],
            power: vec![0.0; OVERTONES + 1],
            active: vec![false; OVERTONES + 1],
            misses: vec![0; OVERTONES + 1],
            all_misses: 0,
            waveform: vec![0.0; CYCLE],
            old_waveform: vec![0.0; CYCLE],
            fading: false,
            removing: false,
        }
    }

    pub fn reset(&mut self) {
        self.phase = 0.0;
        self.waveform.fill(0.0);
        self.old_waveform.fill(0.0);
        self.fading = false;
        self.start_search(0);
    }

    fn start_search(&mut self, nominal: usize) {
        self.nominal = nominal;
        self.frequency = MAINS_HZ[nominal];
        self.folded.fill(0.0);
        self.frames = 0;
        self.paused = true;
        self.blocks = 0;
        self.have_previous = false;
        self.estimate.fill(Complex::ZERO);
        self.power.fill(0.0);
        self.active.fill(false);
        self.misses.fill(0);
        self.all_misses = 0;
        self.removing = false;
    }

    /// Mains frequency in Hz if hum is being removed.
    pub fn hum_frequency(&self) -> Option<f64> {
        self.removing.then_some(self.frequency)
    }

    /// Remove hum from `frame` in place. `speech` is the voice probability
    /// of the previous frame.
    pub fn process(&mut self, frame: &mut [f32], speech: f32) {
        if frame.len() != FRAME_SIZE {
            return;
        }
        self.paused &= speech < PAUSE_SPEECH;
        let step = self.frequency / SAMPLE_RATE as f64;
        let subtract = self.removing || self.fading;
        let fade_step = 1.0 / FRAME_SIZE as f32;
        for (i, x) in frame.iter_mut().enumerate() {
            let at = self.phase * CYCLE as f64;
            let input = *x;
            if subtract {
                let a = (at as usize).min(CYCLE - 1);
                let b = if a + 1 == CYCLE { 0 } else { a + 1 };
                let f = (at - a as f64) as f32;
                let read = |w: &[f32]| w[a] + (w[b] - w[a]) * f;
                let mut hum = read(&self.waveform);
                if self.fading {
                    let old = read(&self.old_waveform);
                    hum = old + (hum - old) * (i + 1) as f32 * fade_step;
                }
                *x -= hum;
            }
            let nearest = (at + 0.5) as usize;
            self.folded[if nearest >= CYCLE { 0 } else { nearest }] += input;
            self.phase += step;
            if self.phase >= 1.0 {
                self.phase -= 1.0;
            }
        }
        self.fading = false;
        self.frames += 1;
        if self.frames == BLOCK_FRAMES {
            self.end_block();
            self.frames = 0;
            self.paused = true;
            self.folded.fill(0.0);
        }
    }

    fn end_block(&mut self) {
        self.fft.forward(&self.folded, &mut self.spectrum);
        let scale = 2.0 / (BLOCK_FRAMES as usize * FRAME_SIZE) as f32;
        let pause = self.paused;
        if pause {
            self.blocks = self.blocks.saturating_add(1);
        }
        // Least-squares fit of "overtone k is ahead by k times an angle".
        let (mut turn, mut weight) = (0.0f64, 0.0f64);
        let mut any_agrees = false;
        for k in 1..=OVERTONES {
            let m = self.spectrum[k].scale(scale);
            let known = self.estimate[k];
            let agrees = self.active[k]
                && Complex::new(m.re - known.re, m.im - known.im).norm_sqr()
                    < AGREEMENT * known.norm_sqr();
            any_agrees |= agrees;
            self.misses[k] = if agrees {
                0
            } else {
                self.misses[k].saturating_add(1)
            };
            // Pause: rotation since the last block. Speech: angle to what is
            // known, from the overtones the voice does not cover.
            let reference = if pause { self.previous[k] } else { known };
            let usable = if pause {
                self.have_previous && (self.active[k] || k <= 8)
            } else {
                agrees
            };
            if usable {
                let r = m * reference.conj();
                let w = r.norm_sqr().sqrt() as f64;
                turn += w * k as f64 * r.im.atan2(r.re) as f64;
                weight += w * (k * k) as f64;
            }
            self.previous[k] = m;
            if pause {
                // Plain average of the first blocks, then exponential.
                let a = LEARN.max(1.0 / self.blocks as f32);
                self.estimate[k] = known.scale(1.0 - a) + m.scale(a);
                self.power[k] += a * (m.norm_sqr() - self.power[k]);
                let p = self.estimate[k].norm_sqr();
                let need = if self.active[k] {
                    STEADY_OFF
                } else {
                    STEADY_ON
                };
                self.active[k] =
                    self.blocks >= MIN_BLOCKS && p > MIN_POWER && p > need * self.power[k];
            } else if self.misses[k] > MAX_MISSES || self.all_misses > MAX_ALL_MISSES {
                self.active[k] = false;
            }
        }
        self.have_previous = true;
        self.all_misses = if any_agrees {
            0
        } else {
            self.all_misses.saturating_add(1)
        };

        if weight > 0.0 {
            let angle = turn / weight;
            let mut gain = LOOP_GAIN;
            if !pause {
                gain = SPEECH_LOOP_GAIN;
                for (k, e) in self.estimate.iter_mut().enumerate() {
                    *e *= Complex::from_angle(SPEECH_PHASE_GAIN * angle * k as f64);
                }
            }
            let seconds = BLOCK_FRAMES as f64 * FRAME_SIZE as f64 / SAMPLE_RATE as f64;
            let error = angle / (2.0 * core::f64::consts::PI * seconds);
            let nominal = MAINS_HZ[self.nominal];
            self.frequency = (self.frequency + gain * error)
                .clamp(nominal - MAX_DEVIATION, nominal + MAX_DEVIATION);
        }

        // Overtones that both mains frequencies have (300 Hz, 600 Hz, ...)
        // do not tell which one it is.
        let shared = SHARED_OVERTONE[self.nominal];
        let removing = (1..=OVERTONES).any(|k| self.active[k] && k % shared != 0);
        if !removing {
            self.active.fill(false);
        }
        if removing || self.removing {
            core::mem::swap(&mut self.waveform, &mut self.old_waveform);
            self.spectrum.fill(Complex::ZERO);
            for k in 1..=OVERTONES {
                if self.active[k] {
                    self.spectrum[k] = self.estimate[k].scale(0.5 * CYCLE as f32);
                }
            }
            self.fft.inverse(&self.spectrum, &mut self.waveform);
            self.fading = true;
        }
        self.removing = removing;
        if !removing && self.blocks >= GIVE_UP_BLOCKS {
            let fading = self.fading;
            self.start_search((self.nominal + 1) % MAINS_HZ.len());
            self.fading = fading;
        }
    }
}

impl Default for HumRemover {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quality::NoiseKind;
    use core::f64::consts::PI;

    fn run(x: &mut [f32], speech: impl Fn(usize) -> f32) -> HumRemover {
        let mut hum = HumRemover::new();
        for (f, frame) in x.chunks_exact_mut(FRAME_SIZE).enumerate() {
            hum.process(frame, speech(f));
        }
        hum
    }

    fn level_db(x: &[f32]) -> f32 {
        10.0 * (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32 + 1e-20).log10()
    }

    fn mains(n: usize, hz: f64, level: f32) -> Vec<f32> {
        (0..n)
            .map(|i| {
                let t = i as f64 / SAMPLE_RATE as f64;
                (1..=20)
                    .map(|k| (2.0 * PI * hz * k as f64 * t + k as f64).sin() / k as f64)
                    .sum::<f64>() as f32
                    * level
            })
            .collect()
    }

    #[test]
    fn removes_50_and_60_hz_hum() {
        for hz in [49.93, 50.0, 50.06, 59.95, 60.04] {
            let n = SAMPLE_RATE as usize * 12;
            let x = mains(n, hz, 0.05);
            let mut y = x.clone();
            let hum = run(&mut y, |_| 0.0);
            let tail = SAMPLE_RATE as usize * 8;
            let removed = level_db(&x[tail..]) - level_db(&y[tail..]);
            assert!(removed > 25.0, "{hz} Hz: {removed} dB removed");
            let found = hum.hum_frequency().expect("hum found");
            assert!((found - hz).abs() < 0.01, "{hz} Hz measured as {found}");
        }
    }

    #[test]
    fn keeps_removing_while_someone_speaks() {
        // Hum all the time; from second 4 on, a gliding loud voice.
        let n = SAMPLE_RATE as usize * 12;
        let hum = mains(n, 50.03, 0.02);
        let start = SAMPLE_RATE as usize * 4;
        let mut phase = 0.0f64;
        let voice: Vec<f32> = (0..n)
            .map(|i| {
                if i < start {
                    return 0.0;
                }
                let t = i as f64 / SAMPLE_RATE as f64;
                phase +=
                    2.0 * PI * (140.0 + 30.0 * (2.0 * PI * 0.7 * t).sin()) / SAMPLE_RATE as f64;
                (1..8)
                    .map(|k| (phase * k as f64).sin() / k as f64)
                    .sum::<f64>() as f32
                    * 0.1
            })
            .collect();
        let mut y: Vec<f32> = hum.iter().zip(&voice).map(|(a, b)| a + b).collect();
        run(&mut y, |f| if f * FRAME_SIZE >= start { 1.0 } else { 0.0 });
        let left: Vec<f32> = y.iter().zip(&voice).map(|(a, b)| a - b).collect();
        let removed = level_db(&hum[start..]) - level_db(&left[start..]);
        assert!(removed > 15.0, "{removed} dB removed under the voice");
    }

    #[test]
    fn signals_without_hum_pass_unchanged() {
        for kind in [NoiseKind::Hiss, NoiseKind::Fan, NoiseKind::Traffic] {
            let mut x = kind.generate(SAMPLE_RATE as usize * 10, 8);
            x.iter_mut().for_each(|v| *v *= 0.02);
            let mut y = x.clone();
            run(&mut y, |_| 0.0);
            let change: Vec<f32> = x.iter().zip(&y).map(|(a, b)| a - b).collect();
            let db = level_db(&change) - level_db(&x);
            assert!(db < -35.0, "{}: changed by {db} dB", kind.name());
        }
    }

    #[test]
    fn stops_when_the_hum_stops() {
        let n = SAMPLE_RATE as usize * 12;
        let mut x = mains(n, 50.0, 0.05);
        x[n / 2..].fill(0.0);
        let hum = run(&mut x, |_| 0.0);
        assert!(level_db(&x[n - n / 4..]) < -70.0);
        assert!(hum.hum_frequency().is_none());
    }

    #[test]
    fn stops_when_the_hum_stops_during_speech() {
        let n = SAMPLE_RATE as usize * 12;
        let mut x = mains(n, 50.0, 0.05);
        x[n / 2..].fill(0.0);
        let half = n / 2 / FRAME_SIZE;
        run(&mut x, |f| if f < half { 0.0 } else { 1.0 });
        assert!(level_db(&x[n - n / 4..]) < -100.0);
    }
}
