//! Modulation compiled for the audio thread: the same modulators the render thread evaluates
//! (ADR-2), flattened into index-based arrays so each block can evaluate them without
//! allocating, and written into the audio node parameters that controls are bound to. Notes
//! modulators (ADR-52) are played from here too, so their timing is sample-accurate.
//!
//! Script modulators (ADR-56) live here: they have state, so they run in exactly one place,
//! stepped at `script::TICK_HZ` along the transport's play time, and publish their outputs on
//! a `Board` for the render thread and the UI. Every output of every modulator has a slot in
//! one flat array; routes index that array directly.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::graph::{Graph, NodeId, Param};
use crate::modulation::{Clock, Inputs, ModKind, ModRoute, Modulator};
use crate::notes::{Dest, NoteState, Notes, Target, Timing};
use crate::script::{Instance, MAX_OUTPUTS, MAX_POINTS, TICK_HZ};

/// (flat output index, depth, axis).
pub type Route = (usize, f32, usize);

/// Most script ticks one block runs (a long device buffer, or catching up).
const MAX_TICKS_PER_BLOCK: usize = 400;
/// Hits a script can make in one block; more are dropped.
const MAX_HITS_PER_BLOCK: usize = 256;

/// A track whose volume is modulated (ADR-67): the level its audio outputs are summed into
/// the speakers at, worked out per block like a bound parameter.
#[derive(Clone, PartialEq, Debug)]
pub struct TrackGain {
    /// The fader's volume, 0..1.
    pub base: f32,
    /// (flat source, depth).
    pub routes: Vec<(usize, f32)>,
    /// Engine slots of the track's audio nodes that go to the speakers.
    pub slots: Vec<usize>,
    /// This block's level (scratch).
    pub level: f32,
}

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
    fn of(p: &Param, flat: &impl Fn(&ModRoute) -> Option<usize>) -> Self {
        Self { base: [p.normalized(0), p.normalized(1)], routes: routes(&p.mods, flat), min: p.min, max: p.max }
    }

    /// The control's modulated value in its own units (as `modulation::modulated`).
    fn value(&self, outputs: &[f32]) -> [f32; 2] {
        let mut t = self.base;
        for &(m, depth, axis) in &self.routes {
            t[axis.min(1)] += depth * outputs[m];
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
    /// `Timing::Hits`: the script (index into `scripts`) whose hits it plays.
    pub hits_from: Option<usize>,
}

/// One audio block, as the note generators and scripts need it.
#[derive(Clone, Copy, Debug)]
pub struct Block {
    pub span_beats: f64,
    pub frames: usize,
    pub playing: bool,
    /// Duration in seconds (also while stopped).
    pub seconds: f64,
}

/// What a script did over a whole export, tick by tick, so the picture and the offline
/// soundtrack replay one run exactly.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recording {
    pub n_out: usize,
    /// `n_out` values per tick (before the modulator's amount).
    pub outputs: Vec<f32>,
    /// (tick, pitch, velocity).
    pub hits: Vec<(u64, f32, f32)>,
}

impl Recording {
    /// Outputs after the last tick at or before `seconds`.
    pub fn outputs_at(&self, seconds: f64) -> [f32; MAX_OUTPUTS] {
        let mut out = [0.0; MAX_OUTPUTS];
        let ticks = self.outputs.len() / self.n_out.max(1);
        if ticks == 0 {
            return out;
        }
        let t = ((seconds * TICK_HZ).floor().max(0.0) as usize).min(ticks - 1);
        out[..self.n_out].copy_from_slice(&self.outputs[t * self.n_out..(t + 1) * self.n_out]);
        out
    }
}

/// A script's latest outputs and picture, for the render thread and the UI.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub id: NodeId,
    pub outputs: [f32; MAX_OUTPUTS],
    pub points: Box<[[f32; 2]; MAX_POINTS]>,
    pub n_points: usize,
    pub error: Option<&'static str>,
    /// Hits so far.
    pub hits: u64,
}

/// Where the audio thread publishes scripts (one slot per script, made with the program, so
/// publishing never allocates).
#[derive(Debug, Default)]
pub struct Board {
    pub slots: Vec<Mutex<Snapshot>>,
}

