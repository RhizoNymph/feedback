//! Devices as tracks (ADR-63, ADR-64): the TRACKS view (a column per device with its picture,
//! opacity and blend, volume and mute, and the mix at the end), making devices from the
//! selection, saving and loading them, and the script library.

use crate::device::Blend;
use crate::library::{self, DevicePreset};
use crate::mapping::Target;
use crate::modulation::{ModKind, ModRoute};

use super::modulators_ui::{RouteOwner, chip};
use super::*;

const TRACK_W: f32 = 220.0;
const MEDIA_H: f32 = 124.0;

/// A track fader being dragged.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum TrackField {
    Volume,
    Opacity,
}

impl TrackField {
    /// The MIDI target for this fader on track `id`.
    fn target(self, id: NodeId) -> Target {
        match self {
            TrackField::Volume => Target::TrackVolume(id),
            TrackField::Opacity => Target::TrackOpacity(id),
        }
    }

    fn label(self) -> &'static str {
        match self {
            TrackField::Volume => "volume",
            TrackField::Opacity => "opacity",
        }
    }
}

impl FeedbackApp {
    /// Groups the selection (or everything not yet in a device) into a device.
    pub(super) fn make_device(&mut self, cx: &mut Context<Self>) {
        self.checkpoint();
        // One selected node is just where the editor is; two or more is a choice.
        let selection: Vec<NodeId> = if self.selection.len() >= 2 { self.selection.iter().copied().collect() } else { Vec::new() };
        match self.graph.make_device(&selection) {
            Ok(id) => {
                let d = self.graph.device(id).unwrap();
                self.status = Some(
                    format!(
                        "made the device {} ({} parts, {} controls); double-click its name to rename it",
                        d.name,
                        d.members.len(),
                        d.controls.len()
                    )
                    .into(),
                );
                self.focus_track = Some(id);
            }
            Err(e) => self.status = Some(e.into()),
        }
        self.push_scene();
        cx.notify();
    }

    /// Dissolves a device (its nodes stay).
    fn ungroup(&mut self, id: NodeId, cx: &mut Context<Self>) {
        self.checkpoint();
        self.graph.ungroup_device(id);
        if self.focus_track == Some(id) {
            self.focus_track = None;
        }
        self.push_scene();
        cx.notify();
    }

    /// Clicking a track: the control bar (and the encoders) show its face. Again: everything.
    pub(super) fn focus_device(&mut self, id: NodeId, cx: &mut Context<Self>) {
        self.focus_track = if self.focus_track == Some(id) { None } else { Some(id) };
        self.push_page = 0;
        self.bar_selection.clear();
        self.status = Some(match self.focus_track.and_then(|d| self.graph.device(d)) {
            Some(d) => format!("the control bar shows {}'s controls (click the track again for all)", d.name).into(),
            None => "the control bar shows every control".into(),
        });
        cx.notify();
    }

    /// The controls in the bar: the focused track's face, or all of them.
    pub(super) fn bar_params(&self) -> Vec<&crate::graph::Param> {
        match self.focus_track.and_then(|d| self.graph.device(d)) {
            Some(d) => d.controls.iter().filter_map(|id| self.graph.param(*id)).collect::<Vec<_>>(),
            None => self.graph.params.iter().collect::<Vec<_>>(),
        }
        .into_iter()
        // Controls moved into a node's panel are shown there instead.
        .filter(|p| p.home.is_none())
        .collect()
    }

    /// Writes a device to the library (`<library>/devices/<name>/`), plugin states included.
    pub(super) fn save_device(&mut self, id: NodeId, cx: &mut Context<Self>) {
        let result = (|| -> anyhow::Result<std::path::PathBuf> {
            let mut sub = self.graph.extract_device(id).ok_or_else(|| anyhow::anyhow!("no such device"))?;
            let name = self.graph.device(id).map(|d| d.name.clone()).unwrap_or_default();
            let dir = library::device_dir(&name)?;
            if dir.exists() {
                std::fs::remove_dir_all(&dir)?;
            }
            for n in &mut sub.nodes {
                n.dirty = true;
            }
            for m in &mut sub.modulators {
                if let ModKind::Script(s) = &mut m.kind {
                    s.dirty = true;
                }
            }
            sub.save(&dir)?;
            // Plugins: their current state, copied under the same ids.
            let _ = self.save_plugin_states();
            let from = self.project_dir.join(crate::graph::PLUGIN_STATE_DIR);
            for a in &sub.audio_nodes {
                for ext in ["vststate", "clapstate"] {
                    let f = from.join(format!("{}.{ext}", a.id));
                    if f.exists() {
                        std::fs::create_dir_all(dir.join(crate::graph::PLUGIN_STATE_DIR))?;
                        std::fs::copy(&f, dir.join(crate::graph::PLUGIN_STATE_DIR).join(format!("{}.{ext}", a.id)))?;
                    }
                }
            }
            Ok(dir)
        })();
        self.status = Some(match result {
            Ok(dir) => {
                self.device_library = library::devices();
                format!("saved the device to {}", dir.display()).into()
            }
            Err(e) => format!("couldn't save the device: {e:#}").into(),
        });
        cx.notify();
    }

