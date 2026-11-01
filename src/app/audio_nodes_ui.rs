//! Audio nodes (instruments and effects) in the graph, and keeping the engine in step with
//! them: processors, parameters, routing, instrument MIDI and the audio-side modulation
//! program.

use crate::engine::modprog::ModProgram;
use crate::engine::{Command, NodeKind, Routing};
use crate::graph::{AudioBinding, AudioKind, MidiIn};

use super::*;

/// Audio ports, wires and highlights.
pub(super) const AUDIO_COLOR: u32 = 0xe86fb0;

/// What the engine currently has for the graph's audio nodes.
#[derive(Default)]
pub(super) struct AudioSync {
    slots: HashMap<NodeId, (usize, AudioKind)>,
    sent: HashMap<(NodeId, u32), f32>,
    program: Option<ModProgram>,
}

impl FeedbackApp {
    /// Brings the engine in line with the graph's audio nodes. Cheap when nothing changed;
    /// called every frame.
    pub(super) fn sync_audio(&mut self) {
        let Some(engine) = self.audio.engine.as_mut() else { return };
        let sample_rate = engine.sample_rate as f32;
        let sync = &mut self.audio_sync;

        // Removed (or retyped) nodes.
        let gone: Vec<NodeId> = sync
            .slots
            .iter()
            .filter(|(id, (_, kind))| self.graph.audio_node(**id).is_none_or(|n| n.kind != *kind))
            .map(|(id, _)| *id)
            .collect();
        for id in gone {
            if let Some((slot, _)) = sync.slots.remove(&id) {
                engine.remove(slot);
            }
            sync.sent.retain(|(n, _), _| *n != id);
        }

        // Controls bound to a parameter drive it through the modulation program instead.
        let bound: HashSet<(NodeId, u32)> =
            self.graph.params.iter().flat_map(|p| p.audio.iter().map(|b| (b.node, b.index))).collect();

        for node in &self.graph.audio_nodes {
            let slot = match sync.slots.get(&node.id) {
                Some((slot, _)) => *slot,
                None => {
                    let processor = match &node.kind {
                        AudioKind::Native(k) => k.create(sample_rate),
                    };
                    let Some(slot) = engine.add(processor) else { continue };
                    sync.slots.insert(node.id, (slot, node.kind.clone()));
                    slot
                }
            };
            for (i, v) in node.params.iter().enumerate() {
                let key = (node.id, i as u32);
                if !bound.contains(&key) && sync.sent.get(&key) != Some(v) {
                    engine.send(Command::Param { slot, index: i as u32, value: *v });
                    sync.sent.insert(key, *v);
                }
            }
        }

        // Routing: every node after its inputs; outputs to the master; instrument MIDI.
        let mut routing = Routing::default();
        for id in self.graph.audio_order() {
            let (Some(node), Some((slot, _))) = (self.graph.audio_node(id), sync.slots.get(&id)) else { continue };
            let inputs = node.inputs.iter().filter_map(|i| sync.slots.get(i).map(|(s, _)| *s)).collect();
            routing.order.push((*slot, inputs));
            if node.output {
                routing.master.push(*slot);
            }
            if node.kind.instrument() {
                match &node.midi {
                    MidiIn::None => {}
                    MidiIn::All => routing.midi.push((*slot, None)),
                    MidiIn::Port(name) => routing.midi.push((*slot, Some(self.midi.hub.port_id(name)))),
                }
            }
        }
        self.audio.set_graph_routing(routing);

        // Modulation for bound parameters, resent only when it changed.
        let slots: HashMap<NodeId, usize> = sync.slots.iter().map(|(id, (s, _))| (*id, *s)).collect();
        let program = ModProgram::compile(&self.graph, &slots, &self.mod_band_levels);
        let changed = match (&program, &sync.program) {
            (Some(a), Some(b)) => !a.same_as(b),
            (None, None) => false,
            _ => true,
        };
        if changed {
            if let Some(engine) = self.audio.engine.as_mut() {
                engine.send(Command::Program(program.clone().map(Box::new)));
            }
            self.audio_sync.program = program;
        }
    }

