"""Remove confirmed track-index prefixes from portable music Title tags."""
import collections
import json
import os
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'build-tools' / 'python-tags'))
from mutagen import File

reports = Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'reports'
audit = json.loads((reports / 'remaining-numbered-titles.json').read_text(encoding='utf8'))
folder_counts = collections.Counter(str(Path(x['file']).parent) for x in audit['rows']
                                    if x.get('kind') in ('filename', 'strong'))
log_path = reports / 'remaining-numbered-title-changes.json'
log = {'changed': [], 'skipped': [], 'failed': []}

for row in audit['rows']:
    if row.get('kind') not in ('filename', 'strong'):
        continue
    title, number, candidate = row['title'], row['number'], row['candidate']
    folder = str(Path(row['file']).parent)
    # A title such as "3-Minute Rule" or "54-46 That's My Number" is not an
    # index merely because its filename repeats the same words.
    indexed = (number <= 40 and not candidate[0].isdigit() and
               not re.match(r'(?i)^track\s*\d+$', candidate) and
               (bool(re.match(r'^0\d', title)) or
                bool(re.match(r'^\d{1,2}\s+-\s+', title)) or
                bool(row['tracknumber']) or folder_counts[folder] >= 3 or
                (len(str(number)) == 2 and row['separator'] == '-')))
    if not indexed:
        log['skipped'].append(row)
        continue
    path = Path(row['file'])
    try:
        tags = File(path, easy=True)
        if tags is None or tags.get('title', [None])[0] != title:
            raise ValueError('Title changed since audit')
        old_tracknumber = tags.get('tracknumber', [])[:]
        tags['title'] = [candidate] + tags.get('title', [])[1:]
        if not old_tracknumber:
            tags['tracknumber'] = [str(number)]
        tags.save()
        check = File(path, easy=True)
        if check is None or check.get('title', [None])[0] != candidate:
            raise ValueError('write verification failed')
        log['changed'].append(dict(file=str(path), old=title, new=candidate,
                                   old_tracknumber=old_tracknumber,
                                   new_tracknumber=check.get('tracknumber', [])))
    except Exception as exc:
        log['failed'].append(dict(file=str(path), error=str(exc)))
    if (len(log['changed']) + len(log['failed'])) % 25 == 0:
        log_path.write_text(json.dumps(log, ensure_ascii=False, indent=2), encoding='utf8')

log_path.write_text(json.dumps(log, ensure_ascii=False, indent=2), encoding='utf8')
print({k: len(v) for k, v in log.items()}, log_path)
