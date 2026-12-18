//! Late-reverberation suppression ("Echo removal") that measures the room.
//!
//! What a microphone hears after a sound is its echo: the power of earlier
//! frames, decaying at the speed of the room. The echo in bin `k` is
//! predicted from the signal's own past and then reduced:
//!
//! ```text
//! R(t, k) = g * R(t - 1, k) + (1 - g) * |Y(t - D, k)|^2
//! echo    = e * R(t, k)
//! G(t, k) = max(1 - echo / |Y(t, k)|^2, G_min)            (smoothed)
//! ```
//!
//! This is the statistical model of Lebart, Boucher & Denbigh (Acta Acustica
//! 2001) with the extension of Habets, Gannot & Cohen (IEEE SPL 2009) for a
//! speaker close to the microphone, where the echo is weaker than the decay
//! alone would suggest. Both room properties are measured while the user
//! talks, per frequency band:
//!
//! * the **decay** `g`, from how fast the level falls after a sound has
//!   stopped;
//! * the **echo level** `e`: the signal is never quieter than its own echo,
//!   so the lowest ratio of level to `R` seen regularly is the echo level.
//!
//! In a dry room the measured echo level is tiny and the voice passes
//! untouched. Until the room is known the stage starts from "little echo".
//!
//! `D` = 50 ms: the direct sound and the first 50 ms of reflections belong to
//! the voice (the training target of the neural model is the same, see
//! `docs/model.md`).
//!
//! Disabling the stage ramps every gain back to exactly 1, so toggling never
//! clicks; the measurement goes on so re-enabling is seamless.

use super::complex::Complex;
use crate::consts::{FFT_SIZE, FRAME_SECONDS, NUM_BINS, SAMPLE_RATE};

/// Frames between the direct sound and the start of "late" reverberation.
pub const LATE_DELAY_FRAMES: usize = 5;
/// Upper edges in Hz of the bands the room is measured in; the last one
/// reaches to the top of the spectrum.
const BAND_EDGES_HZ: [f32; BANDS - 1] = [500.0, 1000.0, 2000.0, 4000.0];
const BANDS: usize = 5;

/// Frames over which the decay is measured.
const SLOPE_FRAMES: usize = 4;
/// The decay is measured this far below the recent peak (ln power).
const TAIL_START: f32 = 1.8; // 8 dB
/// Nothing is measured this far below the recent peak (ln power).
const TAIL_END: f32 = 9.2; // 40 dB
/// How fast the recent peak is forgotten (ln power per frame: 20 dB/s).
const PEAK_FALL: f32 = 0.046;
/// Which of the measured decays is the room's: one of the fastest, because
/// while the user still makes a sound the level falls more slowly.
const DECAY_QUANTILE: f32 = 0.15;
/// Share of frames allowed below the echo level (fluctuation).
const LEVEL_QUANTILE: f32 = 0.1;
/// First and final step of the running quantiles (ln power).
const STEP_FIRST: f32 = 0.5;
const STEP_LAST: f32 = 0.05;
/// Reverberation times (60 dB) the decay is limited to, in seconds.
const T60_MIN: f32 = 0.1;
const T60_MAX: f32 = 1.5;
const T60_START: f32 = 0.3;
/// Limits and start value of the echo level (ln of a power ratio).
const LEVEL_MIN: f32 = -9.2; // -40 dB
const LEVEL_MAX: f32 = -0.7; // -3 dB
const LEVEL_START: f32 = -5.8; // -25 dB
/// Factor on the echo prediction, which makes up for its fluctuation.
const STRENGTH: f32 = 3.0;
/// Echo levels (ln) that are left alone / fully treated, with a smooth
/// transition: a weak echo is not worth any change to the voice.
const TREAT_FROM: f32 = -5.5; // -24 dB
const TREAT_FULL: f32 = -3.5; // -15 dB
/// Gain smoothing when the gain falls; it rises at once, so onsets pass.
const GAIN_FALL: f32 = 0.6;
/// Gains closer to 1 than this snap to exactly 1.
const SNAP: f32 = 1e-4;
const POWER_FLOOR: f32 = 1e-20;

