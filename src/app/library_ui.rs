//! The node library panel on the left of the graph.

use crate::modulation::ModKind;

use super::*;

const LIBRARY_W: f32 = 230.0;

/// In `ModKind::NAMES` order.
const MOD_DESCRIPTIONS: [&str; 9] = [
    "Periodic wave, synced to the beat or free in Hz.",
    "Attack/decay/sustain/release, fired by hand or every N beats.",
    "A step sequencer; draw the steps in its plot.",
    "Sample-and-hold noise with optional glide.",
    "Follows the level of a frequency band of the audio input.",
    "Features of a Julia set: connected, tension, period, or its orbit stepped along the beat.",
    "Plays notes from what's routed in (pitch, gate, velocity) to an instrument or MIDI out.",
    "Measures a node's image (brightness, motion, centre…) or reads its shader's outputs.",
    "Your own system in a few lines of GLSL: state, knobs, outputs and notes (hit).",
];

impl FeedbackApp {
    /// Adds a node from a preset in the middle of the view, fed by the selected node and
    /// wired into itself if the preset asks for feedback.
    fn add_preset(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.checkpoint();
        let Some(preset) = self.library.get(index).cloned() else { return };
        let pos = [
            self.graph_centre()[0] - NODE_W / 2.0,
            self.graph_centre()[1] - 80.0,
        ];
        let id = self.graph.add_node(&preset.node_name(), self.free_spot(pos), &preset.source);
        if let (Some(from), true) = (self.selected, preset.uses_input0()) {
            self.graph.connect(from, id, 0);
        }
        if let Some(port) = preset.self_input() {
            self.graph.connect(id, id, port);
        }
        self.selection = BTreeSet::from([id]);
        self.select(Some(id), window, cx);
        self.push_scene();
        cx.notify();
    }

    pub(super) fn save_to_library(&mut self, id: NodeId, cx: &mut Context<Self>) {
        let Some(node) = self.graph.node(id) else { return };
        self.status = Some(match library::save(&self.project_dir, &node.name, &node.source) {
            Ok(path) => {
                self.library = library::load(&self.project_dir);
                format!("saved to {}", path.display()).into()
            }
            Err(e) => format!("could not save to library: {e:#}").into(),
        });
        cx.notify();
    }

