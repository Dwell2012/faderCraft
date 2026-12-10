//! Playback schedule for a saved Flow. This produces ordinary deck and
//! fcScript commands; the Shell remains the session host that applies them.
use std::time::Instant;

use djcraft_library::{
    FlowAutomationLane, FlowClip, FlowScript, FlowTempoMap, MAX_CLIP_SPEED, MIN_CLIP_SPEED,
};
use djcraft_protocol::{
    DeckAction, DeckState, HostAction, SessionState,
    script::{ButtonAction, EqBand, Param, Program, Target, Value},
};

/// The engine accepts a seek as soon as a track opens, but clamps it to the
/// frames decoded so far. Wait for the requested source time before playing.
fn ready_at(clip: &FlowClip, deck: &DeckState, flow_seconds: f64) -> bool {
    let source_seconds = clip.offset + (flow_seconds - clip.start).max(0.) * clip.speed;
    !deck.loading
        && deck
            .path
            .as_deref()
            .is_some_and(|path| path.eq_ignore_ascii_case(&clip.track.path.to_string_lossy()))
        && deck.track.as_ref().is_some_and(|track| {
            track.fully_loaded || track.loaded_seconds >= source_seconds + 0.25
        })
}

fn continues_into(left: &FlowClip, right: &FlowClip) -> bool {
    left.lane == right.lane
        && left.track.id == right.track.id
        && (left.end() - right.start).abs() < 0.001
        && (left.offset + left.length - right.offset).abs() < 0.001
        && (left.speed - right.speed).abs() < 0.000001
        && left.key_shift == right.key_shift
}

/// Compare the decks against their planned Flow positions, preserving any
/// intentional offset between the clips' beat grids.
fn alignment_offset(
    reference: &FlowClip,
    reference_deck: &DeckState,
    incoming: &FlowClip,
    incoming_deck: &DeckState,
) -> Option<f64> {
    let matches = |clip: &FlowClip, deck: &DeckState| {
        deck.playing
            && deck
                .path
                .as_deref()
                .is_some_and(|path| path.eq_ignore_ascii_case(&clip.track.path.to_string_lossy()))
    };
    if !matches(reference, reference_deck) || !matches(incoming, incoming_deck) {
        return None;
    }
    let reference_time =
        reference.start + (reference_deck.position_seconds - reference.offset) / reference.speed;
    let incoming_time =
        incoming.start + (incoming_deck.position_seconds - incoming.offset) / incoming.speed;
    let correction = (reference_time - incoming_time) * incoming_deck.tempo;
    (correction.is_finite() && correction.abs() <= 0.25).then_some(correction)
}

fn clock_phase_offset(clip: &FlowClip, deck: &DeckState, flow_seconds: f64) -> Option<f64> {
    if clip.tempo_override
        || !deck.playing
        || !deck
            .path
            .as_deref()
            .is_some_and(|path| path.eq_ignore_ascii_case(&clip.track.path.to_string_lossy()))
    {
        return None;
    }
    let planned = clip.offset + (flow_seconds - clip.start) * clip.speed;
    let difference = planned - deck.position_seconds;
    difference.is_finite().then_some(difference)
}

fn is_clip_tempo_match(program: Program, lane: usize) -> bool {
    matches!(
        program,
        Program::DoAction {
            target: Target::Active,
            action: ButtonAction::Host(HostAction::MatchTempo),
        }
    ) || matches!(
        program,
        Program::DoAction {
            target: Target::Deck(deck),
            action: ButtonAction::Host(HostAction::MatchTempo),
        } if usize::from(deck) == lane
    )
}

fn is_tempo_match(program: Program) -> bool {
    matches!(
        program,
        Program::DoAction {
            action: ButtonAction::Host(HostAction::MatchTempo),
            ..
        }
    )
}

/// Source-track beat zero is the first detected beat, even when a Flow clip
/// starts later in the file.
pub(super) fn source_beat_time(clip: &FlowClip, beat: f64) -> Option<f64> {
    let bpm = clip.grid.map(|grid| grid.bpm).or(clip.track.bpm)?;
    if !bpm.is_finite() || bpm <= 0. || !beat.is_finite() {
        return None;
    }
    Some(clip.grid.map_or(0., |grid| grid.first_beat_seconds) + beat * 60. / bpm)
}

pub(super) fn source_beat_at(clip: &FlowClip, seconds: f64) -> Option<f64> {
    let bpm = clip.grid.map(|grid| grid.bpm).or(clip.track.bpm)?;
    if !bpm.is_finite() || bpm <= 0. {
        return None;
    }
    Some((seconds - clip.grid.map_or(0., |grid| grid.first_beat_seconds)) * bpm / 60.)
}

/// A match at the first visible track beat is part of the planned clip geometry. Ripple later
/// clips so their transitions keep the same overlap after its duration changes.
pub(super) fn apply_match_tempo_scripts(
    clips: &mut [FlowClip],
    scripts: &[FlowScript],
) -> Result<(), String> {
    for index in 0..clips.len() {
        let matches = scripts
            .iter()
            .filter(|script| script.clip_id == clips[index].id)
            .filter_map(|script| {
                Program::compile(&script.program)
                    .ok()
                    .map(|program| (script, program))
            })
            .filter(|(_, program)| is_tempo_match(*program))
            .collect::<Vec<_>>();
        if matches.is_empty() {
            continue;
        }
        if matches.len() != 1 || matches[0].0.duration_beats != 0. {
            return Err("Flow match_tempo must occur once at the first visible track beat".into());
        }
        let first_visible_beat = source_beat_at(&clips[index], clips[index].offset)
            .ok_or("The matched Flow clip needs a beat grid")?
            .ceil()
            .max(0.);
        if (matches[0].0.beat_offset - first_visible_beat).abs() > 0.001 {
            return Err(format!(
                "Flow match_tempo must use track beat {first_visible_beat:.0}, the first beat in this clip"
            ));
        }
        if !is_clip_tempo_match(matches[0].1, clips[index].lane) {
            return Err("Flow match_tempo must target its own clip's deck".into());
        }
        let previous = clips[..index]
            .iter()
            .filter(|clip| clip.start <= clips[index].start)
            .max_by(|a, b| a.start.total_cmp(&b.start))
            .ok_or("Flow match_tempo needs an earlier clip")?;
        let source_bpm = clips[index]
            .grid
            .map(|grid| grid.bpm)
            .or(clips[index].track.bpm)
            .filter(|bpm| bpm.is_finite() && *bpm > 0.)
            .ok_or("The matched Flow clip needs a beat grid")?;
        let previous_bpm = previous
            .grid
            .map(|grid| grid.bpm)
            .or(previous.track.bpm)
            .filter(|bpm| bpm.is_finite() && *bpm > 0.)
            .ok_or("The previous Flow clip needs a beat grid")?
            * previous.speed;
        let speed = previous_bpm / source_bpm;
        if !(MIN_CLIP_SPEED..=MAX_CLIP_SPEED).contains(&speed) {
            return Err("Flow tempo match is outside the supported speed range".into());
        }
        let old_duration = clips[index].duration();
        clips[index].speed = speed;
        let delta = clips[index].duration() - old_duration;
        for later in &mut clips[index + 1..] {
            later.start = (later.start + delta).max(0.);
        }
    }
    Ok(())
}

