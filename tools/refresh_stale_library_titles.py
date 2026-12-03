"""Sync stale portable-library titles from verified, already-clean file tags."""
import json
import os
import sqlite3
import sys
from pathlib import Path

sys.path.insert(0, str(Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'build-tools' / 'python-tags'))
from mutagen import File

reports = Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'reports'
audit = json.loads((reports / 'live-numbered-titles.json').read_text(encoding='utf8'))
snapshot = Path(r'I:\faderCraft\library.snapshot.db')
backup = reports / 'library-before-stale-title-refresh-v2.db'
if backup.exists():
    raise RuntimeError('Backup already exists; refusing to overwrite it')
db = sqlite3.connect(str(snapshot))
with sqlite3.connect(str(backup)) as saved:
    db.backup(saved)
log = {'changed': [], 'skipped': [], 'failed': []}
with db:
    for row in audit['rows']:
        if row.get('kind') != 'already_clean':
            continue
        path = Path(row['file'])
        try:
            audio = File(path, easy=True)
            if audio is None or not audio.get('title'):
                raise ValueError('No readable Title tag')
            title = audio['title'][0]
            locator = str(path.relative_to(Path(r'I:\Music')))
            result = db.execute('UPDATE tracks SET title = ? WHERE locator = ? AND title = ?',
                                (title, locator, row['library_title']))
            if result.rowcount == 1:
                log['changed'].append(dict(file=str(path), old=row['library_title'], new=title))
            else:
                log['skipped'].append([str(path), 'already refreshed or missing'])
        except Exception as exc:
            log['failed'].append([str(path), str(exc)])
report = reports / 'stale-library-title-refresh.json'
report.write_text(json.dumps(log, ensure_ascii=False, indent=2), encoding='utf8')
print({key: len(value) for key, value in log.items()}, report, backup)
