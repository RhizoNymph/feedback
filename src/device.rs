//! Devices (ADR-63): a group of shader nodes, modulators and audio nodes with a face (its
//! controls) that can be saved, loaded into any project and mixed as a track. A device file is
//! a small project (`project.json`, `shaders/`, `scripts/`, `plugins/`), so any project can be
//! loaded as a device and a device can be opened as a project.
//!
//! Tracks (ADR-64): every device is a track. Its picture is blended over the tracks before it
//! by generated `mix` shader nodes (four inputs each, chained), so BG, OUT, NDI and export work
//! on the mix like on any node; its audio outputs are summed at the track's volume.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::graph::{Graph, NodeId, ParamId, Scope, View, MAX_INPUTS};
use crate::modulation::{ModKind, ModRoute, Trigger};

/// How a track's picture combines with the tracks before it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum Blend {
    #[default]
    Normal,
    Add,
    Screen,
    Multiply,
    Lighten,
    Difference,
}

impl Blend {
    pub const ALL: [Blend; 6] = [Blend::Normal, Blend::Add, Blend::Screen, Blend::Multiply, Blend::Lighten, Blend::Difference];

    pub fn label(self) -> &'static str {
        match self {
            Blend::Normal => "normal",
            Blend::Add => "add",
            Blend::Screen => "screen",
            Blend::Multiply => "multiply",
            Blend::Lighten => "lighten",
            Blend::Difference => "difference",
        }
    }

    pub fn next(self) -> Blend {
        let i = Blend::ALL.iter().position(|b| *b == self).unwrap_or(0);
        Blend::ALL[(i + 1) % Blend::ALL.len()]
    }

    /// GLSL for the blended colour of layer `b` over `c`.
    fn glsl(self, b: &str) -> String {
        match self {
            Blend::Normal => b.to_string(),
            Blend::Add => format!("c + {b}"),
            Blend::Screen => format!("1.0 - (1.0 - c) * (1.0 - {b})"),
            Blend::Multiply => format!("c * {b}"),
            Blend::Lighten => format!("max(c, {b})"),
            Blend::Difference => format!("abs(c - {b})"),
        }
    }
}

/// A device's channel in the mix.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Track {
    /// Audio level, 0..1 (applied to the device's audio nodes that go to the speakers).
    pub volume: f32,
    pub mute: bool,
    /// Picture opacity, 0..1.
    pub opacity: f32,
    pub blend: Blend,
    /// Modulators moving the opacity (depth is a fraction of 0..1), evaluated with the
    /// shader controls on the render thread (ADR-67).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub opacity_mods: Vec<ModRoute>,
    /// Modulators moving the volume, evaluated per audio block by the modulation program.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volume_mods: Vec<ModRoute>,
}

impl Default for Track {
    fn default() -> Self {
        Track { volume: 0.8, mute: false, opacity: 1.0, blend: Blend::Normal, opacity_mods: Vec::new(), volume_mods: Vec::new() }
    }
}

/// A track level the modulation moves: its base value (0..1) and its routes.
#[derive(Clone, PartialEq, Debug)]
pub struct MixLevel {
    /// The uniform it's read as (`feedback_mix_<id>`).
    pub uniform: String,
    pub base: f32,
    pub routes: Vec<ModRoute>,
}

impl MixLevel {
    /// The level after modulation (`value` reads a route's source), clamped to 0..1.
    pub fn value(&self, mut value: impl FnMut(&ModRoute) -> Option<f32>) -> f32 {
        let mut t = self.base;
        for r in &self.routes {
            if let Some(v) = value(r) {
                t += r.depth * v;
            }
        }
        t.clamp(0.0, 1.0)
    }
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Device {
    /// From the graph's node id counter.
    pub id: NodeId,
    pub name: String,
    /// Shader nodes, modulators and audio nodes. Each belongs to at most one device.
    pub members: Vec<NodeId>,
    /// The face: the controls shown (and on the encoders) when the track is focused, in order.
    pub controls: Vec<ParamId>,
    /// The shader node whose image is the device's picture in the mix.
    pub picture: Option<NodeId>,
    #[serde(default)]
    pub track: Track,
}

impl Device {
    /// The uniform the mix reads this track's opacity from.
    pub fn mix_uniform(&self) -> String {
        format!("feedback_mix_{}", self.id)
    }
}

/// Where a merged device's ids went: plugin state files are copied by node id.
pub struct Merged {
    pub device: NodeId,
    /// (old id in the device file, new id in the project) for every audio node.
    pub audio_ids: Vec<(NodeId, NodeId)>,
}

impl Graph {
    pub fn device(&self, id: NodeId) -> Option<&crate::device::Device> {
        self.devices.iter().find(|d| d.id == id)
    }

