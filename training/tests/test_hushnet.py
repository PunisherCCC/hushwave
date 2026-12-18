"""Unit tests for the training pipeline:  python -m unittest discover -s tests"""

import json
import sys
import tempfile
import unittest
from pathlib import Path

import numpy as np
import soundfile as sf
import torch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from hushnet import augment as aug  # noqa: E402
from hushnet.config import ModelConfig, erb_widths  # noqa: E402
from hushnet.data import MixConfig, MixDataset  # noqa: E402
from hushnet.export import read_hwnn, write_hwnn  # noqa: E402
from hushnet.features import band_index, erb_features, spec_features  # noqa: E402
from hushnet.loss import HushLoss, compressed_spectral_loss  # noqa: E402
from hushnet.model import HushNet  # noqa: E402
from hushnet.stft import DELAY, LowDelayStft  # noqa: E402


class TestConfig(unittest.TestCase):
    def test_erb_layout(self):
        w = erb_widths()
        self.assertEqual(len(w), 32)
        self.assertEqual(sum(w), 481)
        self.assertTrue(all(x >= 2 for x in w))
        self.assertEqual(w, sorted(w))  # wider bands at higher frequencies

    def test_sizes(self):
        self.assertTrue(1_000_000 <= HushNet(ModelConfig.full()).num_params() <= 2_000_000)
        self.assertLess(HushNet(ModelConfig.lite()).num_params(), 600_000)


class TestStft(unittest.TestCase):
    def test_perfect_reconstruction_with_delay(self):
        st = LowDelayStft()
        x = torch.randn(3, 48_000)
        y = st.inverse(st(x))
        self.assertEqual(y.shape, x.shape)
        self.assertLess((y[:, DELAY:] - x[:, :-DELAY]).abs().max().item(), 1e-5)

    def test_frame_count(self):
        self.assertEqual(LowDelayStft()(torch.zeros(1, 4800)).shape, (1, 10, 481))


class TestFeatures(unittest.TestCase):
    def test_erb_features_converge_to_zero_for_stationary_input(self):
        cfg = ModelConfig()
        spec = torch.full((1, 2000, 481), 100.0, dtype=torch.complex64)
        f = erb_features(spec, cfg, band_index(cfg))
        self.assertLess(f[0, -1].abs().max().item(), 1e-3)

    def test_spec_features_unit_norm(self):
        cfg = ModelConfig()
        spec = torch.full((1, 2000, 481), 3 + 4j, dtype=torch.complex64)
        f = spec_features(spec, cfg)
        mag = torch.sqrt(f[0, 0, -1] ** 2 + f[0, 1, -1] ** 2)
        expect = (5 * cfg.feat_scale) ** 0.5
        self.assertTrue(torch.allclose(mag, torch.full_like(mag, expect), rtol=1e-3))


class TestModel(unittest.TestCase):
    def test_causal(self):
        """Outputs up to frame t must not depend on later frames (required
        for frame-by-frame streaming in Rust)."""
        torch.manual_seed(0)
        m = HushNet(ModelConfig.lite()).eval()
        x = torch.randn(1, 40, 481, dtype=torch.complex64) * 50
        y = x.clone()
        y[:, 25:] = torch.randn(1, 15, 481, dtype=torch.complex64) * 50
        with torch.no_grad():
            a, b = m(x), m(y)
        for k in ("spec", "gains", "coefs", "vad"):
            self.assertTrue(torch.allclose(a[k][:, :25], b[k][:, :25], atol=1e-6), k)
            self.assertFalse(torch.allclose(a[k][:, 25:], b[k][:, 25:]), k)

    def test_export_round_trip(self):
        m = HushNet(ModelConfig.lite())
        with tempfile.TemporaryDirectory() as d:
            p = Path(d) / "m.hwnn"
            write_hwnn(m, p)
            m2 = read_hwnn(p)
            self.assertEqual(m2.cfg.erb_widths, m.cfg.erb_widths)
            for (k, v), (_, w) in zip(m.state_dict().items(), m2.state_dict().items()):
                self.assertTrue(torch.equal(v, w), k)
            raw = bytearray(p.read_bytes())
            raw[100] ^= 1
            p.write_bytes(bytes(raw))
            with self.assertRaises(ValueError):
                read_hwnn(p)


