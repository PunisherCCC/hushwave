//! Inference speed of a model on this machine, per SIMD kernel set.
//!
//! ```text
//! hushnet-bench <model.hwnn> [--frames N]
//! ```

use hushwave_model::simd::{Isa, Kernels};
use hushwave_model::{HushNet, Weights};
use std::process::ExitCode;
use std::time::Instant;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(path) = args.next() else {
        eprintln!("usage: hushnet-bench <model.hwnn> [--frames N]");
        return ExitCode::from(2);
    };
    let mut frames = 3000usize;
    while let Some(a) = args.next() {
        if a == "--frames" {
            frames = args.next().and_then(|v| v.parse().ok()).unwrap_or(frames);
        }
    }
    let mut isas = vec![Isa::Scalar];
    if cfg!(target_arch = "x86_64") {
        isas.push(Isa::Sse2);
    }
    if Isa::detect() == Isa::Avx2Fma {
        isas.push(Isa::Avx2Fma);
    }
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    for isa in isas {
        let w = match Weights::from_file(std::path::Path::new(&path)) {
            Ok(w) => w,
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::FAILURE;
            }
        };
        let mut net = match HushNet::with_kernels(w, Kernels::with_isa(isa)) {
            Ok(n) => n,
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::FAILURE;
            }
        };
        let bins = net.num_bins();
        let mut s = 1u32;
        let input: Vec<f32> = (0..2 * bins * 64)
            .map(|_| {
                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                ((s >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 50.0
            })
            .collect();
        let mut spec = vec![0.0f32; 2 * bins];
        let mut times = Vec::with_capacity(frames);
        for f in 0..frames + 100 {
            let o = (f % 64) * 2 * bins;
            spec.copy_from_slice(&input[o..o + 2 * bins]);
            let t = Instant::now();
            std::hint::black_box(net.process(&mut spec));
            if f >= 100 {
                times.push(t.elapsed().as_secs_f64());
            }
        }
        times.sort_by(|a, b| a.total_cmp(b));
        let mean = times.iter().sum::<f64>() / times.len() as f64;
        let p99 = times[(times.len() - 1) * 99 / 100];
        println!(
            "{:<9} {} params: mean {:.1} us/frame, p99 {:.1} us = {:.2}% of one core, {:.3}% of {} logical CPUs",
            isa.name(),
            net.num_params(),
            mean * 1e6,
            p99 * 1e6,
            mean / 0.01 * 100.0,
            mean / 0.01 * 100.0 / cpus as f64,
            cpus
        );
    }
    ExitCode::SUCCESS
}