    pub fn device_mut(&mut self, id: NodeId) -> Option<&mut Device> {
        self.devices.iter_mut().find(|d| d.id == id)
    }

    /// The device something belongs to.
    pub fn device_of(&self, member: NodeId) -> Option<&Device> {
        self.devices.iter().find(|d| d.members.contains(&member))
    }

    fn all_item_ids(&self) -> Vec<NodeId> {
        self.nodes
            .iter()
            .map(|n| n.id)
            .chain(self.modulators.iter().map(|m| m.id))
            .chain(self.audio_nodes.iter().map(|n| n.id))
            .collect()
    }

    /// Controls that belong to a set of members: scoped only to them, or bound only to them.
    fn params_of(&self, members: &HashSet<NodeId>) -> Vec<ParamId> {
        self.params
            .iter()
            .filter(|p| {
                let bound: Vec<NodeId> = p.audio.iter().map(|b| b.node).chain(p.scripts.iter().map(|b| b.script)).collect();
                match &p.scope {
                    Scope::Nodes(ids) if !ids.is_empty() => ids.iter().all(|i| members.contains(i)),
                    Scope::Nodes(_) => !bound.is_empty() && bound.iter().all(|i| members.contains(i)),
                    Scope::All => false,
                }
            })
            .map(|p| p.id)
            .collect()
    }

    /// Groups `members` (or, if empty, everything not yet in a device) into a new device. The
    /// picture is the last shader node no other member reads; the face is every control that
    /// belongs to the members, in bar order.
    pub fn make_device(&mut self, members: &[NodeId]) -> Result<NodeId, String> {
        let taken: HashSet<NodeId> =
            self.devices.iter().flat_map(|d| d.members.iter().copied()).chain(self.mix.iter().copied()).collect();
        let pool: Vec<NodeId> = if members.is_empty() { self.all_item_ids() } else { members.to_vec() };
        let members: Vec<NodeId> = pool.into_iter().filter(|id| !taken.contains(id)).collect();
        if members.is_empty() {
            return Err("everything selected is already in a device".into());
        }
        let set: HashSet<NodeId> = members.iter().copied().collect();
        let order = self.render_order();
        let picture = order
            .iter()
            .rev()
            .copied()
            .filter(|id| set.contains(id))
            .find(|id| !self.nodes.iter().any(|n| n.id != *id && set.contains(&n.id) && n.inputs.contains(&Some(*id))));
        let controls = self.params_of(&set);
        let id = self.next_id;
        self.next_id += 1;
        let n = self.devices.len() + 1;
        // Named after where the picture starts (the first shader node in the chain).
        let first = order.iter().copied().find(|id| set.contains(id)).and_then(|id| self.node(id));
        let name = first.map_or(format!("device{n}"), |p| p.name.trim_end_matches(char::is_numeric).to_string());
        let name = self.unique_device_name(&name);
        self.devices.push(Device { id, name, members, controls, picture, track: Track::default() });
        self.sync_mix();
        Ok(id)
    }

    fn unique_device_name(&self, base: &str) -> String {
        let base = if base.is_empty() { "device" } else { base };
        if self.devices.iter().all(|d| d.name != base) {
            return base.to_string();
        }
        (2..).map(|i| format!("{base}{i}")).find(|n| self.devices.iter().all(|d| &d.name != n)).unwrap()
    }

    /// Dissolves a device; its nodes stay in the graph.
    pub fn ungroup_device(&mut self, id: NodeId) {
        self.devices.retain(|d| d.id != id);
        self.prune_midi();
        self.sync_mix();
    }

