"""Audit numbered titles in the portable library against the actual file tags."""
import collections
import json
import os
import re
import sqlite3
import sys
from pathlib import Path

sys.path.insert(0, str(Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'build-tools' / 'python-tags'))
from mutagen import File

root = Path(r'I:\Music')
snapshot = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(r'I:\faderCraft\library.snapshot.db')
output = Path(sys.argv[2]) if len(sys.argv) > 2 else Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'reports' / 'remaining-numbered-titles.json'
prefix = re.compile(r'^\s*(\d{1,3})\s*([-._]|\s)\s*(\S.*)$')
rows = []
counts = collections.Counter()
db = sqlite3.connect(f'file:{snapshot.as_posix()}?mode=ro', uri=True)
for locator, library_title in db.execute('SELECT locator, title FROM tracks'):
    if not prefix.match(library_title or ''):
        continue
    path = root / locator
    if not path.is_file():
        counts['missing_file'] += 1
        continue
    try:
        audio = File(path, easy=True)
        if audio is None:
            counts['unreadable'] += 1
            continue
        title = audio.get('title', [''])[0]
        match = prefix.match(title)
        if not match:
            counts['already_clean'] += 1
            rows.append(dict(file=str(path), library_title=library_title,
                             title=title, kind='already_clean'))
            continue
        number, sep, candidate = int(match[1]), match[2], match[3].strip()
        tracknumber = audio.get('tracknumber', [])
        filename = path.stem
        filename_match = re.search(r'(?<!\d)0*' + str(number) + r'\s*[-._]\s*' + re.escape(candidate) + r'$', filename, re.I)
        track_matches = any(re.match(r'^\s*0*' + str(number) + r'(?:/\d+)?\s*$', x) for x in tracknumber)
        kind = ('strong' if filename_match and track_matches else
                'filename' if filename_match else
                'tracknumber' if track_matches else 'uncertain')
        counts[kind] += 1
        rows.append(dict(file=str(path), library_title=library_title, title=title,
                         number=number, separator=sep, candidate=candidate,
                         tracknumber=tracknumber, filename=filename, kind=kind))
    except Exception as exc:
        counts['error'] += 1
        rows.append(dict(file=str(path), library_title=library_title, error=str(exc)))
output.write_text(json.dumps(dict(counts=dict(counts), rows=rows), ensure_ascii=False, indent=2), encoding='utf8')
print(dict(counts))
for kind in ('strong', 'filename', 'tracknumber', 'uncertain'):
    print(kind, [x['title'] for x in rows if x.get('kind') == kind][:18])
print(output)
