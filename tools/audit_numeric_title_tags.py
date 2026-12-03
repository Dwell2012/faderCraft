"""Inventory track-number-like prefixes in Title tags without modifying audio."""
import collections
import json
import os
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'build-tools' / 'python-tags'))
from mutagen import File

root = Path(sys.argv[1])
out = Path(sys.argv[2])
audio = {'.mp3', '.flac', '.m4a', '.mp4', '.ogg', '.opus', '.aiff', '.aif'}
pattern = re.compile(r'^\s*(\d{1,3})[._]\s*(.+)$')
found = collections.defaultdict(list)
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
            for value in tags.get('title', []):
                match = pattern.match(value)
                if match:
                    found[value].append({'file': str(path), 'number': int(match.group(1)),
                                         'candidate': match.group(2).strip(),
                                         'artist': tags.get('artist', []),
                                         'tracknumber': tags.get('tracknumber', [])})
        except Exception as exc:
            errors.append([str(path), str(exc)])
        if scanned % 5000 == 0:
            print(f'scanned {scanned}', flush=True)
report = {'root': str(root), 'scanned': scanned,
          'numeric_titles': [{'value': value, 'count': len(files), 'files': files}
                             for value, files in sorted(found.items(), key=lambda x: (-len(x[1]), x[0]))],
          'errors': errors}
out.parent.mkdir(parents=True, exist_ok=True)
out.write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding='utf-8')
print(f'scanned={scanned} distinct={len(found)} occurrences={sum(map(len, found.values()))} errors={len(errors)} report={out}')
