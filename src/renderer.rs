//! GPU side. A dedicated thread owns the wgpu device, renders every node into its own
//! ping-pong pair of RGBA16F textures, then downsamples into BGRA8 targets that are read
//! back and handed to gpui as `RenderImage`s (gpui has no way to composite a foreign GPU
//! texture on Windows, so readback is the bridge; targets are kept small to make it cheap).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::RenderImage;
use smallvec::smallvec;

use crate::graph::{MAX_INPUTS, NodeId, Param, ParamType};
use crate::modulation::{self, Clock, Modulator, Tempo};
use crate::shaders::{self, Globals, ParamDecl};

mod export;
mod gpu_profile;
mod probe;
mod smoke;
mod world;
pub use export::{Command, ExportEvent, ExportJob, ExportOutput, ExportPerformance, ImageFormat, VideoCodec, find_ffmpeg};

const NODE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// gpui's `RenderImage` is BGRA, so read back in that order and skip any swizzle.
const VIEW_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;
/// Shader outputs (`mainOutputs`): one pixel of four floats.
const OUTPUTS_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;
const TARGET_FPS: f64 = 60.0;
/// Must match `binding = 6` in the generated `FeedbackParams` block.
const PARAMS_BINDING: u32 = 6;
/// Must match `feedback_audio` in the shader prelude.
const AUDIO_BINDING: u32 = 7;
/// Must match `feedback_video` in the shader prelude.
const VIDEO_BINDING: u32 = 8;
/// Must match `feedback_mask` in the shader prelude.
const MASK_BINDING: u32 = 9;
pub const AUDIO_TEXTURE_WIDTH: u32 = 512;

#[derive(Clone)]
pub struct NodeDesc {
    pub id: NodeId,
    pub source: Arc<String>,
    /// Changes whenever the source or the set of params visible to this node changes.
    pub rev: u64,
    pub inputs: [Option<NodeId>; MAX_INPUTS],
    pub params: Arc<[ParamDecl]>,
    /// A World node's world, drawn in place of its shader (ADR-83).
    pub world: Option<crate::world::WorldDesc>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum ViewSlot {
    Background,
    Pane,
    /// An output window.
    Output(u8),
    /// An NDI source.
    Ndi(u8),
}

#[derive(Clone, Copy)]
pub struct ViewRequest {
    pub node: NodeId,
    /// For a World node: draw its world from this eye instead of showing its picture (the
    /// editor's view).
    pub eye: Option<crate::world::Eye>,
    /// Box to display in, in device pixels; the output keeps the project aspect ratio.
    pub max_size: [u32; 2],
    /// Size to cover the box (cropped by the UI) rather than fit inside it.
    pub cover: bool,
}

#[derive(Clone, Copy, Default, PartialEq)]
pub struct TransportState {
    pub tempo: Tempo,
    pub playing: bool,
    /// Bumped by the UI to send the clock back to zero.
    pub restart: u64,
}

/// How long a rendered frame takes to reach the screen (pipelined readback, then gpui's
/// present). Frames are rendered for what will be heard then (ADR-13).
const DISPLAY_LATENCY: Duration = Duration::from_millis(33);

/// What the UI wants rendered. Written by the UI, snapshotted by the render thread.
#[derive(Clone, Default)]
pub struct Scene {
    pub nodes: Vec<NodeDesc>,
    pub order: Vec<NodeId>,
    pub resolution: [u32; 2],
    pub preview_width: u32,
    /// Nodes whose preview is on screen. `None` previews every node. Only these nodes, the
    /// viewed nodes and whatever feeds them are rendered.
    pub preview_nodes: Option<HashSet<NodeId>>,
    pub views: HashMap<ViewSlot, ViewRequest>,
    pub transport: TransportState,
    /// The audio engine's transport clock; when present it drives time instead of the
    /// render thread's own clock.
    pub engine_clock: Option<Arc<crate::engine::SharedClock>>,
    /// Live's transport through the Feedback Bridge plugin; when present it drives time,
    /// ahead of the engine's clock.
    pub live_clock: Option<crate::live_bridge::LiveClock>,
    /// Shadertoy `iMouse`: xy = position while held, zw = click position (negative once
    /// released), in node pixels with the origin at the bottom left.
    pub mouse: [f32; 4],
    /// Every user param with its base value and modulation routes.
    pub params: Arc<[Param]>,
    pub modulators: Arc<[Modulator]>,
    /// Current 0..1 level of each audio-band modulator.
    pub band_levels: HashMap<NodeId, f32>,
    /// Script modulators' outputs, as the audio program last published them.
    pub script_outputs: modulation::ScriptOutputs,
    /// Final uniform values by name. Filled in by the renderer each frame (base value plus
    /// modulation at that frame's clock); anything the UI puts here is overwritten.
    pub param_values: HashMap<String, [f32; 2]>,
    /// Uniforms that aren't controls, set after modulation: a number being dragged in the
    /// editor (`tweak::UNIFORM`).
    pub extra_values: Vec<(String, [f32; 2])>,
    /// The tracks' opacities for the mix, modulated with the controls each frame.
    pub mix_levels: Vec<crate::device::MixLevel>,
    /// `AUDIO_TEXTURE_WIDTH` spectrum bytes followed by as many waveform bytes.
    pub audio: Option<Arc<[u8]>>,
    /// Where relative `// @video file:` paths are looked up.
    pub project_dir: Option<Arc<std::path::Path>>,
    /// Real lights all dark (the world editor's blackout).
    pub lights_blackout: bool,
}

pub struct Frame {
    pub previews: HashMap<NodeId, Arc<RenderImage>>,
    pub views: HashMap<ViewSlot, Arc<RenderImage>>,
    /// Compile results for sources that changed since the last frame: (node, rev, result).
    pub compiled: Vec<(NodeId, u64, Result<(), String>)>,
    pub fps: f32,
    pub gpu_name: Arc<str>,
    /// The transport position this frame was rendered at.
    pub clock: Clock,
    /// Uniform values after modulation, by name.
    pub param_values: HashMap<String, [f32; 2]>,
    pub mod_outputs: HashMap<NodeId, f32>,
    /// Current 0..1 level of each probe modulator.
    pub probe_levels: HashMap<NodeId, f32>,
    /// Render-thread time spent on this frame (encode, GPU wait, readback), in ms.
    pub work_ms: f32,
    /// For nodes with a `// @video` source: what it's showing, or why it isn't.
    pub video_status: HashMap<NodeId, Result<String, String>>,
    /// For nodes with a `// @segment` line: what the pipeline is finding, or why it isn't.
    pub segment_status: HashMap<NodeId, Result<String, String>>,
}

/// Timing for one rendered frame.
pub(crate) struct FrameTime {
    pub dt: f32,
    pub fps: f32,
    pub clock: Clock,
    pub tempo: Tempo,
}

pub struct RendererHandle {
    pub scene: Arc<Mutex<Scene>>,
    pub frames: flume::Receiver<Frame>,
    pub commands: flume::Sender<Command>,
    pub events: flume::Receiver<ExportEvent>,
}

/// The world renderer's slot for an editor view (World nodes use their node id; these sit far
/// above any id).
fn view_key(slot: ViewSlot) -> u64 {
    1 << 40
        | match slot {
            ViewSlot::Background => 0,
            ViewSlot::Pane => 1,
            ViewSlot::Output(i) => 2 + i as u64,
            ViewSlot::Ndi(i) => 300 + i as u64,
        }
}

pub fn spawn(scene: Scene) -> RendererHandle {
    let scene = Arc::new(Mutex::new(scene));
    // Capacity 1: the render thread blocks until the UI has taken the previous frame,
    // so the GPU never races ahead of what can be displayed.
    let (tx, rx) = flume::bounded(1);
    let (commands, command_rx) = flume::unbounded();
    let (event_tx, events) = flume::unbounded();
    let shared = scene.clone();
    std::thread::Builder::new()
        .name("render".into())
        .spawn(move || match Renderer::new() {
            Ok(mut r) => r.run(shared, tx, command_rx, event_tx),
            Err(e) => eprintln!("renderer failed to start: {e:#}"),
        })
        .expect("spawn render thread");
    RendererHandle { scene, frames: rx, commands, events }
}

struct NodeGpu {
    rev: u64,
    pipeline: Option<wgpu::RenderPipeline>,
    textures: [wgpu::TextureView; 2],
    size: [u32; 2],
    /// Index into `textures` holding the most recent output.
    current: usize,
    uniforms: wgpu::Buffer,
    /// Params the active pipeline was compiled with, and where each lives in `param_buffer`.
    params: Vec<ParamDecl>,
    param_offsets: Vec<usize>,
    param_buffer: wgpu::Buffer,
    frame: i32,
    /// Frame time of frames this node skipped (preview throttling), added to its next
    /// `iTimeDelta`. Always zero in export, which never skips.
    skipped_dt: f32,
    /// For shaders with `mainOutputs`: its pipeline and the pixel it writes.
    outputs: Option<(wgpu::RenderPipeline, Target)>,
    /// From the source's `// @video` line.
    video_spec: Option<crate::video::Spec>,
    /// The last uploaded `iVideo` frame: texture, size and the source's frame number.
    video: Option<(wgpu::Texture, wgpu::TextureView, [u32; 2], u64)>,
    /// From the source's `// @segment` line, before `{name}` prompts are filled in.
    segment_spec: Option<crate::segment::Spec>,
    /// The last uploaded `iMask`, like `video`.
    mask: Option<(wgpu::Texture, wgpu::TextureView, [u32; 2], u64)>,
}

/// A BGRA8 texture plus the staging buffer it is copied into for readback. Live targets
/// alternate between two buffers so one can be read back while the next frame renders.
struct Target {
    view: wgpu::TextureView,
    texture: wgpu::Texture,
    buffer: wgpu::Buffer,
    spare: wgpu::Buffer,
    size: [u32; 2],
    padded_row: u32,
    /// Bytes per pixel.
    bpp: u32,
}

impl Target {
    /// Swaps in the other staging buffer (the previous one may still await readback).
    fn flip(&mut self) {
        std::mem::swap(&mut self.buffer, &mut self.spare);
    }

    fn readback(&self) -> Readback {
        Readback { buffer: self.buffer.clone(), size: self.size, padded_row: self.padded_row, bpp: self.bpp }
    }
}

/// A staging buffer queued for mapping.
struct Readback {
    buffer: wgpu::Buffer,
    size: [u32; 2],
    padded_row: u32,
    bpp: u32,
}

/// When a segmenting node's wired-in picture was last read back and sent (see `segment_last`).
struct SegmentRead {
    print: u64,
    sent: std::time::Instant,
    next_read: std::time::Instant,
}

/// The previous frame's readbacks. Frames are pipelined: the GPU renders frame N while the
/// CPU copies out frame N-1.
struct InFlight {
    submission: wgpu::SubmissionIndex,
    previews: Vec<(NodeId, Readback)>,
    views: Vec<(ViewSlot, Readback)>,
    measured: Measured,
    /// Pictures wired into segmenting nodes, by segmenting node.
    segments: Vec<(NodeId, Readback)>,
    /// Patched LED strips, with their World node's light texture when some are node-coloured.
    leds: Vec<(Vec<world::StripPlan>, Option<Readback>)>,
    /// Patched heads' DMX, sent with the strips.
    dmx: Vec<crate::lights::DmxFrame>,
}

/// Readbacks for probes: measured images and shader outputs, by node.
#[derive(Default)]
struct Measured {
    images: Vec<(NodeId, Readback)>,
    outputs: Vec<(NodeId, Readback)>,
}

impl Measured {
    fn all(&self) -> impl Iterator<Item = &Readback> {
        self.images.iter().chain(&self.outputs).map(|(_, r)| r)
    }

    /// Reads the (mapped) buffers: images as BGRA, outputs as four floats.
    fn read(self) -> (Vec<(NodeId, Vec<u8>, [u32; 2])>, HashMap<NodeId, [f32; 4]>) {
        let images = self.images.into_iter().map(|(id, r)| (id, r.bytes(), r.size)).collect();
        let outputs = self
            .outputs
            .into_iter()
            .map(|(id, r)| {
                let b = r.bytes();
                let f = |i: usize| b.get(i * 4..i * 4 + 4).map_or(0.0, |x| f32::from_le_bytes([x[0], x[1], x[2], x[3]]));
                (id, [f(0), f(1), f(2), f(3)])
            })
            .collect();
        (images, outputs)
    }
}

struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    gpu_name: Arc<str>,
    vertex: wgpu::ShaderModule,
    node_layout: wgpu::BindGroupLayout,
    node_pipeline_layout: wgpu::PipelineLayout,
    blit_layout: wgpu::BindGroupLayout,
    blit_pipeline: wgpu::RenderPipeline,
    /// Box-filtered downsample into probe images.
    probe_pipeline: wgpu::RenderPipeline,
    probe_targets: HashMap<NodeId, Target>,
    probes: probe::ProbeState,
    sampler: wgpu::Sampler,
    black: wgpu::TextureView,
    /// `iAudio`: row 0 spectrum, row 1 waveform.
    audio: wgpu::Texture,
    audio_view: wgpu::TextureView,
    nodes: HashMap<NodeId, NodeGpu>,
    /// Cameras, files, NDI and Spout sources feeding `iVideo`.
    video: std::cell::RefCell<crate::video::Hub>,
    /// Filled while encoding nodes, handed out with the frame.
    video_status: std::cell::RefCell<HashMap<NodeId, Result<String, String>>>,
    /// Segmentations feeding `iMask`.
    segment: std::cell::RefCell<crate::segment::Hub>,
    segment_status: std::cell::RefCell<HashMap<NodeId, Result<String, String>>>,
    /// Segmenting nodes whose wired-in picture their pipeline is ready for: (node, input).
    segment_wanted: std::cell::RefCell<Vec<(NodeId, NodeId)>>,
    /// Where those pictures are shrunk and read back, by segmenting node.
    segment_targets: HashMap<NodeId, Target>,
    /// The newest read-back picture per segmenting node, waiting to go to its pipeline.
    segment_frames: std::cell::RefCell<HashMap<NodeId, Arc<crate::video::Frame>>>,
    segment_seq: u64,
    /// Per segmenting node: a fingerprint of the last picture sent, when it was sent, and
    /// the earliest time to read back again (later while the picture holds still).
    segment_last: std::cell::RefCell<HashMap<NodeId, SegmentRead>>,
    previews: HashMap<NodeId, Target>,
    views: HashMap<ViewSlot, Target>,
    in_flight: Option<InFlight>,
    /// Smoothed render work per frame (ms), which decides `throttle_previews`.
    work_ema: f32,
    /// Under load, nodes seen only as graph previews cook on alternate frames (ADR-49).
    throttle_previews: bool,
    frame_count: u64,
    profiler: Option<gpu_profile::GpuProfiler>,
    /// This frame's (seconds, beat), for editor views of worlds.
    clock_now: (f64, f64),
    /// Patched strips from this frame's World nodes, by node.
    led_plans: std::cell::RefCell<Vec<(NodeId, world::LightPlans)>>,
    /// Sends to real lights.
    lights: crate::lights::Sender,
    /// Draws World nodes and editor views of them.
    world: std::cell::RefCell<world::WorldRenderer>,
    /// Groups' light scripts, run once per World node render.
    light_scripts: std::cell::RefCell<crate::light_script::LightScripts>,
    /// Editor views of worlds, drawn here (node format) before they're downsampled like any
    /// view: by slot, with their size.
    world_views: HashMap<ViewSlot, (wgpu::TextureView, [u32; 2])>,
}

