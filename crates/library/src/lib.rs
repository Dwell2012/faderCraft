//! Music library: the database of sources and tracks.
//!
//! A track belongs to a source and is found by a locator within it. Local
//! folders are the only source so far; other kinds (network shares, plugin
//! sources) fit the same two fields.

pub mod artwork;
mod camelot;
mod export;
mod flow;
mod flow_automation;
pub mod folder_state;
mod history;
mod import;
pub mod lookup;
mod memory_marks;
mod metadata;
mod organise;
mod player_metadata;
mod scan;
mod tags;
pub mod usb_export;
mod watch;

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};

pub use camelot::Camelot;
pub use flow::{
    ClipPlacement, FLOW_LANES, Flow, FlowClip, FlowScript, FlowTempoMap, FlowTempoPoint,
    MAX_CLIP_SPEED, MAX_KEY_SHIFT, MIN_CLIP_SECONDS, MIN_CLIP_SPEED, MIN_SLICE_SECONDS,
    snap_flow_start,
};
pub use flow_automation::{FlowAutomationLane, FlowAutomationPoint};
pub use import::{ImportSummary, ImportedPlaylist, discover_playlists, read_playlists};
pub use memory_marks::MemoryMark;
pub use organise::{
    DuplicateGroup, EnergyBand, Group, GroupCount, KeyFit, PlaylistFolder, Rule, SmartRules,
    Suggestion, TextField, TextOp,
};
pub use player_metadata::PlayerMetadata;
pub use scan::{Artwork, ScanProgress, ScanSummary, TrackEdit, read_artwork, read_tagged_bpm};
pub use tags::{
    AlignOptions, ApplySummary, BatchTagEdit, Cleanup, Placement, PlannedChange, TagBatch, TagField,
};
pub use watch::FolderWatcher;

pub use history::PlayHistoryEntry;
pub use metadata::SavedLookup;

const SCHEMA_VERSION: i64 = 31;

/// A measured tempo is shown only when the analysis was at least this sure
/// of it. Below that (mixes with several tempos, music with no clear beat)
/// the tempo in the file's tags is shown instead.
const MIN_TEMPO_CONFIDENCE: f64 = 0.1;
/// A detected key is shown only when the track's notes fit it at least this
/// well. Below that (drum tracks, speech, music that changes key) the track
/// is left without one.
const MIN_KEY_CONFIDENCE: f64 = 0.5;

/// SQL for the tempo a track is listed with, over `tracks t`: a tempo typed
/// in by hand, else a trustworthy measurement, else the tags' tempo. With
/// [`KeepTagged::tempo`], the tags' tempo comes before the measurement.
fn shown_bpm_sql() -> String {
    format!(
        "CASE WHEN t.bpm_manual = 0 AND t.tempo_confidence >= {MIN_TEMPO_CONFIDENCE}
                   AND NOT (t.bpm IS NOT NULL AND {keep})
              THEN t.tempo_bpm ELSE t.bpm END",
        keep = option_sql("keep_tagged_tempo", KeepTagged::default().tempo),
    )
}

/// SQL for the key a track is listed with, over `tracks t`: a key typed in
/// by hand, else the tags' key or a trustworthy detected one, in the order
/// [`KeepTagged::key`] sets.
fn shown_key_sql() -> String {
    let detected =
        format!("CASE WHEN t.key_confidence >= {MIN_KEY_CONFIDENCE} THEN t.key_detected END");
    format!(
        "CASE WHEN t.key_manual = 1 OR {keep} THEN COALESCE(t.key, {detected})
              ELSE COALESCE({detected}, t.key) END",
        keep = option_sql("keep_tagged_key", KeepTagged::default().key),
    )
}

fn option_sql(name: &str, default: bool) -> String {
    format!(
        "COALESCE((SELECT value FROM options WHERE name = '{name}'), {})",
        default as i64
    )
}

/// Whether what a file's tags say about its tempo and key is listed in
/// place of what analysis measured. Either way, the measurement is kept,
/// and a beat grid always comes from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeepTagged {
    pub tempo: bool,
    pub key: bool,
}

impl Default for KeepTagged {
    /// Measured tempos are usually more precise than tagged ones, while a
    /// key in the tags has often been set with care, by the user or by
    /// another program.
    fn default() -> Self {
        Self {
            tempo: false,
            key: true,
        }
    }
}

#[derive(Debug)]
pub enum Error {
    Database(rusqlite::Error),
    Io(io::Error),
    /// The database was written by a newer djcraft.
    NewerSchema(i64),
    /// A playlist file from another program could not be understood.
    Import(String),
    /// A file's tags could not be written.
    Tags(String),
    /// An online lookup failed.
    Lookup(String),
    /// A change to the library could not be made, for the reason given.
    Library(String),
    /// A folder could not be watched for changes.
    Watch(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Database(e) => write!(f, "library database error: {e}"),
            Error::Io(e) => write!(f, "library file error: {e}"),
            Error::Import(message) => write!(f, "cannot import: {message}"),
            Error::Tags(message) => write!(f, "cannot write tags: {message}"),
            Error::Lookup(message) => f.write_str(message),
            Error::Library(message) => f.write_str(message),
            Error::Watch(message) => write!(f, "cannot watch folder: {message}"),
            Error::NewerSchema(version) => write!(
                f,
                "library was created by a newer version (schema {version})"
            ),
        }
    }
}

impl std::error::Error for Error {}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Database(e)
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub id: i64,
    pub kind: SourceKind,
    pub name: String,
    /// For a folder, its absolute path. Empty for loose files.
    pub location: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SourceKind {
    /// A folder; everything under it belongs to the library.
    Folder,
    /// Individual files from anywhere on disk, such as tracks brought in
    /// by an imported playlist. Each is located by its absolute path.
    Files,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    /// Additional estimated mode; Camelot remains the legacy compatibility key.
    pub modal_key: Option<ModalKeyResult>,
    pub id: i64,
    /// A particular occurrence in an ordered playlist, if listed from one.
    pub playlist_entry: Option<i64>,
    pub source_id: i64,
    /// The name of the source the track came from, such as its folder.
    pub source_name: String,
    pub source_kind: SourceKind,
    /// Where to load the track from.
    pub path: PathBuf,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub genre: String,
    pub duration_seconds: f64,
    /// The measured tempo when there is a trustworthy one, otherwise the
    /// tempo from the file's tags.
    pub bpm: Option<f64>,
    /// The key as the file's tags spell it. For a file with no key in its
    /// tags, the detected key when there is a trustworthy one, in Camelot
    /// notation.
    pub key: Option<String>,
    /// The key's place on the Camelot wheel, when it can be understood.
    pub camelot: Option<Camelot>,
    /// Energy of the track as a whole, 1 to 10, once analysed.
    pub energy: Option<u8>,
    /// The year in the file's tags.
    pub year: Option<i32>,
    /// The file was not found at the last scan.
    pub missing: bool,
    /// When the track joined the library, in seconds since 1970.
    pub added_at: i64,
}

/// A point in a track where a new section begins.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CuePoint {
    pub seconds: f64,
    /// Energy of the section that starts here, 1 to 10.
    pub energy: u8,
}

/// What key analysis found for a track.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KeyResult {
    pub key: Camelot,
    /// 0.0 to 1.0.
    pub confidence: f64,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ModalKeyResult {
    pub tonic: u8,
    pub mode: String,
    pub score: f64,
    pub margin: f64,
}
impl ModalKeyResult {
    pub fn label(&self, semitones: i32) -> String {
        const NOTES: [&str; 12] = [
            "C", "C♯", "D", "E♭", "E", "F", "F♯", "G", "A♭", "A", "B♭", "B",
        ];
        format!(
            "{} {}",
            NOTES[(i32::from(self.tonic) + semitones).rem_euclid(12) as usize],
            self.mode
        )
    }
}

