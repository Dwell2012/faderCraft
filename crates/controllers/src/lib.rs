//! User-owned controller mappings. All processing happens on the control thread.
//! The bridge produces protocol actions; the host must apply them under its Role.
use djcraft_protocol::script::{ControlSource, ParamDomain, Program};
use djcraft_protocol::{Action, BeatFxTarget, DeckAction, EffectKind, MixerAction, SessionState};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::Instant;

mod jog;
pub use jog::JogConfig;

#[cfg(feature = "native")]
pub mod native;

pub const PROFILE_VERSION: u32 = 1;

/// Client intents resolved using the desktop's existing cue/grid/selection
/// logic. Hosts must turn these into normal protocol Actions under their Role.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum HostCommand {
    Browser {
        action: djcraft_protocol::BrowserAction,
    },
    BrowserZoom {
        steps: i32,
    },
    Browse {
        steps: i32,
    },
    BrowseBack,
    LoadSelected {
        deck: u8,
    },
    Sync {
        deck: u8,
    },
    MatchTempo {
        deck: u8,
    },
    Cue {
        deck: u8,
        pressed: bool,
    },
    SelectDeck {
        deck: u8,
    },
    ReleaseDeckSelect {
        deck: u8,
    },
    SetSyncMaster {
        deck: u8,
    },
    KeySync {
        deck: u8,
    },
    KeyReset {
        deck: u8,
    },
    TapBpm {
        deck: u8,
    },
    TrackStart {
        deck: u8,
    },
    DualDeckToggle {
        deck: u8,
    },
    ToggleHeadphoneCue {
        deck: u8,
    },
    ToggleSlip {
        deck: u8,
    },
    ToggleVinyl {
        deck: u8,
    },
    Stutter {
        deck: u8,
    },
    AutoLoop {
        deck: u8,
        beats: u8,
    },
    LoopButton {
        deck: u8,
        button: LoopButton,
    },
    LoopPad {
        deck: u8,
        pad: u8,
        alternate: bool,
    },
    SamplePad {
        deck: u8,
        slot: u8,
        stop: bool,
    },
    PerformancePad {
        deck: u8,
        mode: PadMode,
        pad: u8,
        alternate: bool,
    },
    ReleasePerformancePad {
        deck: u8,
    },
}
pub use djcraft_protocol::LoopButton;

fn script_host_command(deck: u8, action: djcraft_protocol::HostAction) -> Option<HostCommand> {
    use djcraft_protocol::HostAction;
    match action {
        HostAction::Browser { action } => Some(HostCommand::Browser { action }),
        HostAction::PadMode { .. } => None,
        HostAction::PerformancePad {
            mode,
            pad,
            alternate,
        } => Some(HostCommand::PerformancePad {
            deck,
            mode,
            pad,
            alternate,
        }),
        HostAction::ReleasePerformancePad => Some(HostCommand::ReleasePerformancePad { deck }),
        HostAction::SamplePad { slot, stop } => Some(HostCommand::SamplePad { deck, slot, stop }),
        HostAction::LoopButton { button } => Some(HostCommand::LoopButton { deck, button }),
        HostAction::Cue { pressed } => Some(HostCommand::Cue { deck, pressed }),
        HostAction::Sync => Some(HostCommand::Sync { deck }),
        HostAction::MatchTempo => Some(HostCommand::MatchTempo { deck }),
        HostAction::SelectDeck => Some(HostCommand::SelectDeck { deck }),
        HostAction::ReleaseDeckSelect => Some(HostCommand::ReleaseDeckSelect { deck }),
        HostAction::SetSyncMaster => Some(HostCommand::SetSyncMaster { deck }),
        HostAction::KeySync => Some(HostCommand::KeySync { deck }),
        HostAction::KeyReset => Some(HostCommand::KeyReset { deck }),
        HostAction::TapBpm => Some(HostCommand::TapBpm { deck }),
        HostAction::TrackStart => Some(HostCommand::TrackStart { deck }),
        HostAction::DualDeckToggle => Some(HostCommand::DualDeckToggle { deck }),
        HostAction::ToggleVinyl => Some(HostCommand::ToggleVinyl { deck }),
        HostAction::LoadSelected => Some(HostCommand::LoadSelected { deck }),
    }
}

impl HostCommand {
    pub fn deck(&self) -> u8 {
        match *self {
            Self::Browse { .. }
            | Self::BrowseBack
            | Self::Browser { .. }
            | Self::BrowserZoom { .. } => 0,
            Self::LoadSelected { deck } => deck,
            Self::Sync { deck }
            | Self::MatchTempo { deck }
            | Self::Cue { deck, .. }
            | Self::SelectDeck { deck }
            | Self::ReleaseDeckSelect { deck }
            | Self::SetSyncMaster { deck }
            | Self::KeySync { deck }
            | Self::KeyReset { deck }
            | Self::TapBpm { deck }
            | Self::TrackStart { deck }
            | Self::DualDeckToggle { deck }
            | Self::ToggleHeadphoneCue { deck }
            | Self::ToggleSlip { deck }
            | Self::ToggleVinyl { deck }
            | Self::Stutter { deck }
            | Self::AutoLoop { deck, .. }
            | Self::LoopButton { deck, .. }
            | Self::LoopPad { deck, .. }
            | Self::SamplePad { deck, .. }
            | Self::PerformancePad { deck, .. }
            | Self::ReleasePerformancePad { deck } => deck,
        }
    }
}

/// Zero-based MIDI channel and controller/note number. Note-off and zero-velocity
/// note-on share one source, so learning cannot lose a button's release.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Source {
    Note {
        channel: u8,
        number: u8,
    },
    Cc {
        channel: u8,
        number: u8,
    },
    /// One physical 14-bit control carried by two 7-bit CC messages.
    Cc14 {
        channel: u8,
        msb: u8,
        lsb: u8,
    },
    PitchBend {
        channel: u8,
    },
}

