//! Background voice removal ("Background voices"): keeps the person at the
//! microphone and turns down other people talking in the room.
//!
//! No model, so nothing here knows *who* speaks. What it can tell is how
//! close a voice is: the user's voice reaches the microphone much louder than
//! any voice further away, and stays louder by about the same amount.
//!
//! * Every quarter second of speech leaves one loudness value (its peak) in a
//!   histogram. The loudest values that keep occurring are the user's level.
//!   Between that cluster and quieter voices the histogram has a gap; the
//!   **threshold** sits in the gap. Without other voices there is nothing to
//!   separate and the threshold stays low, out of the user's way.
//! * Loudness is judged in a voice band and, for s/f/t sounds, in a high band
//!   with its own user level.
//! * Above the threshold the voice passes at once and stays open between
//!   syllables; otherwise the signal is reduced and the noise gate and the
//!   automatic volume treat it as noise.
//! * Until the user has spoken for a second or two everything passes. The
//!   level is forgotten slowly while others talk: listening to someone for a
//!   few minutes does not make them "the user", but a user who moved away from
//!   the microphone is found again. Switching off and on starts afresh.
//!
//! Limits: voices less than about 10 dB quieter than the user's overlap with
//! the user's own quiet words and pass in part, and while the user talks,
//! other voices stay audible underneath. Reducing them there (spectral
//! subtraction of their average) and telling voices apart by their sound were
//! tried and cost the user's voice more than they gained.

use super::complex::Complex;
use crate::consts::{FFT_SIZE, NUM_BINS, SAMPLE_RATE};

/// Voice band and high band in Hz.
const VOICE_HZ: (f32, f32) = (200.0, 4000.0);
const HIGH_HZ: (f32, f32) = (4000.0, 9000.0);
/// Frames of one histogram value.
const BLOCK_FRAMES: u32 = 25;
/// Histogram: 1 dB per bin, from `LOWEST_DB` up.
const LOWEST_DB: f32 = -100.0;
const LEVELS: usize = 140;
/// Voice probability that counts as speech.
const SPEECH: f32 = 0.5;
/// Amount of speech (in blocks) at the top of the histogram that makes the
/// user's level; a short shout does not.
const USER_BLOCKS: f32 = 5.0;
/// Share of everything heard that is needed at most for the same.
const USER_SHARE: f32 = 0.15;
/// What a new block of the user's speech leaves of the user's older ones
/// (a memory of about 12 s of speech) and of other people's.
const USER_KEEPS_USER: f32 = 0.98;
const USER_KEEPS_OTHERS: f32 = 0.999;
/// What a block of somebody else's speech leaves of everything. After about
/// five minutes of it without the user, the level is learned anew: the user
/// may have moved away from the microphone or turned it down.
const OTHERS_KEEP: f32 = 0.998;
/// Range of the threshold below the user's level, in dB.
const GAP_MIN_DB: usize = 10;
const GAP_MAX_DB: usize = 20;
/// Other voices are looked for down to this far below the user's level (dB).
const OTHERS_DB: usize = 35;
/// Amount of other speech, in blocks and relative to the user's, that counts.
const OTHERS_MIN: f32 = 4.0;
const OTHERS_SHARE: f32 = 0.05;
/// Variance added to both groups (dB^2), so that a few equal values do not
/// look like a perfectly tight group.
const WIDTH_MIN: f32 = 10.0;
/// The two groups must be this far apart on average, in dB; one person's
/// louder and quieter words are closer together.
const APART_DB: f32 = 11.0;
/// Place of the threshold in an empty stretch: 0 = at the user's side, 1 = at
/// the others'.
const PLACE: f32 = 0.6;
/// Frames the voice stays open after its last loud frame.
const HOLD_FRAMES: u32 = 20;
/// Smoothing of the gain when it falls.
const FALL: f32 = 0.8;
/// High band this close to the voice band or louder (dB): an s-like sound.
const HISS_DB: f32 = 3.0;
const POWER_FLOOR: f32 = 1e-10;

/// Finds the user's level among the loudness peaks of everything heard.
struct Loudness {
    histogram: Vec<f32>,
    /// Loudest value and number of frames in the current block.
    peak: f32,
    frames: u32,
    /// The user's level and the threshold below it, in dB.
    level: Option<f32>,
    threshold: f32,
}

