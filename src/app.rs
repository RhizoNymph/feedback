//! The main window: node graph, live previews, background/pane viewers and the GLSL editor.

mod audio_nodes_ui;
mod audio_ui;
mod claude_ui;
mod controls;
mod disk;
mod export_ui;
mod layout;
mod library_ui;
mod live_ui;
mod midi_ui;
mod modulators_ui;
mod output_ui;
mod perform_ui;
mod project_ui;
mod rename_ui;
mod scripts_ui;
mod settings_ui;
mod undo;
mod video_ui;
mod world_ui;
mod timeline_ui;
mod transport_ui;
mod tracks_ui;
mod tweak_ui;
mod zoom;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Editor, EditorState, InputEvent, InputState};
use gpui_kit::component::Sizable;
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::audio::AudioEngine;
use crate::graph::{ControlKind, Graph, NodeId, ParamId, Scope};
use crate::library::{self, Preset};
use crate::modulation::Clock;
use crate::renderer::{self, NodeDesc, RendererHandle, Scene, TransportState, ViewRequest, ViewSlot};
use crate::shaders::{self, ParamDecl};
use controls::{ControlDrag, ParamEdit};
use export_ui::{ExportDialog, ExportProgress};
use layout::PaneKind;
use modulators_ui::{MOD_COLOR, ModField, RouteOwner};

gpui_kit::actions!(
    feedback,
    [
        Save, TogglePause, Restart, AddNode, DuplicateNode, DeleteNode, CloseEditor, Undo, Redo, MakeKnob,
        ToggleMaximize, TogglePrimarySidebar, ToggleSecondarySidebar, ToggleBottomPanel,
        NewProject, OpenProject, SaveProjectAs, Exit,
    ]
);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-s", Save, None),
        // Projects (Ctrl+N already adds a node).
        KeyBinding::new("ctrl-shift-n", NewProject, None),
        KeyBinding::new("ctrl-o", OpenProject, None),
        KeyBinding::new("ctrl-shift-s", SaveProjectAs, None),
        KeyBinding::new("ctrl-q", Exit, None),
        KeyBinding::new("ctrl-n", AddNode, None),
        KeyBinding::new("ctrl-d", DuplicateNode, None),
        KeyBinding::new("ctrl-p", TogglePause, None),
        KeyBinding::new("ctrl-z", Undo, None),
        KeyBinding::new("ctrl-shift-z", Redo, None),
        KeyBinding::new("ctrl-y", Redo, None),
        KeyBinding::new("ctrl-shift-p", Restart, None),
        KeyBinding::new("ctrl-delete", DeleteNode, None),
        KeyBinding::new("escape", CloseEditor, None),
        KeyBinding::new("alt-k", MakeKnob, None),
        // Layout (ADR-73), as in VS Code: Ctrl+B and Ctrl+Alt+B fold the primary and secondary
        // sidebars, Ctrl+J the bottom panel, and Ctrl+K Ctrl+M maximizes (VS Code's "maximize
        // editor group"). Ctrl+Shift+M does the same in one keystroke.
        KeyBinding::new("ctrl-b", TogglePrimarySidebar, None),
        KeyBinding::new("ctrl-alt-b", ToggleSecondarySidebar, None),
        KeyBinding::new("ctrl-j", ToggleBottomPanel, None),
        KeyBinding::new("ctrl-k ctrl-m", ToggleMaximize, None),
        KeyBinding::new("ctrl-shift-m", ToggleMaximize, None),
    ]);
}

const NODE_W: f32 = 208.0;
/// How narrow and wide a shader node can be made.
const MIN_NODE_W: f32 = 140.0;
const MAX_NODE_W: f32 = 1200.0;
const HEADER_H: f32 = 26.0;
const PORT: f32 = 12.0;
const EDITOR_W: f32 = 520.0;
const PANE_W: f32 = 480.0;
const MIN_PANEL_W: f32 = 260.0;
/// Space the graph keeps when panels are dragged wide.
const MIN_GRAPH_W: f32 = 240.0;
const RESOLUTIONS: [[u32; 2]; 4] = [[640, 360], [1280, 720], [1920, 1080], [1024, 1024]];

mod colors {
    pub const BG: u32 = 0x16171b;
    pub const PANEL: u32 = 0x1f2127;
    pub const BORDER: u32 = 0x33363f;
    pub const NODE: u32 = 0x2a2d35;
    pub const TEXT: u32 = 0xd8dae0;
    pub const MUTED: u32 = 0x8a8f9c;
    pub const ACCENT: u32 = 0x4fa3ff;
    pub const ERROR: u32 = 0xff5c5c;
    pub const WIRE: u32 = 0x9aa3b5;
    pub const PORT_IN: u32 = 0x5ccf8a;
    pub const PORT_OUT: u32 = 0xf0b44c;
    /// Nodes in scope of the hovered control.
    pub const SCOPE: u32 = 0xc77dff;
}

/// Which part of the graph is on screen. Control-domain nodes (modulators) show in every
/// view; audio nodes arrive with the audio engine. Each view keeps its own layout.
use crate::graph::View as GraphView;

#[derive(Clone, Copy, PartialEq)]
enum Panel {
    Pane,
    Editor,
    Claude,
}

enum Drag {
    Pan { last: Point<Pixels> },
    Node { id: NodeId, grab: Point<Pixels> },
    Wire { from: NodeId, mouse: Point<Pixels> },
    Resize { panel: Panel, start_x: Pixels, start_w: f32 },
    Control { param: ParamId, mode: ControlDrag },
    ModNode { id: NodeId, grab: Point<Pixels> },
    /// Dragging a modulator's output toward a control card; `mouse` is in window coordinates.
    /// From output `output` of modulator `from`.
    ModWire { from: NodeId, output: u8, mouse: Point<Pixels> },
    ModField { id: NodeId, field: ModField, start_x: Pixels, start: f32 },
    /// Route depth on a control card or modulator.
    Depth { owner: RouteOwner, index: usize, start_x: Pixels, start: f32 },
    Steps { id: NodeId },
    Track { id: NodeId, field: tracks_ui::TrackField, start_x: Pixels, start: f32 },
    /// Moving a track along the TRACKS view by its grip (the order is the mix order).
    TrackMove { id: NodeId, moved: bool },
    /// Sweeping an audio-band modulator's range across the spectrum.
    Band { id: NodeId, start_hz: f32 },
    AudioNode { id: NodeId, grab: Point<Pixels> },
    /// An audio wire from `from`'s output; `mouse` is graph-local.
    AudioWire { from: NodeId, mouse: Point<Pixels> },
    AudioParam { id: NodeId, index: u32, start_x: Pixels, start: f32 },
    /// Driving `iMouse` from the pane (or the background, with Alt).
    Mouse { view: ViewSlot },
    /// A keyframe in the timeline drawer (`index` into the take's events).
    Keyframe { take: usize, param: ParamId, index: usize },
    /// A number in the code editor (the state is in `tweak`).
    Tweak,
    /// A shader node's resize corner (its width, in graph units).
    NodeSize { id: NodeId, start_x: Pixels, start_w: f32 },
    /// A control card being moved: to another place in the bar, into a group or into a
    /// node's control panel. Window coordinates.
    Card { param: ParamId, start: Point<Pixels>, mouse: Point<Pixels> },
    /// Orbiting (or panning) a World node's editor view.
    WorldOrbit { node: NodeId, last: Point<Pixels>, pan: bool },
    /// Moving an object in a world across a plane (through `plane_point`, facing `normal`).
    WorldMove { node: NodeId, object: crate::world::ObjectId, plane_point: glam::Vec3, normal: glam::Vec3, offset: glam::Vec3 },
    /// Moving one of a path's keys (index `key`) across a plane, like `WorldMove`.
    WorldKey { node: NodeId, object: crate::world::ObjectId, key: usize, plane_point: glam::Vec3, normal: glam::Vec3, offset: glam::Vec3 },
    /// Scrubbing a number in the world inspector.
    WorldField { node: NodeId, object: Option<crate::world::ObjectId>, field: world_ui::WField, start_x: Pixels, start: f32 },
}

pub struct FeedbackApp {
    graph: Graph,
    /// Video sources: status, the source menu.
    video: video_ui::VideoUi,
    project_dir: PathBuf,
    renderer: RendererHandle,

    previews: HashMap<NodeId, Arc<RenderImage>>,
    views: HashMap<ViewSlot, Arc<RenderImage>>,
    errors: HashMap<NodeId, String>,
    fps: f32,
    gpu_name: Arc<str>,
    status: Option<SharedString>,

    // Transport. The render thread owns the running clock; `clock` is where the last frame
    // was rendered.
    playing: bool,
    restart: u64,
    clock: Clock,
    clock_at: Instant,
    taps: Vec<Instant>,
    /// Link peers as of the last frame, when Link is on.
    link_peers: Option<u64>,
    bpm_input: Entity<InputState>,
    bpm_stale: bool,

    /// Uniform values after modulation, from the last frame.
    modulated: HashMap<String, [f32; 2]>,
    mod_outputs: HashMap<NodeId, f32>,
    /// Smoothed 0..1 level per audio-band modulator.
    mod_band_levels: HashMap<NodeId, f32>,
    /// What each script modulator last published (outputs, picture, errors).
    script_snaps: HashMap<NodeId, crate::engine::modprog::Snapshot>,
    /// When the UI last ran the scripts itself (only without an audio engine).
    scripts_run_at: Option<Instant>,
    /// The number being Ctrl-dragged in the editor, and the one Ctrl hovers.
    tweak: Option<tweak_ui::Tweak>,
    tweak_hover: Option<Bounds<Pixels>>,
    hover_mod: Option<NodeId>,
    /// What a dragged control card would land in: a group, a node's control panel, the bar.
    hover_group: Option<u64>,
    hover_panel: Option<NodeId>,
    hover_bar: bool,
    /// A group's name being edited in its legend.
    group_rename: Option<(u64, Entity<InputState>, Subscription)>,
    /// Tracks in Live with the Feedback Bridge plugin.
    bridge: crate::live_bridge::LiveBridge,
    /// Naming a bridged track: (slot, input).
    live_rename: Option<(usize, Entity<InputState>, Subscription)>,
    /// The Live clock last handed to the audio engine (outer `None`: nothing sent yet).
    live_engine_key: Option<Option<(usize, u64)>>,
    /// The graph as last saved or loaded (JSON), for unsaved changes.
    saved_graph: String,
    /// Project files as last read or written, to pick up changes on disk (FU-52).
    disk: disk::DiskState,
    window_title: String,
    /// When unsaved changes were last looked for, and whether there were any.
    unsaved_seen: (Instant, bool),
    /// Exit has been asked and answered: the window may close.
    exiting: bool,
    /// The 3D editor's cameras and selections.
    world_ui: world_ui::WorldUi,
    /// Art-Net and sACN input, started when a control first follows DMX.
    dmx_input: Option<crate::lights::Input>,
    /// Takes in the renderer's frames; replaced (and so stopped) with the renderer.
    frames_task: Option<Task<()>>,
    /// The last value each control sent as MIDI CC: (control, axis) -> 7- or 14-bit value.
    cc_sent: HashMap<(ParamId, usize), u16>,
    graph_view: GraphView,
    /// Periodic fps and timing log, when `FEEDBACK_STATS` is set.
    stats: Option<Stats>,

