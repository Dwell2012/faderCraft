"""Remove verified track-number prefixes from artist tags, with an audit log."""
import collections
import json
import os
import re
import sys
import unicodedata
from pathlib import Path

sys.path.insert(0, str(Path(os.environ["LOCALAPPDATA"]) / "DJCraft" / "build-tools" / "python-tags"))
from mutagen import File

inventory = json.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))
matches = json.loads(Path(sys.argv[2]).read_text(encoding="utf-8"))
log_path = Path(sys.argv[3])
dry_run = "--dry-run" in sys.argv[4:]
pattern = re.compile(r"^\s*\d{1,3}[._]\s*(.+)$")
edits = collections.defaultdict(dict)
unresolved = []
for item in inventory["numeric_artists"]:
    if item["field"] == "albumartist" and item["value"].strip().isdigit():
        for path in item["files"]:
            if "\\R&B Lovesongs 2009\\" in path:
                edits[path]["albumartist"] = {
                    "old": item["value"], "new": "Various Artists",
                    "musicbrainz_release_id": "67075269-e36a-4834-be50-7ab6fa61b01b"
                }
            elif "\\Greatest Hits I (The Platinum Collection)\\" in path and "\\Queen\\" in path:
                edits[path]["albumartist"] = {
                    "old": item["value"], "new": "Queen",
                    "musicbrainz_release_id": "72fef61a-52f6-4a90-902e-dafa12e4137c"
                }
    match = pattern.match(item["value"])
    if not match:
        continue
    artist = match.group(1).strip()
    result = matches.get(artist.casefold(), {})
    if artist.isdigit() or any(
        a.get("name", "").casefold() == item["value"].casefold()
        for a in result.get("artists", [])
    ):
        unresolved.append({"field": item["field"], "old": item["value"],
                           "candidate": artist, "count": item["count"],
                           "reason": "numeric candidate or verified numeric artist",
                           "files": item["files"]})
        continue

    def comparable(value):
        value = unicodedata.normalize("NFKD", value.casefold())
        value = "".join(c for c in value if not unicodedata.combining(c))
        return re.sub(r"[^\w]+", "", value)

    def exact_musicbrainz_match(name):
        return next((a for a in matches.get(name.casefold(), {}).get("artists", [])
                     if comparable(a.get("name", "")) == comparable(name) or
                     comparable(name) in [comparable(v) for v in a.get("aliases", []) if v]), None)

    verified = exact_musicbrainz_match(artist)
    # A comma-separated artist credit is not necessarily one MusicBrainz
    # artist entity. Confirm its first credited performer before stripping a
    # clear track-number prefix; preserve the complete original credit.
    if verified is None and "," in artist:
        verified = exact_musicbrainz_match(artist.split(",", 1)[0].strip())
    if verified is None:
        unresolved.append({"field": item["field"], "old": item["value"],
                           "candidate": artist, "count": item["count"],
                           "error": result.get("error"), "files": item["files"]})
        continue
    for path in item["files"]:
        edits[path][item["field"]] = {"old": item["value"], "new": artist,
                                      "musicbrainz_artist_id": verified["id"]}

log = {"changed": [], "failed": [], "unresolved": unresolved}
if dry_run:
    print(f"planned_files={len(edits)} unresolved_tags={len(unresolved)}")
    for item in unresolved:
        print(f"unresolved {item['old']}")
    sys.exit(0)
for path, fields in edits.items():
    try:
        tags = File(path, easy=True)
        if tags is None:
            raise ValueError("unsupported or unreadable audio tags")
        for field, edit in fields.items():
            values = list(tags.get(field, []))
            if edit["old"] not in values:
                raise ValueError("tag changed since inventory: " + field)
            tags[field] = [edit["new"] if value == edit["old"] else value for value in values]
        tags.save()
        log["changed"].append({"file": path, "fields": fields})
    except Exception as exc:
        log["failed"].append({"file": path, "fields": fields, "error": str(exc)})
    # Keep a durable recovery record even if a later write fails.
    log_path.write_text(json.dumps(log, ensure_ascii=False, indent=2), encoding="utf-8")

print(f"changed_files={len(log['changed'])} failed={len(log['failed'])} "
      f"unresolved_tags={len(unresolved)} log={log_path}")
