//! Replays PyTorch reference output frame by frame and reports the maximum
//! absolute error of every output, for every available SIMD kernel set.
//!
//! ```text
//! hushnet-parity <model.hwnn> <reference.hwpr> [--tolerance 1e-4]
//! ```
//! Exit code 0 if every error is below the tolerance. The enhanced spectrum
//! is compared after multiplying by the model's `feat_scale` (the scale the
//! network itself works in; raw FFT values are ~1000x larger).
//! `training/scripts/parity.py` generates the reference and runs this.

use hushwave_model::simd::{Isa, Kernels};
use hushwave_model::{HushNet, Weights};
use std::path::PathBuf;
use std::process::ExitCode;

struct Reference {
    frames: usize,
    bins: usize,
    nb_erb: usize,
    coef_len: usize,
    data: Vec<f32>,
}

impl Reference {
    fn stride(&self) -> usize {
        4 * self.bins + self.nb_erb + self.coef_len + 1
    }

    fn load(path: &std::path::Path) -> Result<Self, String> {
        let b = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if b.len() < 24 || &b[..4] != b"HWPR" {
            return Err("not a parity reference file".into());
        }
        let u = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as usize;
        if u(4) != 1 {
            return Err(format!("unsupported reference version {}", u(4)));
        }
        let (frames, bins, nb_erb, coef_len) = (u(8), u(12), u(16), u(20));
        let data: Vec<f32> = b[24..]
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        let r = Self {
            frames,
            bins,
            nb_erb,
            coef_len,
            data,
        };
        if r.data.len() != r.frames * r.stride() {
            return Err("reference file size does not match its header".into());
        }
        Ok(r)
    }
}

#[derive(Default)]
struct MaxErr {
    gains: f32,
    coefs: f32,
    vad: f32,
    spec: f32,
}

impl MaxErr {
    fn worst(&self) -> f32 {
        self.gains.max(self.coefs).max(self.vad).max(self.spec)
    }
}

fn run(model_path: &std::path::Path, r: &Reference, isa: Isa) -> Result<MaxErr, String> {
    let w = Weights::from_file(model_path).map_err(|e| e.to_string())?;
    let mut net = HushNet::with_kernels(w, Kernels::with_isa(isa)).map_err(|e| e.to_string())?;
    if net.num_bins() != r.bins
        || net.last_gains().len() != r.nb_erb
        || net.last_coefs().len() != r.coef_len
    {
        return Err("reference does not match the model's dimensions".into());
    }
    let scale = net.config().feat_scale;
    let mut e = MaxErr::default();
    let mut spec = vec![0.0f32; 2 * r.bins];
    let s = r.stride();
    for t in 0..r.frames {
        let f = &r.data[t * s..(t + 1) * s];
        let (sin, rest) = f.split_at(2 * r.bins);
        let (gains, rest) = rest.split_at(r.nb_erb);
        let (coefs, rest) = rest.split_at(r.coef_len);
        let (vad, sout) = rest.split_at(1);
        spec.copy_from_slice(sin);
        let out = net.process(&mut spec);
        let maxdiff = |a: &[f32], b: &[f32], k: f32| {
            a.iter()
                .zip(b)
                .map(|(x, y)| ((x - y) * k).abs())
                .fold(0.0f32, f32::max)
        };
        e.gains = e.gains.max(maxdiff(net.last_gains(), gains, 1.0));
        e.coefs = e.coefs.max(maxdiff(net.last_coefs(), coefs, 1.0));
        e.vad = e.vad.max((out.vad - vad[0]).abs());
        e.spec = e.spec.max(maxdiff(&spec, sout, scale));
    }
    Ok(e)
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let (Some(model), Some(reference)) = (args.next(), args.next()) else {
        eprintln!("usage: hushnet-parity <model.hwnn> <reference.hwpr> [--tolerance 1e-4]");
        return ExitCode::from(2);
    };
    let mut tol = 1e-4f32;
    while let Some(a) = args.next() {
        if a == "--tolerance" {
            match args.next().and_then(|v| v.parse().ok()) {
                Some(v) => tol = v,
                None => {
                    eprintln!("error: --tolerance needs a number");
                    return ExitCode::from(2);
                }
            }
        }
    }
    let model = PathBuf::from(model);
    let r = match Reference::load(&PathBuf::from(reference)) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut isas = vec![Isa::Scalar];
    if cfg!(target_arch = "x86_64") {
        isas.push(Isa::Sse2);
    }
    if Isa::detect() == Isa::Avx2Fma {
        isas.push(Isa::Avx2Fma);
    }
    let mut ok = true;
    println!("{} frames, tolerance {tol:e}", r.frames);
    for isa in isas {
        match run(&model, &r, isa) {
            Ok(e) => {
                let pass = e.worst() < tol;
                ok &= pass;
                println!(
                    "{:<9} max |err|: gains {:.2e}  df coefs {:.2e}  vad {:.2e}  spectrum {:.2e}   {}",
                    isa.name(),
                    e.gains,
                    e.coefs,
                    e.vad,
                    e.spec,
                    if pass { "PASS" } else { "FAIL" }
                );
            }
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
