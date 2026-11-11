//! Modulator nodes in the graph: their live plots and settings, and routing their outputs
//! onto controls (drag the output port onto a control card).

use crate::audio::BAND_PRESETS;
use crate::graph::Param;
use crate::modulation::{
    Clock, JuliaFeature, Lfo, ModKind, ModRoute, Modulator, ProbeFeature, Random, Rate, Shape, Trigger, beats_label,
    nearest_sync,
};
use crate::notes::{NOTE_NAMES, Scale, Target, Timing, note_name};

use super::*;

/// What a route chip belongs to.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum RouteOwner {
    Param(ParamId),
    /// Routes into a modulator's amount.
    Mod(NodeId),
    /// Routes into a track's opacity or volume (by device id).
    Track(NodeId, super::tracks_ui::TrackField),
}

/// Control-domain wires, ports and highlights.
pub(super) const MOD_COLOR: u32 = 0x3dd6b5;
const PLOT_H: f32 = 44.0;
const PLOT_SAMPLES: usize = 96;
/// Notes timings offered: every N beats, on change, on a script's hits.
const NOTE_TIMINGS: [Timing; 8] = [
    Timing::Every(0.125),
    Timing::Every(0.25),
    Timing::Every(0.5),
    Timing::Every(1.0),
    Timing::Every(2.0),
    Timing::Every(4.0),
    Timing::OnChange,
    Timing::Hits,
];
/// Height of one output row on a script node (each has its own port).
const OUT_ROW_H: f32 = 16.0;
/// Input names of a Notes modulator, by route axis.
const NOTE_INPUTS: [&str; 4] = ["pitch", "gate", "vel", "len"];
/// Manual, then retrigger every N beats.
const ENVELOPE_TRIGGERS: [Option<f32>; 7] =
    [None, Some(0.5), Some(1.0), Some(2.0), Some(4.0), Some(8.0), Some(16.0)];

/// A numeric modulator setting, changed by dragging its chip sideways.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum ModField {
    Amount,
    Rate,
    Phase,
    Attack,
    Decay,
    Sustain,
    Hold,
    Release,
    StepRate,
    StepCount,
    Smooth,
    Low,
    High,
    Gain,
    Smoothing,
    OrbitRate,
    OrbitLength,
    Cx,
    Cy,
    NoteLow,
    NoteRange,
    NoteLength,
    NoteDynamics,
    ProbeSmoothing,
    ProbeMin,
    ProbeMax,
    /// A script's knob (its nth uniform).
    Uniform(u8),
}

fn rate_value(r: Rate) -> f32 {
    match r {
        Rate::Beats(b) => b,
        Rate::Hz(hz) => hz,
    }
}

fn rate_of(kind: &ModKind) -> Option<Rate> {
    match kind {
        ModKind::Lfo(l) => Some(l.rate),
        ModKind::Random(r) => Some(r.rate),
        _ => None,
    }
}

impl ModField {
    fn get(self, m: &Modulator) -> Option<f32> {
        use ModField as F;
        Some(match (&m.kind, self) {
            (_, F::Amount) => m.amount,
            (ModKind::Lfo(l), F::Rate) => rate_value(l.rate),
            (ModKind::Lfo(l), F::Phase) => l.phase,
            (ModKind::Random(r), F::Rate) => rate_value(r.rate),
            (ModKind::Random(r), F::Smooth) => r.smooth,
            (ModKind::Envelope(e), F::Attack) => e.attack,
            (ModKind::Envelope(e), F::Decay) => e.decay,
            (ModKind::Envelope(e), F::Sustain) => e.sustain,
            (ModKind::Envelope(e), F::Hold) => e.hold,
            (ModKind::Envelope(e), F::Release) => e.release,
            (ModKind::Steps(s), F::StepRate) => s.rate,
            (ModKind::Steps(s), F::StepCount) => s.values.len() as f32,
            (ModKind::AudioBand(b), F::Low) => b.low_hz,
            (ModKind::AudioBand(b), F::High) => b.high_hz,
            (ModKind::AudioBand(b), F::Gain) => b.gain,
            (ModKind::AudioBand(b), F::Smoothing) => b.smoothing,
            (ModKind::Julia(j), F::OrbitRate) => j.rate,
            (ModKind::Julia(j), F::OrbitLength) => j.length as f32,
            (ModKind::Julia(j), F::Cx) => j.c[0],
            (ModKind::Julia(j), F::Cy) => j.c[1],
            (ModKind::Notes(n), F::NoteLow) => n.low as f32,
            (ModKind::Notes(n), F::NoteRange) => n.range as f32,
            (ModKind::Notes(n), F::NoteLength) => n.length,
            (ModKind::Notes(n), F::NoteDynamics) => n.dynamics,
            (ModKind::Probe(p), F::ProbeSmoothing) => p.smoothing,
            (ModKind::Probe(p), F::ProbeMin) => p.range[0],
            (ModKind::Probe(p), F::ProbeMax) => p.range[1],
            (ModKind::Script(s), F::Uniform(k)) => s.value(s.interface().0.get(k as usize)?),
            _ => return None,
        })
    }

    fn set(self, m: &mut Modulator, v: f32) {
        use ModField as F;
        if self == F::Amount {
            m.amount = v;
            return;
        }
        let kind = &mut m.kind;
        let set_rate = |r: &mut Rate| {
            *r = match *r {
                Rate::Beats(_) => Rate::Beats(v),
                Rate::Hz(_) => Rate::Hz(v),
            }
        };
        match (kind, self) {
            (ModKind::Lfo(l), F::Rate) => set_rate(&mut l.rate),
            (ModKind::Lfo(l), F::Phase) => l.phase = v,
            (ModKind::Random(r), F::Rate) => set_rate(&mut r.rate),
            (ModKind::Random(r), F::Smooth) => r.smooth = v,
            (ModKind::Envelope(e), F::Attack) => e.attack = v,
            (ModKind::Envelope(e), F::Decay) => e.decay = v,
            (ModKind::Envelope(e), F::Sustain) => e.sustain = v,
            (ModKind::Envelope(e), F::Hold) => e.hold = v,
            (ModKind::Envelope(e), F::Release) => e.release = v,
            (ModKind::Steps(s), F::StepRate) => s.rate = v,
            (ModKind::Steps(s), F::StepCount) => s.values.resize(v as usize, 0.0),
            (ModKind::AudioBand(b), F::Low) => b.low_hz = v.min(b.high_hz - 1.0),
            (ModKind::AudioBand(b), F::High) => b.high_hz = v.max(b.low_hz + 1.0),
            (ModKind::AudioBand(b), F::Gain) => b.gain = v,
            (ModKind::AudioBand(b), F::Smoothing) => b.smoothing = v,
            (ModKind::Julia(j), F::OrbitRate) => j.rate = v,
            (ModKind::Julia(j), F::OrbitLength) => j.length = v as u32,
            (ModKind::Julia(j), F::Cx) => j.c[0] = v,
            (ModKind::Julia(j), F::Cy) => j.c[1] = v,
            (ModKind::Notes(n), F::NoteLow) => n.low = v as u8,
            (ModKind::Notes(n), F::NoteRange) => n.range = v as u8,
            (ModKind::Notes(n), F::NoteLength) => n.length = v,
            (ModKind::Notes(n), F::NoteDynamics) => n.dynamics = v,
            (ModKind::Probe(p), F::ProbeSmoothing) => p.smoothing = v,
            (ModKind::Probe(p), F::ProbeMin) => p.range[0] = v,
            (ModKind::Probe(p), F::ProbeMax) => p.range[1] = v,
            (ModKind::Script(s), F::Uniform(k)) => {
                if let Some(u) = s.interface().0.get(k as usize) {
                    s.set_value(&u.name, v);
                }
            }
            _ => {}
        }
    }

