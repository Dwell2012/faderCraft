"""Refresh filename-derived titles in the closed portable library snapshot."""
import json
import os
import re
import sqlite3
from pathlib import Path

reports = Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'reports'
audit = json.loads((reports / 'remaining-numbered-titles.json').read_text(encoding='utf8'))
snapshot = Path(r'I:\faderCraft\library.snapshot.db')
backup = reports / 'library-before-unreadable-title-refresh.db'
if backup.exists():
    raise RuntimeError('Backup already exists; refusing to overwrite it')

def cleaned(stem):
    match = re.match(r'^\s*(0?[1-9]|[1-3]\d|40)(?:\s*[-.]\s+|\s+)([^\d].+?)\s*$', stem)
    return match[2] if match else None

db = sqlite3.connect(str(snapshot))
with sqlite3.connect(str(backup)) as saved:
    db.backup(saved)
log = {'changed': [], 'skipped': []}
with db:
    for row in audit['rows']:
        if 'error' not in row:
            continue
        path = Path(row['file'])
        if row['library_title'] != path.stem:
            log['skipped'].append([str(path), 'library title differs from filename'])
            continue
        new = cleaned(path.stem)
        if not new:
            log['skipped'].append([str(path), 'no safe filename prefix'])
            continue
        locator = str(path.relative_to(Path(r'I:\Music')))
        result = db.execute('UPDATE tracks SET title = ? WHERE locator = ? AND title = ?',
                            (new, locator, row['library_title']))
        if result.rowcount == 1:
            log['changed'].append(dict(file=str(path), old=row['library_title'], new=new))
        else:
            log['skipped'].append([str(path), 'library row not found or already changed'])
report = reports / 'unreadable-numbered-library-titles.json'
report.write_text(json.dumps(log, ensure_ascii=False, indent=2), encoding='utf8')
print({key: len(value) for key, value in log.items()}, report, backup)
