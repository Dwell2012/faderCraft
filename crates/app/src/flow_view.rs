//! The Flow editor: a set planned on a timeline of lanes.
//!
//! Timeline editor for saved, playable Flows.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use djcraft_engine::Engine;
use djcraft_protocol::script::Program;
use djcraft_protocol::{Action, DeckAction, DeckState, EffectKind, EffectState, Role};

use djcraft_library::{
    ClipPlacement, CuePoint, FLOW_LANES, Flow, FlowAutomationLane, FlowClip, FlowScript,
    FlowTempoMap, FlowTempoPoint, Library, MAX_CLIP_SPEED, MIN_CLIP_SECONDS, MIN_CLIP_SPEED,
    MIN_SLICE_SECONDS, Playlist, TempoResult, Track, snap_flow_start,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::{
    ActiveTheme, Disableable, Selectable, Sizable, WindowExt,
    button::{Button, ButtonVariants},
    input::{Input, InputEvent, InputState},
    menu::{ContextMenuExt, DropdownMenu, PopupMenuItem},
    notification::Notification,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::flow_runtime::{apply_match_tempo_scripts, source_beat_at, source_beat_time};
use crate::library_view::{DraggedTrack, LibraryEvent, LibraryView, key_colour, wheel_display};
use crate::waveform::overview;

const LANE_HEIGHT: f32 = 74.;
const AUTOMATION_HEIGHT: f32 = 42.;
const CLIP_HEIGHT: f32 = 50.;
const RULER_HEIGHT: f32 = 22.;
const HINTS_HEIGHT: f32 = 24.;
const TEMPO_LANE_CLOSED: f32 = 28.;
const TEMPO_LANE_OPEN: f32 = 76.;
const LANE_GUTTER_WIDTH: f32 = 90.;
/// How close, on screen, a moved clip's edge must come to another clip's
/// edge to snap to it.
const SNAP_PIXELS: f32 = 6.;
const MIN_ZOOM: f32 = 0.75;
const MAX_ZOOM: f32 = 240.;
const KICK_DETAIL_ZOOM: f32 = 120.;
/// Empty timeline kept after the last clip, so there is room to add more.
const TAIL_SECONDS: f64 = 240.;
/// How much a newly added track overlaps the one before it when its tempo
/// is not known. With a tempo, the overlap is `OVERLAP_BARS` bars.
const OVERLAP_BARS: f64 = 16.;
/// What a flow is called until it is given a name.
const UNTITLED: &str = "Untitled flow";
/// The most cue points a track may have.
const MAX_CUES: usize = 8;
const PLAYER_WAVE_HEIGHT: f32 = 72.;
/// Width of the grab area on each end of a block.
const HANDLE_WIDTH: f32 = 12.;
/// How close a stretched tempo must come to a neighbour's to lock onto it.
const TEMPO_MAGNET_BPM: f64 = 0.6;

pub enum FlowEvent {
    Perform(i64),
    Preview {
        id: i64,
        seconds: f64,
    },
    StopPreview,
    Gain(f32),
    AutomationChanged {
        id: i64,
        lanes: Vec<FlowAutomationLane>,
    },
}

impl EventEmitter<FlowEvent> for FlowView {}

/// Which part of a block was grabbed.
#[derive(Clone, Copy, PartialEq)]
enum Grip {
    Body,
    Start,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum DragMode {
    Move,
    /// Cutting: the edge moves through the track, which keeps its tempo.
    TrimStart,
    TrimEnd,
    /// Stretching: the same music is squeezed or spread, changing its tempo.
    StretchStart,
    StretchEnd,
}

/// What a held clip is measured against as it is dragged.
struct DragContext<'a> {
    track_seconds: f64,
    grid: Option<TempoResult>,
    cues: &'a [CuePoint],
    /// The track's own tempo, if known.
    bpm: Option<f64>,
    /// Tempos of the clips this one overlaps.
    neighbour_bpms: &'a [f64],
    /// The Flow's fixed beat period, anchored at timeline zero.
    flow_period: f64,
    snap: bool,
    /// How close, in seconds of timeline, counts as near enough to snap.
    reach: f64,
}

struct FlowWaveform {
    seconds_per_peak: f64,
    bands: Vec<[f32; 3]>,
}

/// A clip being moved, trimmed or stretched with the mouse.
struct ClipDrag {
    clip: i64,
    mode: DragMode,
    /// Timeline time under the pointer when the drag began.
    grabbed_at: f64,
    original: ClipPlacement,
    snap: bool,
}

#[derive(Clone)]
struct TempoDrag {
    original: FlowTempoPoint,
    mouse: Point<Pixels>,
    curve: bool,
    snap: bool,
    range: (f64, f64),
}

#[derive(Clone)]
struct AutomationDrag {
    original: djcraft_library::FlowAutomationPoint,
    lane_id: i64,
    mouse: Point<Pixels>,
    curve: bool,
    snap: bool,
}

pub struct FlowView {
    library: Option<Library>,
    error: Option<SharedString>,
    flows: Vec<Flow>,
    playlists: Vec<Playlist>,
    /// The saved flow open in the editor. `None` is a new flow, which is
    /// saved once it has a track or a name.
    flow: Option<i64>,
    clips: Vec<FlowClip>,
    scripts: Vec<FlowScript>,
    automation: Vec<FlowAutomationLane>,
    selected_automation: Option<i64>,
    selected_automation_point: Option<i64>,
    selected_automation_points: HashMap<i64, i64>,
    automation_drag: Option<AutomationDrag>,
    selected: Option<i64>,
    drag: Option<ClipDrag>,
    slice_tool: bool,
    /// Whether dragging a block's edge stretches it instead of cutting.
    stretch: bool,
    tempo_lane_open: bool,
    tempo_points: Vec<FlowTempoPoint>,
    selected_tempo: Option<i64>,
    tempo_drag: Option<TempoDrag>,
    tempo_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Pixels per second of timeline.
    zoom: f32,
    preview_at: f64,
    preview_playing: bool,
    flow_gain: f32,
    timeline_scroll: ScrollHandle,
    waveforms: HashMap<PathBuf, Arc<FlowWaveform>>,
    waveform_loading: Option<PathBuf>,
    waveform_failed: HashSet<PathBuf>,
    /// Where the lanes are on screen, as of the last frame.
    lanes: Rc<Cell<Bounds<Pixels>>>,
    /// The open flow's name.
    name: Entity<InputState>,
    tempo: Entity<InputState>,
    automation_inputs: HashMap<i64, Entity<InputState>>,
    /// Decoder for the selected track's overview; Flow owns audible playback.
    player: Option<Engine>,
    /// The track shown below the Flow, with its cue points.
    playing: Option<Track>,
    cues: Vec<CuePoint>,
    /// Where the player's waveform is on screen, as of the last frame.
    wave: Rc<Cell<Bounds<Pixels>>>,
    wave_cache: Rc<std::cell::RefCell<crate::waveform::OverviewCache>>,
    /// Whether the player's key panel is showing.
    key_open: bool,
    /// When that panel was last closed by a click outside it.
    key_dismissed: Option<Instant>,
    /// Keyboard focus for the timeline, so Delete reaches it.
    focus: FocusHandle,
    browser: Entity<LibraryView>,
}

impl FlowView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let db_path = crate::storage::database_path();
        let (library, error) = match Library::open(&db_path) {
            Ok(library) => (Some(library), None),
            Err(error) => (None, Some(error.to_string().into())),
        };
        let name = cx.new(|cx| InputState::new(window, cx).placeholder(UNTITLED));
        let tempo = cx.new(|cx| InputState::new(window, cx).placeholder("Set BPM"));
        cx.subscribe(&name, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.rename(cx);
            }
        })
        .detach();
        cx.subscribe(&tempo, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.save_tempo(cx);
            }
        })
        .detach();
        let browser = cx.new(|cx| LibraryView::new(true, false, window, cx));
        // The browser gets a button for the Camelot wheel: picking a key
        // lists the tracks that mix with it.
        browser.update(cx, |browser, cx| browser.show_wheel(cx));
        cx.subscribe(&browser, |this, _, event: &LibraryEvent, cx| match event {
            LibraryEvent::Load { id, .. } => this.append_track(*id, cx),
            LibraryEvent::Selected { id } => this.play_track(*id, cx),
            LibraryEvent::SeparateStems { .. }
            | LibraryEvent::PerformFlow(_)
            | LibraryEvent::PreviewFlow { .. }
            | LibraryEvent::StopFlowPreview
            | LibraryEvent::SetFlowGain(_)
            | LibraryEvent::FlowAutomationChanged { .. }
            | LibraryEvent::FolderStateLoaded
            | LibraryEvent::NewSet
            | LibraryEvent::Changed
            | LibraryEvent::Columns(_)
            | LibraryEvent::Queue(_) => {}
        })
        .detach();

        let mut view = Self {
            library,
            error,
            flows: Vec::new(),
            playlists: Vec::new(),
            flow: None,
            clips: Vec::new(),
            scripts: Vec::new(),
            automation: Vec::new(),
            selected_automation: None,
            selected_automation_point: None,
            selected_automation_points: HashMap::new(),
            automation_drag: None,
            selected: None,
            drag: None,
            slice_tool: false,
            stretch: false,
            tempo_lane_open: true,
            tempo_points: Vec::new(),
            selected_tempo: None,
            tempo_drag: None,
            tempo_bounds: Rc::default(),
            zoom: 3.,
            preview_at: 0.,
            preview_playing: false,
            flow_gain: 1.,
            timeline_scroll: ScrollHandle::new(),
            waveforms: HashMap::new(),
            waveform_loading: None,
            waveform_failed: HashSet::new(),
            lanes: Rc::default(),
            name,
            tempo,
            automation_inputs: HashMap::new(),
            player: None,
            playing: None,
            cues: Vec::new(),
            wave: Rc::default(),
            wave_cache: Rc::default(),
            key_open: false,
            key_dismissed: None,
            focus: cx.focus_handle(),
            browser,
        };
        view.reload(cx);
        view
    }

    /// Re-reads the database, after another view may have changed it.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.reload(cx);
        self.browser.update(cx, |browser, cx| browser.refresh(cx));
    }

    fn sync_automation_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.automation_inputs
            .retain(|lane_id, _| self.automation.iter().any(|lane| lane.id == *lane_id));
        let lanes = self
            .automation
            .iter()
            .map(|lane| lane.id)
            .collect::<Vec<_>>();
        for lane_id in lanes {
            self.ensure_automation_input(lane_id, window, cx);
        }
    }

    fn ensure_automation_input(
        &mut self,
        lane_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.automation_inputs.contains_key(&lane_id) {
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Value"));
        cx.subscribe(&input, move |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.save_automation_value(lane_id, cx);
            }
        })
        .detach();
        self.automation_inputs.insert(lane_id, input);
    }

    pub fn set_preview_state(
        &mut self,
        id: i64,
        seconds: f64,
        playing: bool,
        cx: &mut Context<Self>,
    ) {
        if self.flow == Some(id) {
            self.preview_at = seconds.max(0.);
            if playing && !self.preview_playing {
                self.pause();
            }
            self.preview_playing = playing;
            cx.notify();
        }
    }

    pub fn set_preview_error(&mut self, error: String, cx: &mut Context<Self>) {
        self.preview_playing = false;
        self.error = Some(error.into());
        cx.notify();
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(library) = &self.library else {
            return;
        };
        let loaded = (|| {
            let flows = library.flows()?;
            let playlists = library.playlists()?;
            let open = self
                .flow
                .filter(|id| flows.iter().any(|flow| flow.id == *id));
            let clips = match open {
                Some(id) => library.flow_clips(id)?,
                None => Vec::new(),
            };
            let scripts = match open {
                Some(id) => library.flow_scripts(id)?,
                None => Vec::new(),
            };
            let tempo_points = match open {
                Some(id) => library.flow_tempo_points(id)?,
                None => Vec::new(),
            };
            let automation = match open {
                Some(id) => library.flow_automation_lanes(id)?,
                None => Vec::new(),
            };
            Ok::<_, djcraft_library::Error>((
                flows,
                playlists,
                open,
                clips,
                scripts,
                tempo_points,
                automation,
            ))
        })();
        match loaded {
            Ok((flows, playlists, open, mut clips, scripts, tempo_points, automation)) => {
                if let Err(error) = apply_match_tempo_scripts(&mut clips, &scripts) {
                    self.error = Some(error.into());
                }
                self.flows = flows;
                self.playlists = playlists;
                self.flow = open;
                self.clips = clips;
                self.scripts = scripts;
                self.automation = automation;
                self.selected_automation_points.retain(|lane_id, point_id| {
                    self.automation.iter().any(|lane| {
                        lane.id == *lane_id && lane.points.iter().any(|point| point.id == *point_id)
                    })
                });
                if !self
                    .automation
                    .iter()
                    .flat_map(|lane| &lane.points)
                    .any(|point| Some(point.id) == self.selected_automation_point)
                {
                    self.selected_automation_point = None;
                }
                self.tempo_points = tempo_points;
                if !self
                    .tempo_points
                    .iter()
                    .any(|point| Some(point.id) == self.selected_tempo)
                {
                    self.selected_tempo = None;
                }
                if !self.clips.iter().any(|clip| Some(clip.id) == self.selected) {
                    self.selected = None;
                }
                // The player's cue points may have been edited or re-analysed.
                if let Some(track) = &self.playing {
                    self.cues = library.cues(track.id).unwrap_or_default();
                }
            }
            Err(error) => self.error = Some(error.to_string().into()),
        }
        self.load_next_waveform(cx);
        cx.notify();
    }

    /// Decode one track at a time, off the UI thread. Reuse results when a
    /// clip is moved, stretched or repeated in the same Flow.
    fn load_next_waveform(&mut self, cx: &mut Context<Self>) {
        if self.waveform_loading.is_some() {
            return;
        }
        let Some(path) = self
            .clips
            .iter()
            .map(|clip| &clip.track.path)
            .find(|path| {
                !self.waveforms.contains_key(*path) && !self.waveform_failed.contains(*path)
            })
            .cloned()
        else {
            return;
        };
        self.waveform_loading = Some(path.clone());
        let worker_path = path.clone();
        let work = cx.background_executor().spawn(async move {
            let track = djcraft_engine::Track::decode(&worker_path, 11_025).ok()?;
            let seconds_per_peak = track.frames_per_peak() as f64 / track.sample_rate as f64;
            let waveform = FlowWaveform {
                seconds_per_peak,
                bands: (0..track.peak_count())
                    .map(|index| track.bands(index))
                    .collect(),
            };
            Some(waveform)
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                this.waveform_loading = None;
                match result {
                    Some(waveform) => {
                        this.waveforms.insert(path.clone(), Arc::new(waveform));
                    }
                    None => {
                        this.waveform_failed.insert(path);
                    }
                }
                this.load_next_waveform(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn set_zoom(&mut self, zoom: f32, focus: Option<f64>, cx: &mut Context<Self>) {
        // Complete the gesture in its original coordinate system before changing scale.
        self.end_drag(cx);
        let viewport = self.timeline_scroll.bounds().size.width.as_f32();
        let old_offset = self.timeline_scroll.offset().x.as_f32();
        let focus = focus.unwrap_or_else(|| ((-old_offset + viewport / 2.) / self.zoom) as f64);
        self.zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        self.timeline_scroll.set_offset(point(
            px((viewport / 2. - focus as f32 * self.zoom).min(0.)),
            self.timeline_scroll.offset().y,
        ));
        cx.notify();
    }

    /// Runs a change against the library, reports any failure, and reloads.
    fn change(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&Library) -> djcraft_library::Result<()>,
    ) {
        if let Some(library) = &self.library
            && let Err(error) = change(library)
        {
            self.error = Some(error.to_string().into());
        }
        self.reload(cx);
        self.emit_automation(cx);
    }

    fn emit_automation(&self, cx: &mut Context<Self>) {
        if let Some(id) = self.flow {
            cx.emit(FlowEvent::AutomationChanged {
                id,
                lanes: self.automation.clone(),
            });
        }
    }

    /// The open flow, saving the new one first if that is what is open.
    fn ensure_flow(&mut self, cx: &mut Context<Self>) -> Option<i64> {
        if self.flow.is_none() {
            let typed = self.name.read(cx).value().trim().to_string();
            let name = if typed.is_empty() {
                UNTITLED.to_string()
            } else {
                typed
            };
            let mut created = None;
            self.change(cx, |library| {
                created = Some(library.create_flow(&name)?.id);
                Ok(())
            });
            self.flow = created;
        }
        self.flow
    }

    /// Gives the open flow the name in the name box.
    fn rename(&mut self, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_string();
        if name.is_empty() {
            return;
        }
        match self.flow {
            Some(flow) => self.change(cx, |library| library.rename_flow(flow, &name)),
            None => {
                self.ensure_flow(cx);
                self.reload(cx);
            }
        }
    }

    fn flow_bpm(&self) -> f64 {
        self.flows
            .iter()
            .find(|flow| Some(flow.id) == self.flow)
            .map(|flow| flow.tempo_bpm)
            .unwrap_or(120.0)
    }

    fn save_tempo(&mut self, cx: &mut Context<Self>) {
        let Some(point) = self
            .selected_tempo
            .and_then(|id| self.tempo_points.iter().find(|point| point.id == id))
        else {
            return;
        };
        let (id, beat) = (point.id, point.beat);
        match self.tempo.read(cx).value().trim().parse::<f64>() {
            Ok(bpm) => self.change(cx, |library| library.move_flow_tempo_point(id, beat, bpm)),
            Err(_) => self.error = Some("Enter a BPM from 40 to 300".into()),
        }
    }

    fn select_automation_point(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        self.selected_automation_point = Some(id);
        self.selected_tempo = None;
        if let Some((lane, point)) = self.automation.iter().find_map(|lane| {
            lane.points
                .iter()
                .find(|point| point.id == id)
                .map(|point| (lane, point))
        }) {
            let lane_id = lane.id;
            let value = point.value;
            self.selected_automation_points.insert(lane_id, id);
            self.ensure_automation_input(lane_id, window, cx);
            if let Some(input) = self.automation_inputs.get(&lane_id) {
                input.update(cx, |input, cx| {
                    input.set_value(format!("{value:.3}"), window, cx)
                });
            }
        }
        cx.notify();
    }

    fn save_automation_value(&mut self, lane_id: i64, cx: &mut Context<Self>) {
        let Some(&id) = self.selected_automation_points.get(&lane_id) else {
            return;
        };
        let Some(input) = self.automation_inputs.get(&lane_id) else {
            return;
        };
        match input.read(cx).value().trim().parse::<f32>() {
            Ok(value) => self.change(cx, |library| {
                library.set_flow_automation_point_value(id, value)
            }),
            Err(_) => {
                self.error = Some("Enter a number in this automation lane's range".into());
                cx.notify();
            }
        }
    }

    /// Opens a saved flow, or a new one for `None`.
    fn open_flow(&mut self, flow: Option<i64>, window: &mut Window, cx: &mut Context<Self>) {
        self.flow = flow;
        self.selected = None;
        self.selected_automation = None;
        self.selected_automation_point = None;
        self.selected_automation_points.clear();
        self.selected_tempo = None;
        self.tempo_drag = None;
        self.preview_at = 0.;
        self.preview_playing = false;
        let name = self
            .flows
            .iter()
            .find(|saved| Some(saved.id) == flow)
            .map(|saved| saved.name.clone())
            .unwrap_or_default();
        self.name
            .update(cx, |input, cx| input.set_value(name, window, cx));
        let bpm = self.flow_bpm();
        self.tempo.update(cx, |input, cx| {
            input.set_value(format!("{bpm:.2}"), window, cx)
        });
        self.reload(cx);
        if let Some(point) = self.tempo_points.first() {
            self.select_tempo(point.id, window, cx);
        }
    }

    fn import_playlist(&mut self, playlist: i64, window: &mut Window, cx: &mut Context<Self>) {
        let created = self
            .library
            .as_mut()
            .map(|library| library.create_flow_from_playlist(playlist));
        match created {
            Some(Ok(flow)) => {
                self.reload(cx);
                self.open_flow(Some(flow.id), window, cx);
            }
            Some(Err(error)) => self.error = Some(error.to_string().into()),
            None => {}
        }
        cx.notify();
    }

    /// Sends an action to the player's one deck.
    fn deck(&mut self, action: DeckAction) {
        if let Some(player) = &mut self.player {
            let _ = player.apply(Role::Host, Action::Deck { deck: 0, action });
        }
    }

    /// Puts a track in the player, ready to hear, with its cue points.
    fn play_track(&mut self, track: i64, cx: &mut Context<Self>) {
        if self
            .playing
            .as_ref()
            .is_some_and(|playing| playing.id == track)
        {
            return;
        }
        let Some(library) = &self.library else {
            return;
        };
        let Ok(Some(found)) = library.track(track) else {
            return;
        };
        if self.player.is_none() {
            match Engine::new() {
                Ok(player) => {
                    self.player = Some(player);
                }
                Err(error) => {
                    self.error = Some(error.to_string().into());
                    cx.notify();
                    return;
                }
            }
        }
        self.cues = library.cues(track).unwrap_or_default();
        self.deck(DeckAction::Load {
            path: found.path.to_string_lossy().into_owned(),
        });
        self.playing = Some(found);
        cx.notify();
    }

    /// Stops the player, for when the editor goes out of view.
    pub fn pause(&mut self) {
        self.deck(DeckAction::Pause);
    }

    /// Saves the player track's cue points and shows them everywhere.
    fn save_cues(&mut self, cues: Vec<CuePoint>, cx: &mut Context<Self>) {
        let (Some(track), Some(library)) = (&self.playing, &mut self.library) else {
            return;
        };
        if let Err(error) = library.set_cues(track.id, &cues) {
            self.error = Some(error.to_string().into());
        }
        self.reload(cx);
    }

    /// Adds a cue point where the player is, taking on the energy of the
    /// section it divides.
    fn add_cue(&mut self, seconds: f64, cx: &mut Context<Self>) {
        if self.cues.len() >= MAX_CUES
            || self
                .cues
                .iter()
                .any(|cue| (cue.seconds - seconds).abs() < 0.5)
        {
            return;
        }
        let energy = self
            .cues
            .iter()
            .rev()
            .find(|cue| cue.seconds <= seconds)
            .map(|cue| cue.energy)
            .or(self.playing.as_ref().and_then(|track| track.energy))
            .unwrap_or(5);
        let mut cues = self.cues.clone();
        cues.push(CuePoint { seconds, energy });
        self.save_cues(cues, cx);
    }

    /// Removes the cue point the player is at or has most recently passed.
    fn delete_cue(&mut self, seconds: f64, cx: &mut Context<Self>) {
        if let Some(index) = self
            .cues
            .iter()
            .rposition(|cue| cue.seconds <= seconds + 0.05)
        {
            let mut cues = self.cues.clone();
            cues.remove(index);
            self.save_cues(cues, cx);
        }
    }

    /// Moves the Flow cursor to the cue point before or after it.
    fn jump_to_cue(&mut self, seconds: f64, forwards: bool, cx: &mut Context<Self>) {
        let target = if forwards {
            self.cues.iter().find(|cue| cue.seconds > seconds + 0.05)
        } else {
            // A second's grace, so pressing twice steps back twice.
            self.cues
                .iter()
                .rev()
                .find(|cue| cue.seconds < seconds - 1.)
        };
        if let Some(seconds) = target.map(|cue| cue.seconds) {
            self.seek_selected_track(seconds, cx);
        }
    }

    fn seek_selected_track(&mut self, seconds: f64, cx: &mut Context<Self>) {
        if let Some(clip) = self.playing_clip() {
            self.preview_at =
                (clip.start + (seconds - clip.offset) / clip.speed).clamp(clip.start, clip.end());
            if self.preview_playing {
                if let Some(id) = self.flow {
                    cx.emit(FlowEvent::Preview {
                        id,
                        seconds: self.preview_at,
                    });
                }
            }
        }
    }

    fn selected_track_position(&self) -> f64 {
        self.playing_clip().map_or(0., |clip| {
            (clip.offset + (self.preview_at - clip.start) * clip.speed)
                .clamp(clip.offset, clip.offset + clip.length)
        })
    }

    fn end_seconds(&self) -> f64 {
        self.clips.iter().map(FlowClip::end).fold(0., f64::max)
    }

    /// Adds the whole of a track to the end of the flow.
    fn append_track(&mut self, track: i64, cx: &mut Context<Self>) {
        self.append_track_from(track, 0., cx);
    }

    /// Adds a track after the last clip, on the next of the first two lanes,
    /// overlapping the clip before it by a typical transition's length. The
    /// new clip begins `offset` seconds into the track.
    fn append_track_from(&mut self, track: i64, offset: f64, cx: &mut Context<Self>) {
        let Some(flow) = self.ensure_flow(cx) else {
            return;
        };
        let last = self.clips.iter().max_by(|a, b| a.end().total_cmp(&b.end()));
        let (lane, start) = match last {
            None => (0, 0.),
            Some(last) => {
                let overlap = OVERLAP_BARS * 4. * 60. / self.flow_bpm();
                // Never more than half the clip being mixed out of.
                let overlap = overlap.min(last.duration() / 2.);
                ((last.lane + 1) % 2, last.end() - overlap)
            }
        };
        let start = self
            .library
            .as_ref()
            .and_then(|library| library.beat_grid(track).ok().flatten())
            .map(|grid| {
                let period = 60. / self.flow_bpm();
                let beat_offset = grid.first_beat_seconds * self.flow_bpm() / grid.bpm;
                snap_flow_start(start, beat_offset, period)
            })
            .unwrap_or(start);
        self.change(cx, |library| {
            let clip = library.add_clip(flow, track, lane, start)?;
            if offset > 0. {
                // The library keeps the trim within the track's length.
                let placement = ClipPlacement {
                    lane,
                    start,
                    offset,
                    length: f64::MAX,
                    speed: library
                        .flow_clips(flow)?
                        .iter()
                        .find(|item| item.id == clip)
                        .map_or(1., |item| item.speed),
                };
                library.place_clip(clip, placement)?;
            }
            Ok(())
        });
    }

    /// The timeline time and lane under a point on screen.
    fn locate(&self, position: Point<Pixels>) -> (f64, usize) {
        let lanes = self.lanes.get();
        let x = (position.x - lanes.origin.x).as_f32();
        let y = (position.y - lanes.origin.y).as_f32();
        let lane = (0..FLOW_LANES)
            .find(|&lane| y < self.lane_top(lane) + self.lane_height(lane))
            .unwrap_or(FLOW_LANES - 1);
        ((x / self.zoom) as f64, lane)
    }

    fn lane_top(&self, deck: usize) -> f32 {
        (0..deck).map(|lane| self.lane_height(lane)).sum()
    }

    fn lane_height(&self, deck: usize) -> f32 {
        LANE_HEIGHT
            + self
                .automation
                .iter()
                .filter(|lane| lane.deck == deck)
                .count() as f32
                * AUTOMATION_HEIGHT
    }

    fn lanes_height(&self) -> f32 {
        (0..FLOW_LANES).map(|lane| self.lane_height(lane)).sum()
    }

    fn automation_start_beat(&self, deck: usize, beat: f64) -> f64 {
        let seconds = beat * 60. / self.flow_bpm();
        self.clips
            .iter()
            .filter(|clip| clip.lane == deck && clip.start <= seconds)
            .max_by(|a, b| a.start.total_cmp(&b.start))
            .map_or(0., |clip| clip.start * self.flow_bpm() / 60.)
    }

    fn add_automation(
        &mut self,
        deck: usize,
        parameter: &'static str,
        slot: u8,
        cx: &mut Context<Self>,
    ) {
        let Some(flow) = self.ensure_flow(cx) else {
            return;
        };
        self.change(cx, |library| {
            let id = library.add_flow_automation_lane(flow, deck, parameter, slot)?;
            if parameter == "deck_fx" {
                let effect = EffectState {
                    kind: EffectKind::Echo,
                    ..Default::default()
                };
                library.set_flow_automation_effect(
                    id,
                    &serde_json::to_string(&effect).unwrap_or_default(),
                )?;
            }
            Ok(())
        });
    }

    fn set_automation_effect(&mut self, lane_id: i64, kind: EffectKind, cx: &mut Context<Self>) {
        let Some(lane) = self.automation.iter().find(|lane| lane.id == lane_id) else {
            return;
        };
        let mut effect: EffectState = serde_json::from_str(&lane.effect_json).unwrap_or_default();
        effect.kind = kind;
        self.change(cx, |library| {
            library.set_flow_automation_effect(
                lane_id,
                &serde_json::to_string(&effect).unwrap_or_default(),
            )
        });
    }

    fn set_automation_effect_value(
        &mut self,
        lane_id: i64,
        field: &'static str,
        value: f32,
        cx: &mut Context<Self>,
    ) {
        let Some(lane) = self.automation.iter().find(|lane| lane.id == lane_id) else {
            return;
        };
        let mut effect: EffectState = serde_json::from_str(&lane.effect_json).unwrap_or_default();
        match field {
            "Amount" => effect.amount = value,
            "Parameter" => effect.parameter = value,
            "Feedback" => effect.feedback = value,
            "Beats" => effect.beats = value,
            _ => return,
        }
        self.change(cx, |library| {
            library.set_flow_automation_effect(
                lane_id,
                &serde_json::to_string(&effect).unwrap_or_default(),
            )
        });
    }

    fn add_automation_point(
        &mut self,
        lane_id: i64,
        position: Point<Pixels>,
        shift: bool,
        control: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(lane) = self.automation.iter().find(|lane| lane.id == lane_id) else {
            return;
        };
        let row = self
            .automation
            .iter()
            .filter(|other| other.deck == lane.deck)
            .position(|other| other.id == lane_id)
            .unwrap_or(0);
        let bounds = self.lanes.get();
        let x = (position.x - bounds.origin.x).as_f32();
        let y = (position.y - bounds.origin.y).as_f32()
            - self.lane_top(lane.deck)
            - LANE_HEIGHT
            - row as f32 * AUTOMATION_HEIGHT;
        let beat = ((x.max(0.) / self.zoom) as f64 * self.flow_bpm() / 60.).max(0.);
        let beat = if shift { beat } else { beat.round() };
        let closest = lane
            .points
            .iter()
            .find(|point| {
                let unit = if lane.parameter == "volume" || lane.discrete() {
                    point.value
                } else {
                    (point.value + 1.) * 0.5
                };
                let point_y = 5. + (1. - unit) * (AUTOMATION_HEIGHT - 10.);
                ((point.beat * 60. / self.flow_bpm()) as f32 * self.zoom - x).abs() <= 7.
                    && (point_y - y).abs() <= 7.
            })
            .map(|point| point.id);
        if let Some(point_id) = closest {
            let discrete = lane.discrete();
            let original = lane
                .points
                .iter()
                .find(|point| point.id == point_id)
                .cloned();
            self.selected_automation = Some(lane_id);
            self.select_automation_point(point_id, window, cx);
            self.automation_drag = original.map(|original| AutomationDrag {
                original,
                lane_id,
                mouse: position,
                curve: control && !discrete,
                snap: !shift,
            });
            cx.notify();
            return;
        }
        let value = if lane.discrete() {
            if lane.value_at_from(beat, self.automation_start_beat(lane.deck, beat)) >= 0.5 {
                0.
            } else {
                1.
            }
        } else {
            let normalized = (1. - (y - 5.) / (AUTOMATION_HEIGHT - 10.)).clamp(0., 1.);
            if lane.parameter == "volume" {
                normalized
            } else {
                normalized * 2. - 1.
            }
        };
        self.selected_automation = Some(lane_id);
        let mut created = None;
        self.change(cx, |library| {
            created = Some(library.set_flow_automation_point(lane_id, beat, value)?);
            Ok(())
        });
        if let Some(id) = created {
            self.select_automation_point(id, window, cx);
        }
    }

    fn continue_automation_drag(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(drag) = self.automation_drag.clone() else {
            return;
        };
        let Some(lane) = self.automation.iter().find(|lane| lane.id == drag.lane_id) else {
            return;
        };
        let Some(index) = lane
            .points
            .iter()
            .position(|point| point.id == drag.original.id)
        else {
            return;
        };
        let deck = lane.deck;
        let discrete = lane.discrete();
        let row = self
            .automation
            .iter()
            .filter(|other| other.deck == deck)
            .position(|other| other.id == drag.lane_id)
            .unwrap_or(0);
        let bounds = self.lanes.get();
        let y = (position.y - bounds.origin.y).as_f32()
            - self.lane_top(deck)
            - LANE_HEIGHT
            - row as f32 * AUTOMATION_HEIGHT;
        let unit = (1. - (y - 5.) / (AUTOMATION_HEIGHT - 10.)).clamp(0., 1.);
        let value = if lane.parameter == "volume" || lane.discrete() {
            unit
        } else {
            unit * 2. - 1.
        };
        let dx =
            (position.x - drag.mouse.x).as_f32() as f64 / self.zoom as f64 * self.flow_bpm() / 60.;
        let prior = index
            .checked_sub(1)
            .and_then(|i| lane.points.get(i))
            .map(|point| point.beat)
            .unwrap_or_else(|| self.automation_start_beat(deck, drag.original.beat));
        let next = lane
            .points
            .get(index + 1)
            .map_or(f64::MAX, |point| point.beat);
        if drag.curve {
            if drag.original.beat <= prior + 0.001 {
                return;
            }
            let midpoint = (
                (prior + drag.original.beat) / 2.,
                (if index == 0 {
                    lane.default_value()
                } else {
                    lane.points[index - 1].value
                } + drag.original.value)
                    / 2.,
            );
            let original = drag.original.handle.unwrap_or(midpoint);
            let dy = value - drag.original.value;
            let handle = (
                (original.0 + dx).clamp(prior + 0.001, drag.original.beat - 0.001),
                (original.1 + dy).clamp(if lane.parameter == "volume" { 0. } else { -1. }, 1.),
            );
            if let Some(point) = self
                .automation
                .iter_mut()
                .flat_map(|lane| &mut lane.points)
                .find(|point| point.id == drag.original.id)
            {
                point.handle = Some(handle);
                point.step = false;
            }
        } else {
            let proposed = drag.original.beat + dx;
            let beat = if drag.snap {
                proposed.round()
            } else {
                proposed
            };
            let beat = beat.clamp((prior + 0.001).max(0.), next - 0.001);
            if let Some(point) = self
                .automation
                .iter_mut()
                .flat_map(|lane| &mut lane.points)
                .find(|point| point.id == drag.original.id)
            {
                point.beat = beat;
                if !discrete {
                    point.value = value;
                }
                point.handle = None;
            }
        }
        if let Some(point) = self
            .automation
            .iter()
            .flat_map(|lane| &lane.points)
            .find(|point| point.id == drag.original.id)
        {
            if let Some(input) = self.automation_inputs.get(&drag.lane_id) {
                input.update(cx, |input, cx| {
                    input.set_value(format!("{:.3}", point.value), window, cx)
                });
            }
        }
        cx.notify();
        self.emit_automation(cx);
    }

    fn end_automation_drag(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.automation_drag.take() else {
            return;
        };
        let Some(point) = self
            .automation
            .iter()
            .flat_map(|lane| &lane.points)
            .find(|point| point.id == drag.original.id)
            .cloned()
        else {
            return;
        };
        if point == drag.original {
            return;
        }
        self.change(cx, |library| {
            if drag.curve {
                library.set_flow_automation_point_shape(point.id, point.step, point.handle)
            } else {
                library.move_flow_automation_point(point.id, point.beat, point.value)
            }
        });
    }

    fn drop_track(&mut self, track: i64, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(flow) = self.ensure_flow(cx) else {
            return;
        };
        let grid = self
            .library
            .as_ref()
            .and_then(|library| library.beat_grid(track).ok().flatten());
        let (time, lane) = self.locate(position);
        let mut start = time.max(0.);
        if let Some(grid) = grid {
            let source_beat = grid.first_beat_seconds * self.flow_bpm() / grid.bpm;
            let period = 60. / self.flow_bpm();
            start = snap_flow_start(start, source_beat, period);
        }
        self.change(cx, |library| {
            library.add_clip(flow, track, lane, start).map(|_| ())
        });
    }

    fn slice_at(
        &mut self,
        clip_id: i64,
        position: Point<Pixels>,
        free: bool,
        cx: &mut Context<Self>,
    ) {
        let (time, _) = self.locate(position);
        let at = snap_slice_time(time, self.flow_bpm(), self.zoom, free);
        let Some(clip) = self.clips.iter().find(|clip| clip.id == clip_id) else {
            return;
        };
        if at <= clip.start || at >= clip.end() {
            return;
        }
        let mut right = None;
        self.change(cx, |library| {
            right = Some(library.split_clip(clip_id, at)?);
            Ok(())
        });
        if let Some(id) = right {
            self.selected = Some(id);
            self.preview_at = at;
            cx.notify();
        }
    }

    /// Takes hold of a block. `other_mode` (the Alt key) swaps cutting and
    /// stretching for this one drag.
    fn begin_drag(
        &mut self,
        clip: i64,
        grip: Grip,
        other_mode: bool,
        snap: bool,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(found) = self.clips.iter().find(|c| c.id == clip) else {
            return;
        };
        let stretch = self.stretch != other_mode;
        let mode = match (grip, stretch) {
            (Grip::Body, _) => DragMode::Move,
            (Grip::Start, false) => DragMode::TrimStart,
            (Grip::End, false) => DragMode::TrimEnd,
            (Grip::Start, true) => DragMode::StretchStart,
            (Grip::End, true) => DragMode::StretchEnd,
        };
        let (time, _) = self.locate(position);
        self.drag = Some(ClipDrag {
            clip,
            mode,
            grabbed_at: time,
            original: found.placement(),
            snap,
        });
        self.selected = Some(clip);
        if grip == Grip::Body {
            self.preview_at = time.clamp(0., self.end_seconds());
        }
        let track = found.track.id;
        self.play_track(track, cx);
        cx.notify();
    }

    /// Follows the pointer while a clip is held. Changes stay in memory
    /// until the button is released.
    fn continue_drag(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(drag) = &self.drag else {
            return;
        };
        let (time, lane) = self.locate(position);
        let (clip_id, mode, original, snap) = (drag.clip, drag.mode, drag.original, drag.snap);
        let delta = time - drag.grabbed_at;
        let original_end = original.start + original.length / original.speed;
        let others = || self.clips.iter().filter(|clip| clip.id != clip_id);
        let neighbour_bpms: Vec<f64> = others()
            .filter(|clip| clip.start < original_end && clip.end() > original.start)
            .filter_map(FlowClip::bpm)
            .collect();
        let Some(clip) = self.clips.iter().find(|clip| clip.id == clip_id) else {
            return;
        };
        let placement = dragged_placement(
            mode,
            original,
            delta,
            lane,
            &DragContext {
                track_seconds: clip.track.duration_seconds,
                grid: clip.grid,
                cues: &clip.cues,
                bpm: clip.track.bpm,
                neighbour_bpms: &neighbour_bpms,
                flow_period: 60. / self.flow_bpm(),
                snap,
                reach: (SNAP_PIXELS / self.zoom) as f64,
            },
        );
        if let Some(clip) = self.clips.iter_mut().find(|clip| clip.id == clip_id) {
            clip.lane = placement.lane;
            clip.start = placement.start;
            clip.offset = placement.offset;
            clip.length = placement.length;
            clip.speed = placement.speed;
        }
        cx.notify();
    }

    fn end_drag(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.take() else {
            return;
        };
        let placement = self
            .clips
            .iter()
            .find(|clip| clip.id == drag.clip)
            .map(FlowClip::placement);
        if let Some(placement) = placement.filter(|placement| *placement != drag.original) {
            self.change(cx, |library| library.place_clip(drag.clip, placement));
        } else {
            cx.notify();
        }
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let selected = self.selected;
        let automation_point = self
            .automation
            .iter()
            .flat_map(|lane| &lane.points)
            .find(|point| Some(point.id) == self.selected_automation_point)
            .cloned();
        let open = self.flow;
        let view = cx.weak_entity();
        let flows: Vec<(i64, SharedString)> = self
            .flows
            .iter()
            .map(|flow| {
                (
                    flow.id,
                    format!("{} ({})", flow.name, flow.clip_count).into(),
                )
            })
            .collect();
        let picker = Button::new("pick-flow")
            .outline()
            .small()
            .icon(IconName::Workflow)
            .label(if open.is_some() {
                "Saved flow"
            } else {
                "New flow"
            })
            .dropdown_caret(true)
            .tooltip("Open a saved flow, or start a new one")
            .dropdown_menu(move |menu, _, _| {
                let item = |label: SharedString, flow: Option<i64>| {
                    let view = view.clone();
                    PopupMenuItem::new(label).checked(flow == open).on_click(
                        move |_, window, cx| {
                            view.update(cx, |view, cx| view.open_flow(flow, window, cx))
                                .ok();
                        },
                    )
                };
                let mut menu = menu.item(item("New flow".into(), None));
                if !flows.is_empty() {
                    menu = menu.separator();
                }
                for (id, label) in &flows {
                    menu = menu.item(item(label.clone(), Some(*id)));
                }
                menu
            });
        div()
            .flex()
            .items_center()
            .gap_3()
            .child(picker)
            .when_some(automation_point, |bar, point| {
                bar.child(Button::new("flow-automation-jump")
                    .small().outline().label("Jump")
                    .selected(point.step)
                    .tooltip("Jump to this value at its beat; off ramps from the previous point or clip start")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.change(cx, |library| library.set_flow_automation_point_shape(point.id, !point.step, None));
                    })))
            })
            .child(
                Button::new("flow-from-playlist")
                    .outline()
                    .small()
                    .label("From playlist")
                    .dropdown_caret(true)
                    .tooltip("Create an editable Flow in playlist order")
                    .dropdown_menu({
                        let playlists: Vec<_> = self
                            .playlists
                            .iter()
                            .map(|p| (p.id, p.name.clone()))
                            .collect();
                        let view = cx.weak_entity();
                        move |mut menu, _, _| {
                            for (id, name) in &playlists {
                                let view = view.clone();
                                let id = *id;
                                menu = menu.item(PopupMenuItem::new(name.clone()).on_click(
                                    move |_, window, cx| {
                                        view.update(cx, |view, cx| {
                                            view.import_playlist(id, window, cx)
                                        })
                                        .ok();
                                    },
                                ));
                            }
                            menu
                        }
                    }),
            )
            .child(div().w(px(240.)).child(Input::new(&self.name)))
            .child(
                Button::new("flow-move-tool")
                    .small().outline().label("Move")
                    .selected(!self.slice_tool)
                    .tooltip("Move and trim clips")
                    .on_click(cx.listener(|this, _, _, cx| { this.slice_tool = false; cx.notify(); })),
            )
            .child(
                Button::new("flow-slice-tool")
                    .small().outline().label("Slice")
                    .selected(self.slice_tool)
                    .tooltip("Click a clip to cut it. Nearby Flow beats snap; hold Shift for an exact cut")
                    .on_click(cx.listener(|this, _, _, cx| { this.slice_tool = true; cx.notify(); })),
            )
            .child(div().text_sm().text_color(muted).child(format!(
                "{} · {}",
                match self.clips.len() {
                    1 => "1 track".to_string(),
                    count => format!("{count} tracks"),
                },
                clock(self.end_seconds())
            )))
            .child(div().flex_1())
            .child(
                Button::new("stretch-mode")
                    .outline()
                    .small()
                    .icon(IconName::StretchHorizontal)
                    .label("Stretch")
                    .tooltip(
                        "On: dragging a block's edge changes its tempo. Off: it cuts the track. \
                         Hold Alt while dragging for the other one. (Shift+M)",
                    )
                    .selected(self.stretch)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.stretch = !this.stretch;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("remove-clip")
                    .outline()
                    .small()
                    .icon(IconName::Trash)
                    .label("Remove")
                    .tooltip("Remove the selected track from this flow (Delete)")
                    .disabled(selected.is_none())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(clip) = selected {
                            this.change(cx, |library| library.remove_clip(clip));
                        }
                    })),
            )
            .child(
                Button::new("delete-flow")
                    .ghost()
                    .small()
                    .icon(IconName::Minus)
                    .tooltip("Delete this flow (tracks stay in the library)")
                    .disabled(open.is_none())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(flow) = open {
                            this.change(cx, |library| library.delete_flow(flow));
                            this.open_flow(None, window, cx);
                        }
                    })),
            )
            .child(
                Button::new("zoom-out")
                    .on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, _, cx| {
                        this.set_zoom(
                            this.zoom * 1.2f32.powf(crate::wheel::steps(event)),
                            None,
                            cx,
                        );
                        cx.stop_propagation();
                    }))
                    .ghost()
                    .small()
                    .icon(IconName::ZoomOut)
                    .tooltip("Show more of the set")
                    .disabled(self.zoom <= MIN_ZOOM)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_zoom(this.zoom / 1.5, None, cx);
                    })),
            )
            .child(
                Button::new("zoom-in")
                    .on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, _, cx| {
                        this.set_zoom(
                            this.zoom * 1.2f32.powf(crate::wheel::steps(event)),
                            None,
                            cx,
                        );
                        cx.stop_propagation();
                    }))
                    .ghost()
                    .small()
                    .icon(IconName::ZoomIn)
                    .tooltip("Show more detail")
                    .disabled(self.zoom >= MAX_ZOOM)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_zoom(this.zoom * 1.5, None, cx);
                    })),
            )
            .child(
                Button::new("kick-detail")
                    .ghost()
                    .small()
                    .label("Kick detail")
                    .tooltip("Zoom to individual beats and detected kick transients")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let focus = this
                            .selected
                            .and_then(|id| this.clips.iter().find(|clip| clip.id == id))
                            .or_else(|| this.clips.get(1))
                            .or_else(|| this.clips.first())
                            .map(|clip| clip.start);
                        this.set_zoom(KICK_DETAIL_ZOOM, focus, cx);
                    })),
            )
    }

    fn transport(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.flow;
        div()
            .flex()
            .items_center()
            .gap_3()
            .p_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                Button::new("preview-flow")
                    .small()
                    .outline()
                    .label("Play from cursor")
                    .disabled(open.is_none() || self.clips.is_empty())
                    .tooltip("Audition from the cursor")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(id) = this.flow {
                            cx.emit(FlowEvent::Preview {
                                id,
                                seconds: this.preview_at,
                            });
                        }
                    })),
            )
            .child(
                Button::new("stop-flow-preview")
                    .small()
                    .outline()
                    .label("Stop")
                    .disabled(!self.preview_playing)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(FlowEvent::StopPreview))),
            )
            .child(div().text_sm().child(clock(self.preview_at)))
            .child(
                Button::new("flow-gain-down")
                    .small()
                    .outline()
                    .label("Flow −")
                    .tooltip("Lower the Flow mixer channel for a handoff to Perform")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.flow_gain = (this.flow_gain - 0.1).max(0.);
                        cx.emit(FlowEvent::Gain(this.flow_gain));
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .text_sm()
                    .child(format!("{:.0}%", self.flow_gain * 100.)),
            )
            .child(
                Button::new("flow-gain-up")
                    .small()
                    .outline()
                    .label("Flow +")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.flow_gain = (this.flow_gain + 0.1).min(1.);
                        cx.emit(FlowEvent::Gain(this.flow_gain));
                        cx.notify();
                    })),
            )
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .child("TEMPO AT PLAYHEAD")
                    .child(format!(
                        "{:.2} BPM",
                        self.tempo_map()
                            .bpm_at_beat(self.preview_at * self.flow_bpm() / 60.)
                    )),
            )
            .child(
                Button::new("perform-flow")
                    .small()
                    .outline()
                    .label("Play Flow")
                    .disabled(open.is_none() || self.clips.is_empty())
                    .tooltip("Play this Flow on private F1–F4 decks")
                    .on_click(cx.listener(move |_, _, _, cx| {
                        if let Some(id) = open {
                            cx.emit(FlowEvent::Perform(id));
                        }
                    })),
            )
    }

    /// The block the player's track was picked from, if it is still the
    /// selected one. Key changes made in the player apply to it.
    fn playing_clip(&self) -> Option<&FlowClip> {
        let track = self.playing.as_ref()?.id;
        self.clips
            .iter()
            .find(|clip| Some(clip.id) == self.selected && clip.track.id == track)
    }

    /// The player's key. Clicking it opens a panel with the key on the
    /// Camelot wheel and buttons either side to shift it by a semitone.
    fn key_chip(&self, track: &Track, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted, background, tile) = (
            theme.border,
            theme.muted_foreground,
            theme.background,
            theme.secondary,
        );
        let clip = self.playing_clip();
        let shift = clip.map_or(0, |clip| clip.key_shift);
        let clip_id = clip.map(|clip| clip.id);
        let key = track.camelot.map(|key| key.shifted(shift));
        let label = match (key, shift) {
            (None, _) => "—".to_string(),
            (Some(key), 0) => key.to_string(),
            (Some(key), shift) => format!("{key} ({shift:+})"),
        };
        let step = |id: &'static str, icon: IconName, by: i32, tooltip: &'static str| {
            Button::new(id)
                .outline()
                .icon(icon)
                .tooltip(tooltip)
                .disabled(clip_id.is_none() || key.is_none())
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(clip) = clip_id {
                        this.change(cx, |library| library.set_clip_key_shift(clip, shift + by));
                    }
                }))
        };
        let note = match (clip_id, key, shift) {
            (_, None, _) => "This track's key is not known.".to_string(),
            (None, ..) => "Select a block to shift its key.".to_string(),
            (Some(_), _, 0) => "The track's own key.".to_string(),
            (Some(_), _, 1) => "Up 1 semitone.".to_string(),
            (Some(_), _, -1) => "Down 1 semitone.".to_string(),
            (Some(_), _, shift) if shift > 0 => format!("Up {shift} semitones."),
            (Some(_), _, shift) => format!("Down {} semitones.", -shift),
        };

        div()
            .relative()
            .flex()
            .items_center()
            .gap_2()
            .child(div().text_xs().text_color(muted).child("KEY"))
            .child(
                div()
                    .id("player-key")
                    .px_2()
                    .rounded_sm()
                    .border_1()
                    .border_color(border)
                    .text_sm()
                    .when_some(key, |this, key| {
                        this.bg(key_colour(key, 0.85)).text_color(gpui_kit::white())
                    })
                    .hover(|style| style.border_color(muted))
                    .child(label)
                    .on_click(cx.listener(|this, _, _, cx| {
                        // A click here while the panel is open has already
                        // closed it, as a click outside; do not reopen it.
                        let just_dismissed = this
                            .key_dismissed
                            .take()
                            .is_some_and(|at| at.elapsed() < Duration::from_millis(400));
                        this.key_open = !just_dismissed;
                        cx.notify();
                    })),
            )
            .when(self.key_open, |this| {
                // Painted last, so it floats over the timeline.
                this.child(deferred(
                    div()
                        .id("key-panel")
                        .absolute()
                        // Upwards: there is more room above the player.
                        .bottom(px(30.))
                        .left_0()
                        .occlude()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_2()
                        .p_3()
                        .rounded_lg()
                        .border_1()
                        .border_color(border)
                        .bg(background)
                        .shadow_lg()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_3()
                                .child(step("key-down", IconName::Minus, -1, "Down a semitone"))
                                .child(wheel_display(key, muted))
                                .child(step("key-up", IconName::Plus, 1, "Up a semitone")),
                        )
                        .child(
                            div()
                                .px_2()
                                .rounded_sm()
                                .bg(tile)
                                .text_xs()
                                .text_color(muted)
                                .child(note),
                        )
                        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                            this.key_open = false;
                            this.key_dismissed = Some(Instant::now());
                            cx.notify();
                        })),
                ))
            })
    }

    /// The selected track's whole waveform with its cue points flagged.
    /// Flow playback supplies its position. Nothing is shown
    /// until a track has been picked.
    fn player(&self, deck: Option<&DeckState>, cx: &mut Context<Self>) -> Option<Div> {
        let theme = cx.theme();
        let (border, muted, foreground, tile) = (
            theme.border,
            theme.muted_foreground,
            theme.foreground,
            theme.secondary,
        );
        let panel = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .border_1()
            .border_color(border)
            .rounded_lg();
        let (track, deck) = (self.playing.as_ref()?, deck?);
        let position = self.selected_track_position();
        let duration = deck
            .track
            .as_ref()
            .map_or(track.duration_seconds, |info| info.duration_seconds)
            .max(0.001);
        let audio = self
            .player
            .as_ref()
            .and_then(|player| player.track(0))
            .cloned();
        let wave_bounds = self.wave.clone();

        let flags = self.cues.iter().enumerate().map(|(index, cue)| {
            let seconds = cue.seconds;
            div()
                .id(("cue-flag", index))
                .absolute()
                .left(relative((seconds / duration).clamp(0., 1.) as f32))
                .top_0()
                .h_full()
                .border_l_1()
                .border_color(foreground.opacity(0.8))
                .child(
                    div()
                        .px_1()
                        .rounded_br_sm()
                        .bg(foreground.opacity(0.8))
                        .text_size(px(10.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme.background)
                        .whitespace_nowrap()
                        .child(format!("CUE {} · {}", index + 1, cue.energy)),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.seek_selected_track(seconds, cx);
                        cx.notify();
                    }),
                )
        });

        let waveform = div()
            .id("player-wave")
            .relative()
            .flex_1()
            .h(px(PLAYER_WAVE_HEIGHT))
            .rounded_md()
            .bg(tile.opacity(0.5))
            .overflow_hidden()
            .when_some(audio, |this, audio| {
                this.child(overview(
                    audio,
                    position / duration,
                    self.wave_cache.clone(),
                    wave_bounds,
                    foreground,
                    [None; djcraft_protocol::HOT_CUES],
                    Default::default(),
                    0,
                    false,
                    false,
                ))
            })
            .children(flags)
            .child(
                div()
                    .absolute()
                    .left(relative((position / duration).clamp(0., 1.) as f32))
                    .top_0()
                    .h_full()
                    .w(px(2.))
                    .bg(rgb(0xcaff48)),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    let area = this.wave.get();
                    let width = area.size.width.as_f32().max(1.);
                    let fraction =
                        ((event.position.x - area.origin.x).as_f32() / width).clamp(0., 1.);
                    this.seek_selected_track(fraction as f64 * duration, cx);
                    cx.notify();
                }),
            );

        let chip = |label: &'static str, value: String| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().text_xs().text_color(muted).child(label))
                .child(
                    div()
                        .px_2()
                        .rounded_sm()
                        .border_1()
                        .border_color(border)
                        .text_sm()
                        .child(value),
                )
        };
        let unknown = || "—".to_string();
        let panel = panel
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(waveform),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(match track.artist.as_str() {
                                "" => track.title.clone(),
                                artist => format!("{artist} - {}", track.title),
                            }),
                    )
                    .child(self.key_chip(track, cx))
                    .child(chip(
                        "ENERGY",
                        track
                            .energy
                            .map_or_else(unknown, |energy| energy.to_string()),
                    ))
                    .child(chip(
                        "BPM",
                        track.bpm.map_or_else(unknown, |bpm| {
                            crate::settings::format_bpm(bpm, crate::library_view::bpm_decimals(cx))
                        }),
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(div().text_xs().text_color(muted).child("CUE POINTS"))
                            .child(
                                Button::new("cue-back")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::ChevronLeft)
                                    .tooltip("Previous cue point")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.jump_to_cue(position, false, cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("cue-forward")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::ChevronRight)
                                    .tooltip("Next cue point")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.jump_to_cue(position, true, cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("insert-from-here")
                                    .outline()
                                    .xsmall()
                                    .icon(IconName::ListPlus)
                                    .label("Insert from here")
                                    .tooltip(
                                        "Add this track to the end of the flow, starting at the waveform cursor",
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(track) = this.playing.as_ref().map(|t| t.id) {
                                            this.append_track_from(track, position, cx);
                                        }
                                    })),
                            )
                            .child(
                                Button::new("cue-add")
                                    .outline()
                                    .xsmall()
                                    .label("Add cue")
                                    .tooltip("Add a cue point at the waveform cursor")
                                    .disabled(self.cues.len() >= MAX_CUES)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.add_cue(position, cx)
                                    })),
                            )
                            .child(
                                Button::new("cue-delete")
                                    .outline()
                                    .xsmall()
                                    .label("Delete cue")
                                    .tooltip(
                                        "Remove the cue point at or just before the waveform cursor",
                                    )
                                    .disabled(
                                        !self.cues.iter().any(|cue| cue.seconds <= position + 0.05),
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.delete_cue(position, cx)
                                    })),
                            ),
                    )
                    .child(div().text_sm().text_color(muted).child(format!(
                        "{} / {}",
                        clock(position),
                        clock(duration)
                    ))),
            );
        Some(panel)
    }

    /// Minute marks along the top of the timeline.
    fn ruler(&self, seconds: f64, cx: &Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let tempo_map = self.tempo_map();
        // Keep labels at least about 60 pixels apart.
        let step = [0.5, 1., 2., 5., 10., 30., 60., 120., 300., 600.]
            .into_iter()
            .find(|step| step * self.zoom >= 60.)
            .unwrap_or(600.) as f64;
        let left = (-self.timeline_scroll.offset().x.as_f32()).max(0.) as f64 / self.zoom as f64;
        let visible =
            self.timeline_scroll.bounds().size.width.as_f32().max(1.) as f64 / self.zoom as f64;
        let first = (left / step).floor().max(0.) as usize;
        let last = ((left + visible) / step).ceil().min(seconds / step) as usize;
        let marks = (first..=last.max(first)).map(|index| {
            let at = index as f64 * step;
            let elapsed = tempo_map.seconds_at_beat(at * tempo_map.base_bpm / 60.);
            div()
                .absolute()
                .left(px(at as f32 * self.zoom))
                .top_0()
                .h_full()
                .pl_1()
                .border_l_1()
                .border_color(muted.opacity(0.4))
                .text_xs()
                .text_color(muted)
                .child(if step < 10. {
                    format!("{elapsed:.1}s")
                } else {
                    clock(elapsed)
                })
        });
        div().relative().h(px(RULER_HEIGHT)).children(marks)
    }

    /// A note at each point where one track comes in over another: how far
    /// apart their tempos are and whether their keys mix.
    fn hints(&self, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let (good, bad, muted) = (theme.success, theme.warning, theme.muted_foreground);
        let notes = self.clips.iter().filter_map(|incoming| {
            // The track being mixed out of: the latest one still playing
            // (or only just finished) on another lane when this one starts.
            let outgoing = self
                .clips
                .iter()
                .filter(|other| {
                    other.lane != incoming.lane
                        && other.start < incoming.start
                        && other.end() > incoming.start - 1.
                })
                .max_by(|a, b| a.start.total_cmp(&b.start))?;

            let tempo = match (outgoing.bpm(), incoming.bpm()) {
                (Some(from), Some(to)) => {
                    let change = (to / from - 1.) * 100.;
                    Some((format!("{change:+.1}% BPM"), change.abs() <= 6.))
                }
                _ => None,
            };
            let keys = match (outgoing.camelot(), incoming.camelot()) {
                (Some(from), Some(to)) => {
                    let mixes = from.compatible().contains(&to);
                    Some((format!("{from} → {to}"), mixes))
                }
                _ => None,
            };
            // Energy of each track at the moment the new one comes in.
            let leaving = energy_at(
                outgoing,
                outgoing.offset + (incoming.start - outgoing.start) * outgoing.speed,
            );
            let arriving = energy_at(incoming, incoming.offset);
            let energy = match (leaving, arriving) {
                (Some(from), Some(to)) => Some(format!("energy {from} → {to}")),
                _ => None,
            };
            let part = |part: Option<(String, bool)>, unknown: &'static str| match part {
                Some((text, fits)) => div().text_color(if fits { good } else { bad }).child(text),
                None => div().text_color(muted).child(unknown),
            };
            Some(
                div()
                    .absolute()
                    .left(px(incoming.start as f32 * self.zoom))
                    .top_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .pl_1()
                    .border_l_1()
                    .border_color(muted.opacity(0.6))
                    .text_xs()
                    .whitespace_nowrap()
                    .child(part(tempo, "tempo unknown"))
                    .child(part(keys, "key unknown"))
                    .children(energy.map(|energy| div().text_color(muted).child(energy))),
            )
        });
        div().relative().h(px(HINTS_HEIGHT)).children(notes)
    }

    /// A clip's cue points as numbered lines, with a strip along the bottom
    /// whose brightness follows the energy of each section.
    fn cue_marks(&self, clip: &FlowClip) -> Vec<Div> {
        let visible = |seconds: f64| seconds >= clip.offset && seconds < clip.offset + clip.length;
        // Track time to pixels along the block, which a stretch rescales.
        let x =
            |seconds: f64| px((((seconds - clip.offset) / clip.speed) as f32 * self.zoom).max(0.));
        let mut marks = Vec::new();
        for (index, cue) in clip.cues.iter().enumerate() {
            // The section runs to the next cue, or the end of the track.
            let until = clip
                .cues
                .get(index + 1)
                .map_or(clip.track.duration_seconds, |next| next.seconds);
            let (from, to) = (
                cue.seconds.max(clip.offset),
                until.min(clip.offset + clip.length),
            );
            if to > from {
                marks.push(
                    div()
                        .absolute()
                        .left(x(from))
                        .bottom_0()
                        .w(px(((to - from) / clip.speed) as f32 * self.zoom))
                        .h(px(4.))
                        .bg(gpui_kit::white().opacity(cue.energy as f32 / 10. * 0.75)),
                );
            }
            if visible(cue.seconds) {
                marks.push(
                    div()
                        .absolute()
                        .left(x(cue.seconds))
                        .top_0()
                        .h_full()
                        .pl(px(2.))
                        .border_l_1()
                        .border_color(gpui_kit::white().opacity(0.7))
                        .text_size(px(9.))
                        .text_color(gpui_kit::white().opacity(0.8))
                        .child((index + 1).to_string()),
                );
            }
        }
        marks
    }

    fn beat_labels(&self, clip: &FlowClip) -> Vec<Div> {
        if self.zoom < 70. || self.selected != Some(clip.id) {
            return Vec::new();
        }
        let (Some(first), Some(last)) = (
            source_beat_at(clip, clip.offset),
            source_beat_at(clip, clip.offset + clip.length),
        ) else {
            return Vec::new();
        };
        (first.ceil().max(0.) as i64..=last.floor() as i64)
            .filter(|beat| beat % 4 == 0)
            .filter_map(|beat| {
                let source = source_beat_time(clip, beat as f64)?;
                Some(
                    div()
                        .absolute()
                        .left(px(kick_x(source, clip.offset, clip.speed, self.zoom)))
                        .bottom(px(4.))
                        .px(px(2.))
                        .bg(rgb(0x000000).opacity(0.75))
                        .text_size(px(8.))
                        .text_color(gpui_kit::white())
                        .child(beat.to_string()),
                )
            })
            .collect()
    }

    fn effect_automation(&self, lane: usize) -> Vec<AnyElement> {
        let mut events = self
            .scripts
            .iter()
            .filter_map(|script| {
                let clip = self.clips.iter().find(|clip| clip.id == script.clip_id)?;
                let Program::SetEffect {
                    target,
                    slot,
                    effect,
                } = Program::compile(&script.program).ok()?
                else {
                    return None;
                };
                let target_lane = match target {
                    djcraft_protocol::script::Target::Active => clip.lane,
                    djcraft_protocol::script::Target::Deck(deck) => usize::from(deck),
                    _ => return None,
                };
                if target_lane != lane {
                    return None;
                }
                let source = source_beat_time(clip, script.beat_offset)?;
                let at = clip.start + (source - clip.offset) / clip.speed;
                Some((at, slot, effect))
            })
            .collect::<Vec<_>>();
        events.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut elements = Vec::new();
        let end = self.end_seconds();
        for (index, (at, slot, effect)) in events.iter().enumerate() {
            if effect.enabled {
                let until = events[index + 1..]
                    .iter()
                    .find(|(_, next_slot, _)| next_slot == slot)
                    .map_or(end, |event| event.0);
                if until > *at {
                    elements.push(
                        div()
                            .absolute()
                            .left(px((*at as f32 * self.zoom).max(0.)))
                            .top(px(self.lane_top(lane) + 55.))
                            .w(px(((until - at) as f32 * self.zoom).max(2.)))
                            .h(px(16.))
                            .bg(rgb(0x426020))
                            .text_size(px(9.))
                            .text_color(rgb(0xd8ffa0))
                            .child(format!("FX{} {:?} ON", slot + 1, effect.kind))
                            .into_any_element(),
                    );
                }
            } else {
                elements.push(
                    div()
                        .absolute()
                        .left(px((*at as f32 * self.zoom).max(0.)))
                        .top(px(self.lane_top(lane) + 55.))
                        .h(px(16.))
                        .px_1()
                        .bg(rgb(0x452020))
                        .text_size(px(9.))
                        .text_color(rgb(0xffaaaa))
                        .child(format!("FX{} OFF", slot + 1))
                        .into_any_element(),
                );
            }
        }
        elements
    }

    fn clip_block(&self, clip: &FlowClip, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let id = clip.id;
        let selected = self.selected == Some(id);
        let stretching = self.stretch;
        let (kick_offset, kick_end, kick_speed, kick_zoom) = (
            clip.offset,
            clip.offset + clip.length,
            clip.speed,
            self.zoom,
        );
        let beat_grid = clip
            .grid
            .map(|grid| (grid.first_beat_seconds, grid.bpm))
            .or_else(|| clip.track.bpm.map(|bpm| (0., bpm)))
            .filter(|(_, bpm)| *bpm > 0. && bpm.is_finite() && self.zoom >= 25.);
        let waveform = self.waveforms.get(&clip.track.path).cloned();
        let view_left = -self.timeline_scroll.offset().x.as_f32() - clip.start as f32 * self.zoom;
        let view_width = self.timeline_scroll.bounds().size.width.as_f32();
        let palette = crate::waveform::deck_palette(clip.lane);
        let colour = match clip.camelot() {
            Some(key) => key_colour(key, 0.85),
            None => theme.secondary,
        };
        let tempo = clip.bpm().map(|bpm| {
            if (clip.speed - 1.).abs() < 0.0005 {
                format!("{bpm:.0} BPM")
            } else {
                format!("{bpm:.0} BPM ({:+.1}%)", (clip.speed - 1.) * 100.)
            }
        });
        let detail = [
            tempo,
            clip.camelot().map(|key| match clip.key_shift {
                0 => key.to_string(),
                shift => format!("{key} ({shift:+})"),
            }),
            clip.track.energy.map(|energy| format!("energy {energy}")),
            Some(clock(clip.duration())),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");

        // The grab area on one end of the block. It reaches a little past
        // the block's edge, so the edge itself is easy to catch.
        let handle = |grip: Grip| {
            let name = if grip == Grip::Start {
                "clip-start"
            } else {
                "clip-end"
            };
            div()
                .id((name, id as usize))
                .absolute()
                .top_0()
                .h_full()
                .w(px(HANDLE_WIDTH))
                .map(|this| match grip {
                    Grip::Start => this.left(px(-HANDLE_WIDTH / 3.)),
                    _ => this.right(px(-HANDLE_WIDTH / 3.)),
                })
                .map(|this| {
                    if stretching {
                        this.cursor_ew_resize()
                    } else {
                        this.cursor_col_resize()
                    }
                })
                .flex()
                .justify_center()
                .py_2()
                .child(
                    div()
                        .w(px(3.))
                        .h_full()
                        .rounded_full()
                        .bg(gpui_kit::white().opacity(if selected { 0.7 } else { 0.3 })),
                )
                .hover(|style| style.bg(gpui_kit::white().opacity(0.25)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        window.focus(&this.focus, cx);
                        if this.slice_tool {
                            this.slice_at(id, event.position, event.modifiers.shift, cx);
                        } else {
                            this.begin_drag(
                                id,
                                grip,
                                event.modifiers.alt,
                                !event.modifiers.shift,
                                event.position,
                                cx,
                            );
                        }
                    }),
                )
        };

        div()
            .id(("clip", id as usize))
            .absolute()
            .left(px(clip.start as f32 * self.zoom))
            .top(px(self.lane_top(clip.lane) + 3.))
            .w(px((clip.duration() as f32 * self.zoom).max(2.)))
            .h(px(CLIP_HEIGHT))
            .child(
                div()
                    .relative()
                    .size_full()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .rounded_md()
                    .overflow_hidden()
                    .bg(colour)
                    .border_2()
                    .border_color(if selected { theme.foreground } else { colour })
                    .text_color(gpui_kit::white())
                    .when_some(waveform, move |this, waveform| {
                        this.child(
                            canvas(
                                |_, _, _| {},
                                move |bounds, _, window, _| {
                                    let width = bounds.size.width.as_f32();
                                    let left = view_left.max(0.).min(width);
                                    let right =
                                        (view_left + view_width.max(1.)).max(left).min(width);
                                    let center = bounds.size.height.as_f32() / 2.;
                                    let half = (center - 3.).max(1.);
                                    let mut x = left.floor() as i32;
                                    while (x as f32) < right {
                                        let source =
                                            kick_offset + x as f64 / kick_zoom as f64 * kick_speed;
                                        let next = source + 2. / kick_zoom as f64 * kick_speed;
                                        let first =
                                            (source / waveform.seconds_per_peak).floor().max(0.)
                                                as usize;
                                        let last = ((next / waveform.seconds_per_peak).ceil()
                                            as usize)
                                            .max(first + 1)
                                            .min(waveform.bands.len());
                                        if first < last {
                                            let mut levels = [0f32; 3];
                                            for bands in &waveform.bands[first..last] {
                                                for (level, band) in levels.iter_mut().zip(bands) {
                                                    *level = level.max(*band);
                                                }
                                            }
                                            for (band, level) in levels.into_iter().enumerate() {
                                                let height =
                                                    (level * 2.5).clamp(0., 1.).powf(0.7) * half;
                                                if height > 0.5 {
                                                    window.paint_quad(fill(
                                                        Bounds::new(
                                                            bounds.origin
                                                                + point(
                                                                    px(x as f32),
                                                                    px(center - height),
                                                                ),
                                                            size(px(2.), px(height * 2.)),
                                                        ),
                                                        rgb(palette[band])
                                                            .opacity([0.5, 0.7, 0.85][band]),
                                                    ));
                                                }
                                            }
                                        }
                                        x += 2;
                                    }
                                },
                            )
                            .absolute()
                            .size_full(),
                        )
                    })
                    .when_some(beat_grid, move |this, (first_beat, bpm)| {
                        this.child(
                            canvas(
                                |_, _, _| {},
                                move |bounds, _, window, _| {
                                    let step = 60. / bpm;
                                    let first =
                                        ((kick_offset - first_beat) / step).ceil().max(0.) as i64;
                                    let last = ((kick_end - first_beat) / step).floor() as i64;
                                    let height = bounds.size.height.as_f32();
                                    for beat in first..=last {
                                        let source = first_beat + beat as f64 * step;
                                        let x = kick_x(source, kick_offset, kick_speed, kick_zoom)
                                            .round();
                                        if x < 0. || x >= bounds.size.width.as_f32() {
                                            continue;
                                        }
                                        let bar = beat % 4 == 0;
                                        for y in [0., (height - 7.).max(0.)] {
                                            window.paint_quad(fill(
                                                Bounds::new(
                                                    bounds.origin + point(px(x), px(y)),
                                                    size(px(if bar { 2. } else { 1. }), px(7.)),
                                                ),
                                                gpui_kit::white().opacity(if bar {
                                                    0.8
                                                } else {
                                                    0.45
                                                }),
                                            ));
                                        }
                                    }
                                },
                            )
                            .absolute()
                            .size_full(),
                        )
                    })
                    .child(
                        div()
                            .px_3()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .truncate()
                            .child(clip.track.title.clone()),
                    )
                    .child(div().px_3().text_xs().truncate().child(detail))
                    .children(self.cue_marks(clip))
                    .children(self.beat_labels(clip)),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    window.focus(&this.focus, cx);
                    if this.slice_tool {
                        this.slice_at(id, event.position, event.modifiers.shift, cx);
                    } else {
                        this.begin_drag(
                            id,
                            Grip::Body,
                            false,
                            !event.modifiers.shift,
                            event.position,
                            cx,
                        );
                    }
                }),
            )
            .child(handle(Grip::Start))
            .child(handle(Grip::End))
    }

    fn tempo_map(&self) -> FlowTempoMap {
        FlowTempoMap::new(self.flow_bpm(), self.tempo_points.clone())
    }

    fn tempo_range(&self) -> (f64, f64) {
        if let Some(drag) = &self.tempo_drag {
            return drag.range;
        }
        let low = self
            .tempo_points
            .iter()
            .map(|p| p.bpm)
            .chain(
                self.tempo_points
                    .iter()
                    .filter_map(|p| p.handle.map(|(_, bpm)| bpm)),
            )
            .fold(self.flow_bpm(), f64::min);
        let high = self
            .tempo_points
            .iter()
            .map(|p| p.bpm)
            .chain(
                self.tempo_points
                    .iter()
                    .filter_map(|p| p.handle.map(|(_, bpm)| bpm)),
            )
            .fold(self.flow_bpm(), f64::max);
        let middle = (low + high) / 2.;
        let span = (high - low + 30.).max(50.);
        (
            (middle - span / 2.).max(40.),
            (middle + span / 2.).min(300.),
        )
    }

    fn tempo_y(bpm: f64, range: (f64, f64), height: f32) -> f32 {
        6. + ((range.1 - bpm) / (range.1 - range.0).max(1.)) as f32 * (height - 12.)
    }

    fn select_tempo(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        self.selected_tempo = Some(id);
        self.selected = None;
        if let Some(point) = self.tempo_points.iter().find(|point| point.id == id) {
            self.tempo.update(cx, |input, cx| {
                input.set_value(format!("{:.2}", point.bpm), window, cx)
            });
        }
        cx.notify();
    }

    fn add_tempo_at(
        &mut self,
        position: Point<Pixels>,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(flow) = self.ensure_flow(cx) else {
            return;
        };
        let bounds = self.tempo_bounds.get();
        let x = (position.x - bounds.origin.x).as_f32();
        let mut beat = (x / self.zoom) as f64 * self.flow_bpm() / 60.;
        if !shift {
            beat = beat.round();
        }
        if beat <= 0. {
            return;
        }
        let bpm = self.tempo_map().bpm_at_beat(beat);
        let height = bounds.size.height.as_f32();
        let line_y = Self::tempo_y(bpm, self.tempo_range(), height);
        if ((position.y - bounds.origin.y).as_f32() - line_y).abs() > 10. {
            return;
        }
        let mut new_id = None;
        self.change(cx, |library| {
            new_id = Some(library.add_flow_tempo_point(flow, beat, bpm)?);
            Ok(())
        });
        if let Some(id) = new_id {
            self.select_tempo(id, window, cx);
        }
    }

    fn continue_tempo_drag(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(drag) = self.tempo_drag.clone() else {
            return;
        };
        let Some(index) = self
            .tempo_points
            .iter()
            .position(|point| point.id == drag.original.id)
        else {
            return;
        };
        let height = self.tempo_bounds.get().size.height.as_f32();
        let dx =
            (position.x - drag.mouse.x).as_f32() as f64 / self.zoom as f64 * self.flow_bpm() / 60.;
        let dy = (position.y - drag.mouse.y).as_f32() as f64 * (drag.range.1 - drag.range.0)
            / (height - 12.).max(1.) as f64;
        if drag.curve {
            let Some(next) = self.tempo_points.get(index + 1) else {
                return;
            };
            let midpoint = (
                (drag.original.beat + next.beat) / 2.,
                (drag.original.bpm + next.bpm) / 2.,
            );
            let (beat, bpm) = drag.original.handle.unwrap_or(midpoint);
            self.tempo_points[index].handle = Some((
                (beat + dx).clamp(drag.original.beat + 0.01, next.beat - 0.01),
                (bpm - dy).clamp(40., 300.),
            ));
        } else {
            let previous = index
                .checked_sub(1)
                .and_then(|i| self.tempo_points.get(i))
                .map_or(0., |point| point.beat + 0.125);
            let next = self
                .tempo_points
                .get(index + 1)
                .map_or(f64::MAX, |point| point.beat - 0.125);
            let beat = if drag.original.beat == 0. {
                0.
            } else {
                let proposed = (drag.original.beat + dx).clamp(previous, next);
                if drag.snap {
                    proposed.round().clamp(previous, next)
                } else {
                    proposed
                }
            };
            self.tempo_points[index].beat = beat;
            self.tempo_points[index].bpm = (drag.original.bpm - dy).clamp(40., 300.);
            let bpm = self.tempo_points[index].bpm;
            self.tempo.update(cx, |input, cx| {
                input.set_value(format!("{bpm:.2}"), window, cx)
            });
            self.tempo_points.sort_by(|a, b| a.beat.total_cmp(&b.beat));
        }
        cx.notify();
    }

    fn end_tempo_drag(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.tempo_drag.take() else {
            return;
        };
        let Some(point) = self
            .tempo_points
            .iter()
            .find(|point| point.id == drag.original.id)
        else {
            return;
        };
        if *point == drag.original {
            return;
        }
        let point = point.clone();
        if drag.curve {
            self.change(cx, |library| {
                library.set_flow_tempo_handle(point.id, point.handle)
            });
        } else {
            self.change(cx, |library| {
                library.move_flow_tempo_point(point.id, point.beat, point.bpm)
            });
        }
    }

    fn tempo_lane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let height = if self.tempo_lane_open {
            TEMPO_LANE_OPEN
        } else {
            TEMPO_LANE_CLOSED
        };
        let range = self.tempo_range();
        let map = self.tempo_map();
        let zoom = self.zoom;
        let base_bpm = self.flow_bpm();
        let viewport_left = -self.timeline_scroll.offset().x.as_f32();
        let viewport_width = self.timeline_scroll.bounds().size.width.as_f32();
        let colour = cx.theme().accent;
        let bounds = self.tempo_bounds.clone();
        div()
            .relative()
            .h(px(height))
            .border_b_1()
            .border_color(cx.theme().border)
            .when(self.zoom >= 25., |lane| {
                lane.child(
                    canvas(
                        |_, _, _| {},
                        move |area, _, window, _| {
                            let period = 60. / base_bpm * zoom as f64;
                            let left = viewport_left.max(0.) as f64;
                            let right = (viewport_left + viewport_width.max(1.))
                                .min(area.size.width.as_f32())
                                as f64;
                            let first = (left / period).ceil() as i64;
                            let last = (right / period).floor() as i64;
                            for beat in first..=last.min(first + 4000) {
                                let bar = beat.rem_euclid(4) == 0;
                                window.paint_quad(fill(
                                    Bounds::new(
                                        area.origin
                                            + point(
                                                px((beat as f64 * period).round() as f32),
                                                px(0.),
                                            ),
                                        size(px(if bar { 2. } else { 1. }), area.size.height),
                                    ),
                                    rgb(0xcaff48).opacity(if bar { 0.22 } else { 0.11 }),
                                ));
                            }
                        },
                    )
                    .absolute()
                    .size_full(),
                )
            })
            .when(self.tempo_lane_open, |lane| {
                lane.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.add_tempo_at(event.position, event.modifiers.shift, window, cx);
                    }),
                )
                .child(
                    canvas(
                        move |area, _, _| bounds.set(area),
                        move |area, _, window, _| {
                            let left = viewport_left.max(0.);
                            let right = (viewport_left + viewport_width.max(1.))
                                .min(area.size.width.as_f32());
                            let mut path = PathBuilder::stroke(px(2.));
                            let mut x = left;
                            while x <= right {
                                let beat = x as f64 / zoom as f64 * base_bpm / 60.;
                                let y = Self::tempo_y(map.bpm_at_beat(beat), range, height);
                                let at = area.origin + point(px(x), px(y));
                                if x == left {
                                    path.move_to(at);
                                } else {
                                    path.line_to(at);
                                }
                                x += 3.;
                            }
                            if let Ok(path) = path.build() {
                                window.paint_path(path, colour);
                            }
                        },
                    )
                    .absolute()
                    .size_full(),
                )
                .children(
                    self.tempo_points
                        .iter()
                        .map(|point| {
                            let id = point.id;
                            let selected = self.selected_tempo == Some(id);
                            let x = (point.beat * 60. / base_bpm) as f32 * zoom;
                            let y = Self::tempo_y(point.bpm, range, height);
                            div()
                                .absolute()
                                .left(px((x - 6.).max(0.)))
                                .top(px(y - 6.))
                                .w(px(12.))
                                .h(px(12.))
                                .rounded_full()
                                .border_2()
                                .border_color(if selected { gpui_kit::white() } else { colour })
                                .bg(colour)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        window.focus(&this.focus, cx);
                                        this.select_tempo(id, window, cx);
                                        let index = this
                                            .tempo_points
                                            .iter()
                                            .position(|point| point.id == id);
                                        let owner = index.and_then(|index| {
                                            let index = if event.modifiers.control
                                                && index + 1 == this.tempo_points.len()
                                                && index > 0
                                            {
                                                index - 1
                                            } else {
                                                index
                                            };
                                            this.tempo_points.get(index).cloned()
                                        });
                                        if let Some(original) = owner {
                                            this.tempo_drag = Some(TempoDrag {
                                                original,
                                                mouse: event.position,
                                                curve: event.modifiers.control,
                                                snap: !event.modifiers.shift,
                                                range: this.tempo_range(),
                                            });
                                        }
                                    }),
                                )
                                .into_any_element()
                        })
                        .collect::<Vec<_>>(),
                )
                .when_some(
                    self.selected_tempo.and_then(|id| {
                        let index = self.tempo_points.iter().position(|point| point.id == id)?;
                        self.tempo_points[index].handle.or_else(|| {
                            index
                                .checked_sub(1)
                                .and_then(|previous| self.tempo_points[previous].handle)
                        })
                    }),
                    |lane, (beat, bpm)| {
                        let x = (beat * 60. / base_bpm) as f32 * zoom;
                        let y = Self::tempo_y(bpm, range, height);
                        lane.child(
                            div()
                                .absolute()
                                .left(px(x - 4.))
                                .top(px(y - 4.))
                                .w(px(8.))
                                .h(px(8.))
                                .bg(gpui_kit::white()),
                        )
                    },
                )
            })
    }

    fn timeline(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (border, lane_colour, drop_colour) = {
            let theme = cx.theme();
            (theme.border, theme.secondary, theme.accent)
        };
        let seconds = self.end_seconds() + TAIL_SECONDS;
        let width = px(seconds as f32 * self.zoom);
        let bounds = self.lanes.clone();
        let reference = (self.zoom >= 25.).then_some((0.0, 60. / self.flow_bpm(), 0));
        let viewport_left = -self.timeline_scroll.offset().x.as_f32();
        let viewport_width = self.timeline_scroll.bounds().size.width.as_f32();
        let guide_zoom = self.zoom;

        let automation_rows = self
            .automation
            .iter()
            .map(|lane| {
                let row = self
                    .automation
                    .iter()
                    .filter(|other| other.deck == lane.deck)
                    .position(|other| other.id == lane.id)
                    .unwrap_or(0);
                let top = self.lane_top(lane.deck) + LANE_HEIGHT + row as f32 * AUTOMATION_HEIGHT;
                let id = lane.id;
                let curve = lane.clone();
                let starts = self
                    .clips
                    .iter()
                    .filter(|clip| clip.lane == lane.deck)
                    .map(|clip| clip.start * self.flow_bpm() / 60.)
                    .collect::<Vec<_>>();
                let selected_point = self.selected_automation_point;
                let bpm = self.flow_bpm();
                let zoom = self.zoom;
                let left = viewport_left;
                let viewport = viewport_width;
                div()
                    .absolute()
                    .left_0()
                    .top(px(top))
                    .w_full()
                    .h(px(AUTOMATION_HEIGHT))
                    .border_t_1()
                    .border_color(border)
                    .bg(lane_colour.opacity(0.3))
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| {
                                let start = left.max(0.) as i32;
                                let end = (left + viewport.max(1.)).min(bounds.size.width.as_f32())
                                    as i32;
                                let mut path = PathBuilder::stroke(px(2.));
                                for x in start..end {
                                    let beat = x as f64 / zoom as f64 * bpm / 60.;
                                    let clip_start = starts
                                        .iter()
                                        .copied()
                                        .filter(|start| *start <= beat)
                                        .max_by(f64::total_cmp)
                                        .unwrap_or(0.);
                                    let value = curve.value_at_from(beat, clip_start);
                                    let unit = if curve.parameter == "volume" || curve.discrete() {
                                        value
                                    } else {
                                        (value + 1.) * 0.5
                                    };
                                    let y = (5. + (1. - unit) * (AUTOMATION_HEIGHT - 10.))
                                        .clamp(2., AUTOMATION_HEIGHT - 2.);
                                    let at = bounds.origin + point(px(x as f32), px(y));
                                    if x == start {
                                        path.move_to(at);
                                    } else {
                                        path.line_to(at);
                                    }
                                }
                                if let Ok(path) = path.build() {
                                    window.paint_path(path, rgb(0xcaff48));
                                }
                                for point_data in &curve.points {
                                    let x = (point_data.beat * 60. / bpm) as f32 * zoom;
                                    let unit = if curve.parameter == "volume" || curve.discrete() {
                                        point_data.value
                                    } else {
                                        (point_data.value + 1.) * 0.5
                                    };
                                    let y = 5. + (1. - unit) * (AUTOMATION_HEIGHT - 10.);
                                    if (curve.discrete() || point_data.step)
                                        && x >= left.max(0.) - 2.
                                        && x <= left + viewport.max(1.) + 2.
                                    {
                                        let before = point_data.beat - 0.000001;
                                        let start = starts
                                            .iter()
                                            .copied()
                                            .filter(|start| *start <= before)
                                            .max_by(f64::total_cmp)
                                            .unwrap_or(0.);
                                        let prior = curve.value_at_from(before, start);
                                        let prior_unit =
                                            if curve.parameter == "volume" || curve.discrete() {
                                                prior
                                            } else {
                                                (prior + 1.) * 0.5
                                            };
                                        let prior_y =
                                            5. + (1. - prior_unit) * (AUTOMATION_HEIGHT - 10.);
                                        let top = y.min(prior_y);
                                        let height = (y - prior_y).abs();
                                        if height > 1. {
                                            window.paint_quad(fill(
                                                Bounds::new(
                                                    bounds.origin + point(px(x - 1.), px(top)),
                                                    size(px(2.), px(height)),
                                                ),
                                                rgb(0xcaff48),
                                            ));
                                        }
                                    }
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            bounds.origin + point(px(x - 3.), px(y - 3.)),
                                            size(px(7.), px(7.)),
                                        ),
                                        if selected_point == Some(point_data.id) {
                                            rgb(0xffcc33)
                                        } else {
                                            rgb(0xffffff)
                                        },
                                    ));
                                    if selected_point == Some(point_data.id) {
                                        if let Some((handle_beat, handle_value)) = point_data.handle
                                        {
                                            let hx = (handle_beat * 60. / bpm) as f32 * zoom;
                                            let hu = if curve.parameter == "volume" {
                                                handle_value
                                            } else {
                                                (handle_value + 1.) * 0.5
                                            };
                                            let hy = 5. + (1. - hu) * (AUTOMATION_HEIGHT - 10.);
                                            let mut connector = PathBuilder::stroke(px(1.));
                                            connector.move_to(bounds.origin + point(px(x), px(y)));
                                            connector
                                                .line_to(bounds.origin + point(px(hx), px(hy)));
                                            if let Ok(path) = connector.build() {
                                                window.paint_path(path, rgb(0xffcc33));
                                            }
                                            window.paint_quad(fill(
                                                Bounds::new(
                                                    bounds.origin + point(px(hx - 3.), px(hy - 3.)),
                                                    size(px(7.), px(7.)),
                                                ),
                                                rgb(0xffcc33),
                                            ));
                                        }
                                    }
                                }
                            },
                        )
                        .size_full(),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            window.focus(&this.focus, cx);
                            this.add_automation_point(
                                id,
                                event.position,
                                event.modifiers.shift,
                                event.modifiers.control,
                                window,
                                cx,
                            );
                        }),
                    )
                    .into_any_element()
            })
            .collect::<Vec<_>>();

        let lanes = div()
            .relative()
            .h(px(self.lanes_height()))
            .children((0..FLOW_LANES).map(|lane| {
                div()
                    .absolute()
                    .left_0()
                    .top(px(self.lane_top(lane) + 1.))
                    .w_full()
                    .h(px(LANE_HEIGHT - 2.))
                    .rounded_sm()
                    .bg(lane_colour.opacity(0.5))
                    .drag_over::<DraggedTrack>(move |style, _, _, _| style.bg(drop_colour))
                    .on_drop(cx.listener(|this, dragged: &DraggedTrack, window, cx| {
                        this.drop_track(dragged.id, window.mouse_position(), cx);
                    }))
            }))
            // Remembers where the lanes are, to turn pointer positions into
            // times and lanes.
            .child(
                canvas(move |area, _, _| bounds.set(area), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            )
            .children(
                self.clips
                    .iter()
                    .map(|clip| self.clip_block(clip, cx).into_any_element())
                    .collect::<Vec<_>>(),
            )
            .children((0..FLOW_LANES).flat_map(|lane| self.effect_automation(lane)))
            .children(automation_rows)
            .when_some(reference, move |this, (anchor, period, downbeat)| {
                this.child(
                    canvas(
                        |_, _, _| {},
                        move |area, _, window, _| {
                            let left = (viewport_left / guide_zoom).max(0.) as f64;
                            let right = ((viewport_left + viewport_width.max(1.)) / guide_zoom)
                                .min(area.size.width.as_f32() / guide_zoom)
                                as f64;
                            let first = ((left - anchor) / period).ceil() as i64;
                            let last = ((right - anchor) / period).floor() as i64;
                            for beat in first..=last.min(first + 4000) {
                                let x =
                                    ((anchor + beat as f64 * period) as f32 * guide_zoom).round();
                                let bar = (beat - downbeat as i64).rem_euclid(4) == 0;
                                window.paint_quad(fill(
                                    Bounds::new(
                                        area.origin + point(px(x), px(0.)),
                                        size(px(if bar { 2. } else { 1. }), area.size.height),
                                    ),
                                    rgb(0xcaff48).opacity(if bar { 0.22 } else { 0.11 }),
                                ));
                            }
                        },
                    )
                    .absolute()
                    .size_full(),
                )
            })
            .child(
                div()
                    .absolute()
                    .left(px(self.preview_at as f32 * self.zoom))
                    .top_0()
                    .h_full()
                    .w(px(2.))
                    .bg(drop_colour),
            );

        let tempo_height = if self.tempo_lane_open {
            TEMPO_LANE_OPEN
        } else {
            TEMPO_LANE_CLOSED
        };
        let gutter = div()
            .w(px(LANE_GUTTER_WIDTH))
            .flex_none()
            .h(px(430.))
            .overflow_hidden()
            .child(
                div()
                    .relative()
                    .top(self.timeline_scroll.offset().y)
                    .flex()
                    .flex_col()
                    .child(div().h(px(RULER_HEIGHT)))
                    .child(
                        div()
                            .h(px(tempo_height))
                            .flex()
                            .flex_col()
                            .justify_center()
                            .child(
                                Button::new("master-tempo-lane")
                                    .small()
                                    .outline()
                                    .label(if self.tempo_lane_open {
                                        "▾ TEMPO"
                                    } else {
                                        "▸ TEMPO"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.tempo_lane_open = !this.tempo_lane_open;
                                        cx.notify();
                                    })),
                            )
                            .when(self.tempo_lane_open, |this| {
                                this.child(div().w(px(72.)).child(
                                    Input::new(&self.tempo).disabled(self.selected_tempo.is_none()),
                                ))
                            }),
                    )
                    .child(div().h(px(HINTS_HEIGHT)))
                    .children((0..FLOW_LANES).map(|lane| {
                        let deck = div()
                            .h(px(LANE_HEIGHT))
                            .flex()
                            .items_center()
                            .justify_center()
                            .border_t_1()
                            .border_color(border)
                            .text_sm()
                            .flex_col()
                            .child(format!("F{}", lane + 1))
                            .child(
                                div()
                                    .text_size(px(9.))
                                    .text_color(rgb(0xaacc88))
                                    .child("FX"),
                            )
                            .context_menu({
                                let weak = cx.weak_entity();
                                move |menu, window, cx| {
                                    let weak = weak.clone();
                                    menu.submenu_with_icon(None, "Add Automation Layer", window, cx, move |mut submenu, _, _| {
                                        for (name, parameter, slot) in [
                                            ("Volume", "volume", 0), ("Mute", "mute", 0),
                                            ("EQ Low", "eq_low", 0), ("EQ Mid", "eq_mid", 0),
                                            ("EQ High", "eq_high", 0), ("CFX", "cfx", 0),
                                            ("Deck FX 1", "deck_fx", 0), ("Deck FX 2", "deck_fx", 1),
                                            ("Deck FX 3", "deck_fx", 2),
                                        ] {
                                            let weak = weak.clone();
                                            submenu = submenu.item(PopupMenuItem::new(name).on_click(move |_, _, cx| {
                                                let _ = weak.update(cx, |this, cx| this.add_automation(lane, parameter, slot, cx));
                                            }));
                                        }
                                        submenu
                                    })
                                }
                            });
                        div().flex().flex_col().child(deck).children(self.automation.iter().filter(move |automation| automation.deck == lane).map(|automation| {
                            let id = automation.id;
                            let effect: EffectState = serde_json::from_str(&automation.effect_json).unwrap_or_default();
                            let label = if automation.parameter == "deck_fx" { format!("FX{} {} ▾", automation.slot + 1, effect.kind.label()) } else { automation.parameter.replace('_', " ").to_uppercase() };
                            let point_selected = self.selected_automation_points.get(&id)
                                .is_some_and(|point_id| automation.points.iter().any(|point| point.id == *point_id));
                            let input = self.automation_inputs.get(&id).cloned();
                            div().h(px(AUTOMATION_HEIGHT)).border_t_1().border_color(border)
                                .flex().flex_col().items_center().justify_center().text_size(px(9.))
                                .child(div().truncate().child(label))
                                .when_some(input, |row, input| row.child(div().w(px(62.)).child(
                                    Input::new(&input).xsmall().text_size(px(9.)).h(px(18.))
                                        .disabled(!point_selected)
                                )))
                                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                    this.selected_automation = Some(id);
                                    if let Some(point_id) = this.selected_automation_points.get(&id) {
                                        this.selected_automation_point = Some(*point_id);
                                    }
                                    cx.notify();
                                }))
                                .context_menu({
                                    let weak = cx.weak_entity();
                                    let is_fx = automation.parameter == "deck_fx";
                                    move |mut menu, window, cx| {
                                        if is_fx {
                                            let effect_weak = weak.clone();
                                            menu = menu.submenu_with_icon(None, "Effect", window, cx, move |mut submenu, _, _| {
                                                for kind in EffectKind::ALL {
                                                    let weak = effect_weak.clone();
                                                    submenu = submenu.item(PopupMenuItem::new(kind.label()).on_click(move |_, _, cx| {
                                                        let _ = weak.update(cx, |this, cx| this.set_automation_effect(id, kind, cx));
                                                    }));
                                                }
                                                submenu
                                            });
                                            for field in ["Amount", "Parameter", "Feedback", "Beats"] {
                                                let field_weak = weak.clone();
                                                menu = menu.submenu_with_icon(None, field, window, cx, move |mut submenu, _, _| {
                                                    for value in if field == "Beats" { [0.25, 0.5, 0.75, 1., 2., 4.] } else { [0., 0.2, 0.4, 0.6, 0.8, 1.] } {
                                                        let weak = field_weak.clone();
                                                        submenu = submenu.item(PopupMenuItem::new(format!("{value}")).on_click(move |_, _, cx| {
                                                            let _ = weak.update(cx, |this, cx| this.set_automation_effect_value(id, field, value, cx));
                                                        }));
                                                    }
                                                    submenu
                                                });
                                            }
                                        }
                                        menu.item(PopupMenuItem::new("Remove automation layer").on_click({
                                            let weak = weak.clone();
                                            move |_, _, cx| { let _ = weak.update(cx, |this, cx| this.change(cx, |library| library.remove_flow_automation_lane(id))); }
                                        }))
                                    }
                                })
                        }))
                    })),
            );
        let timeline = div()
            .id("flow-timeline")
            .on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, _, cx| {
                if event.modifiers.control {
                    this.set_zoom(
                        this.zoom * 1.2f32.powf(crate::wheel::steps(event)),
                        None,
                        cx,
                    );
                    cx.stop_propagation();
                }
            }))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let key = event.keystroke.key.as_str();
                if key == "backspace" || key == "delete" {
                    if let Some(id) = this.selected_automation_point {
                        this.change(cx, |library| library.remove_flow_automation_point(id));
                    } else if let Some(id) = this.selected_tempo {
                        this.change(cx, |library| library.remove_flow_tempo_point(id));
                    } else if let Some(clip) = this.selected {
                        this.change(cx, |library| library.remove_clip(clip));
                    }
                } else if key == "m" && event.keystroke.modifiers.shift {
                    this.stretch = !this.stretch;
                    cx.notify();
                } else if key == "space" {
                    if this.preview_playing {
                        cx.emit(FlowEvent::StopPreview);
                    } else if let Some(id) = this.flow {
                        cx.emit(FlowEvent::Preview {
                            id,
                            seconds: this.preview_at,
                        });
                    }
                    cx.stop_propagation();
                }
            }))
            .overflow_scroll()
            .track_scroll(&self.timeline_scroll)
            .relative()
            .min_w_0()
            .flex_1()
            .h(px(430.))
            .border_1()
            .border_color(border)
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                if this.automation_drag.is_some() {
                    if event.pressed_button == Some(MouseButton::Left) {
                        this.continue_automation_drag(event.position, window, cx);
                    } else {
                        this.end_automation_drag(cx);
                    }
                    return;
                }
                if this.tempo_drag.is_some() {
                    if event.pressed_button == Some(MouseButton::Left) {
                        this.continue_tempo_drag(event.position, window, cx);
                    } else {
                        this.end_tempo_drag(cx);
                    }
                    return;
                }
                // A release outside the window is never reported, so a drag
                // also ends when the pointer comes back with the button up.
                if this.drag.is_some() && event.pressed_button != Some(MouseButton::Left) {
                    this.end_drag(cx);
                } else {
                    this.continue_drag(event.position, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.end_automation_drag(cx);
                    this.end_tempo_drag(cx);
                    this.end_drag(cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.end_automation_drag(cx);
                    this.end_tempo_drag(cx);
                    this.end_drag(cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.preview_at = this.locate(event.position).0.clamp(0., this.end_seconds());
                    this.selected = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w(width)
                    .child(self.ruler(seconds, cx))
                    .child(self.tempo_lane(cx))
                    .child(self.hints(cx))
                    .child(lanes),
            )
            .child(Scrollbar::new(&self.timeline_scroll).mode(ScrollbarMode::Always));
        div()
            .flex()
            .w_full()
            .border_1()
            .border_color(border)
            .rounded_lg()
            .p_2()
            .child(gutter)
            .child(timeline)
    }
}

fn kick_x(source_seconds: f64, offset: f64, speed: f64, zoom: f32) -> f32 {
    ((source_seconds - offset) / speed) as f32 * zoom
}

/// Where a held clip should be, `delta` seconds of timeline from where it
/// was grabbed.
fn dragged_placement(
    mode: DragMode,
    original: ClipPlacement,
    delta: f64,
    lane: usize,
    context: &DragContext,
) -> ClipPlacement {
    let duration = original.length / original.speed;
    let end = original.start + duration;
    // Where a cut should land in the track: on a cue point if one is close,
    // otherwise on a bar. `reach` is in timeline seconds.
    let snap = |seconds: f64| {
        if context.snap {
            snap_in_track(
                seconds,
                context.grid,
                context.cues,
                context.reach * original.speed,
            )
        } else {
            seconds
        }
    };
    let mut placement = original;
    let minimum = if original.length < MIN_CLIP_SECONDS {
        MIN_SLICE_SECONDS
    } else {
        MIN_CLIP_SECONDS
    };
    match mode {
        DragMode::Move => {
            let mut start = (original.start + delta).max(0.);
            if let Some(grid) = context.grid.filter(|_| context.snap) {
                let beat_offset = (grid.first_beat_seconds - original.offset) / original.speed;
                let shift = snap_flow_start(start, beat_offset, context.flow_period) - start;
                if shift.abs() <= context.reach {
                    start = (start + shift).max(0.);
                }
            }
            placement.start = start;
            placement.lane = lane;
        }
        // Cutting moves one end through the track; the other end stays
        // where it is on the timeline.
        DragMode::TrimStart => {
            let end_in_track = original.offset + original.length;
            let offset = snap(original.offset + delta * original.speed)
                .clamp(0., (end_in_track - minimum).max(0.))
                // The clip cannot start before the timeline does.
                .max(original.offset - original.start * original.speed);
            placement.offset = offset;
            placement.start = original.start + (offset - original.offset) / original.speed;
            placement.length = end_in_track - offset;
        }
        DragMode::TrimEnd => {
            let end_in_track = snap(original.offset + original.length + delta * original.speed)
                .clamp(
                    original.offset + minimum,
                    context.track_seconds.max(original.offset + minimum),
                );
            placement.length = end_in_track - original.offset;
        }
        // Stretching keeps the same music and changes how long it takes.
        DragMode::StretchEnd => {
            placement.speed = snap_speed(original.length / (duration + delta).max(0.01), context);
        }
        DragMode::StretchStart => {
            let speed = snap_speed(original.length / (duration - delta).max(0.01), context);
            placement.speed = speed;
            placement.start = (end - original.length / speed).max(0.);
        }
    }
    placement
}

/// The speed a stretch should settle on: the tempo of an overlapping clip
/// if it is close to one, otherwise a whole number of BPM. A track with no
/// known tempo moves in steps of half a percent.
fn snap_speed(speed: f64, context: &DragContext) -> f64 {
    let speed = speed.clamp(MIN_CLIP_SPEED, MAX_CLIP_SPEED);
    if !context.snap {
        return speed;
    }
    let snapped = match context.bpm {
        Some(bpm) => {
            let tempo = speed * bpm;
            let neighbour = context
                .neighbour_bpms
                .iter()
                .copied()
                .filter(|other| (other - tempo).abs() <= TEMPO_MAGNET_BPM)
                .min_by(|a, b| (a - tempo).abs().total_cmp(&(b - tempo).abs()));
            neighbour.unwrap_or_else(|| tempo.round()) / bpm
        }
        None => (speed * 200.).round() / 200.,
    };
    snapped.clamp(MIN_CLIP_SPEED, MAX_CLIP_SPEED)
}

/// The length of one bar, taking four beats to the bar.
fn bar_seconds(grid: TempoResult) -> f64 {
    grid.bar_seconds()
}

/// The nearest bar line to a position in a track. Without a beat grid the
/// position is returned to the nearest tenth of a second.
fn snap_to_bar(seconds: f64, grid: Option<TempoResult>) -> f64 {
    match grid {
        Some(grid) => {
            let (first, bar) = (grid.first_bar_seconds(), bar_seconds(grid));
            first + ((seconds - first) / bar).round() * bar
        }
        None => (seconds * 10.).round() / 10.,
    }
}

/// Where a trimmed end should land in its track: on a cue point if one is
/// within `reach` seconds, otherwise on the nearest bar.
fn snap_in_track(seconds: f64, grid: Option<TempoResult>, cues: &[CuePoint], reach: f64) -> f64 {
    cues.iter()
        .map(|cue| cue.seconds)
        .filter(|cue| (cue - seconds).abs() <= reach)
        .min_by(|a, b| (a - seconds).abs().total_cmp(&(b - seconds).abs()))
        .unwrap_or_else(|| snap_to_bar(seconds, grid))
}

/// The energy of a clip's track at a time within the track: that of the
/// section it falls in, or of the whole track if it has no cue points.
fn energy_at(clip: &FlowClip, seconds: f64) -> Option<u8> {
    clip.cues
        .iter()
        .rev()
        .find(|cue| cue.seconds <= seconds + 0.01)
        .map(|cue| cue.energy)
        .or(clip.track.energy)
}

fn clock(seconds: f64) -> String {
    let seconds = seconds.max(0.).round() as u64;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn snap_slice_time(time: f64, bpm: f64, zoom: f32, free: bool) -> f64 {
    let period = 60. / bpm;
    let beat = (time / period).round() * period;
    let reach = (SNAP_PIXELS as f64 / zoom as f64).min(0.03);
    if !free && (time - beat).abs() <= reach {
        beat
    } else {
        time
    }
}

impl Render for FlowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_automation_inputs(window, cx);
        if let Some(error) = self.error.take() {
            window.defer(cx, move |window, cx| {
                window.push_notification(Notification::error(error), cx);
            });
        }
        let deck = self
            .player
            .as_mut()
            .and_then(|player| player.state().decks.into_iter().next());
        // The player's position comes from the engine, so keep drawing
        // while it moves or its track is still loading.
        let moving = |deck: &DeckState| {
            deck.playing || deck.loading || deck.track.as_ref().is_some_and(|t| !t.fully_loaded)
        };
        if deck.as_ref().is_some_and(moving) {
            window.request_animation_frame();
        }
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .gap_3()
            .child(self.toolbar(cx))
            .child(self.timeline(cx))
            .child(self.transport(cx))
            .children(self.player(deck.as_ref(), cx))
            .child(div().flex().flex_1().min_h_0().child(self.browser.clone()))
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: that would bring in GPUI's own `test` attribute.
    use super::{
        DragContext, DragMode, clock, dragged_placement, kick_x, snap_in_track, snap_slice_time,
        snap_to_bar,
    };
    use djcraft_library::TempoResult;
    use djcraft_library::{ClipPlacement, CuePoint};

    #[test]
    fn slice_snaps_only_close_beats() {
        assert!((snap_slice_time(0.49, 120., 100., false) - 0.5).abs() < 1e-9);
        assert_eq!(snap_slice_time(0.42, 120., 100., false), 0.42);
        assert_eq!(snap_slice_time(0.49, 120., 100., true), 0.49);
    }

    #[test]
    fn kick_markers_follow_clip_trim_stretch_and_zoom() {
        assert_eq!(kick_x(12., 10., 1., 120.), 240.);
        assert_eq!(kick_x(12., 11., 1., 120.), 120.);
        assert_eq!(kick_x(12., 10., 2., 120.), 120.);
        assert_eq!(kick_x(12., 10., 1., 240.), 480.);
    }

    #[test]
    fn positions_snap_to_bar_lines() {
        let grid = Some(TempoResult {
            bpm: 120.,
            first_beat_seconds: 0.5,
            downbeat: 0,
            confidence: 1.,
        });
        // At 120 BPM a bar lasts two seconds: 0.5, 2.5, 4.5, ...
        assert_eq!(snap_to_bar(0., grid), 0.5);
        assert_eq!(snap_to_bar(1.6, grid), 2.5);
        assert_eq!(snap_to_bar(3.4, grid), 2.5);
        assert_eq!(snap_to_bar(3.6, grid), 4.5);
        assert_eq!(snap_to_bar(7.26, None), 7.3);
        // When the bar starts on the second beat, lines fall half a second on.
        let later = grid.map(|grid| TempoResult {
            downbeat: 1,
            ..grid
        });
        assert_eq!(snap_to_bar(0.9, later), 1.0);
        assert_eq!(snap_to_bar(3.4, later), 3.0);
        assert_eq!(clock(125.4), "2:05");

        // A cue point within reach wins over the bar line.
        let cues = [CuePoint {
            seconds: 3.2,
            energy: 5,
        }];
        assert_eq!(snap_in_track(3.0, grid, &cues, 0.5), 3.2);
        assert_eq!(snap_in_track(3.0, grid, &cues, 0.1), 2.5);
    }

    /// A four-minute clip of a 120 BPM track, placed one minute in.
    fn clip() -> ClipPlacement {
        ClipPlacement {
            lane: 0,
            start: 60.,
            offset: 0.,
            length: 240.,
            speed: 1.,
        }
    }

    fn context<'a>(neighbour_bpms: &'a [f64]) -> DragContext<'a> {
        DragContext {
            track_seconds: 240.,
            grid: Some(TempoResult {
                bpm: 120.,
                first_beat_seconds: 0.,
                downbeat: 0,
                confidence: 1.,
            }),
            cues: &[],
            bpm: Some(120.),
            neighbour_bpms,
            flow_period: 0.5,
            snap: true,
            reach: 1.,
        }
    }

    #[test]
    fn moving_a_clip_snaps_its_beats_to_the_flow_grid() {
        let mut context = context(&[]);
        context.flow_period = 0.50001958;
        context.reach = 0.025;
        let placed = dragged_placement(DragMode::Move, clip(), 0., 1, &context);
        assert!((placed.start - 60.00235).abs() < 0.00001);
        context.snap = false;
        let free = dragged_placement(DragMode::Move, clip(), 0., 1, &context);
        assert_eq!(free.start, 60.);
    }

    #[test]
    fn dragging_an_edge_cuts_the_track() {
        let none = context(&[]);
        // Left edge dragged 8.6 s right: the clip starts later, and further
        // into the track, on a bar line (bars are 2 s at 120 BPM).
        let cut = dragged_placement(DragMode::TrimStart, clip(), 8.6, 0, &none);
        assert_eq!(
            (cut.start, cut.offset, cut.length, cut.speed),
            (68., 8., 232., 1.)
        );
        // Right edge dragged 31 s left: it ends earlier; the start stays.
        let cut = dragged_placement(DragMode::TrimEnd, clip(), -31., 0, &none);
        assert_eq!((cut.start, cut.offset, cut.length), (60., 0., 210.));
        // Neither edge can go past the ends of the track.
        let cut = dragged_placement(DragMode::TrimStart, clip(), -50., 0, &none);
        assert_eq!((cut.start, cut.offset, cut.length), (60., 0., 240.));
        let cut = dragged_placement(DragMode::TrimEnd, clip(), 50., 0, &none);
        assert_eq!(cut.length, 240.);
    }

    #[test]
    fn stretching_an_edge_changes_the_tempo() {
        let none = context(&[]);
        // Right edge pulled in by about 4 s: the same music in less time is
        // faster, settling on a whole BPM (122), and the start does not move.
        let fast = dragged_placement(DragMode::StretchEnd, clip(), -4., 0, &none);
        assert!((fast.speed * 120. - 122.).abs() < 1e-9);
        assert_eq!((fast.start, fast.offset, fast.length), (60., 0., 240.));
        // Left edge pulled out: slower, and the end stays where it was.
        let slow = dragged_placement(DragMode::StretchStart, clip(), -10., 0, &none);
        assert!((slow.speed * 120. - 115.).abs() < 1e-9);
        assert!((slow.start + slow.length / slow.speed - 300.).abs() < 1e-9);

        // Close to an overlapping clip's tempo, it locks onto it exactly.
        let beside = context(&[121.5]);
        let matched = dragged_placement(DragMode::StretchEnd, clip(), -4., 0, &beside);
        assert!((matched.speed * 120. - 121.5).abs() < 1e-9);

        // A stretch cannot go beyond half or double speed.
        let limit = dragged_placement(DragMode::StretchEnd, clip(), -239., 0, &none);
        assert_eq!(limit.speed, 2.);
    }

    #[test]
    fn a_moved_clip_uses_the_flow_grid_instead_of_clip_edges() {
        let beside = context(&[]);
        let moved = dragged_placement(DragMode::Move, clip(), 99.5, 2, &beside);
        assert_eq!((moved.start, moved.lane), (159.5, 2));
        let free = dragged_placement(DragMode::Move, clip(), 50., 1, &beside);
        assert_eq!(free.start, 110.);
    }
}
