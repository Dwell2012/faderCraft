//! Shared audio staging for future Device Library and OneLibrary writers.
//!
//! This module deliberately does not create a `PIONEER` directory: copied audio
//! alone is not a player-compatible export.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::{
    Error, Library, MemoryMark, PlayerMetadata, Result, TrackQuery, folder_state::TrackJsonField,
};

#[derive(Clone, Debug, Serialize)]
pub struct UsbBeatGrid {
    pub bpm: f64,
    pub first_beat_seconds: f64,
    pub downbeat: u8,
}

#[derive(Clone, Debug, Serialize)]
pub struct UsbSectionCue {
    pub seconds: f64,
    pub energy: u8,
}

#[derive(Clone, Debug, Serialize)]
pub struct UsbTrack {
    pub library_id: i64,
    pub relative_audio_path: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub genre: String,
    pub year: Option<i32>,
    pub duration_seconds: f64,
    pub bpm: Option<f64>,
    pub key: Option<String>,
    pub energy: Option<u8>,
    pub added_at: i64,
    pub play_count: i64,
    pub notes: Option<String>,
    pub cached_artwork_file: Option<String>,
    pub player_metadata: PlayerMetadata,
    pub beat_grid: Option<UsbBeatGrid>,
    /// Up to 16 faderCraft pad slots; hardware writers choose supported slots.
    pub hot_cues: Option<serde_json::Value>,
    pub cue_appearance: Option<serde_json::Value>,
    pub saved_loops: Option<serde_json::Value>,
    pub memory_marks: Vec<MemoryMark>,
    /// faderCraft section suggestions; these are not rekordbox memory cues.
    pub section_cues: Vec<UsbSectionCue>,
}

#[derive(Clone, Debug, Serialize)]
pub struct UsbAudioManifest {
    pub version: u8,
    pub playlist_name: String,
    /// Entries retain playlist order and may repeat the same library track.
    pub entries: Vec<UsbTrack>,
}

fn safe_component(value: &str) -> String {
    let clean: String = value
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let clean = clean.trim().trim_end_matches(['.', ' ']);
    let clean = if clean.is_empty() { "Unknown" } else { clean };
    let stem = clean
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    ) {
        format!("_{clean}")
    } else {
        clean.to_owned()
    }
}

fn audio_path(artist: &str, album: &str, source: &Path, id: i64) -> Result<PathBuf> {
    let name = source
        .file_name()
        .ok_or_else(|| Error::Import("Audio path has no filename".into()))?;
    let name = safe_component(&name.to_string_lossy());
    Ok(PathBuf::from("Contents")
        .join(safe_component(artist))
        .join(safe_component(album))
        .join(format!("{id}-{name}")))
}

