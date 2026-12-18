//! Finding the model files and choosing between the full and lite model.
//!
//! The spec asks for the lite model when a benchmark shows that the full
//! model would use more than 5 % of the machine. [`select_model`] measures
//! the full model on this CPU (about 50 ms), and the lite one when needed,
//! then [`decide`] picks:
//!
//! 1. the full model if it stays within [`LITE_THRESHOLD_PERCENT`] of the
//!    whole machine and within [`MAX_CORE_LOAD`] of one core;
//! 2. otherwise the lite model, if it stays within `MAX_CORE_LOAD`;
//! 3. otherwise the full model if it at least fits `MAX_CORE_LOAD`
//!    (over the CPU target, but real-time safe);
//! 4. otherwise the classic DSP suppressor.
//!
//! With no model files at all, the DSP suppressor is used.
//!
//! Model files are named `hushnet.hwnn` (full) and `hushnet-lite.hwnn`
//! (lite). They are looked up in `%HUSHWAVE_MODELS%`, next to the
//! executable, in `models\` next to it, and in `models\` one and two levels
//! up (so `target\release\*.exe` finds the repository's `models\`).

use crate::dsp::strength::Strength;
use crate::suppressor::{kind_of, ModelError, NeuralModel, Suppressor, SuppressorKind};
use hushwave_model::Weights;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// File name of the full model.
pub const FULL_MODEL_FILE: &str = "hushnet.hwnn";
/// File name of the lite model.
pub const LITE_MODEL_FILE: &str = "hushnet-lite.hwnn";
/// Use the lite model when the full one would exceed this share of the
/// whole machine, in percent.
pub const LITE_THRESHOLD_PERCENT: f32 = 5.0;
/// Never run a model that needs more than this fraction of one core per
/// frame: the real-time thread needs head-room for scheduling jitter.
pub const MAX_CORE_LOAD: f32 = 0.5;
/// Environment variable naming an extra model folder (searched first).
pub const MODELS_ENV: &str = "HUSHWAVE_MODELS";

/// Model files found on disk.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelFiles {
    pub full: Option<PathBuf>,
    pub lite: Option<PathBuf>,
}

/// Folders searched for model files, most specific first.
pub fn default_model_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(d) = std::env::var_os(MODELS_ENV) {
        dirs.push(PathBuf::from(d));
    }
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    {
        dirs.push(exe_dir.join("models"));
        dirs.push(exe_dir.clone());
        // Development build in target\<profile>: the repository's models. A
        // shipped copy must not pick up files from the folders around it.
        let target = exe_dir.parent().filter(|p| p.ends_with("target"));
        if let Some(repo) = target.and_then(Path::parent) {
            dirs.push(repo.join("models"));
        }
    }
    dirs
}

/// The first `hushnet.hwnn` and `hushnet-lite.hwnn` found in `dirs`.
pub fn find_models(dirs: &[PathBuf]) -> ModelFiles {
    let first = |name: &str| dirs.iter().map(|d| d.join(name)).find(|p| p.is_file());
    ModelFiles {
        full: first(FULL_MODEL_FILE),
        lite: first(LITE_MODEL_FILE),
    }
}

/// Mean processing time of one 10 ms frame as a fraction of one core,
/// measured on synthetic noise (median of 5 runs of 30 frames, after 30
/// warm-up frames, to shrug off preemption).
pub fn measure_core_load(model: &mut NeuralModel) -> f32 {
    let net = model.net_mut();
    let bins = net.num_bins();
    let mut seed = 0x2545_f491u32;
    let input: Vec<f32> = (0..2 * bins * 16)
        .map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 30.0
        })
        .collect();
    let mut spec = vec![0.0f32; 2 * bins];
    let mut frame = 0usize;
    let mut run = |frames: usize| {
        let t = Instant::now();
        for _ in 0..frames {
            let o = (frame % 16) * 2 * bins;
            spec.copy_from_slice(&input[o..o + 2 * bins]);
            std::hint::black_box(net.process(&mut spec));
            frame += 1;
        }
        t.elapsed().as_secs_f64() / frames as f64
    };
    run(30);
    let mut runs: Vec<f64> = (0..5).map(|_| run(30)).collect();
    runs.sort_by(|a, b| a.total_cmp(b));
    net.reset();
    (runs[2] / crate::consts::FRAME_SECONDS) as f32
}

/// Share of the whole machine, in percent, for a per-core load.
pub fn machine_percent(core_load: f32, logical_cpus: usize) -> f32 {
    core_load * 100.0 / logical_cpus.max(1) as f32
}

