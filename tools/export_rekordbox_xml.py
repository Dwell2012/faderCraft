"""Write a rekordbox XML import bridge from a verified faderCraft USB manifest.

The XML is for rekordbox import; standalone players do not read it directly.
"""

import argparse
from datetime import datetime, timezone
import json
import sqlite3
from pathlib import Path
from urllib.parse import quote
import xml.etree.ElementTree as ET

MEMORY_COLOURS = {
    "pink": 0xFF007F, "red": 0xFF0000, "orange": 0xFFA500,
    "yellow": 0xFFFF00, "green": 0x00FF00, "aqua": 0x25FDE9,
    "blue": 0x0000FF, "purple": 0x660099,
}


def memory_name(mark):
    name = mark.get("name") or ""
    rgb = mark.get("colour")
    if rgb is not None:
        # The XML cannot encode memory cue colour. Bake'n Deck accepts a
        # colour prefix in the name and strips it from the player's label.
        colour = min(MEMORY_COLOURS, key=lambda key: sum(
            ((rgb >> shift & 255) - (MEMORY_COLOURS[key] >> shift & 255)) ** 2
            for shift in (0, 8, 16)))
        name = "[{}]{}".format(colour, name)
    if mark.get("active"):
        name = "[active]" + name
    return name


def build(manifest_path: Path, usb_root: Path, source_db: Path = None) -> Path:
    data = json.loads(manifest_path.read_text(encoding="utf-8"))
    entries = data["entries"]
    unique = {entry["library_id"]: entry for entry in entries}
    sources = {}
    if source_db is not None:
        with sqlite3.connect(str(source_db)) as connection:
            for track_id in unique:
                row = connection.execute(
                    "SELECT s.location, t.locator FROM tracks t JOIN sources s ON s.id=t.source_id WHERE t.id=?",
                    (track_id,),
                ).fetchone()
                if row is None:
                    raise ValueError("Missing library track {}".format(track_id))
                sources[track_id] = Path(row[0]) / row[1]
    root = ET.Element("DJ_PLAYLISTS", Version="1.0.0")
    ET.SubElement(root, "PRODUCT", Name="faderCraft", Version="0.1.0", Company="faderCraft")
    collection = ET.SubElement(root, "COLLECTION", Entries=str(len(unique)))
    for track_id, entry in unique.items():
        audio = sources.get(track_id) or usb_root.joinpath(*Path(entry["relative_audio_path"]).parts)
        if not audio.is_file():
            raise FileNotFoundError(audio)
        url = "file://localhost/" + quote(audio.as_posix(), safe="/:().-_")
        attrs = {
            "TrackID": str(track_id),
            "Name": entry["title"],
            "Artist": entry["artist"],
            "Album": entry["album"],
            "Genre": entry["genre"],
            "Kind": audio.suffix.lstrip(".").upper(),
            "Size": str(audio.stat().st_size),
            "TotalTime": str(round(entry["duration_seconds"])),
            "Location": url,
        }
        if entry.get("year"):
            attrs["Year"] = str(entry["year"])
        if entry.get("bpm"):
            attrs["AverageBpm"] = f'{entry["bpm"]:.3f}'
        if entry.get("key"):
            attrs["Tonality"] = entry["key"]
        if entry.get("notes"):
            attrs["Comments"] = entry["notes"]
        if entry.get("play_count"):
            attrs["PlayCount"] = str(entry["play_count"])
        if entry.get("added_at"):
            attrs["DateAdded"] = datetime.fromtimestamp(
                entry["added_at"], timezone.utc).strftime("%Y-%m-%d")
        player = entry.get("player_metadata") or {}
        if player.get("rating") is not None:
            attrs["Rating"] = str(round(player["rating"] * 255 / 5))
        if player.get("colour") is not None:
            attrs["Colour"] = "0x{:06X}".format(player["colour"])
        song = ET.SubElement(collection, "TRACK", attrs)
        grid = entry.get("beat_grid")
        if grid and grid["bpm"] > 0:
            ET.SubElement(song, "TEMPO", {
                "Inizio": f'{grid["first_beat_seconds"]:.6f}',
                "Bpm": f'{grid["bpm"]:.3f}',
                "Metro": "4/4",
                # faderCraft stores beats until the next bar's 1 (0..3).
                # rekordbox stores the count at this grid marker (1..4).
                "Battito": str(((4 - grid["downbeat"]) % 4) + 1),
            })
        for number, cue in enumerate((entry.get("hot_cues") or [])[:8]):
            if not cue:
                continue
            end = cue.get("loop_end")
            style = (entry.get("cue_appearance") or [])
            style = style[number] if number < len(style) and style[number] else {}
            mark = {
                "Name": style.get("label") or chr(65 + number),
                "Type": "4" if end is not None else "0",
                "Start": f'{cue["seconds"]:.6f}',
                "Num": str(number),
            }
            if end is not None:
                mark["End"] = f"{end:.6f}"
            if style.get("colour") is not None:
                rgb = style["colour"]
                mark.update(Red=str(rgb >> 16 & 255), Green=str(rgb >> 8 & 255),
                            Blue=str(rgb & 255))
            ET.SubElement(song, "POSITION_MARK", mark)
        for cue in entry.get("memory_marks") or []:
            mark = {"Name": memory_name(cue), "Type": "4" if cue.get("end_seconds") is not None else "0",
                    "Start": f'{cue["start_seconds"]:.6f}', "Num": "-1"}
            if cue.get("end_seconds") is not None:
                mark["End"] = f'{cue["end_seconds"]:.6f}'
            ET.SubElement(song, "POSITION_MARK", mark)
        for number, loop in enumerate(entry.get("saved_loops") or []):
            if loop:
                ET.SubElement(song, "POSITION_MARK", {
                    "Name": "Saved loop {}".format(number + 1), "Type": "4",
                    "Start": f"{loop[0]:.6f}", "End": f"{loop[1]:.6f}", "Num": "-1",
                })
    playlists = ET.SubElement(root, "PLAYLISTS")
    folder = ET.SubElement(playlists, "NODE", Type="0", Name="ROOT", Count="1")
    playlist = ET.SubElement(folder, "NODE", Type="1", Name=data["playlist_name"],
                             Entries=str(len(entries)), KeyType="0")
    for entry in entries:
        ET.SubElement(playlist, "TRACK", Key=str(entry["library_id"]))
    output = manifest_path.with_suffix(".rekordbox.xml")
    ET.ElementTree(root).write(output, encoding="utf-8", xml_declaration=True)
    ET.parse(output)
    columns = [dict(name=name, tags=[]) for name in ("Genre", "Energy", "Era", "Custom")]
    track_tags = {}
    for track_id, entry in unique.items():
        tags = []
        if entry.get("genre"):
            tags.append((0, entry["genre"].strip()))
        if entry.get("energy"):
            tags.append((1, "Energy {}".format(entry["energy"])))
        if entry.get("year"):
            tags.append((2, "{}s".format(entry["year"] // 10 * 10)))
        for custom in (entry.get("player_metadata") or {}).get("tags") or []:
            tags.append((3, "Custom / " + custom))
        for index, tag in tags:
            if tag and tag not in columns[index]["tags"]:
                columns[index]["tags"].append(tag)
        if tags:
            track_tags[str(track_id)] = list(dict.fromkeys(tag for _, tag in tags if tag))
    for column in columns:
        column["tags"].sort()
    output.with_suffix(".mytags.json").write_text(
        json.dumps({"columns": columns, "tracks": track_tags}, ensure_ascii=False, indent=2),
        encoding="utf-8")
    output.with_suffix(".browse.json").write_text(json.dumps({
        "categories": ["PLAYLIST", "ARTIST", "ALBUM", "GENRE", "KEY", "BPM",
                       "YEAR", "FOLDER", "SEARCH", "DATE ADDED", "HISTORY"],
        "sort": ["DEFAULT", "ALPHABET", "ARTIST", "ALBUM", "BPM", "KEY",
                 "DATE ADDED", "DJ PLAY COUNT", "COMMENTS"],
    }, indent=2), encoding="utf-8")
    return output


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path)
    parser.add_argument("usb_root", type=Path)
    parser.add_argument("--source-db", type=Path,
                        help="Use original library audio paths so a USB writer can copy the files")
    args = parser.parse_args()
    print(build(args.manifest, args.usb_root, args.source_db))
