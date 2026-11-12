//! The transport clock and modulators.
//!
//! Every modulator is a pure function of the transport position (plus, for audio bands, the
//! current band level). The render thread evaluates them once per frame from its own clock,
//! export evaluates them from the exact frame time, and the UI evaluates them to draw their
//! plots, so all three agree without exchanging values. Script modulators (ADR-56) are the
//! exception: they have state, so they run in one place (the audio program) and their outputs
//! are handed to everything else, like measured levels.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::audio::Band;
use crate::graph::{NodeId, Param, View};

/// Tempo and meter, saved with the project.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Tempo {
    pub bpm: f64,
    pub beats_per_bar: u32,
}

impl Default for Tempo {
    fn default() -> Self {
        Self { bpm: 120.0, beats_per_bar: 4 }
    }
}

pub const MIN_BPM: f64 = 20.0;
pub const MAX_BPM: f64 = 400.0;

/// Where the transport is.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Clock {
    /// Beats since the last restart, fractional.
    pub beat: f64,
    /// Seconds of play time since the last restart (`iTime`).
    pub seconds: f64,
}

impl Clock {
    /// The clock at another beat position, assuming a steady tempo.
    pub fn at_beat(self, beat: f64, bpm: f64) -> Clock {
        Clock { beat, seconds: self.seconds + (beat - self.beat) * 60.0 / bpm.max(1.0) }
    }

    /// `bar.beat.sixteenth`, counted from 1 like a DAW.
    pub fn position(self, beats_per_bar: u32) -> String {
        let beat = self.beat.max(0.0);
        let per_bar = beats_per_bar.max(1) as f64;
        let bar = (beat / per_bar).floor() as u64 + 1;
        let in_bar = (beat % per_bar).floor() as u64 + 1;
        let sixteenth = (beat.fract() * 4.0).floor() as u64 + 1;
        format!("{bar}.{in_bar}.{sixteenth}")
    }
}

/// How fast a periodic modulator runs.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub enum Rate {
    /// One cycle every N beats.
    Beats(f32),
    /// Free-running, in cycles per second.
    Hz(f32),
}

/// Synced rates offered when dragging, in beats.
pub const SYNC_RATES: [f32; 11] = [0.125, 0.25, 0.5, 1.0, 2.0, 4.0, 8.0, 16.0, 32.0, 64.0, 128.0];

impl Rate {
    pub fn cycles(self, clock: Clock) -> f64 {
        match self {
            Rate::Beats(b) => clock.beat / b.max(1e-3) as f64,
            Rate::Hz(hz) => clock.seconds * hz as f64,
        }
    }

    pub fn label(self, beats_per_bar: u32) -> String {
        match self {
            Rate::Beats(b) => beats_label(b, beats_per_bar),
            Rate::Hz(hz) if hz < 1.0 => format!("{hz:.2} Hz"),
            Rate::Hz(hz) => format!("{hz:.1} Hz"),
        }
    }

    /// Switches between synced and free, keeping roughly the same speed.
    pub fn toggled(self, bpm: f64) -> Rate {
        match self {
            Rate::Beats(b) => Rate::Hz((bpm as f32 / 60.0 / b).clamp(0.01, 40.0)),
            Rate::Hz(hz) => Rate::Beats(nearest_sync(bpm as f32 / 60.0 / hz.max(0.01))),
        }
    }
}

/// A length in beats as a musician would say it: note values below a bar, bars above.
pub fn beats_label(beats: f32, beats_per_bar: u32) -> String {
    let per_bar = beats_per_bar.max(1) as f32;
    if beats >= per_bar && (beats / per_bar).fract() == 0.0 {
        let bars = beats / per_bar;
        return if bars == 1.0 { "1 bar".into() } else { format!("{bars} bars") };
    }
    // A beat is a quarter note.
    let denom = 4.0 / beats;
    if denom >= 1.0 && denom.fract() == 0.0 {
        format!("1/{denom}")
    } else {
        format!("{beats} beats")
    }
}

pub fn nearest_sync(beats: f32) -> f32 {
    *SYNC_RATES
        .iter()
        .min_by(|a, b| (a.ln() - beats.ln()).abs().total_cmp(&(b.ln() - beats.ln()).abs()))
        .unwrap()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Shape {
    Sine,
    Triangle,
    /// Ramp up.
    Saw,
    /// Ramp down.
    Ramp,
    Square,
}

impl Shape {
    pub const ALL: [Shape; 5] = [Shape::Sine, Shape::Triangle, Shape::Saw, Shape::Ramp, Shape::Square];

    pub fn label(self) -> &'static str {
        match self {
            Shape::Sine => "sine",
            Shape::Triangle => "tri",
            Shape::Saw => "saw",
            Shape::Ramp => "ramp",
            Shape::Square => "square",
        }
    }

    /// 0..1 over one cycle; every shape starts its cycle at (or rising from) 0.
    fn at(self, x: f64) -> f32 {
        let x = x.rem_euclid(1.0) as f32;
        match self {
            Shape::Sine => 0.5 - 0.5 * (std::f32::consts::TAU * x).cos(),
            Shape::Triangle => 1.0 - (2.0 * x - 1.0).abs(),
            Shape::Saw => x,
            Shape::Ramp => 1.0 - x,
            Shape::Square => if x < 0.5 { 1.0 } else { 0.0 },
        }
    }
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Lfo {
    pub shape: Shape,
    pub rate: Rate,
    /// Offset into the cycle, 0..1.
    pub phase: f32,
    pub bipolar: bool,
}

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub enum Trigger {
    /// Fired by hand (the node's FIRE button; MIDI later).
    Manual,
    /// Retriggers every N beats.
    Every(f32),
    /// Fires when a button or toggle control turns on (by mouse, or MIDI later).
    Control(crate::graph::ParamId),
}

/// ADSR with a fixed gate length. All times are in beats, so envelopes follow the tempo.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Envelope {
    pub trigger: Trigger,
    pub attack: f32,
    pub decay: f32,
    pub sustain: f32,
    /// How long the gate stays open after a trigger.
    pub hold: f32,
    pub release: f32,
}

