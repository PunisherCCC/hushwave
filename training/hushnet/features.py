"""Input features, identical to model/src/features.rs."""

from __future__ import annotations

import torch

from .config import ModelConfig


def erb_features(spec: torch.Tensor, cfg: ModelConfig, widths_index: torch.Tensor) -> torch.Tensor:
    """spec: complex [B, T, F] -> [B, T, nb_erb] running-normalised dB.

    m_t = a m_{t-1} + (1 - a) x_t ;  f_t = (x_t - m_t) / 40
    """
    s2 = cfg.feat_scale * cfg.feat_scale
    p = (spec.real.square() + spec.imag.square()) * s2  # [B, T, F]
    b, t, _ = p.shape
    band = torch.zeros(b, t, cfg.nb_erb, dtype=p.dtype, device=p.device)
    band.index_add_(2, widths_index, p)
    counts = torch.tensor(cfg.erb_widths, dtype=p.dtype, device=p.device)
    db = 10.0 * torch.log10(band / counts + 1e-10)
    a = cfg.norm_alpha
    m = torch.tensor(cfg.erb_mean_init, dtype=p.dtype, device=p.device).expand(b, -1)
    out = []
    for i in range(t):
        m = a * m + (1.0 - a) * db[:, i]
        out.append((db[:, i] - m) / 40.0)
    return torch.stack(out, dim=1)


def spec_features(spec: torch.Tensor, cfg: ModelConfig) -> torch.Tensor:
    """spec: complex [B, T, F] -> real [B, 2, T, nb_df] unit-normalised.

    u_t = a u_{t-1} + (1 - a) |s X_t| ;  out = s X_t / sqrt(u_t)
    """
    x = spec[..., : cfg.nb_df] * cfg.feat_scale
    re, im = x.real, x.imag
    mag = torch.sqrt(re * re + im * im)
    a = cfg.norm_alpha
    b, t, _ = mag.shape
    u = torch.tensor(cfg.unit_norm_init, dtype=mag.dtype, device=mag.device).expand(b, -1)
    us = []
    for i in range(t):
        u = a * u + (1.0 - a) * mag[:, i]
        us.append(u)
    inv = 1.0 / torch.sqrt(torch.stack(us, dim=1))
    return torch.stack([re * inv, im * inv], dim=1)


def band_index(cfg: ModelConfig, device=None) -> torch.Tensor:
    """Band number of every bin (for index_add / gain expansion)."""
    idx = []
    for b, w in enumerate(cfg.erb_widths):
        idx += [b] * w
    return torch.tensor(idx, dtype=torch.long, device=device)
