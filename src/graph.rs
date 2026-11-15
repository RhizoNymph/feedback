//! The node graph model: nodes, their GLSL source and the wires between them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::modulation::{ModKind, ModRoute, Modulator, Tempo};

pub type NodeId = u64;

/// Shadertoy-style `iChannel0..3`.
pub const MAX_INPUTS: usize = 4;

pub const PROJECT_FILE: &str = "project.json";
pub const SHADER_DIR: &str = "shaders";
pub const SCRIPT_DIR: &str = "scripts";

#[derive(Clone, Serialize, Deserialize)]
pub struct Node {
    pub id: NodeId,
    pub name: String,
    /// Position in the ALL view.
    pub pos: [f32; 2],
    /// Positions in the VISUAL/AUDIO views, where the node has been moved there.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub view_pos: HashMap<View, [f32; 2]>,
    pub inputs: [Option<NodeId>; MAX_INPUTS],
    /// Shader file relative to the project directory.
    pub shader: PathBuf,
    #[serde(skip)]
    pub source: Arc<String>,
    /// Bumped on every edit so the renderer knows to recompile.
    #[serde(skip)]
    pub rev: u64,
    /// Unsaved edits since the shader file was last written.
    #[serde(skip)]
    pub dirty: bool,
    /// Its width in the graph, when it has been resized (the preview keeps the project's
    /// aspect ratio).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<f32>,
    /// Control mode: the node shows the controls moved into it (`Param::home`) instead of its
    /// preview.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub controls: bool,
    /// A World node: its 3D world, drawn from the active camera in place of its shader
    /// (ADR-83).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub world: Option<crate::world::World>,
}

/// A filtered view of the graph. Each keeps its own node layout.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub enum View {
    All,
    Visual,
    Audio,
}

/// Where a node sits in `view`: its own position there if it has been moved in that view,
/// otherwise its ALL-view position.
pub fn pos_in(pos: [f32; 2], view_pos: &HashMap<View, [f32; 2]>, view: View) -> [f32; 2] {
    if view == View::All { pos } else { view_pos.get(&view).copied().unwrap_or(pos) }
}

pub fn set_pos_in(pos: &mut [f32; 2], view_pos: &mut HashMap<View, [f32; 2]>, view: View, to: [f32; 2]) {
    if view == View::All {
        *pos = to;
    } else {
        view_pos.insert(view, to);
    }
}

impl Node {
    pub fn pos_in(&self, view: View) -> [f32; 2] {
        pos_in(self.pos, &self.view_pos, view)
    }

    pub fn set_pos_in(&mut self, view: View, to: [f32; 2]) {
        set_pos_in(&mut self.pos, &mut self.view_pos, view, to);
    }

    /// Number of input ports to show: the highest `iChannelN` the shader mentions, at least one.
    pub fn port_count(&self) -> usize {
        let used = (0..MAX_INPUTS)
            .rev()
            .find(|i| self.source.contains(&format!("iChannel{i}")))
            .map_or(0, |i| i + 1);
        // Keep ports that are already wired visible even if the source stops using them.
        let wired = self.inputs.iter().rposition(Option::is_some).map_or(0, |i| i + 1);
        used.max(wired).max(1)
    }

    pub fn set_source(&mut self, source: String) {
        if *self.source != source {
            self.source = Arc::new(source);
            self.rev += 1;
            self.dirty = true;
        }
    }
}

pub type ParamId = u64;

/// How a uniform is driven from the control bar.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum ControlKind {
    Slider,
    Knob,
    /// Latching on/off, 0.0 or 1.0.
    Toggle,
    /// Momentary: 1.0 while held.
    Button,
    /// Two axes, exposed as a `vec2`.
    XyPad,
    /// Follows the level of a frequency band of the audio input.
    Audio,
    /// A line of text (`Param::text`), not a GLSL uniform: what a `// @segment {name}` line
    /// looks for, for instance.
    Text,
}

impl ControlKind {
    pub const ALL: [ControlKind; 7] = [
        ControlKind::Slider,
        ControlKind::Knob,
        ControlKind::Toggle,
        ControlKind::Button,
        ControlKind::XyPad,
        ControlKind::Audio,
        ControlKind::Text,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ControlKind::Slider => "Slider",
            ControlKind::Knob => "Knob",
            ControlKind::Toggle => "Toggle",
            ControlKind::Button => "Button",
            ControlKind::XyPad => "XY pad",
            ControlKind::Audio => "Audio band",
            ControlKind::Text => "Text",
        }
    }

    /// Whether shaders see it as a uniform (text controls are read by name elsewhere).
    pub fn is_uniform(self) -> bool {
        self != ControlKind::Text
    }

    pub fn glsl_type(self) -> ParamType {
        match self {
            ControlKind::XyPad => ParamType::Vec2,
            _ => ParamType::Float,
        }
    }

    /// Whether the value range is user-editable (switches are always 0/1).
    /// How many values it has (an XY pad two, the rest one).
    pub fn axes(self) -> usize {
        if self == ControlKind::XyPad { 2 } else { 1 }
    }

    pub fn has_range(self) -> bool {
        matches!(
            self,
            ControlKind::Slider | ControlKind::Knob | ControlKind::XyPad | ControlKind::Audio
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum ParamType {
    Float,
    Vec2,
}

impl ParamType {
    pub fn glsl(self) -> &'static str {
        match self {
            ParamType::Float => "float",
            ParamType::Vec2 => "vec2",
        }
    }
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum Scope {
    All,
    Nodes(Vec<NodeId>),
}

/// A user uniform, shared by every node in its scope.
#[derive(Clone, Serialize, Deserialize)]
pub struct Param {
    pub id: ParamId,
    pub name: String,
    pub kind: ControlKind,
    /// `[x, y]`; float controls use `x` only. In real units, i.e. within `min..=max`.
    pub value: [f32; 2],
    pub default: [f32; 2],
    pub min: f32,
    pub max: f32,
    pub scope: Scope,
    /// Only read from older projects (and set briefly when adding an "Audio band" control):
    /// converted into an audio-band modulator routed to this param.
    #[serde(default, skip_serializing)]
    pub band: Option<crate::audio::Band>,
    /// Modulators added on top of `value`.
    #[serde(default)]
    pub mods: Vec<ModRoute>,
    /// Audio node parameters this control drives (with its normalised, modulated value).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio: Vec<AudioBinding>,
    /// Script knobs this control drives.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scripts: Vec<ScriptBinding>,
    /// A text control's text.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// The node whose control panel it has been moved into, off the control bar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<NodeId>,
    /// Its value (after modulation) sent out as MIDI CC, e.g. into Live, where MIDI Map mode
    /// ties it to any parameter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send: Option<CcSend>,
    /// Follows a DMX channel arriving over Art-Net or sACN (a lighting console playing it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dmx_in: Option<DmxIn>,
    /// Added to the value on every feedback pass (every frame: each frame, every feedback loop
    /// reads its last output once more), wrapping around within min..max. A hue with a step
    /// gives each layer of a feedback trail its own colour.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub step: f32,
}

fn is_zero(v: &f32) -> bool {
    *v == 0.0
}

/// A DMX channel a control follows: 0..255 (or 0..65535 with `fine`, this channel and the next)
/// across the control's range.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct DmxIn {
    pub universe: u16,
    /// 1..512.
    pub channel: u16,
    #[serde(default)]
    pub fine: bool,
}

/// Where a control's value goes as MIDI CC. An XY pad uses `cc` and `cc + 1`; 14-bit sends
/// the fine part on `cc + 32` (and `cc + 33`), as MIDI does.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct CcSend {
    /// MIDI output port name.
    pub port: String,
    /// 0..15 (channel 1..16).
    pub channel: u8,
    pub cc: u8,
    /// 14-bit (CC pairs) instead of 7-bit.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fine: bool,
}

