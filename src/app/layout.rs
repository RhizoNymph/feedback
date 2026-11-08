//! Window layout (ADR-73): collapsing the sidebars to slim strips, and maximizing one pane to
//! fill the pane area.
//!
//! The pane area is the row between the control bar and the timeline: the primary sidebar
//! (library, MIDI or PERFORM) on the left, then the graph, the viewer pane and the code editor,
//! which doubles as the secondary sidebar on the right. The timeline drawer is the bottom
//! panel. Maximizing only hides things; widths, collapsed sidebars and open panels are left as
//! they were, so restoring brings back exactly the same layout.

use gpui_kit::component::IconName;

use super::*;
use crate::settings::Layout;

/// Thickness of a collapsed sidebar's strip (and of the folded control bar).
pub(super) const STRIP: f32 = 20.0;

/// The panes in the pane area that can be maximized.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum PaneKind {
    #[default]
    Graph,
    /// The viewer pane a node's PANE button opens.
    View,
    /// The code editor of the selected node or script.
    Editor,
}

impl PaneKind {
    fn label(self) -> &'static str {
        match self {
            PaneKind::Graph => "the graph",
            PaneKind::View => "the viewer pane",
            PaneKind::Editor => "the editor",
        }
    }
}

/// What the primary sidebar shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum LeftPanel {
    Library,
    Midi,
    Perform,
}

/// Which pane is maximized, and which one keyboard maximizing applies to.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) struct Panes {
    pub maximized: Option<PaneKind>,
    /// The pane last clicked in.
    pub active: PaneKind,
}

impl Panes {
    /// The maximized pane, if it is still open (`open` says which panes are).
    pub fn maximized(&self, open: impl Fn(PaneKind) -> bool) -> Option<PaneKind> {
        self.maximized.filter(|p| open(*p))
    }

    /// Whether `pane` is on screen: open, and either nothing or it is maximized.
    pub fn shown(&self, pane: PaneKind, open: impl Fn(PaneKind) -> bool) -> bool {
        open(pane) && self.maximized(&open).is_none_or(|m| m == pane)
    }

    /// The keyboard toggle: restore if something is maximized, otherwise maximize the active
    /// pane (or the graph, if the active pane has been closed).
    pub fn toggle(&mut self, open: impl Fn(PaneKind) -> bool) {
        self.maximized = match self.maximized(&open) {
            Some(_) => None,
            None if open(self.active) => Some(self.active),
            None => Some(PaneKind::Graph),
        };
    }

    /// The button on a pane: maximize that pane, or restore if it already is.
    pub fn toggle_pane(&mut self, pane: PaneKind) {
        self.active = pane;
        self.maximized = if self.maximized == Some(pane) { None } else { Some(pane) };
    }
}

impl FeedbackApp {
    /// Whether a pane is open (in the normal layout, before maximizing).
    pub(super) fn pane_open(&self, pane: PaneKind) -> bool {
        match pane {
            PaneKind::Graph => true,
            PaneKind::View => self.pane.is_some(),
            PaneKind::Editor => self.editor_open() && !self.layout.right,
        }
    }

    /// Whether the selected node or script has an editor to show.
    pub(super) fn editor_open(&self) -> bool {
        self.selected.is_some_and(|id| {
            self.graph.node(id).is_some()
                || matches!(self.graph.modulator(id).map(|m| &m.kind), Some(crate::modulation::ModKind::Script(_)))
        })
    }

    pub(super) fn pane_shown(&self, pane: PaneKind) -> bool {
        self.panes.shown(pane, |p| self.pane_open(p))
    }

    pub(super) fn maximized_pane(&self) -> Option<PaneKind> {
        self.panes.maximized(|p| self.pane_open(p))
    }

    fn left_open(&self) -> bool {
        self.show_library || self.show_midi || self.show_perform
    }

    pub(super) fn toggle_maximize(&mut self, _: &ToggleMaximize, _: &mut Window, cx: &mut Context<Self>) {
        let mut panes = self.panes;
        panes.toggle(|p| self.pane_open(p));
        self.panes = panes;
        self.status = Some(match panes.maximized {
            Some(p) => format!("maximized {} · Ctrl+K Ctrl+M restores", p.label()).into(),
            None => "layout restored".into(),
        });
        self.push_scene();
        cx.notify();
    }

    fn maximize_pane(&mut self, pane: PaneKind, cx: &mut Context<Self>) {
        self.panes.toggle_pane(pane);
        self.push_scene();
        cx.notify();
    }

    /// The toolbar's Library / MIDI / PERFORM buttons: open that panel (bringing the sidebar
    /// back if it was collapsed or behind a maximized pane), or close it if it's showing.
    pub(super) fn toggle_left_panel(&mut self, which: LeftPanel, cx: &mut Context<Self>) {
        let on = match which {
            LeftPanel::Library => self.show_library,
            LeftPanel::Midi => self.show_midi,
            LeftPanel::Perform => self.show_perform,
        };
        let visible = on && !self.layout.left && self.maximized_pane().is_none();
        self.show_library = which == LeftPanel::Library && !visible;
        self.show_midi = which == LeftPanel::Midi && !visible;
        self.show_perform = which == LeftPanel::Perform && !visible;
        if !visible {
            self.layout.left = false;
            self.panes.maximized = None;
        }
        self.layout_changed(cx);
    }

