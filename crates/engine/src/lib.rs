//! djcraft audio engine. No UI code lives here: the engine takes
//! [`Action`]s from the control protocol and reports a [`SessionState`].

mod automix;
mod cache;
mod effects;
mod eq;
mod mixer;
mod output;
mod peak_guard;
mod processed_peak;
mod rhythm_shift;
pub use processed_peak::measure_key_lock_peak;
pub use rhythm_shift::Pack as RhythmShiftPack;
mod sample_banks;
mod sampler;
mod sampler_assets;
mod spectrum;
mod track;
mod transition;
#[cfg(windows)]
mod wasapi_output;

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;

use djcraft_protocol::{
    Action, CrossfaderCurve, CrossfaderRouting, DeckAction, DeckState, EqMode, MixerAction,
    Rejection, Role, SessionState, TrackInfo,
};

use mixer::{Command, Shared};

pub use mixer::crossfader_gains;
pub use mixer::cue_mix_gains;
pub use mixer::routed_crossfader_gain;
pub use mixer::{DECKS, MAX_SCRATCH_SPEED, MAX_TEMPO, MIN_TEMPO, Mixer};
pub use output::OutputRouting;
pub use output::output_devices;
pub use track::{CHANNELS, DecodeError, Track};

const COMMAND_QUEUE: usize = 1024;
const GARBAGE_QUEUE: usize = 64;

#[derive(Debug)]
pub enum EngineError {
    NoOutputDevice,
    Device(String),
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EngineError::NoOutputDevice => f.write_str("no audio output device"),
            EngineError::Device(message) => write!(f, "audio device error: {message}"),
        }
    }
}

impl std::error::Error for EngineError {}

struct DeckControl {
    rhythm_shift: bool,
    rhythm_gain: f32,
    tempo_range: djcraft_protocol::TempoFaderRange,
    auto_trim: bool,
    loudness_applied: bool,
    processed_peak: Option<(f64, f32)>,
    trim_refresh_live: bool,
    grid: Option<djcraft_protocol::BeatGrid>,
    last_load: Option<u64>,
    path: Option<String>,
    requested_path: Option<String>,
    hot_cues: [Option<djcraft_protocol::HotCue>; djcraft_protocol::HOT_CUES],
    cue_appearance: [djcraft_protocol::CueAppearance; djcraft_protocol::HOT_CUES],
    effects: [djcraft_protocol::EffectState; djcraft_protocol::EFFECT_SLOTS],
    pad_fx_hold: Option<(u8, usize, djcraft_protocol::EffectState)>,
    stem_effects: [djcraft_protocol::EffectState; 4],
    colour_fx: djcraft_protocol::ColourFxState,
    effect_beats: f32,
    loop_roll: bool,
    loop_region: Option<[f64; 2]>,
    track: Option<Arc<Track>>,
    /// Identifies the load in progress, so a superseded one is discarded.
    loading: Option<u64>,
    error: Option<String>,
    tempo: f64,
    key_lock: bool,
    quantize_enabled: bool,
    slip_enabled: bool,
    key_shift: f32,
    volume: f32,
    trim_db: f32,
    eq: [f32; 3],
    eq_mode: EqMode,
    stem_gains: [f32; 4],
}

impl DeckControl {
    fn loudness(&self) -> Option<djcraft_protocol::LoudnessInfo> {
        // Source loudness defines a stable channel level across tempo changes.
        // Stretcher overshoots are handled by the audio-side peak guard, not
        // by changing track trim when entering or leaving neutral tempo.
        self.track.as_ref()?.loudness()?
    }
}

struct Loaded {
    deck: usize,
    load_id: u64,
    result: Result<Arc<Track>, DecodeError>,
}

/// The control side of the engine. Lives on the UI thread; the matching
/// [`Mixer`] runs on the audio thread.
pub struct Engine {
    preview_track: Option<Arc<Track>>,
    preparations: std::collections::BTreeMap<String, djcraft_protocol::TrackPreparation>,
    automix: automix::Automix,
    sample_worker: Option<sampler::Worker>,
    sample_revision: [u64; 16],
    sample_names: [String; 16],
    sample_loading: [bool; 16],
    sample_errors: [Option<String>; 16],
    sample_pending: Option<sampler::Ready>,
    sample_banks: sample_banks::Banks,
    sample_playback: [djcraft_protocol::SamplePlayback; 16],
    sampler_error: Option<String>,
    sample_rate: u32,
    rhythm_pack_loaded: bool,
    commands: rtrb::Producer<Command>,
    garbage: rtrb::Consumer<Arc<Track>>,
    shared: Arc<Shared>,
    decks: [DeckControl; DECKS],
    master_gain: f32,
    beat_fx: djcraft_protocol::BeatFxState,
    colour_fx_bypassed: bool,
    master_cue_enabled: bool,
    booth_gain: f32,
    sampler_gain: f32,
    monitor: djcraft_protocol::MonitorState,
    crossfader: f32,
    crossfader_curve: CrossfaderCurve,
    crossfader_routing: CrossfaderRouting,
    next_load_id: u64,
    cache_dir: Option<PathBuf>,
    loaded_tx: mpsc::Sender<Loaded>,
    loaded_rx: mpsc::Receiver<Loaded>,
    output_description: String,
    _stream: Option<cpal::Stream>,
    flow_engine: Option<Box<Engine>>,
    #[cfg(windows)]
    exclusive_stream: Option<wasapi_output::Stream>,
}

impl Engine {
    /// Starts the engine on the default audio output device.
    pub fn new() -> Result<Self, EngineError> {
        Self::with_output(false, None, 0)
    }
    /// Opens an explicit backend/device. Changes are applied when the app restarts.
    pub fn with_output(
        asio: bool,
        name: Option<&str>,
        buffer_frames: u32,
    ) -> Result<Self, EngineError> {
        Self::with_routing(asio, name, buffer_frames, OutputRouting::default())
    }

    pub fn with_routing(
        asio: bool,
        name: Option<&str>,
        buffer_frames: u32,
        routing: OutputRouting,
    ) -> Result<Self, EngineError> {
        use cpal::traits::DeviceTrait;
        let (device, config) = output::device(asio, name, routing)?;
        let description = device
            .description()
            .map(|d| d.name().to_owned())
            .unwrap_or_default();
        let (mut engine, mut mixer) = Self::headless(config.sample_rate());
        let (flow_engine, flow_mixer) = Self::headless(config.sample_rate());
        mixer.attach_flow_bus(flow_mixer);
        engine.flow_engine = Some(Box::new(flow_engine));
        engine.output_description = format!(
            "{} · {} · {} Hz · {}",
            if asio { "ASIO" } else { "System audio" },
            description,
            config.sample_rate(),
            if buffer_frames == 0 {
                "driver buffer".to_string()
            } else {
                format!("{buffer_frames} frames (requested)")
            }
        );
        engine.output_description.push_str(&format!(
            " · master {}/{} · cue {}",
            routing.master + 1,
            routing.master + 2,
            routing
                .cue
                .map(|c| format!("{}/{}", c + 1, c + 2))
                .unwrap_or_else(|| "off".into())
        ));
        engine._stream = Some(output::start(
            &device,
            config,
            mixer,
            buffer_frames,
            routing,
        )?);
        Ok(engine)
    }
    pub fn with_wasapi_exclusive(
        name: Option<&str>,
        buffer_frames: u32,
    ) -> Result<Self, EngineError> {
        #[cfg(windows)]
        {
            wasapi_output::open(name, buffer_frames)
        }
        #[cfg(not(windows))]
        {
            let _ = (name, buffer_frames);
            Err(EngineError::Device("WASAPI requires Windows".into()))
        }
    }
    pub fn output_description(&self) -> &str {
        #[cfg(windows)]
        if self.exclusive_stream.as_ref().is_some_and(|s| s.failed()) {
            return "WASAPI exclusive stopped: device disconnected or output failed. Restart audio by restarting DJCraft.";
        }
        &self.output_description
    }

    /// Load a Rhythm Shift pack. The host supplies per-pack timing metadata;
    /// the audio callback only receives fully decoded, validated audio.
    pub fn load_rhythm_shift_pack(
        &mut self,
        folder: &std::path::Path,
        bpm: f64,
        loop_beats: f64,
        return_beats: [f64; 4],
    ) -> Result<(), String> {
        let pack =
            rhythm_shift::Pack::load(folder, self.sample_rate, bpm, loop_beats, return_beats)
                .map_err(|error| format!("{error:?}"))?;
        if !pack.valid(self.sample_rate) {
            return Err("Invalid Rhythm Shift pack timing or audio".into());
        }
        self.send(Command::RhythmPack { pack })
            .map_err(|error| format!("{error:?}"))?;
        self.rhythm_pack_loaded = true;
        for deck in &mut self.decks {
            deck.rhythm_shift = false;
        }
        Ok(())
    }