/// A script modulator, running.
#[derive(Clone, Debug)]
pub struct ScriptSlot {
    pub id: NodeId,
    /// `None` when the script doesn't compile (its outputs read 0).
    pub inst: Option<Instance>,
    pub generation: u32,
    pub hash: u64,
    /// Per uniform: (normalised knob value, min, max).
    pub knobs: Vec<(f32, f32, f32)>,
    /// Routes into the uniforms (axis = uniform index).
    pub routes: Vec<Route>,
    pub n_out: usize,
    pub amount: f32,
    /// Next tick to run (tick k is at k / TICK_HZ seconds of play time).
    pub tick: u64,
    /// Play time where the last playing block ended (to notice restarts and jumps).
    pub end: f64,
    pub started: bool,
    /// This block's hits: (frame offset, pitch, velocity).
    pub hits: Vec<(usize, f32, f32)>,
    pub points: Box<[[f32; 2]; MAX_POINTS]>,
    pub n_points: usize,
    pub since_plot: f64,
    pub total_hits: u64,
    /// Export: play this instead of running.
    pub replay: Option<Arc<Recording>>,
    /// Export: write each tick here.
    pub record: Option<Recording>,
}

impl ScriptSlot {
    /// The uniforms' values this block: knobs plus routes, in the uniforms' units.
    fn uniforms(&self, outputs: &[f32], into: &mut [f32; crate::script::MAX_UNIFORMS]) -> usize {
        for (u, &(knob, min, max)) in self.knobs.iter().enumerate() {
            let mut t = knob;
            for &(s, depth, axis) in &self.routes {
                if axis == u {
                    t += depth * outputs[s];
                }
            }
            into[u] = min + (max - min) * t.clamp(0.0, 1.0);
        }
        self.knobs.len()
    }

    /// Runs the ticks that fall in this block, filling `hits` and its outputs.
    fn run(&mut self, clock: Clock, block: Block, outputs: &mut [f32], base: usize, uniforms: &[f32]) {
        self.hits.clear();
        let t0 = clock.seconds;
        let t1 = t0 + if block.playing { block.seconds } else { 0.0 };
        let bpm = if block.seconds > 0.0 && block.span_beats > 0.0 { block.span_beats / block.seconds * 60.0 } else { 120.0 };
        let frames = block.frames;
        let offset = |t: f64| -> usize {
            if block.seconds <= 0.0 { 0 } else { (((t - t0) / block.seconds) * frames as f64).round().clamp(0.0, frames.saturating_sub(1) as f64) as usize }
        };
        let first_tick = |t: f64| (t * TICK_HZ - 1e-6).ceil().max(0.0) as u64;

        if let Some(rec) = &self.replay {
            if block.playing {
                let (a, b) = (first_tick(t0), first_tick(t1));
                let from = rec.hits.partition_point(|h| h.0 < a);
                for h in rec.hits[from..].iter().take_while(|h| h.0 < b) {
                    if self.hits.len() < MAX_HITS_PER_BLOCK {
                        self.hits.push((offset(h.0 as f64 / TICK_HZ), h.1, h.2));
                    }
                }
            }
            let o = rec.outputs_at((first_tick(t1).max(1) - 1) as f64 / TICK_HZ);
            for k in 0..self.n_out {
                outputs[base + k] = o[k] * self.amount;
            }
            return;
        }

        let Some(inst) = &mut self.inst else {
            outputs[base..base + self.n_out].fill(0.0);
            return;
        };
        for (u, v) in uniforms.iter().enumerate() {
            inst.set_uniform(u, *v);
        }
        if !self.started {
            inst.reset(self.id);
            self.started = true;
            self.tick = first_tick(t0);
            self.end = t0;
        }
        if block.playing {
            if t0 < self.end - 1e-3 {
                // The transport went back (a restart): start over, as an export does.
                inst.reset(self.id);
                self.tick = first_tick(t0);
            } else if t0 > self.end + 0.25 {
                // Jumped ahead: carry on from here rather than catch up.
                self.tick = first_tick(t0);
            }
            let dt = (1.0 / TICK_HZ) as f32;
            let mut n = 0;
            while (self.tick as f64) / TICK_HZ < t1 && n < MAX_TICKS_PER_BLOCK {
                let t = self.tick as f64 / TICK_HZ;
                inst.set_time(t, clock.beat + (t - t0) * bpm / 60.0, bpm);
                let at = offset(t);
                let (hits, tick, record) = (&mut self.hits, self.tick, &mut self.record);
                inst.update(dt, &mut |p, v| {
                    if hits.len() < MAX_HITS_PER_BLOCK {
                        hits.push((at, p, v));
                    }
                    if let Some(r) = record.as_mut() {
                        r.hits.push((tick, p, v));
                    }
                });
                if let Some(r) = &mut self.record {
                    r.outputs.extend((0..self.n_out).map(|k| inst.output(k)));
                }
                self.tick += 1;
                n += 1;
            }
            self.end = t1;
        }
        self.total_hits += self.hits.len() as u64;
        for k in 0..self.n_out {
            outputs[base + k] = inst.output(k) * self.amount;
        }
        // The picture, about 60 times a second (also while stopped).
        self.since_plot += block.seconds;
        if self.since_plot >= 1.0 / 60.0 {
            self.since_plot = 0.0;
            self.n_points = inst.plot(&mut self.points[..]);
        }
    }

