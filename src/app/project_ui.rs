//! Projects: the File menu (New, Open, Save, Save As, Exit) in a bar above the toolbar, and
//! switching projects in place. A project is a folder (`project.json`, `shaders/`, `scripts/`,
//! `plugins/`, `media/`...). Switching keeps the app's connections (audio device, MIDI ports,
//! Push 2, the Live bridge) and starts everything that belongs to a project afresh: the
//! graph, its renderer, audio nodes and plugins, undo, selection and views.

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::menu::DropdownMenu;

use super::*;

use std::path::Path;
use std::time::Duration;

/// Where a pending switch goes once unsaved changes are dealt with.
#[derive(Clone)]
pub(super) enum Then {
    New,
    Open,
    Exit,
}

impl FeedbackApp {
    /// The graph as saved (or loaded), to tell whether there are unsaved changes.
    pub(super) fn mark_saved(&mut self) {
        self.saved_graph = serde_json::to_string(&self.graph).unwrap_or_default();
        self.unsaved_seen = (Instant::now(), false);
        self.disk.remember(&self.graph, &self.project_dir);
    }

    /// Unsaved changes: the graph differs from what was saved, or a shader or script has
    /// edits not yet written.
    pub(super) fn unsaved(&self) -> bool {
        let edited = self.graph.nodes.iter().any(|n| n.dirty)
            || self.graph.modulators.iter().any(|m| matches!(&m.kind, crate::modulation::ModKind::Script(s) if s.dirty));
        edited || serde_json::to_string(&self.graph).unwrap_or_default() != self.saved_graph
    }

    /// Starts a renderer for the current graph and takes in its frames. A previous one stops:
    /// its frame task is dropped, so nothing reads its frames and its thread ends.
    pub(super) fn start_renderer(&mut self, cx: &mut Context<Self>) {
        self.renderer = renderer::spawn(Scene {
            nodes: Vec::new(),
            order: Vec::new(),
            resolution: self.graph.resolution,
            preview_width: NODE_W as u32,
            ..Default::default()
        });
        let frames = self.renderer.frames.clone();
        self.frames_task = Some(cx.spawn(async move |this, cx| {
            while let Ok(frame) = frames.recv_async().await {
                if this.update(cx, |this, cx| this.apply_frame(frame, cx)).is_err() {
                    break;
                }
            }
        }));
    }

    /// The project's name: its folder's.
    pub(super) fn project_name(&self) -> String {
        self.project_dir.file_name().map_or_else(|| self.project_dir.display().to_string(), |n| n.to_string_lossy().into_owned())
    }

    /// The window title: the project, marked while it has unsaved changes.
    /// Checks at most twice a second (it serialises the graph).
    pub(super) fn sync_title(&mut self, window: &mut Window) {
        if self.unsaved_seen.0.elapsed() > Duration::from_millis(500) {
            self.unsaved_seen = (Instant::now(), self.unsaved());
        }
        let title = format!("{}{} — feedback", self.project_name(), if self.unsaved_seen.1 { " •" } else { "" });
        if title != self.window_title {
            window.set_window_title(&title);
            self.window_title = title;
        }
    }

    /// Writes the project where it is. Returns whether it worked.
    pub(super) fn save_project(&mut self, cx: &mut Context<Self>) -> bool {
        let plugins = self.save_plugin_states();
        let result = plugins.and_then(|()| self.graph.save(&self.project_dir));
        let ok = result.is_ok();
        self.status = Some(match result {
            Ok(()) => format!("saved {}", self.project_dir.display()).into(),
            Err(e) => format!("save failed: {e:#}").into(),
        });
        if ok {
            self.mark_saved();
        }
        cx.notify();
        ok
    }

    /// New, Open and Exit first ask about unsaved changes: Save (then go on), Don't Save (go
    /// on) or Cancel.
    pub(super) fn after_unsaved(&mut self, then: Then, window: &mut Window, cx: &mut Context<Self>) {
        if !self.unsaved() {
            self.proceed(then, window, cx);
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Save changes to {}?", self.project_name()),
            Some("Your changes will be lost if you don't save them."),
            &["Save", "Don't Save", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let Ok(choice) = answer.await else { return };
            let _ = this.update_in(cx, |this, window, cx| match choice {
                0 => {
                    if this.save_project(cx) {
                        this.proceed(then, window, cx);
                    }
                }
                1 => this.proceed(then, window, cx),
                _ => {}
            });
        })
        .detach();
    }

    fn proceed(&mut self, then: Then, window: &mut Window, cx: &mut Context<Self>) {
        match then {
            Then::New => self.prompt_new(window, cx),
            Then::Open => self.prompt_open(window, cx),
            Then::Exit => {
                self.exiting = true;
                window.remove_window();
                cx.quit();
            }
        }
    }

