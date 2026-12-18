"""Evaluate a model: PESQ (wb), STOI and DNSMOS on the validation mixtures,
before and after enhancement, and optionally enhance a folder of WAVs.

    python scripts/evaluate.py models/hushnet.hwnn --index data/index --items 200
    python scripts/evaluate.py models/hushnet.hwnn --enhance noisy_dir/ out_dir/
"""

import argparse
from pathlib import Path

import numpy as np
import soundfile as sf
import torch

import _path  # noqa: F401

from hushnet.data import MixDataset, resample
from hushnet.export import read_hwnn
from hushnet.metrics import Dnsmos, pesq_wb, stoi
from hushnet.stft import DELAY, LowDelayStft


@torch.no_grad()
def enhance(model, st: LowDelayStft, x: np.ndarray) -> np.ndarray:
    spec = st(torch.from_numpy(np.ascontiguousarray(x))[None])
    y = st.inverse(model(spec)["spec"])[0].numpy()
    return np.concatenate([y[DELAY:], np.zeros(DELAY, np.float32)])[: len(x)]


def main() -> None:
    p = argparse.ArgumentParser()
    p.add_argument("model")
    p.add_argument("--index", default=None)
    p.add_argument("--items", type=int, default=200)
    p.add_argument("--enhance", nargs=2, metavar=("IN_DIR", "OUT_DIR"))
    p.add_argument("--dnsmos-model", default="runs/dnsmos/sig_bak_ovr.onnx")
    a = p.parse_args()
    model = read_hwnn(a.model).eval()
    st = LowDelayStft()

    if a.enhance:
        src, dst = Path(a.enhance[0]), Path(a.enhance[1])
        dst.mkdir(parents=True, exist_ok=True)
        for f in sorted(src.glob("*.wav")):
            x, sr = sf.read(f, dtype="float32", always_2d=True)
            y = enhance(model, st, resample(x.mean(1), sr))
            sf.write(dst / f.name, y, 48_000, subtype="PCM_16")
            print(f"  {f.name}")

    if a.index:
        ds = MixDataset(a.index, "val", length=a.items, seed=1234)
        dnsmos = Dnsmos.try_create(a.dnsmos_model)
        rows = []
        for i in range(a.items):
            item = ds[i]
            clean, noisy = item["target"].numpy(), item["noisy"].numpy()
            if np.abs(clean).max() < 1e-4:
                continue
            y = enhance(model, st, noisy)
            r = {"pesq_in": pesq_wb(clean, noisy), "pesq": pesq_wb(clean, y),
                 "stoi_in": stoi(clean, noisy), "stoi": stoi(clean, y)}
            if dnsmos:
                d_in, d_out = dnsmos(noisy), dnsmos(y)
                r.update(ovrl_in=d_in["OVRL"], ovrl=d_out["OVRL"], sig=d_out["SIG"], bak=d_out["BAK"])
            rows.append(r)
        print(f"{len(rows)} validation mixtures")
        for k in rows[0]:
            vals = [r[k] for r in rows if r[k] is not None]
            if vals:
                print(f"  {k:8s} {np.mean(vals):.3f}")


if __name__ == "__main__":
    main()
