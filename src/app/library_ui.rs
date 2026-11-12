//! The node library panel on the left of the graph.

use crate::library::Kind;
use crate::modulation::ModKind;

use gpui_kit::component::input::Input;

use super::modulators_ui::chip;
use super::rename_ui::RenameTarget;
use super::*;

const LIBRARY_W: f32 = 230.0;

/// Something the search found, with the full path to it in the panel.
pub(super) struct Hit {
    pub path: Vec<String>,
    pub description: String,
    pub action: HitAction,
    /// Lower sorts first: 0 the name starts with the search, 1 the name has it, 2 elsewhere.
    rank: u8,
}

#[derive(Clone)]
pub(super) enum HitAction {
    Modulator(usize),
    Script(usize),
    Device(usize),
    Audio(crate::engine::NodeKind),
    Plugin(usize),
    Preset(usize),
    World(bool),
}

/// How well an item matches the search `words` (lowercase), or `None`: every word must be in
/// its path or description. 0 the name starts with the first word, 1 the name has one of
/// them, 2 only the rest does.
fn match_rank(path: &[String], description: &str, words: &[&str]) -> Option<u8> {
    let hay = format!("{} {}", path.join(" "), description).to_lowercase();
    if words.is_empty() || !words.iter().all(|w| hay.contains(w)) {
        return None;
    }
    let name = path.last().map(|n| n.to_lowercase()).unwrap_or_default();
    Some(if name.starts_with(words[0]) {
        0
    } else if words.iter().any(|w| name.contains(w)) {
        1
    } else {
        2
    })
}

/// Results shown at most, best first.
const MAX_HITS: usize = 80;

/// One of your scripts or devices in the user library.
#[derive(Clone, PartialEq, Debug)]
pub(super) struct LibraryItem {
    pub kind: Kind,
    pub name: String,
}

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

/// The sections above the shader categories, in panel order.
const FIXED_SECTIONS: [&str; 6] = ["Modulators", "Scripts", "Devices", "Audio Nodes", "VST3 Plugins", "3D"];

/// The 3D section: (name, description, starter stage?).
const WORLDS: [(&str, &str, bool); 2] = [
    ("World: stage", "A 3D world with a stage, an LED wall, lights and two cameras. Edit it in the pane.", true),
    ("World: empty", "A 3D world with just a camera.", false),
];

/// Which library sections are open. Everything starts closed; what you open is remembered per
/// project folder in `%APPDATA%/feedback/library-sections.json`, written straight away (so it
/// doesn't wait for Ctrl+S, mark the project changed, or get undone with the graph).
#[derive(Default)]
pub(super) struct LibrarySections {
    /// Where it's kept, and this project's key in it.
    file: Option<std::path::PathBuf>,
    project: String,
    open: BTreeSet<String>,
}

impl LibrarySections {
    pub fn load(project_dir: &std::path::Path) -> Self {
        Self::load_from(crate::settings::app_file("library-sections.json"), project_dir)
    }

    fn load_from(file: Option<std::path::PathBuf>, project_dir: &std::path::Path) -> Self {
        let project = std::fs::canonicalize(project_dir)
            .unwrap_or_else(|_| project_dir.to_path_buf())
            .to_string_lossy()
            .into_owned();
        let open = file
            .as_ref()
            .and_then(|f| std::fs::read_to_string(f).ok())
            .and_then(|s| serde_json::from_str::<HashMap<String, BTreeSet<String>>>(&s).ok())
            .and_then(|mut all| all.remove(&project))
            .unwrap_or_default();
        LibrarySections { file, project, open }
    }

    pub fn is_open(&self, name: &str) -> bool {
        self.open.contains(name)
    }

    pub fn toggle(&mut self, name: &str) {
        if !self.open.remove(name) {
            self.open.insert(name.to_string());
        }
        self.save();
    }

    pub fn set_all(&mut self, names: &[String], open: bool) {
        if open {
            self.open.extend(names.iter().cloned());
        } else {
            self.open.clear();
        }
        self.save();
    }

