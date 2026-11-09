//! The editor's video row for nodes with a `// @video` line: what the source is showing,
//! a menu of the cameras, NDI sources and Spout senders found, and a file chooser.

use super::*;
use crate::video::{self, Spec};

/// Video state on the app.
#[derive(Default)]
pub(super) struct VideoUi {
    /// The last status per node, from the renderer.
    pub status: HashMap<NodeId, Result<String, String>>,
    /// The same for nodes with a `// @segment` line: what the pipeline finds.
    pub segment_status: HashMap<NodeId, Result<String, String>>,
    /// Sources found by the last scan; `None` until scanned.
    pub sources: Option<Vec<(String, Spec)>>,
    pub scanning: bool,
    pub menu_open: bool,
}

impl FeedbackApp {
    /// Looks for cameras, NDI sources and Spout senders in the background.
    pub(super) fn scan_video_sources(&mut self, cx: &mut Context<Self>) {
        if self.video.scanning {
            return;
        }
        self.video.scanning = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let found = cx.background_executor().spawn(async { video::available() }).await;
            let _ = this.update(cx, |this, cx| {
                this.video.scanning = false;
                this.video.sources = Some(found);
                cx.notify();
            });
        })
        .detach();
    }

    /// Rewrites the node's `// @video` line.
    pub(super) fn set_video_source(&mut self, id: NodeId, spec: Spec, window: &mut Window, cx: &mut Context<Self>) {
        let Some(node) = self.graph.node(id) else { return };
        let rewritten = video::set_spec(&node.source, &spec);
        if *rewritten == *node.source {
            return;
        }
        self.checkpoint();
        self.graph.node_mut(id).unwrap().set_source(rewritten);
        self.video.status.remove(&id);
        if self.selected == Some(id) {
            let source = self.graph.node(id).unwrap().source.to_string();
            self.editor.update(cx, |e, cx| e.set_value(source, window, cx));
        }
        self.video.menu_open = false;
        self.status = Some(format!("video source: {} (Ctrl+S saves the shader)", spec.text()).into());
        self.push_scene();
        cx.notify();
    }

    fn choose_video_file(&mut self, id: NodeId, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open video or picture".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let _ = this.update_in(cx, |this, window, cx| match video::spec_for_file(&path, &this.project_dir) {
                Some(spec) => this.set_video_source(id, spec, window, cx),
                None => {
                    this.status = Some(not_media(&path).into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Files dropped on the graph: an Image node per picture and a Video File node per video,
    /// placed at the pointer (stepping aside so several don't stack).
    pub(super) fn drop_files(&mut self, paths: &[std::path::PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        let b = self.graph_bounds.get();
        let at = self.unscreen(window.mouse_position() - b.origin);
        let mut added = Vec::new();
        let mut skipped = Vec::new();
        for path in paths {
            let Some(spec) = video::spec_for_file(path, &self.project_dir) else {
                skipped.push(path);
                continue;
            };
            let preset = if matches!(spec, Spec::Image(_)) { "Image" } else { "Video File" };
            let Some(p) = self.library.iter().find(|p| p.category == "Video" && p.name == preset).cloned() else { continue };
            if added.is_empty() {
                self.checkpoint();
            }
            let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| p.node_name());
            let want = [at[0] - NODE_W / 2.0 + added.len() as f32 * 24.0, at[1] - HEADER_H / 2.0 + added.len() as f32 * 24.0];
            let id = self.graph.add_node(&name, self.free_spot(want), &video::set_spec(&p.source, &spec));
            added.push(id);
        }
        if let Some(&last) = added.last() {
            self.selection = added.iter().copied().collect();
            self.select(Some(last), window, cx);
            self.push_scene();
        }
        self.status = match (added.len(), skipped.first()) {
            (_, Some(path)) => Some(not_media(path).into()),
            (0, None) => None,
            (1, None) => Some("added the dropped file as a node".into()),
            (n, None) => Some(format!("added {n} dropped files as nodes").into()),
        };
        cx.notify();
    }

    /// For nodes that also segment: the prompts and what the pipeline is finding.
    fn render_segment_line(&self, id: NodeId, source: &str) -> Option<AnyElement> {
        let spec = crate::segment::Spec::parse(source)?;
        let (text, failed) = match self.video.segment_status.get(&id) {
            Some(Ok(s)) => (s.clone(), false),
            Some(Err(e)) => (e.clone(), true),
            None => ("starting…".to_string(), false),
        };
        Some(
            div()
                .w_full()
                .flex()
                .gap_1()
                .text_xs()
                .child(div().text_color(rgb(colors::MUTED)).child("segment:"))
                .child(div().font_family("Consolas").child(self.segment_prompts_label(&spec)))
                .child(div().text_color(rgb(colors::MUTED)).child(format!("({})", crate::segment::Kind::current().name())))
                .child(div().flex_1().min_w_0().truncate().text_color(rgb(if failed { colors::ERROR } else { colors::MUTED })).child(text))
                .into_any_element(),
        )
    }

    /// The prompts as written, with what each `{name}` stands for: `{who} = person; cup`.
    fn segment_prompts_label(&self, spec: &crate::segment::Spec) -> String {
        spec.prompts
            .iter()
            .map(|p| {
                let name = p.trim_start_matches('{').trim_end_matches('}').trim();
                match self.graph.text_param(name).filter(|_| p.starts_with('{')) {
                    Some(t) if t.text.trim().is_empty() => format!("{p} (empty)"),
                    Some(t) => format!("{p} = {}", t.text.trim()),
                    None if p.starts_with('{') => format!("{p} (no text control called {name})"),
                    None => p.clone(),
                }
            })
            .collect::<Vec<_>>()
            .join("; ")
    }

    pub(super) fn render_video_row(&self, id: NodeId, cx: &mut Context<Self>) -> Option<AnyElement> {
        let node = self.graph.node(id)?;
        let Some(spec) = Spec::parse(&node.source) else {
            // Segmenting whatever is wired into iChannel0.
            let line = self.render_segment_line(id, &node.source)?;
            return Some(
                div()
                    .flex()
                    .flex_wrap()
                    .px_2()
                    .py_1()
                    .border_b_1()
                    .border_color(rgb(colors::BORDER))
                    .child(line)
                    .child(div().w_full().text_xs().text_color(rgb(colors::MUTED)).child(if node.inputs[0].is_some() {
                        "picture: what's wired into iChannel0"
                    } else {
                        "picture: wire one into iChannel0"
                    }))
                    .into_any_element(),
            );
        };
        let (text, failed) = match self.video.status.get(&id) {
            Some(Ok(s)) => (s.clone(), false),
            Some(Err(e)) => (e.clone(), true),
            None => ("starting…".to_string(), false),
        };
        let chip = |label: String, key: String, on: bool| {
            div()
                .id(SharedString::from(key))
                .px_1()
                .rounded_sm()
                .cursor_pointer()
                .text_xs()
                .text_color(rgb(if on { colors::TEXT } else { colors::MUTED }))
                .bg(rgb(if on { 0x22344d } else { colors::NODE }))
                .border_1()
                .border_color(rgb(if on { colors::ACCENT } else { colors::BORDER }))
                .hover(|s| s.text_color(rgb(colors::TEXT)))
                .child(label)
        };
        let menu = self.video.menu_open.then(|| {
            let mut items: Vec<AnyElement> = Vec::new();
            match &self.video.sources {
                _ if self.video.scanning => items.push(div().text_xs().text_color(rgb(colors::MUTED)).child("looking…").into_any_element()),
                Some(list) if list.is_empty() => items.push(
                    div().text_xs().text_color(rgb(colors::MUTED)).child("no cameras, NDI sources or Spout senders found").into_any_element(),
                ),
                Some(list) => {
                    for (i, (label, s)) in list.iter().enumerate() {
                        let pick = s.clone();
                        items.push(
                            chip(label.clone(), format!("video-src-{i}"), *s == spec)
                                .on_click(cx.listener(move |this, _, window, cx| this.set_video_source(id, pick.clone(), window, cx)))
                                .into_any_element(),
                        );
                    }
                }
                None => {}
            }
            // Generic picks that follow whatever is there.
            for (i, (label, s)) in [
                ("first NDI source", Spec::Ndi(String::new())),
                ("active Spout sender", Spec::Spout(String::new())),
            ]
            .into_iter()
            .enumerate()
            {
                items.push(
                    chip(label.to_string(), format!("video-any-{i}"), s == spec)
                        .on_click(cx.listener(move |this, _, window, cx| this.set_video_source(id, s.clone(), window, cx)))
                        .into_any_element(),
                );
            }
            items.push(
                chip("rescan".to_string(), "video-rescan".to_string(), false)
                    .on_click(cx.listener(|this, _, _, cx| this.scan_video_sources(cx)))
                    .into_any_element(),
            );
            div().flex().flex_wrap().gap_1().w_full().pt_1().children(items)
        });
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1()
                .px_2()
                .py_1()
                .border_b_1()
                .border_color(rgb(colors::BORDER))
                .child(div().text_xs().text_color(rgb(colors::MUTED)).mr_1().child("video:"))
                .child(div().flex_1().min_w_0().truncate().font_family("Consolas").text_xs().child(spec.text()))
                .child(
                    chip("source ▾".to_string(), "video-menu".to_string(), self.video.menu_open).on_click(cx.listener(|this, _, _, cx| {
                        this.video.menu_open = !this.video.menu_open;
                        if this.video.menu_open && this.video.sources.is_none() {
                            this.scan_video_sources(cx);
                        }
                        cx.notify();
                    })),
                )
                .child(chip("file…".to_string(), "video-file".to_string(), false).on_click(cx.listener(move |this, _, window, cx| this.choose_video_file(id, window, cx))))
                // What it's showing (or why not), on its own line.
                .child(
                    div()
                        .w_full()
                        .truncate()
                        .text_xs()
                        .text_color(rgb(if failed { colors::ERROR } else { colors::MUTED }))
                        .child(text),
                )
                .children(self.render_segment_line(id, &node.source))
                .children(menu)
                .into_any_element(),
        )
    }
}

fn not_media(path: &std::path::Path) -> String {
    format!(
        "{} isn't a video ({}) or a picture ({})",
        path.display(),
        video::FILE_EXTENSIONS.join(", "),
        video::IMAGE_EXTENSIONS.join(", ")
    )
}
