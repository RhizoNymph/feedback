//! Live tweaking in the code editor (ADR-59): Ctrl-drag a number to change it while the
//! picture or sound responds; Alt+K turns the number into a knob.

use std::time::Duration;

use crate::graph::ParamType;
use crate::modulation::ModKind;
use crate::tweak::{self, Lang, Literal};

use super::*;

/// A number being dragged.
pub(super) struct Tweak {
    id: NodeId,
    lang: Lang,
    lit: Literal,
    /// The source when the drag started.
    base: String,
    /// The value and mouse x the current drag speed is measured from (reset when Shift
    /// changes, so switching to fine control doesn't jump).
    anchor: (f64, Pixels),
    fine: bool,
    value: f64,
    /// `value` as it will be written into the source.
    text: String,
    /// For a shader whose literal can become a uniform: the source using it, compiled once
    /// when the drag starts, so dragging only changes the uniform. `None`: the drag rewrites
    /// the source (scripts, and shaders where a uniform won't compile there, like a `const`).
    live: Option<Arc<String>>,
    /// Where the number is on screen.
    bounds: Bounds<Pixels>,
    /// When the source was last rewritten (text mode is throttled).
    applied: Instant,
}

/// How often a dragged number is written into the source in text mode.
const SCRIPT_REWRITE: Duration = Duration::from_millis(30);
const SHADER_REWRITE: Duration = Duration::from_millis(120);

impl FeedbackApp {
    /// The source in the editor, if it's a shader node or a script.
    fn tweak_target(&self) -> Option<(NodeId, Lang)> {
        let id = self.selected?;
        if self.graph.node(id).is_some() {
            return Some((id, Lang::Shader));
        }
        matches!(self.graph.modulator(id)?.kind, ModKind::Script(_)).then_some((id, Lang::Script))
    }

    fn set_target_source(&mut self, id: NodeId, text: String) {
        if let Some(node) = self.graph.node_mut(id) {
            node.set_source(text);
        } else if let Some(ModKind::Script(s)) = self.graph.modulator_mut(id).map(|m| &mut m.kind) {
            s.set_source(text);
        }
    }

    /// The literal under the mouse, and where it is on screen.
    fn literal_under(&self, position: Point<Pixels>, cx: &App) -> Option<(String, Literal, Bounds<Pixels>)> {
        let editor = self.editor.read(cx);
        let text = editor.value().to_string();
        let found = tweak::literals(&text).into_iter().find_map(|lit| {
            let b = editor.range_to_bounds(&lit.range)?;
            // A little slack around short numbers.
            let hit = Bounds::from_corners(b.origin - point(px(2.), px(0.)), b.bottom_right() + point(px(2.), px(0.)));
            hit.contains(&position).then_some((lit, b))
        })?;
        Some((text, found.0, found.1))
    }

    pub(super) fn hover_tweak(&mut self, position: Point<Pixels>, ctrl: bool, cx: &mut Context<Self>) {
        let hover = if ctrl && self.tweak.is_none() && self.tweak_target().is_some() {
            self.literal_under(position, cx).map(|(_, _, b)| b)
        } else {
            None
        };
        if hover != self.tweak_hover {
            self.tweak_hover = hover;
            cx.notify();
        }
    }

    /// Ctrl+press on a number: start dragging it. Returns whether it did.
    pub(super) fn start_tweak(&mut self, position: Point<Pixels>, fine: bool, cx: &mut Context<Self>) -> bool {
        let Some((id, lang)) = self.tweak_target() else { return false };
        let Some((text, lit, bounds)) = self.literal_under(position, cx) else { return false };
        let live = (lang == Lang::Shader).then(|| self.live_source(id, &text, &lit)).flatten();
        let value = lit.value;
        let shown = text[lit.range.clone()].to_string();
        self.tweak = Some(Tweak {
            id,
            lang,
            lit,
            base: text,
            anchor: (value, position.x),
            fine,
            value,
            text: shown,
            live,
            bounds,
            applied: Instant::now(),
        });
        self.tweak_hover = None;
        self.drag = Some(Drag::Tweak);
        self.push_scene();
        cx.notify();
        true
    }

    /// The shader with `lit` read from the tweak uniform, if that compiles.
    fn live_source(&self, id: NodeId, text: &str, lit: &Literal) -> Option<Arc<String>> {
        let source = tweak::substituted(text, lit, tweak::UNIFORM);
        let (mut decls, _) = self.compile_key(id);
        decls.push(ParamDecl { name: tweak::UNIFORM.into(), ty: ParamType::Float });
        shaders::compile_entry(&source, &decls, false).ok().map(|_| Arc::new(source))
    }

