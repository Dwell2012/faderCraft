//! Persistent per-Flow-deck automation lanes and points.
use rusqlite::{OptionalExtension, params};

use crate::{Error, Library, Result};

#[derive(Clone, Debug, PartialEq)]
pub struct FlowAutomationPoint {
    pub id: i64,
    pub lane_id: i64,
    /// Position on the Flow's master beat grid.
    pub beat: f64,
    pub value: f32,
    /// Jump to this value at the point instead of interpolating into it.
    pub step: bool,
    /// Quadratic Bezier control for the segment ending at this point.
    pub handle: Option<(f64, f32)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FlowAutomationLane {
    pub id: i64,
    pub flow_id: i64,
    pub deck: usize,
    pub parameter: String,
    pub slot: u8,
    /// EffectState JSON for a deck_fx lane. Empty for ordinary parameters.
    pub effect_json: String,
    pub points: Vec<FlowAutomationPoint>,
}

impl FlowAutomationLane {
    pub fn valid_parameter(parameter: &str) -> bool {
        matches!(
            parameter,
            "volume" | "mute" | "eq_low" | "eq_mid" | "eq_high" | "cfx" | "deck_fx"
        )
    }

    pub fn discrete(&self) -> bool {
        matches!(self.parameter.as_str(), "mute" | "deck_fx")
    }

    pub fn default_value(&self) -> f32 {
        match self.parameter.as_str() {
            "volume" | "mute" => 1.,
            _ => 0.,
        }
    }

    pub fn value_at(&self, beat: f64) -> f32 {
        self.value_at_from(beat, 0.)
    }

    /// The first continuous segment starts at the current clip's start beat.
    pub fn value_at_from(&self, beat: f64, start_beat: f64) -> f32 {
        let Some(first) = self.points.first() else {
            return self.default_value();
        };
        if beat < first.beat {
            return self.segment_value(start_beat, self.default_value(), first, beat);
        }
        let index = self
            .points
            .partition_point(|point| point.beat <= beat)
            .saturating_sub(1);
        let point = &self.points[index];
        if index + 1 == self.points.len() {
            return point.value;
        }
        let next = &self.points[index + 1];
        self.segment_value(point.beat, point.value, next, beat)
    }

