"""Datasets: file indexes, segment loading and on-the-fly mixing.

Index files (written by scripts/prepare_data.py) are JSON lines:
  {"path": "...", "sr": 24000, "frames": 123456, "channels": 1, "split": "train"}
in <index_dir>/speech.jsonl, noise.jsonl and rir.jsonl.

Every training example is mixed on the fly:
  1. a random 3 s speech segment, level -35..-15 dBFS;
  2. with probability p_reverb, reverberated with a random room impulse
     response; the target keeps only the direct path + first 50 ms
     (the model learns dereverberation);
  3. 1-2 random noise segments, plus synthetic keyboard/mouse clicks
     (p_clicks) and mains hum (p_hum);
  4. noise scaled to a random SNR in [snr_min, snr_max] dB w.r.t. the
     active speech level;
  5. the same random microphone EQ applied to noisy and target;
  6. a random overall gain, then peak protection;
  7. with probability p_noise_only the speech is dropped (target = 0).
"""

from __future__ import annotations

import json
import math
from dataclasses import dataclass
from pathlib import Path

import numpy as np
import soundfile as sf
import torch

from . import augment as aug

SR = 48_000

try:
    import soxr  # high-quality, fast resampler

    def resample(x: np.ndarray, sr: int) -> np.ndarray:
        if sr == SR:
            return x
        return soxr.resample(x, sr, SR, quality="HQ").astype(np.float32)

