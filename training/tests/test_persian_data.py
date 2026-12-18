"""Tests for the Common Voice / cleanliness / licence parts of data
preparation. Needs only numpy and soundfile (no PyTorch):

    python -m unittest tests.test_persian_data
"""

import json
import math
import sys
import tempfile
import unittest
from pathlib import Path

import numpy as np
import soundfile as sf

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / "scripts"))

from hushnet import cleanliness, commonvoice  # noqa: E402
import prepare_data  # noqa: E402

SR = 48_000


def speech_like(seconds: float = 3.0, sr: int = SR, seed: int = 0) -> np.ndarray:
    """Voiced harmonics plus fricative noise up to ~10 kHz, in syllables."""
    rng = np.random.default_rng(seed)
    t = np.arange(int(seconds * sr)) / sr
    f0 = 140 + 30 * np.sin(2 * np.pi * 0.7 * t)
    phase = 2 * np.pi * np.cumsum(f0) / sr
    voiced = sum(np.sin(k * phase) / k for k in range(1, 40))
    fric = rng.standard_normal(len(t))
    spec = np.fft.rfft(fric)
    f = np.fft.rfftfreq(len(t), 1 / sr)
    spec[(f < 3000) | (f > 10_000)] = 0
    fric = np.fft.irfft(spec, len(t))
    env = 0.5 * (1 + np.sin(2 * np.pi * 3 * t)) ** 2
    x = (voiced / 4 + 0.3 * fric / fric.std()) * env
    return (0.1 * x / np.abs(x).max()).astype(np.float32)


def lowpass(x: np.ndarray, cutoff: float, sr: int = SR) -> np.ndarray:
    spec = np.fft.rfft(x)
    spec[np.fft.rfftfreq(len(x), 1 / sr) > cutoff] = 0
    return np.fft.irfft(spec, len(x)).astype(np.float32)


class TestCommonVoice(unittest.TestCase):
    def make_corpus(self, d: Path) -> Path:
        lang = d / "cv-corpus-25.0" / "fa"
        (lang / "clips").mkdir(parents=True)
        lines = ["client_id\tpath\tsentence\tup_votes\tdown_votes\tage\tgender"]
        for spk, n, g in (("aaa", 5, "male_masculine"), ("bbb", 2, "female_feminine"), ("ccc", 1, "")):
            for i in range(n):
                lines.append(f'{spk}\tcommon_voice_fa_{spk}{i}.mp3\tسلام "دنیا" {i}\t2\t0\t\t{g}')
        (lang / "validated.tsv").write_text("\n".join(lines) + "\n", encoding="utf-8")
        return lang

    def test_tsv_and_selection(self):
        with tempfile.TemporaryDirectory() as td:
            lang = self.make_corpus(Path(td))
            self.assertEqual(commonvoice.find_corpora(Path(td)), [lang])
            rows = commonvoice.read_tsv(lang / "validated.tsv")
            self.assertEqual(len(rows), 8)
            self.assertEqual(rows[0]["sentence"], 'سلام "دنیا" 0')  # quotes kept, no merging of lines
            capped = commonvoice.select_clips(rows, 3)
            self.assertEqual(len(capped), 3 + 2 + 1)
            self.assertEqual(capped, commonvoice.select_clips(list(reversed(rows)), 3))  # stable
            self.assertEqual(len(commonvoice.select_clips(rows, 0)), 8)  # 0 = no cap
            self.assertEqual([commonvoice.gender_of(r) for r in (rows[0], rows[5], rows[7])],
                             ["male", "female", "unknown"])

    def test_speaker_split(self):
        speakers = [f"speaker-{i}" for i in range(20_000)]
        val = [s for s in speakers if commonvoice.speaker_split(s) == "val"]
        self.assertTrue(120 <= len(val) <= 280, len(val))  # ~1 %
        self.assertEqual(val, [s for s in speakers if commonvoice.speaker_split(s) == "val"])