    /// Moves a track to position `to` in the track order (the mix order: later tracks are
    /// blended over earlier ones). Returns whether anything moved.
    pub fn move_device(&mut self, id: NodeId, to: usize) -> bool {
        let Some(from) = self.devices.iter().position(|d| d.id == id) else { return false };
        let to = to.min(self.devices.len() - 1);
        if from == to {
            return false;
        }
        let d = self.devices.remove(from);
        self.devices.insert(to, d);
        self.sync_mix();
        true
    }

    /// Forgets members that no longer exist (call after removing nodes).
    pub fn prune_devices(&mut self) {
        let ids: HashSet<NodeId> = self.all_item_ids().into_iter().collect();
        let params: HashSet<ParamId> = self.params.iter().map(|p| p.id).collect();
        let mods: HashSet<NodeId> = self.modulators.iter().map(|m| m.id).collect();
        for d in &mut self.devices {
            d.members.retain(|m| ids.contains(m));
            d.controls.retain(|p| params.contains(p));
            d.track.opacity_mods.retain(|r| mods.contains(&r.source));
            d.track.volume_mods.retain(|r| mods.contains(&r.source));
            if d.picture.is_some_and(|p| !ids.contains(&p)) {
                d.picture = None;
            }
        }
    }

    /// The device as a project of its own: its members, the controls that belong to them, and
    /// nothing that points outside.
    pub fn extract_device(&self, id: NodeId) -> Option<Graph> {
        let d = self.device(id)?.clone();
        let set: HashSet<NodeId> = d.members.iter().copied().collect();
        let mut keep: Vec<ParamId> = self.params_of(&set);
        for c in &d.controls {
            if !keep.contains(c) {
                keep.push(*c);
            }
        }
        let shader_members: Vec<NodeId> = self.nodes.iter().filter(|n| set.contains(&n.id)).map(|n| n.id).collect();
        let mut g = Graph {
            resolution: self.resolution,
            tempo: self.tempo,
            next_id: self.next_id,
            next_param_id: self.next_param_id,
            ..Default::default()
        };
        g.nodes = self.nodes.iter().filter(|n| set.contains(&n.id)).cloned().collect();
        for n in &mut g.nodes {
            for i in &mut n.inputs {
                if i.is_some_and(|i| !set.contains(&i)) {
                    *i = None;
                }
            }
        }
        g.audio_nodes = self.audio_nodes.iter().filter(|n| set.contains(&n.id)).cloned().collect();
        for n in &mut g.audio_nodes {
            n.inputs.retain(|i| set.contains(i));
        }
        let kept: HashSet<ParamId> = keep.iter().copied().collect();
        g.modulators = self.modulators.iter().filter(|m| set.contains(&m.id)).cloned().collect();
        for m in &mut g.modulators {
            m.mods.retain(|r| set.contains(&r.source));
            if m.source.is_some_and(|s| !set.contains(&s)) {
                m.source = None;
            }
            match &mut m.kind {
                ModKind::Probe(p) if p.node.is_some_and(|n| !set.contains(&n)) => p.node = None,
                ModKind::Notes(n) => {
                    if let crate::notes::Target::Instrument(i) = n.target {
                        if !set.contains(&i) {
                            n.target = crate::notes::Target::None;
                        }
                    }
                }
                ModKind::Julia(j) if j.control.is_some_and(|p| !kept.contains(&p)) => j.control = None,
                ModKind::Envelope(e) => {
                    if let Trigger::Control(p) = e.trigger {
                        if !kept.contains(&p) {
                            e.trigger = Trigger::Manual;
                        }
                    }
                }
                _ => {}
            }
        }
        g.params = self.params.iter().filter(|p| kept.contains(&p.id)).cloned().collect();
        for p in &mut g.params {
            p.scope = match &p.scope {
                // A control shared with everything reaches just the device's nodes.
                Scope::All => Scope::Nodes(shader_members.clone()),
                Scope::Nodes(ids) => Scope::Nodes(ids.iter().copied().filter(|i| set.contains(i)).collect()),
            };
            p.mods.retain(|r| set.contains(&r.source));
            p.audio.retain(|b| set.contains(&b.node));
            p.scripts.retain(|b| set.contains(&b.script));
        }
        let mut d = Device { controls: keep.iter().copied().filter(|p| d.controls.contains(p)).collect(), ..d };
        d.track.opacity_mods.retain(|r| set.contains(&r.source));
        d.track.volume_mods.retain(|r| set.contains(&r.source));
        g.devices = vec![d];
        Some(g)
    }

