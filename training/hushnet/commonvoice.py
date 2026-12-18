"""Mozilla Common Voice as clean-speech source (used for the Persian model).

A Common Voice language folder (e.g. `cv-corpus-25.0-.../fa`) holds
`validated.tsv` (clips the community voted correct), the other split TSVs
and `clips/*.mp3`. Only validated clips are used.

Common Voice is crowd-recorded on phones and laptops, so many clips carry
noise, echo or a narrow-band microphone; `cleanliness.py` decides which
clips are clean enough to serve as training targets. Before that, the
number of clips per speaker is capped: a few volunteers recorded thousands
of clips each, and without a cap they would dominate the voices the model
learns. The validation split is chosen per speaker, so no validation voice
is heard in training.
"""

from __future__ import annotations

import csv
import hashlib
from collections import defaultdict
from pathlib import Path

csv.field_size_limit(1 << 24)


def find_corpora(root: Path) -> list[Path]:
    """Language folders under `root` (folders with validated.tsv and clips/)."""
    if (root / "validated.tsv").exists():
        return [root]
    return sorted(p.parent for p in root.rglob("validated.tsv") if (p.parent / "clips").is_dir())


def read_tsv(path: Path) -> list[dict]:
    """Rows of a Common Voice TSV. Sentences may contain quote characters,
    so quoting is disabled (fields never contain tabs)."""
    with open(path, encoding="utf-8", newline="") as f:
        return list(csv.DictReader(f, delimiter="\t", quoting=csv.QUOTE_NONE))


def _hash(text: str) -> int:
    return int(hashlib.sha1(text.encode("utf-8")).hexdigest()[:12], 16)


def speaker_split(speaker: str, val_percent: float = 1.0) -> str:
    """'val' for about `val_percent` % of speakers (stable), else 'train'."""
    return "val" if (_hash("spk:" + speaker) % 10_000) < val_percent * 100 else "train"


def select_clips(rows: list[dict], max_per_speaker: int) -> list[dict]:
    """At most `max_per_speaker` clips per speaker (`client_id`), chosen by a
    stable hash of the clip name so re-runs pick the same clips. Rows without
    a clip path are dropped. Order: by speaker, then by hash."""
    by_spk: dict[str, list[dict]] = defaultdict(list)
    for r in rows:
        if r.get("path"):
            by_spk[r.get("client_id") or "unknown"].append(r)
    out: list[dict] = []
    for spk in sorted(by_spk):
        clips = sorted(by_spk[spk], key=lambda r: _hash(r["path"]))
        out.extend(clips[: max(0, max_per_speaker)] if max_per_speaker > 0 else clips)
    return out


def gender_of(row: dict) -> str:
    """'male', 'female', 'other' or 'unknown' from the gender column, which
    differs between releases ('male' / 'male_masculine' / ...)."""
    g = (row.get("gender") or "").strip().lower()
    if g.startswith("male"):
        return "male"
    if g.startswith("female"):
        return "female"
    return "other" if g else "unknown"
