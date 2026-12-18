//! The noise suppressor at the heart of the chain: the HushNet neural model
//! (full or lite), or the classic filters when no model is available.
//!
//! Strength modes are post-processing of the same model, never separate
//! models:
//!
//! | Mode | Model attenuation limit | Noise-gate floor | Echo-removal floor |
//! |---|---|---|---|
//! | Light | 12 dB | −6 dB | −6 dB |
//! | Balanced | 30 dB | −15 dB | −10 dB |
//! | Max | none | −30 dB | −15 dB |

use crate::consts::{FFT_SIZE, FRAME_SIZE, NUM_BINS, SAMPLE_RATE};
use crate::dsp::clicks::ClickReducer;
use crate::dsp::complex::{as_interleaved_mut, Complex};
use crate::dsp::hum::HumRemover;
use crate::dsp::omlsa::OmLsa;
use crate::dsp::strength::Strength;
use hushwave_model::{HushNet, ModelConfig, Weights, WeightsError};
use std::fmt;
use std::path::Path;

/// Per-mode parameters of the post-processing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModeParams {
    /// Largest suppression the model may apply, in dB (`None` = no limit).
    pub attenuation_limit_db: Option<f32>,
    /// Noise-gate attenuation when no voice is detected, in dB (≤ 0).
    pub gate_floor_db: f32,
    /// Strongest attenuation of the echo-removal stage, in dB (≤ 0).
    pub dereverb_floor_db: f32,
    /// How far other people's voices are turned down, in dB (≤ 0).
    pub focus_floor_db: f32,
}

impl Strength {
    /// Post-processing parameters of this mode.
    pub fn mode_params(self) -> ModeParams {
        match self {
            Strength::Light => ModeParams {
                attenuation_limit_db: Some(12.0),
                gate_floor_db: -6.0,
                dereverb_floor_db: -6.0,
                focus_floor_db: -12.0,
            },
            Strength::Balanced => ModeParams {
                attenuation_limit_db: Some(30.0),
                gate_floor_db: -15.0,
                dereverb_floor_db: -10.0,
                focus_floor_db: -20.0,
            },
            Strength::Max => ModeParams {
                attenuation_limit_db: None,
                gate_floor_db: -30.0,
                dereverb_floor_db: -15.0,
                focus_floor_db: -30.0,
            },
        }
    }
}

/// Which suppressor is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(u32)]
pub enum SuppressorKind {
    /// Classic filters: hum, clicks, steady noise (no model available).
    #[default]
    Dsp = 0,
    /// HushNet, full size.
    NeuralFull = 1,
    /// HushNet lite, for weak CPUs.
    NeuralLite = 2,
}

impl SuppressorKind {
    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => SuppressorKind::NeuralFull,
            2 => SuppressorKind::NeuralLite,
            _ => SuppressorKind::Dsp,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            SuppressorKind::Dsp => "classic DSP",
            SuppressorKind::NeuralFull => "HushNet",
            SuppressorKind::NeuralLite => "HushNet lite",
        }
    }
}

/// Errors while loading a model for the engine.
#[derive(Debug, Clone, PartialEq)]
pub enum ModelError {
    /// The file could not be read or parsed.
    Weights(WeightsError),
    /// The model was built for different STFT / sample-rate settings.
    Incompatible(String),
}

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ModelError::Weights(e) => write!(f, "{e}"),
            ModelError::Incompatible(m) => write!(f, "model does not fit this engine: {m}"),
        }
    }
}

impl std::error::Error for ModelError {}

impl From<WeightsError> for ModelError {
    fn from(e: WeightsError) -> Self {
        ModelError::Weights(e)
    }
}

