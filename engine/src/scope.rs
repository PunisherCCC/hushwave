//! Lock-free waveform tap for the UI.
//!
//! The audio thread reduces every 10 ms frame to [`POINTS_PER_FRAME`] signed
//! peaks (the sample with the largest magnitude in each 2.5 ms block) for
//! the input and the output, and stores them with relaxed atomic stores in
//! a ring of [`SCOPE_LEN`] points (1.28 s). The UI copies the newest points
//! whenever it repaints. A read that overlaps a write may mix one old and
//! one new point, which is invisible on screen; nothing ever blocks.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Points stored per 10 ms frame.
pub const POINTS_PER_FRAME: usize = 4;
/// Ring length in points (a power of two).
pub const SCOPE_LEN: usize = 512;

/// Waveform history of the input and output signals.
pub struct Scope {
    input: Box<[AtomicU32]>,
    output: Box<[AtomicU32]>,
    /// Total points written (monotonic).
    written: AtomicU64,
}

impl Default for Scope {
    fn default() -> Self {
        Self::new()
    }
}

fn signed_peak(block: &[f32]) -> f32 {
    block
        .iter()
        .copied()
        .fold(0.0f32, |m, x| if x.abs() > m.abs() { x } else { m })
}

impl Scope {
    pub fn new() -> Self {
        let ring = || {
            (0..SCOPE_LEN)
                .map(|_| AtomicU32::new(0))
                .collect::<Box<[_]>>()
        };
        Self {
            input: ring(),
            output: ring(),
            written: AtomicU64::new(0),
        }
    }

    /// Record one frame of input and output (real-time safe: no allocation,
    /// no locks). Both slices should have the same length.
    pub fn push_frame(&self, input: &[f32], output: &[f32]) {
        let n = input.len().min(output.len());
        if n == 0 {
            return;
        }
        let block = n.div_ceil(POINTS_PER_FRAME);
        let base = self.written.load(Ordering::Relaxed);
        let mut count = 0u64;
        for (i, o) in input[..n].chunks(block).zip(output[..n].chunks(block)) {
            let idx = ((base + count) as usize) & (SCOPE_LEN - 1);
            self.input[idx].store(signed_peak(i).to_bits(), Ordering::Relaxed);
            self.output[idx].store(signed_peak(o).to_bits(), Ordering::Relaxed);
            count += 1;
        }
        self.written.store(base + count, Ordering::Release);
    }

    /// Total points recorded so far.
    pub fn points_written(&self) -> u64 {
        self.written.load(Ordering::Acquire)
    }

    /// Copy the newest `min(input.len(), output.len(), SCOPE_LEN)` points,
    /// oldest first. Points never written read as 0.
    pub fn snapshot(&self, input: &mut [f32], output: &mut [f32]) {
        let n = input.len().min(output.len()).min(SCOPE_LEN);
        let end = self.points_written();
        for i in 0..n {
            let pos = end as i64 - n as i64 + i as i64;
            let (a, b) = if pos < 0 {
                (0.0, 0.0)
            } else {
                let idx = (pos as usize) & (SCOPE_LEN - 1);
                (
                    f32::from_bits(self.input[idx].load(Ordering::Relaxed)),
                    f32::from_bits(self.output[idx].load(Ordering::Relaxed)),
                )
            };
            input[i] = a;
            output[i] = b;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_signed_peaks_per_block() {
        let s = Scope::new();
        let mut inp = vec![0.0f32; 480];
        inp[10] = -0.7;
        inp[130] = 0.4;
        inp[300] = 0.2;
        inp[301] = -0.25;
        let out: Vec<f32> = inp.iter().map(|v| v * 0.5).collect();
        s.push_frame(&inp, &out);
        assert_eq!(s.points_written(), 4);
        let (mut a, mut b) = ([0.0f32; 4], [0.0f32; 4]);
        s.snapshot(&mut a, &mut b);
        assert_eq!(a, [-0.7, 0.4, -0.25, 0.0]);
        assert_eq!(b, [-0.35, 0.2, -0.125, 0.0]);
    }

    #[test]
    fn snapshot_is_newest_first_wrapped_and_zero_padded() {
        let s = Scope::new();
        let (mut a, mut b) = (vec![1.0f32; 8], vec![1.0f32; 8]);
        s.snapshot(&mut a, &mut b);
        assert!(a.iter().chain(&b).all(|&v| v == 0.0));

        // Write 200 frames (800 points, wraps the 512-point ring).
        for f in 0..200 {
            let v = f as f32 / 1000.0;
            s.push_frame(&[v; 480], &[-v; 480]);
        }
        let (mut a, mut b) = (vec![0.0f32; 8], vec![0.0f32; 8]);
        s.snapshot(&mut a, &mut b);
        assert_eq!(a[7], 0.199);
        assert_eq!(a[0], 0.198);
        assert_eq!(b[7], -0.199);
    }
}
