//! Draws 3D worlds (ADR-83, W1): instanced primitives with depth and 4x MSAA, lit by point and
//! directional lights, resolved into a node's RGBA16F picture. One pipeline serves every
//! world; each render (a World node's camera, or the editor's view of it) has its own
//! buffers and targets, keyed by the caller, so two renders of one frame don't overwrite each
//! other's uniforms before the frame is submitted.

use std::collections::HashMap;

use glam::{Mat3, Vec3};

use crate::world::{Eye, Kind, LightKind, MAX_LIGHTS, Shape, World};

const SAMPLES: u32 = 4;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

const SHADER: &str = r#"
struct LightU { pos: vec4<f32>, color: vec4<f32> };
struct Frame {
    view_proj: mat4x4<f32>,
    eye: vec4<f32>,
    ambient: vec4<f32>,
    counts: vec4<u32>,
    lights: array<LightU, 16>,
};
@group(0) @binding(0) var<uniform> frame: Frame;

struct VIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) m0: vec4<f32>,
    @location(3) m1: vec4<f32>,
    @location(4) m2: vec4<f32>,
    @location(5) m3: vec4<f32>,
    @location(6) n0: vec4<f32>,
    @location(7) n1: vec4<f32>,
    @location(8) n2: vec4<f32>,
    @location(9) color: vec4<f32>,
    @location(10) material: vec4<f32>,
};
struct VOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec4<f32>,
    @location(3) material: vec4<f32>,
};

@vertex
fn vs(v: VIn) -> VOut {
    let m = mat4x4<f32>(v.m0, v.m1, v.m2, v.m3);
    let wp = m * vec4<f32>(v.pos, 1.0);
    var o: VOut;
    o.clip = frame.view_proj * wp;
    o.world = wp.xyz;
    o.normal = mat3x3<f32>(v.n0.xyz, v.n1.xyz, v.n2.xyz) * v.normal;
    o.color = v.color;
    o.material = v.material;
    return o;
}