/// Check that a model works on the engine's spectrum.
pub fn check_compatible(cfg: &ModelConfig) -> Result<(), ModelError> {
    if cfg.sample_rate != SAMPLE_RATE || cfg.fft_size != FFT_SIZE || cfg.hop != FRAME_SIZE {
        return Err(ModelError::Incompatible(format!(
            "{} Hz, FFT {}, hop {} (engine: {} Hz, FFT {}, hop {})",
            cfg.sample_rate, cfg.fft_size, cfg.hop, SAMPLE_RATE, FFT_SIZE, FRAME_SIZE
        )));
    }
    if cfg.num_bins() != NUM_BINS || cfg.nb_df > NUM_BINS {
        return Err(ModelError::Incompatible(format!(
            "{} bins, {} deep-filter bins",
            cfg.num_bins(),
            cfg.nb_df
        )));
    }
    Ok(())
}

/// Size class of a model, from its configuration.
pub fn kind_of(cfg: &ModelConfig) -> SuppressorKind {
    if cfg.hidden >= 256 {
        SuppressorKind::NeuralFull
    } else {
        SuppressorKind::NeuralLite
    }
}

/// A loaded, engine-compatible network.
pub struct NeuralModel {
    net: Box<HushNet>,
    kind: SuppressorKind,
}

impl NeuralModel {
    /// Build from parsed weights.
    pub fn from_weights(w: Weights) -> Result<Self, ModelError> {
        check_compatible(&w.config)?;
        let kind = kind_of(&w.config);
        let net = HushNet::new(w)?;
        Ok(Self {
            net: Box::new(net),
            kind,
        })
    }

    /// Load a `.hwnn` file.
    pub fn load(path: &Path) -> Result<Self, ModelError> {
        Self::from_weights(Weights::from_file(path)?)
    }

    pub fn kind(&self) -> SuppressorKind {
        self.kind
    }

    pub fn net(&self) -> &HushNet {
        &self.net
    }

    pub fn net_mut(&mut self) -> &mut HushNet {
        &mut self.net
    }
}

/// The classic (non-neural) noise suppression: hum remover, click reducer
/// and OM-LSA filter.
pub struct ClassicSuppressor {
    hum: HumRemover,
    clicks: ClickReducer,
    filter: OmLsa,
    speech: f32,
}

impl ClassicSuppressor {
    pub fn new(strength: Strength) -> Self {
        Self {
            hum: HumRemover::new(),
            clicks: ClickReducer::new(strength.click_floor_db()),
            filter: OmLsa::new(strength),
            speech: 0.0,
        }
    }

    fn set_strength(&mut self, strength: Strength) {
        self.clicks.set_floor_db(strength.click_floor_db());
        self.filter.set_strength(strength);
    }

    fn reset(&mut self) {
        self.hum.reset();
        self.clicks.reset();
        self.filter.reset();
        self.speech = 0.0;
    }

    fn prepare(&mut self, frame: &mut [f32]) {
        self.hum.process(frame, self.speech);
        self.clicks.analyze(frame);
    }

    fn process(&mut self, spectrum: &mut [Complex]) -> f32 {
        let click = self.clicks.process(spectrum);
        // A click never counts as the start of speech, so it cannot open
        // the noise gate.
        self.filter.process(spectrum, click);
        self.speech = self.filter.speech_probability();
        self.speech
    }
}

/// The suppressor used by the frame processor.
pub enum Suppressor {
    Neural(NeuralModel),
    Dsp(Box<ClassicSuppressor>),
}

impl Suppressor {
    /// The classic noise suppression.
    pub fn dsp(strength: Strength) -> Self {
        Suppressor::Dsp(Box::new(ClassicSuppressor::new(strength)))
    }

    /// The neural model, set up for `strength`.
    pub fn neural(mut model: NeuralModel, strength: Strength) -> Self {
        model
            .net
            .set_attenuation_limit_db(strength.mode_params().attenuation_limit_db);
        Suppressor::Neural(model)
    }

    pub fn kind(&self) -> SuppressorKind {
        match self {
            Suppressor::Neural(m) => m.kind,
            Suppressor::Dsp(_) => SuppressorKind::Dsp,
        }
    }

    /// Change the mode. Never allocates.
    pub fn set_strength(&mut self, strength: Strength) {
        match self {
            Suppressor::Neural(m) => m
                .net
                .set_attenuation_limit_db(strength.mode_params().attenuation_limit_db),
            Suppressor::Dsp(w) => w.set_strength(strength),
        }
    }