    /// Ctrl+B: fold the primary sidebar away or bring it back. With no panel open it opens the
    /// library.
    pub(super) fn toggle_primary_sidebar(&mut self, _: &TogglePrimarySidebar, _: &mut Window, cx: &mut Context<Self>) {
        if self.maximized_pane().is_some() {
            // The sidebars are hidden behind a maximized pane: bring the layout back with it.
            self.panes.maximized = None;
            self.layout.left = false;
        } else if !self.left_open() {
            self.layout.left = false;
        } else {
            self.layout.left = !self.layout.left;
        }
        if !self.left_open() {
            self.show_library = true;
        }
        self.layout_changed(cx);
    }

    /// Ctrl+Alt+B: fold the code editor away or bring it back.
    pub(super) fn toggle_secondary_sidebar(&mut self, _: &ToggleSecondarySidebar, _: &mut Window, cx: &mut Context<Self>) {
        if self.maximized_pane().is_some_and(|m| m != PaneKind::Editor) {
            self.panes.maximized = None;
            self.layout.right = false;
        } else {
            self.layout.right = !self.layout.right;
        }
        if !self.editor_open() {
            self.status = Some(
                if self.layout.right { "editor collapsed (select a node to edit it)" } else { "select a node to open its editor" }.into(),
            );
        }
        self.layout_changed(cx);
    }

    /// Ctrl+J: fold the timeline drawer away or bring it back; with none open, opens the last
    /// take's.
    pub(super) fn toggle_bottom_panel(&mut self, _: &ToggleBottomPanel, _: &mut Window, cx: &mut Context<Self>) {
        if self.timeline.is_some_and(|t| t < self.graph.perform.takes.len()) {
            self.layout.bottom = !self.layout.bottom;
        } else if let Some(last) = self.graph.perform.takes.len().checked_sub(1) {
            self.timeline = Some(last);
            self.layout.bottom = false;
        } else {
            self.status = Some("no takes yet: record one in PERFORM to get a timeline".into());
        }
        self.layout_changed(cx);
    }

    pub(super) fn set_layout(&mut self, f: impl FnOnce(&mut Layout), cx: &mut Context<Self>) {
        f(&mut self.layout);
        self.layout_changed(cx);
    }

    /// Keeps the folded panels in the settings file (the maximized pane isn't kept).
    fn layout_changed(&mut self, cx: &mut Context<Self>) {
        if self.layout != self.saved_layout {
            self.saved_layout = self.layout;
            if let Err(e) = crate::settings::Settings::save_layout(self.layout) {
                self.status = Some(format!("could not save the layout: {e:#}").into());
            }
        }
        self.push_scene();
        cx.notify();
    }

    /// The maximize / restore button for a pane's header.
    pub(super) fn maximize_button(&self, pane: PaneKind, cx: &mut Context<Self>) -> Button {
        let max = self.maximized_pane() == Some(pane);
        Button::new(SharedString::from(format!("maximize-{pane:?}")))
            .xsmall()
            .ghost()
            .icon(if max { IconName::Minimize } else { IconName::Maximize })
            .tooltip(if max {
                "Restore the layout (Ctrl+K Ctrl+M)"
            } else {
                "Maximize: fill the pane area (Ctrl+K Ctrl+M maximizes the pane you last clicked in)"
            })
            .on_click(cx.listener(move |this, _, _, cx| this.maximize_pane(pane, cx)))
    }

