"""Clean track indexes in identified album runs with sequential numbering."""
import json
import os
import re
import sqlite3
import sys
from pathlib import Path

sys.path.insert(0, str(Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'build-tools' / 'python-tags'))
from mutagen import File

albums = {
    'Artists\\Beenie Man\\Monsters of Dancehall',
    'Artists\\Ewan McGregor, Nicole Kidman\\Moulin Rouge',
    'Artists\\Avril Lavigne\\All You Will Never Know',
    'Artists\\Nsync\\Home for Christmas',
    'Artists\\The Commitments\\The Commitments Original Motion Picture Soundtrack',
    'Artists\\Chris Brown\\Fortune',
}
db = sqlite3.connect(r'I:\faderCraft\library.snapshot.db')
log = {'changed': [], 'skipped': [], 'failed': []}
for old, locator in db.execute('SELECT title, locator FROM tracks'):
    if str(Path(locator).parent) not in albums:
        continue
    match = re.match(r'^([1-3]\d)\s*[-._\\ ]\s*(.+)$', old or '')
    if not match:
        continue
    number, candidate = int(match[1]), match[2].strip(' _\\')
    if 'Beenie Man' in locator and candidate.casefold().startswith('beenie_man-'):
        candidate = candidate[len('beenie_man-'):].replace('_', ' ').strip().title()
    if not candidate or candidate[0].isdigit():
        log['skipped'].append([locator, old])
        continue
    path = Path(r'I:\Music') / locator
    try:
        audio = File(path, easy=True)
        if audio is None:
            raise ValueError('Cannot read audio tags')
        tagged = audio.get('title', [])
        if tagged and tagged[0] != old:
            log['skipped'].append([locator, 'Title tag differs from library'])
            continue
        previous_number = audio.get('tracknumber', [])[:]
        audio['title'] = [candidate] + tagged[1:]
        if not previous_number:
            audio['tracknumber'] = [str(number)]
        audio.save()
        check = File(path, easy=True)
        if check is None or check.get('title', [None])[0] != candidate:
            raise ValueError('write verification failed')
        log['changed'].append(dict(file=str(path), old=old, new=candidate,
                                   old_tracknumber=previous_number))
    except Exception as exc:
        log['failed'].append([str(path), str(exc)])
report = Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'reports' / 'numbered-album-runs.json'
report.write_text(json.dumps(log, ensure_ascii=False, indent=2), encoding='utf8')
print({key: len(value) for key, value in log.items()}, report)
