//! Offline, deterministic export. Runs on the render thread with its own set of node textures,
//! so the live graph is untouched. Time advances exactly `1/fps` per frame from zero, feedback
//! history starts empty, the transport starts at beat 0, modulators are evaluated at each
//! frame's exact time, and audio bands are re-analysed from the file at each frame's
//! timestamp, so the same project always exports the same frames.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context as _, Result, anyhow, bail};

use super::*;
use crate::audio::{self, Analyzer, FileAudio};
use crate::modulation::ModKind;

pub enum Command {
    Export(ExportJob),
    /// Write the live frame of a node at full project resolution as PNG.
    Still { node: NodeId, path: PathBuf },
}

pub struct ExportJob {
    /// The graph and control values to render (controls are held at these values).
    pub scene: Scene,
    pub node: NodeId,
    pub resolution: [u32; 2],
    pub fps: u32,
    pub frames: u32,
    /// Drives `iAudio`, audio band controls and audio-band modulators, analysed per frame.
    pub audio: Option<FileAudio>,
    pub output: ExportOutput,
    pub cancel: Arc<AtomicBool>,
    /// A recorded take and/or song-mode scenes to replay (frame-exactly).
    pub performance: Option<ExportPerformance>,
    /// Render the audio graph offline and use that as the soundtrack (and analysis source).
    pub offline_audio: Option<crate::engine::OfflineSpec>,
}

/// What a performance export replays on top of the scene's control values.
pub struct ExportPerformance {
    pub take: Option<crate::perform::Take>,
    /// Song mode: scenes and the arrangement that launches them.
    pub song: Option<(Vec<crate::perform::Scene>, crate::perform::Arrangement)>,
}

pub enum ExportOutput {
    Video { path: PathBuf, ffmpeg: PathBuf, mux_audio: bool },
    PngSequence { dir: PathBuf },
}

pub enum ExportEvent {
    Progress { frame: u32, total: u32 },
    /// Finished (Ok: what was written) or failed/cancelled.
    Done(Result<String, String>),
}

impl Renderer {
    pub(super) fn handle(&mut self, command: Command, events: &flume::Sender<ExportEvent>) {
        let result = match command {
            Command::Export(job) => self.export(job, events),
            Command::Still { node, path } => self.still(node, &path),
        };
        let _ = events.send(ExportEvent::Done(result.map_err(|e| format!("{e:#}"))));
    }

    fn still(&mut self, id: NodeId, path: &Path) -> Result<String> {
        let node = self.nodes.get(&id).ok_or_else(|| anyhow!("node has not rendered yet"))?;
        let size = node.size;
        let mut target = None;
        let target = ensure_target(&self.device, entry(&mut target), size);
        let mut encoder = self.device.create_command_encoder(&Default::default());
        blit(&self.device, &mut encoder, &self.blit_pipeline, &self.blit_layout, &self.sampler, &node.textures[node.current], target);
        let bgra = self.finish_readback(encoder, target);
        write_png(path, size, bgra)?;
        Ok(format!("saved {}", path.display()))
    }