class TestLoss(unittest.TestCase):
    def test_zero_for_perfect_output(self):
        s = torch.randn(2, 10, 481, dtype=torch.complex64)
        self.assertLess(compressed_spectral_loss(s, s).item(), 1e-9)

    def test_finite_and_differentiable(self):
        torch.manual_seed(0)
        m = HushNet(ModelConfig.lite())
        st = LowDelayStft()
        target = torch.randn(2, 9600) * 0.1
        noisy = target + torch.randn(2, 9600) * 0.05
        out = m(st(noisy))
        y = st.inverse(out["spec"])
        loss, parts = HushLoss(m.cfg.feat_scale)(out, y, target, st(target))
        loss.backward()
        self.assertTrue(torch.isfinite(loss))
        self.assertTrue(all(p.grad is not None for p in m.parameters()))


class TestAugment(unittest.TestCase):
    def test_identity_rir_keeps_signal(self):
        x = np.random.default_rng(0).standard_normal(4800).astype(np.float32)
        rir = np.zeros(1000, np.float32)
        rir[100] = 0.5
        rev, tgt = aug.apply_rir(x, rir)
        self.assertLess(np.abs(rev - x).max(), 1e-4)
        self.assertLess(np.abs(tgt - x).max(), 1e-4)

    def test_clicks_and_hum(self):
        rng = np.random.default_rng(1)
        self.assertGreater(aug.rms(aug.keyboard_clicks(rng, 48_000)), 0)
        self.assertGreater(aug.rms(aug.hum(rng, 48_000)), 0.1)


class TestData(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        d = Path(self.dir.name)
        rng = np.random.default_rng(0)
        entries = {"speech": [], "noise": [], "rir": []}
        for kind, sr, secs, n in (("speech", 24_000, 4.0, 3), ("noise", 44_100, 5.0, 3), ("rir", 48_000, 0.5, 2)):
            for i in range(n):
                p = d / f"{kind}{i}.wav"
                x = rng.standard_normal(int(sr * secs)).astype(np.float32) * 0.1
                if kind == "rir":
                    x *= np.exp(-np.arange(len(x)) / 2000.0).astype(np.float32)
                sf.write(p, x, sr)
                for split in ("train", "val"):
                    entries[kind].append({"path": str(p), "sr": sr, "frames": len(x), "channels": 1, "split": split})
        for kind, es in entries.items():
            (d / f"{kind}.jsonl").write_text("\n".join(json.dumps(e) for e in es))

    def tearDown(self):
        self.dir.cleanup()

    def test_mixture_and_snr(self):
        mix = MixConfig(p_reverb=0, p_second_noise=0, p_clicks=0, p_hum=0, p_eq=0, p_noise_only=0,
                        gain_db_min=0, gain_db_max=0, snr_min=10, snr_max=10)
        ds = MixDataset(self.dir.name, "train", length=4, mix=mix)
        item = ds[0]
        self.assertEqual(item["noisy"].shape, (144_000,))
        noise = (item["noisy"] - item["target"]).numpy()
        snr = 20 * np.log10(aug.active_rms(item["target"].numpy()) / aug.rms(noise))
        self.assertAlmostEqual(snr, 10.0, delta=0.2)

    def test_validation_is_deterministic(self):
        ds = MixDataset(self.dir.name, "val", length=4)
        self.assertTrue(torch.equal(ds[2]["noisy"], ds[2]["noisy"]))
        ds2 = MixDataset(self.dir.name, "train", length=4)
        a = ds2[1]["noisy"]
        ds2.set_epoch(1)
        self.assertFalse(torch.equal(a, ds2[1]["noisy"]))

    def test_full_augmentation_is_finite_and_bounded(self):
        ds = MixDataset(self.dir.name, "train", length=20, mix=MixConfig(p_reverb=1, p_clicks=1, p_hum=1, p_eq=1))
        for i in range(5):
            item = ds[i]
            self.assertTrue(torch.isfinite(item["noisy"]).all())
            self.assertLessEqual(item["noisy"].abs().max().item(), 1.0)


if __name__ == "__main__":
    unittest.main()