impl Loudness {
    fn new() -> Self {
        Self {
            histogram: vec![0.0; LEVELS],
            peak: LOWEST_DB,
            frames: 0,
            level: None,
            threshold: f32::MAX,
        }
    }

    fn reset(&mut self) {
        self.histogram.fill(0.0);
        self.peak = LOWEST_DB;
        self.frames = 0;
        self.level = None;
        self.threshold = f32::MAX;
    }

    fn add(&mut self, db: f32) {
        self.peak = self.peak.max(db);
        self.frames += 1;
    }

    /// Learn from the block if at least `frames` of it were added.
    fn end_block(&mut self, frames: u32) {
        if self.frames >= frames {
            self.learn(self.peak);
        }
        self.peak = LOWEST_DB;
        self.frames = 0;
    }

    fn bin(&self, db: f32) -> usize {
        (db - LOWEST_DB).clamp(0.0, LEVELS as f32 - 1.0) as usize
    }

    fn learn(&mut self, peak: f32) {
        let split = self.bin(self.threshold);
        let own = self.level.is_none() || peak >= self.threshold;
        let mut total = 0.0f32;
        for (i, h) in self.histogram.iter_mut().enumerate() {
            *h *= match own {
                false => OTHERS_KEEP,
                true if i >= split => USER_KEEPS_USER,
                true => USER_KEEPS_OTHERS,
            };
            total += *h;
        }
        let at = self.bin(peak);
        self.histogram[at] += 1.0;
        total += 1.0;

        // Loudest level that keeps occurring.
        let need = USER_BLOCKS.min(USER_SHARE * total).max(1.0);
        let mut sum = 0.0f32;
        let mut top = LEVELS - 1;
        while top > 0 {
            sum += self.histogram[top];
            if sum >= need {
                break;
            }
            top -= 1;
        }
        self.threshold = (top as f32 - self.gap_below(top)) + LOWEST_DB;
        self.level = Some(top as f32 + LOWEST_DB);
    }

    /// Distance from the user's level (bin `top`) to the threshold in dB.
    ///
    /// Splits the histogram into the two groups that are furthest apart for
    /// their width (Fisher's criterion), however much either has spoken. If
    /// they are not far enough apart, nobody else is talking.
    fn gap_below(&self, top: usize) -> f32 {
        // Amount, mean and variance of a range.
        let group = |from: usize, to: usize| {
            let (mut n, mut sum, mut squares) = (0.0f32, 0.0f32, 0.0f32);
            for (i, &h) in self.histogram[from..to].iter().enumerate() {
                let x = (from + i) as f32 - top as f32;
                n += h;
                sum += h * x;
                squares += h * x * x;
            }
            let mean = sum / n.max(1e-6);
            (n, mean, (squares / n.max(1e-6) - mean * mean).max(0.0))
        };
        let lowest = top.saturating_sub(OTHERS_DB);
        let mut best = 0.0f32;
        let (mut from, mut to) = (GAP_MAX_DB, GAP_MAX_DB);
        for gap in GAP_MIN_DB..=GAP_MAX_DB {
            let split = top.saturating_sub(gap).max(lowest);
            let (others, others_mean, others_var) = group(lowest, split);
            let (user, user_mean, user_var) = group(split, LEVELS);
            let apart = user_mean - others_mean;
            if others < OTHERS_MIN.max(OTHERS_SHARE * user) || apart < APART_DB {
                continue;
            }
            let contrast = apart * apart / (others_var + user_var + WIDTH_MIN);
            if contrast > best * 1.0001 {
                (best, from, to) = (contrast, gap, gap);
            } else if contrast > best * 0.9999 {
                to = gap;
            }
        }
        // In an empty stretch stay nearer to the others: the user's quiet
        // words matter more than a leak.
        from as f32 + PLACE * (to - from) as f32
    }
}

/// Background voice remover state.
pub struct VoiceFocus {
    voice_bins: (usize, usize),
    high_bins: (usize, usize),
    voice: Loudness,
    hiss: Loudness,
    block_frames: u32,
    hold: u32,
    gain: f32,
    floor: f32,
    was_enabled: bool,
}