impl Library {
    /// Stage the audio referenced by a playlist on a USB target. This does not
    /// write a player database, so callers must not present it as a finished
    /// Pioneer/AlphaTheta export. Existing differing files are never replaced.
    pub fn stage_usb_audio(&self, playlist: i64, destination: &Path) -> Result<UsbAudioManifest> {
        let name: String = self.conn.query_row(
            "SELECT name FROM playlists WHERE id = ?1",
            [playlist],
            |row| row.get(0),
        )?;
        let tracks = self.tracks(&TrackQuery {
            playlist: Some(playlist),
            ..Default::default()
        })?;
        let destination = destination.canonicalize()?;
        let mut entries = Vec::with_capacity(tracks.len());
        let mut unique = HashMap::<i64, (PathBuf, PathBuf)>::new();
        let mut seen_paths = HashSet::new();
        for track in tracks {
            if track.missing || !track.path.is_file() {
                return Err(Error::Import(format!(
                    "Missing audio: {}",
                    track.path.display()
                )));
            }
            let source = track.path.canonicalize()?;
            if destination.starts_with(&source) || source.starts_with(&destination) {
                return Err(Error::Import(format!(
                    "Export target overlaps source audio: {}",
                    source.display()
                )));
            }
            let relative = audio_path(&track.artist, &track.album, &source, track.id)?;
            let folded = relative.to_string_lossy().to_lowercase();
            if !seen_paths.insert(folded) && !unique.contains_key(&track.id) {
                return Err(Error::Import("Two tracks map to the same USB path".into()));
            }
            unique.entry(track.id).or_insert((source, relative.clone()));
            let beat_grid = self.beat_grid(track.id)?.map(|grid| UsbBeatGrid {
                bpm: grid.bpm,
                first_beat_seconds: grid.first_beat_seconds,
                downbeat: grid.downbeat,
            });
            let json = |field| -> Result<Option<serde_json::Value>> {
                self.folder_track_json(track.id, field)?
                    .map(|text| {
                        serde_json::from_str(&text).map_err(|error| {
                            Error::Import(format!(
                                "Invalid portable cue data for {}: {error}",
                                track.path.display()
                            ))
                        })
                    })
                    .transpose()
            };
            let hot_cues = json(TrackJsonField::HotCues)?;
            let cue_appearance = json(TrackJsonField::CueAppearance)?;
            let saved_loops = json(TrackJsonField::SavedLoops)?;
            let memory_marks = self.memory_marks(track.id)?;
            let section_cues = self
                .cues(track.id)?
                .into_iter()
                .map(|cue| UsbSectionCue {
                    seconds: cue.seconds,
                    energy: cue.energy,
                })
                .collect();
            entries.push(UsbTrack {
                library_id: track.id,
                relative_audio_path: relative.to_string_lossy().replace('\\', "/"),
                title: track.title,
                artist: track.artist,
                album: track.album,
                genre: track.genre,
                year: track.year,
                duration_seconds: track.duration_seconds,
                bpm: track.bpm,
                key: track.key,
                energy: track.energy,
                added_at: track.added_at,
                play_count: self
                    .folder_play_stats(track.id)?
                    .map(|stats| stats.0)
                    .unwrap_or(0),
                notes: self.folder_note(track.id)?.filter(|note| !note.is_empty()),
                cached_artwork_file: self
                    .saved_lookup(track.id)?
                    .and_then(|saved| saved.details.artwork_file)
                    .filter(|relative| {
                        crate::artwork::cached_path(Path::new("."), relative).is_some()
                    }),
                player_metadata: self.player_metadata(track.id)?,
                beat_grid,
                hot_cues,
                cue_appearance,
                saved_loops,
                memory_marks,
                section_cues,
            });
        }
        // Validate the whole playlist before writing anything to the target.
        for (source, relative) in unique.values() {
            let target = destination.join(relative);
            if target.exists() && !identical(source, &target)? {
                return Err(Error::Import(format!(
                    "Different file already exists on USB: {}",
                    target.display()
                )));
            }
        }
        for (source, relative) in unique.values() {
            let target = destination.join(relative);
            if target.exists() {
                continue;
            }
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            let temporary = target.with_extension(format!(
                "{}.fadercraft-part",
                target.extension().unwrap_or_default().to_string_lossy()
            ));
            if temporary.exists() {
                fs::remove_file(&temporary)?;
            }
            fs::copy(source, &temporary)?;
            if !identical(source, &temporary)? {
                fs::remove_file(&temporary)?;
                return Err(Error::Import(format!(
                    "Copy verification failed: {}",
                    source.display()
                )));
            }
            fs::rename(temporary, target)?;
        }
        let manifest = UsbAudioManifest {
            version: 1,
            playlist_name: name,
            entries,
        };
        let plan_dir = destination.join("faderCraft-export");
        fs::create_dir_all(&plan_dir)?;
        let plan = plan_dir.join(format!("playlist-{playlist}.json"));
        let temporary = plan_dir.join(format!("playlist-{playlist}.json.tmp"));
        let bytes = serde_json::to_vec_pretty(&manifest)
            .map_err(|error| Error::Import(format!("Cannot encode USB export plan: {error}")))?;
        fs::write(&temporary, bytes)?;
        if plan.exists() {
            fs::remove_file(&plan)?;
        }
        fs::rename(temporary, plan)?;
        Ok(manifest)
    }
}