pub enum FlowCommand {
    Deck(usize, DeckAction),
    Script(Program, f32, u8),
}

struct ClipState {
    requested: bool,
    started: bool,
    ended: bool,
    aligned: bool,
}

struct ScriptState {
    program: Program,
    clip: usize,
    at: f64,
    duration: f64,
    duration_beats: f64,
    from: f32,
    from_current: bool,
    to: f32,
    fired: bool,
    last: Option<f32>,
    last_decks: u8,
}

pub struct FlowRuntime {
    pub name: String,
    pub clips: Vec<FlowClip>,
    state: Vec<ClipState>,
    scripts: Vec<ScriptState>,
    automation: Vec<FlowAutomationLane>,
    automation_last: std::collections::HashMap<(usize, String, u8), f32>,
    automation_resets: Vec<FlowCommand>,
    automation_decks: u8,
    last_automation_sample: Option<u64>,
    tempo_map: FlowTempoMap,
    tempo_automated: bool,
    beat_position: f64,
    last_tick: Option<Instant>,
    audio_clock: Option<f64>,
    last_audio_clock: Option<f64>,
    last_tempo_step: Option<i64>,
    last_tempo_decks: u8,
    last_phase_check: f64,
    anchor: Option<Instant>,
    start_at: f64,
    pub seconds: f64,
    pub finished: bool,
}

impl FlowRuntime {
    pub fn new(
        name: String,
        mut clips: Vec<FlowClip>,
        scripts: Vec<FlowScript>,
        tempo_map: FlowTempoMap,
    ) -> Result<Self, String> {
        if clips.is_empty() {
            return Err("Add tracks to this Flow before performing it".into());
        }
        apply_match_tempo_scripts(&mut clips, &scripts)?;
        for clip in &clips {
            if !clip.tempo_override
                && tempo_map.points.iter().any(|point| {
                    let ratio = clip.speed * point.bpm / tempo_map.base_bpm;
                    !(djcraft_engine::MIN_TEMPO..=djcraft_engine::MAX_TEMPO).contains(&ratio)
                        || point.handle.is_some_and(|(_, bpm)| {
                            let ratio = clip.speed * bpm / tempo_map.base_bpm;
                            !(djcraft_engine::MIN_TEMPO..=djcraft_engine::MAX_TEMPO)
                                .contains(&ratio)
                        })
                })
            {
                return Err(format!(
                    "Flow tempo curve exceeds the supported pitch range for {}",
                    clip.track.title
                ));
            }
        }
        for (index, clip) in clips.iter().enumerate() {
            if clip.lane >= 4 || !clip.track.path.is_file() {
                return Err(format!(
                    "Missing or invalid Flow track: {}",
                    clip.track.title
                ));
            }
            if clips[..index]
                .iter()
                .any(|earlier| earlier.lane == clip.lane && earlier.end() > clip.start + 0.001)
            {
                return Err(format!(
                    "Clips overlap on deck {}. Move one to another lane.",
                    clip.lane + 1
                ));
            }
        }
        let mut compiled = Vec::new();
        let has_lane_automation = tempo_map.points.len() > 1;
        for script in scripts {
            let clip = clips
                .iter()
                .position(|clip| clip.id == script.clip_id)
                .ok_or("Flow script references a missing clip")?;
            let program = Program::compile(&script.program)
                .map_err(|reason| format!("Flow script: {reason}"))?;
            if has_lane_automation && matches!(program, Program::FlowTempo { .. }) {
                continue;
            }
            if is_clip_tempo_match(program, clips[clip].lane) {
                continue;
            }
            if script.duration_beats > 0.
                && !matches!(
                    program,
                    Program::SetParam {
                        value: Value::Input,
                        ..
                    } | Program::LegacyEq { .. }
                        | Program::FlowTempo { .. }
                )
            {
                return Err("Timed Flow ramps need set_param or ramp_tempo with $value".into());
            }
            let source_bpm = clips[clip]
                .grid
                .map(|grid| grid.bpm)
                .or(clips[clip].track.bpm)
                .filter(|bpm| bpm.is_finite() && *bpm > 0.);
            let beat = 60. / source_bpm.map_or(120., |bpm| bpm * clips[clip].speed);
            let source_time = source_beat_time(&clips[clip], script.beat_offset)
                .ok_or("Flow script needs the track's BPM or beat grid")?;
            if source_time < clips[clip].offset - 0.001
                || source_time > clips[clip].offset + clips[clip].length + 0.001
            {
                return Err("Flow script beat is outside its clip's source-track range".into());
            }
            let at = clips[clip].start + (source_time - clips[clip].offset) / clips[clip].speed;
            if let Program::FlowTempo { decks } = program {
                if script.duration_beats <= 0. {
                    return Err("Flow tempo ramp needs a positive beat duration".into());
                }
                if !(40. ..=300.).contains(&script.to_value)
                    || (script.from_value != -1. && !(40. ..=300.).contains(&script.from_value))
                {
                    return Err("Flow tempo ramp BPM must be between 40 and 300".into());
                }
                let common_bpm =
                    source_bpm.ok_or("Flow tempo ramp needs a beat grid")? * clips[clip].speed;
                let mut found = false;
                for lane in 0..4 {
                    if decks & (1 << lane) == 0 {
                        continue;
                    }
                    if let Some(other) = clips
                        .iter()
                        .find(|other| other.lane == lane && other.start <= at && other.end() > at)
                    {
                        found = true;
                        let bpm = other
                            .grid
                            .map(|grid| grid.bpm)
                            .or(other.track.bpm)
                            .ok_or("Each ramp deck needs a beat grid")?
                            * other.speed;
                        if (bpm - common_bpm).abs() > 0.1 {
                            return Err(
                                "Match the selected decks' tempos before a linked ramp".into()
                            );
                        }
                        for value in [script.from_value, script.to_value] {
                            let target = if value == -1. {
                                common_bpm
                            } else {
                                f64::from(value)
                            };
                            let ratio = target / (bpm / other.speed);
                            if !(djcraft_engine::MIN_TEMPO..=djcraft_engine::MAX_TEMPO)
                                .contains(&ratio)
                            {
                                return Err(
                                    "Flow tempo ramp exceeds a deck's supported tempo range".into(),
                                );
                            }
                        }
                    }
                }
                if !found {
                    return Err("Flow tempo ramp has no selected deck playing at its start".into());
                }
            }
            compiled.push(ScriptState {
                program,
                clip,
                at,
                duration: script.duration_beats * beat,
                duration_beats: script.duration_beats,
                from: script.from_value,
                from_current: script.from_value == -1.,
                to: script.to_value,
                fired: false,
                last: None,
                last_decks: 0,
            });
        }
        compiled.sort_by(|a, b| a.at.total_cmp(&b.at));
        // $current means the shared BPM at this ramp's start. A completed
        // earlier linked ramp supplies that BPM; otherwise use the clip's
        // effective BPM after match_tempo has adjusted its placement.
        for index in 0..compiled.len() {
            let Program::FlowTempo { decks } = compiled[index].program else {
                continue;
            };
            let at = compiled[index].at;
            let previous = compiled[..index]
                .iter()
                .filter(|other| matches!(other.program, Program::FlowTempo { decks: other_decks } if decks & other_decks != 0))
                .filter(|other| other.at + other.duration <= at + 0.001)
                .max_by(|a, b| (a.at + a.duration).total_cmp(&(b.at + b.duration)))
                .map(|other| other.to);
            if compiled[index].from == -1. {
                let clip = &clips[compiled[index].clip];
                compiled[index].from = previous.unwrap_or_else(|| {
                    clip.grid
                        .map(|grid| grid.bpm)
                        .or(clip.track.bpm)
                        .unwrap_or(120.) as f32
                        * clip.speed as f32
                });
            }
            let average_bpm =
                (f64::from(compiled[index].from) + f64::from(compiled[index].to)) / 2.;
            compiled[index].duration = compiled[index].duration_beats * 60. / average_bpm;
        }
        let state = clips
            .iter()
            .map(|_| ClipState {
                requested: false,
                started: false,
                ended: false,
                aligned: false,
            })
            .collect();
        Ok(Self {
            name,
            clips,
            state,
            scripts: compiled,
            automation: Vec::new(),
            automation_last: Default::default(),
            automation_resets: Vec::new(),
            automation_decks: 0,
            last_automation_sample: None,
            tempo_map,
            tempo_automated: has_lane_automation,
            beat_position: 0.,
            last_tick: None,
            audio_clock: None,
            last_audio_clock: None,
            last_tempo_step: None,
            last_tempo_decks: 0,
            last_phase_check: 0.,
            anchor: None,
            start_at: 0.,
            seconds: 0.,
            finished: false,
        })
    }