    /// The value after dragging `dx` pixels right from `start`.
    fn dragged(self, kind: &ModKind, start: f32, dx: f32) -> f32 {
        use ModField as F;
        // Exponential: `per_double` pixels doubles the value.
        let log = |per_double: f32, lo: f32, hi: f32| {
            (start.max(lo) * 2f32.powf(dx / per_double)).clamp(lo, hi)
        };
        let free = matches!(rate_of(kind), Some(Rate::Hz(_)));
        match self {
            F::Rate if free => log(60.0, 0.01, 40.0),
            F::Rate | F::StepRate => nearest_sync(log(30.0, 0.125, 128.0)),
            F::Amount | F::Phase | F::Sustain | F::Smooth => (start + dx / 150.0).clamp(0.0, 1.0),
            F::Smoothing => (start + dx / 150.0).clamp(0.0, 0.995),
            F::Attack | F::Decay => {
                let v = log(40.0, 0.01, 32.0);
                // Dragging all the way down reaches a true zero (an instant attack).
                if v <= 0.0101 { 0.0 } else { v }
            }
            F::Hold | F::Release => log(40.0, 0.01, 32.0),
            F::StepCount => (start + dx / 12.0).round().clamp(2.0, 32.0),
            F::Low | F::High => log(40.0, 20.0, 20_000.0),
            F::Gain => (start + dx / 50.0).clamp(0.0, 8.0),
            F::OrbitRate => nearest_sync(log(30.0, 0.125, 16.0)),
            F::OrbitLength => (start + dx / 12.0).round().clamp(1.0, 64.0),
            F::Cx | F::Cy => (start + dx / 400.0).clamp(-2.0, 2.0),
            F::NoteLow => (start + dx / 8.0).round().clamp(0.0, 120.0),
            F::NoteRange => (start + dx / 8.0).round().clamp(1.0, 60.0),
            F::NoteDynamics => (start + dx / 150.0).clamp(0.0, 1.0),
            F::NoteLength | F::ProbeSmoothing => (start + dx / 150.0).clamp(0.01, 1.0).min(if self == F::ProbeSmoothing { 0.99 } else { 1.0 }),
            F::ProbeMin | F::ProbeMax => {
                // Finer near zero, reaching ±100 for shader outputs.
                let x = start.signum() * start.abs().sqrt() + dx / 100.0;
                (x * x.abs()).clamp(-100.0, 100.0)
            }
            // The whole range in 150 px.
            F::Uniform(k) => match kind {
                ModKind::Script(s) => match s.interface().0.get(k as usize) {
                    Some(u) => (start + dx / 150.0 * (u.max - u.min)).clamp(u.min, u.max),
                    None => start,
                },
                _ => start,
            },
        }
    }

    fn label(self, m: &Modulator, beats_per_bar: u32) -> String {
        use ModField as F;
        let kind = &m.kind;
        let v = self.get(m).unwrap_or(0.0);
        let num = |v: f32| {
            let s = format!("{v:.2}");
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        };
        let hz = |v: f32| if v >= 1000.0 { format!("{:.1}k", v / 1000.0) } else { format!("{v:.0}") };
        match self {
            F::Amount => format!("amt {:.0}%", v * 100.0),
            F::Rate => rate_of(kind).map_or_else(String::new, |r| r.label(beats_per_bar)),
            F::StepRate => format!("{} each", beats_label(v, beats_per_bar)),
            F::Phase => format!("phase {:.0}°", v * 360.0),
            F::Attack => format!("A {}", num(v)),
            F::Decay => format!("D {}", num(v)),
            F::Sustain => format!("S {}", num(v)),
            F::Hold => format!("H {}", num(v)),
            F::Release => format!("R {}", num(v)),
            F::StepCount => format!("{v} steps"),
            F::Smooth => format!("glide {:.0}%", v * 100.0),
            F::Low => format!("{} Hz", hz(v)),
            F::High => format!("{} Hz", hz(v)),
            F::Gain => format!("gain {v:.1}"),
            F::Smoothing => format!("smooth {v:.2}"),
            F::OrbitRate => format!("{} each", beats_label(v, beats_per_bar)),
            F::OrbitLength => format!("{v} steps"),
            F::Cx => format!("c.x {v:+.3}"),
            F::Cy => format!("c.y {v:+.3}"),
            F::NoteLow => format!("from {}", note_name(v as u8)),
            F::NoteRange => format!("{v} st"),
            F::NoteLength => match kind {
                ModKind::Notes(n) => n.length_label(),
                _ => String::new(),
            },
            F::NoteDynamics => format!("dyn {:.0}%", v * 100.0),
            F::ProbeSmoothing => format!("smooth {v:.2}"),
            F::ProbeMin => format!("min {}", num(v)),
            F::ProbeMax => format!("max {}", num(v)),
            F::Uniform(k) => match kind {
                ModKind::Script(s) => s.interface().0.get(k as usize).map_or_else(String::new, |u| format!("{} {}", u.name, num(v))),
                _ => String::new(),
            },
        }
    }
}

/// What a modulator node's plot shows.
enum Plot {
    /// The output over the node's cycle (0..1, already mapped from bipolar), with a playhead.
    Curve { samples: Vec<f32>, head: f32, bipolar: bool },
    /// Step values, current step highlighted.
    Bars { values: Vec<f32>, current: usize },
    /// A live level (audio band, probe, Julia features that don't step).
    Level(f32),
    /// The critical orbit in the complex plane (-2..2), the current step, and c.
    /// `cycle`: the points are one turn of the orbit's cycle (joined in a loop) rather than
    /// its first steps from 0.
    Orbit { points: Vec<[f32; 2]>, current: Option<usize>, c: [f32; 2], level: f32, cycle: bool },
    /// What a script's `plot()` drew (-1..1 on both axes, square and centred).
    Points(Vec<[f32; 2]>),
}

impl FeedbackApp {
    /// The transport right now, between frames.
    fn clock_now(&self) -> Clock {
        let seconds = if self.playing { self.clock_at.elapsed().as_secs_f64() } else { 0.0 };
        Clock { beat: self.beat_now(), seconds: self.clock.seconds + seconds }
    }

    pub(super) fn add_modulator(&mut self, index: usize, cx: &mut Context<Self>) {
        self.checkpoint();
        let pos = [
            self.graph_centre()[0] - NODE_W / 2.0,
            self.graph_centre()[1],
        ];
        let id = self.graph.add_modulator(ModKind::new(index), self.free_spot(pos));
        self.selection = BTreeSet::from([id]);
        let name = self.graph.modulator(id).map(|m| m.name.clone()).unwrap_or_default();
        self.status = Some(format!("added {name}; drag its ● output onto a control to route it").into());
        self.push_scene();
        cx.notify();
    }