impl Renderer {
    fn new() -> anyhow::Result<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            // DX12 and Vulkan are both solid on NVIDIA; let wgpu pick.
            backends: wgpu::Backends::PRIMARY,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))?;
        let info = adapter.get_info();
        let gpu_name: Arc<str> = format!("{} ({:?})", info.name, info.backend).into();
        eprintln!("render device: {gpu_name}");

        let profile = gpu_profile::GpuProfiler::wanted()
            && adapter.features().contains(wgpu::Features::TIMESTAMP_QUERY);
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("feedback"),
            required_features: if profile { wgpu::Features::TIMESTAMP_QUERY } else { wgpu::Features::empty() },
            ..Default::default()
        }))?;
        let profiler = profile.then(|| gpu_profile::GpuProfiler::new(&device, &queue));
        device.on_uncaptured_error(Arc::new(|e| eprintln!("wgpu error: {e}")));

        let vertex = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("fullscreen"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(FULLSCREEN_WGSL)),
        });

        let texture_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let sampler_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };

        let mut node_entries = vec![
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            sampler_entry(1),
        ];
        node_entries.extend((0..MAX_INPUTS as u32).map(|i| texture_entry(2 + i)));
        node_entries.push(texture_entry(AUDIO_BINDING));
        node_entries.push(texture_entry(VIDEO_BINDING));
        node_entries.push(texture_entry(MASK_BINDING));
        node_entries.push(wgpu::BindGroupLayoutEntry {
            binding: PARAMS_BINDING,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        });
        let node_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("node"),
            entries: &node_entries,
        });
        let node_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("node"),
            bind_group_layouts: &[Some(&node_layout)],
            immediate_size: 0,
        });

        let blit_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("blit"),
            entries: &[sampler_entry(0), texture_entry(1)],
        });
        let blit_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("blit"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(BLIT_WGSL)),
        });
        let blit_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("blit"),
            bind_group_layouts: &[Some(&blit_layout)],
            immediate_size: 0,
        });
        let downsample = |label, module: &wgpu::ShaderModule| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&blit_pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &vertex,
                    entry_point: Some("vs_main"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module,
                    entry_point: Some("fs_main"),
                    targets: &[Some(VIEW_FORMAT.into())],
                    compilation_options: Default::default(),
                }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let blit_pipeline = downsample("blit", &blit_module);
        let probe_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("probe"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(probe::PROBE_WGSL)),
        });
        let probe_pipeline = downsample("probe", &probe_module);

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("linear-clamp"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });

        let black = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("black"),
                size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: NODE_FORMAT,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());

        let audio = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("audio"),
            size: wgpu::Extent3d { width: AUDIO_TEXTURE_WIDTH, height: 2, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let audio_view = audio.create_view(&Default::default());
        let world_renderer = world::WorldRenderer::new(&device, NODE_FORMAT);

        Ok(Self {
            device,
            queue,
            gpu_name,
            vertex,
            node_layout,
            node_pipeline_layout,
            blit_layout,
            blit_pipeline,
            probe_pipeline,
            probe_targets: HashMap::new(),
            probes: probe::ProbeState::default(),
            sampler,
            black,
            audio,
            audio_view,
            nodes: HashMap::new(),
            video: Default::default(),
            video_status: Default::default(),
            segment: Default::default(),
            segment_status: Default::default(),
            segment_wanted: Default::default(),
            segment_targets: HashMap::new(),
            segment_frames: Default::default(),
            segment_seq: 0,
            segment_last: Default::default(),
            previews: HashMap::new(),
            views: HashMap::new(),
            in_flight: None,
            work_ema: 0.0,
            throttle_previews: false,
            frame_count: 0,
            profiler,
            world: std::cell::RefCell::new(world_renderer),
            light_scripts: Default::default(),
            world_views: HashMap::new(),
            clock_now: (0.0, 0.0),
            led_plans: Default::default(),
            lights: crate::lights::Sender::spawn(),
        })
    }

    fn run(
        &mut self,
        shared: Arc<Mutex<Scene>>,
        tx: flume::Sender<Frame>,
        commands: flume::Receiver<Command>,
        events: flume::Sender<ExportEvent>,
    ) {
        let frame_budget = Duration::from_secs_f64(1.0 / TARGET_FPS);
        let mut last = Instant::now();
        let mut fps = TARGET_FPS as f32;
        // Advances only while the transport plays.
        let mut clock = Clock::default();
        let mut restart = 0;
        // Feedback passes since the last restart (one per frame), for controls' steps.
        let (mut passes, mut passes_restart) = (0u64, 0);
        let mut deadline = Instant::now();

        loop {
            // Exports and stills run to completion here; live rendering pauses meanwhile.
            while let Ok(command) = commands.try_recv() {
                self.handle(command, &events);
                last = Instant::now();
                deadline = last;
            }
            let frame_start = Instant::now();
            let mut scene = shared.lock().unwrap().clone();
            let dt = (frame_start - last).as_secs_f64();
            last = frame_start;
            let mut transport = scene.transport;
            let live = scene.live_clock.as_ref().and_then(|c| c.at(frame_start + DISPLAY_LATENCY));
            if let Some(live) = live {
                // Live is the clock: its song position as it will be heard when this frame
                // reaches the screen.
                clock = live.clock;
                transport.playing = live.playing;
                if let Some(bpm) = live.bpm {
                    transport.tempo.bpm = bpm;
                }
            } else if let Some(engine) = &scene.engine_clock {
                // The audio engine is the clock: show what will be heard when this frame
                // reaches the screen (its timestamps already include audio output latency).
                let sample = engine.read();
                let (beat, seconds) = sample.at(frame_start + DISPLAY_LATENCY);
                clock = Clock { beat, seconds };
                transport.playing = sample.playing;
                transport.tempo.bpm = sample.bpm;
            } else {
                // No audio device: keep time here.
                if transport.restart != restart {
                    restart = transport.restart;
                    clock = Clock::default();
                }
                if transport.playing {
                    clock.seconds += dt;
                    clock.beat += dt * transport.tempo.bpm / 60.0;
                }
            }
            scene.transport = transport;
            fps = fps * 0.9 + (1.0 / dt.max(1e-4)) as f32 * 0.1;

            // Probes are measured here, so the render thread's own levels are the freshest.
            scene.band_levels.extend(self.probes.levels.iter().map(|(k, v)| (*k, *v)));
            let (values, mod_outputs) =
                modulation::evaluate(&scene.params, &scene.modulators, &scene.mix_levels, clock, &scene.band_levels, &scene.script_outputs);
            scene.param_values = values;
            if scene.transport.restart != passes_restart {
                passes_restart = scene.transport.restart;
                passes = 0;
            }
            modulation::apply_steps(&scene.params, &mut scene.param_values, passes);
            passes += 1;
            scene.param_values.extend(scene.extra_values.iter().cloned());
            let compiled = self.sync_nodes(&scene);
            let time = FrameTime { dt: dt as f32, fps, clock, tempo: transport.tempo };
            self.clock_now = (clock.seconds, clock.beat);
            let mut frame = self.render(&scene, &time, compiled);
            frame.clock = clock;
            frame.param_values = std::mem::take(&mut scene.param_values);
            frame.mod_outputs = mod_outputs;
            frame.probe_levels = self.probes.levels.clone();
            frame.video_status = std::mem::take(&mut *self.video_status.borrow_mut());
            frame.segment_status = std::mem::take(&mut *self.segment_status.borrow_mut());
            self.video.borrow_mut().tidy();
            self.segment.borrow_mut().tidy();
            frame.work_ms = frame_start.elapsed().as_secs_f32() * 1000.0;
            self.update_throttle(frame.work_ms, frame_budget);

            if tx.send(frame).is_err() {
                return; // UI is gone.
            }

            // Pace against absolute deadlines so sleep overshoot doesn't accumulate. A frame
            // that runs long is made up by starting the next ones at once, so the average
            // stays at the target rate; only after falling three frames behind (a shader
            // compile, an export) do we start counting again from now.
            deadline += frame_budget;
            let now = Instant::now();
            if deadline > now {
                std::thread::sleep(deadline - now);
            } else if now - deadline > frame_budget * 3 {
                deadline = now;
            }
        }
    }

    /// Turns preview throttling on when frames use over 80% of the budget, and off again only
    /// once they use under 40% (so the full cost would still fit).
    fn update_throttle(&mut self, work_ms: f32, budget: Duration) {
        self.work_ema = self.work_ema * 0.95 + work_ms * 0.05;
        let budget_ms = budget.as_secs_f32() * 1000.0;
        if !self.throttle_previews && self.work_ema > budget_ms * 0.8 {
            self.throttle_previews = true;
        } else if self.throttle_previews && self.work_ema < budget_ms * 0.4 {
            self.throttle_previews = false;
        }
    }

    /// Create/resize per-node resources and recompile shaders whose source changed.
    fn sync_nodes(&mut self, scene: &Scene) -> Vec<(NodeId, u64, Result<(), String>)> {
        let live: HashSet<NodeId> = scene.nodes.iter().map(|n| n.id).collect();
        self.previews.retain(|id, _| live.contains(id));
        let mut nodes = std::mem::take(&mut self.nodes);
        let compiled = self.sync_nodes_in(&mut nodes, scene);
        self.nodes = nodes;
        compiled
    }

    /// `sync_nodes` over any node set (the live one, or an export's private one).
    fn sync_nodes_in(
        &self,
        nodes: &mut HashMap<NodeId, NodeGpu>,
        scene: &Scene,
    ) -> Vec<(NodeId, u64, Result<(), String>)> {
        let live: HashSet<NodeId> = scene.nodes.iter().map(|n| n.id).collect();
        nodes.retain(|id, _| live.contains(id));

        let mut compiled = Vec::new();
        for desc in &scene.nodes {
            match nodes.get(&desc.id).map(|n| n.size) {
                Some(size) if size == scene.resolution => {}
                Some(_) => {
                    let textures = [0, 1].map(|_| self.node_texture(scene.resolution));
                    let node = nodes.get_mut(&desc.id).unwrap();
                    node.textures = textures;
                    node.size = scene.resolution;
                    node.current = 0;
                }
                None => {
                    let node = NodeGpu {
                        rev: 0,
                        pipeline: None,
                        textures: [0, 1].map(|_| self.node_texture(scene.resolution)),
                        size: scene.resolution,
                        current: 0,
                        uniforms: self.uniform_buffer("globals", size_of::<Globals>()),
                        params: Vec::new(),
                        param_offsets: Vec::new(),
                        param_buffer: self.uniform_buffer("params", 16),
                        frame: 0,
                        skipped_dt: 0.0,
                        outputs: None,
                        video_spec: None,
                        video: None,
                        segment_spec: None,
                        mask: None,
                    };
                    nodes.insert(desc.id, node);
                }
            }

            if nodes[&desc.id].rev != desc.rev {
                // A failed compile keeps the last working pipeline (and its param layout).
                let result = self.build_pipeline(&desc.source, &desc.params, false);
                // The outputs entry compiles from the same source; if it fails the node still
                // draws, it just has no outputs.
                let outputs = (result.is_ok() && shaders::has_outputs(&desc.source))
                    .then(|| self.build_pipeline(&desc.source, &desc.params, true).ok())
                    .flatten()
                    .map(|p| (p, new_target(&self.device, [1, 1], OUTPUTS_FORMAT)));
                let (offsets, size) = shaders::param_layout(&desc.params);
                let buffer = result
                    .is_ok()
                    .then(|| self.uniform_buffer("params", size));
                let node = nodes.get_mut(&desc.id).unwrap();
                node.rev = desc.rev;
                let spec = crate::video::Spec::parse(&desc.source).map(|s| s.resolved(scene.project_dir.as_deref()));
                if spec != node.video_spec {
                    node.video = None;
                    node.video_spec = spec;
                }
                let segment = crate::segment::Spec::parse(&desc.source);
                if segment != node.segment_spec {
                    node.mask = None;
                    node.segment_spec = segment;
                }
                compiled.push((
                    desc.id,
                    desc.rev,
                    result.map(|p| {
                        node.pipeline = Some(p);
                        node.outputs = outputs;
                        node.params = desc.params.to_vec();
                        node.param_offsets = offsets;
                        node.param_buffer = buffer.unwrap();
                        node.frame = 0;
                    }),
                ));
            }
        }
        compiled
    }

    fn node_texture(&self, [width, height]: [u32; 2]) -> wgpu::TextureView {
        self.device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("node"),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: NODE_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            })
            .create_view(&Default::default())
    }

    fn uniform_buffer(&self, label: &str, size: usize) -> wgpu::Buffer {
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: size as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    fn build_pipeline(
        &self,
        source: &str,
        params: &[ParamDecl],
        outputs: bool,
    ) -> Result<wgpu::RenderPipeline, String> {
        let module = shaders::compile_entry(source, params, outputs)?;
        let scope = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let fragment = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("node"),
            source: wgpu::ShaderSource::Naga(Cow::Owned(module)),
        });
        let pipeline = self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("node"),
            layout: Some(&self.node_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &self.vertex,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &fragment,
                entry_point: Some("main"),
                targets: &[Some(if outputs { OUTPUTS_FORMAT } else { NODE_FORMAT }.into())],
                compilation_options: Default::default(),
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        match pollster::block_on(scope.pop()) {
            Some(e) => Err(e.to_string()),
            None => Ok(pipeline),
        }
    }

    fn render(
        &mut self,
        scene: &Scene,
        time: &FrameTime,
        compiled: Vec<(NodeId, u64, Result<(), String>)>,
    ) -> Frame {
        let res = scene.resolution;
        if let Some(audio) = scene.audio.as_deref() {
            self.write_audio(audio);
        }
        // Only this frame's strips (an export in between doesn't light anything).
        self.led_plans.get_mut().clear();
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let mut nodes = std::mem::take(&mut self.nodes);
        let (probed, read) = probe::wanted(&scene.modulators);
        let roots: Vec<NodeId> = match &scene.preview_nodes {
            Some(ids) => ids
                .iter()
                .copied()
                .chain(scene.views.values().map(|v| v.node))
                .chain(probed.iter().chain(&read).copied())
                .collect(),
            None => scene.nodes.iter().map(|n| n.id).collect(),
        };
        let mut cook = upstream(scene, &roots);
        self.frame_count += 1;
        self.world.get_mut().begin_frame();
        if self.throttle_previews && scene.preview_nodes.is_some() {
            // Everything feeding a view, output or NDI cooks every frame; nodes only seen as
            // graph previews take turns, half on even frames and half on odd ones.
            // Probed nodes count as viewed: their measurements drive modulation.
            let views: Vec<NodeId> =
                scene.views.values().map(|v| v.node).chain(probed.iter().chain(&read).copied()).collect();
            let full = upstream(scene, &views);
            let parity = self.frame_count;
            cook.retain(|id| {
                let now = full.contains(id) || (id + parity) % 2 == 0;
                if !now {
                    if let Some(node) = nodes.get_mut(id) {
                        node.skipped_dt += time.dt;
                    }
                }
                now
            });
        }
        let rendered = self.encode_nodes(&mut nodes, scene, time, &cook, &mut encoder);
        self.nodes = nodes;
        self.render_views(scene, res, rendered, encoder, compiled, time.fps)
    }

    /// Encodes one pass per node, in `scene.order`, into `encoder`. Returns the nodes drawn.
    fn encode_nodes(
        &self,
        nodes: &mut HashMap<NodeId, NodeGpu>,
        scene: &Scene,
        time: &FrameTime,
        cook: &HashSet<NodeId>,
        encoder: &mut wgpu::CommandEncoder,
    ) -> HashSet<NodeId> {
        let res = scene.resolution;
        let descs: HashMap<NodeId, &NodeDesc> = scene.nodes.iter().map(|n| (n.id, n)).collect();

        // 1. Node passes. An input that has already rendered this frame is read fresh;
        //    anything else (a back-edge or self-loop) reads the producer's previous frame.
        let mut rendered: HashSet<NodeId> = HashSet::new();
        self.segment_wanted.borrow_mut().clear();
        for id in scene.order.iter().filter(|id| descs.contains_key(id) && cook.contains(id)) {
            let desc = descs[id];
            if let Some(node) = nodes.get_mut(id) {
                self.update_video(*id, node, desc.inputs[0], &scene.params);
            }
            let Some(node) = nodes.get(id) else { continue };
            if let Some(world) = &desc.world {
                let mut w = world.resolve(&scene.param_values);
                self.light_scripts.borrow_mut().apply(*id as u64, &mut w, time.clock.seconds, time.clock.beat, time.tempo.bpm as f64, true);
                let write_index = 1 - node.current;
                let me = *id;
                let picture = |n: crate::world::NodeRef| {
                    (n != me).then(|| nodes.get(&n)).flatten().filter(|g| g.pipeline.is_some()).map(|g| &g.textures[g.current])
                };
                let moment = world::Moment {
                    seconds: time.clock.seconds,
                    beat: time.clock.beat,
                    beats_per_bar: time.tempo.beats_per_bar,
                    picture: &picture,
                    smoke: *id as u64,
                    step_smoke: true,
                    project_dir: scene.project_dir.as_deref(),
                };
                let plans = self.world.borrow_mut().encode(
                    &self.device,
                    &self.queue,
                    encoder,
                    *id as u64,
                    &w,
                    &w.eye_at(time.clock.beat, time.tempo.beats_per_bar),
                    &node.textures[write_index],
                    node.size,
                    NODE_FORMAT,
                    &moment,
                );
                if !plans.is_empty() {
                    self.led_plans.borrow_mut().push((*id, plans));
                }
                let node = nodes.get_mut(id).unwrap();
                node.current = write_index;
                node.skipped_dt = 0.0;
                if scene.transport.playing {
                    node.frame += 1;
                }
                rendered.insert(*id);
                continue;
            }
            let Some(pipeline) = &node.pipeline else { continue };

            let beat = time.clock.beat as f32;
            let globals = Globals {
                resolution: [res[0] as f32, res[1] as f32, 1.0],
                time: time.clock.seconds as f32,
                mouse: scene.mouse,
                time_delta: time.dt + node.skipped_dt,
                frame: node.frame,
                frame_rate: time.fps,
                bpm: time.tempo.bpm as f32,
                beat,
                bar: beat / time.tempo.beats_per_bar.max(1) as f32,
                video_resolution: node.video.as_ref().map_or([0.0; 2], |v| [v.2[0] as f32, v.2[1] as f32]),
            };
            self.queue.write_buffer(&node.uniforms, 0, bytemuck::bytes_of(&globals));
            if !node.params.is_empty() {
                let mut bytes = vec![0u8; node.param_buffer.size() as usize];
                for (decl, &offset) in node.params.iter().zip(&node.param_offsets) {
                    let value = scene.param_values.get(&decl.name).copied().unwrap_or_default();
                    let n = match decl.ty {
                        ParamType::Float => 1,
                        ParamType::Vec2 => 2,
                    };
                    bytes[offset..offset + 4 * n]
                        .copy_from_slice(bytemuck::cast_slice(&value[..n]));
                }
                self.queue.write_buffer(&node.param_buffer, 0, &bytes);
            }

            // `current` is this frame's output for producers that already ran and last
            // frame's for the rest (including this node itself, which writes the other
            // texture), so one lookup covers both cases.
            let inputs: Vec<&wgpu::TextureView> = desc
                .inputs
                .iter()
                .map(|input| {
                    input
                        .and_then(|src| nodes.get(&src))
                        .filter(|n| n.pipeline.is_some())
                        .map_or(&self.black, |n| &n.textures[n.current])
                })
                .collect();
            let write_index = 1 - node.current;

            let mut entries = vec![
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: node.uniforms.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ];
            entries.extend(inputs.iter().enumerate().map(|(i, view)| wgpu::BindGroupEntry {
                binding: 2 + i as u32,
                resource: wgpu::BindingResource::TextureView(view),
            }));
            entries.push(wgpu::BindGroupEntry {
                binding: AUDIO_BINDING,
                resource: wgpu::BindingResource::TextureView(&self.audio_view),
            });
            entries.push(wgpu::BindGroupEntry {
                binding: VIDEO_BINDING,
                resource: wgpu::BindingResource::TextureView(node.video.as_ref().map_or(&self.black, |v| &v.1)),
            });
            entries.push(wgpu::BindGroupEntry {
                binding: MASK_BINDING,
                resource: wgpu::BindingResource::TextureView(node.mask.as_ref().map_or(&self.black, |v| &v.1)),
            });
            entries.push(wgpu::BindGroupEntry {
                binding: PARAMS_BINDING,
                resource: node.param_buffer.as_entire_binding(),
            });
            let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("node"),
                layout: &self.node_layout,
                entries: &entries,
            });

            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("node"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &node.textures[write_index],
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    timestamp_writes: self.profiler.as_ref().and_then(|p| p.pass(*id)),
                    ..Default::default()
                });
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &bind_group, &[]);
                pass.draw(0..3, 0..1);
            }
            if let Some((pipeline, target)) = &node.outputs {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("outputs"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &target.view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &bind_group, &[]);
                pass.draw(0..3, 0..1);
            }

            let node = nodes.get_mut(id).unwrap();
            node.current = write_index;
            node.skipped_dt = 0.0;
            if scene.transport.playing {
                node.frame += 1;
            }
            rendered.insert(*id);
        }
        rendered
    }

    /// Uploads the newest frame from a node's `// @video` source, if it has a new one. With a
    /// `// @segment` line too, the frame goes to the segmentation and the node shows the
    /// frame its newest mask was made from, so `iVideo` and `iMask` stay in step. A node with
    /// a `// @segment` line and no `// @video` line segments what's wired into iChannel0
    /// (`input0`), read back from the GPU whenever its pipeline is ready for another frame.
    fn update_video(&self, id: NodeId, node: &mut NodeGpu, input0: Option<NodeId>, params: &[crate::graph::Param]) {
        let segment = node.segment_spec.as_ref().and_then(|s| {
            s.resolve(|name| params.iter().find(|p| p.kind == crate::graph::ControlKind::Text && p.name == name).map(|p| p.text.as_str()))
        });
        let (source, frame) = match (&node.video_spec, input0) {
            (Some(spec), _) => {
                let (frame, status) = self.video.borrow_mut().latest(spec);
                if let Some(status) = status {
                    self.video_status.borrow_mut().insert(id, status);
                }
                (crate::segment::Source::Video(spec.clone()), frame)
            }
            (None, Some(input)) if node.segment_spec.is_some() => {
                (crate::segment::Source::Input(input), self.segment_frames.borrow_mut().remove(&id))
            }
            (None, _) => {
                if node.segment_spec.is_some() {
                    node.mask = None;
                    self.segment_status.borrow_mut().insert(id, Err("wire a picture into iChannel0 (or add a // @video line)".into()));
                }
                return;
            }
        };
        let mut show = if node.video_spec.is_some() { frame.clone() } else { None };
        if node.segment_spec.is_some() && segment.is_none() {
            node.mask = None;
            self.segment_status.borrow_mut().insert(id, Err("no prompts: type some into its text control".into()));
        }
        if let Some(segment) = segment {
            let key = crate::segment::Key { source: source.clone(), spec: segment, kind: crate::segment::Kind::current() };
            let mut hub = self.segment.borrow_mut();
            let (aligned, status) = hub.update(id, &key, frame.as_ref());
            if let crate::segment::Source::Input(input) = source {
                let due = self.segment_last.borrow().get(&id).is_none_or(|r| std::time::Instant::now() >= r.next_read);
                if due && hub.wants_frame(&key) {
                    self.segment_wanted.borrow_mut().push((id, input));
                }
            }
            drop(hub);
            let failed = matches!(status, Some(Err(_)));
            if let Some(status) = status {
                self.segment_status.borrow_mut().insert(id, status);
            }
            match aligned {
                // A live pipeline: show its mask with the frame it came from. One that has
                // stalled or failed falls back to live video (and no mask once failed).
                Some(a) if !failed && a.at.elapsed() < std::time::Duration::from_millis(500) => {
                    if a.video.is_some() {
                        show = a.video.clone();
                    }
                    let m = &a.mask;
                    upload_rgba8(&self.device, &self.queue, &mut node.mask, wgpu::TextureFormat::Rgba8Unorm, m.width, m.height, &m.rgba, m.seq);
                }
                _ if failed => node.mask = None,
                _ => {}
            }
        }
        let Some(f) = show else { return };
        upload_rgba8(&self.device, &self.queue, &mut node.video, wgpu::TextureFormat::Bgra8Unorm, f.width, f.height, &f.bgra, f.seq);
    }

    fn write_audio(&self, bytes: &[u8]) {
        if bytes.len() != 2 * AUDIO_TEXTURE_WIDTH as usize {
            return;
        }
        self.queue.write_texture(
            self.audio.as_image_copy(),
            bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(AUDIO_TEXTURE_WIDTH),
                rows_per_image: None,
            },
            wgpu::Extent3d { width: AUDIO_TEXTURE_WIDTH, height: 2, depth_or_array_layers: 1 },
        );
    }

    /// Downsamples the drawn nodes into preview and view targets and reads them back.
    fn render_views(
        &mut self,
        scene: &Scene,
        res: [u32; 2],
        rendered: HashSet<NodeId>,
        mut encoder: wgpu::CommandEncoder,
        compiled: Vec<(NodeId, u64, Result<(), String>)>,
        fps: f32,
    ) -> Frame {

        // 2. Downsample into display targets and queue their readback.
        let preview_size = fit(res, [scene.preview_width, scene.preview_width], false);
        let mut previews = Vec::new();
        let wanted = |id: &NodeId| scene.preview_nodes.as_ref().is_none_or(|p| p.contains(id));
        for id in rendered.iter().filter(|id| wanted(id)) {
            let target = ensure_target(&self.device, self.previews.entry(*id), preview_size);
            target.flip();
            let source = &self.nodes[id].textures[self.nodes[id].current];
            let ts = self.profiler.as_ref().and_then(|p| p.pass(gpu_profile::PREVIEW_BLITS));
            blit(&self.device, &mut encoder, &self.blit_pipeline, &self.blit_layout, &self.sampler, source, target, ts);
            previews.push((*id, target.readback()));
        }
        self.views.retain(|slot, _| scene.views.contains_key(slot));
        self.world_views.retain(|slot, _| scene.views.get(slot).is_some_and(|r| r.eye.is_some()));
        let mut views = Vec::new();
        for (slot, req) in &scene.views {
            let Some(node) = self.nodes.get(&req.node).filter(|_| rendered.contains(&req.node))
            else {
                continue;
            };
            // Never read back more pixels than the node actually has.
            let size = fit(res, req.max_size, req.cover);
            let size = if size[0] > res[0] { res } else { size };
            let world = req.eye.zip(scene.nodes.iter().find(|n| n.id == req.node).and_then(|n| n.world.as_ref()));
            let source = match world {
                Some((eye, desc)) => {
                    if self.world_views.get(slot).is_none_or(|e| e.1 != size) {
                        let texture = self.node_texture(size);
                        self.world_views.insert(*slot, (texture, size));
                    }
                    let clock = self.clock_now;
                    let mut w = desc.resolve(&scene.param_values);
                    // What the node's render had its light scripts set this frame.
                    self.light_scripts.borrow_mut().apply(req.node as u64, &mut w, clock.0, clock.1, scene.transport.tempo.bpm as f64, false);
                    let nodes = &self.nodes;
                    let picture = |n: crate::world::NodeRef| nodes.get(&n).filter(|g| g.pipeline.is_some()).map(|g| &g.textures[g.current]);
                    // The node's own smoke, as its render left it this frame.
                    let moment = world::Moment { seconds: clock.0, beat: clock.1, beats_per_bar: scene.transport.tempo.beats_per_bar, picture: &picture, smoke: req.node as u64, step_smoke: false, project_dir: scene.project_dir.as_deref() };
                    self.world.borrow_mut().encode(&self.device, &self.queue, &mut encoder, view_key(*slot), &w, &eye, &self.world_views[slot].0, size, NODE_FORMAT, &moment);
                    &self.world_views[slot].0
                }
                None => &node.textures[node.current],
            };
            let target = ensure_target(&self.device, self.views.entry(*slot), size);
            target.flip();
            let ts = self.profiler.as_ref().and_then(|p| p.pass(gpu_profile::VIEW_BLITS));
            blit(&self.device, &mut encoder, &self.blit_pipeline, &self.blit_layout, &self.sampler, source, target, ts);
            views.push((*slot, target.readback()));
        }

        // Pictures wired into segmenting nodes, shrunk to what the pipeline works at.
        let wanted_segments = std::mem::take(&mut *self.segment_wanted.borrow_mut());
        self.segment_targets.retain(|id, _| wanted_segments.iter().any(|(n, _)| n == id) || self.nodes.contains_key(id));
        let mut segments = Vec::new();
        for (id, input) in wanted_segments {
            let Some(source) = self.nodes.get(&input) else { continue };
            let size = fit(res, [crate::segment::FRAME_WIDTH, crate::segment::FRAME_WIDTH], false);
            let target = ensure_target(&self.device, self.segment_targets.entry(id), size);
            target.flip();
            blit(&self.device, &mut encoder, &self.blit_pipeline, &self.blit_layout, &self.sampler, &source.textures[source.current], target, None);
            segments.push((id, target.readback()));
        }

        // Patched LED strips coloured from nodes: their World node's light texture, read back
        // with the rest.
        let mut leds = Vec::new();
        let mut dmx = Vec::new();
        for (id, all) in self.led_plans.get_mut().drain(..) {
            dmx.extend(all.dmx);
            let plans = all.strips;
            let needs = plans.iter().any(|p| matches!(p.colors, world::StripSource::Texture { .. }));
            let readback = needs
                .then(|| {
                    let world = self.world.borrow();
                    let (texture, _) = world.light_texture(id as u64)?;
                    let width = texture.width();
                    let padded_row = (width * 8).div_ceil(256) * 256;
                    let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("led readback"),
                        size: padded_row as u64,
                        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                        mapped_at_creation: false,
                    });
                    encoder.copy_texture_to_buffer(
                        texture.as_image_copy(),
                        wgpu::TexelCopyBufferInfo {
                            buffer: &buffer,
                            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded_row), rows_per_image: Some(1) },
                        },
                        wgpu::Extent3d { width, height: 1, depth_or_array_layers: 1 },
                    );
                    Some(Readback { buffer, size: [width, 1], padded_row, bpp: 8 })
                })
                .flatten();
            leds.push((plans, readback));
        }

        let mut nodes = std::mem::take(&mut self.nodes);
        let mut probe_targets = std::mem::take(&mut self.probe_targets);
        let measured = self.encode_measurements(&mut nodes, scene, &rendered, &mut probe_targets, &mut encoder, true);
        self.nodes = nodes;
        self.probe_targets = probe_targets;

        if let Some(p) = &self.profiler {
            p.resolve(&mut encoder);
        }
        let submission = self.queue.submit([encoder.finish()]);
        if let Some(p) = &mut self.profiler {
            p.collect(&self.device);
        }
        for r in previews
            .iter()
            .map(|(_, r)| r)
            .chain(views.iter().map(|(_, r)| r))
            .chain(measured.all())
            .chain(segments.iter().map(|(_, r)| r))
            .chain(leds.iter().filter_map(|(_, r)| r.as_ref()))
        {
            r.buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        }

        // 3. Read back the previous frame. The GPU works through this frame meanwhile, so it
        //    never idles waiting for the copy-out.
        let previous = self.in_flight.replace(InFlight { submission, previews, views, measured, segments, leds, dmx });
        let (preview_images, view_images) = match previous {
            Some(done) => {
                let _ = self.device.poll(wgpu::PollType::Wait {
                    submission_index: Some(done.submission),
                    timeout: None,
                });
                let (images, outputs) = done.measured.read();
                self.probes.ingest(&scene.modulators, &images, &outputs);
                // The real lights get what was drawn.
                let mut strips = Vec::new();
                for (plans, readback) in done.leds {
                    let texels: Vec<[f32; 3]> = readback
                        .map(|r| {
                            r.bytes()
                                .chunks_exact(8)
                                .map(|t| [0, 2, 4].map(|i| half::f16::from_le_bytes([t[i], t[i + 1]]).to_f32()))
                                .collect()
                        })
                        .unwrap_or_default();
                    for plan in plans {
                        let pixels: Vec<[f32; 3]> = match &plan.colors {
                            world::StripSource::Cpu(c) => c.clone(),
                            world::StripSource::Texture { start, count } => {
                                (*start..start + count).map(|i| texels.get(i as usize).copied().unwrap_or_default()).collect()
                            }
                        };
                        let pixels = pixels.into_iter().map(|c| c.map(|v| v * plan.level)).collect();
                        strips.push(crate::lights::StripFrame { output: plan.output, patch: plan.patch, pixels });
                    }
                }
                if !strips.is_empty() || !done.dmx.is_empty() {
                    self.lights.send(strips, done.dmx, scene.lights_blackout);
                }
                for (id, r) in &done.segments {
                    // A picture that hasn't changed isn't copied out (reading mapped memory
                    // is slow) and goes to the pipeline only once a second, to keep its mask
                    // and status fresh; it's looked at again in a quarter of a second.
                    let now = std::time::Instant::now();
                    let print = r.fingerprint();
                    let mut last = self.segment_last.borrow_mut();
                    let read = last.entry(*id).or_insert(SegmentRead { print: !print, sent: now, next_read: now });
                    if read.print == print && read.sent.elapsed() < std::time::Duration::from_secs(1) {
                        r.buffer.unmap();
                        read.next_read = now + std::time::Duration::from_millis(250);
                        continue;
                    }
                    *read = SegmentRead { print, sent: now, next_read: now };
                    drop(last);
                    // Read back top row first; frames are stored bottom row first.
                    let [w, h] = r.size;
                    let top_down = r.bytes();
                    let row = w as usize * 4;
                    let mut bgra = Vec::with_capacity(top_down.len());
                    for line in top_down.chunks_exact(row).rev() {
                        bgra.extend_from_slice(line);
                    }
                    self.segment_seq += 1;
                    let frame = crate::video::Frame { width: w, height: h, bgra, seq: self.segment_seq };
                    self.segment_frames.borrow_mut().insert(*id, Arc::new(frame));
                }
                (
                    done.previews.into_iter().map(|(id, r)| (id, r.image())).collect(),
                    done.views.into_iter().map(|(slot, r)| (slot, r.image())).collect(),
                )
            }
            None => (HashMap::new(), HashMap::new()),
        };

        Frame {
            previews: preview_images,
            views: view_images,
            compiled,
            fps,
            gpu_name: self.gpu_name.clone(),
            clock: Clock::default(),
            param_values: HashMap::new(),
            mod_outputs: HashMap::new(),
            probe_levels: HashMap::new(),
            work_ms: 0.0,
            video_status: HashMap::new(),
            segment_status: HashMap::new(),
        }
    }

    /// Encodes the probes' downsamples and shader-output copies for nodes drawn this frame.
    /// `flip` swaps staging buffers first (live rendering, where the last frame's may still
    /// be waiting to be read).
    fn encode_measurements(
        &self,
        nodes: &mut HashMap<NodeId, NodeGpu>,
        scene: &Scene,
        rendered: &HashSet<NodeId>,
        targets: &mut HashMap<NodeId, Target>,
        encoder: &mut wgpu::CommandEncoder,
        flip: bool,
    ) -> Measured {
        let (images, outputs) = probe::wanted(&scene.modulators);
        targets.retain(|id, _| images.contains(id));
        let mut measured = Measured::default();
        for id in images.iter().filter(|id| rendered.contains(id)) {
            let Some(node) = nodes.get(id) else { continue };
            let target = ensure_target(&self.device, targets.entry(*id), probe::PROBE_SIZE);
            if flip {
                target.flip();
            }
            blit(&self.device, encoder, &self.probe_pipeline, &self.blit_layout, &self.sampler, &node.textures[node.current], target, None);
            measured.images.push((*id, target.readback()));
        }
        for id in outputs.iter().filter(|id| rendered.contains(id)) {
            let Some((_, target)) = nodes.get_mut(id).and_then(|n| n.outputs.as_mut()) else { continue };
            if flip {
                target.flip();
            }
            copy_out(encoder, target);
            measured.outputs.push((*id, target.readback()));
        }
        measured
    }
}