fn identical(a: &Path, b: &Path) -> io::Result<bool> {
    if fs::metadata(a)?.len() != fs::metadata(b)?.len() {
        return Ok(false);
    }
    use std::io::Read;
    let mut left = fs::File::open(a)?;
    let mut right = fs::File::open(b)?;
    let mut x = [0u8; 65536];
    let mut y = [0u8; 65536];
    loop {
        let n = left.read(&mut x)?;
        if right.read_exact(&mut y[..n]).is_err() || x[..n] != y[..n] {
            return Ok(false);
        }
        if n == 0 {
            return Ok(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CuePoint, TempoResult};

    #[test]
    fn usb_paths_are_safe_and_stable() {
        let path = audio_path(
            "AC/DC",
            "Greatest: Hits",
            Path::new("C:/music/song.mp3"),
            42,
        )
        .unwrap();
        assert_eq!(
            path,
            PathBuf::from("Contents/AC_DC/Greatest_ Hits/42-song.mp3")
        );
        assert_eq!(safe_component("CON"), "_CON");
        assert_eq!(safe_component("..."), "Unknown");
    }

    #[test]
    fn stages_one_audio_copy_and_preserves_repeated_playlist_entries_and_cues() {
        let root = std::env::temp_dir().join(format!(
            "fadercraft-usb-stage-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let music = root.join("music");
        let device = root.join("device");
        fs::create_dir_all(&music).unwrap();
        fs::create_dir_all(&device).unwrap();
        let song = music.join("Song.wav");
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + 16000u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&8000u32.to_le_bytes());
        wav.extend_from_slice(&16000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&16000u32.to_le_bytes());
        wav.resize(wav.len() + 16000, 0);
        fs::write(&song, wav).unwrap();
        let mut library = Library::open_in_memory().unwrap();
        let source = library.add_folder(&music).unwrap();
        library.scan(source.id, |_| {}).unwrap();
        let track = library.tracks(&TrackQuery::default()).unwrap().remove(0);
        library
            .store_tempo(
                track.id,
                12,
                Some(TempoResult {
                    bpm: 125.0,
                    first_beat_seconds: 0.2,
                    downbeat: 0,
                    confidence: 1.0,
                }),
            )
            .unwrap();
        library
            .set_cues(
                track.id,
                &[CuePoint {
                    seconds: 0.5,
                    energy: 8,
                }],
            )
            .unwrap();
        library
            .set_memory_marks(
                track.id,
                &[MemoryMark {
                    start_seconds: 0.25,
                    end_seconds: Some(0.75),
                    name: "Build".into(),
                    colour: Some(0x0000ff),
                    active: true,
                }],
            )
            .unwrap();
        library
            .set_player_metadata(
                track.id,
                &PlayerMetadata {
                    rating: Some(4),
                    colour: Some(0x0000ff),
                    tags: vec!["Peak time".into()],
                },
            )
            .unwrap();
        let token = library.track_token(track.id).unwrap().unwrap();
        library
            .save_folder_json(
                &format!("library-track:{token}"),
                TrackJsonField::HotCues,
                r#"[{"seconds":0.25,"loop_end":null}]"#,
            )
            .unwrap();
        let playlist = library.create_playlist("Test set").unwrap();
        library
            .add_to_playlist(playlist.id, &[track.id, track.id])
            .unwrap();
        let manifest = library.stage_usb_audio(playlist.id, &device).unwrap();
        assert_eq!(manifest.entries.len(), 2);
        assert_eq!(
            manifest.entries[0].relative_audio_path,
            manifest.entries[1].relative_audio_path
        );
        assert_eq!(manifest.entries[0].beat_grid.as_ref().unwrap().bpm, 125.0);
        assert_eq!(manifest.entries[0].section_cues[0].seconds, 0.5);
        assert_eq!(manifest.entries[0].memory_marks[0].name, "Build");
        assert!(manifest.entries[0].memory_marks[0].active);
        assert_eq!(manifest.entries[0].player_metadata.rating, Some(4));
        assert_eq!(
            manifest.entries[0].hot_cues.as_ref().unwrap()[0]["seconds"],
            0.25
        );
        assert!(
            device
                .join(&manifest.entries[0].relative_audio_path)
                .is_file()
        );
        assert!(
            device
                .join(format!("faderCraft-export/playlist-{}.json", playlist.id))
                .is_file()
        );
        fs::remove_dir_all(root).unwrap();
    }
}
