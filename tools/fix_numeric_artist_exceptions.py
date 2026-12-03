"""Apply individually verified corrections left by the bulk numeric-artist pass."""
import json
import os
import sys
from pathlib import Path

sys.path.insert(0, str(Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'build-tools' / 'python-tags'))
from mutagen import File

report_dir = Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'reports'
original = json.loads((report_dir / 'numeric-artists-changes.json').read_text(encoding='utf-8'))
fixes = {
    '024_Secret Servise': ('Secret Service', 'https://musicbrainz.org/release/9bf56823-03fd-3dcd-8a46-893a3747f6cc'),
    '056_Gloria Gainor': ('Gloria Gaynor', 'https://musicbrainz.org/release/78b443b1-a32f-4ccf-aa4b-e35ad38d38bc'),
    '102_VideoKids': ('Video Kids', 'https://musicbrainz.org/release/a81df081-302f-4d4c-9dc0-773e4b621b1e'),
    '131_Eurithmics': ('Eurythmics', 'https://musicbrainz.org/release/778495d4-9ea2-4db3-bdaf-7fe51882ba46'),
    '142_London Beat': ('Londonbeat', 'https://musicbrainz.org/release-group/9f085dc4-bd7f-366e-a4c3-b0a849b4b112'),
}
log = {'changed': [], 'failed': [], 'unresolved': []}
for item in original['unresolved']:
    old = item['old']
    if old not in fixes:
        log['unresolved'].append(item)
        continue
    new, source = fixes[old]
    for path in item['files']:
        try:
            tags = File(path, easy=True)
            if tags is None or old not in tags.get(item['field'], []):
                raise ValueError('tag missing or changed')
            tags[item['field']] = [new if v == old else v for v in tags[item['field']]]
            tags.save()
            check = File(path, easy=True)
            if new not in check.get(item['field'], []) or old in check.get(item['field'], []):
                raise ValueError('write verification failed')
            log['changed'].append({'file': path, 'field': item['field'], 'old': old, 'new': new, 'source': source})
        except Exception as exc:
            log['failed'].append({'file': path, 'error': str(exc)})
out = report_dir / 'numeric-artists-manual-changes.json'
out.write_text(json.dumps(log, ensure_ascii=False, indent=2), encoding='utf-8')
print(f"changed={len(log['changed'])} failed={len(log['failed'])} unresolved={len(log['unresolved'])} log={out}")
