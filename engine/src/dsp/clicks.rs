//! Click reducer: turns down keyboard and mouse clicks, without adding delay.
//!
//! A click is a burst that starts within a millisecond, is mostly high
//! frequency, stands well above everything in the last 30 ms, and dies away
//! at once. Detection works on the newest 10 ms in 0.5 ms steps, before the
//! frame is turned into a spectrum. The spectrum of a click frame is then
//! limited, bin by bin, to the level of the sound just before the click:
//! background noise in a pause, the voice while someone speaks. Frames stay
//! limited while the burst decays; a sound that does not decay (a word
//! starting sharply) is released after the first frame.
//!
//! Stop consonants (p, t, k) look like clicks for their first milliseconds,
//! so the reduction is bounded and, during speech, only removes what sticks
//! out above the voice.

use super::biquad::HighPass;
use super::complex::Complex;
use crate::consts::{FRAME_SIZE, NUM_BINS, SAMPLE_RATE};

/// Detection band: above this frequency in Hz.
const BAND_HZ: f32 = 2000.0;
/// Samples per detection step (0.5 ms).
const STEP: usize = 24;
const STEPS: usize = FRAME_SIZE / STEP;
/// Frames of history a click has to stand out from.
const HISTORY: usize = 3;
/// Required rise over the loudest step of the history.
const NOVELTY: f32 = 6.0; // 8 dB
/// Required rise over the step 1 ms earlier.
const ATTACK: f32 = 10.0; // 10 dB
/// Required share of the detection band in the frame's energy.
const BRIGHTNESS: f32 = 0.1;
/// Steps quieter than this mean square are never clicks (-80 dBFS).
const SILENCE: f32 = 1e-8;
/// A click frame must have at most this share of the previous frame's power.
const DECAY: f32 = 0.6;
/// Longest click in frames.
const MAX_FRAMES: u32 = 6;
/// Smoothing of the spectrum level kept from before the click.
const LEVEL_ALPHA: f32 = 0.7;
/// Allowed power above that level.
const HEADROOM: f32 = 2.0;

/// Click reducer state.
pub struct ClickReducer {
    highpass: HighPass,
    band: Vec<f32>,
    /// Loudest step of each of the last `HISTORY` frames.
    peaks: [f32; HISTORY],
    /// Last two steps of the previous frame.
    tail: [f32; 2],
    /// Detection-band power of the current and previous frame.
    power: f32,
    prev_power: f32,
    /// Full-band power of the current and previous frame: the thud of a key
    /// outlasts its click.
    total: f32,
    prev_total: f32,
    onset: bool,
    /// The click began in the second half of the frame.
    late: bool,
    was_late: bool,
    age: u32,
    level: Vec<f32>,
    primed: bool,
    floor: f32,
}

impl ClickReducer {
    /// `floor_db` is the strongest reduction per bin (negative dB).
    pub fn new(floor_db: f32) -> Self {
        let mut c = Self {
            highpass: HighPass::new(BAND_HZ, SAMPLE_RATE as f32),
            band: vec![0.0; FRAME_SIZE],
            peaks: [0.0; HISTORY],
            tail: [0.0; 2],
            power: 0.0,
            prev_power: 0.0,
            total: 0.0,
            prev_total: 0.0,
            onset: false,
            late: false,
            was_late: false,
            age: 0,
            level: vec![0.0; NUM_BINS],
            primed: false,
            floor: 1.0,
        };
        c.set_floor_db(floor_db);
        c
    }

    /// Change the strongest reduction. Never allocates.
    pub fn set_floor_db(&mut self, floor_db: f32) {
        self.floor = 10f32.powf(floor_db.min(0.0) / 10.0);
    }

    pub fn reset(&mut self) {
        self.highpass.reset();
        self.peaks = [0.0; HISTORY];
        self.tail = [0.0; 2];
        self.power = 0.0;
        self.prev_power = 0.0;
        self.total = 0.0;
        self.prev_total = 0.0;
        self.onset = false;
        self.late = false;
        self.was_late = false;
        self.age = 0;
        self.level.fill(0.0);
        self.primed = false;
    }

    /// Look for a click in the newest `FRAME_SIZE` samples. Call before
    /// [`ClickReducer::process`] with the spectrum that ends with them.
    pub fn analyze(&mut self, frame: &[f32]) {
        if frame.len() != FRAME_SIZE {
            return;
        }
        self.band.copy_from_slice(frame);
        self.highpass.process(&mut self.band);
        let mut steps = [0.0f32; STEPS + 2];
        steps[..2].copy_from_slice(&self.tail);
        for (s, block) in steps[2..].iter_mut().zip(self.band.chunks_exact(STEP)) {
            *s = block.iter().map(|v| v * v).sum::<f32>() / STEP as f32;
        }
        let past = self.peaks.iter().fold(SILENCE, |m, &v| m.max(v));
        let mut onset = None;
        for i in 2..steps.len() {
            let before = steps[i - 2].max(SILENCE);
            if steps[i] > NOVELTY * past && steps[i] > ATTACK * before {
                onset = Some(i - 2);
                break;
            }
        }
        let total = frame.iter().map(|v| v * v).sum::<f32>() / FRAME_SIZE as f32;
        self.prev_power = self.power;
        self.prev_total = self.total;
        self.total = total;
        self.power = steps[2..].iter().sum::<f32>() / STEPS as f32;
        self.onset = onset.is_some() && self.power > BRIGHTNESS * total;
        self.was_late = self.late;
        self.late = onset.is_some_and(|i| i * STEP >= FRAME_SIZE / 2);
        self.peaks.rotate_left(1);
        self.peaks[HISTORY - 1] = steps[2..].iter().fold(0.0, |m, &v| m.max(v));
        self.tail = [steps[STEPS], steps[STEPS + 1]];
    }