    pub(super) fn delete_modulator(&mut self, id: NodeId, cx: &mut Context<Self>) {
        self.checkpoint();
        if self.selected == Some(id) {
            // Its script was open in the editor.
            self.selected = None;
        }
        self.graph.remove_modulator(id);
        self.selection.remove(&id);
        self.mod_band_levels.remove(&id);
        if self.hover_mod == Some(id) {
            self.hover_mod = None;
        }
        self.push_scene();
        cx.notify();
    }

    fn edit_mod(&mut self, id: NodeId, cx: &mut Context<Self>, f: impl FnOnce(&mut Modulator)) {
        if let Some(m) = self.graph.modulator_mut(id) {
            f(m);
            self.push_scene();
            cx.notify();
        }
    }

    pub(super) fn drag_mod_field(&mut self, id: NodeId, field: ModField, start: f32, dx: f32) {
        if let Some(m) = self.graph.modulator_mut(id) {
            let v = field.dragged(&m.kind, start, dx);
            field.set(m, v);
            // A script knob bound to a control: move the control (it's the source of truth).
            if let (ModField::Uniform(k), ModKind::Script(s)) = (field, &m.kind) {
                if let Some(u) = s.interface().0.get(k as usize) {
                    let (name, v) = (u.name.clone(), s.value(u));
                    self.graph.script_knob_moved(id, &name, v);
                }
            }
        }
    }

    /// Sets the step under the pointer to the pointer's height.
    pub(super) fn edit_steps(&mut self, id: NodeId, position: Point<Pixels>) {
        let Some(b) = self.mod_plot_bounds.borrow().get(&id).copied() else { return };
        let x = f32::from(position.x - b.origin.x) / f32::from(b.size.width).max(1.0);
        let y = f32::from(position.y - b.origin.y) / f32::from(b.size.height).max(1.0);
        if let Some(ModKind::Steps(s)) = self.graph.modulator_mut(id).map(|m| &mut m.kind) {
            let n = s.values.len();
            if n > 0 {
                let i = ((x * n as f32).floor() as isize).clamp(0, n as isize - 1) as usize;
                s.values[i] = (1.0 - y).clamp(0.0, 1.0);
            }
        }
    }

    /// Centre of output `output`'s port in graph-local coordinates.
    fn mod_port_pos(&self, id: NodeId, output: u8) -> Option<Point<Pixels>> {
        let m = self.graph.modulator(id)?;
        let p = m.pos_in(self.graph_view);
        Some(self.screen([p[0] + NODE_W, p[1] + port_y(m, output)]))
    }

    /// Finishes a modulation wire dropped on another modulator: it drives that one's amount.
    pub(super) fn drop_mod_wire_on_mod(&mut self, target: NodeId, cx: &mut Context<Self>) {
        self.checkpoint();
        let Some(Drag::ModWire { from, output, .. }) = self.drag else { return };
        self.drag = None;
        if from == target {
            cx.notify();
            return;
        }
        let source = self.output_name(from, output);
        let dest = self.graph.modulator(target).map(|m| m.name.clone()).unwrap_or_default();
        let what = match self.graph.modulator(target).map(|m| &m.kind) {
            Some(ModKind::Script(_)) => "a knob",
            Some(ModKind::Notes(_)) => "an input",
            _ => "the amount",
        };
        self.status = Some(match self.graph.add_mod_route(from, target, output) {
            Ok(()) => format!("{source} → {dest} ({what}); click the chip's label on {dest} to pick another, drag it for depth").into(),
            Err(e) => format!("{source} → {dest}: {e}").into(),
        });
        self.push_scene();
        cx.notify();
    }

    /// Makes an audio-band modulator follow one audio node (or the audio card's source).
    pub(super) fn set_band_source(&mut self, id: NodeId, source: Option<NodeId>, cx: &mut Context<Self>) {
        self.checkpoint();
        let name = source.and_then(|s| self.graph.audio_node(s)).map(|n| n.name.clone());
        if let Some(m) = self.graph.modulator_mut(id) {
            if !matches!(m.kind, ModKind::AudioBand(_)) {
                self.status = Some("only Audio band modulators take audio".into());
            } else {
                m.source = source;
                self.status = Some(match name {
                    Some(n) => format!("{} now follows {n} (right-click its ← chip to unlink)", m.name).into(),
                    None => format!("{} follows the audio card again", m.name).into(),
                });
            }
        }
        cx.notify();
    }

    /// Finishes a modulation wire dropped on a control card.
    pub(super) fn drop_mod_wire(&mut self, param: ParamId, cx: &mut Context<Self>) {
        self.checkpoint();
        let Some(Drag::ModWire { from, output, .. }) = self.drag else { return };
        self.drag = None;
        let source = self.output_name(from, output);
        let target = self.graph.param(param).map(|p| p.name.clone()).unwrap_or_default();
        self.status = Some(if self.graph.add_route(from, param, 0, output) {
            format!("{source} → {target}; drag the chip on the control sideways to set depth").into()
        } else {
            format!("{source} already modulates {target}").into()
        });
        self.push_scene();
        cx.notify();
    }

    /// What `m` reads besides the clock, from the latest rendered frame's outputs.
    fn mod_inputs(&self, m: &Modulator) -> crate::modulation::Inputs {
        let level = self.mod_band_levels.get(&m.id).copied().unwrap_or(0.0);
        crate::modulation::inputs_of(m, &self.graph.params, level, |r| self.route_value(r))
    }

    /// What a route reads, as of the last frame.
    pub(super) fn route_value(&self, r: &ModRoute) -> f32 {
        if r.output == 0 {
            return self.mod_outputs.get(&r.source).copied().unwrap_or(0.0);
        }
        let amount = self.graph.modulator(r.source).map_or(1.0, |m| m.amount.clamp(0.0, 1.0));
        self.script_snaps.get(&r.source).map_or(0.0, |s| s.outputs[(r.output as usize).min(s.outputs.len() - 1)] * amount)
    }

    /// "name" for a modulator's only output, "name.output" for a script's.
    pub(super) fn output_name(&self, id: NodeId, output: u8) -> String {
        let Some(m) = self.graph.modulator(id) else { return "?".into() };
        match &m.kind {
            ModKind::Script(s) => match s.interface().1.get(output as usize) {
                Some(o) => format!("{}.{o}", m.name),
                None => m.name.clone(),
            },
            _ => m.name.clone(),
        }
    }

    fn plot_for(&self, m: &Modulator) -> Plot {
        let clock = self.clock_now();
        let inputs = self.mod_inputs(m);
        match &m.kind {
            ModKind::AudioBand(_) | ModKind::Probe(_) => {
                Plot::Level(self.mod_band_levels.get(&m.id).copied().unwrap_or(0.0))
            }
            ModKind::Script(s) => {
                let snap = self.script_snaps.get(&m.id);
                if s.compiled().is_some_and(|c| c.has_plot()) {
                    Plot::Points(snap.map(|s| s.points[..s.n_points].to_vec()).unwrap_or_default())
                } else {
                    Plot::Level(snap.map_or(0.0, |s| s.outputs[0]))
                }
            }
            ModKind::Julia(j) => {
                let c = inputs.c.unwrap_or(j.c);
                let (first, len) = j.pattern(c);
                let points = (first..first + len).map(|k| crate::julia::orbit_point(c, k).0).collect();
                Plot::Orbit {
                    points,
                    current: j.feature.steps_orbit().then(|| (j.step_at(c, clock.beat) - first) as usize),
                    c,
                    level: j.value(c, clock.beat),
                    cycle: first != 1,
                }
            }
            ModKind::Steps(s) => Plot::Bars {
                values: s.values.clone(),
                current: (clock.beat / s.rate.max(1e-3) as f64).floor().rem_euclid(s.values.len().max(1) as f64)
                    as usize,
            },
            _ => match m.plot(clock, self.graph.tempo, PLOT_SAMPLES, inputs) {
                Some((samples, head)) => Plot::Curve { samples, head, bipolar: m.kind.bipolar() },
                None => Plot::Level(0.0),
            },
        }
    }