    /// Rewrites this project's entry, keeping the others'. Failing to save only loses the
    /// remembered layout, so errors are ignored.
    fn save(&self) {
        let Some(file) = &self.file else { return };
        let mut all: HashMap<String, BTreeSet<String>> =
            std::fs::read_to_string(file).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        if self.open.is_empty() {
            all.remove(&self.project);
        } else {
            all.insert(self.project.clone(), self.open.clone());
        }
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_string_pretty(&all) {
            let _ = std::fs::write(file, json);
        }
    }
}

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
        // A Segment preset gets its own text control for its prompts.
        if let Some(p) = self.graph.add_prompt_control(id, "person").and_then(|p| self.graph.param(p)) {
            self.status = Some(format!("type what to look for into the text control `{}` in the control bar", p.name).into());
        }
        self.selection = BTreeSet::from([id]);
        self.select(Some(id), window, cx);
        self.push_scene();
        cx.notify();
    }

    /// Everything in the panel matching the search box: every word must appear in the item's
    /// path or description. Empty when the box is.
    pub(super) fn library_hits(&self) -> Vec<Hit> {
        let query = self.library_search_text.to_lowercase();
        let words: Vec<&str> = query.split_whitespace().collect();
        if words.is_empty() {
            return Vec::new();
        }
        let mut hits = Vec::new();
        let mut consider = |path: Vec<String>, description: String, action: HitAction| {
            if let Some(rank) = match_rank(&path, &description, &words) {
                hits.push(Hit { path, description, action, rank });
            }
        };
        for (i, d) in MOD_DESCRIPTIONS.iter().enumerate() {
            consider(vec!["Modulators".into(), ModKind::NAMES[i].into()], d.to_string(), HitAction::Modulator(i));
        }
        for (i, s) in self.script_library.iter().enumerate() {
            consider(vec!["Scripts".into(), s.name.clone()], s.description.clone(), HitAction::Script(i));
        }
        for (i, d) in self.device_library.iter().enumerate() {
            consider(vec!["Devices".into(), d.name.clone()], d.controls.join(" · "), HitAction::Device(i));
        }
        for kind in crate::engine::NodeKind::ALL {
            consider(vec!["Audio Nodes".into(), kind.label().into()], kind.description().into(), HitAction::Audio(kind));
        }
        for (i, p) in self.plugin_catalog.iter().enumerate() {
            let what = if p.instrument { "instrument" } else { "effect" };
            consider(vec!["VST3 Plugins".into(), p.name.clone()], format!("{what} {}", p.vendor), HitAction::Plugin(i));
        }
        for (name, description, starter) in WORLDS {
            consider(vec!["3D".into(), name.into()], description.into(), HitAction::World(starter));
        }
        for (i, p) in self.library.iter().enumerate() {
            let mut path = vec![p.category.clone()];
            if !p.subcategory.is_empty() {
                path.push(p.subcategory.clone());
            }
            path.push(p.name.clone());
            consider(path, p.description.clone(), HitAction::Preset(i));
        }
        // Stable: within a rank, panel order.
        hits.sort_by_key(|h| h.rank);
        hits.truncate(MAX_HITS);
        hits
    }

    /// Adds what a search result points at, as clicking it in its section would.
    pub(super) fn activate_hit(&mut self, action: HitAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            HitAction::Modulator(i) => self.add_modulator(i, cx),
            HitAction::Script(i) => self.add_script_preset(i, window, cx),
            HitAction::Device(i) => {
                if let Some(d) = self.device_library.get(i).cloned() {
                    self.load_device(d, cx);
                }
            }
            HitAction::Audio(kind) => self.add_audio_node(kind, cx),
            HitAction::Plugin(i) => {
                if let Some(p) = self.plugin_catalog.get(i).cloned() {
                    self.add_plugin(p, cx);
                }
            }
            HitAction::Preset(i) => self.add_preset(i, window, cx),
            HitAction::World(starter) => self.add_world(starter, window, cx),
        }
    }

    /// The search results in place of the sections: each with its full path, the name last.
    fn render_hits(&self, hits: Vec<Hit>, cx: &mut Context<Self>) -> AnyElement {
        if hits.is_empty() {
            return div().px_3().py_2().text_xs().text_color(rgb(colors::MUTED)).child("Nothing matches.").into_any_element();
        }
        div()
            .children(hits.into_iter().enumerate().map(|(n, hit)| {
                let (name, trail) = hit.path.split_last().map(|(n, t)| (n.clone(), t.to_vec())).unwrap_or_default();
                let action = hit.action.clone();
                div()
                    .id(("hit", n))
                    .mx_1()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors::NODE)))
                    .when(n == 0, |d| d.bg(rgb(colors::NODE)))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(3.))
                            .text_xs()
                            .text_color(rgb(colors::MUTED))
                            .children(trail.into_iter().map(|t| div().child(format!("{} ›", t.to_uppercase()))))
                            .child(div().text_sm().text_color(rgb(colors::TEXT)).child(name)),
                    )
                    .child(div().text_xs().text_color(rgb(colors::MUTED)).child(hit.description))
                    .on_click(cx.listener(move |this, _, window, cx| this.activate_hit(action.clone(), window, cx)))
            }))
            .into_any_element()
    }

    /// Looks for installed plugins again, off the UI thread (at startup and from the VST3
    /// section's "rescan").
    pub(super) fn rescan_plugins(&mut self, cx: &mut Context<Self>) {
        if self.plugins_scanning {
            return;
        }
        self.plugins_scanning = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let list = cx.background_executor().spawn(async { super::audio_nodes_ui::scan_plugins() }).await;
            let _ = this.update(cx, |this, cx| {
                this.plugins_scanning = false;
                this.plugin_catalog = list;
                cx.notify();
            });
        })
        .detach();
    }

    /// Reads the user library again (after saving, renaming or deleting something).
    pub(super) fn reload_user_library(&mut self) {
        self.script_library = library::scripts();
        self.device_library = library::devices();
    }

    /// Deletes a script or device from the user library: the first click asks, the second
    /// moves it to the library's trash folder.
    fn delete_library_item(&mut self, item: LibraryItem, cx: &mut Context<Self>) {
        if self.library_delete.as_ref() != Some(&item) {
            self.status = Some(format!("click × again to delete the {} {}", item.kind.label(), item.name).into());
            self.library_delete = Some(item);
            cx.notify();
            return;
        }
        self.library_delete = None;
        self.status = Some(match library::delete(item.kind, &item.name) {
            Ok(to) => format!("deleted {} (it's in {} if you want it back)", item.name, to.display()).into(),
            Err(e) => format!("couldn't delete {}: {e:#}", item.name).into(),
        });
        self.reload_user_library();
        cx.notify();
    }

    pub(super) fn rename_library_item(&mut self, item: LibraryItem, new: String, cx: &mut Context<Self>) {
        if new.is_empty() || new == item.name {
            cx.notify();
            return;
        }
        self.status = Some(match library::rename(item.kind, &item.name, &new) {
            Ok(name) => format!("renamed {} to {name}", item.name).into(),
            Err(e) => format!("couldn't rename {}: {e:#}", item.name).into(),
        });
        self.reload_user_library();
        cx.notify();
    }

    fn open_library_folder(&mut self, kind: Kind, cx: &mut Context<Self>) {
        self.status = Some(match library::folder(kind).and_then(|dir| library::open_folder(&dir).map(|()| dir)) {
            Ok(dir) => format!("opened {}", dir.display()).into(),
            Err(e) => format!("couldn't open the library folder: {e:#}").into(),
        });
        cx.notify();
    }

    /// A section header in the panel: click it to open or close the section. The user
    /// library's kinds also get "open folder" while open.
    fn library_header(&self, label: &str, color: u32, folder: Option<Kind>, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.library_sections.is_open(label);
        let key = label.to_string();
        div()
            .id(SharedString::from(format!("section-{label}")))
            .mx_1()
            .px_2()
            .pt_2()
            .pb_1()
            .flex()
            .items_center()
            .gap_1()
            .rounded_md()
            .cursor_pointer()
            .hover(|s| s.bg(rgb(colors::NODE)))
            .text_xs()
            .text_color(rgb(color))
            .child(div().w(px(10.)).text_color(rgb(colors::MUTED)).child(if open { "▾" } else { "▸" }))
            .child(div().flex_1().child(label.to_uppercase()))
            .children(folder.filter(|_| open).map(|kind| {
                chip(format!("open-{}", kind.folder()), "open folder".into(), false)
                    .text_color(rgb(colors::MUTED))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_library_folder(kind, cx);
                        }),
                    )
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.library_sections.toggle(&key);
                cx.notify();
            }))
    }

    /// The names of every section in the panel, top to bottom.
    fn library_section_names(&self) -> Vec<String> {
        let mut names: Vec<String> = FIXED_SECTIONS.iter().map(|s| s.to_string()).collect();
        for p in &self.library {
            if !names.contains(&p.category) {
                names.push(p.category.clone());
            }
        }
        names
    }

    /// Rename and delete chips for one of your items.
    fn library_item_actions(&self, item: LibraryItem, cx: &mut Context<Self>) -> impl IntoElement {
        let key = format!("{}-{}", item.kind.folder(), item.name);
        let asking = self.library_delete.as_ref() == Some(&item);
        let rename = item.clone();
        div()
            .flex()
            .gap_1()
            .child(chip(format!("lib-rename-{key}"), "rename".into(), false).text_color(rgb(colors::MUTED)).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.library_delete = None;
                    this.begin_rename_of(RenameTarget::Library(rename.clone()), window, cx);
                }),
            ))
            .child(
                chip(format!("lib-delete-{key}"), if asking { "delete?".into() } else { "×".into() }, false)
                    .text_color(rgb(if asking { colors::ERROR } else { colors::MUTED }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.delete_library_item(item.clone(), cx);
                        }),
                    ),
            )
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

    pub(super) fn render_library(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut categories: Vec<&str> = Vec::new();
        for p in &self.library {
            if !categories.contains(&p.category.as_str()) {
                categories.push(&p.category);
            }
        }
        let open = |name: &str| self.library_sections.is_open(name);
        let hits = self.library_hits();
        let searching = !self.library_search_text.trim().is_empty();
        let names = self.library_section_names();
        let all_open = names.iter().all(|n| open(n));
        let none_open = names.iter().all(|n| !open(n));

        // The top bar stays put while the sections scroll under it.
        let top = div()
            .flex_shrink_0()
            .px_3()
            .pt_2()
            .pb_2()
            .flex()
            .flex_col()
            .gap_1()
            .border_b_1()
            .border_color(rgb(colors::BORDER))
            .child(Input::new(&self.library_search).small().cleanable(true))
            .child(div().text_xs().text_color(rgb(colors::MUTED)).child(if searching {
                "Enter adds the first. The selected node feeds iChannel0."
            } else {
                "Click to add. The selected node feeds iChannel0."
            }))
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(
                        chip("library-expand".into(), "▾ expand all".into(), all_open).on_click(cx.listener(|this, _, _, cx| {
                            let names = this.library_section_names();
                            this.library_sections.set_all(&names, true);
                            cx.notify();
                        })),
                    )
                    .child(
                        chip("library-collapse".into(), "▸ collapse all".into(), none_open).on_click(cx.listener(|this, _, _, cx| {
                            let names = this.library_section_names();
                            this.library_sections.set_all(&names, false);
                            cx.notify();
                        })),
                    ),
            );

        if searching {
            let list = div().id("library").flex_1().min_h_0().overflow_y_scroll().pb_4().pt_1().child(self.render_hits(hits, cx));
            return div()
                .w(px(LIBRARY_W))
                .flex_shrink_0()
                .h_full()
                .flex()
                .flex_col()
                .bg(rgb(colors::PANEL))
                .border_r_1()
                .border_color(rgb(colors::BORDER))
                .child(top)
                .child(list)
                .into_any_element();
        }

        let list = div()
            .id("library")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .pb_4()
            .child(self.library_header("Modulators", MOD_COLOR, None, cx))
            .children(MOD_DESCRIPTIONS.iter().enumerate().filter(|_| open("Modulators")).map(|(i, description)| {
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
            .child(self.library_header("Scripts", MOD_COLOR, Some(Kind::Script), cx))
            .children(self.script_library.iter().enumerate().filter(|_| open("Scripts")).map(|(i, s)| {
                let item = (!s.builtin).then(|| LibraryItem { kind: Kind::Script, name: s.name.clone() });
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
                            .items_center()
                            .gap_1()
                            .text_sm()
                            .text_color(rgb(colors::TEXT))
                            .child(s.name.clone())
                            .when(!s.builtin, |d| d.child(div().text_xs().text_color(rgb(colors::MUTED)).child("yours")))
                            .child(div().flex_1())
                            .children(item.map(|item| self.library_item_actions(item, cx))),
                    )
                    .child(div().text_xs().text_color(rgb(colors::MUTED)).child(s.description.clone()))
                    .on_click(cx.listener(move |this, _, window, cx| this.add_script_preset(i, window, cx)))
            }))
            .child(self.library_header("Devices", colors::PORT_OUT, Some(Kind::Device), cx))
            .when(open("Devices") && self.device_library.is_empty(), |d| {
                d.child(
                    div()
                        .px_3()
                        .text_xs()
                        .text_color(rgb(colors::MUTED))
                        .child("None saved yet: make one in TRACKS, then → library on its track."),
                )
            })
            .children(self.device_library.iter().enumerate().filter(|_| open("Devices")).map(|(i, p)| {
                let preset = p.clone();
                let item = LibraryItem { kind: Kind::Device, name: p.name.clone() };
                let face = if p.controls.is_empty() {
                    "adds it as a new track (no controls)".to_string()
                } else {
                    format!("adds it as a new track · {}", p.controls.join(" · "))
                };
                div()
                    .id(("device-preset", i))
                    .mx_1()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|st| st.bg(rgb(colors::NODE)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_sm()
                            .text_color(rgb(colors::TEXT))
                            .child(p.name.clone())
                            .child(div().flex_1())
                            .child(self.library_item_actions(item, cx)),
                    )
                    .child(div().text_xs().text_color(rgb(colors::MUTED)).child(face))
                    .on_click(cx.listener(move |this, _, _, cx| this.load_device(preset.clone(), cx)))
            }))
            .child(self.library_header("Audio Nodes", audio_nodes_ui::AUDIO_COLOR, None, cx))
            .children(crate::engine::NodeKind::ALL.iter().enumerate().filter(|_| open("Audio Nodes")).map(|(i, kind)| {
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
            .child(self.library_header("3D", colors::ACCENT, None, cx))
            .children(WORLDS.iter().enumerate().filter(|_| open("3D")).map(|(i, (name, description, starter))| {
                let starter = *starter;
                div()
                    .id(("world-preset", i))
                    .mx_1()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors::NODE)))
                    .child(div().text_sm().text_color(rgb(colors::TEXT)).child(*name))
                    .child(div().text_xs().text_color(rgb(colors::MUTED)).child(*description))
                    .on_click(cx.listener(move |this, _, window, cx| this.add_world(starter, window, cx)))
            }))
            .child(self.library_header("VST3 Plugins", audio_nodes_ui::AUDIO_COLOR, None, cx))
            .when(open("VST3 Plugins"), |d| {
                let folders = audio_nodes_ui::vst3_roots().iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ");
                d.child(
                    div()
                        .px_3()
                        .pb_1()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_xs()
                        .text_color(rgb(colors::MUTED))
                        .child(div().flex_1().child(if self.plugins_scanning {
                            "scanning…".to_string()
                        } else {
                            format!("{} found", self.plugin_catalog.len())
                        }))
                        .child(
                            chip("plugins-rescan".into(), "rescan".into(), false)
                                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(format!("Looks in {folders} and the CLAP folders")).build(window, cx))
                                .on_click(cx.listener(|this, _, _, cx| this.rescan_plugins(cx))),
                        ),
                )
            })
            .when(open("VST3 Plugins"), |d| {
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
                let mut members: Vec<(usize, &library::Preset)> =
                    self.library.iter().enumerate().filter(|(_, p)| p.category == category && open(category)).collect();
                members.sort_by_key(|(i, p)| (library::subcategory_rank(category, &p.subcategory), *i));
                div()
                    .child(self.library_header(category, colors::ACCENT, None, cx))
                    .children(
                        members
                            .iter()
                            .enumerate()
                            .map(|(n, (i, p))| {
                                let i = *i;
                                let feedback = p.self_input().is_some();
                                let first_of_group = !p.subcategory.is_empty()
                                    && (n == 0 || members[n - 1].1.subcategory != p.subcategory);
                                div()
                                    .children(first_of_group.then(|| {
                                        div()
                                            .ml_4()
                                            .mt_1()
                                            .px_2()
                                            .text_xs()
                                            .text_color(rgb(colors::MUTED))
                                            .child(p.subcategory.to_uppercase())
                                    }))
                                    .child(div()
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
                                    })))
                            }),
                    )
            }));

        div()
            .w(px(LIBRARY_W))
            .flex_shrink_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(colors::PANEL))
            .border_r_1()
            .border_color(rgb(colors::BORDER))
            .child(top)
            .child(list)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::LibrarySections;

    #[test]
    fn search_matches_every_word_anywhere_in_the_path_and_ranks_names_first() {
        let path = |p: &[&str]| p.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let blur = path(&["Filter", "Blur & Sharpen", "Blur"]);
        let glow = path(&["Filter", "Blur & Sharpen", "Glow"]);
        let rank = |p: &Vec<String>, d: &str, q: &str| {
            let q = q.to_lowercase();
            super::match_rank(p, d, &q.split_whitespace().collect::<Vec<_>>())
        };
        assert_eq!(rank(&blur, "Gaussian-ish blur", "blur"), Some(0));
        assert_eq!(rank(&glow, "soft bloom", "blur"), Some(2), "found through its group");
        assert_eq!(rank(&glow, "soft bloom", "filter bloom"), Some(2));
        assert_eq!(rank(&glow, "soft bloom", "Filter Glow"), Some(1));
        assert_eq!(rank(&glow, "soft bloom", "glow edges"), None, "every word must match");
        assert_eq!(rank(&glow, "soft bloom", "  "), None);
    }

    #[test]
    fn sections_start_closed_and_are_remembered_per_project() {
        let tmp = std::env::temp_dir().join(format!("feedback-sections-{}", std::process::id()));
        let (a, b) = (tmp.join("a"), tmp.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let file = Some(tmp.join("library-sections.json"));

        let mut sa = LibrarySections::load_from(file.clone(), &a);
        assert!(!sa.is_open("Modulators"));
        sa.toggle("Video");
        let mut sb = LibrarySections::load_from(file.clone(), &b);
        sb.set_all(&["Audio".into(), "Color".into()], true);

        let sa = LibrarySections::load_from(file.clone(), &a);
        assert!(sa.is_open("Video") && !sa.is_open("Audio"));
        let mut sb = LibrarySections::load_from(file.clone(), &b);
        assert!(sb.is_open("Audio") && sb.is_open("Color") && !sb.is_open("Video"));
        sb.set_all(&[], false);
        assert!(!LibrarySections::load_from(file.clone(), &b).is_open("Audio"));
        assert!(LibrarySections::load_from(file, &a).is_open("Video"));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