impl Envelope {
    /// Level `t` beats after a trigger.
    pub fn level(&self, t: f64) -> f32 {
        if t < 0.0 {
            return 0.0;
        }
        let t = t as f32;
        let gated = |t: f32| {
            if t < self.attack {
                t / self.attack.max(1e-6)
            } else if t < self.attack + self.decay {
                1.0 - (1.0 - self.sustain) * (t - self.attack) / self.decay.max(1e-6)
            } else {
                self.sustain
            }
        };
        if t < self.hold {
            gated(t)
        } else {
            // Release from wherever the gate closed, even mid-attack.
            let from = gated(self.hold);
            let r = (t - self.hold) / self.release.max(1e-6);
            (from * (1.0 - r)).max(0.0)
        }
    }

    /// Beats from trigger until the level is back at zero.
    pub fn length(&self) -> f32 {
        self.hold + self.release
    }
}

/// A step sequencer: one value per step, `rate` beats per step.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Steps {
    pub values: Vec<f32>,
    pub rate: f32,
    pub bipolar: bool,
}

/// Sample-and-hold noise, optionally glided between values.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Random {
    pub rate: Rate,
    /// 0 = hard steps, 1 = glide across the whole step.
    pub smooth: f32,
    pub bipolar: bool,
}

/// What a Julia modulator reports about the Julia set for its `c` (see `crate::julia`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum JuliaFeature {
    /// 1 while the set is connected (c is in the Mandelbrot set), 0 while it is dust.
    Connected,
    /// How close the set is to breaking apart: 1 when connected, high near the boundary.
    Tension,
    /// The period of the cycle the critical orbit settles into, as period / 16 (0 if none).
    Period,
    /// The orbit stepped along the beat: the angle of zₖ (0..1), a melody.
    OrbitAngle,
    /// The orbit stepped along the beat: |zₖ| (escape radius = 1).
    OrbitRadius,
    /// The orbit stepped along the beat: 1 while zₖ is still bounded, 0 once it has escaped
    /// (until the orbit restarts), a rhythm.
    OrbitAlive,
    /// The real part of zₖ, mapped from -2..2 to 0..1.
    OrbitX,
    /// The imaginary part of zₖ, mapped from -2..2 to 0..1.
    OrbitY,
}

impl JuliaFeature {
    pub const ALL: [JuliaFeature; 8] = [
        JuliaFeature::Connected,
        JuliaFeature::Tension,
        JuliaFeature::Period,
        JuliaFeature::OrbitAngle,
        JuliaFeature::OrbitRadius,
        JuliaFeature::OrbitAlive,
        JuliaFeature::OrbitX,
        JuliaFeature::OrbitY,
    ];

    pub fn label(self) -> &'static str {
        match self {
            JuliaFeature::Connected => "connected",
            JuliaFeature::Tension => "tension",
            JuliaFeature::Period => "period",
            JuliaFeature::OrbitAngle => "orbit angle",
            JuliaFeature::OrbitRadius => "orbit radius",
            JuliaFeature::OrbitAlive => "orbit alive",
            JuliaFeature::OrbitX => "orbit x",
            JuliaFeature::OrbitY => "orbit y",
        }
    }

    pub fn steps_orbit(self) -> bool {
        matches!(
            self,
            JuliaFeature::OrbitAngle
                | JuliaFeature::OrbitRadius
                | JuliaFeature::OrbitAlive
                | JuliaFeature::OrbitX
                | JuliaFeature::OrbitY
        )
    }
}

/// Features of the Julia set z² + c. `c` comes from an XY pad control, so it can be the same
/// control the fractal's shader reads: picture and sound follow one value.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Julia {
    pub feature: JuliaFeature,
    /// The XY pad holding c (its modulated value, in its own units). `None` uses `c`.
    #[serde(default)]
    pub control: Option<crate::graph::ParamId>,
    pub c: [f32; 2],
    /// Orbit features: beats per orbit step.
    pub rate: f32,
    /// Orbit features: steps before the orbit restarts from z₀ = 0.
    pub length: u32,
    /// Orbit features: when the orbit settles into a cycle, play that cycle (its period sets
    /// the pattern length) instead of the first `length` steps (ADR-55).
    #[serde(default)]
    pub follow_period: bool,
}

impl Julia {
    /// The orbit's pattern for constant `c`: (first step, steps). The first `length` steps
    /// from z₁ = c, or, when following the period and the orbit settles, one turn of its cycle.
    pub fn pattern(&self, c: [f32; 2]) -> (u32, u32) {
        if self.follow_period {
            if let Some(p) = crate::julia::period(c) {
                return (crate::julia::SETTLE, p);
            }
        }
        (1, self.length.max(1))
    }

    /// The orbit step at `beat` for constant `c` (z₁ = c is step 1).
    pub fn step_at(&self, c: [f32; 2], beat: f64) -> u32 {
        let (first, len) = self.pattern(c);
        let i = (beat / self.rate.max(1e-3) as f64).floor() as i64;
        first + i.rem_euclid(len as i64) as u32
    }

    /// The feature's value (0..1) for constant `c` at `beat`.
    pub fn value(&self, c: [f32; 2], beat: f64) -> f32 {
        use crate::julia;
        let orbit = || julia::orbit_point(c, self.step_at(c, beat));
        let unit = |v: f32| (v / 4.0 + 0.5).clamp(0.0, 1.0);
        match self.feature {
            JuliaFeature::Connected => julia::connected(c) as u8 as f32,
            JuliaFeature::Tension => julia::tension(c),
            JuliaFeature::Period => julia::period(c).map_or(0.0, |p| p as f32 / julia::MAX_PERIOD as f32),
            JuliaFeature::OrbitAngle => julia::angle01(orbit().0),
            JuliaFeature::OrbitRadius => julia::radius01(orbit().0),
            JuliaFeature::OrbitAlive => orbit().1 as u8 as f32,
            JuliaFeature::OrbitX => unit(orbit().0[0]),
            JuliaFeature::OrbitY => unit(orbit().0[1]),
        }
    }
}