/// `roots` and every node they read from, transitively (including feedback edges).
fn upstream(scene: &Scene, roots: &[NodeId]) -> HashSet<NodeId> {
    let inputs: HashMap<NodeId, &[Option<NodeId>; MAX_INPUTS]> =
        scene.nodes.iter().map(|n| (n.id, &n.inputs)).collect();
    let mut seen = HashSet::new();
    let mut stack = roots.to_vec();
    let sources: HashMap<NodeId, Vec<NodeId>> =
        scene.nodes.iter().filter_map(|n| n.world.as_ref().map(|w| (n.id, w.world.sources()))).collect();
    while let Some(id) = stack.pop() {
        if seen.insert(id) {
            if let Some(ins) = inputs.get(&id) {
                stack.extend(ins.iter().flatten());
            }
            if let Some(s) = sources.get(&id) {
                stack.extend(s.iter().copied());
            }
        }
    }
    seen
}

/// Size with the aspect ratio of `res` that fits inside (or covers) `bounds`.
fn fit(res: [u32; 2], bounds: [u32; 2], cover: bool) -> [u32; 2] {
    let sx = bounds[0] as f32 / res[0] as f32;
    let sy = bounds[1] as f32 / res[1] as f32;
    let scale = if cover { sx.max(sy) } else { sx.min(sy) };
    [
        ((res[0] as f32 * scale) as u32).max(1),
        ((res[1] as f32 * scale) as u32).max(1),
    ]
}

