//! Automatic gain control ("Auto volume").
//!
//! Keeps the voice at a steady level without ever boosting noise:
//!
//! * The speech level is measured only on frames the voice-activity
//!   detector marks as speech, so noise and silence never pull the gain up.
//! * The gain follows `TARGET_DBFS − level`, limited to
//!   `[MIN_GAIN_DB, MAX_GAIN_DB]` and slewed (slow up, faster down).
//! * Any boost above 0 dB is scaled by how open the noise gate is: when the
//!   gate closes on noise, the boost goes away with it.
//! * A peak guard keeps the boosted signal below −1 dBFS. It never reduces
//!   the gain below 1, so the AGC can never make the input quieter just
//!   because the input itself is hot.
//!
//! The gain is interpolated per sample across the frame, so changes never
//! click. Disabling the stage glides the gain back to exactly 1.

/// Desired RMS level of active speech.
pub const TARGET_DBFS: f32 = -20.0;
/// Largest boost for quiet microphones.
pub const MAX_GAIN_DB: f32 = 20.0;
/// Largest cut for loud microphones.
pub const MIN_GAIN_DB: f32 = -12.0;
/// Gain slew limits in dB per second.
const RISE_DB_PER_S: f32 = 8.0;
const FALL_DB_PER_S: f32 = 30.0;
/// Speech-level averaging time constant in seconds.
const LEVEL_TAU_S: f32 = 0.3;
/// Voice-activity probability above which a frame counts as speech.
const SPEECH_THRESHOLD: f32 = 0.6;
/// Frames quieter than this are never measured (dBFS).
const MIN_LEVEL_DBFS: f32 = -65.0;
/// Peak ceiling of the boosted signal (−1 dBFS).
const CEILING: f32 = 0.891_250_9;

/// Automatic gain control state.
pub struct Agc {
    frame_seconds: f32,
    level_alpha: f32,
    /// Mean power of recent speech; 0 until the first speech frame.
    level_power: f32,
    /// Slewed AGC gain in dB (before the gate coupling).
    gain_db: f32,
    /// Linear gain applied at the end of the previous frame.
    applied: f32,
}

impl Agc {
    pub fn new(frame_seconds: f32) -> Self {
        Self {
            frame_seconds,
            level_alpha: (-frame_seconds / LEVEL_TAU_S).exp(),
            level_power: 0.0,
            gain_db: 0.0,
            applied: 1.0,
        }
    }

    pub fn reset(&mut self) {
        self.level_power = 0.0;
        self.gain_db = 0.0;
        self.applied = 1.0;
    }

    /// Gain applied at the end of the last frame, in dB.
    pub fn applied_db(&self) -> f32 {
        20.0 * self.applied.max(1e-6).log10()
    }

    /// Estimated speech level in dBFS, if any speech was seen yet.
    pub fn speech_level_dbfs(&self) -> Option<f32> {
        (self.level_power > 0.0).then(|| 10.0 * self.level_power.log10())
    }

