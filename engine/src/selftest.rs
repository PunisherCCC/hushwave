//! Signal analysis for the end-to-end self-test of the virtual microphone
//! (`hushwave-driver selftest`). Portable so it can be unit-tested.

use core::f64::consts::PI;

/// Result of checking a captured test tone.
#[derive(Clone, Debug, PartialEq)]
pub struct ToneReport {
    /// Number of 100 ms windows analysed.
    pub windows: usize,
    /// Windows with a dropout, a click or a phase jump (SNR < 30 dB or level
    /// far from expected).
    pub bad_windows: usize,
    /// Worst window SNR in dB.
    pub min_snr_db: f64,
    /// Frequency measured from zero crossings, in Hz.
    pub measured_hz: f64,
    /// Mean amplitude of the fitted sine.
    pub amplitude: f64,
}

impl ToneReport {
    pub fn passed(&self) -> bool {
        self.windows > 0 && self.bad_windows == 0
    }
}

/// Fit `a cos + b sin + c` at `freq` to `x` (time index starting at 0) and
/// return (amplitude, SNR in dB of the fit against the residual).
fn fit_sine(x: &[f32], rate: f64, freq: f64) -> (f64, f64) {
    // Normal equations for [cos, sin, 1].
    let w = 2.0 * PI * freq / rate;
    let (mut cc, mut ss, mut cs, mut c1, mut s1) = (0.0, 0.0, 0.0, 0.0, 0.0);
    let (mut xc, mut xs, mut x1) = (0.0, 0.0, 0.0);
    let n = x.len() as f64;
    for (i, &v) in x.iter().enumerate() {
        let (s, c) = (w * i as f64).sin_cos();
        let v = v as f64;
        cc += c * c;
        ss += s * s;
        cs += c * s;
        c1 += c;
        s1 += s;
        xc += v * c;
        xs += v * s;
        x1 += v;
    }
    // Solve the 3x3 system by Cramer's rule.
    let m = [[cc, cs, c1], [cs, ss, s1], [c1, s1, n]];
    let r = [xc, xs, x1];
    let det = |m: [[f64; 3]; 3]| {
        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
            - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
    };
    let d = det(m);
    if d.abs() < 1e-12 {
        return (0.0, -100.0);
    }
    let mut sol = [0.0; 3];
    for (k, s) in sol.iter_mut().enumerate() {
        let mut mk = m;
        for row in 0..3 {
            mk[row][k] = r[row];
        }
        *s = det(mk) / d;
    }
    let (a, b, c) = (sol[0], sol[1], sol[2]);
    let mut err = 0.0;
    let mut sig = 0.0;
    for (i, &v) in x.iter().enumerate() {
        let (s, co) = (w * i as f64).sin_cos();
        let fit = a * co + b * s;
        err += (v as f64 - fit - c).powi(2);
        sig += fit * fit;
    }
    let amp = (a * a + b * b).sqrt();
    let snr = if err <= 1e-20 {
        200.0
    } else {
        10.0 * (sig / err).log10()
    };
    (amp, snr)
}

/// Check that `x` is a clean, continuous sine of `freq` Hz and amplitude
/// `expected_amp`, in 100 ms windows.
pub fn analyze_tone(x: &[f32], rate: u32, freq: f64, expected_amp: f64) -> ToneReport {
    let win = (rate / 10) as usize;
    let mut windows = 0;
    let mut bad = 0;
    let mut min_snr = f64::INFINITY;
    let mut amp_sum = 0.0;
    for chunk in x.chunks_exact(win) {
        let (amp, snr) = fit_sine(chunk, rate as f64, freq);
        windows += 1;
        amp_sum += amp;
        min_snr = min_snr.min(snr);
        if snr < 30.0 || (amp - expected_amp).abs() > 0.1 * expected_amp {
            bad += 1;
        }
    }
    let mut crossings = 0usize;
    for w in x.windows(2) {
        if w[0] <= 0.0 && w[1] > 0.0 {
            crossings += 1;
        }
    }
    let seconds = x.len() as f64 / rate as f64;
    ToneReport {
        windows,
        bad_windows: bad,
        min_snr_db: if windows == 0 { 0.0 } else { min_snr },
        measured_hz: if seconds > 0.0 {
            crossings as f64 / seconds
        } else {
            0.0
        },
        amplitude: if windows == 0 {
            0.0
        } else {
            amp_sum / windows as f64
        },
    }
}

/// Indices where `|x|` first rises above `threshold` after at least `gap`
/// quiet samples.
pub fn find_onsets(x: &[f32], threshold: f32, gap: usize) -> Vec<usize> {
    let mut out = Vec::new();
    let mut quiet = gap;
    for (i, &v) in x.iter().enumerate() {
        if v.abs() > threshold {
            if quiet >= gap {
                out.push(i);
            }
            quiet = 0;
        } else {
            quiet += 1;
        }
    }
    out
}

/// First index where `|x|` exceeds `threshold`.
pub fn first_signal(x: &[f32], threshold: f32) -> Option<usize> {
    x.iter().position(|v| v.abs() > threshold)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(n: usize, f: f64, amp: f64, phase: f64) -> Vec<f32> {
        (0..n)
            .map(|i| (amp * (2.0 * PI * f * i as f64 / 48_000.0 + phase).sin()) as f32)
            .collect()
    }

    #[test]
    fn clean_tone_passes() {
        let x = sine(48_000 * 2, 997.0, 0.5, 0.3);
        let r = analyze_tone(&x, 48_000, 997.0, 0.5);
        assert!(r.passed(), "{r:?}");
        assert!((r.measured_hz - 997.0).abs() < 2.0);
        assert!(r.min_snr_db > 80.0);
    }

    #[test]
    fn dropout_and_phase_jump_are_caught() {
        let mut x = sine(48_000 * 2, 997.0, 0.5, 0.0);
        // 5 ms dropout.
        for v in &mut x[30_000..30_240] {
            *v = 0.0;
        }
        let r = analyze_tone(&x, 48_000, 997.0, 0.5);
        assert_eq!(r.bad_windows, 1, "{r:?}");

        // A skipped chunk (as when a buffer is trimmed) is a phase jump.
        let a = sine(48_000, 997.0, 0.5, 0.0);
        let mut y = a[..20_000].to_vec();
        y.extend_from_slice(&sine(48_000, 997.0, 0.5, 0.0)[20_137..]);
        let r = analyze_tone(&y, 48_000, 997.0, 0.5);
        assert!(r.bad_windows >= 1, "{r:?}");
    }

    #[test]
    fn onsets_found() {
        let mut x = vec![0.0f32; 10_000];
        for &p in &[1000usize, 5000, 9000] {
            for v in &mut x[p..p + 48] {
                *v = 0.9;
            }
        }
        assert_eq!(find_onsets(&x, 0.5, 500), vec![1000, 5000, 9000]);
        assert_eq!(first_signal(&x, 0.5), Some(1000));
    }
}