    /// Creates an engine with no audio device. The caller drives the returned
    /// [`Mixer`] itself, for offline rendering and tests.
    pub fn headless(sample_rate: u32) -> (Self, Mixer) {
        let (commands, command_rx) = rtrb::RingBuffer::new(COMMAND_QUEUE);
        let (garbage_tx, garbage) = rtrb::RingBuffer::new(GARBAGE_QUEUE);
        let shared = Arc::new(Shared::default());
        let mixer = Mixer::new(sample_rate, command_rx, garbage_tx, shared.clone());
        let (loaded_tx, loaded_rx) = mpsc::channel();
        let engine = Self {
            preview_track: None,
            preparations: Default::default(),
            automix: automix::Automix::default(),
            sample_worker: None,
            sample_revision: [0; 16],
            sample_names: std::array::from_fn(|_| String::new()),
            sample_loading: [false; 16],
            sample_errors: std::array::from_fn(|_| None),
            sample_pending: None,
            sample_banks: Default::default(),
            sample_playback: Default::default(),
            sampler_error: None,
            sample_rate,
            rhythm_pack_loaded: false,
            commands,
            garbage,
            shared,
            decks: std::array::from_fn(|_| DeckControl {
                rhythm_shift: false,
                rhythm_gain: 1.,
                auto_trim: true,
                loudness_applied: false,
                processed_peak: None,
                trim_refresh_live: false,
                grid: None,
                last_load: None,
                path: None,
                requested_path: None,
                track: None,
                loading: None,
                error: None,
                tempo: 1.0,
                key_lock: false,
                quantize_enabled: true,
                slip_enabled: false,
                tempo_range: Default::default(),
                key_shift: 0.,
                volume: 1.0,
                trim_db: 0.,
                eq: [1.; 3],
                eq_mode: EqMode::Classic,
                loop_region: None,
                loop_roll: false,
                hot_cues: [None; djcraft_protocol::HOT_CUES],
                cue_appearance: Default::default(),
                effects: djcraft_protocol::default_effects(),
                pad_fx_hold: None,
                stem_effects: djcraft_protocol::default_stem_effects(),
                colour_fx: Default::default(),
                effect_beats: djcraft_protocol::default_effect_beats(),
                stem_gains: [1.; 4],
            }),
            master_gain: 1.0,
            beat_fx: Default::default(),
            colour_fx_bypassed: false,
            master_cue_enabled: false,
            booth_gain: 1.0,
            sampler_gain: 1.,
            monitor: Default::default(),
            crossfader: 0.5,
            crossfader_curve: CrossfaderCurve::default(),
            crossfader_routing: CrossfaderRouting::default(),
            next_load_id: 0,
            cache_dir: None,
            loaded_tx,
            loaded_rx,
            output_description: "Offline".into(),
            _stream: None,
            flow_engine: None,
            #[cfg(windows)]
            exclusive_stream: None,
        };
        (engine, mixer)
    }

    /// Sets where waveforms are cached between loads. Off by default.
    pub fn set_cache_dir(&mut self, dir: impl Into<PathBuf>) {
        self.cache_dir = Some(dir.into());
    }

    /// Restore the private sample bank, seeding absent slots with original defaults.
    pub fn set_sampler_dir(&mut self, dir: impl Into<PathBuf>) {
        if self.sample_worker.is_some() {
            return;
        }
        match sample_banks::Banks::open(dir.into()) {
            Ok(mut banks) => {
                if let Err(error) = banks.install_starters() {
                    self.sampler_error = Some(error);
                    return;
                }
                self.sample_banks = banks;
                match self.sample_banks.load_playback() {
                    Ok(modes) => self.sample_playback = modes,
                    Err(error) => self.sampler_error = Some(error),
                }
            }
            Err(error) => {
                self.sampler_error = Some(error);
                return;
            }
        }
        self.sample_worker = Some(sampler::Worker::new(self.sample_rate));
        for slot in 0..16 {
            let source = if self.sample_banks.selected == "default" {
                sampler::Source::Restore
            } else {
                sampler::Source::RestoreEmpty
            };
            let _ = self.request_sample(slot, source);
        }
    }
    fn request_sample(&mut self, slot: usize, source: sampler::Source) -> Result<(), Rejection> {
        if slot >= 16 {
            return Err(Rejection::InvalidValue);
        }
        let worker = self
            .sample_worker
            .get_or_insert_with(|| sampler::Worker::new(self.sample_rate));
        let revision = self.sample_revision[slot] + 1;
        worker
            .tx
            .try_send(vec![sampler::Request {
                slot,
                revision,
                source,
                root: self.sample_banks.path(),
            }])
            .map_err(|_| Rejection::Busy)?;
        self.sample_revision[slot] = revision;
        self.sample_loading[slot] = true;
        self.sample_errors[slot] = None;
        Ok(())
    }
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Four private Flow decks, rendered as a single fifth mixer channel.
    pub fn flow_engine(&mut self) -> Option<&mut Engine> {
        self.flow_engine.as_deref_mut()
    }

    pub fn flow_audio_seconds(&self) -> f64 {
        self.flow_engine.as_ref().map_or(0., |engine| {
            engine.shared.rendered_frames() as f64 / engine.sample_rate as f64
        })
    }

    /// The track loaded on a deck, for drawing its waveform.
    pub fn track(&self, deck: usize) -> Option<&Arc<Track>> {
        self.decks.get(deck)?.track.as_ref()
    }

    pub fn quantize_enabled(&self, deck: usize) -> bool {
        self.decks
            .get(deck)
            .is_some_and(|control| control.quantize_enabled)
    }

