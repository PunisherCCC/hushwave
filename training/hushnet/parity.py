"""Reference data for the Rust parity test (model/src/bin/hushnet-parity.rs).

File layout (little-endian):
  "HWPR", u32 version=1, u32 frames, u32 bins, u32 nb_erb, u32 coef_len
  per frame: f32 spec_in[2*bins] (interleaved re/im), f32 gains[nb_erb],
             f32 coefs[coef_len], f32 vad, f32 spec_out[2*bins]
"""

from __future__ import annotations

import struct
from pathlib import Path

import torch

from .model import HushNet


@torch.no_grad()
def write_reference(model: HushNet, spec: torch.Tensor, path: str | Path) -> None:
    """spec: complex [1, T, F]. Runs the model on the whole sequence (the
    training-time code path); Rust replays it frame by frame."""
    model.eval()
    out = model(spec)
    c = model.cfg
    t, f = spec.shape[1], spec.shape[2]
    coef_len = c.nb_df * c.df_order * 2
    b = bytearray(b"HWPR")
    b += struct.pack("<5I", 1, t, f, c.nb_erb, coef_len)
    sin = torch.view_as_real(spec[0]).reshape(t, -1)
    sout = torch.view_as_real(out["spec"][0]).reshape(t, -1)
    gains = out["gains"][0]
    coefs = out["coefs"][0].reshape(t, -1)
    vad = out["vad"][0]
    for i in range(t):
        for arr in (sin[i], gains[i], coefs[i], vad[i : i + 1], sout[i]):
            b += arr.to(torch.float32).contiguous().numpy().astype("<f4").tobytes()
    Path(path).write_bytes(bytes(b))