fn ensure_target<'a, K>(
    device: &wgpu::Device,
    entry: std::collections::hash_map::Entry<'a, K, Target>,
    size: [u32; 2],
) -> &'a mut Target {
    ensure_target_fmt(device, entry, size, VIEW_FORMAT)
}

fn ensure_target_fmt<'a, K>(
    device: &wgpu::Device,
    entry: std::collections::hash_map::Entry<'a, K, Target>,
    size: [u32; 2],
    format: wgpu::TextureFormat,
) -> &'a mut Target {
    use std::collections::hash_map::Entry;
    let create = || new_target(device, size, format);
    match entry {
        Entry::Occupied(mut e) => {
            if e.get().size != size {
                e.insert(create());
            }
            e.into_mut()
        }
        Entry::Vacant(e) => e.insert(create()),
    }
}

/// A render target of `format` with two staging buffers for readback.
/// Uploads a 4-byte-per-pixel frame (video BGRA, masks RGBA) into `slot` (texture, view,
/// size, frame number), making the texture when the size changes and skipping a frame it
/// already holds.
#[allow(clippy::too_many_arguments)]
fn upload_rgba8(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    slot: &mut Option<(wgpu::Texture, wgpu::TextureView, [u32; 2], u64)>,
    format: wgpu::TextureFormat,
    width: u32,
    height: u32,
    data: &[u8],
    seq: u64,
) {
    if slot.as_ref().is_some_and(|v| v.3 == seq) {
        return;
    }
    let size = [width, height];
    if slot.as_ref().is_none_or(|v| v.2 != size) {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("video"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            // Not sRGB: like node textures, values go to the screen as they are.
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        *slot = Some((texture, view, size, 0));
    }
    let v = slot.as_mut().unwrap();
    queue.write_texture(
        v.0.as_image_copy(),
        data,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(width * 4), rows_per_image: None },
        wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
    );
    v.3 = seq;
}