    /// Loads a saved device (or any project) into this one as a new track.
    pub(super) fn load_device(&mut self, preset: DevicePreset, cx: &mut Context<Self>) {
        let sub = match Graph::load(&preset.dir) {
            Ok(g) => g,
            Err(e) => {
                self.status = Some(format!("couldn't load {}: {e:#}", preset.name).into());
                cx.notify();
                return;
            }
        };
        self.checkpoint();
        // Below everything that's there.
        let bottom = self
            .graph
            .nodes
            .iter()
            .map(|n| n.pos[1])
            .chain(self.graph.modulators.iter().map(|m| m.pos[1]))
            .chain(self.graph.audio_nodes.iter().map(|a| a.pos[1]))
            .fold(0.0f32, f32::max);
        let merged = self.graph.merge_device(sub, [40.0, bottom + 260.0]);
        // Plugin states follow their nodes' new ids.
        let to = self.project_dir.join(crate::graph::PLUGIN_STATE_DIR);
        for (old, new) in &merged.audio_ids {
            for ext in ["vststate", "clapstate"] {
                let f = preset.dir.join(crate::graph::PLUGIN_STATE_DIR).join(format!("{old}.{ext}"));
                if f.exists() {
                    let _ = std::fs::create_dir_all(&to);
                    let _ = std::fs::copy(&f, to.join(format!("{new}.{ext}")));
                }
            }
        }
        if let Some(d) = self.graph.device(merged.device) {
            self.status = Some(format!("loaded {} as a track (save the project to keep its files)", d.name).into());
        }
        self.focus_track = Some(merged.device);
        self.push_scene();
        cx.notify();
    }

    /// Adds a Script modulator from the script library.
    pub(super) fn add_script_preset(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(preset) = self.script_library.get(index).cloned() else { return };
        self.checkpoint();
        let pos = self.free_spot([self.graph_centre()[0] - NODE_W / 2.0, self.graph_centre()[1]]);
        let id = self.graph.add_script(&preset.name, &preset.source, pos);
        self.selection = BTreeSet::from([id]);
        self.select(Some(id), window, cx);
        let name = self.graph.modulator(id).map(|m| m.name.clone()).unwrap_or_default();
        self.status = Some(format!("added {name}; its knobs are on the node (Alt+K on a uniform line puts one in the bar)").into());
        self.push_scene();
        cx.notify();
    }

    /// The open script, into the user library.
    pub(super) fn save_script_to_library(&mut self, id: NodeId, cx: &mut Context<Self>) {
        let Some(m) = self.graph.modulator(id) else { return };
        let ModKind::Script(s) = &m.kind else { return };
        let name = s.file.file_stem().map_or(m.name.clone(), |f| f.to_string_lossy().into_owned());
        self.status = Some(match library::save_script(&name, &s.source) {
            Ok(path) => {
                self.script_library = library::scripts();
                format!("saved to {} (it's under SCRIPTS in the library, in every project)", path.display()).into()
            }
            Err(e) => format!("couldn't save the script: {e:#}").into(),
        });
        cx.notify();
    }

    pub(super) fn drag_track(&mut self, id: NodeId, field: TrackField, start: f32, dx: f32) {
        if let Some(d) = self.graph.device_mut(id) {
            let v = (start + dx / 150.0).clamp(0.0, 1.0);
            match field {
                TrackField::Volume => d.track.volume = v,
                TrackField::Opacity => d.track.opacity = v,
            }
        }
    }

    /// A track's routes into a fader.
    fn track_routes(&self, id: NodeId, field: TrackField) -> &[ModRoute] {
        match (self.graph.device(id), field) {
            (Some(d), TrackField::Opacity) => &d.track.opacity_mods,
            (Some(d), TrackField::Volume) => &d.track.volume_mods,
            (None, _) => &[],
        }
    }

