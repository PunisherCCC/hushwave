"""Objective quality metrics: PESQ (wide-band), STOI, DNSMOS P.835.

All three are optional imports so training still runs without them; the
validation report just omits what is unavailable.
"""

from __future__ import annotations

import urllib.request
from pathlib import Path

import numpy as np

SR = 48_000
DNSMOS_URL = "https://raw.githubusercontent.com/microsoft/DNS-Challenge/master/DNSMOS/DNSMOS/sig_bak_ovr.onnx"


def _to16k(x: np.ndarray) -> np.ndarray:
    try:
        import soxr

        return soxr.resample(x, SR, 16_000, quality="HQ").astype(np.float32)
    except ImportError:
        from scipy.signal import resample_poly

        return resample_poly(x, 1, 3).astype(np.float32)


def pesq_wb(clean: np.ndarray, enhanced: np.ndarray) -> float | None:
    try:
        from pesq import pesq
    except ImportError:
        return None
    try:
        return float(pesq(16_000, _to16k(clean), _to16k(enhanced), "wb"))
    except Exception:  # silent clips etc.
        return None


def stoi(clean: np.ndarray, enhanced: np.ndarray) -> float | None:
    try:
        from pystoi import stoi as _stoi
    except ImportError:
        return None
    try:
        return float(_stoi(clean, enhanced, SR, extended=False))
    except Exception:
        return None


class Dnsmos:
    """DNSMOS P.835 (SIG / BAK / OVRL), non-personalised, as in Microsoft's
    dnsmos_local.py (9.01 s windows, 1 s hop, polynomial mapping)."""

    INPUT_LENGTH = 9.01
    P_OVR = np.poly1d([-0.06766283, 1.11546468, 0.04602535])
    P_SIG = np.poly1d([-0.08397278, 1.22083953, 0.0052439])
    P_BAK = np.poly1d([-0.13166888, 1.60915514, -0.39604546])

    def __init__(self, model_path: str | Path, threads: int = 0) -> None:
        """`threads` > 0 limits ONNX Runtime's threads (one per worker
        process when many clips are scored in parallel)."""
        import onnxruntime as ort

        path = Path(model_path)
        if not path.exists():
            path.parent.mkdir(parents=True, exist_ok=True)
            urllib.request.urlretrieve(DNSMOS_URL, path)
        opts = ort.SessionOptions()
        if threads > 0:
            opts.intra_op_num_threads = threads
            opts.inter_op_num_threads = 1
        self.sess = ort.InferenceSession(str(path), sess_options=opts, providers=["CPUExecutionProvider"])

    @staticmethod
    def try_create(model_path: str | Path) -> "Dnsmos | None":
        try:
            return Dnsmos(model_path)
        except Exception:
            return None

    def __call__(self, audio48k: np.ndarray) -> dict[str, float]:
        audio = _to16k(audio48k)
        need = int(self.INPUT_LENGTH * 16_000)
        while len(audio) < need:
            audio = np.concatenate([audio, audio])
        hops = int(np.floor(len(audio) / 16_000) - self.INPUT_LENGTH) + 1
        sig, bak, ovr = [], [], []
        for i in range(max(hops, 1)):
            seg = audio[i * 16_000 : i * 16_000 + need]
            if len(seg) < need:
                continue
            s, b, o = self.sess.run(None, {"input_1": seg.astype(np.float32)[None, :]})[0][0]
            sig.append(self.P_SIG(s))
            bak.append(self.P_BAK(b))
            ovr.append(self.P_OVR(o))
        return {"SIG": float(np.mean(sig)), "BAK": float(np.mean(bak)), "OVRL": float(np.mean(ovr))}
