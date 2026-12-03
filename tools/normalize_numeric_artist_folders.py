"""Conservatively merge artist folders with imported track-number prefixes."""

import argparse
import json
import os
import re
import sys
from pathlib import Path

sys.path.insert(0, r"C:\Users\Ian Llewellyn\AppData\Local\DJCraft\build-tools\python-tags")
from mutagen import File as AudioFile

ROOT = Path(r"I:\Music\Artists")
LIST = Path(os.environ["TEMP"]) / "artist-folders-utf8.txt"
PREFIX = re.compile(r"^(\d{1,3})(?:[._ -]+)(.+)$")
AUDIO = {".mp3", ".flac", ".wav", ".m4a", ".wma", ".ogg", ".aiff", ".aac", ".mp2"}


def files_under(folder):
    for root, _, names in os.walk(folder):
        for name in names:
            yield Path(root) / name


def artist_tag(path):
    try:
        tags = AudioFile(path, easy=True)
        if tags:
            return str(tags.get("artist", [""])[0]).strip()
    except Exception:
        pass
    return ""


def same_file(a, b):
    if a.stat().st_size != b.stat().st_size:
        return False
    import hashlib
    def digest(path):
        h = hashlib.sha256()
        with path.open("rb") as f:
            for chunk in iter(lambda: f.read(1024 * 1024), b""):
                h.update(chunk)
        return h.digest()
    return digest(a) == digest(b)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--apply", action="store_true")
    args = parser.parse_args()
    names = LIST.read_text(encoding="utf-8-sig").splitlines()
    report = {"merged": [], "blocked": [], "skipped": []}
    for name in names:
        match = PREFIX.match(name)
        if not match:
            continue
        number, candidate = match.groups()
        # Track ordinals are common as 01, 001, 1. The '50 Cent' pattern is genuine.
        if not (name.startswith(("0",)) or ". " in name or number.isdigit() and int(number) <= 32):
            continue
        if candidate.startswith(("-", ".")) or not candidate.strip():
            continue
        source = ROOT / name
        if not source.is_dir():
            continue
        contents = list(files_under(source))
        audio = [p for p in contents if p.suffix.lower() in AUDIO]
        if not audio:
            report["skipped"].append([name, "no audio"])
            continue
        tags = [artist_tag(p) for p in audio[:3]]
        # A matching embedded artist tag is required; no name-only guesses.
        if not tags or not all(t.casefold() == candidate.casefold() for t in tags):
            report["skipped"].append([name, "tag mismatch", tags])
            continue
        target = ROOT / candidate
        if source == target:
            continue
        collisions = []
        duplicates = []
        for path in contents:
            dest = target / path.relative_to(source)
            if dest.exists():
                if same_file(path, dest):
                    duplicates.append(str(path))
                else:
                    collisions.append(str(path))
        if collisions:
            report["blocked"].append([name, candidate, collisions])
            continue
        if args.apply:
            for path in contents:
                dest = target / path.relative_to(source)
                if dest.exists():
                    continue
                dest.parent.mkdir(parents=True, exist_ok=True)
                path.rename(dest)
            for root, _, _ in os.walk(source, topdown=False):
                try:
                    Path(root).rmdir()
                except OSError:
                    pass
        report["merged"].append([name, candidate, len(contents), len(duplicates)])
    out = Path(os.environ["TEMP"]) / "numeric-artist-folder-report.json"
    out.write_text(json.dumps(report, indent=2, ensure_ascii=False), encoding="utf-8")
    print(json.dumps({k: len(v) for k, v in report.items()}))
    print(out)


if __name__ == "__main__":
    main()
