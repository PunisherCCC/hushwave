//! HushNet v1: streaming inference, one STFT frame at a time.
//!
//! See `docs/model.md` for the architecture. The PyTorch reference is
//! `training/hushnet/model.py`; `hushnet-parity` checks that both agree.

use crate::features::{ErbFeatures, SpecFeatures};
use crate::layers::{relu, sigmoid, CausalConv2d, Gru, Linear};
use crate::simd::{Isa, Kernels};
use crate::weights::{ModelConfig, Weights, WeightsError};

/// Per-frame results besides the enhanced spectrum.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameOutput {
    /// Probability that the frame contains speech.
    pub vad: f32,
}

/// The network with all of its streaming state.
pub struct HushNet {
    cfg: ModelConfig,
    k: Kernels,
    erb_feat: ErbFeatures,
    spec_feat: SpecFeatures,
    erb_conv: [CausalConv2d; 4],
    df_conv: [CausalConv2d; 2],
    erb_fc: Linear,
    df_fc: Linear,
    enc_gru: Gru,
    erb_out: Linear,
    vad_out: Linear,
    df_gru: Gru,
    df_out: Linear,
    // Scratch.
    erb_in: Vec<f32>,
    df_in: Vec<f32>,
    erb_buf: [Vec<f32>; 4],
    df_buf: [Vec<f32>; 2],
    erb_emb: Vec<f32>,
    df_emb: Vec<f32>,
    h1: Vec<f32>,
    gains: Vec<f32>,
    bin_gains: Vec<f32>,
    coefs: Vec<f32>,
    vad: [f32; 1],
    /// Last `df_order` noisy frames of the deep-filter bins, newest first,
    /// each `[nb_df][re, im]`.
    df_hist: Vec<f32>,
    df_hist_head: usize,
    atten_floor: f32,
    /// Copy of the noisy input, used only with an attenuation limit.
    noisy: Vec<f32>,
}

/// Parameter count of HushNet v1 for a configuration.
pub fn param_count(c: &ModelConfig) -> usize {
    let (ch, h, ne, nd, o) = (c.conv_ch, c.hidden, c.nb_erb, c.nb_df, c.df_order);
    let conv = |cin: usize, kt: usize| ch * cin * kt * 3 + ch;
    let lin = |i: usize, o: usize| i * o + o;
    let gru = |i: usize| 3 * h * i + 3 * h * h + 6 * h;
    conv(1, 2)
        + 3 * conv(ch, 1)
        + conv(2, 2)
        + conv(ch, 1)
        + lin(ch * ne / 4, h)
        + lin(ch * nd / 2, h)
        + 2 * gru(h)
        + lin(h, ne)
        + lin(h, 1)
        + lin(h, nd * o * 2)
}

fn conv(
    w: &mut Weights,
    name: &str,
    cin: usize,
    cout: usize,
    kt: usize,
    stride: usize,
    f_in: usize,
) -> Result<CausalConv2d, WeightsError> {
    let weight = w.take(&format!("{name}.weight"), &[cout, cin, kt, 3])?;
    let bias = w.take(&format!("{name}.bias"), &[cout])?;
    Ok(CausalConv2d::new(
        weight, bias, cin, cout, kt, 3, stride, f_in,
    ))
}

fn linear(
    w: &mut Weights,
    name: &str,
    inputs: usize,
    outputs: usize,
) -> Result<Linear, WeightsError> {
    let weight = w.take(&format!("{name}.weight"), &[outputs, inputs])?;
    let bias = w.take(&format!("{name}.bias"), &[outputs])?;
    Ok(Linear::new(weight, bias, inputs, outputs))
}

fn gru(w: &mut Weights, name: &str, inputs: usize, hidden: usize) -> Result<Gru, WeightsError> {
    let w_ih = w.take(&format!("{name}.weight_ih_l0"), &[3 * hidden, inputs])?;
    let w_hh = w.take(&format!("{name}.weight_hh_l0"), &[3 * hidden, hidden])?;
    let b_ih = w.take(&format!("{name}.bias_ih_l0"), &[3 * hidden])?;
    let b_hh = w.take(&format!("{name}.bias_hh_l0"), &[3 * hidden])?;
    Ok(Gru::new(w_ih, w_hh, b_ih, b_hh, inputs, hidden))
}

impl HushNet {
    /// Build the network from parsed weights using the best SIMD kernels.
    pub fn new(weights: Weights) -> Result<Self, WeightsError> {
        Self::with_kernels(weights, Kernels::detect())
    }