class TestCleanliness(unittest.TestCase):
    def test_wideband_speech_passes_acoustic_checks(self):
        level, clipped, band = cleanliness.acoustic_checks(speech_like(), SR)
        self.assertGreater(level, -45)
        self.assertEqual(clipped, 0.0)
        self.assertGreater(band, -45)

    def test_narrow_band_is_detected(self):
        _, _, band = cleanliness.acoustic_checks(lowpass(speech_like(), 3400), SR)
        self.assertLess(band, -45)
        # Audio stored at 8 kHz has no band above 4 kHz at all.
        _, _, band8 = cleanliness.acoustic_checks(speech_like(sr=8000), 8000)
        self.assertEqual(band8, -200.0)

    def test_clipping_and_level(self):
        x = speech_like() * 30
        _, clipped, _ = cleanliness.acoustic_checks(np.clip(x, -1, 1), SR)
        self.assertGreater(clipped, 0.001)
        level, _, _ = cleanliness.acoustic_checks(speech_like() * 0.001, SR)
        self.assertLess(level, -45)
        self.assertEqual(cleanliness.acoustic_checks(np.zeros(SR, np.float32), SR)[0], -200.0)

    def test_thresholds(self):
        th = cleanliness.Thresholds()
        good = cleanliness.ClipScore("a", SR, SR, -25, 0.0, -30, sig=3.6, bak=4.1, ovrl=3.3)
        self.assertTrue(th.passes(good))
        self.assertEqual(th.reason(good), "")
        noisy = cleanliness.ClipScore("b", SR, SR, -25, 0.0, -30, sig=3.6, bak=3.0, ovrl=2.8)
        self.assertEqual(th.reason(noisy), "background noise (DNSMOS BAK)")
        unscored = cleanliness.ClipScore("c", SR, SR, -25, 0.0, -30)
        self.assertFalse(th.passes(unscored))
        self.assertTrue(cleanliness.Thresholds(use_dnsmos=False).passes(unscored))
        narrow = cleanliness.ClipScore("d", SR, SR, -25, 0.0, -60, sig=4, bak=4.5)
        self.assertEqual(th.reason(narrow), "narrow band")
        for s in (good, noisy, unscored, narrow):
            self.assertEqual(th.passes(s), th.reason(s) == "")

    def test_mp3_and_broken_files(self):
        with tempfile.TemporaryDirectory() as td:
            mp3 = Path(td) / "clip.mp3"
            sf.write(mp3, speech_like(), SR, format="MP3")
            s = cleanliness.score_clip(mp3)
            self.assertEqual(s.error, "")
            self.assertEqual(s.sr, SR)
            self.assertGreater(s.frames, 2.5 * SR)
            self.assertGreater(s.band_db, -45)
            self.assertTrue(math.isnan(s.bak))
            bad = Path(td) / "broken.mp3"
            bad.write_bytes(b"not audio at all" * 100)
            self.assertNotEqual(cleanliness.score_clip(bad).error, "")

    def test_cache_round_trip_and_cut_line(self):
        with tempfile.TemporaryDirectory() as td:
            p = Path(td) / "scores.csv"
            c = cleanliness.ScoreCache(p)
            c.add(cleanliness.ClipScore("x.mp3", SR, 100, -20.5, 0.0, -31.0, 3.5, 4.0, 3.2))
            c.add(cleanliness.ClipScore("y.mp3", SR, 100, -20.5, 0.0, -31.0))
            c.close()
            with open(p, "a", encoding="utf-8") as f:
                f.write("z.mp3,48000,1")  # interrupted mid-line
            c2 = cleanliness.ScoreCache(p)
            self.assertEqual(sorted(c2.scores), ["x.mp3", "y.mp3"])
            self.assertAlmostEqual(c2.scores["x.mp3"].bak, 4.0)
            self.assertTrue(c2.has("x.mp3", need_dnsmos=True))
            self.assertFalse(c2.has("y.mp3", need_dnsmos=True))  # scored without DNSMOS
            self.assertTrue(c2.has("y.mp3", need_dnsmos=False))
            # Resuming after the cut line must not glue the new row onto it.
            c2.add(cleanliness.ClipScore("w.mp3", SR, 100, -20.0, 0.0, -30.0, 3.4, 4.2, 3.1))
            c2.close()
            self.assertEqual(sorted(cleanliness.ScoreCache(p).scores), ["w.mp3", "x.mp3", "y.mp3"])


