//! Modulation compiled for the audio thread: the same modulators the render thread evaluates
//! (ADR-2), flattened into index-based arrays so each block can evaluate them without
//! allocating, and written into the audio node parameters that controls are bound to. Notes
//! modulators (ADR-52) are played from here too, so their timing is sample-accurate.

use std::collections::HashMap;

use crate::graph::{Graph, NodeId, Param};
use crate::modulation::{Clock, Inputs, ModKind, Modulator};
use crate::notes::{Dest, NoteState, Notes, Target};

/// (modulator index, depth, axis).
pub type Route = (usize, f32, usize);

/// A control bound to audio parameters.
#[derive(Clone, PartialEq, Debug)]
pub struct BoundParam {
    /// Normalised base value per axis.
    pub base: [f32; 2],
    pub routes: Vec<Route>,
    /// (engine slot, parameter index); driven by axis 0.
    pub targets: Vec<(usize, u32)>,
}

/// A control read by a Julia modulator as its c.
#[derive(Clone, PartialEq, Debug)]
pub struct ControlInput {
    pub base: [f32; 2],
    pub routes: Vec<Route>,
    pub min: f32,
    pub max: f32,
}

impl ControlInput {
    fn of(p: &Param, index: &HashMap<NodeId, usize>) -> Self {
        Self {
            base: [p.normalized(0), p.normalized(1)],
            routes: routes(&p.mods, index),
            min: p.min,
            max: p.max,
        }
    }

    /// The control's modulated value in its own units (as `modulation::modulated`).
    fn value(&self, outputs: &[f32]) -> [f32; 2] {
        let mut t = self.base;
        for &(m, depth, axis) in &self.routes {
            t[axis] += depth * outputs[m];
        }
        t.map(|t| self.min + (self.max - self.min) * t.clamp(0.0, 1.0))
    }
}

/// A Notes modulator's generator.
#[derive(Clone, PartialEq, Debug)]
pub struct Gen {
    /// Modulator index.
    pub m: usize,
    pub notes: Notes,
    pub state: NoteState,
}

/// One audio block, as the note generators need it.
#[derive(Clone, Copy, Debug)]
pub struct Block {
    pub span_beats: f64,
    pub frames: usize,
    pub playing: bool,
}