@fragment
fn fs(i: VOut) -> @location(0) vec4<f32> {
    let view = normalize(frame.eye.xyz - i.world);
    // Two-sided: a surface seen from behind (a plane from below) is lit as its near side.
    var n = normalize(i.normal);
    if (dot(n, view) < 0.0) { n = -n; }
    let albedo = i.color.rgb;
    let rough = clamp(i.material.x, 0.02, 1.0);
    let shininess = mix(256.0, 4.0, rough);
    let spec_amount = mix(0.6, 0.03, rough);
    var lit = frame.ambient.rgb * albedo;
    for (var k = 0u; k < frame.counts.x; k = k + 1u) {
        let l = frame.lights[k];
        var dir: vec3<f32>;
        var falloff = 1.0;
        if (l.pos.w > 0.5) {
            dir = normalize(l.pos.xyz);
        } else {
            let to = l.pos.xyz - i.world;
            let d = length(to);
            dir = to / max(d, 1e-4);
            let f = clamp(1.0 - pow(d / max(l.color.w, 1e-3), 4.0), 0.0, 1.0);
            falloff = f * f / (d * d + 1.0);
        }
        let diffuse = max(dot(n, dir), 0.0);
        let h = normalize(dir + view);
        let spec = select(0.0, pow(max(dot(n, h), 0.0), shininess) * spec_amount, diffuse > 0.0);
        lit = lit + l.color.rgb * falloff * (albedo * diffuse + vec3<f32>(spec));
    }
    lit = lit + albedo * i.color.a;
    return vec4<f32>(lit, 1.0);
}
"#;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Vertex {
    pos: [f32; 3],
    normal: [f32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Instance {
    model: [[f32; 4]; 4],
    normal: [[f32; 4]; 3],
    /// rgb, emissive.
    color: [f32; 4],
    /// roughness.
    material: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct LightU {
    /// xyz: position (point) or direction toward the light (directional); w: 0 point, 1 sun.
    pos: [f32; 4],
    /// rgb x intensity, w: range.
    color: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct FrameU {
    view_proj: [[f32; 4]; 4],
    eye: [f32; 4],
    ambient: [f32; 4],
    counts: [u32; 4],
    lights: [LightU; MAX_LIGHTS],
}

struct MeshGpu {
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    count: u32,
}

/// One render's buffers and targets.
struct Slot {
    uniforms: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    instances: wgpu::Buffer,
    capacity: usize,
    size: [u32; 2],
    color: wgpu::TextureView,
    depth: wgpu::TextureView,
    /// Seen this frame (slots not used for a while are dropped).
    used: u64,
}

pub struct WorldRenderer {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    meshes: Vec<MeshGpu>,
    slots: HashMap<u64, Slot>,
    frame: u64,
}

impl WorldRenderer {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("world"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("world"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("world"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let vertex_attrs = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3];
        let instance_attrs = wgpu::vertex_attr_array![
            2 => Float32x4, 3 => Float32x4, 4 => Float32x4, 5 => Float32x4,
            6 => Float32x4, 7 => Float32x4, 8 => Float32x4,
            9 => Float32x4, 10 => Float32x4
        ];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("world"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[
                    Some(wgpu::VertexBufferLayout {
                        array_stride: size_of::<Vertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &vertex_attrs,
                    }),
                    Some(wgpu::VertexBufferLayout {
                        array_stride: size_of::<Instance>() as u64,
                        step_mode: wgpu::VertexStepMode::Instance,
                        attributes: &instance_attrs,
                    }),
                ],
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            primitive: wgpu::PrimitiveState { cull_mode: None, ..Default::default() },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: wgpu::MultisampleState { count: SAMPLES, ..Default::default() },
            multiview_mask: None,
            cache: None,
        });
        let meshes = Shape::ALL.iter().map(|s| upload_mesh(device, &shape_mesh(*s))).collect();
        Self { pipeline, layout, meshes, slots: HashMap::new(), frame: 0 }
    }

    /// Call once per frame, before the encodes: forgets renders unused for a while.
    pub fn begin_frame(&mut self) {
        self.frame += 1;
        let frame = self.frame;
        self.slots.retain(|_, s| frame - s.used < 120);
    }

    /// Draws `world` as seen by `eye` into `out` (`size`, the node format), using render slot
    /// `key` (one per World node, and one per editor view).
    #[allow(clippy::too_many_arguments)]
    pub fn encode(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        key: u64,
        world: &World,
        eye: &Eye,
        out: &wgpu::TextureView,
        size: [u32; 2],
        format: wgpu::TextureFormat,
    ) {
        // Instances, grouped by shape.
        let mut groups: Vec<Vec<Instance>> = vec![Vec::new(); Shape::ALL.len()];
        for o in &world.objects {
            let Kind::Mesh(m) = &o.kind else { continue };
            let model = o.transform.matrix();
            let n = Mat3::from_mat4(model).inverse().transpose();
            let col = |v: Vec3| [v.x, v.y, v.z, 0.0];
            groups[m.shape as usize].push(Instance {
                model: model.to_cols_array_2d(),
                normal: [col(n.x_axis), col(n.y_axis), col(n.z_axis)],
                color: [m.color[0], m.color[1], m.color[2], m.emissive],
                material: [m.roughness, 0.0, 0.0, 0.0],
            });
        }
        let total: usize = groups.iter().map(Vec::len).sum();

        self.ensure_slot(device, key, size, total, format);
        let slot = &self.slots[&key];
        let mut lights = [LightU { pos: [0.0; 4], color: [0.0; 4] }; MAX_LIGHTS];
        let mut count = 0;
        for o in &world.objects {
            let Kind::Light(l) = &o.kind else { continue };
            if count == MAX_LIGHTS {
                break;
            }
            let c = l.color.map(|c| c * l.intensity);
            lights[count] = match l.kind {
                LightKind::Point => LightU { pos: [o.transform.position[0], o.transform.position[1], o.transform.position[2], 0.0], color: [c[0], c[1], c[2], l.range] },
                LightKind::Directional => {
                    let to = -o.transform.forward();
                    LightU { pos: [to.x, to.y, to.z, 1.0], color: [c[0], c[1], c[2], 0.0] }
                }
            };
            count += 1;
        }
        let aspect = size[0] as f32 / size[1].max(1) as f32;
        let u = FrameU {
            // Node pictures are stored bottom row first (Shadertoy's fragCoord, flipped on
            // display), so the world is drawn upside down in clip space to match.
            view_proj: (glam::Mat4::from_scale(Vec3::new(1.0, -1.0, 1.0)) * eye.view_proj(aspect)).to_cols_array_2d(),
            eye: [eye.position.x, eye.position.y, eye.position.z, 1.0],
            ambient: [world.ambient[0], world.ambient[1], world.ambient[2], 0.0],
            counts: [count as u32, 0, 0, 0],
            lights,
        };
        queue.write_buffer(&slot.uniforms, 0, bytemuck::bytes_of(&u));
        let flat: Vec<Instance> = groups.iter().flatten().copied().collect();
        if !flat.is_empty() {
            queue.write_buffer(&slot.instances, 0, bytemuck::cast_slice(&flat));
        }

        let [r, g, b] = world.background.map(f64::from);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("world"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &slot.color,
                depth_slice: None,
                resolve_target: Some(out),
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color { r, g, b, a: 1.0 }), store: wgpu::StoreOp::Discard },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &slot.depth,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Discard }),
                stencil_ops: None,
            }),
            ..Default::default()
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &slot.bind_group, &[]);
        let mut first = 0u32;
        for (shape, group) in groups.iter().enumerate() {
            if group.is_empty() {
                continue;
            }
            let mesh = &self.meshes[shape];
            pass.set_vertex_buffer(0, mesh.vertices.slice(..));
            pass.set_vertex_buffer(1, slot.instances.slice(..));
            pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(0..mesh.count, 0, first..first + group.len() as u32);
            first += group.len() as u32;
        }
    }

    fn ensure_slot(&mut self, device: &wgpu::Device, key: u64, size: [u32; 2], instances: usize, format: wgpu::TextureFormat) {
        let frame = self.frame;
        let fresh = |capacity: usize| {
            let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("world frame"),
                size: size_of::<FrameU>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("world"),
                layout: &self.layout,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() }],
            });
            let (color, depth) = targets(device, size, format);
            Slot {
                uniforms,
                bind_group,
                instances: instance_buffer(device, capacity),
                capacity,
                size,
                color,
                depth,
                used: frame,
            }
        };
        let slot = self.slots.entry(key).or_insert_with(|| fresh(instances.max(64)));
        if slot.size != size {
            (slot.color, slot.depth) = targets(device, size, format);
            slot.size = size;
        }
        if instances > slot.capacity {
            slot.capacity = instances.next_power_of_two();
            slot.instances = instance_buffer(device, slot.capacity);
        }
        slot.used = frame;
    }
}

