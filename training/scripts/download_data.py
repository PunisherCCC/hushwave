"""Download and unpack the (free) training datasets.

    python scripts/download_data.py --root data/raw                 # English speech + noise
    python scripts/download_data.py --root data/raw --preset persian \
        --commonvoice-archive D:/Downloads/cv-corpus-25.0-fa.tar.gz   # Persian speech + noise
    python scripts/download_data.py --root data/raw --only demand rirs
    python scripts/download_data.py --list

Downloads resume after interruption. Approximate sizes: LibriTTS
train-clean-100 + 360 + dev 36 GB, VCTK 11 GB, DEMAND 6 GB, MUSAN 11 GB,
RIRS_NOISES 1.3 GB, FSD50K 31 GB. Unpacked, plan for ~200 GB (persian
preset: noise ~50 GB + Common Voice Persian).

Common Voice (Persian speech, CC0) cannot be fetched by script: download
the Persian ("fa") release yourself from Mozilla's site after accepting its
terms (they forbid re-sharing the dataset), then pass the archive with
--commonvoice-archive; it is unpacked into <root>/CommonVoice.

The Microsoft DNS Challenge data (clean speech, noise and impulse responses,
several hundred GB) is distributed through download scripts in its own
repository; see `--list` for how to fetch it into <root>/DNS.

FSD50K ships as split zip archives; they are unpacked with 7-Zip
(`7z` on PATH, or C:\\Program Files\\7-Zip\\7z.exe).
"""

from __future__ import annotations

import argparse
import shutil
import subprocess
import sys
import tarfile
import urllib.request
import zipfile
from pathlib import Path

ZEN_DEMAND = "https://zenodo.org/records/1227121/files/{}_48k.zip?download=1"
DEMAND_ENVS = ["DKITCHEN", "DLIVING", "DWASHING", "NFIELD", "NPARK", "NRIVER", "OHALLWAY", "OMEETING",
               "OOFFICE", "PCAFETER", "PRESTO", "PSTATION", "SCAFE", "SPSQUARE", "STRAFFIC", "TBUS", "TCAR", "TMETRO"]
ZEN_FSD = "https://zenodo.org/records/4060432/files/{}?download=1"

DATASETS = {
    "libritts": [(f"https://www.openslr.org/resources/60/{n}.tar.gz", ".")
                 for n in ("train-clean-100", "train-clean-360", "dev-clean")],
    "vctk": [("https://datashare.ed.ac.uk/bitstream/handle/10283/3443/VCTK-Corpus-0.92.zip", "VCTK")],
    "demand": [(ZEN_DEMAND.format(e), "DEMAND") for e in DEMAND_ENVS],
    "musan": [("https://www.openslr.org/resources/17/musan.tar.gz", ".")],
    "rirs": [("https://www.openslr.org/resources/28/rirs_noises.zip", ".")],
    "fsd50k": [(ZEN_FSD.format(n), "FSD50K") for n in (
        "FSD50K.ground_truth.zip", "FSD50K.metadata.zip", "FSD50K.dev_audio.z01", "FSD50K.dev_audio.z02", "FSD50K.dev_audio.z03",
        "FSD50K.dev_audio.z04", "FSD50K.dev_audio.z05", "FSD50K.dev_audio.zip",
        "FSD50K.eval_audio.z01", "FSD50K.eval_audio.zip")],
}
PRESETS = {
    # English studio speech + noise + rooms.
    "default": ["libritts", "vctk", "demand", "musan", "rirs", "fsd50k"],
    # Noise + rooms only; the speech is Common Voice Persian (manual download).
    "persian": ["demand", "musan", "rirs", "fsd50k"],
}

CV_NOTE = """Common Voice Persian (speech for the Persian model):
  1. Open https://datacollective.mozillafoundation.org and search "Common Voice Persian"
     (Scripted Speech, language "fa"); sign in, accept the terms, download the archive.
  2. python scripts/download_data.py --root <root> --preset persian --commonvoice-archive <archive>
  The archive is unpacked into <root>/CommonVoice; prepare_data.py finds it there."""

DNS_NOTE = """Microsoft DNS Challenge (optional, large):
  git clone https://github.com/microsoft/DNS-Challenge
  Run its download script for the 'datasets_fullband' clean speech, noise and
  impulse responses (download-dns-challenge-5-*.sh; on Windows use Git Bash or
  WSL), then move/rename into:
    <root>/DNS/clean_fullband   <root>/DNS/noise_fullband   <root>/DNS/impulse_responses
  prepare_data.py picks these folders up automatically."""


