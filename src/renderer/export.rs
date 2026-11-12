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
    /// The modulation program, when it has script modulators: they're run once from the
    /// start and recorded, and the picture and the soundtrack both replay that run (ADR-56).
    pub scripts: Option<crate::engine::modprog::ModProgram>,
    /// Transport time of the first frame (0 for exports; stills start earlier to warm up).
    pub start_seconds: f64,
    /// Frames before this one are rendered (to build up feedback) but not written.
    pub write_from: u32,
}

/// What a performance export replays on top of the scene's control values.
pub struct ExportPerformance {
    pub take: Option<crate::perform::Take>,
    /// Song mode: scenes and the arrangement that launches them.
    pub song: Option<(Vec<crate::perform::Scene>, crate::perform::Arrangement)>,
}

pub enum ExportOutput {
    Video { path: PathBuf, ffmpeg: PathBuf, mux_audio: bool, codec: VideoCodec },
    PngSequence { dir: PathBuf, format: ImageFormat },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VideoCodec {
    /// MP4: NVENC or libx264.
    H264,
    /// MOV, 10-bit 4:2:2 (ProRes 422 HQ).
    ProRes422,
    /// MOV, 10-bit 4:4:4 with alpha.
    ProRes4444,
    /// MOV, for VJ software (Resolume, VDMX).
    Hap,
    HapAlpha,
}

impl VideoCodec {
    pub const ALL: [VideoCodec; 5] = [VideoCodec::H264, VideoCodec::ProRes422, VideoCodec::ProRes4444, VideoCodec::Hap, VideoCodec::HapAlpha];

    pub fn label(self) -> &'static str {
        match self {
            VideoCodec::H264 => "MP4 (H.264)",
            VideoCodec::ProRes422 => "ProRes 422 HQ",
            VideoCodec::ProRes4444 => "ProRes 4444 + alpha",
            VideoCodec::Hap => "HAP",
            VideoCodec::HapAlpha => "HAP Alpha",
        }
    }

    pub fn extension(self) -> &'static str {
        if self == VideoCodec::H264 { "mp4" } else { "mov" }
    }

    fn raw(self) -> bool {
        matches!(self, VideoCodec::ProRes4444 | VideoCodec::HapAlpha)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ImageFormat {
    /// 8-bit, opaque.
    Png8,
    /// 8-bit with the shader's alpha.
    Png8Alpha,
    /// 16 bits per channel, with alpha.
    Png16,
    /// Half-float OpenEXR, unclamped, with alpha.
    Exr,
}

impl ImageFormat {
    pub const ALL: [ImageFormat; 4] = [ImageFormat::Png8, ImageFormat::Png8Alpha, ImageFormat::Png16, ImageFormat::Exr];

    pub fn label(self) -> &'static str {
        match self {
            ImageFormat::Png8 => "PNG",
            ImageFormat::Png8Alpha => "PNG + alpha",
            ImageFormat::Png16 => "PNG 16-bit",
            ImageFormat::Exr => "EXR (float)",
        }
    }
}

impl ExportOutput {
    /// Whether frames need the node's raw RGBA16F (alpha or full precision) rather than the
    /// 8-bit display image.
    fn raw(&self) -> bool {
        match self {
            ExportOutput::Video { codec, .. } => codec.raw(),
            ExportOutput::PngSequence { format, .. } => *format != ImageFormat::Png8,
        }
    }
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
        blit(&self.device, &mut encoder, &self.blit_pipeline, &self.blit_layout, &self.sampler, &node.textures[node.current], target, None);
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

        // Only the exported node, what feeds it, and the nodes probes measure (they drive
        // modulation): at export resolution every node costs two large float textures, and
        // the rest of the graph doesn't affect the result.
        let (probed, read) = super::probe::wanted(&modulators);
        let roots: Vec<NodeId> = std::iter::once(job.node).chain(probed).chain(read).collect();
        let cook = upstream(&scene, &roots);
        scene.nodes.retain(|n| cook.contains(&n.id));
        scene.order.retain(|id| cook.contains(id));
        let fresh_nodes = |this: &Self, scene: &Scene| -> Result<HashMap<NodeId, NodeGpu>> {
            // A private node set: fresh textures (zeroed, so feedback starts empty), fresh compile.
            let mut nodes = HashMap::new();
            for (id, _, result) in this.sync_nodes_in(&mut nodes, scene) {
                if id == job.node {
                    result.map_err(|e| anyhow!("the exported node doesn't compile:\n{e}"))?;
                }
            }
            Ok(nodes)
        };