    /// The node open in the editor.
    selected: Option<NodeId>,
    /// Highlighted nodes (ctrl-click adds); new control scopes are taken from here.
    selection: BTreeSet<NodeId>,
    background: Option<NodeId>,
    pane: Option<NodeId>,
    pan: Point<Pixels>,
    /// Graph zoom (1 = 100%).
    zoom: f32,
    drag: Option<Drag>,
    editor_width: f32,
    pane_width: f32,
    /// The Claude pane: an interactive `claude` session in the project folder (ADR-72).
    claude: Option<Entity<crate::terminal::TerminalView>>,
    claude_width: f32,

    hover_param: Option<ParamId>,
    param_edit: Option<ParamEdit>,
    /// The text boxes of text controls (made during render, which has the window).
    text_inputs: HashMap<ParamId, (Entity<InputState>, Subscription)>,

    audio: AudioEngine,
    /// Smoothed 0..1 level per audio-band control.
    audio_texture: Option<Arc<[u8]>>,
    audio_loading: bool,

    library: Vec<Preset>,
    show_library: bool,
    /// The MIDI panel replaces the library panel while open.
    show_midi: bool,
    show_perform: bool,
    perform: perform_ui::PerformState,
    /// The control bar grows to two rows (scrolling vertically past that), or stays at one.
    bar_expanded: bool,
    /// Collapsed sidebars and control bar (kept in the settings file), and the last saved copy.
    layout: crate::settings::Layout,
    saved_layout: crate::settings::Layout,
    /// The maximized pane and the one last clicked in (ADR-73).
    panes: layout::Panes,
    bar_scroll: ScrollHandle,
    /// The page of eight controls bank encoders (Push) drive, and the encoder being touched.
    push_page: usize,
    push_touch: Option<usize>,
    /// Controls shift-clicked in the bar (to group them, or combine two into an XY pad).
    bar_selection: Vec<ParamId>,
    /// The TRACKS view replaces the graph.
    tracks_view: bool,
    /// The track whose controls the bar (and the encoders) show; `None`: all controls.
    focus_track: Option<NodeId>,
    /// The track fader whose "pick a modulator" list is open.
    track_mod_picker: Option<(NodeId, tracks_ui::TrackField)>,
    /// A user library item whose delete is waiting for a second click.
    library_delete: Option<library_ui::LibraryItem>,
    script_library: Vec<library::ScriptPreset>,
    device_library: Vec<library::DevicePreset>,
    /// Shadertoy iMouse, sent with the scene.
    mouse: [f32; 4],
    /// Graph snapshots for undo/redo.
    history: undo::History,
    rename: Option<rename_ui::Rename>,
    /// Output windows (projectors, second screens).
    outputs: Vec<output_ui::Output>,
    /// NDI sources: node and its sender.
    ndi: Vec<(NodeId, crate::ndi::NdiSender)>,
    /// The take open in the timeline drawer.
    timeline: Option<usize>,
    timeline_bounds: Rc<RefCell<HashMap<ParamId, Bounds<Pixels>>>>,
    midi: midi_ui::MidiState,
    audio_sync: audio_nodes_ui::AudioSync,
    audio_settings: Option<settings_ui::AudioSettingsDialog>,
    /// Installed VST3 plugins (filled in by a background scan).
    plugin_catalog: Vec<audio_nodes_ui::PluginEntry>,
    library_sections: library_ui::LibrarySections,
    /// The library panel's search box, and what's in it.
    library_search: Entity<InputState>,
    library_search_text: String,
    plugins_scanning: bool,
    push2: crate::push2::Push2Display,
    /// The node the Push 2 display shows: the last one a MIDI control was turned for.
    push_focus: Option<NodeId>,

    export_dialog: Option<ExportDialog>,
    /// Set while the render thread is busy exporting.
    export_progress: Option<ExportProgress>,

    editor: Entity<EditorState>,
    focus: FocusHandle,

    // Layout feedback captured during paint: readback target sizes and control hit areas.
    graph_bounds: Rc<Cell<Bounds<Pixels>>>,
    pane_bounds: Rc<Cell<Bounds<Pixels>>>,
    control_bounds: Rc<RefCell<HashMap<ParamId, Bounds<Pixels>>>>,
    spectrum_bounds: Rc<Cell<Bounds<Pixels>>>,
    seek_bounds: Rc<Cell<Bounds<Pixels>>>,
    mod_plot_bounds: Rc<RefCell<HashMap<NodeId, Bounds<Pixels>>>>,
    window_width: Rc<Cell<f32>>,
    scale: Rc<Cell<f32>>,
}

