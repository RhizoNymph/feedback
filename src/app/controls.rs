//! The control bar: user uniforms and the widgets that drive them, plus the per-node
//! uniform checklist shown in the editor.

use gpui_kit::component::input::{Input, InputState};

use super::*;
use crate::graph::{Param, valid_param_name};

const CARD_W: f32 = 168.0;
const CARD_EDIT_W: f32 = 220.0;
const CARD_BAND_EDIT_W: f32 = 340.0;
const BAR_H: f32 = 144.0;
const WIDGET_H: f32 = 56.0;
/// Pixels of vertical drag for a knob's full range.
const KNOB_TRAVEL: f32 = 200.0;

/// How a pointer drag on a control maps to its value.
#[derive(Clone, Copy)]
pub(super) enum ControlDrag {
    /// Horizontal position within the control's bounds (slider).
    Linear,
    /// Both axes within the bounds; up is max (XY pad).
    Xy,
    /// Relative vertical drag (knob).
    Knob { start_y: Pixels, start_t: f32 },
    /// Held at 1.0 until release (button).
    Momentary,
    /// Sweeping a frequency range across the audio spectrum (audio band).
    Band { start_hz: f32 },
}

/// Inline editing of a control's name, range and (for audio bands) band settings.
pub(super) struct ParamEdit {
    id: ParamId,
    name: Entity<InputState>,
    min: Entity<InputState>,
    max: Entity<InputState>,
    band: Vec<(BandField, Entity<InputState>)>,
    _subscriptions: Vec<Subscription>,
}

impl ParamEdit {
    pub(super) fn id(&self) -> ParamId {
        self.id
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum BandField {
    Low,
    High,
    Gain,
    Smoothing,
}

impl BandField {
    const ALL: [BandField; 4] = [BandField::Low, BandField::High, BandField::Gain, BandField::Smoothing];

    fn label(self) -> &'static str {
        match self {
            BandField::Low => "low Hz",
            BandField::High => "high Hz",
            BandField::Gain => "gain",
            BandField::Smoothing => "smooth",
        }
    }

    fn get(self, b: &crate::audio::Band) -> f32 {
        match self {
            BandField::Low => b.low_hz,
            BandField::High => b.high_hz,
            BandField::Gain => b.gain,
            BandField::Smoothing => b.smoothing,
        }
    }

    fn set(self, b: &mut crate::audio::Band, v: f32) {
        match self {
            BandField::Low => b.low_hz = v.clamp(1.0, 24_000.0),
            BandField::High => b.high_hz = v.clamp(1.0, 24_000.0),
            BandField::Gain => b.gain = v.max(0.0),
            BandField::Smoothing => b.smoothing = v.clamp(0.0, 0.995),
        }
    }
}

impl FeedbackApp {
    pub(super) fn add_control(&mut self, kind: ControlKind, _: &mut Window, cx: &mut Context<Self>) {
        // Several nodes highlighted means "share between these"; otherwise share with all.
        let nodes = self.selected_shader_nodes();
        let scope = if nodes.len() > 1 {
            Scope::Nodes(nodes)
        } else {
            Scope::All
        };
        let id = self.graph.add_param(kind, scope);
        let p = self.graph.param(id).unwrap();
        let hint = if kind == ControlKind::Audio && !self.audio.active() {
            "; pick Mic or File… in the audio card"
        } else {
            ""
        };
        self.status = Some(
            format!(
                "added `uniform {} {}`; use it by name in GLSL{hint}",
                p.kind.glsl_type().glsl(),
                p.name
            )
            .into(),
        );
        self.push_scene();
        cx.notify();
    }