    /// Build the network with a specific kernel set (tests, benchmarks).
    pub fn with_kernels(mut w: Weights, k: Kernels) -> Result<Self, WeightsError> {
        let cfg = w.config.clone();
        let (c, h, ne, nd) = (cfg.conv_ch, cfg.hidden, cfg.nb_erb, cfg.nb_df);
        let erb_conv = [
            conv(&mut w, "enc.erb_conv0", 1, c, 2, 1, ne)?,
            conv(&mut w, "enc.erb_conv1", c, c, 1, 2, ne)?,
            conv(&mut w, "enc.erb_conv2", c, c, 1, 2, ne / 2)?,
            conv(&mut w, "enc.erb_conv3", c, c, 1, 1, ne / 4)?,
        ];
        let df_conv = [
            conv(&mut w, "enc.df_conv0", 2, c, 2, 1, nd)?,
            conv(&mut w, "enc.df_conv1", c, c, 1, 2, nd)?,
        ];
        let erb_fc = linear(&mut w, "enc.erb_fc", c * (ne / 4), h)?;
        let df_fc = linear(&mut w, "enc.df_fc", c * (nd / 2), h)?;
        let enc_gru = gru(&mut w, "enc.gru", h, h)?;
        let erb_out = linear(&mut w, "erb_dec.out", h, ne)?;
        let vad_out = linear(&mut w, "vad.out", h, 1)?;
        let df_gru = gru(&mut w, "df_dec.gru", h, h)?;
        let df_out = linear(&mut w, "df_dec.out", h, nd * cfg.df_order * 2)?;
        let rest = w.remaining();
        if !rest.is_empty() {
            return Err(WeightsError::Invalid(format!(
                "unexpected tensors: {}",
                rest.join(", ")
            )));
        }

        let erb_buf = [
            vec![0.0; erb_conv[0].out_len()],
            vec![0.0; erb_conv[1].out_len()],
            vec![0.0; erb_conv[2].out_len()],
            vec![0.0; erb_conv[3].out_len()],
        ];
        let df_buf = [
            vec![0.0; df_conv[0].out_len()],
            vec![0.0; df_conv[1].out_len()],
        ];
        Ok(Self {
            erb_feat: ErbFeatures::new(
                cfg.erb_widths.clone(),
                cfg.norm_alpha,
                cfg.feat_scale,
                cfg.erb_mean_init.clone(),
            ),
            spec_feat: SpecFeatures::new(
                nd,
                cfg.norm_alpha,
                cfg.feat_scale,
                cfg.unit_norm_init.clone(),
            ),
            erb_conv,
            df_conv,
            erb_fc,
            df_fc,
            enc_gru,
            erb_out,
            vad_out,
            df_gru,
            df_out,
            erb_in: vec![0.0; ne],
            df_in: vec![0.0; 2 * nd],
            erb_buf,
            df_buf,
            erb_emb: vec![0.0; h],
            df_emb: vec![0.0; h],
            h1: vec![0.0; h],
            gains: vec![0.0; ne],
            bin_gains: vec![0.0; cfg.num_bins()],
            coefs: vec![0.0; nd * cfg.df_order * 2],
            vad: [0.0],
            df_hist: vec![0.0; cfg.df_order * nd * 2],
            df_hist_head: 0,
            atten_floor: 0.0,
            noisy: vec![0.0; 2 * cfg.num_bins()],
            k,
            cfg,
        })
    }

    pub fn config(&self) -> &ModelConfig {
        &self.cfg
    }

    pub fn isa(&self) -> Isa {
        self.k.isa()
    }

    /// Number of spectrum bins expected by [`process`](Self::process).
    pub fn num_bins(&self) -> usize {
        self.cfg.num_bins()
    }

    /// Number of parameters (from the configuration).
    pub fn num_params(&self) -> usize {
        param_count(&self.cfg)
    }

    /// Limit the suppression to `db` dB (mixing back `10^(-db/20)` of the
    /// noisy input); `None` or infinity disables the limit. Used for the
    /// Light / Balanced / Max modes.
    pub fn set_attenuation_limit_db(&mut self, db: Option<f32>) {
        self.atten_floor = match db {
            Some(d) if d.is_finite() && d >= 0.0 => 10f32.powf(-d / 20.0),
            _ => 0.0,
        };
    }

