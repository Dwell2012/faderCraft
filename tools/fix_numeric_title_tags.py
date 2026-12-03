"""Remove track-index prefixes from Title tags backed by MusicBrainz recordings."""
import json
import os
import re
import sys
import unicodedata
from pathlib import Path

sys.path.insert(0, str(Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'build-tools' / 'python-tags'))
from mutagen import File

report_dir = Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'reports'
inventory = json.loads((report_dir / 'numeric-titles.json').read_text(encoding='utf-8'))
matches = json.loads((report_dir / 'numeric-titles-musicbrainz.json').read_text(encoding='utf-8'))
out = report_dir / 'numeric-titles-changes.json'
dry_run = '--dry-run' in sys.argv

def comparable(value):
    value = unicodedata.normalize('NFKD', value.casefold())
    value = ''.join(c for c in value if not unicodedata.combining(c))
    return re.sub(r'[^\w]+', '', value)

previous = json.loads(out.read_text(encoding='utf-8')) if out.exists() and not dry_run else {}
log = {'changed': list(previous.get('changed', [])), 'failed': [], 'unresolved': []}
already_changed = {item['file'] for item in log['changed']}
for item in inventory['numeric_titles']:
    old = item['value']
    result = matches.get(old)
    if not result:
        log['unresolved'].append({'old': old, 'reason': 'genuine numeric pattern or no lookup', 'files': item['files']})
        continue
    if result.get('error'):
        log['unresolved'].append({'old': old, 'reason': result['error'], 'files': item['files']})
        continue
    title, artist = result['candidate'], result['artist']
    accepted = next((r for r in result['recordings']
                     if comparable(r['title'] or '') == comparable(title) and
                     any(comparable(a or '') == comparable(artist) for a in r['artist_credit'])), None)
    if not accepted:
        log['unresolved'].append({'old': old, 'candidate': title, 'artist': artist,
                                  'reason': 'no exact MusicBrainz recording and artist match',
                                  'files': item['files']})
        continue
    for file in item['files']:
        path = file['file']
        if path in already_changed:
            continue
        if dry_run:
            log['changed'].append({'file': path, 'old': old, 'new': title, 'musicbrainz_recording_id': accepted['id']})
            continue
        try:
            tags = File(path, easy=True)
            if tags is None or old not in tags.get('title', []):
                raise ValueError('Title tag missing or changed')
            tags['title'] = [title if v == old else v for v in tags['title']]
            tags.save()
            check = File(path, easy=True)
            if title not in check.get('title', []) or old in check.get('title', []):
                raise ValueError('write verification failed')
            log['changed'].append({'file': path, 'old': old, 'new': title,
                                   'musicbrainz_recording_id': accepted['id']})
        except Exception as exc:
            log['failed'].append({'file': path, 'error': str(exc)})
if dry_run:
    out = report_dir / 'numeric-titles-plan.json'
out.write_text(json.dumps(log, ensure_ascii=False, indent=2), encoding='utf-8')
print(f"{'planned' if dry_run else 'changed'}={len(log['changed'])} failed={len(log['failed'])} unresolved={len(log['unresolved'])}")
