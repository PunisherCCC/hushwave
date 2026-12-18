# HushNet training

Python + PyTorch pipeline for the Hushwave noise-suppression model. Nothing
in this folder ships with the app: the result is a `.hwnn` weight file
that the Rust engine loads.

| Path | Contents |
|---|---|
| `hushnet/config.py` | Architecture and feature constants (ERB layout, normalisation) |
| `hushnet/stft.py` | Low-delay STFT, identical to the engine's |
| `hushnet/features.py`, `hushnet/model.py` | Features and network, mirrored in `model/src/` |
| `hushnet/data.py`, `hushnet/augment.py` | Dataset index, on-the-fly mixing and augmentation |
| `hushnet/commonvoice.py`, `hushnet/cleanliness.py` | Common Voice reader (per-speaker cap and split) and clean-target filter (level, clipping, bandwidth, DNSMOS) for the Persian model |
| `hushnet/loss.py` | Multi-resolution STFT and spectral-convergence loss, compressed spectral loss, VAD loss |
| `hushnet/metrics.py` | PESQ (wb), STOI, DNSMOS P.835 |
| `hushnet/trainer.py` | Training loop (AMP, cosine LR, validation, checkpoints, `.hwnn` export) |
| `hushnet/export.py`, `hushnet/parity.py` | `.hwnn` writer/reader and parity reference writer |
| `hushnet/synthetic.py` | Synthetic data for smoke tests |
| `scripts/` | `download_data`, `prepare_data`, `train`, `evaluate`, `export_model`, `parity`, `smoke_train` |
| `tests/` | Unit tests (`python -m unittest discover -s tests`) |

Full instructions are in [docs/phase3.md](../docs/phase3.md), including
"Persian model" for training on Common Voice Persian.