/// What a probe measures in a node's image.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub enum ProbeFeature {
    Brightness,
    Red,
    Green,
    Blue,
    /// Fraction of the image brighter than half.
    Coverage,
    /// Spread of brightness (standard deviation, scaled).
    Contrast,
    /// How much the image changed since the previous frame.
    Motion,
    /// Brightness-weighted centre, 0 = left.
    CenterX,
    /// Brightness-weighted centre, 0 = bottom.
    CenterY,
    /// A value the node's shader writes in `mainOutputs` (0..3 = x, y, z, w).
    Output(u8),
}

impl ProbeFeature {
    pub const ALL: [ProbeFeature; 13] = [
        ProbeFeature::Brightness,
        ProbeFeature::Red,
        ProbeFeature::Green,
        ProbeFeature::Blue,
        ProbeFeature::Coverage,
        ProbeFeature::Contrast,
        ProbeFeature::Motion,
        ProbeFeature::CenterX,
        ProbeFeature::CenterY,
        ProbeFeature::Output(0),
        ProbeFeature::Output(1),
        ProbeFeature::Output(2),
        ProbeFeature::Output(3),
    ];

    pub fn label(self) -> String {
        match self {
            ProbeFeature::Brightness => "brightness".into(),
            ProbeFeature::Red => "red".into(),
            ProbeFeature::Green => "green".into(),
            ProbeFeature::Blue => "blue".into(),
            ProbeFeature::Coverage => "coverage".into(),
            ProbeFeature::Contrast => "contrast".into(),
            ProbeFeature::Motion => "motion".into(),
            ProbeFeature::CenterX => "centre x".into(),
            ProbeFeature::CenterY => "centre y".into(),
            ProbeFeature::Output(i) => format!("output {}", ["x", "y", "z", "w"][i.min(3) as usize]),
        }
    }
}

/// Reads a number out of a node's rendered image (or its shader's outputs), measured by the
/// render thread a frame or two after the image is drawn (ADR-53).
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Probe {
    pub node: Option<NodeId>,
    pub feature: ProbeFeature,
    /// Per-frame smoothing, 0 = none.
    pub smoothing: f32,
    /// Measured value range mapped onto 0..1 (shader outputs can be anything).
    #[serde(default = "unit_range")]
    pub range: [f32; 2],
}

fn unit_range() -> [f32; 2] {
    [0.0, 1.0]
}

/// A script's compiled code, or why it doesn't compile (`None` until compiled).
#[derive(Clone, Default, Debug)]
pub struct ScriptCode(pub Option<Result<Arc<crate::script::Compiled>, String>>);

impl PartialEq for ScriptCode {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(Ok(a)), Some(Ok(b))) => Arc::ptr_eq(a, b),
            (Some(Err(a)), Some(Err(b))) => a == b,
            (None, None) => true,
            _ => false,
        }
    }
}

/// A script modulator (ADR-56): a program in the project's `scripts` folder, written in a
/// subset of GLSL, with its own state, knobs (uniforms) and outputs. See `crate::script`.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Script {
    /// File relative to the project directory.
    pub file: PathBuf,
    /// Knob values by uniform name, so they survive edits to the file.
    #[serde(default)]
    pub values: Vec<(String, f32)>,
    #[serde(skip)]
    pub source: Arc<String>,
    #[serde(skip)]
    pub code: ScriptCode,
    /// Unsaved edits since the file was last written.
    #[serde(skip)]
    pub dirty: bool,
    /// Bumped to start the script over from `init()`.
    #[serde(skip)]
    pub generation: u32,
}

impl Script {
    pub fn new(file: PathBuf, source: &str) -> Self {
        let mut s = Script { file, values: Vec::new(), source: Arc::new(String::new()), code: ScriptCode(None), dirty: false, generation: 0 };
        s.set_source(source.to_string());
        s
    }

    /// Replaces the source and recompiles it.
    pub fn set_source(&mut self, source: String) {
        if *self.source == source && self.code.0.is_some() {
            return;
        }
        self.code = ScriptCode(Some(crate::script::compile(&source).map(Arc::new)));
        self.source = Arc::new(source);
        self.dirty = true;
    }

    pub fn compiled(&self) -> Option<&Arc<crate::script::Compiled>> {
        self.code.0.as_ref()?.as_ref().ok()
    }

    pub fn error(&self) -> Option<&str> {
        self.code.0.as_ref()?.as_ref().err().map(String::as_str)
    }

    /// The knobs and outputs: from the compiled code, or read from the source while it has
    /// errors (so routes keep their labels).
    pub fn interface(&self) -> (Vec<crate::script::Uniform>, Vec<String>) {
        match self.compiled() {
            Some(c) => (c.uniforms.clone(), c.outputs.clone()),
            None => crate::script::interface(&self.source).unwrap_or_default(),
        }
    }

    /// A knob's value: as set, or the uniform's default.
    pub fn value(&self, u: &crate::script::Uniform) -> f32 {
        self.values.iter().find(|(n, _)| *n == u.name).map_or(u.default, |(_, v)| v.clamp(u.min, u.max))
    }

