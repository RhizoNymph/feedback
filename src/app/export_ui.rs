//! The export dialog: offline video / PNG-sequence render of one node, and live stills.

use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::component::input::{Input, InputState};

use crate::audio::Source;
use crate::renderer::{Command, ExportEvent, ExportJob, ExportOutput, ImageFormat, VideoCodec, find_ffmpeg};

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
    Video(VideoCodec),
    Images(ImageFormat),
}

/// What an export replays.
#[derive(Clone, Copy, PartialEq)]
enum Replay {
    /// Controls held at their current values.
    Live,
    Take(usize),
    /// The arrangement's scenes, launched on their bars.
    Song,
}

pub(super) struct ExportDialog {
    replay: Replay,
    /// Render the audio graph offline as the soundtrack.
    mix: bool,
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
        let replay = match self.graph.perform.takes.len() {
            0 => Replay::Live,
            n => Replay::Take(n - 1),
        };
        let mix = !self.graph.audio_nodes.is_empty();
        self.export_dialog = Some(ExportDialog {
            replay,
            mix,
            node,
            resolution: 0,
            fps: 1,
            format: if ffmpeg.is_some() { Format::Video(VideoCodec::H264) } else { Format::Images(ImageFormat::Png8) },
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
            // 4:2:0 / 4:2:2 video needs even dimensions (HAP wants multiples of 4).
            Format::Video(VideoCodec::Hap | VideoCodec::HapAlpha) => [w & !3, h & !3],
            Format::Video(_) => [w & !1, h & !1],
            Format::Images(_) => [w, h],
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
            (Format::Video(codec), Some(ffmpeg)) => ExportOutput::Video {
                path: dir.join(format!("{stem}.{}", codec.extension())),
                ffmpeg: ffmpeg.clone(),
                mux_audio: dialog.mux_audio,
                codec,
            },
            (Format::Images(format), _) => ExportOutput::PngSequence { dir: dir.join(stem), format },
            (Format::Video(_), None) => ExportOutput::PngSequence { dir: dir.join(stem), format: ImageFormat::Png8 },
        };

        self.push_scene();
        let scene = self.renderer.scene.lock().unwrap().clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let (performance, take) = self.export_performance(dialog.replay);
        let offline_audio = dialog.mix.then(|| self.offline_spec(take.as_ref()));
        let job = ExportJob {
            performance,
            offline_audio,
            scripts: crate::engine::modprog::ModProgram::compile(&self.graph, &HashMap::new(), &self.mod_band_levels)
                .filter(|p| !p.scripts.is_empty()),
            start_seconds: 0.0,
            write_from: 0,
            scene,
            node: dialog.node,
            resolution: self.export_resolution(dialog.resolution, dialog.format),
            fps,
            frames,
            audio: self.audio.file(),
            output,
            cancel: cancel.clone(),
        };
        if self.renderer.commands.send(Command::Export(job)).is_ok() {
            self.export_progress = Some(ExportProgress { frame: 0, total: frames, cancel });
            self.status = Some("exporting…".into());
        }
        cx.notify();
    }

    /// The take or song an export replays, and the take itself (for its MIDI and mic audio).
    fn export_performance(
        &self,
        replay: Replay,
    ) -> (Option<crate::renderer::ExportPerformance>, Option<crate::perform::Take>) {
        let p = &self.graph.perform;
        match replay {
            Replay::Live => (None, None),
            Replay::Take(i) => {
                let take = p.takes.get(i).cloned();
                (Some(crate::renderer::ExportPerformance { take: take.clone(), song: None }), take)
            }
            Replay::Song => (
                Some(crate::renderer::ExportPerformance {
                    take: None,
                    song: Some((p.scenes.clone(), p.arrangement.clone())),
                }),
                None,
            ),
        }
    }