    /// Explain why Rhythm Shift cannot yet start on this deck.
    pub fn rhythm_shift_readiness(&self, deck: usize) -> Result<(), &'static str> {
        let control = self.decks.get(deck).ok_or("That deck is unavailable.")?;
        if !self.rhythm_pack_loaded {
            return Err("Select a Rhythm Shift pack first.");
        }
        let track = control
            .track
            .as_ref()
            .ok_or("Load a track on this deck first.")?;
        if !track.stems_ready() {
            return Err(
                "This deck's drum stem is not ready yet. Wait for stem preparation to finish, then try again.",
            );
        }
        if control.grid.is_none() {
            return Err(
                "This track has no beat grid yet. Analyse it or set its beat grid before starting Rhythm Shift.",
            );
        }
        Ok(())
    }

    /// Whether replacing this playing deck could interrupt the master output.
    /// Use the signal route, not an instantaneous meter: quiet beats and breaks
    /// must not bypass a live-deck warning. Fully closed controls are safe.
    pub fn deck_has_open_output(&mut self, deck: usize) -> bool {
        let state = self.state();
        let Some(channel) = state.decks.get(deck) else {
            return false;
        };
        (channel.playing || channel.effect_tail || channel.peak > 0.00001)
            && channel.track.is_some()
            && channel.volume > 0.
            && state.master_gain > 0.
            && mixer::routed_crossfader_gain(
                deck,
                state.crossfader_routing,
                mixer::crossfader_gains(state.crossfader, state.crossfader_curve),
            ) > 1e-6
            && if channel.effect_tail
                || channel.peak > 0.00001
                || channel
                    .effects
                    .iter()
                    .any(|fx| fx.enabled && fx.amount > 0. && fx.kind.has_tail())
            {
                true
            } else if channel.eq_mode == EqMode::Classic {
                channel.eq.iter().any(|gain| *gain > 0.)
                    && (!channel.stems_ready || channel.stem_gains.iter().any(|gain| *gain > 0.))
            } else {
                !channel.stems_ready || channel.stem_gains.iter().any(|gain| *gain > 0.)
            }
    }

    /// Loads a track onto a deck. It may still be decoding.
    pub fn load_track(&mut self, deck: usize, track: Arc<Track>) -> Result<(), Rejection> {
        self.install_track(deck, track, None)
    }

    /// Audition a track on the headphone cue bus without loading a deck.
    pub fn preview(&mut self, track: Option<Arc<Track>>) -> Result<(), Rejection> {
        self.send(Command::Preview {
            track: track.clone(),
        })?;
        self.preview_track = track;
        Ok(())
    }

    pub fn preview_skip(&mut self, seconds: f64) -> Result<(), Rejection> {
        if self.preview_track.is_some() {
            self.send(Command::PreviewSeek {
                frames: (seconds.max(0.) * self.sample_rate as f64) as usize,
            })?;
        }
        Ok(())
    }

    fn install_track(
        &mut self,
        deck: usize,
        track: Arc<Track>,
        grid: Option<djcraft_protocol::BeatGrid>,
    ) -> Result<(), Rejection> {
        if deck >= DECKS {
            return Err(Rejection::UnknownDeck);
        }
        if self.commands.slots() < 3 {
            return Err(Rejection::Busy);
        }
        self.send(Command::Load {
            deck,
            track: track.clone(),
        })?;
        self.send(Command::Trim { deck, gain: 1. })?;
        self.send(Command::RhythmGrid { deck, grid })?;
        let control = &mut self.decks[deck];
        control.auto_trim = true;
        control.loudness_applied = false;
        control.processed_peak = None;
        control.trim_refresh_live = false;
        control.trim_db = 0.;
        control.grid = grid;
        control.track = Some(track);
        control.path = None;
        control.last_load = None;
        control.hot_cues = [None; djcraft_protocol::HOT_CUES];
        control.cue_appearance = Default::default();
        control.loop_region = None;
        control.stem_gains = [1.; 4];
        control.loading = None;
        control.error = None;
        Ok(())
    }

    /// Applies an action on behalf of a participant with the given role.
    pub fn apply(&mut self, role: Role, action: Action) -> Result<(), Rejection> {
        if !role.allows(&action) {
            return Err(Rejection::NotPermitted);
        }
        match action {
            Action::Host { .. } => Err(Rejection::NotPermitted),
            Action::Mixer {
                action: MixerAction::Sampler { action },
            } => self.apply_sampler(action),
            Action::Mixer {
                action: MixerAction::SetTrackPreparation { path, preparation },
            } => {
                if path.is_empty() || !preparation.valid() {
                    return Err(Rejection::InvalidValue);
                }
                self.preparations.insert(path, preparation);
                if !self.automix.state.transitioning {
                    self.automix.state.plan = None;
                }
                Ok(())
            }
            Action::Mixer {
                action:
                    action @ (MixerAction::AutomixSmart { .. }
                    | MixerAction::AutomixEnqueue { .. }
                    | MixerAction::AutomixRemove { .. }
                    | MixerAction::AutomixMove { .. }
                    | MixerAction::AutomixClear
                    | MixerAction::AutomixStart
                    | MixerAction::AutomixStop
                    | MixerAction::AutomixNext
                    | MixerAction::AutomixFadeTime { .. }),
            } => self.automix_action(action),
            Action::Deck { deck, action } => {
                let deck = deck as usize;
                if deck >= DECKS {
                    return Err(Rejection::UnknownDeck);
                }
                if self.automix.state.enabled
                    && !(self.automix.waiting_for_deck && matches!(action, DeckAction::Pause))
                    && !matches!(
                        action,
                        DeckAction::SetBeatGrid { .. }
                            | DeckAction::SetTempoRange { .. }
                            | DeckAction::EndNudge
                            | DeckAction::SetHotCues { .. }
                            | DeckAction::SetCueAppearance { .. }
                            | DeckAction::SetEffectTempo { .. }
                            | DeckAction::LoadSample { .. }
                            | DeckAction::DefaultSample { .. }
                            | DeckAction::CaptureSample { .. }
                            | DeckAction::Sample { .. }
                            | DeckAction::ClearSample { .. }
                    )
                {
                    self.stop_automix("Manual deck control · automix stopped")?;
                }
                self.apply_deck(deck, action)
            }
            Action::Mixer {
                action: MixerAction::SetCrossfader { position },
            } => {
                let position = unit_level(position)?;
                if self.automix.state.enabled {
                    self.stop_automix("Manual crossfader control · automix stopped")?;
                }
                self.send(Command::Crossfader { position })?;
                self.crossfader = position;
                Ok(())
            }
            Action::Mixer {
                action: MixerAction::SetCrossfaderRouting { routing },
            } => {
                if (routing.left | routing.right) & !0b1111 != 0 {
                    return Err(Rejection::InvalidValue);
                }
                if self.automix.state.enabled {
                    self.stop_automix("Manual crossfader routing · automix stopped")?;
                }
                self.send(Command::CrossfaderRouting { routing })?;
                self.crossfader_routing = routing;
                Ok(())
            }
            Action::Mixer {
                action: MixerAction::SetCrossfaderCurve { curve },
            } => {
                if self.automix.state.enabled {
                    self.stop_automix("Manual curve control · automix stopped")?;
                }
                self.send(Command::CrossfaderCurve { curve })?;
                self.crossfader_curve = curve;
                Ok(())
            }
            Action::Mixer {
                action: MixerAction::ToggleColourFxBypass,
            } => {
                let bypassed = !self.colour_fx_bypassed;
                let states = std::array::from_fn(|deck| {
                    let mut state = self.decks[deck].colour_fx;
                    state.enabled &= !bypassed;
                    state
                });
                self.send(Command::ColourFxAll { states })?;
                self.colour_fx_bypassed = bypassed;
                Ok(())
            }
            Action::Mixer {
                action: MixerAction::SetBeatFx { state },
            } => {
                if matches!(state.target, djcraft_protocol::BeatFxTarget::Deck(deck) if usize::from(deck) >= DECKS)
                {
                    return Err(Rejection::UnknownDeck);
                }
                unit_level(state.amount)?;
                if !(0.125..=32.).contains(&state.beats) || (state.enabled && state.kind.is_none())
                {
                    return Err(Rejection::InvalidValue);
                }
                use djcraft_protocol::BeatFxTarget;
                let retired = match self.beat_fx.target {
                    BeatFxTarget::Deck(deck)
                        if self.beat_fx.kind.is_some()
                            && (self.beat_fx.target != state.target || state.kind.is_none()) =>
                    {
                        let deck = usize::from(deck);
                        let mut effect = self.decks[deck].effects[0];
                        effect.enabled = false;
                        effect.beats = self.decks[deck].effect_beats;
                        Some((deck, effect))
                    }
                    _ => None,
                };
                let slot = match state.target {
                    BeatFxTarget::Deck(deck) => {
                        let deck = usize::from(deck);
                        let previous = (state.target == self.beat_fx.target
                            && self.beat_fx.kind == state.kind)
                            .then_some(self.decks[deck].effects[0]);
                        state.effect(previous).map(|effect| (deck, effect))
                    }
                    _ => None,
                };
                self.send(Command::BeatFx {
                    state,
                    retired,
                    slot,
                })?;
                for (deck, effect) in [retired, slot].into_iter().flatten() {
                    self.decks[deck].effects[0] = effect;
                }
                self.beat_fx = state;
                Ok(())
            }
            Action::Mixer {
                action: MixerAction::SetMasterGain { level },
            } => {
                let level = unit_level(level)?;
                self.send(Command::MasterGain { level })?;
                self.master_gain = level;
                Ok(())
            }
            Action::Mixer {
                action: MixerAction::SetBoothGain { level },
            } => {
                let level = unit_level(level)?;
                self.send(Command::BoothGain { level })?;
                self.booth_gain = level;
                Ok(())
            }
            Action::Mixer {
                action: MixerAction::SetSamplerGain { level },
            } => {
                let level = unit_level(level)?;
                self.send(Command::SamplerGain { level })?;
                self.sampler_gain = level;
                Ok(())
            }
            Action::Mixer {
                action: MixerAction::SetFlowGain { level },
            } => {
                let level = unit_level(level)?;
                self.send(Command::FlowGain { level })?;
                Ok(())
            }
            Action::Mixer {
                action: MixerAction::ToggleMasterCue,
            } => {
                let enabled = !self.master_cue_enabled;
                self.send(Command::MasterCue { enabled })?;
                self.master_cue_enabled = enabled;
                Ok(())
            }
            Action::Mixer {
                action: MixerAction::SetMonitor { monitor },
            } => {
                if monitor.deck as usize >= DECKS {
                    return Err(Rejection::UnknownDeck);
                }
                if monitor
                    .cue_decks
                    .is_some_and(|mask| mask & !((1 << DECKS) - 1) != 0)
                {
                    return Err(Rejection::InvalidValue);
                }
                unit_level(monitor.mix)?;
                unit_level(monitor.gain)?;
                self.send(Command::Monitor { monitor })?;
                self.monitor = monitor;
                Ok(())
            }
        }
    }

    fn apply_sampler(&mut self, action: djcraft_protocol::SamplerAction) -> Result<(), Rejection> {
        use djcraft_protocol::SamplerAction;
        match action {
            SamplerAction::Capture {
                deck,
                slot,
                start,
                end,
            } => {
                let control = self
                    .decks
                    .get(deck as usize)
                    .ok_or(Rejection::UnknownDeck)?;
                if !control.track.as_ref().is_some_and(|t| t.stems_ready())
                    || control.stem_gains.iter().all(|g| *g == 0.)
                {
                    return Err(Rejection::InvalidValue);
                }
                self.apply_deck(
                    deck as usize,
                    DeckAction::CaptureSample { slot, start, end },
                )
            }
            SamplerAction::Load { slot, path } => {
                self.request_sample(slot as usize, sampler::Source::File(path.into()))
            }
            SamplerAction::Clear { slot } => {
                self.request_sample(slot as usize, sampler::Source::Clear)
            }
            SamplerAction::SetPlayback { slot, mode } => {
                if slot >= 16 {
                    return Err(Rejection::InvalidValue);
                }
                let mut modes = self.sample_playback;
                modes[slot as usize] = mode;
                if let Err(error) = self.sample_banks.save_playback(&modes) {
                    self.sampler_error = Some(error);
                    return Err(Rejection::InvalidValue);
                }
                self.sample_playback = modes;
                self.sampler_error = None;
                Ok(())
            }
            SamplerAction::Play {
                slot,
                play,
                restart,
                repeat,
                period_seconds,
                level,
            } => {
                if slot >= 16
                    || !level.is_finite()
                    || !(0. ..=1.).contains(&level)
                    || period_seconds.is_some_and(|period| !period.is_finite() || period <= 0.)
                {
                    return Err(Rejection::InvalidValue);
                }
                if self.sample_loading[slot as usize] {
                    return Err(Rejection::Busy);
                }
                self.send(Command::Sample {
                    slot: slot as usize,
                    play,
                    restart,
                    repeat,
                    period_frames: period_seconds.map(|seconds| seconds * self.sample_rate as f64),
                    level,
                })
            }
            SamplerAction::StopAll => {
                if self.commands.slots() < 16 {
                    return Err(Rejection::Busy);
                }
                for slot in 0..16 {
                    self.send(Command::Sample {
                        slot,
                        play: false,
                        restart: false,
                        repeat: false,
                        period_frames: None,
                        level: 0.,
                    })?;
                }
                Ok(())
            }
            SamplerAction::RenameBank { id, name } => {
                let mut banks = self.sample_banks.clone();
                if let Err(error) = banks.rename(&id, name).and_then(|_| banks.save()) {
                    self.sampler_error = Some(error);
                    return Err(Rejection::InvalidValue);
                }
                self.sample_banks = banks;
                self.sampler_error = None;
                Ok(())
            }
            action => {
                let mut banks = self.sample_banks.clone();
                match action {
                    SamplerAction::SelectBank { id } => {
                        if !banks.entries.iter().any(|b| b.id == id) {
                            return Err(Rejection::InvalidValue);
                        }
                        if banks.selected == id {
                            return Ok(());
                        }
                        banks.selected = id;
                    }
                    SamplerAction::CreateBank { name } => {
                        if let Err(error) = banks.create(name) {
                            self.sampler_error = Some(error);
                            return Err(Rejection::InvalidValue);
                        }
                    }
                    _ => unreachable!(),
                }
                if self.commands.slots() < 16 {
                    return Err(Rejection::Busy);
                }
                let playback = match banks.load_playback() {
                    Ok(modes) => modes,
                    Err(error) => {
                        self.sampler_error = Some(error);
                        return Err(Rejection::InvalidValue);
                    }
                };
                if let Err(error) = banks.save() {
                    self.sampler_error = Some(error);
                    return Err(Rejection::InvalidValue);
                }
                let requests = (0..16)
                    .map(|slot| sampler::Request {
                        slot,
                        revision: self.sample_revision[slot] + 1,
                        source: if banks.selected == "default" {
                            sampler::Source::Restore
                        } else {
                            sampler::Source::RestoreEmpty
                        },
                        root: banks.path(),
                    })
                    .collect();
                let worker = self
                    .sample_worker
                    .get_or_insert_with(|| sampler::Worker::new(self.sample_rate));
                if worker.tx.try_send(requests).is_err() {
                    let _ = self.sample_banks.save();
                    return Err(Rejection::Busy);
                }
                // A single ordered worker serializes old writes before new bank restores.
                // Only the sampler voices stop; music decks and Automix remain untouched.
                self.sample_pending = None;
                for slot in 0..16 {
                    self.sample_revision[slot] += 1;
                    self.sample_loading[slot] = true;
                    self.sample_names[slot].clear();
                    self.sample_errors[slot] = None;
                    self.send(Command::ClearSample { slot })?;
                }
                self.sample_banks = banks;
                self.sample_playback = playback;
                self.sampler_error = None;
                Ok(())
            }
        }
    }

    fn apply_deck(&mut self, deck: usize, action: DeckAction) -> Result<(), Rejection> {
        match action {
            DeckAction::SetRhythmShift { enabled } => {
                if enabled && self.rhythm_shift_readiness(deck).is_err() {
                    return Err(Rejection::InvalidValue);
                }
                self.send(Command::RhythmEnable { deck, enabled })?;
                self.decks[deck].rhythm_shift = enabled;
                Ok(())
            }
            DeckAction::SetRhythmGain { level } => {
                if !level.is_finite() || !(0. ..=2.).contains(&level) {
                    return Err(Rejection::InvalidValue);
                }
                self.send(Command::RhythmGain { deck, level })?;
                self.decks[deck].rhythm_gain = level;
                Ok(())
            }
            DeckAction::TriggerRhythmRoll { slot } => {
                if slot >= 4 || !self.decks[deck].rhythm_shift {
                    return Err(Rejection::InvalidValue);
                }
                self.send(Command::RhythmRoll {
                    deck,
                    slot: slot as usize,
                })
            }
            DeckAction::SetBeatGrid { grid } => {
                if grid.is_some_and(|g| !g.valid()) {
                    return Err(Rejection::InvalidValue);
                }
                if self.decks[deck].grid != grid && !self.automix.state.transitioning {
                    self.automix.state.plan = None;
                }
                self.decks[deck].grid = grid;
                self.send(Command::RhythmGrid { deck, grid })?;
                Ok(())
            }
            DeckAction::LoadSample { slot, path } => {
                self.request_sample(slot as usize, sampler::Source::File(path.into()))
            }
            DeckAction::DefaultSample { slot } => {
                if slot as usize >= sampler::DEFAULTS.len() {
                    return Err(Rejection::InvalidValue);
                }
                self.request_sample(slot as usize, sampler::Source::Default)
            }
            DeckAction::CaptureSample { slot, start, end } => {
                // Snapshot the selection now: saved samples never follow later deck changes.
                let gains = self.decks[deck].stem_gains;
                let track = self.decks[deck]
                    .track
                    .as_ref()
                    .ok_or(Rejection::InvalidValue)?;
                if slot >= 16
                    || !start.is_finite()
                    || !end.is_finite()
                    || start < 0.
                    || end - start < 0.01
                    || end - start > 120.
                    || end > track.decoded_seconds()
                {
                    return Err(Rejection::InvalidValue);
                }
                if self.sample_worker.is_some() {
                    return self.request_sample(
                        slot as usize,
                        sampler::Source::Capture {
                            track: track.clone(),
                            start,
                            end,
                            gains,
                        },
                    );
                }
                self.sample_names[slot as usize] =
                    sampler::capture_name(&track.title, start, gains);
                self.send(Command::CaptureSample {
                    slot: slot as usize,
                    track: track.clone(),
                    start: start * self.sample_rate as f64,
                    end: end * self.sample_rate as f64,
                    gains,
                })
            }
            DeckAction::Sample {
                slot,
                play,
                restart,
                repeat,
                level,
            } => {
                if slot >= 16 || !level.is_finite() || !(0. ..=1.).contains(&level) {
                    return Err(Rejection::InvalidValue);
                }
                self.send(Command::Sample {
                    slot: slot as usize,
                    play,
                    restart,
                    repeat,
                    period_frames: None,
                    level,
                })
            }
            DeckAction::ClearSample { slot } => {
                if slot >= 16 {
                    return Err(Rejection::InvalidValue);
                }
                if self.sample_worker.is_some() {
                    return self.request_sample(slot as usize, sampler::Source::Clear);
                }
                self.sample_names[slot as usize].clear();
                self.send(Command::ClearSample {
                    slot: slot as usize,
                })
            }
            DeckAction::AutoScratch {
                pattern,
                beat_seconds,
                first_beat,
                quantize,
                over,
            } => {
                if pattern.is_some_and(|p| p >= 8)
                    || !beat_seconds.is_finite()
                    || !(0.1..=3.).contains(&beat_seconds)
                    || !first_beat.is_finite()
                {
                    return Err(Rejection::InvalidValue);
                }
                self.send(Command::AutoScratch {
                    deck,
                    pattern,
                    beat: beat_seconds * self.sample_rate as f64,
                    first: first_beat * self.sample_rate as f64,
                    quantize: quantize && self.decks[deck].quantize_enabled,
                    over,
                })
            }
            DeckAction::SetCueAppearance { slot, appearance } => {
                if slot as usize >= djcraft_protocol::HOT_CUES
                    || appearance.label.chars().count() > 48
                    || appearance.label.chars().any(char::is_control)
                    || appearance.colour.is_some_and(|c| c > 0xffffff)
                {
                    return Err(Rejection::InvalidValue);
                }
                self.decks[deck].cue_appearance[slot as usize] = appearance;
                Ok(())
            }
            DeckAction::SetHotCues { cues } => {
                if cues.iter().flatten().any(|cue| {
                    !cue.seconds.is_finite()
                        || cue.seconds < 0.
                        || cue
                            .loop_end
                            .is_some_and(|end| !end.is_finite() || end - cue.seconds < 0.01)
                }) {
                    return Err(Rejection::InvalidValue);
                }
                self.decks[deck].hot_cues = cues;
                Ok(())
            }
            DeckAction::CuePreview { seconds, play } => {
                let available = self.decks[deck]
                    .track
                    .as_ref()
                    .map_or(0., |t| t.decoded_seconds());
                let minimum = self.decks[deck].grid.map_or(0., |g| -16. * 60. / g.bpm);
                if !seconds.is_finite() || seconds < minimum || seconds > available {
                    return Err(Rejection::InvalidValue);
                }
                self.send(Command::Cue {
                    deck,
                    frame: seconds * self.sample_rate as f64,
                    end: None,
                    play,
                    keep_loop: false,
                    key_shift: None,
                })?;
                self.decks[deck].loop_region = None;
                Ok(())
            }
            DeckAction::PlayKeyboardNote { slot, semitones } => {
                let state = &self.decks[deck];
                let cue = state
                    .hot_cues
                    .get(usize::from(slot))
                    .copied()
                    .flatten()
                    .ok_or(Rejection::InvalidValue)?;
                let available = state
                    .track
                    .as_ref()
                    .map_or(0., |track| track.decoded_seconds());
                if semitones > 12 || !(0. ..available).contains(&cue.seconds) {
                    return Err(Rejection::InvalidValue);
                }
                let key_shift = f32::from(semitones);
                self.send(Command::Cue {
                    deck,
                    frame: cue.seconds * self.sample_rate as f64,
                    end: None,
                    play: true,
                    keep_loop: false,
                    key_shift: Some(key_shift),
                })?;
                self.decks[deck].key_shift = key_shift;
                self.decks[deck].processed_peak = None;
                self.decks[deck].loop_region = None;
                Ok(())
            }
            DeckAction::TriggerHotCue {
                slot,
                play,
                loop_length,
            } => {
                let cue = self.decks[deck]
                    .hot_cues
                    .get(slot as usize)
                    .copied()
                    .flatten()
                    .ok_or(Rejection::InvalidValue)?;
                let end = loop_length.map(|len| cue.seconds + len).or(cue.loop_end);
                let available = self.decks[deck]
                    .track
                    .as_ref()
                    .map_or(0., |t| t.decoded_seconds());
                if cue.seconds >= available
                    || end.is_some_and(|end| {
                        !end.is_finite() || end - cue.seconds < 0.01 || end > available
                    })
                {
                    return Err(Rejection::InvalidValue);
                }
                self.send(Command::Cue {
                    deck,
                    frame: cue.seconds * self.sample_rate as f64,
                    end: end.map(|end| end * self.sample_rate as f64),
                    play,
                    keep_loop: true,
                    key_shift: None,
                })?;
                self.decks[deck].loop_region = end
                    .map(|end| [cue.seconds, end])
                    .or_else(|| mixer::loop_at(self.decks[deck].loop_region, cue.seconds));
                Ok(())
            }
            DeckAction::Jump { seconds } => {
                if !seconds.is_finite() {
                    return Err(Rejection::InvalidValue);
                }
                self.send(Command::Jump {
                    deck,
                    frames: seconds * self.sample_rate as f64,
                })?;
                self.decks[deck].loop_region = None;
                Ok(())
            }
            DeckAction::StartPadLoop { start, end, roll } => {
                let available = self.decks[deck]
                    .track
                    .as_ref()
                    .map_or(0., |t| t.decoded_seconds());
                if !start.is_finite()
                    || !end.is_finite()
                    || start < 0.
                    || end - start < 0.01
                    || end > available
                {
                    return Err(Rejection::InvalidValue);
                }
                self.send(Command::PadLoop {
                    deck,
                    start: start * self.sample_rate as f64,
                    end: end * self.sample_rate as f64,
                    roll,
                })?;
                self.decks[deck].loop_region = Some([start, end]);
                self.decks[deck].loop_roll = roll;
                Ok(())
            }
            DeckAction::ArmLoop { start, end } => {
                let available = self.decks[deck]
                    .track
                    .as_ref()
                    .map_or(0., |t| t.decoded_seconds());
                if !start.is_finite()
                    || !end.is_finite()
                    || start < 0.
                    || end - start < 0.01
                    || end > available
                {
                    return Err(Rejection::InvalidValue);
                }
                self.send(Command::ArmLoop {
                    deck,
                    start: start * self.sample_rate as f64,
                    end: end * self.sample_rate as f64,
                })?;
                self.decks[deck].loop_region = Some([start, end]);
                self.decks[deck].loop_roll = false;
                Ok(())
            }
            DeckAction::SetLoop { start, end } => {
                let available = self.decks[deck]
                    .track
                    .as_ref()
                    .map_or(0., |t| t.decoded_frames() as f64 / self.sample_rate as f64);
                if !start.is_finite()
                    || !end.is_finite()
                    || start < 0.
                    || end - start < 0.01
                    || end > available
                {
                    return Err(Rejection::InvalidValue);
                }
                self.send(Command::Loop {
                    deck,
                    region: Some([
                        start * self.sample_rate as f64,
                        end * self.sample_rate as f64,
                    ]),
                })?;
                self.decks[deck].loop_region = Some([start, end]);
                Ok(())
            }
            DeckAction::SetEffectTempo { bpm } => {
                if bpm.is_some_and(|bpm| !bpm.is_finite() || !(40.0..=300.0).contains(&bpm)) {
                    return Err(Rejection::InvalidValue);
                }
                self.send(Command::EffectTempo { deck, bpm })
            }
            DeckAction::SetEffectBeats { beats } => {
                if !beats.is_finite() || !(0.125..=32.).contains(&beats) {
                    return Err(Rejection::InvalidValue);
                }
                self.send(Command::EffectBeats { deck, beats })?;
                self.decks[deck].effect_beats = beats;
                if self.beat_fx.target == djcraft_protocol::BeatFxTarget::Deck(deck as u8)
                    && self.beat_fx.kind.is_some()
                {
                    self.beat_fx.beats = beats;
                }
                for effect in &mut self.decks[deck].effects {
                    effect.beats = beats;
                }
                for effect in &mut self.decks[deck].stem_effects {
                    effect.beats = beats;
                }
                Ok(())
            }
            DeckAction::SetColourFx { state } => {
                if !state.position.is_finite()
                    || !(0.0..=1.).contains(&state.position)
                    || state.selected & !127 != 0
                {
                    return Err(Rejection::InvalidValue);
                }
                let effective = djcraft_protocol::ColourFxState {
                    enabled: state.enabled && !self.colour_fx_bypassed,
                    ..state
                };
                self.send(Command::ColourFx {
                    deck,
                    state: effective,
                })?;
                self.decks[deck].colour_fx = state;
                Ok(())
            }
            DeckAction::SetStemEffect { stem, mut effect } => {
                if stem >= 4
                    || !effect.feedback.is_finite()
                    || !(0.0..=0.9).contains(&effect.feedback)
                    || !effect.resonance.is_finite()
                    || !(0.0..=1.0).contains(&effect.resonance)
                    || !effect.beats.is_finite()
                    || !(0.125..=32.).contains(&effect.beats)
                    || !effect.amount.is_finite()
                    || !(0.0..=1.).contains(&effect.amount)
                    || !effect.parameter.is_finite()
                    || !(0.0..=1.).contains(&effect.parameter)
                {
                    return Err(Rejection::InvalidValue);
                }
                effect.beats = self.decks[deck].effect_beats;
                self.send(Command::StemEffect {
                    deck,
                    stem: stem as usize,
                    effect,
                })?;
                self.decks[deck].stem_effects[stem as usize] = effect;
                Ok(())
            }
            DeckAction::SetEffect { slot, mut effect } => {
                if slot as usize >= djcraft_protocol::EFFECT_SLOTS
                    || !effect.feedback.is_finite()
                    || !(0.0..=0.9).contains(&effect.feedback)
                    || !effect.resonance.is_finite()
                    || !(0.0..=1.0).contains(&effect.resonance)
                    || !effect.beats.is_finite()
                    || !(0.125..=32.0).contains(&effect.beats)
                    || !effect.amount.is_finite()
                    || !effect.parameter.is_finite()
                    || !(0.0..=1.0).contains(&effect.amount)
                    || !(0.0..=1.0).contains(&effect.parameter)
                {
                    return Err(Rejection::InvalidValue);
                }
                let beat_fx_slot = slot == 0
                    && self.beat_fx.target == djcraft_protocol::BeatFxTarget::Deck(deck as u8)
                    && self.beat_fx.kind.is_some();
                effect.beats = if beat_fx_slot {
                    self.beat_fx.beats
                } else {
                    self.decks[deck].effect_beats
                };
                self.send(Command::Effect {
                    deck,
                    slot: slot as usize,
                    effect,
                })?;
                self.decks[deck].effects[slot as usize] = effect;
                if self.decks[deck]
                    .pad_fx_hold
                    .is_some_and(|(_, held_slot, _)| held_slot == slot as usize)
                {
                    self.decks[deck].pad_fx_hold = None;
                }
                if beat_fx_slot {
                    self.beat_fx.kind = Some(effect.kind);
                    self.beat_fx.enabled = effect.enabled;
                    self.beat_fx.amount = if effect.kind == djcraft_protocol::EffectKind::PitchShift
                    {
                        ((effect.parameter - 0.5) * 2.).clamp(0., 1.)
                    } else {
                        effect.amount
                    };
                }
                Ok(())
            }
            DeckAction::PadFx { pad, pressed } => {
                if pad as usize >= djcraft_protocol::PAD_EFFECTS.len() {
                    return Err(Rejection::InvalidValue);
                }
                if !pressed {
                    if self.decks[deck]
                        .pad_fx_hold
                        .is_some_and(|(held_pad, _, _)| held_pad == pad)
                    {
                        let (_, slot, previous) = self.decks[deck].pad_fx_hold.take().unwrap();
                        self.apply_deck(
                            deck,
                            DeckAction::SetEffect {
                                slot: slot as u8,
                                effect: previous,
                            },
                        )?;
                    }
                    return Ok(());
                }
                if self.decks[deck].track.is_none() {
                    return Err(Rejection::InvalidValue);
                }
                if let Some((held_pad, _, _)) = self.decks[deck].pad_fx_hold {
                    if held_pad == pad {
                        return Ok(());
                    }
                    self.apply_deck(
                        deck,
                        DeckAction::PadFx {
                            pad: held_pad,
                            pressed: false,
                        },
                    )?;
                }
                let slot = self.decks[deck]
                    .effects
                    .iter()
                    .position(|fx| !fx.enabled)
                    .ok_or(Rejection::Busy)?;
                let previous = self.decks[deck].effects[slot];
                let kind = djcraft_protocol::PAD_EFFECTS[pad as usize];
                let effect = djcraft_protocol::EffectState {
                    kind,
                    enabled: true,
                    sync: self.decks[deck].grid.is_some(),
                    beats: 0.5,
                    amount: if matches!(
                        kind,
                        djcraft_protocol::EffectKind::Brake
                            | djcraft_protocol::EffectKind::BeatRepeat
                    ) {
                        1.
                    } else {
                        0.5
                    },
                    ..djcraft_protocol::EffectState::default()
                };
                self.apply_deck(
                    deck,
                    DeckAction::SetEffect {
                        slot: slot as u8,
                        effect,
                    },
                )?;
                self.decks[deck].pad_fx_hold = Some((pad, slot, previous));
                Ok(())
            }
            DeckAction::SetLoopRoll { enabled } => {
                self.send(Command::LoopRoll { deck, enabled })?;
                self.decks[deck].loop_roll = enabled;
                Ok(())
            }
            DeckAction::ClearLoop => {
                self.send(Command::Loop { deck, region: None })?;
                self.decks[deck].loop_region = None;
                Ok(())
            }
            DeckAction::Unload => {
                if let Some((pad, _, _)) = self.decks[deck].pad_fx_hold {
                    self.apply_deck(
                        deck,
                        DeckAction::PadFx {
                            pad,
                            pressed: false,
                        },
                    )?;
                }
                self.send(Command::Unload { deck })?;
                let control = &mut self.decks[deck];
                control.rhythm_shift = false;
                control.slip_enabled = false;
                control.track = None;
                control.path = None;
                control.requested_path = None;
                control.loading = None;
                control.last_load = None;
                control.error = None;
                control.grid = None;
                control.loop_region = None;
                control.hot_cues = [None; djcraft_protocol::HOT_CUES];
                control.cue_appearance = Default::default();
                control.processed_peak = None;
                control.loudness_applied = false;
                if !self.automix.state.transitioning {
                    self.automix.state.plan = None;
                }
                Ok(())
            }
            DeckAction::Load { path } => {
                if let Some((pad, _, _)) = self.decks[deck].pad_fx_hold {
                    self.apply_deck(
                        deck,
                        DeckAction::PadFx {
                            pad,
                            pressed: false,
                        },
                    )?;
                }
                self.send(Command::RhythmGrid { deck, grid: None })?;
                self.decks[deck].grid = None;
                self.decks[deck].rhythm_shift = false;
                self.decks[deck].slip_enabled = false;
                self.decks[deck].requested_path = Some(path.clone());
                let load_id = self.next_load_id;
                self.next_load_id += 1;
                self.decks[deck].loading = Some(load_id);
                self.decks[deck].last_load = Some(load_id);
                self.decks[deck].error = None;
                let sample_rate = self.sample_rate;
                let loaded = self.loaded_tx.clone();
                let cache_dir = self.cache_dir.clone();
                std::thread::spawn(move || {
                    let send = |result| {
                        let _ = loaded.send(Loaded {
                            deck,
                            load_id,
                            result,
                        });
                    };
                    // The track is handed over as soon as it is playable;
                    // decoding carries on in this thread.
                    let result = Track::load(
                        &PathBuf::from(path),
                        sample_rate,
                        cache_dir.as_deref(),
                        |track| send(Ok(track)),
                    );
                    if let Err(error) = result {
                        send(Err(error));
                    }
                });
                Ok(())
            }
            DeckAction::Play => self.send(Command::Play { deck }),
            DeckAction::Pause => self.send(Command::Pause { deck }),
            DeckAction::Seek { seconds } => {
                if !seconds.is_finite() {
                    return Err(Rejection::InvalidValue);
                }
                let minimum = self.decks[deck].grid.map_or(0., |g| -16. * 60. / g.bpm);
                let seconds = seconds.max(minimum);
                let frame = seconds * self.sample_rate as f64;
                self.send(Command::Seek { deck, frame })?;
                self.decks[deck].loop_region =
                    mixer::loop_at(self.decks[deck].loop_region, seconds);
                Ok(())
            }
            DeckAction::SetTempo { ratio } => {
                if !(MIN_TEMPO..=MAX_TEMPO).contains(&ratio) {
                    return Err(Rejection::InvalidValue);
                }
                self.send(Command::Tempo { deck, ratio })?;
                if self.decks[deck].tempo != ratio {
                    self.decks[deck].processed_peak = None;
                    self.decks[deck].trim_refresh_live = true;
                    self.decks[deck].loudness_applied = false;
                }
                self.decks[deck].tempo = ratio;
                Ok(())
            }
            DeckAction::Nudge { seconds } => {
                if !(-0.5..=0.5).contains(&seconds) {
                    return Err(Rejection::InvalidValue);
                }
                self.send(Command::Nudge {
                    deck,
                    frames: seconds * self.sample_rate as f64,
                    transient: false,
                })
            }
            DeckAction::PitchBend { seconds } => {
                if !(-0.5..=0.5).contains(&seconds) {
                    return Err(Rejection::InvalidValue);
                }
                self.send(Command::Nudge {
                    deck,
                    frames: seconds * self.sample_rate as f64,
                    transient: true,
                })
            }
            DeckAction::EndNudge => self.send(Command::EndNudge { deck }),
            DeckAction::Sync {
                ratio,
                offset_seconds,
            } => {
                if !(MIN_TEMPO..=MAX_TEMPO).contains(&ratio)
                    || !(-0.5..=0.5).contains(&offset_seconds)
                {
                    return Err(Rejection::InvalidValue);
                }
                self.send(Command::Sync {
                    deck,
                    ratio,
                    frames: offset_seconds * self.sample_rate as f64,
                })?;
                if self.decks[deck].tempo != ratio {
                    self.decks[deck].processed_peak = None;
                    self.decks[deck].trim_refresh_live = true;
                    self.decks[deck].loudness_applied = false;
                }
                self.decks[deck].tempo = ratio;
                Ok(())
            }
            DeckAction::SetKeyShift { semitones } => {
                if !(-12.0..=12.0).contains(&semitones) {
                    return Err(Rejection::InvalidValue);
                }
                self.send(Command::KeyShift { deck, semitones })?;
                self.decks[deck].key_shift = semitones;
                self.decks[deck].processed_peak = None;
                Ok(())
            }
            DeckAction::SetTempoRange { range } => {
                self.decks[deck].tempo_range = range;
                Ok(())
            }
            DeckAction::SetKeyLock { on } => {
                self.send(Command::KeyLock { deck, on })?;
                if self.decks[deck].key_lock != on {
                    self.decks[deck].processed_peak = None;
                    self.decks[deck].trim_refresh_live = true;
                    self.decks[deck].loudness_applied = false;
                }
                self.decks[deck].key_lock = on;
                Ok(())
            }
            DeckAction::SetQuantize { enabled } => {
                self.decks[deck].quantize_enabled = enabled;
                Ok(())
            }
            DeckAction::SetSlip { enabled } => {
                self.send(Command::Slip { deck, enabled })?;
                self.decks[deck].slip_enabled = enabled;
                Ok(())
            }
            DeckAction::SlipReturn => self.send(Command::SlipReturn { deck }),
            DeckAction::SetVolume { level } => {
                let level = unit_level(level)?;
                self.send(Command::Volume { deck, level })?;
                self.decks[deck].volume = level;
                Ok(())
            }
            DeckAction::Reset => {
                self.apply_deck(deck, DeckAction::SetVolume { level: 0. })?;
                let mode = self.decks[deck].eq_mode;
                self.send(Command::EqMode {
                    deck,
                    mode,
                    eq: [1.; 3],
                })?;
                self.decks[deck].eq = [1.; 3];
                self.decks[deck].stem_gains = [1.; 4];
                for slot in 0..djcraft_protocol::EFFECT_SLOTS {
                    let effect = self.decks[deck].effects[slot];
                    if effect.enabled {
                        self.apply_deck(
                            deck,
                            DeckAction::SetEffect {
                                slot: slot as u8,
                                effect: djcraft_protocol::EffectState {
                                    enabled: false,
                                    ..effect
                                },
                            },
                        )?;
                    }
                }
                for stem in 0..4 {
                    let effect = self.decks[deck].stem_effects[stem];
                    if effect.enabled {
                        self.apply_deck(
                            deck,
                            DeckAction::SetStemEffect {
                                stem: stem as u8,
                                effect: djcraft_protocol::EffectState {
                                    enabled: false,
                                    ..effect
                                },
                            },
                        )?;
                    }
                }
                let mut colour = self.decks[deck].colour_fx;
                colour.position = 0.5;
                self.apply_deck(deck, DeckAction::SetColourFx { state: colour })
            }
            DeckAction::SetEqMode { mode } => {
                self.send(Command::EqMode {
                    deck,
                    mode,
                    eq: self.decks[deck].eq,
                })?;
                self.decks[deck].eq_mode = mode;
                self.decks[deck].stem_gains = [1.; 4];
                Ok(())
            }
            DeckAction::SetStemGains { gains } => {
                if gains.iter().any(|gain| !(0.0..=2.0).contains(gain)) {
                    return Err(Rejection::InvalidValue);
                }
                if !self.decks[deck]
                    .track
                    .as_ref()
                    .is_some_and(|track| track.stems_ready())
                {
                    return Err(Rejection::InvalidValue);
                }
                self.send(Command::StemGains { deck, gains })?;
                self.decks[deck].stem_gains = gains;
                Ok(())
            }
            DeckAction::SetProcessedPeak { ratio, peak_db } => {
                if !self.decks[deck].key_lock
                    || ratio != self.decks[deck].tempo
                    || !peak_db.is_finite()
                    || !(-100.0..=40.0).contains(&peak_db)
                {
                    return Err(Rejection::InvalidValue);
                }
                self.decks[deck].processed_peak = Some((ratio, peak_db));
                if self.decks[deck].auto_trim {
                    if let Some(report) = self.decks[deck].loudness() {
                        let db = report.recommended_trim();
                        self.send(Command::Trim {
                            deck,
                            gain: 10f32.powf(db / 20.),
                        })?;
                        self.decks[deck].trim_db = db;
                        self.decks[deck].loudness_applied = true;
                    }
                }
                Ok(())
            }
            DeckAction::SetAutoTrim { enabled } => {
                if enabled {
                    if let Some(report) = self.decks[deck].loudness() {
                        let db = report.recommended_trim();
                        self.send(Command::Trim {
                            deck,
                            gain: 10f32.powf(db / 20.),
                        })?;
                        self.decks[deck].trim_db = db;
                        self.decks[deck].loudness_applied = true;
                    }
                }
                self.decks[deck].auto_trim = enabled;
                Ok(())
            }
            DeckAction::SetTrim { db } => {
                if !(-12.0..=12.0).contains(&db) {
                    return Err(Rejection::InvalidValue);
                }
                self.send(Command::Trim {
                    deck,
                    gain: 10f32.powf(db / 20.),
                })?;
                self.decks[deck].trim_db = db;
                self.decks[deck].auto_trim = false;
                Ok(())
            }
            DeckAction::SetEq { band, gain } => {
                let mode = self.decks[deck].eq_mode;
                if band >= if mode == EqMode::Classic { 3 } else { 4 }
                    || !gain.is_finite()
                    || !(0.0..=2.0).contains(&gain)
                {
                    return Err(Rejection::InvalidValue);
                }
                if mode == EqMode::Classic {
                    self.send(Command::Eq {
                        deck,
                        band: band as usize,
                        gain,
                    })?;
                    self.decks[deck].eq[band as usize] = gain;
                } else {
                    // High/Mid/Low knobs address the first three displayed stem
                    // groups; Stems mode adds a fourth control at band 3.
                    let control = match band {
                        2 => 0,
                        1 => 1,
                        0 => 2,
                        3 => 3,
                        _ => unreachable!(),
                    };
                    let groups = mode.stem_groups();
                    let mut gains = self.decks[deck].stem_gains;
                    for (source, group) in groups.into_iter().enumerate() {
                        if group == control {
                            gains[source] = gain;
                        }
                    }
                    self.send(Command::StemGains { deck, gains })?;
                    self.decks[deck].stem_gains = gains;
                }
                Ok(())
            }
            DeckAction::ScratchTo { seconds } => {
                if !seconds.is_finite() {
                    return Err(Rejection::InvalidValue);
                }
                let minimum = self.decks[deck].grid.map_or(0., |g| -16. * 60. / g.bpm);
                let seconds = seconds.max(minimum);
                self.send(Command::ScratchTo {
                    deck,
                    frame: seconds * self.sample_rate as f64,
                    velocity: None,
                })?;
                self.decks[deck].loop_region =
                    mixer::loop_at(self.decks[deck].loop_region, seconds);
                Ok(())
            }
            DeckAction::HoldJog => self.send(Command::HoldJog { deck }),
            DeckAction::JogScratch {
                seconds,
                speed,
                interval_seconds,
            } => {
                if !seconds.is_finite()
                    || !speed.is_finite()
                    || !(-MAX_SCRATCH_SPEED..=MAX_SCRATCH_SPEED).contains(&speed)
                    || !(0.001..=0.08).contains(&interval_seconds)
                {
                    return Err(Rejection::InvalidValue);
                }
                self.send(Command::ScratchTo {
                    deck,
                    frame: seconds.max(0.) * self.sample_rate as f64,
                    velocity: Some((
                        speed,
                        (interval_seconds * 1.5).max(0.015) * self.sample_rate as f64,
                    )),
                })?;
                self.decks[deck].loop_region =
                    mixer::loop_at(self.decks[deck].loop_region, seconds);
                Ok(())
            }
            DeckAction::Scratch { speed } => {
                if speed.is_some_and(|s| !(-MAX_SCRATCH_SPEED..=MAX_SCRATCH_SPEED).contains(&s)) {
                    return Err(Rejection::InvalidValue);
                }
                self.send(Command::Scratch { deck, speed })
            }
        }
    }

    fn send(&mut self, command: Command) -> Result<(), Rejection> {
        self.commands.push(command).map_err(|_| Rejection::Busy)
    }

    /// Finishes pending loads and frees tracks the audio thread has let go
    /// of. Called by [`Engine::state`].
    fn poll(&mut self) {
        while self.garbage.pop().is_ok() {}
        loop {
            let ready = self.sample_pending.take().or_else(|| {
                self.sample_worker
                    .as_ref()
                    .and_then(|w| w.rx.try_recv().ok())
            });
            let Some(ready) = ready else {
                break;
            };
            let slot = ready.slot;
            if self.sample_revision[slot] != ready.revision {
                continue;
            }
            if self.commands.slots() == 0 {
                self.sample_pending = Some(ready);
                break;
            }
            self.sample_loading[slot] = false;
            match ready.result {
                Ok(sample) => {
                    let command = if let Some((track, name)) = sample {
                        self.sample_names[slot] = name;
                        Command::CaptureSample {
                            slot,
                            start: 0.,
                            end: track.decoded_frames() as f64,
                            gains: [1.; 4],
                            track,
                        }
                    } else {
                        self.sample_names[slot].clear();
                        Command::ClearSample { slot }
                    };
                    let _ = self.send(command);
                }
                Err(error) => self.sample_errors[slot] = Some(error),
            }
        }
        while let Ok(loaded) = self.loaded_rx.try_recv() {
            if self.decks[loaded.deck].loading != Some(loaded.load_id)
                && !(self.decks[loaded.deck].last_load == Some(loaded.load_id)
                    && loaded.result.is_err())
            {
                continue;
            }
            let grid = self.decks[loaded.deck].grid;
            let outcome = match loaded.result {
                Ok(track) => self
                    .install_track(loaded.deck, track, grid)
                    .map_err(|_| "engine busy".to_string()),
                Err(error) => Err(error.to_string()),
            };
            let control = &mut self.decks[loaded.deck];
            control.loading = None;
            if outcome.is_ok() {
                control.last_load = Some(loaded.load_id);
                control.path = control.requested_path.take();
            }
            control.error = outcome.err();
        }
    }

    /// The current state, as broadcast to every participant.
    pub fn state(&mut self) -> SessionState {
        self.poll();
        for deck in 0..DECKS {
            if self.decks[deck].auto_trim
                && !self.decks[deck].loudness_applied
                && (!self.decks[deck].trim_refresh_live
                    || !self.shared.decks[deck].playing()
                    || !self.decks[deck].key_lock
                    || (self.decks[deck].tempo - 1.).abs() <= 1e-3)
            {
                if let Some(report) = self.decks[deck].loudness() {
                    let db = report.recommended_trim();
                    if self
                        .send(Command::Trim {
                            deck,
                            gain: 10f32.powf(db / 20.),
                        })
                        .is_ok()
                    {
                        self.decks[deck].trim_db = db;
                        self.decks[deck].loudness_applied = true;
                    }
                }
            }
        }
        self.tick_automix();
        let sample_rate = self.sample_rate as f64;
        SessionState {
            sampler: djcraft_protocol::SamplerState {
                banks: self.sample_banks.entries.clone(),
                selected_bank: self.sample_banks.selected.clone(),
                names: self.sample_names.clone(),
                loading: self.sample_loading,
                errors: self.sample_errors.clone(),
                slots: std::array::from_fn(|i| {
                    if self.sample_loading[i] {
                        0
                    } else {
                        self.shared.sample_states()[i]
                    }
                }),
                playback: self.sample_playback,
                error: self.sampler_error.clone(),
            },
            automix: self.automix.state.clone(),
            decks: self
                .decks
                .iter()
                .zip(&self.shared.decks)
                .map(|(control, shared)| DeckState {
                    quantize_disabled: !control.quantize_enabled,
                    slip_enabled: control.slip_enabled,
                    rhythm_shift: control.rhythm_shift,
                    rhythm_gain: control.rhythm_gain,
                    key_lock_protection_db: shared.protection_db(),
                    loudness: control.loudness(),
                    auto_trim: control.auto_trim,
                    loudness_applied: control.loudness_applied,
                    path: control.path.clone(),
                    samples: self.shared.sample_states(),
                    sample_names: self.sample_names.clone(),
                    sample_loading: self.sample_loading,
                    sample_errors: self.sample_errors.clone(),
                    auto_scratch: shared.auto_scratch(),
                    scratching: shared.scratching(),
                    loop_region: control.loop_region,
                    loop_roll: control.loop_roll,
                    effects: control.effects,
                    stem_effects: control.stem_effects,
                    colour_fx: control.colour_fx,
                    effect_beats: control.effect_beats,
                    hot_cues: control.hot_cues,
                    cue_appearance: control.cue_appearance.clone(),
                    effect_tail: shared.effect_tail(),
                    roll_position_seconds: if control.loop_roll && control.loop_region.is_some() {
                        shared.roll_position().map(|p| p / sample_rate)
                    } else {
                        None
                    },
                    track: control.track.as_ref().map(|track| TrackInfo {
                        title: track.title.clone(),
                        duration_seconds: track.duration_seconds(),
                        loaded_seconds: track.decoded_seconds(),
                        fully_loaded: track.is_complete(),
                    }),
                    loading: control.loading.is_some(),
                    error: control.error.clone(),
                    playing: shared.playing(),
                    position_seconds: shared.position() / sample_rate,
                    tempo: control.tempo,
                    key_lock: control.key_lock,
                    tempo_range: control.tempo_range,
                    key_shift: control.key_shift,
                    volume: control.volume,
                    trim_db: control.trim_db,
                    eq: control.eq,
                    peak: shared.peak(),
                    eq_mode: control.eq_mode,
                    stem_gains: control.stem_gains,
                    stems_ready: control
                        .track
                        .as_ref()
                        .is_some_and(|track| track.stems_ready()),
                })
                .collect(),
            master_gain: self.master_gain,
            beat_fx: self.beat_fx,
            colour_fx_bypassed: self.colour_fx_bypassed,
            master_cue_enabled: self.master_cue_enabled,
            booth_gain: self.booth_gain,
            sampler_gain: self.sampler_gain,
            monitor: self.monitor,
            crossfader: self.crossfader,
            crossfader_curve: self.crossfader_curve,
            crossfader_routing: self.crossfader_routing,
            master_peak: self.shared.master_peak(),
            master_stereo_peak: self.shared.master_stereo_peak(),
        }
    }
}