impl VoiceFocus {
    /// `floor_db`: how far other voices are turned down (negative dB).
    pub fn new(floor_db: f32) -> Self {
        let bin = |hz: f32| (hz * FFT_SIZE as f32 / SAMPLE_RATE as f32).round() as usize;
        let mut f = Self {
            voice_bins: (bin(VOICE_HZ.0), bin(VOICE_HZ.1)),
            high_bins: (bin(HIGH_HZ.0), bin(HIGH_HZ.1)),
            voice: Loudness::new(),
            hiss: Loudness::new(),
            block_frames: 0,
            hold: 0,
            gain: 1.0,
            floor: 1.0,
            was_enabled: false,
        };
        f.set_floor_db(floor_db);
        f
    }

    /// Change how far other voices are turned down. Never allocates.
    pub fn set_floor_db(&mut self, floor_db: f32) {
        self.floor = 10f32.powf(floor_db.min(0.0) / 20.0);
    }

    /// Forget the user's level and start learning again.
    pub fn reset(&mut self) {
        self.voice.reset();
        self.hiss.reset();
        self.block_frames = 0;
        self.hold = 0;
        self.gain = 1.0;
    }

    /// The user's speaking level and the threshold, once known (dB).
    pub fn levels(&self) -> Option<(f32, f32)> {
        self.voice.level.map(|u| (u, self.voice.threshold))
    }

    /// Gain of the last frame.
    pub fn gain(&self) -> f32 {
        self.gain
    }

    fn band_db(spectrum: &[Complex], bins: (usize, usize)) -> f32 {
        let p: f32 = spectrum[bins.0..bins.1].iter().map(|c| c.norm_sqr()).sum();
        10.0 * (p + POWER_FLOOR).log10()
    }

