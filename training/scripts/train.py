"""Train HushNet on the prepared datasets.

    python scripts/train.py --index data/index --out runs/full
    python scripts/train.py --index data/index --out runs/lite --size lite
    python scripts/train.py ... --resume runs/full/last.pt

Defaults target one RTX 3060 (12 GB): batch 32 x 3 s, fp16 autocast,
400k steps, stops by itself after 160 h. The best checkpoint is exported
continuously to <out>/best.hwnn.
"""

import argparse

import _path  # noqa: F401

from hushnet.config import ModelConfig
from hushnet.data import MixConfig, MixDataset
from hushnet.model import HushNet
from hushnet.trainer import TrainConfig, Trainer


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--index", required=True, help="directory with speech/noise/rir .jsonl (prepare_data.py)")
    p.add_argument("--out", default="runs/hushnet")
    p.add_argument("--size", choices=["full", "lite"], default="full")
    p.add_argument("--steps", type=int, default=400_000)
    p.add_argument("--batch", type=int, default=32)
    p.add_argument("--seconds", type=float, default=3.0)
    p.add_argument("--lr", type=float, default=1e-3)
    p.add_argument("--workers", type=int, default=8)
    p.add_argument("--amp", choices=["fp16", "bf16", "off"], default="fp16")
    p.add_argument("--max-hours", type=float, default=160.0)
    p.add_argument("--val-items", type=int, default=512)
    p.add_argument("--resume", default=None)
    p.add_argument("--compile", action="store_true", help="torch.compile the model (Linux)")
    p.add_argument("--seed", type=int, default=0)
    a = p.parse_args()

    mix = MixConfig(seconds=a.seconds)
    train = MixDataset(a.index, "train", length=a.batch * 5_000, mix=mix, seed=a.seed)
    val = MixDataset(a.index, "val", length=a.val_items, mix=mix, seed=1234)
    model = HushNet(ModelConfig.by_name(a.size))
    print(f"HushNet-{a.size}: {model.num_params():,} parameters; "
          f"{len(train.speech)} speech / {len(train.noise)} noise / {len(train.rir)} RIR files")
    cfg = TrainConfig(out_dir=a.out, steps=a.steps, batch_size=a.batch, lr=a.lr, workers=a.workers, amp=a.amp,
                      max_hours=a.max_hours, seed=a.seed, compile=a.compile)
    t = Trainer(model, train, val, cfg)
    if a.resume:
        t.resume(a.resume)
        print(f"resumed at step {t.step}")
    best = t.fit()
    print(f"done; best model: {best}")


if __name__ == "__main__":
    main()