    /// Adds a device file's contents to this project with fresh ids, unique names and its top
    /// left corner at `at`. A project with no device in it comes in whole, as one device.
    pub fn merge_device(&mut self, mut sub: Graph, at: [f32; 2]) -> Merged {
        if sub.devices.is_empty() {
            let members = sub.all_item_ids();
            let id = sub.next_id;
            sub.next_id += 1;
            let controls = sub.params_of(&members.iter().copied().collect());
            let picture = sub.render_order().last().copied();
            sub.devices.push(Device { id, name: "device".into(), members, controls, picture, track: Track::default() });
        }
        sub.devices.truncate(1);
        sub.midi = Default::default();
        sub.snapshots.clear();
        sub.perform = Default::default();
        sub.mix.clear();

        // Fresh ids: everything shifts past this project's counters.
        let (nb, pb) = (self.next_id, self.next_param_id);
        let n = |id: NodeId| id + nb;
        let p = |id: ParamId| id + pb;
        remap(&mut sub, n, p);
        self.next_id += sub.next_id + 1;
        self.next_param_id += sub.next_param_id + 1;

        // Place it.
        let min = sub
            .nodes
            .iter()
            .map(|x| x.pos)
            .chain(sub.modulators.iter().map(|m| m.pos))
            .chain(sub.audio_nodes.iter().map(|a| a.pos))
            .fold([f32::MAX, f32::MAX], |a, b| [a[0].min(b[0]), a[1].min(b[1])]);
        let d = if min[0] == f32::MAX { [0.0, 0.0] } else { [at[0] - min[0], at[1] - min[1]] };
        let shift = |pos: &mut [f32; 2], views: &mut HashMap<View, [f32; 2]>| {
            pos[0] += d[0];
            pos[1] += d[1];
            for v in views.values_mut() {
                v[0] += d[0];
                v[1] += d[1];
            }
        };

        // Unique names: shader files, script files, controls (rewriting the shaders that read
        // a renamed control).
        for mut node in std::mem::take(&mut sub.nodes) {
            shift(&mut node.pos, &mut node.view_pos);
            let base = node.name.trim_end_matches(char::is_numeric).to_string();
            if self.nodes.iter().any(|x| x.name == node.name) {
                node.name = self.unique_name(&base);
            }
            node.shader = std::path::PathBuf::from(crate::graph::SHADER_DIR).join(format!("{}.glsl", node.name));
            node.dirty = true;
            self.nodes.push(node);
        }
        for mut m in std::mem::take(&mut sub.modulators) {
            shift(&mut m.pos, &mut m.view_pos);
            if self.modulators.iter().any(|x| x.name == m.name) {
                let base = m.name.trim_end_matches(char::is_numeric).to_string();
                m.name = (2..).map(|i| format!("{base}{i}")).find(|c| self.modulators.iter().all(|x| &x.name != c)).unwrap();
            }
            if let ModKind::Script(s) = &mut m.kind {
                s.file = self.free_script_file(&m.name);
                s.dirty = true;
            }
            self.modulators.push(m);
        }
        let mut audio_ids = Vec::new();
        for mut a in std::mem::take(&mut sub.audio_nodes) {
            shift(&mut a.pos, &mut a.view_pos);
            audio_ids.push((a.id - nb, a.id));
            if self.audio_nodes.iter().any(|x| x.name == a.name) {
                let base = a.name.trim_end_matches(char::is_numeric).to_string();
                a.name = (2..).map(|i| format!("{base}{i}")).find(|c| self.audio_nodes.iter().all(|x| &x.name != c)).unwrap();
            }
            self.audio_nodes.push(a);
        }
        for mut param in std::mem::take(&mut sub.params) {
            if self.params.iter().any(|x| x.name == param.name) {
                let old = param.name.clone();
                let base = old.trim_end_matches(char::is_numeric).to_string();
                param.name = (2..).map(|i| format!("{base}{i}")).find(|c| self.params.iter().all(|x| &x.name != c)).unwrap();
                for node in &mut self.nodes {
                    if param.applies_to(node.id) {
                        let src = crate::graph::rename_identifier(&node.source, &old, &param.name);
                        node.set_source(src);
                    }
                }
            }
            self.params.push(param);
        }
        let mut device = sub.devices.remove(0);
        device.name = self.unique_device_name(&device.name);
        let id = device.id;
        self.devices.push(device);
        self.sync_mix();
        Merged { device: id, audio_ids }
    }