    /// The audio graph as an offline render: native nodes, the file (or the take's recorded
    /// mic when there's no file), the take's notes, and bound-parameter modulation. Plugin
    /// nodes aren't rendered offline yet (FU-13).
    fn offline_spec(&self, take: Option<&crate::perform::Take>) -> crate::engine::OfflineSpec {
        use crate::graph::{AudioKind, MidiIn};
        // Native nodes in processing order, so inputs come first.
        let sorted: Vec<&crate::graph::AudioNode> = self
            .graph
            .audio_order()
            .iter()
            .filter_map(|id| self.graph.audio_node(*id))
            .filter(|n| matches!(n.kind, AudioKind::Native(_)))
            .collect();
        let index: HashMap<NodeId, usize> = sorted.iter().enumerate().map(|(i, n)| (n.id, i)).collect();
        let nodes = sorted
            .iter()
            .filter_map(|n| {
                let AudioKind::Native(kind) = n.kind.clone() else { return None };
                let inputs = n.inputs.iter().filter_map(|i| index.get(i).copied()).collect();
                let midi = if !kind.instrument() {
                    None
                } else {
                    match &n.midi {
                        MidiIn::None => None,
                        MidiIn::All => Some(None),
                        MidiIn::Port(p) => Some(Some(p.clone())),
                    }
                };
                Some((kind, n.params.clone(), inputs, n.output, midi))
            })
            .collect();
        let file = self.audio.file().or_else(|| {
            let wav = take?.audio.as_ref()?;
            AudioEngine::decode(&self.project_dir.join(wav)).ok()
        });
        crate::engine::OfflineSpec {
            sample_rate: 48_000,
            bpm: self.graph.tempo.bpm,
            beats_per_bar: self.graph.tempo.beats_per_bar,
            nodes,
            file,
            midi: take.map(|t| t.midi()).unwrap_or_default(),
            program: crate::engine::modprog::ModProgram::compile(&self.graph, &index, &self.mod_band_levels),
            master_gain: sorted.iter().map(|n| self.graph.output_gain(n.id)).collect(),
        }
    }

    /// Writes a node's shader as a Shadertoy or ISF file into exports/.
    pub(super) fn export_shader(&mut self, id: NodeId, isf: bool, cx: &mut Context<Self>) {
        let Some(node) = self.graph.node(id) else { return };
        let params: Vec<&crate::graph::Param> = self.graph.params_for(id).collect();
        let tempo = self.graph.tempo;
        let description = node.source.lines().next().unwrap_or("").trim_start_matches("//").trim().to_string();
        let (text, ext) = if isf {
            (crate::shader_export::isf(&node.name, &description, &node.source, &params, tempo.bpm, tempo.beats_per_bar), "fs")
        } else {
            (crate::shader_export::shadertoy(&node.name, &node.source, &params, tempo.bpm, tempo.beats_per_bar), "shadertoy.glsl")
        };
        let path = self.project_dir.join(EXPORTS_DIR).join(format!("{}.{ext}", node.name));
        let result = std::fs::create_dir_all(path.parent().unwrap()).and_then(|()| std::fs::write(&path, text));
        self.status = Some(match result {
            Ok(()) => format!("wrote {}", path.display()).into(),
            Err(e) => format!("couldn't write {}: {e}", path.display()).into(),
        });
        cx.notify();
    }

