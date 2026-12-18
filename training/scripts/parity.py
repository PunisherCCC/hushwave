"""Verify that the Rust inference (model/) matches PyTorch on a .hwnn file.

    python scripts/parity.py models/hushnet.hwnn [--wav noisy.wav] [--tolerance 1e-4]

Runs the exported model in PyTorch over a noisy signal (a WAV file, or a
synthetic one), writes the reference outputs, and runs the Rust
`hushnet-parity` tool on every SIMD kernel set (scalar, SSE2, AVX2+FMA).
Exit code 0 means max |error| < tolerance for gains, deep-filter
coefficients, VAD and the enhanced spectrum.
"""

import argparse
import subprocess
import sys
import tempfile
from pathlib import Path

import numpy as np
import soundfile as sf
import torch

import _path  # noqa: F401

from hushnet.data import resample
from hushnet.export import read_hwnn
from hushnet.parity import write_reference
from hushnet.stft import LowDelayStft
from hushnet.synthetic import SyntheticDataset

ROOT = Path(__file__).resolve().parents[2]


def main() -> None:
    p = argparse.ArgumentParser()
    p.add_argument("model")
    p.add_argument("--wav", default=None)
    p.add_argument("--seconds", type=float, default=10.0)
    p.add_argument("--tolerance", type=float, default=1e-4)
    a = p.parse_args()

    if a.wav:
        x, sr = sf.read(a.wav, dtype="float32", always_2d=True)
        x = resample(x.mean(1), sr)[: int(a.seconds * 48_000)]
    else:
        x = SyntheticDataset(length=1, seconds=a.seconds, seed=7, split="val")[0]["noisy"].numpy()
    model = read_hwnn(a.model)
    spec = LowDelayStft()(torch.from_numpy(np.ascontiguousarray(x))[None])
    with tempfile.TemporaryDirectory() as td:
        ref = Path(td) / "ref.hwpr"
        write_reference(model, spec, ref)
        exe = ROOT / "target" / "release" / ("hushnet-parity.exe" if sys.platform == "win32" else "hushnet-parity")
        cmd = [str(exe)] if exe.exists() else ["cargo", "run", "--release", "-q", "-p", "hushwave-model", "--bin", "hushnet-parity", "--"]
        r = subprocess.run(cmd + [str(Path(a.model).resolve()), str(ref), "--tolerance", str(a.tolerance)], cwd=ROOT)
    print("PARITY:", "PASS" if r.returncode == 0 else "FAIL")
    sys.exit(r.returncode)


if __name__ == "__main__":
    main()
