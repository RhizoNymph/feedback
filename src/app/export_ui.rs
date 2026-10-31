//! The export dialog: offline video / PNG-sequence render of one node, and live stills.

use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::component::input::{Input, InputState};

use crate::audio::Source;
use crate::renderer::{Command, ExportEvent, ExportJob, ExportOutput, find_ffmpeg};

use super::*;

const EXPORTS_DIR: &str = "exports";
/// `None` = the project resolution.
const RESOLUTIONS: [Option<[u32; 2]>; 7] = [
    None,
    Some([1280, 720]),
    Some([1920, 1080]),
    Some([2560, 1440]),
    Some([3840, 2160]),
    Some([1080, 1080]),
    Some([1080, 1920]),
];
const FRAME_RATES: [u32; 3] = [24, 30, 60];
const DEFAULT_SECONDS: f32 = 10.0;

#[derive(Clone, Copy, PartialEq)]
enum Format {
    Mp4,
    Png,
}

pub(super) struct ExportDialog {
    node: NodeId,
    resolution: usize,
    fps: usize,
    format: Format,
    mux_audio: bool,
    duration: Entity<InputState>,
    ffmpeg: Option<PathBuf>,
}

pub(super) struct ExportProgress {
    frame: u32,
    total: u32,
    cancel: Arc<AtomicBool>,
}

