"""Inventory Title tags with leading track-number separators; read only."""
import json
import os
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'build-tools' / 'python-tags'))
from mutagen import File

root = Path(sys.argv[1])
out = Path(sys.argv[2])
pattern = re.compile(r'^\s*(\d{1,3})\s*(?:[-._]\s*|\s+)(\S.*)$')
audio = {'.mp3', '.flac', '.m4a', '.mp4', '.ogg', '.opus', '.aiff', '.aif', '.wav'}
items = []
errors = []
scanned = 0
for directory, dirs, files in os.walk(root):
    dirs[:] = [d for d in dirs if d.lower() != 'fadercraft']
    for name in files:
        path = Path(directory) / name
        if path.suffix.lower() not in audio:
            continue
        scanned += 1
        try:
            tags = File(path, easy=True)
            if tags is None:
                continue
            for title in tags.get('title', []):
                match = pattern.match(title)
                if match:
                    items.append(dict(file=str(path), title=title, number=int(match[1]),
                                      candidate=match[2].strip(), filename=path.stem,
                                      artist=tags.get('artist', []),
                                      tracknumber=tags.get('tracknumber', [])))
        except Exception as exc:
            errors.append([str(path), str(exc)])
        if scanned % 5000 == 0:
            print(f'scanned {scanned}', flush=True)
out.parent.mkdir(parents=True, exist_ok=True)
out.write_text(json.dumps(dict(root=str(root), scanned=scanned, items=items, errors=errors),
                          ensure_ascii=False, indent=2), encoding='utf-8')
print(f'scanned={scanned} candidates={len(items)} errors={len(errors)} report={out}')
