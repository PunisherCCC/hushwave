# Phase 3: training pipeline, first model, Rust inference

## What is here

- `model/`: Rust inference written from scratch (SIMD kernels, GRU, causal
  conv, ERB features, deep filter, `.hwnn` loader), with no ML runtime.
  Includes the `hushnet-parity` and `hushnet-bench` tools.
- `training/`: Python pipeline for data, mixing, model, losses, metrics,
  training, export and parity. See [model.md](model.md) for the
  architecture.
- `models/hushnet-smoke-lite.hwnn`: a pipeline smoke-test model (see below).

## Verified so far

| Check | Result |
|---|---|
| Rust unit tests (every layer, every SIMD kernel against an f64 reference, the loader, the features) | pass |
| Rust ↔ PyTorch parity, random full model, 300 frames | max error 1e-7 (scalar, SSE2, AVX2) |
| Rust ↔ PyTorch parity, trained lite model (also in `cargo test`) | max error 4e-7 |
| Python unit tests (STFT reconstruction, causality, export round trip, losses, mixing, SNR accuracy, determinism) | 15 / 15 pass |
| Smoke training, 400 CPU steps on synthetic data | val loss 7.02 → 3.18; PESQ 1.16 → 1.67 |
| Full-model inference speed | 310 µs per frame (AVX2) |

## About the "first trained model"

`models/hushnet-smoke-lite.hwnn` was trained for 400 steps on synthetic
signals on a CPU. It proves that training, export, loading and parity work
end to end. **It is not a usable noise suppressor.** The real model needs
the datasets (~200 GB) and a GPU. Run the steps below on your PC; the
result is `runs/full/best.hwnn`.

## Train the real model (Windows, NVIDIA GPU)

From the `hushwave` folder:

```powershell
tools\setup-training.ps1                           # Python venv + CUDA PyTorch + packages
cd training
.venv\Scripts\python scripts\smoke_train.py        # 5-minute end-to-end check, ends with "SMOKE TEST: PASS"
.venv\Scripts\python scripts\download_data.py --root D:\hushwave-data\raw     # ~110 GB download, resumable
.venv\Scripts\python scripts\prepare_data.py --root D:\hushwave-data\raw --out D:\hushwave-data\index
.venv\Scripts\python scripts\train.py --index D:\hushwave-data\index --out runs\full
```

- `download_data.py` needs [7-Zip](https://www.7-zip.org) for FSD50K's
  split archives. `--only libritts demand rirs` gives a smaller first
  dataset.
- Training prints progress every 50 steps. Every 2,000 steps it validates
  and saves `runs\full\last.pt` (to resume: `--resume runs\full\last.pt`).
  Each time validation improves it also writes `best.pt` and `best.hwnn`.
  PESQ, STOI and DNSMOS are computed every 10,000 steps. Logs go to
  `runs\full\log.csv`.
- Defaults are batch 32 × 3 s, fp16, 400k steps, with an automatic stop
  after 160 h, sized for an RTX 3060 12 GB. With a larger GPU, use
  `--batch 64`. If GPU memory runs out, use `--batch 16`.
- The lite model (picked automatically on weak CPUs in Phase 4) uses the
  same command with `--size lite --out runs\lite`.
- To skip DNSMOS, leave out `onnxruntime`. PESQ and STOI need the
  `pesq` / `pystoi` packages.

After training:

```powershell
.venv\Scripts\python scripts\evaluate.py runs\full\best.hwnn --index D:\hushwave-data\index --items 200
.venv\Scripts\python scripts\export_model.py runs\full\best.pt ..\models\hushnet.hwnn
.venv\Scripts\python scripts\parity.py ..\models\hushnet.hwnn            # must print PARITY: PASS
.venv\Scripts\python scripts\evaluate.py ..\models\hushnet.hwnn --enhance my_noisy_wavs\ enhanced\
```

## Persian model (Common Voice Persian, small model)

Noise is the same in every language, so only the speech changes: Mozilla
Common Voice Persian (about 373 validated hours, 4,655 speakers, CC0)
replaces LibriTTS/VCTK, and the noise and room sets stay.

1. Download the Persian ("fa") Common Voice release yourself from
   <https://datacollective.mozillafoundation.org> (sign in, accept Mozilla's
   terms; they forbid re-sharing the dataset).
2. From `training`:

```powershell
.venv\Scripts\python scripts\download_data.py --root D:\hushwave-data\raw --preset persian `
    --commonvoice-archive D:\Downloads\<the Common Voice archive>.tar.gz   # + ~50 GB noise/rooms
.venv\Scripts\python scripts\prepare_data.py --root D:\hushwave-data\raw --out D:\hushwave-data\index-fa
.venv\Scripts\python scripts\train.py --index D:\hushwave-data\index-fa --out runs\lite-fa --size lite --steps 150000 --batch 32
.venv\Scripts\python scripts\export_model.py runs\lite-fa\best.pt ..\models\hushnet-lite.hwnn
.venv\Scripts\python scripts\parity.py ..\models\hushnet-lite.hwnn
```

What `prepare_data.py` does with Common Voice:

- Uses validated clips only, at most 300 per speaker
  (`--cv-max-per-speaker`): a few volunteers recorded thousands of clips,
  and the model should hear many voices, not a few.
- Keeps only clips clean enough to be training *targets*: speech level
  at least −45 dBFS, at most 0.1 % clipped samples, real energy above
  4.5 kHz (no telephone-band microphones), and DNSMOS background score
  BAK ≥ 3.9 and speech score SIG ≥ 3.3 (`--cv-min-bak`, `--cv-min-sig`).
  It prints how many clips and hours it kept and why the others were
  dropped. Expect to keep roughly a third to a half. If too few hours
  remain, lower `--cv-min-bak` to 3.7.
- Scoring takes one pass over the clips on all CPU cores (`--workers`),
  cached in `<index>\commonvoice_scores.csv`. A re-run resumes and only
  re-applies the thresholds.
- Puts 1 % of *speakers* in the validation split, so validation voices are
  never trained on.
- FSD50K (noise): clips under non-commercial (BY-NC) or Sampling+ licences
  are dropped using `FSD50K.metadata`, which the downloader now fetches. If
  an older download lacks it, re-run `download_data.py --only fsd50k`.
  Without it FSD50K is skipped (or `--fsd-any-license` for non-commercial
  use only).
- MP3 reading needs soundfile with libsndfile 1.1 or later (the current
  pip wheels have it).

The model still works for any language; Persian speech makes sure sounds
like خ, غ and ق, which resemble noise, are kept.

## Test

```powershell
cargo test --release                                     # includes Rust-vs-PyTorch parity
target\release\hushnet-bench.exe models\hushnet-smoke-lite.hwnn
cd training; .venv\Scripts\python -m unittest discover -s tests   # includes tests\test_persian_data.py
```

## Expectations for the real model

For a DeepFilterNet-class model of this size, good results on the DNS
Challenge test set are around PESQ-WB 2.8–3.1 and DNSMOS OVRL 3.2–3.3 on
noisy speech. Phase 4 plugs the model into the engine, replacing the Wiener
filter, and adds AGC, the noise gate, the modes and the automatic lite
fallback.
