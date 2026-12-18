//! Parity against PyTorch reference output, without Python: the reference
//! (`tests/data/smoke-lite.hwpr`) was produced by `training/` from the model
//! in `tests/data/smoke-lite.hwnn` (a pipeline smoke-test model).

use hushwave_model::simd::{Isa, Kernels};
use hushwave_model::{HushNet, Weights};

const MODEL: &[u8] = include_bytes!("data/smoke-lite.hwnn");
const REFERENCE: &[u8] = include_bytes!("data/smoke-lite.hwpr");

fn u32_at(b: &[u8], i: usize) -> usize {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as usize
}

fn check(isa: Isa) {
    let w = Weights::from_bytes(MODEL).expect("model parses");
    let mut net = HushNet::with_kernels(w, Kernels::with_isa(isa)).expect("model builds");
    assert_eq!(&REFERENCE[..4], b"HWPR");
    let (frames, bins, nb_erb, coef_len) = (
        u32_at(REFERENCE, 8),
        u32_at(REFERENCE, 12),
        u32_at(REFERENCE, 16),
        u32_at(REFERENCE, 20),
    );
    let data: Vec<f32> = REFERENCE[24..]
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    let stride = 4 * bins + nb_erb + coef_len + 1;
    assert_eq!(data.len(), frames * stride);
    let scale = net.config().feat_scale;
    let mut spec = vec![0.0f32; 2 * bins];
    let mut worst = 0.0f32;
    for t in 0..frames {
        let f = &data[t * stride..(t + 1) * stride];
        spec.copy_from_slice(&f[..2 * bins]);
        let out = net.process(&mut spec);
        let gains = &f[2 * bins..2 * bins + nb_erb];
        let coefs = &f[2 * bins + nb_erb..2 * bins + nb_erb + coef_len];
        let vad = f[2 * bins + nb_erb + coef_len];
        let sout = &f[2 * bins + nb_erb + coef_len + 1..];
        for (a, b) in net.last_gains().iter().zip(gains) {
            worst = worst.max((a - b).abs());
        }
        for (a, b) in net.last_coefs().iter().zip(coefs) {
            worst = worst.max((a - b).abs());
        }
        worst = worst.max((out.vad - vad).abs());
        for (a, b) in spec.iter().zip(sout) {
            worst = worst.max(((a - b) * scale).abs());
        }
    }
    assert!(worst < 1e-4, "{isa:?}: max error {worst:e}");
}

#[test]
fn parity_scalar() {
    check(Isa::Scalar);
}

#[test]
fn parity_sse2() {
    check(Isa::Sse2);
}

#[test]
fn parity_best_isa() {
    check(Isa::detect());
}

#[test]
fn attenuation_limit_bounds_suppression() {
    let w = Weights::from_bytes(MODEL).expect("model parses");
    let mut net = HushNet::new(w).expect("model builds");
    net.set_attenuation_limit_db(Some(6.0));
    let bins = net.num_bins();
    let mut s = 3u32;
    let floor = 10f32.powf(-6.0 / 20.0);
    for _ in 0..50 {
        let noisy: Vec<f32> = (0..2 * bins)
            .map(|_| {
                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                ((s >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 100.0
            })
            .collect();
        let mut spec = noisy.clone();
        net.process(&mut spec);
        // Output energy can't fall much below the floor share of the input.
        let e_in: f32 = noisy.iter().map(|v| v * v).sum();
        let e_out: f32 = spec.iter().map(|v| v * v).sum();
        assert!(e_out.is_finite());
        assert!(e_out >= e_in * floor * floor * 0.5, "{e_out} vs {e_in}");
    }
}