    pub(super) fn drag_control(&mut self, param: ParamId, mode: ControlDrag, position: Point<Pixels>) {
        let bounds = self.control_bounds.borrow().get(&param).copied();
        let Some(p) = self.graph.param_mut(param) else { return };
        let rel = |b: Bounds<Pixels>| {
            (
                f32::from(position.x - b.origin.x) / f32::from(b.size.width).max(1.0),
                f32::from(position.y - b.origin.y) / f32::from(b.size.height).max(1.0),
            )
        };
        match mode {
            ControlDrag::Linear => {
                if let Some(b) = bounds {
                    p.set_normalized(0, rel(b).0);
                }
            }
            ControlDrag::Xy => {
                if let Some(b) = bounds {
                    let (x, y) = rel(b);
                    p.set_normalized(0, x);
                    p.set_normalized(1, 1.0 - y);
                }
            }
            ControlDrag::Knob { start_y, start_t } => {
                let t = start_t + f32::from(start_y - position.y) / KNOB_TRAVEL;
                p.set_normalized(0, t);
            }
            ControlDrag::Momentary => {}
            ControlDrag::Band { start_hz } => {
                let b = self.spectrum_bounds.get();
                let x = f32::from(position.x - b.origin.x) / f32::from(b.size.width).max(1.0);
                let hz = audio_ui::x_to_hz(x);
                if let Some(band) = p.band.as_mut() {
                    band.low_hz = start_hz.min(hz);
                    band.high_hz = start_hz.max(hz).max(band.low_hz + 1.0);
                }
                self.refresh_band_fields(param);
            }
        }
    }

    fn press_control(&mut self, param: ParamId, ev: &MouseDownEvent, cx: &mut Context<Self>) {
        let Some(p) = self.graph.param_mut(param) else { return };
        // Double-click resets continuous controls.
        if ev.click_count >= 2 && p.kind.has_range() {
            p.value = p.default;
            self.drag = None;
        } else {
            let mode = match p.kind {
                ControlKind::Slider => Some(ControlDrag::Linear),
                ControlKind::XyPad => Some(ControlDrag::Xy),
                ControlKind::Knob => Some(ControlDrag::Knob {
                    start_y: ev.position.y,
                    start_t: p.normalized(0),
                }),
                ControlKind::Button => {
                    p.value = [1.0, 0.0];
                    Some(ControlDrag::Momentary)
                }
                ControlKind::Toggle => {
                    p.value[0] = if p.value[0] > 0.5 { 0.0 } else { 1.0 };
                    None
                }
                // Driven by the audio input, not the pointer.
                ControlKind::Audio => None,
            };
            self.drag = mode.map(|mode| Drag::Control { param, mode });
            if let Some(mode) = mode {
                // Sliders and pads jump to the click point.
                self.drag_control(param, mode, ev.position);
            }
        }
        self.push_scene();
        cx.notify();
    }

    /// Band text fields need a window to update, so they're refreshed on the next render.
    fn refresh_band_fields(&mut self, param: ParamId) {
        if self.param_edit.as_ref().is_some_and(|e| e.id == param) {
            self.band_fields_stale = true;
        }
    }

