//! Short before/after recording for the microphone test.
//!
//! The audio thread stores the unprocessed and the processed signal side by
//! side; the app plays them back to let the user compare. Recording stops by
//! itself when the buffer is full. The memory is taken when the first test
//! starts, on the caller's thread; the audio thread only does relaxed stores.

use crate::consts::SAMPLE_RATE;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::OnceLock;

/// Length of a recording.
pub const SECONDS: usize = 10;
const SAMPLES: usize = SECONDS * SAMPLE_RATE as usize;

/// Which of the two signals.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Take {
    /// As the microphone heard it.
    Before,
    /// As other apps hear it.
    After,
}

/// A recording in progress or finished.
#[derive(Default)]
pub struct Recorder {
    /// Two 16-bit samples per entry: before (low half) and after.
    data: OnceLock<Box<[AtomicU32]>>,
    written: AtomicU32,
    recording: AtomicBool,
}

fn to_i16(x: f32) -> i16 {
    (x.clamp(-1.0, 1.0) * 32767.0) as i16
}

impl Recorder {
    /// Start a new recording. Not for audio threads: the first call allocates.
    pub fn start(&self) {
        self.recording.store(false, Ordering::Release);
        self.data
            .get_or_init(|| (0..SAMPLES).map(|_| AtomicU32::new(0)).collect());
        self.written.store(0, Ordering::Relaxed);
        self.recording.store(true, Ordering::Release);
    }

    /// Stop early and keep what there is.
    pub fn stop(&self) {
        self.recording.store(false, Ordering::Release);
    }

    pub fn is_recording(&self) -> bool {
        self.recording.load(Ordering::Acquire)
    }

    /// Recorded length in seconds.
    pub fn seconds(&self) -> f32 {
        self.written.load(Ordering::Acquire) as f32 / SAMPLE_RATE as f32
    }

    /// Add a frame (real-time safe).
    #[inline]
    pub fn push(&self, before: &[f32], after: &[f32]) {
        if !self.recording.load(Ordering::Acquire) {
            return;
        }
        let Some(data) = self.data.get() else { return };
        let mut at = self.written.load(Ordering::Relaxed) as usize;
        for (b, a) in before.iter().zip(after) {
            let Some(slot) = data.get(at) else { break };
            let pair = to_i16(*b) as u16 as u32 | (to_i16(*a) as u16 as u32) << 16;
            slot.store(pair, Ordering::Relaxed);
            at += 1;
        }
        self.written.store(at as u32, Ordering::Release);
        if at >= data.len() {
            self.recording.store(false, Ordering::Release);
        }
    }

    /// A copy of one signal at 48 kHz.
    pub fn samples(&self, take: Take) -> Vec<f32> {
        let n = self.written.load(Ordering::Acquire) as usize;
        let Some(data) = self.data.get() else {
            return Vec::new();
        };
        data[..n.min(data.len())]
            .iter()
            .map(|pair| {
                let pair = pair.load(Ordering::Relaxed);
                let half = match take {
                    Take::Before => pair as u16,
                    Take::After => (pair >> 16) as u16,
                };
                half as i16 as f32 / 32767.0
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consts::FRAME_SIZE;

    #[test]
    fn keeps_both_signals_and_stops_when_full() {
        let r = Recorder::default();
        r.push(&[0.5; 480], &[0.5; 480]);
        assert!(r.samples(Take::Before).is_empty(), "not started");
        r.start();
        let (before, after) = ([0.5f32; FRAME_SIZE], [-0.25f32; FRAME_SIZE]);
        let frames = SAMPLES / FRAME_SIZE;
        for _ in 0..frames - 1 {
            r.push(&before, &after);
        }
        assert!(r.is_recording());
        r.push(&before, &after);
        r.push(&before, &after);
        assert!(!r.is_recording());
        assert_eq!(r.seconds(), SECONDS as f32);
        for (take, want) in [(Take::Before, 0.5), (Take::After, -0.25)] {
            let s = r.samples(take);
            assert_eq!(s.len(), SAMPLES);
            assert!(s.iter().all(|v| (v - want).abs() < 1e-3));
        }
    }

    #[test]
    fn a_new_recording_replaces_the_old_one() {
        let r = Recorder::default();
        r.start();
        r.push(&[0.1; 480], &[0.1; 480]);
        r.stop();
        r.push(&[0.9; 480], &[0.9; 480]);
        assert_eq!(r.samples(Take::After).len(), 480);
        r.start();
        assert_eq!(r.seconds(), 0.0);
    }
}
