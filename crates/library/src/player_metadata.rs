//! Portable track metadata intended for standalone-player browsing.
use serde::{Deserialize, Serialize};

use crate::{Error, Library, Result, folder_state::TrackJsonField};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PlayerMetadata {
    /// Zero to five stars.
    pub rating: Option<u8>,
    /// Rekordbox's eight track grouping colours, stored as RGB.
    pub colour: Option<u32>,
    #[serde(default)]
    pub tags: Vec<String>,
}

impl Library {
    pub fn player_metadata(&self, id: i64) -> Result<PlayerMetadata> {
        self.folder_track_json(id, TrackJsonField::PlayerMetadata)?
            .map(|json| {
                serde_json::from_str(&json)
                    .map_err(|e| Error::Library(format!("Invalid player metadata: {e}")))
            })
            .transpose()
            .map(|metadata| metadata.unwrap_or_default())
    }

    pub fn set_player_metadata(&self, id: i64, metadata: &PlayerMetadata) -> Result<()> {
        const COLOURS: [u32; 8] = [
            0xff007f, 0xff0000, 0xffa500, 0xffff00, 0x00ff00, 0x25fde9, 0x0000ff, 0x660099,
        ];
        if metadata.rating.is_some_and(|rating| rating > 5)
            || metadata
                .colour
                .is_some_and(|colour| !COLOURS.contains(&colour))
            || metadata.tags.len() > 32
            || metadata.tags.iter().any(|tag| {
                tag.trim().is_empty()
                    || tag.chars().count() > 100
                    || tag.chars().any(char::is_control)
            })
        {
            return Err(Error::Library(
                "Invalid player rating, colour or tag".into(),
            ));
        }
        let token = self
            .track_token(id)?
            .ok_or_else(|| Error::Library("Track has no portable identity".into()))?;
        let json = serde_json::to_string(metadata)
            .map_err(|e| Error::Library(format!("Cannot encode player metadata: {e}")))?;
        if !self.save_folder_json(
            &format!("library-track:{token}"),
            TrackJsonField::PlayerMetadata,
            &json,
        )? {
            return Err(Error::Library("Track is not in an added folder".into()));
        }
        Ok(())
    }
}
