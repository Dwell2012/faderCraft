"""Correct individually reviewed numbered title tags."""
import json
import os
import sys
from pathlib import Path

sys.path.insert(0, str(Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'build-tools' / 'python-tags'))
from mutagen import File

changes = [
    (r"I:\Music\Artists\ELTON JOHN'S\THE ROAD TO EL DORADO\ELTON JOHN'S - 06-16TH CENTURY MAN.mp3", '06-16TH CENTURY MAN', '16TH CENTURY MAN', '6'),
    (r'I:\Music\Artists\The Flintstones\The Flintstones\The Flintstones - 04 - 7 Night To Rock.mp3', '04 - 7 Night To Rock', '7 Night To Rock', '4'),
    (r'I:\Music\Artists\Trentem ller\The Last Resort (disk II)\Trentem ller - 11 Prana.flac', '11 Prana', 'Prana', '11'),
]
log = {'changed': [], 'failed': []}
for name, old, new, number in changes:
    try:
        file = Path(name)
        audio = File(file, easy=True)
        if audio is None or audio.get('title', [None])[0] != old:
            raise ValueError('Title missing or changed')
        previous_number = audio.get('tracknumber', [])[:]
        audio['title'] = [new] + audio.get('title', [])[1:]
        if not previous_number:
            audio['tracknumber'] = [number]
        audio.save()
        check = File(file, easy=True)
        if check is None or check.get('title', [None])[0] != new:
            raise ValueError('write verification failed')
        log['changed'].append(dict(file=name, old=old, new=new,
                                   old_tracknumber=previous_number))
    except Exception as exc:
        log['failed'].append(dict(file=name, error=str(exc)))
report = Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'reports' / 'numbered-title-exceptions.json'
report.write_text(json.dumps(log, ensure_ascii=False, indent=2), encoding='utf8')
print({key: len(value) for key, value in log.items()})
