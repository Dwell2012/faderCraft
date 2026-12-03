"""Scan WMA Title tags in isolated processes so damaged files cannot stall the pass."""
import collections
import json
import os
import re
import subprocess
import sys
from pathlib import Path

library = Path(sys.argv[1])
output = Path(sys.argv[2])
if len(sys.argv) == 4 and sys.argv[3] == '--worker':
    sys.path.insert(0, str(Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'build-tools' / 'python-tags'))
    from mutagen.asf import ASF
    tags = ASF(str(library))
    print(json.dumps({'title': [str(v) for v in tags.get('Title', [])],
                      'artist': [str(v) for v in tags.get('Author', [])],
                      'tracknumber': [str(v) for v in tags.get('WM/TrackNumber', [])]}, ensure_ascii=False))
    sys.exit()
found = collections.defaultdict(list)
errors = []
files = [Path(directory) / name for directory, _, names in os.walk(library)
         for name in names if name.lower().endswith('.wma')]
for index, path in enumerate(files, 1):
    try:
        run = subprocess.run([sys.executable, __file__, str(path), str(output), '--worker'],
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=5)
        if run.returncode:
            raise ValueError(run.stderr.decode('utf-8', 'replace')[-200:])
        tags = json.loads(run.stdout.decode('utf-8'))
        for value in tags['title']:
            if re.match(r'^\s*\d{1,3}[._]\s*.+$', value):
                found[value].append({'file': str(path), 'artist': tags['artist'],
                                     'tracknumber': tags['tracknumber']})
    except Exception as exc:
        errors.append([str(path), str(exc)])
    if index % 200 == 0:
        print(f'WMA {index}/{len(files)}', flush=True)
report = {'root': str(library), 'scanned': len(files),
          'numeric_titles': [{'value': value, 'files': entries} for value, entries in sorted(found.items())],
          'errors': errors}
output.write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding='utf-8')
print(f'WMA scanned={len(files)} distinct={len(found)} occurrences={sum(map(len,found.values()))} errors={len(errors)} report={output}')