    /// The folder new projects and dialogs start in: next to the current project.
    fn projects_home(&self) -> PathBuf {
        self.project_dir.parent().map(Path::to_path_buf).unwrap_or_else(|| self.project_dir.clone())
    }

    /// New: asks where the new project's folder goes, writes the starter project there and
    /// opens it.
    fn prompt_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pick = cx.prompt_for_new_path(&self.projects_home(), Some("untitled"));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(dir))) = pick.await else { return };
            let _ = this.update_in(cx, |this, window, cx| {
                let made = new_project_folder(&dir).and_then(|()| {
                    let mut g = Graph::starter();
                    g.save(&dir)?;
                    Ok(g)
                });
                match made {
                    Ok(g) => this.open_project(dir, g, window, cx),
                    Err(e) => this.status = Some(format!("couldn't make the project: {e:#}").into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Open: asks for a project folder and opens it.
    fn prompt_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pick = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open project".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = pick.await else { return };
            let Some(dir) = paths.into_iter().next() else { return };
            let _ = this.update_in(cx, |this, window, cx| {
                match Graph::load(&dir) {
                    Ok(g) => this.open_project(dir, g, window, cx),
                    Err(e) if !dir.join(crate::graph::PROJECT_FILE).exists() => {
                        this.status = Some(format!("{} has no project.json: pick a project folder (File → New makes one)", dir.display()).into());
                        let _ = e;
                    }
                    Err(e) => this.status = Some(format!("couldn't open {}: {e:#}", dir.display()).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Save As: asks for a new folder, copies the project's folder there (media, plugin
    /// states, library...), saves into it and carries on there.
    pub(super) fn prompt_save_as(&mut self, cx: &mut Context<Self>) {
        let suggested = format!("{} copy", self.project_name());
        let pick = cx.prompt_for_new_path(&self.projects_home(), Some(&suggested));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(dir))) = pick.await else { return };
            let _ = this.update(cx, |this, cx| this.save_as(dir, cx));
        })
        .detach();
    }

    pub(super) fn save_as(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        if dir == self.project_dir {
            self.save_project(cx);
            return;
        }
        if dir.starts_with(&self.project_dir) {
            self.status = Some("pick a folder outside the project itself".into());
            cx.notify();
            return;
        }
        let copied = new_project_folder(&dir).and_then(|()| copy_dir(&self.project_dir, &dir));
        if let Err(e) = copied {
            self.status = Some(format!("save as failed: {e:#}").into());
            cx.notify();
            return;
        }
        let old = std::mem::replace(&mut self.project_dir, dir);
        // Everything gets written into the new folder, whatever was or wasn't dirty.
        for n in &mut self.graph.nodes {
            n.dirty = true;
        }
        if self.save_project(cx) {
            self.library = library::load(&self.project_dir);
            self.library_sections = library_ui::LibrarySections::load(&self.project_dir);
            self.status = Some(format!("saved as {} (copied from {})", self.project_dir.display(), old.display()).into());
            self.push_scene();
        } else {
            self.project_dir = old;
        }
        cx.notify();
    }

    /// Opens a project in place of the current one (call with unsaved changes dealt with).
    pub(super) fn open_project(&mut self, dir: PathBuf, graph: Graph, window: &mut Window, cx: &mut Context<Self>) {
        // Project-bound windows and senders go.
        let nodes: Vec<NodeId> = self.outputs.iter().map(|o| o.node).collect();
        for n in nodes {
            self.close_outputs(n, cx);
        }
        self.ndi.clear();
        self.claude = None;
        self.export_dialog = None;
        self.export_progress = None;
        // Every audio node and plugin comes out of the engine (editors closed, CLAP instances
        // shut down) before the new graph's go in: ids repeat between projects.
        self.graph = Graph::default();
        self.sync_audio();
        self.audio_sync = Default::default();

        self.graph = graph;
        self.project_dir = dir;
        self.history = Default::default();
        self.library = library::load(&self.project_dir);
        self.library_sections = library_ui::LibrarySections::load(&self.project_dir);

        // A fresh renderer: compiled pipelines, feedback textures, video and segmentation all
        // belong to the old project. The old render thread ends when its frames go unread.
        self.start_renderer(cx);
        self.listen_for_export_events(cx);
        for (_, image) in self.previews.drain() {
            cx.drop_image(image, None);
        }
        for (_, image) in self.views.drain() {
            cx.drop_image(image, None);
        }
        self.errors.clear();
        self.video = Default::default();

        // Per-project state in the app.
        self.modulated.clear();
        self.mod_outputs.clear();
        self.mod_band_levels.clear();
        self.script_snaps.clear();
        self.scripts_run_at = None;
        self.cc_sent.clear();
        self.tweak = None;
        self.tweak_hover = None;
        (self.hover_mod, self.hover_group, self.hover_panel, self.hover_param) = (None, None, None, None);
        self.hover_bar = false;
        self.group_rename = None;
        self.live_rename = None;
        self.rename = None;
        self.param_edit = None;
        self.text_inputs.clear();
        self.bar_selection.clear();
        self.drag = None;
        self.selection.clear();
        self.selected = None;
        self.pane = None;
        self.focus_track = None;
        self.track_mod_picker = None;
        self.timeline = None;
        self.push_focus = None;
        self.push_page = 0;
        self.perform = Default::default();
        self.midi.learn = None;
        self.midi.engine = Default::default();
        self.pan = point(px(0.), px(0.));
        self.zoom = 1.0;
        self.graph_view = GraphView::All;
        self.tracks_view = false;
        self.world_ui = Default::default();

        // The new project's transport (tempo, meter, Link) from bar 1.
        self.playing = true;
        self.restart_transport(cx);
        self.sync_engine_transport();
        self.midi.hub.resend_all();

        self.background = self.graph.render_order().last().copied();
        if let Some(id) = self.graph.nodes.first().map(|n| n.id) {
            self.selection.insert(id);
            self.select(Some(id), window, cx);
        } else {
            self.select(None, window, cx);
        }
        self.mark_saved();
        self.status = Some(format!("opened {}", self.project_dir.display()).into());
        self.push_scene();
        self.sync_title(window);
        cx.notify();
    }

    /// The bar above the toolbar: the File menu and the project's path.
    pub(super) fn render_menu_bar(&self, _cx: &mut Context<Self>) -> impl IntoElement {
        let focus = self.focus.clone();
        div()
            .flex_shrink_0()
            .h(px(26.))
            .px_1()
            .flex()
            .items_center()
            .gap_2()
            .bg(rgb(colors::PANEL))
            .border_b_1()
            .border_color(rgb(colors::BORDER))
            .child(
                Button::new("menu-file").ghost().xsmall().label("File").dropdown_menu(move |menu, _, _| {
                    menu.action_context(focus.clone())
                        .menu("New Project…", Box::new(NewProject))
                        .menu("Open Project…", Box::new(OpenProject))
                        .separator()
                        .menu("Save", Box::new(Save))
                        .menu("Save As…", Box::new(SaveProjectAs))
                        .separator()
                        .menu("Exit", Box::new(Exit))
                }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(rgb(colors::MUTED))
                    .child(format!("{}{}", self.project_dir.display(), if self.unsaved_seen.1 { "  •  unsaved changes" } else { "" })),
            )
    }

    pub(super) fn new_project(&mut self, _: &NewProject, window: &mut Window, cx: &mut Context<Self>) {
        self.after_unsaved(Then::New, window, cx);
    }

    pub(super) fn open_project_action(&mut self, _: &OpenProject, window: &mut Window, cx: &mut Context<Self>) {
        self.after_unsaved(Then::Open, window, cx);
    }

    pub(super) fn save_project_as(&mut self, _: &SaveProjectAs, _: &mut Window, cx: &mut Context<Self>) {
        self.prompt_save_as(cx);
    }

    pub(super) fn exit(&mut self, _: &Exit, window: &mut Window, cx: &mut Context<Self>) {
        self.after_unsaved(Then::Exit, window, cx);
    }

    /// Asked when the window's close button is pressed: closes straight away when there's
    /// nothing unsaved (or the menu's Exit already asked), else asks first.
    pub(super) fn should_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.exiting || !self.unsaved() {
            return true;
        }
        self.after_unsaved(Then::Exit, window, cx);
        false
    }
}

/// Makes the folder for a new project; one that already holds a project is refused.
fn new_project_folder(dir: &Path) -> anyhow::Result<()> {
    if dir.join(crate::graph::PROJECT_FILE).exists() {
        anyhow::bail!("{} already holds a project; open it instead", dir.display());
    }
    std::fs::create_dir_all(dir)?;
    Ok(())
}

/// Copies a project folder's contents into `to` (which exists), recursively.
fn copy_dir(from: &Path, to: &Path) -> anyhow::Result<()> {
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            std::fs::create_dir_all(&target)?;
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn save_as_copies_the_folder_and_new_refuses_an_existing_project() {
        let root = std::env::temp_dir().join(format!("feedback-saveas-{}", std::process::id()));
        let (a, b) = (root.join("a"), root.join("b"));
        std::fs::create_dir_all(a.join("media")).unwrap();
        std::fs::write(a.join("media").join("pic.jpg"), b"jpeg").unwrap();
        let mut g = crate::graph::Graph::starter();
        g.save(&a).unwrap();
        assert!(super::new_project_folder(&a).is_err(), "a has a project already");
        super::new_project_folder(&b).unwrap();
        super::copy_dir(&a, &b).unwrap();
        assert_eq!(std::fs::read(b.join("media").join("pic.jpg")).unwrap(), b"jpeg");
        let loaded = crate::graph::Graph::load(&b).unwrap();
        assert_eq!(loaded.nodes.len(), g.nodes.len());
        let _ = std::fs::remove_dir_all(&root);
    }
}
