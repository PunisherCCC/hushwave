"""Low-delay STFT, bit-for-bit the same windows as engine/src/dsp/stft.rs.

Analysis window: 960 samples (rising half sqrt-Hann over N-M samples,
falling over M). Synthesis window: non-zero on the last R+M samples, so
that analysis*synthesis is a Tukey taper summing to 1 at hop R. The output
stream lags the input by M = 120 samples (2.5 ms).
"""

from __future__ import annotations

import math

import torch

from .config import FFT_SIZE, HOP, SYNTH_OVERLAP

N, R, M = FFT_SIZE, HOP, SYNTH_OVERLAP
L = R + M
DELAY = M


def windows(dtype=torch.float32) -> tuple[torch.Tensor, torch.Tensor]:
    rise = N - M
    a = [0.0] * N
    for n in range(N):
        if n < rise:
            a[n] = math.sin(math.pi * n / (2.0 * rise))
        else:
            j = n - rise
            a[n] = math.cos(math.pi * (j + 0.5) / (2.0 * M))
    s = [0.0] * N
    for n in range(N - L, N):
        j = n - (N - L)
        if j < M:
            p = math.sin(math.pi * (j + 0.5) / (2.0 * M)) ** 2
        elif n < N - M:
            p = 1.0
        else:
            k = n - (N - M)
            p = math.cos(math.pi * (k + 0.5) / (2.0 * M)) ** 2
        # Match Rust: the analysis window is rounded to f32 before dividing.
        af = float(torch.tensor(a[n], dtype=torch.float32))
        s[n] = p / af if af > 1e-9 else 0.0
    return torch.tensor(a, dtype=dtype), torch.tensor(s, dtype=dtype)


class LowDelayStft(torch.nn.Module):
    def __init__(self) -> None:
        super().__init__()
        a, s = windows()
        self.register_buffer("win_a", a, persistent=False)
        self.register_buffer("win_s", s, persistent=False)

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        """x: [B, T*R] -> complex spectrum [B, T, N/2+1] (unnormalised FFT).

        Frame t covers input samples [(t+1)R - N, (t+1)R), zeros before 0,
        exactly like the engine's streaming analysis.
        """
        if x.shape[-1] % R:
            x = torch.nn.functional.pad(x, (0, R - x.shape[-1] % R))
        xp = torch.nn.functional.pad(x, (N - R, 0))
        frames = xp.unfold(-1, N, R)  # [B, T, N]
        return torch.fft.rfft(frames * self.win_a, n=N)

    def inverse(self, spec: torch.Tensor) -> torch.Tensor:
        """complex [B, T, F] -> [B, T*R], delayed by DELAY samples."""
        b, t, _ = spec.shape
        frames = torch.fft.irfft(spec, n=N) * self.win_s  # [B, T, N]
        tail = frames[..., N - L:]  # [B, T, L]
        out = torch.zeros(b, (t - 1) * R + L, dtype=frames.dtype, device=frames.device)
        # Overlap-add: frame t's tail starts at output index t*R.
        idx = (torch.arange(t, device=spec.device)[:, None] * R + torch.arange(L, device=spec.device)[None, :]).reshape(-1)
        out.index_add_(1, idx, tail.reshape(b, -1))
        return out[:, : t * R]