impl CcSend {
    /// The CCs it uses for a control with `axes` values.
    pub fn ccs(&self, axes: usize) -> Vec<u8> {
        let mut v: Vec<u8> = (0..axes as u8).map(|a| self.cc + a).collect();
        if self.fine {
            v.extend((0..axes as u8).map(|a| self.cc + a + 32));
        }
        v
    }

    /// The messages for normalized values `t` (one per axis).
    pub fn messages(&self, t: &[f32]) -> Vec<[u8; 3]> {
        let status = 0xb0 | (self.channel & 15);
        let mut out = Vec::new();
        for (a, t) in t.iter().enumerate() {
            let cc = self.cc + a as u8;
            let t = t.clamp(0.0, 1.0);
            if self.fine {
                let q = (t * 16383.0).round() as u16;
                out.push([status, cc, (q >> 7) as u8]);
                out.push([status, cc + 32, (q & 127) as u8]);
            } else {
                out.push([status, cc, (t * 127.0).round() as u8]);
            }
        }
        out
    }
}

/// Controls kept together in the control bar inside a coloured, labelled border.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct ControlGroup {
    pub id: u64,
    pub name: String,
    /// Index into the group palette (`GROUP_COLORS` in the app).
    pub color: usize,
    /// In the order they're shown.
    pub members: Vec<ParamId>,
}

/// A control driving a script's knob (`uniform float`): the knob follows the control's
/// position, mapped into the knob's own range, plus the control's modulation.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct ScriptBinding {
    pub script: NodeId,
    pub uniform: String,
    /// Which axis of the control (an XY pad has two).
    #[serde(default)]
    pub axis: usize,
}

/// A control driving one parameter of an audio node.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct AudioBinding {
    pub node: NodeId,
    pub index: u32,
}

/// Which MIDI an instrument listens to.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum MidiIn {
    None,
    All,
    /// One input port, by name.
    Port(String),
}

/// What an audio node is.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum AudioKind {
    Native(crate::engine::NodeKind),
    /// A VST3 plugin. Its state is saved to `plugins/<node id>.vststate`.
    Vst3 { path: String, name: String, instrument: bool },
    /// A CLAP plugin (`id` within the .clap file). State: `plugins/<node id>.clapstate`.
    Clap { path: String, id: String, name: String, instrument: bool },
}

impl AudioKind {
    pub fn label(&self) -> String {
        match self {
            AudioKind::Native(k) => k.label().into(),
            AudioKind::Vst3 { name, .. } | AudioKind::Clap { name, .. } => name.clone(),
        }
    }

    pub fn instrument(&self) -> bool {
        match self {
            AudioKind::Native(k) => k.instrument(),
            AudioKind::Vst3 { instrument, .. } | AudioKind::Clap { instrument, .. } => *instrument,
        }
    }
}

pub const PLUGIN_STATE_DIR: &str = "plugins";

/// An audio-domain node: an instrument or effect in the engine.
#[derive(Clone, Serialize, Deserialize)]
pub struct AudioNode {
    pub id: NodeId,
    pub name: String,
    pub pos: [f32; 2],
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub view_pos: HashMap<View, [f32; 2]>,
    pub kind: AudioKind,
    /// Audio sources, summed.
    #[serde(default)]
    pub inputs: Vec<NodeId>,
    /// Sent to the speakers (the master mix).
    #[serde(default)]
    pub output: bool,
    /// Normalised parameter values (native nodes).
    #[serde(default)]
    pub params: Vec<f32>,
    #[serde(default = "midi_all")]
    pub midi: MidiIn,
}

fn midi_all() -> MidiIn {
    MidiIn::All
}

impl AudioNode {
    pub fn pos_in(&self, view: View) -> [f32; 2] {
        pos_in(self.pos, &self.view_pos, view)
    }

    pub fn set_pos_in(&mut self, view: View, to: [f32; 2]) {
        set_pos_in(&mut self.pos, &mut self.view_pos, view, to);
    }
}

impl Param {
    pub fn applies_to(&self, node: NodeId) -> bool {
        match &self.scope {
            Scope::All => true,
            Scope::Nodes(ids) => ids.contains(&node),
        }
    }

    /// Value mapped to 0..=1 for drawing.
    pub fn normalized(&self, axis: usize) -> f32 {
        if self.max == self.min {
            0.0
        } else {
            ((self.value[axis] - self.min) / (self.max - self.min)).clamp(0.0, 1.0)
        }
    }

    pub fn set_normalized(&mut self, axis: usize, t: f32) {
        self.value[axis] = self.min + (self.max - self.min) * t.clamp(0.0, 1.0);
    }
}

/// A usable GLSL identifier that can't collide with built-ins or our own prelude names.
/// `source` with every whole-word `old` (not a field like `v.old`) replaced by `new`.
pub fn rename_identifier(source: &str, old: &str, new: &str) -> String {
    let is_ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut out = String::with_capacity(source.len());
    let mut last = 0;
    for (i, _) in source.match_indices(old) {
        let before = source[..i].chars().next_back();
        let after = source[i + old.len()..].chars().next();
        // A call (`step(...)`) is a function of the same name, never the uniform.
        let call = source[i + old.len()..].trim_start().starts_with('(');
        if before.is_some_and(|c| is_ident(c) || c == '.') || after.is_some_and(is_ident) || call {
            continue;
        }
        out.push_str(&source[last..i]);
        out.push_str(new);
        last = i + old.len();
    }
    out.push_str(&source[last..]);
    out
}

/// A float as a GLSL literal (`2.0`, not `2`).
fn glsl_float(v: f32) -> String {
    if v.fract() == 0.0 && v.abs() < 1e7 { format!("{v:.1}") } else { format!("{v}") }
}

pub fn valid_param_name(name: &str) -> bool {
    let mut chars = name.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    first_ok
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !name.starts_with("gl_")
        && !name.starts_with("feedback_")
        && !name.starts_with("iChannel")
        && !RESERVED.contains(&name)
}

const RESERVED: &[&str] = &[
    "iResolution", "iTime", "iMouse", "iTimeDelta", "iFrame", "iFrameRate", "iBPM", "iBeat", "iBar",
    "iAudio", "mainImage", "main",
    "float", "int", "bool", "vec2", "vec3", "vec4", "mat2", "mat3", "mat4", "uniform", "in", "out",
    "inout", "if", "else", "for", "while", "return", "const", "void", "true", "false", "texture",
];

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Graph {
    pub nodes: Vec<Node>,
    pub next_id: NodeId,
    /// Resolution every node renders at.
    pub resolution: [u32; 2],
    #[serde(default)]
    pub params: Vec<Param>,
    #[serde(default)]
    pub next_param_id: ParamId,
    /// Control-domain nodes. Ids come from the same counter as shader nodes.
    #[serde(default)]
    pub modulators: Vec<Modulator>,
    #[serde(default)]
    pub tempo: Tempo,
    /// Follow and lead the Ableton Link session.
    #[serde(default)]
    pub link: bool,
    /// Keep the app's own clock even while Live is connected through the Feedback Bridge
    /// plugin (by default the visuals follow Live's song position).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub own_clock: bool,
    /// Instruments and effects.
    #[serde(default)]
    pub audio_nodes: Vec<AudioNode>,
    /// Recorded takes, scenes, the arrangement and cue points.
    #[serde(default)]
    pub perform: crate::perform::Performance,
    /// MIDI mappings and device settings, per project.
    #[serde(default)]
    pub midi: crate::mapping::MidiMap,
    /// Stored control values (base values, before modulation), recalled from the MIDI panel
    /// or mapped pads.
    #[serde(default)]
    pub snapshots: Vec<Option<HashMap<ParamId, [f32; 2]>>>,
    /// Devices, which are also the tracks (ADR-63, ADR-64).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub devices: Vec<crate::device::Device>,
    /// The generated nodes that blend the tracks' pictures, in chain order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mix: Vec<NodeId>,
    /// Groups of controls in the control bar.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<ControlGroup>,
}