    fn export(&mut self, job: ExportJob, events: &flume::Sender<ExportEvent>) -> Result<String> {
        let res = job.resolution;
        let fps = job.fps as f32;
        let mut scene = job.scene;
        scene.resolution = res;
        scene.transport.playing = true;
        let tempo = scene.transport.tempo;
        // Hand-fired envelopes were performance events; they aren't recorded yet, so an
        // export starts with none.
        let modulators: Vec<_> = scene
            .modulators
            .iter()
            .cloned()
            .map(|mut m| {
                m.fired_at = None;
                m
            })
            .collect();
        let params = scene.params.clone();
        // (modulator id, band, smoothed level) for every audio-band modulator.
        let mut bands: Vec<(NodeId, audio::Band, f32)> = modulators
            .iter()
            .filter_map(|m| match m.kind {
                ModKind::AudioBand(b) => Some((m.id, b, 0.0)),
                _ => None,
            })
            .collect();

        // Only the exported node and what feeds it: at export resolution every node costs two
        // large float textures, and the rest of the graph doesn't affect the result.
        let cook = upstream(&scene, &[job.node]);
        scene.nodes.retain(|n| cook.contains(&n.id));
        scene.order.retain(|id| cook.contains(id));

        // A private node set: fresh textures (zeroed, so feedback starts empty), fresh compile.
        let mut nodes = HashMap::new();
        for (id, _, result) in self.sync_nodes_in(&mut nodes, &scene) {
            if id == job.node {
                result.map_err(|e| anyhow!("the exported node doesn't compile:\n{e}"))?;
            }
        }

        // The soundtrack: the engine rendered offline (synths, file, recorded notes), which is
        // then also what the audio-reactive parts analyse.
        let mut audio = job.audio.clone();
        if let Some(spec) = job.offline_audio {
            let rate = spec.sample_rate;
            let seconds = job.frames as f64 / job.fps as f64 + 0.5;
            let mix = crate::engine::render_offline(spec, seconds);
            if let ExportOutput::Video { path, .. } = &job.output {
                let wav = path.with_extension("wav");
                write_stereo_wav(&wav, &mix, rate)?;
                audio = Some(FileAudio { path: wav, name: "mix".into(), samples: mix.into(), channels: 2, rate });
            } else {
                audio = Some(FileAudio { path: PathBuf::new(), name: "mix".into(), samples: mix.into(), channels: 2, rate });
            }
        }
        let job_audio = audio;
        let mut sink = Sink::open(&job.output, res, job.fps, job_audio.as_ref(), job.frames)?;
        let mut target = None;
        let target = ensure_target(&self.device, entry(&mut target), res);
        let mut analyzer = Analyzer::new();
        if job_audio.is_none() {
            // Without a file, audio-band modulators keep their current levels;
            // `iAudio` stays as it was live (a mic snapshot) or silent.
            self.write_audio(scene.audio.as_deref().unwrap_or(&audio::silent_texture(AUDIO_TEXTURE_WIDTH as usize)));
        }

        for frame in 0..job.frames {
            if job.cancel.load(Ordering::Relaxed) {
                sink.abort();
                bail!("export cancelled");
            }
            let time = frame as f32 / fps;
            if let Some(file) = &job_audio {
                analyzer.analyze(&file.window_at(time), file.rate as f32, fps);
                for (id, band, level) in &mut bands {
                    let target = (analyzer.band_level(band) * band.gain).clamp(0.0, 1.0);
                    audio::follow(level, target, band, fps);
                    scene.band_levels.insert(*id, *level);
                }
                self.write_audio(&analyzer.texture_bytes(AUDIO_TEXTURE_WIDTH as usize));
            }

            let seconds = frame as f64 / job.fps as f64;
            let clock = Clock { beat: seconds * tempo.bpm / 60.0, seconds };
            // Replay the performance as of this frame's beat.
            let (mut frame_params, mut frame_mods) = (params.to_vec(), modulators.clone());
            if let Some(perf) = &job.performance {
                if let Some((scenes, arrangement)) = &perf.song {
                    if let Some(s) = arrangement.scene_at(clock.beat, tempo.beats_per_bar).and_then(|i| scenes.get(i)) {
                        for p in &mut frame_params {
                            if let Some(v) = s.params.get(&p.id) {
                                p.value = *v;
                            }
                        }
                    }
                }
                if let Some(take) = &perf.take {
                    let state = take.state_at(clock.beat);
                    for p in &mut frame_params {
                        if let Some(v) = state.params.get(&p.id) {
                            p.value = *v;
                        }
                    }
                    for m in &mut frame_mods {
                        m.fired_at = state.fired.get(&m.id).copied();
                    }
                }
            }
            scene.param_values =
                modulation::evaluate(&frame_params, &frame_mods, clock, &scene.band_levels).0;
            let frame_time = FrameTime { dt: 1.0 / fps, fps, clock, tempo };
            let mut encoder = self.device.create_command_encoder(&Default::default());
            self.encode_nodes(&mut nodes, &scene, &frame_time, &cook, &mut encoder);
            let node = nodes.get(&job.node).ok_or_else(|| anyhow!("exported node is gone"))?;
            blit(&self.device, &mut encoder, &self.blit_pipeline, &self.blit_layout, &self.sampler, &node.textures[node.current], target);
            let bgra = self.finish_readback(encoder, target);
            if let Err(e) = sink.write(frame, bgra) {
                sink.abort();
                return Err(e);
            }
            let _ = events.send(ExportEvent::Progress { frame: frame + 1, total: job.frames });
        }
        sink.finish()
    }

