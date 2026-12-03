"""Experimental one-command player USB export via the MIT-licensed baken CLI.

Original music files are never changed. Cached artwork is embedded in temporary
copies before baken builds the player library. Native writers remain planned.
"""

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tempfile

from export_rekordbox_xml import build


def digest(path):
    value = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            value.update(chunk)
    return value.hexdigest()


def embed_cached_artwork(manifest, stage, cache_root, ffmpeg):
    embedded = 0
    for entry in manifest["entries"]:
        relative = entry.get("cached_artwork_file")
        if not relative:
            continue
        parts = Path(relative).parts
        if len(parts) != 2 or parts[0].lower() != "artwork":
            raise ValueError("Unsafe cached artwork path: " + relative)
        cover = cache_root.joinpath(*parts)
        source = stage.joinpath(*Path(entry["relative_audio_path"]).parts)
        if not cover.is_file() or source.suffix.lower() not in (".mp3", ".m4a"):
            continue
        temporary = source.with_name(source.stem + ".cover-temp" + source.suffix)
        command = [ffmpeg, "-v", "error", "-y", "-i", str(source), "-i", str(cover),
                   "-map", "0:a:0", "-map", "1:v:0", "-c:a", "copy",
                   "-c:v", "mjpeg", "-disposition:v:0", "attached_pic"]
        if source.suffix.lower() == ".mp3":
            command += ["-id3v2_version", "3"]
        command.append(str(temporary))
        try:
            subprocess.run(command, check=True)
            if not temporary.is_file() or temporary.stat().st_size == 0:
                raise RuntimeError("Artwork embedding produced no audio file")
            temporary.replace(source)
            embedded += 1
        finally:
            if temporary.exists():
                temporary.unlink()
    return embedded


def export(database, playlist, device, baken, cache_root, ffmpeg):
    if not device.is_dir():
        raise ValueError("USB root is missing: " + str(device))
    with tempfile.TemporaryDirectory(prefix="fadercraft-player-export-") as directory:
        stage = Path(directory)
        repo = Path(__file__).resolve().parent.parent
        subprocess.run(["cargo", "run", "-q", "-p", "djcraft-library", "--example",
                        "stage_usb_playlist", "--", str(database), str(playlist), str(stage)],
                       cwd=str(repo), check=True)
        manifest_path = stage / "faderCraft-export" / ("playlist-{}.json".format(playlist))
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        embedded = embed_cached_artwork(manifest, stage, cache_root, ffmpeg) if cache_root else 0
        xml = build(manifest_path, stage)
        command = [baken, "expressport", str(xml), "--device", str(device),
                   "--playlist", manifest["playlist_name"], "--generate-analysis",
                   "--onelibrary", "--no-settings", "--artwork", "--my-tags",
                   str(xml.with_suffix(".mytags.json")), "--browse",
                   str(xml.with_suffix(".browse.json"))]
        subprocess.run(command, check=True)
        databases = device / "PIONEER" / "rekordbox"
        for filename in ("export.pdb", "exportExt.pdb", "exportLibrary.db"):
            if not (databases / filename).is_file():
                raise RuntimeError("Missing player database: " + filename)
        staged_hashes = {digest(stage.joinpath(*Path(entry["relative_audio_path"]).parts))
                         for entry in manifest["entries"]}
        exported_hashes = {digest(path) for path in (device / "Contents").rglob("*")
                           if path.is_file()}
        if not staged_hashes.issubset(exported_hashes):
            raise RuntimeError("Exported audio failed SHA-256 verification")
        print("Verified {} tracks; {} temporary audio covers embedded.".format(
            len(manifest["entries"]), embedded))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("database", type=Path)
    parser.add_argument("playlist_id", type=int)
    parser.add_argument("usb_root", type=Path)
    parser.add_argument("--baken", default=shutil.which("baken") or "baken")
    parser.add_argument("--ffmpeg", default=shutil.which("ffmpeg") or "ffmpeg")
    parser.add_argument("--artwork-root", type=Path)
    args = parser.parse_args()
    export(args.database, args.playlist_id, args.usb_root, args.baken,
           args.artwork_root, args.ffmpeg)
