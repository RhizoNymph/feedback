//! The control bar: user uniforms and the widgets that drive them, plus the per-node
//! uniform checklist shown in the editor.

use gpui_kit::component::input::{Input, InputState};

use super::*;
use crate::graph::{Param, rename_identifier, valid_param_name};
use crate::modulation::{ModKind, Trigger};

const CARD_W: f32 = 168.0;
const CARD_EDIT_W: f32 = 220.0;
/// A card's height; the bar is one or two rows of them plus padding.
pub(super) const CARD_H: f32 = 128.0;
const GAP: f32 = 8.0;
/// Rows the bar grows to before it scrolls.
const MAX_ROWS: usize = 2;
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
}

/// Inline editing of a control's name and range.
pub(super) struct ParamEdit {
    id: ParamId,
    name: Entity<InputState>,
    min: Entity<InputState>,
    max: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl FeedbackApp {
    pub(super) fn add_control(&mut self, kind: ControlKind, _: &mut Window, cx: &mut Context<Self>) {
        self.checkpoint();
        // Several nodes highlighted means "share between these"; otherwise share with all.
        let nodes = self.selected_shader_nodes();
        let scope = if nodes.len() > 1 {
            Scope::Nodes(nodes)
        } else {
            Scope::All
        };
        let id = self.graph.add_param(kind, scope);
        // An audio band control comes with its band modulator; put that where it's visible.
        if let Some(source) = self.graph.param(id).and_then(|p| p.mods.first()).map(|r| r.source) {
            let pos = [
                self.graph_centre()[0] - NODE_W / 2.0,
                self.graph_centre()[1],
            ];
            if let Some(m) = self.graph.modulator_mut(source) {
                m.pos = pos;
            }
        }
        let p = self.graph.param(id).unwrap();
        let hint = if kind == ControlKind::Audio {
            if self.audio.active() {
                "; it follows its band modulator (select it to drag its range on the spectrum)"
            } else {
                "; pick Mic or File… in the audio card"
            }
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
                // Converted to a slider on creation; never seen here.
                ControlKind::Audio => None,
                // Typed into, not dragged.
                ControlKind::Text => None,
            };
            let switched_on = matches!(p.kind, ControlKind::Button | ControlKind::Toggle) && p.value[0] > 0.5;
            if switched_on {
                self.fire_control_triggers(param);
            }
            self.drag = mode.map(|mode| Drag::Control { param, mode });
            if let Some(mode) = mode {
                // Sliders and pads jump to the click point.
                self.drag_control(param, mode, ev.position);
            }
        }
        self.push_scene();
        cx.notify();
    }

