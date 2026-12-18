"""Training loop shared by scripts/train.py and scripts/smoke_train.py."""

from __future__ import annotations

import csv
import math
import time
from dataclasses import dataclass, asdict
from pathlib import Path

import numpy as np
import torch

from .export import write_hwnn
from .loss import HushLoss
from .metrics import Dnsmos, pesq_wb, stoi
from .model import HushNet
from .stft import DELAY, LowDelayStft


@dataclass
class TrainConfig:
    out_dir: str = "runs/hushnet"
    steps: int = 400_000
    batch_size: int = 32
    lr: float = 1e-3
    lr_min: float = 1e-5
    warmup: int = 2_000
    weight_decay: float = 1e-4
    grad_clip: float = 1.0
    amp: str = "fp16"            # fp16 | bf16 | off
    val_every: int = 2_000
    metrics_every: int = 10_000
    metrics_items: int = 64
    log_every: int = 50
    max_hours: float = 160.0     # stop gracefully before the 7-day budget
    workers: int = 8
    seed: int = 0
    compile: bool = False


def lr_at(step: int, c: TrainConfig) -> float:
    if step < c.warmup:
        return c.lr * (step + 1) / c.warmup
    p = min(1.0, (step - c.warmup) / max(1, c.steps - c.warmup))
    return c.lr_min + 0.5 * (c.lr - c.lr_min) * (1 + math.cos(math.pi * p))


