//! Undo/redo for graph edits: whole-graph snapshots taken just before each structural edit
//! (cheap: shader sources are shared `Arc`s). Text edits in the code editor have the
//! editor's own undo.

use super::*;

const LIMIT: usize = 100;

#[derive(Default)]
pub(super) struct History {
    undo: Vec<Graph>,
    redo: Vec<Graph>,
}

impl History {
    pub fn push(&mut self, g: Graph) {
        self.undo.push(g);
        if self.undo.len() > LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// Swaps `current` for the previous snapshot; returns false if there is none.
    pub fn undo(&mut self, current: &mut Graph) -> bool {
        let Some(prev) = self.undo.pop() else { return false };
        self.redo.push(std::mem::replace(current, prev));
        true
    }

    pub fn redo(&mut self, current: &mut Graph) -> bool {
        let Some(next) = self.redo.pop() else { return false };
        self.undo.push(std::mem::replace(current, next));
        true
    }
}

impl FeedbackApp {
    /// Remembers the graph as it is, before an edit.
    pub(super) fn checkpoint(&mut self) {
        self.history.push(self.graph.clone());
    }

    pub(super) fn undo(&mut self, _: &Undo, window: &mut Window, cx: &mut Context<Self>) {
        if self.history.undo(&mut self.graph) {
            self.after_history(window, cx, "undone");
        }
    }

    pub(super) fn redo(&mut self, _: &Redo, window: &mut Window, cx: &mut Context<Self>) {
        if self.history.redo(&mut self.graph) {
            self.after_history(window, cx, "redone");
        }
    }

    /// Re-syncs selection, views and the editor with a restored graph.
    pub(super) fn after_history(&mut self, window: &mut Window, cx: &mut Context<Self>, what: &str) {
        let exists = |g: &Graph, id: NodeId| g.node(id).is_some();
        if self.selected.is_some_and(|id| !exists(&self.graph, id)) {
            self.selected = None;
        }
        if let Some(node) = self.selected.and_then(|id| self.graph.node(id)) {
            let source = node.source.to_string();
            self.editor.update(cx, |e, cx| e.set_value(source, window, cx));
        }
        for slot in [&mut self.background, &mut self.pane] {
            if slot.is_some_and(|id| !exists(&self.graph, id)) {
                *slot = None;
            }
        }
        self.selection.retain(|id| {
            self.graph.node(*id).is_some() || self.graph.modulator(*id).is_some() || self.graph.audio_node(*id).is_some()
        });
        self.status = Some(what.to_string().into());
        self.push_scene();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::History;
    use crate::graph::Graph;

    #[test]
    fn undo_and_redo_restore_graphs() {
        let mut h = History::default();
        let mut g = Graph::starter();
        let before = g.nodes.len();
        h.push(g.clone());
        g.add_node("x", [0.0; 2], "void mainImage(out vec4 c, in vec2 p) {}");
        assert!(h.undo(&mut g));
        assert_eq!(g.nodes.len(), before);
        assert!(h.redo(&mut g));
        assert_eq!(g.nodes.len(), before + 1);
        assert!(!h.redo(&mut g));
    }
}