impl Source {
    fn valid(self) -> bool {
        match self {
            Self::Note { channel, number } | Self::Cc { channel, number } => {
                channel < 16 && number < 128
            }
            Self::Cc14 { channel, msb, lsb } => {
                channel < 16 && msb < 128 && lsb < 128 && msb != lsb
            }
            Self::PitchBend { channel } => channel < 16,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Event {
    pub source: Source,
    pub value: u16,
}

impl Event {
    /// Parse one complete MIDI 1 channel message. Ignore system traffic,
    /// unsupported messages and malformed data (including stray status bytes).
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let [status, a, b] = *bytes else { return None };
        if a > 127 || b > 127 {
            return None;
        }
        let channel = status & 15;
        let (source, value) = match status & 0xf0 {
            0x80 => (Source::Note { channel, number: a }, 0),
            0x90 => (Source::Note { channel, number: a }, u16::from(b)),
            0xb0 => (Source::Cc { channel, number: a }, u16::from(b)),
            0xe0 => (
                Source::PitchBend { channel },
                u16::from(a) | (u16::from(b) << 7),
            ),
            _ => return None,
        };
        Some(Self { source, value })
    }

    /// Capture only actuated controls, not button releases.
    pub fn learn(self) -> Option<Source> {
        if matches!(self.source, Source::Note { .. }) && self.value == 0 {
            None
        } else {
            Some(self.source)
        }
    }
}

/// A discoverable, typed catalogue for continuous controls. Fixed Action bindings
/// below expose all other protocol operations without adding controller-specific
/// branches to the engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "control", rename_all = "snake_case")]
pub enum Parameter {
    RangedTempo {
        deck: u8,
    },
    Volume {
        deck: u8,
    },
    Tempo {
        deck: u8,
    },
    Trim {
        deck: u8,
    },
    Eq {
        deck: u8,
        band: u8,
    },
    /// The first UI effect control: Filter cutoff, otherwise wet/dry Mix.
    EffectParameter {
        deck: u8,
        slot: u8,
    },
    ColourFx {
        deck: u8,
    },
    Master,
    Crossfader,
    Sampler,
    HeadphoneGain,
    HeadphoneMix,
}

impl Parameter {
    pub fn value(self, state: &SessionState) -> Option<f64> {
        let deck = |id: u8| state.decks.get(usize::from(id));
        Some(match self {
            Self::Volume { deck: id } => f64::from(deck(id)?.volume),
            Self::Tempo { deck: id } | Self::RangedTempo { deck: id } => deck(id)?.tempo,
            Self::Trim { deck: id } => f64::from(deck(id)?.trim_db),
            Self::Eq { deck: id, band } => f64::from(*deck(id)?.eq.get(usize::from(band))?),
            Self::EffectParameter { deck: id, slot } => {
                let effect = deck(id)?.effects.get(usize::from(slot))?;
                f64::from(if effect.kind == djcraft_protocol::EffectKind::Filter {
                    effect.parameter
                } else {
                    effect.amount
                })
            }
            Self::ColourFx { deck: id } => f64::from(deck(id)?.colour_fx.position),
            Self::Master => f64::from(state.master_gain),
            Self::Crossfader => f64::from(state.crossfader),
            Self::Sampler => f64::from(state.sampler_gain),
            Self::HeadphoneGain => f64::from(state.monitor.gain),
            Self::HeadphoneMix => f64::from(state.monitor.mix),
        })
    }

    fn action(self, value: f64, state: &SessionState) -> Action {
        let v = value as f32;
        let (deck, action) = match self {
            Self::Volume { deck } => (deck, DeckAction::SetVolume { level: v }),
            Self::Tempo { deck } | Self::RangedTempo { deck } => {
                (deck, DeckAction::SetTempo { ratio: value })
            }
            Self::Trim { deck } => (deck, DeckAction::SetTrim { db: v }),
            Self::Eq { deck, band } => (deck, DeckAction::SetEq { band, gain: v }),
            Self::EffectParameter { deck, slot } => {
                let mut effect = state.decks[usize::from(deck)].effects[usize::from(slot)];
                if effect.kind == djcraft_protocol::EffectKind::Filter {
                    effect.parameter = v;
                    effect.amount = 1.;
                } else {
                    effect.amount = v;
                }
                (deck, DeckAction::SetEffect { slot, effect })
            }
            Self::ColourFx { deck } => {
                let mut state = state.decks[usize::from(deck)].colour_fx;
                state.position = v;
                state.enabled = true;
                (deck, DeckAction::SetColourFx { state })
            }
            other => {
                return Action::Mixer {
                    action: match other {
                        Self::Master => MixerAction::SetMasterGain { level: v },
                        Self::Crossfader => MixerAction::SetCrossfader { position: v },
                        Self::Sampler => MixerAction::SetSamplerGain { level: v },
                        Self::HeadphoneGain | Self::HeadphoneMix => {
                            let mut monitor = state.monitor;
                            if other == Self::HeadphoneGain {
                                monitor.gain = v;
                            } else {
                                monitor.mix = v;
                            }
                            MixerAction::SetMonitor { monitor }
                        }
                        _ => unreachable!(),
                    },
                };
            }
        };
        Action::Deck { deck, action }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Encoding {
    Absolute,
    /// 1..63 positive; 65..127 negative; 0 and 64 neutral (Numark).
    TwosComplement,
    /// 64 is neutral (RX3).
    Offset64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Binding {
    BeatFx {
        #[serde(flatten)]
        control: BeatFxControl,
    },
    /// Compile once at profile load; execute on a note press or every absolute
    /// CC/pitch-bend value. A note release can run a separate program.
    Script {
        program: String,
        #[serde(default)]
        release: Option<String>,
    },
    ToggleMasterCue,
    ToggleColourFxBypass,
    ToggleColourFx {
        deck: u8,
    },
    EffectBeats {
        deck: u8,
        encoding: Encoding,
    },
    CycleTempoRange {
        deck: u8,
    },
    Browse {
        encoding: Encoding,
    },
    BrowserZoom {
        encoding: Encoding,
    },
    BrowserLed {
        folders: bool,
    },
    Led {
        feedback: LedFeedback,
    },
    HotCueDeleteMode {
        deck: u8,
    },
    PadMode {
        deck: u8,
        mode: PadMode,
    },
    ToggleEffect {
        deck: u8,
        slot: u8,
    },
    HostButton {
        press: HostCommand,
        release: Option<HostCommand>,
        #[serde(default)]
        led: Option<Source>,
    },
    /// A held pitch bend, expressed as small timed phase nudges. It never
    /// rewrites the tempo fader, so no stale tempo is restored on release.
    Bend {
        deck: u8,
        forward: bool,
        amount: f64,
    },
    /// Set an empty cue at the current playhead; otherwise recall and play it.
    HotCue {
        deck: u8,
        slot: u8,
    },
    /// Delete one saved cue directly, for controllers with shifted pad notes.
    HotCueDelete {
        deck: u8,
        slot: u8,
    },
    Jog {
        config: JogConfig,
    },
    /// Press and release may each dispatch a different protocol action.
    Button {
        press: Action,
        release: Option<Action>,
    },
    TogglePlay {
        deck: u8,
    },
    ToggleKeyLock {
        deck: u8,
    },
    /// min/max are engine units and may be reversed to invert an axis.
    /// step is in engine units per relative tick. Pickup is absolute-only.
    Parameter {
        parameter: Parameter,
        min: f64,
        max: f64,
        /// Optional exact engine value at raw MIDI centre (64 or 8192).
        #[serde(default)]
        center: Option<f64>,
        encoding: Encoding,
        step: f64,
        pickup: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "control", rename_all = "snake_case")]
pub enum BeatFxControl {
    Select { kind: Option<EffectKind> },
    Target { target: BeatFxTarget },
    Toggle,
    Depth,
    Step { forward: bool },
}

// Beat choices supported by the engine, paired with the GRV6 indicator values.
const BEAT_FX_DIVISIONS: [(f32, u8); 9] = [
    (0.25, 3),
    (0.5, 4),
    (0.75, 0x21),
    (1., 5),
    (2., 6),
    (4., 7),
    (8., 8),
    (16., 9),
    (32., 10),
];

fn beat_fx_division(beats: f32) -> usize {
    BEAT_FX_DIVISIONS
        .iter()
        .position(|(value, _)| *value >= beats)
        .unwrap_or(BEAT_FX_DIVISIONS.len() - 1)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Mapping {
    pub id: String,
    /// Exact input port name: identical CCs on other devices cannot interfere.
    pub port: String,
    pub source: Source,
    /// Same-port held notes, for Shift layers. Empty means unconditional.
    #[serde(default)]
    pub modifiers: Vec<Modifier>,
    pub binding: Binding,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Modifier {
    pub source: Source,
    pub pressed: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LedFeedback {
    ChannelMeter { deck: u8 },
    PadMode { deck: u8, mode: PadMode },
    KeyLock { deck: u8 },
    RhythmShift { deck: u8 },
    Sync { deck: u8 },
    Slip { deck: u8 },
    Loaded { deck: u8 },
    HeadphoneCue { deck: u8 },
    MasterCue,
    ColourFxMaster,
    ColourFx { deck: u8 },
    Pressed { deck: u8 },
    LoopIn { deck: u8 },
    Playing { deck: u8 },
    Cue { deck: u8 },
    PitchCenter { deck: u8 },
    Loop { deck: u8 },
    Quantize { deck: u8 },
    Stem { deck: u8, slot: u8 },
    StemPreset { deck: u8, slot: u8 },
    HotCue { deck: u8, slot: u8 },
    Sample { deck: u8, slot: u8 },
    Effect { deck: u8, slot: u8 },
}

fn channel_meter(peak: f32) -> u8 {
    match 20. * peak.log10() {
        db if db >= 0. => 0x77,
        db if db >= -6. => 0x65,
        db if db >= -12. => 0x57,
        db if db >= -24. => 0x41,
        db if db >= -36. => 0x26,
        _ => 0,
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub version: u32,
    pub name: String,
    pub mappings: Vec<Mapping>,
}

impl Profile {
    pub fn from_json(json: &str) -> Result<Self, String> {
        let profile: Self = serde_json::from_str(json).map_err(|e| e.to_string())?;
        profile.validate()?;
        Ok(profile)
    }

    pub fn to_json(&self) -> Result<String, String> {
        self.validate()?;
        serde_json::to_string_pretty(self).map_err(|e| e.to_string())
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.version != PROFILE_VERSION {
            return Err("unsupported controller profile version".into());
        }
        let mut ids = std::collections::BTreeSet::new();
        for m in &self.mappings {
            if m.id.is_empty() || m.port.is_empty() || !ids.insert(&m.id) {
                return Err(
                    "mapping IDs must be unique and nonempty; ports must be nonempty".into(),
                );
            }
            let valid_source = match m.source {
                Source::Note { channel, number } | Source::Cc { channel, number } => {
                    channel < 16 && number < 128
                }
                Source::Cc14 { channel, msb, lsb } => {
                    channel < 16 && msb < 128 && lsb < 128 && msb != lsb
                }
                Source::PitchBend { channel } => channel < 16,
            };
            if let Binding::BeatFx { control } = m.binding {
                let source_matches = match control {
                    BeatFxControl::Depth => matches!(m.source, Source::Cc14 { .. }),
                    _ => matches!(m.source, Source::Note { .. }),
                };
                if !source_matches
                    || matches!(control, BeatFxControl::Target { target: BeatFxTarget::Deck(deck) } if usize::from(deck) >= djcraft_protocol::DECKS)
                {
                    return Err(format!("{}: invalid Beat FX source or target", m.id));
                }
            }
            if let Binding::Script { program, release } = &m.binding {
                let compiled =
                    Program::compile(program).map_err(|error| format!("{}: {error}", m.id))?;
                if compiled.uses_relative_target()
                    || matches!(m.source, Source::Cc14 { .. } | Source::PitchBend { .. })
                        && (!compiled.is_parameter() || release.is_some())
                    || matches!(m.source, Source::Cc { .. })
                        && !(compiled.is_parameter()
                            || matches!(compiled, Program::DoAction { .. }))
                    || matches!(m.source, Source::Cc { .. })
                        && compiled.is_parameter()
                        && release.is_some()
                {
                    return Err(format!("{}: invalid script source or target", m.id));
                }
                if let Some(release) = release {
                    let release = Program::compile(release)
                        .map_err(|error| format!("{} release: {error}", m.id))?;
                    if release.uses_relative_target()
                        || !matches!(m.source, Source::Note { .. } | Source::Cc { .. })
                        || !matches!(compiled, Program::DoAction { .. })
                    {
                        return Err(format!("{}: invalid script release", m.id));
                    }
                }
            }
            if matches!(
                m.binding,
                Binding::Browse {
                    encoding: Encoding::Absolute
                } | Binding::BrowserZoom {
                    encoding: Encoding::Absolute
                }
            ) || matches!(
                m.binding,
                Binding::Browse { .. } | Binding::BrowserZoom { .. }
            ) && !matches!(m.source, Source::Cc { .. })
                || matches!(m.binding, Binding::BrowserLed { .. })
                    && !matches!(m.source, Source::Note { .. })
            {
                return Err(format!("{}: invalid browser source/encoding", m.id));
            }
            if let Binding::Led { feedback } = &m.binding {
                let valid_slot = match feedback {
                    LedFeedback::HotCue { slot, .. } => {
                        usize::from(*slot) < djcraft_protocol::HOT_CUES
                    }
                    LedFeedback::Stem { deck, slot } => {
                        usize::from(*deck) < djcraft_protocol::DECKS && *slot < 4
                    }
                    LedFeedback::Sample { slot, .. } => *slot < 16,
                    LedFeedback::StemPreset { slot, .. } => (4..8).contains(slot),
                    LedFeedback::Effect { slot, .. } => {
                        usize::from(*slot) < djcraft_protocol::EFFECT_SLOTS
                    }
                    _ => true,
                };
                let valid_address = match feedback {
                    LedFeedback::ChannelMeter { deck } => {
                        usize::from(*deck) < djcraft_protocol::DECKS
                            && matches!(m.source, Source::Cc { .. })
                    }
                    _ => matches!(m.source, Source::Note { .. }),
                };
                if !valid_address || !valid_slot || !m.modifiers.is_empty() {
                    return Err(format!("{}: invalid LED address, slot or modifiers", m.id));
                }
            }
            if let Binding::PadMode { deck, .. } = m.binding
                && (usize::from(deck) >= djcraft_protocol::DECKS
                    || !matches!(m.source, Source::Note { .. }))
            {
                return Err(format!("{}: pad mode requires a valid deck and note", m.id));
            }
            if !valid_source
                || m.modifiers
                    .iter()
                    .any(|v| !v.source.valid() || !matches!(v.source, Source::Note { .. }))
            {
                return Err(format!("{}: invalid MIDI address", m.id));
            }
            if let Binding::HostButton {
                press,
                led: Some(led),
                ..
            } = &m.binding
                && (!led.valid()
                    || !matches!(led, Source::Note { .. })
                    || !matches!(
                        press,
                        HostCommand::SelectDeck { .. } | HostCommand::ToggleHeadphoneCue { .. }
                    ))
            {
                return Err(format!(
                    "{}: LED requires a note and deck selection or headphone cue command",
                    m.id
                ));
            }
            if matches!(m.binding, Binding::CycleTempoRange { .. })
                && !matches!(m.source, Source::Note { .. })
            {
                return Err(format!("{}: range cycle requires a note", m.id));
            }
            if let Binding::EffectBeats { deck, encoding } = m.binding
                && (usize::from(deck) >= djcraft_protocol::DECKS
                    || encoding == Encoding::Absolute
                    || !matches!(m.source, Source::Cc { .. }))
            {
                return Err(format!(
                    "{}: effect beats requires a valid deck and relative CC",
                    m.id
                ));
            }
            if let Binding::ToggleEffect { slot, .. } = m.binding
                && (usize::from(slot) >= djcraft_protocol::EFFECT_SLOTS
                    || !matches!(m.source, Source::Note { .. }))
            {
                return Err(format!(
                    "{}: effect requires a valid slot and note source",
                    m.id
                ));
            }
            if let Binding::HostButton { press, release, .. } = &m.binding {
                for command in std::iter::once(press).chain(release.iter()) {
                    if matches!(command, HostCommand::LoopPad { pad, .. } if *pad >= 4)
                        || matches!(command, HostCommand::AutoLoop { beats, .. } if ![1,2,4,16].contains(beats))
                        || matches!(command, HostCommand::SamplePad { slot, .. } if *slot >= 16)
                        || matches!(command, HostCommand::PerformancePad { mode, pad, .. }
                            if *pad >= 8 || !matches!(mode, PadMode::Stems | PadMode::BeatJump | PadMode::Keyboard | PadMode::BeatLoop | PadMode::KeyShift))
                    {
                        return Err(format!("{}: invalid pad index", m.id));
                    }
                }
            }
            if let Binding::Jog { config } = &m.binding {
                if !m.modifiers.is_empty() {
                    return Err(format!(
                        "{}: jog mode uses its dedicated Scratch button, not mapping modifiers",
                        m.id
                    ));
                }
                config
                    .validate(m.source)
                    .map_err(|e| format!("{}: {e}", m.id))?;
            }
            if let Binding::HotCue { slot, .. } | Binding::HotCueDelete { slot, .. } = m.binding
                && (usize::from(slot) >= djcraft_protocol::HOT_CUES
                    || !matches!(m.source, Source::Note { .. }))
            {
                return Err(format!(
                    "{}: hot cues require a valid slot and note source",
                    m.id
                ));
            }
            if let Binding::Bend { amount, .. } = m.binding
                && (!amount.is_finite()
                    || !(0.001..=0.08).contains(&amount)
                    || !matches!(m.source, Source::Note { .. }))
            {
                return Err(format!(
                    "{}: bend requires a note and amount in 0.001..=0.08",
                    m.id
                ));
            }
            if let Binding::Parameter {
                parameter,
                min,
                max,
                center,
                step,
                encoding,
                pickup,
            } = m.binding
            {
                if !min.is_finite()
                    || !max.is_finite()
                    || min == max
                    || !step.is_finite()
                    || step <= 0.
                    || min.abs() > f64::from(f32::MAX)
                    || max.abs() > f64::from(f32::MAX)
                    || center
                        .is_some_and(|v| !v.is_finite() || v < min.min(max) || v > min.max(max))
                    || (pickup && encoding != Encoding::Absolute)
                    || (encoding != Encoding::Absolute && !matches!(m.source, Source::Cc { .. }))
                    || matches!(parameter, Parameter::Eq { band, .. } if band >= 3)
                    || matches!(parameter, Parameter::RangedTempo { .. })
                        && encoding != Encoding::Absolute
                    || matches!(parameter, Parameter::EffectParameter { slot, .. } if usize::from(slot) >= djcraft_protocol::EFFECT_SLOTS)
                {
                    return Err(format!("{}: invalid parameter range/encoding", m.id));
                }
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct Memory {
    cc14_msb: Option<u8>,
    cc14_lsb: Option<u8>,
    cc14_updated: u8,
    startup_snapshot: Option<Instant>,
    tempo_range: Option<djcraft_protocol::TempoFaderRange>,
    down: bool,
    previous: Option<f64>,
    acquired: bool,
    last_sent: Option<f64>,
    bend_at: Option<Instant>,
}

pub use djcraft_protocol::PadMode;

pub struct Bridge {
    pad_modes: [Option<PadMode>; djcraft_protocol::DECKS],
    tempo_bpms: Vec<Option<f64>>,
    profile: Profile,
    scripts: BTreeMap<String, (Program, Option<Program>)>,
    memory: BTreeMap<String, Memory>,
    held: BTreeMap<(String, Source), bool>,
    jogs: BTreeMap<String, jog::Jog>,
    commands: Vec<HostCommand>,
    delete_modes: std::collections::BTreeSet<(String, u8)>,
    beat_fx_selector_seen: std::collections::BTreeSet<String>,
    observed_grv6_pad_modes: [Option<PadMode>; djcraft_protocol::DECKS],
}

impl Bridge {
    pub fn new(profile: Profile) -> Result<Self, String> {
        profile.validate()?;
        let scripts = profile
            .mappings
            .iter()
            .filter_map(|mapping| {
                let Binding::Script { program, release } = &mapping.binding else {
                    return None;
                };
                Some((
                    mapping.id.clone(),
                    (
                        Program::compile(program).expect("profile validated"),
                        release
                            .as_ref()
                            .map(|source| Program::compile(source).expect("profile validated")),
                    ),
                ))
            })
            .collect();
        Ok(Self {
            pad_modes: [None; djcraft_protocol::DECKS],
            tempo_bpms: Vec::new(),
            profile,
            scripts,
            memory: BTreeMap::new(),
            held: BTreeMap::new(),
            jogs: BTreeMap::new(),
            commands: Vec::new(),
            delete_modes: Default::default(),
            beat_fx_selector_seen: Default::default(),
            observed_grv6_pad_modes: Default::default(),
        })
    }

    pub fn profile(&self) -> &Profile {
        &self.profile
    }

    /// Observed modes from actual mapped pad presses, independent of whether
    /// the deck currently has audio loaded. Does not infer a silent mode switch.
    pub fn take_pad_modes(&mut self) -> [Option<PadMode>; djcraft_protocol::DECKS] {
        std::mem::replace(&mut self.pad_modes, [None; djcraft_protocol::DECKS])
    }

    pub fn scratch_modes(&self) -> [Option<bool>; djcraft_protocol::DECKS] {
        let mut modes = [None; djcraft_protocol::DECKS];
        for mapping in &self.profile.mappings {
            if let Binding::Jog { config } = &mapping.binding {
                if !config.mode_controlled && config.scratch_toggle.is_none() {
                    continue;
                }
                modes[usize::from(config.deck)] = Some(
                    self.jogs
                        .get(&mapping.id)
                        .map_or(config.scratch_enabled, |jog| jog.enabled()),
                );
            }
        }
        modes
    }

    pub fn set_vinyl_mode(&mut self, deck: u8, enabled: bool) -> Vec<Action> {
        let mut actions = Vec::new();
        for mapping in &mut self.profile.mappings {
            let Binding::Jog { config } = &mut mapping.binding else {
                continue;
            };
            if config.deck != deck || (!config.mode_controlled && config.scratch_toggle.is_none()) {
                continue;
            }
            config.scratch_enabled = enabled;
            if let Some(jog) = self.jogs.get_mut(&mapping.id) {
                actions.extend(jog.cancel(deck));
                jog.set_enabled(enabled);
            }
        }
        actions
    }

    /// Arm one absolute reading per mapping after a verified hardware dump
    /// request. Playback always retains normal soft takeover.
    pub fn prepare_startup_snapshot(&mut self, port: &str, now: Instant) {
        for mapping in &self.profile.mappings {
            if mapping.port == port
                && matches!(
                    mapping.binding,
                    Binding::Parameter {
                        encoding: Encoding::Absolute,
                        ..
                    }
                )
            {
                self.memory
                    .entry(mapping.id.clone())
                    .or_default()
                    .startup_snapshot = Some(now + std::time::Duration::from_secs(1));
            }
        }
    }

    /// Analysed base BPMs supplied by the host; unknown tracks disable snapping.
    pub fn set_tempo_bpms(&mut self, bpms: &[Option<f64>]) {
        self.tempo_bpms.clear();
        self.tempo_bpms.extend_from_slice(bpms);
    }

    /// Drain after process/tick/disconnect/replace, including cleanup releases.
    pub fn take_commands(&mut self) -> Vec<HostCommand> {
        std::mem::take(&mut self.commands)
    }

    /// State-only output bindings. Hosts supply an elapsed clock for blinking.
    pub fn state_feedback(
        &self,
        port: &str,
        state: &SessionState,
        elapsed_ms: u64,
        loop_in: &[Option<f64>],
    ) -> Vec<[u8; 3]> {
        self.state_feedback_with_sync(port, state, elapsed_ms, loop_in, &[])
    }

    /// Host-owned Sync latch is supplied separately from audio-engine state.
    pub fn state_feedback_with_sync(
        &self,
        port: &str,
        state: &SessionState,
        elapsed_ms: u64,
        loop_in: &[Option<f64>],
        sync_enabled: &[bool],
    ) -> Vec<[u8; 3]> {
        let blink = elapsed_ms / 250 % 2 == 0;
        let mut messages: Vec<_> = self
            .profile
            .mappings
            .iter()
            .filter_map(|m| {
                if m.port != port {
                    return None;
                }
                let Binding::Led { feedback } = &m.binding else {
                    return None;
                };
                if let LedFeedback::ChannelMeter { deck } = *feedback
                    && let Source::Cc { channel, number } = m.source
                {
                    let peak = state.decks.get(usize::from(deck)).map_or(0., |s| s.peak);
                    return Some([0xb0 | channel, number, channel_meter(peak)]);
                }
                let Source::Note { channel, number } = m.source else {
                    return None;
                };
                if let LedFeedback::PadMode { deck, .. } = *feedback {
                    self.observed_grv6_pad_modes
                        .get(usize::from(deck))
                        .copied()
                        .flatten()?;
                }
                let (deck, slot) = match *feedback {
                    LedFeedback::MasterCue => {
                        return Some([
                            0x90 | channel,
                            number,
                            if state.master_cue_enabled { 127 } else { 0 },
                        ]);
                    }
                    LedFeedback::ColourFxMaster => {
                        return Some([
                            0x90 | channel,
                            number,
                            if state.colour_fx_bypassed { 0 } else { 127 },
                        ]);
                    }
                    LedFeedback::ChannelMeter { .. } => return None,
                    LedFeedback::PadMode { deck, .. }
                    | LedFeedback::KeyLock { deck }
                    | LedFeedback::RhythmShift { deck }
                    | LedFeedback::Sync { deck }
                    | LedFeedback::ColourFx { deck }
                    | LedFeedback::Pressed { deck }
                    | LedFeedback::LoopIn { deck }
                    | LedFeedback::Playing { deck }
                    | LedFeedback::Slip { deck }
                    | LedFeedback::Loaded { deck }
                    | LedFeedback::HeadphoneCue { deck }
                    | LedFeedback::Cue { deck }
                    | LedFeedback::PitchCenter { deck }
                    | LedFeedback::Loop { deck } => (deck, 0),
                    LedFeedback::Quantize { deck } => (deck, 0),
                    LedFeedback::HotCue { deck, slot }
                    | LedFeedback::Stem { deck, slot }
                    | LedFeedback::StemPreset { deck, slot }
                    | LedFeedback::Sample { deck, slot }
                    | LedFeedback::Effect { deck, slot } => (deck, usize::from(slot)),
                };
                let on = state
                    .decks
                    .get(usize::from(deck))
                    .is_some_and(|s| match feedback {
                        LedFeedback::MasterCue
                        | LedFeedback::ColourFxMaster
                        | LedFeedback::ChannelMeter { .. } => unreachable!(),
                        LedFeedback::KeyLock { .. } => s.key_lock,
                        LedFeedback::RhythmShift { .. } => s.rhythm_shift,
                        LedFeedback::PadMode { mode, .. } => {
                            self.observed_grv6_pad_modes[usize::from(deck)] == Some(*mode)
                        }
                        LedFeedback::Sync { .. } => sync_enabled
                            .get(usize::from(deck))
                            .copied()
                            .unwrap_or(false),
                        LedFeedback::ColourFx { .. } => {
                            !state.colour_fx_bypassed && s.colour_fx.active()
                        }
                        LedFeedback::Pressed { .. } => self
                            .held
                            .get(&(port.to_owned(), m.source))
                            .copied()
                            .unwrap_or(false),
                        LedFeedback::LoopIn { .. } => {
                            s.loop_region.is_some()
                                || loop_in.get(usize::from(deck)).is_some_and(Option::is_some)
                        }
                        LedFeedback::Playing { .. } => s.track.is_some() && (s.playing || blink),
                        LedFeedback::Slip { .. } => s.slip_enabled,
                        LedFeedback::Loaded { .. } => s.track.is_some(),
                        LedFeedback::HeadphoneCue { .. } => {
                            state.monitor.cue_enabled(usize::from(deck))
                        }
                        LedFeedback::Cue { .. } => {
                            s.track.is_some()
                                && (self
                                    .held
                                    .get(&(port.to_owned(), m.source))
                                    .copied()
                                    .unwrap_or(false)
                                    || !s.playing && blink)
                        }
                        LedFeedback::PitchCenter { .. } => (s.tempo - 1.).abs() < 0.001,
                        LedFeedback::Loop { .. } => s.loop_region.is_some(),
                        LedFeedback::Quantize { .. } => !s.quantize_disabled,
                        LedFeedback::HotCue { .. } => {
                            let populated = s.hot_cues.get(slot).is_some_and(Option::is_some);
                            if self.delete_modes.contains(&(port.to_owned(), deck)) {
                                populated && blink
                            } else {
                                populated
                            }
                        }
                        LedFeedback::Stem { .. } => s.stems_ready && s.stem_gains[slot] > 0.,
                        LedFeedback::StemPreset { .. } => {
                            let active = s
                                .stem_gains
                                .iter()
                                .enumerate()
                                .fold(0, |mask, (i, gain)| mask | (u8::from(*gain > 0.) << i));
                            s.stems_ready && [1, 14, 15, 0].get(slot - 4) == Some(&active)
                        }
                        LedFeedback::Sample { .. } => match s.samples.get(slot) {
                            Some(2) => blink,
                            Some(1) => true,
                            _ => false,
                        },
                        LedFeedback::Effect { .. } => s
                            .effects
                            .get(slot)
                            .is_some_and(|fx| fx.active_in_slot(slot)),
                    });
                let on_velocity = if port == "DDJ-GRV6" { 0x7f } else { 100 };
                Some([0x90 | channel, number, if on { on_velocity } else { 0 }])
            })
            .collect();
        if port == "DDJ-GRV6"
            && self
                .profile
                .mappings
                .iter()
                .any(|mapping| mapping.port == port)
        {
            // AlphaTheta's MIDI list specifies BF 00–03 with values up to 0x48.
            // One turn takes 1.8 source seconds (33⅓ rpm at normal speed).
            // Use the source position even while paused so the ring holds its phase.
            for deck in 0..djcraft_protocol::DECKS {
                let position = state
                    .decks
                    .get(deck)
                    .filter(|s| s.track.is_some())
                    .map_or(1, |s| {
                        let phase = (s.position_seconds / 1.8).rem_euclid(1.);
                        1 + ((phase * 72.) as u8).min(71)
                    });
                messages.push([0xbf, deck as u8, position]);
            }
        }
        for mapping in &self.profile.mappings {
            if mapping.port == port
                && (matches!(
                    mapping.binding,
                    Binding::BeatFx {
                        control: BeatFxControl::Toggle
                    }
                ) || self.scripts.get(&mapping.id).is_some_and(|(program, _)| {
                    matches!(
                        program,
                        Program::DoAction {
                            action: djcraft_protocol::script::ButtonAction::BeatFxToggle,
                            ..
                        }
                    )
                }))
                && let Source::Note { channel, number } = mapping.source
            {
                messages.push([
                    0x90 | channel,
                    number,
                    if state.beat_fx.enabled { 127 } else { 0 },
                ]);
                if port == "DDJ-GRV6" {
                    messages.push([
                        0xb4,
                        0x64,
                        BEAT_FX_DIVISIONS[beat_fx_division(state.beat_fx.beats)].1,
                    ]);
                }
            }
        }
        messages
    }

    /// Explicit profile-owned Scratch LEDs. Send again on button release when
    /// the device's local momentary lamp would otherwise hide the latched mode.
    pub fn jog_feedback(&self, port: &str) -> Vec<[u8; 3]> {
        self.profile
            .mappings
            .iter()
            .filter_map(|mapping| {
                if mapping.port != port {
                    return None;
                }
                let Binding::Jog { config } = &mapping.binding else {
                    return None;
                };
                let Some(Source::Note { channel, number }) = config.scratch_led else {
                    return None;
                };
                let enabled = self
                    .jogs
                    .get(&mapping.id)
                    .map_or(config.scratch_enabled, |j| j.enabled());
                let on_velocity = if port == "DDJ-GRV6" { 0x7f } else { 100 };
                Some([
                    0x90 | channel,
                    number,
                    if enabled { on_velocity } else { 0 },
                ])
            })
            .collect()
    }

    /// LEDs follow actual monitor selection, including changes from other clients.
    pub fn feedback(&self, port: &str, monitor_deck: u8) -> Vec<[u8; 3]> {
        self.feedback_monitor(
            port,
            djcraft_protocol::MonitorState {
                deck: monitor_deck,
                ..Default::default()
            },
        )
    }

    pub fn feedback_monitor(
        &self,
        port: &str,
        monitor: djcraft_protocol::MonitorState,
    ) -> Vec<[u8; 3]> {
        let mut messages = self.jog_feedback(port);
        for mapping in &self.profile.mappings {
            if mapping.port != port {
                continue;
            }
            if let Binding::HostButton {
                press: HostCommand::SelectDeck { deck } | HostCommand::ToggleHeadphoneCue { deck },
                led: Some(Source::Note { channel, number }),
                ..
            } = &mapping.binding
            {
                messages.push([
                    0x90 | channel,
                    *number,
                    if monitor.cue_enabled(*deck as usize) {
                        100
                    } else {
                        0
                    },
                ]);
            }
        }
        messages
    }

    /// Atomic replacement for editors/Learn: validation failure keeps the old map.
    /// Returns releases for held buttons. Apply these before activating the new
    /// map in the host, so editing a held scratch/Cue binding cannot stick it.
    pub fn replace(&mut self, profile: Profile) -> Result<Vec<Action>, String> {
        profile.validate()?;
        let ports: std::collections::BTreeSet<_> = self
            .profile
            .mappings
            .iter()
            .map(|m| m.port.clone())
            .collect();
        let releases = ports
            .into_iter()
            .flat_map(|port| self.disconnect(&port))
            .collect();
        self.profile = profile;
        self.memory.clear();
        self.held.clear();
        self.jogs.clear();
        Ok(releases)
    }

    /// Learn the next actuated source for an existing binding; releases are
    /// ignored. The editor chooses the target/encoding, not the MIDI message.
    pub fn learn(
        &mut self,
        id: &str,
        port: &str,
        event: Event,
    ) -> Result<Option<Vec<Action>>, String> {
        let Some(source) = event.learn() else {
            return Ok(None);
        };
        let mut profile = self.profile.clone();
        let mapping = profile
            .mappings
            .iter_mut()
            .find(|m| m.id == id)
            .ok_or("unknown mapping ID")?;
        mapping.port = port.to_owned();
        mapping.source = source;
        self.replace(profile).map(Some)
    }

    /// Reset pickup and button edges after disconnect/reconnect. Hosts must also
    /// release any held momentary actions before closing a connection.
    pub fn disconnect(&mut self, port: &str) -> Vec<Action> {
        if port == "DDJ-GRV6" {
            self.observed_grv6_pad_modes.fill(None);
        }
        self.delete_modes.retain(|(p, _)| p != port);
        self.held.retain(|(name, _), _| name != port);
        let mut releases = Vec::new();
        for mapping in &mut self.profile.mappings {
            if mapping.port == port {
                if let Binding::Jog { config } = &mut mapping.binding
                    && let Some(mut jog) = self.jogs.remove(&mapping.id)
                {
                    config.scratch_enabled = jog.enabled();
                    releases.extend(jog.cancel(config.deck));
                }
                if let Some(memory) = self.memory.remove(&mapping.id)
                    && memory.down
                {
                    match &mapping.binding {
                        Binding::Button {
                            release: Some(action),
                            ..
                        } => releases.push(action.clone()),
                        Binding::HostButton {
                            release: Some(command),
                            ..
                        } => self.commands.push(command.clone()),
                        Binding::Bend { deck, .. } => releases.push(Action::Deck {
                            deck: *deck,
                            action: DeckAction::EndNudge,
                        }),
                        _ => {}
                    }
                }
            }
        }
        releases
    }

    pub fn process(&mut self, port: &str, event: Event, state: &SessionState) -> Vec<Action> {
        self.process_at(port, event, state, Instant::now())
    }

    /// Deterministic monotonic-clock entry point for hosts and tests.
    pub fn process_at(
        &mut self,
        port: &str,
        event: Event,
        state: &SessionState,
        now: Instant,
    ) -> Vec<Action> {
        let mut actions = Vec::new();
        let mut takeovers = std::collections::BTreeSet::new();
        if event.value
            > match event.source {
                Source::PitchBend { .. } | Source::Cc14 { .. } => 16383,
                _ => 127,
            }
        {
            return actions;
        }
        if matches!(event.source, Source::Note { .. }) {
            self.held
                .insert((port.to_owned(), event.source), event.value != 0);
        }
        for mapping in &self.profile.mappings {
            if mapping.port == port
                && let Binding::Jog { config } = &mapping.binding
            {
                // Jog touch and mode are companion sources of this one mapping.
                if mapping.source == event.source
                    || config.alternate_motion.contains(&event.source)
                    || config.touch == Some(event.source)
                    || config.scratch_toggle == Some(event.source)
                {
                    let jog = self
                        .jogs
                        .entry(mapping.id.clone())
                        .or_insert_with(|| jog::Jog::new(config));
                    actions.extend(jog.process(config, mapping.source, event, state, now));
                }
                continue;
            }
            if mapping.port != port {
                continue;
            }
            let event = if let Source::Cc14 { channel, msb, lsb } = mapping.source {
                let Source::Cc {
                    channel: incoming_channel,
                    number,
                } = event.source
                else {
                    continue;
                };
                if channel != incoming_channel || (number != msb && number != lsb) {
                    continue;
                }
                let pair = self.memory.entry(mapping.id.clone()).or_default();
                if number == msb {
                    pair.cc14_msb = Some(event.value as u8);
                    pair.cc14_updated |= 1;
                } else {
                    pair.cc14_lsb = Some(event.value as u8);
                    pair.cc14_updated |= 2;
                }
                if pair.cc14_updated != 3 {
                    continue;
                }
                pair.cc14_updated = 0;
                Event {
                    source: mapping.source,
                    value: (u16::from(pair.cc14_msb.unwrap()) << 7)
                        | u16::from(pair.cc14_lsb.unwrap()),
                }
            } else if mapping.source == event.source {
                event
            } else {
                continue;
            };
            let memory = self.memory.entry(mapping.id.clone()).or_default();
            let modifiers_match = mapping.modifiers.iter().all(|m| {
                self.held
                    .get(&(port.to_owned(), m.source))
                    .copied()
                    .unwrap_or(false)
                    == m.pressed
            });
            // A held action's release must still arrive if Shift was released first.
            if !modifiers_match && !(memory.down && event.value == 0) {
                continue;
            }
            let down = event.value != 0;
            let rising = down && !memory.down;
            let falling = !down && memory.down;
            memory.down = down;
            if rising {
                let mode = match &mapping.binding {
                    Binding::PadMode { deck, mode } => Some((*deck, *mode)),
                    Binding::HotCue { deck, .. }
                    | Binding::HotCueDelete { deck, .. }
                    | Binding::HotCueDeleteMode { deck } => Some((*deck, PadMode::HotCues)),
                    Binding::HostButton {
                        press: HostCommand::LoopPad { deck, .. },
                        ..
                    } => Some((*deck, PadMode::Loop)),
                    Binding::HostButton {
                        press: HostCommand::SamplePad { deck, .. },
                        ..
                    } => Some((*deck, PadMode::Sampler)),
                    Binding::HostButton {
                        press: HostCommand::PerformancePad { deck, mode, .. },
                        ..
                    } => Some((*deck, *mode)),
                    Binding::Script { .. } => {
                        self.scripts.get(&mapping.id).and_then(|(program, _)| {
                            if let Program::DoAction {
                                target: djcraft_protocol::script::Target::Deck(deck),
                                action,
                            } = program
                            {
                                let mode = match action {
                                    djcraft_protocol::script::ButtonAction::PadFxPress(_) => {
                                        Some(PadMode::Fx)
                                    }
                                    djcraft_protocol::script::ButtonAction::SelectPadMode(mode)
                                    | djcraft_protocol::script::ButtonAction::PerformancePad(
                                        mode,
                                        _,
                                        _,
                                    ) => Some(*mode),
                                    djcraft_protocol::script::ButtonAction::Host(
                                        djcraft_protocol::HostAction::SamplePad { .. },
                                    ) => Some(PadMode::Sampler),
                                    _ => None,
                                };
                                mode.map(|mode| (*deck, mode))
                            } else {
                                None
                            }
                        })
                    }
                    _ => None,
                };
                if let Some((deck, mode)) = mode {
                    self.pad_modes[usize::from(deck)] = Some(mode);
                    if port == "DDJ-GRV6" {
                        self.observed_grv6_pad_modes[usize::from(deck)] =
                            Some(if mode == PadMode::LoopRoll {
                                PadMode::BeatLoop
                            } else {
                                mode
                            });
                    }
                }
            }
            let action = match &mapping.binding {
                Binding::BeatFx { control }
                    if rising
                        || *control == BeatFxControl::Depth
                        || (down
                            && matches!(
                                control,
                                BeatFxControl::Select { .. } | BeatFxControl::Target { .. }
                            )) =>
                {
                    let mut fx = state.beat_fx;
                    match *control {
                        BeatFxControl::Select { kind } => {
                            self.beat_fx_selector_seen.insert(port.to_owned());
                            fx.kind = kind;
                            fx.enabled &= kind.is_some();
                        }
                        BeatFxControl::Target { target } => {
                            fx.target = target;
                            if matches!(target, BeatFxTarget::Deck(_)) {
                                fx.beats = fx.beats.min(8.);
                            }
                        }
                        BeatFxControl::Toggle => {
                            // The GRV6 may not send a selector detent at startup.
                            // In that case, use the selected deck's visible FX1.
                            if fx.kind.is_none() && !self.beat_fx_selector_seen.contains(port) {
                                if let BeatFxTarget::Deck(deck) = fx.target
                                    && let Some(deck) = state.decks.get(usize::from(deck))
                                {
                                    let slot = deck.effects[0];
                                    fx.kind = Some(slot.kind);
                                    fx.enabled = slot.enabled;
                                    fx.amount = if slot.kind == EffectKind::PitchShift {
                                        ((slot.parameter - 0.5) * 2.).clamp(0., 1.)
                                    } else {
                                        slot.amount
                                    };
                                    fx.beats = slot.beats;
                                } else {
                                    fx.kind = Some(EffectKind::Echo);
                                }
                            }
                            fx.enabled = !fx.enabled && fx.kind.is_some();
                        }
                        BeatFxControl::Depth => fx.amount = f32::from(event.value) / 16383.,
                        BeatFxControl::Step { forward } => {
                            let current = beat_fx_division(fx.beats);
                            let next = if forward {
                                (current + 1).min(BEAT_FX_DIVISIONS.len() - 1)
                            } else {
                                current.saturating_sub(1)
                            };
                            fx.beats = BEAT_FX_DIVISIONS[next].0;
                        }
                    }
                    Some(Action::Mixer {
                        action: MixerAction::SetBeatFx { state: fx },
                    })
                }
                Binding::Script { .. } => {
                    let Some((press, release)) = self.scripts.get(&mapping.id) else {
                        continue;
                    };
                    let selected = match event.source {
                        Source::Note { .. } if rising => Some(*press),
                        Source::Note { .. } if falling => *release,
                        Source::Note { .. }
                            if down
                                && matches!(
                                    press,
                                    Program::DoAction {
                                        action: djcraft_protocol::script::ButtonAction::BeatFxSelect(
                                            _
                                        )
                                            | djcraft_protocol::script::ButtonAction::BeatFxTarget(
                                                _
                                            ),
                                        ..
                                    }
                                ) =>
                        {
                            Some(*press)
                        }
                        Source::Note { .. } => None,
                        Source::Cc { .. }
                            if matches!(press, Program::DoAction { .. }) && rising =>
                        {
                            Some(*press)
                        }
                        Source::Cc { .. }
                            if matches!(press, Program::DoAction { .. }) && falling =>
                        {
                            *release
                        }
                        Source::Cc { .. } if matches!(press, Program::DoAction { .. }) => None,
                        Source::Cc { .. } | Source::Cc14 { .. } | Source::PitchBend { .. } => {
                            Some(*press)
                        }
                    };
                    let Some(mut program) = selected else {
                        continue;
                    };
                    if let Program::DoAction { action, .. } = program {
                        match action {
                            djcraft_protocol::script::ButtonAction::BeatFxSelect(_) => {
                                self.beat_fx_selector_seen.insert(port.to_owned());
                            }
                            djcraft_protocol::script::ButtonAction::BeatFxToggle
                                if state.beat_fx.kind.is_none()
                                    && self.beat_fx_selector_seen.contains(port) =>
                            {
                                program = Program::compile(
                                    "do_action(\"mixer\", \"beat_fx_select_none\")",
                                )
                                .expect("valid Beat FX action");
                            }
                            _ => {}
                        }
                    }
                    if let Program::DoAction {
                        target: djcraft_protocol::script::Target::Deck(deck),
                        action,
                    } = program
                    {
                        match action {
                            djcraft_protocol::script::ButtonAction::HotCue(slot)
                                if self.delete_modes.contains(&(port.to_owned(), deck)) =>
                            {
                                program = Program::do_action(
                                    usize::from(deck),
                                    djcraft_protocol::script::ButtonAction::DeleteHotCue(slot),
                                )
                                .expect("valid mapped hot cue");
                            }
                            djcraft_protocol::script::ButtonAction::ReleaseHotCue
                                if !state
                                    .decks
                                    .get(usize::from(deck))
                                    .is_some_and(|deck| deck.slip_enabled) =>
                            {
                                continue;
                            }
                            _ => {}
                        }
                    }
                    let maximum =
                        if matches!(event.source, Source::PitchBend { .. } | Source::Cc14 { .. }) {
                            16383.
                        } else {
                            127.
                        };
                    let raw = event.value as f32;
                    let normalized = if program.input_domain() == ParamDomain::Bipolar {
                        let center = (maximum + 1.) / 2.;
                        if raw <= center {
                            raw / center - 1.
                        } else {
                            (raw - center) / (maximum - center)
                        }
                    } else {
                        raw / maximum
                    };
                    program
                        .run_with_state(ControlSource::Controller, normalized, Some(state))
                        .ok()
                        .and_then(|dispatch| match dispatch.action {
                            Action::Host { deck, action } => {
                                if let Some(command) = script_host_command(deck, action) {
                                    if !matches!(
                                        command,
                                        HostCommand::SelectDeck { .. }
                                            | HostCommand::Browser { .. }
                                            | HostCommand::BrowserZoom { .. }
                                            | HostCommand::Browse { .. }
                                            | HostCommand::BrowseBack
                                            | HostCommand::LoadSelected { .. }
                                    ) {
                                        takeovers.insert(command.deck());
                                    }
                                    self.commands.push(command);
                                }
                                None
                            }
                            action => Some(action),
                        })
                }
                Binding::EffectBeats { deck, encoding } => {
                    let raw = i32::from(event.value);
                    let steps = match encoding {
                        Encoding::TwosComplement if raw == 64 => 0,
                        Encoding::TwosComplement if raw > 63 => raw - 128,
                        Encoding::TwosComplement => raw,
                        Encoding::Offset64 => raw - 64,
                        Encoding::Absolute => 0,
                    };
                    if steps == 0 {
                        continue;
                    }
                    state.decks.get(usize::from(*deck)).map(|s| {
                        let beats = djcraft_protocol::EFFECT_BEATS;
                        let index = beats
                            .iter()
                            .position(|b| *b >= s.effect_beats)
                            .unwrap_or(beats.len() - 1) as i32;
                        Action::Deck {
                            deck: *deck,
                            action: DeckAction::SetEffectBeats {
                                beats: beats
                                    [(index + steps).clamp(0, beats.len() as i32 - 1) as usize],
                            },
                        }
                    })
                }
                Binding::CycleTempoRange { deck } if rising => {
                    state.decks.get(usize::from(*deck)).map(|s| Action::Deck {
                        deck: *deck,
                        action: DeckAction::SetTempoRange {
                            range: s.tempo_range.next(),
                        },
                    })
                }
                Binding::Browse { encoding } | Binding::BrowserZoom { encoding } => {
                    let raw = i32::from(event.value);
                    let steps = match encoding {
                        Encoding::TwosComplement if raw == 64 => 0,
                        Encoding::TwosComplement if raw > 63 => raw - 128,
                        Encoding::TwosComplement => raw,
                        Encoding::Offset64 => raw - 64,
                        Encoding::Absolute => 0,
                    };
                    if steps != 0 {
                        self.commands.push(
                            if matches!(mapping.binding, Binding::BrowserZoom { .. }) {
                                HostCommand::BrowserZoom { steps }
                            } else {
                                HostCommand::Browse { steps }
                            },
                        );
                    }
                    None
                }
                Binding::HotCueDeleteMode { deck } if rising => {
                    let key = (port.to_owned(), *deck);
                    if !self.delete_modes.remove(&key) {
                        self.delete_modes.insert(key);
                    }
                    None
                }
                Binding::PadMode { .. } => None,
                Binding::ToggleMasterCue if rising => Some(Action::Mixer {
                    action: MixerAction::ToggleMasterCue,
                }),
                Binding::ToggleColourFxBypass if rising => Some(Action::Mixer {
                    action: MixerAction::ToggleColourFxBypass,
                }),
                Binding::ToggleColourFx { deck } if rising => state
                    .decks
                    .get(usize::from(*deck))
                    .map(|s| {
                        let mut state = s.colour_fx;
                        state.position = 0.5;
                        state.enabled = false;
                        Some(Action::Deck {
                            deck: *deck,
                            action: DeckAction::SetColourFx { state },
                        })
                    })
                    .flatten(),
                Binding::ToggleEffect { deck, slot } if rising => {
                    state.decks.get(usize::from(*deck)).map(|s| {
                        let mut effect = s.effects[usize::from(*slot)];
                        effect.enabled = !effect.enabled;
                        Action::Deck {
                            deck: *deck,
                            action: DeckAction::SetEffect {
                                slot: *slot,
                                effect,
                            },
                        }
                    })
                }
                Binding::HostButton { press, release, .. } => {
                    let command = if rising {
                        Some(press.clone())
                    } else if falling {
                        release.clone()
                    } else {
                        None
                    };
                    if let Some(command) = command {
                        if !matches!(
                            command,
                            HostCommand::SelectDeck { .. }
                                | HostCommand::Browser { .. }
                                | HostCommand::BrowserZoom { .. }
                                | HostCommand::ToggleHeadphoneCue { .. }
                                | HostCommand::Browse { .. }
                                | HostCommand::BrowseBack
                                | HostCommand::LoadSelected { .. }
                        ) {
                            takeovers.insert(command.deck());
                        }
                        self.commands.push(command);
                    }
                    None
                }
                Binding::Bend {
                    deck,
                    forward,
                    amount,
                } => {
                    if rising || falling {
                        memory.bend_at = Some(now);
                    }
                    if rising
                        && state
                            .decks
                            .get(usize::from(*deck))
                            .is_some_and(|s| s.playing)
                    {
                        Some(Action::Deck {
                            deck: *deck,
                            action: DeckAction::PitchBend {
                                seconds: amount * 0.02 * if *forward { 1. } else { -1. },
                            },
                        })
                    } else if falling {
                        Some(Action::Deck {
                            deck: *deck,
                            action: DeckAction::EndNudge,
                        })
                    } else {
                        None
                    }
                }
                Binding::HotCue { deck, slot } if rising => {
                    state.decks.get(usize::from(*deck)).and_then(|local| {
                        let action = if self.delete_modes.contains(&(port.to_owned(), *deck)) {
                            let mut cues = local.hot_cues;
                            cues[usize::from(*slot)] = None;
                            DeckAction::SetHotCues { cues }
                        } else {
                            let program = Program::do_action(
                                usize::from(*deck),
                                djcraft_protocol::script::ButtonAction::HotCue(*slot),
                            )
                            .ok()?;
                            let dispatch = program
                                .run_with_state(
                                    djcraft_protocol::script::ControlSource::Controller,
                                    0.,
                                    Some(state),
                                )
                                .ok()?;
                            let Action::Deck { action, .. } = dispatch.action else {
                                return None;
                            };
                            action
                        };
                        Some(Action::Deck {
                            deck: *deck,
                            action,
                        })
                    })
                }
                Binding::HotCue { deck, .. } if falling => {
                    state.decks.get(usize::from(*deck)).and_then(|local| {
                        local.slip_enabled.then(|| {
                            Program::do_action(
                                usize::from(*deck),
                                djcraft_protocol::script::ButtonAction::ReleaseHotCue,
                            )
                            .expect("mapped deck is valid")
                            .run_with_state(
                                djcraft_protocol::script::ControlSource::Controller,
                                0.,
                                Some(state),
                            )
                            .expect("hot cue release is valid")
                            .action
                        })
                    })
                }
                Binding::HotCueDelete { deck, slot } if rising => {
                    state.decks.get(usize::from(*deck)).and_then(|local| {
                        local.hot_cues[usize::from(*slot)]?;
                        let mut cues = local.hot_cues;
                        cues[usize::from(*slot)] = None;
                        Some(Action::Deck {
                            deck: *deck,
                            action: DeckAction::SetHotCues { cues },
                        })
                    })
                }
                Binding::Button { press, release } => {
                    if rising {
                        Some(press.clone())
                    } else if falling {
                        release.clone()
                    } else {
                        None
                    }
                }
                Binding::TogglePlay { deck } if rising => {
                    state.decks.get(usize::from(*deck)).map(|s| Action::Deck {
                        deck: *deck,
                        action: if s.playing {
                            DeckAction::Pause
                        } else {
                            DeckAction::Play
                        },
                    })
                }
                Binding::ToggleKeyLock { deck } if rising => {
                    state.decks.get(usize::from(*deck)).map(|s| Action::Deck {
                        deck: *deck,
                        action: DeckAction::SetKeyLock { on: !s.key_lock },
                    })
                }
                Binding::Parameter {
                    parameter,
                    min,
                    max,
                    center,
                    encoding,
                    step,
                    pickup,
                } => {
                    let Some(current) = parameter.value(state).filter(|v| v.is_finite()) else {
                        continue;
                    };
                    let ranged = if let Parameter::RangedTempo { deck } = parameter {
                        let range = state.decks[usize::from(*deck)].tempo_range;
                        if memory.tempo_range != Some(range) {
                            memory.acquired = false;
                            memory.previous = None;
                            memory.last_sent = None;
                            memory.tempo_range = Some(range);
                        }
                        let extent = range.extent();
                        Some(if min > max {
                            (1. + extent, 1. - extent)
                        } else {
                            (1. - extent, 1. + extent)
                        })
                    } else {
                        None
                    };
                    let (min, max) = ranged.as_ref().map_or((min, max), |(a, b)| (a, b));
                    let neutral = Some(1.);
                    let center = if ranged.is_some() { &neutral } else { center };
                    let value = if *encoding == Encoding::Absolute {
                        let full = if matches!(
                            event.source,
                            Source::PitchBend { .. } | Source::Cc14 { .. }
                        ) {
                            16383.
                        } else {
                            127.
                        };
                        let raw = f64::from(event.value);
                        let half = (full + 1.) / 2.;
                        let value = if let Some(center) = center {
                            if raw <= half {
                                min + (center - min) * raw / half
                            } else {
                                center + (max - center) * (raw - half) / (full - half)
                            }
                        } else {
                            min + (max - min) * raw / full
                        };
                        if *pickup {
                            let adopt_startup = memory
                                .startup_snapshot
                                .take()
                                .is_some_and(|until| now <= until)
                                && state.decks.iter().all(|deck| !deck.playing);
                            // UI/other controller changes re-arm pickup.
                            // Half a hardware step accommodates quantization
                            // without taking over a full step before an endpoint.
                            let resolution = if let Some(center) = center {
                                ((center - min).abs() / half)
                                    .max((max - center).abs() / (full - half))
                            } else {
                                (max - min).abs() / full
                            };
                            let tolerance = resolution * 0.5 + 1e-7;
                            if memory
                                .last_sent
                                .is_some_and(|v| (v - current).abs() > tolerance)
                            {
                                memory.acquired = false;
                                memory.previous = None;
                                memory.last_sent = None;
                            }
                            let crossed = memory
                                .previous
                                .is_some_and(|old| (old - current) * (value - current) <= 0.);
                            memory.previous = Some(value);
                            memory.acquired |=
                                adopt_startup || crossed || (value - current).abs() <= tolerance;
                            if !memory.acquired {
                                continue;
                            }
                        }
                        // Assign the nearest physical fader position to the exact
                        // opposite-deck tempo, without changing pickup detection.
                        if let Parameter::RangedTempo { deck } = parameter {
                            let deck = usize::from(*deck);
                            let opposite = deck ^ 1;
                            let target = self
                                .tempo_bpms
                                .get(deck)
                                .copied()
                                .flatten()
                                .zip(self.tempo_bpms.get(opposite).copied().flatten())
                                .zip(state.decks.get(opposite))
                                .and_then(|((own, other), reference)| {
                                    (own.is_finite() && own > 0. && other.is_finite() && other > 0.)
                                        .then_some(other * reference.tempo / own)
                                });
                            if let Some(target) = target.filter(|target| {
                                target.is_finite()
                                    && *target >= min.min(*max)
                                    && *target <= min.max(*max)
                            }) {
                                // Round in hardware coordinates so exactly one
                                // position wins, including near the neutral point.
                                let center = center.unwrap_or((min + max) / 2.);
                                let target_raw = if (target - min) * (target - center) <= 0. {
                                    (target - min) / (center - min) * half
                                } else {
                                    half + (target - center) / (max - center) * (full - half)
                                };
                                // A nearby match must not steal the zero detent.
                                if raw == target_raw.round() && raw != half {
                                    target
                                } else {
                                    value
                                }
                            } else {
                                value
                            }
                        } else {
                            value
                        }
                    } else {
                        let raw = i32::from(event.value);
                        let delta = match encoding {
                            Encoding::TwosComplement if raw == 64 => 0,
                            Encoding::TwosComplement if raw > 63 => raw - 128,
                            Encoding::TwosComplement => raw,
                            Encoding::Offset64 => raw - 64,
                            Encoding::Absolute => unreachable!(),
                        };
                        if delta == 0 {
                            continue;
                        }
                        current + f64::from(delta) * step
                    }
                    .clamp(min.min(*max), min.max(*max));
                    memory.last_sent = Some(value);
                    Some(parameter.action(value, state))
                }
                _ => None,
            };
            if let Some(action) = action {
                if let Action::Deck {
                    deck,
                    action:
                        DeckAction::Load { .. }
                        | DeckAction::Play
                        | DeckAction::Pause
                        | DeckAction::Seek { .. }
                        | DeckAction::Jump { .. }
                        | DeckAction::TriggerHotCue { .. }
                        | DeckAction::CuePreview { .. }
                        | DeckAction::AutoScratch { .. }
                        | DeckAction::Sync { .. }
                        | DeckAction::Scratch { .. }
                        | DeckAction::ScratchTo { .. }
                        | DeckAction::JogScratch { .. },
                } = &action
                {
                    takeovers.insert(*deck);
                }
                actions.push(action);
            }
        }
        let mut releases: Vec<_> = takeovers
            .into_iter()
            .flat_map(|deck| self.cancel_deck(deck))
            .collect();
        releases.extend(actions);
        releases
    }

    /// Release transient paused scrubs after motion stops; also cancel grabs
    /// when their track disappears or is replaced. Call even with no MIDI input.
    pub fn tick(&mut self, state: &SessionState) -> Vec<Action> {
        self.tick_at(state, Instant::now())
    }

    pub fn tick_at(&mut self, state: &SessionState, now: Instant) -> Vec<Action> {
        let mut actions = Vec::new();
        for mapping in &self.profile.mappings {
            if let Binding::Bend {
                deck,
                forward,
                amount,
            } = mapping.binding
                && let Some(memory) = self.memory.get_mut(&mapping.id)
                && memory.down
            {
                let elapsed = memory
                    .bend_at
                    .map_or(0., |last| now.saturating_duration_since(last).as_secs_f64());
                if elapsed >= 0.02 {
                    memory.bend_at = Some(now);
                    if state
                        .decks
                        .get(usize::from(deck))
                        .is_some_and(|s| s.playing)
                    {
                        actions.push(Action::Deck {
                            deck,
                            action: DeckAction::PitchBend {
                                seconds: elapsed.min(0.05)
                                    * amount
                                    * if forward { 1. } else { -1. },
                            },
                        });
                    }
                }
            }
            if let Binding::Jog { config } = &mapping.binding
                && let Some(jog) = self.jogs.get_mut(&mapping.id)
            {
                actions.extend(jog.tick(config, state, now));
            }
        }
        actions
    }

    /// Manual transport/load actions take over from controller grabs.
    pub fn cancel_deck(&mut self, deck: u8) -> Vec<Action> {
        let mut actions = Vec::new();
        for mapping in &self.profile.mappings {
            if matches!(mapping.binding, Binding::Bend { deck: target, .. } if target == deck)
                && let Some(memory) = self.memory.get_mut(&mapping.id)
                && memory.down
            {
                memory.down = false;
                memory.bend_at = None;
                actions.push(Action::Deck {
                    deck,
                    action: DeckAction::EndNudge,
                });
            }
            if let Binding::Jog { config } = &mapping.binding
                && config.deck == deck
                && let Some(jog) = self.jogs.get_mut(&mapping.id)
            {
                actions.extend(jog.cancel(deck));
            }
        }
        actions
    }
}
