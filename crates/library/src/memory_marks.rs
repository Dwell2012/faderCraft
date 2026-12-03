//! Deliberate player memory cues and loops, separate from analysed sections.
use serde::{Deserialize, Serialize};

use crate::{Error, Library, Result, folder_state::TrackJsonField};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MemoryMark {
    pub start_seconds: f64,
    /// `None` is a cue; `Some` is a loop end.
    pub end_seconds: Option<f64>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub colour: Option<u32>,
    #[serde(default)]
    pub active: bool,
}

impl Library {
    pub fn memory_marks(&self, id: i64) -> Result<Vec<MemoryMark>> {
        self.folder_track_json(id, TrackJsonField::MemoryMarks)?
            .map(|json| {
                serde_json::from_str(&json)
                    .map_err(|e| Error::Library(format!("Invalid memory marks: {e}")))
            })
            .transpose()
            .map(|marks| marks.unwrap_or_default())
    }

    pub fn set_memory_marks(&self, id: i64, marks: &[MemoryMark]) -> Result<()> {
        let duration: f64 =
            self.conn
                .query_row("SELECT duration FROM tracks WHERE id=?1", [id], |r| {
                    r.get(0)
                })?;
        let mut active = 0;
        for mark in marks {
            if !mark.start_seconds.is_finite()
                || mark.start_seconds < 0.
                || mark.start_seconds > duration
                || mark.end_seconds.is_some_and(|end| {
                    !end.is_finite() || end <= mark.start_seconds || end > duration
                })
                || mark.name.chars().any(char::is_control)
                || mark.name.chars().count() > 100
                || mark.active && mark.end_seconds.is_none()
            {
                return Err(Error::Library("Invalid memory cue or loop".into()));
            }
            active += usize::from(mark.active);
        }
        if active > 1 {
            return Err(Error::Library("Only one memory loop can be active".into()));
        }
        let token = self
            .track_token(id)?
            .ok_or_else(|| Error::Library("Track has no portable identity".into()))?;
        let json = serde_json::to_string(marks)
            .map_err(|e| Error::Library(format!("Cannot encode memory marks: {e}")))?;
        if !self.save_folder_json(
            &format!("library-track:{token}"),
            TrackJsonField::MemoryMarks,
            &json,
        )? {
            return Err(Error::Library("Track is not in an added folder".into()));
        }
        Ok(())
    }
}