    /// The primary sidebar: its panel under a header with a collapse toggle, or a slim strip.
    pub(super) fn render_left_sidebar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (title, panel) = if self.show_library {
            ("LIBRARY", "library")
        } else if self.show_midi {
            ("MIDI", "MIDI panel")
        } else if self.show_perform {
            ("PERFORM", "PERFORM panel")
        } else {
            return None;
        };
        if self.layout.left {
            return Some(
                side_strip("left-strip", "▸", title, format!("Show the {panel} (Ctrl+B)").into(), true)
                    .on_click(cx.listener(|this, _, _, cx| this.set_layout(|l| l.left = false, cx)))
                    .into_any_element(),
            );
        }
        let body = if self.show_library {
            self.render_library(cx).into_any_element()
        } else if self.show_midi {
            self.render_midi_panel(cx).into_any_element()
        } else {
            self.render_perform_panel(cx).into_any_element()
        };
        Some(
            div()
                .h_full()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .h(px(STRIP))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .pl_3()
                        .bg(rgb(colors::PANEL))
                        .border_b_1()
                        .border_r_1()
                        .border_color(rgb(colors::BORDER))
                        .text_xs()
                        .text_color(rgb(colors::MUTED))
                        .child(div().flex_1().child(title))
                        .child(
                            fold_toggle("left-collapse", "◂ hide", format!("Collapse the {panel} (Ctrl+B)").into())
                                .on_click(cx.listener(|this, _, _, cx| this.set_layout(|l| l.left = true, cx))),
                        ),
                )
                .child(div().flex_1().min_h_0().flex().child(body))
                .into_any_element(),
        )
    }

    /// The secondary sidebar folded to a strip on the right.
    pub(super) fn render_right_strip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        side_strip("right-strip", "◂", "EDITOR", "Show the editor (Ctrl+Alt+B)".into(), false)
            .on_click(cx.listener(|this, _, _, cx| this.set_layout(|l| l.right = false, cx)))
    }

    /// The collapse toggle in the editor's header.
    pub(super) fn editor_collapse_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        fold_toggle("right-collapse", "▸ hide", "Collapse the editor (Ctrl+Alt+B)".into()).on_click(cx.listener(|this, _, _, cx| {
            this.panes.maximized = None;
            this.set_layout(|l| l.right = true, cx)
        }))
    }

    /// Records which pane a click landed in, for Ctrl+K Ctrl+M.
    pub(super) fn activate_pane(&mut self, pane: PaneKind) {
        self.panes.active = pane;
    }
}

/// The small text toggle that folds a panel ("▴ hide" on the control bar, "◂ hide" on the
/// library, ...), in one style everywhere.
pub(super) fn fold_toggle(id: &'static str, label: impl Into<SharedString>, tooltip: SharedString) -> Stateful<Div> {
    div()
        .id(id)
        .px_2()
        .flex_shrink_0()
        .text_xs()
        .text_color(rgb(colors::MUTED))
        .cursor_pointer()
        .hover(|s| s.text_color(rgb(colors::TEXT)))
        .child(label.into())
        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx))
}

/// A collapsed sidebar: a slim full-height strip with an arrow and the panel's name running
/// down it. Clicking anywhere on it brings the panel back.
fn side_strip(id: &'static str, arrow: &'static str, title: &'static str, tooltip: SharedString, left: bool) -> Stateful<Div> {
    div()
        .id(id)
        .w(px(STRIP))
        .h_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .items_center()
        .pt_1()
        .gap(px(1.))
        .bg(rgb(colors::PANEL))
        .map(|d| if left { d.border_r_1() } else { d.border_l_1() })
        .border_color(rgb(colors::BORDER))
        .text_xs()
        .text_color(rgb(colors::MUTED))
        .cursor_pointer()
        .hover(|s| s.text_color(rgb(colors::TEXT)).bg(rgb(colors::NODE)))
        .child(div().pb_1().child(arrow))
        .children(title.chars().map(|c| div().line_height(px(13.)).child(c.to_string())))
        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx))
}

#[cfg(test)]
mod tests {
    use super::{PaneKind, Panes};

    #[test]
    fn maximize_and_restore() {
        let all = |_: PaneKind| true;
        let mut p = Panes::default();
        assert!(p.shown(PaneKind::View, all));
        // The keyboard toggle maximizes the active pane, then restores.
        p.active = PaneKind::Editor;
        p.toggle(all);
        assert_eq!(p.maximized, Some(PaneKind::Editor));
        assert!(p.shown(PaneKind::Editor, all));
        assert!(!p.shown(PaneKind::Graph, all));
        assert!(!p.shown(PaneKind::View, all));
        p.toggle(all);
        assert_eq!(p.maximized, None);
        assert!(p.shown(PaneKind::Graph, all) && p.shown(PaneKind::View, all) && p.shown(PaneKind::Editor, all));
    }

    #[test]
    fn closed_panes() {
        let no_view = |k: PaneKind| k != PaneKind::View;
        let mut p = Panes { maximized: None, active: PaneKind::View };
        // The active pane was closed: the graph is maximized instead.
        p.toggle(no_view);
        assert_eq!(p.maximized, Some(PaneKind::Graph));
        assert!(!p.shown(PaneKind::View, no_view));
        // A maximized pane that gets closed no longer hides the others.
        let mut p = Panes { maximized: Some(PaneKind::View), active: PaneKind::View };
        assert_eq!(p.maximized(no_view), None);
        assert!(p.shown(PaneKind::Graph, no_view) && p.shown(PaneKind::Editor, no_view));
        p.toggle(no_view);
        assert_eq!(p.maximized, Some(PaneKind::Graph));
    }

    #[test]
    fn pane_button() {
        let mut p = Panes::default();
        p.toggle_pane(PaneKind::View);
        assert_eq!((p.maximized, p.active), (Some(PaneKind::View), PaneKind::View));
        // Another pane's button switches straight to it; its own button restores.
        p.toggle_pane(PaneKind::Graph);
        assert_eq!(p.maximized, Some(PaneKind::Graph));
        p.toggle_pane(PaneKind::Graph);
        assert_eq!(p.maximized, None);
    }
}