impl FeedbackApp {
    pub fn new(project_dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let library_sections = library_ui::LibrarySections::load(&project_dir);
        let (graph, status) = match Graph::load(&project_dir) {
            Ok(g) => (g, None),
            Err(e) if project_dir.join(crate::graph::PROJECT_FILE).exists() => {
                (Graph::starter(), Some(format!("could not load project: {e:#}").into()))
            }
            Err(_) => (Graph::starter(), None),
        };

        // Replaced by `start_renderer` once the app exists.
        let renderer = renderer::spawn(Scene { resolution: graph.resolution, preview_width: NODE_W as u32, ..Default::default() });

        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("c")
                .line_number(true)
                .soft_wrap(false)
        });
        cx.subscribe(&editor, |this: &mut Self, editor, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let text = editor.read(cx).value().to_string();
                if this.editing_light_script() {
                    this.set_light_script(text);
                    cx.notify();
                } else if let Some(node) = this.selected.and_then(|id| this.graph.node_mut(id)) {
                    node.set_source(text);
                    this.push_scene();
                    cx.notify();
                } else if let Some(crate::modulation::ModKind::Script(s)) =
                    this.selected.and_then(|id| this.graph.modulator_mut(id)).map(|m| &mut m.kind)
                {
                    s.set_source(text);
                    this.push_scene();
                    cx.notify();
                }
            }
        })
        .detach();

        let focus = cx.focus_handle();
        window.focus(&focus, cx);

        let bpm_input = cx.new(|cx| {
            InputState::new(window, cx).default_value(transport_ui::fmt_bpm(graph.tempo.bpm))
        });
        cx.subscribe(&bpm_input, |this: &mut Self, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                let text = input.read(cx).value().to_string();
                this.set_bpm_text(&text, cx);
            }
        })
        .detach();

        let library_search = cx.new(|cx| InputState::new(window, cx).placeholder("Search the library…"));
        cx.subscribe_in(&library_search, window, |this: &mut Self, input, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => {
                this.library_search_text = input.read(cx).value().to_string();
                cx.notify();
            }
            // Enter adds the first result.
            InputEvent::PressEnter { .. } => {
                if let Some(hit) = this.library_hits().into_iter().next() {
                    this.activate_hit(hit.action, window, cx);
                }
            }
            _ => {}
        })
        .detach();
        let library = library::load(&project_dir);
        let settings = crate::settings::Settings::load();
        let audio = AudioEngine::new(settings.clone());
        let (midi, midi_rx) = midi_ui::MidiState::new(Some(audio.midi_queue.clone()));
        let mut app = Self {
            video: Default::default(),
            graph,
            project_dir,
            renderer,
            previews: HashMap::new(),
            views: HashMap::new(),
            errors: HashMap::new(),
            fps: 0.0,
            gpu_name: "starting GPU…".into(),
            status,
            playing: true,
            restart: 0,
            clock: Clock::default(),
            clock_at: Instant::now(),
            taps: Vec::new(),
            link_peers: None,
            bpm_input,
            bpm_stale: false,
            modulated: HashMap::new(),
            mod_outputs: HashMap::new(),
            mod_band_levels: HashMap::new(),
            script_snaps: HashMap::new(),
            scripts_run_at: None,
            tweak: None,
            tweak_hover: None,
            hover_mod: None,
            hover_group: None,
            hover_panel: None,
            hover_bar: false,
            group_rename: None,
            bridge: crate::live_bridge::LiveBridge::new(),
            live_rename: None,
            live_engine_key: None,
            saved_graph: String::new(),
            disk: Default::default(),
            window_title: String::new(),
            unsaved_seen: (Instant::now(), false),
            exiting: false,
            frames_task: None,
            world_ui: Default::default(),
            dmx_input: None,
            cc_sent: HashMap::new(),
            graph_view: GraphView::All,
            stats: std::env::var_os("FEEDBACK_STATS").map(|_| Stats::new()),
            selected: None,
            selection: BTreeSet::new(),
            background: None,
            pane: None,
            pan: point(px(0.), px(0.)),
            zoom: 1.0,
            drag: None,
            editor_width: EDITOR_W,
            pane_width: PANE_W,
            claude: None,
            claude_width: claude_ui::CLAUDE_W,
            hover_param: None,
            param_edit: None,
            text_inputs: HashMap::new(),
            audio,
            audio_texture: None,
            audio_loading: false,
            library,
            show_library: true,
            show_midi: false,
            show_perform: false,
            perform: Default::default(),
            timeline: None,
            outputs: Vec::new(),
            history: Default::default(),
            mouse: [0.0; 4],
            bar_expanded: true,
            layout: settings.layout,
            saved_layout: settings.layout,
            panes: Default::default(),
            bar_scroll: ScrollHandle::new(),
            push_page: 0,
            push_touch: None,
            bar_selection: Vec::new(),
            tracks_view: false,
            focus_track: None,
            track_mod_picker: None,
            library_delete: None,
            script_library: library::scripts(),
            device_library: library::devices(),
            rename: None,
            ndi: Vec::new(),
            timeline_bounds: Rc::default(),
            midi,
            audio_sync: Default::default(),
            audio_settings: None,
            plugin_catalog: Vec::new(),
            library_sections,
            library_search,
            library_search_text: String::new(),
            plugins_scanning: false,
            push2: crate::push2::Push2Display::spawn(),
            push_focus: None,
            export_dialog: None,
            export_progress: None,
            editor,
            focus,
            graph_bounds: Rc::default(),
            pane_bounds: Rc::default(),
            control_bounds: Rc::default(),
            spectrum_bounds: Rc::default(),
            seek_bounds: Rc::default(),
            mod_plot_bounds: Rc::default(),
            window_width: Rc::new(Cell::new(1600.0)),
            scale: Rc::new(Cell::new(1.0)),
        };
        // Keep the first renderer, and take in its frames.
        let frames = app.renderer.frames.clone();
        app.frames_task = Some(cx.spawn(async move |this, cx| {
            while let Ok(frame) = frames.recv_async().await {
                if this.update(cx, |this, cx| this.apply_frame(frame, cx)).is_err() {
                    break;
                }
            }
        }));
        app.mark_saved();
        // The close button asks about unsaved changes first.
        let me = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| me.update(cx, |this, cx| this.should_close(window, cx)).unwrap_or(true));
        // Start with the last node of the chain filling the background.
        app.background = app.graph.render_order().last().copied();
        let first = app.graph.nodes.first().map(|n| n.id);
        if let Some(id) = first {
            app.selection.insert(id);
            app.select(Some(id), window, cx);
        }
        app.push_scene();
        app.listen_for_export_events(cx);
        app.bridge.start_midi(app.audio.midi_queue.clone(), app.midi.hub.sender());
        app.start_midi(midi_rx, cx);
        app.midi.hub.forward_notes(app.audio.notes_queue.clone(), app.audio_sync.notes_ports.clone());
        app.rescan_plugins(cx);
        app.sync_engine_transport();
        app
    }

    fn apply_frame(&mut self, frame: renderer::Frame, cx: &mut Context<Self>) {
        for (id, rev, result) in frame.compiled {
            // Ignore results for sources (or param sets) that have changed again since.
            if self.graph.node(id).is_some() && self.compile_key(id).1 == rev {
                match result {
                    Ok(()) => self.errors.remove(&id),
                    Err(e) => self.errors.insert(id, e),
                };
            }
        }
        // Every frame brings fresh images; release the old ones from gpui's atlas.
        for (id, image) in frame.previews {
            if let Some(old) = self.previews.insert(id, image) {
                cx.drop_image(old, None);
            }
        }
        let live_views: Vec<ViewSlot> = frame.views.keys().copied().collect();
        for (slot, image) in frame.views {
            if let Some(old) = self.views.insert(slot, image) {
                cx.drop_image(old, None);
            }
        }
        let stale: Vec<ViewSlot> =
            self.views.keys().filter(|s| !live_views.contains(s)).copied().collect();
        for slot in stale {
            if let Some(old) = self.views.remove(&slot) {
                cx.drop_image(old, None);
            }
        }
        if let Some(stats) = &mut self.stats {
            if let Some(e) = &self.audio.engine {
                use std::sync::atomic::Ordering::Relaxed;
                stats.audio_load = stats.audio_load.max(e.stats.load_permille.swap(0, Relaxed));
                stats.overruns = e.stats.overruns.load(Relaxed);
            }
            stats.record(frame.work_ms, self.graph.nodes.len());
        }
        self.fps = frame.fps;
        self.gpu_name = frame.gpu_name;
        self.clock = frame.clock;
        self.clock_at = Instant::now();
        self.modulated = frame.param_values;
        self.mod_outputs = frame.mod_outputs;
        // Probe levels are measured by the renderer; they reach the audio thread (and the
        // node plots) the same way audio-band levels do.
        for (id, level) in frame.probe_levels {
            self.mod_band_levels.insert(id, level);
        }
        if frame.video_status != self.video.status {
            self.video.status = frame.video_status;
            cx.notify();
        }
        if frame.segment_status != self.video.segment_status {
            self.video.segment_status = frame.segment_status;
            cx.notify();
        }
        if let Some(engine) = &self.audio.engine {
            let peers = engine.stats.link_peers.load(std::sync::atomic::Ordering::Relaxed);
            self.link_peers = (peers != u64::MAX).then_some(peers);
            if self.link_peers.is_some() {
                // With Link on, the session's tempo and play state win; user edits were
                // already pushed into it by the audio thread.
                let c = engine.clock.read();
                if (c.bpm - self.graph.tempo.bpm).abs() > 0.005 {
                    self.graph.tempo.bpm = (c.bpm * 100.0).round() / 100.0;
                    self.bpm_stale = true;
                }
                self.playing = c.playing;
            }
        }
        self.live_frame(cx);
        self.feed_outputs(cx);
        for (i, (_, sender)) in self.ndi.iter().enumerate() {
            if let Some(image) = self.views.get(&ViewSlot::Ndi(i as u8)) {
                sender.send(image.clone());
            }
        }
        self.update_audio();
        // Tracks follow the devices (pictures added or removed, blends changed).
        self.graph.sync_mix();
        self.sync_audio();
        self.update_scripts();
        self.service_plugins();
        self.tick_learn(cx);
        self.perform_frame(cx);
        self.midi_frame();
        self.push2_frame();
        // View sizes follow the layout, so refresh them every frame.
        self.push_scene();
        cx.notify();
    }

    /// Shader nodes whose preview is at least partly inside the graph area. Off-screen nodes
    /// aren't rendered at all unless something visible depends on them.
    fn visible_previews(&self) -> HashSet<NodeId> {
        let audio_view = self.graph_view == GraphView::Audio;
        let size = self.graph_bounds.get().size;
        let (w, h) = (f32::from(size.width), f32::from(size.height));
        let z = self.zoom;
        let (px_, py_) = (f32::from(self.pan.x), f32::from(self.pan.y));
        let mut visible: HashSet<NodeId> = self
            .graph
            .nodes
            .iter()
            .filter(|n| {
                if audio_view {
                    return false;
                }
                let p = n.pos_in(self.graph_view);
                let (x, y) = (p[0] * z + px_, p[1] * z + py_);
                let node_h = (HEADER_H + self.node_body_h(n)) * z;
                // A node in control mode shows no preview (its picture can still be needed
                // downstream, which `upstream` takes care of).
                !n.controls && x < w && x + self.node_w(n) * z > 0.0 && y < h && y + node_h > 0.0
            })
            .map(|n| n.id)
            .collect();
        if self.tracks_view {
            visible = self.track_pictures().into_iter().collect();
        }
        // Another pane is maximized over the graph: none of its previews are on screen.
        if !self.pane_shown(layout::PaneKind::Graph) {
            visible.clear();
        }
        // The Push 2 display needs its node's preview even when it's scrolled away.
        if self.push2.connected() {
            visible.extend(self.display_node());
        }
        visible
    }

    /// Publish the current graph and view requests to the render thread.
    fn push_scene(&self) {
        let scale = self.scale.get();
        let device_size = |b: Bounds<Pixels>| {
            [
                (f32::from(b.size.width) * scale).max(1.0) as u32,
                (f32::from(b.size.height) * scale).max(1.0) as u32,
            ]
        };
        let mut views = HashMap::new();
        // A view hidden behind a maximized pane isn't rendered (it comes back on restore).
        if let Some(node) = self.background.filter(|_| self.pane_shown(layout::PaneKind::Graph)) {
            views.insert(
                ViewSlot::Background,
                ViewRequest { node, max_size: device_size(self.graph_bounds.get()), cover: false, eye: None },
            );
        }
        if let Some(node) = self.pane.filter(|_| self.pane_shown(layout::PaneKind::View)) {
            views.insert(
                ViewSlot::Pane,
                ViewRequest { node, max_size: device_size(self.pane_bounds.get()), cover: false, eye: self.world_pane_eye(node) },
            );
        }
        for (i, o) in self.outputs.iter().enumerate() {
            views.insert(ViewSlot::Output(i as u8), ViewRequest { node: o.node, max_size: o.size.get(), cover: false, eye: None });
        }
        for (i, (node, _)) in self.ndi.iter().enumerate() {
            // NDI goes out at the project resolution.
            views.insert(ViewSlot::Ndi(i as u8), ViewRequest { node: *node, max_size: self.graph.resolution, cover: false, eye: None });
        }
        let scene = Scene {
            nodes: self
                .graph
                .nodes
                .iter()
                .map(|n| {
                    let (mut params, mut rev) = self.compile_key(n.id);
                    let mut source = n.source.clone();
                    if let Some((live, key)) = self.live_tweak(n.id) {
                        source = live;
                        params.push(ParamDecl { name: crate::tweak::UNIFORM.into(), ty: crate::graph::ParamType::Float });
                        rev ^= key;
                    }
                    NodeDesc { id: n.id, source, rev, inputs: n.inputs, params: params.into(), world: self.world_desc(n) }
                })
                .collect(),
            order: self.graph.render_order(),
            resolution: self.graph.resolution,
            // As wide as the widest node, so a node made bigger stays sharp.
            preview_width: (self.graph.nodes.iter().map(|n| self.node_w(n)).fold(NODE_W, f32::max).min(MAX_NODE_W) * scale) as u32,
            preview_nodes: Some(self.visible_previews()),
            views,
            transport: TransportState {
                tempo: self.graph.tempo,
                playing: self.playing,
                restart: self.restart,
            },
            engine_clock: self.audio.engine.as_ref().map(|e| e.clock.clone()),
            live_clock: self.live_clock(),
            mouse: self.mouse,
            params: self.graph.params.clone().into(),
            modulators: self.graph.modulators.clone().into(),
            band_levels: self.mod_band_levels.clone(),
            script_outputs: self.script_snaps.iter().map(|(id, s)| (*id, s.outputs)).collect(),
            param_values: HashMap::new(),
            extra_values: self
                .tweak_value()
                .map(|v| (crate::tweak::UNIFORM.to_string(), [v, 0.0]))
                .into_iter()
                .collect(),
            mix_levels: self.graph.mix_levels(),
            audio: self.audio_texture.clone(),
            project_dir: Some(self.project_dir.as_path().into()),
            lights_blackout: self.world_ui.blackout,
        };
        *self.renderer.scene.lock().unwrap() = scene;
    }

    /// The params a node's shader is compiled with, and a key that changes whenever the
    /// node needs recompiling (source edit, or a param added/removed/renamed/rescoped).
    fn compile_key(&self, id: NodeId) -> (Vec<ParamDecl>, u64) {
        let decls: Vec<ParamDecl> = self
            .graph
            .params_for(id)
            .map(|p| ParamDecl { name: p.name.clone(), ty: p.kind.glsl_type() })
            // A mix node reads its tracks' opacities.
            .chain(self.graph.mix_uniforms(id).into_iter().map(|name| ParamDecl { name, ty: crate::graph::ParamType::Float }))
            .collect();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.graph.node(id).map(|n| n.rev).hash(&mut hasher);
        decls.hash(&mut hasher);
        (decls, hasher.finish())
    }

    fn select(&mut self, id: Option<NodeId>, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected == id {
            return;
        }
        self.selected = id;
        // The editor is about to show something else.
        self.world_ui.script_edit = None;
        if let Some(node) = id.and_then(|id| self.graph.node(id)) {
            let source = node.source.to_string();
            self.editor.update(cx, |e, cx| e.set_value(source, window, cx));
        } else if let Some(crate::modulation::ModKind::Script(s)) = id.and_then(|id| self.graph.modulator(id)).map(|m| &m.kind) {
            let source = s.source.to_string();
            self.editor.update(cx, |e, cx| e.set_value(source, window, cx));
        }
        cx.notify();
    }

    fn save(&mut self, _: &Save, _: &mut Window, cx: &mut Context<Self>) {
        self.save_project(cx);
    }

    fn add_node(&mut self, _: &AddNode, window: &mut Window, cx: &mut Context<Self>) {
        self.checkpoint();
        let center = point(
            self.graph_centre()[0] - NODE_W / 2.0,
            self.graph_centre()[1] - 80.0,
        );
        let id = self.graph.add_node("glsl", self.free_spot([center.x, center.y]), shaders::NEW_NODE);
        // Feed it from whatever is selected, the usual next step in a chain.
        if let Some(from) = self.selected {
            self.graph.connect(from, id, 0);
        }
        self.selection = BTreeSet::from([id]);
        self.select(Some(id), window, cx);
        self.push_scene();
    }

    /// A copy of a shader or World node beside it, selected (see `Graph::duplicate_node`).
    fn duplicate_node(&mut self, id: NodeId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(n) = self.graph.node(id) else { return };
        let at = n.pos_in(self.graph_view);
        let spot = self.free_spot([at[0] + 40.0, at[1] + 40.0]);
        self.checkpoint();
        let Some(new) = self.graph.duplicate_node(id, self.graph_view, spot) else { return };
        self.selection = BTreeSet::from([new]);
        self.select(Some(new), window, cx);
        self.push_scene();
    }

    fn delete_node(&mut self, _: &DeleteNode, window: &mut Window, cx: &mut Context<Self>) {
        self.checkpoint();
        let mods: Vec<NodeId> =
            self.selection.iter().copied().filter(|id| self.graph.modulator(*id).is_some()).collect();
        let audio: Vec<NodeId> =
            self.selection.iter().copied().filter(|id| self.graph.audio_node(*id).is_some()).collect();
        if !mods.is_empty() || !audio.is_empty() {
            for id in mods {
                self.delete_modulator(id, cx);
            }
            for id in audio {
                self.delete_audio_node(id, cx);
            }
            return;
        }
        let Some(id) = self.selected else { return };
        self.graph.remove_node(id);
        self.selection.remove(&id);
        for slot in [&mut self.background, &mut self.pane] {
            if *slot == Some(id) {
                *slot = None;
            }
        }
        self.errors.remove(&id);
        if let Some(img) = self.previews.remove(&id) {
            cx.drop_image(img, Some(window));
        }
        self.selected = None;
        self.push_scene();
        cx.notify();
    }

    /// A spot near `want` (graph coordinates, current view) that doesn't overlap another
    /// node, searching outward on a grid.
    pub(super) fn free_spot(&self, want: [f32; 2]) -> [f32; 2] {
        let view = self.graph_view;
        let taken: Vec<[f32; 2]> = self
            .graph
            .nodes
            .iter()
            .map(|n| n.pos_in(view))
            .chain(self.graph.modulators.iter().map(|m| m.pos_in(view)))
            .chain(self.graph.audio_nodes.iter().map(|n| n.pos_in(view)))
            .collect();
        let (dx, dy) = (NODE_W + 32.0, 150.0);
        let clear = |p: [f32; 2]| taken.iter().all(|t| (t[0] - p[0]).abs() >= NODE_W + 16.0 || (t[1] - p[1]).abs() >= 130.0);
        for ring in 0..8i32 {
            for gy in -ring..=ring {
                for gx in -ring..=ring {
                    if gx.abs() != ring && gy.abs() != ring {
                        continue;
                    }
                    let p = [want[0] + gx as f32 * dx, want[1] + gy as f32 * dy];
                    if clear(p) {
                        return p;
                    }
                }
            }
        }
        want
    }

    /// Starts or stops an NDI source for a node.
    fn toggle_ndi(&mut self, id: NodeId, cx: &mut Context<Self>) {
        if let Some(i) = self.ndi.iter().position(|(n, _)| *n == id) {
            let (_, s) = self.ndi.remove(i);
            self.status = Some(format!("stopped NDI source '{}'", s.name).into());
        } else {
            let name = format!("feedback · {}", self.graph.node(id).map_or("node", |n| n.name.as_str()));
            self.status = Some(match crate::ndi::NdiSender::start(&name) {
                Ok(s) => {
                    self.ndi.push((id, s));
                    format!("NDI source '{name}' is live").into()
                }
                Err(e) => e.into(),
            });
        }
        self.push_scene();
        cx.notify();
    }

    /// Maps a window position over the pane or background (both contain-fit) to node
    /// pixels (origin bottom left) and updates iMouse; `click` also sets the click position.
    fn set_mouse(&mut self, view: ViewSlot, pos: Point<Pixels>, click: bool) {
        let bounds = match view {
            ViewSlot::Pane => self.pane_bounds.get(),
            _ => self.graph_bounds.get(),
        };
        let [w, h] = self.graph.resolution.map(|v| v as f32);
        let (bw, bh) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
        let scale = (bw / w).min(bh / h).max(1e-6);
        let (ox, oy) = ((bw - w * scale) / 2.0, (bh - h * scale) / 2.0);
        let x = ((f32::from(pos.x - bounds.origin.x) - ox) / scale).clamp(0.0, w);
        let y = (h - (f32::from(pos.y - bounds.origin.y) - oy) / scale).clamp(0.0, h);
        self.mouse[0] = x;
        self.mouse[1] = y;
        if click {
            self.mouse[2] = x;
            self.mouse[3] = y;
        }
    }

    /// Shader nodes in the multi-selection (which can also hold modulators).
    fn selected_shader_nodes(&self) -> Vec<NodeId> {
        self.selection.iter().copied().filter(|id| self.graph.node(*id).is_some()).collect()
    }

    fn close_editor(&mut self, _: &CloseEditor, window: &mut Window, cx: &mut Context<Self>) {
        self.selection.clear();
        self.select(None, window, cx);
    }

    fn cycle_resolution(&mut self, cx: &mut Context<Self>) {
        let i = RESOLUTIONS.iter().position(|r| *r == self.graph.resolution);
        self.graph.resolution = RESOLUTIONS[i.map_or(0, |i| (i + 1) % RESOLUTIONS.len())];
        self.push_scene();
        cx.notify();
    }

    /// A shader node's width in graph units.
    fn node_w(&self, node: &crate::graph::Node) -> f32 {
        node.width.unwrap_or(NODE_W)
    }

    /// The height of a shader node's body (below its header) in graph units: its preview at
    /// the project's aspect ratio, or in control mode its panel of controls (laid out in
    /// screen pixels, so it's divided by the zoom).
    fn node_body_h(&self, node: &crate::graph::Node) -> f32 {
        let w = self.node_w(node);
        if node.controls {
            return self.panel_height(node.id, w * self.zoom) / self.zoom;
        }
        let [rw, rh] = self.graph.resolution;
        w * rh as f32 / rw as f32
    }

    /// Port centre in graph-local coordinates.
    fn port_pos(&self, id: NodeId, port: Option<usize>) -> Option<Point<Pixels>> {
        let node = self.graph.node(id)?;
        let ph = self.node_body_h(node);
        let (x, y) = match port {
            None => (self.node_w(node), HEADER_H + ph / 2.0),
            Some(i) => (0.0, HEADER_H + ph * (i + 1) as f32 / (node.port_count() + 1) as f32),
        };
        let p = node.pos_in(self.graph_view);
        Some(self.screen([p[0] + x, p[1] + y]))
    }

    fn local(&self, window_pos: Point<Pixels>) -> Point<Pixels> {
        window_pos - self.graph_bounds.get().origin
    }

    fn on_drag_move(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let local = self.local(position);
        let (zoom, pan) = (self.zoom, self.pan);
        let unscreen = move |p: Point<Pixels>| {
            let q = p - pan;
            [f32::from(q.x) / zoom, f32::from(q.y) / zoom]
        };
        match &mut self.drag {
            None | Some(Drag::Tweak) => return,
            Some(Drag::Pan { last }) => {
                let delta = position - *last;
                *last = position;
                self.pan = self.pan + delta;
            }
            Some(Drag::Node { id, grab }) => {
                let pos = unscreen(local - *grab);
                let id = *id;
                if let Some(node) = self.graph.node_mut(id) {
                    node.set_pos_in(self.graph_view, pos);
                }
            }
            Some(Drag::NodeSize { id, start_x, start_w }) => {
                let w = (*start_w + f32::from(position.x - *start_x) / zoom).clamp(MIN_NODE_W, MAX_NODE_W);
                let id = *id;
                if let Some(node) = self.graph.node_mut(id) {
                    node.width = (w != NODE_W).then_some(w);
                }
                self.push_scene();
            }
            Some(Drag::Card { mouse, .. }) => *mouse = position,
            Some(Drag::Wire { mouse, .. }) => *mouse = local,
            Some(Drag::Resize { panel, start_x, start_w }) => {
                let widths = [
                    (Panel::Editor, self.selected.map_or(0.0, |_| self.editor_width)),
                    (Panel::Pane, self.pane.map_or(0.0, |_| self.pane_width)),
                    (Panel::Claude, self.claude.as_ref().map_or(0.0, |_| self.claude_width)),
                ];
                let other: f32 = widths.iter().filter(|(p, _)| p != panel).map(|(_, w)| w).sum();
                let max = (self.window_width.get() - other - MIN_GRAPH_W).max(MIN_PANEL_W);
                // Handles sit on the panel's left edge, so dragging left widens it.
                let width = (*start_w + f32::from(*start_x - position.x)).clamp(MIN_PANEL_W, max);
                match panel {
                    Panel::Editor => self.editor_width = width,
                    Panel::Pane => self.pane_width = width,
                    Panel::Claude => self.claude_width = width,
                }
            }
            Some(Drag::Control { param, mode }) => {
                let (param, mode) = (*param, *mode);
                self.drag_control(param, mode, position);
                self.push_scene();
            }
            Some(Drag::ModNode { id, grab }) => {
                let pos = unscreen(local - *grab);
                let id = *id;
                if let Some(m) = self.graph.modulator_mut(id) {
                    m.set_pos_in(self.graph_view, pos);
                }
            }
            Some(Drag::ModWire { mouse, .. }) => *mouse = position,
            Some(Drag::ModField { id, field, start_x, start }) => {
                let (id, field, dx, start) = (*id, *field, f32::from(position.x - *start_x), *start);
                self.drag_mod_field(id, field, start, dx);
                self.push_scene();
            }
            Some(Drag::Depth { owner, index, start_x, start }) => {
                let (owner, index) = (*owner, *index);
                let depth = (*start + f32::from(position.x - *start_x) / 100.0).clamp(-1.0, 1.0);
                if let Some(route) = self.routes_mut(owner).and_then(|r| r.get_mut(index)) {
                    route.depth = depth;
                }
                self.push_scene();
            }
            Some(Drag::Track { id, field, start_x, start }) => {
                let (id, field, dx, start) = (*id, *field, f32::from(position.x - *start_x), *start);
                self.drag_track(id, field, start, dx);
                self.push_scene();
            }
            // The tracks themselves follow the pointer (see the TRACKS view).
            Some(Drag::TrackMove { .. }) => {}
            Some(Drag::Steps { id }) => {
                let id = *id;
                self.edit_steps(id, position);
                self.push_scene();
            }
            Some(Drag::AudioNode { id, grab }) => {
                let pos = unscreen(local - *grab);
                let id = *id;
                let view = self.graph_view;
                if let Some(n) = self.graph.audio_node_mut(id) {
                    n.set_pos_in(view, pos);
                }
            }
            Some(Drag::AudioWire { mouse, .. }) => *mouse = local,
            Some(Drag::AudioParam { id, index, start_x, start }) => {
                let (id, index, dx, start) = (*id, *index, f32::from(position.x - *start_x), *start);
                self.drag_audio_param(id, index, start, dx);
            }
            Some(Drag::Mouse { view }) => {
                let view = *view;
                self.set_mouse(view, position, false);
                self.push_scene();
            }
            Some(Drag::Keyframe { take, param, index }) => {
                let (take, param, index) = (*take, *param, *index);
                let index = self.drag_keyframe(take, param, index, position);
                self.drag = Some(Drag::Keyframe { take, param, index });
            }
            Some(Drag::Band { id, start_hz }) => {
                let (id, start_hz) = (*id, *start_hz);
                self.drag_band(id, start_hz, position);
                self.push_scene();
            }
            Some(Drag::WorldOrbit { .. } | Drag::WorldMove { .. } | Drag::WorldKey { .. } | Drag::WorldField { .. }) => self.world_drag(position),
        }
        cx.notify();
    }

    fn end_drag(&mut self, cx: &mut Context<Self>) {
        match self.drag.take() {
            Some(Drag::Control { param, mode: ControlDrag::Momentary }) => {
                if let Some(p) = self.graph.param_mut(param) {
                    p.value = [0.0, 0.0];
                }
                self.push_scene();
                cx.notify();
            }
            Some(Drag::Card { param, start, mouse }) => {
                let moved = f32::from((mouse.x - start.x).abs() + (mouse.y - start.y).abs()) > 6.0;
                if moved {
                    self.drop_card(param, cx);
                }
                cx.notify();
            }
            Some(Drag::Mouse { .. }) => {
                // Released: Shadertoy keeps the click position, negated.
                self.mouse[2] = -self.mouse[2].abs();
                self.mouse[3] = -self.mouse[3].abs();
                self.push_scene();
                cx.notify();
            }
            // The window-level mouse-up runs before the control bar's own handlers, so a
            // modulation wire is dropped on whatever card or modulator is hovered here.
            Some(Drag::ModWire { from, output, mouse }) => {
                let target = (self.hover_param, self.hover_mod.filter(|m| *m != from));
                self.drag = Some(Drag::ModWire { from, output, mouse });
                match target {
                    (Some(param), _) => self.drop_mod_wire(param, cx),
                    (None, Some(m)) => self.drop_mod_wire_on_mod(m, cx),
                    (None, None) => self.drag = None,
                }
                cx.notify();
            }
            Some(_) => cx.notify(),
            None => {}
        }
    }

    fn resize_handle(&self, panel: Panel, cx: &mut Context<Self>) -> impl IntoElement {
        let resizing = matches!(self.drag, Some(Drag::Resize { panel: p, .. }) if p == panel);
        div()
            .w(px(5.))
            .h_full()
            .flex_shrink_0()
            .cursor_col_resize()
            .bg(rgb(if resizing { colors::ACCENT } else { colors::BORDER }))
            .hover(|s| s.bg(rgb(colors::ACCENT)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    let start_w = match panel {
                        Panel::Editor => this.editor_width,
                        Panel::Pane => this.pane_width,
                        Panel::Claude => this.claude_width,
                    };
                    this.drag = Some(Drag::Resize { panel, start_x: ev.position.x, start_w });
                    cx.notify();
                }),
            )
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let [w, h] = self.graph.resolution;
        // Wraps onto a second row in narrow windows rather than pushing buttons off the edge
        // (the status line has its own bar at the bottom, ADR-66).
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_2()
            .gap_y_1()
            .px_3()
            .py(px(6.))
            .min_h(px(40.))
            .bg(rgb(colors::PANEL))
            .border_b_1()
            .border_color(rgb(colors::BORDER))
            .child(
                Button::new("add")
                    .small()
                    .primary()
                    .label("+ GLSL node")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.add_node(&AddNode, window, cx)
                    })),
            )
            .child(
                Button::new("library")
                    .small()
                    .when(self.show_library, |b| b.primary())
                    .label("Library")
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_left_panel(layout::LeftPanel::Library, cx))),
            )
            .child(
                Button::new("midi")
                    .small()
                    .when(self.show_midi, |b| b.primary())
                    .label(if self.midi.learn.is_some() { "MIDI ●" } else { "MIDI" })
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_left_panel(layout::LeftPanel::Midi, cx))),
            )
            .child(
                Button::new("perform")
                    .small()
                    .when(self.show_perform, |b| b.primary())
                    .label(if self.perform.recording.is_some() { "PERFORM ●" } else { "PERFORM" })
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_left_panel(layout::LeftPanel::Perform, cx))),
            )
            .child(
                Button::new("claude")
                    .small()
                    .when(self.claude.is_some(), |b| b.primary())
                    .label("Claude")
                    .tooltip("Open Claude Code in a pane, working in the project folder (closing the pane ends it)")
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_claude(window, cx))),
            )
            .child(
                Button::new("save")
                    .small()
                    .label("Save")
                    .on_click(cx.listener(|this, _, window, cx| this.save(&Save, window, cx))),
            )
            .child(
                Button::new("export-open")
                    .small()
                    .label("Export…")
                    .on_click(cx.listener(|this, _, window, cx| this.open_export(window, cx))),
            )
            .child(
                Button::new("res")
                    .small()
                    .ghost()
                    .label(format!("{w}×{h}"))
                    .on_click(cx.listener(|this, _, _, cx| this.cycle_resolution(cx))),
            )
            .child(div().w(px(1.)).h(px(20.)).mx_1().bg(rgb(colors::BORDER)))
            .child(self.render_transport(cx))
            .child(div().w(px(1.)).h(px(20.)).mx_1().bg(rgb(colors::BORDER)))
            .child(div().text_xs().text_color(rgb(colors::MUTED)).child("Add control:"))
            .children(ControlKind::ALL.map(|kind| {
                Button::new(SharedString::from(format!("add-{}", kind.label())))
                    .small()
                    .ghost()
                    .label(kind.label())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.add_control(kind, window, cx)
                    }))
            }))
            .when(!self.bar_selection.is_empty(), |d| {
                d.child(
                    Button::new("make-group")
                        .small()
                        .label(format!("group ({})", self.bar_selection.len()))
                        .tooltip("Keep the shift-clicked controls together in a coloured, labelled box in the bar")
                        .on_click(cx.listener(|this, _, _, cx| this.group_picked(cx))),
                )
            })
            .when(self.bar_selection.len() == 2, |d| {
                d.child(
                    Button::new("make-xy")
                        .small()
                        .label("make XY pad")
                        .tooltip("Combine the two shift-clicked controls into one XY pad (first is x)")
                        .on_click(cx.listener(|this, _, window, cx| this.combine_picked(window, cx))),
                )
            })
            .child(
                Button::new("bar-rows")
                    .small()
                    .ghost()
                    .label({
                        let (needed, shown) = self.bar_rows();
                        match (self.bar_expanded, needed > shown) {
                            (true, false) => "controls: 2 rows".to_string(),
                            (false, false) => "controls: 1 row".to_string(),
                            (_, true) => format!("controls: {shown} of {needed} rows ↕"),
                        }
                    })
                    .tooltip("Let the control bar grow to two rows, or keep it to one. Scroll over it for the rest")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.bar_expanded = !this.bar_expanded;
                        cx.notify();
                    })),
            )
    }

    /// The status line, along the bottom of the window so messages are always visible.
    fn render_status_bar(&self) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .h(px(22.))
            .flex_shrink_0()
            .bg(rgb(colors::PANEL))
            .border_t_1()
            .border_color(rgb(colors::BORDER))
            .text_xs()
            .text_color(rgb(colors::MUTED))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .children(self.status.clone()),
            )
            .child(div().flex_shrink_0().child(format!("{:.0} fps", self.fps)))
    }

    fn render_node(&self, id: NodeId, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let node = self.graph.node(id).unwrap();
        let ph = self.node_body_h(node);
        let nw = self.node_w(node);
        let control_mode = node.controls;
        let card_over = matches!(self.drag, Some(Drag::Card { .. })) && self.hover_panel == Some(id);
        let selected = self.selection.contains(&id) || self.selected == Some(id);
        let error = self.errors.contains_key(&id);
        let in_hovered_scope = self
            .hover_param
            .and_then(|p| self.graph.param(p))
            .is_some_and(|p| p.applies_to(id));
        let border = if card_over {
            colors::ACCENT
        } else if error {
            colors::ERROR
        } else if in_hovered_scope {
            colors::SCOPE
        } else if selected {
            colors::ACCENT
        } else {
            colors::BORDER
        };
        let p = node.pos_in(self.graph_view);
        let pos = self.screen(p);
        let z = self.zoom;
        let zp = move |v: f32| px(v * z);
        let ports = node.port_count();
        let inputs = node.inputs;

        let preview = if control_mode {
            self.render_node_panel(id, nw * z, ph * z, cx)
        } else {
            match self.previews.get(&id) {
                Some(image) => img(image.clone()).w(zp(nw)).h(zp(ph)).into_any_element(),
                None => div().w(zp(nw)).h(zp(ph)).bg(rgb(0x000000)).into_any_element(),
            }
        };
        let hosted = self.graph.params.iter().filter(|p| p.home == Some(id)).count();

        let toggle = |label: &'static str, on: bool, tooltip_slot: ViewSlot| {
            div()
                .id(SharedString::from(format!("{label}-{id}")))
                .px_1()
                .rounded_sm()
                .text_xs()
                .cursor_pointer()
                .text_color(rgb(if on { colors::ACCENT } else { colors::MUTED }))
                .bg(rgb(if on { 0x22344d } else { colors::NODE }))
                .hover(|s| s.text_color(rgb(colors::TEXT)))
                .child(label)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        let slot = match tooltip_slot {
                            ViewSlot::Background => &mut this.background,
                            ViewSlot::Pane => &mut this.pane,
                            ViewSlot::Output(_) => {
                                this.open_output(id, window, cx);
                                return;
                            }
                            ViewSlot::Ndi(_) => {
                                this.toggle_ndi(id, cx);
                                return;
                            }
                        };
                        *slot = if *slot == Some(id) { None } else { Some(id) };
                        this.push_scene();
                        cx.notify();
                    }),
                )
                .when(matches!(tooltip_slot, ViewSlot::Output(_)), |d| {
                    d.on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.close_outputs(id, cx);
                        }),
                    )
                })
        };


        div()
            .id(SharedString::from(format!("node-{id}")))
            .absolute()
            .left(pos.x)
            .top(pos.y)
            .w(zp(nw))
            .child(
                div()
                    .rounded_md()
                    .overflow_hidden()
                    .border_1()
                    .border_color(rgb(border))
                    .bg(rgb(colors::NODE))
                    .shadow_md()
                    .child(
                        div()
                            .h(zp(HEADER_H))
                            .px_2()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_sm()
                            .text_color(rgb(colors::TEXT))
                            .child(
                                div()
                                    .id(SharedString::from(format!("name-{id}")))
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .child(format!("{}{}", node.name, if node.dirty { " •" } else { "" }))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                            if ev.click_count >= 2 {
                                                cx.stop_propagation();
                                                this.drag = None;
                                                this.begin_rename(id, window, cx);
                                            }
                                        }),
                                    ),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("dup-{id}")))
                                    .px_1()
                                    .rounded_sm()
                                    .text_xs()
                                    .cursor_pointer()
                                    .text_color(rgb(colors::MUTED))
                                    .bg(rgb(colors::NODE))
                                    .hover(|s| s.text_color(rgb(colors::TEXT)))
                                    .child("⧉")
                                    .tooltip(|window, cx| {
                                        gpui_kit::component::tooltip::Tooltip::new(
                                            "Duplicate (Ctrl+D): a copy beside it with the same code, inputs and controls",
                                        )
                                        .build(window, cx)
                                    })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.duplicate_node(id, window, cx);
                                        }),
                                    ),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("ctrl-{id}")))
                                    .px_1()
                                    .rounded_sm()
                                    .text_xs()
                                    .cursor_pointer()
                                    .text_color(rgb(if control_mode { colors::ACCENT } else { colors::MUTED }))
                                    .bg(rgb(if control_mode { 0x22344d } else { colors::NODE }))
                                    .hover(|s| s.text_color(rgb(colors::TEXT)))
                                    .child(if hosted > 0 && !control_mode { format!("⊞{hosted}") } else { "⊞".to_string() })
                                    .tooltip(|window, cx| {
                                        gpui_kit::component::tooltip::Tooltip::new(
                                            "Control mode: show this node's controls instead of its picture. Drag cards from the control bar onto it to move them here",
                                        )
                                        .build(window, cx)
                                    })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.checkpoint();
                                            if let Some(n) = this.graph.node_mut(id) {
                                                n.controls = !n.controls;
                                            }
                                            this.push_scene();
                                            cx.notify();
                                        }),
                                    ),
                            )
                            .child(toggle("BG", self.background == Some(id), ViewSlot::Background))
                            .child(toggle("PANE", self.pane == Some(id), ViewSlot::Pane))
                            .child(toggle("OUT", self.outputs.iter().any(|o| o.node == id), ViewSlot::Output(0)))
                            .child(toggle("NDI", self.ndi.iter().any(|(n, _)| *n == id), ViewSlot::Ndi(0))),
                    )
                    .child(preview),
            )
            // Inputs on the left edge.
            .children((0..ports).map(|i| {
                let y = HEADER_H + ph * (i + 1) as f32 / (ports + 1) as f32 - PORT / 2.0;
                let connected = inputs[i];
                port_dot(colors::PORT_IN, connected.is_some())
                    .left(px(-PORT / 2.0))
                    .top(zp(y + PORT / 2.0) - px(PORT / 2.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            // Grabbing a connected input picks the wire back up.
                            this.checkpoint();
                            if let Some(from) = this.graph.disconnect(id, i) {
                                this.drag = Some(Drag::Wire { from, mouse: this.local(ev.position) });
                                this.push_scene();
                                cx.notify();
                            }
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            if let Some(Drag::Wire { from, .. }) = this.drag {
                                this.checkpoint();
                                this.graph.connect(from, id, i);
                                this.drag = None;
                                this.push_scene();
                                cx.notify();
                            }
                        }),
                    )
            }))
            // Output on the right edge.
            .child(
                port_dot(colors::PORT_OUT, true)
                    .left(zp(nw) - px(PORT / 2.0))
                    .top(zp(HEADER_H + ph / 2.0) - px(PORT / 2.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.drag = Some(Drag::Wire { from: id, mouse: this.local(ev.position) });
                            cx.notify();
                        }),
                    ),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if ev.modifiers.control || ev.modifiers.shift {
                        // Toggle membership; don't start a drag so a stray move can't shove it.
                        if !this.selection.remove(&id) {
                            this.selection.insert(id);
                            this.select(Some(id), window, cx);
                        }
                        cx.notify();
                        return;
                    }
                    if !this.selection.contains(&id) {
                        this.selection = BTreeSet::from([id]);
                    }
                    this.select(Some(id), window, cx);
                    cx.notify();
                    let local = this.local(ev.position);
                    let node_pos = this
                        .graph
                        .node(id)
                        .map(|n| this.screen(n.pos_in(this.graph_view)))
                        .unwrap_or_default();
                    this.checkpoint();
                    this.drag = Some(Drag::Node { id, grab: local - node_pos });
                }),
            )
            // The resize corner: drag to make the node wider or narrower (double-click: back to
            // the usual size).
            .child(
                div()
                    .id(SharedString::from(format!("size-{id}")))
                    .absolute()
                    .left(zp(nw) - px(12.))
                    .top(zp(HEADER_H + ph) - px(12.))
                    .size(px(12.))
                    .cursor(CursorStyle::ResizeUpLeftDownRight)
                    .child(
                        canvas(
                            |_, _, _| {},
                            |b, (), window, _| {
                                // Two short diagonal strokes, like a window's grip.
                                for k in [4.0f32, 8.0] {
                                    let mut path = PathBuilder::stroke(px(1.5));
                                    path.move_to(point(b.origin.x + px(11.0 - k), b.origin.y + px(11.0)));
                                    path.line_to(point(b.origin.x + px(11.0), b.origin.y + px(11.0 - k)));
                                    if let Ok(path) = path.build() {
                                        window.paint_path(path, rgb(colors::MUTED));
                                    }
                                }
                            },
                        )
                        .size_full(),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.checkpoint();
                            if ev.click_count >= 2 {
                                if let Some(n) = this.graph.node_mut(id) {
                                    n.width = None;
                                }
                                this.push_scene();
                            } else {
                                let start_w = this.graph.node(id).map_or(NODE_W, |n| this.node_w(n));
                                this.drag = Some(Drag::NodeSize { id, start_x: ev.position.x, start_w });
                            }
                            cx.notify();
                        }),
                    ),
            )
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                let next = if *hovered && this.graph.node(id).is_some_and(|n| n.controls) { Some(id) } else { None };
                if (*hovered || this.hover_panel == Some(id)) && this.hover_panel != next {
                    this.hover_panel = next;
                    cx.notify();
                }
            }))
    }

    fn render_graph(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let graph_bounds = self.graph_bounds.clone();
        let scale = self.scale.clone();

        // Wires as (from, to) in graph-local coordinates.
        let mut wires: Vec<(Point<Pixels>, Point<Pixels>)> = Vec::new();
        let show_visual = self.graph_view != GraphView::Audio && !self.tracks_view;
        for node in self.graph.nodes.iter().filter(|_| show_visual) {
            for (i, input) in node.inputs.iter().enumerate() {
                if let Some(from) = input {
                    if let (Some(a), Some(b)) = (self.port_pos(*from, None), self.port_pos(node.id, Some(i))) {
                        wires.push((a, b));
                    }
                }
            }
        }
        let pending = match &self.drag {
            Some(Drag::Wire { from, mouse }) => self.port_pos(*from, None).map(|a| (a, *mouse)),
            _ => None,
        };
        let show_audio = self.graph_view != GraphView::Visual && !self.tracks_view;
        let mut audio_wires: Vec<(Point<Pixels>, Point<Pixels>)> = Vec::new();
        for n in self.graph.audio_nodes.iter().filter(|_| show_audio) {
            for i in &n.inputs {
                if let (Some(a), Some(b)) = (self.audio_port_pos(*i, true), self.audio_port_pos(n.id, false)) {
                    audio_wires.push((a, b));
                }
            }
        }
        // Audio nodes feeding audio-band modulators (cross-domain wires).
        for m in self.graph.modulators.iter().filter(|_| show_audio) {
            if let Some(a) = m.source.and_then(|s| self.audio_port_pos(s, true)) {
                let p = m.pos_in(self.graph_view);
                audio_wires.push((a, self.screen([p[0], p[1] + HEADER_H / 2.0])));
            }
        }
        if let Some(Drag::AudioWire { from, mouse }) = &self.drag {
            if let Some(a) = self.audio_port_pos(*from, true) {
                audio_wires.push((a, *mouse));
            }
        }
        let audio_ids: Vec<NodeId> =
            self.graph.audio_nodes.iter().filter(|_| show_audio).map(|n| n.id).collect();

        let background = self.views.get(&ViewSlot::Background).cloned();
        let node_ids: Vec<NodeId> =
            self.graph.nodes.iter().filter(|_| show_visual).map(|n| n.id).collect();
        let mod_ids: Vec<NodeId> = self.graph.modulators.iter().map(|m| m.id).collect();

        div()
            .id("graph")
            .relative()
            .flex_1()
            .h_full()
            .overflow_hidden()
            .bg(rgb(colors::BG))
            .drag_over::<ExternalPaths>(|s, _, _, _| s.border_2().border_color(rgb(colors::ACCENT)))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| this.drop_files(paths.paths(), window, cx)))
            .children(background.map(|image| {
                img(image)
                    .absolute()
                    .size_full()
                    .object_fit(ObjectFit::Contain)
            }))
            .child(
                canvas(
                    move |bounds, window, _| {
                        graph_bounds.set(bounds);
                        scale.set(window.scale_factor());
                    },
                    move |bounds, (), window, _| {
                        let origin = bounds.origin;
                        for (a, b) in wires.iter().copied().chain(pending) {
                            paint_wire(window, origin + a, origin + b, rgb(colors::WIRE).into());
                        }
                        for (a, b) in &audio_wires {
                            paint_wire(window, origin + *a, origin + *b, rgb(audio_nodes_ui::AUDIO_COLOR).into());
                        }
                        // Drags are tracked window-wide so they survive leaving the graph.
                        let this = entity.clone();
                        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                            if phase == DispatchPhase::Bubble {
                                this.update(cx, |this, cx| {
                                    if matches!(this.drag, Some(Drag::Tweak)) {
                                        this.move_tweak(ev.position, ev.modifiers.shift);
                                        cx.notify();
                                    } else {
                                        this.on_drag_move(ev.position, cx);
                                    }
                                });
                            }
                        });
                        let this = entity.clone();
                        window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
                            if phase == DispatchPhase::Bubble {
                                this.update(cx, |this, cx| {
                                    // The right button only drags the 3D editor's view.
                                    if ev.button != MouseButton::Left && !matches!(this.drag, Some(Drag::WorldOrbit { .. })) {
                                        return;
                                    }
                                    if matches!(this.drag, Some(Drag::Tweak)) {
                                        this.end_tweak(window, cx);
                                    } else {
                                        this.end_drag(cx);
                                    }
                                });
                            }
                        });
                    },
                )
                .absolute()
                .size_full(),
            )
            .when(!self.tracks_view, |d| {
                d.children(node_ids.into_iter().map(|id| zoom::zoomed(self.render_node(id, cx), self.zoom)))
                    .children(audio_ids.into_iter().map(|id| zoom::zoomed(self.render_audio_node(id, cx), self.zoom)))
                    .children(mod_ids.into_iter().map(|id| zoom::zoomed(self.render_modulator(id, cx), self.zoom)))
                    .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| this.wheel_zoom(ev, cx)))
            })
            .when(self.tracks_view, |d| d.child(self.render_tracks(cx)))
            .child(self.render_view_chips(cx))
            .child(
                div()
                    .absolute()
                    .top_1()
                    .right_2()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(self.maximize_button(PaneKind::Graph, cx)),
            )
            .capture_any_mouse_down(cx.listener(|this, _, _, _| this.activate_pane(PaneKind::Graph)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    if ev.modifiers.alt && this.background.is_some() {
                        // Alt-drag on the background drives its node's iMouse.
                        this.drag = Some(Drag::Mouse { view: ViewSlot::Background });
                        this.set_mouse(ViewSlot::Background, ev.position, true);
                        this.push_scene();
                        cx.notify();
                        return;
                    }
                    if ev.click_count >= 2 && this.zoom != 1.0 {
                        this.reset_zoom(cx);
                        return;
                    }
                    if !(ev.modifiers.control || ev.modifiers.shift) {
                        this.selection.clear();
                    }
                    this.drag = Some(Drag::Pan { last: ev.position });
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .bottom_2()
                    .left_3()
                    .right_3()
                    .text_xs()
                    .text_color(rgb(colors::MUTED))
                    .child(if self.graph_view == GraphView::Audio {
                        "AUDIO view: instruments and effects (add them from the library); modulators show in every view"
                    } else {
                        "drag empty space to pan · wheel zooms · alt-drag: iMouse on the background · ctrl-click to multi-select · drag ● output → ● input to wire · wiring a node into itself reads its last frame · drag a modulator's output onto a control · ctrl+Z undo"
                    }),
            )
    }

    /// The outer box of the viewer pane or the editor: its own width with a resize handle on
    /// its left edge, or the whole pane area when maximized. Clicks in it make it the pane
    /// Ctrl+K Ctrl+M maximizes.
    fn panel_frame(&self, panel: Panel, cx: &mut Context<Self>) -> Div {
        let (kind, width) = match panel {
            Panel::Pane => (PaneKind::View, self.pane_width),
            Panel::Editor => (PaneKind::Editor, self.editor_width),
            // The Claude pane draws its own frame (claude_ui.rs) and can't be maximized yet.
            Panel::Claude => unreachable!("the Claude pane has its own frame"),
        };
        let frame = div()
            .h_full()
            .flex()
            .capture_any_mouse_down(cx.listener(move |this, _, _, _| this.activate_pane(kind)));
        if self.maximized_pane() == Some(kind) {
            frame.flex_1().min_w_0()
        } else {
            frame.w(px(width)).flex_shrink_0().child(self.resize_handle(panel, cx))
        }
    }

    fn render_pane(&self, id: NodeId, cx: &mut Context<Self>) -> impl IntoElement {
        let name = self.graph.node(id).map(|n| n.name.clone()).unwrap_or_default();
        let pane_bounds = self.pane_bounds.clone();
        self.panel_frame(Panel::Pane, cx)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .bg(rgb(0x000000))
            .child(
                div()
                    .h(px(28.))
                    .px_2()
                    .flex()
                    .items_center()
                    .bg(rgb(colors::PANEL))
                    .text_sm()
                    .text_color(rgb(colors::TEXT))
                    .child(div().flex_1().child(name))
                    .children(self.is_world(id).then(|| {
                        let camera = self.world_ui.camera_view.contains(&id);
                        modulators_ui::chip(format!("pane-world-{id}"), if camera { "camera ▸ editor".into() } else { "editor ▸ camera".into() }, camera)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if !this.world_ui.camera_view.remove(&id) {
                                        this.world_ui.camera_view.insert(id);
                                    }
                                    this.push_scene();
                                    cx.notify();
                                }),
                            )
                    }))
                    .child(self.maximize_button(PaneKind::View, cx))
                    .child(
                        Button::new("close-pane")
                            .xsmall()
                            .ghost()
                            .label("×")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pane = None;
                                this.push_scene();
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .child(
                        canvas(move |bounds, _, _| pane_bounds.set(bounds), |_, _, _, _| {})
                            .absolute()
                            .size_full(),
                    )
                    .children(self.views.get(&ViewSlot::Pane).cloned().map(|image| {
                        img(image).absolute().size_full().object_fit(ObjectFit::Contain)
                    }))
                    .children(self.world_pane_eye(id).map(|_| self.world_overlay(id)))
                    .when(self.world_pane_eye(id).is_some(), |d| {
                        d.on_mouse_down(MouseButton::Left, cx.listener(move |this, ev: &MouseDownEvent, _, cx| this.world_pane_press(id, ev, cx)))
                            .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, _, cx| this.world_pane_press(id, ev, cx)))
                            .on_scroll(cx.listener(move |this, ev: &ScrollEvent, _, cx| this.world_wheel(id, ev, cx)))
                    })
                    .when(self.world_pane_eye(id).is_none(), |d| {
                        d.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                // Dragging in the pane drives the node's iMouse.
                                this.drag = Some(Drag::Mouse { view: ViewSlot::Pane });
                                this.set_mouse(ViewSlot::Pane, ev.position, true);
                                this.push_scene();
                                cx.notify();
                            }),
                        )
                    }),
            ),
            )
    }

    fn render_editor(&self, id: NodeId, cx: &mut Context<Self>) -> impl IntoElement {
        let node = self.graph.node(id).unwrap();
        let error = self.errors.get(&id).cloned();
        self.panel_frame(Panel::Editor, cx)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .bg(rgb(colors::PANEL))
            .child(
                div()
                    .min_h(px(36.))
                    // Wraps in a narrow editor so the layout buttons and × stay on screen.
                    .flex_wrap()
                    .py_1()
                    .px_2()
                    .gap_2()
                    .flex()
                    .items_center()
                    .text_color(rgb(colors::TEXT))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(140.))
                            .flex()
                            .flex_col()
                            .child(div().text_sm().child(node.name.clone()))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(colors::MUTED))
                                    .child(node.shader.display().to_string()),
                            ),
                    )
                    .child(
                        Button::new("save-node")
                            .small()
                            .primary()
                            .label(if node.dirty { "Save*" } else { "Save" })
                            .on_click(cx.listener(|this, _, window, cx| this.save(&Save, window, cx))),
                    )
                    .child(
                        Button::new("to-library")
                            .small()
                            .ghost()
                            .label("→ Library")
                            .on_click(cx.listener(move |this, _, _, cx| this.save_to_library(id, cx))),
                    )
                    .child(
                        Button::new("to-shadertoy")
                            .small()
                            .ghost()
                            .label("→ Shadertoy")
                            .on_click(cx.listener(move |this, _, _, cx| this.export_shader(id, false, cx))),
                    )
                    .child(
                        Button::new("to-isf")
                            .small()
                            .ghost()
                            .label("→ ISF")
                            .on_click(cx.listener(move |this, _, _, cx| this.export_shader(id, true, cx))),
                    )
                    .child(
                        Button::new("delete-node")
                            .small()
                            .ghost()
                            .label("Delete")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.delete_node(&DeleteNode, window, cx)
                            })),
                    )
                    .child(self.maximize_button(PaneKind::Editor, cx))
                    .when(self.maximized_pane().is_none(), |d| d.child(self.editor_collapse_button(cx)))
                    .child(
                        Button::new("close-editor")
                            .small()
                            .ghost()
                            .label("×")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_editor(&CloseEditor, window, cx)
                            })),
                    ),
            )
            .child(self.render_node_uniforms(id, cx))
            .children(self.render_video_row(id, cx))
            .child(self.tweakable_editor(cx))
            .child(
                div()
                    .max_h(px(160.))
                    .overflow_hidden()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(rgb(colors::BORDER))
                    .font_family("Consolas")
                    .text_xs()
                    .map(|d| match error {
                        Some(e) => d.text_color(rgb(colors::ERROR)).child(e),
                        None => d
                            .text_color(rgb(colors::MUTED))
                            .child("compiled ✓  — edits apply live; Ctrl+S writes the .glsl file"),
                    }),
            ),
            )
    }
}