    /// Makes the mix nodes match the tracks: four inputs per node, chained, each track blended
    /// over the ones before it at its opacity (a uniform per track, so faders don't recompile).
    pub fn sync_mix(&mut self) {
        let tracks: Vec<(NodeId, String, Blend)> = self
            .devices
            .iter()
            .filter_map(|d| Some((d.picture.filter(|p| self.node(*p).is_some())?, d.mix_uniform(), d.track.blend)))
            .collect();
        // Stage 0 takes four tracks; later stages take the previous stage and three more.
        let mut stages: Vec<Vec<usize>> = Vec::new();
        let mut i = 0;
        while i < tracks.len() {
            let room = if stages.is_empty() { MAX_INPUTS } else { MAX_INPUTS - 1 };
            stages.push((i..(i + room).min(tracks.len())).collect());
            i += room;
        }
        self.mix.retain(|id| self.nodes.iter().any(|n| n.id == *id));
        while self.mix.len() > stages.len() {
            let id = self.mix.pop().unwrap();
            self.remove_node(id);
        }
        let right = self.nodes.iter().map(|n| n.pos[0]).fold(0.0f32, f32::max) + 280.0;
        while self.mix.len() < stages.len() {
            let k = self.mix.len();
            let id = self.add_node("mix", [right, 60.0 + 200.0 * k as f32], "");
            self.mix.push(id);
        }
        for (k, stage) in stages.iter().enumerate() {
            let id = self.mix[k];
            let mut inputs = [None; MAX_INPUTS];
            let mut lines = Vec::new();
            let first = if k == 0 { 0 } else { 1 };
            if k > 0 {
                inputs[0] = Some(self.mix[k - 1]);
                lines.push("    c = texture(iChannel0, uv).rgb; // the tracks before".to_string());
            }
            for (j, t) in stage.iter().enumerate() {
                let (picture, uniform, blend) = &tracks[*t];
                let port = first + j;
                inputs[port] = Some(*picture);
                let b = format!("texture(iChannel{port}, uv).rgb");
                let name = self.devices.iter().find(|d| d.mix_uniform() == *uniform).map_or(String::new(), |d| d.name.clone());
                lines.push(format!("    c = mix(c, {}, {uniform}); // {name}: {}", blend.glsl(&b), blend.label()));
            }
            let source = format!(
                "// The tracks' pictures, each blended over the ones before it at its opacity.\n\
                 // Generated from the tracks view; edits here are replaced.\n\
                 void mainImage(out vec4 fragColor, in vec2 fragCoord) {{\n\
                 \x20   vec2 uv = fragCoord / iResolution.xy;\n\
                 \x20   vec3 c = vec3(0.0);\n{}\n\
                 \x20   fragColor = vec4(clamp(c, 0.0, 1.0), 1.0);\n}}\n",
                lines.join("\n")
            );
            let node = self.node_mut(id).unwrap();
            node.inputs = inputs;
            node.set_source(source);
        }
    }

    /// The opacity uniforms a mix node reads.
    pub fn mix_uniforms(&self, node: NodeId) -> Vec<String> {
        let Some(n) = self.node(node).filter(|_| self.mix.contains(&node)) else { return Vec::new() };
        n.inputs
            .iter()
            .flatten()
            .filter_map(|i| self.devices.iter().find(|d| d.picture == Some(*i)))
            .map(|d| d.mix_uniform())
            .collect()
    }