fn unit_level(level: f32) -> Result<f32, Rejection> {
    if (0.0..=1.0).contains(&level) {
        Ok(level)
    } else {
        Err(Rejection::InvalidValue)
    }
}

#[cfg(test)]
mod rhythm_readiness_tests {
    use super::*;

    #[test]
    fn flow_bus_is_independent_of_perform_decks_and_has_its_own_gain() {
        let (mut perform, mut mixer) = Engine::headless(8_000);
        let (mut flow, flow_mixer) = Engine::headless(8_000);
        mixer.attach_flow_bus(flow_mixer);
        flow.load_track(
            0,
            Arc::new(Track::from_samples("flow", 8_000, vec![0.25; 16_000])),
        )
        .unwrap();
        flow.apply(
            Role::Host,
            Action::Deck {
                deck: 0,
                action: DeckAction::Play,
            },
        )
        .unwrap();
        let mut output = vec![0.; 4_096];
        mixer.render(&mut output);
        assert!(output.iter().any(|sample| sample.abs() > 0.01));
        assert!(!perform.state().decks[0].playing);
        assert!(flow.state().decks[0].playing);
        assert_eq!(flow.shared.rendered_frames(), 2_048);

        perform
            .apply(
                Role::Host,
                Action::Mixer {
                    action: MixerAction::SetFlowGain { level: 0. },
                },
            )
            .unwrap();
        output.fill(0.);
        mixer.render(&mut output);
        // The fifth-channel fader slews over its first audio block.
        output.fill(0.);
        mixer.render(&mut output);
        assert!(output.iter().all(|sample| sample.abs() < 0.001));
        assert!(flow.state().decks[0].playing);
    }

