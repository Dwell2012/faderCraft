"""Sync untagged artist-prefixed filenames with the library title fallback."""
import json
import os
import re
import sqlite3
from pathlib import Path

reports = Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'reports'
stale = json.loads((reports / 'stale-library-title-refresh.json').read_text(encoding='utf8'))
snapshot = Path(r'I:\faderCraft\library.snapshot.db')
backup = reports / 'library-before-artist-prefixed-title-refresh.db'
if backup.exists():
    raise RuntimeError('Backup already exists; refusing to overwrite it')
db = sqlite3.connect(str(snapshot))
with sqlite3.connect(str(backup)) as saved:
    db.backup(saved)
log = {'changed': [], 'skipped': []}
with db:
    for filename, reason in stale['failed']:
        if reason != 'No readable Title tag':
            continue
        path = Path(filename)
        stem = path.stem
        artist = path.parent.parent.name
        if not stem[:len(artist)].casefold() == artist.casefold() or stem[len(artist):len(artist)+3] != ' - ':
            continue
        after_artist = stem[len(artist)+3:]
        match = re.match(r'^\s*(0[1-9]|[1-3]\d)\s*[-._ ]\s*([^\d].+?)\s*$', after_artist)
        if not match:
            log['skipped'].append(filename)
            continue
        new = match[2]
        locator = str(path.relative_to(Path(r'I:\Music')))
        old = db.execute('SELECT title FROM tracks WHERE locator = ?', (locator,)).fetchone()
        if not old or old[0] == new:
            continue
        db.execute('UPDATE tracks SET title = ? WHERE locator = ?', (new, locator))
        log['changed'].append(dict(file=filename, old=old[0], new=new))
report = reports / 'artist-prefixed-library-titles.json'
report.write_text(json.dumps(log, ensure_ascii=False, indent=2), encoding='utf8')
print({key: len(value) for key, value in log.items()}, report, backup)
