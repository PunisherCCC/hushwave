"""Build the dataset index used by training (no audio is rewritten; files
are read and resampled to 48 kHz on the fly).

    python scripts/prepare_data.py --root data/raw --out data/index

With the layout produced by download_data.py it finds everything by
itself, Common Voice included (any language folder under <root>/CommonVoice).
Individual folders can also be given:

    python scripts/prepare_data.py --out data/index \
        --speech D:/LibriTTS/train-clean-360 D:/VCTK/wav48_silence_trimmed \
        --commonvoice D:/cv-corpus-25.0/fa \
        --noise D:/DEMAND D:/musan/noise D:/musan/music D:/FSD50K/FSD50K.dev_audio \
        --rir D:/RIRS_NOISES/simulated_rirs D:/RIRS_NOISES/real_rirs_isotropic_noises

Rules:
* 1 % of files (by a hash of the path) go to the validation split; for
  Common Voice 1 % of *speakers*, so validation voices are never trained on.
* MUSAN's speech/ folder is never used as noise.
* FSD50K clips labelled with any human-voice class are excluded from noise
  (they would teach the model to remove the user's voice).
* FSD50K clips whose licence forbids commercial use (CC BY-NC) or is
  Sampling+ are excluded, read from FSD50K.metadata (download_data.py
  fetches it). Without that metadata FSD50K is skipped entirely, unless
  --fsd-any-license is given (models trained that way are for
  non-commercial use only).
* Common Voice: validated clips only, at most --cv-max-per-speaker per
  speaker, and only clips that pass the cleanliness checks
  (hushnet/cleanliness.py: level, clipping, bandwidth, DNSMOS BAK/SIG).
  Scores are cached in <out>/commonvoice_scores.csv; re-runs only score
  new clips, and thresholds can be changed without re-scoring.
* RIR folders: only files shorter than 3 s (impulse responses), not the
  isotropic noise recordings that RIRS_NOISES ships alongside them.
"""

from __future__ import annotations

import argparse
import csv
import hashlib
import json
import os
import sys
import time
from collections import Counter
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

import soundfile as sf

import _path  # noqa: F401
from hushnet import cleanliness, commonvoice

AUDIO_EXT = {".wav", ".flac", ".ogg"}

FSD_VOICE_LABELS = {
    "Speech", "Male_speech_and_man_speaking", "Female_speech_and_woman_speaking",
    "Child_speech_and_kid_speaking", "Conversation", "Speech_synthesizer", "Human_voice",
    "Singing", "Male_singing", "Female_singing", "Child_singing", "Choir", "Shout", "Yell",
    "Screaming", "Whispering", "Laughter", "Giggle", "Chuckle_and_chortle", "Crowd",
    "Chatter", "Cheering", "Applause", "Crying_and_sobbing", "Sigh", "Gasp", "Burping_and_eructation",
}

DEFAULT_LAYOUT = {
    "speech": ["LibriTTS/train-clean-100", "LibriTTS/train-clean-360", "LibriTTS/dev-clean",
               "VCTK/wav48_silence_trimmed", "DNS/clean_fullband"],
    "noise": ["DEMAND", "musan/noise", "musan/music", "FSD50K/FSD50K.dev_audio", "FSD50K/FSD50K.eval_audio",
              "DNS/noise_fullband"],
    "rir": ["RIRS_NOISES/simulated_rirs", "RIRS_NOISES/real_rirs_isotropic_noises", "DNS/impulse_responses"],
}


def split_of(path: Path, val_percent: float = 1.0) -> str:
    h = int(hashlib.sha1(str(path).replace("\\", "/").encode()).hexdigest()[:8], 16)
    return "val" if (h % 10_000) < val_percent * 100 else "train"


def fsd_voice_clips(fsd_root: Path) -> set[str]:
    """Clip ids (file stems) whose labels include a human-voice class."""
    out: set[str] = set()
    for csv_name in ("dev.csv", "eval.csv"):
        for p in fsd_root.rglob(csv_name):
            with open(p, encoding="utf-8") as f:
                for row in csv.DictReader(f):
                    labels = set(row.get("labels", "").split(","))
                    if labels & FSD_VOICE_LABELS:
                        out.add(row["fname"])
    return out


def licence_allows_commercial(url: str) -> bool:
    """CC0 and CC BY allow commercial use; BY-NC does not, and Sampling+
    restricts it. Unknown licences count as not allowed."""
    u = url.strip().lower()
    if not u or "sampling" in u or "-nc" in u or "/nc" in u:
        return False
    return "publicdomain" in u or "/zero/" in u or "/by/" in u