    #[test]
    fn reset_silences_and_centres_the_deck_and_disables_effects() {
        let (mut engine, _) = Engine::headless(8000);
        engine.decks[0].volume = 0.8;
        engine.decks[0].eq = [0.2, 1.5, 0.];
        engine.decks[0].effects[0].enabled = true;
        engine.decks[0].stem_effects[0].enabled = true;
        engine.decks[0].colour_fx.position = 0.9;
        engine
            .apply(
                Role::Host,
                Action::Deck {
                    deck: 0,
                    action: DeckAction::Reset,
                },
            )
            .unwrap();
        let deck = &engine.state().decks[0];
        assert_eq!(deck.volume, 0.);
        assert_eq!(deck.eq, [1.; 3]);
        assert!(deck.effects.iter().all(|effect| !effect.enabled));
        assert!(deck.stem_effects.iter().all(|effect| !effect.enabled));
        assert!(!deck.colour_fx.active());
    }

    #[test]
    fn asynchronous_track_load_keeps_the_grid_supplied_while_decoding() {
        let (mut engine, _) = Engine::headless(8000);
        let grid = djcraft_protocol::BeatGrid {
            bpm: 125.,
            first_beat: 0.08,
            downbeat: 0,
            confidence: 1.,
        };
        engine.decks[0].loading = Some(7);
        engine.decks[0].grid = Some(grid);
        let track = Arc::new(Track::from_samples("loading", 8000, vec![0.; 16000]));
        engine
            .loaded_tx
            .send(Loaded {
                deck: 0,
                load_id: 7,
                result: Ok(track),
            })
            .unwrap();
        engine.poll();
        assert_eq!(engine.decks[0].grid, Some(grid));
    }