impl FeedbackApp {
    pub(super) fn listen_for_export_events(&self, cx: &mut Context<Self>) {
        let events = self.renderer.events.clone();
        cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv_async().await {
                if this.update(cx, |this, cx| this.on_export_event(event, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn on_export_event(&mut self, event: ExportEvent, cx: &mut Context<Self>) {
        match event {
            ExportEvent::Progress { frame, total } => {
                if let Some(p) = &mut self.export_progress {
                    p.frame = frame;
                    p.total = total;
                }
            }
            ExportEvent::Done(result) => {
                self.export_progress = None;
                self.status = Some(match result {
                    Ok(msg) => msg.into(),
                    Err(e) => format!("export: {e}").into(),
                });
            }
        }
        cx.notify();
    }

    pub(super) fn open_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(node) = self
            .background
            .or(self.selected)
            .or_else(|| self.graph.nodes.first().map(|n| n.id))
        else {
            self.status = Some("nothing to export yet".into());
            cx.notify();
            return;
        };
        let seconds = self.audio.file().map_or(DEFAULT_SECONDS, |f| f.duration());
        let duration = cx.new(|cx| InputState::new(window, cx).default_value(format!("{seconds:.2}")));
        let ffmpeg = find_ffmpeg();
        self.export_dialog = Some(ExportDialog {
            node,
            resolution: 0,
            fps: 1,
            format: if ffmpeg.is_some() { Format::Mp4 } else { Format::Png },
            mux_audio: true,
            duration,
            ffmpeg,
        });
        cx.notify();
    }

    fn export_resolution(&self, index: usize, format: Format) -> [u32; 2] {
        let [w, h] = RESOLUTIONS[index].unwrap_or(self.graph.resolution);
        // yuv420p needs even dimensions.
        match format {
            Format::Mp4 => [w & !1, h & !1],
            Format::Png => [w, h],
        }
    }

    fn output_stem(&self, node: NodeId) -> String {
        let name = self.graph.node(node).map_or("export".into(), |n| n.name.clone());
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        format!("{name}_{stamp}")
    }

    fn start_export(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.export_dialog.take() else { return };
        let seconds: f32 = dialog.duration.read(cx).value().trim().parse().unwrap_or(DEFAULT_SECONDS);
        let fps = FRAME_RATES[dialog.fps];
        let frames = ((seconds.max(0.0) * fps as f32).round() as u32).max(1);
        let stem = self.output_stem(dialog.node);
        let dir = self.project_dir.join(EXPORTS_DIR);
        let output = match (dialog.format, &dialog.ffmpeg) {
            (Format::Mp4, Some(ffmpeg)) => ExportOutput::Video {
                path: dir.join(format!("{stem}.mp4")),
                ffmpeg: ffmpeg.clone(),
                mux_audio: dialog.mux_audio,
            },
            _ => ExportOutput::PngSequence { dir: dir.join(stem) },
        };

        self.push_scene();
        let scene = self.renderer.scene.lock().unwrap().clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let job = ExportJob {
            scene,
            node: dialog.node,
            resolution: self.export_resolution(dialog.resolution, dialog.format),
            fps,
            frames,
            audio: self.audio.file(),
            bands: self
                .graph
                .params
                .iter()
                .filter_map(|p| Some((p.name.clone(), p.band?, p.min, p.max)))
                .collect(),
            output,
            cancel: cancel.clone(),
        };
        if self.renderer.commands.send(Command::Export(job)).is_ok() {
            self.export_progress = Some(ExportProgress { frame: 0, total: frames, cancel });
            self.status = Some("exporting…".into());
        }
        cx.notify();
    }

    fn save_still(&mut self, node: NodeId, cx: &mut Context<Self>) {
        let path = self
            .project_dir
            .join(EXPORTS_DIR)
            .join(format!("{}.png", self.output_stem(node)));
        if self.renderer.commands.send(Command::Still { node, path }).is_ok() {
            self.export_dialog = None;
            self.status = Some("saving still…".into());
        }
        cx.notify();
    }

    pub(super) fn render_export_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let panel = if let Some(progress) = &self.export_progress {
            self.render_progress(progress, cx).into_any_element()
        } else {
            self.render_export_dialog(self.export_dialog.as_ref()?, cx).into_any_element()
        };
        Some(
            div()
                .id("export-overlay")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(0x0b0c0fcc))
                // Swallow clicks so the graph underneath doesn't react.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(panel)
                .into_any_element(),
        )
    }

    fn render_progress(&self, p: &ExportProgress, cx: &mut Context<Self>) -> impl IntoElement {
        let t = if p.total == 0 { 0.0 } else { p.frame as f32 / p.total as f32 };
        let cancel = p.cancel.clone();
        panel()
            .child(div().text_sm().child("Exporting…"))
            .child(
                div()
                    .w_full()
                    .h(px(8.))
                    .rounded_full()
                    .bg(rgb(colors::BG))
                    .child(div().h_full().rounded_full().bg(rgb(colors::ACCENT)).w(relative(t))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(rgb(colors::MUTED))
                            .child(format!("frame {} of {} · live preview paused", p.frame, p.total)),
                    )
                    .child(Button::new("cancel-export").small().label("Cancel").on_click(cx.listener(
                        move |_, _, _, cx| {
                            cancel.store(true, Ordering::Relaxed);
                            cx.notify();
                        },
                    ))),
            )
    }

    fn render_export_dialog(&self, d: &ExportDialog, cx: &mut Context<Self>) -> impl IntoElement {
        let node_name = self.graph.node(d.node).map_or("?".into(), |n| n.name.clone());
        let [w, h] = self.export_resolution(d.resolution, d.format);
        let fps = FRAME_RATES[d.fps];
        let seconds: f32 = d.duration.read(cx).value().trim().parse().unwrap_or(0.0);
        let file = self.audio.file();
        let out = match d.format {
            Format::Mp4 => format!("{EXPORTS_DIR}/{}.mp4", self.output_stem(d.node)),
            Format::Png => format!("{EXPORTS_DIR}/{}/frame_00000.png …", self.output_stem(d.node)),
        };
        let audio_note: SharedString = match (&self.audio.source, &file) {
            (Source::File(name), Some(_)) => format!(
                "Audio bands and iAudio are re-analysed from {name} for every frame."
            )
            .into(),
            (Source::Mic(_), _) => {
                "The microphone can't be rendered offline: audio bands stay at their current values."
                    .into()
            }
            _ => "No audio loaded: controls stay at their current values.".into(),
        };
        let node = d.node;

        panel()
            .child(div().text_sm().child("Export"))
            .child(row(
                "Node",
                cycle_chip("export-node", node_name).on_click(cx.listener(|this, _, _, cx| {
                    let ids: Vec<NodeId> = this.graph.nodes.iter().map(|n| n.id).collect();
                    if let Some(d) = &mut this.export_dialog {
                        let i = ids.iter().position(|id| *id == d.node).map_or(0, |i| (i + 1) % ids.len());
                        d.node = ids[i];
                    }
                    cx.notify();
                })),
            ))
            .child(row(
                "Resolution",
                cycle_chip(
                    "export-res",
                    match RESOLUTIONS[d.resolution] {
                        None => format!("project · {w}×{h}"),
                        Some(_) => format!("{w}×{h}"),
                    },
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(d) = &mut this.export_dialog {
                        d.resolution = (d.resolution + 1) % RESOLUTIONS.len();
                    }
                    cx.notify();
                })),
            ))
            .child(row(
                "Frame rate",
                div().flex().gap_1().children(FRAME_RATES.iter().enumerate().map(|(i, r)| {
                    choice_chip(("export-fps", i), format!("{r}"), d.fps == i).on_click(cx.listener(
                        move |this, _, _, cx| {
                            if let Some(d) = &mut this.export_dialog {
                                d.fps = i;
                            }
                            cx.notify();
                        },
                    ))
                })),
            ))
            .child(row(
                "Duration",
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(90.)).child(Input::new(&d.duration).small()))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(colors::MUTED))
                            .child(format!("seconds · {} frames", (seconds.max(0.0) * fps as f32).round() as u32)),
                    ),
            ))
            .child(row(
                "Format",
                div()
                    .flex()
                    .gap_1()
                    .child(
                        choice_chip("export-mp4", "MP4".into(), d.format == Format::Mp4)
                            .when(d.ffmpeg.is_some(), |c| {
                                c.on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(d) = &mut this.export_dialog {
                                        d.format = Format::Mp4;
                                    }
                                    cx.notify();
                                }))
                            })
                            .when(d.ffmpeg.is_none(), |c| c.opacity(0.4).cursor_default()),
                    )
                    .child(choice_chip("export-png", "PNG sequence".into(), d.format == Format::Png).on_click(
                        cx.listener(|this, _, _, cx| {
                            if let Some(d) = &mut this.export_dialog {
                                d.format = Format::Png;
                            }
                            cx.notify();
                        }),
                    )),
            ))
            .when(d.ffmpeg.is_none(), |p| {
                p.child(note(
                    "MP4 needs ffmpeg. Install it with `winget install Gyan.FFmpeg` (or set FFMPEG to ffmpeg.exe), then reopen this dialog.",
                ))
            })
            .when(d.format == Format::Mp4 && file.is_some(), |p| {
                p.child(row(
                    "Audio track",
                    choice_chip("export-mux", if d.mux_audio { "include" } else { "leave out" }.into(), d.mux_audio)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(d) = &mut this.export_dialog {
                                d.mux_audio = !d.mux_audio;
                            }
                            cx.notify();
                        })),
                ))
            })
            .child(note(audio_note))
            .child(note(format!(
                "Renders offline from a clean start (iTime and iFrame at 0, empty feedback) → {out}"
            )))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .pt_1()
                    .child(
                        Button::new("still")
                            .small()
                            .ghost()
                            .label("Save still (live frame)")
                            .on_click(cx.listener(move |this, _, _, cx| this.save_still(node, cx))),
                    )
                    .child(div().flex_1())
                    .child(Button::new("cancel").small().ghost().label("Cancel").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.export_dialog = None;
                            cx.notify();
                        },
                    )))
                    .child(
                        Button::new("export")
                            .small()
                            .primary()
                            .label("Export")
                            .on_click(cx.listener(|this, _, _, cx| this.start_export(cx))),
                    ),
            )
    }
}