    pub(super) fn render_library(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut categories: Vec<&str> = Vec::new();
        for p in &self.library {
            if !categories.contains(&p.category.as_str()) {
                categories.push(&p.category);
            }
        }

        div()
            .id("library")
            .w(px(LIBRARY_W))
            .flex_shrink_0()
            .h_full()
            .overflow_y_scroll()
            .bg(rgb(colors::PANEL))
            .border_r_1()
            .border_color(rgb(colors::BORDER))
            .pb_4()
            .child(
                div()
                    .px_3()
                    .pt_2()
                    .pb_1()
                    .text_xs()
                    .text_color(rgb(colors::MUTED))
                    .child("Click to add. The selected node feeds iChannel0."),
            )
            .child(
                div()
                    .px_3()
                    .pt_3()
                    .pb_1()
                    .text_xs()
                    .text_color(rgb(MOD_COLOR))
                    .child("MODULATORS"),
            )
            .children(MOD_DESCRIPTIONS.iter().enumerate().map(|(i, description)| {
                div()
                    .id(("modulator", i))
                    .mx_1()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors::NODE)))
                    .child(div().text_sm().text_color(rgb(colors::TEXT)).child(ModKind::NAMES[i]))
                    .child(div().text_xs().text_color(rgb(colors::MUTED)).child(*description))
                    .on_click(cx.listener(move |this, _, _, cx| this.add_modulator(i, cx)))
            }))
            .child(
                div()
                    .px_3()
                    .pt_3()
                    .pb_1()
                    .text_xs()
                    .text_color(rgb(MOD_COLOR))
                    .child("SCRIPTS"),
            )
            .children(self.script_library.iter().enumerate().map(|(i, s)| {
                div()
                    .id(("script-preset", i))
                    .mx_1()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|st| st.bg(rgb(colors::NODE)))
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .text_sm()
                            .text_color(rgb(colors::TEXT))
                            .child(s.name.clone())
                            .when(!s.builtin, |d| d.child(div().text_xs().text_color(rgb(colors::MUTED)).child("yours"))),
                    )
                    .child(div().text_xs().text_color(rgb(colors::MUTED)).child(s.description.clone()))
                    .on_click(cx.listener(move |this, _, window, cx| this.add_script_preset(i, window, cx)))
            }))
            .child(
                div()
                    .px_3()
                    .pt_3()
                    .pb_1()
                    .text_xs()
                    .text_color(rgb(colors::PORT_OUT))
                    .child("DEVICES"),
            )
            .when(self.device_library.is_empty(), |d| {
                d.child(
                    div()
                        .px_3()
                        .text_xs()
                        .text_color(rgb(colors::MUTED))
                        .child("None saved yet: make one in TRACKS, then → library on its track."),
                )
            })
            .children(self.device_library.iter().enumerate().map(|(i, p)| {
                let preset = p.clone();
                div()
                    .id(("device-preset", i))
                    .mx_1()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|st| st.bg(rgb(colors::NODE)))
                    .child(div().text_sm().text_color(rgb(colors::TEXT)).child(p.name.clone()))
                    .child(div().text_xs().text_color(rgb(colors::MUTED)).child("adds it as a new track"))
                    .on_click(cx.listener(move |this, _, _, cx| this.load_device(preset.clone(), cx)))
            }))
            .child(
                div()
                    .px_3()
                    .pt_3()
                    .pb_1()
                    .text_xs()
                    .text_color(rgb(audio_nodes_ui::AUDIO_COLOR))
                    .child("AUDIO"),
            )
            .children(crate::engine::NodeKind::ALL.iter().enumerate().map(|(i, kind)| {
                let kind = *kind;
                div()
                    .id(("audio-kind", i))
                    .mx_1()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors::NODE)))
                    .child(div().text_sm().text_color(rgb(colors::TEXT)).child(kind.label()))
                    .child(div().text_xs().text_color(rgb(colors::MUTED)).child(kind.description()))
                    .on_click(cx.listener(move |this, _, _, cx| this.add_audio_node(kind, cx)))
            }))
            .child(
                div()
                    .id("vst3-header")
                    .px_3()
                    .pt_3()
                    .pb_1()
                    .text_xs()
                    .cursor_pointer()
                    .text_color(rgb(audio_nodes_ui::AUDIO_COLOR))
                    .child(if self.plugin_catalog.is_empty() {
                        "VST3 PLUGINS · scanning…".to_string()
                    } else {
                        format!("VST3 PLUGINS ({}) {}", self.plugin_catalog.len(), if self.show_plugins { "▾" } else { "▸" })
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_plugins = !this.show_plugins;
                        cx.notify();
                    })),
            )
            .when(self.show_plugins, |d| {
                d.children(self.plugin_catalog.iter().enumerate().map(|(i, p)| {
                    let entry = p.clone();
                    div()
                        .id(("plugin", i))
                        .mx_1()
                        .px_2()
                        .py(px(2.))
                        .rounded_md()
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(colors::NODE)))
                        .flex()
                        .gap_1()
                        .child(div().text_sm().text_color(rgb(colors::TEXT)).child(p.name.clone()))
                        .child(div().flex_1())
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(colors::MUTED))
                                .child(match (p.instrument, p.vendor.is_empty()) {
                                    (true, true) => "inst".to_string(),
                                    (false, true) => "fx".to_string(),
                                    (i, false) => format!("{} · {}", if i { "inst" } else { "fx" }, p.vendor),
                                }),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.add_plugin(entry.clone(), cx)))
                }))
            })
            .children(categories.into_iter().map(|category| {
                div()
                    .child(
                        div()
                            .px_3()
                            .pt_3()
                            .pb_1()
                            .text_xs()
                            .text_color(rgb(colors::ACCENT))
                            .child(category.to_uppercase()),
                    )
                    .children(
                        self.library
                            .iter()
                            .enumerate()
                            .filter(|(_, p)| p.category == category)
                            .map(|(i, p)| {
                                let feedback = p.self_input().is_some();
                                div()
                                    .id(("preset", i))
                                    .mx_1()
                                    .px_2()
                                    .py_1()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(rgb(colors::NODE)))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .text_sm()
                                            .text_color(rgb(colors::TEXT))
                                            .child(p.name.clone())
                                            .when(feedback, |d| {
                                                d.child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(rgb(colors::PORT_OUT))
                                                        .child("↻"),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(colors::MUTED))
                                            .child(p.description.clone()),
                                    )
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.add_preset(i, window, cx)
                                    }))
                            }),
                    )
            }))
    }
}
