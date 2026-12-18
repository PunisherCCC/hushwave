//! Soft noise gate driven by the voice-activity probability.
//!
//! Frame-level decision with hysteresis and hold:
//! the gate opens when the probability exceeds `OPEN_THRESHOLD`, stays open
//! while it is above `CLOSE_THRESHOLD`, and keeps open for `HOLD_SECONDS`
//! after the voice stops so word endings and short pauses are not chopped.
//!
//! The gain moves per sample with a fast attack (opening within ~1 ms, so
//! onsets are not clipped) and a slow release, down to a mode-dependent floor
//! ("soft" gate: it attenuates, it does not mute unless the floor says so).

/// Probability at which a closed gate opens.
pub const OPEN_THRESHOLD: f32 = 0.5;
/// Probability below which an open gate starts its hold time.
pub const CLOSE_THRESHOLD: f32 = 0.25;
/// Time the gate stays open after the voice stops.
pub const HOLD_SECONDS: f32 = 0.25;
/// Attack and release time constants.
const ATTACK_SECONDS: f32 = 0.001;
const RELEASE_SECONDS: f32 = 0.080;
/// Gains this close to their target snap onto it (keeps the unity path exact).
const SNAP: f32 = 1e-4;

/// Noise gate state.
pub struct NoiseGate {
    open: bool,
    hold_frames: u32,
    hold_left: u32,
    gain: f32,
    floor: f32,
    attack: f32,
    release: f32,
}

impl NoiseGate {
    pub fn new(sample_rate: f32, frame_seconds: f32, floor_db: f32) -> Self {
        let coef = |t: f32| 1.0 - (-1.0 / (t * sample_rate)).exp();
        let mut g = Self {
            open: false,
            hold_frames: (HOLD_SECONDS / frame_seconds).round() as u32,
            hold_left: 0,
            gain: 1.0,
            floor: 1.0,
            attack: coef(ATTACK_SECONDS),
            release: coef(RELEASE_SECONDS),
        };
        g.set_floor_db(floor_db);
        g.gain = g.floor;
        g
    }

    /// Attenuation when closed, in dB (≤ 0). Never allocates.
    pub fn set_floor_db(&mut self, floor_db: f32) {
        self.floor = 10f32.powf(floor_db.min(0.0) / 20.0);
    }

    pub fn reset(&mut self) {
        self.open = false;
        self.hold_left = 0;
        self.gain = self.floor;
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Current gain in dB.
    pub fn gain_db(&self) -> f32 {
        20.0 * self.gain.max(1e-6).log10()
    }

    /// How open the gate is right now: 0 at the floor, 1 fully open.
    pub fn open_amount(&self) -> f32 {
        if self.floor >= 1.0 {
            1.0
        } else {
            ((self.gain - self.floor) / (1.0 - self.floor)).clamp(0.0, 1.0)
        }
    }

    /// Update the open/closed decision with this frame's speech probability.
    pub fn decide(&mut self, speech: f32) {
        if speech >= OPEN_THRESHOLD || (self.open && speech >= CLOSE_THRESHOLD) {
            self.open = true;
            self.hold_left = self.hold_frames;
        } else if self.open {
            if self.hold_left > 0 {
                self.hold_left -= 1;
            } else {
                self.open = false;
            }
        }
    }

    /// Apply the gate gain to `frame` in place. Returns the mean gain.
    pub fn apply(&mut self, frame: &mut [f32]) -> f32 {
        let target = if self.open { 1.0 } else { self.floor };
        if self.gain == target {
            if target != 1.0 {
                for x in frame.iter_mut() {
                    *x *= target;
                }
            }
            return target;
        }
        let coef = if target > self.gain {
            self.attack
        } else {
            self.release
        };
        let mut sum = 0.0f32;
        for x in frame.iter_mut() {
            self.gain += (target - self.gain) * coef;
            *x *= self.gain;
            sum += self.gain;
        }
        if (self.gain - target).abs() < SNAP {
            self.gain = target;
        }
        sum / frame.len().max(1) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consts::{FRAME_SECONDS, FRAME_SIZE, SAMPLE_RATE};

    fn gate(floor_db: f32) -> NoiseGate {
        NoiseGate::new(SAMPLE_RATE as f32, FRAME_SECONDS as f32, floor_db)
    }

    #[test]
    fn closed_gate_sits_at_floor() {
        let mut g = gate(-20.0);
        let mut x = vec![1.0f32; FRAME_SIZE];
        g.decide(0.0);
        g.apply(&mut x);
        assert!(x.iter().all(|&v| (v - 0.1).abs() < 1e-6));
        assert_eq!(g.open_amount(), 0.0);
    }

    #[test]
    fn opens_within_a_few_milliseconds() {
        let mut g = gate(-30.0);
        let mut x = vec![1.0f32; FRAME_SIZE];
        g.decide(0.9);
        g.apply(&mut x);
        // After 5 ms (240 samples) the gain is above -1 dB.
        assert!(x[240] > 0.89, "gain at 5 ms: {}", x[240]);
        let mut x = vec![1.0f32; FRAME_SIZE];
        g.decide(0.9);
        g.apply(&mut x);
        assert!(x.iter().all(|&v| v == 1.0), "open gate is exactly unity");
    }

    #[test]
    fn hysteresis_and_hold() {
        let mut g = gate(-30.0);
        g.decide(0.4);
        assert!(!g.is_open(), "below the open threshold");
        g.decide(0.6);
        assert!(g.is_open());
        g.decide(0.3);
        assert!(g.is_open(), "above the close threshold");
        let hold = (HOLD_SECONDS / FRAME_SECONDS as f32).round() as usize;
        for _ in 0..hold {
            g.decide(0.0);
            assert!(g.is_open(), "within hold time");
        }
        g.decide(0.0);
        assert!(!g.is_open());
    }

    #[test]
    fn release_is_gradual() {
        let mut g = gate(-30.0);
        let mut x = vec![1.0f32; FRAME_SIZE];
        g.decide(1.0);
        g.apply(&mut x);
        g.apply(&mut x);
        g.reset();
        g.decide(1.0);
        let mut x = vec![1.0f32; FRAME_SIZE];
        g.apply(&mut x);
        g.apply(&mut x);
        // Force closed, then check the first released frame.
        g.open = false;
        let mut y = vec![1.0f32; FRAME_SIZE];
        g.apply(&mut y);
        let max_step = y
            .windows(2)
            .map(|w| (w[0] - w[1]).abs())
            .fold(0.0, f32::max);
        assert!(max_step < 1e-3, "release step {max_step}");
        assert!(y[FRAME_SIZE - 1] > 0.85, "10 ms into an 80 ms release");
    }
}