    pub(super) fn add_audio_node(&mut self, kind: NodeKind, cx: &mut Context<Self>) {
        let b = self.graph_bounds.get();
        let pos = [
            f32::from(b.size.width) / 2.0 - f32::from(self.pan.x) - NODE_W / 2.0,
            f32::from(b.size.height) / 2.0 - f32::from(self.pan.y) - 60.0,
        ];
        let id = self.graph.add_audio_node(kind, self.free_spot(pos));
        // An effect goes after the selected audio node, taking over its output.
        if !kind.instrument() {
            let from = self.selection.iter().copied().find(|s| self.graph.audio_node(*s).is_some());
            if let Some(from) = from {
                if self.graph.connect_audio(from, id).is_ok() {
                    if let Some(n) = self.graph.audio_node_mut(from) {
                        n.output = false;
                    }
                }
            }
        }
        // Instruments default to the keyboard-like inputs rather than every port.
        if kind.instrument() {
            let keyboard = self.midi.hub.input_status.iter().map(|(n, _)| n.clone()).find(|n| {
                let n = n.to_lowercase();
                (n.contains("keylab") || n.contains("kl essential") || n.contains("minilab")) && !n.starts_with("midiin")
            });
            if let (Some(k), Some(node)) = (keyboard, self.graph.audio_node_mut(id)) {
                node.midi = MidiIn::Port(k);
            }
        }
        if self.audio.source == crate::audio::Source::None {
            self.audio.source = crate::audio::Source::Output;
        }
        self.selection = BTreeSet::from([id]);
        let name = self.graph.audio_node(id).map(|n| n.name.clone()).unwrap_or_default();
        self.status = Some(
            if self.audio.engine.is_none() {
                format!("added {name}, but the audio engine isn't running")
            } else if kind.instrument() {
                format!("added {name}; play it from MIDI (its MIDI chip picks the input)")
            } else {
                format!("added {name}; wire an audio output into it")
            }
            .into(),
        );
        self.push_scene();
        cx.notify();
    }

    pub(super) fn delete_audio_node(&mut self, id: NodeId, cx: &mut Context<Self>) {
        self.graph.remove_audio_node(id);
        self.selection.remove(&id);
        cx.notify();
    }

    /// Port centre (graph-local). `out`: right edge; else the input on the left.
    pub(super) fn audio_port_pos(&self, id: NodeId, out: bool) -> Option<Point<Pixels>> {
        let n = self.graph.audio_node(id)?;
        let p = n.pos_in(self.graph_view);
        Some(point(px(p[0] + if out { NODE_W } else { 0.0 }), px(p[1] + HEADER_H / 2.0)) + self.pan)
    }

    /// Which control (if any) is bound to a node parameter.
    fn binding_of(&self, node: NodeId, index: u32) -> Option<&crate::graph::Param> {
        self.graph.params.iter().find(|p| p.audio.contains(&AudioBinding { node, index }))
    }

    /// Makes a control for a node parameter, so MIDI, modulators and snapshots can drive it
    /// (and shaders can read it too, by adding nodes to its scope).
    fn expose_param(&mut self, node: NodeId, index: u32, cx: &mut Context<Self>) {
        if let Some(p) = self.binding_of(node, index) {
            self.status = Some(format!("already a control: {}", p.name).into());
            cx.notify();
            return;
        }
        let Some(n) = self.graph.audio_node(node) else { return };
        let AudioKind::Native(kind) = n.kind.clone();
        let Some(desc) = kind.params().get(index as usize) else { return };
        let value = n.params.get(index as usize).copied().unwrap_or(desc.default);
        let base: String = format!("{}_{}", n.name, desc.name)
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let name = (1..)
            .map(|i| if i == 1 { base.clone() } else { format!("{base}{i}") })
            .find(|n| self.graph.params.iter().all(|p| &p.name != n))
            .unwrap();
        let id = self.graph.add_param(ControlKind::Knob, Scope::Nodes(Vec::new()));
        if let Some(p) = self.graph.param_mut(id) {
            p.name = name.clone();
            p.value = [value, 0.0];
            p.default = [desc.default, 0.0];
            p.audio.push(AudioBinding { node, index });
        }
        self.status = Some(format!("{name} is now a control: map it, modulate it, or add shader nodes to its scope").into());
        self.push_scene();
        cx.notify();
    }

    pub(super) fn drag_audio_param(&mut self, node: NodeId, index: u32, start: f32, dx: f32) {
        if let Some(v) = self.graph.audio_node_mut(node).and_then(|n| n.params.get_mut(index as usize)) {
            *v = (start + dx / 150.0).clamp(0.0, 1.0);
        }
    }

