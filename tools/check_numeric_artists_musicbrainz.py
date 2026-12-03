"""Check digit-leading library artists against MusicBrainz's artist search."""
import json
import re
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

report = json.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))
cache_path = Path(sys.argv[2])
cache = json.loads(cache_path.read_text(encoding="utf-8")) if cache_path.exists() else {}
prefix = re.compile(r"^\s*\d{1,3}[._]\s*(.+)$")
prefixed_names = {}
other_names = {}
for entry in report["numeric_artists"]:
    value = entry["value"].strip()
    candidate = prefix.match(value)
    query = candidate.group(1).strip() if candidate else value
    if query:
        (prefixed_names if candidate else other_names).setdefault(query.casefold(), query)
names = dict(prefixed_names)
names.update({key: value for key, value in other_names.items() if key not in names})

headers = {"User-Agent": "faderCraft/0.1 (https://github.com/Dwell2012/faderCraft)"}
for index, (key, name) in enumerate(names.items(), 1):
    if key in cache and "error" not in cache[key]:
        continue
    url = "https://musicbrainz.org/ws/2/artist/?" + urllib.parse.urlencode({
        "query": 'artist:"' + name.replace('"', "") + '"', "fmt": "json", "limit": 10
    })
    for attempt in range(2):
        try:
            request = urllib.request.Request(url, headers=headers)
            with urllib.request.urlopen(request, timeout=20) as response:
                artists = json.load(response).get("artists", [])
            cache[key] = {"query": name, "artists": [
                {"name": a.get("name"), "id": a.get("id"), "score": a.get("score"),
                 "aliases": [v.get("name") for v in a.get("aliases", [])]}
                for a in artists
            ]}
            break
        except (urllib.error.HTTPError, urllib.error.URLError, TimeoutError, OSError) as error:
            if attempt == 1:
                cache[key] = {"query": name, "error": str(error)}
            else:
                time.sleep(2)
    cache_path.parent.mkdir(parents=True, exist_ok=True)
    cache_path.write_text(json.dumps(cache, ensure_ascii=False, indent=2), encoding="utf-8")
    if index % 25 == 0:
        print(f"checked {index}/{len(names)} names; {len(cache)} cached", flush=True)
    time.sleep(1.1)
print(f"checked {len(names)} distinct names; cache={cache_path}")