/// What tempo analysis found for a track.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TempoResult {
    pub bpm: f64,
    pub first_beat_seconds: f64,
    /// Which of the first four beats starts a bar, counting the first beat
    /// as 0.
    pub downbeat: u8,
    /// 0.0 to 1.0.
    pub confidence: f64,
}

impl TempoResult {
    pub fn beat_seconds(&self) -> f64 {
        60.0 / self.bpm
    }

    /// The length of one bar, taking four beats to the bar.
    pub fn bar_seconds(&self) -> f64 {
        4.0 * self.beat_seconds()
    }

    /// Time of the first beat that starts a bar.
    pub fn first_bar_seconds(&self) -> f64 {
        self.first_beat_seconds + self.downbeat as f64 * self.beat_seconds()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Playlist {
    pub id: i64,
    pub name: String,
    pub track_count: usize,
    /// The folder it is in; `None` at the top level.
    pub folder: Option<i64>,
    /// Optional parent playlist; sublists retain their own tracks and ordering.
    pub parent: Option<i64>,
    /// For a smart playlist, the rules that choose its tracks.
    pub rules: Option<SmartRules>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Crate {
    pub id: i64,
    pub name: String,
    pub track_count: usize,
    pub parent: Option<i64>,
}

/// Which tracks to list.
#[derive(Clone, Debug, Default)]
pub struct TrackQuery {
    /// Only this track.
    pub id: Option<i64>,
    /// Only tracks from this source.
    pub source: Option<i64>,
    /// Only tracks in this playlist, in playlist order.
    pub playlist: Option<i64>,
    /// Only tracks in this crate; each track appears at most once.
    pub crate_id: Option<i64>,
    /// Words that must each appear in the track or its saved online metadata.
    pub search: String,
    /// Only tracks in one of these keys. Empty means any key.
    pub keys: Vec<Camelot>,
    /// Only tracks in this automatic group.
    pub group: Option<Group>,
}

/// A database-backed browser page. `limit` is capped by the caller; the
/// library never needs to materialize the complete result to produce it.
#[derive(Clone, Debug)]
pub struct TrackWindow {
    pub offset: usize,
    pub limit: usize,
    pub sort_column: &'static str,
    pub descending: bool,
    pub locator_prefix: Option<String>,
}

/// One connection to the library database. Open one per thread; they share
/// the file safely.
pub struct Library {
    conn: Connection,
}

impl Library {
    /// Publish a consistent, standalone SQLite snapshot, without copying live WAL files.
    /// The destination must not already exist.
    pub fn snapshot(&self, destination: &Path) -> Result<()> {
        self.conn
            .execute("VACUUM INTO ?1", [destination.to_string_lossy().as_ref()])?;
        Ok(())
    }

    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        Self::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        // WAL lets the UI keep reading while a scan writes.
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", true)?;
        conn.busy_timeout(Duration::from_secs(10))?;

        let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(Error::NewerSchema(version));
        }
        if version < 1 {
            conn.execute_batch(
                "BEGIN;
                 CREATE TABLE sources (
                     id INTEGER PRIMARY KEY,
                     kind TEXT NOT NULL,
                     location TEXT NOT NULL,
                     name TEXT NOT NULL,
                     UNIQUE (kind, location)
                 );
                 CREATE TABLE tracks (
                     id INTEGER PRIMARY KEY,
                     source_id INTEGER NOT NULL REFERENCES sources (id) ON DELETE CASCADE,
                     locator TEXT NOT NULL,
                     title TEXT NOT NULL,
                     artist TEXT NOT NULL,
                     album TEXT NOT NULL,
                     genre TEXT NOT NULL,
                     duration REAL NOT NULL,
                     bpm REAL,
                     key TEXT,
                     file_size INTEGER NOT NULL,
                     modified_at INTEGER NOT NULL,
                     added_at INTEGER NOT NULL,
                     UNIQUE (source_id, locator)
                 );
                 PRAGMA user_version = 1;
                 COMMIT;",
            )?;
        }
        if version < 2 {
            // A playlist holds references to tracks, so one playlist can mix
            // tracks from any number of sources.
            conn.execute_batch(
                "BEGIN;
                 CREATE TABLE playlists (
                     id INTEGER PRIMARY KEY,
                     name TEXT NOT NULL,
                     created_at INTEGER NOT NULL
                 );
                 CREATE TABLE playlist_tracks (
                     playlist_id INTEGER NOT NULL REFERENCES playlists (id) ON DELETE CASCADE,
                     track_id INTEGER NOT NULL REFERENCES tracks (id) ON DELETE CASCADE,
                     position INTEGER NOT NULL,
                     PRIMARY KEY (playlist_id, track_id)
                 );
                 CREATE INDEX playlist_tracks_order ON playlist_tracks (playlist_id, position);
                 PRAGMA user_version = 2;
                 COMMIT;",
            )?;
        }
        if version < 3 {
            // Results of tempo analysis. `tempo_version` says which version
            // of the analysis produced them; it is NULL for a track that has
            // not been analysed since its file last changed.
            // `bpm_manual` marks a tempo the user typed in, which analysis
            // must not replace.
            conn.execute_batch(
                "BEGIN;
                 ALTER TABLE tracks ADD COLUMN tempo_bpm REAL;
                 ALTER TABLE tracks ADD COLUMN tempo_first_beat REAL;
                 ALTER TABLE tracks ADD COLUMN tempo_confidence REAL;
                 ALTER TABLE tracks ADD COLUMN tempo_version INTEGER;
                 ALTER TABLE tracks ADD COLUMN bpm_manual INTEGER NOT NULL DEFAULT 0;
                 PRAGMA user_version = 3;
                 COMMIT;",
            )?;
        }
        if version < 4 {
            // Flows: sets planned on a timeline of lanes. A clip is a section
            // of a track (`offset` seconds in, `length` seconds long) placed
            // on a lane at `start` seconds.
            conn.execute_batch(
                "BEGIN;
                 CREATE TABLE flows (
                     id INTEGER PRIMARY KEY,
                     name TEXT NOT NULL,
                     created_at INTEGER NOT NULL
                 );
                 CREATE TABLE flow_clips (
                     id INTEGER PRIMARY KEY,
                     flow_id INTEGER NOT NULL REFERENCES flows (id) ON DELETE CASCADE,
                     track_id INTEGER NOT NULL REFERENCES tracks (id) ON DELETE CASCADE,
                     lane INTEGER NOT NULL,
                     start REAL NOT NULL,
                     offset REAL NOT NULL,
                     length REAL NOT NULL
                 );
                 CREATE INDEX flow_clips_order ON flow_clips (flow_id, start);
                 PRAGMA user_version = 4;
                 COMMIT;",
            )?;
        }
        if version < 5 {
            // What structure analysis found: an energy level for the track,
            // and cue points where its sections begin.
            conn.execute_batch(
                "BEGIN;
                 ALTER TABLE tracks ADD COLUMN energy INTEGER;
                 CREATE TABLE cues (
                     track_id INTEGER NOT NULL REFERENCES tracks (id) ON DELETE CASCADE,
                     position INTEGER NOT NULL,
                     seconds REAL NOT NULL,
                     energy INTEGER NOT NULL,
                     PRIMARY KEY (track_id, position)
                 );
                 PRAGMA user_version = 5;
                 COMMIT;",
            )?;
        }
        if version < 6 {
            // Cue points the user has edited are theirs: analysis leaves
            // them alone from then on.
            conn.execute_batch(
                "BEGIN;
                 ALTER TABLE tracks ADD COLUMN cues_manual INTEGER NOT NULL DEFAULT 0;
                 PRAGMA user_version = 6;
                 COMMIT;",
            )?;
        }
        if version < 7 {
            // A clip can be stretched: played faster or slower than its
            // track, to bring it to another tempo.
            conn.execute_batch(
                "BEGIN;
                 ALTER TABLE flow_clips ADD COLUMN speed REAL NOT NULL DEFAULT 1.0;
                 PRAGMA user_version = 7;
                 COMMIT;",
            )?;
        }
        if version < 8 {
            // A clip's key can be shifted up or down by semitones.
            conn.execute_batch(
                "BEGIN;
                 ALTER TABLE flow_clips ADD COLUMN key_shift INTEGER NOT NULL DEFAULT 0;
                 PRAGMA user_version = 8;
                 COMMIT;",
            )?;
        }
        if version < 9 {
            // The key found by analysis, in Camelot notation. It stands in
            // for a key the file's tags do not give; `key` stays what the
            // tags say.
            conn.execute_batch(
                "BEGIN;
                 ALTER TABLE tracks ADD COLUMN key_detected TEXT;
                 ALTER TABLE tracks ADD COLUMN key_confidence REAL;
                 PRAGMA user_version = 9;
                 COMMIT;",
            )?;
        }
        if version < 10 {
            // Which beat starts a bar; options that change how tracks are
            // listed, shared by every connection; and a mark for a key the
            // user typed in, which then stands over any detected one.
            conn.execute_batch(
                "BEGIN;
                 ALTER TABLE tracks ADD COLUMN tempo_downbeat INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE tracks ADD COLUMN key_manual INTEGER NOT NULL DEFAULT 0;
                 CREATE TABLE options (
                     name TEXT PRIMARY KEY,
                     value INTEGER NOT NULL
                 );
                 PRAGMA user_version = 10;
                 COMMIT;",
            )?;
        }
        if version < 11 {
            // Tag changes written together, with each file's old and new
            // tags and names, so that a batch can be undone.
            conn.execute_batch(
                "BEGIN;
                 CREATE TABLE tag_batches (
                     id INTEGER PRIMARY KEY,
                     label TEXT NOT NULL,
                     created_at INTEGER NOT NULL,
                     undone INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE TABLE tag_history (
                     batch_id INTEGER NOT NULL REFERENCES tag_batches (id) ON DELETE CASCADE,
                     track_id INTEGER REFERENCES tracks (id) ON DELETE SET NULL,
                     path_before TEXT NOT NULL,
                     path_after TEXT NOT NULL,
                     before TEXT NOT NULL,
                     after TEXT NOT NULL
                 );
                 CREATE INDEX tag_history_batch ON tag_history (batch_id);
                 PRAGMA user_version = 11;
                 COMMIT;",
            )?;
        }
        if version < 12 {
            // The year from the tags. `year_checked` marks tracks whose tags
            // have been looked at for it, so older libraries can catch up.
            conn.execute_batch(
                "BEGIN;
                 ALTER TABLE tracks ADD COLUMN year INTEGER;
                 ALTER TABLE tracks ADD COLUMN year_checked INTEGER NOT NULL DEFAULT 0;
                 PRAGMA user_version = 12;
                 COMMIT;",
            )?;
        }
        if version < 13 {
            // Tracks whose files have gone are kept, so that they can be
            // found again.
            conn.execute_batch(
                "BEGIN;
                 ALTER TABLE tracks ADD COLUMN missing INTEGER NOT NULL DEFAULT 0;
                 PRAGMA user_version = 13;
                 COMMIT;",
            )?;
        }
        if version < 14 {
            // Folders of playlists, which may sit in other folders.
            conn.execute_batch(
                "BEGIN;
                 CREATE TABLE playlist_folders (
                     id INTEGER PRIMARY KEY,
                     name TEXT NOT NULL,
                     parent_id INTEGER REFERENCES playlist_folders (id) ON DELETE CASCADE,
                     created_at INTEGER NOT NULL
                 );
                 ALTER TABLE playlists ADD COLUMN folder_id INTEGER
                     REFERENCES playlist_folders (id) ON DELETE SET NULL;
                 PRAGMA user_version = 14;
                 COMMIT;",
            )?;
        }
        if version < 15 {
            // The rules of a smart playlist, which chooses its own tracks.
            conn.execute_batch(
                "BEGIN;
                 ALTER TABLE playlists ADD COLUMN rules TEXT;
                 PRAGMA user_version = 15;
                 COMMIT;",
            )?;
        }
        if version < 16 {
            // Files left out of the library on purpose, such as duplicates,
            // which scans do not add back.
            conn.execute_batch(
                "BEGIN;
                 CREATE TABLE ignored_files (
                     source_id INTEGER NOT NULL REFERENCES sources (id) ON DELETE CASCADE,
                     locator TEXT NOT NULL,
                     PRIMARY KEY (source_id, locator)
                 );
                 PRAGMA user_version = 16;
                 COMMIT;",
            )?;
        }
        if version < 17 {
            conn.execute_batch(
                "BEGIN;
                 CREATE TABLE play_sets (id INTEGER PRIMARY KEY, started_at INTEGER NOT NULL DEFAULT (unixepoch()));
                 INSERT INTO play_sets DEFAULT VALUES;
                 CREATE TABLE play_history (
                     id INTEGER PRIMARY KEY,
                     set_id INTEGER NOT NULL REFERENCES play_sets(id),
                     path TEXT NOT NULL,
                     title TEXT NOT NULL,
                     played_at INTEGER NOT NULL DEFAULT (unixepoch()),
                     UNIQUE(set_id, path)
                 );
                 PRAGMA user_version = 17;
                 COMMIT;",
            )?;
        }
        if version < 18 {
            conn.execute_batch(
                "BEGIN;
                 CREATE TABLE track_metadata (
                     track_id INTEGER PRIMARY KEY REFERENCES tracks(id) ON DELETE CASCADE,
                     title TEXT NOT NULL, artist TEXT NOT NULL, album TEXT NOT NULL,
                     genre TEXT NOT NULL, year INTEGER,
                     candidate TEXT NOT NULL, details TEXT NOT NULL,
                     search_text TEXT NOT NULL, saved_at INTEGER NOT NULL DEFAULT (unixepoch())
                 );
                 PRAGMA user_version = 18;
                 COMMIT;",
            )?;
        }
        if version < 19 {
            conn.execute_batch(
                "BEGIN;
                 CREATE TABLE track_identities (
                     track_id INTEGER PRIMARY KEY REFERENCES tracks(id) ON DELETE CASCADE,
                     token TEXT NOT NULL UNIQUE DEFAULT (lower(hex(randomblob(16))))
                 );
                 INSERT INTO track_identities(track_id) SELECT id FROM tracks;
                 CREATE TRIGGER tracks_assign_identity AFTER INSERT ON tracks BEGIN
                     INSERT INTO track_identities(track_id) VALUES(NEW.id);
                 END;
                 PRAGMA user_version=19;
                 COMMIT;",
            )?;
        }
        if version < 20 {
            conn.execute_batch(
                "BEGIN;
                 ALTER TABLE playlists ADD COLUMN parent_playlist_id INTEGER
                     REFERENCES playlists(id) ON DELETE SET NULL;
                 CREATE INDEX playlist_children ON playlists(parent_playlist_id);
                 PRAGMA user_version=20;
                 COMMIT;",
            )?;
        }
        if version < 21 {
            conn.execute_batch("BEGIN; ALTER TABLE tracks ADD COLUMN key_modal TEXT; PRAGMA user_version=21; COMMIT;")?;
        }
        if version < 22 {
            conn.execute_batch(
                "BEGIN;
                 ALTER TABLE playlist_tracks RENAME TO old_playlist_tracks;
                 CREATE TABLE playlist_tracks (
                     id INTEGER PRIMARY KEY,
                     playlist_id INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
                     track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
                     position INTEGER NOT NULL
                 );
                 INSERT INTO playlist_tracks (playlist_id, track_id, position)
                     SELECT playlist_id, track_id, position FROM old_playlist_tracks
                     ORDER BY playlist_id, position;
                 DROP TABLE old_playlist_tracks;
                 CREATE INDEX playlist_tracks_order ON playlist_tracks(playlist_id, position);
                 PRAGMA user_version=22;
                 COMMIT;",
            )?;
        }
        if version < 23 {
            conn.execute_batch(
                "BEGIN;
                 CREATE TABLE crates (
                     id INTEGER PRIMARY KEY,
                     name TEXT NOT NULL,
                     created_at INTEGER NOT NULL
                 );
                 CREATE TABLE crate_tracks (
                     crate_id INTEGER NOT NULL REFERENCES crates(id) ON DELETE CASCADE,
                     track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
                     PRIMARY KEY(crate_id, track_id)
                 );
                 PRAGMA user_version=23;
                 COMMIT;",
            )?;
        }
        if version < 24 {
            conn.execute_batch("BEGIN;
                ALTER TABLE crates ADD COLUMN parent_id INTEGER REFERENCES crates(id) ON DELETE SET NULL;
                CREATE INDEX crate_children ON crates(parent_id);
                PRAGMA user_version=24;
                COMMIT;")?;
        }
        if version < 25 {
            conn.execute_batch(
                "BEGIN;
                UPDATE playlists SET parent_playlist_id=NULL WHERE parent_playlist_id IS NOT NULL;
                PRAGMA user_version=25;
                COMMIT;",
            )?;
        }
        if version < 26 {
            conn.execute_batch(
                "BEGIN;
                ALTER TABLE tracks ADD COLUMN tempo_first_beat_manual REAL;
                ALTER TABLE tracks ADD COLUMN tempo_downbeat_manual INTEGER;
                PRAGMA user_version=26;
                COMMIT;",
            )?;
        }
        if version < 27 {
            conn.execute_batch(
                "BEGIN;
                 CREATE TABLE flow_scripts (
                     id INTEGER PRIMARY KEY,
                     flow_id INTEGER NOT NULL REFERENCES flows(id) ON DELETE CASCADE,
                     clip_id INTEGER NOT NULL REFERENCES flow_clips(id) ON DELETE CASCADE,
                     beat_offset REAL NOT NULL,
                     duration_beats REAL NOT NULL,
                     program TEXT NOT NULL,
                     from_value REAL NOT NULL,
                     to_value REAL NOT NULL
                 );
                 CREATE INDEX flow_scripts_order ON flow_scripts(flow_id, clip_id, beat_offset, id);
                 PRAGMA user_version=27;
                 COMMIT;",
            )?;
        }
        if version < 28 {
            conn.execute_batch(
                "BEGIN;
                 ALTER TABLE flows ADD COLUMN tempo_bpm REAL NOT NULL DEFAULT 120.0;
                 ALTER TABLE flow_clips ADD COLUMN tempo_override INTEGER NOT NULL DEFAULT 0;
                 UPDATE flows SET tempo_bpm = COALESCE((
                     SELECT CASE
                         WHEN t.bpm_manual = 1 AND t.bpm BETWEEN 40 AND 300 THEN t.bpm
                         WHEN t.tempo_bpm BETWEEN 40 AND 300 THEN t.tempo_bpm
                         WHEN t.bpm BETWEEN 40 AND 300 THEN t.bpm
                         ELSE NULL END
                     FROM flow_clips c JOIN tracks t ON t.id = c.track_id
                     WHERE c.flow_id = flows.id ORDER BY c.start, c.id LIMIT 1
                 ), 120.0);
                 UPDATE flow_clips SET tempo_override = 1 WHERE ABS(speed - 1.0) > 0.000001;
                 PRAGMA user_version=28;
                 COMMIT;",
            )?;
        }
        if version < 29 {
            conn.execute_batch(
                "BEGIN;
                 CREATE TABLE flow_tempo_points (
                     id INTEGER PRIMARY KEY,
                     flow_id INTEGER NOT NULL REFERENCES flows(id) ON DELETE CASCADE,
                     beat REAL NOT NULL,
                     bpm REAL NOT NULL,
                     handle_beat REAL,
                     handle_bpm REAL,
                     UNIQUE(flow_id, beat)
                 );
                 INSERT INTO flow_tempo_points(flow_id, beat, bpm)
                     SELECT id, 0.0, tempo_bpm FROM flows;
                 PRAGMA user_version=29;
                 COMMIT;",
            )?;
        }
        if version < 30 {
            conn.execute_batch(
                "BEGIN;
                 CREATE TABLE IF NOT EXISTS flow_automation_lanes (
                     id INTEGER PRIMARY KEY,
                     flow_id INTEGER NOT NULL REFERENCES flows(id) ON DELETE CASCADE,
                     deck INTEGER NOT NULL CHECK(deck BETWEEN 0 AND 3),
                     parameter TEXT NOT NULL,
                     slot INTEGER NOT NULL DEFAULT 0,
                     effect_json TEXT NOT NULL DEFAULT '',
                     UNIQUE(flow_id, deck, parameter, slot)
                 );
                 CREATE TABLE IF NOT EXISTS flow_automation_points (
                     id INTEGER PRIMARY KEY,
                     lane_id INTEGER NOT NULL REFERENCES flow_automation_lanes(id) ON DELETE CASCADE,
                     beat REAL NOT NULL CHECK(beat >= 0),
                     value REAL NOT NULL CHECK(value >= -1 AND value <= 1),
                     UNIQUE(lane_id, beat)
                 );
                 PRAGMA user_version=30;
                 COMMIT;",
            )?;
        }
        if version < 31 {
            let mut columns = conn.prepare("PRAGMA table_info(flow_automation_points)")?;
            let existing = columns
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<rusqlite::Result<std::collections::HashSet<_>>>()?;
            drop(columns);
            conn.execute_batch("BEGIN;")?;
            for (name, definition) in [
                ("step", "INTEGER NOT NULL DEFAULT 0"),
                ("handle_beat", "REAL"),
                ("handle_value", "REAL"),
            ] {
                if !existing.contains(name) {
                    conn.execute_batch(&format!(
                        "ALTER TABLE flow_automation_points ADD COLUMN {name} {definition};"
                    ))?;
                }
            }
            conn.execute_batch("PRAGMA user_version=31; COMMIT;")?;
        }
        Ok(Self { conn })
    }

    pub fn keep_tagged(&self) -> Result<KeepTagged> {
        let option = |name: &str, default: bool| -> Result<bool> {
            Ok(self
                .conn
                .query_row("SELECT value FROM options WHERE name = ?1", [name], |row| {
                    row.get(0)
                })
                .optional()?
                .unwrap_or(default))
        };
        let default = KeepTagged::default();
        Ok(KeepTagged {
            tempo: option("keep_tagged_tempo", default.tempo)?,
            key: option("keep_tagged_key", default.key)?,
        })
    }

    pub fn set_keep_tagged(&self, keep: KeepTagged) -> Result<()> {
        for (name, on) in [
            ("keep_tagged_tempo", keep.tempo),
            ("keep_tagged_key", keep.key),
        ] {
            self.conn.execute(
                "INSERT INTO options (name, value) VALUES (?1, ?2)
                 ON CONFLICT (name) DO UPDATE SET value = excluded.value",
                params![name, on],
            )?;
        }
        Ok(())
    }

    /// Marks every track as needing analysis again, as after a change to how
    /// it is done. Returns how many there are.
    pub fn reset_analysis(&self) -> Result<usize> {
        Ok(self
            .conn
            .execute("UPDATE tracks SET tempo_version = NULL", [])?)
    }

    /// Tracks whose tempo has not been analysed by this `version` of the
    /// analysis, or whose file has changed since it was.
    pub fn pending_tempo_analysis(&self, version: i64) -> Result<Vec<(i64, PathBuf)>> {
        let mut statement = self.conn.prepare(
            "SELECT t.id, s.location, t.locator
             FROM tracks t JOIN sources s ON s.id = t.source_id
             WHERE t.tempo_version IS NULL OR t.tempo_version < ?1
             ORDER BY t.id",
        )?;
        let rows = statement.query_map([version], |row| {
            let root: String = row.get(1)?;
            let locator: String = row.get(2)?;
            Ok((row.get(0)?, Path::new(&root).join(locator)))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Records the outcome of tempo analysis; `None` when no steady tempo
    /// was found. Either way the track is not analysed again until its file
    /// or the analysis version changes.
    pub fn store_tempo(&self, id: i64, version: i64, tempo: Option<TempoResult>) -> Result<()> {
        self.conn.execute(
            "UPDATE tracks SET tempo_bpm = ?2, tempo_first_beat = ?3, tempo_confidence = ?4,
                               tempo_downbeat = ?5, tempo_version = ?6
             WHERE id = ?1",
            params![
                id,
                tempo.map(|t| t.bpm),
                tempo.map(|t| t.first_beat_seconds),
                tempo.map(|t| t.confidence),
                tempo.map_or(0, |t| t.downbeat),
                version
            ],
        )?;
        Ok(())
    }

    /// Records the outcome of key analysis; `None` when no key was found.
    pub fn store_key(&self, id: i64, key: Option<KeyResult>) -> Result<()> {
        self.conn.execute(
            "UPDATE tracks SET key_detected = ?2, key_confidence = ?3, key_modal=NULL WHERE id = ?1",
            params![
                id,
                key.map(|k| k.key.to_string()),
                key.map(|k| k.confidence)
            ],
        )?;
        Ok(())
    }

    /// Stores additional analysis without rewriting tags or manual keys.
    pub fn store_modal_key(&self, id: i64, key: Option<ModalKeyResult>) -> Result<()> {
        if let Some(key) = &key
            && (key.tonic >= 12
                || ![
                    "Ionian",
                    "Dorian",
                    "Phrygian",
                    "Lydian",
                    "Mixolydian",
                    "Aeolian",
                    "Locrian",
                ]
                .contains(&key.mode.as_str())
                || !key.score.is_finite()
                || !(-1. ..=1.).contains(&key.score)
                || !key.margin.is_finite()
                || !(0. ..=2.).contains(&key.margin))
        {
            return Err(Error::Library("Invalid modal key analysis".into()));
        }
        let json = key
            .map(|key| serde_json::to_string(&key))
            .transpose()
            .map_err(|e| Error::Library(e.to_string()))?;
        self.conn.execute(
            "UPDATE tracks SET key_modal=?2 WHERE id=?1",
            params![id, json],
        )?;
        Ok(())
    }

    /// Records what analysis found: a track's energy and cue points. Cue
    /// points the user has edited are kept as they are.
    pub fn store_structure(
        &mut self,
        id: i64,
        energy: Option<u8>,
        cues: &[CuePoint],
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE tracks SET energy = ?2 WHERE id = ?1",
            params![id, energy],
        )?;
        let edited: bool = self
            .conn
            .query_row(
                "SELECT cues_manual FROM tracks WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(false);
        if edited {
            return Ok(());
        }
        self.replace_cues(id, cues)
    }

    /// Sets a track's cue points by hand. They are stored in time order, and
    /// analysis will not replace them.
    pub fn set_cues(&mut self, id: i64, cues: &[CuePoint]) -> Result<()> {
        let mut cues = cues.to_vec();
        cues.sort_by(|a, b| a.seconds.total_cmp(&b.seconds));
        self.replace_cues(id, &cues)?;
        self.conn
            .execute("UPDATE tracks SET cues_manual = 1 WHERE id = ?1", [id])?;
        self.save_folder_manual_cues(id)?;
        Ok(())
    }

    fn replace_cues(&mut self, id: i64, cues: &[CuePoint]) -> Result<()> {
        let transaction = self.conn.transaction()?;
        transaction.execute("DELETE FROM cues WHERE track_id = ?1", [id])?;
        for (position, cue) in cues.iter().enumerate() {
            transaction.execute(
                "INSERT INTO cues (track_id, position, seconds, energy) VALUES (?1, ?2, ?3, ?4)",
                params![id, position as i64, cue.seconds, cue.energy],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// A track's cue points, in order.
    pub fn cues(&self, id: i64) -> Result<Vec<CuePoint>> {
        let mut statement = self
            .conn
            .prepare("SELECT seconds, energy FROM cues WHERE track_id = ?1 ORDER BY position")?;
        let cues = statement.query_map([id], |row| {
            Ok(CuePoint {
                seconds: row.get(0)?,
                energy: row.get(1)?,
            })
        })?;
        Ok(cues.collect::<rusqlite::Result<_>>()?)
    }

    /// The library track stored at `path`, if there is one. The path may
    /// go through a link (such as `/tmp` on macOS); folders are stored by
    /// their real path.
    pub fn track_at(&self, path: &Path) -> Result<Option<i64>> {
        let real = canonical(path).unwrap_or_else(|_| path.to_path_buf());
        let path = real.as_path();
        for source in self.sources()? {
            let locator = match source.kind {
                SourceKind::Folder => match path.strip_prefix(&source.location) {
                    Ok(relative) => relative.to_string_lossy().into_owned(),
                    Err(_) => continue,
                },
                SourceKind::Files => path.to_string_lossy().into_owned(),
            };
            let id = self
                .conn
                .query_row(
                    "SELECT id FROM tracks WHERE source_id = ?1 AND locator = ?2",
                    params![source.id, locator],
                    |row| row.get(0),
                )
                .optional()?;
            if id.is_some() {
                return Ok(id);
            }
        }
        Ok(None)
    }

    /// The beat grid measured for a track: its tempo, first beat and bars.
    pub fn beat_grid(&self, id: i64) -> Result<Option<TempoResult>> {
        let bpm = shown_bpm_sql();
        Ok(self
            .conn
            .query_row(
                &format!("SELECT CASE WHEN tempo_first_beat_manual IS NOT NULL THEN COALESCE({bpm}, tempo_bpm)
                        ELSE tempo_bpm END, COALESCE(tempo_first_beat_manual, tempo_first_beat),
                    CASE WHEN tempo_first_beat_manual IS NOT NULL THEN 1.0 ELSE tempo_confidence END,
                    COALESCE(tempo_downbeat_manual, tempo_downbeat)
                 FROM tracks t WHERE id = ?1 AND (tempo_bpm IS NOT NULL OR (tempo_first_beat_manual IS NOT NULL AND {bpm} IS NOT NULL))
                   AND (tempo_first_beat_manual IS NOT NULL OR tempo_confidence >= ?2)"),
                params![id, MIN_TEMPO_CONFIDENCE],
                |row| {
                    Ok(TempoResult {
                        bpm: row.get(0)?,
                        first_beat_seconds: row.get(1)?,
                        downbeat: row.get(3)?,
                        confidence: row.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    /// Pins the beatgrid origin and bar phase independently of analysis.
    /// Re-analysis and file rescans leave this correction intact.
    pub fn set_beat_grid_anchor(
        &self,
        id: i64,
        first_beat_seconds: f64,
        downbeat: u8,
    ) -> Result<()> {
        if !first_beat_seconds.is_finite() || first_beat_seconds < 0. || downbeat >= 4 {
            return Err(Error::Library(
                "first beat must be a non-negative time and bar beat must be 1–4".into(),
            ));
        }
        let changed = self.conn.execute(
            "UPDATE tracks SET tempo_first_beat_manual=?2, tempo_downbeat_manual=?3
             WHERE id=?1 AND (duration<=0 OR ?2<=duration)",
            params![id, first_beat_seconds, downbeat],
        )?;
        if changed == 0 {
            return Err(Error::Library(
                "first beat must fall within the track".into(),
            ));
        }
        self.save_folder_beat_grid(id, Some((first_beat_seconds, downbeat)))?;
        Ok(())
    }

    pub fn clear_beat_grid_anchor(&self, id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE tracks SET tempo_first_beat_manual=NULL, tempo_downbeat_manual=NULL WHERE id=?1", [id],
        )?;
        self.save_folder_beat_grid(id, None)?;
        Ok(())
    }

    pub fn beat_grid_anchor_is_manual(&self, id: i64) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT tempo_first_beat_manual IS NOT NULL FROM tracks WHERE id=?1",
            [id],
            |row| row.get(0),
        )?)
    }

    pub fn create_playlist(&self, name: &str) -> Result<Playlist> {
        self.create_playlist_in_folder(name, None)
    }

    /// Creates a playlist directly in a folder, or at the top level.
    pub fn create_playlist_in_folder(&self, name: &str, folder: Option<i64>) -> Result<Playlist> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::Library("a playlist needs a name".into()));
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        self.conn.execute(
            "INSERT INTO playlists (name, created_at, folder_id) VALUES (?1, ?2, ?3)",
            params![name, now, folder],
        )?;
        Ok(Playlist {
            id: self.conn.last_insert_rowid(),
            name: name.to_string(),
            track_count: 0,
            folder,
            parent: None,
            rules: None,
        })
    }

    /// All playlists, oldest first. A smart playlist's count is of the
    /// tracks its rules choose now.
    pub fn playlists(&self) -> Result<Vec<Playlist>> {
        let mut statement = self.conn.prepare(
            "SELECT p.id, p.name, COUNT(pt.track_id), p.folder_id, p.rules, p.parent_playlist_id
             FROM playlists p LEFT JOIN playlist_tracks pt ON pt.playlist_id = p.id
             GROUP BY p.id ORDER BY p.created_at, p.id",
        )?;
        let playlists = statement.query_map([], |row| {
            Ok((
                Playlist {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    track_count: row.get::<_, i64>(2)? as usize,
                    folder: row.get(3)?,
                    parent: row.get(5)?,
                    rules: None,
                },
                row.get::<_, Option<String>>(4)?,
            ))
        })?;
        let mut playlists: Vec<(Playlist, Option<String>)> =
            playlists.collect::<rusqlite::Result<_>>()?;
        let smart: Vec<(usize, SmartRules)> = playlists
            .iter()
            .enumerate()
            .filter_map(|(index, (_, rules))| {
                rules
                    .as_deref()
                    .and_then(SmartRules::from_json)
                    .map(|rules| (index, rules))
            })
            .collect();
        if !smart.is_empty() {
            let now = organise::now();
            let mut offset = 0;
            loop {
                let chunk = self.tracks_window(
                    &TrackQuery::default(),
                    None,
                    None,
                    &TrackWindow {
                        offset,
                        limit: 256,
                        sort_column: "artist",
                        descending: false,
                        locator_prefix: None,
                    },
                )?;
                let len = chunk.len();
                for (index, rules) in &smart {
                    playlists[*index].0.track_count += chunk
                        .iter()
                        .filter(|track| rules.matches(track, now))
                        .count();
                }
                if len < 256 {
                    break;
                }
                offset += len;
            }
            for (index, rules) in smart {
                playlists[index].0.rules = Some(rules);
            }
        }
        Ok(playlists
            .into_iter()
            .map(|(playlist, _)| playlist)
            .collect())
    }

    pub fn rename_playlist(&self, id: i64, name: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE playlists SET name = ?2 WHERE id = ?1",
            params![id, name],
        )?;
        Ok(())
    }

    /// Deletes a playlist. Its tracks stay in the library.
    pub fn delete_playlist(&self, id: i64) -> Result<()> {
        let transaction = self.conn.unchecked_transaction()?;
        transaction.execute(
            "UPDATE playlists SET parent_playlist_id =
            (SELECT parent_playlist_id FROM playlists WHERE id = ?1)
            WHERE parent_playlist_id = ?1",
            [id],
        )?;
        transaction.execute("DELETE FROM playlists WHERE id = ?1", [id])?;
        transaction.commit()?;
        Ok(())
    }

    /// Creates an independent playlist beneath another playlist.
    pub fn create_sublist(&self, parent: i64, name: &str) -> Result<Playlist> {
        if name.trim().is_empty() {
            return Err(Error::Library("a sublist needs a name".into()));
        }
        let inserted = self.conn.execute(
            "INSERT INTO playlists(name, created_at, folder_id, parent_playlist_id)
             SELECT ?2, unixepoch(), folder_id, id FROM playlists WHERE id = ?1",
            params![parent, name.trim()],
        )?;
        if inserted == 0 {
            return Err(Error::Library("parent playlist no longer exists".into()));
        }
        let id = self.conn.last_insert_rowid();
        let folder = self.conn.query_row(
            "SELECT folder_id FROM playlists WHERE id = ?1",
            [id],
            |row| row.get(0),
        )?;
        Ok(Playlist {
            id,
            name: name.trim().to_owned(),
            track_count: 0,
            folder,
            parent: Some(parent),
            rules: None,
        })
    }

    /// Appends tracks to a playlist, including repeated occurrences.
    /// Returns how many were added. A smart playlist chooses its own tracks.
    pub fn add_to_playlist(&mut self, playlist: i64, tracks: &[i64]) -> Result<usize> {
        if self.playlist_rules(playlist)?.is_some() {
            return Err(Error::Library(
                "a smart playlist chooses its own tracks from its rules".into(),
            ));
        }
        let transaction = self.conn.transaction()?;
        let mut position: i64 = transaction.query_row(
            "SELECT COALESCE(MAX(position), 0) FROM playlist_tracks WHERE playlist_id = ?1",
            [playlist],
            |row| row.get(0),
        )?;
        let mut added = 0;
        for track in tracks {
            position += 1;
            added += transaction.execute(
                "INSERT INTO playlist_tracks (playlist_id, track_id, position)
                 VALUES (?1, ?2, ?3)",
                params![playlist, track, position],
            )?;
        }
        transaction.commit()?;
        Ok(added)
    }

    pub fn remove_from_playlist(&self, playlist: i64, entry: i64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM playlist_tracks WHERE playlist_id = ?1 AND id = ?2",
            params![playlist, entry],
        )?;
        Ok(())
    }

    pub fn create_crate(&self, name: &str, parent: Option<i64>) -> Result<Crate> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::Library("a crate needs a name".into()));
        }
        self.conn.execute(
            "INSERT INTO crates(name, parent_id, created_at) VALUES (?1, ?2, unixepoch())",
            params![name, parent],
        )?;
        Ok(Crate {
            id: self.conn.last_insert_rowid(),
            name: name.into(),
            track_count: 0,
            parent,
        })
    }

    pub fn crates(&self) -> Result<Vec<Crate>> {
        let mut statement = self.conn.prepare(
            "SELECT c.id, c.name, COUNT(ct.track_id), c.parent_id FROM crates c
             LEFT JOIN crate_tracks ct ON ct.crate_id=c.id
             GROUP BY c.id ORDER BY c.created_at, c.id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(Crate {
                id: row.get(0)?,
                name: row.get(1)?,
                track_count: row.get::<_, i64>(2)? as usize,
                parent: row.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn rename_crate(&self, id: i64, name: &str) -> Result<()> {
        if name.trim().is_empty() {
            return Err(Error::Library("a crate needs a name".into()));
        }
        self.conn.execute(
            "UPDATE crates SET name=?2 WHERE id=?1",
            params![id, name.trim()],
        )?;
        Ok(())
    }

    pub fn delete_crate(&self, id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM crates WHERE id=?1", [id])?;
        Ok(())
    }

    pub fn move_crate(&self, id: i64, parent: Option<i64>) -> Result<()> {
        let mut at = parent;
        while let Some(candidate) = at {
            if candidate == id {
                return Err(Error::Library("a crate cannot contain itself".into()));
            }
            at = self.conn.query_row(
                "SELECT parent_id FROM crates WHERE id=?1",
                [candidate],
                |row| row.get(0),
            )?;
        }
        self.conn.execute(
            "UPDATE crates SET parent_id=?2 WHERE id=?1",
            params![id, parent],
        )?;
        Ok(())
    }

    pub fn add_to_crate(&mut self, crate_id: i64, tracks: &[i64]) -> Result<usize> {
        let transaction = self.conn.transaction()?;
        let mut added = 0;
        for track in tracks {
            added += transaction.execute(
                "INSERT OR IGNORE INTO crate_tracks(crate_id, track_id) VALUES (?1, ?2)",
                params![crate_id, track],
            )?;
        }
        transaction.commit()?;
        Ok(added)
    }

    pub fn remove_from_crate(&self, crate_id: i64, track: i64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM crate_tracks WHERE crate_id=?1 AND track_id=?2",
            params![crate_id, track],
        )?;
        Ok(())
    }

    /// Registers a folder as a source, or returns the existing one. The
    /// folder is not read until [`Library::scan`] is called.
    pub fn add_folder(&self, folder: &Path) -> Result<Source> {
        let folder = canonical(folder)?;
        folder_state::FolderState::open(&folder)?;
        let location = folder.to_string_lossy().into_owned();
        let name = folder
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| location.clone());
        self.conn.execute(
            "INSERT OR IGNORE INTO sources (kind, location, name) VALUES ('folder', ?1, ?2)",
            params![location, name],
        )?;
        let source = self.conn.query_row(
            "SELECT id, name, location, kind FROM sources WHERE kind = 'folder' AND location = ?1",
            [&location],
            source_from_row,
        )?;
        self.sync_folder_state(source.id)?;
        Ok(source)
    }

    pub fn source(&self, id: i64) -> Result<Option<Source>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, name, location, kind FROM sources WHERE id = ?1",
                [id],
                source_from_row,
            )
            .optional()?)
    }

    pub fn sources(&self) -> Result<Vec<Source>> {
        let mut statement = self
            .conn
            .prepare("SELECT id, name, location, kind FROM sources ORDER BY name COLLATE NOCASE")?;
        let sources = statement.query_map([], source_from_row)?;
        Ok(sources.collect::<rusqlite::Result<_>>()?)
    }

    /// Reconnect folder sources when a portable library and its music are
    /// moved together to a different drive. IDs and relative track locators
    /// remain unchanged, so playlists and crates retain their memberships.
    pub fn reconnect_portable_folders(&self, library_folder: &Path) -> Result<usize> {
        let Some(parent) = library_folder.parent() else {
            return Ok(0);
        };
        let mut changed = 0;
        for source in self.sources()? {
            if source.kind != SourceKind::Folder || Path::new(&source.location).is_dir() {
                continue;
            }
            let Some(name) = Path::new(&source.location).file_name() else {
                continue;
            };
            let candidate = parent.join(name);
            // Only a folder carrying its own faderCraft metadata is safe to
            // reconnect automatically; a same-named unrelated folder is not.
            if !candidate
                .join(folder_state::DIRECTORY)
                .join(folder_state::DATABASE)
                .is_file()
            {
                continue;
            }
            let candidate = canonical(&candidate)?;
            let location = candidate.to_string_lossy();
            if self.conn.execute(
                "UPDATE OR IGNORE sources SET location=?2 WHERE id=?1",
                params![source.id, location.as_ref()],
            )? == 1
            {
                changed += 1;
            }
        }
        Ok(changed)
    }

    /// Subfolders containing scanned tracks, including their parent folders.
    pub fn source_subfolders(&self) -> Result<Vec<(i64, PathBuf)>> {
        let mut statement = self.conn.prepare(
            "SELECT t.source_id, t.locator FROM tracks t JOIN sources s ON s.id=t.source_id WHERE s.kind='folder' AND t.missing=0",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut folders = std::collections::HashSet::new();
        for row in rows {
            let (source, locator) = row?;
            let mut parent = Path::new(&locator).parent();
            while let Some(path) = parent.filter(|path| !path.as_os_str().is_empty()) {
                folders.insert((source, path.to_path_buf()));
                parent = path.parent();
            }
        }
        let mut folders: Vec<_> = folders.into_iter().collect();
        folders.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        Ok(folders)
    }

    /// Removes a source and its tracks from the library. Files are untouched.
    pub fn remove_source(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM sources WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Lists tracks, ordered by artist and then title, or in playlist order
    /// when the query names a playlist.
    pub fn tracks(&self, query: &TrackQuery) -> Result<Vec<Track>> {
        self.tracks_inner(query, None, None, None)
    }

    /// Browse only tracks credited to one artist, using the database index/filter.
    pub fn tracks_for_artist(&self, artist: &str, query: &TrackQuery) -> Result<Vec<Track>> {
        self.tracks_inner(query, Some(artist), None, None)
    }

    /// Tracks on one release by an artist. Empty album tags form an unknown release.
    pub fn tracks_for_artist_release(
        &self,
        artist: &str,
        album: &str,
        query: &TrackQuery,
    ) -> Result<Vec<Track>> {
        self.tracks_inner(query, Some(artist), Some(album), None)
    }

    pub fn tracks_window(
        &self,
        query: &TrackQuery,
        artist: Option<&str>,
        album: Option<&str>,
        window: &TrackWindow,
    ) -> Result<Vec<Track>> {
        self.tracks_inner(query, artist, album, Some(window))
    }

    fn tracks_inner(
        &self,
        query: &TrackQuery,
        artist: Option<&str>,
        album: Option<&str>,
        window: Option<&TrackWindow>,
    ) -> Result<Vec<Track>> {
        // A smart playlist is the library, filtered by its rules.
        if let Some(playlist) = query.playlist
            && let Some(rules) = self.playlist_rules(playlist)?
        {
            let all = TrackQuery {
                playlist: None,
                ..query.clone()
            };
            let now = organise::now();
            if let Some(window) = window {
                let mut matches = Vec::with_capacity(window.limit);
                let mut skipped = 0usize;
                let mut offset = 0usize;
                loop {
                    let chunk = self.tracks_inner(
                        &all,
                        artist,
                        album,
                        Some(&TrackWindow {
                            offset,
                            limit: 256,
                            ..window.clone()
                        }),
                    )?;
                    let len = chunk.len();
                    for track in chunk.into_iter().filter(|track| rules.matches(track, now)) {
                        if skipped < window.offset {
                            skipped += 1;
                        } else {
                            matches.push(track);
                            if matches.len() == window.limit {
                                return Ok(matches);
                            }
                        }
                    }
                    if len < 256 {
                        return Ok(matches);
                    }
                    offset += len;
                }
            }
            let mut tracks = self.tracks_inner(&all, artist, album, None)?;
            tracks.retain(|track| rules.matches(track, now));
            return Ok(tracks);
        }
        if let Some(window) = window
            && !query.keys.is_empty()
        {
            let mut all = query.clone();
            all.keys.clear();
            let mut matches = Vec::with_capacity(window.limit);
            let mut skipped = 0usize;
            let mut offset = 0usize;
            loop {
                let chunk = self.tracks_inner(
                    &all,
                    artist,
                    album,
                    Some(&TrackWindow {
                        offset,
                        limit: 256,
                        ..window.clone()
                    }),
                )?;
                let len = chunk.len();
                for track in chunk
                    .into_iter()
                    .filter(|track| track.camelot.is_some_and(|key| query.keys.contains(&key)))
                {
                    if skipped < window.offset {
                        skipped += 1;
                    } else {
                        matches.push(track);
                        if matches.len() == window.limit {
                            return Ok(matches);
                        }
                    }
                }
                if len < 256 {
                    return Ok(matches);
                }
                offset += len;
            }
        }
        let mut sql = format!(
            "SELECT t.id, t.source_id, s.location, t.locator, t.title, t.artist, t.album,
                    t.genre, t.duration, {bpm}, {key}, t.energy, s.name, s.kind,
                    t.year, t.missing, t.added_at,
                    CASE WHEN t.key_manual=0 AND t.key_confidence >= {MIN_KEY_CONFIDENCE}
                         AND NOT (t.key IS NOT NULL AND {keep_key}) THEN t.key_modal END,
                    pt.id
             FROM tracks t JOIN sources s ON s.id = t.source_id
             LEFT JOIN playlist_tracks pt ON pt.track_id = t.id AND pt.playlist_id = ?2
             LEFT JOIN crate_tracks ct ON ct.track_id = t.id AND ct.crate_id = ?4
             WHERE (?1 IS NULL OR t.source_id = ?1) AND (?2 IS NULL OR pt.track_id IS NOT NULL)
               AND (?4 IS NULL OR ct.track_id IS NOT NULL)
               AND (?3 IS NULL OR t.id = ?3)",
            bpm = shown_bpm_sql(),
            key = shown_key_sql(),
            keep_key = option_sql("keep_tagged_key", KeepTagged::default().key),
        );
        let mut values: Vec<rusqlite::types::Value> = vec![
            query.source.into(),
            query.playlist.into(),
            query.id.into(),
            query.crate_id.into(),
        ];
        if let Some(artist) = artist {
            values.push(artist.to_string().into());
            sql.push_str(" AND TRIM(t.artist) = TRIM(?5) COLLATE NOCASE");
        }
        if let Some(album) = album {
            values.push(album.to_string().into());
            let n = values.len();
            sql.push_str(&format!(" AND TRIM(t.album) = TRIM(?{n}) COLLATE NOCASE"));
        }
        if let Some(prefix) = window.and_then(|window| window.locator_prefix.as_deref()) {
            values.push(prefix.to_string().into());
            let n = values.len();
            sql.push_str(&format!(" AND SUBSTR(t.locator, 1, LENGTH(?{n})) = ?{n}"));
        }
        for word in query.search.split_whitespace() {
            let escaped = word
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            values.push(format!("%{escaped}%").into());
            let n = values.len();
            sql.push_str(&format!(
                " AND (t.title LIKE ?{n} ESCAPE '\\' OR t.artist LIKE ?{n} ESCAPE '\\'
                   OR t.album LIKE ?{n} ESCAPE '\\' OR t.genre LIKE ?{n} ESCAPE '\\'
                   OR CAST(t.year AS TEXT) LIKE ?{n} ESCAPE '\\'
                   OR EXISTS(SELECT 1 FROM track_metadata m WHERE m.track_id=t.id
                       AND m.search_text LIKE ?{n} ESCAPE '\\'))"
            ));
        }
        if let Some(group) = &query.group {
            let (condition, value) = group.sql(values.len() + 1);
            sql.push_str(&condition);
            values.extend(value);
        }
        let ordered =
            window
                .map(|window| window.sort_column)
                .unwrap_or(if query.playlist.is_some() {
                    "playlist"
                } else {
                    "artist"
                });
        let order = match ordered {
            "playlist" => "pt.position".to_string(),
            "title" => "t.title COLLATE NOCASE".to_string(),
            "album" => "t.album COLLATE NOCASE".to_string(),
            "genre" => "t.genre COLLATE NOCASE".to_string(),
            "bpm" => shown_bpm_sql(),
            "key" => shown_key_sql(),
            "energy" => "t.energy".to_string(),
            "year" => "t.year".to_string(),
            "time" => "t.duration".to_string(),
            "source" => "s.name COLLATE NOCASE".to_string(),
            _ => "t.artist COLLATE NOCASE".to_string(),
        };
        sql.push_str(&format!(
            " ORDER BY {order} {} , t.title COLLATE NOCASE, t.id",
            if window.is_some_and(|w| w.descending) {
                "DESC"
            } else {
                "ASC"
            }
        ));
        if let Some(window) = window {
            values.push((window.limit as i64).into());
            let limit = values.len();
            values.push((window.offset as i64).into());
            let offset = values.len();
            sql.push_str(&format!(" LIMIT ?{limit} OFFSET ?{offset}"));
        }

        let mut statement = self.conn.prepare(&sql)?;
        let tracks = statement.query_map(rusqlite::params_from_iter(values), |row| {
            let root: String = row.get(2)?;
            let locator: String = row.get(3)?;
            Ok(Track {
                modal_key: row
                    .get::<_, Option<String>>(17)?
                    .and_then(|json| serde_json::from_str(&json).ok()),
                id: row.get(0)?,
                playlist_entry: row.get(18)?,
                source_id: row.get(1)?,
                path: Path::new(&root).join(locator),
                title: row.get(4)?,
                artist: row.get(5)?,
                album: row.get(6)?,
                genre: row.get(7)?,
                duration_seconds: row.get(8)?,
                bpm: row.get(9)?,
                key: row.get(10)?,
                camelot: None,
                energy: row.get(11)?,
                source_name: row.get(12)?,
                source_kind: source_kind(&row.get::<_, String>(13)?),
                year: row.get(14)?,
                missing: row.get(15)?,
                added_at: row.get(16)?,
            })
        })?;
        let mut tracks: Vec<Track> = tracks.collect::<rusqlite::Result<_>>()?;
        // Keys are spelled too many ways for the database to compare them.
        for track in &mut tracks {
            track.camelot = track.key.as_deref().and_then(Camelot::parse);
        }
        if !query.keys.is_empty() {
            tracks.retain(|track| track.camelot.is_some_and(|key| query.keys.contains(&key)));
        }
        Ok(tracks)
    }

    /// Distinct track artists for a browser, with counts, without loading every track.
    pub fn artists(&self) -> Result<Vec<(String, usize)>> {
        let mut statement = self.conn.prepare(
            "SELECT TRIM(artist), COUNT(*) FROM tracks
             WHERE TRIM(artist) <> ''
             GROUP BY TRIM(artist) COLLATE NOCASE
             ORDER BY TRIM(artist) COLLATE NOCASE",
        )?;
        let artists = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as usize))
        })?;
        Ok(artists.collect::<rusqlite::Result<_>>()?)
    }

    /// Releases credited to an artist, including tracks without an album tag.
    pub fn artist_releases(&self, artist: &str) -> Result<Vec<(String, usize)>> {
        let mut statement = self.conn.prepare(
            "SELECT TRIM(album), COUNT(*) FROM tracks
             WHERE TRIM(artist) = TRIM(?1) COLLATE NOCASE
             GROUP BY TRIM(album) COLLATE NOCASE
             ORDER BY TRIM(album) COLLATE NOCASE",
        )?;
        let releases = statement.query_map([artist], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as usize))
        })?;
        Ok(releases.collect::<rusqlite::Result<_>>()?)
    }

    /// How many tracks the library has in each key.
    pub fn key_counts(&self) -> Result<HashMap<Camelot, usize>> {
        let mut statement = self
            .conn
            .prepare(&format!("SELECT {} FROM tracks t", shown_key_sql()))?;
        let keys = statement.query_map([], |row| row.get::<_, Option<String>>(0))?;
        let mut counts = HashMap::new();
        for key in keys {
            if let Some(key) = key?.as_deref().and_then(Camelot::parse) {
                *counts.entry(key).or_insert(0) += 1;
            }
        }
        Ok(counts)
    }
}

/// A path in its full, real form, as a path people and other software
/// recognise. On Windows the system's own answer starts with `\\?\`, which
/// most programs do not accept, so that prefix is dropped from drive paths.
pub(crate) fn canonical(path: &Path) -> io::Result<PathBuf> {
    let path = path.canonicalize()?;
    let text = path.to_string_lossy();
    let plain = text
        .strip_prefix(r"\\?\")
        .filter(|rest| rest.as_bytes().get(1) == Some(&b':'));
    Ok(match plain {
        Some(plain) => PathBuf::from(plain),
        None => path,
    })
}

pub(crate) fn source_kind(kind: &str) -> SourceKind {
    match kind {
        "files" => SourceKind::Files,
        _ => SourceKind::Folder,
    }
}

fn source_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Source> {
    Ok(Source {
        id: row.get(0)?,
        name: row.get(1)?,
        location: row.get(2)?,
        kind: source_kind(&row.get::<_, String>(3)?),
    })
}