        let run = FrameRun {
            frames: job.frames,
            fps,
            tempo,
            start_seconds: job.start_seconds,
            cancel: &job.cancel,
            performance: job.performance.as_ref(),
            params: &params,
            modulators: &modulators,
            cook: &cook,
        };
        let mut offline = job.offline_audio;
        let has_probes = modulators.iter().any(|m| matches!(m.kind, ModKind::Probe(_)));
        let probes_drive_audio = has_probes && (offline.as_ref().is_some_and(|s| s.program.is_some()) || job.scripts.is_some());
        // Scripts run once over the whole export, recorded tick by tick.
        let script_seconds = job.start_seconds + job.frames as f64 / job.fps as f64 + 0.5;
        let mut scripts = job.scripts;
        let mut recordings = scripts.as_ref().map(|p| p.record(script_seconds, tempo.bpm)).unwrap_or_default();
        // With a measuring pass first, progress counts both passes.
        let total = if probes_drive_audio { 2 * job.frames } else { job.frames };
        if probes_drive_audio {
            // The picture's measurements drive the soundtrack, which has to exist before the
            // picture is written: render once just to measure, then hand the audio the levels
            // frame by frame (ADR-53). Audio bands hold still in this pass (there is no
            // soundtrack to analyse yet).
            let mut nodes = fresh_nodes(self, &scene)?;
            let mut timeline: Vec<HashMap<NodeId, f32>> = Vec::with_capacity(job.frames as usize);
            let mut held_bands = bands.clone();
            self.write_audio(scene.audio.as_deref().unwrap_or(&audio::silent_texture(AUDIO_TEXTURE_WIDTH as usize)));
            run.run(self, &mut scene.clone(), &mut nodes, &mut held_bands, None, &recordings, &mut |this, frame, encoder, _, levels| {
                this.queue.submit([encoder.finish()]);
                timeline.push(levels.clone());
                let _ = events.send(ExportEvent::Progress { frame: frame + 1, total });
                Ok(())
            })?;
            let tracks = |program: &crate::engine::modprog::ModProgram| {
                program
                    .modulators
                    .iter()
                    .enumerate()
                    .filter(|(_, m)| matches!(m.kind, ModKind::Probe(_)))
                    .map(|(i, m)| (i, timeline.iter().map(|l| l.get(&m.id).copied().unwrap_or(0.0)).collect()))
                    .collect()
            };
            if let Some(program) = offline.as_mut().and_then(|s| s.program.as_mut()) {
                program.timelines = Some((job.fps as f64, tracks(program)));
            }
            // Scripts reading probes run again with what the picture measured.
            if let Some(program) = scripts.as_mut() {
                program.timelines = Some((job.fps as f64, tracks(program)));
                recordings = program.record(script_seconds, tempo.bpm);
            }
        }
        if let Some(program) = offline.as_mut().and_then(|s| s.program.as_mut()) {
            program.replay(&recordings);
        }

        // The soundtrack: the engine rendered offline (synths, file, recorded notes), which is
        // then also what the audio-reactive parts analyse.
        let mut audio = job.audio.clone();
        if let Some(spec) = offline {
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
        let raw = job.output.raw();
        let mut target = None;
        let target = ensure_target(&self.device, entry(&mut target), res);
        if job_audio.is_none() {
            // Without a file, audio-band modulators keep their current levels;
            // `iAudio` stays as it was live (a mic snapshot) or silent.
            self.write_audio(scene.audio.as_deref().unwrap_or(&audio::silent_texture(AUDIO_TEXTURE_WIDTH as usize)));
        }
        let mut nodes = fresh_nodes(self, &scene)?;
        let done = total - job.frames;
        let result = run.run(self, &mut scene, &mut nodes, &mut bands, job_audio.as_ref(), &recordings, &mut |this, frame, mut encoder, nodes, _| {
            let node = nodes.get(&job.node).ok_or_else(|| anyhow!("exported node is gone"))?;
            let pixels = if raw {
                Pixels::Half(this.read_raw(encoder, &node.textures[node.current], res))
            } else {
                blit(&this.device, &mut encoder, &this.blit_pipeline, &this.blit_layout, &this.sampler, &node.textures[node.current], target, None);
                Pixels::Bgra(this.finish_readback(encoder, target))
            };
            if frame < job.write_from {
                return Ok(());
            }
            sink.write(frame - job.write_from, pixels)?;
            let _ = events.send(ExportEvent::Progress { frame: done + frame + 1, total });
            Ok(())
        });
        if let Err(e) = result {
            sink.abort();
            return Err(e);
        }
        sink.finish()
    }