    fn publish(&self, board: &Board, k: usize) {
        let Some(slot) = board.slots.get(k) else { return };
        // Never wait on the UI: a missed publish is replaced by the next block's.
        let Ok(mut snap) = slot.try_lock() else { return };
        snap.outputs = [0.0; MAX_OUTPUTS];
        match (&self.inst, &self.replay) {
            (_, Some(rec)) => {
                snap.outputs = rec.outputs_at(self.end);
            }
            (Some(inst), None) => {
                for k in 0..self.n_out {
                    snap.outputs[k] = inst.output(k);
                }
                snap.error = inst.error;
                snap.points[..self.n_points].copy_from_slice(&self.points[..self.n_points]);
                snap.n_points = self.n_points;
            }
            (None, None) => {}
        }
        snap.hits = self.total_hits;
    }
}

fn routes(mods: &[ModRoute], flat: &impl Fn(&ModRoute) -> Option<usize>) -> Vec<Route> {
    mods.iter().filter_map(|r| Some((flat(r)?, r.depth, r.axis))).collect()
}

#[derive(Clone, Debug, Default)]
pub struct ModProgram {
    pub modulators: Vec<Modulator>,
    /// Evaluation order (modulator indices): sources before the modulators that read them.
    pub order: Vec<usize>,
    /// Per modulator: where its outputs start in `outputs`.
    pub out_base: Vec<usize>,
    /// Per modulator: (flat source, depth) into its amount.
    pub amount_routes: Vec<Vec<(usize, f32)>>,
    /// Per modulator: Notes input routes (axis = pitch, gate, velocity, length).
    pub input_routes: Vec<Vec<Route>>,
    /// Per modulator: a Julia's c control.
    pub controls: Vec<Option<ControlInput>>,
    /// Per modulator: its index in `scripts`.
    pub script_of: Vec<Option<usize>>,
    pub scripts: Vec<ScriptSlot>,
    pub board: Arc<Board>,
    pub band_levels: Vec<f32>,
    pub params: Vec<BoundParam>,
    pub track_gains: Vec<TrackGain>,
    pub gens: Vec<Gen>,
    /// MIDI output ports the generators play to (`Dest::Port` indexes this).
    pub ports: Vec<String>,
    /// Export: measured modulators' levels per video frame, (frames per second, [(modulator
    /// index, levels)]), so offline audio follows what the picture measured.
    pub timelines: Option<(f64, Vec<(usize, Vec<f32>)>)>,
    /// Scratch: every output this block.
    pub outputs: Vec<f32>,
}

