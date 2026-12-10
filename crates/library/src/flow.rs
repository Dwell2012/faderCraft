//! Flows: sets planned on a timeline.
//!
//! A flow is a number of lanes running side by side, like decks. Each clip
//! is a section of one track placed on a lane at a time. Where clips on
//! different lanes overlap, one track is being mixed into the other.

use rusqlite::{OptionalExtension, params};

use crate::{Camelot, CuePoint, Error, Library, Result, TempoResult, Track, TrackQuery};

/// As many lanes as there are decks to play them on.
pub const FLOW_LANES: usize = 4;
/// The shortest a clip can be trimmed to, in seconds.
pub const MIN_CLIP_SECONDS: f64 = 1.0;
pub const MIN_SLICE_SECONDS: f64 = 0.05;
/// How far a clip may be slowed down or sped up.
pub const MIN_CLIP_SPEED: f64 = 0.5;
pub const MAX_CLIP_SPEED: f64 = 2.0;
/// How far a clip's key may be shifted either way, in semitones.
pub const MAX_KEY_SHIFT: i32 = 12;

/// Place a clip's source beat on the nearest nonnegative Flow beat position.
/// `beat_offset` is the source first beat measured in played seconds from the clip start.
pub fn snap_flow_start(start: f64, beat_offset: f64, period: f64) -> f64 {
    let beat = ((start + beat_offset) / period)
        .round()
        .max((beat_offset / period).ceil());
    (beat * period - beat_offset).max(0.0)
}

#[cfg(test)]
mod grid_tests {
    use super::{FlowTempoMap, FlowTempoPoint, snap_flow_start};

    #[test]
    fn first_clip_can_snap_forward_without_moving_the_flow_grid() {
        assert!((snap_flow_start(0.0, 0.1, 0.5) - 0.4).abs() < 1e-9);
        assert!((snap_flow_start(1.0, 0.1, 0.5) - 0.9).abs() < 1e-9);
    }

