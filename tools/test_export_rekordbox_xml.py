import json
import tempfile
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path

from export_rekordbox_xml import build


class ExportXmlTest(unittest.TestCase):
    def test_cues_loops_appearance_and_sidecars(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            audio = root / "Contents" / "song.mp3"
            audio.parent.mkdir()
            audio.write_bytes(b"test")
            entry = {
                "library_id": 7, "relative_audio_path": "Contents/song.mp3",
                "title": "Song", "artist": "Artist", "album": "Album",
                "genre": "Trance", "year": 2004, "duration_seconds": 100.,
                "bpm": 140., "key": "8A", "energy": 8, "added_at": 1104537600,
                "play_count": 3, "notes": "Drop at 32",
                "beat_grid": {"bpm": 140., "first_beat_seconds": 0.1, "downbeat": 1},
                "hot_cues": [{"seconds": 4., "loop_end": None}],
                "cue_appearance": [{"label": "Drop", "colour": 0x123456}],
                "memory_marks": [{"start_seconds": 8., "end_seconds": 12.,
                                  "name": "Build", "colour": 0x0000ff, "active": True}],
                "saved_loops": [None, [20., 24.]],
                "player_metadata": {"rating": 4, "colour": 0x0000ff, "tags": ["Peak time"]},
            }
            manifest = root / "playlist.json"
            manifest.write_text(json.dumps({"playlist_name": "Trance", "entries": [entry]}))
            output = build(manifest, root)
            song = ET.parse(output).getroot().find("COLLECTION/TRACK")
            self.assertEqual(song.get("Comments"), "Drop at 32")
            self.assertEqual(song.get("PlayCount"), "3")
            self.assertEqual(song.get("Rating"), "204")
            self.assertEqual(song.get("Colour"), "0x0000FF")
            self.assertEqual(song.find("TEMPO").get("Battito"), "4")
            marks = song.findall("POSITION_MARK")
            self.assertEqual(len(marks), 3)
            self.assertEqual(marks[0].get("Name"), "Drop")
            self.assertEqual(marks[0].get("Red"), "18")
            self.assertEqual(marks[1].get("Name"), "[active][blue]Build")
            self.assertEqual(marks[1].get("Num"), "-1")
            tags = json.loads(output.with_suffix(".mytags.json").read_text())
            self.assertEqual(tags["tracks"]["7"], ["Trance", "Energy 8", "2000s", "Custom / Peak time"])


if __name__ == "__main__":
    unittest.main()
