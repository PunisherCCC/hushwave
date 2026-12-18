# HushNet v1: model reference

## Signal path

The model runs inside the engine's low-delay STFT: 48 kHz, 960-point
analysis window, 480-sample hop (10 ms), 481 bins, and a 120-sample
synthesis overlap. It adds no delay of its own: every output frame
depends only on the current and past frames. `tests/test_hushnet.py::test_causal`
checks this.

## Inputs (per frame)

| Feature | Definition |
|---|---|
| ERB | 32 bands equally spaced on the ERB scale, each at least 2 bins wide (`config.erb_widths`). `x_b = 10·log10(mean_{k∈b} |s·X_k|² + 1e-10)`, normalised as `m = a·m + (1−a)·x; f = (x − m)/40` |
| Complex | Bins 0–95 (0–4.75 kHz). `u_k = a·u_k + (1−a)·|s·X_k|; f = s·X_k / sqrt(u_k)`, real and imaginary as 2 channels |

`s = 1/960`. `a = exp(−0.01 s / 1 s) = 0.99005` (a 1 s time constant).
Initial states: ERB mean `linspace(−60, −90)` dB; unit norm
`linspace(1e−3, 1e−4)`.

## Network

| Layer | Shape (full / lite) |
|---|---|
| `enc.erb_conv0` causal conv (2×3) | 1 → C, 32 bands |
| `enc.erb_conv1`, `enc.erb_conv2` conv (1×3), stride 2 in frequency | C → C, 32 → 16 → 8 |
| `enc.erb_conv3` conv (1×3) | C → C, 8 |
| `enc.df_conv0` causal conv (2×3) | 2 → C, 96 bins |
| `enc.df_conv1` conv (1×3), stride 2 | C → C, 96 → 48 |
| `enc.erb_fc`, `enc.df_fc` + ReLU, summed | C·8 → H, C·48 → H |
| `enc.gru` | H → H |
| `erb_dec.out` + sigmoid | H → 32 ERB gains |
| `vad.out` + sigmoid | H → 1 voice probability |
| `df_dec.gru`, `df_dec.out` + tanh | H → H → 96 × 5 × 2 deep-filter coefficients |

C = 32 / 16, H = 256 / 128. Every conv is followed by ReLU. Parameters:
**1,517,025** (full, 6.1 MB) and **444,641** (lite, 1.8 MB).

## Output

1. Each bin is multiplied by the gain of its ERB band. This handles
   broadband noise and late reverberation.
2. Bins 0–95 are replaced by the deep filter
   `Y_t = Σ_{i=0..4} C_{t,i} · X_{t−i}` (complex, applied to the noisy
   input). Unlike a single gain, it can rebuild harmonics between noise
   components.
3. Optional attenuation limit (the strength modes, applied in the engine
   in Phase 4): `Y ← α·X + (1−α)·Y`, `α = 10^(−limit/20)`.

## Dereverberation

There is no separate model. Half of the training mixtures are convolved
with a room impulse response, but their target keeps only the direct path
and the first 50 ms of reflections. The network therefore learns to remove
late reverberation along with noise.

## `.hwnn` file

See `model/src/weights.rs` for the byte layout. In short: the `HWNN` magic
and a format version, then the full config (including the ERB widths and
normalisation constants, so Rust and Python never compute them
separately), then named tensors with their shapes, then a CRC-32. The Rust
loader rejects files with a wrong version, architecture, shape, a missing
or extra tensor, NaN/Inf values, or a bad checksum.

## Inference (`model/`)

The engine calls `HushNet::process(&mut spectrum)` once per frame. It
doesn't allocate. The matrix-vector products use AVX2+FMA, SSE2 or scalar
kernels, chosen at runtime with `is_x86_feature_detected!`.

Speed of the full model on the 2-core cloud VM used for development:

| Kernels | µs per 10 ms frame | Share of one core |
|---|---|---|
| scalar | 835 | 8.4 % |
| SSE2 | 386 | 3.9 % |
| AVX2+FMA | 310 | 3.1 % |

On a 4-core / 8-thread desktop CPU this is under 0.5 % of the whole
machine. Run `hushnet-bench` to measure your own CPU.