    #[test]
    fn tempo_curve_changes_elapsed_time_but_keeps_beat_positions() {
        let map = FlowTempoMap::new(
            120.,
            vec![
                FlowTempoPoint {
                    id: 1,
                    beat: 0.,
                    bpm: 120.,
                    handle: None,
                },
                FlowTempoPoint {
                    id: 2,
                    beat: 8.,
                    bpm: 180.,
                    handle: None,
                },
            ],
        );
        assert!((map.bpm_at_beat(4.) - 150.).abs() < 0.001);
        assert!(map.seconds_at_beat(8.) < 4.);
        assert!((map.beat_at_seconds(map.seconds_at_beat(8.)) - 8.).abs() < 0.001);
        let curved = FlowTempoMap::new(
            120.,
            vec![
                FlowTempoPoint {
                    id: 1,
                    beat: 0.,
                    bpm: 120.,
                    handle: Some((4., 180.)),
                },
                FlowTempoPoint {
                    id: 2,
                    beat: 8.,
                    bpm: 120.,
                    handle: None,
                },
            ],
        );
        assert!(curved.bpm_at_beat(4.) > 120.);
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Flow {
    pub id: i64,
    pub name: String,
    pub clip_count: usize,
    pub tempo_bpm: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FlowTempoPoint {
    pub id: i64,
    pub beat: f64,
    pub bpm: f64,
    /// Quadratic Bezier handle for the segment to the next point.
    pub handle: Option<(f64, f64)>,
}

#[derive(Clone, Debug)]
pub struct FlowTempoMap {
    pub base_bpm: f64,
    pub points: Vec<FlowTempoPoint>,
}

impl FlowTempoMap {
    pub fn new(base_bpm: f64, mut points: Vec<FlowTempoPoint>) -> Self {
        points.sort_by(|a, b| a.beat.total_cmp(&b.beat));
        Self { base_bpm, points }
    }

    pub fn bpm_at_beat(&self, beat: f64) -> f64 {
        let Some(first) = self.points.first() else {
            return self.base_bpm;
        };
        if beat <= first.beat {
            return first.bpm;
        }
        for pair in self.points.windows(2) {
            let [a, b] = pair else { unreachable!() };
            if beat > b.beat {
                continue;
            }
            let (hx, hy) = a
                .handle
                .unwrap_or(((a.beat + b.beat) / 2., (a.bpm + b.bpm) / 2.));
            let mut low = 0f64;
            let mut high = 1f64;
            for _ in 0..24 {
                let u = (low + high) / 2.;
                let x = (1. - u).powi(2) * a.beat + 2. * (1. - u) * u * hx + u * u * b.beat;
                if x < beat {
                    low = u;
                } else {
                    high = u;
                }
            }
            let u = (low + high) / 2.;
            return ((1. - u).powi(2) * a.bpm + 2. * (1. - u) * u * hy + u * u * b.bpm)
                .clamp(40., 300.);
        }
        self.points.last().map_or(self.base_bpm, |point| point.bpm)
    }

    pub fn seconds_at_beat(&self, beat: f64) -> f64 {
        if beat <= 0. {
            return beat * 60. / self.bpm_at_beat(0.);
        }
        let Some(last) = self.points.last() else {
            return beat * 60. / self.base_bpm;
        };
        let ramp_end = beat.min(last.beat);
        let mut elapsed = 0.;
        let mut at = 0.;
        while at < ramp_end {
            let next = (at + 0.125).min(ramp_end);
            elapsed +=
                (next - at) * 30. * (1. / self.bpm_at_beat(at) + 1. / self.bpm_at_beat(next));
            at = next;
        }
        elapsed + (beat - ramp_end) * 60. / last.bpm
    }

    pub fn beat_at_seconds(&self, seconds: f64) -> f64 {
        if seconds <= 0. {
            return seconds * self.bpm_at_beat(0.) / 60.;
        }
        let mut low = 0.;
        let mut high = seconds * 5. + 1.;
        for _ in 0..32 {
            let mid = (low + high) / 2.;
            if self.seconds_at_beat(mid) < seconds {
                low = mid;
            } else {
                high = mid;
            }
        }
        (low + high) / 2.
    }

    pub fn bpm_at_coordinate(&self, coordinate_seconds: f64) -> f64 {
        self.bpm_at_beat(coordinate_seconds * self.base_bpm / 60.)
    }
}

/// An fcScript command anchored to the source track's musical beat grid.
/// Beat zero is the track's first detected beat; trimming does not renumber it. A zero-length
/// event fires once; a nonzero duration interpolates `$value` from `from_value`
/// to `to_value` over the requested number of beats.
#[derive(Clone, Debug, PartialEq)]
pub struct FlowScript {
    pub id: i64,
    pub flow_id: i64,
    pub clip_id: i64,
    pub beat_offset: f64,
    pub duration_beats: f64,
    pub program: String,
    pub from_value: f32,
    pub to_value: f32,
}

/// A section of a track on the timeline.
#[derive(Clone, Debug, PartialEq)]
pub struct FlowClip {
    pub id: i64,
    /// 0 to `FLOW_LANES - 1`.
    pub lane: usize,
    /// When the clip starts, in seconds from the start of the flow.
    pub start: f64,
    /// Where in the track the clip begins, in seconds.
    pub offset: f64,
    /// How much of the track the clip uses, in seconds of the track.
    pub length: f64,
    /// How fast the clip plays: 1.0 is the track's own tempo, 1.05 is 5%
    /// faster. A faster clip takes up less of the timeline.
    pub speed: f64,
    pub tempo_override: bool,
    /// How many semitones the clip is shifted up (or, if negative, down).
    pub key_shift: i32,
    pub track: Track,
    /// The track's measured beat grid, for snapping to bars.
    pub grid: Option<TempoResult>,
    /// The track's cue points, in track time.
    pub cues: Vec<CuePoint>,
}

impl FlowClip {
    /// How long the clip lasts on the timeline, in seconds.
    pub fn duration(&self) -> f64 {
        self.length / self.speed
    }

    pub fn end(&self) -> f64 {
        self.start + self.duration()
    }

    /// The clip's tempo as played: the track's tempo times the clip's speed.
    pub fn bpm(&self) -> Option<f64> {
        self.grid
            .map(|grid| grid.bpm * self.speed)
            .or_else(|| self.track.bpm.map(|bpm| bpm * self.speed))
    }

    /// The clip's key as played: the track's key, shifted.
    pub fn camelot(&self) -> Option<Camelot> {
        self.track.camelot.map(|key| key.shifted(self.key_shift))
    }

    pub fn placement(&self) -> ClipPlacement {
        ClipPlacement {
            lane: self.lane,
            start: self.start,
            offset: self.offset,
            length: self.length,
            speed: self.speed,
        }
    }
}

/// Where a clip sits; everything about a clip that can be edited.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClipPlacement {
    pub lane: usize,
    pub start: f64,
    pub offset: f64,
    pub length: f64,
    pub speed: f64,
}

impl ClipPlacement {
    /// Brings a placement within what the track and timeline allow.
    fn fitted(self, track_seconds: f64) -> Self {
        self.fitted_with_min(track_seconds, MIN_CLIP_SECONDS)
    }

    fn fitted_with_min(self, track_seconds: f64, minimum: f64) -> Self {
        let offset = self.offset.clamp(0.0, (track_seconds - minimum).max(0.0));
        Self {
            lane: self.lane.min(FLOW_LANES - 1),
            start: self.start.max(0.0),
            speed: if self.speed.is_finite() {
                self.speed.clamp(MIN_CLIP_SPEED, MAX_CLIP_SPEED)
            } else {
                1.0
            },
            offset,
            length: self.length.clamp(
                minimum.min(track_seconds),
                (track_seconds - offset).max(0.0),
            ),
        }
    }
}

impl Library {
    pub fn flow_scripts(&self, flow: i64) -> Result<Vec<FlowScript>> {
        let mut statement = self.conn.prepare(
            "SELECT id, flow_id, clip_id, beat_offset, duration_beats, program, from_value, to_value
             FROM flow_scripts WHERE flow_id=?1 ORDER BY beat_offset, id",
        )?;
        let rows = statement.query_map([flow], |row| {
            Ok(FlowScript {
                id: row.get(0)?,
                flow_id: row.get(1)?,
                clip_id: row.get(2)?,
                beat_offset: row.get(3)?,
                duration_beats: row.get(4)?,
                program: row.get(5)?,
                from_value: row.get(6)?,
                to_value: row.get(7)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn add_flow_script(
        &self,
        clip_id: i64,
        beat_offset: f64,
        duration_beats: f64,
        program: &str,
        from_value: f32,
        to_value: f32,
    ) -> Result<i64> {
        let tempo_ramp = program.trim().starts_with("ramp_tempo(");
        let valid_values = if tempo_ramp {
            (from_value == -1. || (40. ..=300.).contains(&from_value))
                && (40. ..=300.).contains(&to_value)
        } else {
            (-1. ..=1.).contains(&from_value) && (-1. ..=1.).contains(&to_value)
        };
        if !beat_offset.is_finite()
            || beat_offset < 0.
            || !duration_beats.is_finite()
            || duration_beats < 0.
            || !from_value.is_finite()
            || !to_value.is_finite()
            || !valid_values
            || program.trim().is_empty()
        {
            return Err(Error::Library("invalid Flow script timing or value".into()));
        }
        let inserted = self.conn.execute(
            "INSERT INTO flow_scripts(flow_id, clip_id, beat_offset, duration_beats, program, from_value, to_value)
             SELECT flow_id, id, ?2, ?3, ?4, ?5, ?6 FROM flow_clips WHERE id=?1",
            params![clip_id, beat_offset, duration_beats, program.trim(), from_value, to_value],
        )?;
        if inserted == 0 {
            return Err(Error::Library("Flow clip no longer exists".into()));
        }
        Ok(self.conn.last_insert_rowid())
    }

    pub fn remove_flow_script(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM flow_scripts WHERE id=?1", [id])?;
        Ok(())
    }

    /// Creates an editable timeline from a playlist in its saved order.
    /// Repeated playlist entries remain separate clips.
    pub fn create_flow_from_playlist(&mut self, playlist: i64) -> Result<Flow> {
        let source = self
            .playlists()?
            .into_iter()
            .find(|item| item.id == playlist)
            .ok_or_else(|| Error::Library("playlist no longer exists".into()))?;
        let tracks = self.tracks(&TrackQuery {
            playlist: Some(playlist),
            ..Default::default()
        })?;
        if tracks.is_empty() {
            return Err(Error::Library(
                "add tracks to the playlist before creating a Flow".into(),
            ));
        }
        let tempo_bpm = self
            .beat_grid(tracks[0].id)?
            .map(|grid| grid.bpm)
            .or(tracks[0].bpm)
            .filter(|bpm| (40.0..=300.0).contains(bpm))
            .unwrap_or(120.0);
        let speeds: Vec<f64> = tracks
            .iter()
            .map(|track| {
                let bpm = self
                    .beat_grid(track.id)
                    .ok()
                    .flatten()
                    .map(|grid| grid.bpm)
                    .or(track.bpm)
                    .unwrap_or(tempo_bpm);
                (tempo_bpm / bpm).clamp(MIN_CLIP_SPEED, MAX_CLIP_SPEED)
            })
            .collect();
        let first_beats: Vec<Option<f64>> = tracks
            .iter()
            .map(|track| {
                self.beat_grid(track.id)
                    .map(|grid| grid.map(|grid| grid.first_beat_seconds))
            })
            .collect::<Result<_>>()?;
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO flows (name, created_at, tempo_bpm) VALUES (?1, unixepoch(), ?2)",
            params![source.name, tempo_bpm],
        )?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO flow_tempo_points(flow_id, beat, bpm) VALUES (?1, 0, ?2)",
            params![id, tempo_bpm],
        )?;
        let mut previous_end: f64 = 0.;
        let mut previous_duration: f64 = 0.;
        for (index, track) in tracks.iter().enumerate() {
            let speed = speeds[index];
            let duration = track.duration_seconds.max(MIN_CLIP_SECONDS) / speed;
            let overlap = if index == 0 {
                0.
            } else {
                let bars = 16. * 4. * 60. / tempo_bpm;
                bars.min(previous_duration / 2.).min(duration / 2.)
            };
            let proposed = (previous_end - overlap).max(0.);
            let start = first_beats[index].map_or(proposed, |first_beat| {
                snap_flow_start(proposed, first_beat / speed, 60. / tempo_bpm)
            });
            tx.execute(
                "INSERT INTO flow_clips (flow_id, track_id, lane, start, offset, length, speed)
                 VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6)",
                params![
                    id,
                    track.id,
                    (index % 2) as i64,
                    start,
                    track.duration_seconds,
                    speed
                ],
            )?;
            previous_end = start + duration;
            previous_duration = duration;
        }
        tx.commit()?;
        Ok(Flow {
            id,
            name: source.name,
            clip_count: tracks.len(),
            tempo_bpm,
        })
    }

    pub fn create_flow(&self, name: &str) -> Result<Flow> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        self.conn.execute(
            "INSERT INTO flows (name, created_at) VALUES (?1, ?2)",
            params![name, now],
        )?;
        let id = self.conn.last_insert_rowid();
        self.conn.execute(
            "INSERT INTO flow_tempo_points(flow_id, beat, bpm) VALUES (?1, 0, 120)",
            [id],
        )?;
        Ok(Flow {
            id,
            name: name.to_string(),
            clip_count: 0,
            tempo_bpm: 120.0,
        })
    }

    /// All flows, oldest first.
    pub fn flows(&self) -> Result<Vec<Flow>> {
        let mut statement = self.conn.prepare(
            "SELECT f.id, f.name, COUNT(c.id), f.tempo_bpm
             FROM flows f LEFT JOIN flow_clips c ON c.flow_id = f.id
             GROUP BY f.id ORDER BY f.created_at, f.id",
        )?;
        let flows = statement.query_map([], |row| {
            Ok(Flow {
                id: row.get(0)?,
                name: row.get(1)?,
                clip_count: row.get::<_, i64>(2)? as usize,
                tempo_bpm: row.get(3)?,
            })
        })?;
        Ok(flows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn rename_flow(&self, id: i64, name: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE flows SET name = ?2 WHERE id = ?1",
            params![id, name],
        )?;
        Ok(())
    }

    pub fn set_flow_tempo(&self, id: i64, bpm: f64) -> Result<()> {
        if !bpm.is_finite() || !(40.0..=300.0).contains(&bpm) {
            return Err(Error::Library("Flow tempo must be 40–300 BPM".into()));
        }
        let old: f64 =
            self.conn
                .query_row("SELECT tempo_bpm FROM flows WHERE id=?1", [id], |row| {
                    row.get(0)
                })?;
        self.conn.execute(
            "UPDATE flows SET tempo_bpm=?2 WHERE id=?1",
            params![id, bpm],
        )?;
        // Keep clips on the same musical beats when the global tempo changes.
        self.conn.execute(
            "UPDATE flow_clips SET start=start * ?2 / ?3 WHERE flow_id=?1",
            params![id, old, bpm],
        )?;
        self.conn.execute(
            "UPDATE flow_tempo_points SET bpm=?2 WHERE flow_id=?1 AND beat=0",
            params![id, bpm],
        )?;
        Ok(())
    }

    pub fn flow_tempo_points(&self, flow: i64) -> Result<Vec<FlowTempoPoint>> {
        let mut statement = self.conn.prepare(
            "SELECT id, beat, bpm, handle_beat, handle_bpm
             FROM flow_tempo_points WHERE flow_id=?1 ORDER BY beat, id",
        )?;
        let points = statement.query_map([flow], |row| {
            let hx: Option<f64> = row.get(3)?;
            let hy: Option<f64> = row.get(4)?;
            Ok(FlowTempoPoint {
                id: row.get(0)?,
                beat: row.get(1)?,
                bpm: row.get(2)?,
                handle: hx.zip(hy),
            })
        })?;
        Ok(points.collect::<rusqlite::Result<_>>()?)
    }

    pub fn add_flow_tempo_point(&self, flow: i64, beat: f64, bpm: f64) -> Result<i64> {
        if !beat.is_finite() || beat <= 0. || !bpm.is_finite() || !(40. ..=300.).contains(&bpm) {
            return Err(Error::Library("invalid Flow tempo point".into()));
        }
        let nearest: Option<f64> = self.conn.query_row(
            "SELECT MIN(ABS(beat - ?2)) FROM flow_tempo_points WHERE flow_id=?1",
            params![flow, beat],
            |row| row.get(0),
        )?;
        if nearest.is_some_and(|distance| distance < 0.125) {
            return Err(Error::Library(
                "Flow tempo points must be at least 1/8 beat apart".into(),
            ));
        }
        self.conn.execute(
            "INSERT INTO flow_tempo_points(flow_id, beat, bpm) VALUES (?1, ?2, ?3)",
            params![flow, beat, bpm],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn move_flow_tempo_point(&self, id: i64, beat: f64, bpm: f64) -> Result<()> {
        if !beat.is_finite() || beat < 0. || !bpm.is_finite() || !(40. ..=300.).contains(&bpm) {
            return Err(Error::Library("invalid Flow tempo point".into()));
        }
        let (flow, old_beat): (i64, f64) = self.conn.query_row(
            "SELECT flow_id, beat FROM flow_tempo_points WHERE id=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let nearest: Option<f64> = self.conn.query_row(
            "SELECT MIN(ABS(beat - ?3)) FROM flow_tempo_points WHERE flow_id=?1 AND id<>?2",
            params![flow, id, beat],
            |row| row.get(0),
        )?;
        if nearest.is_some_and(|distance| distance < 0.125) {
            return Err(Error::Library(
                "Flow tempo points must be at least 1/8 beat apart".into(),
            ));
        }
        if old_beat == 0. {
            self.set_flow_tempo(flow, bpm)?;
        } else if beat > 0. {
            self.conn.execute(
                "UPDATE flow_tempo_points SET beat=?2, bpm=?3 WHERE id=?1",
                params![id, beat, bpm],
            )?;
        }
        Ok(())
    }

    pub fn set_flow_tempo_handle(&self, id: i64, handle: Option<(f64, f64)>) -> Result<()> {
        if handle.is_some_and(|(beat, bpm)| {
            !beat.is_finite() || !bpm.is_finite() || !(40. ..=300.).contains(&bpm)
        }) {
            return Err(Error::Library("invalid Flow tempo curve".into()));
        }
        if let Some((beat, _)) = handle {
            let (from, to): (f64, Option<f64>) = self.conn.query_row(
                "SELECT p.beat, (SELECT MIN(n.beat) FROM flow_tempo_points n
                    WHERE n.flow_id=p.flow_id AND n.beat>p.beat)
                 FROM flow_tempo_points p WHERE p.id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if !to.is_some_and(|to| beat > from && beat < to) {
                return Err(Error::Library(
                    "Flow tempo curve needs a following point".into(),
                ));
            }
        }
        self.conn.execute(
            "UPDATE flow_tempo_points SET handle_beat=?2, handle_bpm=?3 WHERE id=?1",
            params![
                id,
                handle.map(|handle| handle.0),
                handle.map(|handle| handle.1)
            ],
        )?;
        Ok(())
    }

    pub fn remove_flow_tempo_point(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM flow_tempo_points WHERE id=?1 AND beat>0", [id])?;
        Ok(())
    }

    /// Deletes a flow. Its tracks stay in the library.
    pub fn delete_flow(&self, id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM flows WHERE id = ?1", [id])?;
        Ok(())
    }

    /// A flow's clips, in the order they start.
    pub fn flow_clips(&self, flow: i64) -> Result<Vec<FlowClip>> {
        let mut statement = self.conn.prepare(
            "SELECT id, track_id, lane, start, offset, length, speed, key_shift, tempo_override FROM flow_clips
             WHERE flow_id = ?1 ORDER BY start, lane, id",
        )?;
        let rows = statement
            .query_map([flow], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)? as usize,
                    row.get::<_, f64>(3)?,
                    row.get::<_, f64>(4)?,
                    row.get::<_, f64>(5)?,
                    row.get::<_, f64>(6)?,
                    row.get::<_, i32>(7)?,
                    row.get::<_, bool>(8)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut clips = Vec::with_capacity(rows.len());
        let tempo_bpm: f64 =
            self.conn
                .query_row("SELECT tempo_bpm FROM flows WHERE id=?1", [flow], |row| {
                    row.get(0)
                })?;
        for (id, track_id, lane, start, offset, length, speed, key_shift, tempo_override) in rows {
            let Some(track) = self.track(track_id)? else {
                continue;
            };
            let grid = self.beat_grid(track_id)?;
            let source_bpm = grid.map(|grid| grid.bpm).or(track.bpm);
            let speed = if tempo_override {
                speed
            } else {
                source_bpm
                    .filter(|bpm| *bpm > 0.0)
                    .map(|bpm| (tempo_bpm / bpm).clamp(MIN_CLIP_SPEED, MAX_CLIP_SPEED))
                    .unwrap_or(1.0)
            };
            clips.push(FlowClip {
                id,
                lane,
                start,
                offset,
                length,
                speed,
                tempo_override,
                key_shift,
                grid,
                cues: self.cues(track_id)?,
                track,
            });
        }
        Ok(clips)
    }

    /// One track by id.
    pub fn track(&self, id: i64) -> Result<Option<Track>> {
        let query = TrackQuery {
            id: Some(id),
            ..Default::default()
        };
        Ok(self.tracks(&query)?.into_iter().next())
    }

    /// Places the whole of a track on a lane, starting at `start` seconds.
    /// Returns the new clip's id.
    pub fn add_clip(&self, flow: i64, track: i64, lane: usize, start: f64) -> Result<i64> {
        let track = self
            .track(track)?
            .ok_or_else(|| Error::Import("that track is no longer in the library".into()))?;
        let placement = ClipPlacement {
            lane,
            start,
            offset: 0.0,
            length: track.duration_seconds,
            speed: 1.0,
        }
        .fitted(track.duration_seconds);
        let tempo_bpm: f64 =
            self.conn
                .query_row("SELECT tempo_bpm FROM flows WHERE id=?1", [flow], |row| {
                    row.get(0)
                })?;
        let source_bpm = self.beat_grid(track.id)?.map(|grid| grid.bpm).or(track.bpm);
        let speed = source_bpm
            .filter(|bpm| *bpm > 0.0)
            .map(|bpm| (tempo_bpm / bpm).clamp(MIN_CLIP_SPEED, MAX_CLIP_SPEED))
            .unwrap_or(1.0);
        self.conn.execute(
            "INSERT INTO flow_clips (flow_id, track_id, lane, start, offset, length, speed)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                flow,
                track.id,
                placement.lane as i64,
                placement.start,
                placement.offset,
                placement.length,
                speed
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Moves or trims a clip. The placement is kept within the track's
    /// length and the timeline's lanes.
    pub fn place_clip(&self, clip: i64, placement: ClipPlacement) -> Result<()> {
        let track_and_flow: Option<(f64, i64)> = self
            .conn
            .query_row(
                "SELECT t.duration, c.flow_id FROM flow_clips c JOIN tracks t ON t.id = c.track_id
                 WHERE c.id = ?1",
                [clip],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((track_seconds, flow)) = track_and_flow else {
            return Ok(());
        };
        let current = self
            .flow_clips(flow)?
            .into_iter()
            .find(|item| item.id == clip);
        let tempo_override = current.as_ref().is_some_and(|item| {
            item.tempo_override || (item.speed - placement.speed).abs() > 0.000001
        });
        let minimum = if current
            .as_ref()
            .is_some_and(|clip| clip.length < MIN_CLIP_SECONDS)
        {
            MIN_SLICE_SECONDS
        } else {
            MIN_CLIP_SECONDS
        };
        let placement = placement.fitted_with_min(track_seconds, minimum);
        self.conn.execute(
            "UPDATE flow_clips SET lane = ?2, start = ?3, offset = ?4, length = ?5, speed = ?6,
             tempo_override = ?7
             WHERE id = ?1",
            params![
                clip,
                placement.lane as i64,
                placement.start,
                placement.offset,
                placement.length,
                placement.speed,
                tempo_override
            ],
        )?;
        Ok(())
    }

    /// Cuts a clip at a Flow timeline position without moving either half.
    /// Events at or after the cut follow the right-hand clip.
    pub fn split_clip(&self, clip_id: i64, at: f64) -> Result<i64> {
        let flow_id: i64 = self.conn.query_row(
            "SELECT flow_id FROM flow_clips WHERE id=?1",
            [clip_id],
            |row| row.get(0),
        )?;
        let clip = self
            .flow_clips(flow_id)?
            .into_iter()
            .find(|clip| clip.id == clip_id)
            .ok_or_else(|| Error::Library("Flow clip no longer exists".into()))?;
        let left_length = (at - clip.start) * clip.speed;
        let right_length = clip.length - left_length;
        if !at.is_finite() || left_length < MIN_SLICE_SECONDS || right_length < MIN_SLICE_SECONDS {
            return Err(Error::Library("Slice inside the clip".into()));
        }
        let cut_source = clip.offset + left_length;
        let cut_beat = clip
            .grid
            .map(|grid| (cut_source - grid.first_beat_seconds) * grid.bpm / 60.)
            .or_else(|| clip.track.bpm.map(|bpm| cut_source * bpm / 60.));
        let transaction = self.conn.unchecked_transaction()?;
        transaction.execute(
            "UPDATE flow_clips SET length=?2 WHERE id=?1",
            params![clip_id, left_length],
        )?;
        transaction.execute(
            "INSERT INTO flow_clips (flow_id, track_id, lane, start, offset, length, speed, tempo_override, key_shift)
             SELECT flow_id, track_id, lane, ?2, ?3, ?4, speed, tempo_override, key_shift
             FROM flow_clips WHERE id=?1",
            params![clip_id, at, cut_source, right_length],
        )?;
        let right_id = transaction.last_insert_rowid();
        if let Some(cut_beat) = cut_beat {
            let mut statement = transaction.prepare(
                "SELECT id, beat_offset, duration_beats, program, to_value
                 FROM flow_scripts WHERE clip_id=?1 ORDER BY id",
            )?;
            let scripts = statement
                .query_map([clip_id], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, f64>(1)?,
                        row.get::<_, f64>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, f32>(4)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(statement);
            for (id, beat, duration, program, to) in scripts {
                if beat >= cut_beat - 0.000001 {
                    transaction.execute(
                        "UPDATE flow_scripts SET clip_id=?2 WHERE id=?1",
                        params![id, right_id],
                    )?;
                } else if duration > 0. && beat + duration > cut_beat {
                    let left_duration = cut_beat - beat;
                    transaction.execute(
                        "UPDATE flow_scripts SET duration_beats=?2 WHERE id=?1",
                        params![id, left_duration],
                    )?;
                    transaction.execute(
                        "INSERT INTO flow_scripts(flow_id, clip_id, beat_offset, duration_beats, program, from_value, to_value)
                         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        params![flow_id, right_id, cut_beat, duration - left_duration, program, -1., to],
                    )?;
                }
            }
        }
        transaction.commit()?;
        Ok(right_id)
    }

    /// Shifts a clip's key by a number of semitones from the track's own.
    pub fn set_clip_key_shift(&self, clip: i64, semitones: i32) -> Result<()> {
        self.conn.execute(
            "UPDATE flow_clips SET key_shift = ?2 WHERE id = ?1",
            params![clip, semitones.clamp(-MAX_KEY_SHIFT, MAX_KEY_SHIFT)],
        )?;
        Ok(())
    }

    pub fn remove_clip(&self, clip: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM flow_clips WHERE id = ?1", [clip])?;
        Ok(())
    }
}