impl Render for FeedbackApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let started = Instant::now();
        self.window_width.set(f32::from(window.viewport_size().width));
        self.sync_bpm_field(window, cx);
        self.sync_text_inputs(window, cx);
        self.sync_title(window);
        self.check_disk(window, cx);
        // A maximized pane that has been closed lets go, so reopening it doesn't re-maximize.
        let max = self.maximized_pane();
        if max.is_none() {
            self.panes.maximized = None;
        }
        let tree = div()
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::new_project))
            .on_action(cx.listener(Self::open_project_action))
            .on_action(cx.listener(Self::save_project_as))
            .on_action(cx.listener(Self::exit))
            .on_action(cx.listener(Self::add_node))
            .on_action(cx.listener(|this, _: &DuplicateNode, window, cx| {
                if let Some(id) = this.selected {
                    this.duplicate_node(id, window, cx);
                }
            }))
            .on_action(cx.listener(Self::delete_node))
            .on_action(cx.listener(Self::toggle_pause))
            .on_action(cx.listener(Self::restart))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::make_knob))
            .on_action(cx.listener(Self::redo))
            .on_action(cx.listener(Self::close_editor))
            .on_action(cx.listener(Self::toggle_maximize))
            .on_action(cx.listener(Self::toggle_primary_sidebar))
            .on_action(cx.listener(Self::toggle_secondary_sidebar))
            .on_action(cx.listener(Self::toggle_bottom_panel))
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(rgb(colors::BG))
            .text_color(rgb(colors::TEXT))
            .child(self.render_menu_bar(cx))
            .child(self.render_toolbar(cx))
            .child(self.render_control_bar(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .when(max.is_none(), |d| d.children(self.render_left_sidebar(cx)))
                    .when(self.pane_shown(PaneKind::Graph), |d| d.child(self.render_graph(cx)))
                    .children(self.pane.filter(|_| self.pane_shown(PaneKind::View)).map(|id| self.render_pane(id, cx)))
                    .children(self.claude.clone().filter(|_| max.is_none()).map(|view| self.render_claude(view, cx)))
                    .children(self.selected.filter(|_| self.pane_shown(PaneKind::Editor)).map(|id| {
                        if self.is_world(id) {
                            self.render_world_editor(id, cx).into_any_element()
                        } else if self.graph.node(id).is_some() {
                            self.render_editor(id, cx).into_any_element()
                        } else {
                            self.render_script_editor(id, cx).into_any_element()
                        }
                    }))
                    .when(max.is_none() && self.layout.right && self.editor_open(), |d| d.child(self.render_right_strip(cx))),
            )
            .children(self.render_timeline(cx))
            .child(self.render_status_bar())
            .children(self.render_mod_wire())
            .children(self.render_card_ghost())
            .children(self.render_export_overlay(cx))
            .children(self.render_audio_settings(cx))
            .children(self.render_rename(cx));
        if let Some(stats) = &mut self.stats {
            stats.ui_build_ms = stats.ui_build_ms.max(started.elapsed().as_secs_f32() * 1000.0);
        }
        tree
    }
}

