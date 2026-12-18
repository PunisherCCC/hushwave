//! Matrix-vector kernels with runtime CPU dispatch.
//!
//! The network spends nearly all its time in `y += W x` with a row-major
//! weight matrix. Three implementations are provided and selected once, at
//! construction, from the CPU's capabilities:
//!
//! * AVX2 + FMA (8 lanes, 4 rows at a time)
//! * SSE2 (4 lanes; always present on x86-64)
//! * portable scalar (other architectures, and the reference in tests)
//!
//! All three accumulate each row in a fixed lane order and reduce the lanes
//! the same way, so results differ only by float rounding (< 1e-6 relative).

/// Instruction set used by a [`Kernels`] instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Isa {
    Avx2Fma,
    Sse2,
    Scalar,
}

impl Isa {
    /// Best instruction set supported by this CPU.
    pub fn detect() -> Isa {
        #[cfg(target_arch = "x86_64")]
        {
            if std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma")
            {
                return Isa::Avx2Fma;
            }
            Isa::Sse2
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            Isa::Scalar
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Isa::Avx2Fma => "AVX2+FMA",
            Isa::Sse2 => "SSE2",
            Isa::Scalar => "scalar",
        }
    }
}

/// Dispatch table for the numeric kernels.
#[derive(Clone, Copy, Debug)]
pub struct Kernels {
    isa: Isa,
}

impl Kernels {
    /// Use the best available instruction set.
    pub fn detect() -> Self {
        Self { isa: Isa::detect() }
    }

    /// Force an instruction set. Falls back to the best supported one if the
    /// CPU lacks it.
    pub fn with_isa(isa: Isa) -> Self {
        let best = Isa::detect();
        let ok = match isa {
            Isa::Scalar => true,
            Isa::Sse2 => cfg!(target_arch = "x86_64"),
            Isa::Avx2Fma => best == Isa::Avx2Fma,
        };
        Self {
            isa: if ok { isa } else { best },
        }
    }

    pub fn isa(&self) -> Isa {
        self.isa
    }

    /// `y[r] += sum_c w[r * cols + c] * x[c]` for `r in 0..rows`.
    ///
    /// Panics in debug builds if the slices are too short; in release builds
    /// the dimensions are clamped to what the slices hold.
    #[inline]
    pub fn matvec_acc(&self, w: &[f32], rows: usize, cols: usize, x: &[f32], y: &mut [f32]) {
        debug_assert!(w.len() >= rows * cols && x.len() >= cols && y.len() >= rows);
        let rows = rows
            .min(y.len())
            .min(w.len().checked_div(cols).unwrap_or(rows));
        let cols = cols.min(x.len());
        match self.isa {
            #[cfg(target_arch = "x86_64")]
            // SAFETY: Avx2Fma is only selected when the CPU supports it.
            Isa::Avx2Fma => unsafe { x86::matvec_avx2(w, rows, cols, x, y) },
            #[cfg(target_arch = "x86_64")]
            // SAFETY: SSE2 is part of the x86-64 baseline.
            Isa::Sse2 => unsafe { x86::matvec_sse2(w, rows, cols, x, y) },
            _ => matvec_scalar(w, rows, cols, x, y),
        }
    }

    /// Dot product of two equal-length slices.
    #[inline]
    pub fn dot(&self, a: &[f32], b: &[f32]) -> f32 {
        let mut y = [0.0f32];
        let n = a.len().min(b.len());
        self.matvec_acc(&a[..n], 1, n, &b[..n], &mut y);
        y[0]
    }
}

