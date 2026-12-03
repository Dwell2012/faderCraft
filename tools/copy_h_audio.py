"""Copy the ROBDJ audio export into I:/Music; never alters source files."""

import argparse
import hashlib
import json
import os
import re
from pathlib import Path


AUDIO = {'.mp3', '.flac', '.wav', '.aiff', '.aif', '.m4a', '.mp4', '.ogg', '.opus', '.wma', '.aac'}
SOURCE = Path('H:/')
TARGET = Path('I:/Music')
REPORT = Path(os.environ['LOCALAPPDATA']) / 'DJCraft' / 'reports' / 'h-audio-copy.json'


def files(root):
    for directory, dirs, names in os.walk(str(root)):
        dirs[:] = [d for d in dirs if not d.startswith('._')]
        for name in names:
            path = Path(directory) / name
            if name.startswith('._') or path.suffix.lower() not in AUDIO:
                continue
            yield path


def canonical(name, choices):
    return choices.get(name.casefold(), name)


def artist_from_name(stem):
    match = re.match(r'^(.{2,65}?)\s+-\s+\S', stem)
    if not match:
        return None
    value = match[1].strip()
    if re.match(r'^\d+(?:[_ .-]|$)', value) or value.casefold() in {'unknown', 'various artists', 'va'}:
        return None
    return value


def destination(source, artists):
    parts = source.relative_to(SOURCE).parts
    if parts[0] == 'Contents' and len(parts) == 4:
        _, artist, release, filename = parts
        if artist == 'UnknownArtist':
            artist = artist_from_name(source.stem)
            if artist:
                artist = canonical(artist, artists)
                return TARGET / 'Artists' / artist / 'Unknown Release' / filename
            return TARGET / 'Misc' / 'Unknown Artist' / filename
        artist = canonical(artist, artists)
        release = 'Unknown Release' if release == 'UnknownAlbum' else release
        return TARGET / 'Artists' / artist / release / filename
    if parts[0].startswith('Justice - ') and len(parts) >= 2:
        return TARGET / 'Artists' / 'Justice' / '2022 - † (Anniversary Edition)' / Path(*parts[1:])
    if parts[0].startswith("The Dare - ") and len(parts) >= 2:
        return TARGET / 'Artists' / 'The Dare' / "2024 - What's Wrong With New York" / Path(*parts[1:])
    return TARGET / 'Misc' / 'H Import' / Path(*parts)


def digest(path):
    h = hashlib.blake2b(digest_size=32)
    with path.open('rb') as handle:
        for chunk in iter(lambda: handle.read(4 * 1024 * 1024), b''):
            h.update(chunk)
    return h.hexdigest()


def save(report):
    REPORT.parent.mkdir(parents=True, exist_ok=True)
    temporary = REPORT.with_suffix('.json.tmp')
    temporary.write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding='utf-8')
    temporary.replace(REPORT)


def plan():
    artists_root = TARGET / 'Artists'
    artists = {p.name.casefold(): p.name for p in artists_root.iterdir() if p.is_dir()}
    entries = []
    for source in files(SOURCE):
        target = destination(source, artists)
        entries.append(dict(source=str(source), destination=str(target), bytes=source.stat().st_size,
                            status='pending'))
    report = dict(source=str(SOURCE), destination=str(TARGET), entries=entries)
    save(report)
    print(f'planned={len(entries)} bytes={sum(e["bytes"] for e in entries)} report={REPORT}', flush=True)


def copy():
    report = json.loads(REPORT.read_text(encoding='utf-8'))
    entries = report['entries']
    for index, entry in enumerate(entries):
        if entry['status'] in {'copied', 'already_present'}:
            continue
        source = Path(entry['source'])
        target = Path(entry['destination'])
        try:
            if target.exists():
                if target.stat().st_size == source.stat().st_size and digest(target) == digest(source):
                    entry['status'] = 'already_present'
                    save(report)
                    continue
                suffix = digest(source)[:12]
                target = target.with_name(f'{target.stem} [H-{suffix}]{target.suffix}')
                entry['destination'] = str(target)
                if target.exists() and target.stat().st_size == source.stat().st_size and digest(target) == digest(source):
                    entry['status'] = 'already_present'
                    save(report)
                    continue
            target.parent.mkdir(parents=True, exist_ok=True)
            temporary = target.with_name(target.name + '.copying')
            source_hash = hashlib.blake2b(digest_size=32)
            with source.open('rb') as reader, temporary.open('wb') as writer:
                for chunk in iter(lambda: reader.read(4 * 1024 * 1024), b''):
                    writer.write(chunk)
                    source_hash.update(chunk)
            if temporary.stat().st_size != entry['bytes'] or digest(temporary) != source_hash.hexdigest():
                raise IOError('copy verification mismatch')
            temporary.replace(target)
            entry['status'] = 'copied'
            entry['hash'] = source_hash.hexdigest()
        except Exception as exc:
            entry['status'] = 'error'
            entry['error'] = str(exc)
        save(report)
        if (index + 1) % 25 == 0 or entry['status'] == 'error':
            counts = {status: sum(e['status'] == status for e in entries)
                      for status in ('copied', 'already_present', 'error', 'pending')}
            print(f'{index + 1}/{len(entries)} {counts}', flush=True)
    counts = {status: sum(e['status'] == status for e in entries)
              for status in ('copied', 'already_present', 'error', 'pending')}
    print(f'finished {counts} report={REPORT}', flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('mode', choices=['plan', 'copy'])
    args = parser.parse_args()
    if args.mode == 'plan':
        plan()
    else:
        copy()