fn instance_buffer(device: &wgpu::Device, capacity: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("world instances"),
        size: (capacity * size_of::<Instance>()) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn targets(device: &wgpu::Device, [width, height]: [u32; 2], format: wgpu::TextureFormat) -> (wgpu::TextureView, wgpu::TextureView) {
    let make = |format, label| {
        device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: width.max(1), height: height.max(1), depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: SAMPLES,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            })
            .create_view(&Default::default())
    };
    (make(format, "world msaa"), make(DEPTH, "world depth"))
}

fn upload_mesh(device: &wgpu::Device, (vertices, indices): &(Vec<Vertex>, Vec<u32>)) -> MeshGpu {
    use wgpu::util::DeviceExt;
    MeshGpu {
        vertices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("world mesh"),
            contents: bytemuck::cast_slice(vertices),
            usage: wgpu::BufferUsages::VERTEX,
        }),
        indices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("world mesh indices"),
            contents: bytemuck::cast_slice(indices),
            usage: wgpu::BufferUsages::INDEX,
        }),
        count: indices.len() as u32,
    }
}

/// The unit shapes (see `world::Shape`).
fn shape_mesh(shape: Shape) -> (Vec<Vertex>, Vec<u32>) {
    let mut v: Vec<Vertex> = Vec::new();
    let mut i: Vec<u32> = Vec::new();
    // A quad from four corners with one normal.
    let mut quad = |v: &mut Vec<Vertex>, corners: [Vec3; 4], n: Vec3| {
        let base = v.len() as u32;
        for c in corners {
            v.push(Vertex { pos: c.into(), normal: n.into() });
        }
        i.extend([base, base + 1, base + 2, base, base + 2, base + 3]);
    };
    match shape {
        Shape::Box => {
            for (n, u, w) in [
                (Vec3::X, Vec3::Y, Vec3::Z),
                (Vec3::NEG_X, Vec3::Z, Vec3::Y),
                (Vec3::Y, Vec3::Z, Vec3::X),
                (Vec3::NEG_Y, Vec3::X, Vec3::Z),
                (Vec3::Z, Vec3::X, Vec3::Y),
                (Vec3::NEG_Z, Vec3::Y, Vec3::X),
            ] {
                let c = n * 0.5;
                let (u, w) = (u * 0.5, w * 0.5);
                quad(&mut v, [c - u - w, c + u - w, c + u + w, c - u + w], n);
            }
        }
        Shape::Plane => {
            let (x, z) = (Vec3::X * 0.5, Vec3::Z * 0.5);
            quad(&mut v, [-x - z, -x + z, x + z, x - z], Vec3::Y);
        }
        Shape::Sphere => {
            let (rings, segs) = (16u32, 32u32);
            for r in 0..=rings {
                let phi = std::f32::consts::PI * r as f32 / rings as f32;
                for s in 0..=segs {
                    let theta = std::f32::consts::TAU * s as f32 / segs as f32;
                    let n = Vec3::new(phi.sin() * theta.cos(), phi.cos(), phi.sin() * theta.sin());
                    v.push(Vertex { pos: (n * 0.5).into(), normal: n.into() });
                }
            }
            for r in 0..rings {
                for s in 0..segs {
                    let a = r * (segs + 1) + s;
                    let b = a + segs + 1;
                    i.extend([a, b, a + 1, a + 1, b, b + 1]);
                }
            }
        }
        Shape::Cylinder => {
            let segs = 32u32;
            let ring = |y: f32, s: u32| {
                let t = std::f32::consts::TAU * s as f32 / segs as f32;
                Vec3::new(t.cos() * 0.5, y, t.sin() * 0.5)
            };
            for s in 0..segs {
                let (a, b) = (ring(-0.5, s), ring(-0.5, s + 1));
                let (c, d) = (ring(0.5, s + 1), ring(0.5, s));
                let base = v.len() as u32;
                for p in [a, b, c, d] {
                    v.push(Vertex { pos: p.into(), normal: Vec3::new(p.x, 0.0, p.z).normalize().into() });
                }
                i.extend([base, base + 1, base + 2, base, base + 2, base + 3]);
                // Caps as fans from the centre.
                for (y, n) in [(0.5f32, Vec3::Y), (-0.5, Vec3::NEG_Y)] {
                    let base = v.len() as u32;
                    for p in [Vec3::new(0.0, y, 0.0), ring(y, s), ring(y, s + 1)] {
                        v.push(Vertex { pos: p.into(), normal: n.into() });
                    }
                    i.extend([base, base + 1, base + 2]);
                }
            }
        }
    }
    (v, i)
}