    pub(super) fn render_modulator(&self, id: NodeId, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let m = self.graph.modulator(id).unwrap();
        let selected = self.selection.contains(&id);
        let feeds_hovered = self
            .hover_param
            .and_then(|p| self.graph.param(p))
            .is_some_and(|p| p.mods.iter().any(|r| r.source == id));
        let border = if feeds_hovered || self.hover_mod == Some(id) {
            MOD_COLOR
        } else if selected {
            colors::ACCENT
        } else {
            colors::BORDER
        };
        let p = m.pos_in(self.graph_view);
        let pos = self.screen(p);
        let z = self.zoom;
        let zp = move |v: f32| px(v * z);
        let targets = self.graph.params.iter().filter(|p| p.mods.iter().any(|r| r.source == id)).count()
            + self.graph.modulators.iter().filter(|o| o.mods.iter().any(|r| r.source == id)).count();
        let plot = self.plot_for(m);
        let source = m
            .source
            .and_then(|s| self.graph.audio_node(s).map(|n| (s, n.name.clone())));
        // An audio band can follow a track in Live instead (shown once Live is bridged).
        let live_chip = (matches!(m.kind, ModKind::AudioBand(_))
            && source.is_none()
            && (m.live.is_some() || !self.bridge.peers.is_empty()))
        .then(|| (m.live, m.live.map(|t| self.live_track_label(t))));
        let editing_steps = matches!(m.kind, ModKind::Steps(_));
        let plot_bounds = self.mod_plot_bounds.clone();
        // A script's outputs, each a row with its own port; and why it isn't running, if so.
        let script_outputs: Vec<(String, f32, bool)> = match &m.kind {
            ModKind::Script(s) => {
                let snap = self.script_snaps.get(&id);
                s.interface()
                    .1
                    .iter()
                    .enumerate()
                    .map(|(k, name)| {
                        let routed = self.graph.params.iter().any(|p| p.mods.iter().any(|r| r.source == id && r.output as usize == k))
                            || self.graph.modulators.iter().any(|o| o.mods.iter().any(|r| r.source == id && r.output as usize == k));
                        (name.clone(), snap.map_or(0.0, |s| s.outputs[k.min(s.outputs.len() - 1)]), routed)
                    })
                    .collect()
            }
            _ => Vec::new(),
        };
        let script_error: Option<String> = match &m.kind {
            ModKind::Script(s) => s
                .error()
                .map(|e| e.lines().next().unwrap_or("").to_string())
                .or_else(|| self.script_snaps.get(&id).and_then(|s| s.error).map(|e| format!("stopped: {e}"))),
            _ => None,
        };
        let is_script = matches!(m.kind, ModKind::Script(_));

        let header = div()
            .h(zp(HEADER_H))
            .px_2()
            .flex()
            .items_center()
            .gap_1()
            .text_sm()
            .child(div().size(zp(8.)).rounded_full().bg(rgb(MOD_COLOR)))
            .child(
                div()
                    .id(SharedString::from(format!("mname-{id}")))
                    .child(m.name.clone())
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
            .child(div().flex_1().text_xs().text_color(rgb(colors::MUTED)).child(m.kind.label()))
            .children(source.map(|(_, name)| {
                // Follows one audio node: in the VISUAL view that node is hidden, so this chip
                // stands in for the wire; click it to go to the AUDIO view, right-click to unlink.
                div()
                    .id(SharedString::from(format!("mod-src-{id}")))
                    .px_1()
                    .rounded_sm()
                    .text_xs()
                    .cursor_pointer()
                    .text_color(rgb(super::audio_nodes_ui::AUDIO_COLOR))
                    .bg(rgb(colors::BG))
                    .child(format!("← {name}"))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.graph_view = GraphView::Audio;
                            cx.notify();
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.set_band_source(id, None, cx);
                        }),
                    )
            }))
            .children(live_chip.map(|(track, name)| {
                // Click: the next bridged track (then back to the audio card).
                div()
                    .id(SharedString::from(format!("mod-live-{id}")))
                    .px_1()
                    .rounded_sm()
                    .text_xs()
                    .cursor_pointer()
                    .text_color(rgb(if track.is_some() { super::audio_nodes_ui::AUDIO_COLOR } else { colors::MUTED }))
                    .bg(rgb(colors::BG))
                    .child(match name {
                        Some(n) => format!("← Live · {n}"),
                        None => "← card".into(),
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            let next = this.next_live_track(track);
                            this.set_band_live(id, next, cx);
                        }),
                    )
            }))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(if targets > 0 { MOD_COLOR } else { colors::MUTED }))
                    .child(if targets > 0 { format!("→ {targets}") } else { "unrouted".into() }),
            )
            .child(
                div()
                    .id(SharedString::from(format!("mod-del-{id}")))
                    .px_1()
                    .rounded_sm()
                    .text_xs()
                    .cursor_pointer()
                    .text_color(rgb(colors::MUTED))
                    .hover(|s| s.text_color(rgb(colors::TEXT)).bg(rgb(colors::BORDER)))
                    .child("×")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.delete_modulator(id, cx);
                        }),
                    ),
            );

        let plot_el = div()
            .relative()
            .h(zp(PLOT_H))
            .mx_2()
            .rounded_sm()
            .bg(rgb(colors::BG))
            .when(editing_steps, |d| {
                d.cursor_pointer().on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.drag = Some(Drag::Steps { id });
                        this.edit_steps(id, ev.position);
                        this.push_scene();
                        cx.notify();
                    }),
                )
            })
            .child(
                canvas(
                    move |b, _, _| {
                        plot_bounds.borrow_mut().insert(id, b);
                    },
                    move |b, (), window, _| paint_plot(window, b, &plot),
                )
                .absolute()
                .size_full(),
            );

        div()
            .id(SharedString::from(format!("mod-{id}")))
            .absolute()
            .left(pos.x)
            .top(pos.y)
            .w(zp(NODE_W))
            .child(
                div()
                    .rounded_md()
                    .overflow_hidden()
                    .border_1()
                    .border_color(rgb(border))
                    .bg(rgb(0x232a2b))
                    .shadow_md()
                    .pb_1()
                    .child(header)
                    .child(plot_el)
                    .children(script_outputs.iter().map(|(name, v, routed)| {
                        div()
                            .h(zp(OUT_ROW_H))
                            .px_2()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_1()
                            .text_xs()
                            .text_color(rgb(if *routed { MOD_COLOR } else { colors::MUTED }))
                            .child(div().child(name.clone()))
                            .child(div().w(zp(34.)).text_right().child(format!("{v:.2}")))
                            .child(div().w(px(PORT / 2.0)))
                            .into_any_element()
                    }))
                    .children(script_error.map(|e| {
                        div().px_2().pt_1().text_xs().text_color(rgb(colors::ERROR)).overflow_hidden().whitespace_nowrap().child(e)
                    }))
                    .child(
                        div()
                            .px_2()
                            .pt_1()
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .children(self.mod_settings(m, cx)),
                    )
                    .children(
                        self.render_routes(
                            RouteOwner::Mod(id),
                            &m.mods,
                            route_axes(m),
                            cx,
                        )
                        .map(|r| div().px_2().pt_1().child(r)),
                    ),
            )
            .children((0..script_outputs.len()).map(|k| {
                let k = k as u8;
                port_dot(MOD_COLOR, script_outputs[k as usize].2)
                    .left(zp(NODE_W) - px(PORT / 2.0))
                    .top(zp(port_y(m, k)) - px(PORT / 2.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.drag = Some(Drag::ModWire { from: id, output: k, mouse: ev.position });
                            cx.notify();
                        }),
                    )
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    if let Some(Drag::AudioWire { from, .. }) = this.drag {
                        this.drag = None;
                        this.set_band_source(id, Some(from), cx);
                    } else {
                        this.drop_mod_wire_on_mod(id, cx);
                    }
                }),
            )
            .when(!is_script, |d| {
                d.child(
                    port_dot(MOD_COLOR, targets > 0)
                        .left(zp(NODE_W) - px(PORT / 2.0))
                        .top(zp(HEADER_H + PLOT_H / 2.0) - px(PORT / 2.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                this.drag = Some(Drag::ModWire { from: id, output: 0, mouse: ev.position });
                                cx.notify();
                            }),
                        ),
                )
            })
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                if *hovered {
                    this.hover_mod = Some(id);
                } else if this.hover_mod == Some(id) {
                    this.hover_mod = None;
                }
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if ev.modifiers.control || ev.modifiers.shift {
                        if !this.selection.remove(&id) {
                            this.selection.insert(id);
                        }
                        cx.notify();
                        return;
                    }
                    this.selection = BTreeSet::from([id]);
                    let local = this.local(ev.position);
                    let node_pos = this
                        .graph
                        .modulator(id)
                        .map(|m| {
                            let p = m.pos_in(this.graph_view);
                            this.screen(p)
                        })
                        .unwrap_or_default();
                    this.checkpoint();
                    this.drag = Some(Drag::ModNode { id, grab: local - node_pos });
                    cx.notify();
                }),
            )
    }

    /// The setting chips for one modulator.
    fn mod_settings(&self, m: &Modulator, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let id = m.id;
        let bpb = self.graph.tempo.beats_per_bar;
        let bpm = self.graph.tempo.bpm;
        let field = |f: ModField, cx: &mut Context<Self>| {
            let start = f.get(m).unwrap_or(0.0);
            let dragging = matches!(self.drag, Some(Drag::ModField { id: d, field, .. }) if d == id && field == f);
            chip(format!("mod-{id}-{f:?}"), f.label(m, bpb), dragging)
                .cursor_ew_resize()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.drag = Some(Drag::ModField { id, field: f, start_x: ev.position.x, start });
                        cx.notify();
                    }),
                )
                .into_any_element()
        };
        let toggle = |key: &str, label: String, on: bool, cx: &mut Context<Self>, f: Box<dyn Fn(&mut Modulator)>| {
            chip(format!("mod-{id}-{key}"), label, on)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.edit_mod(id, cx, |m| f(m));
                    }),
                )
                .into_any_element()
        };
        let polarity = |bipolar: bool, cx: &mut Context<Self>| {
            toggle(
                "pol",
                if bipolar { "±1".into() } else { "0–1".into() },
                false,
                cx,
                Box::new(|m| match &mut m.kind {
                    ModKind::Lfo(l) => l.bipolar = !l.bipolar,
                    ModKind::Steps(s) => s.bipolar = !s.bipolar,
                    ModKind::Random(r) => r.bipolar = !r.bipolar,
                    _ => {}
                }),
            )
        };
        let sync = |rate: Rate, cx: &mut Context<Self>| {
            toggle(
                "sync",
                if matches!(rate, Rate::Beats(_)) { "sync".into() } else { "free".into() },
                matches!(rate, Rate::Beats(_)),
                cx,
                Box::new(move |m| match &mut m.kind {
                    ModKind::Lfo(Lfo { rate, .. }) | ModKind::Random(Random { rate, .. }) => {
                        *rate = rate.toggled(bpm)
                    }
                    _ => {}
                }),
            )
        };

        let mut chips = vec![field(ModField::Amount, cx)];
        chips.extend(match &m.kind {
            ModKind::Lfo(l) => vec![
                toggle(
                    "shape",
                    l.shape.label().into(),
                    false,
                    cx,
                    Box::new(|m| {
                        if let ModKind::Lfo(l) = &mut m.kind {
                            let i = Shape::ALL.iter().position(|s| *s == l.shape).unwrap_or(0);
                            l.shape = Shape::ALL[(i + 1) % Shape::ALL.len()];
                        }
                    }),
                ),
                field(ModField::Rate, cx),
                sync(l.rate, cx),
                field(ModField::Phase, cx),
                polarity(l.bipolar, cx),
            ],
            ModKind::Envelope(e) => {
                let trigger = match e.trigger {
                    Trigger::Manual => "manual".to_string(),
                    Trigger::Every(n) => format!("every {}", beats_label(n, bpb)),
                    Trigger::Control(p) => {
                        format!("on {}", self.graph.param(p).map_or("?", |p| p.name.as_str()))
                    }
                };
                // Manual, every N beats, then each button or toggle control.
                let options: Vec<Trigger> = ENVELOPE_TRIGGERS
                    .iter()
                    .map(|t| t.map_or(Trigger::Manual, Trigger::Every))
                    .chain(
                        self.graph
                            .params
                            .iter()
                            .filter(|p| matches!(p.kind, ControlKind::Button | ControlKind::Toggle))
                            .map(|p| Trigger::Control(p.id)),
                    )
                    .collect();
                let mut chips = vec![toggle(
                    "trig",
                    trigger,
                    matches!(e.trigger, Trigger::Control(_)),
                    cx,
                    Box::new(move |m| {
                        if let ModKind::Envelope(e) = &mut m.kind {
                            let i = options.iter().position(|t| *t == e.trigger).unwrap_or(0);
                            e.trigger = options[(i + 1) % options.len()];
                        }
                    }),
                )];
                if !matches!(e.trigger, Trigger::Every(_)) {
                    chips.push(
                        chip(format!("mod-{id}-fire"), "FIRE".into(), true)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    let beat = this.beat_now();
                                    this.edit_mod(id, cx, |m| m.fired_at = Some(beat));
                                }),
                            )
                            .into_any_element(),
                    );
                }
                chips.extend(
                    [ModField::Attack, ModField::Decay, ModField::Sustain, ModField::Hold, ModField::Release]
                        .map(|f| field(f, cx)),
                );
                chips
            }
            ModKind::Steps(s) => vec![
                field(ModField::StepCount, cx),
                field(ModField::StepRate, cx),
                polarity(s.bipolar, cx),
            ],
            ModKind::Random(r) => vec![
                field(ModField::Rate, cx),
                sync(r.rate, cx),
                field(ModField::Smooth, cx),
                polarity(r.bipolar, cx),
            ],
            ModKind::AudioBand(b) => {
                let preset = BAND_PRESETS
                    .iter()
                    .position(|(_, p)| p.low_hz == b.low_hz && p.high_hz == b.high_hz);
                vec![
                    toggle(
                        "preset",
                        preset.map_or("custom", |i| BAND_PRESETS[i].0).into(),
                        false,
                        cx,
                        Box::new(move |m| {
                            if let ModKind::AudioBand(b) = &mut m.kind {
                                let next = BAND_PRESETS[preset.map_or(0, |i| (i + 1) % BAND_PRESETS.len())].1;
                                *b = next;
                            }
                        }),
                    ),
                    field(ModField::Low, cx),
                    field(ModField::High, cx),
                    field(ModField::Gain, cx),
                    field(ModField::Smoothing, cx),
                ]
            }
            ModKind::Julia(j) => {
                let pads: Vec<Option<ParamId>> = std::iter::once(None)
                    .chain(self.graph.params.iter().filter(|p| p.kind == ControlKind::XyPad).map(|p| Some(p.id)))
                    .collect();
                let control = j.control;
                let mut chips = vec![
                    toggle(
                        "feature",
                        j.feature.label().into(),
                        false,
                        cx,
                        Box::new(|m| {
                            if let ModKind::Julia(j) = &mut m.kind {
                                let i = JuliaFeature::ALL.iter().position(|f| *f == j.feature).unwrap_or(0);
                                j.feature = JuliaFeature::ALL[(i + 1) % JuliaFeature::ALL.len()];
                            }
                        }),
                    ),
                    toggle(
                        "control",
                        match control.and_then(|p| self.graph.param(p)) {
                            Some(p) => format!("c = {}", p.name),
                            None => "c fixed".into(),
                        },
                        control.is_some(),
                        cx,
                        Box::new(move |m| {
                            if let ModKind::Julia(j) = &mut m.kind {
                                let i = pads.iter().position(|p| *p == j.control).unwrap_or(0);
                                j.control = pads[(i + 1) % pads.len()];
                            }
                        }),
                    ),
                ];
                if control.is_none() {
                    chips.extend([field(ModField::Cx, cx), field(ModField::Cy, cx)]);
                }
                if j.feature.steps_orbit() {
                    chips.push(field(ModField::OrbitRate, cx));
                    chips.push(toggle(
                        "period",
                        if j.follow_period { "follow period".into() } else { "fixed".into() },
                        j.follow_period,
                        cx,
                        Box::new(|m| {
                            if let ModKind::Julia(j) = &mut m.kind {
                                j.follow_period = !j.follow_period;
                            }
                        }),
                    ));
                    // With follow period, the steps setting still applies whenever the orbit
                    // doesn't settle (it escapes, or is chaotic).
                    chips.push(field(ModField::OrbitLength, cx));
                }
                chips
            }
            ModKind::Notes(n) => {
                let timing = match n.timing {
                    Timing::Every(b) => format!("every {}", beats_label(b, bpb)),
                    Timing::OnChange => "on change".into(),
                    Timing::Hits => "on hits".into(),
                };
                let targets: Vec<Target> = std::iter::once(Target::None)
                    .chain(
                        self.graph
                            .audio_nodes
                            .iter()
                            .filter(|a| a.kind.instrument())
                            .map(|a| Target::Instrument(a.id)),
                    )
                    .chain(self.midi.hub.output_names.iter().map(|p| Target::Port(p.clone())))
                    .collect();
                let target = match &n.target {
                    Target::None => "→ nowhere".to_string(),
                    Target::Instrument(a) => {
                        format!("→ {}", self.graph.audio_node(*a).map_or("?", |a| a.name.as_str()))
                    }
                    Target::Port(p) => format!("→ MIDI {p}"),
                };
                let mut chips = vec![
                    toggle(
                        "target",
                        target,
                        n.target != Target::None,
                        cx,
                        Box::new(move |m| {
                            if let ModKind::Notes(n) = &mut m.kind {
                                let i = targets.iter().position(|t| *t == n.target).unwrap_or(0);
                                n.target = targets[(i + 1) % targets.len()].clone();
                            }
                        }),
                    ),
                    toggle(
                        "timing",
                        timing,
                        false,
                        cx,
                        Box::new(|m| {
                            if let ModKind::Notes(n) = &mut m.kind {
                                let i = NOTE_TIMINGS.iter().position(|t| *t == n.timing).unwrap_or(0);
                                n.timing = NOTE_TIMINGS[(i + 1) % NOTE_TIMINGS.len()];
                            }
                        }),
                    ),
                    toggle(
                        "root",
                        NOTE_NAMES[(n.root % 12) as usize].into(),
                        false,
                        cx,
                        Box::new(|m| {
                            if let ModKind::Notes(n) = &mut m.kind {
                                n.root = (n.root + 1) % 12;
                            }
                        }),
                    ),
                    toggle(
                        "scale",
                        n.scale.label().into(),
                        false,
                        cx,
                        Box::new(|m| {
                            if let ModKind::Notes(n) = &mut m.kind {
                                let i = Scale::ALL.iter().position(|s| *s == n.scale).unwrap_or(0);
                                n.scale = Scale::ALL[(i + 1) % Scale::ALL.len()];
                            }
                        }),
                    ),
                    field(ModField::NoteLow, cx),
                    field(ModField::NoteRange, cx),
                ];
                // Only what has an effect: length when not routed (and stepping), dynamics when
                // velocity is routed.
                let routed = |axis: usize| m.mods.iter().any(|r| r.axis == axis);
                if matches!(n.timing, Timing::Every(_) | Timing::Hits) && !routed(3) {
                    chips.push(field(ModField::NoteLength, cx));
                }
                if routed(2) || n.timing == Timing::Hits {
                    chips.push(field(ModField::NoteDynamics, cx));
                }
                chips
            }
            ModKind::Probe(p) => {
                let nodes: Vec<Option<NodeId>> =
                    std::iter::once(None).chain(self.graph.nodes.iter().map(|n| Some(n.id))).collect();
                let probed = p.node.and_then(|n| self.graph.node(n));
                let name = probed.map(|n| n.name.clone());
                // Shader outputs show the names the shader gives them.
                let names = probed.map(|n| crate::shaders::output_names(&n.source)).unwrap_or_default();
                let feature = match p.feature {
                    ProbeFeature::Output(i) => match names.get(i as usize) {
                        Some(n) => format!("out {n}"),
                        None => p.feature.label(),
                    },
                    f => f.label(),
                };
                let mut chips = vec![
                    toggle(
                        "node",
                        name.map_or("no node".into(), |n| format!("← {n}")),
                        p.node.is_some(),
                        cx,
                        Box::new(move |m| {
                            if let ModKind::Probe(p) = &mut m.kind {
                                let i = nodes.iter().position(|n| *n == p.node).unwrap_or(0);
                                p.node = nodes[(i + 1) % nodes.len()];
                            }
                        }),
                    ),
                    toggle(
                        "pfeature",
                        feature,
                        false,
                        cx,
                        Box::new(|m| {
                            if let ModKind::Probe(p) = &mut m.kind {
                                let i = ProbeFeature::ALL.iter().position(|f| *f == p.feature).unwrap_or(0);
                                p.feature = ProbeFeature::ALL[(i + 1) % ProbeFeature::ALL.len()];
                            }
                        }),
                    ),
                    field(ModField::ProbeSmoothing, cx),
                ];
                if matches!(p.feature, ProbeFeature::Output(_)) {
                    chips.extend([field(ModField::ProbeMin, cx), field(ModField::ProbeMax, cx)]);
                }
                chips
            }
            ModKind::Script(s) => {
                let mut chips = vec![
                    chip(format!("mod-{id}-edit"), "edit".into(), self.selected == Some(id))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.select(Some(id), window, cx);
                            }),
                        )
                        .into_any_element(),
                    chip(format!("mod-{id}-restart"), "restart".into(), false)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.restart_script(id, cx);
                            }),
                        )
                        .into_any_element(),
                ];
                let n = s.interface().0.len().min(crate::script::MAX_UNIFORMS);
                chips.extend((0..n).map(|k| field(ModField::Uniform(k as u8), cx)));
                chips
            }
        });
        chips
    }

    pub(super) fn render_view_chips(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let views = [(GraphView::All, "ALL"), (GraphView::Visual, "VISUAL"), (GraphView::Audio, "AUDIO")];
        div()
            .absolute()
            .top_2()
            .left_3()
            .flex()
            .gap_1()
            .children(views.map(|(view, label)| {
                chip(format!("view-{label}"), label.into(), !self.tracks_view && self.graph_view == view).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.graph_view = view;
                        this.tracks_view = false;
                        this.push_scene();
                        cx.notify();
                    }),
                )
            }))
            .child(div().w(px(8.)))
            .child(
                chip("view-TRACKS".into(), format!("TRACKS{}", if self.graph.devices.is_empty() { String::new() } else { format!(" {}", self.graph.devices.len()) }), self.tracks_view)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.tracks_view = !this.tracks_view;
                            this.push_scene();
                            cx.notify();
                        }),
                    ),
            )
    }

    /// The modulation wire being dragged, drawn over everything so it can reach the
    /// control bar.
    pub(super) fn render_mod_wire(&self) -> Option<AnyElement> {
        let Some(Drag::ModWire { from, output, mouse }) = self.drag else { return None };
        let start = self.graph_bounds.get().origin + self.mod_port_pos(from, output)?;
        Some(
            canvas(
                |_, _, _| {},
                move |_, (), window, _| {
                    let mut path = PathBuilder::stroke(px(2.0));
                    path.move_to(start);
                    let reach = px((f32::from(mouse.y - start.y).abs() * 0.5).max(40.0));
                    path.cubic_bezier_to(
                        mouse,
                        point(start.x + reach, start.y),
                        point(mouse.x, mouse.y + reach),
                    );
                    if let Ok(path) = path.build() {
                        window.paint_path(path, rgb(MOD_COLOR));
                    }
                },
            )
            .absolute()
            .size_full()
            .into_any_element(),
        )
    }

    /// The routes feeding a control or a modulator.
    pub(super) fn routes_mut(&mut self, owner: RouteOwner) -> Option<&mut Vec<ModRoute>> {
        match owner {
            RouteOwner::Param(id) => self.graph.param_mut(id).map(|p| &mut p.mods),
            RouteOwner::Mod(id) => self.graph.modulator_mut(id).map(|m| &mut m.mods),
            RouteOwner::Track(id, field) => self.graph.device_mut(id).map(|d| match field {
                super::tracks_ui::TrackField::Opacity => &mut d.track.opacity_mods,
                super::tracks_ui::TrackField::Volume => &mut d.track.volume_mods,
            }),
        }
    }

    pub(super) fn render_param_routes(&self, p: &Param, cx: &mut Context<Self>) -> Option<AnyElement> {
        let axes = if p.kind == ControlKind::XyPad { vec!["x".into(), "y".into()] } else { Vec::new() };
        self.render_routes(RouteOwner::Param(p.id), &p.mods, axes, cx)
    }

    /// One chip per modulation route: drag sideways for depth, double-click to flip, × removes.
    pub(super) fn render_routes(
        &self,
        owner: RouteOwner,
        routes: &[ModRoute],
        axes: Vec<SharedString>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if routes.is_empty() {
            return None;
        }
        let key = match owner {
            RouteOwner::Param(id) => format!("p{id}"),
            RouteOwner::Mod(id) => format!("m{id}"),
            RouteOwner::Track(id, field) => format!("t{id}{field:?}"),
        };
        let chips = routes.iter().enumerate().map(|(index, route)| {
            // A script playing a Notes modulator's hits: the hits aren't one of its outputs.
            let hits = matches!(owner, RouteOwner::Mod(m) if matches!(self.graph.modulator(m).map(|m| &m.kind), Some(ModKind::Notes(n)) if n.timing == Timing::Hits))
                && matches!(self.graph.modulator(route.source).map(|m| &m.kind), Some(ModKind::Script(_)));
            let name = if hits {
                self.graph.modulator(route.source).map_or("?".into(), |m| m.name.clone())
            } else {
                self.output_name(route.source, route.output)
            };
            let depth = route.depth;
            let axes = axes.clone();
            let count = axes.len();
            let hot = self.hover_mod == Some(route.source);
            div()
                .flex()
                .items_center()
                .rounded_sm()
                .bg(rgb(if hot { 0x1d4a42 } else { 0x1b3532 }))
                .text_xs()
                .text_color(rgb(MOD_COLOR))
                .when(!axes.is_empty(), |d| {
                    d.child(
                        div()
                            .id(SharedString::from(format!("axis-{key}-{index}")))
                            .px_1()
                            .cursor_pointer()
                            .hover(|s| s.text_color(rgb(colors::TEXT)))
                            .child(axes[route.axis.min(count - 1)].clone())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if let Some(r) = this.routes_mut(owner).and_then(|r| r.get_mut(index)) {
                                        r.axis = (r.axis + 1) % count;
                                    }
                                    this.push_scene();
                                    cx.notify();
                                }),
                            ),
                    )
                })
                .child(
                    div()
                        .id(SharedString::from(format!("depth-{key}-{index}")))
                        .px_1()
                        .cursor_ew_resize()
                        .whitespace_nowrap()
                        .child(format!("{name} {:+.0}%", depth * 100.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                if ev.click_count >= 2 {
                                    // Double-click flips the direction.
                                    if let Some(r) = this.routes_mut(owner).and_then(|r| r.get_mut(index)) {
                                        r.depth = -r.depth;
                                    }
                                    this.push_scene();
                                } else {
                                    this.drag = Some(Drag::Depth { owner, index, start_x: ev.position.x, start: depth });
                                }
                                cx.notify();
                            }),
                        ),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("unroute-{key}-{index}")))
                        .px_1()
                        .cursor_pointer()
                        .text_color(rgb(colors::MUTED))
                        .hover(|s| s.text_color(rgb(colors::TEXT)))
                        .child("×")
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if let Some(r) = this.routes_mut(owner) {
                                    if index < r.len() {
                                        r.remove(index);
                                    }
                                }
                                this.push_scene();
                                cx.notify();
                            }),
                        ),
                )
        });
        Some(
            div()
                .h(px(18.))
                .flex()
                .gap_1()
                .overflow_hidden()
                .children(chips)
                .into_any_element(),
        )
    }
}

