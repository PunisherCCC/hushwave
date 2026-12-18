"""HushNet v1 (PyTorch). Must stay identical to model/src/net.rs.

Per 10 ms frame (481-bin spectrum of the low-delay STFT):

  ERB features [1, 32]   -> conv(2x3) -> conv(1x3, s2) -> conv(1x3, s2) -> conv(1x3) -> FC -> ReLU -+
  DF features  [2, 96]   -> conv(2x3) -> conv(1x3, s2) -----------------------------------> FC -> ReLU -+
                                                                                                        sum
                                                                                                         |
                                                                                                   GRU (enc)
                    +----------------------------------------------+--------------------------------+
            FC -> sigmoid: 32 ERB gains                 FC -> sigmoid: VAD          GRU -> FC -> tanh: deep filter
                                                                                    (96 bins x 5 taps, complex)

Convs are causal in time (left padding kt-1 frames) and "same"-padded in
frequency; every conv is followed by ReLU.
"""

from __future__ import annotations

import torch
from torch import nn
from torch.nn import functional as F

from .config import ModelConfig
from .features import band_index, erb_features, spec_features


class CausalConv(nn.Conv2d):
    def __init__(self, cin: int, cout: int, kt: int, stride: int) -> None:
        super().__init__(cin, cout, (kt, 3), stride=(1, stride), padding=(0, 1))
        self.kt = kt

    def forward(self, x: torch.Tensor) -> torch.Tensor:  # [B, C, T, F]
        if self.kt > 1:
            x = F.pad(x, (0, 0, self.kt - 1, 0))
        return super().forward(x)


def flatten_frames(x: torch.Tensor) -> torch.Tensor:
    """[B, C, T, F] -> [B, T, C*F] (channel-major, as in Rust)."""
    b, c, t, f = x.shape
    return x.permute(0, 2, 1, 3).reshape(b, t, c * f)


class Encoder(nn.Module):
    def __init__(self, cfg: ModelConfig) -> None:
        super().__init__()
        c, h = cfg.conv_ch, cfg.hidden
        self.erb_conv0 = CausalConv(1, c, 2, 1)
        self.erb_conv1 = CausalConv(c, c, 1, 2)
        self.erb_conv2 = CausalConv(c, c, 1, 2)
        self.erb_conv3 = CausalConv(c, c, 1, 1)
        self.df_conv0 = CausalConv(2, c, 2, 1)
        self.df_conv1 = CausalConv(c, c, 1, 2)
        self.erb_fc = nn.Linear(c * (cfg.nb_erb // 4), h)
        self.df_fc = nn.Linear(c * (cfg.nb_df // 2), h)
        self.gru = nn.GRU(h, h, batch_first=True)

    def forward(self, erb: torch.Tensor, dfx: torch.Tensor) -> torch.Tensor:
        e = F.relu(self.erb_conv0(erb))
        e = F.relu(self.erb_conv1(e))
        e = F.relu(self.erb_conv2(e))
        e = F.relu(self.erb_conv3(e))
        d = F.relu(self.df_conv0(dfx))
        d = F.relu(self.df_conv1(d))
        emb = F.relu(self.erb_fc(flatten_frames(e))) + F.relu(self.df_fc(flatten_frames(d)))
        h, _ = self.gru(emb)
        return h


class Head(nn.Module):
    def __init__(self, h: int, n: int) -> None:
        super().__init__()
        self.out = nn.Linear(h, n)


class DfDecoder(nn.Module):
    def __init__(self, cfg: ModelConfig) -> None:
        super().__init__()
        self.gru = nn.GRU(cfg.hidden, cfg.hidden, batch_first=True)
        self.out = nn.Linear(cfg.hidden, cfg.nb_df * cfg.df_order * 2)


class HushNet(nn.Module):
    def __init__(self, cfg: ModelConfig | None = None) -> None:
        super().__init__()
        self.cfg = cfg or ModelConfig()
        c = self.cfg
        self.enc = Encoder(c)
        self.erb_dec = Head(c.hidden, c.nb_erb)
        self.vad = Head(c.hidden, 1)
        self.df_dec = DfDecoder(c)
        self.register_buffer("band_idx", band_index(c), persistent=False)

    def forward(self, spec: torch.Tensor) -> dict[str, torch.Tensor]:
        """spec: complex [B, T, F] (noisy). Returns enhanced spec and heads."""
        c = self.cfg
        erb = erb_features(spec, c, self.band_idx).unsqueeze(1)  # [B, 1, T, E]
        dfx = spec_features(spec, c)                             # [B, 2, T, D]
        h = self.enc(erb, dfx)                                   # [B, T, H]
        gains = torch.sigmoid(self.erb_dec.out(h)).float()       # [B, T, E]
        vad = torch.sigmoid(self.vad.out(h)).squeeze(-1).float() # [B, T]
        h2, _ = self.df_dec.gru(h)
        b, t, _ = h2.shape
        coefs = torch.tanh(self.df_dec.out(h2)).float().view(b, t, c.nb_df, c.df_order, 2)
        enhanced = self.apply(spec, gains, coefs)
        return {"spec": enhanced, "gains": gains, "coefs": coefs, "vad": vad}

    def apply(self, spec: torch.Tensor, gains: torch.Tensor, coefs: torch.Tensor) -> torch.Tensor:
        c = self.cfg
        bin_gains = gains[..., self.band_idx]                    # [B, T, F]
        out = spec * bin_gains
        # Deep filter on the low bins: Y_t = sum_i C_{t,i} X_{t-i}.
        x = spec[..., : c.nb_df]
        xp = F.pad(torch.view_as_real(x), (0, 0, 0, 0, c.df_order - 1, 0))  # [B, T+o-1, D, 2]
        xp = torch.view_as_complex(xp.contiguous())
        cc = torch.view_as_complex(coefs.contiguous())           # [B, T, D, o]
        t = x.shape[1]
        y = torch.zeros_like(x)
        for i in range(c.df_order):
            # X_{t-i} is at padded index t + (o-1) - i.
            start = c.df_order - 1 - i
            y = y + cc[..., i] * xp[:, start : start + t]
        return torch.cat([y, out[..., c.nb_df :]], dim=-1)

    def num_params(self) -> int:
        return sum(p.numel() for p in self.parameters())