    fn segment_value(&self, start: f64, from: f32, target: &FlowAutomationPoint, beat: f64) -> f32 {
        if beat >= target.beat {
            return target.value;
        }
        if self.discrete() || target.step || beat <= start || target.beat <= start {
            return from;
        }
        let fraction = ((beat - start) / (target.beat - start)).clamp(0., 1.);
        let Some((handle_beat, handle_value)) = target.handle else {
            return from + (target.value - from) * fraction as f32;
        };
        // Solve the quadratic curve's time coordinate so beat position and
        // rendered height use the same interpolation as playback.
        let handle_x = ((handle_beat - start) / (target.beat - start)).clamp(0., 1.);
        let mut low = 0.;
        let mut high = 1.;
        for _ in 0..18 {
            let t = (low + high) * 0.5;
            let x = 2. * (1. - t) * t * handle_x + t * t;
            if x < fraction {
                low = t;
            } else {
                high = t;
            }
        }
        let t = ((low + high) * 0.5) as f32;
        (1. - t) * (1. - t) * from + 2. * (1. - t) * t * handle_value + t * t * target.value
    }
}

impl Library {
    pub fn flow_automation_lanes(&self, flow_id: i64) -> Result<Vec<FlowAutomationLane>> {
        let mut query = self.conn.prepare(
            "SELECT id, flow_id, deck, parameter, slot, effect_json
             FROM flow_automation_lanes WHERE flow_id=?1 ORDER BY deck, id",
        )?;
        let mut lanes = query
            .query_map([flow_id], |row| {
                Ok(FlowAutomationLane {
                    id: row.get(0)?,
                    flow_id: row.get(1)?,
                    deck: row.get::<_, i64>(2)? as usize,
                    parameter: row.get(3)?,
                    slot: row.get::<_, i64>(4)? as u8,
                    effect_json: row.get(5)?,
                    points: Vec::new(),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for lane in &mut lanes {
            let mut query = self.conn.prepare(
                "SELECT id, lane_id, beat, value, step, handle_beat, handle_value FROM flow_automation_points
                 WHERE lane_id=?1 ORDER BY beat, id",
            )?;
            lane.points = query
                .query_map([lane.id], |row| {
                    Ok(FlowAutomationPoint {
                        id: row.get(0)?,
                        lane_id: row.get(1)?,
                        beat: row.get(2)?,
                        value: row.get(3)?,
                        step: row.get::<_, i64>(4)? != 0,
                        handle: row
                            .get::<_, Option<f64>>(5)?
                            .zip(row.get::<_, Option<f32>>(6)?),
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
        }
        Ok(lanes)
    }

    pub fn add_flow_automation_lane(
        &self,
        flow_id: i64,
        deck: usize,
        parameter: &str,
        slot: u8,
    ) -> Result<i64> {
        if deck >= 4
            || !FlowAutomationLane::valid_parameter(parameter)
            || (parameter == "deck_fx" && slot >= 6)
            || (parameter != "deck_fx" && slot != 0)
        {
            return Err(Error::Library("Invalid Flow automation lane".into()));
        }
        self.conn.execute(
            "INSERT INTO flow_automation_lanes(flow_id, deck, parameter, slot)
             VALUES (?1, ?2, ?3, ?4) ON CONFLICT(flow_id, deck, parameter, slot) DO NOTHING",
            params![flow_id, deck as i64, parameter, i64::from(slot)],
        )?;
        let id = self.conn.query_row(
            "SELECT id FROM flow_automation_lanes WHERE flow_id=?1 AND deck=?2 AND parameter=?3 AND slot=?4",
            params![flow_id, deck as i64, parameter, i64::from(slot)], |row| row.get(0)
        )?;
        Ok(id)
    }

    pub fn remove_flow_automation_lane(&self, lane_id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM flow_automation_lanes WHERE id=?1", [lane_id])?;
        Ok(())
    }

    pub fn set_flow_automation_effect(&self, lane_id: i64, json: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE flow_automation_lanes SET effect_json=?2 WHERE id=?1 AND parameter='deck_fx'",
            params![lane_id, json],
        )?;
        Ok(())
    }

    pub fn set_flow_automation_point(&self, lane_id: i64, beat: f64, value: f32) -> Result<i64> {
        if !beat.is_finite() || beat < 0. || !value.is_finite() || !(-1. ..=1.).contains(&value) {
            return Err(Error::Library("Invalid Flow automation point".into()));
        }
        let parameter: Option<String> = self
            .conn
            .query_row(
                "SELECT parameter FROM flow_automation_lanes WHERE id=?1",
                [lane_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(parameter) = parameter else {
            return Err(Error::Library("Flow automation lane not found".into()));
        };
        if matches!(parameter.as_str(), "mute" | "deck_fx") && value != 0. && value != 1. {
            return Err(Error::Library(
                "This Flow automation lane accepts only 0 or 1".into(),
            ));
        }
        if parameter == "volume" && value < 0. {
            return Err(Error::Library("Flow volume must be between 0 and 1".into()));
        }
        self.conn.execute(
            "INSERT INTO flow_automation_points(lane_id, beat, value) VALUES (?1, ?2, ?3)
             ON CONFLICT(lane_id, beat) DO UPDATE SET value=excluded.value",
            params![lane_id, beat, value],
        )?;
        Ok(self.conn.query_row(
            "SELECT id FROM flow_automation_points WHERE lane_id=?1 AND beat=?2",
            params![lane_id, beat],
            |row| row.get(0),
        )?)
    }

    pub fn move_flow_automation_point(&self, point_id: i64, beat: f64, value: f32) -> Result<()> {
        if !beat.is_finite() || beat < 0. || !value.is_finite() || !(-1. ..=1.).contains(&value) {
            return Err(Error::Library("Invalid Flow automation point".into()));
        }
        let parameter: String = self.conn.query_row(
            "SELECT lane.parameter FROM flow_automation_points AS point JOIN flow_automation_lanes AS lane ON lane.id=point.lane_id WHERE point.id=?1",
            [point_id], |row| row.get(0),
        )?;
        if (matches!(parameter.as_str(), "mute" | "deck_fx") && value != 0. && value != 1.)
            || (parameter == "volume" && value < 0.)
        {
            return Err(Error::Library("Invalid Flow automation value".into()));
        }
        self.conn.execute(
            "UPDATE flow_automation_points SET beat=?2, value=?3, handle_beat=NULL, handle_value=NULL WHERE id=?1",
            params![point_id, beat, value],
        )?;
        Ok(())
    }

    pub fn set_flow_automation_point_value(&self, point_id: i64, value: f32) -> Result<()> {
        let parameter: String = self.conn.query_row(
            "SELECT lane.parameter FROM flow_automation_points AS point JOIN flow_automation_lanes AS lane ON lane.id=point.lane_id WHERE point.id=?1",
            [point_id], |row| row.get(0),
        )?;
        if !value.is_finite()
            || !(-1. ..=1.).contains(&value)
            || (parameter == "volume" && value < 0.)
            || (matches!(parameter.as_str(), "mute" | "deck_fx") && value != 0. && value != 1.)
        {
            return Err(Error::Library("Invalid Flow automation value".into()));
        }
        self.conn.execute(
            "UPDATE flow_automation_points SET value=?2 WHERE id=?1",
            params![point_id, value],
        )?;
        Ok(())
    }

    pub fn remove_flow_automation_point(&self, point_id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM flow_automation_points WHERE id=?1", [point_id])?;
        Ok(())
    }

    pub fn set_flow_automation_point_shape(
        &self,
        point_id: i64,
        step: bool,
        handle: Option<(f64, f32)>,
    ) -> Result<()> {
        if handle.is_some_and(|(beat, value)| {
            !beat.is_finite() || !value.is_finite() || !(-1. ..=1.).contains(&value)
        }) {
            return Err(Error::Library("Invalid Flow automation handle".into()));
        }
        self.conn.execute(
            "UPDATE flow_automation_points SET step=?2, handle_beat=?3, handle_value=?4 WHERE id=?1",
            params![point_id, i64::from(step), handle.map(|h| h.0), handle.map(|h| h.1)],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_and_interpolates_flow_automation() {
        let library = Library::open_in_memory().unwrap();
        let flow = library.create_flow("Automation").unwrap();
        let volume = library
            .add_flow_automation_lane(flow.id, 1, "volume", 0)
            .unwrap();
        library.set_flow_automation_point(volume, 0., 1.).unwrap();
        library.set_flow_automation_point(volume, 8., 0.).unwrap();
        let mute = library
            .add_flow_automation_lane(flow.id, 1, "mute", 0)
            .unwrap();
        library.set_flow_automation_point(mute, 4., 0.).unwrap();
        let lanes = library.flow_automation_lanes(flow.id).unwrap();
        assert_eq!(lanes.len(), 2);
        assert!((lanes[0].value_at(4.) - 0.5).abs() < 0.0001);
        assert_eq!(lanes[1].value_at(3.), 1.);
        assert_eq!(lanes[1].value_at(4.), 0.);
        assert!(library.set_flow_automation_point(mute, 5., 0.5).is_err());
        assert!(library.set_flow_automation_point(volume, 5., -0.5).is_err());
        let volume_point = lanes[0].points[0].id;
        library
            .set_flow_automation_point_value(volume_point, 0.25)
            .unwrap();
        assert_eq!(
            library.flow_automation_lanes(flow.id).unwrap()[0].points[0].value,
            0.25
        );
        assert!(
            library
                .set_flow_automation_point_value(volume_point, -0.1)
                .is_err()
        );
    }

    #[test]
    fn first_point_uses_clip_start_and_can_jump_or_curve() {
        let library = Library::open_in_memory().unwrap();
        let flow = library.create_flow("EQ").unwrap();
        let lane_id = library
            .add_flow_automation_lane(flow.id, 0, "eq_low", 0)
            .unwrap();
        let point_id = library.set_flow_automation_point(lane_id, 8., -1.).unwrap();
        let mut lane = library.flow_automation_lanes(flow.id).unwrap().remove(0);
        assert_eq!(lane.value_at_from(4., 4.), 0.);
        assert_eq!(lane.value_at_from(6., 4.), -0.5);
        assert_eq!(lane.value_at_from(8., 4.), -1.);
        library
            .set_flow_automation_point_shape(point_id, true, None)
            .unwrap();
        lane = library.flow_automation_lanes(flow.id).unwrap().remove(0);
        assert_eq!(lane.value_at_from(7.99, 4.), 0.);
        assert_eq!(lane.value_at_from(8., 4.), -1.);
        library
            .set_flow_automation_point_shape(point_id, false, Some((6., -1.)))
            .unwrap();
        lane = library.flow_automation_lanes(flow.id).unwrap().remove(0);
        assert!(lane.value_at_from(6., 4.) < -0.5);
    }
}
