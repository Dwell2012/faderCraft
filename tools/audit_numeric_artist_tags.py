"""Inventory digit-leading artist tags without changing the music files."""
import collections
import json
import os
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(os.environ["LOCALAPPDATA"]) / "DJCraft" / "build-tools" / "python-tags"))
from mutagen import File

root = Path(sys.argv[1])
out = Path(sys.argv[2])
audio = {".mp3", ".flac", ".m4a", ".mp4", ".ogg", ".opus", ".aiff", ".aif"}
pattern = re.compile(r"^\s*\d")
found = collections.defaultdict(list)
errors = []
scanned = 0
for directory, dirs, files in os.walk(root):
    dirs[:] = [d for d in dirs if d.lower() != "fadercraft"]
    for name in files:
        path = Path(directory) / name
        if path.suffix.lower() not in audio:
            continue
        scanned += 1
        try:
            tags = File(path, easy=True)
            if tags is None:
                continue
            for field in ("artist", "albumartist"):
                for value in tags.get(field, []):
                    if pattern.match(value):
                        found[(field, value)].append(str(path))
        except Exception as exc:
            errors.append([str(path), str(exc)])
        if scanned % 1000 == 0:
            print(f"scanned {scanned} audio files; latest={path}", flush=True)

report = {
    "root": str(root),
    "scanned": scanned,
    "numeric_artists": [
        {"field": field, "value": value, "count": len(paths), "files": paths}
        for (field, value), paths in sorted(found.items(), key=lambda item: (-len(item[1]), item[0]))
    ],
    "errors": errors,
}
out.parent.mkdir(parents=True, exist_ok=True)
out.write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
print(f"scanned={scanned} distinct_numeric_tags={len(found)} errors={len(errors)} report={out}")
