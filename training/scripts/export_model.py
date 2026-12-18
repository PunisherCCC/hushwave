"""Export a training checkpoint to the .hwnn format shipped with the app.

    python scripts/export_model.py runs/full/best.pt models/hushnet.hwnn
    python scripts/export_model.py runs/lite/best.pt models/hushnet-lite.hwnn
"""

import argparse
from pathlib import Path

import torch

import _path  # noqa: F401

from hushnet.config import ModelConfig
from hushnet.export import read_hwnn, write_hwnn
from hushnet.model import HushNet


def main() -> None:
    p = argparse.ArgumentParser()
    p.add_argument("checkpoint")
    p.add_argument("output")
    a = p.parse_args()
    ck = torch.load(a.checkpoint, map_location="cpu", weights_only=False)
    cfg = ModelConfig(**ck["model_cfg"])
    model = HushNet(cfg)
    model.load_state_dict(ck["model"])
    Path(a.output).parent.mkdir(parents=True, exist_ok=True)
    n = write_hwnn(model, a.output)
    back = read_hwnn(a.output)
    for (k, v), (_, w) in zip(model.state_dict().items(), back.state_dict().items()):
        if not torch.equal(v, w):
            raise SystemExit(f"round-trip mismatch in {k}")
    print(f"{a.output}: {n / 1e6:.2f} MB, {model.num_params():,} parameters, step {ck.get('step')}")


if __name__ == "__main__":
    main()
