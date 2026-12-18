//! Network layers with PyTorch-compatible semantics, evaluated one frame
//! at a time. All buffers are allocated at construction.

use crate::simd::Kernels;

/// Logistic sigmoid.
#[inline]
pub fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + (-x).exp())
}

/// In-place ReLU.
#[inline]
pub fn relu(x: &mut [f32]) {
    for v in x {
        if *v < 0.0 {
            *v = 0.0;
        }
    }
}

/// Fully connected layer, `y = W x + b` (PyTorch `nn.Linear`, weight
/// `[out, in]` row-major).
#[derive(Clone, Debug)]
pub struct Linear {
    pub weight: Vec<f32>,
    pub bias: Vec<f32>,
    pub inputs: usize,
    pub outputs: usize,
}

impl Linear {
    pub fn new(weight: Vec<f32>, bias: Vec<f32>, inputs: usize, outputs: usize) -> Self {
        assert_eq!(weight.len(), inputs * outputs, "linear weight shape");
        assert_eq!(bias.len(), outputs, "linear bias shape");
        Self {
            weight,
            bias,
            inputs,
            outputs,
        }
    }

    #[inline]
    pub fn forward(&self, k: &Kernels, x: &[f32], y: &mut [f32]) {
        y[..self.outputs].copy_from_slice(&self.bias);
        k.matvec_acc(&self.weight, self.outputs, self.inputs, x, y);
    }
}

/// Single-layer GRU with PyTorch gate layout `(r, z, n)`:
///
/// ```text
/// r  = σ(W_ir x + b_ir + W_hr h + b_hr)
/// z  = σ(W_iz x + b_iz + W_hz h + b_hz)
/// n  = tanh(W_in x + b_in + r ⊙ (W_hn h + b_hn))
/// h' = (1 − z) ⊙ n + z ⊙ h
/// ```
#[derive(Clone, Debug)]
pub struct Gru {
    w_ih: Vec<f32>,
    w_hh: Vec<f32>,
    b_ih: Vec<f32>,
    b_hh: Vec<f32>,
    inputs: usize,
    hidden: usize,
    h: Vec<f32>,
    gi: Vec<f32>,
    gh: Vec<f32>,
}

impl Gru {
    pub fn new(
        w_ih: Vec<f32>,
        w_hh: Vec<f32>,
        b_ih: Vec<f32>,
        b_hh: Vec<f32>,
        inputs: usize,
        hidden: usize,
    ) -> Self {
        assert_eq!(w_ih.len(), 3 * hidden * inputs, "gru weight_ih shape");
        assert_eq!(w_hh.len(), 3 * hidden * hidden, "gru weight_hh shape");
        assert_eq!(b_ih.len(), 3 * hidden, "gru bias_ih shape");
        assert_eq!(b_hh.len(), 3 * hidden, "gru bias_hh shape");
        Self {
            w_ih,
            w_hh,
            b_ih,
            b_hh,
            inputs,
            hidden,
            h: vec![0.0; hidden],
            gi: vec![0.0; 3 * hidden],
            gh: vec![0.0; 3 * hidden],
        }
    }

    pub fn hidden_size(&self) -> usize {
        self.hidden
    }

    /// Current hidden state (the output of the last step).
    pub fn state(&self) -> &[f32] {
        &self.h
    }

    pub fn reset(&mut self) {
        self.h.fill(0.0);
    }

    /// Advance one step; the new hidden state is returned.
    pub fn step(&mut self, k: &Kernels, x: &[f32]) -> &[f32] {
        let hn = self.hidden;
        self.gi.copy_from_slice(&self.b_ih);
        self.gh.copy_from_slice(&self.b_hh);
        k.matvec_acc(&self.w_ih, 3 * hn, self.inputs, x, &mut self.gi);
        k.matvec_acc(&self.w_hh, 3 * hn, hn, &self.h, &mut self.gh);
        for j in 0..hn {
            let r = sigmoid(self.gi[j] + self.gh[j]);
            let z = sigmoid(self.gi[hn + j] + self.gh[hn + j]);
            let n = (self.gi[2 * hn + j] + r * self.gh[2 * hn + j]).tanh();
            self.h[j] = (1.0 - z) * n + z * self.h[j];
        }
        &self.h
    }
}