    pub fn set_value(&mut self, name: &str, v: f32) {
        match self.values.iter_mut().find(|(n, _)| n == name) {
            Some(slot) => slot.1 = v,
            None => self.values.push((name.to_string(), v)),
        }
    }
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum ModKind {
    Lfo(Lfo),
    Envelope(Envelope),
    Steps(Steps),
    Random(Random),
    /// Follows the level of a band of the audio input (computed outside, per frame).
    AudioBand(Band),
    Julia(Julia),
    /// Plays notes from its inputs (routes: pitch, gate, velocity, length); its output is the
    /// note envelope.
    Notes(crate::notes::Notes),
    /// Measured from a node's image (computed by the renderer, per frame).
    Probe(Probe),
    /// A program with state and named outputs (run by the audio program, ADR-56).
    Script(Script),
}

impl ModKind {
    pub const NAMES: [&str; 9] = ["LFO", "Envelope", "Steps", "Random", "Audio band", "Julia", "Notes", "Probe", "Script"];

    pub fn new(index: usize) -> ModKind {
        match index {
            0 => ModKind::Lfo(Lfo { shape: Shape::Sine, rate: Rate::Beats(4.0), phase: 0.0, bipolar: true }),
            1 => ModKind::Envelope(Envelope {
                trigger: Trigger::Every(4.0),
                attack: 0.02,
                decay: 0.5,
                sustain: 0.4,
                hold: 1.0,
                release: 1.0,
            }),
            2 => ModKind::Steps(Steps {
                values: vec![1.0, 0.0, 0.5, 0.0, 0.75, 0.0, 0.25, 0.5],
                rate: 0.5,
                bipolar: false,
            }),
            3 => ModKind::Random(Random { rate: Rate::Beats(1.0), smooth: 0.0, bipolar: false }),
            5 => ModKind::Julia(Julia {
                feature: JuliaFeature::OrbitAngle,
                control: None,
                c: [-0.12, 0.75],
                rate: 0.25,
                length: 16,
                follow_period: false,
            }),
            6 => ModKind::Notes(crate::notes::Notes::default()),
            7 => ModKind::Probe(Probe {
                node: None,
                feature: ProbeFeature::Brightness,
                smoothing: 0.5,
                range: unit_range(),
            }),
            // The file is named after the modulator when it's added to the graph.
            8 => ModKind::Script(Script::new(PathBuf::new(), crate::script::NEW_SCRIPT)),
            _ => ModKind::AudioBand(crate::audio::BAND_PRESETS[0].1),
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            ModKind::Lfo(_) => "LFO",
            ModKind::Envelope(_) => "Envelope",
            ModKind::Steps(_) => "Steps",
            ModKind::Random(_) => "Random",
            ModKind::AudioBand(_) => "Audio band",
            ModKind::Julia(_) => "Julia",
            ModKind::Notes(_) => "Notes",
            ModKind::Probe(_) => "Probe",
            ModKind::Script(_) => "Script",
        }
    }

    pub fn base_name(&self) -> &'static str {
        match self {
            ModKind::Lfo(_) => "lfo",
            ModKind::Envelope(_) => "env",
            ModKind::Steps(_) => "steps",
            ModKind::Random(_) => "rand",
            ModKind::AudioBand(_) => "band",
            ModKind::Julia(_) => "julia",
            ModKind::Notes(_) => "notes",
            ModKind::Probe(_) => "probe",
            ModKind::Script(_) => "script",
        }
    }

    pub fn bipolar(&self) -> bool {
        match self {
            ModKind::Lfo(l) => l.bipolar,
            ModKind::Steps(s) => s.bipolar,
            ModKind::Random(r) => r.bipolar,
            _ => false,
        }
    }
}

/// Values a modulator reads besides the clock.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Inputs {
    /// Measured level (audio band, probe).
    pub level: f32,
    /// Julia: the constant c.
    pub c: Option<[f32; 2]>,
    /// Notes: (pitch, gate, velocity, length) inputs, each `None` when nothing is routed to it.
    pub notes: [Option<f32>; 4],
}

/// A modulation source. Lives in the graph as a control-domain node.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Modulator {
    pub id: NodeId,
    pub name: String,
    /// Position in the ALL view; see `graph::pos_in`.
    pub pos: [f32; 2],
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub view_pos: HashMap<View, [f32; 2]>,
    pub kind: ModKind,
    /// Output gain, 0..1. Other modulators can be routed onto it.
    #[serde(default = "one")]
    pub amount: f32,
    /// Modulators driving `amount`.
    #[serde(default)]
    pub mods: Vec<ModRoute>,
    /// Audio band: follow this audio node instead of the audio card's source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<NodeId>,
    /// Audio band: follow this track in Live (a Feedback Bridge plugin instance) instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<u64>,
    /// Beat of the last manual trigger. Not saved: a performance event, not a setting.
    #[serde(skip)]
    pub fired_at: Option<f64>,
}

fn one() -> f32 {
    1.0
}

impl Modulator {
    pub fn new(id: NodeId, name: String, pos: [f32; 2], kind: ModKind) -> Self {
        Self { id, name, pos, view_pos: HashMap::new(), kind, amount: 1.0, mods: Vec::new(), source: None, live: None, fired_at: None }
    }

    pub fn pos_in(&self, view: View) -> [f32; 2] {
        crate::graph::pos_in(self.pos, &self.view_pos, view)
    }

    pub fn set_pos_in(&mut self, view: View, to: [f32; 2]) {
        crate::graph::set_pos_in(&mut self.pos, &mut self.view_pos, view, to);
    }

    /// Output at `clock`: -1..1 when bipolar, otherwise 0..1. `band_levels` holds the current
    /// 0..1 level of each measured modulator. Julia modulators use their own `c` and Notes
    /// modulators see no inputs; `modulator_outputs` supplies both properly.
    #[cfg(test)]
    pub fn value(&self, clock: Clock, band_levels: &HashMap<NodeId, f32>) -> f32 {
        let level = band_levels.get(&self.id).copied().unwrap_or(0.0);
        self.value_with(clock, Inputs { level, ..Default::default() })
    }

