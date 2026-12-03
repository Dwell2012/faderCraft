"""Check prefixed Title candidates against MusicBrainz recordings, with a resumable cache."""
import json
import re
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

report = json.loads(Path(sys.argv[1]).read_text(encoding='utf-8'))
out = Path(sys.argv[2])
cache = json.loads(out.read_text(encoding='utf-8')) if out.exists() else {}
pattern = re.compile(r'^\s*(\d{1,3})[._]\s*(.+)$')
headers = {'User-Agent': 'faderCraft/0.1 (https://github.com/Dwell2012/faderCraft)'}
items = []
for entry in report['numeric_titles']:
    old = entry['value']
    match = pattern.match(old)
    if not match or match.group(2)[0].isdigit():
        continue
    candidate = match.group(2).strip()
    file = entry['files'][0]
    artist = (file['artist'][0].strip() if file['artist'] else '')
    if ' - ' in candidate and (len(match.group(1)) == 3 or candidate.split(' - ', 1)[0].casefold() == artist.casefold()):
        candidate_artist, candidate = candidate.split(' - ', 1)
        if not artist:
            artist = candidate_artist
    if not artist:
        path_parts = Path(file['file']).parts
        if 'Artists' in path_parts:
            artist = path_parts[path_parts.index('Artists') + 1]
    if ' / ' in candidate and artist:
        lead, remainder = candidate.split(' / ', 1)
        if lead.casefold() == artist.casefold():
            candidate = remainder.strip()
    nested = re.match(r'^(\d{1,2})[._]\s*(.+)$', candidate)
    if nested and int(nested.group(1)) == int(match.group(1)):
        candidate = nested.group(2).strip()
    items.append((old, candidate, artist))
for index, (old, title, artist) in enumerate(items, 1):
    if old in cache and 'error' not in cache[old] and cache[old].get('candidate') == title:
        continue
    search = 'recording:"' + title.replace('"', '') + '"'
    if artist:
        search += ' AND artist:"' + artist.replace('"', '') + '"'
    url = 'https://musicbrainz.org/ws/2/recording/?' + urllib.parse.urlencode({'query': search, 'fmt': 'json', 'limit': 10})
    for attempt in range(3):
        try:
            with urllib.request.urlopen(urllib.request.Request(url, headers=headers), timeout=25) as response:
                recordings = json.load(response).get('recordings', [])
            cache[old] = {'candidate': title, 'artist': artist, 'recordings': [
                {'title': item.get('title'), 'id': item.get('id'), 'score': item.get('score'),
                 'artist_credit': [a.get('name') for a in item.get('artist-credit', []) if isinstance(a, dict)]}
                for item in recordings]}
            break
        except (urllib.error.HTTPError, urllib.error.URLError, TimeoutError, OSError) as exc:
            if attempt == 2:
                cache[old] = {'candidate': title, 'artist': artist, 'error': str(exc)}
            else:
                time.sleep(3)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(cache, ensure_ascii=False, indent=2), encoding='utf-8')
    if index % 20 == 0:
        print(f'checked {index}/{len(items)}', flush=True)
    time.sleep(1.1)
print(f'checked {len(items)} candidates; cache={out}')