fn new_target(device: &wgpu::Device, size: [u32; 2], format: wgpu::TextureFormat) -> Target {
    let bpp = format.block_copy_size(None).unwrap_or(4);
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("view"),
        size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let padded_row = (size[0] * bpp).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let staging = || {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: (padded_row * size[1]) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    };
    Target {
        view: texture.create_view(&Default::default()),
        texture,
        buffer: staging(),
        spare: staging(),
        size,
        padded_row,
        bpp,
    }
}

fn blit(
    device: &wgpu::Device,
    encoder: &mut wgpu::CommandEncoder,
    pipeline: &wgpu::RenderPipeline,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    source: &wgpu::TextureView,
    target: &Target,
    timestamp_writes: Option<wgpu::RenderPassTimestampWrites<'_>>,
) {
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("blit"),
        layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::Sampler(sampler) },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(source) },
        ],
    });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("blit"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target.view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            timestamp_writes,
            ..Default::default()
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &bind_group, &[]);
        pass.draw(0..3, 0..1);
    }
    copy_out(encoder, target);
}

/// Copies a target's texture into its current staging buffer.
fn copy_out(encoder: &mut wgpu::CommandEncoder, target: &Target) {
    encoder.copy_texture_to_buffer(
        target.texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &target.buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(target.padded_row),
                rows_per_image: None,
            },
        },
        wgpu::Extent3d { width: target.size[0], height: target.size[1], depth_or_array_layers: 1 },
    );
}

impl Readback {
    fn image(self) -> Arc<RenderImage> {
        let [w, h] = self.size;
        let buffer = image::RgbaImage::from_raw(w, h, self.bytes()).expect("buffer size matches");
        Arc::new(RenderImage::new(smallvec![image::Frame::new(buffer)]))
    }

    /// A cheap fingerprint of the mapped buffer (a few thousand bytes spread over it), to
    /// notice a picture that hasn't changed without copying it all out. Leaves it mapped.
    fn fingerprint(&self) -> u64 {
        let mapped = self.buffer.slice(..).get_mapped_range().expect("buffer was mapped");
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        // A prime stride, so it doesn't line up with rows or pixels.
        for b in mapped.iter().step_by(509) {
            h = (h ^ *b as u64).wrapping_mul(0x0100_0000_01b3);
        }
        h
    }

    /// Tightly packed BGRA rows of the mapped buffer, top row first; unmaps it.
    fn bytes(&self) -> Vec<u8> {
        let [w, h] = self.size;
        let row = (w * self.bpp) as usize;
        let mut pixels = Vec::with_capacity(row * h as usize);
        {
            let mapped = self.buffer.slice(..).get_mapped_range().expect("buffer was mapped");
            if row == self.padded_row as usize {
                pixels.extend_from_slice(&mapped[..row * h as usize]);
            } else {
                for y in 0..h as usize {
                    let start = y * self.padded_row as usize;
                    pixels.extend_from_slice(&mapped[start..start + row]);
                }
            }
        }
        self.buffer.unmap();
        pixels
    }
}

/// Bytes of a target whose current buffer has been mapped (one-off readbacks).
fn read_bytes(target: &Target) -> Vec<u8> {
    target.readback().bytes()
}

/// One oversized triangle covering the viewport; `uv` has (0,0) at the top-left.
const FULLSCREEN_WGSL: &str = r#"
struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> VsOut {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var out: VsOut;
    out.pos = vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
    out.uv = vec2<f32>(p.x, 1.0 - p.y);
    return out;
}
"#;

/// Node textures are stored Shadertoy-style (row 0 = bottom, so `fragCoord` and `texture()`
/// agree); flip once here so displayed images are upright.
const BLIT_WGSL: &str = r#"
@group(0) @binding(0) var samp: sampler;
@group(0) @binding(1) var src: texture_2d<f32>;

@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let c = textureSample(src, samp, vec2<f32>(uv.x, 1.0 - uv.y));
    return vec4<f32>(clamp(c.rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
"#;

#[cfg(test)]
mod preset_checks {
    use super::*;
    use crate::graph::Graph;

    fn preset(name: &str) -> String {
        crate::library::builtin().into_iter().find(|p| p.name == name).unwrap().source
    }

    /// Renders `source` fed into preset `name` (wired into itself if it asks) for `frames`
    /// frames and returns its last picture as RGBA bytes, `w` by `h`.
    fn run(source: &str, name: &str, frames: usize) -> (Vec<[u8; 4]>, usize, usize) {
        let mut g = Graph { resolution: [256, 144], ..Default::default() };
        let src = g.add_node("src", [0.0, 0.0], source);
        let fx = g.add_node("fx", [0.0, 0.0], &preset(name));
        g.connect(src, fx, 0);
        g.connect(fx, fx, 1);
        let scene = Scene {
            nodes: g.nodes.iter().map(|n| NodeDesc { id: n.id, source: n.source.clone(), rev: 1, inputs: n.inputs, params: Arc::from([]), world: None }).collect(),
            order: g.render_order(),
            resolution: g.resolution,
            preview_width: 8,
            views: HashMap::from([(ViewSlot::Background, ViewRequest { node: fx, max_size: [256, 144], cover: false, eye: None })]),
            transport: TransportState { playing: true, ..Default::default() },
            ..Default::default()
        };
        let handle = spawn(scene);
        let mut last = None;
        for _ in 0..frames {
            let f = handle.frames.recv().unwrap();
            if let Some(img) = f.views.get(&ViewSlot::Background) {
                last = Some(img.clone());
            }
        }
        let img = last.expect("a background picture");
        let size = img.size(0);
        let (w, h) = (size.width.0 as usize, size.height.0 as usize);
        let bytes = img.as_bytes(0).unwrap();
        // BGRA in.
        let px = bytes.chunks(4).map(|c| [c[2], c[1], c[0], c[3]]).collect();
        (px, w, h)
    }

    /// A soft blob (good texture for flow) moving `vx`, `vy` pixels per frame.
    fn moving_blob(vx: f32, vy: f32) -> String {
        format!(
            "void mainImage(out vec4 fragColor, in vec2 fragCoord) {{
                vec2 c = vec2(100.0, 72.0) + vec2({vx:.1}, {vy:.1}) * float(iFrame);
                vec2 d = fragCoord - c;
                float v = exp(-dot(d, d) / (2.0 * 14.0 * 14.0));
                fragColor = vec4(vec3(v), 1.0);
            }}"
        )
    }

    /// The average red and green of Optical Flow's output (minus 0.5) where it sees motion.
    fn flow_near_blob(vx: f32, vy: f32) -> (f32, f32) {
        let (px, _, _) = run(&moving_blob(vx, vy), "Optical Flow", 30);
        let (mut r, mut g, mut n) = (0.0, 0.0, 0.0);
        for p in &px {
            let (pr, pg) = (p[0] as f32 / 255.0 - 0.5, p[1] as f32 / 255.0 - 0.5);
            if pr.abs() + pg.abs() > 0.01 {
                r += pr;
                g += pg;
                n += 1.0;
            }
        }
        assert!(n > 50.0, "saw motion ({n} pixels)");
        (r / n, g / n)
    }

    #[test]
    fn optical_flow_points_where_the_picture_moves() {
        let (rx, gx) = flow_near_blob(1.5, 0.0);
        println!("moving right: r {rx:.3} g {gx:.3}");
        // 1.5 px/frame at SCALE 0.02 is 0.03.
        assert!((rx - 0.03).abs() < 0.008 && gx.abs() < 0.005, "right: r {rx} g {gx}");
        let (ry, gy) = flow_near_blob(0.0, -1.5);
        println!("moving down: r {ry:.3} g {gy:.3}");
        assert!((gy + 0.03).abs() < 0.008 && ry.abs() < 0.005, "down: r {ry} g {gy}");
    }

    #[test]
    fn pixel_sort_puts_runs_in_order() {
        // Bright and dark stripes in a mid-grey band: sorted, each row's band should go dark
        // to bright left to right.
        let src = "void mainImage(out vec4 fragColor, in vec2 fragCoord) {
            float v = 0.3 + 0.6 * fract(sin(floor(fragCoord.x) * 12.9898) * 43758.5453);
            fragColor = vec4(vec3(v), 1.0);
        }";
        let (px, w, h) = run(src, "Pixel Sort", 90);
        let y = h / 2;
        let row: Vec<u8> = (0..w).map(|x| px[y * w + x][0]).collect();
        let descents = row.windows(2).filter(|p| p[1] + 2 < p[0]).count();
        assert!(row[w - 1] > row[0] + 60, "dark to bright, not flat: {} .. {}", row[0], row[w - 1]);
        println!("descents in the middle row: {descents} of {}", w - 1);
        // 90 frames x 8 steps sorts a 256-pixel row completely.
        assert!(descents < 5, "row not sorted: {row:?}");
    }
}

#[cfg(test)]
mod world_checks {
    use super::*;
    use crate::graph::Graph;
    use crate::world::World;

    fn scene_of(g: &Graph, views: HashMap<ViewSlot, ViewRequest>) -> Scene {
        Scene {
            nodes: g
                .nodes
                .iter()
                .map(|n| NodeDesc {
                    id: n.id,
                    source: n.source.clone(),
                    rev: 1,
                    inputs: n.inputs,
                    params: Arc::from([]),
                    world: n.world.as_ref().map(|w| crate::world::WorldDesc { world: Arc::new(w.clone()), bound: Arc::from([]) }),
                })
                .collect(),
            order: g.render_order(),
            resolution: g.resolution,
            preview_width: 8,
            views,
            transport: TransportState { playing: true, ..Default::default() },
            ..Default::default()
        }
    }

    /// The last picture of `slot` after `frames` frames, as RGBA rows (top first), and each
    /// frame's render work.
    fn picture(scene: Scene, slot: ViewSlot, frames: usize) -> (Vec<[u8; 4]>, usize, usize, Vec<f32>) {
        let handle = spawn(scene);
        let (mut last, mut work) = (None, Vec::new());
        for _ in 0..frames {
            let f = handle.frames.recv().unwrap();
            work.push(f.work_ms);
            if let Some(img) = f.views.get(&slot) {
                last = Some(img.clone());
            }
        }
        let img = last.expect("a picture");
        let size = img.size(0);
        let (w, h) = (size.width.0 as usize, size.height.0 as usize);
        let px = img.as_bytes(0).unwrap().chunks(4).map(|c| [c[2], c[1], c[0], c[3]]).collect();
        (px, w, h, work)
    }

    fn at(px: &[[u8; 4]], w: usize, h: usize, p: [f32; 2]) -> [u8; 4] {
        px[(p[1] as usize).min(h - 1) * w + (p[0] as usize).min(w - 1)]
    }

    #[test]
    fn a_world_node_draws_its_stage_from_the_active_camera() {
        let mut g = Graph { resolution: [480, 270], ..Default::default() };
        let world = World::starter();
        let id = g.add_world_node("world", [0.0; 2], world.clone());
        let views = HashMap::from([(ViewSlot::Background, ViewRequest { node: id, max_size: [480, 270], cover: false, eye: None })]);
        let (px, w, h, _) = picture(scene_of(&g, views), ViewSlot::Background, 20);
        let eye = world.eye();
        // The LED wall glows blue where the camera sees it.
        let led = world.objects.iter().find(|o| o.name == "led wall1").unwrap();
        let p = at(&px, w, h, eye.project(glam::Vec3::from(led.transform.position) + glam::Vec3::new(1.5, 1.0, 0.0), w as f32, h as f32).unwrap());
        assert!(p[2] > 150 && p[2] as u32 > p[0] as u32 + 60, "led wall: {p:?}");
        // The top corner: dark background (the rig's beams light the haze above the stage).
        let sky = px[2 * w + 2];
        assert!(sky[0] < 30 && sky[1] < 30 && sky[2] < 30, "background {sky:?}");
        // The ball, lit, is brighter than the background.
        let ball = world.objects.iter().find(|o| o.name == "ball1").unwrap();
        let p = at(&px, w, h, eye.project(glam::Vec3::from(ball.transform.position), w as f32, h as f32).unwrap());
        assert!(p.iter().take(3).map(|c| *c as u32).sum::<u32>() > 60, "ball {p:?}");
    }

    #[test]
    fn an_editor_view_draws_the_world_from_its_own_eye() {
        let mut g = Graph { resolution: [480, 270], ..Default::default() };
        let world = World::starter();
        let id = g.add_world_node("world", [0.0; 2], world.clone());
        // From high above the audience, looking down at the stage.
        let eye = crate::world::Orbit { target: glam::Vec3::new(0.0, 0.0, -1.0), yaw: 0.0, pitch: -80.0, distance: 14.0 }.eye();
        let views = HashMap::from([
            (ViewSlot::Pane, ViewRequest { node: id, max_size: [480, 270], cover: false, eye: Some(eye) }),
            (ViewSlot::Background, ViewRequest { node: id, max_size: [480, 270], cover: false, eye: None }),
        ]);
        let (top, w, h, _) = picture(scene_of(&g, views), ViewSlot::Pane, 20);
        // The ball, seen from above, is where this eye puts it, and lit.
        let ball = world.objects.iter().find(|o| o.name == "ball1").unwrap();
        let p = at(&top, w, h, eye.project(glam::Vec3::from(ball.transform.position) + glam::Vec3::Y * 0.4, w as f32, h as f32).unwrap());
        assert!(p.iter().take(3).map(|c| *c as u32).sum::<u32>() > 60, "ball from above {p:?}");
        // The middle of the picture is the dark stage top, not the blue LED wall the camera faces.
        let mid = top[h / 2 * w + w / 2];
        assert!(!(mid[2] > 150 && mid[2] as u32 > mid[0] as u32 + 60), "looking down, not at the wall: {mid:?}");
    }