/// Names for the axes of routes into a modulator: Notes inputs, a script's knobs.
fn route_axes(m: &Modulator) -> Vec<SharedString> {
    match &m.kind {
        // On hits, the gate route is where the hits come from.
        ModKind::Notes(n) if n.timing == Timing::Hits => {
            NOTE_INPUTS.iter().map(|s| SharedString::from(if *s == "gate" { "hits" } else { *s })).collect()
        }
        ModKind::Notes(_) => NOTE_INPUTS.iter().map(|s| SharedString::from(*s)).collect(),
        ModKind::Script(s) => s.interface().0.into_iter().map(|u| SharedString::from(u.name)).collect(),
        _ => Vec::new(),
    }
}

/// Height of output `output`'s port on a modulator node: the plot's middle, or a script's
/// output row.
fn port_y(m: &Modulator, output: u8) -> f32 {
    match &m.kind {
        ModKind::Script(_) => HEADER_H + PLOT_H + OUT_ROW_H * (output as f32 + 0.5),
        _ => HEADER_H + PLOT_H / 2.0,
    }
}

pub(super) fn chip(id: String, label: String, on: bool) -> Stateful<Div> {
    div()
        .id(SharedString::from(id))
        .px_1()
        .rounded_sm()
        .text_xs()
        .whitespace_nowrap()
        .cursor_pointer()
        .text_color(rgb(if on { MOD_COLOR } else { colors::TEXT }))
        .bg(rgb(if on { 0x1b3532 } else { colors::BG }))
        .hover(|s| s.bg(rgb(colors::BORDER)))
        .child(label)
}