    pub fn start_at(&mut self, seconds: f64) -> Result<(), String> {
        let end = self.clips.iter().map(FlowClip::end).fold(0., f64::max);
        if !seconds.is_finite() || seconds < 0. || seconds >= end {
            return Err("Choose a point inside the Flow to play".into());
        }
        self.start_at = seconds;
        self.seconds = seconds;
        self.anchor = None;
        self.beat_position = seconds * self.tempo_map.base_bpm / 60.;
        self.last_tick = None;
        self.last_audio_clock = None;
        self.last_tempo_step = None;
        self.last_tempo_decks = 0;
        self.last_phase_check = seconds;
        self.automation_last.clear();
        self.automation_decks = 0;
        self.last_automation_sample = None;
        self.finished = false;
        for (clip, state) in self.clips.iter().zip(&mut self.state) {
            state.requested = false;
            state.started = false;
            state.ended = clip.end() <= seconds;
            state.aligned = false;
        }
        for script in &mut self.scripts {
            script.fired = false;
            script.last = None;
            script.last_decks = 0;
        }
        Ok(())
    }

    pub fn set_automation(&mut self, lanes: Vec<FlowAutomationLane>) {
        for old in self
            .automation
            .iter()
            .filter(|lane| !lane.points.is_empty())
        {
            if lanes.iter().any(|lane| {
                lane.deck == old.deck
                    && lane.parameter == old.parameter
                    && lane.slot == old.slot
                    && !lane.points.is_empty()
            }) {
                continue;
            }
            let deck = old.deck;
            match old.parameter.as_str() {
                "volume" | "mute" => {
                    if !self.automation_resets.iter().any(|command| matches!(command, FlowCommand::Script(Program::SetParam { param: Param::Volume, target: Target::Deck(target), .. }, _, _) if usize::from(*target) == deck)) {
                        if let Ok(program) = Program::set_param(deck, Param::Volume) {
                            self.automation_resets.push(FlowCommand::Script(program, 1., deck as u8));
                        }
                    }
                }
                "eq_low" | "eq_mid" | "eq_high" | "cfx" => {
                    let param = match old.parameter.as_str() {
                        "eq_low" => Param::Eq(EqBand::Low),
                        "eq_mid" => Param::Eq(EqBand::Mid),
                        "eq_high" => Param::Eq(EqBand::High),
                        _ => Param::ColourFx,
                    };
                    if let Ok(program) = Program::set_param(deck, param) {
                        self.automation_resets.push(FlowCommand::Script(program, 0., deck as u8));
                    }
                }
                "deck_fx" => {
                    let mut effect: djcraft_protocol::EffectState = serde_json::from_str(&old.effect_json).unwrap_or_default();
                    effect.enabled = false;
                    self.automation_resets.push(FlowCommand::Script(Program::SetEffect {
                        target: Target::Deck(deck as u8), slot: old.slot, effect,
                    }, 0., deck as u8));
                }
                _ => {}
            }
        }
        self.automation = lanes;
        self.automation_last.clear();
        self.automation_decks = 0;
        self.last_automation_sample = None;
    }

    /// Rebuild the last effect value before a seek. Timeline events before the
    /// cursor have already fired, but their on/off state must be restored.
    pub fn effects_at_start(&self) -> Vec<FlowCommand> {
        let mut latest = std::collections::BTreeMap::new();
        for script in &self.scripts {
            if script.at >= self.start_at {
                continue;
            }
            let Program::SetEffect {
                target,
                slot,
                effect,
            } = script.program
            else {
                continue;
            };
            let owner = self.clips[script.clip].lane;
            let lane = match target {
                Target::Active => Some(owner),
                Target::Deck(deck) => Some(deck as usize),
                _ => None,
            };
            if let Some(lane) = lane {
                latest.insert((lane, slot), effect);
            }
        }
        latest
            .into_iter()
            .map(|((lane, slot), effect)| {
                FlowCommand::Deck(lane, DeckAction::SetEffect { slot, effect })
            })
            .chain(self.automation.iter().filter_map(|lane| {
                if lane.parameter != "deck_fx" || lane.points.is_empty() {
                    return None;
                }
                let mut effect: djcraft_protocol::EffectState =
                    serde_json::from_str(&lane.effect_json).unwrap_or_default();
                let start = self
                    .clips
                    .iter()
                    .find(|clip| {
                        clip.lane == lane.deck
                            && clip.start <= self.seconds
                            && clip.end() > self.seconds
                    })
                    .map_or(0., |clip| clip.start * self.tempo_map.base_bpm / 60.);
                effect.enabled = lane.value_at_from(self.beat_position, start) >= 0.5;
                Some(FlowCommand::Deck(
                    lane.deck,
                    DeckAction::SetEffect {
                        slot: lane.slot,
                        effect,
                    },
                ))
            }))
            .collect()
    }