/// The selection rule (see the module docs). Loads are fractions of one
/// core; `None` means that model is not available.
pub fn decide(full: Option<f32>, lite: Option<f32>, logical_cpus: usize) -> SuppressorKind {
    let fits_core = |l: f32| l <= MAX_CORE_LOAD;
    if let Some(f) = full {
        if fits_core(f) && machine_percent(f, logical_cpus) <= LITE_THRESHOLD_PERCENT {
            return SuppressorKind::NeuralFull;
        }
    }
    if let Some(l) = lite {
        if fits_core(l) {
            return SuppressorKind::NeuralLite;
        }
    }
    match full {
        Some(f) if fits_core(f) => SuppressorKind::NeuralFull,
        _ => SuppressorKind::Dsp,
    }
}

/// Outcome of [`select_model`].
pub struct Selection {
    /// The model to run; `None` = DSP suppressor.
    pub model: Option<NeuralModel>,
    /// File the model came from.
    pub path: Option<PathBuf>,
    /// Measured load of the full / lite model (fraction of one core).
    pub full_core_load: Option<f32>,
    pub lite_core_load: Option<f32>,
    /// Human-readable notes (missing files, load errors, the reason).
    pub notes: Vec<String>,
}

impl Selection {
    pub fn kind(&self) -> SuppressorKind {
        self.model
            .as_ref()
            .map(NeuralModel::kind)
            .unwrap_or(SuppressorKind::Dsp)
    }
}

fn load(path: &Path, expect: SuppressorKind, notes: &mut Vec<String>) -> Option<NeuralModel> {
    let model = Weights::from_file(path)
        .map_err(|e| e.to_string())
        .and_then(|w| {
            if kind_of(&w.config) != expect {
                return Err(format!("is not a {} model", expect.name()));
            }
            NeuralModel::from_weights(w).map_err(|e| e.to_string())
        });
    match model {
        Ok(m) => Some(m),
        Err(e) => {
            notes.push(format!("{}: {e}", path.display()));
            None
        }
    }
}

/// Load, benchmark and choose. Runs on a control thread (allocates, reads
/// files, takes ~50-100 ms).
pub fn select_model(files: &ModelFiles, logical_cpus: usize) -> Selection {
    let mut notes = Vec::new();
    let mut full = files
        .full
        .as_deref()
        .and_then(|p| load(p, SuppressorKind::NeuralFull, &mut notes));
    let full_load = full.as_mut().map(measure_core_load);

    // Only measure the lite model when the full one is not good enough.
    let full_ok = full_load.is_some_and(|l| {
        l <= MAX_CORE_LOAD && machine_percent(l, logical_cpus) <= LITE_THRESHOLD_PERCENT
    });

    let (mut lite, lite_load) = if full_ok {
        (None, None)
    } else {
        let mut lite = files
            .lite
            .as_deref()
            .and_then(|p| load(p, SuppressorKind::NeuralLite, &mut notes));
        let load = lite.as_mut().map(measure_core_load);
        (lite, load)
    };

    let kind = decide(full_load, lite_load, logical_cpus);
    let (model, path) = match kind {
        SuppressorKind::NeuralFull => (full.take(), files.full.clone()),
        SuppressorKind::NeuralLite => (lite.take(), files.lite.clone()),
        SuppressorKind::Dsp => (None, None),
    };
    if files.full.is_none() && files.lite.is_none() {
        notes.push(format!(
            "no model found ({FULL_MODEL_FILE} / {LITE_MODEL_FILE}); using the DSP suppressor"
        ));
    } else if let Some(f) = full_load {
        let pct = machine_percent(f, logical_cpus);
        match kind {
            SuppressorKind::NeuralLite => notes.push(format!(
                "full model needs {pct:.1}% of this machine (> {LITE_THRESHOLD_PERCENT}%): using the lite model"
            )),
            SuppressorKind::NeuralFull if pct > LITE_THRESHOLD_PERCENT => notes.push(format!(
                "full model needs {pct:.1}% of this machine (> {LITE_THRESHOLD_PERCENT}%) and no usable lite model was found"
            )),
            SuppressorKind::Dsp => notes.push(
                "this CPU is too slow for the neural models: using the DSP suppressor".into(),
            ),
            _ => {}
        }
    }
    Selection {
        model,
        path,
        full_core_load: full_load,
        lite_core_load: lite_load,
        notes,
    }
}

/// Which suppressor the engine should run.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ModelChoice {
    /// Find `hushnet.hwnn` / `hushnet-lite.hwnn` and pick by a CPU
    /// benchmark ([`select_model`]); DSP if none is usable.
    #[default]
    Auto,
    /// This model file (an error if it cannot be used).
    File(PathBuf),
    /// The classic DSP suppressor.
    Dsp,
}

impl ModelChoice {
    /// Parse a command-line value: `auto`, `dsp`, or a model file path.
    pub fn parse(s: &str) -> ModelChoice {
        match s.to_ascii_lowercase().as_str() {
            "auto" => ModelChoice::Auto,
            "dsp" | "classic" => ModelChoice::Dsp,
            _ => ModelChoice::File(PathBuf::from(s)),
        }
    }
}