/// 2-D convolution over (time, frequency), causal in time, "same"-padded
/// (by `kf / 2`) and optionally strided in frequency — PyTorch
/// `nn.Conv2d(cin, cout, (kt, kf), stride=(1, sf), padding=(0, kf // 2))`
/// applied after left-padding time by `kt - 1` zero frames.
///
/// Evaluated per frame as im2col + mat-vec, reusing the SIMD kernels.
#[derive(Clone, Debug)]
pub struct CausalConv2d {
    weight: Vec<f32>, // [cout, cin, kt, kf]
    bias: Vec<f32>,
    cin: usize,
    cout: usize,
    kt: usize,
    kf: usize,
    stride: usize,
    f_in: usize,
    f_out: usize,
    /// Last `kt` input frames, oldest first, each `[cin, f_in]`.
    history: Vec<f32>,
    /// im2col column for one output frequency: `[cin, kt, kf]`.
    col: Vec<f32>,
    out_col: Vec<f32>,
}

impl CausalConv2d {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        weight: Vec<f32>,
        bias: Vec<f32>,
        cin: usize,
        cout: usize,
        kt: usize,
        kf: usize,
        stride: usize,
        f_in: usize,
    ) -> Self {
        assert_eq!(weight.len(), cout * cin * kt * kf, "conv weight shape");
        assert_eq!(bias.len(), cout, "conv bias shape");
        assert!(kt >= 1 && kf % 2 == 1 && stride >= 1);
        let f_out = (f_in + 2 * (kf / 2) - kf) / stride + 1;
        Self {
            weight,
            bias,
            cin,
            cout,
            kt,
            kf,
            stride,
            f_in,
            f_out,
            history: vec![0.0; kt * cin * f_in],
            col: vec![0.0; cin * kt * kf],
            out_col: vec![0.0; cout],
        }
    }

    pub fn out_freqs(&self) -> usize {
        self.f_out
    }

    pub fn out_len(&self) -> usize {
        self.cout * self.f_out
    }

    pub fn reset(&mut self) {
        self.history.fill(0.0);
    }

    /// `x`: `[cin, f_in]` for the current frame. `y`: `[cout, f_out]`.
    pub fn forward(&mut self, k: &Kernels, x: &[f32], y: &mut [f32]) {
        let frame = self.cin * self.f_in;
        // Shift history and append the new frame.
        self.history.copy_within(frame.., 0);
        let last = (self.kt - 1) * frame;
        self.history[last..last + frame].copy_from_slice(&x[..frame]);

        let pad = (self.kf / 2) as isize;
        for fo in 0..self.f_out {
            let mut idx = 0;
            for ci in 0..self.cin {
                for t in 0..self.kt {
                    let base = t * frame + ci * self.f_in;
                    for df in 0..self.kf {
                        let fi = (fo * self.stride) as isize + df as isize - pad;
                        self.col[idx] = if fi >= 0 && (fi as usize) < self.f_in {
                            self.history[base + fi as usize]
                        } else {
                            0.0
                        };
                        idx += 1;
                    }
                }
            }
            self.out_col.copy_from_slice(&self.bias);
            k.matvec_acc(
                &self.weight,
                self.cout,
                self.cin * self.kt * self.kf,
                &self.col,
                &mut self.out_col,
            );
            for co in 0..self.cout {
                y[co * self.f_out + fo] = self.out_col[co];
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
                ((s >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 0.5
            })
            .collect()
    }

    #[test]
    fn linear_matches_manual() {
        let w = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
        let l = Linear::new(w, vec![0.5, -0.5], 3, 2);
        let mut y = [0.0f32; 2];
        l.forward(&Kernels::detect(), &[1.0, 0.0, -1.0], &mut y);
        assert_eq!(y, [-1.5, -2.5]);
    }

    /// Straightforward f64 GRU used as the reference.
    fn gru_ref(
        w_ih: &[f32],
        w_hh: &[f32],
        b_ih: &[f32],
        b_hh: &[f32],
        i: usize,
        hn: usize,
        xs: &[Vec<f32>],
    ) -> Vec<Vec<f64>> {
        let mut h = vec![0.0f64; hn];
        let mut out = Vec::new();
        let sig = |x: f64| 1.0 / (1.0 + (-x).exp());
        for x in xs {
            let gi: Vec<f64> = (0..3 * hn)
                .map(|r| {
                    b_ih[r] as f64
                        + (0..i)
                            .map(|c| w_ih[r * i + c] as f64 * x[c] as f64)
                            .sum::<f64>()
                })
                .collect();
            let gh: Vec<f64> = (0..3 * hn)
                .map(|r| {
                    b_hh[r] as f64 + (0..hn).map(|c| w_hh[r * hn + c] as f64 * h[c]).sum::<f64>()
                })
                .collect();
            let mut nh = vec![0.0; hn];
            for j in 0..hn {
                let r = sig(gi[j] + gh[j]);
                let z = sig(gi[hn + j] + gh[hn + j]);
                let n = (gi[2 * hn + j] + r * gh[2 * hn + j]).tanh();
                nh[j] = (1.0 - z) * n + z * h[j];
            }
            h = nh;
            out.push(h.clone());
        }
        out
    }

    #[test]
    fn gru_matches_reference_over_time() {
        let (i, hn) = (12, 10);
        let w_ih = rand_vec(3 * hn * i, 1);
        let w_hh = rand_vec(3 * hn * hn, 2);
        let b_ih = rand_vec(3 * hn, 3);
        let b_hh = rand_vec(3 * hn, 4);
        let xs: Vec<Vec<f32>> = (0..50).map(|t| rand_vec(i, 100 + t)).collect();
        let want = gru_ref(&w_ih, &w_hh, &b_ih, &b_hh, i, hn, &xs);
        let mut g = Gru::new(w_ih, w_hh, b_ih, b_hh, i, hn);
        let k = Kernels::detect();
        for (x, w) in xs.iter().zip(&want) {
            let h = g.step(&k, x).to_vec();
            for (a, b) in h.iter().zip(w) {
                assert!((*a as f64 - b).abs() < 1e-5, "{a} vs {b}");
            }
        }
        g.reset();
        assert!(g.state().iter().all(|&v| v == 0.0));
    }

    /// Direct (non-streaming) conv over a whole sequence, f64.
    #[allow(clippy::too_many_arguments)]
    fn conv_ref(
        w: &[f32],
        b: &[f32],
        cin: usize,
        cout: usize,
        kt: usize,
        kf: usize,
        s: usize,
        f_in: usize,
        xs: &[Vec<f32>],
    ) -> Vec<Vec<f64>> {
        let f_out = (f_in + 2 * (kf / 2) - kf) / s + 1;
        let pad = (kf / 2) as isize;
        (0..xs.len())
            .map(|t| {
                let mut y = vec![0.0f64; cout * f_out];
                for co in 0..cout {
                    for fo in 0..f_out {
                        let mut acc = b[co] as f64;
                        for ci in 0..cin {
                            for dt in 0..kt {
                                // dt = kt-1 is the current frame.
                                let tt = t as isize - (kt - 1 - dt) as isize;
                                if tt < 0 {
                                    continue;
                                }
                                for df in 0..kf {
                                    let fi = (fo * s) as isize + df as isize - pad;
                                    if fi < 0 || fi as usize >= f_in {
                                        continue;
                                    }
                                    acc += w[((co * cin + ci) * kt + dt) * kf + df] as f64
                                        * xs[tt as usize][ci * f_in + fi as usize] as f64;
                                }
                            }
                        }
                        y[co * f_out + fo] = acc;
                    }
                }
                y
            })
            .collect()
    }

    #[test]
    fn causal_conv_matches_reference() {
        for &(cin, cout, kt, kf, s, f_in) in &[
            (1, 4, 2, 3, 1, 32),
            (4, 6, 1, 3, 2, 16),
            (2, 5, 2, 3, 2, 96),
            (3, 3, 3, 5, 1, 9),
        ] {
            let w = rand_vec(cout * cin * kt * kf, 7);
            let b = rand_vec(cout, 8);
            let xs: Vec<Vec<f32>> = (0..6).map(|t| rand_vec(cin * f_in, 50 + t)).collect();
            let want = conv_ref(&w, &b, cin, cout, kt, kf, s, f_in, &xs);
            let mut c = CausalConv2d::new(w, b, cin, cout, kt, kf, s, f_in);
            let k = Kernels::detect();
            let mut y = vec![0.0f32; c.out_len()];
            for (x, wy) in xs.iter().zip(&want) {
                c.forward(&k, x, &mut y);
                for (a, e) in y.iter().zip(wy) {
                    assert!((*a as f64 - e).abs() < 1e-5, "{a} vs {e}");
                }
            }
        }
    }

    #[test]
    fn activations() {
        assert!((sigmoid(0.0) - 0.5).abs() < 1e-7);
        assert!(sigmoid(-100.0) >= 0.0 && sigmoid(100.0) <= 1.0);
        let mut v = [-1.0, 0.0, 2.0];
        relu(&mut v);
        assert_eq!(v, [0.0, 0.0, 2.0]);
    }
}
