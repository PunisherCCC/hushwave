//! Mixed-radix FFT (radices 2, 3, 4, 5) and a real-input FFT built on it.
//!
//! The algorithm is a recursive decimation-in-time FFT in the style of
//! KISS FFT: the length is split into small prime-ish factors and each stage
//! combines `p` sub-transforms with a generic radix-`p` butterfly. All tables
//! are computed at construction; `process` never allocates.
//!
//! The real FFT packs a real signal of length `N` into a complex signal of
//! length `N/2`, transforms it, and untangles the even/odd halves. The
//! forward transform is unnormalised; the inverse applies `1/N`, so
//! `inverse(forward(x)) == x`.

use super::complex::Complex;
use core::f64::consts::PI;

/// Largest radix supported by the butterfly (sizes the stack scratch).
const MAX_RADIX: usize = 5;

/// Error returned when a transform length cannot be factored into 2, 3, 4, 5.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsupportedLength(pub usize);

impl core::fmt::Display for UnsupportedLength {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "FFT length {} is not a product of 2, 3 and 5", self.0)
    }
}

impl std::error::Error for UnsupportedLength {}

/// Forward complex FFT of a fixed length.
pub struct ComplexFft {
    n: usize,
    /// (radix p, remaining length m) per stage.
    stages: Vec<(usize, usize)>,
    /// `e^{-2 pi i k / n}` for `k in 0..n`.
    twiddles: Vec<Complex>,
}

impl ComplexFft {
    /// Build a plan for length `n` (must be `>= 1` and a product of 2, 3, 5).
    pub fn new(n: usize) -> Result<Self, UnsupportedLength> {
        if n == 0 {
            return Err(UnsupportedLength(n));
        }
        let mut stages = Vec::new();
        let mut rest = n;
        while rest > 1 {
            let p = if rest % 4 == 0 {
                4
            } else if rest % 2 == 0 {
                2
            } else if rest % 3 == 0 {
                3
            } else if rest % 5 == 0 {
                5
            } else {
                return Err(UnsupportedLength(n));
            };
            rest /= p;
            stages.push((p, rest));
        }
        if stages.is_empty() {
            // Length 1: identity transform.
            stages.push((1, 1));
        }
        let twiddles = (0..n)
            .map(|k| Complex::from_angle(-2.0 * PI * k as f64 / n as f64))
            .collect();
        Ok(Self {
            n,
            stages,
            twiddles,
        })
    }

    /// Transform length.
    pub fn len(&self) -> usize {
        self.n
    }

    /// Always false: a plan has at least length 1.
    pub fn is_empty(&self) -> bool {
        false
    }

    /// Out-of-place forward transform. Both slices must have length `len()`.
    pub fn process(&self, input: &[Complex], output: &mut [Complex]) {
        debug_assert_eq!(input.len(), self.n);
        debug_assert_eq!(output.len(), self.n);
        if input.len() != self.n || output.len() != self.n {
            return;
        }
        self.work(output, input, 0, 1, 0);
    }

    fn work(
        &self,
        out: &mut [Complex],
        inp: &[Complex],
        offset: usize,
        fstride: usize,
        stage: usize,
    ) {
        let (p, m) = self.stages[stage];
        if m == 1 {
            for (i, o) in out.iter_mut().take(p).enumerate() {
                *o = inp[offset + i * fstride];
            }
        } else {
            for i in 0..p {
                self.work(
                    &mut out[i * m..(i + 1) * m],
                    inp,
                    offset + i * fstride,
                    fstride * p,
                    stage + 1,
                );
            }
        }
        match p {
            1 => {}
            2 => self.butterfly2(out, fstride, m),
            4 => self.butterfly4(out, fstride, m),
            _ => self.butterfly_generic(out, fstride, p, m),
        }
    }

    #[inline]
    fn butterfly2(&self, out: &mut [Complex], fstride: usize, m: usize) {
        for k in 0..m {
            let t = out[k + m] * self.twiddles[k * fstride];
            let a = out[k];
            out[k] = a + t;
            out[k + m] = a - t;
        }
    }