/// A ready-to-run suppressor and how it was chosen.
pub struct Resolved {
    pub suppressor: Suppressor,
    /// Model file in use, if any.
    pub path: Option<PathBuf>,
    /// Notes for the log / UI (why this suppressor).
    pub notes: Vec<String>,
}

/// Turn a [`ModelChoice`] into a suppressor. Control-thread only.
pub fn resolve(choice: &ModelChoice, strength: Strength) -> Result<Resolved, ModelError> {
    match choice {
        ModelChoice::Dsp => Ok(Resolved {
            suppressor: Suppressor::dsp(strength),
            path: None,
            notes: Vec::new(),
        }),
        ModelChoice::File(p) => {
            let m = NeuralModel::load(p)?;
            Ok(Resolved {
                suppressor: Suppressor::neural(m, strength),
                path: Some(p.clone()),
                notes: Vec::new(),
            })
        }
        ModelChoice::Auto => {
            let files = find_models(&default_model_dirs());
            let sel = select_model(&files, crate::sysinfo::logical_cpus());
            let suppressor = match sel.model {
                Some(m) => Suppressor::neural(m, strength),
                None => Suppressor::dsp(strength),
            };
            Ok(Resolved {
                suppressor,
                path: sel.path,
                notes: sel.notes,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_machine_gets_full_model() {
        // 300 µs per 10 ms frame on 8 threads: 0.4 % of the machine.
        assert_eq!(
            decide(Some(0.03), Some(0.01), 8),
            SuppressorKind::NeuralFull
        );
    }

    #[test]
    fn slow_machine_gets_lite_model() {
        // 25 % of one core on 4 threads = 6.25 % of the machine.
        assert_eq!(
            decide(Some(0.25), Some(0.08), 4),
            SuppressorKind::NeuralLite
        );
    }

    #[test]
    fn missing_lite_keeps_full_if_real_time_safe() {
        assert_eq!(decide(Some(0.25), None, 4), SuppressorKind::NeuralFull);
        assert_eq!(decide(Some(0.9), None, 4), SuppressorKind::Dsp);
    }

    #[test]
    fn only_lite_available() {
        assert_eq!(decide(None, Some(0.05), 8), SuppressorKind::NeuralLite);
        assert_eq!(decide(None, Some(0.7), 8), SuppressorKind::Dsp);
    }

    #[test]
    fn nothing_available() {
        assert_eq!(decide(None, None, 8), SuppressorKind::Dsp);
        let s = select_model(&ModelFiles::default(), 8);
        assert_eq!(s.kind(), SuppressorKind::Dsp);
        assert!(!s.notes.is_empty());
    }

    #[test]
    fn finds_files_in_order() {
        let base = std::env::temp_dir().join(format!("hushwave-models-{}", std::process::id()));
        let (a, b) = (base.join("a"), base.join("b"));
        std::fs::create_dir_all(&a).expect("mkdir");
        std::fs::create_dir_all(&b).expect("mkdir");
        std::fs::write(b.join(FULL_MODEL_FILE), b"x").expect("write");
        std::fs::write(a.join(LITE_MODEL_FILE), b"x").expect("write");
        std::fs::write(b.join(LITE_MODEL_FILE), b"x").expect("write");
        let f = find_models(&[a.clone(), b.clone()]);
        assert_eq!(f.full, Some(b.join(FULL_MODEL_FILE)));
        assert_eq!(f.lite, Some(a.join(LITE_MODEL_FILE)));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn lite_file_is_selected_and_measured() {
        let base = std::env::temp_dir().join(format!("hushwave-lite-{}", std::process::id()));
        std::fs::create_dir_all(&base).expect("mkdir");
        let path = base.join(LITE_MODEL_FILE);
        std::fs::write(&path, crate::suppressor::tests::SMOKE_MODEL).expect("write");
        let s = select_model(
            &ModelFiles {
                full: None,
                lite: Some(path.clone()),
            },
            8,
        );
        assert_eq!(s.kind(), SuppressorKind::NeuralLite);
        assert_eq!(s.path, Some(path));
        assert!(s.lite_core_load.is_some_and(|l| l > 0.0));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn wrong_size_class_is_rejected() {
        let base = std::env::temp_dir().join(format!("hushwave-wrong-{}", std::process::id()));
        std::fs::create_dir_all(&base).expect("mkdir");
        // A lite network saved under the full model's name.
        let path = base.join(FULL_MODEL_FILE);
        std::fs::write(&path, crate::suppressor::tests::SMOKE_MODEL).expect("write");
        let s = select_model(
            &ModelFiles {
                full: Some(path),
                lite: None,
            },
            8,
        );
        assert_eq!(s.kind(), SuppressorKind::Dsp);
        assert!(s.notes.iter().any(|n| n.contains("is not a")));
        let _ = std::fs::remove_dir_all(&base);
    }
}