    /// Limit `spectrum` if the frame belongs to a click. Returns whether it
    /// does.
    pub fn process(&mut self, spectrum: &mut [Complex]) -> bool {
        if spectrum.len() != NUM_BINS {
            return false;
        }
        // A click that began late in its frame peaks in the next one.
        let decays = self.power < DECAY * self.prev_power
            || self.total < DECAY * self.prev_total
            || (self.age == 1 && self.was_late);
        let click =
            self.primed && (self.onset || (self.age > 0 && self.age < MAX_FRAMES && decays));
        if click {
            self.age = if self.onset { 1 } else { self.age + 1 };
            for (k, x) in spectrum.iter_mut().enumerate() {
                let a = self.level[k.saturating_sub(1)];
                let b = self.level[(k + 1).min(NUM_BINS - 1)];
                let limit = HEADROOM * self.level[k].max(0.5 * (a + b));
                let p = x.norm_sqr();
                if p > limit {
                    *x = x.scale((limit / p).max(self.floor).sqrt());
                }
            }
        } else {
            self.age = 0;
            let a = if self.primed { LEVEL_ALPHA } else { 0.0 };
            for (l, x) in self.level.iter_mut().zip(spectrum.iter()) {
                *l = a * *l + (1.0 - a) * x.norm_sqr();
            }
            self.primed = true;
        }
        click
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::stft::Stft;
    use crate::quality::{mix, synthetic_voice, NoiseKind};

    /// Run the reducer; returns the aligned output and the click decision of
    /// every frame.
    fn run(input: &[f32]) -> (Vec<f32>, Vec<bool>) {
        let mut stft = Stft::new();
        let mut clicks = ClickReducer::new(-20.0);
        let mut out = Vec::new();
        let mut found = Vec::new();
        let mut hop = vec![0.0f32; FRAME_SIZE];
        for frame in input.chunks_exact(FRAME_SIZE) {
            clicks.analyze(frame);
            stft.analyze(frame);
            found.push(clicks.process(stft.spectrum_mut()));
            stft.synthesize(&mut hop);
            out.extend_from_slice(&hop);
        }
        out.drain(..Stft::DELAY);
        (out, found)
    }

    fn energy(x: &[f32]) -> f32 {
        x.iter().map(|v| v * v).sum()
    }

    fn hiss(n: usize, level: f32) -> Vec<f32> {
        let mut x = NoiseKind::Hiss.generate(n, 4);
        x.iter_mut().for_each(|v| *v *= level);
        x
    }

    #[test]
    fn typing_is_turned_down() {
        let n = SAMPLE_RATE as usize * 10;
        let mut x = NoiseKind::Keyboard.generate(n, 3);
        for (v, h) in x.iter_mut().zip(hiss(n, 0.001)) {
            *v = *v * 0.05 + h;
        }
        let (out, _) = run(&x);
        let reduction = 10.0 * (energy(&x) / energy(&out)).log10();
        assert!(reduction > 12.0, "typing reduced by {reduction} dB");
    }

    #[test]
    fn steady_sound_is_unchanged() {
        let x = hiss(SAMPLE_RATE as usize * 5, 0.05);
        let (out, found) = run(&x);
        assert!(found.iter().all(|f| !f));
        for (a, b) in x.iter().zip(&out) {
            assert!((a - b).abs() < 1e-5);
        }
    }

    #[test]
    fn voice_passes() {
        let clean = synthetic_voice(10.0);
        let x = mix(&clean, &NoiseKind::Hiss.generate(clean.len(), 6), 30.0);
        let (out, _) = run(&x);
        let lost = x[..out.len()]
            .iter()
            .zip(&out)
            .map(|(a, b)| (a - b) * (a - b))
            .sum::<f32>()
            / energy(&x);
        assert!(lost < 0.01, "{:.2}% of the voice removed", lost * 100.0);
    }

    #[test]
    fn a_sound_that_stays_is_released_at_once() {
        let n = SAMPLE_RATE as usize;
        let mut x = hiss(n, 0.001);
        let start = n / 2;
        for (i, v) in x[start..].iter_mut().enumerate() {
            *v += 0.2 * (2.0 * core::f32::consts::PI * 3000.0 * i as f32 / 48_000.0).sin();
        }
        let (_, found) = run(&x);
        assert!(found.iter().filter(|f| **f).count() <= 2);
        assert!(!found[start / FRAME_SIZE + 2..].iter().any(|f| *f));
    }
}