fn panel() -> Div {
    div()
        .w(px(480.))
        .flex()
        .flex_col()
        .gap_2()
        .p_4()
        .rounded_lg()
        .border_1()
        .border_color(rgb(colors::BORDER))
        .bg(rgb(colors::PANEL))
        .shadow_lg()
        .text_color(rgb(colors::TEXT))
}

fn row(label: &'static str, control: impl IntoElement) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(div().w(px(90.)).text_xs().text_color(rgb(colors::MUTED)).child(label))
        .child(control)
}

fn note(text: impl Into<SharedString>) -> Div {
    div().text_xs().text_color(rgb(colors::MUTED)).child(text.into())
}

fn cycle_chip(id: &'static str, label: String) -> Stateful<Div> {
    choice_chip(id, format!("{label}  ⟳"), false)
}

fn choice_chip(id: impl Into<ElementId>, label: String, on: bool) -> Stateful<Div> {
    div()
        .id(id.into())
        .px_2()
        .py(px(2.))
        .rounded_md()
        .text_sm()
        .cursor_pointer()
        .border_1()
        .border_color(rgb(if on { colors::ACCENT } else { colors::BORDER }))
        .text_color(rgb(if on { colors::ACCENT } else { colors::TEXT }))
        .bg(rgb(if on { 0x22344d } else { colors::BG }))
        .hover(|s| s.border_color(rgb(colors::ACCENT)))
        .child(label)
}