    /// Submits `encoder`, waits for `target`'s readback and returns its BGRA bytes.
    fn finish_readback(&self, encoder: wgpu::CommandEncoder, target: &Target) -> Vec<u8> {
        self.queue.submit([encoder.finish()]);
        target.buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        read_bytes(target)
    }
}

/// An `Entry` into a one-slot map, so `ensure_target` can be reused for one-off targets.
fn entry(slot: &mut Option<HashMap<(), Target>>) -> std::collections::hash_map::Entry<'_, (), Target> {
    slot.get_or_insert_with(HashMap::new).entry(())
}

/// Interleaved stereo float samples as a 16-bit WAV (the offline mix, for ffmpeg).
fn write_stereo_wav(path: &Path, samples: &[f32], rate: u32) -> Result<()> {
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 4).to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32_767.0) as i16).to_le_bytes());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, out).with_context(|| format!("writing {}", path.display()))
}

fn write_png(path: &Path, [w, h]: [u32; 2], mut bgra: Vec<u8>) -> Result<()> {
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    image::save_buffer(path, &bgra, w, h, image::ExtendedColorType::Rgba8)
        .with_context(|| format!("writing {}", path.display()))
}

enum Sink {
    Png { dir: PathBuf, size: [u32; 2], frames: u32 },
    Ffmpeg { child: Child, stdin: Option<ChildStdin>, path: PathBuf, encoder: &'static str },
}

impl Sink {
    fn open(
        output: &ExportOutput,
        size: [u32; 2],
        fps: u32,
        audio: Option<&FileAudio>,
        frames: u32,
    ) -> Result<Self> {
        match output {
            ExportOutput::PngSequence { dir } => {
                std::fs::create_dir_all(dir)?;
                Ok(Sink::Png { dir: dir.clone(), size, frames: 0 })
            }
            ExportOutput::Video { path, ffmpeg, mux_audio } => {
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                let encoder = video_encoder(ffmpeg);
                let mut cmd = std::process::Command::new(ffmpeg);
                cmd.args(["-y", "-hide_banner", "-loglevel", "error"])
                    .args(["-f", "rawvideo", "-pix_fmt", "bgra"])
                    .args(["-s", &format!("{}x{}", size[0], size[1])])
                    .args(["-framerate", &fps.to_string(), "-i", "-"]);
                let audio = audio.filter(|_| *mux_audio);
                if let Some(file) = audio {
                    // Trim the audio to the video's length rather than padding the video.
                    let seconds = frames as f32 / fps as f32;
                    cmd.args(["-t", &format!("{seconds:.3}"), "-i"]).arg(&file.path);
                    cmd.args(["-map", "0:v:0", "-map", "1:a:0", "-c:a", "aac", "-b:a", "192k"]);
                }
                cmd.args(["-c:v", encoder]);
                match encoder {
                    "h264_nvenc" => cmd.args(["-preset", "p5", "-rc", "vbr", "-cq", "19", "-b:v", "0"]),
                    _ => cmd.args(["-preset", "medium", "-crf", "18"]),
                };
                cmd.args(["-pix_fmt", "yuv420p", "-movflags", "+faststart"]).arg(path);
                cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
                }
                let mut child = cmd.spawn().context("starting ffmpeg")?;
                let stdin = child.stdin.take();
                Ok(Sink::Ffmpeg { child, stdin, path: path.clone(), encoder })
            }
        }
    }