    pub(super) fn sync_band_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.band_fields_stale) {
            return;
        }
        let Some(edit) = &self.param_edit else { return };
        let Some(band) = self.graph.param(edit.id).and_then(|p| p.band) else { return };
        for (f, input) in &edit.band {
            let text = fmt_num(f.get(&band));
            input.update(cx, |s, cx| s.set_value(text, window, cx));
        }
    }

    fn toggle_scope(&mut self, param: ParamId, cx: &mut Context<Self>) {
        let selection = self.selected_shader_nodes();
        let Some(p) = self.graph.param_mut(param) else { return };
        match p.scope {
            Scope::All if selection.is_empty() => {
                self.status = Some("select nodes first (ctrl-click), then click the scope".into());
            }
            Scope::All => p.scope = Scope::Nodes(selection),
            Scope::Nodes(_) => p.scope = Scope::All,
        }
        self.push_scene();
        cx.notify();
    }

    fn delete_param(&mut self, param: ParamId, cx: &mut Context<Self>) {
        self.graph.remove_param(param);
        if self.param_edit.as_ref().is_some_and(|e| e.id == param) {
            self.param_edit = None;
        }
        if self.hover_param == Some(param) {
            self.hover_param = None;
        }
        self.push_scene();
        cx.notify();
    }

    fn begin_edit(&mut self, param: ParamId, window: &mut Window, cx: &mut Context<Self>) {
        if self.param_edit.as_ref().is_some_and(|e| e.id == param) {
            self.param_edit = None;
            cx.notify();
            return;
        }
        let Some(p) = self.graph.param(param) else { return };
        let field = |value: String, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).default_value(value))
        };
        let name = field(p.name.clone(), window, cx);
        let min = field(fmt_num(p.min), window, cx);
        let max = field(fmt_num(p.max), window, cx);

        // Renames apply on Enter/blur so the shaders aren't rewritten on every keystroke.
        let rename = cx.subscribe_in(&name, window, move |this, input, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                let new = input.read(cx).value().trim().to_string();
                this.rename_param(param, new, window, cx);
            }
        });
        let range = |input: &Entity<InputState>, is_min: bool, cx: &mut Context<Self>| {
            cx.subscribe(input, move |this, input, ev: &InputEvent, cx| {
                if !matches!(ev, InputEvent::Change) {
                    return;
                }
                let Ok(v) = input.read(cx).value().trim().parse::<f32>() else { return };
                if let Some(p) = this.graph.param_mut(param) {
                    // Keep the value where it was in real units, clamped into the new range.
                    if is_min { p.min = v } else { p.max = v }
                    let (lo, hi) = (p.min.min(p.max), p.min.max(p.max));
                    for axis in 0..2 {
                        p.value[axis] = p.value[axis].clamp(lo, hi);
                        p.default[axis] = p.default[axis].clamp(lo, hi);
                    }
                    this.push_scene();
                    cx.notify();
                }
            })
        };
        let mut subs = vec![rename, range(&min, true, cx), range(&max, false, cx)];

        let mut band = Vec::new();
        if let Some(b) = self.graph.param(param).and_then(|p| p.band) {
            for f in BandField::ALL {
                let input = field(fmt_num(f.get(&b)), window, cx);
                subs.push(cx.subscribe(&input, move |this, input, ev: &InputEvent, cx| {
                    if !matches!(ev, InputEvent::Change) {
                        return;
                    }
                    let Ok(v) = input.read(cx).value().trim().parse::<f32>() else { return };
                    if let Some(b) = this.graph.param_mut(param).and_then(|p| p.band.as_mut()) {
                        f.set(b, v);
                        cx.notify();
                    }
                }));
                band.push((f, input));
            }
        }
        self.param_edit = Some(ParamEdit { id: param, name, min, max, band, _subscriptions: subs });
        cx.notify();
    }

    /// Renames a uniform and rewrites references to it in the shaders that can see it.
    fn rename_param(&mut self, param: ParamId, new: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(old) = self.graph.param(param).map(|p| p.name.clone()) else { return };
        if new == old {
            return;
        }
        if !valid_param_name(&new) {
            self.status = Some(format!("`{new}` isn't a usable GLSL name").into());
            cx.notify();
            return;
        }
        if self.graph.params.iter().any(|p| p.name == new) {
            self.status = Some(format!("a control named `{new}` already exists").into());
            cx.notify();
            return;
        }
        let scoped: Vec<NodeId> = self
            .graph
            .nodes
            .iter()
            .filter(|n| self.graph.param(param).is_some_and(|p| p.applies_to(n.id)))
            .map(|n| n.id)
            .collect();
        for id in scoped {
            let node = self.graph.node_mut(id).unwrap();
            let rewritten = rename_identifier(&node.source, &old, &new);
            node.set_source(rewritten);
            if self.selected == Some(id) {
                let source = node.source.to_string();
                self.editor.update(cx, |e, cx| e.set_value(source, window, cx));
            }
        }
        self.graph.param_mut(param).unwrap().name = new;
        self.push_scene();
        cx.notify();
    }

    pub(super) fn render_control_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("controls")
            .h(px(BAR_H))
            .flex_shrink_0()
            .flex()
            .gap_2()
            .px_2()
            .py_2()
            .overflow_x_scroll()
            .bg(rgb(colors::PANEL))
            .border_b_1()
            .border_color(rgb(colors::BORDER))
            .child(self.render_audio_card(cx))
            .when(self.graph.params.is_empty(), |d| {
                d.items_center().child(
                    div()
                        .px_2()
                        .text_xs()
                        .text_color(rgb(colors::MUTED))
                        .child("No controls yet. Use \"Add control\" above. Each one becomes a uniform \
                                you can read by name in GLSL; ctrl-click several nodes first to share \
                                it between just those."),
                )
            })
            .children(self.graph.params.iter().map(|p| self.render_param_card(p, cx)))
    }

    fn render_param_card(&self, p: &Param, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let id = p.id;
        let editing = self.param_edit.as_ref().filter(|e| e.id == id);
        let hovered = self.hover_param == Some(id);
        let wiring = matches!(self.drag, Some(Drag::ModWire { .. }));
        let fed_by_hovered = self.hover_mod.is_some_and(|m| p.mods.iter().any(|r| r.source == m));
        let border = if (wiring && hovered) || fed_by_hovered {
            MOD_COLOR
        } else if hovered {
            colors::SCOPE
        } else {
            colors::BORDER
        };
        let scope_label = match &p.scope {
            Scope::All => "ALL NODES".to_string(),
            Scope::Nodes(ids) if ids.len() == 1 => self
                .graph
                .node(ids[0])
                .map_or("1 NODE".into(), |n| n.name.to_uppercase()),
            Scope::Nodes(ids) => format!("{} NODES", ids.len()),
        };

        let header = div()
            .flex()
            .items_center()
            .gap_1()
            .h(px(18.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .font_family("Consolas")
                    .text_xs()
                    .child(p.name.clone()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(colors::MUTED))
                    .child(p.kind.glsl_type().glsl()),
            )
            .child(icon_button(SharedString::from(format!("edit-{id}")), "✎").on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.begin_edit(id, window, cx);
                }),
            ))
            .child(icon_button(SharedString::from(format!("del-{id}")), "×").on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.delete_param(id, cx);
                }),
            ));

        let body = match editing {
            Some(edit) => div()
                .flex()
                .flex_col()
                .gap_1()
                .when(!edit.band.is_empty(), |d| {
                    // Audio bands: name/min/max on one row, band settings in pairs below.
                    d.child(
                        div()
                            .flex()
                            .gap_1()
                            .child(labeled("name", Input::new(&edit.name).xsmall()))
                            .child(labeled("min", Input::new(&edit.min).xsmall()))
                            .child(labeled("max", Input::new(&edit.max).xsmall())),
                    )
                    .children(edit.band.chunks(2).map(|pair| {
                        div().flex().gap_1().children(
                            pair.iter()
                                .map(|(f, input)| labeled(f.label(), Input::new(input).xsmall())),
                        )
                    }))
                })
                .when(edit.band.is_empty(), |d| d.child(labeled("name", Input::new(&edit.name).xsmall())))
                .when(p.kind.has_range() && edit.band.is_empty(), |d| {
                    d.child(
                        div()
                            .flex()
                            .gap_1()
                            .child(labeled("min", Input::new(&edit.min).xsmall()))
                            .child(labeled("max", Input::new(&edit.max).xsmall())),
                    )
                })
                .into_any_element(),
            None => self.render_widget(p, cx).into_any_element(),
        };

        let footer = div()
            .flex()
            .items_center()
            .h(px(18.))
            .child(
                div()
                    .flex_1()
                    .font_family("Consolas")
                    .text_xs()
                    .text_color(rgb(colors::MUTED))
                    .child(match self.modulated_value(p) {
                        Some(v) => format!("{} → {}", fmt_value(p, p.value), fmt_value(p, v)),
                        None => fmt_value(p, p.value),
                    }),
            )
            .child(
                div()
                    .id(SharedString::from(format!("scope-{id}")))
                    .px_1()
                    .rounded_sm()
                    .text_xs()
                    .cursor_pointer()
                    .text_color(rgb(colors::SCOPE))
                    .bg(rgb(0x2d2440))
                    .hover(|s| s.bg(rgb(0x3d3058)))
                    .child(scope_label)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_scope(id, cx);
                        }),
                    ),
            );

        div()
            .id(SharedString::from(format!("param-{id}")))
            .w(px(match editing {
                Some(e) if !e.band.is_empty() => CARD_BAND_EDIT_W,
                Some(_) => CARD_EDIT_W,
                None => CARD_W,
            }))
            .flex_shrink_0()
            .h_full()
            .flex()
            .flex_col()
            .justify_between()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(rgb(border))
            .bg(rgb(colors::NODE))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| this.drop_mod_wire(id, cx)),
            )
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                let next = if *hovered { Some(id) } else { None };
                if *hovered || this.hover_param == Some(id) {
                    this.hover_param = next;
                    cx.notify();
                }
            }))
            .child(header)
            .child(body)
            .children(editing.is_none().then(|| self.render_routes(p, cx)).flatten())
            .child(footer)
    }

    /// The value after modulation, when the control is modulated.
    pub(super) fn modulated_value(&self, p: &Param) -> Option<[f32; 2]> {
        if p.mods.is_empty() {
            return None;
        }
        self.modulated.get(&p.name).copied()
    }

    fn render_widget(&self, p: &Param, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let id = p.id;
        let bounds_map = self.control_bounds.clone();
        let track = move |bounds: Bounds<Pixels>| {
            bounds_map.borrow_mut().insert(id, bounds);
        };
        let active = matches!(self.drag, Some(Drag::Control { param, .. }) if param == id);
        let accent = rgb(colors::ACCENT);
        // Where modulation has moved the value, normalised like `p.normalized`.
        let modded = self.modulated_value(p).map(|v| {
            let norm = |x: f32| {
                if p.max == p.min { 0.0 } else { ((x - p.min) / (p.max - p.min)).clamp(0.0, 1.0) }
            };
            [norm(v[0]), norm(v[1])]
        });
        let press = cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
            cx.stop_propagation();
            this.press_control(id, ev, cx);
        });

        let widget = match p.kind {
            ControlKind::Slider => {
                let t = p.normalized(0);
                div()
                    .relative()
                    .w_full()
                    .h(px(24.))
                    .cursor_ew_resize()
                    .child(canvas(move |b, _, _| track(b), |_, _, _, _| {}).absolute().size_full())
                    .child(
                        div()
                            .absolute()
                            .top(px(9.))
                            .w_full()
                            .h(px(6.))
                            .rounded_full()
                            .bg(rgb(colors::BG))
                            .child(div().h_full().w(relative(t)).rounded_full().bg(accent)),
                    )
                    .children(modded.map(|m| {
                        div()
                            .absolute()
                            .top(px(2.))
                            .left(relative(m[0]))
                            .ml(px(-1.5))
                            .w(px(3.))
                            .h(px(20.))
                            .rounded_sm()
                            .bg(rgb(MOD_COLOR))
                    }))
                    .child(
                        div()
                            .absolute()
                            .top(px(4.))
                            .left(relative(t))
                            .ml(px(-8.))
                            .size(px(16.))
                            .rounded_full()
                            .bg(rgb(if active { 0xffffff } else { colors::TEXT })),
                    )
                    .into_any_element()
            }
            ControlKind::Knob => {
                let t = p.normalized(0);
                let m = modded.map(|m| m[0]);
                canvas(
                    move |b, _, _| track(b),
                    move |b, (), window, _| paint_knob(window, b, t, m, active),
                )
                .size(px(WIDGET_H))
                .cursor_ns_resize()
                .into_any_element()
            }
            ControlKind::XyPad => {
                let (x, y) = (p.normalized(0), p.normalized(1));
                div()
                    .relative()
                    .w(px(WIDGET_H * 1.6))
                    .h(px(WIDGET_H))
                    .rounded_sm()
                    .bg(rgb(colors::BG))
                    .border_1()
                    .border_color(rgb(if active { colors::ACCENT } else { colors::BORDER }))
                    .cursor_crosshair()
                    .child(canvas(move |b, _, _| track(b), |_, _, _, _| {}).absolute().size_full())
                    .child(div().absolute().left(relative(x)).top_0().bottom_0().w(px(1.)).bg(rgb(0x3a4a66)))
                    .child(div().absolute().top(relative(1.0 - y)).left_0().right_0().h(px(1.)).bg(rgb(0x3a4a66)))
                    .children(modded.map(|[mx, my]| {
                        div()
                            .absolute()
                            .left(relative(mx))
                            .top(relative(1.0 - my))
                            .ml(px(-4.))
                            .mt(px(-4.))
                            .size(px(8.))
                            .rounded_full()
                            .border_2()
                            .border_color(rgb(MOD_COLOR))
                    }))
                    .child(
                        div()
                            .absolute()
                            .left(relative(x))
                            .top(relative(1.0 - y))
                            .ml(px(-5.))
                            .mt(px(-5.))
                            .size(px(10.))
                            .rounded_full()
                            .bg(accent),
                    )
                    .into_any_element()
            }
            ControlKind::Toggle => {
                let on = modded.map_or(p.value[0], |m| m[0]) > 0.5;
                div()
                    .w(px(44.))
                    .h(px(24.))
                    .p(px(3.))
                    .rounded_full()
                    .cursor_pointer()
                    .bg(rgb(if on { colors::ACCENT } else { colors::BG }))
                    .flex()
                    .when(on, |d| d.justify_end())
                    .child(div().size(px(18.)).rounded_full().bg(rgb(colors::TEXT)))
                    .into_any_element()
            }
            ControlKind::Audio => {
                let t = modded.map_or(p.normalized(0), |m| m[0]);
                let band = p.band.unwrap_or(crate::audio::BAND_PRESETS[0].1);
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .w_full()
                            .h(px(14.))
                            .rounded_sm()
                            .bg(rgb(colors::BG))
                            .child(div().h_full().w(relative(t)).rounded_sm().bg(rgb(colors::SCOPE))),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(colors::MUTED))
                            .child(format!("{}–{} Hz · ✎ to tune", fmt_hz(band.low_hz), fmt_hz(band.high_hz))),
                    )
                    .into_any_element()
            }
            ControlKind::Button => {
                let down = modded.map_or(p.value[0], |m| m[0]) > 0.5;
                div()
                    .w_full()
                    .h(px(WIDGET_H - 16.))
                    .rounded_md()
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .bg(rgb(if down { colors::ACCENT } else { colors::BG }))
                    .border_1()
                    .border_color(rgb(colors::BORDER))
                    .hover(|s| s.border_color(rgb(colors::ACCENT)))
                    .child(if down { "HELD" } else { "PRESS" })
                    .into_any_element()
            }
        };

        div()
            .h(px(WIDGET_H))
            .flex()
            .items_center()
            .justify_center()
            .child(div().w_full().flex().justify_center().on_mouse_down(MouseButton::Left, press).child(widget))
    }

    /// Checklist of every control, ticked where it reaches this node.
    pub(super) fn render_node_uniforms(&self, node: NodeId, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .border_t_1()
            .border_b_1()
            .border_color(rgb(colors::BORDER))
            .child(div().text_xs().text_color(rgb(colors::MUTED)).mr_1().child("uniforms:"))
            .when(self.graph.params.is_empty(), |d| {
                d.child(div().text_xs().text_color(rgb(colors::MUTED)).child("none — add a control"))
            })
            .children(self.graph.params.iter().map(|p| {
                let (pid, on) = (p.id, p.applies_to(node));
                div()
                    .id(SharedString::from(format!("use-{pid}")))
                    .px_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .font_family("Consolas")
                    .text_xs()
                    .text_color(rgb(if on { colors::TEXT } else { colors::MUTED }))
                    .bg(rgb(if on { 0x2d2440 } else { colors::NODE }))
                    .border_1()
                    .border_color(rgb(if on { colors::SCOPE } else { colors::BORDER }))
                    .child(format!("{} {} {}", if on { "✓" } else { "+" }, p.kind.glsl_type().glsl(), p.name))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.graph.set_param_scope_member(pid, node, !on);
                            this.push_scene();
                            cx.notify();
                        }),
                    )
            }))
    }
}

