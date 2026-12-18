//! Voice tone: gentle, fixed equalizer settings.
//!
//! | Tone | Below ~200 Hz | Above ~4 kHz |
//! |---|---|---|
//! | Natural | unchanged | unchanged |
//! | Warm | +4.5 dB | -3 dB |
//! | Clear | -3 dB | +4.5 dB |
//!
//! Changing the tone fades over, so it never clicks. "Natural" does not touch
//! the signal at all.

use super::biquad::{Biquad, BiquadCoeffs};
use crate::consts::SAMPLE_RATE;

/// How the voice sounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum Tone {
    #[default]
    Natural = 0,
    Warm = 1,
    Clear = 2,
}

impl Tone {
    pub const ALL: [Tone; 3] = [Tone::Natural, Tone::Warm, Tone::Clear];

    pub fn from_u8(v: u8) -> Tone {
        match v {
            1 => Tone::Warm,
            2 => Tone::Clear,
            _ => Tone::Natural,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Tone::Natural => "natural",
            Tone::Warm => "warm",
            Tone::Clear => "clear",
        }
    }

    pub fn parse(s: &str) -> Option<Tone> {
        Tone::ALL
            .into_iter()
            .find(|t| t.name().eq_ignore_ascii_case(s))
    }

    /// Gain in dB of the low and the high shelf.
    fn gains(self) -> Option<(f32, f32)> {
        match self {
            Tone::Natural => None,
            Tone::Warm => Some((4.5, -3.0)),
            Tone::Clear => Some((-3.0, 4.5)),
        }
    }
}

const LOW_HZ: f32 = 220.0;
const HIGH_HZ: f32 = 3800.0;
/// Frames over which one tone turns into another (50 ms).
const FADE_FRAMES: u32 = 5;

struct Filter {
    low: Biquad,
    high: Biquad,
}

impl Filter {
    fn new(low_db: f32, high_db: f32) -> Self {
        let sr = SAMPLE_RATE as f32;
        Self {
            low: Biquad::new(BiquadCoeffs::low_shelf(LOW_HZ, sr, low_db)),
            high: Biquad::new(BiquadCoeffs::high_shelf(HIGH_HZ, sr, high_db)),
        }
    }

    fn process(&mut self, frame: &mut [f32]) {
        self.low.process(frame);
        self.high.process(frame);
    }
}

/// Tone control state. All filters exist from the start: changing the tone
/// does not allocate.
pub struct ToneControl {
    filters: [Option<Filter>; 3],
    current: Tone,
    previous: Tone,
    fade: u32,
    other: Vec<f32>,
}

impl ToneControl {
    pub fn new(tone: Tone, frame: usize) -> Self {
        Self {
            filters: Tone::ALL.map(|t| t.gains().map(|(l, h)| Filter::new(l, h))),
            current: tone,
            previous: tone,
            fade: 0,
            other: vec![0.0; frame],
        }
    }

    pub fn reset(&mut self) {
        for f in self.filters.iter_mut().flatten() {
            f.low.reset();
            f.high.reset();
        }
        self.fade = 0;
        self.previous = self.current;
    }

    fn apply(&mut self, tone: Tone, frame: &mut [f32]) {
        if let Some(f) = &mut self.filters[tone as usize] {
            f.process(frame);
        }
    }

    /// Process one frame in place.
    pub fn process(&mut self, frame: &mut [f32], tone: Tone) {
        if tone != self.current && self.fade == 0 {
            self.previous = self.current;
            self.current = tone;
            self.fade = FADE_FRAMES;
            if let Some(f) = &mut self.filters[tone as usize] {
                f.low.reset();
                f.high.reset();
            }
        }
        if self.fade == 0 || frame.len() != self.other.len() {
            self.apply(self.current, frame);
            return;
        }
        let mut other = std::mem::take(&mut self.other);
        other.copy_from_slice(frame);
        self.apply(self.previous, &mut other);
        self.apply(self.current, frame);
        let done = (FADE_FRAMES - self.fade) as f32;
        let n = frame.len() as f32;
        for (i, (new, old)) in frame.iter_mut().zip(&other).enumerate() {
            let k = (done + i as f32 / n) / FADE_FRAMES as f32;
            *new = old + (*new - old) * k;
        }
        self.other = other;
        self.fade -= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consts::FRAME_SIZE;

    fn tone_signal(hz: f32, frames: usize) -> Vec<f32> {
        (0..frames * FRAME_SIZE)
            .map(|i| 0.2 * (2.0 * core::f32::consts::PI * hz * i as f32 / 48_000.0).sin())
            .collect()
    }

    fn gain_db(tone: Tone, hz: f32) -> f32 {
        let x = tone_signal(hz, 60);
        let mut y = x.clone();
        let mut t = ToneControl::new(tone, FRAME_SIZE);
        y.chunks_exact_mut(FRAME_SIZE)
            .for_each(|f| t.process(f, tone));
        let power = |v: &[f32]| v[v.len() / 2..].iter().map(|s| s * s).sum::<f32>();
        10.0 * (power(&y) / power(&x)).log10()
    }

    #[test]
    fn natural_is_untouched_and_others_tilt() {
        let x = tone_signal(440.0, 10);
        let mut y = x.clone();
        let mut t = ToneControl::new(Tone::Natural, FRAME_SIZE);
        y.chunks_exact_mut(FRAME_SIZE)
            .for_each(|f| t.process(f, Tone::Natural));
        assert_eq!(x, y);
        assert!(gain_db(Tone::Warm, 90.0) > 3.0 && gain_db(Tone::Warm, 9000.0) < -2.0);
        assert!(gain_db(Tone::Clear, 90.0) < -2.0 && gain_db(Tone::Clear, 9000.0) > 3.0);
        assert!(gain_db(Tone::Warm, 900.0).abs() < 1.0);
    }

    #[test]
    fn changing_the_tone_does_not_click() {
        let mut x = tone_signal(150.0, 60);
        let mut t = ToneControl::new(Tone::Natural, FRAME_SIZE);
        for (i, f) in x.chunks_exact_mut(FRAME_SIZE).enumerate() {
            t.process(f, Tone::ALL[i / 7 % 3]);
        }
        let step = x
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f32::max);
        assert!(step < 0.012, "largest step {step}");
    }

    #[test]
    fn names_round_trip() {
        for t in Tone::ALL {
            assert_eq!(Tone::parse(t.name()), Some(t));
            assert_eq!(Tone::from_u8(t as u8), t);
        }
    }
}
