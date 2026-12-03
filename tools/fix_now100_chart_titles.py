"""Tag four unambiguous NOW 100 chart entries with their track titles."""
import json
import os
import sys
from pathlib import Path

sys.path.insert(0, str(Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'build-tools' / 'python-tags'))
from mutagen import File

root = Path(r'I:\Music\Artists')
items = [
    ('Ed Sheeran', 'NOW.That\'s.What.I.Call.Music.100.(2018)', '41 - Ed Sheeran - Sing.mp3', 'Sing', '41'),
    ('Mark Ronson, Bruno Mars', 'NOW.That\'s.What.I.Call.Music.100.(2018)', '42 - Mark Ronson, Bruno Mars - Uptown Funk.mp3', 'Uptown Funk', '42'),
    ('Justin Bieber', 'NOW Thats What I Call Music 100', '43 - Justin Bieber - Love Yourself.mp3', 'Love Yourself', '43'),
    ('Justin Bieber', 'NOW.That\'s.What.I.Call.Music.100.(2018)', '43 - Justin Bieber - Love Yourself.mp3', 'Love Yourself', '43'),
]
log = {'changed': [], 'failed': []}
for artist, album_folder, name, title, number in items:
    path = root / artist / album_folder / name
    try:
        audio = File(path, easy=True)
        if audio is None:
            raise ValueError('Cannot read tags')
        old = audio.get('title', [])[:]
        audio['title'] = [title]
        audio['artist'] = [artist]
        audio['tracknumber'] = [number]
        audio.save()
        check = File(path, easy=True)
        if check is None or check.get('title', [None])[0] != title:
            raise ValueError('write verification failed')
        log['changed'].append(dict(file=str(path), old=old, new=title))
    except Exception as exc:
        log['failed'].append([str(path), str(exc)])
report = Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'reports' / 'now100-chart-titles.json'
report.write_text(json.dumps(log, ensure_ascii=False, indent=2), encoding='utf8')
print({key: len(value) for key, value in log.items()}, report)