fn icon_button(id: SharedString, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .px_1()
        .rounded_sm()
        .text_xs()
        .cursor_pointer()
        .text_color(rgb(colors::MUTED))
        .hover(|s| s.text_color(rgb(colors::TEXT)).bg(rgb(colors::BORDER)))
        .child(label)
}

fn labeled(label: &'static str, input: Input) -> Div {
    div()
        .flex()
        .flex_1()
        .items_center()
        .gap_1()
        .child(
            div()
                .flex_shrink_0()
                .whitespace_nowrap()
                .text_xs()
                .text_color(rgb(colors::MUTED))
                .child(label),
        )
        .child(div().flex_1().child(input))
}

fn fmt_num(v: f32) -> String {
    let s = format!("{v:.4}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn fmt_hz(hz: f32) -> String {
    if hz >= 1000.0 { format!("{:.1}k", hz / 1000.0) } else { format!("{hz:.0}") }
}

fn fmt_value(p: &Param, value: [f32; 2]) -> String {
    match p.kind {
        ControlKind::Toggle => if value[0] > 0.5 { "on" } else { "off" }.into(),
        ControlKind::Button => if value[0] > 0.5 { "1" } else { "0" }.into(),
        ControlKind::XyPad => format!("{:.2}, {:.2}", value[0], value[1]),
        ControlKind::Slider | ControlKind::Knob | ControlKind::Audio => format!("{:.3}", value[0]),
    }
}

fn paint_knob(window: &mut Window, b: Bounds<Pixels>, t: f32, modded: Option<f32>, active: bool) {
    let center = b.center();
    let r = f32::from(b.size.width.min(b.size.height)) / 2.0 - 5.0;
    // 270° sweep starting bottom-left, clockwise (screen y points down).
    let angle = |t: f32| (135.0 + 270.0 * t).to_radians();
    let at = |a: f32, r: f32| point(center.x + px(a.cos() * r), center.y + px(a.sin() * r));
    let arc = |from: f32, to: f32, color: u32, window: &mut Window| {
        let steps = ((to - from) * 48.0).ceil().max(1.0) as usize;
        let mut path = PathBuilder::stroke(px(4.0));
        path.move_to(at(angle(from), r));
        for i in 1..=steps {
            path.line_to(at(angle(from + (to - from) * i as f32 / steps as f32), r));
        }
        if let Ok(path) = path.build() {
            window.paint_path(path, rgb(color));
        }
    };
    arc(0.0, 1.0, colors::BG, window);
    if t > 0.001 {
        arc(0.0, t, colors::ACCENT, window);
    }
    if let Some(m) = modded {
        // A dot on the ring where modulation has taken the value.
        let p = at(angle(m), r);
        window.paint_quad(
            fill(Bounds::new(p - point(px(3.5), px(3.5)), size(px(7.0), px(7.0))), rgb(MOD_COLOR))
                .corner_radii(px(3.5)),
        );
    }
    let mut pointer = PathBuilder::stroke(px(2.5));
    pointer.move_to(at(angle(t), r * 0.25));
    pointer.line_to(at(angle(t), r - 2.0));
    if let Ok(path) = pointer.build() {
        window.paint_path(path, rgb(if active { 0xffffff } else { colors::TEXT }));
    }
}

/// Replaces whole-identifier occurrences of `old` with `new`.
fn rename_identifier(source: &str, old: &str, new: &str) -> String {
    let is_ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut out = String::with_capacity(source.len());
    let mut rest = source;
    while let Some(i) = rest.find(old) {
        let before = rest[..i].chars().next_back();
        let after = rest[i + old.len()..].chars().next();
        out.push_str(&rest[..i]);
        if before.is_some_and(is_ident) || after.is_some_and(is_ident) {
            out.push_str(old);
        } else {
            out.push_str(new);
        }
        rest = &rest[i + old.len()..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn rename_identifier_respects_word_boundaries() {
        let src = "float a = speed * speedy + my_speed + speed;";
        assert_eq!(
            super::rename_identifier(src, "speed", "rate"),
            "float a = rate * speedy + my_speed + rate;"
        );
    }
}