    pub fn tick_audio(&mut self, session: &SessionState, audio_seconds: f64) -> Vec<FlowCommand> {
        self.audio_clock = Some(audio_seconds);
        self.tick(session, Instant::now())
    }

    fn automation_commands(&mut self) -> Vec<FlowCommand> {
        let mut commands = std::mem::take(&mut self.automation_resets);
        if self.automation.is_empty() || self.anchor.is_none() {
            return commands;
        }
        let sample = self.audio_clock.unwrap_or(self.seconds).max(0.) * 60.;
        let sample = sample.floor() as u64;
        let active = self
            .clips
            .iter()
            .enumerate()
            .fold(0u8, |mask, (index, clip)| {
                if self.state[index].started && !self.state[index].ended {
                    mask | (1 << clip.lane)
                } else {
                    mask
                }
            });
        if self.last_automation_sample == Some(sample) && self.automation_decks == active {
            return commands;
        }
        if self.automation_decks != active {
            self.automation_last.clear();
        }
        self.automation_decks = active;
        self.last_automation_sample = Some(sample);
        for deck in 0..4 {
            if active & (1 << deck) == 0 {
                continue;
            }
            let start_beat = self
                .clips
                .iter()
                .enumerate()
                .find(|(index, clip)| {
                    clip.lane == deck && self.state[*index].started && !self.state[*index].ended
                })
                .map_or(0., |(_, clip)| clip.start * self.tempo_map.base_bpm / 60.);
            let mut volume = None;
            let mut mute = None;
            for lane in self
                .automation
                .iter()
                .filter(|lane| lane.deck == deck && !lane.points.is_empty())
            {
                let value = lane.value_at_from(self.beat_position, start_beat);
                if lane.parameter == "volume" {
                    volume = Some(value);
                    continue;
                }
                if lane.parameter == "mute" {
                    mute = Some(value);
                    continue;
                }
                let key = (deck, lane.parameter.clone(), lane.slot);
                let changed = self
                    .automation_last
                    .get(&key)
                    .is_none_or(|previous| (previous - value).abs() >= 0.0001);
                if !changed {
                    continue;
                }
                self.automation_last.insert(key, value);
                if lane.parameter == "deck_fx" {
                    let mut effect: djcraft_protocol::EffectState = serde_json::from_str(
                        &lane.effect_json,
                    )
                    .unwrap_or(djcraft_protocol::EffectState {
                        kind: djcraft_protocol::EffectKind::Echo,
                        ..Default::default()
                    });
                    effect.enabled = value >= 0.5;
                    commands.push(FlowCommand::Script(
                        Program::SetEffect {
                            target: Target::Deck(deck as u8),
                            slot: lane.slot,
                            effect,
                        },
                        value,
                        deck as u8,
                    ));
                } else {
                    let param = match lane.parameter.as_str() {
                        "eq_low" => Param::Eq(EqBand::Low),
                        "eq_mid" => Param::Eq(EqBand::Mid),
                        "eq_high" => Param::Eq(EqBand::High),
                        "cfx" => Param::ColourFx,
                        _ => continue,
                    };
                    if let Ok(program) = Program::set_param(deck, param) {
                        commands.push(FlowCommand::Script(program, value, deck as u8));
                    }
                }
            }
            if volume.is_some() || mute.is_some() {
                let combined = volume.unwrap_or(1.) * mute.unwrap_or(1.);
                let key = (deck, "output_level".to_string(), 0);
                if self
                    .automation_last
                    .get(&key)
                    .is_none_or(|previous| (previous - combined).abs() >= 0.0001)
                {
                    self.automation_last.insert(key, combined);
                    if let Ok(program) = Program::set_param(deck, Param::Volume) {
                        commands.push(FlowCommand::Script(
                            program,
                            combined.clamp(0., 1.).sqrt(),
                            deck as u8,
                        ));
                    }
                }
            }
        }
        commands
    }

