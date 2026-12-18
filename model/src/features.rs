//! Input features and gain expansion (identical to
//! `training/hushnet/features.py`).
//!
//! * ERB features: band power (mean of `|s X|^2` over the band's bins) in
//!   dB, normalised by a running mean: `m = a m + (1-a) x; f = (x - m) / 40`.
//! * Complex features for the deep-filter bins: `s X / sqrt(u)` with the
//!   running mean magnitude `u = a u + (1-a) |s X|`.
//!
//! `s` is the configured `feat_scale`; spectra are interleaved `[re, im]`.

/// Running-normalised ERB band log-power features.
#[derive(Clone, Debug)]
pub struct ErbFeatures {
    widths: Vec<usize>,
    alpha: f32,
    scale: f32,
    mean: Vec<f32>,
    mean_init: Vec<f32>,
}

impl ErbFeatures {
    pub fn new(widths: Vec<usize>, alpha: f32, scale: f32, mean_init: Vec<f32>) -> Self {
        Self {
            widths,
            alpha,
            scale,
            mean: mean_init.clone(),
            mean_init,
        }
    }

    pub fn reset(&mut self) {
        self.mean.copy_from_slice(&self.mean_init);
    }

    /// `spec`: interleaved complex spectrum (`2 * bins`). `out`: `nb_erb`.
    pub fn compute(&mut self, spec: &[f32], out: &mut [f32]) {
        let s2 = self.scale * self.scale;
        let mut k = 0;
        for (b, &w) in self.widths.iter().enumerate() {
            let mut p = 0.0f32;
            for j in k..k + w {
                let (re, im) = (spec[2 * j], spec[2 * j + 1]);
                p += (re * re + im * im) * s2;
            }
            k += w;
            let db = 10.0 * (p / w as f32 + 1e-10).log10();
            let m = self.alpha * self.mean[b] + (1.0 - self.alpha) * db;
            self.mean[b] = m;
            out[b] = (db - m) / 40.0;
        }
    }

    /// Expand per-band gains to per-bin gains.
    pub fn expand(&self, band_gains: &[f32], bin_gains: &mut [f32]) {
        let mut k = 0;
        for (&w, &g) in self.widths.iter().zip(band_gains) {
            bin_gains[k..k + w].fill(g);
            k += w;
        }
    }
}

/// Unit-normalised complex features for the low (deep-filter) bins.
#[derive(Clone, Debug)]
pub struct SpecFeatures {
    nb: usize,
    alpha: f32,
    scale: f32,
    norm: Vec<f32>,
    norm_init: Vec<f32>,
}

impl SpecFeatures {
    pub fn new(nb: usize, alpha: f32, scale: f32, norm_init: Vec<f32>) -> Self {
        Self {
            nb,
            alpha,
            scale,
            norm: norm_init.clone(),
            norm_init,
        }
    }

    pub fn reset(&mut self) {
        self.norm.copy_from_slice(&self.norm_init);
    }

    /// `out`: `[2, nb]` (all real parts, then all imaginary parts) — the
    /// channel layout of the deep-filter encoder's input.
    pub fn compute(&mut self, spec: &[f32], out: &mut [f32]) {
        for k in 0..self.nb {
            let re = spec[2 * k] * self.scale;
            let im = spec[2 * k + 1] * self.scale;
            let mag = (re * re + im * im).sqrt();
            let u = self.alpha * self.norm[k] + (1.0 - self.alpha) * mag;
            self.norm[k] = u;
            let inv = 1.0 / u.sqrt();
            out[k] = re * inv;
            out[self.nb + k] = im * inv;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn erb_features_follow_definition() {
        let widths = vec![2, 3];
        let mut f = ErbFeatures::new(widths, 0.9, 0.5, vec![-60.0, -60.0]);
        // Band 0: bins 0,1 ; band 1: bins 2,3,4.
        let spec = [2.0, 0.0, 0.0, 2.0, 1.0, 1.0, 0.0, 0.0, 1.0, -1.0];
        let mut out = [0.0f32; 2];
        f.compute(&spec, &mut out);
        let p0 = (4.0 * 0.25 + 4.0 * 0.25) / 2.0f32; // 1.0 -> 0 dB
        let db0 = 10.0 * (p0 + 1e-10).log10();
        let m0 = 0.9 * -60.0 + 0.1 * db0;
        assert!((out[0] - (db0 - m0) / 40.0).abs() < 1e-6);
        let p1 = (2.0 * 0.25 + 0.0 + 2.0 * 0.25) / 3.0f32;
        let db1 = 10.0 * (p1 + 1e-10).log10();
        let m1 = 0.9 * -60.0 + 0.1 * db1;
        assert!((out[1] - (db1 - m1) / 40.0).abs() < 1e-6);
        f.reset();
        let mut g = [0.0f32; 5];
        f.expand(&[0.5, 0.25], &mut g);
        assert_eq!(g, [0.5, 0.5, 0.25, 0.25, 0.25]);
    }

    #[test]
    fn spec_features_unit_norm() {
        let mut f = SpecFeatures::new(2, 0.5, 1.0, vec![1.0, 1.0]);
        let spec = [3.0, 4.0, 0.0, 0.0];
        let mut out = [0.0f32; 4];
        f.compute(&spec, &mut out);
        // u0 = 0.5 + 0.5 * 5 = 3
        assert!((out[0] - 3.0 / 3f32.sqrt()).abs() < 1e-6);
        assert!((out[2] - 4.0 / 3f32.sqrt()).abs() < 1e-6);
        assert_eq!(out[1], 0.0);
        assert_eq!(out[3], 0.0);
    }
}