    #[test]
    fn a_control_bound_to_a_property_moves_the_object_in_the_picture() {
        let mut g = Graph { resolution: [480, 270], ..Default::default() };
        let world = World::starter();
        let ball = world.objects.iter().find(|o| o.name == "ball1").unwrap().clone();
        let id = g.add_world_node("world", [0.0; 2], world.clone());
        // A control named `lift` holds the ball 2.5 m higher than it sits.
        let lift = g.add_param(crate::graph::ControlKind::Knob, crate::graph::Scope::All);
        let p = g.param_mut(lift).unwrap();
        (p.name, p.min, p.max, p.value) = ("lift".into(), 0.0, 5.0, [ball.transform.position[1] + 2.5, 0.0]);
        let views = HashMap::from([(ViewSlot::Background, ViewRequest { node: id, max_size: [480, 270], cover: false, eye: None })]);
        let mut scene = scene_of(&g, views);
        scene.params = g.params.clone().into();
        scene.nodes[0].world = Some(crate::world::WorldDesc {
            world: Arc::new(world.clone()),
            bound: vec![(ball.id, crate::world::Prop::Y, "lift".to_string())].into(),
        });
        let (px, w, h, _) = picture(scene, ViewSlot::Background, 20);
        let eye = world.eye();
        let sum = |p: [u8; 4]| p.iter().take(3).map(|c| *c as u32).sum::<u32>();
        let raised = glam::Vec3::from(ball.transform.position) + glam::Vec3::Y * 2.5;
        let up = at(&px, w, h, eye.project(raised, w as f32, h as f32).unwrap());
        let left = at(&px, w, h, eye.project(glam::Vec3::from(ball.transform.position), w as f32, h as f32).unwrap());
        // It's drawn where the control put it (in front of the LED wall), and gone from where it sat.
        assert!(sum(up) > 200 && !(up[2] > 150 && up[2] as u32 > up[0] as u32 + 60), "raised ball over the wall: {up:?}");
        assert!(sum(left) < sum(up), "where it sat: {left:?}");
    }

    /// A world on its own: one beam (or not) in haze, seen from the side.
    fn beam_world(haze: f32, dimmer: f32) -> World {
        let mut w = World::empty();
        w.haze = haze;
        w.ambient = [0.0; 3];
        w.background = [0.0; 3];
        let cam = w.camera.unwrap();
        w.object_mut(cam).unwrap().transform = crate::world::Transform { position: [0.0, 2.5, 10.0], ..Default::default() };
        let t = crate::world::Transform { position: [0.0, 5.0, 0.0], rotation: [0.0, -90.0, 0.0], ..Default::default() };
        w.add("head", t, crate::world::Kind::Fixture(crate::world::Fixture { dimmer, ..crate::world::Fixture::beam(12.0, [1.0, 1.0, 1.0]) }));
        w
    }

    fn render_world(g: &Graph, id: crate::graph::NodeId) -> (Vec<[u8; 4]>, usize, usize) {
        let views = HashMap::from([(ViewSlot::Background, ViewRequest { node: id, max_size: [480, 270], cover: false, eye: None })]);
        let (px, w, h, _) = picture(scene_of(g, views), ViewSlot::Background, 20);
        (px, w, h)
    }

    #[test]
    fn a_beam_shows_in_haze_and_not_without_it() {
        let lum = |p: [u8; 4]| p[0] as u32 + p[1] as u32 + p[2] as u32;
        let mut shots = Vec::new();
        for haze in [0.6, 0.0] {
            let mut g = Graph { resolution: [480, 270], ..Default::default() };
            let w = beam_world(haze, 1.0);
            let id = g.add_world_node("world", [0.0; 2], w.clone());
            let (px, wd, h) = render_world(&g, id);
            // Half way down the beam, in the air (nothing else is there).
            let mid = w.eye().project(glam::Vec3::new(0.0, 2.5, 0.0), wd as f32, h as f32).unwrap();
            let beside = w.eye().project(glam::Vec3::new(2.5, 2.5, 0.0), wd as f32, h as f32).unwrap();
            shots.push((lum(at(&px, wd, h, mid)), lum(at(&px, wd, h, beside))));
        }
        let ((hazy, hazy_beside), (clear, _)) = (shots[0], shots[1]);
        assert!(hazy > 60 && hazy > hazy_beside + 40, "the beam in haze: {hazy} vs beside it {hazy_beside}");
        assert!(clear < 10, "no haze, no beam in the air: {clear}");
    }

    #[test]
    fn lasers_and_node_coloured_leds_are_drawn() {
        let mut g = Graph { resolution: [480, 270], ..Default::default() };
        // A node that is all red: the strip's colours come from it.
        let red = g.add_node("red", [0.0; 2], "void mainImage(out vec4 c, in vec2 p) { c = vec4(1.0, 0.0, 0.0, 1.0); }");
        let mut w = beam_world(0.5, 0.0);
        let strip = crate::world::FixtureKind::Strip { length: 4.0, pixels: 16, colors: crate::world::StripColors::Node { node: red, from: [0.0, 0.5], to: [1.0, 0.5] } };
        w.add("strip", crate::world::Transform::at([0.0, 1.0, 0.0]), crate::world::Kind::Fixture(crate::world::Fixture { kind: strip, color: [0.0, 0.0, 1.0], dimmer: 1.0, strobe: 0.0, patch: None, gobo: None }));
        // A laser beam straight up, off to the left.
        let laser = crate::world::FixtureKind::Laser { pattern: crate::world::LaserPattern::Fan, beams: 1, spread: 0.0, speed: 0.0 };
        let t = crate::world::Transform { position: [-3.0, 0.5, 0.0], rotation: [0.0, 90.0, 0.0], ..Default::default() };
        w.add("laser", t, crate::world::Kind::Fixture(crate::world::Fixture { kind: laser, color: [0.0, 1.0, 0.0], dimmer: 1.0, strobe: 0.0, patch: None, gobo: None }));
        let id = g.add_world_node("world", [0.0; 2], w.clone());
        let (px, wd, h) = render_world(&g, id);
        let eye = w.eye();
        let led = at(&px, wd, h, eye.project(glam::Vec3::new(0.3, 1.0, 0.0), wd as f32, h as f32).unwrap());
        assert!(led[0] > 150 && led[2] < 60, "the strip shows the node's red, not its own blue: {led:?}");
        // The beam is about two pixels wide: the greenest pixel within a few either side.
        let c = eye.project(glam::Vec3::new(-3.0, 3.0, 0.0), wd as f32, h as f32).unwrap();
        let beam = (-4..=4).map(|dx| at(&px, wd, h, [c[0] + dx as f32, c[1]])).max_by_key(|p| p[1]).unwrap();
        assert!(beam[1] > 60 && beam[1] > beam[0] + 40, "the green laser: {beam:?}");
    }

    #[test]
    fn a_group_fans_its_members_out() {
        let mut w = World::empty();
        let ids: Vec<_> = (0..3).map(|_| w.add("head", crate::world::Transform::default(), crate::world::Kind::Fixture(crate::world::Fixture::beam(5.0, [1.0; 3])))).collect();
        w.add("g", crate::world::Transform::default(), crate::world::Kind::Group(crate::world::Group { members: ids.clone(), pan_spread: 40.0, dimmer: 0.5, chase: 1.0, chase_phase: 0.0, ..Default::default() }));
        w.apply_groups();
        let yaw = |i: usize| w.object(ids[i]).unwrap().transform.rotation[0];
        assert_eq!((yaw(0), yaw(1), yaw(2)), (-20.0, 0.0, 20.0));
        let dim = |i: usize| match &w.object(ids[i]).unwrap().kind { crate::world::Kind::Fixture(f) => f.dimmer, _ => 0.0 };
        // The chase's peak is on the first member; the others are dimmer.
        assert!((dim(0) - 0.5).abs() < 1e-5 && dim(1) < dim(0) && dim(2) < dim(0), "{} {} {}", dim(0), dim(1), dim(2));
    }

    #[test]
    fn smoke_from_a_fog_machine_shows_a_beam_in_clear_air() {
        let lum = |p: [u8; 4]| p[0] as u32 + p[1] as u32 + p[2] as u32;
        let mut seen = Vec::new();
        for fog_on in [true, false] {
            let mut g = Graph { resolution: [480, 270], ..Default::default() };
            // No haze: the beam only shows where smoke is.
            let mut w = beam_world(0.0, 1.0);
            let air = crate::world::Transform { position: [0.0, 2.5, 0.0], scale: [8.0, 5.0, 4.0], ..Default::default() };
            w.add("air", air, crate::world::Kind::Air(crate::world::Air::default()));
            // A fog machine blowing across the beam at its middle, toward +x.
            let t = crate::world::Transform { position: [-2.0, 2.5, 0.0], rotation: [-90.0, 0.0, 0.0], ..Default::default() };
            let output = if fog_on { 1.0 } else { 0.0 };
            w.add("fog", t, crate::world::Kind::Emitter(crate::world::Emitter { output, size: 0.5, ..crate::world::Emitter::new(crate::world::EmitterKind::Fog) }));
            let id = g.add_world_node("world", [0.0; 2], w.clone());
            let views = HashMap::from([(ViewSlot::Background, ViewRequest { node: id, max_size: [480, 270], cover: false, eye: None })]);
            // About two seconds of transport, for the jet to reach the beam.
            let (px, wd, h, _) = picture(scene_of(&g, views), ViewSlot::Background, 120);
            let mid = w.eye().project(glam::Vec3::new(0.0, 2.5, 0.0), wd as f32, h as f32).unwrap();
            seen.push(lum(at(&px, wd, h, mid)));
        }
        assert!(seen[0] > 30 && seen[0] > seen[1] + 20, "the beam in the smoke {} vs clear air {}", seen[0], seen[1]);
    }

