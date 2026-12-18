"""Training losses.

* Multi-resolution STFT loss (spectral convergence + log magnitude) on the
  time-domain output, at 3 resolutions.
* Compressed spectral loss in the model's own STFT domain (magnitude^0.3
  plus compressed complex), as in DeepFilterNet; it drives the deep filter.
* Binary cross-entropy for the voice-activity head.
"""

from __future__ import annotations

import torch
from torch.nn import functional as F

from .stft import DELAY


class MultiResStftLoss(torch.nn.Module):
    def __init__(self, resolutions=((512, 128), (1024, 256), (2048, 512))) -> None:
        super().__init__()
        self.res = resolutions
        for i, (n, _) in enumerate(resolutions):
            self.register_buffer(f"win{i}", torch.hann_window(n), persistent=False)

    def forward(self, y: torch.Tensor, s: torch.Tensor) -> tuple[torch.Tensor, torch.Tensor]:
        """y, s: [B, T] time signals. Returns (spectral convergence, log-mag)."""
        sc = y.new_zeros(())
        lm = y.new_zeros(())
        for i, (n, hop) in enumerate(self.res):
            w = getattr(self, f"win{i}")
            Y = torch.stft(y, n, hop, window=w, return_complex=True).abs()
            S = torch.stft(s, n, hop, window=w, return_complex=True).abs()
            sc = sc + torch.linalg.norm(Y - S) / torch.linalg.norm(S).clamp_min(1e-5)
            lm = lm + F.l1_loss(torch.log(Y.clamp_min(1e-5)), torch.log(S.clamp_min(1e-5)))
        k = len(self.res)
        return sc / k, lm / k


def compressed_spectral_loss(y: torch.Tensor, s: torch.Tensor, c: float = 0.3, complex_weight: float = 0.3) -> torch.Tensor:
    """y, s: complex spectra [B, T, F] in the same (feature-scaled) units."""
    ya, sa = y.abs().clamp_min(1e-8), s.abs().clamp_min(1e-8)
    yc, sc = ya.pow(c), sa.pow(c)
    mag = F.mse_loss(yc, sc)
    yz = yc * (y / ya)
    sz = sc * (s / sa)
    cplx = F.mse_loss(torch.view_as_real(yz), torch.view_as_real(sz))
    return mag + complex_weight * cplx


def vad_target(clean_spec: torch.Tensor, feat_scale: float, threshold_db: float = -55.0) -> torch.Tensor:
    """Per-frame speech label from the clean target's energy in 300-3400 Hz."""
    p = (clean_spec[..., 6:72].abs() * feat_scale).square().mean(-1)
    return (10 * torch.log10(p + 1e-12) > threshold_db).float()


class HushLoss(torch.nn.Module):
    def __init__(self, feat_scale: float, w_mrstft: float = 1.0, w_spec: float = 1.0, w_vad: float = 0.05) -> None:
        super().__init__()
        self.mr = MultiResStftLoss()
        self.feat_scale = feat_scale
        self.w = (w_mrstft, w_spec, w_vad)

    def forward(self, out: dict, enhanced_wave: torch.Tensor, target_wave: torch.Tensor, target_spec: torch.Tensor):
        # The output stream lags the input by DELAY samples.
        tgt = F.pad(target_wave, (DELAY, 0))[:, : enhanced_wave.shape[-1]]
        sc, lm = self.mr(enhanced_wave, tgt)
        spec = compressed_spectral_loss(out["spec"] * self.feat_scale, target_spec * self.feat_scale)
        vad = F.binary_cross_entropy(out["vad"].clamp(1e-6, 1 - 1e-6), vad_target(target_spec, self.feat_scale))
        total = self.w[0] * (sc + lm) + self.w[1] * spec + self.w[2] * vad
        return total, {"sc": sc.item(), "logmag": lm.item(), "spec": spec.item(), "vad": vad.item()}