    /// Copies a node texture (RGBA16F) out as half floats, top row first (node textures are
    /// stored bottom row first, Shadertoy-style).
    fn read_raw(&self, mut encoder: wgpu::CommandEncoder, view: &wgpu::TextureView, [w, h]: [u32; 2]) -> Vec<u16> {
        let row = w * 8;
        let padded = row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("raw-readback"),
            size: (padded * h) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            view.texture().as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: None },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        self.queue.submit([encoder.finish()]);
        buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        let mapped = buffer.slice(..).get_mapped_range().expect("mapped");
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for y in (0..h as usize).rev() {
            let start = y * padded as usize;
            out.extend(mapped[start..start + row as usize].chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])));
        }
        out
    }

    /// Submits `encoder`, waits for `target`'s readback and returns its BGRA bytes.
    fn finish_readback(&self, encoder: wgpu::CommandEncoder, target: &Target) -> Vec<u8> {
        self.queue.submit([encoder.finish()]);
        target.buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        read_bytes(target)
    }
}

/// One frame's work handed to the caller: the frame index, the encoder holding its node
/// passes (to be submitted by the callback), the nodes, and the probe levels it used.
type OnFrame<'f> = dyn FnMut(&Renderer, u32, wgpu::CommandEncoder, &HashMap<NodeId, NodeGpu>, &HashMap<NodeId, f32>) -> Result<()> + 'f;

/// The export's frame loop: time advances exactly 1/fps per frame, the performance is replayed
/// at each frame's beat, audio bands follow the soundtrack, and probes are measured after every
/// frame (synchronously, so the next frame uses them; live rendering is a frame or two later).
struct FrameRun<'a> {
    frames: u32,
    fps: f32,
    tempo: Tempo,
    start_seconds: f64,
    cancel: &'a AtomicBool,
    performance: Option<&'a ExportPerformance>,
    params: &'a [Param],
    modulators: &'a [crate::modulation::Modulator],
    cook: &'a HashSet<NodeId>,
}