    /// Fires every envelope triggered by this control. Called when a button is pressed or a
    /// toggle turns on (MIDI will call it too).
    pub(super) fn fire_control_triggers(&mut self, param: ParamId) {
        let beat = self.beat_now();
        for m in &mut self.graph.modulators {
            if matches!(&m.kind, ModKind::Envelope(e) if e.trigger == Trigger::Control(param)) {
                m.fired_at = Some(beat);
            }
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

    /// Shift-click on a card's name: picks it (for combining into an XY pad).
    fn pick_control(&mut self, id: ParamId, cx: &mut Context<Self>) {
        if let Some(i) = self.bar_selection.iter().position(|p| *p == id) {
            self.bar_selection.remove(i);
        } else {
            self.bar_selection.push(id);
            if self.bar_selection.len() > 2 {
                self.bar_selection.remove(0);
            }
        }
        self.status = Some(match self.bar_selection.len() {
            1 => "shift-click another knob or slider, then \"make XY pad\"".into(),
            2 => "\"make XY pad\" in the toolbar combines them (first is x)".into(),
            _ => "".into(),
        });
        cx.notify();
    }

    /// The two picked controls become one XY pad.
    pub(super) fn combine_picked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let [a, b] = self.bar_selection[..] else { return };
        self.checkpoint();
        match self.graph.combine_xy(a, b) {
            Ok(pad) => {
                self.bar_selection.clear();
                self.param_edit = None;
                self.hover_param = None;
                // The editor shows the rewritten source.
                if let Some(node) = self.selected.and_then(|id| self.graph.node(id)) {
                    let source = node.source.to_string();
                    self.editor.update(cx, |e, cx| e.set_value(source, window, cx));
                }
                let name = self.graph.param(pad).map_or(String::new(), |p| p.name.clone());
                self.status = Some(format!("made the XY pad `{name}` (Ctrl+Z undoes)").into());
            }
            Err(e) => self.status = Some(e.into()),
        }
        self.midi.hub.resend_all();
        self.push_scene();
        cx.notify();
    }

    fn delete_param(&mut self, param: ParamId, cx: &mut Context<Self>) {
        self.checkpoint();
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
        let subs = vec![rename, range(&min, true, cx), range(&max, false, cx)];
        self.param_edit = Some(ParamEdit { id: param, name, min, max, _subscriptions: subs });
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

    /// Makes a text box for every text control that lacks one (and drops those of deleted
    /// controls), and shows text changed elsewhere (undo, a loaded project) in boxes not
    /// being typed in. The text applies on Enter or when the box loses focus.
    pub(super) fn sync_text_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let texts: Vec<(ParamId, String)> =
            self.graph.params.iter().filter(|p| p.kind == ControlKind::Text).map(|p| (p.id, p.text.clone())).collect();
        self.text_inputs.retain(|id, _| texts.iter().any(|(t, _)| t == id));
        for (id, text) in texts {
            match self.text_inputs.get(&id) {
                Some((input, _)) => {
                    let focused = input.read(cx).focus_handle(cx).is_focused(window);
                    if !focused && input.read(cx).value() != text.as_str() {
                        input.update(cx, |i, cx| i.set_value(text, window, cx));
                    }
                }
                None => {
                    let input = cx.new(|cx| InputState::new(window, cx).placeholder("person; red car").default_value(text));
                    let sub = cx.subscribe_in(&input, window, move |this, input, ev: &InputEvent, _, cx| {
                        if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                            let new = input.read(cx).value().trim().to_string();
                            this.set_text(id, new, cx);
                        }
                    });
                    self.text_inputs.insert(id, (input, sub));
                }
            }
        }
    }

    /// Sets a text control's text (undoable).
    pub(super) fn set_text(&mut self, id: ParamId, text: String, cx: &mut Context<Self>) {
        if self.graph.param(id).is_none_or(|p| p.text == text) {
            return;
        }
        self.checkpoint();
        if let Some(p) = self.graph.param_mut(id) {
            p.text = text;
        }
        self.push_scene();
        cx.notify();
    }

    /// Rows the cards wrap onto at the current width, and how many of them are shown.
    pub(super) fn bar_rows(&self) -> (usize, usize) {
        let avail = self.window_width.get() - 2.0 * GAP;
        let widths = std::iter::once(super::audio_ui::AUDIO_CARD_W).chain(self.bar_params().into_iter().map(|p| {
            if self.param_edit.as_ref().is_some_and(|e| e.id == p.id) { CARD_EDIT_W } else { CARD_W }
        }));
        let (mut rows, mut x) = (1, 0.0);
        for w in widths {
            if x > 0.0 && x + GAP + w > avail {
                rows += 1;
                x = w;
            } else {
                x += if x > 0.0 { GAP } else { 0.0 } + w;
            }
        }
        (rows, rows.min(if self.bar_expanded { MAX_ROWS } else { 1 }))
    }

