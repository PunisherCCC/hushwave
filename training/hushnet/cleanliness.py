"""Is a speech clip clean enough to be a training *target*?

The model learns to turn noisy input into the target, so any noise, echo
or band limitation in a target is learned as "voice". Crowd-recorded speech
(Common Voice) needs filtering; studio corpora (VCTK, LibriTTS) do not.

Checks, cheapest first:
* level: active speech at least -45 dBFS (very quiet clips are mostly
  microphone hiss);
* clipping: at most 0.1 % of samples at full scale;
* bandwidth: energy between 4.5 and 7.5 kHz at least -45 dB relative to
  0.3-4 kHz during speech. Telephone-band microphones (and audio that was
  once 8 kHz) have almost nothing above 4 kHz; such targets would teach the
  model to muffle every voice;
* DNSMOS P.835 (optional, needs onnxruntime): BAK (background noise) and
  SIG (speech distortion) above thresholds.

Results are cached per clip in a CSV, so an interrupted run resumes and
thresholds can be changed without re-scoring.
"""

from __future__ import annotations

import csv
import math
from dataclasses import asdict, dataclass, fields
from pathlib import Path

import numpy as np


@dataclass
class ClipScore:
    path: str
    sr: int
    frames: int
    level_db: float
    clipped: float
    band_db: float
    sig: float = math.nan
    bak: float = math.nan
    ovrl: float = math.nan
    error: str = ""


@dataclass
class Thresholds:
    min_level_db: float = -45.0
    max_clipped: float = 0.001
    min_band_db: float = -45.0
    min_sig: float = 3.3
    min_bak: float = 3.9
    use_dnsmos: bool = True

    def passes(self, s: ClipScore) -> bool:
        if s.error:
            return False
        if s.level_db < self.min_level_db or s.clipped > self.max_clipped or s.band_db < self.min_band_db:
            return False
        if self.use_dnsmos:
            if math.isnan(s.sig) or math.isnan(s.bak):
                return False
            return s.sig >= self.min_sig and s.bak >= self.min_bak
        return True

    def reason(self, s: ClipScore) -> str:
        """Why a clip fails (first failing check), or '' if it passes."""
        if s.error:
            return "unreadable"
        if s.level_db < self.min_level_db:
            return "too quiet"
        if s.clipped > self.max_clipped:
            return "clipped"
        if s.band_db < self.min_band_db:
            return "narrow band"
        if self.use_dnsmos:
            if math.isnan(s.sig) or math.isnan(s.bak):
                return "no DNSMOS score"
            if s.bak < self.min_bak:
                return "background noise (DNSMOS BAK)"
            if s.sig < self.min_sig:
                return "distorted speech (DNSMOS SIG)"
        return ""


def _frames(x: np.ndarray, sr: int, win_s: float = 0.032) -> tuple[np.ndarray, np.ndarray]:
    """Power spectra of Hann-windowed frames (50 % hop) and the mean square
    of each (unwindowed) frame."""
    n = max(64, int(round(win_s * sr)))
    hop = n // 2
    if len(x) < n:
        x = np.pad(x, (0, n - len(x)))
    count = 1 + (len(x) - n) // hop
    idx = np.arange(n)[None, :] + hop * np.arange(count)[:, None]
    raw = x[idx]
    spec = np.abs(np.fft.rfft(raw * np.hanning(n)[None, :], axis=1)) ** 2
    return spec, (raw * raw).mean(axis=1)


