"""Check the newly copied H: audio for numbered Title tags."""
import collections
import json
import os
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'build-tools' / 'python-tags'))
from mutagen import File

reports = Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'reports'
manifest = json.loads((reports / 'h-audio-copy.json').read_text(encoding='utf8'))['entries']
pattern = re.compile(r'^\s*(\d{1,3})\s*([-._]|\s)\s*(\S.*)$')
rows = []
counts = collections.Counter()
for entry in manifest:
    path = Path(entry['destination'])
    try:
        audio = File(path, easy=True)
        if audio is None:
            counts['unreadable'] += 1
            continue
        title = audio.get('title', [''])[0]
        match = pattern.match(title)
        if not match:
            counts['not_numbered'] += 1
            continue
        number, sep, candidate = int(match[1]), match[2], match[3].strip()
        filename = path.stem
        filename_match = re.search(r'(?<!\d)0*' + str(number) + r'\s*[-._]\s*' + re.escape(candidate) + r'$', filename, re.I)
        tracknumber = audio.get('tracknumber', [])
        track_matches = any(re.match(r'^\s*0*' + str(number) + r'(?:/\d+)?\s*$', x) for x in tracknumber)
        kind = ('strong' if filename_match and track_matches else
                'filename' if filename_match else 'tracknumber' if track_matches else 'uncertain')
        counts[kind] += 1
        rows.append(dict(file=str(path), title=title, number=number, separator=sep,
                         candidate=candidate, tracknumber=tracknumber, filename=filename, kind=kind))
    except Exception as exc:
        counts['error'] += 1
        rows.append(dict(file=str(path), error=str(exc)))
    if sum(counts.values()) % 250 == 0:
        print('checked', sum(counts.values()), flush=True)
output = reports / 'h-numbered-titles.json'
output.write_text(json.dumps(dict(counts=dict(counts), rows=rows), ensure_ascii=False, indent=2), encoding='utf8')
print(dict(counts), output)