    #[inline]
    fn butterfly4(&self, out: &mut [Complex], fstride: usize, m: usize) {
        for k in 0..m {
            let a0 = out[k];
            let a1 = out[k + m] * self.twiddles[k * fstride];
            let a2 = out[k + 2 * m] * self.twiddles[2 * k * fstride];
            let a3 = out[k + 3 * m] * self.twiddles[3 * k * fstride];
            let s0 = a0 + a2;
            let s1 = a0 - a2;
            let s2 = a1 + a3;
            let d = a1 - a3;
            // Multiply by -i (forward transform).
            let s3 = Complex::new(d.im, -d.re);
            out[k] = s0 + s2;
            out[k + 2 * m] = s0 - s2;
            out[k + m] = s1 + s3;
            out[k + 3 * m] = s1 - s3;
        }
    }

    #[inline]
    fn butterfly_generic(&self, out: &mut [Complex], fstride: usize, p: usize, m: usize) {
        let n = self.n;
        let mut scratch = [Complex::ZERO; MAX_RADIX];
        for u in 0..m {
            for (q, s) in scratch.iter_mut().take(p).enumerate() {
                *s = out[u + q * m];
            }
            for q1 in 0..p {
                let k = u + q1 * m;
                let step = fstride * k;
                let mut twidx = 0usize;
                let mut acc = scratch[0];
                for s in scratch.iter().take(p).skip(1) {
                    twidx += step;
                    while twidx >= n {
                        twidx -= n;
                    }
                    acc += *s * self.twiddles[twidx];
                }
                out[k] = acc;
            }
        }
    }
}

/// Real-input FFT of even length `n`, producing `n/2 + 1` bins.
pub struct RealFft {
    n: usize,
    half: ComplexFft,
    /// `e^{-2 pi i k / n}` for `k in 0..=n/2`.
    post: Vec<Complex>,
    buf_in: Vec<Complex>,
    buf_out: Vec<Complex>,
}

impl RealFft {
    /// Build a plan for even length `n` whose half is a product of 2, 3, 5.
    pub fn new(n: usize) -> Result<Self, UnsupportedLength> {
        if n < 2 || n % 2 != 0 {
            return Err(UnsupportedLength(n));
        }
        let m = n / 2;
        let half = ComplexFft::new(m).map_err(|_| UnsupportedLength(n))?;
        let post = (0..=m)
            .map(|k| Complex::from_angle(-2.0 * PI * k as f64 / n as f64))
            .collect();
        Ok(Self {
            n,
            half,
            post,
            buf_in: vec![Complex::ZERO; m],
            buf_out: vec![Complex::ZERO; m],
        })
    }

    /// Transform length (number of real samples).
    pub fn len(&self) -> usize {
        self.n
    }

    /// Always false: a plan has at least length 2.
    pub fn is_empty(&self) -> bool {
        false
    }

    /// Number of output bins (`n/2 + 1`).
    pub fn num_bins(&self) -> usize {
        self.n / 2 + 1
    }

    /// Unnormalised forward transform: `input.len() == n`,
    /// `output.len() == n/2 + 1`.
    pub fn forward(&mut self, input: &[f32], output: &mut [Complex]) {
        let m = self.n / 2;
        debug_assert_eq!(input.len(), self.n);
        debug_assert_eq!(output.len(), m + 1);
        if input.len() != self.n || output.len() != m + 1 {
            return;
        }
        for (i, z) in self.buf_in.iter_mut().enumerate() {
            *z = Complex::new(input[2 * i], input[2 * i + 1]);
        }
        self.half.process(&self.buf_in, &mut self.buf_out);
        let z = &self.buf_out;
        for k in 0..=m {
            let zk = z[if k == m { 0 } else { k }];
            let zmk = z[if k == 0 { 0 } else { m - k }].conj();
            // Even part: (Z[k] + conj Z[m-k]) / 2
            let fe = (zk + zmk).scale(0.5);
            // Odd part: (Z[k] - conj Z[m-k]) / (2i)
            let d = zk - zmk;
            let fo = Complex::new(d.im * 0.5, -d.re * 0.5);
            output[k] = fe + self.post[k] * fo;
        }
    }