    pub(super) fn render_control_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        // Same toggle as the sidebars' (ADR-73): the arrow points where the panel goes.
        let toggle = |hidden: bool, cx: &mut Context<Self>| {
            super::layout::fold_toggle(
                "bar-collapse",
                if hidden { format!("▾ controls ({})", self.graph.params.len()) } else { "▴ hide".to_string() },
                if hidden { "Show the control bar" } else { "Collapse the control bar" }.into(),
            )
            .on_click(cx.listener(|this, _, _, cx| this.set_layout(|l| l.bar = !l.bar, cx)))
        };
        if self.layout.bar {
            // A slim strip that brings it back.
            return div()
                .h(px(super::layout::STRIP))
                .flex_shrink_0()
                .flex()
                .items_center()
                .bg(rgb(colors::PANEL))
                .border_b_1()
                .border_color(rgb(colors::BORDER))
                .child(toggle(true, cx))
                .into_any_element();
        }
        // Cards wrap; the bar grows to two rows and scrolls vertically past that.
        let (_, rows) = self.bar_rows();
        let bar = div()
            .id("controls")
            .track_scroll(&self.bar_scroll)
            .h(px(CARD_H * rows as f32 + GAP * (rows - 1) as f32 + 2.0 * GAP))
            .flex_shrink_0()
            .flex()
            .flex_wrap()
            .content_start()
            .gap_2()
            .pl_2()
            .pr(px(24.))
            .py_2()
            .overflow_y_scroll()
            .bg(rgb(colors::PANEL))
            .border_b_1()
            .border_color(rgb(colors::BORDER))
            .child(self.render_audio_card(cx))
            .when(self.graph.params.is_empty(), |d| {
                d.items_center().child(
                    div()
                        .flex_1()
                        .px_2()
                        .text_xs()
                        .text_color(rgb(colors::MUTED))
                        .child("No controls yet. Use \"Add control\" above. Each one becomes a uniform \
                                you can read by name in GLSL; ctrl-click several nodes first to share \
                                it between just those."),
                )
            })
            .children(self.bar_params().into_iter().map(|p| self.render_param_card(p, cx)));
        div()
            .relative()
            .flex_shrink_0()
            .child(bar)
            .child(div().absolute().top_0().right_0().child(toggle(false, cx)))
            .into_any_element()
    }

    fn render_param_card(&self, p: &Param, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let id = p.id;
        let editing = self.param_edit.as_ref().filter(|e| e.id == id);
        let hovered = self.hover_param == Some(id);
        let wiring = matches!(self.drag, Some(Drag::ModWire { .. }));
        let fed_by_hovered = self.hover_mod.is_some_and(|m| p.mods.iter().any(|r| r.source == m));
        let learning = self.learning(&crate::mapping::Target::Param { id, axis: 0 })
            || self.learning(&crate::mapping::Target::Param { id, axis: 1 });
        let encoders = self.bank_encoders(id);
        let touched = self.push_touch.is_some_and(|s| encoders.contains(&(s + 1)));
        let picked = self.bar_selection.contains(&id);
        let border = if learning {
            colors::PORT_OUT
        } else if picked {
            colors::TEXT
        } else if touched {
            colors::ACCENT
        } else if (wiring && hovered) || fed_by_hovered {
            MOD_COLOR
        } else if hovered {
            colors::SCOPE
        } else {
            colors::BORDER
        };
        let script_name = p.scripts.first().and_then(|b| self.graph.modulator(b.script)).map(|m| m.name.to_uppercase());
        let scope_label = match &p.scope {
            _ if script_name.is_some() => script_name.unwrap(),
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
                    .id(SharedString::from(format!("pname-{id}")))
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .font_family("Consolas")
                    .text_xs()
                    .when(picked, |d| d.text_color(rgb(colors::ACCENT)))
                    .child(p.name.clone())
                    .tooltip(|window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new("Shift-click two knobs to combine them into an XY pad")
                            .build(window, cx)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            if ev.modifiers.shift {
                                cx.stop_propagation();
                                this.pick_control(id, cx);
                            }
                        }),
                    ),
            )
            .children(self.banked().then(|| {
                let label = if encoders.is_empty() {
                    "E".to_string()
                } else {
                    format!("E{}", encoders.iter().map(|e| e.to_string()).collect::<Vec<_>>().join("·"))
                };
                let on = !encoders.is_empty();
                div()
                    .id(SharedString::from(format!("bank-{id}")))
                    .px(px(3.))
                    .rounded_sm()
                    .text_xs()
                    .cursor_pointer()
                    .when(on, |d| d.bg(rgb(colors::ACCENT)).text_color(rgb(colors::BG)))
                    .when(!on, |d| d.text_color(rgb(colors::MUTED)).hover(|d| d.text_color(rgb(colors::TEXT))))
                    .child(label)
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(if on {
                            "On the Push encoders (page with ◀ ▶ on Push)"
                        } else {
                            "Click to put this control's page of eight on the Push encoders"
                        })
                        .build(window, cx)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.show_page_of(id, cx);
                        }),
                    )
            }))
            .when(self.param_mapped(id), |d| {
                d.child(div().text_xs().text_color(rgb(colors::PORT_OUT)).child("MIDI"))
            })
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(colors::MUTED))
                    .child(if p.kind.is_uniform() { p.kind.glsl_type().glsl() } else { "text" }),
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
                .child(labeled("name", Input::new(&edit.name).xsmall()))
                .when(p.kind.has_range(), |d| {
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

        let used_by = (p.kind == ControlKind::Text).then(|| {
            let n = self.graph.nodes.iter().filter(|n| crate::segment::Spec::parse(&n.source).is_some_and(|s| s.refers_to(&p.name))).count();
            match n {
                0 => format!("use as {{{}}}", p.name),
                1 => "1 NODE".to_string(),
                n => format!("{n} NODES"),
            }
        });
        let footer = div()
            .flex()
            .items_center()
            .h(px(18.))
            .children(used_by.clone().map(|label| {
                div()
                    .id(SharedString::from(format!("used-{id}")))
                    .flex_1()
                    .text_xs()
                    .text_color(rgb(colors::SCOPE))
                    .child(label)
                    .tooltip(|window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new("Write {name} in a // @segment line to look for this text")
                            .build(window, cx)
                    })
            }))
            .when(used_by.is_none(), |d| d.child(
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
            ));

        div()
            .id(SharedString::from(format!("param-{id}")))
            .w(px(match editing {
                Some(_) => CARD_EDIT_W,
                None => CARD_W,
            }))
            .flex_shrink_0()
            .h(px(CARD_H))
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
            // In MIDI learn, a click anywhere on the card picks it as the target instead of
            // moving the control.
            .when(self.midi.learn.is_some(), |d| {
                d.capture_any_mouse_down(cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.arm_learn(crate::mapping::Target::Param { id, axis: 0 }, cx);
                }))
            })
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                let next = if *hovered { Some(id) } else { None };
                if *hovered || this.hover_param == Some(id) {
                    this.hover_param = next;
                    cx.notify();
                }
            }))
            .child(header)
            .child(body)
            .children(editing.is_none().then(|| self.render_param_routes(p, cx)).flatten())
            .child(footer)
    }

    /// The value after modulation, when the control is modulated.
    pub(super) fn modulated_value(&self, p: &Param) -> Option<[f32; 2]> {
        if p.mods.is_empty() {
            return None;
        }
        self.modulated.get(&p.name).copied()
    }

    fn render_widget(&self, p: &Param, cx: &mut Context<Self>) -> AnyElement {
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

        if p.kind == ControlKind::Text {
            return div()
                .h(px(WIDGET_H))
                .flex()
                .flex_col()
                .justify_center()
                .gap_1()
                .children(self.text_inputs.get(&id).map(|(input, _)| Input::new(input).xsmall()))
                .child(div().text_xs().text_color(rgb(colors::MUTED)).child("Enter applies"))
                .into_any_element();
        }
        let widget = match p.kind {
            // Audio band controls are sliders driven by a band modulator.
            ControlKind::Slider | ControlKind::Audio => {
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
            ControlKind::Text => unreachable!("drawn above"),
        };

        div()
            .h(px(WIDGET_H))
            .flex()
            .items_center()
            .justify_center()
            .child(div().w_full().flex().justify_center().on_mouse_down(MouseButton::Left, press).child(widget))
            .into_any_element()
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
            // Controls driving a script's knobs belong to the script.
            .children(self.graph.params.iter().filter(|p| p.kind.is_uniform() && (p.scripts.is_empty() || p.applies_to(node))).map(|p| {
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

fn fmt_value(p: &Param, value: [f32; 2]) -> String {
    match p.kind {
        ControlKind::Toggle => if value[0] > 0.5 { "on" } else { "off" }.into(),
        ControlKind::Button => if value[0] > 0.5 { "1" } else { "0" }.into(),
        ControlKind::XyPad => format!("{:.2}, {:.2}", value[0], value[1]),
        ControlKind::Slider | ControlKind::Knob | ControlKind::Audio => format!("{:.3}", value[0]),
        ControlKind::Text => String::new(),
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
#[cfg(test)]
mod tests {
    use crate::graph::rename_identifier;

    #[test]
    fn rename_identifier_respects_word_boundaries() {
        let src = "float a = speed * speedy + my_speed + speed + v.speed;";
        assert_eq!(rename_identifier(src, "speed", "rate"), "float a = rate * speedy + my_speed + rate + v.speed;");
        // Right after a replacement still counts as a boundary.
        assert_eq!(rename_identifier("speed*speed", "speed", "s"), "s*s");
        assert_eq!(rename_identifier("aa", "a", "b"), "aa");
        // GLSL's step() isn't the control `step`.
        assert_eq!(rename_identifier("p - step; step (t, 1.0)", "step", "s2"), "p - s2; step (t, 1.0)");
    }
}