    fn write(&mut self, frame: u32, bgra: Vec<u8>) -> Result<()> {
        match self {
            Sink::Png { dir, size, frames } => {
                *frames += 1;
                write_png(&dir.join(format!("frame_{frame:05}.png")), *size, bgra)
            }
            Sink::Ffmpeg { stdin, .. } => {
                let stdin = stdin.as_mut().ok_or_else(|| anyhow!("ffmpeg input closed"))?;
                if stdin.write_all(&bgra).is_err() {
                    // ffmpeg died; its stderr says why.
                    let err = self.finish().err().map(|e| format!("{e:#}")).unwrap_or_default();
                    bail!("ffmpeg stopped accepting frames. {err}");
                }
                Ok(())
            }
        }
    }

    fn finish(&mut self) -> Result<String> {
        match self {
            Sink::Png { dir, frames, .. } => Ok(format!("wrote {frames} frames to {}", dir.display())),
            Sink::Ffmpeg { child, stdin, path, encoder } => {
                drop(stdin.take());
                let mut log = String::new();
                if let Some(mut err) = child.stderr.take() {
                    let _ = err.read_to_string(&mut log);
                }
                let status = child.wait()?;
                if !status.success() {
                    bail!("ffmpeg failed ({status}): {}", log.trim());
                }
                Ok(format!("saved {} ({encoder})", path.display()))
            }
        }
    }

    fn abort(&mut self) {
        if let Sink::Ffmpeg { child, stdin, path, .. } = self {
            drop(stdin.take());
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(path);
        }
    }
}