    #[test]
    fn readiness_identifies_the_missing_deck_prerequisite() {
        let (mut engine, _) = Engine::headless(8000);
        assert_eq!(
            engine.rhythm_shift_readiness(0),
            Err("Select a Rhythm Shift pack first.")
        );
        engine.rhythm_pack_loaded = true;
        assert_eq!(
            engine.rhythm_shift_readiness(0),
            Err("Load a track on this deck first.")
        );
        let track = Arc::new(Track::from_samples("test", 8000, vec![0.; 16000]));
        engine.load_track(0, track.clone()).unwrap();
        assert!(
            engine
                .rhythm_shift_readiness(0)
                .unwrap_err()
                .contains("drum stem")
        );
        track
            .attach_stems(std::array::from_fn(|_| vec![0.; 16000].into_boxed_slice()))
            .unwrap();
        assert!(
            engine
                .rhythm_shift_readiness(0)
                .unwrap_err()
                .contains("beat grid")
        );
        engine
            .apply(
                Role::Host,
                Action::Deck {
                    deck: 0,
                    action: DeckAction::SetBeatGrid {
                        grid: Some(djcraft_protocol::BeatGrid {
                            bpm: 125.,
                            first_beat: 0.,
                            downbeat: 0,
                            confidence: 1.,
                        }),
                    },
                },
            )
            .unwrap();
        assert_eq!(engine.rhythm_shift_readiness(0), Ok(()));
    }
}
