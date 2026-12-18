"""Synthetic speech + noise, for smoke tests and CI (no datasets needed).

The "speech" is a voiced/unvoiced source-filter signal: a glottal pulse
train with a drifting pitch through 3 moving formant resonators, with
syllable-like envelopes, plus fricative noise bursts. It is not speech, but
it has speech-like harmonic structure and dynamics, which is enough to
verify that the pipeline trains, exports and runs.
"""

from __future__ import annotations

import numpy as np
import torch

from . import augment as aug

SR = 48_000


def _resonator(x: np.ndarray, f: np.ndarray, bw: float) -> np.ndarray:
    """Two-pole resonator with a time-varying centre frequency."""
    y = np.zeros_like(x)
    r = np.exp(-np.pi * bw / SR)
    y1 = y2 = 0.0
    c = 2 * r * np.cos(2 * np.pi * f / SR)
    r2 = r * r
    for i in range(len(x)):
        v = x[i] + c[i] * y1 - r2 * y2
        y2, y1 = y1, v
        y[i] = v
    return y


def fake_speech(rng: np.random.Generator, n: int) -> np.ndarray:
    t = np.arange(n) / SR
    f0 = rng.uniform(90, 220) * (1 + 0.15 * np.sin(2 * np.pi * rng.uniform(0.5, 2) * t + rng.uniform(0, 6)))
    phase = np.cumsum(f0 / SR)
    pulses = (np.diff(np.floor(phase), prepend=0) > 0).astype(np.float64)
    src = np.convolve(pulses, np.hanning(24), mode="same")
    out = np.zeros(n)
    for base, bw in ((rng.uniform(300, 800), 80.0), (rng.uniform(900, 2200), 120.0), (rng.uniform(2300, 3200), 200.0)):
        fmt = base * (1 + 0.2 * np.sin(2 * np.pi * rng.uniform(1, 4) * t + rng.uniform(0, 6)))
        out += _resonator(src, fmt, bw)
    # Syllables: on/off envelopes of 120-350 ms.
    env = np.zeros(n)
    pos = int(rng.uniform(0, 0.2) * SR)
    while pos < n:
        length = int(rng.uniform(0.12, 0.35) * SR)
        seg = np.hanning(length)
        end = min(n, pos + length)
        env[pos:end] = seg[: end - pos]
        pos = end + int(rng.uniform(0.03, 0.25) * SR)
    voiced = out * env
    # Fricatives.
    fric = rng.standard_normal(n) * (np.roll(env, int(0.1 * SR)) > 0.8) * 0.05
    fric = np.diff(fric, prepend=0)
    x = voiced / (np.abs(voiced).max() + 1e-9) + fric
    return x.astype(np.float32)


def fake_noise(rng: np.random.Generator, n: int) -> np.ndarray:
    kind = rng.integers(4)
    w = rng.standard_normal(n).astype(np.float32)
    if kind == 0:  # pink-ish
        x = np.cumsum(w) * 0.02
        x = x - np.convolve(x, np.ones(256) / 256, mode="same")
    elif kind == 1:  # fan: low-passed + hum
        x = np.convolve(w, np.ones(32) / 32, mode="same") + 0.3 * aug.hum(rng, n)
    elif kind == 2:  # keyboard
        x = aug.keyboard_clicks(rng, n) + 0.05 * w
    else:  # white
        x = w
    return x.astype(np.float32)


class SyntheticDataset(torch.utils.data.Dataset):
    def __init__(self, length: int = 2000, seconds: float = 2.0, seed: int = 0, split: str = "train") -> None:
        self.length, self.seconds, self.seed, self.split = length, seconds, seed, split
        self.epoch = 0

    def __len__(self) -> int:
        return self.length

    def set_epoch(self, epoch: int) -> None:
        self.epoch = epoch

    def __getitem__(self, i: int) -> dict[str, torch.Tensor]:
        rng = np.random.default_rng([self.seed, 1 if self.split == "val" else 0, 0 if self.split == "val" else self.epoch, i])
        n = int(self.seconds * SR)
        s = fake_speech(rng, n)
        s *= 10 ** (rng.uniform(-30, -15) / 20) / max(aug.active_rms(s), 1e-6)
        nz = fake_noise(rng, n)
        snr = rng.uniform(-5, 20)
        nz *= aug.active_rms(s) / max(aug.rms(nz), 1e-7) * 10 ** (-snr / 20)
        noisy = s + nz
        peak = max(np.abs(noisy).max(), 1e-6)
        g = min(1.0, 0.99 / peak)
        return {"noisy": torch.from_numpy(noisy * g), "target": torch.from_numpy(s * g),
                "snr": torch.tensor(snr, dtype=torch.float32)}
