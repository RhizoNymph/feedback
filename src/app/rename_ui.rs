//! Renaming nodes (shader, modulator, audio) and tracks: double-click a name. Also renames
//! your scripts and devices in the library panel.

use gpui_kit::component::input::Input;

use super::*;

/// What's being renamed.
#[derive(Clone, PartialEq)]
pub(super) enum RenameTarget {
    Node(NodeId),
    Library(library_ui::LibraryItem),
}

pub(super) struct Rename {
    target: RenameTarget,
    input: Entity<InputState>,
    _sub: Subscription,
}

impl FeedbackApp {
    pub(super) fn current_name(&self, id: NodeId) -> Option<String> {
        self.graph
            .node(id)
            .map(|n| n.name.clone())
            .or_else(|| self.graph.modulator(id).map(|m| m.name.clone()))
            .or_else(|| self.graph.audio_node(id).map(|n| n.name.clone()))
            .or_else(|| self.graph.device(id).map(|d| d.name.clone()))
    }

    pub(super) fn begin_rename(&mut self, id: NodeId, window: &mut Window, cx: &mut Context<Self>) {
        self.begin_rename_of(RenameTarget::Node(id), window, cx);
    }

    pub(super) fn begin_rename_of(&mut self, target: RenameTarget, window: &mut Window, cx: &mut Context<Self>) {
        let name = match &target {
            RenameTarget::Node(id) => self.current_name(*id),
            RenameTarget::Library(item) => Some(item.name.clone()),
        };
        let Some(name) = name else { return };
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name));
        let t = target.clone();
        let sub = cx.subscribe_in(&input, window, move |this, input, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                let new = input.read(cx).value().trim().to_string();
                this.finish_rename(t.clone(), new, cx);
            }
        });
        input.update(cx, |i, cx| i.focus(window, cx));
        self.rename = Some(Rename { target, input, _sub: sub });
        cx.notify();
    }

    fn finish_rename(&mut self, target: RenameTarget, new: String, cx: &mut Context<Self>) {
        match target {
            RenameTarget::Node(id) => self.apply_rename(id, new, cx),
            RenameTarget::Library(item) => {
                self.rename = None;
                self.rename_library_item(item, new, cx);
            }
        }
    }

    fn apply_rename(&mut self, id: NodeId, new: String, cx: &mut Context<Self>) {
        self.rename = None;
        let clean: String = new.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect();
        if clean.is_empty() || Some(&clean) == self.current_name(id).as_ref() {
            cx.notify();
            return;
        }
        let taken = self.graph.nodes.iter().any(|n| n.name == clean && n.id != id)
            || self.graph.modulators.iter().any(|m| m.name == clean && m.id != id)
            || self.graph.audio_nodes.iter().any(|n| n.name == clean && n.id != id);
        if taken {
            self.status = Some(format!("a node called {clean} already exists").into());
            cx.notify();
            return;
        }
        self.checkpoint();
        if let Some(n) = self.graph.node_mut(id) {
            // The shader file follows the name; the old file is removed on the next save.
            let old = self.project_dir.join(&n.shader);
            n.name = clean.clone();
            n.shader = std::path::PathBuf::from(crate::graph::SHADER_DIR).join(format!("{clean}.glsl"));
            n.dirty = true;
            if old.exists() {
                let _ = std::fs::remove_file(old);
            }
        } else if let Some(m) = self.graph.modulator_mut(id) {
            m.name = clean.clone();
        } else if let Some(n) = self.graph.audio_node_mut(id) {
            n.name = clean.clone();
        } else if let Some(d) = self.graph.device_mut(id) {
            d.name = clean.clone();
        }
        self.status = Some(format!("renamed to {clean} (save to write the shader file)").into());
        cx.notify();
    }

    pub(super) fn render_rename(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let r = self.rename.as_ref()?;
        let target = r.target.clone();
        let title = match &target {
            RenameTarget::Node(_) => "Rename".to_string(),
            RenameTarget::Library(item) => format!("Rename the {} {} in your library", item.kind.label(), item.name),
        };
        Some(
            div()
                .id("rename-overlay")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(0x0b0c0f99))
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                    this.rename = None;
                    cx.notify();
                }))
                .child(
                    div()
                        .id("rename-box")
                        .w(px(320.))
                        .p_3()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .rounded_lg()
                        .border_1()
                        .border_color(rgb(colors::BORDER))
                        .bg(rgb(colors::PANEL))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(div().text_sm().child(title))
                        .child(Input::new(&r.input).small())
                        .child(
                            div().flex().gap_2().child(div().flex_1()).child(
                                Button::new("rename-ok").small().primary().label("Rename").on_click(cx.listener(move |this, _, _, cx| {
                                    let new = this.rename.as_ref().map(|r| r.input.read(cx).value().trim().to_string()).unwrap_or_default();
                                    this.finish_rename(target.clone(), new, cx);
                                })),
                            ),
                        ),
                )
                .into_any_element(),
        )
    }
}