fn port_dot(color: u32, filled: bool) -> Div {
    div()
        .absolute()
        .size(px(PORT))
        .rounded_full()
        .border_2()
        .border_color(rgb(color))
        .bg(if filled { rgb(color) } else { rgb(colors::NODE) })
        .cursor_crosshair()
}

fn paint_wire(window: &mut Window, a: Point<Pixels>, b: Point<Pixels>, color: Hsla) {
    let dx = (f32::from(b.x - a.x).abs() * 0.5).max(40.0);
    let mut path = PathBuilder::stroke(px(2.0));
    path.move_to(a);
    if b.x < a.x + px(20.0) {
        // Back-edge (feedback): loop out right, under both ends, and in from the left.
        let below = a.y.max(b.y) + px(90.0);
        let mid = point((a.x + b.x) / 2.0, below);
        path.cubic_bezier_to(mid, point(a.x + px(80.0), a.y), point(a.x + px(80.0), below));
        path.cubic_bezier_to(b, point(b.x - px(80.0), below), point(b.x - px(80.0), b.y));
    } else {
        path.cubic_bezier_to(b, point(a.x + px(dx), a.y), point(b.x - px(dx), b.y));
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

/// Frame-rate and timing log for performance checks (`FEEDBACK_STATS=1`).
struct Stats {
    /// Whole-run totals (kept across the 2 s windows): start, frames, and frame intervals over
    /// 25 ms (a visibly late frame at 60 Hz).
    run_start: Instant,
    run_frames: u64,
    run_late: u64,
    /// Windows printed so far; the run totals restart after the first two (startup compiles).
    windows: u32,
    since: Instant,
    last: Instant,
    frames: u32,
    work_ms: f32,
    worst_interval_ms: f32,
    /// Worst audio callback time as a share of its deadline (permille) this period.
    audio_load: u32,
    overruns: u64,
    /// Longest time building the UI's element tree this period (layout and paint come after).
    ui_build_ms: f32,
}

impl Stats {
    fn new() -> Self {
        Self {
            run_start: Instant::now(),
            run_frames: 0,
            run_late: 0,
            windows: 0,
            since: Instant::now(),
            last: Instant::now(),
            frames: 0,
            work_ms: 0.0,
            worst_interval_ms: 0.0,
            audio_load: 0,
            overruns: 0,
            ui_build_ms: 0.0,
        }
    }

    fn record(&mut self, work_ms: f32, nodes: usize) {
        let now = Instant::now();
        let interval_ms = (now - self.last).as_secs_f32() * 1000.0;
        self.worst_interval_ms = self.worst_interval_ms.max(interval_ms);
        self.run_frames += 1;
        if interval_ms > 25.0 {
            self.run_late += 1;
        }
        if interval_ms > 100.0 {
            eprintln!("stall: {interval_ms:.0} ms between frames at {:.1} s", (now - self.run_start).as_secs_f32());
        }
        self.last = now;
        self.frames += 1;
        self.work_ms += work_ms;
        let elapsed = (now - self.since).as_secs_f32();
        if elapsed >= 2.0 {
            eprintln!(
                "stats: {:.1} fps, render work {:.2} ms avg, worst frame interval {:.1} ms, {nodes} nodes; audio callback peak {:.1}% of deadline, {} overruns total; UI build max {:.1} ms; run: {:.2} fps over {:.0} s, {} late frames",
                self.frames as f32 / elapsed,
                self.work_ms / self.frames as f32,
                self.worst_interval_ms,
                self.audio_load as f32 / 10.0,
                self.overruns,
                self.ui_build_ms,
                self.run_frames as f64 / (now - self.run_start).as_secs_f64(),
                (now - self.run_start).as_secs_f64(),
                self.run_late,
            );
            let windows = self.windows + 1;
            let (run_start, run_frames, run_late) = if windows <= 2 {
                (now, 0, 0)
            } else {
                (self.run_start, self.run_frames, self.run_late)
            };
            *self = Self { run_start, run_frames, run_late, windows, ..Self::new() };
        }
    }
}