    /// Judge the frame in `spectrum` (noise already removed), whose voice
    /// probability is `speech`. If `enabled`, turn it down when it is not the
    /// user. Returns the probability that the user is speaking.
    pub fn process(&mut self, spectrum: &mut [Complex], speech: f32, enabled: bool) -> f32 {
        if spectrum.len() != NUM_BINS {
            return speech;
        }
        if !enabled {
            self.was_enabled = false;
            return speech;
        }
        if !self.was_enabled {
            // Switching off and on again starts afresh.
            self.reset();
            self.was_enabled = true;
        }
        let voice = Self::band_db(spectrum, self.voice_bins);
        let high = Self::band_db(spectrum, self.high_bins);
        let hiss = high > voice - HISS_DB;
        if speech >= SPEECH {
            self.voice.add(voice);
            if hiss {
                self.hiss.add(high);
            }
        }
        self.block_frames += 1;
        if self.block_frames >= BLOCK_FRAMES {
            self.block_frames = 0;
            self.voice.end_block(BLOCK_FRAMES / 3);
            self.hiss.end_block(2);
        }
        if self.voice.level.is_none() {
            return speech;
        }

        if voice >= self.voice.threshold || (hiss && high >= self.hiss.threshold) {
            self.hold = HOLD_FRAMES;
        } else {
            self.hold = self.hold.saturating_sub(1);
        }
        let open = self.hold > 0;
        let target = if open { 1.0 } else { self.floor };
        self.gain = if target > self.gain {
            target
        } else {
            FALL * self.gain + (1.0 - FALL) * target
        };
        if self.gain < 1.0 {
            for x in spectrum.iter_mut() {
                *x = x.scale(self.gain);
            }
        }
        if open {
            speech
        } else {
            0.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consts::FRAME_SIZE;
    use crate::dsp::omlsa::OmLsa;
    use crate::dsp::stft::Stft;
    use crate::dsp::strength::Strength;
    use crate::quality::{background_talker, synthetic_talker, synthetic_voice, Room};

    /// Noise filter and voice focus, as in the engine.
    struct Chain {
        stft: Stft,
        filter: OmLsa,
        focus: VoiceFocus,
    }

    impl Chain {
        fn new() -> Self {
            Self {
                stft: Stft::new(),
                filter: OmLsa::new(Strength::Balanced),
                focus: VoiceFocus::new(-20.0),
            }
        }

        /// Share of the speech frames of `x` that pass in full.
        fn passed(&mut self, x: &[f32]) -> f32 {
            let (mut open, mut n) = (0, 0);
            for frame in x.chunks_exact(FRAME_SIZE) {
                self.stft.analyze(frame);
                let spectrum = self.stft.spectrum_mut();
                self.filter.process(spectrum, false);
                let speech = self.filter.speech_probability();
                self.focus.process(spectrum, speech, true);
                if speech > 0.5 {
                    n += 1;
                    open += (self.focus.gain() == 1.0) as usize;
                }
            }
            open as f32 / n.max(1) as f32
        }
    }

    fn scaled(x: &[f32], db: f32) -> Vec<f32> {
        x.iter().map(|v| v * 10f32.powf(db / 20.0)).collect()
    }

    /// Somebody else across the room, 18 dB quieter than the user.
    fn other(seconds: f32) -> Vec<f32> {
        let x = synthetic_talker(seconds, 5, 1.5);
        let far = background_talker(&x, Room::Office, 2.0);
        let rms = |x: &[f32]| (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt();
        let db = 20.0 * (rms(&x) / rms(&far)).log10() - 18.0;
        scaled(&far, db)
    }

    #[test]
    fn user_passes_and_others_do_not() {
        let mut c = Chain::new();
        c.passed(&synthetic_voice(10.0));
        c.passed(&other(6.0));
        let others = c.passed(&other(20.0));
        assert!(others < 0.1, "{:.0}% of the other voice", others * 100.0);
        let user = c.passed(&synthetic_voice(20.0));
        assert!(user > 0.95, "{:.0}% of the user", user * 100.0);
    }

    #[test]
    fn user_alone_is_not_cut() {
        let mut c = Chain::new();
        let loud = c.passed(&synthetic_voice(15.0));
        // Speaking more softly for a while.
        let soft = c.passed(&scaled(&synthetic_voice(10.0), -8.0));
        assert!(loud > 0.97 && soft > 0.9, "{loud} {soft}");
    }

    #[test]
    fn a_voice_heard_first_gives_way_to_the_user() {
        let mut c = Chain::new();
        c.passed(&other(30.0));
        let user = c.passed(&synthetic_voice(12.0));
        assert!(user > 0.97, "{:.0}% of the user", user * 100.0);
        let others = c.passed(&other(20.0));
        assert!(others < 0.15, "{:.0}% of the other voice", others * 100.0);
    }

    #[test]
    fn minutes_of_listening_do_not_open_it() {
        let mut c = Chain::new();
        c.passed(&synthetic_voice(15.0));
        let talk = other(30.0);
        for _ in 0..4 {
            c.passed(&talk);
        }
        let others = c.passed(&talk);
        assert!(others < 0.1, "{:.0}% after 2 minutes", others * 100.0);
    }

    #[test]
    fn a_user_who_moved_away_is_found_again() {
        let mut c = Chain::new();
        c.passed(&synthetic_voice(15.0));
        // Far below the old level from now on.
        let quiet = scaled(&synthetic_voice(30.0), -24.0);
        let mut minutes = 0.0;
        while c.passed(&quiet) < 0.9 {
            minutes += 0.5;
            assert!(minutes < 10.0, "still muted");
        }
        // Switching off and on again finds the user at once.
        let mut c = Chain::new();
        c.passed(&synthetic_voice(15.0));
        let mut frame = vec![Complex::ZERO; NUM_BINS];
        c.focus.process(&mut frame, 0.0, false);
        assert!(c.passed(&quiet) > 0.9);
    }

    #[test]
    fn off_changes_nothing_and_extremes_stay_finite() {
        let mut f = VoiceFocus::new(-30.0);
        let frame = vec![Complex::new(0.3, -0.2); NUM_BINS];
        let mut s = frame.clone();
        assert_eq!(f.process(&mut s, 0.7, false), 0.7);
        assert_eq!(s, frame);
        for i in 0..2000 {
            let a = [0.0, 1e8, 1e-18, 1.0][i / 40 % 4];
            let mut s = vec![Complex::new(a, a); NUM_BINS];
            let p = f.process(&mut s, 1.0, true);
            assert!((0.0..=1.0).contains(&p));
            assert!(s.iter().all(|c| c.re.is_finite() && c.re <= a));
        }
    }
}