impl Graph {
    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }

    pub fn node_mut(&mut self, id: NodeId) -> Option<&mut Node> {
        self.nodes.iter_mut().find(|n| n.id == id)
    }

    pub fn add_node(&mut self, base_name: &str, pos: [f32; 2], source: &str) -> NodeId {
        let id = self.next_id;
        self.next_id += 1;
        let name = self.unique_name(base_name);
        self.nodes.push(Node {
            id,
            shader: PathBuf::from(SHADER_DIR).join(format!("{name}.glsl")),
            name,
            pos,
            view_pos: HashMap::new(),
            inputs: [None; MAX_INPUTS],
            source: Arc::new(source.to_string()),
            rev: 1,
            dirty: true,
            width: None,
            controls: false,
            world: None,
        });
        id
    }

    /// A copy of node `id` at `pos` (in `view`): the same code, inputs and world, its own
    /// shader file, and in the scope of every control the original is, so it shares their
    /// values. Wired into itself where the original feeds itself.
    pub fn duplicate_node(&mut self, id: NodeId, view: View, pos: [f32; 2]) -> Option<NodeId> {
        let orig = self.node(id)?.clone();
        let base = orig.name.trim_end_matches(|c: char| c.is_ascii_digit());
        let base = if base.is_empty() { "glsl" } else { base };
        let new = self.add_node(base, orig.pos, &orig.source);
        let n = self.node_mut(new)?;
        n.inputs = orig.inputs.map(|i| if i == Some(id) { Some(new) } else { i });
        n.width = orig.width;
        n.world = orig.world.clone();
        n.set_pos_in(view, pos);
        for p in &mut self.params {
            if let Scope::Nodes(ids) = &mut p.scope {
                if ids.contains(&id) {
                    ids.push(new);
                }
            }
        }
        Some(new)
    }

    /// Adds a World node holding `world`.
    pub fn add_world_node(&mut self, base_name: &str, pos: [f32; 2], world: crate::world::World) -> NodeId {
        let id = self.add_node(base_name, pos, crate::world::NODE_SOURCE);
        self.node_mut(id).unwrap().world = Some(world);
        id
    }

    pub fn param(&self, id: ParamId) -> Option<&Param> {
        self.params.iter().find(|p| p.id == id)
    }

    pub fn param_mut(&mut self, id: ParamId) -> Option<&mut Param> {
        self.params.iter_mut().find(|p| p.id == id)
    }

    pub fn add_param(&mut self, kind: ControlKind, scope: Scope) -> ParamId {
        let id = self.next_param_id;
        self.next_param_id += 1;
        // Audio bands are handed out bass, lowmid, mid, high, air, then around again.
        let band = (kind == ControlKind::Audio).then(|| {
            let n = self.modulators.iter().filter(|m| matches!(m.kind, ModKind::AudioBand(_))).count();
            crate::audio::BAND_PRESETS[n % crate::audio::BAND_PRESETS.len()]
        });
        let base = match kind {
            ControlKind::Slider => "slider",
            ControlKind::Knob => "knob",
            ControlKind::Toggle => "toggle",
            ControlKind::Button => "button",
            ControlKind::XyPad => "xy",
            ControlKind::Audio => band.unwrap().0,
            ControlKind::Text => "text",
        };
        // Band names read best bare ("bass"); generic controls are numbered from the start.
        let bare = band.is_some().then(|| base.to_string());
        let name = bare
            .into_iter()
            .chain((if band.is_some() { 2 } else { 1 }..).map(|i| format!("{base}{i}")))
            .find(|n| self.params.iter().all(|p| &p.name != n))
            .unwrap();
        let value = match kind {
            ControlKind::Slider | ControlKind::Knob | ControlKind::XyPad => [0.5, 0.5],
            ControlKind::Toggle | ControlKind::Button | ControlKind::Audio | ControlKind::Text => [0.0, 0.0],
        };
        self.params.push(Param {
            id,
            name,
            kind,
            value,
            default: value,
            min: 0.0,
            max: 1.0,
            scope,
            band: band.map(|(_, b)| b),
            mods: Vec::new(),
            audio: Vec::new(),
            scripts: Vec::new(),
            text: String::new(),
            home: None,
            send: None,
            dmx_in: None,
            step: 0.0,
        });
        self.migrate_audio_param(id);
        id
    }

    /// Audio band controls are a slider driven by an audio-band modulator at full depth, so
    /// there's one mechanism for following audio. Converts a param still carrying a band
    /// (new "Audio band" controls, and older projects) into that pair. Returns the modulator.
    fn migrate_audio_param(&mut self, id: ParamId) -> Option<NodeId> {
        let p = self.param_mut(id)?;
        let band = p.band.take()?;
        p.kind = ControlKind::Slider;
        p.value = [p.min, 0.0];
        p.default = p.value;
        let name = p.name.clone();
        let n = self.modulators.len();
        let m = self.add_modulator(ModKind::AudioBand(band), [40.0, 420.0 + 40.0 * n as f32]);
        if self.modulators.iter().all(|other| other.name != name) {
            self.modulator_mut(m).unwrap().name = name;
        }
        self.param_mut(id).unwrap().mods.push(ModRoute::new(m, 1.0, 0));
        Some(m)
    }

    pub fn audio_node(&self, id: NodeId) -> Option<&AudioNode> {
        self.audio_nodes.iter().find(|n| n.id == id)
    }

    pub fn audio_node_mut(&mut self, id: NodeId) -> Option<&mut AudioNode> {
        self.audio_nodes.iter_mut().find(|n| n.id == id)
    }

    pub fn add_audio_node(&mut self, kind: crate::engine::NodeKind, pos: [f32; 2]) -> NodeId {
        let id = self.add_audio_node_of(AudioKind::Native(kind), pos);
        if let Some(n) = self.audio_node_mut(id) {
            n.params = kind.params().iter().map(|p| p.default).collect();
        }
        id
    }

    pub fn add_audio_node_of(&mut self, kind: AudioKind, pos: [f32; 2]) -> NodeId {
        let id = self.next_id;
        self.next_id += 1;
        let base: String = kind
            .label()
            .to_lowercase()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        // "arp2600v3" + 1 would read as "arp2600v31".
        let sep = if base.ends_with(|c: char| c.is_ascii_digit()) { "_" } else { "" };
        let name = (1..)
            .map(|i| format!("{base}{sep}{i}"))
            .find(|n| self.audio_nodes.iter().all(|a| &a.name != n))
            .unwrap();
        self.audio_nodes.push(AudioNode {
            id,
            name,
            pos,
            view_pos: HashMap::new(),
            kind,
            inputs: Vec::new(),
            output: true,
            params: Vec::new(),
            midi: MidiIn::All,
        });
        id
    }

    pub fn remove_audio_node(&mut self, id: NodeId) {
        self.audio_nodes.retain(|n| n.id != id);
        self.prune_devices();
        for n in &mut self.audio_nodes {
            n.inputs.retain(|i| *i != id);
        }
        for p in &mut self.params {
            p.audio.retain(|b| b.node != id);
        }
        for m in &mut self.modulators {
            if m.source == Some(id) {
                m.source = None;
            }
            if let ModKind::Notes(n) = &mut m.kind {
                if n.target == crate::notes::Target::Instrument(id) {
                    n.target = crate::notes::Target::None;
                }
            }
        }
    }

    /// Feeds `from` into `to`. Refuses cycles (audio has no previous-frame trick).
    pub fn connect_audio(&mut self, from: NodeId, to: NodeId) -> Result<(), &'static str> {
        if from == to || self.audio_upstream(from).contains(&to) {
            return Err("that would make a loop");
        }
        let node = self.audio_node_mut(to).ok_or("no such node")?;
        if !node.inputs.contains(&from) {
            node.inputs.push(from);
        }
        Ok(())
    }

    /// `id` and every audio node feeding it.
    fn audio_upstream(&self, id: NodeId) -> Vec<NodeId> {
        let mut seen = Vec::new();
        let mut stack = vec![id];
        while let Some(n) = stack.pop() {
            if seen.contains(&n) {
                continue;
            }
            seen.push(n);
            if let Some(node) = self.audio_node(n) {
                stack.extend(node.inputs.iter().copied());
            }
        }
        seen
    }

    /// Audio nodes with every input before the node it feeds.
    pub fn audio_order(&self) -> Vec<NodeId> {
        let mut order = Vec::new();
        fn visit(g: &Graph, id: NodeId, order: &mut Vec<NodeId>, stack: &mut Vec<NodeId>) {
            if order.contains(&id) || stack.contains(&id) {
                return;
            }
            stack.push(id);
            if let Some(n) = g.audio_node(id) {
                for i in &n.inputs {
                    visit(g, *i, order, stack);
                }
            }
            stack.pop();
            order.push(id);
        }
        for n in &self.audio_nodes {
            visit(self, n.id, &mut order, &mut Vec::new());
        }
        order
    }

    /// Drops MIDI mappings whose target is gone.
    pub(crate) fn prune_midi(&mut self) {
        let mut midi = std::mem::take(&mut self.midi);
        midi.retain_valid(self);
        self.midi = midi;
    }

    /// The control axis bound to a script's knob, if any.
    pub fn script_control(&self, script: NodeId, uniform: &str) -> Option<(&Param, usize)> {
        self.params.iter().find_map(|p| {
            p.scripts.iter().find(|b| b.script == script && b.uniform == uniform).map(|b| (p, b.axis))
        })
    }

    /// Copies bound controls into their scripts' knob values, so the script's card, the saved
    /// project and the audio engine agree.
    pub fn sync_script_knobs(&mut self) {
        let sets: Vec<(NodeId, String, f32)> = self
            .params
            .iter()
            .flat_map(|p| p.scripts.iter().map(move |b| (b.script, b.uniform.clone(), p.normalized(b.axis))))
            .collect();
        for (script, name, t) in sets {
            let Some(ModKind::Script(s)) = self.modulator_mut(script).map(|m| &mut m.kind) else { continue };
            let Some(u) = s.interface().0.into_iter().find(|u| u.name == name) else { continue };
            let v = u.min + (u.max - u.min) * t;
            if s.value(&u) != v {
                s.set_value(&name, v);
            }
        }
    }

    /// A script knob was moved on the script's card: move the control bound to it too.
    pub fn script_knob_moved(&mut self, script: NodeId, uniform: &str, v: f32) {
        let Some(ModKind::Script(s)) = self.modulator(script).map(|m| &m.kind) else { return };
        let Some(u) = s.interface().0.into_iter().find(|u| u.name == uniform) else { return };
        let t = if u.max == u.min { 0.0 } else { (v - u.min) / (u.max - u.min) };
        for p in &mut self.params {
            let axes: Vec<usize> =
                p.scripts.iter().filter(|b| b.script == script && b.uniform == uniform).map(|b| b.axis).collect();
            for axis in axes {
                p.set_normalized(axis, t);
            }
        }
    }

    /// Two knobs or sliders become one XY pad (x from `a`, y from `b`), taking over their
    /// modulation, MIDI mappings and script knobs; shaders that read them read the pad's
    /// components instead. Returns the pad.
    pub fn combine_xy(&mut self, a: ParamId, b: ParamId) -> Result<ParamId, String> {
        let pa = self.param(a).cloned().ok_or("that control is gone")?;
        let pb = self.param(b).cloned().ok_or("that control is gone")?;
        if a == b {
            return Err("pick two different controls".into());
        }
        for p in [&pa, &pb] {
            if !matches!(p.kind, ControlKind::Knob | ControlKind::Slider) {
                return Err(format!("`{}` isn't a knob or slider", p.name));
            }
            if !p.audio.is_empty() {
                return Err(format!("`{}` drives an audio node parameter, which an XY pad can't yet", p.name));
            }
        }
        // Same range: the pad uses it and shaders read `pad.x`. Different ranges: the pad
        // goes 0..1 and shaders read `mix(min, max, pad.x)`, so values stay exactly as they were.
        let same = pa.min == pb.min && pa.max == pb.max;
        let mut name = format!("{}_{}", pa.name, pb.name);
        let mut n = 2;
        while self.params.iter().any(|p| p.name == name) {
            name = format!("{}_{}{n}", pa.name, pb.name);
            n += 1;
        }
        let scope = match (&pa.scope, &pb.scope) {
            (Scope::Nodes(x), Scope::Nodes(y)) => {
                let mut ids = x.clone();
                ids.extend(y.iter().filter(|id| !x.contains(id)));
                Scope::Nodes(ids)
            }
            _ => Scope::All,
        };
        let id = self.add_param(ControlKind::XyPad, scope);
        let unit = |q: &Param, v: f32| if same { v } else if q.max == q.min { 0.0 } else { (v - q.min) / (q.max - q.min) };
        let axis = |routes: &[ModRoute], axis: usize| routes.iter().map(move |r| ModRoute { axis, ..r.clone() }).collect::<Vec<_>>();
        {
            let p = self.param_mut(id).unwrap();
            p.name = name.clone();
            (p.min, p.max) = if same { (pa.min, pa.max) } else { (0.0, 1.0) };
            p.value = [unit(&pa, pa.value[0]), unit(&pb, pb.value[0])];
            p.default = [unit(&pa, pa.default[0]), unit(&pb, pb.default[0])];
            p.mods = axis(&pa.mods, 0);
            p.mods.extend(axis(&pb.mods, 1));
            p.scripts = pa.scripts.iter().map(|s| ScriptBinding { axis: 0, ..s.clone() }).collect();
            p.scripts.extend(pb.scripts.iter().map(|s| ScriptBinding { axis: 1, ..s.clone() }));
        }
        let read = |q: &Param, c: &str| {
            if same { format!("{name}.{c}") } else { format!("mix({}, {}, {name}.{c})", glsl_float(q.min), glsl_float(q.max)) }
        };
        for node in &mut self.nodes {
            let mut src = node.source.to_string();
            if pa.applies_to(node.id) {
                src = rename_identifier(&src, &pa.name, &read(&pa, "x"));
            }
            if pb.applies_to(node.id) {
                src = rename_identifier(&src, &pb.name, &read(&pb, "y"));
            }
            if *node.source != src {
                node.set_source(src);
            }
        }
        for m in &mut self.midi.mappings {
            if let crate::mapping::Target::Param { id: t, axis: 0 } = m.target {
                if t == a || t == b {
                    m.target = crate::mapping::Target::Param { id, axis: usize::from(t == b) };
                }
            }
        }
        // The pad takes the first control's place in the bar.
        let at = self.params.iter().position(|p| p.id == a).unwrap();
        let pad = self.params.pop().unwrap();
        self.params.insert(at, pad);
        self.remove_param(a);
        self.remove_param(b);
        Ok(id)
    }

    pub fn remove_param(&mut self, id: ParamId) {
        self.params.retain(|p| p.id != id);
        self.ungroup_param(id);
        self.prune_devices();
        self.prune_midi();
        for m in &mut self.modulators {
            if let ModKind::Envelope(e) = &mut m.kind {
                if e.trigger == crate::modulation::Trigger::Control(id) {
                    e.trigger = crate::modulation::Trigger::Manual;
                }
            }
            if let ModKind::Julia(j) = &mut m.kind {
                if j.control == Some(id) {
                    j.control = None;
                }
            }
        }
    }

    /// Include or exclude one node from a param's scope.
    pub fn set_param_scope_member(&mut self, param: ParamId, node: NodeId, member: bool) {
        let all: Vec<NodeId> = self.nodes.iter().map(|n| n.id).collect();
        let Some(p) = self.param_mut(param) else { return };
        let mut ids = match &p.scope {
            Scope::All => all.clone(),
            Scope::Nodes(ids) => ids.clone(),
        };
        ids.retain(|id| *id != node);
        if member {
            ids.push(node);
        }
        // Collapse back to "all" when it covers every node, so new nodes pick it up too.
        p.scope = if all.iter().all(|id| ids.contains(id)) {
            Scope::All
        } else {
            Scope::Nodes(ids)
        };
    }

    /// Uniforms visible to a node, in declaration order (text controls aren't uniforms).
    pub fn params_for(&self, node: NodeId) -> impl Iterator<Item = &Param> {
        self.params.iter().filter(move |p| p.kind.is_uniform() && p.applies_to(node))
    }

    /// For a node whose `// @segment` line looks for `{prompt}` (the Segment presets): makes it
    /// its own text control (`prompt`, or `prompt2`... if taken) holding `text`, and points
    /// the line at it.
    pub fn add_prompt_control(&mut self, node: NodeId, text: &str) -> Option<ParamId> {
        let source = self.node(node)?.source.to_string();
        if !crate::segment::Spec::parse(&source)?.refers_to("prompt") {
            return None;
        }
        let name = std::iter::once("prompt".to_string())
            .chain((2..).map(|i| format!("prompt{i}")))
            .find(|n| self.params.iter().all(|p| &p.name != n))
            .unwrap();
        let id = self.add_param(ControlKind::Text, Scope::Nodes(vec![node]));
        let p = self.param_mut(id).unwrap();
        p.name = name.clone();
        p.text = text.to_string();
        let mut rewritten: String = source
            .lines()
            .map(|l| if l.trim().starts_with("// @segment") { l.replace("{prompt}", &format!("{{{name}}}")) } else { l.to_string() })
            .collect::<Vec<_>>()
            .join("\n");
        if source.ends_with('\n') {
            rewritten.push('\n');
        }
        self.node_mut(node)?.set_source(rewritten);
        Some(id)
    }

    /// A CC on `channel` and `port` that no other control sends on, for a control with
    /// `axes` values: from 20 up (clear of mod wheel, volume and pan), and below 32 for 14-bit.
    pub fn free_cc(&self, port: &str, channel: u8, axes: usize, fine: bool) -> Option<u8> {
        let used: Vec<u8> = self
            .params
            .iter()
            .filter_map(|p| p.send.as_ref().filter(|s| s.port == port && s.channel == channel).map(|s| s.ccs(p.kind.axes())))
            .flatten()
            .collect();
        let top = if fine { 32 - axes as u8 } else { 120 - axes as u8 };
        (20..=top).find(|cc| {
            let probe = CcSend { port: port.into(), channel, cc: *cc, fine };
            probe.ccs(axes).iter().all(|c| !used.contains(c))
        })
    }

    /// The group a control is in.
    pub fn group_of(&self, param: ParamId) -> Option<&ControlGroup> {
        self.groups.iter().find(|g| g.members.contains(&param))
    }

    /// Takes a control out of its group; a group left empty goes.
    pub fn ungroup_param(&mut self, param: ParamId) {
        for g in &mut self.groups {
            g.members.retain(|m| *m != param);
        }
        self.groups.retain(|g| !g.members.is_empty());
    }

    /// Makes a group of `members` (taking them out of any others), named "group N" with the
    /// next colour. Returns its id.
    pub fn group_params(&mut self, members: &[ParamId]) -> u64 {
        for m in members {
            self.ungroup_param(*m);
        }
        let id = self.groups.iter().map(|g| g.id + 1).max().unwrap_or(1);
        let name = (1..).map(|i| format!("group {i}")).find(|n| self.groups.iter().all(|g| &g.name != n)).unwrap();
        let color = (0..).find(|c| self.groups.iter().all(|g| g.color != *c)).unwrap();
        // In the bar's order, not the order they were picked.
        let mut members: Vec<ParamId> = self.params.iter().map(|p| p.id).filter(|p| members.contains(p)).collect();
        members.dedup();
        self.groups.push(ControlGroup { id, name, color, members });
        id
    }

    /// Moves control `param` to sit just before `before` (in the bar's order, and into
    /// `before`'s group, or out of any group if `before` has none), or to the end of group
    /// `into` when `before` is None, or out of any group to the end of the bar when both are
    /// None. It comes back to the bar from a node panel either way.
    pub fn move_param(&mut self, param: ParamId, before: Option<ParamId>, into: Option<u64>) {
        if before == Some(param) {
            return;
        }
        let Some(at) = self.params.iter().position(|p| p.id == param) else { return };
        self.ungroup_param(param);
        let mut moved = self.params.remove(at);
        moved.home = None;
        match before.and_then(|b| self.params.iter().position(|p| p.id == b)) {
            Some(i) => {
                self.params.insert(i, moved);
                let b = before.unwrap();
                if let Some(g) = self.groups.iter_mut().find(|g| g.members.contains(&b)) {
                    let j = g.members.iter().position(|m| *m == b).unwrap();
                    g.members.insert(j, param);
                }
            }
            None => {
                self.params.push(moved);
                if let Some(g) = into.and_then(|id| self.groups.iter_mut().find(|g| g.id == id)) {
                    g.members.push(param);
                }
            }
        }
    }

    /// Moves control `param` into node `node`'s control panel (out of the bar and any group).
    pub fn home_param(&mut self, param: ParamId, node: NodeId) {
        if self.node(node).is_none() {
            return;
        }
        self.ungroup_param(param);
        if let Some(p) = self.param_mut(param) {
            p.home = Some(node);
        }
    }

    /// The text control called `name`.
    pub fn text_param(&self, name: &str) -> Option<&Param> {
        self.params.iter().find(|p| p.kind == ControlKind::Text && p.name == name)
    }

    pub fn modulator(&self, id: NodeId) -> Option<&Modulator> {
        self.modulators.iter().find(|m| m.id == id)
    }

    pub fn modulator_mut(&mut self, id: NodeId) -> Option<&mut Modulator> {
        self.modulators.iter_mut().find(|m| m.id == id)
    }

    pub fn add_modulator(&mut self, kind: ModKind, pos: [f32; 2]) -> NodeId {
        let id = self.next_id;
        self.next_id += 1;
        let base = kind.base_name();
        let name = (1..)
            .map(|i| format!("{base}{i}"))
            .find(|n| self.modulators.iter().all(|m| &m.name != n))
            .unwrap();
        let mut kind = kind;
        if let ModKind::Script(s) = &mut kind {
            if s.file.as_os_str().is_empty() {
                // Named after the modulator, unless another script already uses that file.
                s.file = (0..)
                    .map(|i| PathBuf::from(SCRIPT_DIR).join(if i == 0 { format!("{name}.glsl") } else { format!("{name}_{i}.glsl") }))
                    .find(|f| !self.modulators.iter().any(|m| matches!(&m.kind, ModKind::Script(o) if &o.file == f)))
                    .unwrap();
            }
        }
        self.modulators.push(Modulator::new(id, name, pos, kind));
        id
    }

    /// A Script modulator named after `name` (unique), with its file in `scripts/`.
    pub fn add_script(&mut self, name: &str, source: &str, pos: [f32; 2]) -> NodeId {
        let base = name.trim_end_matches(char::is_numeric);
        let base = if base.is_empty() { "script" } else { base };
        let name = (1..)
            .map(|i| format!("{base}{i}"))
            .find(|n| self.modulators.iter().all(|m| &m.name != n))
            .unwrap();
        let file = self.free_script_file(&name);
        let id = self.add_modulator(ModKind::Script(crate::modulation::Script::new(file, source)), pos);
        self.modulator_mut(id).unwrap().name = name;
        id
    }

    /// `scripts/<name>.glsl`, or `<name>_N` if another script already uses that file.
    pub fn free_script_file(&self, name: &str) -> PathBuf {
        (0..)
            .map(|i| PathBuf::from(SCRIPT_DIR).join(if i == 0 { format!("{name}.glsl") } else { format!("{name}_{i}.glsl") }))
            .find(|f| !self.modulators.iter().any(|m| matches!(&m.kind, ModKind::Script(o) if &o.file == f)))
            .unwrap()
    }

    /// Removes a modulator and every route from it.
    pub fn remove_modulator(&mut self, id: NodeId) {
        self.modulators.retain(|m| m.id != id);
        for p in &mut self.params {
            p.mods.retain(|r| r.source != id);
        }
        for m in &mut self.modulators {
            m.mods.retain(|r| r.source != id);
        }
        self.prune_midi();
        self.prune_devices();
    }

    /// Routes output `output` of `source` into another modulator: its amount, a Notes
    /// modulator's next free input, or a script's next unrouted knob. Refuses duplicates and
    /// cycles.
    pub fn add_mod_route(&mut self, source: NodeId, target: NodeId, output: u8) -> Result<(), &'static str> {
        if crate::modulation::would_cycle(&self.modulators, &self.params, source, target) {
            return Err("that would make a modulator feed itself");
        }
        let from_script = matches!(self.modulator(source).map(|m| &m.kind), Some(ModKind::Script(_)));
        let m = self.modulator_mut(target).ok_or("no such modulator")?;
        if m.mods.iter().any(|r| r.source == source && r.output == output) {
            return Err("already routed");
        }
        let free = |n: usize, m: &crate::modulation::Modulator| (0..n).find(|a| !m.mods.iter().any(|r| r.axis == *a));
        let (axis, depth) = match &mut m.kind {
            // A script into fresh Notes: play its hits (it's routed as the gate).
            ModKind::Notes(n) if from_script && m.mods.is_empty() => {
                n.timing = crate::notes::Timing::Hits;
                (1, 1.0)
            }
            // Notes take their first free input (pitch, gate, velocity, length) at full depth.
            ModKind::Notes(_) => (free(4, m).unwrap_or(0), 1.0),
            ModKind::Script(s) => {
                let n = s.interface().0.len();
                if n == 0 {
                    return Err("that script has no uniforms to drive");
                }
                (free(n, m).unwrap_or(0), 0.5)
            }
            _ => (0, 0.5),
        };
        m.mods.push(ModRoute { source, depth, axis, output });
        Ok(())
    }

    /// Routes output `output` of `source` into `param`, or returns false if it already is
    /// (on that axis).
    pub fn add_route(&mut self, source: NodeId, param: ParamId, axis: usize, output: u8) -> bool {
        // A Julia reading this control as its c can't be modulated by its own output.
        let julias = crate::modulation::julias_reading(&self.modulators, param);
        if julias.iter().any(|j| crate::modulation::would_cycle(&self.modulators, &self.params, source, *j)) {
            return false;
        }
        let Some(p) = self.param_mut(param) else { return false };
        if p.mods.iter().any(|r| r.source == source && r.axis == axis && r.output == output) {
            return false;
        }
        p.mods.push(ModRoute { source, depth: 0.5, axis, output });
        true
    }

    pub fn remove_node(&mut self, id: NodeId) {
        for p in &mut self.params {
            if let Scope::Nodes(ids) = &mut p.scope {
                ids.retain(|n| *n != id);
            }
            // Controls in its panel go back to the bar.
            if p.home == Some(id) {
                p.home = None;
            }
        }
        self.nodes.retain(|n| n.id != id);
        self.prune_midi();
        self.prune_devices();
        for m in &mut self.modulators {
            if let ModKind::Probe(p) = &mut m.kind {
                if p.node == Some(id) {
                    p.node = None;
                }
            }
        }
        for node in &mut self.nodes {
            for input in &mut node.inputs {
                if *input == Some(id) {
                    *input = None;
                }
            }
        }
    }

    /// Wiring a cycle is allowed: the renderer resolves back-edges to the previous frame,
    /// which is how feedback loops are built.
    pub fn connect(&mut self, from: NodeId, to: NodeId, port: usize) {
        if port < MAX_INPUTS && self.node(from).is_some() {
            if let Some(node) = self.node_mut(to) {
                node.inputs[port] = Some(from);
            }
        }
    }

    pub fn disconnect(&mut self, to: NodeId, port: usize) -> Option<NodeId> {
        self.node_mut(to).and_then(|n| n.inputs.get_mut(port)?.take())
    }

    pub(crate) fn unique_name(&self, base: &str) -> String {
        (1..)
            .map(|i| format!("{base}{i}"))
            .find(|name| self.nodes.iter().all(|n| &n.name != name))
            .unwrap()
    }

    pub fn load(dir: &Path) -> Result<Self> {
        let json = std::fs::read_to_string(dir.join(PROJECT_FILE))?;
        let mut graph: Graph = serde_json::from_str(&json).context("parsing project.json")?;
        let audio_params: Vec<ParamId> =
            graph.params.iter().filter(|p| p.band.is_some()).map(|p| p.id).collect();
        for id in audio_params {
            graph.migrate_audio_param(id);
        }
        for node in &mut graph.nodes {
            let path = dir.join(&node.shader);
            node.source = Arc::new(
                std::fs::read_to_string(&path)
                    .with_context(|| format!("reading {}", path.display()))?,
            );
            node.rev = 1;
        }
        for m in &mut graph.modulators {
            if let ModKind::Script(s) = &mut m.kind {
                let path = dir.join(&s.file);
                let source = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
                s.set_source(source);
                s.dirty = false;
            }
        }
        Ok(graph)
    }

    /// Writes the graph and every dirty shader file.
    pub fn save(&mut self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir.join(SHADER_DIR))?;
        for node in &mut self.nodes {
            if node.dirty || !dir.join(&node.shader).exists() {
                std::fs::write(dir.join(&node.shader), node.source.as_bytes())?;
                node.dirty = false;
            }
        }
        for m in &mut self.modulators {
            if let ModKind::Script(s) = &mut m.kind {
                let path = dir.join(&s.file);
                if s.dirty || !path.exists() {
                    if let Some(parent) = path.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::write(&path, s.source.as_bytes())?;
                    s.dirty = false;
                }
            }
        }
        std::fs::write(dir.join(PROJECT_FILE), serde_json::to_string_pretty(self)?)?;
        Ok(())
    }

    /// A small starter network: generator -> effect, plus a self-feedback node.
    pub fn starter() -> Self {
        let mut g = Graph {
            resolution: [1280, 720],
            ..Default::default()
        };
        let gen_id = g.add_node("plasma", [40.0, 60.0], crate::shaders::PLASMA);
        let fx = g.add_node("chroma", [320.0, 60.0], crate::shaders::CHROMA);
        let fb = g.add_node("feedback", [600.0, 60.0], crate::shaders::FEEDBACK);
        g.connect(gen_id, fx, 0);
        g.connect(fx, fb, 0);
        g.connect(fb, fb, 1);

        let mut param = |kind, name: &str, value: [f32; 2], range: [f32; 2], scope: Scope| {
            let id = g.add_param(kind, scope);
            let p = g.param_mut(id).unwrap();
            p.name = name.into();
            p.value = value;
            p.default = value;
            [p.min, p.max] = range;
        };
        param(ControlKind::Knob, "speed", [1.0, 0.0], [0.0, 3.0], Scope::All);
        param(ControlKind::Slider, "aberration", [0.012, 0.0], [0.0, 0.06], Scope::Nodes(vec![fx]));
        param(ControlKind::Button, "flash", [0.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![fx]));
        param(ControlKind::Slider, "decay", [0.975, 0.0], [0.9, 1.0], Scope::Nodes(vec![fb]));
        param(ControlKind::XyPad, "drift", [0.0, 0.0], [-1.0, 1.0], Scope::Nodes(vec![fb]));
        param(ControlKind::Toggle, "freeze", [0.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![fb]));

        // A slow LFO breathing the aberration, to show modulation off from the start.
        let lfo = g.add_modulator(ModKind::new(0), [320.0, 250.0]);
        if let Some(id) = g.params.iter().find(|p| p.name == "aberration").map(|p| p.id) {
            g.add_route(lfo, id, 0, 0);
        }
        g
    }

    /// Ids in render order. Inputs come first where possible; edges that close a cycle are
    /// left pointing "backwards" and read the previous frame.
    pub fn render_order(&self) -> Vec<NodeId> {
        let index: HashMap<NodeId, &Node> = self.nodes.iter().map(|n| (n.id, n)).collect();
        let mut order = Vec::with_capacity(self.nodes.len());
        let mut state: HashMap<NodeId, bool> = HashMap::new(); // false = visiting, true = done
        fn visit(
            id: NodeId,
            index: &HashMap<NodeId, &Node>,
            state: &mut HashMap<NodeId, bool>,
            order: &mut Vec<NodeId>,
        ) {
            if state.contains_key(&id) {
                return;
            }
            state.insert(id, false);
            // A World node's LED strips and screens show other nodes: those come first.
            let sources = index[&id].world.as_ref().map(|w| w.sources()).unwrap_or_default();
            for input in index[&id].inputs.iter().flatten().chain(sources.iter()) {
                if index.contains_key(input) {
                    visit(*input, index, state, order);
                }
            }
            state.insert(id, true);
            order.push(id);
        }
        for node in &self.nodes {
            visit(node.id, &index, &mut state, &mut order);
        }
        order
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicating_a_node_copies_code_inputs_and_shared_controls() {
        let mut g = Graph::default();
        let src = g.add_node("glsl", [0.0, 0.0], "void mainImage(out vec4 c, vec2 p) { c = texture(iChannel0, p); }");
        let a = g.add_node("pic", [100.0, 0.0], "// pic
uniform float k;");
        g.connect(src, a, 0);
        g.connect(a, a, 1);
        let k = g.add_param(ControlKind::Knob, Scope::Nodes(vec![a]));
        let other = g.add_param(ControlKind::Knob, Scope::Nodes(vec![src]));
        let b = g.duplicate_node(a, View::All, [300.0, 50.0]).unwrap();
        let (na, nb) = (g.node(a).unwrap().clone(), g.node(b).unwrap().clone());
        assert_eq!(nb.name, "pic2");
        assert_eq!(nb.shader, PathBuf::from(SHADER_DIR).join("pic2.glsl"));
        assert_eq!(nb.source, na.source);
        assert!(nb.dirty);
        assert_eq!(nb.pos, [300.0, 50.0]);
        // Same input, and its own feedback loop rather than the original's.
        assert_eq!(nb.inputs[0], Some(src));
        assert_eq!(nb.inputs[1], Some(b));
        assert!(matches!(&g.param(k).unwrap().scope, Scope::Nodes(ids) if ids == &vec![a, b]));
        assert!(matches!(&g.param(other).unwrap().scope, Scope::Nodes(ids) if ids == &vec![src]));
        assert!(g.duplicate_node(999, View::All, [0.0, 0.0]).is_none());
    }

    #[test]
    fn cc_sends_encode_values_and_find_free_ccs() {
        let coarse = CcSend { port: "loop".into(), channel: 2, cc: 20, fine: false };
        assert_eq!(coarse.messages(&[0.5]), vec![[0xb2, 20, 64]]);
        let fine = CcSend { fine: true, ..coarse.clone() };
        // 0.5 of 16383 is 8192: MSB 64, LSB 0, on 20 and 52.
        assert_eq!(fine.messages(&[0.5, 1.0]), vec![[0xb2, 20, 64], [0xb2, 52, 0], [0xb2, 21, 127], [0xb2, 53, 127]]);
        assert_eq!(fine.ccs(2), vec![20, 21, 52, 53]);

        let mut g = Graph::default();
        let xy = g.add_param(ControlKind::XyPad, Scope::All);
        g.param_mut(xy).unwrap().send = Some(CcSend { port: "loop".into(), channel: 0, cc: 20, fine: false });
        // The pad takes 20 and 21; other channels and ports are free.
        assert_eq!(g.free_cc("loop", 0, 1, false), Some(22));
        assert_eq!(g.free_cc("loop", 1, 1, false), Some(20));
        assert_eq!(g.free_cc("other", 0, 1, false), Some(20));
        // 14-bit stays below 32 so its fine half fits.
        g.param_mut(xy).unwrap().send.as_mut().unwrap().cc = 30;
        assert_eq!(g.free_cc("loop", 0, 2, true), Some(20));
        g.param_mut(xy).unwrap().send.as_mut().unwrap().cc = 20;
        assert_eq!(g.free_cc("loop", 0, 2, true), Some(22));
    }

    #[test]
    fn controls_group_reorder_and_move_into_nodes() {
        let mut g = Graph::default();
        let n = g.add_node("n", [0.0, 0.0], "");
        let [a, b, c, d] = [0; 4].map(|_| g.add_param(ControlKind::Knob, Scope::All));
        // Grouped in bar order, whatever order they were picked in.
        let grp = g.group_params(&[c, a]);
        assert_eq!(g.groups[0].members, vec![a, c]);
        assert_eq!(g.groups[0].name, "group 1");
        // Dropped before a grouped control: joins that group there.
        g.move_param(d, Some(c), None);
        assert_eq!(g.groups[0].members, vec![a, d, c]);
        assert_eq!(g.params.iter().map(|p| p.id).collect::<Vec<_>>(), vec![a, b, d, c]);
        // Dropped on the bar: out of the group, to the end.
        g.move_param(a, None, None);
        assert_eq!(g.groups[0].members, vec![d, c]);
        assert_eq!(g.params.last().unwrap().id, a);
        // Dropped on the group: its end.
        g.move_param(b, None, Some(grp));
        assert_eq!(g.groups[0].members, vec![d, c, b]);
        // Into a node's panel: out of the group; deleting the node sends it back.
        g.home_param(c, n);
        assert_eq!(g.param(c).unwrap().home, Some(n));
        assert_eq!(g.groups[0].members, vec![d, b]);
        g.remove_node(n);
        assert_eq!(g.param(c).unwrap().home, None);
        // A group emptied by deletes goes.
        g.remove_param(d);
        g.remove_param(b);
        assert!(g.groups.is_empty());
    }

    fn knob(g: &mut Graph, name: &str, value: f32, range: [f32; 2], scope: Scope) -> ParamId {
        let id = g.add_param(ControlKind::Knob, scope);
        let p = g.param_mut(id).unwrap();
        p.name = name.into();
        (p.value, p.default, p.min, p.max) = ([value, 0.0], [value, 0.0], range[0], range[1]);
        id
    }

    #[test]
    fn knobs_combine_into_an_xy_pad() {
        let mut g = Graph::default();
        let n = g.add_node("a", [0.0, 0.0], "void mainImage(out vec4 c, vec2 p) { c = vec4(speed, speedy, v.size, size); }");
        let lfo = g.add_modulator(ModKind::new(0), [0.0, 0.0]);
        let speed = knob(&mut g, "speed", 0.5, [0.0, 1.0], Scope::Nodes(vec![n]));
        let size = knob(&mut g, "size", 3.0, [2.0, 4.0], Scope::Nodes(vec![n]));
        let other = knob(&mut g, "other", 0.1, [0.0, 1.0], Scope::All);
        g.param_mut(size).unwrap().mods.push(ModRoute::new(lfo, 0.5, 0));
        g.midi.add(crate::mapping::Mapping {
            id: 0,
            device: "d".into(),
            any_device: true,
            channel: 0,
            source: crate::mapping::Source::Cc(1),
            target: crate::mapping::Target::Param { id: size, axis: 0 },
            mode: crate::mapping::Mode::Absolute,
            steps: 128,
            range: [0.0, 1.0],
            takeover: crate::mapping::Takeover::Jump,
            velocity: false,
            led: None,
        });
        let pad = g.combine_xy(speed, size).unwrap();
        let p = g.param(pad).unwrap();
        assert_eq!((p.kind, p.name.as_str()), (ControlKind::XyPad, "speed_size"));
        // Different ranges: a 0..1 pad, read back through mix().
        assert_eq!((p.min, p.max, p.value), (0.0, 1.0, [0.5, 0.5]));
        assert_eq!(p.mods[0].axis, 1);
        assert_eq!(
            *g.node(n).unwrap().source,
            "void mainImage(out vec4 c, vec2 p) { c = vec4(mix(0.0, 1.0, speed_size.x), speedy, v.size, mix(2.0, 4.0, speed_size.y)); }"
        );
        assert_eq!(g.midi.mappings[0].target, crate::mapping::Target::Param { id: pad, axis: 1 });
        assert_eq!(g.params.iter().map(|p| p.id).collect::<Vec<_>>(), vec![pad, other]);
        assert!(g.combine_xy(pad, other).is_err(), "pads don't combine");
    }

    #[test]
    fn controls_drive_script_knobs() {
        let mut g = Graph::default();
        let s = crate::modulation::Script::new(
            std::path::PathBuf::new(),
            "uniform float rate; // 2..4 = 3
out float y;
void update(float dt) { y = rate; }
",
        );
        let m = g.add_modulator(ModKind::Script(s), [0.0, 0.0]);
        let k = knob(&mut g, "rate", 0.75, [0.0, 1.0], Scope::Nodes(Vec::new()));
        g.param_mut(k).unwrap().scripts.push(ScriptBinding { script: m, uniform: "rate".into(), axis: 0 });
        g.sync_script_knobs();
        let value = |g: &Graph| {
            let ModKind::Script(s) = &g.modulator(m).unwrap().kind else { unreachable!() };
            s.value(&s.interface().0[0])
        };
        assert_eq!(value(&g), 3.5);
        // Moving the knob on the script's card moves the control.
        g.script_knob_moved(m, "rate", 2.5);
        assert_eq!(g.param(k).unwrap().value[0], 0.25);
    }

    #[test]
    fn views_keep_their_own_layout() {
        let mut g = Graph::starter();
        let id = g.nodes[0].id;
        let all = g.nodes[0].pos;
        g.node_mut(id).unwrap().set_pos_in(View::Visual, [500.0, 7.0]);
        let json = serde_json::to_string(&g).unwrap();
        let g: Graph = serde_json::from_str(&json).unwrap();
        let n = g.node(id).unwrap();
        assert_eq!(n.pos_in(View::All), all);
        assert_eq!(n.pos_in(View::Visual), [500.0, 7.0]);
        assert_eq!(n.pos_in(View::Audio), all, "unmoved in AUDIO: falls back to ALL");
    }

    /// Projects saved before modulators existed stored audio bands on the param itself.
    #[test]
    fn old_audio_band_params_load_as_band_modulators() {
        let dir = std::env::temp_dir().join(format!("feedback-migrate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut g = Graph::starter();
        g.modulators.clear();
        for p in &mut g.params {
            p.mods.clear();
        }
        g.save(&dir).unwrap();
        let path = dir.join(PROJECT_FILE);
        let mut json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        json["modulators"] = serde_json::json!([]);
        json["params"].as_array_mut().unwrap().push(serde_json::json!({
            "id": 99, "name": "bass", "kind": "Audio", "value": [0.3, 0.0], "default": [0.0, 0.0],
            "min": 0.0, "max": 2.0, "scope": "All",
            "band": { "low_hz": 20.0, "high_hz": 150.0, "gain": 1.0, "smoothing": 0.85 }
        }));
        std::fs::write(&path, json.to_string()).unwrap();

        let g = Graph::load(&dir).unwrap();
        let p = g.param(99).unwrap();
        assert_eq!(p.kind, ControlKind::Slider);
        assert_eq!(p.value, [0.0, 0.0], "base sits at min; the band drives it up to max");
        assert_eq!(p.mods.len(), 1);
        assert_eq!(p.mods[0].depth, 1.0);
        let m = g.modulator(p.mods[0].source).unwrap();
        assert_eq!(m.name, "bass");
        assert!(matches!(m.kind, ModKind::AudioBand(b) if b.high_hz == 150.0));
        // Saving no longer writes the band onto the param.
        let mut g = g;
        g.save(&dir).unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains("\"band\""));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