class TestFsdLicences(unittest.TestCase):
    def test_licence_urls(self):
        ok = ["http://creativecommons.org/publicdomain/zero/1.0/",
              "http://creativecommons.org/licenses/by/3.0/", "https://creativecommons.org/licenses/by/4.0/"]
        no = ["http://creativecommons.org/licenses/by-nc/3.0/", "http://creativecommons.org/licenses/sampling+/1.0/",
              "", "http://example.com/unknown"]
        self.assertTrue(all(prepare_data.licence_allows_commercial(u) for u in ok))
        self.assertFalse(any(prepare_data.licence_allows_commercial(u) for u in no))

    def test_metadata(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td) / "FSD50K"
            self.assertIsNone(prepare_data.fsd_licences(root))
            meta = root / "FSD50K.metadata"
            meta.mkdir(parents=True)
            (meta / "dev_clips_info_FSD50K.json").write_text(json.dumps({
                "1": {"license": "http://creativecommons.org/licenses/by/3.0/"},
                "2": {"license": "http://creativecommons.org/licenses/by-nc/3.0/"},
                "3": {"license": "http://creativecommons.org/publicdomain/zero/1.0/"},
            }), encoding="utf-8")
            allowed, every, counts = prepare_data.fsd_licences(root)
            self.assertEqual(allowed, {"1", "3"})
            self.assertEqual(every, {"1", "2", "3"})
            self.assertEqual(counts["by-nc/3.0"], 1)


class TestPrepareCommonVoice(unittest.TestCase):
    def test_entries_split_by_speaker(self):
        with tempfile.TemporaryDirectory() as td:
            d = Path(td)
            lang = d / "fa"
            (lang / "clips").mkdir(parents=True)
            lines = ["client_id\tpath\tsentence\tgender"]
            for spk in ("s1", "s2"):
                for i in range(3):
                    name = f"{spk}_{i}.mp3"
                    x = speech_like(seed=i) if spk == "s1" else lowpass(speech_like(seed=i), 3400)
                    sf.write(lang / "clips" / name, x, SR, format="MP3")
                    lines.append(f"{spk}\t{name}\tمتن\tfemale_feminine")
            (lang / "validated.tsv").write_text("\n".join(lines) + "\n", encoding="utf-8")
            th = cleanliness.Thresholds(use_dnsmos=False)
            out = d / "index"
            entries = prepare_data.commonvoice_entries([lang], out, th, max_per_speaker=2, workers=2)
            # s1 is wide-band (kept, capped at 2), s2 telephone-band (dropped).
            self.assertEqual(len(entries), 2)
            self.assertEqual({e["speaker"] for e in entries}, {"s1"})
            self.assertEqual({e["split"] for e in entries}, {commonvoice.speaker_split("s1")})
            self.assertTrue(all(e["sr"] == SR and e["frames"] > 2 * SR for e in entries))
            # Second run: everything comes from the cache.
            lines_before = (out / "commonvoice_scores.csv").read_text(encoding="utf-8").count("\n")
            again = prepare_data.commonvoice_entries([lang], out, th, max_per_speaker=2, workers=2)
            self.assertEqual(again, entries)
            self.assertEqual((out / "commonvoice_scores.csv").read_text(encoding="utf-8").count("\n"),
                             lines_before)


if __name__ == "__main__":
    unittest.main()