/// Reference implementation: 8 partial sums per row, reduced pairwise, so
/// the summation order matches the SIMD kernels.
pub fn matvec_scalar(w: &[f32], rows: usize, cols: usize, x: &[f32], y: &mut [f32]) {
    let main = cols / 8 * 8;
    for r in 0..rows {
        let row = &w[r * cols..r * cols + cols];
        let mut acc = [0.0f32; 8];
        let mut c = 0;
        while c < main {
            for l in 0..8 {
                acc[l] += row[c + l] * x[c + l];
            }
            c += 8;
        }
        let mut s =
            ((acc[0] + acc[4]) + (acc[2] + acc[6])) + ((acc[1] + acc[5]) + (acc[3] + acc[7]));
        for c in main..cols {
            s += row[c] * x[c];
        }
        y[r] += s;
    }
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use std::arch::x86_64::*;

    #[inline]
    #[target_feature(enable = "avx2,fma")]
    fn hsum256(v: __m256) -> f32 {
        // s = (a0+a4, a1+a5, a2+a6, a3+a7); result = (s0+s2) + (s1+s3),
        // the same order as `matvec_scalar`.
        let lo = _mm256_castps256_ps128(v);
        let hi = _mm256_extractf128_ps(v, 1);
        let s = _mm_add_ps(lo, hi);
        let shuf = _mm_movehl_ps(s, s); // (s2, s3, s2, s3)
        let s2 = _mm_add_ps(s, shuf); // (s0+s2, s1+s3, ..)
        let s3 = _mm_add_ss(s2, _mm_shuffle_ps(s2, s2, 0b01)); // (s0+s2)+(s1+s3)
        _mm_cvtss_f32(s3)
    }

    /// AVX2+FMA kernel: 4 rows per iteration, 8 columns per step.
    #[target_feature(enable = "avx2,fma")]
    pub unsafe fn matvec_avx2(w: &[f32], rows: usize, cols: usize, x: &[f32], y: &mut [f32]) {
        // SAFETY: the caller guarantees the CPU features; all pointer
        // offsets stay within the slices (rows * cols <= w.len(),
        // cols <= x.len(), rows <= y.len()).
        unsafe {
            let main = cols / 8 * 8;
            let wp = w.as_ptr();
            let xp = x.as_ptr();
            let mut r = 0;
            while r + 4 <= rows {
                let (mut a0, mut a1, mut a2, mut a3) = (
                    _mm256_setzero_ps(),
                    _mm256_setzero_ps(),
                    _mm256_setzero_ps(),
                    _mm256_setzero_ps(),
                );
                let (r0, r1, r2, r3) = (
                    wp.add(r * cols),
                    wp.add((r + 1) * cols),
                    wp.add((r + 2) * cols),
                    wp.add((r + 3) * cols),
                );
                let mut c = 0;
                while c < main {
                    let xv = _mm256_loadu_ps(xp.add(c));
                    a0 = _mm256_fmadd_ps(_mm256_loadu_ps(r0.add(c)), xv, a0);
                    a1 = _mm256_fmadd_ps(_mm256_loadu_ps(r1.add(c)), xv, a1);
                    a2 = _mm256_fmadd_ps(_mm256_loadu_ps(r2.add(c)), xv, a2);
                    a3 = _mm256_fmadd_ps(_mm256_loadu_ps(r3.add(c)), xv, a3);
                    c += 8;
                }
                let mut s = [hsum256(a0), hsum256(a1), hsum256(a2), hsum256(a3)];
                for c in main..cols {
                    let xv = *xp.add(c);
                    s[0] += *r0.add(c) * xv;
                    s[1] += *r1.add(c) * xv;
                    s[2] += *r2.add(c) * xv;
                    s[3] += *r3.add(c) * xv;
                }
                for k in 0..4 {
                    y[r + k] += s[k];
                }
                r += 4;
            }
            while r < rows {
                let rp = wp.add(r * cols);
                let mut a = _mm256_setzero_ps();
                let mut c = 0;
                while c < main {
                    a = _mm256_fmadd_ps(_mm256_loadu_ps(rp.add(c)), _mm256_loadu_ps(xp.add(c)), a);
                    c += 8;
                }
                let mut s = hsum256(a);
                for c in main..cols {
                    s += *rp.add(c) * *xp.add(c);
                }
                y[r] += s;
                r += 1;
            }
        }
    }

    /// SSE2 kernel: two 4-lane accumulators per row (8 columns per step).
    #[allow(clippy::needless_range_loop)]
    #[target_feature(enable = "sse2")]
    pub unsafe fn matvec_sse2(w: &[f32], rows: usize, cols: usize, x: &[f32], y: &mut [f32]) {
        // SAFETY: the caller guarantees the CPU features; all pointer
        // offsets stay within the slices (rows * cols <= w.len(),
        // cols <= x.len(), rows <= y.len()).
        unsafe {
            let main = cols / 8 * 8;
            let wp = w.as_ptr();
            let xp = x.as_ptr();
            for r in 0..rows {
                let rp = wp.add(r * cols);
                let mut lo = _mm_setzero_ps();
                let mut hi = _mm_setzero_ps();
                let mut c = 0;
                while c < main {
                    lo = _mm_add_ps(
                        lo,
                        _mm_mul_ps(_mm_loadu_ps(rp.add(c)), _mm_loadu_ps(xp.add(c))),
                    );
                    hi = _mm_add_ps(
                        hi,
                        _mm_mul_ps(_mm_loadu_ps(rp.add(c + 4)), _mm_loadu_ps(xp.add(c + 4))),
                    );
                    c += 8;
                }
                let s = _mm_add_ps(lo, hi);
                let shuf = _mm_movehl_ps(s, s);
                let s2 = _mm_add_ps(s, shuf);
                let s3 = _mm_add_ss(s2, _mm_shuffle_ps(s2, s2, 0b01));
                let mut acc = _mm_cvtss_f32(s3);
                for c in main..cols {
                    acc += *rp.add(c) * *xp.add(c);
                }
                y[r] += acc;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rand_vec(n: usize, seed: u32) -> Vec<f32> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (s >> 8) as f32 / (1u32 << 24) as f32 - 0.5
            })
            .collect()
    }

    fn reference(w: &[f32], rows: usize, cols: usize, x: &[f32]) -> Vec<f64> {
        (0..rows)
            .map(|r| {
                (0..cols)
                    .map(|c| w[r * cols + c] as f64 * x[c] as f64)
                    .sum()
            })
            .collect()
    }

    #[test]
    fn all_kernels_match_f64_reference() {
        for &(rows, cols) in &[
            (1, 1),
            (3, 7),
            (4, 8),
            (5, 9),
            (17, 33),
            (256, 256),
            (768, 256),
            (960, 256),
            (1, 1536),
        ] {
            let w = rand_vec(rows * cols, 1);
            let x = rand_vec(cols, 2);
            let want = reference(&w, rows, cols, &x);
            for isa in [Isa::Scalar, Isa::Sse2, Isa::Avx2Fma] {
                let k = Kernels::with_isa(isa);
                let mut y = vec![0.25f32; rows];
                k.matvec_acc(&w, rows, cols, &x, &mut y);
                for (r, (yr, wr)) in y.iter().zip(&want).enumerate() {
                    let err = (*yr as f64 - 0.25 - wr).abs();
                    assert!(
                        err < 1e-5 * (cols as f64).sqrt().max(1.0),
                        "{:?} {rows}x{cols} r={r} err={err}",
                        k.isa()
                    );
                }
            }
        }
    }

    #[test]
    fn kernels_agree_closely() {
        let (rows, cols) = (300, 300);
        let w = rand_vec(rows * cols, 5);
        let x = rand_vec(cols, 6);
        let mut ys = Vec::new();
        for isa in [Isa::Scalar, Isa::Sse2, Isa::Avx2Fma] {
            let mut y = vec![0.0f32; rows];
            Kernels::with_isa(isa).matvec_acc(&w, rows, cols, &x, &mut y);
            ys.push(y);
        }
        for y in &ys[1..] {
            for (a, b) in y.iter().zip(&ys[0]) {
                assert!((a - b).abs() < 2e-6, "{a} vs {b}");
            }
        }
    }

    #[test]
    fn detect_is_consistent() {
        let k = Kernels::detect();
        assert_eq!(k.isa(), Isa::detect());
        assert!((k.dot(&[1.0, 2.0, 3.0], &[4.0, 5.0, 6.0]) - 32.0).abs() < 1e-6);
    }
}
