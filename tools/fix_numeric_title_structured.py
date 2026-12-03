"""Finish clear numbered-title formats that have imperfect source spelling."""
import json
import os
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'build-tools' / 'python-tags'))
from mutagen import File

report_dir = Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'reports'
prior = json.loads((report_dir / 'numeric-titles-changes.json').read_text(encoding='utf-8'))
out = {'changed': [], 'failed': [], 'unresolved': []}

def same(a, b):
    return re.sub(r'[^\w]+', '', a.casefold()) == re.sub(r'[^\w]+', '', b.casefold())

for item in prior['unresolved']:
    old = item['old']
    new = None
    reason = None
    m = re.match(r'^\d{3}_(.+?) - (.+)$', old)
    if m:
        credit, song = m.groups()
        file = item['files'][0]
        path = Path(file['file'])
        parts = path.parts
        folder_artist = parts[parts.index('Artists') + 1] if 'Artists' in parts else ''
        if same(credit, folder_artist) or any(same(credit, a) for a in file['artist']):
            new, reason = song.strip(), 'numbered Artist - Title tag agrees with artist folder or tag'
    elif re.match(r'^\d{2}\. Johnny Cash / (.+)$', old):
        m = re.match(r'^\d{2}\. Johnny Cash / (.+)$', old)
        if all('Johnny Cash' in f['artist'] for f in item['files']):
            new, reason = m.group(1).strip(), 'numbered Johnny Cash / Title tag agrees with artist tag'
    elif old.startswith('12. Ain\'t It Funny (Murder Remix)'):
        new, reason = old[4:].strip(), 'https://musicbrainz.org/release/f491c49e-31c9-44e6-93c6-c1aa4981e6b2'
    elif old.startswith("13. Feelin' So Good"):
        new, reason = old[4:].strip(), 'https://musicbrainz.org/release/01b2d5df-4e41-40a9-b36b-56dcbda0bfc3'
    if not new:
        out['unresolved'].append(item)
        continue
    for file in item['files']:
        path = file['file']
        try:
            tags = File(path, easy=True)
            if tags is None or old not in tags.get('title', []):
                raise ValueError('Title tag missing or changed')
            tags['title'] = [new if value == old else value for value in tags['title']]
            tags.save()
            check = File(path, easy=True)
            if new not in check.get('title', []) or old in check.get('title', []):
                raise ValueError('write verification failed')
            out['changed'].append({'file': path, 'old': old, 'new': new, 'basis': reason})
        except Exception as exc:
            out['failed'].append({'file': path, 'error': str(exc)})
path = report_dir / 'numeric-titles-structured-changes.json'
path.write_text(json.dumps(out, ensure_ascii=False, indent=2), encoding='utf-8')
print(f"changed={len(out['changed'])} failed={len(out['failed'])} unresolved={len(out['unresolved'])} log={path}")