    /// `value` with everything it reads handed in directly (no allocation, no lookup: safe
    /// on the audio thread).
    pub fn value_with(&self, clock: Clock, inputs: Inputs) -> f32 {
        let unipolar = match &self.kind {
            ModKind::Lfo(l) => l.shape.at(l.rate.cycles(clock) + l.phase as f64),
            ModKind::Envelope(e) => {
                let since = match e.trigger {
                    Trigger::Every(n) => clock.beat.rem_euclid(n.max(1e-3) as f64),
                    Trigger::Manual | Trigger::Control(_) => match self.fired_at {
                        Some(at) => clock.beat - at,
                        None => return 0.0,
                    },
                };
                e.level(since)
            }
            ModKind::Steps(s) => {
                if s.values.is_empty() {
                    0.0
                } else {
                    let i = (clock.beat / s.rate.max(1e-3) as f64).floor() as i64;
                    s.values[i.rem_euclid(s.values.len() as i64) as usize]
                }
            }
            ModKind::Random(r) => {
                let c = r.rate.cycles(clock);
                let (i, f) = (c.floor() as i64, c.fract() as f32);
                let t = if r.smooth <= 0.0 { 1.0 } else { smoothstep((f / r.smooth).min(1.0)) };
                let (a, b) = (hash(self.id, i - 1), hash(self.id, i));
                a + (b - a) * t
            }
            ModKind::AudioBand(_) | ModKind::Probe(_) | ModKind::Script(_) => inputs.level,
            ModKind::Julia(j) => j.value(inputs.c.unwrap_or(j.c), clock.beat),
            ModKind::Notes(n) => n.envelope(clock.beat, inputs.notes[1], inputs.notes[3]),
        };
        if self.kind.bipolar() { unipolar * 2.0 - 1.0 } else { unipolar }
    }

    /// Modulators this one reads (amount routes, Notes inputs, a Julia's c control's routes).
    pub fn sources<'a>(&'a self, params: &'a [Param]) -> impl Iterator<Item = NodeId> + 'a {
        let control = match &self.kind {
            ModKind::Julia(Julia { control: Some(p), .. }) => params.iter().find(|q| q.id == *p),
            _ => None,
        };
        self.mods.iter().map(|r| r.source).chain(control.into_iter().flat_map(|p| p.mods.iter().map(|r| r.source)))
    }

    /// The span of beats the node's plot shows, and where in it `clock` is (0..1). Plots are
    /// aligned to the modulator's own cycle so the shape stands still and a playhead moves.
    pub fn plot_window(&self, clock: Clock, tempo: Tempo) -> Option<(f64, f64)> {
        let span = match &self.kind {
            ModKind::Lfo(l) => match l.rate {
                Rate::Beats(b) => 2.0 * b as f64,
                Rate::Hz(hz) => 2.0 / hz.max(0.01) as f64 * tempo.bpm / 60.0,
            },
            ModKind::Envelope(e) => match e.trigger {
                Trigger::Every(n) => n as f64,
                Trigger::Manual | Trigger::Control(_) => {
                    let len = (e.length() * 1.25).max(0.25) as f64;
                    let start = self.fired_at.unwrap_or(clock.beat - len);
                    return Some((start, len));
                }
            },
            ModKind::Steps(s) => s.values.len().max(1) as f64 * s.rate as f64,
            ModKind::Random(r) => match r.rate {
                Rate::Beats(b) => 8.0 * b as f64,
                Rate::Hz(hz) => 8.0 / hz.max(0.01) as f64 * tempo.bpm / 60.0,
            },
            ModKind::Julia(j) if j.feature.steps_orbit() => j.pattern(j.c).1 as f64 * j.rate as f64,
            ModKind::Notes(n) => match n.timing {
                crate::notes::Timing::Every(b) => 4.0 * b as f64,
                crate::notes::Timing::OnChange | crate::notes::Timing::Hits => return None,
            },
            ModKind::AudioBand(_) | ModKind::Probe(_) | ModKind::Julia(_) | ModKind::Script(_) => return None,
        };
        let span = span.max(1e-3);
        Some(((clock.beat / span).floor() * span, span))
    }

    /// `n` samples across the plot window (outputs mapped to 0..1) and the playhead (0..1).
    /// `inputs` are held at their current values across the window.
    pub fn plot(&self, clock: Clock, tempo: Tempo, n: usize, inputs: Inputs) -> Option<(Vec<f32>, f32)> {
        let (start, span) = self.plot_window(clock, tempo)?;
        let bipolar = self.kind.bipolar();
        let samples = (0..n)
            .map(|i| {
                let beat = start + span * i as f64 / (n - 1).max(1) as f64;
                let v = self.value_with(clock.at_beat(beat, tempo.bpm), inputs);
                if bipolar { v * 0.5 + 0.5 } else { v }
            })
            .collect();
        Some((samples, ((clock.beat - start) / span).clamp(0.0, 1.0) as f32))
    }
}

/// A modulator feeding a param. `depth` is a fraction of the param's range (-1..1).
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct ModRoute {
    pub source: NodeId,
    pub depth: f32,
    /// Which component of a `vec2` param it moves (or which input of a Notes or Script
    /// modulator it feeds).
    #[serde(default)]
    pub axis: usize,
    /// Which of the source's outputs it reads (scripts have several; 0 for everything else).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub output: u8,
}

fn is_zero(v: &u8) -> bool {
    *v == 0
}

impl ModRoute {
    pub fn new(source: NodeId, depth: f32, axis: usize) -> Self {
        Self { source, depth, axis, output: 0 }
    }
}

/// Scripts' outputs by modulator (before their amount), as published by whoever runs them.
pub type ScriptOutputs = HashMap<NodeId, [f32; crate::script::MAX_OUTPUTS]>;

