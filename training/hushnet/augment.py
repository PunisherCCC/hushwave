"""On-the-fly augmentation primitives (numpy, run in data-loader workers)."""

from __future__ import annotations

import numpy as np

SR = 48_000


def rms(x: np.ndarray) -> float:
    return float(np.sqrt(np.mean(np.square(x, dtype=np.float64)) + 1e-12))


def active_rms(x: np.ndarray, frame: int = 480, floor_db: float = -50.0) -> float:
    """RMS over frames within 50 dB of the loudest frame (speech level)."""
    n = len(x) // frame
    if n == 0:
        return rms(x)
    e = np.square(x[: n * frame].reshape(n, frame), dtype=np.float64).mean(1)
    thr = e.max() * 10 ** (floor_db / 10)
    sel = e[e > thr]
    return float(np.sqrt(sel.mean() + 1e-12)) if len(sel) else rms(x)


def fft_convolve(x: np.ndarray, h: np.ndarray) -> np.ndarray:
    n = len(x) + len(h) - 1
    size = 1 << (n - 1).bit_length()
    y = np.fft.irfft(np.fft.rfft(x, size) * np.fft.rfft(h, size), size)[:n]
    return y.astype(np.float32)


def apply_rir(speech: np.ndarray, rir: np.ndarray, early_ms: float = 50.0) -> tuple[np.ndarray, np.ndarray]:
    """Reverberate speech. Returns (reverberant, target) where the target
    keeps only the direct path + early reflections (dereverberation target).
    Both are time-aligned to the direct path."""
    rir = rir / (np.abs(rir).max() + 1e-9)
    peak = int(np.argmax(np.abs(rir)))
    early_len = peak + int(early_ms * SR / 1000)
    early = rir[:early_len].copy()
    fade = min(int(0.005 * SR), len(early))
    if fade > 0:
        early[-fade:] *= np.linspace(1.0, 0.0, fade, dtype=np.float32)
    n = len(speech)
    rev = fft_convolve(speech, rir)[peak : peak + n]
    tgt = fft_convolve(speech, early)[peak : peak + n]
    # Keep the direct-path level equal to the dry speech level.
    g = 1.0 / (np.abs(rir[peak]) + 1e-9)
    return (rev * g).astype(np.float32), (tgt * g).astype(np.float32)


def peaking_eq(f0: float, gain_db: float, q: float) -> tuple[np.ndarray, np.ndarray]:
    a = 10 ** (gain_db / 40)
    w0 = 2 * np.pi * f0 / SR
    alpha = np.sin(w0) / (2 * q)
    b = np.array([1 + alpha * a, -2 * np.cos(w0), 1 - alpha * a])
    aa = np.array([1 + alpha / a, -2 * np.cos(w0), 1 - alpha / a])
    return b / aa[0], aa / aa[0]


def random_eq_spectrum(rng: np.random.Generator, n_fft: int) -> np.ndarray:
    """Smooth random magnitude response (+-6 dB) from 1-3 peaking filters,
    evaluated on an rfft grid; applied in the frequency domain (fast)."""
    f = np.fft.rfftfreq(n_fft, 1 / SR)
    resp = np.ones_like(f)
    z = np.exp(-1j * 2 * np.pi * f / SR)
    for _ in range(rng.integers(1, 4)):
        b, a = peaking_eq(rng.uniform(100, 8000), rng.uniform(-6, 6), rng.uniform(0.5, 2.0))
        h = (b[0] + b[1] * z + b[2] * z * z) / (a[0] + a[1] * z + a[2] * z * z)
        resp *= np.abs(h)
    return resp


def apply_spectrum(x: np.ndarray, resp: np.ndarray, n_fft: int) -> np.ndarray:
    y = np.fft.irfft(np.fft.rfft(x, n_fft) * resp, n_fft)[: len(x)]
    return y.astype(np.float32)


def keyboard_clicks(rng: np.random.Generator, n: int) -> np.ndarray:
    """Synthetic keyboard / mouse clicks: short broadband bursts with a sharp
    attack, random colour and decay, at typing-like intervals."""
    out = np.zeros(n, dtype=np.float32)
    t = int(rng.uniform(0, 0.3) * SR)
    rate = rng.uniform(3, 12)  # clicks per second
    while t < n:
        length = int(rng.uniform(0.004, 0.03) * SR)
        burst = rng.standard_normal(length).astype(np.float32)
        decay = np.exp(-np.arange(length) / (length * rng.uniform(0.1, 0.4))).astype(np.float32)
        burst *= decay * rng.uniform(0.2, 1.0)
        # Colour: one-pole low/high pass mix.
        k = rng.uniform(0.0, 0.95)
        if rng.random() < 0.5:
            for i in range(1, length):
                burst[i] = burst[i] * (1 - k) + burst[i - 1] * k
        else:
            burst[1:] = burst[1:] - k * burst[:-1]
        end = min(n, t + length)
        out[t:end] += burst[: end - t]
        # Mouse clicks come in pairs (press/release).
        if rng.random() < 0.3:
            t2 = t + int(rng.uniform(0.05, 0.15) * SR)
            end2 = min(n, t2 + length)
            if t2 < n:
                out[t2:end2] += 0.7 * burst[: end2 - t2]
        t += int(rng.exponential(1 / rate) * SR) + length
    return out


def hum(rng: np.random.Generator, n: int) -> np.ndarray:
    """Mains hum / fan tone: 50 or 60 Hz with harmonics, slowly drifting."""
    f0 = 50.0 if rng.random() < 0.5 else 60.0
    t = np.arange(n) / SR
    x = np.zeros(n)
    for k in range(1, rng.integers(3, 12)):
        x += rng.uniform(0.1, 1.0) / k * np.sin(2 * np.pi * f0 * k * t + rng.uniform(0, 2 * np.pi))
    return x.astype(np.float32)