/// Noise suppression below this power ratio (-20 dB) is ignored by the
/// measurement: it erases the tail of an echo, and a strong mode would make
/// every room look dry.
const MEASURE_FLOOR: f32 = 0.01;

/// Running quantile of a stream of values; converges fast at first, then
/// follows slow changes.
#[derive(Clone, Copy)]
struct Quantile {
    value: f32,
    count: u32,
}

impl Quantile {
    fn new(start: f32) -> Self {
        Self {
            value: start,
            count: 0,
        }
    }

    /// `scale`: typical spread of the values.
    fn update(&mut self, x: f32, share: f32, scale: f32) {
        self.count = self.count.saturating_add(1);
        let step = scale * (STEP_FIRST / (self.count as f32 * 0.05 + 1.0)).max(STEP_LAST);
        self.value += step * if x < self.value { share - 1.0 } else { share };
    }
}

/// What is known about the room in one frequency band.
struct Band {
    bins: core::ops::Range<usize>,
    /// ln power of the last frames, newest last.
    recent: [f32; SLOPE_FRAMES + 1],
    peak: f32,
    /// ln power lost per frame (negative).
    slope: Quantile,
    level: Quantile,
}

fn slope_of(t60: f32) -> f32 {
    -6.0 * core::f32::consts::LN_10 * FRAME_SECONDS as f32 / t60
}

impl Band {
    fn new(bins: core::ops::Range<usize>) -> Self {
        let mut b = Self {
            bins,
            recent: [0.0; SLOPE_FRAMES + 1],
            peak: 0.0,
            slope: Quantile::new(0.0),
            level: Quantile::new(0.0),
        };
        b.reset();
        b
    }

    fn reset(&mut self) {
        self.recent = [POWER_FLOOR.ln(); SLOPE_FRAMES + 1];
        self.peak = POWER_FLOOR.ln();
        self.slope = Quantile::new(slope_of(T60_START));
        self.level = Quantile::new(LEVEL_START);
    }

    /// Learn from this frame's band power and predicted (unscaled) echo.
    fn learn(&mut self, power: f32, trace: f32) {
        let now = power.max(POWER_FLOOR).ln();
        self.recent.rotate_left(1);
        self.recent[SLOPE_FRAMES] = now;
        self.peak = (self.peak - PEAK_FALL).max(now);
        let below = self.peak - now;
        let trace = trace.max(POWER_FLOOR).ln();
        if trace > self.peak - TAIL_END {
            self.level.update(now - trace, LEVEL_QUANTILE, 1.0);
            self.level.value = self.level.value.clamp(LEVEL_MIN, LEVEL_MAX);
        }
        if below > TAIL_START && below < TAIL_END {
            let fall = (now - self.recent[0]) / SLOPE_FRAMES as f32;
            self.slope.update(fall, DECAY_QUANTILE, 0.2);
            self.slope.value = self.slope.value.clamp(slope_of(T60_MIN), slope_of(T60_MAX));
        }
    }
}

/// Late-reverberation suppressor state.
pub struct Dereverb {
    /// Power of the last `LATE_DELAY_FRAMES` frames (ring).
    history: Vec<f32>,
    head: usize,
    /// Decaying sum `R` of the past power.
    trace: Vec<f32>,
    gains: Vec<f32>,
    bands: Vec<Band>,
    floor: f32,
}

impl Dereverb {
    /// `floor_db` is the strongest attenuation per bin (negative dB).
    pub fn new(floor_db: f32) -> Self {
        let bin_hz = SAMPLE_RATE as f32 / FFT_SIZE as f32;
        let mut start = 0;
        let mut bands = Vec::with_capacity(BANDS);
        for edge in BAND_EDGES_HZ {
            let end = (edge / bin_hz).round() as usize;
            bands.push(Band::new(start..end));
            start = end;
        }
        bands.push(Band::new(start..NUM_BINS));
        let mut d = Self {
            history: vec![0.0; LATE_DELAY_FRAMES * NUM_BINS],
            head: 0,
            trace: vec![0.0; NUM_BINS],
            gains: vec![1.0; NUM_BINS],
            bands,
            floor: 0.0,
        };
        d.set_floor_db(floor_db);
        d
    }

