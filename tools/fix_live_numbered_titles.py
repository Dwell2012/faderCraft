"""Remove remaining zero-padded track indexes from readable audio tags."""
import json
import os
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'build-tools' / 'python-tags'))
from mutagen import File

reports = Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'reports'
audit = json.loads((reports / 'live-numbered-titles.json').read_text(encoding='utf8'))
log = {'changed': [], 'skipped': [], 'failed': []}
for row in audit['rows']:
    if row.get('kind') not in ('uncertain', 'tracknumber'):
        continue
    title = row['title']
    match = re.match(r'^(0[1-9]|[1-3]\d)\s*([-._]|\s)\s*(\S.*)$', title)
    if not match:
        continue
    number, sep, candidate = int(match[1]), match[2], match[3].strip()
    # A zero-padded ordinal is unambiguous. Later ordinals require both a
    # separated index and an agreeing TrackNumber tag.
    track_agrees = any(re.match(r'^\s*0*' + str(number) + r'(?:/\d+)?\s*$', value)
                       for value in row['tracknumber'])
    safe = ((number < 10 and match[1].startswith('0')) or
            (number >= 10 and sep == '-' and track_agrees and ' - ' in title))
    if not safe or re.match(r'(?i)^track\s*\d+$', candidate):
        log['skipped'].append(row)
        continue
    path = Path(row['file'])
    try:
        audio = File(path, easy=True)
        if audio is None or audio.get('title', [None])[0] != title:
            raise ValueError('Title changed since audit')
        old_tracknumber = audio.get('tracknumber', [])[:]
        audio['title'] = [candidate] + audio.get('title', [])[1:]
        if not old_tracknumber:
            audio['tracknumber'] = [str(number)]
        audio.save()
        check = File(path, easy=True)
        if check is None or check.get('title', [None])[0] != candidate:
            raise ValueError('write verification failed')
        log['changed'].append(dict(file=str(path), old=title, new=candidate,
                                   old_tracknumber=old_tracknumber))
    except Exception as exc:
        log['failed'].append(dict(file=str(path), error=str(exc)))
report = reports / 'live-numbered-title-changes.json'
report.write_text(json.dumps(log, ensure_ascii=False, indent=2), encoding='utf8')
print({key: len(value) for key, value in log.items()}, report)