def fsd_licences(fsd_root: Path) -> tuple[set[str], set[str], Counter] | None:
    """(allowed clip ids, all clip ids, licence counts) from FSD50K.metadata's
    *_clips_info_FSD50K.json, or None if the metadata is missing."""
    infos = sorted(fsd_root.rglob("*_clips_info_FSD50K.json"))
    if not infos:
        return None
    allowed: set[str] = set()
    every: set[str] = set()
    counts: Counter = Counter()
    for p in infos:
        with open(p, encoding="utf-8") as f:
            data = json.load(f)
        for clip_id, info in data.items():
            url = str(info.get("license", "")) if isinstance(info, dict) else ""
            every.add(str(clip_id))
            counts[url.rstrip("/").rsplit("/licenses/", 1)[-1] or "unknown"] += 1
            if licence_allows_commercial(url):
                allowed.add(str(clip_id))
    return allowed, every, counts


def scan(dirs: list[Path], kind: str, min_s: float, max_s: float | None,
         exclude_stems: set[str], only_fsd: set[str] | None = None) -> list[dict]:
    entries = []
    for d in dirs:
        if not d.exists():
            print(f"  (missing, skipped) {d}")
            continue
        is_fsd = "fsd50k" in str(d).lower()
        n_before = len(entries)
        for p in sorted(d.rglob("*")):
            if p.suffix.lower() not in AUDIO_EXT:
                continue
            parts = {x.lower() for x in p.parts}
            if kind == "noise" and "musan" in parts and "speech" in parts:
                continue
            if p.stem in exclude_stems:
                continue
            if is_fsd and only_fsd is not None and p.stem not in only_fsd:
                continue
            try:
                info = sf.info(str(p))
            except Exception:
                continue
            dur = info.frames / info.samplerate
            if dur < min_s or (max_s is not None and dur > max_s):
                continue
            entries.append({"path": str(p.resolve()), "sr": info.samplerate, "frames": info.frames,
                            "channels": info.channels, "split": split_of(p)})
        print(f"  {kind:6s} {len(entries) - n_before:7d} files from {d}")
    return entries


# --- Common Voice -------------------------------------------------------------

_DNSMOS = None


def _init_worker(model_path: str | None) -> None:
    global _DNSMOS
    if model_path:
        from hushnet.metrics import Dnsmos

        _DNSMOS = Dnsmos(model_path, threads=1)


def _score_worker(path: str) -> cleanliness.ClipScore:
    return cleanliness.score_clip(path, _DNSMOS)