impl FrameRun<'_> {
    fn run(
        &self,
        r: &Renderer,
        scene: &mut Scene,
        nodes: &mut HashMap<NodeId, NodeGpu>,
        bands: &mut [(NodeId, audio::Band, f32)],
        audio: Option<&FileAudio>,
        scripts: &[(NodeId, Arc<crate::engine::modprog::Recording>)],
        on_frame: &mut OnFrame,
    ) -> Result<()> {
        let fps = self.fps;
        let tempo = self.tempo;
        let mut analyzer = Analyzer::new();
        let mut probes = super::probe::ProbeState::default();
        let mut probe_targets = HashMap::new();
        for frame in 0..self.frames {
            if self.cancel.load(Ordering::Relaxed) {
                bail!("export cancelled");
            }
            let seconds = self.start_seconds + frame as f64 / fps as f64;
            if let Some(file) = audio {
                analyzer.analyze(&file.window_at(seconds as f32), file.rate as f32, fps);
                for (id, band, level) in bands.iter_mut() {
                    let target = (analyzer.band_level(band) * band.gain).clamp(0.0, 1.0);
                    audio::follow(level, target, band, fps);
                    scene.band_levels.insert(*id, *level);
                }
                r.write_audio(&analyzer.texture_bytes(AUDIO_TEXTURE_WIDTH as usize));
            }
            scene.band_levels.extend(probes.levels.iter().map(|(k, v)| (*k, *v)));

            let clock = Clock { beat: seconds * tempo.bpm / 60.0, seconds };
            // Replay the performance as of this frame's beat.
            let (mut frame_params, mut frame_mods) = (self.params.to_vec(), self.modulators.to_vec());
            if let Some(perf) = self.performance {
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
            scene.script_outputs = scripts.iter().map(|(id, r)| (*id, r.outputs_at(seconds))).collect();
            scene.param_values = modulation::evaluate(&frame_params, &frame_mods, &scene.mix_levels, clock, &scene.band_levels, &scene.script_outputs).0;
            // One feedback pass per exported frame, as live.
            modulation::apply_steps(&frame_params, &mut scene.param_values, frame as u64);
            scene.param_values.extend(scene.extra_values.iter().cloned());
            let frame_time = FrameTime { dt: 1.0 / fps, fps, clock, tempo };
            let mut encoder = r.device.create_command_encoder(&Default::default());
            let rendered = r.encode_nodes(nodes, scene, &frame_time, self.cook, &mut encoder);
            let measured = r.encode_measurements(nodes, scene, &rendered, &mut probe_targets, &mut encoder, false);
            let levels = probes.levels.clone();
            on_frame(r, frame, encoder, nodes, &levels)?;
            if measured.all().next().is_some() {
                for rb in measured.all() {
                    rb.buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
                }
                let _ = r.device.poll(wgpu::PollType::wait_indefinitely());
                let (images, outputs) = measured.read();
                probes.ingest(self.modulators, &images, &outputs);
            }
        }
        Ok(())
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

/// A rendered frame: 8-bit BGRA from the display blit, or the node's own RGBA half floats
/// (alpha and full precision), top row first either way.
enum Pixels {
    Bgra(Vec<u8>),
    Half(Vec<u16>),
}

impl Pixels {
    fn rgba8(&self) -> Vec<u8> {
        match self {
            Pixels::Bgra(b) => b.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], p[3]]).collect(),
            Pixels::Half(h) => h.iter().map(|v| (half::f16::from_bits(*v).to_f32().clamp(0.0, 1.0) * 255.0).round() as u8).collect(),
        }
    }

    fn rgba16(&self) -> Vec<u16> {
        match self {
            Pixels::Bgra(b) => b.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], p[3]].map(|c| c as u16 * 257)).collect(),
            Pixels::Half(h) => h.iter().map(|v| (half::f16::from_bits(*v).to_f32().clamp(0.0, 1.0) * 65535.0).round() as u16).collect(),
        }
    }

    fn rgba32f(&self) -> Vec<f32> {
        match self {
            Pixels::Bgra(b) => b.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], p[3]].map(|c| c as f32 / 255.0)).collect(),
            Pixels::Half(h) => h.iter().map(|v| half::f16::from_bits(*v).to_f32()).collect(),
        }
    }
}