    /// Saves, then zips the project folder (shaders, library, takes, plugin states, audio
    /// folder) into exports/. Exports themselves are left out.
    fn zip_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save(&Save, window, cx);
        let dir = self.project_dir.clone();
        let name = dir.file_name().map_or("project".to_string(), |n| n.to_string_lossy().into_owned());
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let out = dir.join(EXPORTS_DIR).join(format!("{name}_{stamp}.zip"));
        self.status = Some(match zip_dir(&dir, &out) {
            Ok(n) => format!("zipped {n} files to {}", out.display()).into(),
            Err(e) => format!("zip failed: {e:#}").into(),
        });
        self.export_dialog = None;
        cx.notify();
    }

    /// A still at the dialog's resolution and image format: re-rendered offline, with two
    /// seconds of warm-up so feedback nodes have history, ending at the live transport time.
    fn render_still(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.export_dialog.take() else { return };
        let format = match dialog.format {
            Format::Images(f) => f,
            Format::Video(_) => ImageFormat::Png8,
        };
        let fps = 60u32;
        let now = self.clock.seconds.max(0.0);
        let warm = ((now * fps as f64) as u32).min(2 * fps);
        self.push_scene();
        let scene = self.renderer.scene.lock().unwrap().clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let stem = format!("{}_still", self.output_stem(dialog.node));
        let job = ExportJob {
            scene,
            node: dialog.node,
            resolution: self.export_resolution(dialog.resolution, Format::Images(format)),
            fps,
            frames: warm + 1,
            audio: self.audio.file(),
            output: ExportOutput::PngSequence { dir: self.project_dir.join(EXPORTS_DIR).join(stem), format },
            cancel: cancel.clone(),
            performance: None,
            offline_audio: None,
            scripts: None,
            start_seconds: now - warm as f64 / fps as f64,
            write_from: warm,
        };
        if self.renderer.commands.send(Command::Export(job)).is_ok() {
            self.export_progress = Some(ExportProgress { frame: 0, total: warm + 1, cancel });
            self.status = Some("rendering still…".into());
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
            Format::Video(c) => format!("{EXPORTS_DIR}/{}.{}", self.output_stem(d.node), c.extension()),
            Format::Images(ImageFormat::Exr) => format!("{EXPORTS_DIR}/{}/frame_00000.exr …", self.output_stem(d.node)),
            Format::Images(_) => format!("{EXPORTS_DIR}/{}/frame_00000.png …", self.output_stem(d.node)),
        };
        let audio_note: SharedString = match (&self.audio.source, &file) {
            (Source::File(name), Some(_)) => format!(
                "Audio bands (controls and modulators) and iAudio are re-analysed from {name} for every frame."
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
                    )
                    .child(
                        choice_chip("export-snap", "snap to bars".into(), false).on_click(cx.listener(|this, _, window, cx| {
                            // Whole bars, so a beat-synced piece loops seamlessly.
                            let bar = 60.0 / this.graph.tempo.bpm * this.graph.tempo.beats_per_bar as f64;
                            let Some(d) = &mut this.export_dialog else { return };
                            let s: f64 = d.duration.read(cx).value().trim().parse().unwrap_or(DEFAULT_SECONDS as f64);
                            let snapped = (s / bar).round().max(1.0) * bar;
                            d.duration.update(cx, |i, cx| i.set_value(format!("{snapped:.3}"), window, cx));
                            cx.notify();
                        })),
                    ),
            ))
            .child(row(
                "Replay",
                cycle_chip(
                    "export-replay",
                    match d.replay {
                        Replay::Live => "controls as they are now".to_string(),
                        Replay::Take(i) => self.graph.perform.takes.get(i).map_or("take".into(), |t| t.name.clone()),
                        Replay::Song => "song (arrangement)".into(),
                    },
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    let takes = this.graph.perform.takes.len();
                    let song = !this.graph.perform.arrangement.slots.is_empty();
                    let bpm = this.graph.tempo.bpm;
                    let bpb = this.graph.tempo.beats_per_bar as f64;
                    let Some(d) = &mut this.export_dialog else { return };
                    // Live, each take, then the song (if the arrangement has scenes).
                    let mut options = vec![Replay::Live];
                    options.extend((0..takes).map(Replay::Take));
                    if song {
                        options.push(Replay::Song);
                    }
                    let i = options.iter().position(|o| *o == d.replay).unwrap_or(0);
                    d.replay = options[(i + 1) % options.len()];
                    // Default the duration to what's being replayed.
                    let beats = match d.replay {
                        Replay::Take(i) => this.graph.perform.takes.get(i).map(|t| t.length),
                        Replay::Song => this.graph.perform.arrangement.slots.last().map(|(bar, _)| (*bar as f64 + 1.0) * bpb),
                        Replay::Live => None,
                    };
                    if let Some(beats) = beats {
                        let seconds = format!("{:.2}", beats * 60.0 / bpm);
                        d.duration.update(cx, |s, cx| s.set_value(seconds, window, cx));
                    }
                    cx.notify();
                })),
            ))
            .child(row(
                "Soundtrack",
                choice_chip(
                    "export-mix",
                    if d.mix { "render the audio graph" } else { "audio file only" }.into(),
                    d.mix,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(d) = &mut this.export_dialog {
                        d.mix = !d.mix;
                    }
                    cx.notify();
                })),
            ))
            .when(d.mix && self.graph.audio_nodes.iter().any(|n| !matches!(n.kind, crate::graph::AudioKind::Native(_))), |p| {
                p.child(note("Plugin nodes aren't rendered offline yet; the soundtrack has the built-in instruments, effects and the file."))
            })
            .child(row(
                "Format",
                div()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .children(VideoCodec::ALL.iter().enumerate().map(|(i, codec)| {
                        let f = Format::Video(*codec);
                        choice_chip(("export-video", i), codec.label().into(), d.format == f)
                            .when(d.ffmpeg.is_some(), |c| {
                                c.on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(d) = &mut this.export_dialog {
                                        d.format = f;
                                    }
                                    cx.notify();
                                }))
                            })
                            .when(d.ffmpeg.is_none(), |c| c.opacity(0.4).cursor_default())
                    }))
                    .children(ImageFormat::ALL.iter().enumerate().map(|(i, format)| {
                        let f = Format::Images(*format);
                        choice_chip(("export-images", i), format!("{} sequence", format.label()), d.format == f).on_click(cx.listener(
                            move |this, _, _, cx| {
                                if let Some(d) = &mut this.export_dialog {
                                    d.format = f;
                                }
                                cx.notify();
                            },
                        ))
                    })),
            ))
            .when(d.ffmpeg.is_none(), |p| {
                p.child(note(
                    "MP4 needs ffmpeg. Install it with `winget install Gyan.FFmpeg` (or set FFMPEG to ffmpeg.exe), then reopen this dialog.",
                ))
            })
            .when(matches!(d.format, Format::Video(_)) && file.is_some(), |p| {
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
                "Renders offline from a clean start (iTime, iFrame and the transport at 0, empty feedback; modulators follow the tempo exactly; hand-fired envelopes aren't recorded yet) → {out}"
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
                    .child(
                        Button::new("still-res")
                            .small()
                            .ghost()
                            .label("Still at export size")
                            .on_click(cx.listener(|this, _, _, cx| this.render_still(cx))),
                    )
                    .child(
                        Button::new("zip")
                            .small()
                            .ghost()
                            .label("Zip project")
                            .on_click(cx.listener(|this, _, window, cx| this.zip_project(window, cx))),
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

/// Zips `dir` (minus its exports folder) into `out`. Returns how many files went in.
fn zip_dir(dir: &std::path::Path, out: &std::path::Path) -> anyhow::Result<usize> {
    use std::io::Write as _;
    std::fs::create_dir_all(out.parent().unwrap())?;
    let file = std::fs::File::create(out)?;
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let mut count = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d)?.flatten() {
            let path = e.path();
            let rel = path.strip_prefix(dir)?;
            if rel.starts_with(EXPORTS_DIR) {
                continue;
            }
            if path.is_dir() {
                stack.push(path);
            } else {
                zip.start_file(rel.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/"), options)?;
                zip.write_all(&std::fs::read(&path)?)?;
                count += 1;
            }
        }
    }
    zip.finish()?;
    Ok(count)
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

#[cfg(test)]
mod tests {
    #[test]
    fn zip_skips_exports() {
        let dir = std::env::temp_dir().join(format!("feedback-zip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("shaders")).unwrap();
        std::fs::create_dir_all(dir.join(super::EXPORTS_DIR)).unwrap();
        std::fs::write(dir.join("project.json"), "{}").unwrap();
        std::fs::write(dir.join("shaders").join("a.glsl"), "x").unwrap();
        std::fs::write(dir.join(super::EXPORTS_DIR).join("big.mp4"), "x").unwrap();
        let out = dir.join(super::EXPORTS_DIR).join("p.zip");
        assert_eq!(super::zip_dir(&dir, &out).unwrap(), 2);
        let mut z = zip::ZipArchive::new(std::fs::File::open(&out).unwrap()).unwrap();
        assert!(z.by_name("shaders/a.glsl").is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