    #[test]
    fn patched_strips_send_what_is_drawn_to_real_lights() {
        use crate::world::{Fixture, FixtureKind, Kind, LightOutput, Patch, Protocol, StripColors, Transform};
        let rx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_read_timeout(Some(std::time::Duration::from_secs(3))).unwrap();
        let mut g = Graph { resolution: [320, 180], ..Default::default() };
        let red = g.add_node("red", [0.0; 2], "void mainImage(out vec4 c, in vec2 p) { c = vec4(1.0, 0.0, 0.0, 1.0); }");
        let mut w = World::empty();
        let mut out = LightOutput::new(1, Protocol::RawUdp);
        out.address = rx.local_addr().unwrap().to_string();
        out.limit = 1.0;
        out.hdr = false;
        out.order = crate::world::ColorOrder::Rgb;
        w.outputs.push(out);
        // Strip 1: a gradient from green to blue, 4 pixels. Strip 2: the red node, 3 pixels.
        let gradient = FixtureKind::Strip { length: 1.0, pixels: 4, colors: StripColors::Gradient([0.0, 0.0, 1.0]) };
        let patch = |strip| Some(Patch { output: 1, strip, start: 0, reverse: false, head: None });
        w.add("a", Transform::default(), Kind::Fixture(Fixture { kind: gradient, color: [0.0, 1.0, 0.0], dimmer: 1.0, strobe: 0.0, patch: patch(1), gobo: None }));
        let from_node = FixtureKind::Strip { length: 1.0, pixels: 3, colors: StripColors::Node { node: red, from: [0.0, 0.5], to: [1.0, 0.5] } };
        w.add("b", Transform::default(), Kind::Fixture(Fixture { kind: from_node, color: [0.0, 0.0, 1.0], dimmer: 0.5, strobe: 0.0, patch: patch(2), gobo: None }));
        let id = g.add_world_node("world", [0.0; 2], w);
        let views = HashMap::from([(ViewSlot::Background, ViewRequest { node: id, max_size: [320, 180], cover: false, eye: None })]);
        let handle = spawn(scene_of(&g, views));
        let mut got: HashMap<u8, Vec<u8>> = HashMap::new();
        let mut buf = [0u8; 2048];
        let start = std::time::Instant::now();
        while got.len() < 2 || got.values().any(|b| b[3..].iter().all(|v| *v == 0)) {
            let _ = handle.frames.try_recv();
            if let Ok(n) = rx.recv(&mut buf) {
                got.insert(buf[0], buf[..n].to_vec());
            }
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "packets: {got:?}");
        }
        let a = &got[&1];
        assert_eq!(&a[..3], &[1, 0, 4]);
        assert_eq!(&a[3..7], &[31, 0, 255, 0], "green at the start");
        assert_eq!(&a[15..19], &[31, 0, 0, 255], "blue at the end");
        let b = &got[&2];
        assert_eq!(&b[..3], &[2, 0, 3]);
        // The node's red, at the strip's dimmer (0.5).
        assert!((b[4] as i32 - 128).abs() <= 2 && b[5] == 0 && b[6] == 0, "red from the node: {b:?}");
        // Dropping the renderer (the app closing) blacks them out.
        drop(handle);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let mut dark = std::collections::HashSet::new();
        while dark.len() < 2 && std::time::Instant::now() < deadline {
            if let Ok(n) = rx.recv(&mut buf) {
                if buf[3..n].iter().all(|v| *v == 0) {
                    dark.insert(buf[0]);
                }
            }
        }
        assert_eq!(dark.len(), 2, "both strips dark at the end");
    }

    #[test]
    fn a_gltf_model_is_drawn_where_it_is_placed() {
        let project = std::env::temp_dir().join(format!("feedback-model-project-{}", std::process::id()));
        let file = crate::model::tests::write_test_model(&std::env::temp_dir().join(format!("feedback-model-src-{}", std::process::id())));
        let rel = crate::model::import(&file, &project).unwrap();
        let mut w = World::empty();
        w.ambient = [0.6; 3];
        w.background = [0.0; 3];
        let cam = w.camera.unwrap();
        w.object_mut(cam).unwrap().transform = crate::world::Transform { position: [0.0, 1.0, 4.0], ..Default::default() };
        let mesh = crate::world::Mesh { model: Some(rel.to_string_lossy().into_owned()), ..crate::world::Mesh::new(crate::world::Shape::Box, [1.0, 1.0, 1.0]) };
        // The cube sits 1 m up in its own file; placed at the origin, its middle is at y = 1.
        w.add("cube", crate::world::Transform::default(), crate::world::Kind::Mesh(mesh));
        let mut g = Graph { resolution: [320, 180], ..Default::default() };
        let id = g.add_world_node("world", [0.0; 2], w.clone());
        let views = HashMap::from([(ViewSlot::Background, ViewRequest { node: id, max_size: [320, 180], cover: false, eye: None })]);
        let mut scene = scene_of(&g, views);
        scene.project_dir = Some(project.as_path().into());
        let (px, wd, h, _) = picture(scene, ViewSlot::Background, 20);
        let mid = at(&px, wd, h, w.eye().project(glam::Vec3::new(0.0, 1.0, 0.5), wd as f32, h as f32).unwrap());
        assert!(mid[0] > 80 && mid[1] < 20 && mid[2] < 20, "the red cube from the model: {mid:?}");
        let off = at(&px, wd, h, w.eye().project(glam::Vec3::new(1.5, 1.0, 0.0), wd as f32, h as f32).unwrap());
        assert!(off[0] < 10, "beside it, background: {off:?}");
        let _ = std::fs::remove_dir_all(&project);
    }

    #[test]
    fn a_gltf_model_is_drawn_with_its_texture() {
        let project = std::env::temp_dir().join(format!("feedback-texmodel-project-{}", std::process::id()));
        let file = crate::model::tests::write_textured_model(&std::env::temp_dir().join(format!("feedback-texmodel-src-{}", std::process::id())));
        let rel = crate::model::import(&file, &project).unwrap();
        let mut w = World::empty();
        w.ambient = [0.6; 3];
        w.background = [0.0; 3];
        let cam = w.camera.unwrap();
        w.object_mut(cam).unwrap().transform = crate::world::Transform { position: [0.0, 1.0, 4.0], ..Default::default() };
        let mesh = crate::world::Mesh { model: Some(rel.to_string_lossy().into_owned()), ..crate::world::Mesh::new(crate::world::Shape::Box, [1.0, 1.0, 1.0]) };
        w.add("cube", crate::world::Transform::default(), crate::world::Kind::Mesh(mesh));
        let mut g = Graph { resolution: [320, 180], ..Default::default() };
        let id = g.add_world_node("world", [0.0; 2], w.clone());
        let views = HashMap::from([(ViewSlot::Background, ViewRequest { node: id, max_size: [320, 180], cover: false, eye: None })]);
        let mut scene = scene_of(&g, views);
        scene.project_dir = Some(project.as_path().into());
        let (px, wd, h, _) = picture(scene, ViewSlot::Background, 20);
        let left = at(&px, wd, h, w.eye().project(glam::Vec3::new(-0.25, 1.0, 0.5), wd as f32, h as f32).unwrap());
        let right = at(&px, wd, h, w.eye().project(glam::Vec3::new(0.25, 1.0, 0.5), wd as f32, h as f32).unwrap());
        assert!(left[1] > 80 && left[0] < 20 && left[2] < 20, "green on the left: {left:?}");
        assert!(right[2] > 80 && right[0] < 20 && right[1] < 20, "blue on the right: {right:?}");
        let _ = std::fs::remove_dir_all(&project);
    }

    #[test]
    fn a_gobo_cuts_its_pattern_into_the_spot_on_the_floor() {
        use crate::world::{Gobo, GoboPattern, Kind, Mesh, Shape, Transform};
        let lum = |p: [u8; 4]| p[0] as u32 + p[1] as u32 + p[2] as u32;
        // Seen from above: the spot on the floor, 0.52 m across from a 12 degree head 5 m up.
        let shot = |gobo: Option<Gobo>, with_node: bool| {
            let mut g = Graph { resolution: [320, 320], ..Default::default() };
            let mut w = beam_world(0.0, 1.0);
            let cam = w.camera.unwrap();
            w.object_mut(cam).unwrap().transform = Transform { position: [0.0, 3.0, 0.0], rotation: [0.0, -90.0, 0.0], ..Default::default() };
            let head = w.objects.last().unwrap().id;
            w.add("floor", Transform { scale: [10.0, 1.0, 10.0], ..Default::default() }, Kind::Mesh(Mesh { color: [0.8; 3], ..Mesh::new(Shape::Plane, [0.8; 3]) }));
            let mut gobo = gobo;
            if with_node {
                // A black picture: no light gets through.
                let black = g.add_node("black", [0.0; 2], "void mainImage(out vec4 c, in vec2 p) { c = vec4(0.0, 0.0, 0.0, 1.0); }");
                gobo = Some(Gobo { pattern: GoboPattern::Node(black), spin: 0.0 });
            }
            if let Some(Kind::Fixture(f)) = w.object_mut(head).map(|o| &mut o.kind) {
                f.gobo = gobo;
            }
            let id = g.add_world_node("world", [0.0; 2], w.clone());
            let views = HashMap::from([(ViewSlot::Background, ViewRequest { node: id, max_size: [320, 320], cover: false, eye: None })]);
            let (px, wd, h, _) = picture(scene_of(&g, views), ViewSlot::Background, 20);
            let at_r = |r: f32| lum(at(&px, wd, h, w.eye().project(glam::Vec3::new(r, 0.0, 0.0), wd as f32, h as f32).unwrap()));
            (at_r(0.0), at_r(0.31))
        };
        let open = shot(None, false);
        let ring = shot(Some(Gobo { pattern: GoboPattern::Ring, spin: 0.0 }), false);
        let node = shot(None, true);
        assert!(open.0 > 60, "the open spot is lit in the middle: {open:?}");
        assert!(ring.0 < open.0 / 4, "the ring gobo darkens the middle: {ring:?} vs {open:?}");
        assert!(ring.1 > open.1 / 2, "and lets the ring through: {ring:?} vs {open:?}");
        assert!(node.0 < open.0 / 4 && node.1 < open.1 / 4, "a black node gobo blocks it: {node:?}");
    }

    #[test]
    fn something_in_a_beam_shadows_the_floor_and_cuts_the_beam() {
        use crate::world::{Kind, Mesh, Shape, Transform};
        let lum = |p: [u8; 4]| p[0] as u32 + p[1] as u32 + p[2] as u32;
        let shot = |blocked: bool| {
            let mut g = Graph { resolution: [480, 270], ..Default::default() };
            let mut w = beam_world(0.6, 1.0);
            w.add("floor", Transform { scale: [10.0, 1.0, 10.0], ..Default::default() }, Kind::Mesh(Mesh { color: [0.8; 3], ..Mesh::new(Shape::Plane, [0.8; 3]) }));
            if blocked {
                // A board across the beam halfway down, seen edge on.
                w.add("board", Transform { position: [0.0, 2.5, 0.0], scale: [1.0, 0.02, 1.0], ..Default::default() }, Kind::Mesh(Mesh { color: [0.0; 3], ..Mesh::new(Shape::Box, [0.0; 3]) }));
            }
            let id = g.add_world_node("world", [0.0; 2], w.clone());
            let (px, wd, h) = render_world(&g, id);
            let at_p = |p: glam::Vec3| lum(at(&px, wd, h, w.eye().project(p, wd as f32, h as f32).unwrap()));
            (at_p(glam::Vec3::new(0.0, 4.0, 0.0)), at_p(glam::Vec3::new(0.0, 1.2, 0.0)), at_p(glam::Vec3::new(0.0, 0.0, 0.1)))
        };
        let open = shot(false);
        let blocked = shot(true);
        assert!(open.1 > 20 && open.2 > 40, "the beam and its spot without the board: {open:?}");
        assert!(blocked.0 + 10 > open.0, "above the board the beam is as it was: {blocked:?} vs {open:?}");
        assert!(blocked.1 < open.1 / 3, "below it the beam is cut: {blocked:?} vs {open:?}");
        assert!(blocked.2 < open.2 / 3, "and the floor is in its shadow: {blocked:?} vs {open:?}");
    }

    #[test]
    fn a_point_light_glows_in_the_haze() {
        use crate::world::{Kind, Light, LightKind, Mesh, Shape, Transform};
        let lum = |p: [u8; 4]| p[0] as u32 + p[1] as u32 + p[2] as u32;
        let mut seen = Vec::new();
        for haze in [0.6, 0.0] {
            let mut g = Graph { resolution: [320, 180], ..Default::default() };
            let mut w = beam_world(haze, 0.0);
            // A dark wall behind, a light in front of it.
            w.add("wall", Transform { position: [0.0, 2.5, -3.0], scale: [12.0, 8.0, 0.1], ..Default::default() }, Kind::Mesh(Mesh { color: [0.02; 3], ..Mesh::new(Shape::Box, [0.02; 3]) }));
            w.add("bulb", Transform::at([0.0, 2.5, 0.0]), Kind::Light(Light { kind: LightKind::Point, color: [1.0; 3], intensity: 20.0, range: 10.0 }));
            let id = g.add_world_node("world", [0.0; 2], w.clone());
            let (px, wd, h) = render_world(&g, id);
            // Just beside the light, where the wall is barely lit.
            seen.push(lum(at(&px, wd, h, w.eye().project(glam::Vec3::new(0.4, 2.5, 0.0), wd as f32, h as f32).unwrap())));
        }
        assert!(seen[0] > seen[1] + 20, "the light's glow in the haze {} vs clear air {}", seen[0], seen[1]);
    }

    #[test]
    fn swirl_changes_how_the_smoke_moves_and_keeps_it() {
        let mut sums = Vec::new();
        let mut shots = Vec::new();
        for swirl in [0.0, 2.0] {
            let mut g = Graph { resolution: [320, 180], ..Default::default() };
            let mut w = beam_world(0.0, 1.0);
            w.ambient = [0.2; 3];
            let air = crate::world::Transform { position: [0.0, 2.5, 0.0], scale: [8.0, 5.0, 4.0], ..Default::default() };
            w.add("air", air, crate::world::Kind::Air(crate::world::Air { swirl, glow: 1.0, ..Default::default() }));
            let t = crate::world::Transform { position: [-2.0, 2.5, 0.0], rotation: [-90.0, 0.0, 0.0], ..Default::default() };
            w.add("fog", t, crate::world::Kind::Emitter(crate::world::Emitter { output: 1.0, size: 0.5, ..crate::world::Emitter::new(crate::world::EmitterKind::Fog) }));
            let id = g.add_world_node("world", [0.0; 2], w.clone());
            let views = HashMap::from([(ViewSlot::Background, ViewRequest { node: id, max_size: [320, 180], cover: false, eye: None })]);
            let (px, _, _, _) = picture(scene_of(&g, views), ViewSlot::Background, 120);
            sums.push(px.iter().map(|p| p[0] as u64 + p[1] as u64 + p[2] as u64).sum::<u64>());
            shots.push(px);
        }
        assert!(sums[1] > sums[0] / 2, "the smoke is still there with swirl: {sums:?}");
        // Where it is differs: pixel by pixel, not just in total.
        let moved = shots[0].iter().zip(&shots[1]).filter(|(a, b)| (0..3).any(|k| a[k].abs_diff(b[k]) > 6)).count();
        assert!(moved > shots[0].len() / 200, "and it moved differently: {moved} pixels of {}", shots[0].len());
    }

    /// A fog machine blowing across the view at mid height, toward +x, with `extra` added.
    fn fog_shot(fog_on: bool, swirl: f32, frames: usize, extra: impl Fn(&mut World)) -> (Vec<[u8; 4]>, usize, usize, World) {
        let mut g = Graph { resolution: [320, 180], ..Default::default() };
        let mut w = beam_world(0.0, 0.0);
        w.ambient = [0.1; 3];
        let air = crate::world::Transform { position: [0.0, 2.5, 0.0], scale: [8.0, 5.0, 4.0], ..Default::default() };
        w.add("air", air, crate::world::Kind::Air(crate::world::Air { swirl, ..Default::default() }));
        let t = crate::world::Transform { position: [-3.0, 2.5, 0.0], rotation: [-90.0, 0.0, 0.0], ..Default::default() };
        let output = if fog_on { 1.0 } else { 0.0 };
        w.add("fog", t, crate::world::Kind::Emitter(crate::world::Emitter { output, size: 0.5, ..crate::world::Emitter::new(crate::world::EmitterKind::Fog) }));
        extra(&mut w);
        let id = g.add_world_node("world", [0.0; 2], w.clone());
        let views = HashMap::from([(ViewSlot::Background, ViewRequest { node: id, max_size: [320, 180], cover: false, eye: None })]);
        let (px, wd, h, _) = picture(scene_of(&g, views), ViewSlot::Background, frames);
        (px, wd, h, w)
    }

    #[test]
    fn fog_hides_what_is_behind_it_and_not_what_is_in_front() {
        use crate::world::{Kind, Mesh, Shape, Transform};
        let lum = |p: [u8; 4]| p[0] as u32 + p[1] as u32 + p[2] as u32;
        // A bright panel behind the fog, and a grey post in front of it.
        let scene = |w: &mut World| {
            w.add("panel", Transform { position: [0.0, 2.5, -1.9], scale: [8.0, 4.0, 0.1], ..Default::default() }, Kind::Mesh(Mesh { emissive: 1.0, ..Mesh::new(Shape::Box, [0.6; 3]) }));
            w.add("post", Transform { position: [-1.0, 2.5, 3.0], scale: [0.4, 4.0, 0.4], ..Default::default() }, Kind::Mesh(Mesh { emissive: 1.0, ..Mesh::new(Shape::Box, [0.3; 3]) }));
        };
        let mut seen = Vec::new();
        for fog_on in [true, false] {
            let (px, wd, h, w) = fog_shot(fog_on, 0.4, 120, scene);
            let at_p = |p: glam::Vec3| lum(at(&px, wd, h, w.eye().project(p, wd as f32, h as f32).unwrap()));
            seen.push((at_p(glam::Vec3::new(0.5, 2.5, -1.85)), at_p(glam::Vec3::new(-1.0, 2.5, 3.2))));
        }
        let (fog, clear) = (seen[0], seen[1]);
        assert!(fog.0 + 30 < clear.0, "the panel is dimmed through the fog: {fog:?} vs {clear:?}");
        assert!(fog.1.abs_diff(clear.1) < 6, "the post in front of the fog is untouched: {fog:?} vs {clear:?}");
    }

    #[test]
    fn strong_swirl_keeps_the_smoke_for_a_long_run() {
        let lum = |p: [u8; 4]| p[0] as u32 + p[1] as u32 + p[2] as u32;
        let (px, wd, h, w) = fog_shot(true, 4.0, 600, |_| {});
        let near = w.eye().project(glam::Vec3::new(-1.5, 2.5, 0.0), wd as f32, h as f32).unwrap();
        let (clear, _, _, _) = fog_shot(false, 4.0, 60, |_| {});
        assert!(lum(at(&px, wd, h, near)) > lum(at(&clear, wd, h, near)) + 15, "smoke after 10 s of swirl: {:?} vs {:?}", at(&px, wd, h, near), at(&clear, wd, h, near));
    }

    #[test]
    fn smoke_glows_in_the_room_light_without_beams() {
        let lum = |p: [u8; 4]| p[0] as u32 + p[1] as u32 + p[2] as u32;
        let mut seen = Vec::new();
        for glow in [1.0, 0.0] {
            let mut g = Graph { resolution: [320, 180], ..Default::default() };
            let mut w = beam_world(0.0, 0.0);
            w.ambient = [0.2; 3];
            let air = crate::world::Transform { position: [0.0, 2.5, 0.0], scale: [8.0, 5.0, 4.0], ..Default::default() };
            w.add("air", air, crate::world::Kind::Air(crate::world::Air { glow, ..Default::default() }));
            let t = crate::world::Transform { position: [-2.0, 2.5, 0.0], rotation: [-90.0, 0.0, 0.0], ..Default::default() };
            w.add("fog", t, crate::world::Kind::Emitter(crate::world::Emitter { output: 1.0, size: 0.5, ..crate::world::Emitter::new(crate::world::EmitterKind::Fog) }));
            let id = g.add_world_node("world", [0.0; 2], w.clone());
            let views = HashMap::from([(ViewSlot::Background, ViewRequest { node: id, max_size: [320, 180], cover: false, eye: None })]);
            let (px, wd, h, _) = picture(scene_of(&g, views), ViewSlot::Background, 120);
            let mid = w.eye().project(glam::Vec3::new(-1.0, 2.5, 0.0), wd as f32, h as f32).unwrap();
            seen.push(lum(at(&px, wd, h, mid)));
        }
        assert!(seen[0] > seen[1] + 15, "the smoke in the room light {} vs no glow {}", seen[0], seen[1]);
    }

    /// Writes a project with the starter world feeding Glow, to try in the app:
    /// `WORLD_PROJECT=<dir> cargo test write_world_project -- --ignored`.
    #[test]
    #[ignore]
    fn write_world_project() {
        let dir = std::path::PathBuf::from(std::env::var("WORLD_PROJECT").expect("set WORLD_PROJECT"));
        let mut g = Graph { resolution: [1280, 720], ..Default::default() };
        let w = g.add_world_node("world", [40.0, 60.0], World::starter());
        let glow = crate::library::builtin().into_iter().find(|p| p.name == "Glow").unwrap();
        let fx = g.add_node("glow", [320.0, 60.0], &glow.source);
        g.connect(w, fx, 0);
        g.save(&dir).unwrap();
    }

    /// Renders `examples/light-show` (written to `LIGHT_SHOW_DIR`) to `LIGHT_SHOW_PNG`:
    /// the stage and after Glow, then the stage with its fog machine and hazer off.
    /// `LIGHT_SHOW_FRAMES` sets how long it runs first (60 a second; default 200).
    #[test]
    #[ignore]
    fn render_light_show() {
        let dir = std::path::PathBuf::from(std::env::var("LIGHT_SHOW_DIR").expect("set LIGHT_SHOW_DIR"));
        let frames: usize = std::env::var("LIGHT_SHOW_FRAMES").ok().and_then(|f| f.parse().ok()).unwrap_or(200);
        crate::examples::light_show::write_light_show_to(&dir);
        let mut g = crate::examples::light_show();
        // LIGHT_SHOW_SWIRL overrides the smoke's swirl.
        if let Some(swirl) = std::env::var("LIGHT_SHOW_SWIRL").ok().and_then(|v| v.parse::<f32>().ok()) {
            for o in g.nodes.iter_mut().filter_map(|n| n.world.as_mut()).flat_map(|w| w.objects.iter_mut()) {
                if let crate::world::Kind::Air(a) = &mut o.kind {
                    a.swirl = swirl;
                }
            }
        }
        let stage = g.nodes.iter().find(|n| n.world.is_some()).unwrap().id;
        let glow = g.nodes.iter().find(|n| n.name.starts_with("glow")).unwrap().id;
        let mut no_fog = g.clone();
        for o in no_fog.nodes.iter_mut().filter_map(|n| n.world.as_mut()).flat_map(|w| w.objects.iter_mut()) {
            if let crate::world::Kind::Emitter(e) = &mut o.kind {
                e.output = 0.0;
            }
        }
        for w in no_fog.nodes.iter_mut().filter_map(|n| n.world.as_mut()) {
            w.bindings.retain(|b| b.prop != crate::world::Prop::Output);
        }
        for (name, g, node) in [("stage", &g, stage), ("glow", &g, glow), ("nofog", &no_fog, stage)] {
            let views = HashMap::from([(ViewSlot::Background, ViewRequest { node, max_size: [1280, 720], cover: false, eye: None })]);
            let mut scene = scene_of(g, views);
            // As the app gives it: each node's controls, the world's bindings, the modulators.
            for (desc, n) in scene.nodes.iter_mut().zip(&g.nodes) {
                desc.params = g.params_for(n.id).map(|p| crate::shaders::ParamDecl { name: p.name.clone(), ty: p.kind.glsl_type() }).collect::<Vec<_>>().into();
                if let (Some(wd), Some(w)) = (desc.world.as_mut(), n.world.as_ref()) {
                    wd.bound = w.bindings.iter().filter_map(|b| g.param(b.param).map(|p| (b.object, b.prop, p.name.clone()))).collect::<Vec<_>>().into();
                }
            }
            scene.params = g.params.clone().into();
            scene.modulators = g.modulators.clone().into();
            scene.project_dir = Some(dir.as_path().into());
            let (px, w, h, _) = picture(scene, ViewSlot::Background, frames);
            let bytes: Vec<u8> = px.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect();
            let out = std::env::var("LIGHT_SHOW_PNG").expect("set LIGHT_SHOW_PNG").replace(".png", &format!("-{name}.png"));
            image::RgbaImage::from_raw(w as u32, h as u32, bytes).unwrap().save(out).unwrap();
        }
    }

    /// W1's gate: about 200 objects and 7 lights at 1080p; prints the frame's render work.
    /// `cargo test --release bench_world -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bench_world_200_objects_1080p() {
        let mut world = World::starter();
        for i in 0..190 {
            let shape = crate::world::Shape::ALL[i % 4];
            let t = crate::world::Transform::at([(i % 19) as f32 - 9.0, 0.5 + (i / 19) as f32 * 0.6, -1.0 - (i % 7) as f32 * 0.3]);
            world.add("thing", t, crate::world::Kind::Mesh(crate::world::Mesh::new(shape, [0.6, 0.5, 0.4])));
        }
        for i in 0..5 {
            let l = crate::world::Light { kind: crate::world::LightKind::Point, color: [1.0, 0.8, 0.6], intensity: 4.0, range: 10.0 };
            world.add("light", crate::world::Transform::at([i as f32 * 3.0 - 6.0, 4.0, 2.0]), crate::world::Kind::Light(l));
        }
        let meshes = world.objects.iter().filter(|o| matches!(o.kind, crate::world::Kind::Mesh(_))).count();
        // The whole stage, then without its smoke, then without its fixtures as well.
        let no_smoke = { let mut w = world.clone(); w.objects.retain(|o| !matches!(o.kind, crate::world::Kind::Air(_) | crate::world::Kind::Emitter(_))); w };
        let bare = { let mut w = no_smoke.clone(); w.objects.retain(|o| !matches!(o.kind, crate::world::Kind::Fixture(_) | crate::world::Kind::Group(_))); w };
        for (what, w) in [("everything", world), ("no smoke", no_smoke), ("no smoke or fixtures", bare)] {
            let mut g = Graph { resolution: [1920, 1080], ..Default::default() };
            let id = g.add_world_node("world", [0.0; 2], w);
            let views = HashMap::from([(ViewSlot::Background, ViewRequest { node: id, max_size: [1920, 1080], cover: false, eye: None })]);
            let (_, _, _, mut work) = picture(scene_of(&g, views), ViewSlot::Background, 240);
            let mut steady = work.split_off(60);
            steady.sort_by(f32::total_cmp);
            println!("{meshes} meshes at 1080p, {what}: render work median {:.2} ms, p95 {:.2} ms", steady[steady.len() / 2], steady[steady.len() * 95 / 100]);
        }
    }
}

