"""Write / read the .hwnn weight format (see model/src/weights.rs)."""

from __future__ import annotations

import struct
import zlib
from pathlib import Path

import torch

from .config import ModelConfig
from .model import HushNet

MAGIC = b"HWNN"
FORMAT_VERSION = 1

# Tensor order in the file (the reader looks tensors up by name).
def tensor_names(model: HushNet) -> list[str]:
    return [k for k in model.state_dict().keys()]


def write_hwnn(model: HushNet, path: str | Path) -> int:
    """Serialise `model`; returns the file size in bytes."""
    c = model.cfg
    b = bytearray()
    u32 = lambda v: b.extend(struct.pack("<I", int(v)))
    f32 = lambda v: b.extend(struct.pack("<f", float(v)))
    b += MAGIC
    u32(FORMAT_VERSION)
    u32(c.arch)
    u32(c.sample_rate)
    for v in (c.fft_size, c.hop, c.nb_erb, c.nb_df, c.df_order, c.conv_ch, c.hidden):
        u32(v)
    f32(c.norm_alpha)
    f32(c.feat_scale)
    for w in c.erb_widths:
        u32(w)
    for v in list(c.erb_mean_init) + list(c.unit_norm_init):
        f32(v)
    sd = model.state_dict()
    u32(len(sd))
    for name, t in sd.items():
        t = t.detach().to(torch.float32).cpu().contiguous()
        if not torch.isfinite(t).all():
            raise ValueError(f"tensor {name} has NaN/Inf")
        nb = name.encode()
        u32(len(nb))
        b += nb
        u32(t.dim())
        for d in t.shape:
            u32(d)
        b += t.numpy().astype("<f4").tobytes()
    u32(zlib.crc32(bytes(b)) & 0xFFFFFFFF)
    Path(path).write_bytes(bytes(b))
    return len(b)


def read_hwnn(path: str | Path) -> HushNet:
    """Load a .hwnn file back into a PyTorch model (for checks/eval)."""
    data = Path(path).read_bytes()
    if data[:4] != MAGIC:
        raise ValueError("not a .hwnn file")
    body, (crc,) = data[:-4], struct.unpack("<I", data[-4:])
    if zlib.crc32(body) & 0xFFFFFFFF != crc:
        raise ValueError("checksum mismatch")
    pos = 4

    def take(fmt: str):
        nonlocal pos
        n = struct.calcsize(fmt)
        v = struct.unpack_from(fmt, body, pos)
        pos += n
        return v

    (ver,) = take("<I")
    if ver != FORMAT_VERSION:
        raise ValueError(f"unsupported version {ver}")
    arch, sr, fft, hop, ne, nd, order, ch, hid = take("<9I")
    alpha, scale = take("<2f")
    widths = list(take(f"<{ne}I"))
    mean_init = list(take(f"<{ne}f"))
    norm_init = list(take(f"<{nd}f"))
    cfg = ModelConfig(nb_erb=ne, nb_df=nd, df_order=order, conv_ch=ch, hidden=hid, feat_scale=scale,
                      sample_rate=sr, fft_size=fft, hop=hop, arch=arch, erb_widths=widths,
                      erb_mean_init=mean_init, unit_norm_init=norm_init)
    model = HushNet(cfg)
    (count,) = take("<I")
    sd = {}
    for _ in range(count):
        (n,) = take("<I")
        name = body[pos : pos + n].decode()
        pos += n
        (nd_,) = take("<I")
        dims = take(f"<{nd_}I")
        numel = 1
        for d in dims:
            numel *= d
        arr = torch.frombuffer(bytearray(body[pos : pos + 4 * numel]), dtype=torch.float32).reshape(dims)
        pos += 4 * numel
        sd[name] = arr.clone()
    model.load_state_dict(sd)
    return model