def commonvoice_entries(corpora: list[Path], out: Path, th: cleanliness.Thresholds,
                        max_per_speaker: int, workers: int) -> list[dict]:
    if "MP3" not in sf.available_formats():
        sys.exit("This soundfile/libsndfile cannot read MP3 (Common Voice). "
                 "Run: pip install --upgrade soundfile   (needs libsndfile 1.1+)")
    model_path = None
    if th.use_dnsmos:
        try:
            from hushnet.metrics import Dnsmos
        except ImportError:
            sys.exit("DNSMOS needs onnxruntime: pip install onnxruntime   (or pass --no-dnsmos)")
        model_path = str(out / "dnsmos" / "sig_bak_ovr.onnx")
        try:
            Dnsmos(model_path)  # download once, before the workers start
        except Exception as e:
            sys.exit(f"DNSMOS model unavailable ({e}); pass --no-dnsmos to use only the acoustic checks")

    picked: list[tuple[Path, dict]] = []
    for c in corpora:
        rows = commonvoice.read_tsv(c / "validated.tsv")
        chosen = commonvoice.select_clips(rows, max_per_speaker)
        speakers = len({r.get("client_id") for r in rows})
        print(f"  commonvoice {c}: {len(rows)} validated clips from {speakers} speakers; "
              f"{len(chosen)} after the cap of {max_per_speaker} per speaker")
        picked += [(c / "clips" / r["path"], r) for r in chosen]

    cache = cleanliness.ScoreCache(out / "commonvoice_scores.csv")
    todo = [str(p) for p, _ in picked if not cache.has(str(p), th.use_dnsmos)]
    if todo:
        print(f"  scoring {len(todo)} clips with {workers} processes "
              f"({'level, clipping, bandwidth, DNSMOS' if th.use_dnsmos else 'level, clipping, bandwidth'}); "
              "interrupt at any time, a re-run resumes")
        t0 = time.time()
        try:
            with ProcessPoolExecutor(max_workers=workers, initializer=_init_worker, initargs=(model_path,)) as ex:
                for i, s in enumerate(ex.map(_score_worker, todo, chunksize=16), 1):
                    cache.add(s)
                    if i % 1000 == 0 or i == len(todo):
                        cache.flush()
                        rate = i / max(time.time() - t0, 1e-6)
                        print(f"\r  {i}/{len(todo)} clips, {rate:.0f}/s, "
                              f"{(len(todo) - i) / max(rate, 1e-6) / 60:.0f} min left   ", end="", flush=True)
            print()
        finally:
            cache.close()

    entries: list[dict] = []
    why: Counter = Counter()
    genders: Counter = Counter()
    speakers: set[str] = set()
    for p, row in picked:
        s = cache.scores.get(str(p))
        reason = "not scored" if s is None else th.reason(s)
        if reason or s is None:
            why[reason] += 1
            continue
        spk = row.get("client_id") or "unknown"
        entries.append({"path": str(p.resolve()), "sr": s.sr, "frames": s.frames, "channels": 1,
                        "split": commonvoice.speaker_split(spk), "speaker": spk, "source": "commonvoice"})
        speakers.add(spk)
        genders[commonvoice.gender_of(row)] += 1
    hours = sum(e["frames"] / e["sr"] for e in entries) / 3600
    print(f"  commonvoice: kept {len(entries)} of {len(picked)} clips ({hours:.1f} h, {len(speakers)} speakers)")
    for r, n in why.most_common():
        print(f"    dropped {n:7d}: {r}")
    print("    kept by gender: " + ", ".join(f"{g} {n}" for g, n in genders.most_common()))
    return entries


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--root", type=Path, help="download_data.py output folder")
    p.add_argument("--speech", type=Path, nargs="*", default=[])
    p.add_argument("--commonvoice", type=Path, nargs="*", default=[],
                   help="Common Voice language folders (with validated.tsv and clips/) or folders above them")
    p.add_argument("--noise", type=Path, nargs="*", default=[])
    p.add_argument("--rir", type=Path, nargs="*", default=[])
    p.add_argument("--out", type=Path, required=True)
    p.add_argument("--cv-max-per-speaker", type=int, default=300)
    p.add_argument("--cv-min-bak", type=float, default=cleanliness.Thresholds.min_bak)
    p.add_argument("--cv-min-sig", type=float, default=cleanliness.Thresholds.min_sig)
    p.add_argument("--cv-min-band-db", type=float, default=cleanliness.Thresholds.min_band_db)
    p.add_argument("--no-dnsmos", action="store_true", help="Common Voice: acoustic checks only (weaker filter)")
    p.add_argument("--workers", type=int, default=max(1, (os.cpu_count() or 2) - 1))
    p.add_argument("--fsd-any-license", action="store_true",
                   help="keep FSD50K clips of every licence (non-commercial use only)")
    a = p.parse_args()

    dirs = {"speech": list(a.speech), "noise": list(a.noise), "rir": list(a.rir)}
    cv_dirs = list(a.commonvoice)
    if a.root:
        for kind, rels in DEFAULT_LAYOUT.items():
            dirs[kind] += [a.root / r for r in rels]
        if (a.root / "CommonVoice").exists():
            cv_dirs.append(a.root / "CommonVoice")
    corpora = sorted({c for d in cv_dirs for c in commonvoice.find_corpora(d)})
    if cv_dirs and not corpora:
        print(f"  (no Common Voice language folder with validated.tsv under {', '.join(map(str, cv_dirs))})")

    exclude: set[str] = set()
    only_fsd: set[str] | None = None
    fsd_roots = {d.parent for d in dirs["noise"] if "fsd50k" in str(d).lower() and d.exists()}
    for r in fsd_roots:
        exclude |= fsd_voice_clips(r)
        lic = fsd_licences(r)
        if a.fsd_any_license:
            continue
        if lic is None:
            print(f"  FSD50K licences unknown (no FSD50K.metadata under {r}): FSD50K skipped. "
                  "Re-run download_data.py --only fsd50k to fetch it, or pass --fsd-any-license.")
            only_fsd = set()
            continue
        allowed, every, counts = lic
        only_fsd = (only_fsd or set()) | allowed
        print(f"  FSD50K licences: " + ", ".join(f"{k} {v}" for k, v in counts.most_common())
              + f"; using {len(allowed)} of {len(every)} clips (commercial use allowed)")
    if exclude:
        print(f"excluding {len(exclude)} FSD50K clips with human-voice labels")

    a.out.mkdir(parents=True, exist_ok=True)
    limits = {"speech": (1.0, None), "noise": (1.0, None), "rir": (0.05, 3.0)}
    th = cleanliness.Thresholds(min_band_db=a.cv_min_band_db, min_sig=a.cv_min_sig, min_bak=a.cv_min_bak,
                                use_dnsmos=not a.no_dnsmos)
    for kind in ("speech", "noise", "rir"):
        entries = scan(dirs[kind], kind, *limits[kind], exclude if kind == "noise" else set(),
                       only_fsd if kind == "noise" else None)
        if kind == "speech" and corpora:
            entries += commonvoice_entries(corpora, a.out, th, a.cv_max_per_speaker, a.workers)
        with open(a.out / f"{kind}.jsonl", "w", encoding="utf-8") as f:
            for e in entries:
                f.write(json.dumps(e, ensure_ascii=False) + "\n")
        hours = sum(e["frames"] / e["sr"] for e in entries) / 3600
        val = sum(e["split"] == "val" for e in entries)
        print(f"{kind}: {len(entries)} files, {hours:.1f} h ({val} validation files)")
    print(f"index written to {a.out}")


if __name__ == "__main__":
    main()
