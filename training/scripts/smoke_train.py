"""End-to-end smoke test on synthetic data (no datasets, CPU is fine):
train a few hundred steps, export .hwnn, write a parity reference and run
the Rust parity check.

    python scripts/smoke_train.py --steps 300 --out runs/smoke
"""

import argparse
import subprocess
import sys
from pathlib import Path

import torch

import _path  # noqa: F401

from hushnet.config import ModelConfig
from hushnet.export import read_hwnn
from hushnet.model import HushNet
from hushnet.parity import write_reference
from hushnet.stft import LowDelayStft
from hushnet.synthetic import SyntheticDataset
from hushnet.trainer import TrainConfig, Trainer

ROOT = Path(__file__).resolve().parents[2]


def main() -> None:
    p = argparse.ArgumentParser()
    p.add_argument("--steps", type=int, default=300)
    p.add_argument("--size", choices=["full", "lite"], default="lite")
    p.add_argument("--out", default="runs/smoke")
    p.add_argument("--batch", type=int, default=8)
    p.add_argument("--workers", type=int, default=2)
    a = p.parse_args()

    torch.set_num_threads(max(1, torch.get_num_threads()))
    model = HushNet(ModelConfig.by_name(a.size))
    train = SyntheticDataset(length=a.batch * 50, seconds=2.0, seed=0)
    val = SyntheticDataset(length=32, seconds=2.0, seed=99, split="val")
    cfg = TrainConfig(out_dir=a.out, steps=a.steps, batch_size=a.batch, lr=2e-3, warmup=20, amp="off",
                      val_every=max(50, a.steps // 4), metrics_every=10**9, log_every=25, workers=a.workers)
    t = Trainer(model, train, val, cfg, device="cpu")
    first = t.validate(False)["val_loss"]
    best = t.fit()
    last = t.validate(False)["val_loss"]
    print(f"val loss {first:.4f} -> {last:.4f}")

    # Parity: reload the exported file (exactly what Rust loads).
    m = read_hwnn(best)
    st = LowDelayStft()
    noisy = val[0]["noisy"][None]
    ref = Path(a.out) / "parity.hwpr"
    write_reference(m, st(noisy), ref)
    exe = ROOT / "target" / "release" / ("hushnet-parity.exe" if sys.platform == "win32" else "hushnet-parity")
    cmd = [str(exe), str(best), str(ref)] if exe.exists() else \
        ["cargo", "run", "--release", "-q", "-p", "hushwave-model", "--bin", "hushnet-parity", "--", str(best), str(ref)]
    r = subprocess.run(cmd, cwd=ROOT)
    ok = r.returncode == 0 and last < first
    print("SMOKE TEST:", "PASS" if ok else "FAIL")
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
