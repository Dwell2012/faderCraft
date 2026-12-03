"""Replace Mastermix 'Track N' placeholders using the descriptive filenames."""
import json
import os
import re
import sqlite3
import sys
from pathlib import Path

sys.path.insert(0, str(Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'build-tools' / 'python-tags'))
from mutagen import File

db = sqlite3.connect(r'I:\faderCraft\library.snapshot.db')
log = {'changed': [], 'failed': []}
for old, locator in db.execute('SELECT title, locator FROM tracks WHERE locator LIKE ?',
                               ('Misc\\Mastermix Remixed\\%',)):
    if not re.match(r'^\d{2} - Track\s+\d+$', old or ''):
        continue
    path = Path(r'I:\Music') / locator
    match = re.match(r'^(\d{2}) - Mastermix - (.+)$', path.stem)
    if not match:
        continue
    number, title = match.groups()
    try:
        audio = File(path, easy=True)
        if audio is None or audio.get('title', [None])[0] != old:
            raise ValueError('Title tag differs from placeholder')
        old_number = audio.get('tracknumber', [])[:]
        audio['title'] = [title]
        if not old_number:
            audio['tracknumber'] = [str(int(number))]
        audio.save()
        check = File(path, easy=True)
        if check is None or check.get('title', [None])[0] != title:
            raise ValueError('write verification failed')
        log['changed'].append(dict(file=str(path), old=old, new=title,
                                   old_tracknumber=old_number))
    except Exception as exc:
        log['failed'].append([str(path), str(exc)])
report = Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'reports' / 'mastermix-placeholder-titles.json'
report.write_text(json.dumps(log, ensure_ascii=False, indent=2), encoding='utf8')
print({key: len(value) for key, value in log.items()}, report)