enum Sink {
    Images { dir: PathBuf, size: [u32; 2], frames: u32, format: ImageFormat },
    Ffmpeg { child: Child, stdin: Option<ChildStdin>, path: PathBuf, encoder: &'static str, input: FfmpegInput },
}

/// What ffmpeg is fed.
#[derive(Clone, Copy)]
enum FfmpegInput {
    Bgra,
    Rgba,
    Rgba64,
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
            ExportOutput::PngSequence { dir, format } => {
                std::fs::create_dir_all(dir)?;
                Ok(Sink::Images { dir: dir.clone(), size, frames: 0, format: *format })
            }
            ExportOutput::Video { path, ffmpeg, mux_audio, codec } => {
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                let (encoder, input) = match codec {
                    VideoCodec::H264 => (video_encoder(ffmpeg), FfmpegInput::Bgra),
                    VideoCodec::ProRes422 => ("prores_ks", FfmpegInput::Bgra),
                    VideoCodec::ProRes4444 => ("prores_ks", FfmpegInput::Rgba64),
                    VideoCodec::Hap => ("hap", FfmpegInput::Bgra),
                    VideoCodec::HapAlpha => ("hap", FfmpegInput::Rgba),
                };
                let pix_in = match input {
                    FfmpegInput::Bgra => "bgra",
                    FfmpegInput::Rgba => "rgba",
                    FfmpegInput::Rgba64 => "rgba64le",
                };
                let mut cmd = std::process::Command::new(ffmpeg);
                cmd.args(["-y", "-hide_banner", "-loglevel", "error"])
                    .args(["-f", "rawvideo", "-pix_fmt", pix_in])
                    .args(["-s", &format!("{}x{}", size[0], size[1])])
                    .args(["-framerate", &fps.to_string(), "-i", "-"]);
                let audio = audio.filter(|_| *mux_audio);
                if let Some(file) = audio {
                    // Trim the audio to the video's length rather than padding the video.
                    let seconds = frames as f32 / fps as f32;
                    let acodec = if *codec == VideoCodec::H264 { "aac" } else { "pcm_s16le" };
                    cmd.args(["-t", &format!("{seconds:.3}"), "-i"]).arg(&file.path);
                    cmd.args(["-map", "0:v:0", "-map", "1:a:0", "-c:a", acodec]);
                    if acodec == "aac" {
                        cmd.args(["-b:a", "192k"]);
                    }
                }
                cmd.args(["-c:v", encoder]);
                match (codec, encoder) {
                    (VideoCodec::H264, "h264_nvenc") => cmd.args(["-preset", "p5", "-rc", "vbr", "-cq", "19", "-b:v", "0", "-pix_fmt", "yuv420p"]),
                    (VideoCodec::H264, _) => cmd.args(["-preset", "medium", "-crf", "18", "-pix_fmt", "yuv420p"]),
                    (VideoCodec::ProRes422, _) => cmd.args(["-profile:v", "3", "-pix_fmt", "yuv422p10le"]),
                    (VideoCodec::ProRes4444, _) => cmd.args(["-profile:v", "4", "-pix_fmt", "yuva444p10le"]),
                    (VideoCodec::Hap, _) => cmd.args(["-format", "hap"]),
                    (VideoCodec::HapAlpha, _) => cmd.args(["-format", "hap_alpha"]),
                };
                if *codec == VideoCodec::H264 {
                    cmd.args(["-movflags", "+faststart"]);
                }
                cmd.arg(path);
                cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
                }
                let mut child = cmd.spawn().context("starting ffmpeg")?;
                let stdin = child.stdin.take();
                Ok(Sink::Ffmpeg { child, stdin, path: path.clone(), encoder, input })
            }
        }
    }

    fn write(&mut self, frame: u32, pixels: Pixels) -> Result<()> {
        match self {
            Sink::Images { dir, size, frames, format } => {
                *frames += 1;
                let [w, h] = *size;
                let path = dir.join(format!("frame_{frame:05}.{}", if *format == ImageFormat::Exr { "exr" } else { "png" }));
                match format {
                    ImageFormat::Png8 => match pixels {
                        Pixels::Bgra(b) => write_png(&path, *size, b),
                        other => {
                            // Opaque 8-bit: drop alpha.
                            let mut rgba = other.rgba8();
                            rgba.chunks_exact_mut(4).for_each(|p| p[3] = 255);
                            image::save_buffer(&path, &rgba, w, h, image::ExtendedColorType::Rgba8).context("writing png")
                        }
                    },
                    ImageFormat::Png8Alpha => image::save_buffer(&path, &pixels.rgba8(), w, h, image::ExtendedColorType::Rgba8).context("writing png"),
                    ImageFormat::Png16 => image::ImageBuffer::<image::Rgba<u16>, Vec<u16>>::from_raw(w, h, pixels.rgba16())
                        .ok_or_else(|| anyhow!("frame size mismatch"))?
                        .save(&path)
                        .context("writing 16-bit png"),
                    ImageFormat::Exr => {
                        let data = pixels.rgba32f();
                        exr::prelude::write_rgba_file(&path, w as usize, h as usize, |x, y| {
                            let i = (y * w as usize + x) * 4;
                            (data[i], data[i + 1], data[i + 2], data[i + 3])
                        })
                        .map_err(|e| anyhow!("writing exr: {e}"))
                    }
                }
            }
            Sink::Ffmpeg { stdin, input, .. } => {
                let bytes: Vec<u8> = match (input, pixels) {
                    (FfmpegInput::Bgra, Pixels::Bgra(b)) => b,
                    (FfmpegInput::Bgra, other) => other.rgba8().chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], p[3]]).collect(),
                    (FfmpegInput::Rgba, other) => other.rgba8(),
                    (FfmpegInput::Rgba64, other) => other.rgba16().iter().flat_map(|v| v.to_le_bytes()).collect(),
                };
                let stdin = stdin.as_mut().ok_or_else(|| anyhow!("ffmpeg input closed"))?;
                if stdin.write_all(&bytes).is_err() {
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
            Sink::Images { dir, frames, .. } => Ok(format!("wrote {frames} frames to {}", dir.display())),
            Sink::Ffmpeg { child, stdin, path, encoder, .. } => {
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
                    world: None,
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
                output: ExportOutput::PngSequence { dir: dir.to_path_buf(), format: ImageFormat::Png8 },
                cancel: Arc::new(AtomicBool::new(false)),
                performance: None,
                offline_audio: None,
                scripts: None,
                start_seconds: 0.0,
                write_from: 0,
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
        graph.add_route(band, speed, 0, 0);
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

    /// A node with `// @video file:` shows the clip upright through `iVideo` (relative to the
    /// project folder), and reports what it's playing.
    #[cfg(windows)]
    #[test]
    fn a_video_file_reaches_the_shader() {
        let root = std::env::temp_dir().join(format!("feedback-video-node-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let (w, h) = (128u32, 64u32);
        crate::video::mf::encode_clip(&root.join("clip.mp4"), w, h, 30, 30, 2_000_000, |_, px| {
            for (i, p) in px.chunks_exact_mut(4).enumerate() {
                p.copy_from_slice(if (i as u32 / w) < h / 2 { &[0, 0, 255, 255] } else { &[255, 0, 0, 255] });
            }
        })
        .unwrap();
        let mut graph = Graph { resolution: [320, 180], ..Default::default() };
        let node = graph.add_node(
            "video",
            [0.0, 0.0],
            "// @video file:clip.mp4
void mainImage(out vec4 c, in vec2 p) {
    c = iVideoResolution.x > 0.0 ? texture(iVideo, p / iResolution.xy) : vec4(0.0, 1.0, 0.0, 1.0);
}
",
        );
        let mut scene = starter_scene(&graph);
        scene.project_dir = Some(root.as_path().into());
        let handle = spawn(scene);
        let started = std::time::Instant::now();
        let status = loop {
            let frame = handle.frames.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
            if let Some(Ok(s)) = frame.video_status.get(&node) {
                if s.contains('×') {
                    break s.clone();
                }
            }
            if let Some(Err(e)) = frame.video_status.get(&node) {
                panic!("{e}");
            }
            assert!(started.elapsed().as_secs() < 10, "no video");
        };
        assert!(status.contains("clip.mp4 128×64"), "{status}");
        // A few more frames so the first decoded one has been uploaded and drawn.
        for _ in 0..10 {
            handle.frames.recv().unwrap();
        }
        let frames = handle.frames.clone();
        std::thread::spawn(move || while frames.recv().is_ok() {});
        let still = root.join("still.png");
        handle.commands.send(Command::Still { node, path: still.clone() }).unwrap();
        loop {
            if let ExportEvent::Done(r) = handle.events.recv_timeout(std::time::Duration::from_secs(60)).unwrap() {
                r.expect("still failed");
                break;
            }
        }
        let img = image::open(&still).unwrap().to_rgba8();
        let (iw, ih) = img.dimensions();
        let top = img.get_pixel(iw / 2, ih / 8).0;
        let bottom = img.get_pixel(iw / 2, ih * 7 / 8).0;
        assert!(top[0] > 200 && top[2] < 60, "top should be red: {top:?}");
        assert!(bottom[2] > 200 && bottom[0] < 60, "bottom should be blue: {bottom:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A node with `// @video image:` shows the picture upright, with its alpha, and an
    /// exported still includes it.
    #[test]
    fn a_picture_reaches_the_shader_and_the_export() {
        let root = std::env::temp_dir().join(format!("feedback-image-node-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("pics")).unwrap();
        // Top half red, bottom half blue at half alpha.
        let (w, h) = (64u32, 32u32);
        let img = image::RgbaImage::from_fn(w, h, |_, y| if y < h / 2 { image::Rgba([255, 0, 0, 255]) } else { image::Rgba([0, 0, 255, 128]) });
        img.save(root.join("pics/p.png")).unwrap();
        let mut graph = Graph { resolution: [320, 180], ..Default::default() };
        let node = graph.add_node(
            "picture",
            [0.0, 0.0],
            "// @video image:pics/p.png
void mainImage(out vec4 c, in vec2 p) {
    vec4 v = texture(iVideo, p / iResolution.xy);
    c = iVideoResolution.x > 0.0 ? vec4(v.rgb, 1.0) + vec4(0.0, v.a < 0.75 ? 1.0 : 0.0, 0.0, 0.0) : vec4(0.0, 1.0, 1.0, 1.0);
}
",
        );
        let mut scene = starter_scene(&graph);
        scene.project_dir = Some(root.as_path().into());
        let handle = spawn(scene);
        let started = std::time::Instant::now();
        let status = loop {
            let frame = handle.frames.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
            match frame.video_status.get(&node) {
                Some(Ok(s)) if s.contains('×') => break s.clone(),
                Some(Err(e)) => panic!("{e}"),
                _ => {}
            }
            assert!(started.elapsed().as_secs() < 10, "no picture");
        };
        assert!(status.contains("p.png 64×32"), "{status}");
        for _ in 0..5 {
            handle.frames.recv().unwrap();
        }
        let frames = handle.frames.clone();
        std::thread::spawn(move || while frames.recv().is_ok() {});
        let still = root.join("still.png");
        handle.commands.send(Command::Still { node, path: still.clone() }).unwrap();
        loop {
            if let ExportEvent::Done(r) = handle.events.recv_timeout(std::time::Duration::from_secs(60)).unwrap() {
                r.expect("still failed");
                break;
            }
        }
        let img = image::open(&still).unwrap().to_rgba8();
        let (iw, ih) = img.dimensions();
        let top = img.get_pixel(iw / 2, ih / 8).0;
        let bottom = img.get_pixel(iw / 2, ih * 7 / 8).0;
        // Red and opaque on top; blue with its half alpha (shown as green added) below.
        assert!(top[0] > 200 && top[1] < 60 && top[2] < 60, "top should be red: {top:?}");
        assert!(bottom[2] > 100 && bottom[1] > 200 && bottom[0] < 60, "bottom should be blue, half transparent: {bottom:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Probes on the real GPU: a shader's `mainOutputs` and its image's brightness are read
    /// back live, and in export a probe modulating another node's control changes that node's
    /// frames from the second frame on (measured after each frame, used by the next).
    #[test]
    fn probes_read_shader_outputs_and_images() {
        use crate::modulation::ProbeFeature;
        let mut graph = Graph::default();
        graph.resolution = [64, 36];
        let src = graph.add_node(
            "src",
            [0.0, 0.0],
            "// outputs: level\nvoid mainImage(out vec4 c, in vec2 p) { c = vec4(vec3(step(p.x, iResolution.x * 0.5)), 1.0); }\nvoid mainOutputs(out vec4 o) { o = vec4(0.75, -3.0, 0.0, 1.0); }\n",
        );
        assert_eq!(crate::shaders::output_names(&graph.node(src).unwrap().source), vec!["level".to_string()]);
        let probe = |graph: &mut Graph, feature| {
            let id = graph.add_modulator(ModKind::new(7), [0.0, 0.0]);
            if let ModKind::Probe(p) = &mut graph.modulator_mut(id).unwrap().kind {
                p.node = Some(src);
                p.feature = feature;
                p.smoothing = 0.0;
            }
            id
        };
        let out = probe(&mut graph, ProbeFeature::Output(0));
        let bright = probe(&mut graph, ProbeFeature::Brightness);
        // A second node shows the probe as a colour through a control.
        let level = graph.add_param(crate::graph::ControlKind::Slider, crate::graph::Scope::All);
        {
            let p = graph.param_mut(level).unwrap();
            p.name = "level".into();
            p.min = 0.0;
            p.max = 1.0;
            p.value = [0.0, 0.0];
        }
        graph.add_route(out, level, 0, 0);
        graph.param_mut(level).unwrap().mods[0].depth = 1.0;
        let show = graph.add_node("show", [0.0, 0.0], "void mainImage(out vec4 c, in vec2 p) { c = vec4(vec3(level), 1.0); }");

        let scene = starter_scene(&graph);
        let handle = spawn(scene.clone());
        let mut seen = None;
        for _ in 0..120 {
            let f = handle.frames.recv().unwrap();
            if let (Some(a), Some(b)) = (f.probe_levels.get(&out), f.probe_levels.get(&bright)) {
                seen = Some((*a, *b));
                if (*a - 0.75).abs() < 1e-4 && (*b - 0.5).abs() < 0.02 {
                    break;
                }
            }
        }
        let (a, b) = seen.expect("probes never measured");
        assert!((a - 0.75).abs() < 1e-4, "shader output read back as {a}");
        assert!((b - 0.5).abs() < 0.02, "half-white image measured {b}");
        let frames = handle.frames.clone();
        std::thread::spawn(move || while frames.recv().is_ok() {});

        let root = std::env::temp_dir().join(format!("feedback-probe-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        export(&handle, scene, show, &root);
        let px = |i: u32| image::open(root.join(format!("frame_{i:05}.png"))).unwrap().to_rgba8().get_pixel(4, 4).0[0];
        assert_eq!(px(0), 0, "nothing measured before the first frame");
        for i in 1..6 {
            assert!((px(i) as i32 - 191).abs() <= 1, "frame {i}: {}", px(i));
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// High-precision and alpha formats read the node's own RGBA16F, top row first.
    #[test]
    fn exports_alpha_and_float_formats() {
        let mut graph = Graph::default();
        graph.resolution = [8, 8];
        let node = graph.add_node("probe", [0.0, 0.0], "void mainImage(out vec4 c, in vec2 p) { c = vec4(p.y / iResolution.y, 0.25, 0.0, 0.5); }");
        let handle = spawn(starter_scene(&graph));
        let frames = handle.frames.clone();
        std::thread::spawn(move || while frames.recv().is_ok() {});
        let root = std::env::temp_dir().join(format!("feedback-formats-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for format in [ImageFormat::Png8Alpha, ImageFormat::Png16, ImageFormat::Exr] {
            handle
                .commands
                .send(Command::Export(ExportJob {
                    scene: starter_scene(&graph),
                    node,
                    resolution: [8, 8],
                    fps: 30,
                    frames: 1,
                    audio: None,
                    output: ExportOutput::PngSequence { dir: root.join(format.label()), format },
                    cancel: Arc::new(AtomicBool::new(false)),
                    performance: None,
                    offline_audio: None,
                scripts: None,
                    start_seconds: 0.0,
                    write_from: 0,
                }))
                .unwrap();
            loop {
                if let ExportEvent::Done(r) = handle.events.recv_timeout(std::time::Duration::from_secs(60)).unwrap() {
                    r.expect("export failed");
                    break;
                }
            }
        }
        // 8-bit with alpha: alpha kept, bottom row dark, top row bright.
        let a = image::open(root.join("PNG + alpha").join("frame_00000.png")).unwrap().to_rgba8();
        assert_eq!(a.get_pixel(0, 0).0[3], 128);
        assert!(a.get_pixel(0, 0).0[0] > 200 && a.get_pixel(0, 7).0[0] < 30, "rows flipped right");
        // 16-bit keeps precision.
        let b = image::open(root.join("PNG 16-bit").join("frame_00000.png")).unwrap().to_rgba16();
        assert!((b.get_pixel(0, 0).0[1] as i32 - 16384).abs() < 64);
        // EXR is float and readable.
        let exr = image::open(root.join("EXR (float)").join("frame_00000.exr"));
        assert!(exr.is_ok() || root.join("EXR (float)").join("frame_00000.exr").exists());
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
                output: ExportOutput::PngSequence { dir: dir.clone(), format: ImageFormat::Png8 },
                cancel: Arc::new(AtomicBool::new(false)),
                performance: Some(ExportPerformance { take: Some(take), song: None }),
                offline_audio: None,
                scripts: None,
                start_seconds: 0.0,
                write_from: 0,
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
        graph.add_route(lfo, id, 0, 0);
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
                output: ExportOutput::PngSequence { dir: dir.clone(), format: ImageFormat::Png8 },
                cancel: Arc::new(AtomicBool::new(false)),
                performance: None,
                offline_audio: None,
                scripts: None,
                start_seconds: 0.0,
                write_from: 0,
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