    /// Where the modulation has the fader now (as of the last frame), when it's modulated.
    fn modulated_level(&self, id: NodeId, field: TrackField, base: f32) -> Option<f32> {
        let routes = self.track_routes(id, field);
        if routes.is_empty() {
            return None;
        }
        Some(routes.iter().fold(base, |t, r| t + r.depth * self.route_value(r)).clamp(0.0, 1.0))
    }

    /// Routes a modulator output into a track fader (from the fader's ~ list).
    fn route_to_track(&mut self, id: NodeId, field: TrackField, source: NodeId, output: u8, cx: &mut Context<Self>) {
        self.checkpoint();
        let name = self.output_name(source, output);
        let track = self.graph.device(id).map(|d| d.name.clone()).unwrap_or_default();
        if let Some(routes) = self.routes_mut(RouteOwner::Track(id, field)) {
            if !routes.iter().any(|r| r.source == source && r.output == output) {
                routes.push(ModRoute { source, depth: 0.5, axis: 0, output });
            }
            self.status = Some(
                format!("{name} → {track} {}; drag the chip sideways for depth, double-click it to flip", field.label()).into(),
            );
        }
        self.track_mod_picker = None;
        self.push_scene();
        cx.notify();
    }

    fn render_fader(&self, id: NodeId, field: TrackField, value: f32, color: u32, cx: &mut Context<Self>) -> impl IntoElement {
        let label = field.label();
        let modulated = self.modulated_level(id, field, value);
        let learning = self.learning(&field.target(id));
        div()
            .id(SharedString::from(format!("fader-{id}-{label}")))
            .flex()
            .items_center()
            .gap_2()
            .h(px(20.))
            .cursor_ew_resize()
            .child(
                div()
                    .w(px(52.))
                    .text_xs()
                    .text_color(rgb(if learning { colors::PORT_OUT } else { colors::MUTED }))
                    .child(label),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .h(px(6.))
                    .rounded_full()
                    .bg(rgb(colors::BG))
                    .when(learning, |d| d.border_1().border_color(rgb(colors::PORT_OUT)))
                    .child(div().h_full().w(relative(value)).rounded_full().bg(rgb(color)))
                    .children(modulated.map(|m| {
                        // Where the modulation has it now.
                        div().absolute().top(px(-2.)).h(px(10.)).w(px(2.)).left(relative(m)).bg(rgb(MOD_COLOR))
                    })),
            )
            .child(div().w(px(34.)).text_right().text_xs().child(format!("{:.0}%", modulated.unwrap_or(value) * 100.0)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if this.midi.learn.is_some() {
                        // In MIDI learn, the fader is the target.
                        this.arm_learn(field.target(id), cx);
                        return;
                    }
                    this.checkpoint();
                    this.drag = Some(Drag::Track { id, field, start_x: ev.position.x, start: value });
                    cx.notify();
                }),
            )
    }

    /// A fader's route chips, and (when its ~ chip is on) the modulators to pick from.
    fn render_fader_mods(&self, id: NodeId, field: TrackField, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.track_mod_picker == Some((id, field));
        let routes = self.track_routes(id, field).to_vec();
        let mut outputs: Vec<(NodeId, u8, String)> = Vec::new();
        if open {
            for m in &self.graph.modulators {
                let n = match &m.kind {
                    ModKind::Script(s) => s.interface().1.len().max(1),
                    _ => 1,
                };
                for k in 0..n as u8 {
                    if !routes.iter().any(|r| r.source == m.id && r.output == k) {
                        outputs.push((m.id, k, self.output_name(m.id, k)));
                    }
                }
            }
        }
        let key = format!("{id}-{}", field.label());
        div()
            .flex()
            .flex_col()
            .gap_1()
            .children(self.render_routes(RouteOwner::Track(id, field), &routes, Vec::new(), cx))
            .when(open, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_1()
                        .p_1()
                        .rounded_sm()
                        .bg(rgb(colors::BG))
                        .when(outputs.is_empty(), |d| {
                            d.child(div().text_xs().text_color(rgb(colors::MUTED)).child("no modulators to route (add one from the library)"))
                        })
                        .children(outputs.into_iter().enumerate().map(|(i, (source, output, name))| {
                            chip(format!("pick-{key}-{i}"), name, true).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.route_to_track(id, field, source, output, cx);
                                }),
                            )
                        })),
                )
            })
    }

    /// The ~ chip beside a fader: opens its list of modulators.
    fn mod_chip(&self, id: NodeId, field: TrackField, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.track_mod_picker == Some((id, field));
        let modulated = !self.track_routes(id, field).is_empty();
        chip(format!("mod-{id}-{}", field.label()), "~".into(), open || modulated)
            .tooltip(|window, cx| {
                gpui_kit::component::tooltip::Tooltip::new("Modulate: pick a modulator to move this fader").build(window, cx)
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.track_mod_picker = if this.track_mod_picker == Some((id, field)) { None } else { Some((id, field)) };
                    cx.notify();
                }),
            )
    }

    /// Dragging a track's grip over another track moves it there.
    fn hover_track_while_moving(&mut self, over: NodeId, cx: &mut Context<Self>) {
        let Some(Drag::TrackMove { id, moved }) = self.drag else { return };
        if id == over {
            return;
        }
        let Some(to) = self.graph.devices.iter().position(|d| d.id == over) else { return };
        if !moved {
            self.checkpoint();
        }
        if self.graph.move_device(id, to) {
            self.drag = Some(Drag::TrackMove { id, moved: true });
            let name = self.graph.device(id).map(|d| d.name.clone()).unwrap_or_default();
            self.status = Some(format!("{name} is now track {} (later tracks are blended over earlier ones)", to + 1).into());
            self.push_scene();
            cx.notify();
        }
    }

    fn render_track(&self, d: &crate::device::Device, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let id = d.id;
        let focused = self.focus_track == Some(id);
        let moving = matches!(self.drag, Some(Drag::TrackMove { id: m, .. }) if m == id);
        let mute_learning = self.learning(&Target::TrackMute(id));
        let picture = d.picture.and_then(|p| self.previews.get(&p).cloned());
        let picture_id = d.picture;
        let error = d.picture.and_then(|p| self.errors.get(&p)).map(|e| e.to_string());
        let names: Vec<String> = d.controls.iter().filter_map(|c| self.graph.param(*c)).map(|p| p.name.clone()).collect();
        let t = d.track.clone();
        let header = div()
            .flex()
            .items_center()
            .gap_1()
            .h(px(24.))
            .child(
                div()
                    .id(SharedString::from(format!("track-grip-{id}")))
                    .px_1()
                    .text_sm()
                    .cursor_grab()
                    .text_color(rgb(if focused { colors::ACCENT } else { colors::MUTED }))
                    .hover(|s| s.text_color(rgb(colors::TEXT)))
                    .child("⠿")
                    .tooltip(|window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new("Drag sideways to reorder (later tracks are blended over earlier ones)")
                            .build(window, cx)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.drag = Some(Drag::TrackMove { id, moved: false });
                            cx.notify();
                        }),
                    ),
            )
            .child(
                div()
                    .id(SharedString::from(format!("track-name-{id}")))
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_sm()
                    .child(d.name.clone())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                            if ev.click_count >= 2 {
                                cx.stop_propagation();
                                this.begin_rename(id, window, cx);
                            }
                        }),
                    ),
            )
            .child(
                chip(format!("track-x-{id}"), "×".into(), false)
                    .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("Ungroup: the nodes stay, the track goes").build(window, cx))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.ungroup(id, cx);
                        }),
                    ),
            );
        let media = div()
            .id(SharedString::from(format!("track-pic-{id}")))
            .w_full()
            .h(px(MEDIA_H))
            .rounded_sm()
            .overflow_hidden()
            .bg(rgb(0x000000))
            .cursor_pointer()
            .children(picture.map(|i| img(i).size_full().object_fit(ObjectFit::Contain)))
            .when_some(error, |d, e| {
                d.p_2().text_xs().text_color(rgb(colors::ERROR)).child(format!("doesn't compile: {e}"))
            })
            .when(picture_id.is_none(), |d| {
                d.flex().items_center().justify_center().text_xs().text_color(rgb(colors::MUTED)).child("no picture (audio only)")
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    if let Some(p) = picture_id {
                        this.background = Some(p);
                        this.push_scene();
                        cx.notify();
                    }
                }),
            );
        div()
            .id(SharedString::from(format!("track-{id}")))
            .w(px(TRACK_W))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(rgb(if moving { colors::PORT_OUT } else if focused { colors::ACCENT } else { colors::BORDER }))
            .bg(rgb(colors::NODE))
            .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _, cx| this.hover_track_while_moving(id, cx)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.focus_device(id, cx);
                }),
            )
            .child(header)
            .child(media)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().flex_1().child(self.render_fader(id, TrackField::Opacity, t.opacity, colors::ACCENT, cx)))
                    .child(self.mod_chip(id, TrackField::Opacity, cx))
                    .child(chip(format!("blend-{id}"), t.blend.label().into(), t.blend != Blend::Normal).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.checkpoint();
                            if let Some(d) = this.graph.device_mut(id) {
                                d.track.blend = d.track.blend.next();
                            }
                            this.graph.sync_mix();
                            this.push_scene();
                            cx.notify();
                        }),
                    )),
            )
            .child(self.render_fader_mods(id, TrackField::Opacity, cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().flex_1().child(self.render_fader(id, TrackField::Volume, t.volume, audio_nodes_ui::AUDIO_COLOR, cx)))
                    .child(self.mod_chip(id, TrackField::Volume, cx))
                    .child(chip(format!("mute-{id}"), "mute".into(), t.mute).when(mute_learning, |c| c.text_color(rgb(colors::PORT_OUT))).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            if this.midi.learn.is_some() {
                                this.arm_learn(Target::TrackMute(id), cx);
                                return;
                            }
                            if let Some(d) = this.graph.device_mut(id) {
                                d.track.mute = !d.track.mute;
                            }
                            cx.notify();
                        }),
                    )),
            )
            .child(self.render_fader_mods(id, TrackField::Volume, cx))
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(chip(format!("track-edit-{id}"), "show nodes".into(), false).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            if let Some(d) = this.graph.device(id) {
                                this.selection = d.members.iter().copied().collect();
                            }
                            this.tracks_view = false;
                            cx.notify();
                        }),
                    ))
                    .child(chip(format!("track-save-{id}"), "→ library".into(), false).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.save_device(id, cx);
                        }),
                    )),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(colors::MUTED))
                    .child(if names.is_empty() { "no controls".to_string() } else { names.join(" · ") }),
            )
    }

    /// The TRACKS view, in place of the graph.
    pub(super) fn render_tracks(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mix = self.graph.mix.last().copied();
        let mix_image = mix.and_then(|m| self.previews.get(&m).cloned());
        let has_selection = self.selection.len() >= 2;
        div()
            .id("tracks")
            .absolute()
            .top(px(40.))
            .left_0()
            .right_0()
            .bottom(px(28.))
            .px_3()
            .flex()
            .gap_2()
            .items_start()
            .overflow_x_scroll()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(self.graph.devices.iter().map(|d| self.render_track(d, cx).into_any_element()))
            .child(
                div()
                    .id("new-device")
                    .w(px(TRACK_W))
                    .flex_shrink_0()
                    .h(px(MEDIA_H + 60.))
                    .p_3()
                    .rounded_md()
                    .border_1()
                    .border_dashed()
                    .border_color(rgb(colors::BORDER))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors::NODE)))
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap_1()
                    .child(div().text_sm().child("+ make a device"))
                    .child(div().text_xs().text_color(rgb(colors::MUTED)).child(if has_selection {
                        "from the selected nodes (ctrl-click them in the graph)"
                    } else {
                        "from everything not in a device yet (or ctrl-click two or more nodes in the graph first)"
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.make_device(cx);
                        }),
                    ),
            )
            .when_some(mix, |d, mix| {
                let bg = self.background == Some(mix);
                d.child(
                    div()
                        .w(px(TRACK_W))
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_2()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(colors::PORT_OUT))
                        .bg(rgb(colors::PANEL))
                        .child(div().h(px(24.)).flex().items_center().text_sm().child("MIX"))
                        .child(
                            div()
                                .w_full()
                                .h(px(MEDIA_H))
                                .rounded_sm()
                                .overflow_hidden()
                                .bg(rgb(0x000000))
                                .children(mix_image.map(|i| img(i).size_full().object_fit(ObjectFit::Contain))),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_1()
                                .child(chip("mix-bg".into(), "BG".into(), bg).on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.background = if this.background == Some(mix) { None } else { Some(mix) };
                                        this.push_scene();
                                        cx.notify();
                                    }),
                                ))
                                .child(chip("mix-out".into(), "OUT".into(), self.outputs.iter().any(|o| o.node == mix)).on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.open_output(mix, window, cx);
                                    }),
                                )),
                        )
                        .child(div().text_xs().text_color(rgb(colors::MUTED)).child(
                            "Every track's picture over the ones before it. It's the `mix` node in the graph: BG, OUT, NDI and export work on it.",
                        )),
                )
            })
    }

    /// Device pictures and the mix, for the TRACKS view's previews.
    pub(super) fn track_pictures(&self) -> Vec<NodeId> {
        self.graph.devices.iter().filter_map(|d| d.picture).chain(self.graph.mix.iter().copied()).collect()
    }
}