/// Every modulator's output, plus scripts' further outputs.
#[derive(Clone, Debug, Default)]
pub struct Outputs {
    pub primary: HashMap<NodeId, f32>,
    pub extra: HashMap<(NodeId, u8), f32>,
}

impl Outputs {
    /// What a route reads.
    pub fn route(&self, r: &ModRoute) -> Option<f32> {
        if r.output == 0 {
            self.primary.get(&r.source).copied()
        } else {
            self.extra.get(&(r.source, r.output)).copied()
        }
    }
}

/// A param's value after modulation, in its own units: the base value plus every route's
/// contribution (`value` reads a route's source), clamped to the range.
pub fn modulated(p: &Param, mut value: impl FnMut(&ModRoute) -> Option<f32>) -> [f32; 2] {
    if p.mods.is_empty() {
        return p.value;
    }
    let mut t = [p.normalized(0), p.normalized(1)];
    for route in &p.mods {
        if let Some(v) = value(route) {
            t[route.axis.min(1)] += route.depth * v;
        }
    }
    t.map(|t| p.min + (p.max - p.min) * t.clamp(0.0, 1.0))
}

/// Adds each control's step (`Param::step`) times `passes`, the feedback passes so far,
/// wrapping within its range. Applied after modulation, so a modulated hue keeps stepping.
pub fn apply_steps(params: &[Param], values: &mut HashMap<String, [f32; 2]>, passes: u64) {
    for p in params.iter().filter(|p| p.step != 0.0 && p.kind.has_range()) {
        let (lo, hi) = (p.min.min(p.max) as f64, p.min.max(p.max) as f64);
        let span = hi - lo;
        if span <= 0.0 {
            continue;
        }
        let Some(v) = values.get_mut(&p.name) else { continue };
        let offset = (p.step as f64 * passes as f64).rem_euclid(span);
        for a in 0..p.kind.axes() {
            let x = v[a] as f64 + offset;
            v[a] = (lo + (x - lo).rem_euclid(span)) as f32;
        }
    }
}

/// Evaluates every modulator, then every param and track opacity. Returns the final uniform
/// values by name and each modulator's output.
pub fn evaluate(
    params: &[Param],
    modulators: &[Modulator],
    mix: &[crate::device::MixLevel],
    clock: Clock,
    band_levels: &HashMap<NodeId, f32>,
    scripts: &ScriptOutputs,
) -> (HashMap<String, [f32; 2]>, HashMap<NodeId, f32>) {
    let outputs = modulator_outputs(modulators, params, clock, band_levels, scripts);
    let mut values: HashMap<String, [f32; 2]> =
        params.iter().map(|p| (p.name.clone(), modulated(p, |r| outputs.route(r)))).collect();
    for m in mix {
        values.insert(m.uniform.clone(), [m.value(|r| outputs.route(r)), 0.0]);
    }
    (values, outputs.primary)
}

/// Every modulator's output: its shape times its (possibly modulated) amount. Sources are
/// evaluated before the modulators they feed; a route that would close a cycle is ignored.
pub fn modulator_outputs(
    modulators: &[Modulator],
    params: &[Param],
    clock: Clock,
    band_levels: &HashMap<NodeId, f32>,
    scripts: &ScriptOutputs,
) -> Outputs {
    let mut eval = Evaluator {
        index: modulators.iter().map(|m| (m.id, m)).collect(),
        params,
        clock,
        band_levels,
        scripts,
        out: Outputs { primary: HashMap::with_capacity(modulators.len()), extra: HashMap::new() },
        visiting: Vec::new(),
    };
    for m in modulators {
        eval.visit(m.id);
    }
    eval.out
}

/// The inputs a modulator reads besides the clock, given a way to get what a route reads.
pub fn inputs_of(m: &Modulator, params: &[Param], level: f32, mut output: impl FnMut(&ModRoute) -> f32) -> Inputs {
    let mut inputs = Inputs { level, ..Default::default() };
    match &m.kind {
        ModKind::Julia(Julia { control: Some(pid), .. }) => {
            if let Some(p) = params.iter().find(|p| p.id == *pid) {
                inputs.c = Some(modulated(p, |r| Some(output(r))));
            }
        }
        ModKind::Notes(_) => {
            for r in &m.mods {
                let slot = &mut inputs.notes[r.axis.min(3)];
                *slot = Some(slot.unwrap_or(0.0) + r.depth * output(r));
            }
        }
        _ => {}
    }
    inputs
}

struct Evaluator<'a> {
    index: HashMap<NodeId, &'a Modulator>,
    params: &'a [Param],
    clock: Clock,
    band_levels: &'a HashMap<NodeId, f32>,
    scripts: &'a ScriptOutputs,
    out: Outputs,
    visiting: Vec<NodeId>,
}