    /// Clear all signal state.
    pub fn reset(&mut self) {
        match self {
            Suppressor::Neural(m) => m.net.reset(),
            Suppressor::Dsp(w) => w.reset(),
        }
    }

    /// Work on the newest `FRAME_SIZE` samples before they enter the STFT.
    /// Call once per frame, before [`Suppressor::process`].
    pub fn prepare(&mut self, frame: &mut [f32]) {
        if let Suppressor::Dsp(w) = self {
            w.prepare(frame);
        }
    }

    /// Suppress noise in `spectrum` (the engine STFT's `NUM_BINS` bins) in
    /// place. Returns the voice-activity probability of the frame.
    pub fn process(&mut self, spectrum: &mut [Complex]) -> f32 {
        if spectrum.len() != NUM_BINS {
            return 0.0;
        }
        match self {
            Suppressor::Neural(m) => {
                let vad = m.net.process(as_interleaved_mut(spectrum)).vad;
                // A broken model must never produce garbage: silence the
                // frame instead (NaN compares false everywhere).
                if !vad.is_finite()
                    || spectrum
                        .iter()
                        .any(|c| !(c.re.is_finite() && c.im.is_finite()))
                {
                    spectrum.fill(Complex::ZERO);
                    m.net.reset();
                    return 0.0;
                }
                vad
            }
            Suppressor::Dsp(w) => w.process(spectrum),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The pipeline smoke-test model (not a real denoiser, but a valid lite
    /// network with the engine's STFT settings).
    pub(crate) const SMOKE_MODEL: &[u8] = include_bytes!("../../model/tests/data/smoke-lite.hwnn");

    pub(crate) fn smoke_model() -> NeuralModel {
        NeuralModel::from_weights(Weights::from_bytes(SMOKE_MODEL).expect("parses"))
            .expect("compatible")
    }

    #[test]
    fn smoke_model_is_lite_and_compatible() {
        let m = smoke_model();
        assert_eq!(m.kind(), SuppressorKind::NeuralLite);
    }

    #[test]
    fn rejects_other_stft_settings() {
        let mut w = Weights::from_bytes(SMOKE_MODEL).expect("parses");
        w.config.hop = 256;
        assert!(matches!(
            NeuralModel::from_weights(w),
            Err(ModelError::Incompatible(_))
        ));
    }

    #[test]
    fn modes_get_stronger() {
        let (l, b, m) = (
            Strength::Light.mode_params(),
            Strength::Balanced.mode_params(),
            Strength::Max.mode_params(),
        );
        assert!(l.attenuation_limit_db < b.attenuation_limit_db);
        assert_eq!(m.attenuation_limit_db, None);
        assert!(l.gate_floor_db > b.gate_floor_db && b.gate_floor_db > m.gate_floor_db);
        assert!(
            l.dereverb_floor_db > b.dereverb_floor_db && b.dereverb_floor_db > m.dereverb_floor_db
        );
    }

    #[test]
    fn neural_output_is_finite_and_respects_light_limit() {
        let mut s = Suppressor::neural(smoke_model(), Strength::Light);
        let floor = 10f32.powf(-12.0 / 20.0);
        let mut seed = 7u32;
        for _ in 0..50 {
            let noisy: Vec<Complex> = (0..NUM_BINS)
                .map(|_| {
                    let mut r = || {
                        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        ((seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 20.0
                    };
                    Complex::new(r(), r())
                })
                .collect();
            let mut spec = noisy.clone();
            let vad = s.process(&mut spec);
            assert!((0.0..=1.0).contains(&vad));
            assert!(spec.iter().all(|c| c.re.is_finite() && c.im.is_finite()));
            // Above the deep-filter bins the output is floor·X + (1−floor)·g·X
            // with 0 ≤ g ≤ 1, so it never drops below floor·|X|.
            let nd = 96;
            for (y, x) in spec[nd..].iter().zip(&noisy[nd..]) {
                assert!(y.norm_sqr().sqrt() >= floor * x.norm_sqr().sqrt() * 0.999);
            }
        }
    }
}