    /// Track opacities with their modulation, for the renderer to evaluate each frame.
    pub fn mix_levels(&self) -> Vec<MixLevel> {
        self.devices
            .iter()
            .map(|d| MixLevel {
                uniform: d.mix_uniform(),
                base: d.track.opacity.clamp(0.0, 1.0),
                routes: d.track.opacity_mods.clone(),
            })
            .collect()
    }

    /// The level an audio node is summed into the speakers at: its track's volume, or 1.
    /// (Modulated volumes are moved from there by the modulation program, per block.)
    pub fn output_gain(&self, audio_node: NodeId) -> f32 {
        self.device_of(audio_node).map_or(1.0, |d| if d.track.mute { 0.0 } else { d.track.volume.clamp(0.0, 1.0) })
    }

    /// Tracks whose volume is modulated (and not muted): the level and the audio nodes it
    /// sums into the speakers.
    pub fn modulated_volumes(&self) -> Vec<(MixLevel, Vec<NodeId>)> {
        self.devices
            .iter()
            .filter(|d| !d.track.mute && !d.track.volume_mods.is_empty())
            .map(|d| {
                let outs = self
                    .audio_nodes
                    .iter()
                    .filter(|a| a.output && d.members.contains(&a.id))
                    .map(|a| a.id)
                    .collect();
                (MixLevel { uniform: String::new(), base: d.track.volume.clamp(0.0, 1.0), routes: d.track.volume_mods.clone() }, outs)
            })
            .collect()
    }
}

/// Rewrites every node and control id in `g`.
fn remap(g: &mut Graph, n: impl Fn(NodeId) -> NodeId, p: impl Fn(ParamId) -> ParamId) {
    for node in &mut g.nodes {
        node.id = n(node.id);
        for i in node.inputs.iter_mut().flatten() {
            *i = n(*i);
        }
    }
    for a in &mut g.audio_nodes {
        a.id = n(a.id);
        for i in &mut a.inputs {
            *i = n(*i);
        }
    }
    for param in &mut g.params {
        param.id = p(param.id);
        if let Scope::Nodes(ids) = &mut param.scope {
            for i in ids {
                *i = n(*i);
            }
        }
        for r in &mut param.mods {
            r.source = n(r.source);
        }
        for b in &mut param.audio {
            b.node = n(b.node);
        }
        for b in &mut param.scripts {
            b.script = n(b.script);
        }
    }
    for m in &mut g.modulators {
        m.id = n(m.id);
        for r in &mut m.mods {
            r.source = n(r.source);
        }
        if let Some(s) = &mut m.source {
            *s = n(*s);
        }
        match &mut m.kind {
            ModKind::Probe(pr) => {
                if let Some(x) = &mut pr.node {
                    *x = n(*x);
                }
            }
            ModKind::Notes(notes) => {
                if let crate::notes::Target::Instrument(i) = &mut notes.target {
                    *i = n(*i);
                }
            }
            ModKind::Julia(j) => {
                if let Some(c) = &mut j.control {
                    *c = p(*c);
                }
            }
            ModKind::Envelope(e) => {
                if let Trigger::Control(c) = &mut e.trigger {
                    *c = p(*c);
                }
            }
            _ => {}
        }
    }
    for d in &mut g.devices {
        d.id = n(d.id);
        for m in &mut d.members {
            *m = n(*m);
        }
        for c in &mut d.controls {
            *c = p(*c);
        }
        if let Some(x) = &mut d.picture {
            *x = n(*x);
        }
        for r in d.track.opacity_mods.iter_mut().chain(d.track.volume_mods.iter_mut()) {
            r.source = n(r.source);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::ControlKind;

    #[test]
    fn a_device_round_trips_into_another_project_with_fresh_ids() {
        let julia = crate::examples::julia_music();
        let mut g = julia.clone();
        let dev = g.make_device(&[]).unwrap();
        let d = g.device(dev).unwrap();
        assert_eq!(d.members.len(), g.nodes.len() - 1 + g.modulators.len() + g.audio_nodes.len(), "everything but the mix");
        assert_eq!(g.node(d.picture.unwrap()).unwrap().name, "trails1", "the end of the chain");
        assert_eq!(g.mix.len(), 1);
        let sub = g.extract_device(dev).unwrap();

        // Into a project that already has a julia1 node and a `seed` control.
        let mut other = crate::examples::julia_music();
        other.make_device(&[]).unwrap();
        let before = (other.nodes.len(), other.params.len(), other.modulators.len());
        let merged = other.merge_device(sub, [0.0, 900.0]);
        let new = other.device(merged.device).unwrap().clone();
        assert_eq!(other.devices.len(), 2);
        assert_eq!(other.nodes.len(), before.0 + julia.nodes.len());
        assert_eq!(other.params.len(), before.1 + julia.params.len());
        assert_eq!(other.modulators.len(), before.2 + julia.modulators.len());
        // Names are unique and the new shader reads its renamed controls.
        let names: HashSet<&str> = other.params.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names.len(), other.params.len());
        let seed2 = other.params.iter().find(|p| p.name == "seed2").unwrap();
        let reader = other.nodes.iter().find(|n| seed2.applies_to(n.id)).unwrap();
        assert!(reader.source.contains("seed2") && reader.name != "julia1", "{}", reader.name);
        // Everything inside points inside: routes, bindings, the Julia controls.
        let members: HashSet<NodeId> = new.members.iter().copied().collect();
        for p in other.params.iter().filter(|p| new.controls.contains(&p.id)) {
            assert!(p.mods.iter().all(|r| members.contains(&r.source)));
            assert!(p.scripts.iter().all(|b| members.contains(&b.script)));
        }
        for m in other.modulators.iter().filter(|m| members.contains(&m.id)) {
            if let ModKind::Julia(j) = &m.kind {
                assert_eq!(j.control, Some(seed2.id));
            }
        }
        // Every shader still compiles with its (renamed) controls.
        for node in other.nodes.iter().filter(|n| members.contains(&n.id)) {
            let decls: Vec<crate::shaders::ParamDecl> = other
                .params_for(node.id)
                .map(|p| crate::shaders::ParamDecl { name: p.name.clone(), ty: p.kind.glsl_type() })
                .collect();
            crate::shaders::compile_entry(&node.source, &decls, false).unwrap_or_else(|e| panic!("{}: {e}", node.name));
        }
        // Two pictures: one mix node blending both.
        assert_eq!(other.mix.len(), 1);
        assert_eq!(other.mix_uniforms(other.mix[0]).len(), 2);
    }

    #[test]
    fn mix_chains_past_four_tracks() {
        let mut g = Graph::default();
        for i in 0..6 {
            let n = g.add_node("gen", [0.0, i as f32 * 100.0], "void mainImage(out vec4 c, vec2 p) { c = vec4(1.0); }");
            g.make_device(&[n]).unwrap();
        }
        g.device_mut(g.devices[5].id).unwrap().track.blend = Blend::Add;
        g.sync_mix();
        assert_eq!(g.mix.len(), 2);
        let second = g.node(g.mix[1]).unwrap();
        assert_eq!(second.inputs[0], Some(g.mix[0]), "the first stage feeds the second");
        assert!(second.source.contains("c + texture(iChannel2, uv).rgb"), "{}", second.source);
        for id in g.mix.clone() {
            let decls: Vec<crate::shaders::ParamDecl> = g
                .mix_uniforms(id)
                .into_iter()
                .map(|name| crate::shaders::ParamDecl { name, ty: crate::graph::ParamType::Float })
                .collect();
            crate::shaders::compile_entry(&g.node(id).unwrap().source, &decls, false).unwrap();
        }
        // Removing devices removes the mix.
        for id in g.devices.iter().map(|d| d.id).collect::<Vec<_>>() {
            g.ungroup_device(id);
        }
        assert!(g.mix.is_empty());
        assert!(g.nodes.iter().all(|n| n.name.starts_with("gen")));
    }

    #[test]
    fn reordering_tracks_reorders_the_mix_and_is_saved() {
        let mut g = Graph::default();
        let mut pics = Vec::new();
        for i in 0..5 {
            let n = g.add_node("gen", [0.0, i as f32 * 100.0], "void mainImage(out vec4 c, vec2 p) { c = vec4(1.0); }");
            g.make_device(&[n]).unwrap();
            pics.push(n);
        }
        let ids: Vec<NodeId> = g.devices.iter().map(|d| d.id).collect();
        let mix_nodes = g.mix.clone();
        // The last track to the front: the first stage reads it first, the second stage the
        // track that was fourth.
        assert!(g.move_device(ids[4], 0));
        assert!(!g.move_device(ids[4], 0), "already there");
        assert_eq!(g.devices.iter().map(|d| d.id).collect::<Vec<_>>(), [ids[4], ids[0], ids[1], ids[2], ids[3]]);
        assert_eq!(g.mix, mix_nodes, "same mix nodes, rewired");
        let first = g.node(g.mix[0]).unwrap();
        assert_eq!(first.inputs, [Some(pics[4]), Some(pics[0]), Some(pics[1]), Some(pics[2])]);
        let order: Vec<usize> = ids.iter().map(|id| first.source.find(&format!("feedback_mix_{id});")).unwrap_or(usize::MAX)).collect();
        assert!(order[4] < order[0] && order[0] < order[1] && order[1] < order[2], "blended in track order");
        assert_eq!(g.node(g.mix[1]).unwrap().inputs[1], Some(pics[3]));
        // Past the end clamps.
        assert!(g.move_device(ids[4], 99));
        assert_eq!(g.devices.last().unwrap().id, ids[4]);
        // The order is the project's.
        let json = serde_json::to_string(&g).unwrap();
        let back: Graph = serde_json::from_str(&json).unwrap();
        assert_eq!(back.devices.iter().map(|d| d.id).collect::<Vec<_>>(), g.devices.iter().map(|d| d.id).collect::<Vec<_>>());
    }

    #[test]
    fn opacity_modulation_is_a_uniform_value_not_a_recompile() {
        use crate::modulation::{Lfo, Rate, Shape};
        let mut g = Graph::default();
        let n = g.add_node("gen", [0.0; 2], "void mainImage(out vec4 c, vec2 p) { c = vec4(1.0); }");
        let dev = g.make_device(&[n]).unwrap();
        let lfo = g.add_modulator(
            ModKind::Lfo(Lfo { shape: Shape::Saw, rate: Rate::Beats(4.0), phase: 0.0, bipolar: false }),
            [0.0; 2],
        );
        let rev = g.node(g.mix[0]).unwrap().rev;
        let t = &mut g.device_mut(dev).unwrap().track;
        t.opacity = 0.25;
        t.opacity_mods.push(ModRoute::new(lfo, 0.5, 0));
        g.sync_mix();
        assert_eq!(g.node(g.mix[0]).unwrap().rev, rev, "the mix source doesn't change");
        let clock = crate::modulation::Clock { beat: 2.0, seconds: 1.0 };
        let (values, _) = crate::modulation::evaluate(&g.params, &g.modulators, &g.mix_levels(), clock, &HashMap::new(), &HashMap::new());
        let uniform = g.device(dev).unwrap().mix_uniform();
        assert!((values[&uniform][0] - 0.5).abs() < 1e-6, "0.25 + 0.5 * saw(0.5): {:?}", values[&uniform]);

        // A device keeps its own routes when saved and loaded elsewhere (ids remapped).
        g.device_mut(dev).unwrap().members.push(lfo);
        let sub = g.extract_device(dev).unwrap();
        let mut other = Graph::default();
        other.add_node("x", [0.0; 2], "");
        let merged = other.merge_device(sub, [0.0, 0.0]);
        let d = other.device(merged.device).unwrap();
        assert_eq!(d.track.opacity_mods.len(), 1);
        assert!(other.modulator(d.track.opacity_mods[0].source).is_some());
    }

    #[test]
    fn scope_all_controls_stay_with_their_device() {
        let mut g = Graph::default();
        let a = g.add_node("a", [0.0, 0.0], "");
        let k = g.add_param(ControlKind::Knob, Scope::All);
        let dev = g.make_device(&[a]).unwrap();
        g.device_mut(dev).unwrap().controls.push(k);
        let sub = g.extract_device(dev).unwrap();
        assert_eq!(sub.params[0].scope, Scope::Nodes(vec![a]));
    }
}
