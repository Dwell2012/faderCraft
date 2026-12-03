"""Apply the new safe filename fallback to existing untagged library rows."""
import json
import os
import re
import sqlite3
from pathlib import Path

reports = Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'reports'
stale = json.loads((reports / 'stale-library-title-refresh.json').read_text(encoding='utf8'))
snapshot = Path(r'I:\faderCraft\library.snapshot.db')
backup = reports / 'library-before-untagged-title-refresh.db'
if backup.exists():
    raise RuntimeError('Backup already exists; refusing to overwrite it')
db = sqlite3.connect(str(snapshot))
with sqlite3.connect(str(backup)) as saved:
    db.backup(saved)
pattern = re.compile(r'^\s*(0?[1-9]|[1-3]\d|40)(?:\s*[-.]\s+|\s+)([^\d].+?)\s*$')
log = {'changed': [], 'skipped': []}
with db:
    for filename, reason in stale['failed']:
        if reason != 'No readable Title tag':
            continue
        path = Path(filename)
        match = pattern.match(path.stem)
        if not match:
            log['skipped'].append(filename)
            continue
        locator = str(path.relative_to(Path(r'I:\Music')))
        result = db.execute('UPDATE tracks SET title = ? WHERE locator = ? AND title = ?',
                            (match[2], locator, path.stem))
        if result.rowcount == 1:
            log['changed'].append(dict(file=filename, old=path.stem, new=match[2]))
        else:
            log['skipped'].append(filename)
report = reports / 'untagged-library-title-refresh.json'
report.write_text(json.dumps(log, ensure_ascii=False, indent=2), encoding='utf8')
print({key: len(value) for key, value in log.items()}, report, backup)
