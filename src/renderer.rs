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
pub use export::{Command, ExportEvent, ExportJob, ExportOutput, find_ffmpeg};

const NODE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// gpui's `RenderImage` is BGRA, so read back in that order and skip any swizzle.
const VIEW_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;
const TARGET_FPS: f64 = 60.0;
/// Must match `binding = 6` in the generated `FeedbackParams` block.
const PARAMS_BINDING: u32 = 6;
/// Must match `feedback_audio` in the shader prelude.
const AUDIO_BINDING: u32 = 7;
pub const AUDIO_TEXTURE_WIDTH: u32 = 512;

#[derive(Clone)]
pub struct NodeDesc {
    pub id: NodeId,
    pub source: Arc<String>,
    /// Changes whenever the source or the set of params visible to this node changes.
    pub rev: u64,
    pub inputs: [Option<NodeId>; MAX_INPUTS],
    pub params: Arc<[ParamDecl]>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum ViewSlot {
    Background,
    Pane,
}

#[derive(Clone, Copy)]
pub struct ViewRequest {
    pub node: NodeId,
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

/// What the UI wants rendered. Written by the UI, snapshotted by the render thread.
#[derive(Clone, Default)]
pub struct Scene {
    pub nodes: Vec<NodeDesc>,
    pub order: Vec<NodeId>,
    pub resolution: [u32; 2],
    pub preview_width: u32,
    pub views: HashMap<ViewSlot, ViewRequest>,
    pub transport: TransportState,
    /// Every user param with its base value and modulation routes.
    pub params: Arc<[Param]>,
    pub modulators: Arc<[Modulator]>,
    /// Current 0..1 level of each audio-band modulator.
    pub band_levels: HashMap<NodeId, f32>,
    /// Final uniform values by name. Filled in by the renderer each frame (base value plus
    /// modulation at that frame's clock); anything the UI puts here is overwritten.
    pub param_values: HashMap<String, [f32; 2]>,
    /// `AUDIO_TEXTURE_WIDTH` spectrum bytes followed by as many waveform bytes.
    pub audio: Option<Arc<[u8]>>,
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
}

/// A BGRA8 texture plus the staging buffer it is copied into for readback.
struct Target {
    view: wgpu::TextureView,
    texture: wgpu::Texture,
    buffer: wgpu::Buffer,
    size: [u32; 2],
    padded_row: u32,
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
    sampler: wgpu::Sampler,
    black: wgpu::TextureView,
    /// `iAudio`: row 0 spectrum, row 1 waveform.
    audio: wgpu::Texture,
    audio_view: wgpu::TextureView,
    nodes: HashMap<NodeId, NodeGpu>,
    previews: HashMap<NodeId, Target>,
    views: HashMap<ViewSlot, Target>,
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

        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("feedback"),
            ..Default::default()
        }))?;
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
        let blit_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("blit"),
            layout: Some(&device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("blit"),
                bind_group_layouts: &[Some(&blit_layout)],
                immediate_size: 0,
            })),
            vertex: wgpu::VertexState {
                module: &vertex,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &blit_module,
                entry_point: Some("fs_main"),
                targets: &[Some(VIEW_FORMAT.into())],
                compilation_options: Default::default(),
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });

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

        Ok(Self {
            device,
            queue,
            gpu_name,
            vertex,
            node_layout,
            node_pipeline_layout,
            blit_layout,
            blit_pipeline,
            sampler,
            black,
            audio,
            audio_view,
            nodes: HashMap::new(),
            previews: HashMap::new(),
            views: HashMap::new(),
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

        loop {
            // Exports and stills run to completion here; live rendering pauses meanwhile.
            while let Ok(command) = commands.try_recv() {
                self.handle(command, &events);
                last = Instant::now();
            }
            let frame_start = Instant::now();
            let mut scene = shared.lock().unwrap().clone();
            let dt = (frame_start - last).as_secs_f64();
            last = frame_start;
            let transport = scene.transport;
            if transport.restart != restart {
                restart = transport.restart;
                clock = Clock::default();
            }
            if transport.playing {
                clock.seconds += dt;
                clock.beat += dt * transport.tempo.bpm / 60.0;
            }
            fps = fps * 0.9 + (1.0 / dt.max(1e-4)) as f32 * 0.1;

            let (values, mod_outputs) =
                modulation::evaluate(&scene.params, &scene.modulators, clock, &scene.band_levels);
            scene.param_values = values;
            let compiled = self.sync_nodes(&scene);
            let time = FrameTime { dt: dt as f32, fps, clock, tempo: transport.tempo };
            let mut frame = self.render(&scene, &time, compiled);
            frame.clock = clock;
            frame.param_values = std::mem::take(&mut scene.param_values);
            frame.mod_outputs = mod_outputs;
            if tx.send(frame).is_err() {
                return; // UI is gone.
            }

            let elapsed = frame_start.elapsed();
            if elapsed < frame_budget {
                std::thread::sleep(frame_budget - elapsed);
            }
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
                    };
                    nodes.insert(desc.id, node);
                }
            }

            if nodes[&desc.id].rev != desc.rev {
                // A failed compile keeps the last working pipeline (and its param layout).
                let result = self.build_pipeline(&desc.source, &desc.params);
                let (offsets, size) = shaders::param_layout(&desc.params);
                let buffer = result
                    .is_ok()
                    .then(|| self.uniform_buffer("params", size));
                let node = nodes.get_mut(&desc.id).unwrap();
                node.rev = desc.rev;
                compiled.push((
                    desc.id,
                    desc.rev,
                    result.map(|p| {
                        node.pipeline = Some(p);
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
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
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
    ) -> Result<wgpu::RenderPipeline, String> {
        let module = shaders::compile(source, params)?;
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
                targets: &[Some(NODE_FORMAT.into())],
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
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let mut nodes = std::mem::take(&mut self.nodes);
        let rendered = self.encode_nodes(&mut nodes, scene, time, &mut encoder);
        self.nodes = nodes;
        self.render_views(scene, res, rendered, encoder, compiled, time.fps)
    }

    /// Encodes one pass per node, in `scene.order`, into `encoder`. Returns the nodes drawn.
    fn encode_nodes(
        &self,
        nodes: &mut HashMap<NodeId, NodeGpu>,
        scene: &Scene,
        time: &FrameTime,
        encoder: &mut wgpu::CommandEncoder,
    ) -> HashSet<NodeId> {
        let res = scene.resolution;
        let descs: HashMap<NodeId, &NodeDesc> = scene.nodes.iter().map(|n| (n.id, n)).collect();

        // 1. Node passes. An input that has already rendered this frame is read fresh;
        //    anything else (a back-edge or self-loop) reads the producer's previous frame.
        let mut rendered: HashSet<NodeId> = HashSet::new();
        for id in scene.order.iter().filter(|id| descs.contains_key(id)) {
            let desc = descs[id];
            let Some(node) = nodes.get(id) else { continue };
            let Some(pipeline) = &node.pipeline else { continue };

            let beat = time.clock.beat as f32;
            let globals = Globals {
                resolution: [res[0] as f32, res[1] as f32, 1.0],
                time: time.clock.seconds as f32,
                mouse: [0.0; 4],
                time_delta: time.dt,
                frame: node.frame,
                frame_rate: time.fps,
                bpm: time.tempo.bpm as f32,
                beat,
                bar: beat / time.tempo.beats_per_bar.max(1) as f32,
                _pad: [0.0; 2],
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
                    ..Default::default()
                });
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &bind_group, &[]);
                pass.draw(0..3, 0..1);
            }

            let node = nodes.get_mut(id).unwrap();
            node.current = write_index;
            if scene.transport.playing {
                node.frame += 1;
            }
            rendered.insert(*id);
        }
        rendered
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

        // 2. Downsample into display targets and queue readback.
        let preview_size = fit(res, [scene.preview_width, scene.preview_width], false);
        let mut preview_ids = Vec::new();
        for id in &rendered {
            let target = ensure_target(&self.device, self.previews.entry(*id), preview_size);
            let source = &self.nodes[id].textures[self.nodes[id].current];
            blit(&self.device, &mut encoder, &self.blit_pipeline, &self.blit_layout, &self.sampler, source, target);
            preview_ids.push(*id);
        }
        self.views.retain(|slot, _| scene.views.contains_key(slot));
        let mut view_slots = Vec::new();
        for (slot, req) in &scene.views {
            let Some(node) = self.nodes.get(&req.node).filter(|_| rendered.contains(&req.node))
            else {
                continue;
            };
            // Never read back more pixels than the node actually has.
            let size = fit(res, req.max_size, req.cover);
            let size = if size[0] > res[0] { res } else { size };
            let target = ensure_target(&self.device, self.views.entry(*slot), size);
            blit(&self.device, &mut encoder, &self.blit_pipeline, &self.blit_layout, &self.sampler, &node.textures[node.current], target);
            view_slots.push(*slot);
        }

        self.queue.submit([encoder.finish()]);

        // 3. Map everything and wait. This blocks only the render thread.
        let targets: Vec<&Target> = preview_ids
            .iter()
            .map(|id| &self.previews[id])
            .chain(view_slots.iter().map(|s| &self.views[s]))
            .collect();
        for t in &targets {
            t.buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        }
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        let mut images = targets.iter().map(|t| read_target(t)).collect::<Vec<_>>().into_iter();

        Frame {
            previews: preview_ids.iter().map(|id| (*id, images.next().unwrap())).collect(),
            views: view_slots.iter().map(|s| (*s, images.next().unwrap())).collect(),
            compiled,
            fps,
            gpu_name: self.gpu_name.clone(),
            clock: Clock::default(),
            param_values: HashMap::new(),
            mod_outputs: HashMap::new(),
        }
    }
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
) -> &'a Target {
    use std::collections::hash_map::Entry;
    let create = || {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("view"),
            size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: VIEW_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let padded_row = (size[0] * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: (padded_row * size[1]) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Target {
            view: texture.create_view(&Default::default()),
            texture,
            buffer,
            size,
            padded_row,
        }
    };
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

fn blit(
    device: &wgpu::Device,
    encoder: &mut wgpu::CommandEncoder,
    pipeline: &wgpu::RenderPipeline,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    source: &wgpu::TextureView,
    target: &Target,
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
            ..Default::default()
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &bind_group, &[]);
        pass.draw(0..3, 0..1);
    }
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

fn read_target(target: &Target) -> Arc<RenderImage> {
    let [w, h] = target.size;
    let buffer = image::RgbaImage::from_raw(w, h, read_bytes(target)).expect("buffer size matches");
    Arc::new(RenderImage::new(smallvec![image::Frame::new(buffer)]))
}

/// Tightly packed BGRA rows of a mapped target, top row first; unmaps it.
fn read_bytes(target: &Target) -> Vec<u8> {
    let [w, h] = target.size;
    let row = (w * 4) as usize;
    let mut pixels = Vec::with_capacity(row * h as usize);
    {
        let mapped = target.buffer.slice(..).get_mapped_range().expect("buffer was mapped");
        for y in 0..h as usize {
            let start = y * target.padded_row as usize;
            pixels.extend_from_slice(&mapped[start..start + row]);
        }
    }
    target.buffer.unmap();
    pixels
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