fn routes(mods: &[crate::modulation::ModRoute], index: &HashMap<NodeId, usize>) -> Vec<Route> {
    mods.iter().filter_map(|r| Some((*index.get(&r.source)?, r.depth, r.axis))).collect()
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct ModProgram {
    pub modulators: Vec<Modulator>,
    /// Evaluation order: sources before the modulators that read them.
    pub order: Vec<usize>,
    /// Per modulator: (source index, depth) into its amount.
    pub amount_routes: Vec<Vec<(usize, f32)>>,
    /// Per modulator: Notes input routes (axis = pitch, gate, velocity, length).
    pub input_routes: Vec<Vec<Route>>,
    /// Per modulator: a Julia's c control.
    pub controls: Vec<Option<ControlInput>>,
    pub band_levels: Vec<f32>,
    pub params: Vec<BoundParam>,
    pub gens: Vec<Gen>,
    /// MIDI output ports the generators play to (`Dest::Port` indexes this).
    pub ports: Vec<String>,
    /// Export: measured modulators' levels per video frame, (frames per second, [(modulator
    /// index, levels)]), so offline audio follows what the picture measured.
    pub timelines: Option<(f64, Vec<(usize, Vec<f32>)>)>,
    /// Scratch: each modulator's output this block.
    pub outputs: Vec<f32>,
}

impl ModProgram {
    /// Compiles the graph's bound controls and note generators, or `None` when nothing in
    /// the modulation drives audio.
    pub fn compile(graph: &Graph, slots: &HashMap<NodeId, usize>, band_levels: &HashMap<NodeId, f32>) -> Option<ModProgram> {
        let params: Vec<_> = graph.params.iter().filter(|p| !p.audio.is_empty()).collect();
        let index: HashMap<NodeId, usize> =
            graph.modulators.iter().enumerate().map(|(i, m)| (m.id, i)).collect();
        let mut ports: Vec<String> = Vec::new();
        let gens: Vec<Gen> = graph
            .modulators
            .iter()
            .enumerate()
            .filter_map(|(i, m)| {
                let ModKind::Notes(n) = &m.kind else { return None };
                let dest = match &n.target {
                    Target::None => return None,
                    Target::Instrument(node) => Dest::Slot(*slots.get(node)?),
                    Target::Port(name) => {
                        let at = ports.iter().position(|p| p == name).unwrap_or_else(|| {
                            ports.push(name.clone());
                            ports.len() - 1
                        });
                        Dest::Port(at as u16)
                    }
                };
                Some(Gen { m: i, notes: n.clone(), state: NoteState::new(m.id, dest, n.channel & 15) })
            })
            .collect();
        if params.is_empty() && gens.is_empty() {
            return None;
        }
        let notes = |m: &Modulator| matches!(m.kind, ModKind::Notes(_));
        let amount_routes: Vec<Vec<(usize, f32)>> = graph
            .modulators
            .iter()
            .map(|m| {
                if notes(m) {
                    return Vec::new();
                }
                m.mods.iter().filter_map(|r| Some((*index.get(&r.source)?, r.depth))).collect()
            })
            .collect();
        let input_routes: Vec<Vec<Route>> = graph
            .modulators
            .iter()
            .map(|m| if notes(m) { routes(&m.mods, &index).into_iter().map(|(s, d, a)| (s, d, a.min(3))).collect() } else { Vec::new() })
            .collect();
        let controls: Vec<Option<ControlInput>> = graph
            .modulators
            .iter()
            .map(|m| match &m.kind {
                ModKind::Julia(j) => j.control.and_then(|p| graph.param(p)).map(|p| ControlInput::of(p, &index)),
                _ => None,
            })
            .collect();
        // Depth-first order so sources come first (cycles are refused when routing).
        let deps: Vec<Vec<usize>> = (0..graph.modulators.len())
            .map(|i| {
                amount_routes[i]
                    .iter()
                    .map(|r| r.0)
                    .chain(input_routes[i].iter().map(|r| r.0))
                    .chain(controls[i].iter().flat_map(|c| c.routes.iter().map(|r| r.0)))
                    .collect()
            })
            .collect();
        let mut order = Vec::with_capacity(graph.modulators.len());
        fn visit(i: usize, deps: &[Vec<usize>], order: &mut Vec<usize>, stack: &mut Vec<usize>) {
            if order.contains(&i) || stack.contains(&i) {
                return;
            }
            stack.push(i);
            for s in &deps[i] {
                visit(*s, deps, order, stack);
            }
            stack.pop();
            order.push(i);
        }
        for i in 0..graph.modulators.len() {
            visit(i, &deps, &mut order, &mut Vec::new());
        }
        let params = params
            .iter()
            .map(|p| BoundParam {
                base: [p.normalized(0), p.normalized(1)],
                routes: routes(&p.mods, &index).into_iter().map(|(s, d, a)| (s, d, a.min(1))).collect(),
                targets: p.audio.iter().filter_map(|b| Some((*slots.get(&b.node)?, b.index))).collect(),
            })
            .collect();
        Some(ModProgram {
            modulators: graph.modulators.clone(),
            order,
            amount_routes,
            input_routes,
            controls,
            band_levels: graph.modulators.iter().map(|m| band_levels.get(&m.id).copied().unwrap_or(0.0)).collect(),
            params,
            gens,
            ports,
            timelines: None,
            outputs: vec![0.0; graph.modulators.len()],
        })
    }

    /// Whether two programs differ in anything but scratch space and playing state.
    pub fn same_as(&self, other: &ModProgram) -> bool {
        let gens = |p: &ModProgram| -> Vec<(usize, Notes, Dest, u8)> {
            p.gens.iter().map(|g| (g.m, g.notes.clone(), g.state.dest, g.state.channel)).collect()
        };
        self.modulators == other.modulators
            && self.order == other.order
            && self.amount_routes == other.amount_routes
            && self.input_routes == other.input_routes
            && self.controls == other.controls
            && self.band_levels == other.band_levels
            && self.params == other.params
            && gens(self) == gens(other)
            && self.ports == other.ports
    }

    /// Takes over the playing state of `old`'s generators (matched by modulator id), and
    /// silences generators that are gone or now play somewhere else. Allocation-free.
    pub fn adopt(&mut self, old: &mut ModProgram, mut emit: impl FnMut(Dest, [u8; 3], usize)) {
        for o in &mut old.gens {
            match self.gens.iter_mut().find(|g| g.state.id == o.state.id) {
                Some(g) if g.state.dest == o.state.dest && g.state.channel == o.state.channel => g.state = o.state,
                _ => o.state.silence(&mut emit),
            }
        }
    }

    /// Evaluates at `clock`, calls `set(slot, index, value)` for every bound parameter and
    /// `emit(dest, message, frame offset)` for every note. Allocation-free.
    pub fn run(&mut self, clock: Clock, block: Block, mut set: impl FnMut(usize, u32, f32), mut emit: impl FnMut(Dest, [u8; 3], usize)) {
        if let Some((fps, timelines)) = &self.timelines {
            let frame = (clock.seconds * fps).floor().max(0.0) as usize;
            for (i, levels) in timelines {
                if let Some(v) = levels.get(frame.min(levels.len().saturating_sub(1))) {
                    self.band_levels[*i] = *v;
                }
            }
        }
        for &i in &self.order {
            let m = &self.modulators[i];
            let mut amount = m.amount;
            for &(s, depth) in &self.amount_routes[i] {
                amount += depth * self.outputs[s];
            }
            let inputs = self.inputs(i);
            self.outputs[i] = m.value_with(clock, inputs) * amount.clamp(0.0, 1.0);
        }
        for p in &self.params {
            let mut t = p.base;
            for &(m, depth, axis) in &p.routes {
                t[axis] += depth * self.outputs[m];
            }
            let v = t[0].clamp(0.0, 1.0);
            for &(slot, index) in &p.targets {
                set(slot, index, v);
            }
        }
        for g in 0..self.gens.len() {
            let inputs = self.inputs(self.gens[g].m).notes;
            let Gen { notes, state, .. } = &mut self.gens[g];
            state.block(notes, inputs, clock.beat, block.span_beats, block.frames, block.playing, &mut emit);
        }
    }

    /// What modulator `i` reads besides the clock, from this block's outputs so far.
    fn inputs(&self, i: usize) -> Inputs {
        let mut inputs = Inputs { level: self.band_levels[i], ..Default::default() };
        if let Some(c) = &self.controls[i] {
            inputs.c = Some(c.value(&self.outputs));
        }
        for &(s, depth, axis) in &self.input_routes[i] {
            let slot = &mut inputs.notes[axis];
            *slot = Some(slot.unwrap_or(0.0) + depth * self.outputs[s]);
        }
        inputs
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{AudioBinding, ControlKind, Scope};
    use crate::modulation::{Lfo, ModKind, Rate, Shape};

    /// A Julia modulator reading an XY control as c gates a Notes modulator playing a synth:
    /// connected (c = 0) plays, dust (c = 1) doesn't. In export, a probe's measured levels
    /// arrive as a per-frame timeline.
    #[test]
    fn julia_gates_notes_and_timelines_drive_levels() {
        use crate::modulation::{JuliaFeature, Julia};
        use crate::notes::{Target, Timing};
        let mut g = Graph::default();
        let synth = g.add_audio_node(crate::engine::NodeKind::Synth, [0.0; 2]);
        let pad = g.add_param(ControlKind::XyPad, Scope::All);
        g.param_mut(pad).unwrap().value = [0.0, 0.0];
        let julia = g.add_modulator(
            ModKind::Julia(Julia { feature: JuliaFeature::Connected, control: Some(pad), c: [5.0, 5.0], rate: 1.0, length: 4, follow_period: false }),
            [0.0; 2],
        );
        let notes = g.add_modulator(ModKind::new(6), [0.0; 2]);
        if let ModKind::Notes(n) = &mut g.modulator_mut(notes).unwrap().kind {
            n.target = Target::Instrument(synth);
            n.timing = Timing::Every(1.0);
        }
        g.add_mod_route(julia, notes).unwrap(); // pitch
        g.add_mod_route(julia, notes).unwrap_err(); // already routed
        g.modulator_mut(notes).unwrap().mods[0].axis = 1; // as the gate
        let slots = HashMap::from([(synth, 3usize)]);
        let play = |g: &Graph| {
            let mut prog = ModProgram::compile(g, &slots, &HashMap::new()).unwrap();
            let mut ons = Vec::new();
            for i in 0..8 {
                let clock = Clock { beat: i as f64 * 0.5, seconds: i as f64 * 0.25 };
                let block = Block { span_beats: 0.5, frames: 100, playing: true };
                prog.run(clock, block, |_, _, _| {}, |d, m, o| if m[0] & 0xf0 == 0x90 { ons.push((d, o)) });
            }
            ons
        };
        let ons = play(&g);
        assert_eq!(ons.len(), 4, "a note every beat while connected: {ons:?}");
        assert!(ons.iter().all(|(d, _)| *d == crate::notes::Dest::Slot(3)));
        g.param_mut(pad).unwrap().value = [1.0, 0.0];
        assert!(play(&g).is_empty(), "c = 1 escapes: dust, gate closed");

        // A probe gating instead, its level coming from an export timeline at 4 fps.
        let probe = g.add_modulator(ModKind::new(7), [0.0; 2]);
        g.modulator_mut(notes).unwrap().mods[0].source = probe;
        let mut prog = ModProgram::compile(&g, &slots, &HashMap::new()).unwrap();
        let index = g.modulators.iter().position(|m| m.id == probe).unwrap();
        prog.timelines = Some((4.0, vec![(index, vec![0.0, 0.0, 1.0, 1.0])]));
        let mut ons = Vec::new();
        for i in 0..4 {
            let clock = Clock { beat: i as f64, seconds: i as f64 * 0.25 };
            let block = Block { span_beats: 1.0, frames: 100, playing: true };
            prog.run(clock, block, |_, _, _| {}, |_, m, _| if m[0] & 0xf0 == 0x90 { ons.push(i) });
        }
        assert_eq!(ons, vec![2, 3], "notes only once the timeline opens the gate");
    }

    /// A control at 0.25 with a saw LFO at +50% drives synth cutoff; the audio thread sees the
    /// same modulated value the render thread would.
    #[test]
    fn bound_control_follows_modulation() {
        let mut g = Graph::default();
        let synth = g.add_audio_node(crate::engine::NodeKind::Synth, [0.0; 2]);
        let p = g.add_param(ControlKind::Knob, Scope::All);
        let lfo = g.add_modulator(
            ModKind::Lfo(Lfo { shape: Shape::Saw, rate: Rate::Beats(4.0), phase: 0.0, bipolar: false }),
            [0.0; 2],
        );
        g.add_route(lfo, p, 0);
        {
            let p = g.param_mut(p).unwrap();
            p.value = [0.25, 0.0];
            p.audio.push(AudioBinding { node: synth, index: 4 });
        }
        let slots = HashMap::from([(synth, 7usize)]);
        let mut prog = ModProgram::compile(&g, &slots, &HashMap::new()).unwrap();
        let clock = Clock { beat: 2.0, seconds: 1.0 };
        let mut seen = Vec::new();
        let block = Block { span_beats: 0.01, frames: 64, playing: true };
        prog.run(clock, block, |slot, index, v| seen.push((slot, index, v)), |_, _, _| {});
        let expected = crate::modulation::evaluate(&g.params, &g.modulators, clock, &HashMap::new()).0;
        let name = &g.param(p).unwrap().name;
        assert_eq!(seen.len(), 1);
        assert_eq!((seen[0].0, seen[0].1), (7, 4));
        assert!((seen[0].2 - expected[name][0]).abs() < 1e-6, "{seen:?} vs {:?}", expected[name]);
        assert!((seen[0].2 - 0.5).abs() < 1e-6, "0.25 + 0.5 * saw(0.5)");
    }
}