    /// Apply the gain to `frame` in place.
    ///
    /// * `speech`: voice-activity probability of this frame (0..1).
    /// * `gate_open`: how open the noise gate is (0 = closed, 1 = open);
    ///   scales any boost.
    /// * `enabled`: when false the gain glides to exactly 1.
    pub fn process(&mut self, frame: &mut [f32], speech: f32, gate_open: f32, enabled: bool) {
        if frame.is_empty() {
            return;
        }
        let n = frame.len() as f32;
        let power = frame.iter().map(|x| x * x).sum::<f32>() / n;
        let min_power = 10f32.powf(MIN_LEVEL_DBFS / 10.0);

        if speech >= SPEECH_THRESHOLD && power > min_power {
            self.level_power = if self.level_power > 0.0 {
                self.level_alpha * self.level_power + (1.0 - self.level_alpha) * power
            } else {
                power
            };
            let level_db = 10.0 * self.level_power.log10();
            let want = (TARGET_DBFS - level_db).clamp(MIN_GAIN_DB, MAX_GAIN_DB);
            let up = RISE_DB_PER_S * self.frame_seconds;
            let down = FALL_DB_PER_S * self.frame_seconds;
            self.gain_db += (want - self.gain_db).clamp(-down, up);
        }

        let target = if enabled {
            let db = if self.gain_db > 0.0 {
                self.gain_db * gate_open.clamp(0.0, 1.0)
            } else {
                self.gain_db
            };
            10f32.powf(db / 20.0)
        } else {
            1.0
        };

        // Peak guard: never let the boost push a sample over the ceiling.
        let peak = frame.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        let limit = if peak > 0.0 {
            (CEILING / peak).max(1.0)
        } else {
            f32::INFINITY
        };
        let target = target.min(limit);

        let start = self.applied;
        if start == target {
            if target != 1.0 {
                for x in frame.iter_mut() {
                    *x *= target;
                }
            }
        } else {
            let step = (target - start) / n;
            for (i, x) in frame.iter_mut().enumerate() {
                let g = (start + step * (i + 1) as f32).min(limit);
                *x *= g;
            }
        }
        self.applied = target;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consts::{FRAME_SECONDS, FRAME_SIZE};

    fn tone(amp: f32, frame: usize) -> Vec<f32> {
        (0..FRAME_SIZE)
            .map(|i| {
                let t = (frame * FRAME_SIZE + i) as f32 / 48_000.0;
                amp * (2.0 * core::f32::consts::PI * 220.0 * t).sin()
            })
            .collect()
    }

    fn rms_db(x: &[f32]) -> f32 {
        10.0 * (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).log10()
    }

    #[test]
    fn quiet_speech_is_brought_to_target() {
        let mut agc = Agc::new(FRAME_SECONDS as f32);
        // -40 dBFS RMS sine (amplitude 0.01414).
        let mut out_db = 0.0;
        for f in 0..800 {
            let mut x = tone(0.014_142, f);
            agc.process(&mut x, 1.0, 1.0, true);
            out_db = rms_db(&x);
        }
        assert!((out_db - TARGET_DBFS).abs() < 0.5, "output {out_db} dBFS");
        assert!((agc.applied_db() - MAX_GAIN_DB).abs() < 0.5);
    }

    #[test]
    fn loud_speech_is_reduced() {
        let mut agc = Agc::new(FRAME_SECONDS as f32);
        let mut out_db = 0.0;
        for f in 0..300 {
            // -10 dBFS RMS.
            let mut x = tone(0.447, f);
            agc.process(&mut x, 1.0, 1.0, true);
            out_db = rms_db(&x);
        }
        assert!((out_db - TARGET_DBFS).abs() < 0.5, "output {out_db} dBFS");
    }

    #[test]
    fn noise_never_raises_the_gain() {
        let mut agc = Agc::new(FRAME_SECONDS as f32);
        for f in 0..500 {
            let mut x = tone(0.001, f);
            agc.process(&mut x, 0.1, 1.0, true);
        }
        assert_eq!(agc.applied_db(), 0.0);
        assert!(agc.speech_level_dbfs().is_none());
    }

    #[test]
    fn closed_gate_removes_the_boost() {
        let mut agc = Agc::new(FRAME_SECONDS as f32);
        for f in 0..800 {
            let mut x = tone(0.014_142, f);
            agc.process(&mut x, 1.0, 1.0, true);
        }
        assert!(agc.applied_db() > 15.0);
        let mut x = tone(0.001, 801);
        agc.process(&mut x, 0.0, 0.0, true);
        assert!(agc.applied_db().abs() < 1e-3, "{}", agc.applied_db());
    }

    #[test]
    fn boost_never_clips() {
        let mut agc = Agc::new(FRAME_SECONDS as f32);
        for f in 0..800 {
            let mut x = tone(0.014_142, f);
            agc.process(&mut x, 1.0, 1.0, true);
        }
        // A sudden loud peak while the gain is at +20 dB.
        let mut x = tone(0.5, 900);
        agc.process(&mut x, 1.0, 1.0, true);
        let peak = x.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(peak <= CEILING + 1e-6, "peak {peak}");
    }

    #[test]
    fn disabled_is_identity_after_glide() {
        let mut agc = Agc::new(FRAME_SECONDS as f32);
        for f in 0..300 {
            let mut x = tone(0.014_142, f);
            agc.process(&mut x, 1.0, 1.0, true);
        }
        let mut x = tone(0.014_142, 301);
        agc.process(&mut x, 1.0, 1.0, false);
        let orig = tone(0.014_142, 302);
        let mut y = orig.clone();
        agc.process(&mut y, 1.0, 1.0, false);
        assert_eq!(y, orig);
    }

    #[test]
    fn gain_changes_are_smooth() {
        let mut agc = Agc::new(FRAME_SECONDS as f32);
        let mut prev = 0.01f32;
        let mut worst = 0.0f32;
        for f in 0..400 {
            let speech = if (f / 50) % 2 == 0 { 1.0 } else { 0.0 };
            let mut x = vec![0.01f32; FRAME_SIZE];
            agc.process(&mut x, speech, speech, true);
            for &v in &x {
                worst = worst.max((v - prev).abs());
                prev = v;
            }
        }
        // Gain moves by at most 0.08 dB per frame up; DC 0.01 * 10 x max.
        assert!(worst < 0.002, "largest step {worst}");
    }
}