    /// Inverse transform with `1/n` normalisation: `input.len() == n/2 + 1`,
    /// `output.len() == n`. The imaginary parts of bin 0 and bin n/2 are
    /// ignored (they are zero for any real signal).
    pub fn inverse(&mut self, input: &[Complex], output: &mut [f32]) {
        let m = self.n / 2;
        debug_assert_eq!(input.len(), m + 1);
        debug_assert_eq!(output.len(), self.n);
        if input.len() != m + 1 || output.len() != self.n {
            return;
        }
        for k in 0..m {
            let xk = input[k];
            let xmk = input[m - k].conj();
            let fe = (xk + xmk).scale(0.5);
            let fo = (xk - xmk).scale(0.5) * self.post[k].conj();
            // Z[k] = Fe + i*Fo, conjugated for the inverse-via-forward trick.
            let zk = Complex::new(fe.re - fo.im, fe.im + fo.re);
            self.buf_in[k] = zk.conj();
        }
        self.half.process(&self.buf_in, &mut self.buf_out);
        let scale = 1.0 / m as f32;
        for (i, z) in self.buf_out.iter().enumerate() {
            // conj(FFT(conj(Z))) / m
            output[2 * i] = z.re * scale;
            output[2 * i + 1] = -z.im * scale;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn naive_dft(x: &[Complex]) -> Vec<Complex> {
        let n = x.len();
        (0..n)
            .map(|k| {
                let mut re = 0.0f64;
                let mut im = 0.0f64;
                for (t, v) in x.iter().enumerate() {
                    let a = -2.0 * PI * (k * t % n) as f64 / n as f64;
                    re += v.re as f64 * a.cos() - v.im as f64 * a.sin();
                    im += v.re as f64 * a.sin() + v.im as f64 * a.cos();
                }
                Complex::new(re as f32, im as f32)
            })
            .collect()
    }

    fn pseudo_random(n: usize, seed: u32) -> Vec<f32> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (s >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0
            })
            .collect()
    }

    #[test]
    fn complex_fft_matches_naive_dft() {
        for &n in &[
            1usize, 2, 3, 4, 5, 6, 8, 12, 15, 16, 30, 60, 120, 240, 480, 960,
        ] {
            let fft = ComplexFft::new(n).expect("supported");
            let re = pseudo_random(n, 1);
            let im = pseudo_random(n, 2);
            let x: Vec<Complex> = re
                .iter()
                .zip(&im)
                .map(|(&a, &b)| Complex::new(a, b))
                .collect();
            let mut y = vec![Complex::ZERO; n];
            fft.process(&x, &mut y);
            let r = naive_dft(&x);
            let tol = 1e-4 * (n as f32).sqrt().max(1.0);
            for k in 0..n {
                assert!((y[k].re - r[k].re).abs() < tol, "n={n} k={k}");
                assert!((y[k].im - r[k].im).abs() < tol, "n={n} k={k}");
            }
        }
    }

    #[test]
    fn rejects_unsupported_lengths() {
        assert!(ComplexFft::new(7).is_err());
        assert!(ComplexFft::new(0).is_err());
        assert!(RealFft::new(14).is_err());
        assert!(RealFft::new(9).is_err());
    }

    #[test]
    fn real_fft_matches_naive_dft() {
        for &n in &[2usize, 4, 6, 10, 16, 120, 960] {
            let mut fft = RealFft::new(n).expect("supported");
            let x = pseudo_random(n, 7);
            let xc: Vec<Complex> = x.iter().map(|&v| Complex::new(v, 0.0)).collect();
            let r = naive_dft(&xc);
            let mut y = vec![Complex::ZERO; n / 2 + 1];
            fft.forward(&x, &mut y);
            let tol = 1e-4 * (n as f32).sqrt();
            for k in 0..=n / 2 {
                assert!((y[k].re - r[k].re).abs() < tol, "n={n} k={k}");
                assert!((y[k].im - r[k].im).abs() < tol, "n={n} k={k}");
            }
        }
    }

    #[test]
    fn real_fft_round_trip() {
        let n = 960;
        let mut fft = RealFft::new(n).expect("supported");
        let x = pseudo_random(n, 99);
        let mut spec = vec![Complex::ZERO; n / 2 + 1];
        let mut back = vec![0.0f32; n];
        fft.forward(&x, &mut spec);
        fft.inverse(&spec, &mut back);
        for i in 0..n {
            assert!((x[i] - back[i]).abs() < 1e-5, "i={i}");
        }
    }
}