impl Evaluator<'_> {
    /// What a route reads, evaluating its source first.
    fn route(&mut self, r: &ModRoute) -> f32 {
        let v = self.visit(r.source);
        if r.output == 0 { v } else { self.out.extra.get(&(r.source, r.output)).copied().unwrap_or(0.0) }
    }

    fn visit(&mut self, id: NodeId) -> f32 {
        if let Some(v) = self.out.primary.get(&id) {
            return *v;
        }
        let Some(m) = self.index.get(&id).copied() else { return 0.0 };
        if self.visiting.contains(&id) {
            return 0.0;
        }
        if let ModKind::Script(s) = &m.kind {
            // Run elsewhere (its routes feed its uniforms there); here it reads as published.
            let amount = m.amount.clamp(0.0, 1.0);
            let o = self.scripts.get(&id).copied().unwrap_or_default();
            let n = s.compiled().map_or(1, |c| c.outputs.len());
            for (k, v) in o.iter().enumerate().take(n).skip(1) {
                self.out.extra.insert((id, k as u8), v * amount);
            }
            self.out.primary.insert(id, o[0] * amount);
            return o[0] * amount;
        }
        self.visiting.push(id);
        let mut amount = m.amount;
        if !matches!(m.kind, ModKind::Notes(_)) {
            for r in &m.mods {
                amount += r.depth * self.route(r);
            }
        }
        let level = self.band_levels.get(&id).copied().unwrap_or(0.0);
        let params = self.params;
        // What the inputs read, evaluated first (inputs_of can't call back into self).
        let routes: Vec<&ModRoute> = match &m.kind {
            ModKind::Julia(Julia { control: Some(pid), .. }) => {
                params.iter().find(|p| p.id == *pid).map(|p| p.mods.iter().collect()).unwrap_or_default()
            }
            ModKind::Notes(_) => m.mods.iter().collect(),
            _ => Vec::new(),
        };
        let values: Vec<f32> = routes.iter().map(|r| self.route(r)).collect();
        let inputs = inputs_of(m, params, level, |r| routes.iter().position(|q| std::ptr::eq(*q, r)).map_or(0.0, |i| values[i]));
        self.visiting.pop();
        let v = m.value_with(self.clock, inputs) * amount.clamp(0.0, 1.0);
        self.out.primary.insert(id, v);
        v
    }
}

/// Whether making `target` read `source` would make a modulator feed itself.
pub fn would_cycle(modulators: &[Modulator], params: &[Param], source: NodeId, target: NodeId) -> bool {
    // Walk upstream from `source`: a cycle exists if `target` is already one of its inputs.
    let mut stack = vec![source];
    let mut seen = Vec::new();
    while let Some(id) = stack.pop() {
        if id == target {
            return true;
        }
        if seen.contains(&id) {
            continue;
        }
        seen.push(id);
        if let Some(m) = modulators.iter().find(|m| m.id == id) {
            stack.extend(m.sources(params));
        }
    }
    false
}

/// Julia modulators whose c comes from `param`.
pub fn julias_reading(modulators: &[Modulator], param: crate::graph::ParamId) -> Vec<NodeId> {
    modulators
        .iter()
        .filter(|m| matches!(&m.kind, ModKind::Julia(Julia { control: Some(p), .. }) if *p == param))
        .map(|m| m.id)
        .collect()
}