impl ModProgram {
    /// Compiles the graph's bound controls, note generators and scripts, or `None` when
    /// nothing in the modulation needs the audio thread.
    pub fn compile(graph: &Graph, slots: &HashMap<NodeId, usize>, band_levels: &HashMap<NodeId, f32>) -> Option<ModProgram> {
        let mods = &graph.modulators;
        let params: Vec<_> = graph.params.iter().filter(|p| !p.audio.is_empty()).collect();
        let index: HashMap<NodeId, usize> = mods.iter().enumerate().map(|(i, m)| (m.id, i)).collect();
        let widths: Vec<usize> = mods
            .iter()
            .map(|m| match &m.kind {
                ModKind::Script(s) => s.interface().1.len().max(1),
                _ => 1,
            })
            .collect();
        let mut out_base = Vec::with_capacity(mods.len());
        let mut total = 0;
        for w in &widths {
            out_base.push(total);
            total += w;
        }
        let flat = |r: &ModRoute| -> Option<usize> {
            let i = *index.get(&r.source)?;
            Some(out_base[i] + (r.output as usize).min(widths[i] - 1))
        };
        let owner = |f: usize| out_base.partition_point(|b| *b <= f) - 1;

        let mut scripts = Vec::new();
        let mut script_of = vec![None; mods.len()];
        for (i, m) in mods.iter().enumerate() {
            let ModKind::Script(s) = &m.kind else { continue };
            let (uniforms, outputs) = s.interface();
            let mut knobs: Vec<(f32, f32, f32)> =
                uniforms.iter().map(|u| ((s.value(u) - u.min) / (u.max - u.min), u.min, u.max)).collect();
            let mut routes: Vec<Route> = routes(&m.mods, &flat).into_iter().filter(|r| r.2 < uniforms.len()).collect();
            // Knobs driven by a control in the bar follow it, modulation included.
            for (k, u) in uniforms.iter().enumerate() {
                if let Some((p, axis)) = graph.script_control(m.id, &u.name) {
                    knobs[k].0 = p.normalized(axis);
                    routes.extend(self::routes(&p.mods, &flat).into_iter().filter(|r| r.2 == axis).map(|(s, d, _)| (s, d, k)));
                }
            }
            script_of[i] = Some(scripts.len());
            scripts.push(ScriptSlot {
                id: m.id,
                inst: s.compiled().map(|c| Instance::new(c.clone())),
                generation: s.generation,
                hash: s.compiled().map_or(0, |c| c.hash),
                knobs,
                routes,
                n_out: outputs.len().max(1),
                amount: m.amount.clamp(0.0, 1.0),
                tick: 0,
                end: 0.0,
                started: false,
                hits: Vec::with_capacity(MAX_HITS_PER_BLOCK),
                points: Box::new([[0.0; 2]; MAX_POINTS]),
                n_points: 0,
                since_plot: 1.0,
                total_hits: 0,
                replay: None,
                record: None,
            });
        }

        let mut ports: Vec<String> = Vec::new();
        let gens: Vec<Gen> = mods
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
                // Hits come from the first script routed in (the gate, by preference).
                let mut from: Vec<&ModRoute> = m.mods.iter().collect();
                from.sort_by_key(|r| r.axis != 1);
                let hits_from = from.iter().find_map(|r| script_of[*index.get(&r.source)?]);
                Some(Gen { m: i, notes: n.clone(), state: NoteState::new(m.id, dest, n.channel & 15), hits_from })
            })
            .collect();
        let track_gains: Vec<TrackGain> = graph
            .modulated_volumes()
            .into_iter()
            .map(|(level, outs)| TrackGain {
                base: level.base,
                routes: level.routes.iter().filter_map(|r| Some((flat(r)?, r.depth))).collect(),
                slots: outs.iter().filter_map(|id| slots.get(id).copied()).collect(),
                level: level.base,
            })
            .filter(|t| !t.slots.is_empty())
            .collect();
        if params.is_empty() && gens.is_empty() && scripts.is_empty() && track_gains.is_empty() {
            return None;
        }
        let reads_inputs = |m: &Modulator| matches!(m.kind, ModKind::Notes(_) | ModKind::Script(_));
        let amount_routes: Vec<Vec<(usize, f32)>> = mods
            .iter()
            .map(|m| if reads_inputs(m) { Vec::new() } else { m.mods.iter().filter_map(|r| Some((flat(r)?, r.depth))).collect() })
            .collect();
        let input_routes: Vec<Vec<Route>> = mods
            .iter()
            .map(|m| {
                if matches!(m.kind, ModKind::Notes(_)) {
                    routes(&m.mods, &flat).into_iter().map(|(s, d, a)| (s, d, a.min(3))).collect()
                } else {
                    Vec::new()
                }
            })
            .collect();
        let controls: Vec<Option<ControlInput>> = mods
            .iter()
            .map(|m| match &m.kind {
                ModKind::Julia(j) => j.control.and_then(|p| graph.param(p)).map(|p| ControlInput::of(p, &flat)),
                _ => None,
            })
            .collect();
        // Depth-first order so sources come first (cycles are refused when routing).
        let deps: Vec<Vec<usize>> = (0..mods.len())
            .map(|i| {
                amount_routes[i]
                    .iter()
                    .map(|r| r.0)
                    .chain(input_routes[i].iter().map(|r| r.0))
                    .chain(controls[i].iter().flat_map(|c| c.routes.iter().map(|r| r.0)))
                    .chain(script_of[i].iter().flat_map(|k| scripts[*k].routes.iter().map(|r| r.0)))
                    .map(owner)
                    .collect()
            })
            .collect();
        let mut order = Vec::with_capacity(mods.len());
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
        for i in 0..mods.len() {
            visit(i, &deps, &mut order, &mut Vec::new());
        }
        let params = params
            .iter()
            .map(|p| BoundParam {
                base: [p.normalized(0), p.normalized(1)],
                routes: routes(&p.mods, &flat).into_iter().map(|(s, d, a)| (s, d, a.min(1))).collect(),
                targets: p.audio.iter().filter_map(|b| Some((*slots.get(&b.node)?, b.index))).collect(),
            })
            .collect();
        let board = Arc::new(Board {
            slots: scripts
                .iter()
                .map(|s| {
                    Mutex::new(Snapshot {
                        id: s.id,
                        outputs: [0.0; MAX_OUTPUTS],
                        points: Box::new([[0.0; 2]; MAX_POINTS]),
                        n_points: 0,
                        error: None,
                        hits: 0,
                    })
                })
                .collect(),
        });
        Some(ModProgram {
            modulators: mods.clone(),
            order,
            out_base,
            amount_routes,
            input_routes,
            controls,
            script_of,
            scripts,
            board,
            band_levels: mods.iter().map(|m| band_levels.get(&m.id).copied().unwrap_or(0.0)).collect(),
            params,
            track_gains,
            gens,
            ports,
            timelines: None,
            outputs: vec![0.0; total],
        })
    }

    /// Whether two programs differ in anything but scratch space and playing state.
    pub fn same_as(&self, other: &ModProgram) -> bool {
        let gens = |p: &ModProgram| -> Vec<(usize, Notes, Dest, u8, Option<usize>)> {
            p.gens.iter().map(|g| (g.m, g.notes.clone(), g.state.dest, g.state.channel, g.hits_from)).collect()
        };
        self.modulators == other.modulators
            && self.order == other.order
            && self.amount_routes == other.amount_routes
            && self.input_routes == other.input_routes
            && self.controls == other.controls
            && self.band_levels == other.band_levels
            && self.params == other.params
            && self.track_gains.iter().map(|t| (t.base, &t.routes, &t.slots)).eq(other.track_gains.iter().map(|t| (t.base, &t.routes, &t.slots)))
            && gens(self) == gens(other)
            && self.ports == other.ports
    }

    /// Takes over the playing state of `old`'s generators and scripts (matched by modulator
    /// id), and silences generators that are gone or now play somewhere else. A script keeps
    /// running across the swap unless its code changed or it was restarted. Allocation-free.
    pub fn adopt(&mut self, old: &mut ModProgram, mut emit: impl FnMut(Dest, [u8; 3], usize)) {
        for o in &mut old.gens {
            match self.gens.iter_mut().find(|g| g.state.id == o.state.id) {
                Some(g) if g.state.dest == o.state.dest && g.state.channel == o.state.channel => g.state = o.state,
                _ => o.state.silence(&mut emit),
            }
        }
        for s in &mut self.scripts {
            let Some(o) = old.scripts.iter_mut().find(|o| o.id == s.id) else { continue };
            if o.generation != s.generation || o.inst.is_none() || s.inst.is_none() {
                continue;
            }
            if o.hash != s.hash {
                // Edited code: start it fresh (init) and carry over the state it shares with
                // the old code, so live edits don't restart the system (ADR-59).
                if !o.started {
                    continue;
                }
                let (Some(new), Some(old)) = (&mut s.inst, &o.inst) else { continue };
                new.reset(s.id);
                new.carry_from(old);
            } else {
                std::mem::swap(&mut s.inst, &mut o.inst);
            }
            std::mem::swap(&mut s.points, &mut o.points);
            s.n_points = o.n_points;
            s.tick = o.tick;
            s.end = o.end;
            s.started = o.started;
            s.since_plot = o.since_plot;
            s.total_hits = o.total_hits;
        }
    }

    /// Evaluates at `clock`, calls `set(slot, index, value)` for every bound parameter and
    /// `emit(dest, message, frame offset)` for every note. Allocation-free (outside export's
    /// recording).
    pub fn run(&mut self, clock: Clock, block: Block, mut set: impl FnMut(usize, u32, f32), mut emit: impl FnMut(Dest, [u8; 3], usize)) {
        if let Some((fps, timelines)) = &self.timelines {
            let frame = (clock.seconds * fps).floor().max(0.0) as usize;
            for (i, levels) in timelines {
                if let Some(v) = levels.get(frame.min(levels.len().saturating_sub(1))) {
                    self.band_levels[*i] = *v;
                }
            }
        }
        for oi in 0..self.order.len() {
            let i = self.order[oi];
            let base = self.out_base[i];
            if let Some(k) = self.script_of[i] {
                // Its sources come first in the order, so their outputs are ready.
                let mut uniforms = [0.0; crate::script::MAX_UNIFORMS];
                let n = self.scripts[k].uniforms(&self.outputs, &mut uniforms);
                self.scripts[k].run(clock, block, &mut self.outputs, base, &uniforms[..n]);
                continue;
            }
            let m = &self.modulators[i];
            let mut amount = m.amount;
            for &(s, depth) in &self.amount_routes[i] {
                amount += depth * self.outputs[s];
            }
            let inputs = self.inputs(i);
            self.outputs[base] = m.value_with(clock, inputs) * amount.clamp(0.0, 1.0);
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
        for t in &mut self.track_gains {
            let mut v = t.base;
            for &(m, depth) in &t.routes {
                v += depth * self.outputs[m];
            }
            t.level = v.clamp(0.0, 1.0);
        }
        for g in 0..self.gens.len() {
            let inputs = self.inputs(self.gens[g].m).notes;
            let Gen { notes, state, hits_from, .. } = &mut self.gens[g];
            if notes.timing == Timing::Hits {
                let hits: &[(usize, f32, f32)] = hits_from.and_then(|k| self.scripts.get(k)).map_or(&[], |s| &s.hits);
                state.hits_block(notes, inputs, hits, clock.beat, block.span_beats, block.frames, block.playing, &mut emit);
            } else {
                state.block(notes, inputs, clock.beat, block.span_beats, block.frames, block.playing, &mut emit);
            }
        }
        for (k, s) in self.scripts.iter().enumerate() {
            s.publish(&self.board, k);
        }
    }

    /// The level a slot is summed into the speakers at this block, when its track's volume
    /// is modulated.
    pub fn track_gain(&self, slot: usize) -> Option<f32> {
        self.track_gains.iter().find(|t| t.slots.contains(&slot)).map(|t| t.level)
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

    /// Runs every script from the start for `seconds` (one tick per block, so their inputs
    /// are sampled every tick), recording what they do: export's single run of them, which
    /// the picture and the offline soundtrack both replay.
    pub fn record(&self, seconds: f64, bpm: f64) -> Vec<(NodeId, Arc<Recording>)> {
        if self.scripts.is_empty() {
            return Vec::new();
        }
        let mut p = self.clone();
        p.gens.clear();
        p.params.clear();
        p.board = Arc::default();
        for s in &mut p.scripts {
            s.started = false;
            s.replay = None;
            s.record = Some(Recording { n_out: s.n_out, ..Default::default() });
        }
        let ticks = (seconds * TICK_HZ).ceil() as u64;
        let dt = 1.0 / TICK_HZ;
        let block = Block { span_beats: dt * bpm / 60.0, frames: 1, playing: true, seconds: dt };
        for t in 0..ticks {
            let seconds = t as f64 * dt;
            p.run(Clock { beat: seconds * bpm / 60.0, seconds }, block, |_, _, _| {}, |_, _, _| {});
        }
        p.scripts.into_iter().map(|s| (s.id, Arc::new(s.record.unwrap_or_default()))).collect()
    }

    /// Plays recorded scripts instead of running them (export's offline soundtrack).
    pub fn replay(&mut self, recordings: &[(NodeId, Arc<Recording>)]) {
        for s in &mut self.scripts {
            s.replay = recordings.iter().find(|(id, _)| *id == s.id).map(|(_, r)| r.clone());
        }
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
        g.add_mod_route(julia, notes, 0).unwrap(); // pitch
        g.add_mod_route(julia, notes, 0).unwrap_err(); // already routed
        g.modulator_mut(notes).unwrap().mods[0].axis = 1; // as the gate
        let slots = HashMap::from([(synth, 3usize)]);
        let play = |g: &Graph| {
            let mut prog = ModProgram::compile(g, &slots, &HashMap::new()).unwrap();
            let mut ons = Vec::new();
            for i in 0..8 {
                let clock = Clock { beat: i as f64 * 0.5, seconds: i as f64 * 0.25 };
                let block = Block { span_beats: 0.5, frames: 100, playing: true, seconds: 0.25 };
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
            let block = Block { span_beats: 1.0, frames: 100, playing: true, seconds: 0.25 };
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
        g.add_route(lfo, p, 0, 0);
        {
            let p = g.param_mut(p).unwrap();
            p.value = [0.25, 0.0];
            p.audio.push(AudioBinding { node: synth, index: 4 });
        }
        let slots = HashMap::from([(synth, 7usize)]);
        let mut prog = ModProgram::compile(&g, &slots, &HashMap::new()).unwrap();
        let clock = Clock { beat: 2.0, seconds: 1.0 };
        let mut seen = Vec::new();
        let block = Block { span_beats: 0.01, frames: 64, playing: true, seconds: 0.005 };
        prog.run(clock, block, |slot, index, v| seen.push((slot, index, v)), |_, _, _| {});
        let expected = crate::modulation::evaluate(&g.params, &g.modulators, &[], clock, &HashMap::new(), &HashMap::new()).0;
        let name = &g.param(p).unwrap().name;
        assert_eq!(seen.len(), 1);
        assert_eq!((seen[0].0, seen[0].1), (7, 4));
        assert!((seen[0].2 - expected[name][0]).abs() < 1e-6, "{seen:?} vs {:?}", expected[name]);
        assert!((seen[0].2 - 0.5).abs() < 1e-6, "0.25 + 0.5 * saw(0.5)");
    }

    /// A track's volume at 0.25 with a saw LFO at +50%: the program sums that track's
    /// speaker outputs at 0.5 (the engine ramps to it across the block); muting drops it.
    #[test]
    fn track_volume_follows_modulation() {
        let mut g = Graph::default();
        let synth = g.add_audio_node(crate::engine::NodeKind::Synth, [0.0; 2]);
        g.audio_node_mut(synth).unwrap().output = true;
        let lfo = g.add_modulator(
            ModKind::Lfo(Lfo { shape: Shape::Saw, rate: Rate::Beats(4.0), phase: 0.0, bipolar: false }),
            [0.0; 2],
        );
        let dev = g.make_device(&[synth]).unwrap();
        let t = &mut g.device_mut(dev).unwrap().track;
        t.volume = 0.25;
        t.volume_mods.push(ModRoute::new(lfo, 0.5, 0));
        let slots = HashMap::from([(synth, 5usize)]);
        let mut prog = ModProgram::compile(&g, &slots, &HashMap::new()).expect("a modulated volume needs the program");
        let block = Block { span_beats: 0.01, frames: 64, playing: true, seconds: 0.005 };
        prog.run(Clock { beat: 2.0, seconds: 1.0 }, block, |_, _, _| {}, |_, _, _| {});
        assert!((prog.track_gain(5).unwrap() - 0.5).abs() < 1e-6, "0.25 + 0.5 * saw(0.5)");
        assert_eq!(prog.track_gain(6), None, "other slots keep the routing's level");
        // Changing the fader changes the program; muting leaves it to the routing (0).
        let again = ModProgram::compile(&g, &slots, &HashMap::new()).unwrap();
        assert!(again.same_as(&prog));
        g.device_mut(dev).unwrap().track.volume = 0.5;
        assert!(!ModProgram::compile(&g, &slots, &HashMap::new()).unwrap().same_as(&prog));
        g.device_mut(dev).unwrap().track.mute = true;
        assert!(ModProgram::compile(&g, &slots, &HashMap::new()).is_none());
        assert_eq!(g.output_gain(synth), 0.0);
        // Removing the modulator removes the route.
        g.remove_modulator(lfo);
        assert!(g.device(dev).unwrap().track.volume_mods.is_empty());
    }

    /// The bouncing-ball script: an LFO drives its gravity, its second output drives a bound
    /// control, its hits play a synth through a Notes modulator on hits, and its state carries
    /// across a program swap. A recording replays the same hits.
    #[test]
    fn scripts_run_route_play_and_survive_swaps() {
        use crate::modulation::{Script, ScriptOutputs};
        let src = "uniform float gravity; // 1..40 = 12\nout float height, speed;\nfloat y = 1.0; float v;\n\
            void update(float dt) { v -= gravity * dt; y += v * dt; if (y < 0.0) { y = -y; v = -v * 0.9; hit(0.5, 1.0); } height = y; speed = abs(v) / 10.0; }";
        let mut g = Graph::default();
        let synth = g.add_audio_node(crate::engine::NodeKind::Synth, [0.0; 2]);
        let ball = g.add_modulator(ModKind::Script(Script::new("scripts/ball.glsl".into(), src)), [0.0; 2]);
        assert!(g.modulator(ball).is_some_and(|m| matches!(&m.kind, ModKind::Script(s) if s.compiled().is_some())));
        let lfo = g.add_modulator(ModKind::Lfo(Lfo { shape: Shape::Saw, rate: Rate::Beats(64.0), phase: 0.0, bipolar: false }), [0.0; 2]);
        g.add_mod_route(lfo, ball, 0).unwrap(); // gravity
        let notes = g.add_modulator(ModKind::new(6), [0.0; 2]);
        if let ModKind::Notes(n) = &mut g.modulator_mut(notes).unwrap().kind {
            n.target = crate::notes::Target::Instrument(synth);
        }
        g.add_mod_route(ball, notes, 0).unwrap();
        assert!(
            matches!(&g.modulator(notes).unwrap().kind, ModKind::Notes(n) if n.timing == Timing::Hits),
            "routing a script into fresh Notes plays its hits"
        );
        let knob = g.add_param(ControlKind::Knob, Scope::All);
        g.param_mut(knob).unwrap().audio.push(AudioBinding { node: synth, index: 4 });
        assert!(g.add_route(ball, knob, 0, 1)); // speed
        g.param_mut(knob).unwrap().mods[0].depth = 1.0;
        g.param_mut(knob).unwrap().value = [0.0, 0.0];

        let slots = HashMap::from([(synth, 0usize)]);
        let mut prog = ModProgram::compile(&g, &slots, &HashMap::new()).unwrap();
        let mut ons = Vec::new();
        let mut cutoff = Vec::new();
        let block = |i: usize| (Clock { beat: i as f64 * 0.02, seconds: i as f64 * 0.01 }, Block { span_beats: 0.02, frames: 480, playing: true, seconds: 0.01 });
        for i in 0..300 {
            let (clock, b) = block(i);
            if i == 150 {
                // A recompile mid-run (any edit does this) keeps the ball where it is.
                let mut next = ModProgram::compile(&g, &slots, &HashMap::new()).unwrap();
                next.adopt(&mut prog, |_, _, _| {});
                prog = next;
            }
            prog.run(clock, b, |_, _, v| cutoff.push(v), |_, m, o| if m[0] & 0xf0 == 0x90 { ons.push(i * 480 + o) });
        }
        assert!(ons.len() >= 3, "bounces play: {ons:?}");
        assert!(ons.windows(2).all(|w| w[1] > w[0] + 480), "one note per bounce, no restart at the swap: {ons:?}");
        assert!(cutoff.iter().any(|v| *v > 0.3) && cutoff.iter().any(|v| *v < 0.1), "the speed output moves the control");
        let snap = prog.board.slots[0].lock().unwrap().clone();
        assert!(snap.outputs[0] >= 0.0 && snap.hits as usize == ons.len());
        // Render side: the published outputs read through routes like any modulator's.
        let mut scripts = ScriptOutputs::new();
        scripts.insert(ball, snap.outputs);
        let (values, _) = crate::modulation::evaluate(&g.params, &g.modulators, &[], Clock::default(), &HashMap::new(), &scripts);
        let name = &g.param(knob).unwrap().name;
        assert!((values[name][0] - snap.outputs[1].clamp(0.0, 1.0)).abs() < 1e-6);

        // Export: one recorded run, replayed in blocks of another size, plays the same notes.
        let fresh = ModProgram::compile(&g, &slots, &HashMap::new()).unwrap();
        let rec = fresh.record(3.0, 120.0);
        let mut replay = fresh.clone();
        replay.replay(&rec);
        let mut again = Vec::new();
        for i in 0..100 {
            let clock = Clock { beat: i as f64 * 0.06, seconds: i as f64 * 0.03 };
            let b = Block { span_beats: 0.06, frames: 1440, playing: true, seconds: 0.03 };
            replay.run(clock, b, |_, _, _| {}, |_, m, o| if m[0] & 0xf0 == 0x90 { again.push(i * 1440 + o) });
        }
        let ticks: Vec<usize> = rec[0].1.hits.iter().map(|h| h.0 as usize * 48).collect();
        assert_eq!(again, ticks, "replayed hits land on their ticks");
        let live: Vec<usize> = ons.iter().copied().filter(|o| *o < 3 * 48000).collect();
        assert_eq!(live.len(), again.iter().filter(|o| **o < 3 * 48000).count(), "live and export agree on the bounces");
    }
}