def download(url: str, dest: Path) -> Path:
    name = url.split("/")[-1].split("?")[0]
    out = dest / name
    tmp = out.with_suffix(out.suffix + ".part")
    if out.exists():
        print(f"  have {name}")
        return out
    have = tmp.stat().st_size if tmp.exists() else 0
    req = urllib.request.Request(url, headers={"Range": f"bytes={have}-"} if have else {})
    with urllib.request.urlopen(req, timeout=60) as r:
        if have and r.status != 206:
            have = 0  # server ignored the range; restart
        total = int(r.headers.get("Content-Length", 0)) + have
        mode = "ab" if have else "wb"
        with open(tmp, mode) as f:
            done = have
            while True:
                chunk = r.read(1 << 20)
                if not chunk:
                    break
                f.write(chunk)
                done += len(chunk)
                if total:
                    print(f"\r  {name}: {done / 1e9:.2f} / {total / 1e9:.2f} GB", end="", flush=True)
    print()
    tmp.rename(out)
    return out


def seven_zip() -> str | None:
    for c in ("7z", "7za", r"C:\Program Files\7-Zip\7z.exe"):
        if shutil.which(c) or Path(c).exists():
            return c
    return None


def unpack(archive: Path, dest: Path) -> None:
    marker = dest / f".unpacked_{archive.name}"
    if marker.exists():
        return
    print(f"  unpacking {archive.name}")
    dest.mkdir(parents=True, exist_ok=True)
    if archive.name.endswith((".tar.gz", ".tgz", ".tar", ".tar.bz2", ".tar.xz")):
        with tarfile.open(archive) as t:
            t.extractall(dest, filter="data")
    elif archive.suffix == ".zip":
        if (archive.with_suffix(".z01")).exists():
            z = seven_zip()
            if not z:
                sys.exit(f"{archive.name} is a split archive: install 7-Zip and re-run")
            subprocess.run([z, "x", "-y", f"-o{dest}", str(archive)], check=True)
        else:
            with zipfile.ZipFile(archive) as zf:
                zf.extractall(dest)
    else:
        return  # .z01 parts are handled with their .zip
    marker.touch()


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--root", type=Path, default=Path("data/raw"))
    p.add_argument("--only", nargs="*", choices=sorted(DATASETS), default=None)
    p.add_argument("--preset", choices=sorted(PRESETS), default="default")
    p.add_argument("--commonvoice-archive", type=Path, help="Common Voice archive you downloaded (tar.gz)")
    p.add_argument("--list", action="store_true")
    p.add_argument("--keep-archives", action="store_true")
    a = p.parse_args()
    if a.list:
        for k, v in DATASETS.items():
            print(f"{k}:")
            for url, _ in v:
                print(f"  {url}")
        print()
        print(DNS_NOTE)
        print()
        print(CV_NOTE)
        return
    root = a.root
    dl = root / "_downloads"
    dl.mkdir(parents=True, exist_ok=True)
    failed = []
    if a.commonvoice_archive:
        if not a.commonvoice_archive.is_file():
            sys.exit(f"{a.commonvoice_archive} not found")
        print("== commonvoice")
        unpack(a.commonvoice_archive, (root / "CommonVoice").resolve())
    for name in a.only if a.only is not None else PRESETS[a.preset]:
        print(f"== {name}")
        files = []
        for url, sub in DATASETS[name]:
            try:
                files.append((download(url, dl), sub))
            except Exception as e:  # report and continue with the rest
                print(f"\n  FAILED {url}: {e}")
                failed.append(url)
        for f, sub in files:
            unpack(f, (root / sub).resolve())
            if not a.keep_archives and f.suffix in (".zip", ".gz") and not f.with_suffix(".z01").exists():
                f.unlink()
    print()
    if a.preset == "persian":
        if not a.commonvoice_archive and not (root / "CommonVoice").exists():
            print(CV_NOTE)
    else:
        print(DNS_NOTE)
    if failed:
        print("\nSome downloads failed (re-run to resume):")
        for u in failed:
            print("  " + u)
        sys.exit(1)


if __name__ == "__main__":
    main()