fn smoothstep(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

/// Deterministic 0..1 noise for step `i` of modulator `seed` (splitmix64).
fn hash(seed: u64, i: i64) -> f32 {
    let mut z = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (i as u64).wrapping_add(0x632B_E59B_D9B4_E019);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    (z >> 40) as f32 / (1u64 << 24) as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{ControlKind, Graph, Scope};

    fn modulator(kind: ModKind) -> Modulator {
        Modulator::new(7, "m".into(), [0.0; 2], kind)
    }

    #[test]
    fn steps_add_per_pass_and_wrap_within_the_range() {
        let mut g = Graph::default();
        let h = g.add_param(ControlKind::Knob, Scope::All);
        let p = g.param_mut(h).unwrap();
        (p.name, p.min, p.max, p.value, p.step) = ("h".into(), 0.0, 1.0, [0.9, 0.0], 0.25);
        let at = |g: &Graph, passes| {
            let mut values = HashMap::from([("h".to_string(), [0.9, 0.0])]);
            apply_steps(&g.params, &mut values, passes);
            values["h"][0]
        };
        assert_eq!(at(&g, 0), 0.9);
        assert!((at(&g, 1) - 0.15).abs() < 1e-6, "0.9 + 0.25 wraps to 0.15: {}", at(&g, 1));
        assert!((at(&g, 4) - 0.9).abs() < 1e-6, "four quarter steps go all the way round");
        // Far along, still exact (no drift from adding up floats).
        assert!((at(&g, 1_000_001) - 0.15).abs() < 1e-5);
        // Negative steps wrap the other way.
        g.param_mut(h).unwrap().step = -0.5;
        assert!((at(&g, 1) - 0.4).abs() < 1e-6);
    }

    #[test]
    fn modulators_modulate_each_other() {
        let saw = |id, beats| {
            let mut m = Modulator::new(id, "m".into(), [0.0; 2], ModKind::Lfo(Lfo {
                shape: Shape::Saw, rate: Rate::Beats(beats), phase: 0.0, bipolar: false,
            }));
            m.amount = 0.0;
            m
        };
        // b's amount is driven entirely by a; a is at half its cycle -> b scaled by 0.5.
        let mut a = saw(1, 8.0);
        a.amount = 1.0;
        let mut b = saw(2, 2.0);
        b.mods.push(ModRoute::new(1, 1.0, 0));
        let mods = vec![b.clone(), a.clone()];
        let out = modulator_outputs(&mods, &[], at(4.5), &HashMap::new(), &HashMap::new()).primary;
        assert!((out[&1] - 4.5 / 8.0).abs() < 1e-5);
        assert!((out[&2] - 0.25 * (4.5 / 8.0)).abs() < 1e-5, "{out:?}");
        // a -> b exists, so b -> a would be a cycle; a self-route too.
        assert!(would_cycle(&mods, &[], 2, 1));
        assert!(would_cycle(&mods, &[], 1, 1));
        assert!(!would_cycle(&mods, &[], 1, 2));
        // A cycle that sneaks in anyway (e.g. hand-edited file) doesn't hang.
        let mut a2 = a.clone();
        a2.mods.push(ModRoute::new(2, 1.0, 0));
        let out = modulator_outputs(&[a2, b], &[], at(1.0), &HashMap::new(), &HashMap::new()).primary;
        assert_eq!(out.len(), 2);
    }

    fn at(beat: f64) -> Clock {
        Clock { beat, seconds: beat * 0.5 }
    }

    #[test]
    fn synced_lfo_follows_beats() {
        let m = modulator(ModKind::Lfo(Lfo { shape: Shape::Saw, rate: Rate::Beats(4.0), phase: 0.0, bipolar: false }));
        let none = HashMap::new();
        assert!((m.value(at(0.0), &none) - 0.0).abs() < 1e-6);
        assert!((m.value(at(2.0), &none) - 0.5).abs() < 1e-6);
        assert!((m.value(at(5.0), &none) - 0.25).abs() < 1e-6);
        // Bipolar maps 0..1 to -1..1.
        let mut bi = m.clone();
        if let ModKind::Lfo(l) = &mut bi.kind {
            l.bipolar = true;
        }
        assert!((bi.value(at(0.0), &none) + 1.0).abs() < 1e-6);
    }

    #[test]
    fn free_lfo_follows_seconds() {
        let m = modulator(ModKind::Lfo(Lfo { shape: Shape::Square, rate: Rate::Hz(1.0), phase: 0.0, bipolar: false }));
        let none = HashMap::new();
        assert_eq!(m.value(Clock { beat: 0.0, seconds: 0.25 }, &none), 1.0);
        assert_eq!(m.value(Clock { beat: 0.0, seconds: 0.75 }, &none), 0.0);
    }

    #[test]
    fn envelope_shape() {
        let e = Envelope { trigger: Trigger::Every(4.0), attack: 1.0, decay: 1.0, sustain: 0.5, hold: 3.0, release: 1.0 };
        assert_eq!(e.level(0.5), 0.5);
        assert_eq!(e.level(1.5), 0.75);
        assert_eq!(e.level(2.5), 0.5);
        assert_eq!(e.level(3.5), 0.25);
        assert_eq!(e.level(5.0), 0.0);
        // A gate shorter than the attack releases from where it got to.
        let short = Envelope { hold: 0.5, ..e.clone() };
        assert_eq!(short.level(1.0), 0.25);
        // Retriggers every 4 beats.
        let m = modulator(ModKind::Envelope(e));
        assert_eq!(m.value(at(4.5), &HashMap::new()), 0.5);
    }

    #[test]
    fn manual_envelope_waits_for_fire() {
        let mut m = modulator(ModKind::Envelope(Envelope {
            trigger: Trigger::Manual, attack: 0.0, decay: 0.0, sustain: 1.0, hold: 1.0, release: 1.0,
        }));
        assert_eq!(m.value(at(3.0), &HashMap::new()), 0.0);
        m.fired_at = Some(2.5);
        assert_eq!(m.value(at(3.0), &HashMap::new()), 1.0);
        assert_eq!(m.value(at(4.0), &HashMap::new()), 0.5);
    }

    #[test]
    fn steps_and_random_are_deterministic() {
        let s = modulator(ModKind::Steps(Steps { values: vec![0.1, 0.2, 0.3], rate: 0.5, bipolar: false }));
        let none = HashMap::new();
        assert_eq!(s.value(at(0.6), &none), 0.2);
        assert_eq!(s.value(at(1.6), &none), 0.1); // step 3 wraps to 0
        let r = modulator(ModKind::Random(Random { rate: Rate::Beats(1.0), smooth: 0.0, bipolar: false }));
        let a = r.value(at(3.2), &none);
        assert_eq!(a, r.value(at(3.9), &none), "holds within a step");
        assert_eq!(a, r.clone().value(at(3.2), &none), "same every run");
        assert!((0.0..=1.0).contains(&a));
        let distinct: std::collections::HashSet<u32> =
            (0..32).map(|i| r.value(at(i as f64), &none).to_bits()).collect();
        assert!(distinct.len() > 28);
    }

    #[test]
    fn routes_add_and_clamp() {
        let mut g = Graph::default();
        let id = g.add_param(ControlKind::Slider, Scope::All);
        let p = g.param_mut(id).unwrap();
        [p.min, p.max] = [0.0, 10.0];
        p.value = [5.0, 0.0];
        p.mods = vec![ModRoute::new(1, 0.5, 0), ModRoute::new(2, -0.25, 0)];
        let p = g.param(id).unwrap().clone();
        let out = |a: f32, b: f32| modulated(&p, |r| HashMap::from([(1, a), (2, b)]).get(&r.source).copied())[0];
        assert!((out(0.0, 0.0) - 5.0).abs() < 1e-5);
        assert!((out(0.5, 0.0) - 7.5).abs() < 1e-5);
        assert!((out(0.5, 1.0) - 5.0).abs() < 1e-5);
        assert_eq!(out(1.0, -1.0), 10.0);
    }

    #[test]
    fn position_and_labels() {
        assert_eq!(Clock { beat: 0.0, seconds: 0.0 }.position(4), "1.1.1");
        assert_eq!(Clock { beat: 5.3, seconds: 0.0 }.position(4), "2.2.2");
        assert_eq!(beats_label(0.25, 4), "1/16");
        assert_eq!(beats_label(1.0, 4), "1/4");
        assert_eq!(beats_label(4.0, 4), "1 bar");
        assert_eq!(beats_label(8.0, 4), "2 bars");
        assert_eq!(beats_label(3.0, 4), "3 beats");
        assert_eq!(Rate::Beats(1.0).toggled(120.0), Rate::Hz(2.0));
        assert_eq!(Rate::Hz(2.0).toggled(120.0), Rate::Beats(1.0));
    }

    #[test]
    fn plot_is_aligned_to_the_cycle() {
        let m = modulator(ModKind::Lfo(Lfo { shape: Shape::Saw, rate: Rate::Beats(2.0), phase: 0.0, bipolar: false }));
        let (samples, head) = m.plot(at(5.0), Tempo::default(), 5, Inputs::default()).unwrap();
        // Window is beats 4..8 (two cycles); beat 5 is a quarter of the way in.
        assert!((head - 0.25).abs() < 1e-6);
        assert!((samples[1] - 0.5).abs() < 1e-5);
    }
}
