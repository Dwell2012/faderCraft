# Standalone player USB export

faderCraft's intended export unit is a playlist. Its order and repeated tracks
must survive export. Each unique audio file is copied only once; track metadata,
manual beatgrid corrections, hot cues, cue appearance, memory cues and loops,
saved loops, notes, play counts, rating, track colour and custom My Tags are
read from the library and portable folder database. Analysed section
suggestions remain separate and are never turned into player memory cues.

`Library::stage_usb_audio` is the first, **non-player-compatible** stage. It
copies audio beneath `Contents/` and saves an ordered manifest at
`faderCraft-export/playlist-<id>.json`. It deliberately does not write a
`PIONEER` directory. No current UI presents this as a finished USB export.

`tools/export_rekordbox_xml.py` turns that verified manifest into a rekordbox
XML import file, with playlist order, track metadata, grids, hot-cue names and
RGB colours, explicit memory cues/loops, saved loops and active-loop markers.
It also writes `.mytags.json` and `.browse.json` sidecars. My Tags derive from
genre, analysed energy, release decade and the track's custom player tags.
The browser offers these fields as well as BPM, key, history and search.
The XML follows AlphaTheta's published XML format. It can be imported in
rekordbox; the XML file itself is not read by standalone players.

For the 2026-11-30 OPUS QUAD test, the MIT-licensed `baken expressport` v4.15.2
consumed faderCraft's XML with `--generate-analysis --onelibrary --no-settings
--artwork` and wrote a player-ready stick. The OPUS QUAD read the playlist and
hot cues successfully. To include the new My Tags and browse layout, pass the
generated sidecars with `--my-tags` and `--browse`. This is an external test
bridge, not faderCraft's finished native USB writer. `--artwork` currently
exports embedded art; artwork cached only by faderCraft is not yet included.

The experimental one-command bridge is `tools/export_playlist_to_usb.py`:

```powershell
python tools/export_playlist_to_usb.py <library.db> <playlist-id> H:\ --baken <baken.exe> --artwork-root <library-cache-folder> --ffmpeg <ffmpeg.exe>
```

It stages audio in a temporary directory, embeds any cached cover art into
temporary MP3/M4A copies, builds XML and sidecars, asks baken to write both
player databases, and verifies exported audio hashes. The original music is
never changed. `--artwork-root` is optional; embedded artwork already present
in the source audio is exported without it. The four-track Trance playlist
passed this command on H: with both player databases and all four audio files
verified. The new memory cue, active-loop and custom-tag fields have automated
format tests, but have not yet been exercised on the OPUS QUAD hardware.

The next native writer must derive both `PIONEER/rekordbox/export.pdb` (Device Library,
used by XDJ-RX3) and `PIONEER/rekordbox/exportLibrary.db` (OneLibrary, used by
OPUS QUAD) from the same manifest and audio paths. Both formats must refer to
the same ANLZ analysis files. The writer must serialize beatgrid, waveform,
hot-cue, loop and playlist data according to each format's supported limits,
then verify every reference before publishing the new databases. Exports must
be tested on the actual RX3 and OPUS QUAD; parsing an export locally is not
sufficient evidence of player compatibility.

Implementation references are format observations and independent tests, not
source code to copy: AlphaTheta's OneLibrary export guide, Deep Symmetry's
rekordbox export analysis, and the fourfour reverse-engineering notes. openDJ
is GPL-2.0-or-later and is not a source of code for this MIT repository.
