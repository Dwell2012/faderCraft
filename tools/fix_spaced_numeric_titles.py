"""Remove obvious track indexes from Title tags, with a verified change log."""
import json
import os
import re
import sqlite3
import sys
from pathlib import Path

sys.path.insert(0, str(Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'build-tools' / 'python-tags'))
from mutagen import File

root = Path(sys.argv[1])
report = Path(sys.argv[2])
dry_run = '--dry-run' in sys.argv
db = sqlite3.connect(f'file:{(root.parent / "faderCraft" / "library.snapshot.db").as_posix()}?mode=ro', uri=True)
prefix = re.compile(r'^\s*(\d{1,3})(\s*[-._]\s*|\s+)(\S.*)$')
explicit = re.compile(r'^\s*(?:\d{1,3}\s+-\s+|\d{1,3}\.\s+|\d{1,3}_\s*|0\d[-.]\s*)')


def number(value):
    found = re.match(r'^\s*(\d{1,3})(?:/\d+)?\s*$', value)
    return int(found[1]) if found else None


seen = set()
log = {'changed': [], 'skipped': [], 'errors': []}
for locator, snapshot_title in db.execute('SELECT locator, title FROM tracks'):
    match = prefix.match(snapshot_title)
    if not match:
        continue
    path = root / locator
    if path in seen:
        continue
    seen.add(path)
    try:
        tags = File(path, easy=True)
        if tags is None:
            log['skipped'].append([str(path), 'unrecognized audio'])
            continue
        title = tags.get('title', [path.stem])[0]
        match = prefix.match(title)
        if not match:
            continue
        index, separator, candidate = int(match[1]), match[2], match[3].strip()
        stem = path.stem
        stem_match = prefix.match(stem)
        stem_agrees = bool(stem_match and int(stem_match[1]) == index
                           and (stem_match[3].casefold() == candidate.casefold()
                                or stem_match[3].casefold().endswith(' - ' + candidate.casefold())))
        tag_agrees = index in [number(value) for value in tags.get('tracknumber', [])]
        # A separating dash/dot/underscore is strong evidence when the same
        # index is also in the filename. Plain spaces require TrackNumber too.
        safe = (1 <= index <= 40 and len(candidate) >= 3 and not candidate[0].isdigit() and stem_agrees
                and (tag_agrees or bool(explicit.match(title))))
        if not safe:
            log['skipped'].append([str(path), title, tags.get('tracknumber', [])])
            continue
        if not dry_run:
            tags['title'] = [candidate] + tags.get('title', [])[1:]
            if not tags.get('tracknumber'):
                tags['tracknumber'] = [str(index)]
            tags.save()
            check = File(path, easy=True)
            if check is None or check.get('title', [None])[0] != candidate:
                raise RuntimeError('write verification failed')
        log['changed'].append(dict(file=str(path), old=title, new=candidate,
                                   tracknumber=tags.get('tracknumber', [])))
    except Exception as exc:
        log['errors'].append([str(path), str(exc)])
    if len(seen) % 250 == 0:
        print(f'checked {len(seen)}', flush=True)
report.parent.mkdir(parents=True, exist_ok=True)
report.write_text(json.dumps(log, ensure_ascii=False, indent=2), encoding='utf-8')
print(f'{"planned" if dry_run else "changed"}={len(log["changed"])} '
      f'skipped={len(log["skipped"])} errors={len(log["errors"])} report={report}')