    pub(super) fn render_audio_node(&self, id: NodeId, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let n = self.graph.audio_node(id).unwrap();
        let p = n.pos_in(self.graph_view);
        let pos = point(px(p[0]), px(p[1])) + self.pan;
        let selected = self.selection.contains(&id);
        let AudioKind::Native(kind) = n.kind.clone();
        let output = n.output;
        let instrument = n.kind.instrument();

        let chip = |key: String, label: String, color: u32| {
            div()
                .id(SharedString::from(key))
                .px_1()
                .rounded_sm()
                .text_xs()
                .whitespace_nowrap()
                .cursor_pointer()
                .text_color(rgb(color))
                .bg(rgb(colors::BG))
                .hover(|s| s.bg(rgb(colors::BORDER)))
                .child(label)
        };

        let params = kind.params().iter().enumerate().map(|(i, desc)| {
            let index = i as u32;
            let (label, color) = match self.binding_of(id, index) {
                Some(p) => {
                    let v = self.modulated_value(p).map_or(p.normalized(0), |v| {
                        if p.max == p.min { 0.0 } else { (v[0] - p.min) / (p.max - p.min) }
                    });
                    (format!("{} {} ↔{}", desc.name, (desc.display)(v), p.name), MOD_COLOR)
                }
                None => {
                    let v = n.params.get(i).copied().unwrap_or(desc.default);
                    (format!("{} {}", desc.name, (desc.display)(v)), colors::TEXT)
                }
            };
            let start = n.params.get(i).copied().unwrap_or(desc.default);
            chip(format!("ap-{id}-{i}"), label, color).cursor_ew_resize().on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if ev.modifiers.control {
                        this.expose_param(id, index, cx);
                    } else if ev.click_count >= 2 {
                        let default = desc_default(id, index, this);
                        this.drag_audio_param(id, index, default, 0.0);
                        cx.notify();
                    } else {
                        this.drag = Some(Drag::AudioParam { id, index, start_x: ev.position.x, start });
                        cx.notify();
                    }
                }),
            )
        });

        let midi_label = match &n.midi {
            MidiIn::None => "MIDI off".to_string(),
            MidiIn::All => "MIDI all".to_string(),
            MidiIn::Port(p) => format!("MIDI {}", midi_ui::short_device(p)),
        };
        let ports: Vec<String> = self.midi.hub.input_status.iter().map(|(n, _)| n.clone()).collect();

        div()
            .id(SharedString::from(format!("audio-{id}")))
            .absolute()
            .left(pos.x)
            .top(pos.y)
            .w(px(NODE_W))
            .child(
                div()
                    .rounded_md()
                    .overflow_hidden()
                    .border_1()
                    .border_color(rgb(if selected { colors::ACCENT } else { colors::BORDER }))
                    .bg(rgb(0x2b2330))
                    .shadow_md()
                    .pb_1()
                    .child(
                        div()
                            .h(px(HEADER_H))
                            .px_2()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_sm()
                            .child(div().size(px(8.)).rounded_full().bg(rgb(AUDIO_COLOR)))
                            .child(div().child(n.name.clone()))
                            .child(div().flex_1().text_xs().text_color(rgb(colors::MUTED)).child(n.kind.label()))
                            .child(
                                chip(format!("aout-{id}"), "OUT".into(), if output { AUDIO_COLOR } else { colors::MUTED })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            if let Some(n) = this.graph.audio_node_mut(id) {
                                                n.output = !n.output;
                                            }
                                            cx.notify();
                                        }),
                                    ),
                            )
                            .child(chip(format!("adel-{id}"), "×".into(), colors::MUTED).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.delete_audio_node(id, cx);
                                }),
                            )),
                    )
                    .child(
                        div()
                            .px_2()
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .when(instrument, |d| {
                                d.child(chip(format!("amidi-{id}"), midi_label, colors::PORT_OUT).on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        if let Some(n) = this.graph.audio_node_mut(id) {
                                            // All, each port, off.
                                            let mut options = vec![MidiIn::All];
                                            options.extend(ports.iter().cloned().map(MidiIn::Port));
                                            options.push(MidiIn::None);
                                            let i = options.iter().position(|o| *o == n.midi).unwrap_or(0);
                                            n.midi = options[(i + 1) % options.len()].clone();
                                        }
                                        cx.notify();
                                    }),
                                ))
                            })
                            .children(params),
                    ),
            )
            .when(!instrument, |d| {
                d.child(
                    port_dot(AUDIO_COLOR, !n.inputs.is_empty())
                        .left(px(-PORT / 2.0))
                        .top(px(HEADER_H / 2.0 - PORT / 2.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                // Grabbing a wired input picks up its last wire.
                                let from = this.graph.audio_node_mut(id).and_then(|n| n.inputs.pop());
                                if let Some(from) = from {
                                    this.drag = Some(Drag::AudioWire { from, mouse: this.local(ev.position) });
                                }
                                cx.notify();
                            }),
                        )
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                if let Some(Drag::AudioWire { from, .. }) = this.drag {
                                    this.drag = None;
                                    match this.graph.connect_audio(from, id) {
                                        Ok(()) => {
                                            // Wiring into an effect usually means "through it".
                                            if let Some(n) = this.graph.audio_node_mut(from) {
                                                n.output = false;
                                            }
                                        }
                                        Err(e) => this.status = Some(e.into()),
                                    }
                                    cx.notify();
                                }
                            }),
                        ),
                )
            })
            .child(
                port_dot(AUDIO_COLOR, true)
                    .left(px(NODE_W - PORT / 2.0))
                    .top(px(HEADER_H / 2.0 - PORT / 2.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.drag = Some(Drag::AudioWire { from: id, mouse: this.local(ev.position) });
                            cx.notify();
                        }),
                    ),
            )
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
                        .audio_node(id)
                        .map(|n| {
                            let p = n.pos_in(this.graph_view);
                            point(px(p[0]), px(p[1])) + this.pan
                        })
                        .unwrap_or_default();
                    this.drag = Some(Drag::AudioNode { id, grab: local - node_pos });
                    cx.notify();
                }),
            )
    }
}

fn desc_default(node: NodeId, index: u32, app: &FeedbackApp) -> f32 {
    match app.graph.audio_node(node).map(|n| n.kind.clone()) {
        Some(AudioKind::Native(k)) => k.params().get(index as usize).map_or(0.5, |d| d.default),
        None => 0.5,
    }
}