    pub(super) fn move_tweak(&mut self, position: Point<Pixels>, fine: bool) {
        let Some(t) = &mut self.tweak else { return };
        if fine != t.fine {
            t.anchor = (t.value, position.x);
            t.fine = fine;
        }
        let dx = f64::from(f32::from(position.x - t.anchor.1));
        let v = tweak::dragged(&t.lit, t.anchor.0, dx, fine);
        if v == t.value {
            return;
        }
        t.value = v;
        t.text = tweak::format(&t.lit, v, fine, tweak::byte_before(&t.base, &t.lit));
        if t.live.is_none() {
            let every = if t.lang == Lang::Script { SCRIPT_REWRITE } else { SHADER_REWRITE };
            if t.applied.elapsed() >= every {
                t.applied = Instant::now();
                let (id, source) = (t.id, tweak::apply(&t.base, &[(t.lit.range.clone(), t.text.clone())]));
                self.set_target_source(id, source);
            }
        }
        self.push_scene();
    }

    /// Release: the number is written into the editor (one undo step) and compiled as is.
    pub(super) fn end_tweak(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.drag = None;
        let Some(t) = self.tweak.take() else { return };
        let original = &t.base[t.lit.range.clone()];
        if t.text != original && self.selected == Some(t.id) {
            let (range, text) = (t.lit.range.clone(), t.text.clone());
            self.editor.update(cx, |e, cx| {
                e.set_selected_range(range, cx);
                e.replace(text, window, cx);
            });
        }
        // The editor's change event normally does this; make sure even if it didn't fire.
        let source = tweak::apply(&t.base, &[(t.lit.range.clone(), t.text.clone())]);
        self.set_target_source(t.id, source);
        self.push_scene();
        cx.notify();
    }

    /// For the scene: the source and extra uniform a node renders with while one of its
    /// numbers is being dragged, and a key that changes when that starts or stops.
    pub(super) fn live_tweak(&self, id: NodeId) -> Option<(Arc<String>, u64)> {
        let t = self.tweak.as_ref().filter(|t| t.id == id)?;
        let live = t.live.clone()?;
        Some((live, 0x7_7EA4 ^ ((t.lit.range.start as u64) << 20)))
    }

    pub(super) fn tweak_value(&self) -> Option<f32> {
        self.tweak.as_ref().filter(|t| t.live.is_some()).map(|t| t.value as f32)
    }

