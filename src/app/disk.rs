//! Picks up project files changed on disk (FU-52): by the Claude pane working in the project
//! folder, or an outside editor. Twice a second the project file, every node's shader and every
//! script are checked against when feedback last read or wrote them (modified time and size).
//!
//! - A shader or script changed: reloaded and recompiled live, unless it has edits not yet
//!   saved, then asked (reload, or keep mine).
//! - The project file changed: the graph is reloaded in place (renderer, outputs, audio and the
//!   Claude session keep running), asked first if there are unsaved changes.
//!
//! Each reload is one undo step. Files that don't load (half-written, say) are skipped until
//! they change again.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use super::*;
use crate::modulation::ModKind;

const EVERY: Duration = Duration::from_millis(500);

type Stamp = (SystemTime, u64);

fn stamp(path: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

#[derive(Default)]
pub(super) struct DiskState {
    /// Each file as feedback last read or wrote it (absolute paths).
    seen: HashMap<PathBuf, Option<Stamp>>,
    dir: PathBuf,
    checked: Option<Instant>,
    /// A question about a change is open: no more checks until it's answered.
    asking: bool,
}

/// What changed, found by `changes`.
#[derive(Debug, PartialEq)]
pub(super) enum Change {
    Project,
    Node(NodeId),
    Script(NodeId),
}

/// The project's files: the project file, then each node's shader and each script.
fn files(g: &Graph, dir: &Path) -> Vec<(PathBuf, Option<Change>)> {
    let mut out = vec![(dir.join(crate::graph::PROJECT_FILE), Some(Change::Project))];
    out.extend(g.nodes.iter().map(|n| (dir.join(&n.shader), Some(Change::Node(n.id)))));
    out.extend(g.modulators.iter().filter_map(|m| match &m.kind {
        ModKind::Script(s) => Some((dir.join(&s.file), Some(Change::Script(m.id)))),
        _ => None,
    }));
    out
}

impl DiskState {
    /// Remembers every file as it is now (after loading or saving).
    pub fn remember(&mut self, g: &Graph, dir: &Path) {
        self.dir = dir.to_path_buf();
        self.seen = files(g, dir).into_iter().map(|(p, _)| {
            let s = stamp(&p);
            (p, s)
        }).collect();
    }

    /// Marks one file as seen as it is now.
    fn mark(&mut self, path: &Path) {
        self.seen.insert(path.to_path_buf(), stamp(path));
    }

    /// The files that have changed since they were remembered (a changed project file first,
    /// and alone: reloading it covers the rest). Files that are gone are left alone.
    pub fn changes(&self, g: &Graph, dir: &Path) -> Vec<(PathBuf, Change)> {
        let mut out = Vec::new();
        for (path, change) in files(g, dir) {
            let Some(change) = change else { continue };
            let now = stamp(&path);
            if now.is_none() || self.seen.get(&path).is_some_and(|s| *s == now) {
                continue;
            }
            if change == Change::Project {
                return vec![(path, change)];
            }
            out.push((path, change));
        }
        out
    }
}

impl FeedbackApp {
    /// Called every frame; looks at the disk at most twice a second.
    pub(super) fn check_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.disk.asking || self.disk.checked.is_some_and(|t| t.elapsed() < EVERY) {
            return;
        }
        self.disk.checked = Some(Instant::now());
        if self.disk.dir != self.project_dir {
            // Opened or saved elsewhere since: start from what's there.
            self.disk.remember(&self.graph, &self.project_dir.clone());
            return;
        }
        for (path, change) in self.disk.changes(&self.graph, &self.project_dir) {
            match change {
                Change::Project => self.project_changed(path, window, cx),
                Change::Node(id) | Change::Script(id) => self.source_changed(path, id, window, cx),
            }
            if self.disk.asking {
                return;
            }
        }
    }

    fn project_changed(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let graph = match Graph::load(&self.project_dir) {
            Ok(g) => g,
            Err(e) => {
                self.disk.mark(&path);
                self.status = Some(format!("{} changed on disk but doesn't load: {e:#}", crate::graph::PROJECT_FILE).into());
                cx.notify();
                return;
            }
        };
        if !self.unsaved() {
            self.reload_graph(graph, window, cx);
            return;
        }
        self.disk.asking = true;
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("{} changed on disk", crate::graph::PROJECT_FILE),
            Some("Something else (Claude?) changed the project file, and you have unsaved changes here. Reload loses them (Ctrl+Z brings them back); Keep Mine leaves the graph as it is, and saving will overwrite the file."),
            &["Reload", "Keep Mine"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let choice = answer.await.unwrap_or(1);
            let _ = this.update_in(cx, |this, window, cx| {
                this.disk.asking = false;
                if choice == 0 {
                    // Load again: it may have changed while the question was open.
                    match Graph::load(&this.project_dir) {
                        Ok(g) => this.reload_graph(g, window, cx),
                        Err(e) => this.status = Some(format!("couldn't reload: {e:#}").into()),
                    }
                } else {
                    let dir = this.project_dir.clone();
                    this.disk.mark(&dir.join(crate::graph::PROJECT_FILE));
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The graph from disk in place of this one, as undo would swap it.
    fn reload_graph(&mut self, graph: Graph, window: &mut Window, cx: &mut Context<Self>) {
        self.checkpoint();
        self.graph = graph;
        self.sync_audio();
        // The editor shows the selection's new source.
        let selected = self.selected.take();
        self.after_history(window, cx, &format!("reloaded {} (changed on disk)", crate::graph::PROJECT_FILE));
        if selected.is_some_and(|id| self.graph.node(id).is_some() || self.graph.modulator(id).is_some()) {
            self.select(selected, window, cx);
        }
        self.mark_saved();
    }

    fn source_changed(&mut self, path: PathBuf, id: NodeId, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(text) = std::fs::read_to_string(&path) else { return };
        let (current, dirty) = if let Some(n) = self.graph.node(id) {
            (n.source.to_string(), n.dirty)
        } else if let Some(ModKind::Script(s)) = self.graph.modulator(id).map(|m| &m.kind) {
            (s.source.to_string(), s.dirty)
        } else {
            return;
        };
        let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        if text == current {
            self.disk.mark(&path);
            if dirty {
                // What's on disk is what's here now: nothing left unsaved.
                self.set_reloaded(id, text, window, cx);
            }
            return;
        }
        if !dirty {
            self.checkpoint();
            self.set_reloaded(id, text, window, cx);
            self.disk.mark(&path);
            self.status = Some(format!("reloaded {name} (changed on disk)").into());
            cx.notify();
            return;
        }
        self.disk.asking = true;
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("{name} changed on disk"),
            Some("Something else (Claude?) changed this file, and you have unsaved edits in it here. Reload takes the file's version; Keep Mine keeps your edits, and saving will overwrite the file."),
            &["Reload", "Keep Mine"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let choice = answer.await.unwrap_or(1);
            let _ = this.update_in(cx, |this, window, cx| {
                this.disk.asking = false;
                if choice == 0 {
                    if let Ok(text) = std::fs::read_to_string(&path) {
                        this.checkpoint();
                        this.set_reloaded(id, text, window, cx);
                        this.status = Some(format!("reloaded {name}").into());
                    }
                }
                this.disk.mark(&path);
                cx.notify();
            });
        })
        .detach();
    }

    /// A node's or script's source as read from disk: recompiled, not unsaved, and in the
    /// editor if it's showing it.
    fn set_reloaded(&mut self, id: NodeId, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(n) = self.graph.node_mut(id) {
            n.set_source(text.clone());
            n.dirty = false;
        } else if let Some(ModKind::Script(s)) = self.graph.modulator_mut(id).map(|m| &mut m.kind) {
            s.set_source(text.clone());
            s.dirty = false;
        }
        if self.selected == Some(id) && !self.editing_light_script() {
            self.editor.update(cx, |e, cx| e.set_value(text, window, cx));
        }
        self.push_scene();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{Change, DiskState};
    use crate::graph::Graph;

    #[test]
    fn changed_files_are_found_and_the_project_file_comes_alone() {
        let dir = std::env::temp_dir().join(format!("feedback-disk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut g = Graph::starter();
        g.save(&dir).unwrap();
        let mut d = DiskState::default();
        d.remember(&g, &dir);
        assert!(d.changes(&g, &dir).is_empty());

        // A shader changes (a different size, so it shows whatever the clock's resolution).
        let first = g.nodes[0].clone();
        std::fs::write(dir.join(&first.shader), format!("{}\n// more", first.source)).unwrap();
        assert_eq!(d.changes(&g, &dir), vec![(dir.join(&first.shader), Change::Node(first.id))]);
        d.mark(&dir.join(&first.shader));
        assert!(d.changes(&g, &dir).is_empty());

        // The project file changes too: it's the only change reported.
        std::fs::write(dir.join(&g.nodes[1].shader), "// other").unwrap();
        let project = dir.join(crate::graph::PROJECT_FILE);
        let json = std::fs::read_to_string(&project).unwrap();
        std::fs::write(&project, format!("{json}\n")).unwrap();
        assert_eq!(d.changes(&g, &dir), vec![(project.clone(), Change::Project)]);

        // Saving remembers what was written.
        g.save(&dir).unwrap();
        d.remember(&g, &dir);
        assert!(d.changes(&g, &dir).is_empty());

        // A file that's gone isn't a change.
        std::fs::remove_file(dir.join(&g.nodes[2].shader)).unwrap();
        assert!(d.changes(&g, &dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