except ImportError:  # pragma: no cover - fallback for minimal installs
    from math import gcd

    from scipy.signal import resample_poly

    def resample(x: np.ndarray, sr: int) -> np.ndarray:
        if sr == SR:
            return x
        g = gcd(SR, sr)
        return resample_poly(x, SR // g, sr // g).astype(np.float32)


def load_index(path: Path, split: str) -> list[dict]:
    if not path.exists():
        return []
    out = []
    with open(path, encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            if line:
                e = json.loads(line)
                if e.get("split", "train") == split:
                    out.append(e)
    return out


def read_segment(entry: dict, seconds: float, rng: np.random.Generator) -> np.ndarray:
    """Random `seconds`-long mono 48 kHz segment (zero-padded if short)."""
    n_out = int(round(seconds * SR))
    sr = int(entry["sr"])
    n_src = int(math.ceil(seconds * sr)) + 64
    total = int(entry["frames"])
    start = int(rng.integers(0, max(1, total - n_src + 1)))
    x, _ = sf.read(entry["path"], start=start, frames=min(n_src, total - start), dtype="float32", always_2d=True)
    x = x.mean(axis=1)
    x = resample(x, sr)
    if len(x) < n_out:
        x = np.pad(x, (0, n_out - len(x)))
    return x[:n_out].astype(np.float32)


def read_full(entry: dict, max_seconds: float = 2.0) -> np.ndarray:
    x, sr = sf.read(entry["path"], frames=int(max_seconds * entry["sr"]), dtype="float32", always_2d=True)
    return resample(x[:, 0].copy(), sr)


@dataclass
class MixConfig:
    seconds: float = 3.0
    snr_min: float = -5.0
    snr_max: float = 30.0
    speech_db_min: float = -35.0
    speech_db_max: float = -15.0
    gain_db_min: float = -10.0
    gain_db_max: float = 6.0
    p_reverb: float = 0.5
    p_second_noise: float = 0.3
    p_clicks: float = 0.25
    p_hum: float = 0.1
    p_eq: float = 0.5
    p_noise_only: float = 0.05


class MixDataset(torch.utils.data.Dataset):
    """Infinite-style dataset of freshly mixed examples.

    `length` sets the epoch size. For split="val" every index always gives
    the same mixture (fixed seed), so validation numbers are comparable.
    """

    def __init__(self, index_dir: str | Path, split: str = "train", length: int = 100_000,
                 mix: MixConfig | None = None, seed: int = 0) -> None:
        d = Path(index_dir)
        self.speech = load_index(d / "speech.jsonl", split)
        self.noise = load_index(d / "noise.jsonl", split)
        self.rir = load_index(d / "rir.jsonl", split) or load_index(d / "rir.jsonl", "train")
        if not self.speech or not self.noise:
            raise ValueError(f"{d}: need speech.jsonl and noise.jsonl entries for split '{split}'")
        self.split = split
        self.length = length
        self.mix = mix or MixConfig()
        self.seed = seed
        self.epoch = 0

    def __len__(self) -> int:
        return self.length

    def set_epoch(self, epoch: int) -> None:
        self.epoch = epoch

    def _rng(self, i: int) -> np.random.Generator:
        if self.split == "val":
            return np.random.default_rng([self.seed, 1, i])
        return np.random.default_rng([self.seed, 0, self.epoch, i])

    def __getitem__(self, i: int) -> dict[str, torch.Tensor]:
        rng = self._rng(i)
        m = self.mix
        n = int(round(m.seconds * SR))

        # 1. speech
        speech = np.zeros(n, dtype=np.float32)
        for _ in range(5):
            speech = read_segment(self.speech[rng.integers(len(self.speech))], m.seconds, rng)
            if aug.rms(speech) > 1e-4:
                break
        level = 10 ** (rng.uniform(m.speech_db_min, m.speech_db_max) / 20)
        speech *= level / max(aug.active_rms(speech), 1e-6)

        # 2. reverb
        target = speech
        if self.rir and rng.random() < m.p_reverb:
            rir = read_full(self.rir[rng.integers(len(self.rir))])
            speech, target = aug.apply_rir(speech, rir)

        # 3. noise
        noise = read_segment(self.noise[rng.integers(len(self.noise))], m.seconds, rng)
        if rng.random() < m.p_second_noise:
            other = read_segment(self.noise[rng.integers(len(self.noise))], m.seconds, rng)
            noise = noise + other * (aug.rms(noise) / max(aug.rms(other), 1e-6)) * rng.uniform(0.3, 1.0)
        if rng.random() < m.p_clicks:
            clicks = aug.keyboard_clicks(rng, n)
            noise = noise + clicks * (aug.rms(noise) + 1e-3) / max(aug.rms(clicks), 1e-6) * rng.uniform(0.5, 3.0)
        if rng.random() < m.p_hum:
            h = aug.hum(rng, n)
            noise = noise + h * (aug.rms(noise) + 1e-3) / max(aug.rms(h), 1e-6) * rng.uniform(0.2, 2.0)

        # 4. SNR (w.r.t. the active speech level)
        snr = rng.uniform(m.snr_min, m.snr_max)
        s_lvl = aug.active_rms(speech)
        noise = noise * (s_lvl / max(aug.rms(noise), 1e-7)) * 10 ** (-snr / 20)

        if rng.random() < m.p_noise_only:
            speech = np.zeros_like(speech)
            target = np.zeros_like(target)
        noisy = speech + noise

        # 5. microphone colouration (same for input and target)
        if rng.random() < m.p_eq:
            nfft = 1 << (n - 1).bit_length()
            resp = aug.random_eq_spectrum(rng, nfft)
            noisy = aug.apply_spectrum(noisy, resp, nfft)
            target = aug.apply_spectrum(target, resp, nfft)

        # 6. overall gain + peak protection
        g = 10 ** (rng.uniform(m.gain_db_min, m.gain_db_max) / 20)
        peak = max(np.abs(noisy).max(), np.abs(target).max(), 1e-6)
        if peak * g > 0.99:
            g = 0.99 / peak
        noisy = (noisy * g).astype(np.float32)
        target = (target * g).astype(np.float32)
        return {"noisy": torch.from_numpy(noisy), "target": torch.from_numpy(target),
                "snr": torch.tensor(snr, dtype=torch.float32)}