fn paint_plot(window: &mut Window, b: Bounds<Pixels>, plot: &Plot) {
    let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
    let at = |x: f32, y: f32| point(b.origin.x + px(x * w), b.origin.y + px((1.0 - y) * (h - 4.0) + 2.0));
    match plot {
        Plot::Curve { samples, head, bipolar } => {
            if *bipolar {
                window.paint_quad(fill(
                    Bounds::new(at(0.0, 0.5), size(b.size.width, px(1.0))),
                    rgb(colors::BORDER),
                ));
            }
            let mut path = PathBuilder::stroke(px(1.5));
            let n = samples.len().max(2) - 1;
            for (i, v) in samples.iter().enumerate() {
                let p = at(i as f32 / n as f32, *v);
                if i == 0 { path.move_to(p) } else { path.line_to(p) }
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, rgb(MOD_COLOR));
            }
            window.paint_quad(fill(
                Bounds::new(point(b.origin.x + px(head * w), b.origin.y), size(px(1.0), b.size.height)),
                rgb(colors::TEXT),
            ));
            let i = ((head * n as f32).round() as usize).min(n);
            let dot = at(*head, samples.get(i).copied().unwrap_or(0.0));
            window.paint_quad(
                fill(Bounds::new(dot - point(px(3.0), px(3.0)), size(px(6.0), px(6.0))), rgb(colors::TEXT))
                    .corner_radii(px(3.0)),
            );
        }
        Plot::Bars { values, current } => {
            let n = values.len().max(1) as f32;
            for (i, v) in values.iter().enumerate() {
                let x0 = b.origin.x + px(i as f32 / n * w + 1.0);
                let bar_h = (v * (h - 4.0)).max(1.0);
                window.paint_quad(fill(
                    Bounds::new(
                        point(x0, b.origin.y + px(h - 2.0 - bar_h)),
                        size(px((w / n - 2.0).max(1.0)), px(bar_h)),
                    ),
                    rgb(if i == *current { colors::TEXT } else { MOD_COLOR }),
                ));
            }
        }
        Plot::Level(level) => {
            window.paint_quad(fill(
                Bounds::new(
                    point(b.origin.x, b.origin.y + px(h * 0.3)),
                    size(px(level.clamp(0.0, 1.0) * w), px(h * 0.4)),
                ),
                rgb(MOD_COLOR),
            ));
        }
        Plot::Orbit { points, current, c, level, cycle } => {
            // The complex plane, -2..2 on both axes, square and centred; the value as a bar
            // along the bottom.
            let side = h - 4.0;
            let x0 = (w - side) / 2.0;
            let to = |z: [f32; 2]| {
                let u = (z[0].clamp(-2.0, 2.0) + 2.0) / 4.0;
                let v = (z[1].clamp(-2.0, 2.0) + 2.0) / 4.0;
                point(b.origin.x + px(x0 + u * side), b.origin.y + px(2.0 + (1.0 - v) * side))
            };
            window.paint_quad(fill(Bounds::new(to([-2.0, 0.0]), size(px(side), px(1.0))), rgb(colors::BORDER)));
            window.paint_quad(fill(Bounds::new(to([0.0, 2.0]), size(px(1.0), px(side))), rgb(colors::BORDER)));
            // The orbit's path as dotted lines: plain quads. A stroked path whose shape changes
            // every frame (c moves) costs gpui a re-tessellation and path-atlas pass per frame,
            // which made frames late on the iGPU; quads are nearly free.
            let start = if *cycle { points.last().copied().unwrap_or([0.0, 0.0]) } else { [0.0, 0.0] };
            let mut last = to(start);
            for z in points {
                let p = to(*z);
                let (dx, dy) = (f32::from(p.x - last.x), f32::from(p.y - last.y));
                let n = ((dx.abs().max(dy.abs())) / 4.0).ceil() as usize;
                for k in 0..n {
                    let t = k as f32 / n as f32;
                    let q = point(last.x + px(dx * t), last.y + px(dy * t));
                    window.paint_quad(fill(Bounds::new(q, size(px(1.0), px(1.0))), rgb(0x2a7d6e)));
                }
                last = p;
            }
            let dot = |p: Point<Pixels>, r: f32| Bounds::new(p - point(px(r), px(r)), size(px(2.0 * r), px(2.0 * r)));
            for (i, z) in points.iter().enumerate() {
                let hot = Some(i) == *current;
                window.paint_quad(
                    fill(dot(to(*z), if hot { 3.0 } else { 1.5 }), rgb(if hot { colors::TEXT } else { MOD_COLOR }))
                        .corner_radii(px(3.0)),
                );
            }
            window.paint_quad(fill(dot(to(*c), 2.5), rgb(0xf0a040)).corner_radii(px(2.5)));
            window.paint_quad(fill(
                Bounds::new(point(b.origin.x, b.origin.y + px(h - 2.0)), size(px(level.clamp(0.0, 1.0) * w), px(2.0))),
                rgb(MOD_COLOR),
            ));
        }
        Plot::Points(points) => {
            let side = h - 4.0;
            let x0 = (w - side) / 2.0;
            let to = |p: [f32; 2]| {
                let u = (p[0].clamp(-1.0, 1.0) + 1.0) / 2.0;
                let v = (p[1].clamp(-1.0, 1.0) + 1.0) / 2.0;
                point(b.origin.x + px(x0 + u * side), b.origin.y + px(2.0 + (1.0 - v) * side))
            };
            window.paint_quad(fill(Bounds::new(to([-1.0, 0.0]), size(px(side), px(1.0))), rgb(colors::BORDER)));
            window.paint_quad(fill(Bounds::new(to([0.0, 1.0]), size(px(1.0), px(side))), rgb(colors::BORDER)));
            for p in points {
                let c = to(*p);
                window.paint_quad(
                    fill(Bounds::new(c - point(px(2.0), px(2.0)), size(px(4.0), px(4.0))), rgb(MOD_COLOR)).corner_radii(px(2.0)),
                );
            }
        }
    }
}