    /// Change the strongest attenuation. Never allocates.
    pub fn set_floor_db(&mut self, floor_db: f32) {
        self.floor = 10f32.powf(floor_db.min(0.0) / 20.0);
    }

    pub fn reset(&mut self) {
        self.history.fill(0.0);
        self.head = 0;
        self.trace.fill(0.0);
        self.gains.fill(1.0);
        self.bands.iter_mut().for_each(Band::reset);
    }

    /// Measured reverberation time in seconds and echo level in dB, per band
    /// (low to high).
    pub fn room(&self) -> impl Iterator<Item = (f32, f32)> + '_ {
        self.bands.iter().map(|b| {
            (
                slope_of(1.0) / b.slope.value,
                b.level.value * 10.0 / core::f32::consts::LN_10,
            )
        })
    }

    /// Gains applied to the last frame.
    pub fn gains(&self) -> &[f32] {
        &self.gains
    }

    /// Update the reverberation model from `spectrum` and, if `enabled`,
    /// suppress the predicted late reverberation in place. `input`: power of
    /// every bin before noise suppression.
    pub fn process(&mut self, spectrum: &mut [Complex], input: &[f32], enabled: bool) {
        if spectrum.len() != NUM_BINS || input.len() != NUM_BINS {
            return;
        }
        // The slot at `head` holds the frame from LATE_DELAY_FRAMES ago; it is
        // read before being overwritten with the current frame.
        let slot = self.head * NUM_BINS;
        let mut all_unity = true;
        for band in &mut self.bands {
            let keep = band.slope.value.exp();
            let level = band.level.value;
            let treat = ((level - TREAT_FROM) / (TREAT_FULL - TREAT_FROM)).clamp(0.0, 1.0);
            let echo = treat * STRENGTH * level.exp();
            let (mut power, mut trace) = (0.0f32, 0.0f32);
            for k in band.bins.clone() {
                let p = spectrum[k].norm_sqr().max(MEASURE_FLOOR * input[k]);
                let r = keep * self.trace[k] + (1.0 - keep) * self.history[slot + k];
                self.trace[k] = r;
                self.history[slot + k] = p;
                power += p;
                trace += r;

                let target = if enabled {
                    (1.0 - echo * r / p.max(POWER_FLOOR)).max(self.floor)
                } else {
                    1.0
                };
                let g = self.gains[k];
                let mut g = if target > g {
                    target
                } else {
                    GAIN_FALL * g + (1.0 - GAIN_FALL) * target
                };
                if target == 1.0 && 1.0 - g < SNAP {
                    g = 1.0;
                }
                self.gains[k] = g;
                all_unity &= g == 1.0;
            }
            band.learn(power, trace);
        }
        self.head = (self.head + 1) % LATE_DELAY_FRAMES;
        if !all_unity {
            for (x, &g) in spectrum.iter_mut().zip(&self.gains) {
                *x = x.scale(g);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consts::FRAME_SIZE;
    use crate::dsp::stft::Stft;
    use crate::quality::{score, synthetic_voice, Room, Scores};

    fn run(d: &mut Dereverb, input: &[f32], enabled: bool) -> Vec<f32> {
        let mut stft = Stft::new();
        let mut out = Vec::new();
        let mut hop = vec![0.0f32; FRAME_SIZE];
        for frame in input.chunks_exact(FRAME_SIZE) {
            stft.analyze(frame);
            let input: Vec<f32> = stft.spectrum().iter().map(|c| c.norm_sqr()).collect();
            d.process(stft.spectrum_mut(), &input, enabled);
            stft.synthesize(&mut hop);
            out.extend_from_slice(&hop);
        }
        out.drain(..Stft::DELAY);
        out
    }

    /// Scores of the second half of a long recording (the room is known by
    /// then) before and after.
    fn in_room(room: Room) -> (Scores, Scores, Dereverb) {
        let voice = synthetic_voice(24.0);
        let (heard, target) = room.apply(&voice);
        let mut d = Dereverb::new(-10.0);
        let out = run(&mut d, &heard, true);
        let half = voice.len() / 2;
        let end = out.len();
        let of = |y: &[f32]| score(&target[half..end], &heard[half..end], &y[half..end]);
        (of(&heard), of(&out), d)
    }

    #[test]
    fn echo_is_reduced_in_every_room() {
        for room in Room::ALL {
            let (before, after, _) = in_room(room);
            let name = room.name();
            assert!(after.echo_removed_db > 2.5, "{name}: {after:?}");
            assert!(after.estoi > before.estoi - 0.005, "{name}: {after:?}");
            assert!(after.voice_change_db > -2.0, "{name}: {after:?}");
        }
        let (before, after, _) = in_room(Room::Bare);
        assert!(after.estoi > before.estoi + 0.02, "{before:?} {after:?}");
        assert!(after.fwsegsnr_db > before.fwsegsnr_db + 0.5, "{after:?}");
    }

    #[test]
    fn dry_voice_is_left_alone() {
        let voice = synthetic_voice(12.0);
        let mut d = Dereverb::new(-15.0);
        let out = run(&mut d, &voice, true);
        let s = score(&voice, &voice, &out);
        assert!(s.estoi > 0.98, "{s:?}");
        assert!(s.voice_change_db.abs() < 0.3, "{s:?}");
    }

    #[test]
    fn livelier_rooms_measure_as_more_echo() {
        let echo = |room| {
            let (_, _, d) = in_room(room);
            d.room().map(|(_, level)| level).sum::<f32>() / BANDS as f32
        };
        let (bedroom, office, bare) = (echo(Room::Bedroom), echo(Room::Office), echo(Room::Bare));
        assert!(
            bedroom + 1.0 < office && office + 1.0 < bare,
            "{bedroom} {office} {bare}"
        );
    }

    #[test]
    fn moving_to_another_room_is_followed() {
        let voice = synthetic_voice(20.0);
        let mut d = Dereverb::new(-10.0);
        let level = |d: &Dereverb| d.room().map(|(_, l)| l).sum::<f32>() / BANDS as f32;
        run(&mut d, &voice, true);
        let dry = level(&d);
        run(&mut d, &Room::Bare.apply(&voice).0, true);
        let bare = level(&d);
        run(&mut d, &voice, true);
        let back = level(&d);
        assert!(bare > dry + 6.0 && back < bare - 4.0, "{dry} {bare} {back}");
    }

    #[test]
    fn disabled_converges_to_identity() {
        let mut d = Dereverb::new(-12.0);
        run(&mut d, &Room::Bare.apply(&synthetic_voice(8.0)).0, true);
        // After disabling, the gains return to exactly 1.
        let frame = vec![Complex::new(1.0, -1.0); NUM_BINS];
        let mut s = frame.clone();
        d.process(&mut s, &[2.0; NUM_BINS], false);
        assert_eq!(s, frame);
        assert!(d.gains().iter().all(|&g| g == 1.0));
    }

    #[test]
    fn silence_and_extremes_stay_finite() {
        let mut d = Dereverb::new(-12.0);
        for f in 0..400 {
            let a = match f / 50 % 4 {
                0 => 0.0,
                1 => 1e6,
                2 => 1e-15,
                _ => 1.0,
            };
            let mut s = vec![Complex::new(a, -a); NUM_BINS];
            let input = vec![2.0 * a * a; NUM_BINS];
            d.process(&mut s, &input, true);
            assert!(s.iter().all(|c| c.re.is_finite() && c.re.abs() <= a));
            assert!(d
                .room()
                .all(|(t60, level)| t60.is_finite() && level.is_finite()));
        }
    }
}