#[cfg(test)]
mod bench {
    use super::*;
    use crate::graph::Graph;

    /// A heavy project: every built-in preset chained at 1080p, feedback presets wired into
    /// themselves, previews for every node and a full-window background view.
    /// Run with `cargo test --release bench_heavy -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_heavy_scene() {
        let mut g = Graph { resolution: [1920, 1080], ..Default::default() };
        let mut prev = None;
        for (i, p) in crate::library::builtin().iter().enumerate() {
            let id = g.add_node(&p.node_name(), [i as f32 * 10.0, 0.0], &p.source);
            if let (Some(from), true) = (prev, p.uses_input0()) {
                g.connect(from, id, 0);
            }
            if let Some(port) = p.self_input() {
                g.connect(id, id, port);
            }
            prev = Some(id);
        }
        let last = prev.unwrap();
        let scene = Scene {
            nodes: g
                .nodes
                .iter()
                .map(|n| NodeDesc { id: n.id, source: n.source.clone(), rev: 1, inputs: n.inputs, params: Arc::from([]), world: None })
                .collect(),
            order: g.render_order(),
            resolution: g.resolution,
            preview_width: std::env::var("BENCH_PREVIEW").ok().and_then(|v| v.parse().ok()).unwrap_or(312),
            views: HashMap::from([(
                ViewSlot::Background,
                ViewRequest { node: last, max_size: [2400, 1300], cover: true, eye: None },
            )]),
            transport: TransportState { playing: true, ..Default::default() },
            ..Default::default()
        };
        let handle = spawn(scene);
        let mut work = Vec::new();
        let start = Instant::now();
        let mut n = 0;
        let mut steady: Option<Instant> = None;
        let mut intervals = Vec::new();
        let mut last = Instant::now();
        while start.elapsed() < Duration::from_secs(7) {
            let frame = handle.frames.recv().unwrap();
            let now = Instant::now();
            n += 1;
            // Skip shader compilation and warm-up.
            if n == 60 {
                steady = Some(now);
                n = 0;
            } else if steady.is_some() {
                work.push(frame.work_ms);
                intervals.push((now - last).as_secs_f32() * 1000.0);
            }
            last = now;
        }
        intervals.sort_by(f32::total_cmp);
        let slow = intervals.iter().filter(|i| **i > 1000.0 / 55.0).count();
        work.sort_by(f32::total_cmp);
        let avg = work.iter().sum::<f32>() / work.len() as f32;
        let p95 = work[work.len() * 95 / 100];
        println!(
            "{} nodes @1080p: {:.1} fps steady, {slow}/{} frames over 18 ms, worst {:.1} ms; render-thread work avg {avg:.2} ms, p95 {p95:.2} ms",
            g.nodes.len(),
            n as f32 / steady.unwrap().elapsed().as_secs_f32(),
            intervals.len(),
            intervals.last().unwrap(),
        );
    }

    /// GPU cost of each built-in preset alone at 1080p.
    #[test]
    #[ignore]
    fn bench_presets() {
        for p in crate::library::builtin() {
            let mut g = Graph { resolution: [1920, 1080], ..Default::default() };
            let id = g.add_node("n", [0.0, 0.0], &p.source);
            if let Some(port) = p.self_input() {
                g.connect(id, id, port);
            }
            let scene = Scene {
                nodes: g.nodes.iter().map(|n| NodeDesc { id: n.id, source: n.source.clone(), rev: 1, inputs: n.inputs, params: Arc::from([]), world: None }).collect(),
                order: g.render_order(),
                resolution: g.resolution,
                preview_width: 8,
                transport: TransportState { playing: true, ..Default::default() },
                ..Default::default()
            };
            let handle = spawn(scene);
            let mut work = Vec::new();
            for i in 0..90 {
                let f = handle.frames.recv().unwrap();
                if i > 20 { work.push(f.work_ms); }
            }
            work.sort_by(f32::total_cmp);
            println!("{:>8.2} ms  {}", work[work.len() / 2], p.name);
        }
    }
}

#[cfg(test)]
mod heavy_project {
    /// Writes the benchmark graph as a project for trying in the app:
    /// `HEAVY_DIR=<dir> cargo test write_heavy_project -- --ignored`.
    #[test]
    #[ignore]
    fn write_heavy_project() {
        let dir = std::path::PathBuf::from(std::env::var("HEAVY_DIR").expect("set HEAVY_DIR"));
        let mut g = crate::graph::Graph { resolution: [1920, 1080], ..Default::default() };
        let mut prev = None;
        for (i, p) in crate::library::builtin().iter().enumerate() {
            let pos = [(i % 6) as f32 * 240.0, (i / 6) as f32 * 190.0];
            let id = g.add_node(&p.node_name(), pos, &p.source);
            if let (Some(from), true) = (prev, p.uses_input0()) {
                g.connect(from, id, 0);
            }
            if let Some(port) = p.self_input() {
                g.connect(id, id, port);
            }
            prev = Some(id);
        }
        g.save(&dir).unwrap();
    }
}
