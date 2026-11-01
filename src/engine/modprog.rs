//! Modulation compiled for the audio thread: the same modulators the render thread evaluates
//! (ADR-2), flattened into index-based arrays so each block can evaluate them without
//! allocating, and written into the audio node parameters that controls are bound to.

use std::collections::HashMap;

use crate::graph::{Graph, NodeId};
use crate::modulation::{Clock, Modulator};

/// A control bound to audio parameters.
#[derive(Clone, PartialEq, Debug)]
pub struct BoundParam {
    /// Normalised base value per axis.
    pub base: [f32; 2],
    /// (modulator index, depth, axis).
    pub routes: Vec<(usize, f32, usize)>,
    /// (engine slot, parameter index); driven by axis 0.
    pub targets: Vec<(usize, u32)>,
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct ModProgram {
    pub modulators: Vec<Modulator>,
    /// Evaluation order: sources before the modulators whose amount they drive.
    pub order: Vec<usize>,
    /// Per modulator: (source index, depth) into its amount.
    pub amount_routes: Vec<Vec<(usize, f32)>>,
    pub band_levels: Vec<f32>,
    pub params: Vec<BoundParam>,
    /// Scratch: each modulator's output this block.
    pub outputs: Vec<f32>,
}

impl ModProgram {
    /// Compiles the graph's bound controls, or `None` when no control drives audio.
    pub fn compile(graph: &Graph, slots: &HashMap<NodeId, usize>, band_levels: &HashMap<NodeId, f32>) -> Option<ModProgram> {
        let params: Vec<_> = graph.params.iter().filter(|p| !p.audio.is_empty()).collect();
        if params.is_empty() {
            return None;
        }
        let index: HashMap<NodeId, usize> =
            graph.modulators.iter().enumerate().map(|(i, m)| (m.id, i)).collect();
        let amount_routes: Vec<Vec<(usize, f32)>> = graph
            .modulators
            .iter()
            .map(|m| m.mods.iter().filter_map(|r| Some((*index.get(&r.source)?, r.depth))).collect())
            .collect();
        // Depth-first order so sources come first (cycles are refused when routing).
        let mut order = Vec::with_capacity(graph.modulators.len());
        fn visit(i: usize, routes: &[Vec<(usize, f32)>], order: &mut Vec<usize>, stack: &mut Vec<usize>) {
            if order.contains(&i) || stack.contains(&i) {
                return;
            }
            stack.push(i);
            for (s, _) in &routes[i] {
                visit(*s, routes, order, stack);
            }
            stack.pop();
            order.push(i);
        }
        for i in 0..graph.modulators.len() {
            visit(i, &amount_routes, &mut order, &mut Vec::new());
        }
        let params = params
            .iter()
            .map(|p| BoundParam {
                base: [p.normalized(0), p.normalized(1)],
                routes: p.mods.iter().filter_map(|r| Some((*index.get(&r.source)?, r.depth, r.axis.min(1)))).collect(),
                targets: p.audio.iter().filter_map(|b| Some((*slots.get(&b.node)?, b.index))).collect(),
            })
            .collect();
        Some(ModProgram {
            modulators: graph.modulators.clone(),
            order,
            amount_routes,
            band_levels: graph.modulators.iter().map(|m| band_levels.get(&m.id).copied().unwrap_or(0.0)).collect(),
            params,
            outputs: vec![0.0; graph.modulators.len()],
        })
    }

    /// Whether two programs differ in anything but scratch space.
    pub fn same_as(&self, other: &ModProgram) -> bool {
        self.modulators == other.modulators
            && self.order == other.order
            && self.amount_routes == other.amount_routes
            && self.band_levels == other.band_levels
            && self.params == other.params
    }

    /// Evaluates at `clock` and calls `set(slot, index, value)` for every bound parameter.
    /// Allocation-free.
    pub fn run(&mut self, clock: Clock, mut set: impl FnMut(usize, u32, f32)) {
        for &i in &self.order {
            let m = &self.modulators[i];
            let mut amount = m.amount;
            for &(s, depth) in &self.amount_routes[i] {
                amount += depth * self.outputs[s];
            }
            self.outputs[i] = m.value_with(clock, self.band_levels[i]) * amount.clamp(0.0, 1.0);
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{AudioBinding, ControlKind, Scope};
    use crate::modulation::{Lfo, ModKind, Rate, Shape};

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
        prog.run(clock, |slot, index, v| seen.push((slot, index, v)));
        let expected = crate::modulation::evaluate(&g.params, &g.modulators, clock, &HashMap::new()).0;
        let name = &g.param(p).unwrap().name;
        assert_eq!(seen.len(), 1);
        assert_eq!((seen[0].0, seen[0].1), (7, 4));
        assert!((seen[0].2 - expected[name][0]).abs() < 1e-6, "{seen:?} vs {:?}", expected[name]);
        assert!((seen[0].2 - 0.5).abs() < 1e-6, "0.25 + 0.5 * saw(0.5)");
    }
}