/// NVENC when this machine can actually use it (the RTX 3050 Ti can), libx264 otherwise.
fn video_encoder(ffmpeg: &Path) -> &'static str {
    let mut cmd = std::process::Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=black:s=256x256"])
        .args(["-frames:v", "1", "-c:v", "h264_nvenc", "-f", "null", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    match cmd.status() {
        Ok(s) if s.success() => "h264_nvenc",
        _ => "libx264",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::Graph;

    fn starter_scene(graph: &Graph) -> Scene {
        Scene {
            nodes: graph
                .nodes
                .iter()
                .map(|n| NodeDesc {
                    id: n.id,
                    source: n.source.clone(),
                    rev: 1,
                    inputs: n.inputs,
                    params: graph
                        .params_for(n.id)
                        .map(|p| ParamDecl { name: p.name.clone(), ty: p.kind.glsl_type() })
                        .collect::<Vec<_>>()
                        .into(),
                })
                .collect(),
            order: graph.render_order(),
            resolution: graph.resolution,
            preview_width: 64,
            transport: TransportState { tempo: graph.tempo, playing: true, ..Default::default() },
            params: graph.params.clone().into(),
            modulators: graph.modulators.clone().into(),
            ..Default::default()
        }
    }

    fn tone() -> FileAudio {
        let rate = 48_000;
        let samples: Vec<f32> = (0..rate)
            .map(|i| {
                let t = i as f32 / rate as f32;
                // A 60 Hz tone pulsing twice a second.
                (std::f32::consts::TAU * 60.0 * t).sin() * (0.5 + 0.5 * (std::f32::consts::TAU * 2.0 * t).sin())
            })
            .collect();
        FileAudio { path: "tone.wav".into(), name: "tone".into(), samples: samples.into(), channels: 1, rate }
    }

    fn export(handle: &RendererHandle, scene: Scene, node: NodeId, dir: &Path) -> String {
        handle
            .commands
            .send(Command::Export(ExportJob {
                scene,
                node,
                resolution: [96, 54],
                fps: 30,
                frames: 6,
                audio: Some(tone()),
                output: ExportOutput::PngSequence { dir: dir.to_path_buf() },
                cancel: Arc::new(AtomicBool::new(false)),
                performance: None,
                offline_audio: None,
            }))
            .unwrap();
        let mut progress = 0;
        loop {
            match handle.events.recv_timeout(std::time::Duration::from_secs(120)).expect("export timed out") {
                ExportEvent::Progress { frame, total } => {
                    assert_eq!(total, 6);
                    assert_eq!(frame, progress + 1);
                    progress = frame;
                }
                ExportEvent::Done(result) => return result.expect("export failed"),
            }
        }
    }

    /// Renders on the real GPU: the starter graph (with a self-feedback node, an LFO on
    /// `aberration`, and an audio-band modulator plus an audio band control driving `speed`)
    /// exported twice must produce identical, non-black frames.
    #[test]
    fn png_export_is_deterministic() {
        let mut graph = Graph::starter();
        let band = graph.add_modulator(ModKind::new(4), [0.0, 0.0]);
        let speed = graph.params.iter().find(|p| p.name == "speed").unwrap().id;
        graph.add_route(band, speed, 0);
        // An "Audio band" control: a slider driven by its own band modulator.
        let bass = graph.add_param(crate::graph::ControlKind::Audio, crate::graph::Scope::All);
        let p = graph.param(bass).unwrap();
        assert_eq!(p.kind, crate::graph::ControlKind::Slider);
        assert!(matches!(graph.modulator(p.mods[0].source).unwrap().kind, ModKind::AudioBand(_)));
        let scene = starter_scene(&graph);
        let handle = spawn(scene.clone());
        // Keep the live loop moving; it blocks until its frames are taken.
        let frames = handle.frames.clone();
        std::thread::spawn(move || while frames.recv().is_ok() {});

        let root = std::env::temp_dir().join(format!("feedback-export-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let node = *graph.render_order().last().unwrap();
        let msg = export(&handle, scene.clone(), node, &root.join("a"));
        assert!(msg.contains("6 frames"), "{msg}");
        export(&handle, scene, node, &root.join("b"));

        for i in 0..6 {
            let name = format!("frame_{i:05}.png");
            let a = std::fs::read(root.join("a").join(&name)).unwrap();
            let b = std::fs::read(root.join("b").join(&name)).unwrap();
            assert_eq!(a, b, "{name} differs between runs");
        }
        let last = image::open(root.join("a").join("frame_00005.png")).unwrap().to_rgba8();
        assert_eq!(last.dimensions(), (96, 54));
        assert!(last.pixels().any(|p| p.0[0] > 10 || p.0[1] > 10 || p.0[2] > 10), "frame is black");

        // A still is the live frame at full project resolution.
        let still = root.join("still.png");
        handle.commands.send(Command::Still { node, path: still.clone() }).unwrap();
        loop {
            if let ExportEvent::Done(r) = handle.events.recv_timeout(std::time::Duration::from_secs(60)).unwrap() {
                r.expect("still failed");
                break;
            }
        }
        let size = image::image_dimensions(&still).unwrap();
        assert_eq!([size.0, size.1], graph.resolution);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A recorded take is replayed frame-exactly: a control change recorded at beat 1 shows
    /// from the first frame at or after beat 1, not before.
    #[test]
    fn export_replays_a_take() {
        let mut graph = Graph::default();
        graph.resolution = [8, 8];
        graph.tempo.bpm = 90.0;
        let node = graph.add_node("probe", [0.0, 0.0], "void mainImage(out vec4 c, in vec2 p) { c = vec4(level, 0.0, 0.0, 1.0); }");
        let id = graph.add_param(crate::graph::ControlKind::Slider, crate::graph::Scope::All);
        graph.param_mut(id).unwrap().name = "level".into();
        graph.param_mut(id).unwrap().value = [0.5, 0.0];
        let mut take = crate::perform::Take::default();
        take.initial.insert(id, [0.2, 0.0]);
        take.push(1.0, crate::perform::RecEvent::Param { id, value: [0.8, 0.0] });
        let handle = spawn(starter_scene(&graph));
        let frames = handle.frames.clone();
        std::thread::spawn(move || while frames.recv().is_ok() {});
        let dir = std::env::temp_dir().join(format!("feedback-take-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        handle
            .commands
            .send(Command::Export(ExportJob {
                scene: starter_scene(&graph),
                node,
                resolution: [8, 8],
                fps: 10,
                frames: 8,
                audio: None,
                output: ExportOutput::PngSequence { dir: dir.clone() },
                cancel: Arc::new(AtomicBool::new(false)),
                performance: Some(ExportPerformance { take: Some(take), song: None }),
                offline_audio: None,
            }))
            .unwrap();
        loop {
            if let ExportEvent::Done(r) = handle.events.recv_timeout(std::time::Duration::from_secs(60)).unwrap() {
                r.expect("export failed");
                break;
            }
        }
        let red = |f: u32| image::open(dir.join(format!("frame_{f:05}.png"))).unwrap().to_rgba8().get_pixel(4, 4).0[0] as i32;
        // 90 BPM at 10 fps: 0.15 beats per frame; frame 6 is beat 0.9, frame 7 is beat 1.05.
        assert!((red(6) - 51).abs() <= 2, "before the change: {}", red(6));
        assert!((red(7) - 204).abs() <= 2, "after the change: {}", red(7));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The transport uniforms and a modulated control reach the shader with the right values
    /// (guards the std140 layout of `Globals` and the modulation path).
    #[test]
    fn transport_and_modulation_reach_the_shader() {
        use crate::modulation::{Lfo, Rate, Shape};
        let mut graph = Graph::default();
        graph.resolution = [8, 8];
        graph.tempo.bpm = 90.0;
        graph.tempo.beats_per_bar = 3;
        let node = graph.add_node(
            "probe",
            [0.0, 0.0],
            "void mainImage(out vec4 c, in vec2 p) { c = vec4(fract(iBeat), wobble, iBar / 4.0, iBPM / 255.0); }",
        );
        let id = graph.add_param(crate::graph::ControlKind::Slider, crate::graph::Scope::All);
        graph.param_mut(id).unwrap().name = "wobble".into();
        graph.param_mut(id).unwrap().value = [0.0, 0.0];
        let lfo = graph.add_modulator(
            ModKind::Lfo(Lfo { shape: Shape::Saw, rate: Rate::Beats(2.0), phase: 0.0, bipolar: false }),
            [0.0, 0.0],
        );
        graph.add_route(lfo, id, 0);
        graph.param_mut(id).unwrap().mods[0].depth = 1.0;

        let handle = spawn(starter_scene(&graph));
        let frames = handle.frames.clone();
        std::thread::spawn(move || while frames.recv().is_ok() {});
        let dir = std::env::temp_dir().join(format!("feedback-transport-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        handle
            .commands
            .send(Command::Export(ExportJob {
                scene: starter_scene(&graph),
                node,
                resolution: [8, 8],
                fps: 10,
                frames: 8,
                audio: None,
                output: ExportOutput::PngSequence { dir: dir.clone() },
                cancel: Arc::new(AtomicBool::new(false)),
                performance: None,
                offline_audio: None,
            }))
            .unwrap();
        loop {
            if let ExportEvent::Done(r) = handle.events.recv_timeout(std::time::Duration::from_secs(60)).unwrap() {
                r.expect("export failed");
                break;
            }
        }
        // PNGs are opaque, so alpha (iBPM) isn't checked here; frame 7 is 0.7 s = 1.05 beats.
        let px = image::open(dir.join("frame_00007.png")).unwrap().to_rgba8().get_pixel(4, 4).0;
        let beat = 0.7 * 90.0 / 60.0;
        let expect = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as i32;
        let close = |got: u8, want: f64, what: &str| {
            assert!((got as i32 - expect(want)).abs() <= 2, "{what}: got {got}, want {}", expect(want));
        };
        close(px[0], f64::fract(beat), "fract(iBeat)");
        close(px[1], (beat / 2.0).fract(), "modulated wobble (saw over 2 beats)");
        close(px[2], beat / 3.0 / 4.0, "iBar / 4");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// `FFMPEG` if set, else `ffmpeg` on `PATH`, else winget's shim folder (which a terminal
/// opened before installing won't have on its `PATH` yet).
pub fn find_ffmpeg() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("FFMPEG").map(PathBuf::from).filter(|p| p.is_file()) {
        return Some(p);
    }
    let exe = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    let on_path = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
        .map(|dir| dir.join(exe));
    let winget = std::env::var_os("LOCALAPPDATA")
        .map(|d| PathBuf::from(d).join("Microsoft").join("WinGet").join("Links").join(exe));
    on_path.chain(winget).find(|p| p.is_file())
}