    /// Clear all recurrent and normalisation state.
    pub fn reset(&mut self) {
        self.erb_feat.reset();
        self.spec_feat.reset();
        for c in &mut self.erb_conv {
            c.reset();
        }
        for c in &mut self.df_conv {
            c.reset();
        }
        self.enc_gru.reset();
        self.df_gru.reset();
        self.df_hist.fill(0.0);
        self.df_hist_head = 0;
    }

    /// ERB gains of the last frame.
    pub fn last_gains(&self) -> &[f32] {
        &self.gains
    }

    /// Deep-filter coefficients of the last frame, `[nb_df][order][re, im]`.
    pub fn last_coefs(&self) -> &[f32] {
        &self.coefs
    }

    /// Enhance one frame in place. `spec` is the interleaved complex
    /// spectrum (`2 * num_bins()` floats) of the engine's STFT.
    pub fn process(&mut self, spec: &mut [f32]) -> FrameOutput {
        let bins = self.cfg.num_bins();
        if spec.len() < 2 * bins {
            return FrameOutput::default();
        }
        let (nd, order) = (self.cfg.nb_df, self.cfg.df_order);
        let k = self.k;
        let floor = self.atten_floor;
        if floor > 0.0 {
            self.noisy.copy_from_slice(&spec[..2 * bins]);
        }

        // Remember the noisy low bins for the deep filter.
        self.df_hist_head = (self.df_hist_head + order - 1) % order;
        let slot = self.df_hist_head * nd * 2;
        self.df_hist[slot..slot + nd * 2].copy_from_slice(&spec[..nd * 2]);

        // Features.
        self.erb_feat.compute(spec, &mut self.erb_in);
        self.spec_feat.compute(spec, &mut self.df_in);

        // ERB encoder.
        let [b0, b1, b2, b3] = &mut self.erb_buf;
        self.erb_conv[0].forward(&k, &self.erb_in, b0);
        relu(b0);
        self.erb_conv[1].forward(&k, b0, b1);
        relu(b1);
        self.erb_conv[2].forward(&k, b1, b2);
        relu(b2);
        self.erb_conv[3].forward(&k, b2, b3);
        relu(b3);
        self.erb_fc.forward(&k, b3, &mut self.erb_emb);
        relu(&mut self.erb_emb);

        // Deep-filter encoder.
        let [d0, d1] = &mut self.df_buf;
        self.df_conv[0].forward(&k, &self.df_in, d0);
        relu(d0);
        self.df_conv[1].forward(&k, d0, d1);
        relu(d1);
        self.df_fc.forward(&k, d1, &mut self.df_emb);
        relu(&mut self.df_emb);

        for (e, d) in self.erb_emb.iter_mut().zip(&self.df_emb) {
            *e += d;
        }
        let h1 = self.enc_gru.step(&k, &self.erb_emb);
        self.h1.copy_from_slice(h1);

        // Heads.
        self.erb_out.forward(&k, &self.h1, &mut self.gains);
        for g in &mut self.gains {
            *g = sigmoid(*g);
        }
        self.vad_out.forward(&k, &self.h1, &mut self.vad);
        let vad = sigmoid(self.vad[0]);
        let h2 = self.df_gru.step(&k, &self.h1);
        self.df_out.forward(&k, h2, &mut self.coefs);
        for c in &mut self.coefs {
            *c = c.tanh();
        }

        // Apply: ERB gains on all bins.
        self.erb_feat.expand(&self.gains, &mut self.bin_gains);
        for b in nd..bins {
            let g = self.bin_gains[b];
            spec[2 * b] *= g;
            spec[2 * b + 1] *= g;
        }
        // Deep filter on the low bins: Y = sum_i C_i * X(t - i).
        for b in 0..nd {
            let (mut yr, mut yi) = (0.0f32, 0.0f32);
            for i in 0..order {
                let h = ((self.df_hist_head + i) % order) * nd * 2 + 2 * b;
                let (xr, xi) = (self.df_hist[h], self.df_hist[h + 1]);
                let c = (b * order + i) * 2;
                let (cr, ci) = (self.coefs[c], self.coefs[c + 1]);
                yr += cr * xr - ci * xi;
                yi += cr * xi + ci * xr;
            }
            spec[2 * b] = yr;
            spec[2 * b + 1] = yi;
        }
        if floor > 0.0 {
            for (y, x) in spec[..2 * bins].iter_mut().zip(&self.noisy) {
                *y = floor * x + (1.0 - floor) * *y;
            }
        }
        FrameOutput { vad }
    }
}