class Trainer:
    def __init__(self, model: HushNet, train_set, val_set, cfg: TrainConfig, device: str | None = None) -> None:
        self.cfg = cfg
        self.device = torch.device(device or ("cuda" if torch.cuda.is_available() else "cpu"))
        torch.manual_seed(cfg.seed)
        self.model = model.to(self.device)
        self.stft = LowDelayStft().to(self.device)
        self.loss = HushLoss(model.cfg.feat_scale).to(self.device)
        self.opt = torch.optim.AdamW(model.parameters(), lr=cfg.lr, weight_decay=cfg.weight_decay)
        use_amp = cfg.amp != "off" and self.device.type == "cuda"
        self.amp_dtype = {"fp16": torch.float16, "bf16": torch.bfloat16}.get(cfg.amp, torch.float32)
        self.use_amp = use_amp
        self.scaler = torch.amp.GradScaler("cuda", enabled=use_amp and cfg.amp == "fp16")
        if self.device.type == "cuda":
            torch.backends.cudnn.benchmark = True
        self.train_set, self.val_set = train_set, val_set
        kw = dict(batch_size=cfg.batch_size, num_workers=cfg.workers, pin_memory=self.device.type == "cuda",
                  drop_last=True, persistent_workers=cfg.workers > 0)
        self.train_loader = torch.utils.data.DataLoader(train_set, shuffle=True, **kw)
        self.val_loader = torch.utils.data.DataLoader(val_set, shuffle=False, **{**kw, "drop_last": False})
        self.out = Path(cfg.out_dir)
        self.out.mkdir(parents=True, exist_ok=True)
        self.step = 0
        self.best = float("inf")
        self.dnsmos = None
        self.forward = torch.compile(self.model) if cfg.compile else self.model

    # -- checkpoints ---------------------------------------------------------
    def save(self, name: str) -> None:
        torch.save({"model": self.model.state_dict(), "opt": self.opt.state_dict(), "scaler": self.scaler.state_dict(),
                    "step": self.step, "best": self.best, "model_cfg": asdict(self.model.cfg),
                    "train_cfg": asdict(self.cfg)}, self.out / name)

    def resume(self, path: str | Path) -> None:
        ck = torch.load(path, map_location=self.device, weights_only=False)
        self.model.load_state_dict(ck["model"])
        self.opt.load_state_dict(ck["opt"])
        self.scaler.load_state_dict(ck["scaler"])
        self.step, self.best = ck["step"], ck["best"]

    # -- one batch -------------------------------------------------------------
    def run_batch(self, batch: dict) -> tuple[torch.Tensor, dict, dict, torch.Tensor]:
        noisy = batch["noisy"].to(self.device, non_blocking=True)
        target = batch["target"].to(self.device, non_blocking=True)
        x = self.stft(noisy)
        s = self.stft(target)
        with torch.autocast(self.device.type, dtype=self.amp_dtype, enabled=self.use_amp):
            out = self.forward(x)
        out = {k: v.float() if not torch.is_complex(v) else v for k, v in out.items()}
        y = self.stft.inverse(out["spec"])
        total, parts = self.loss(out, y, target, s)
        return total, parts, out, y

    @torch.no_grad()
    def validate(self, with_metrics: bool) -> dict:
        self.model.eval()
        losses, n = 0.0, 0
        pesq_in, pesq_out, stoi_in, stoi_out, ovrl = [], [], [], [], []
        if with_metrics and self.dnsmos is None:
            self.dnsmos = Dnsmos.try_create(self.out / "dnsmos" / "sig_bak_ovr.onnx")
        for batch in self.val_loader:
            total, _, _, y = self.run_batch(batch)
            losses += total.item() * len(batch["noisy"])
            n += len(batch["noisy"])
            if with_metrics and len(pesq_out) < self.cfg.metrics_items:
                yy = y[:, DELAY:].cpu().numpy()
                for i in range(len(yy)):
                    if len(pesq_out) >= self.cfg.metrics_items:
                        break
                    clean = batch["target"][i].numpy()[: yy.shape[1]]
                    noisy = batch["noisy"][i].numpy()[: yy.shape[1]]
                    if np.abs(clean).max() < 1e-4:
                        continue
                    for fn, a, b in ((pesq_wb, pesq_in, pesq_out), (stoi, stoi_in, stoi_out)):
                        vi, vo = fn(clean, noisy), fn(clean, yy[i])
                        if vi is not None and vo is not None:
                            a.append(vi)
                            b.append(vo)
                    if self.dnsmos is not None:
                        ovrl.append(self.dnsmos(yy[i])["OVRL"])
        self.model.train()
        r = {"val_loss": losses / max(n, 1)}
        if pesq_out:
            r.update(pesq_noisy=float(np.mean(pesq_in)), pesq=float(np.mean(pesq_out)))
        if stoi_out:
            r.update(stoi_noisy=float(np.mean(stoi_in)), stoi=float(np.mean(stoi_out)))
        if ovrl:
            r.update(dnsmos_ovrl=float(np.mean(ovrl)))
        return r

    # -- main loop -------------------------------------------------------------
    def fit(self) -> Path:
        c = self.cfg
        start = time.time()
        log = open(self.out / "log.csv", "a", newline="")
        writer = csv.writer(log)
        if log.tell() == 0:
            writer.writerow(["step", "lr", "loss", "sc", "logmag", "spec", "vad", "val_loss", "pesq", "stoi", "dnsmos_ovrl", "hours"])
        epoch = 0
        self.model.train()
        done = False
        while not done:
            if hasattr(self.train_set, "set_epoch"):
                self.train_set.set_epoch(epoch)
            for batch in self.train_loader:
                lr = lr_at(self.step, c)
                for g in self.opt.param_groups:
                    g["lr"] = lr
                total, parts, _, _ = self.run_batch(batch)
                self.opt.zero_grad(set_to_none=True)
                self.scaler.scale(total).backward()
                self.scaler.unscale_(self.opt)
                torch.nn.utils.clip_grad_norm_(self.model.parameters(), c.grad_clip)
                self.scaler.step(self.opt)
                self.scaler.update()
                self.step += 1
                hours = (time.time() - start) / 3600
                if self.step % c.log_every == 0:
                    print(f"step {self.step:>7}  lr {lr:.2e}  loss {total.item():.4f}  "
                          + "  ".join(f"{k} {v:.4f}" for k, v in parts.items()) + f"  {hours:.2f} h", flush=True)
                    writer.writerow([self.step, lr, total.item(), parts["sc"], parts["logmag"], parts["spec"], parts["vad"], "", "", "", "", hours])
                    log.flush()
                if self.step % c.val_every == 0 or self.step >= c.steps or hours >= c.max_hours:
                    r = self.validate(with_metrics=self.step % c.metrics_every == 0 or self.step >= c.steps)
                    print(f"[val] step {self.step}: " + "  ".join(f"{k} {v:.4f}" for k, v in r.items()), flush=True)
                    writer.writerow([self.step, lr, "", "", "", "", "", r["val_loss"], r.get("pesq", ""), r.get("stoi", ""), r.get("dnsmos_ovrl", ""), hours])
                    log.flush()
                    self.save("last.pt")
                    if r["val_loss"] < self.best:
                        self.best = r["val_loss"]
                        self.save("best.pt")
                        write_hwnn(self.model, self.out / "best.hwnn")
                if self.step >= c.steps or hours >= c.max_hours:
                    done = True
                    break
            epoch += 1
        log.close()
        write_hwnn(self.model, self.out / "last.hwnn")
        return self.out / "best.hwnn"