def _to48k(x: np.ndarray, sr: int) -> np.ndarray:
    if sr == 48_000:
        return x.astype(np.float32)
    try:
        import soxr

        return soxr.resample(x, sr, 48_000, quality="HQ").astype(np.float32)
    except ImportError:
        from math import gcd

        from scipy.signal import resample_poly

        g = gcd(48_000, sr)
        return resample_poly(x, 48_000 // g, sr // g).astype(np.float32)


def acoustic_checks(x: np.ndarray, sr: int) -> tuple[float, float, float]:
    """(active level dBFS, fraction of clipped samples, 4.5-7.5 kHz band dB
    relative to 0.3-4 kHz) of a mono clip."""
    x = np.asarray(x, dtype=np.float64)
    clipped = float(np.mean(np.abs(x) >= 0.999)) if len(x) else 1.0
    spec, energy = _frames(x, sr)
    if not np.any(energy > 0):
        return -200.0, clipped, -200.0
    # Speech frames: the loudest 40 % (Common Voice clips are mostly speech
    # with short silences at both ends).
    k = max(1, int(len(energy) * 0.4))
    active = np.argsort(energy)[-k:]
    level_db = 10 * math.log10(max(float(energy[active].mean()), 1e-20))
    p = spec[active].mean(axis=0)
    freqs = np.fft.rfftfreq((spec.shape[1] - 1) * 2, 1.0 / sr)
    low = p[(freqs >= 300) & (freqs < 4000)].sum()
    high_band = (freqs >= 4500) & (freqs < 7500)
    if sr < 15_000 or not np.any(high_band):
        return level_db, clipped, -200.0
    high = p[high_band].sum()
    band_db = 10 * math.log10(max(high, 1e-30) / max(low, 1e-30))
    return level_db, clipped, band_db


def score_clip(path: str | Path, dnsmos=None) -> ClipScore:
    """Read a clip (any format soundfile reads, MP3 included) and score it."""
    import soundfile as sf

    try:
        x, sr = sf.read(str(path), dtype="float32", always_2d=True)
    except Exception as e:  # corrupt or unsupported file
        return ClipScore(str(path), 0, 0, -200.0, 1.0, -200.0, error=type(e).__name__)
    mono = x.mean(axis=1)
    level, clipped, band = acoustic_checks(mono, sr)
    s = ClipScore(str(path), int(sr), int(len(mono)), level, clipped, band)
    if dnsmos is not None and len(mono) > 0:
        try:
            d = dnsmos(_to48k(mono, int(sr)))  # Dnsmos takes 48 kHz
            s.sig, s.bak, s.ovrl = d["SIG"], d["BAK"], d["OVRL"]
        except Exception as e:
            s.error = "dnsmos:" + type(e).__name__
    return s


class ScoreCache:
    """Append-only CSV of ClipScore rows keyed by path."""

    FIELDS = [f.name for f in fields(ClipScore)]

    def __init__(self, path: Path) -> None:
        self.path = path
        self.scores: dict[str, ClipScore] = {}
        if path.exists():
            with open(path, encoding="utf-8", newline="") as f:
                for row in csv.DictReader(f):
                    try:
                        self.scores[row["path"]] = ClipScore(
                            path=row["path"], sr=int(row["sr"]), frames=int(row["frames"]),
                            level_db=float(row["level_db"]), clipped=float(row["clipped"]),
                            band_db=float(row["band_db"]), sig=float(row["sig"]), bak=float(row["bak"]),
                            ovrl=float(row["ovrl"]), error=row.get("error", ""))
                    except (KeyError, ValueError, TypeError):
                        continue  # a line cut short by an interrupted run
        self._file = None
        self._writer = None

    def has(self, path: str, need_dnsmos: bool) -> bool:
        s = self.scores.get(path)
        if s is None:
            return False
        return not need_dnsmos or s.error != "" or not math.isnan(s.bak)

    def add(self, s: ClipScore) -> None:
        if self._writer is None:
            new = not self.path.exists() or self.path.stat().st_size == 0
            cut = False
            if not new:
                with open(self.path, "rb") as f:
                    f.seek(-1, 2)
                    cut = f.read(1) not in (b"\n", b"\r")
            self.path.parent.mkdir(parents=True, exist_ok=True)
            self._file = open(self.path, "a", encoding="utf-8", newline="")
            self._writer = csv.DictWriter(self._file, fieldnames=self.FIELDS)
            if new:
                self._writer.writeheader()
            elif cut:
                self._file.write("\r\n")  # end the line an interrupted run left open
        self._writer.writerow(asdict(s))
        self.scores[s.path] = s

    def flush(self) -> None:
        if self._file is not None:
            self._file.flush()

    def close(self) -> None:
        if self._file is not None:
            self._file.close()
            self._file = None
            self._writer = None