    pub fn tick(&mut self, session: &SessionState, now: Instant) -> Vec<FlowCommand> {
        let mut commands = Vec::new();
        if self.finished {
            return commands;
        }
        if self.anchor.is_none() {
            let active = self.clips.iter().enumerate().filter(|(index, clip)| {
                !self.state[*index].ended
                    && clip.start <= self.start_at
                    && clip.end() > self.start_at
            });
            let all_ready = active.into_iter().all(|(index, clip)| {
                self.state[index].requested
                    && session
                        .decks
                        .get(clip.lane)
                        .is_some_and(|deck| ready_at(clip, deck, self.start_at))
            });
            if all_ready {
                self.anchor = Some(now);
                self.last_tick = Some(now);
            }
        }
        if self.anchor.is_some() {
            if let Some(previous) = self.last_tick.replace(now) {
                let dt = if let Some(audio_seconds) = self.audio_clock {
                    let earlier = self
                        .last_audio_clock
                        .replace(audio_seconds)
                        .unwrap_or(audio_seconds);
                    (audio_seconds - earlier).max(0.)
                } else {
                    now.duration_since(previous).as_secs_f64()
                };
                let from = self.tempo_map.bpm_at_beat(self.beat_position);
                let midpoint = self.beat_position + dt * from / 120.;
                let bpm = self.tempo_map.bpm_at_beat(midpoint);
                self.beat_position += dt * bpm / 60.;
            }
            self.seconds = self.beat_position * 60. / self.tempo_map.base_bpm;
        }
        for index in 0..self.clips.len() {
            let clip = &self.clips[index];
            let deck = clip.lane;
            let previous = self.clips[..index]
                .iter()
                .enumerate()
                .find(|(_, earlier)| continues_into(earlier, clip))
                .map(|(i, _)| i);
            let occupied = self.clips[..index]
                .iter()
                .enumerate()
                .any(|(i, earlier)| earlier.lane == deck && !self.state[i].ended);
            let continuing = previous.is_some_and(|i| self.state[i].started && self.state[i].ended);
            let state = &mut self.state[index];
            if state.ended {
                continue;
            }
            if continuing {
                state.requested = true;
                state.started = true;
                state.aligned = true;
            }
            if !state.requested && clip.start <= self.seconds + 10. && !occupied {
                commands.push(FlowCommand::Deck(
                    deck,
                    DeckAction::Load {
                        path: clip.track.path.to_string_lossy().into_owned(),
                    },
                ));
                // Bring the fader up while the deck is still silent. The
                // mixer's gain smoothing then finishes before the transient.
                commands.push(FlowCommand::Deck(deck, DeckAction::SetVolume { level: 1. }));
                state.requested = true;
            }
            let ready = session
                .decks
                .get(deck)
                .is_some_and(|player| ready_at(clip, player, self.seconds));
            if self.anchor.is_some()
                && state.requested
                && !state.started
                && ready
                && clip.start <= self.seconds + 0.05
            {
                let late = (self.seconds - clip.start).max(0.);
                commands.push(FlowCommand::Deck(deck, DeckAction::SetKeyLock { on: true }));
                let ratio = if clip.tempo_override {
                    clip.speed
                } else {
                    clip.speed * self.tempo_map.bpm_at_beat(self.beat_position)
                        / self.tempo_map.base_bpm
                };
                commands.push(FlowCommand::Deck(deck, DeckAction::SetTempo { ratio }));
                commands.push(FlowCommand::Deck(
                    deck,
                    DeckAction::SetKeyShift {
                        semitones: clip.key_shift as f32,
                    },
                ));
                commands.push(FlowCommand::Deck(
                    deck,
                    DeckAction::Seek {
                        seconds: clip.offset + late * clip.speed,
                    },
                ));
                commands.push(FlowCommand::Deck(deck, DeckAction::Play));
                state.started = true;
            }
            if state.started {
                if self.seconds >= clip.end() {
                    let continuing = self.clips[index + 1..]
                        .iter()
                        .any(|next| continues_into(clip, next));
                    if !continuing {
                        commands.push(FlowCommand::Deck(deck, DeckAction::SetVolume { level: 0. }));
                        commands.push(FlowCommand::Deck(deck, DeckAction::Pause));
                    }
                    state.ended = true;
                }
            }
        }
        for index in 0..self.clips.len() {
            if !self.state[index].started || self.state[index].ended || self.state[index].aligned {
                continue;
            }
            let clip = &self.clips[index];
            let Some(incoming) = session.decks.get(clip.lane) else {
                continue;
            };
            let reference =
                self.clips[..index]
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(other_index, other)| {
                        self.state[*other_index].started
                            && !self.state[*other_index].ended
                            && other.lane != clip.lane
                            && other.end() > self.seconds
                    });
            let Some((_, reference)) = reference else {
                continue;
            };
            let Some(reference_deck) = session.decks.get(reference.lane) else {
                continue;
            };
            if let Some(offset_seconds) =
                alignment_offset(reference, reference_deck, clip, incoming)
            {
                if offset_seconds.abs() >= 0.002 {
                    commands.push(FlowCommand::Deck(
                        clip.lane,
                        DeckAction::Sync {
                            ratio: incoming.tempo,
                            offset_seconds,
                        },
                    ));
                }
                self.state[index].aligned = true;
            }
        }
        if self.audio_clock.is_some() && self.seconds - self.last_phase_check >= 0.25 {
            self.last_phase_check = self.seconds;
            for (index, clip) in self.clips.iter().enumerate() {
                if !self.state[index].started || self.state[index].ended {
                    continue;
                }
                let Some(deck) = session.decks.get(clip.lane) else {
                    continue;
                };
                let Some(offset) = clock_phase_offset(clip, deck, self.seconds) else {
                    continue;
                };
                if offset.abs() > 0.25 {
                    commands.push(FlowCommand::Deck(
                        clip.lane,
                        DeckAction::Seek {
                            seconds: (deck.position_seconds + offset).max(0.),
                        },
                    ));
                } else if offset.abs() > 0.01 {
                    commands.push(FlowCommand::Deck(
                        clip.lane,
                        DeckAction::Sync {
                            ratio: deck.tempo,
                            offset_seconds: offset,
                        },
                    ));
                }
            }
        }
        for script in &mut self.scripts {
            if !self.state[script.clip].started
                || self.state[script.clip].ended
                || self.seconds < script.at
            {
                continue;
            }
            if script.from_current {
                let owner = &self.clips[script.clip];
                if let Some(deck) = session.decks.get(owner.lane).filter(|deck| {
                    deck.playing
                        && deck.path.as_deref().is_some_and(|path| {
                            path.eq_ignore_ascii_case(&owner.track.path.to_string_lossy())
                        })
                }) {
                    if let Some(source_bpm) = owner.grid.map(|grid| grid.bpm).or(owner.track.bpm) {
                        script.from = (source_bpm * deck.tempo) as f32;
                    }
                }
                script.duration = script.duration_beats * 60.
                    / ((f64::from(script.from) + f64::from(script.to)) / 2.);
                script.from_current = false;
            }
            if script.duration == 0. {
                if !script.fired {
                    if !matches!(script.program, Program::FlowTempo { .. }) {
                        commands.push(FlowCommand::Script(
                            script.program,
                            script.to,
                            self.clips[script.clip].lane as u8,
                        ));
                    }
                    script.fired = true;
                }
            } else {
                let progress = ((self.seconds - script.at) / script.duration).clamp(0., 1.) as f32;
                let value = script.from + (script.to - script.from) * progress;
                if let Program::FlowTempo { decks } = script.program {
                    let active = self
                        .clips
                        .iter()
                        .enumerate()
                        .filter(|(index, clip)| {
                            decks & (1 << clip.lane) != 0
                                && self.state[*index].started
                                && !self.state[*index].ended
                        })
                        .collect::<Vec<_>>();
                    let active_mask = active
                        .iter()
                        .fold(0u8, |mask, (_, clip)| mask | (1 << clip.lane));
                    if script
                        .last
                        .is_none_or(|last| (last - value).abs() >= 0.0001)
                        || script.last_decks != active_mask
                        || progress >= 1. && script.last != Some(script.to)
                    {
                        let target_bpm = f64::from(value);
                        for (_, clip) in active {
                            let original_bpm = clip
                                .grid
                                .map(|grid| grid.bpm)
                                .or(clip.track.bpm)
                                .unwrap_or(120.);
                            commands.push(FlowCommand::Deck(
                                clip.lane,
                                DeckAction::SetTempo {
                                    ratio: target_bpm / original_bpm,
                                },
                            ));
                        }
                        script.last = Some(value);
                        script.last_decks = active_mask;
                    }
                    continue;
                }
                if script.last.is_none_or(|last| {
                    (last - value).abs() >= 0.005 || progress >= 1. && last != script.to
                }) {
                    commands.push(FlowCommand::Script(
                        script.program,
                        value,
                        self.clips[script.clip].lane as u8,
                    ));
                    script.last = Some(value);
                }
            }
        }
        if self.anchor.is_some() && self.tempo_automated {
            let step = (self.beat_position * 8.).floor() as i64;
            let mask = self
                .clips
                .iter()
                .enumerate()
                .fold(0u8, |mask, (index, clip)| {
                    if self.state[index].started && !self.state[index].ended && !clip.tempo_override
                    {
                        mask | (1 << clip.lane)
                    } else {
                        mask
                    }
                });
            if self.last_tempo_step != Some(step) || self.last_tempo_decks != mask {
                let first = self.last_tempo_step.map_or(step, |previous| {
                    if mask != self.last_tempo_decks {
                        step
                    } else {
                        (previous + 1).max(step - 32)
                    }
                });
                for sample in first..=step {
                    let bpm = self.tempo_map.bpm_at_beat(sample as f64 / 8.);
                    for clip in self.clips.iter().enumerate().filter_map(|(index, clip)| {
                        (self.state[index].started
                            && !self.state[index].ended
                            && !clip.tempo_override)
                            .then_some(clip)
                    }) {
                        let ratio = clip.speed * bpm / self.tempo_map.base_bpm;
                        commands.push(FlowCommand::Script(
                            Program::SetTempoRatio {
                                target: Target::Deck(clip.lane as u8),
                            },
                            ratio as f32,
                            clip.lane as u8,
                        ));
                    }
                }
                self.last_tempo_step = Some(step);
                self.last_tempo_decks = mask;
            }
        }
        commands.extend(self.automation_commands());
        self.finished = self.state.iter().all(|state| state.ended);
        commands
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ClipState, FlowCommand, FlowRuntime, alignment_offset, apply_match_tempo_scripts,
        continues_into, source_beat_at, source_beat_time,
    };
    use djcraft_library::{FlowClip, FlowScript, SourceKind, TempoResult, Track};

    #[test]
    fn phase_error_is_measured_against_the_flow_clock() {
        let clip = clip(1, 1, 10., 120.);
        let mut deck = djcraft_protocol::DeckState::default();
        deck.path = Some(clip.track.path.to_string_lossy().into_owned());
        deck.playing = true;
        deck.position_seconds = 4.95;
        assert!((super::clock_phase_offset(&clip, &deck, 15.).unwrap() - 0.05).abs() < 0.0001);
    }

    #[test]
    fn seeking_reconstructs_the_last_echo_on_off_value() {
        let event = |at: f64, enabled: bool| super::ScriptState {
            program: djcraft_protocol::script::Program::compile(&format!(
                "set_effect(\"active\", 0, \"echo\", {}, 0.7, 0.5, 0.45, 0.75)",
                u8::from(enabled)
            ))
            .unwrap(),
            clip: 0,
            at,
            duration: 0.,
            duration_beats: 0.,
            from: 0.,
            from_current: false,
            to: 1.,
            fired: false,
            last: None,
            last_decks: 0,
        };
        let mut run = FlowRuntime {
            automation: Vec::new(),
            automation_last: std::collections::HashMap::new(),
            automation_resets: Vec::new(),
            automation_decks: 0,
            last_automation_sample: None,
            name: "Effects".into(),
            clips: vec![clip(1, 1, 0., 120.)],
            state: vec![ClipState {
                requested: false,
                started: false,
                ended: false,
                aligned: false,
            }],
            scripts: vec![event(10., true), event(15., false)],
            tempo_map: djcraft_library::FlowTempoMap::new(120., Vec::new()),
            tempo_automated: false,
            beat_position: 0.,
            last_tick: None,
            audio_clock: None,
            last_audio_clock: None,
            last_tempo_step: None,
            last_tempo_decks: 0,
            last_phase_check: 0.,
            anchor: None,
            start_at: 0.,
            seconds: 0.,
            finished: false,
        };
        run.start_at(12.).unwrap();
        assert!(
            matches!(run.effects_at_start().as_slice(), [FlowCommand::Deck(1, djcraft_protocol::DeckAction::SetEffect { effect, .. })] if effect.enabled)
        );
        run.start_at(20.).unwrap();
        assert!(
            matches!(run.effects_at_start().as_slice(), [FlowCommand::Deck(1, djcraft_protocol::DeckAction::SetEffect { effect, .. })] if !effect.enabled)
        );
    }

    #[test]
    fn flow_transport_advances_from_audio_frames_not_ui_time() {
        let now = std::time::Instant::now();
        let mut run = FlowRuntime {
            automation: Vec::new(),
            automation_last: std::collections::HashMap::new(),
            automation_resets: Vec::new(),
            automation_decks: 0,
            last_automation_sample: None,
            name: "Clock".into(),
            clips: vec![clip(1, 0, 0., 120.)],
            state: vec![ClipState {
                requested: true,
                started: true,
                ended: false,
                aligned: true,
            }],
            scripts: Vec::new(),
            tempo_map: djcraft_library::FlowTempoMap::new(120., Vec::new()),
            tempo_automated: false,
            beat_position: 0.,
            last_tick: Some(now),
            audio_clock: None,
            last_audio_clock: None,
            last_tempo_step: None,
            last_tempo_decks: 0,
            last_phase_check: 0.,
            anchor: Some(now),
            start_at: 0.,
            seconds: 0.,
            finished: false,
        };
        let session = djcraft_protocol::SessionState::default();
        run.tick_audio(&session, 10.);
        run.tick_audio(&session, 10.);
        assert_eq!(run.seconds, 0.);
        run.tick_audio(&session, 10.5);
        assert!((run.seconds - 0.5).abs() < 0.0001);
    }

    fn clip(id: i64, lane: usize, start: f64, bpm: f64) -> FlowClip {
        FlowClip {
            id,
            lane,
            start,
            offset: 0.,
            length: 100.,
            speed: 1.,
            tempo_override: false,
            key_shift: 0,
            grid: None,
            cues: Vec::new(),
            track: Track {
                modal_key: None,
                id,
                playlist_entry: None,
                source_id: 1,
                source_name: String::new(),
                source_kind: SourceKind::Folder,
                path: std::path::PathBuf::from(format!("track-{id}.wav")),
                title: String::new(),
                artist: String::new(),
                album: String::new(),
                genre: String::new(),
                duration_seconds: 100.,
                bpm: Some(bpm),
                key: None,
                camelot: None,
                energy: None,
                year: None,
                missing: false,
                added_at: 0,
            },
        }
    }

    #[test]
    fn flow_automation_samples_the_shared_clock_through_script_commands() {
        use djcraft_library::{FlowAutomationLane, FlowAutomationPoint, FlowTempoMap};
        use djcraft_protocol::script::{Param, Program};
        let mut clip = clip(99, 1, 0., 120.);
        let path =
            std::env::temp_dir().join(format!("flow-automation-test-{}.wav", std::process::id()));
        std::fs::write(&path, []).unwrap();
        clip.track.path = path.clone();
        let mut run = FlowRuntime::new(
            "test".into(),
            vec![clip],
            Vec::new(),
            FlowTempoMap::new(120., Vec::new()),
        )
        .unwrap();
        run.set_automation(vec![FlowAutomationLane {
            id: 1,
            flow_id: 1,
            deck: 1,
            parameter: "volume".into(),
            slot: 0,
            effect_json: String::new(),
            points: vec![
                FlowAutomationPoint {
                    id: 1,
                    lane_id: 1,
                    beat: 0.,
                    value: 1.,
                    step: false,
                    handle: None,
                },
                FlowAutomationPoint {
                    id: 2,
                    lane_id: 1,
                    beat: 8.,
                    value: 0.,
                    step: false,
                    handle: None,
                },
            ],
        }]);
        run.state[0].started = true;
        run.anchor = Some(std::time::Instant::now());
        run.beat_position = 4.;
        run.audio_clock = Some(1.);
        let commands = run.automation_commands();
        assert!(
            matches!(commands.as_slice(), [FlowCommand::Script(Program::SetParam { param: Param::Volume, .. }, value, 1)] if (*value - 0.5f32.sqrt()).abs() < 0.0001)
        );
        assert!(run.automation_commands().is_empty());
        run.audio_clock = Some(1.02);
        run.beat_position = 5.;
        assert_eq!(run.automation_commands().len(), 1);
        // Edits during a running sample take effect without restarting Flow.
        let mut edited = run.automation.clone();
        edited[0].points[1].beat = 5.;
        run.set_automation(edited);
        assert!(matches!(run.automation_commands().as_slice(),
            [FlowCommand::Script(Program::SetParam { param: Param::Volume, .. }, value, 1)] if *value == 0.));
        // Removing the lane restores the deck's unautomated volume.
        run.set_automation(Vec::new());
        assert!(matches!(run.automation_commands().as_slice(),
            [FlowCommand::Script(Program::SetParam { param: Param::Volume, .. }, value, 1)] if *value == 1.));
        run.set_automation(vec![
            FlowAutomationLane {
                id: 2,
                flow_id: 1,
                deck: 1,
                parameter: "eq_low".into(),
                slot: 0,
                effect_json: String::new(),
                points: vec![FlowAutomationPoint {
                    id: 3,
                    lane_id: 2,
                    beat: 0.,
                    value: -1.,
                    step: true,
                    handle: None,
                }],
            },
            FlowAutomationLane {
                id: 3,
                flow_id: 1,
                deck: 1,
                parameter: "deck_fx".into(),
                slot: 0,
                effect_json: serde_json::to_string(&djcraft_protocol::EffectState::default())
                    .unwrap(),
                points: vec![FlowAutomationPoint {
                    id: 4,
                    lane_id: 3,
                    beat: 0.,
                    value: 1.,
                    step: true,
                    handle: None,
                }],
            },
        ]);
        assert_eq!(run.automation_commands().len(), 2);
        run.set_automation(Vec::new());
        let resets = run.automation_commands();
        assert!(resets.iter().any(|command| matches!(command,
            FlowCommand::Script(Program::SetParam { param: Param::Eq(djcraft_protocol::script::EqBand::Low), .. }, value, 1) if *value == 0.)));
        assert!(resets.iter().any(|command| matches!(command,
            FlowCommand::Script(Program::SetEffect { effect, .. }, _, 1) if !effect.enabled)));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn slice_seam_keeps_deck_playing_without_reload() {
        let mut left = clip(1, 0, 0., 120.);
        left.length = 5.;
        let mut right = left.clone();
        right.id = 2;
        right.start = 5.;
        right.offset = 5.;
        right.length = 5.;
        assert!(continues_into(&left, &right));
        let now = std::time::Instant::now();
        let mut run = FlowRuntime {
            automation: Vec::new(),
            automation_last: std::collections::HashMap::new(),
            automation_resets: Vec::new(),
            automation_decks: 0,
            last_automation_sample: None,
            name: "Slice".into(),
            clips: vec![left, right],
            state: vec![
                ClipState {
                    requested: true,
                    started: true,
                    ended: false,
                    aligned: true,
                },
                ClipState {
                    requested: false,
                    started: false,
                    ended: false,
                    aligned: false,
                },
            ],
            scripts: Vec::new(),
            tempo_map: djcraft_library::FlowTempoMap::new(120., Vec::new()),
            tempo_automated: false,
            beat_position: 10.,
            last_tick: Some(now),
            audio_clock: None,
            last_audio_clock: None,
            last_tempo_step: None,
            last_tempo_decks: 0,
            last_phase_check: 0.,
            anchor: Some(now),
            start_at: 0.,
            seconds: 5.,
            finished: false,
        };
        let commands = run.tick(&djcraft_protocol::SessionState::default(), now);
        assert!(run.state[0].ended && run.state[1].started);
        assert!(!commands.iter().any(|command| matches!(
            command,
            FlowCommand::Deck(
                _,
                djcraft_protocol::DeckAction::Load { .. }
                    | djcraft_protocol::DeckAction::Pause
                    | djcraft_protocol::DeckAction::SetVolume { .. }
            )
        )));
    }

    #[test]
    fn beat_zero_match_scales_kicks_and_ripples_later_clips() {
        let mut clips = vec![
            clip(1, 0, 0., 130.),
            clip(2, 1, 80., 140.),
            clip(3, 0, 160., 125.),
        ];
        let script = FlowScript {
            id: 1,
            flow_id: 1,
            clip_id: 2,
            beat_offset: 0.,
            duration_beats: 0.,
            program: "do_action(\"B\", \"match_tempo\")".into(),
            from_value: 0.,
            to_value: 1.,
        };
        apply_match_tempo_scripts(&mut clips, &[script.clone()]).unwrap();
        assert!((clips[1].bpm().unwrap() - 130.).abs() < 1e-9);
        assert!((clips[1].duration() - 100. * 140. / 130.).abs() < 1e-9);
        assert!((clips[2].start - (160. + clips[1].duration() - 100.)).abs() < 1e-9);
        let mut invalid = script;
        invalid.beat_offset = 8.;
        assert!(apply_match_tempo_scripts(&mut clips, &[invalid]).is_err());
    }

    #[test]
    fn playback_alignment_preserves_the_planned_clip_offset() {
        let first = clip(1, 0, 0., 130.);
        let second = clip(2, 1, 80., 140.);
        let mut a = djcraft_protocol::DeckState::default();
        a.path = Some(first.track.path.to_string_lossy().into_owned());
        a.playing = true;
        a.position_seconds = 90.;
        let mut b = djcraft_protocol::DeckState::default();
        b.path = Some(second.track.path.to_string_lossy().into_owned());
        b.playing = true;
        b.position_seconds = 10.02;
        b.tempo = 1.;
        assert!((alignment_offset(&first, &a, &second, &b).unwrap() + 0.02).abs() < 1e-9);
        b.position_seconds = 10.;
        assert_eq!(alignment_offset(&first, &a, &second, &b), Some(0.));
    }

    #[test]
    fn script_beats_follow_source_grid_after_trim_and_stretch() {
        let mut selected = clip(2, 1, 80., 120.);
        selected.offset = 8.25;
        selected.speed = 1.25;
        selected.grid = Some(TempoResult {
            bpm: 120.,
            first_beat_seconds: 0.25,
            downbeat: 0,
            confidence: 1.,
        });
        assert_eq!(source_beat_at(&selected, selected.offset), Some(16.));
        assert_eq!(source_beat_time(&selected, 16.), Some(8.25));
        assert_eq!(source_beat_time(&selected, 20.), Some(10.25));
        // Four source beats take 1.6 seconds at 1.25x, from this clip's start.
        assert_eq!(
            (source_beat_time(&selected, 20.).unwrap() - selected.offset) / selected.speed,
            1.6
        );
    }

    #[test]
    fn preview_from_an_overlap_loads_both_active_decks() {
        let clips = vec![clip(1, 0, 0., 130.), clip(2, 1, 80., 140.)];
        let state = clips
            .iter()
            .map(|_| ClipState {
                requested: false,
                started: false,
                ended: false,
                aligned: false,
            })
            .collect();
        let mut run = FlowRuntime {
            automation: Vec::new(),
            automation_last: std::collections::HashMap::new(),
            automation_resets: Vec::new(),
            automation_decks: 0,
            last_automation_sample: None,
            name: "Preview".into(),
            clips,
            state,
            scripts: Vec::new(),
            tempo_map: djcraft_library::FlowTempoMap::new(120., Vec::new()),
            tempo_automated: false,
            beat_position: 0.,
            last_tick: None,
            audio_clock: None,
            last_audio_clock: None,
            last_tempo_step: None,
            last_tempo_decks: 0,
            last_phase_check: 0.,
            anchor: None,
            start_at: 0.,
            seconds: 0.,
            finished: false,
        };
        run.start_at(90.).unwrap();
        let commands = run.tick(
            &djcraft_protocol::SessionState::default(),
            std::time::Instant::now(),
        );
        assert_eq!(commands.iter().filter(|command| matches!(
            command,
            FlowCommand::Deck(_, djcraft_protocol::DeckAction::SetVolume { level }) if *level == 1.
        )).count(), 2, "faders reach full level while decks load");
        let loaded = commands
            .into_iter()
            .filter_map(|command| match command {
                FlowCommand::Deck(deck, djcraft_protocol::DeckAction::Load { .. }) => Some(deck),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(loaded, vec![0, 1]);
        assert_eq!(run.seconds, 90.);
        assert!(
            run.anchor.is_none(),
            "preview waits for both tracks to load"
        );

        let mut session = djcraft_protocol::SessionState::default();
        session.decks = vec![djcraft_protocol::DeckState::default(); 4];
        for (lane, clip) in run.clips.iter().enumerate() {
            session.decks[lane].path = Some(clip.track.path.to_string_lossy().into_owned());
            session.decks[lane].track = Some(djcraft_protocol::TrackInfo {
                title: String::new(),
                duration_seconds: 100.,
                loaded_seconds: 2.,
                fully_loaded: false,
            });
        }
        let commands = run.tick(&session, std::time::Instant::now());
        assert!(commands.is_empty());
        assert!(
            run.anchor.is_none(),
            "an opened track cannot seek beyond decoded audio"
        );
        session.decks[0].track.as_mut().unwrap().loaded_seconds = 91.;
        session.decks[1].track.as_mut().unwrap().loaded_seconds = 11.;
        let commands = run.tick(&session, std::time::Instant::now());
        assert!(!commands.iter().any(|command| matches!(
            command,
            FlowCommand::Deck(_, djcraft_protocol::DeckAction::SetVolume { level }) if *level == 1.
        )), "the fader must not rise on the first audible buffer");
        let seeks = commands
            .into_iter()
            .filter_map(|command| match command {
                FlowCommand::Deck(deck, djcraft_protocol::DeckAction::Seek { seconds }) => {
                    Some((deck, seconds))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(seeks.len(), 2);
        assert_eq!(seeks[0].0, 0);
        assert_eq!(seeks[1].0, 1);
        assert!((seeks[0].1 - 90.).abs() < 0.01);
        assert!((seeks[1].1 - 10.).abs() < 0.01);
        assert!(run.anchor.is_some());
    }

    #[test]
    fn master_tempo_lane_samples_through_fcscript_on_eighth_beats() {
        use djcraft_library::FlowTempoPoint;
        let now = std::time::Instant::now();
        let mut run = FlowRuntime {
            automation: Vec::new(),
            automation_last: std::collections::HashMap::new(),
            automation_resets: Vec::new(),
            automation_decks: 0,
            last_automation_sample: None,
            name: "Tempo".into(),
            clips: vec![clip(1, 0, 0., 120.)],
            state: vec![ClipState {
                requested: true,
                started: true,
                ended: false,
                aligned: true,
            }],
            scripts: Vec::new(),
            tempo_map: djcraft_library::FlowTempoMap::new(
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
            ),
            tempo_automated: true,
            beat_position: 0.,
            last_tick: Some(now),
            audio_clock: None,
            last_audio_clock: None,
            last_tempo_step: Some(0),
            last_tempo_decks: 1,
            last_phase_check: 0.,
            anchor: Some(now),
            start_at: 0.,
            seconds: 0.,
            finished: false,
        };
        let commands = run.tick(
            &djcraft_protocol::SessionState::default(),
            now + std::time::Duration::from_millis(100),
        );
        assert!(commands.iter().any(|command| matches!(command,
            FlowCommand::Script(djcraft_protocol::script::Program::SetTempoRatio { .. }, ratio, 0)
                if *ratio > 1.0)));
    }

    #[test]
    fn linked_tempo_ramp_keeps_overlapping_decks_at_one_bpm() {
        let mut clips = vec![clip(1, 0, 0., 130.), clip(2, 1, 80., 140.)];
        for clip in &mut clips {
            let path = std::env::temp_dir().join(format!(
                "djcraft-flow-ramp-{}-{}.wav",
                std::process::id(),
                clip.id
            ));
            std::fs::write(&path, []).unwrap();
            clip.track.path = path;
        }
        let scripts = vec![
            FlowScript {
                id: 1,
                flow_id: 1,
                clip_id: 2,
                beat_offset: 0.,
                duration_beats: 0.,
                program: "do_action(\"B\", \"match_tempo\")".into(),
                from_value: 0.,
                to_value: 1.,
            },
            FlowScript {
                id: 2,
                flow_id: 1,
                clip_id: 2,
                beat_offset: 0.,
                duration_beats: 8.,
                program: "ramp_tempo([\"A\", \"B\"], $value)".into(),
                from_value: -1.,
                to_value: 137.,
            },
        ];
        let mut run = FlowRuntime::new(
            "Ramp".into(),
            clips,
            scripts,
            djcraft_library::FlowTempoMap::new(120., Vec::new()),
        )
        .unwrap();
        assert!((run.clips[1].speed - 130. / 140.).abs() < 1e-9);
        assert_eq!(run.scripts[0].from, 130.);
        assert!((run.scripts[0].duration - 8. * 60. / 133.5).abs() < 0.001);
        run.start_at(80.).unwrap();
        for state in &mut run.state {
            state.requested = true;
            state.started = true;
        }
        let now = std::time::Instant::now();
        run.anchor = Some(now);
        run.last_tick = Some(now);
        let halfway = now + std::time::Duration::from_secs_f64(4. * 60. / 133.5);
        let commands = run.tick(&djcraft_protocol::SessionState::default(), halfway);
        let ratios = commands
            .into_iter()
            .filter_map(|command| match command {
                FlowCommand::Deck(deck, djcraft_protocol::DeckAction::SetTempo { ratio }) => {
                    Some((deck, ratio))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(ratios.len(), 2);
        assert_eq!(ratios[0].0, 0);
        assert_eq!(ratios[1].0, 1);
        assert!((130. * ratios[0].1 - 133.5).abs() < 0.01);
        assert!((140. * ratios[1].1 - 133.5).abs() < 0.01);
        for clip in &run.clips {
            std::fs::remove_file(&clip.track.path).unwrap();
        }
    }
}