    /// Alt+K: the number under the mouse (with Ctrl held) or at the text cursor becomes a knob.
    pub(super) fn make_knob(&mut self, _: &MakeKnob, window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, lang)) = self.tweak_target() else { return };
        let (text, cursor) = {
            let e = self.editor.read(cx);
            (e.value().to_string(), e.cursor())
        };
        let lit = self
            .tweak_hover
            .and_then(|b| tweak::literals(&text).into_iter().find(|l| self.editor.read(cx).range_to_bounds(&l.range) == Some(b)))
            .or_else(|| tweak::literal_at(&text, cursor));
        if lit.is_none() && lang == Lang::Script {
            if let Some(name) = uniform_on_line(&text, cursor) {
                self.bar_control_for(id, &name, cx);
                return;
            }
        }
        let Some(lit) = lit else {
            self.status = Some("Alt+K: put the cursor on a number (or hold Ctrl over one) to make it a knob".into());
            cx.notify();
            return;
        };
        let params: Vec<String> = self.graph.params.iter().map(|p| p.name.clone()).collect();
        let p = tweak::promote(&text, &lit, lang, |n| params.iter().any(|p| p == n));
        self.checkpoint();
        // A control in the bar: a shader reads it as a uniform; a script's knob is bound to it.
        let scope = if lang == Lang::Shader { Scope::Nodes(vec![id]) } else { Scope::Nodes(Vec::new()) };
        let pid = self.graph.add_param(ControlKind::Knob, scope);
        if let Some(param) = self.graph.param_mut(pid) {
            param.name = p.name.clone();
            param.value = [p.value, 0.0];
            param.default = [p.value, 0.0];
            param.min = p.min;
            param.max = p.max;
            if lang == Lang::Script {
                param.scripts.push(crate::graph::ScriptBinding { script: id, uniform: p.name.clone(), axis: 0 });
            }
        }
        self.editor.update(cx, |e, cx| {
            for (range, new) in &p.edits {
                e.set_selected_range(range.clone(), cx);
                e.replace(new.clone(), window, cx);
            }
        });
        self.set_target_source(id, tweak::apply(&text, &p.edits));
        self.tweak_hover = None;
        self.status = Some(
            format!(
                "`{}` is now a knob ({} .. {}){}",
                p.name,
                tweak::fmt_num(p.min),
                tweak::fmt_num(p.max),
                if lang == Lang::Shader { " on this node; drag modulators onto it" } else { " in the control bar, driving the script" }
            )
            .into(),
        );
        self.push_scene();
        cx.notify();
    }

    /// A control in the bar for a script's existing knob (Alt+K on its `uniform` line).
    fn bar_control_for(&mut self, script: NodeId, name: &str, cx: &mut Context<Self>) {
        if self.graph.script_control(script, name).is_some() {
            self.status = Some(format!("`{name}` is already in the control bar").into());
            cx.notify();
            return;
        }
        let Some(ModKind::Script(s)) = self.graph.modulator(script).map(|m| &m.kind) else { return };
        let Some(u) = s.interface().0.into_iter().find(|u| u.name == name) else {
            self.status = Some(format!("`{name}` isn't a knob yet (fix the script's errors first?)").into());
            cx.notify();
            return;
        };
        let value = s.value(&u);
        self.checkpoint();
        let mut control = name.to_string();
        let mut n = 2;
        while self.graph.params.iter().any(|p| p.name == control) {
            control = format!("{name}{n}");
            n += 1;
        }
        let pid = self.graph.add_param(ControlKind::Knob, Scope::Nodes(Vec::new()));
        if let Some(p) = self.graph.param_mut(pid) {
            p.name = control.clone();
            (p.min, p.max) = (u.min, u.max);
            p.value = [value, 0.0];
            p.default = [u.default, 0.0];
            p.scripts.push(crate::graph::ScriptBinding { script, uniform: name.to_string(), axis: 0 });
        }
        self.status = Some(format!("`{control}` is now in the control bar, driving the script").into());
        self.push_scene();
        cx.notify();
    }

    /// The code editor, with Ctrl-drag on numbers and the overlay that shows it.
    pub(super) fn tweakable_editor(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mark = self
            .tweak
            .as_ref()
            .map(|t| (t.bounds, t.text.clone(), true))
            .or_else(|| self.tweak_hover.map(|b| (b, "drag · Shift fine · Alt+K knob".to_string(), false)));
        div()
            .flex_1()
            .min_h_0()
            .child(Editor::new(&self.editor).h_full().bordered(false))
            .capture_any_mouse_down(cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                if ev.button == MouseButton::Left && ev.modifiers.control && this.start_tweak(ev.position, ev.modifiers.shift, cx) {
                    window.prevent_default();
                    cx.stop_propagation();
                }
            }))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if this.tweak.is_none() {
                    this.hover_tweak(ev.position, ev.modifiers.control, cx);
                }
            }))
            .on_modifiers_changed(cx.listener(|this, ev: &ModifiersChangedEvent, _, cx| {
                if !ev.modifiers.control && this.tweak_hover.is_some() {
                    this.tweak_hover = None;
                    cx.notify();
                }
            }))
            .children(mark.map(|(b, label, active)| {
                deferred(
                    anchored().position(b.origin - point(px(3.), px(22.))).child(
                        div()
                            .flex()
                            .flex_col()
                            .items_start()
                            .child(
                                div()
                                    .px_1()
                                    .h(px(18.))
                                    .rounded_sm()
                                    .bg(rgb(if active { colors::ACCENT } else { colors::NODE }))
                                    .text_xs()
                                    .text_color(rgb(if active { colors::BG } else { colors::TEXT }))
                                    .font_family("Consolas")
                                    .child(label),
                            )
                            .child(
                                div()
                                    .mt(px(4.))
                                    .w(b.size.width + px(6.))
                                    .h(b.size.height)
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(rgb(colors::ACCENT)),
                            ),
                    ),
                )
                .with_priority(2)
            }))
    }
}

/// The knob declared on the cursor's line (`uniform float a, b;`: the name under the cursor,
/// or the first).
fn uniform_on_line(text: &str, cursor: usize) -> Option<String> {
    let cursor = cursor.min(text.len());
    let start = text[..cursor].rfind('\n').map_or(0, |i| i + 1);
    let end = text[cursor..].find('\n').map_or(text.len(), |i| cursor + i);
    let line = &text[start..end];
    let code = line.split("//").next()?;
    let names = code.trim().strip_prefix("uniform")?.trim().strip_prefix("float")?.trim().strip_suffix(';')?;
    let at = start + line.find(names)?;
    let mut offset = at;
    let mut first = None;
    for name in names.split(',') {
        let (a, b) = (offset, offset + name.len());
        offset = b + 1;
        let name = name.trim().to_string();
        if (a..=b).contains(&cursor) {
            return Some(name);
        }
        first.get_or_insert(name);
    }
    first
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_the_uniform_on_the_line() {
        let t = "// x\nuniform float a, bb; // 0..1 = 0\nfloat c = 1.0;\n";
        assert_eq!(super::uniform_on_line(t, 6).as_deref(), Some("a"));
        assert_eq!(super::uniform_on_line(t, t.find("bb").unwrap() + 1).as_deref(), Some("bb"));
        assert_eq!(super::uniform_on_line(t, t.find("0..1").unwrap()).as_deref(), Some("a"));
        assert_eq!(super::uniform_on_line(t, t.find("float c").unwrap()), None);
    }
}
