//! Simulated smoke (ADR-83, W4): a stable-fluids solver on a 3D grid over a world's `Air`
//! box, in compute passes.
//!
//! Each step:
//! 1. **Advect and inject**: velocity and smoke density move with the air (semi-Lagrangian,
//!    trilinear), smoke fades over the air's lifetime and sinks or rises, and every emitter
//!    pushes air and puts in smoke: a fog machine as a jet, a hazer as a slow fill, a fan as
//!    wind.
//! 2. **Divergence** of the velocity.
//! 3. **Pressure**, by Jacobi iterations (warm-started from the last step): closed walls and
//!    floor, an open top.
//! 4. **Project**: the pressure's gradient comes off the velocity, so the air is
//!    incompressible and swirls instead of bunching up; no flow through the walls or floor.
//!
//! The grid is stepped at a fixed rate from the transport's seconds, so the same take gives the
//! same smoke (on the same GPU), and it starts again when the transport goes back.

use glam::Vec3;
use crate::world::{Air, EmitterKind, Kind, Transform, World};

/// Grid cells (the lean tier).
pub const DIMS: [u32; 3] = [96, 48, 96];
/// Steps per second.
pub const RATE: f64 = 30.0;
/// Steps a frame may take to catch up; a bigger gap (a jump) skips ahead instead.
const CATCH_UP: u64 = 4;
const JACOBI: usize = 12;
const MAX_EMITTERS: usize = 16;
const FIELD: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const SCALAR: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;

const COMMON: &str = r#"
struct Emit { pos: vec4<f32>, dir: vec4<f32>, params: vec4<f32> };
struct Sim {
    dims: vec4<u32>,
    // xyz: cell size (m); w: dt.
    cell: vec4<f32>,
    // xyz: the grid's lowest corner; w: smoke kept per step.
    origin: vec4<f32>,
    // x: emitters; y: rise (m/s); z: swirl.
    counts: vec4<f32>,
    emit: array<Emit, 16>,
};
@group(0) @binding(0) var<uniform> sim: Sim;

fn outside(c: vec3<i32>) -> bool {
    let d = vec3<i32>(sim.dims.xyz);
    return any(c < vec3<i32>(0)) || any(c >= d);
}
"#;

const ADVECT: &str = r#"
@group(0) @binding(1) var src: texture_3d<f32>;
@group(0) @binding(2) var smp: sampler;
@group(0) @binding(3) var dst: texture_storage_3d<rgba16float, write>;

@compute @workgroup_size(4, 4, 4)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if (any(id >= sim.dims.xyz)) { return; }
    let dims = vec3<f32>(sim.dims.xyz);
    let cell = sim.cell.xyz;
    let dt = sim.cell.w;
    let p = vec3<f32>(id) + 0.5;
    let here = textureLoad(src, vec3<i32>(id), 0);
    // Where this cell's air came from, one step ago.
    let back = p - here.xyz * dt / cell;
    var v = textureSampleLevel(src, smp, back / dims, 0.0);
    v = vec4<f32>(v.xyz * 0.995, v.w * sim.origin.w);
    // Smoke sinks or rises a little on its own.
    v.y = v.y + (sim.counts.y - v.y) * 0.02 * clamp(v.w, 0.0, 1.0);
    let world = sim.origin.xyz + p * cell;
    for (var k = 0u; k < u32(sim.counts.x); k = k + 1u) {
        let e = sim.emit[k];
        let rel = world - e.pos.xyz;
        let along = dot(rel, e.dir.xyz);
        let radial = length(rel - e.dir.xyz * along);
        let r = e.dir.w;
        let output = e.params.x;
        let speed = e.params.y;
        if (e.pos.w < 0.5) {
            // Fog machine: a jet from its nozzle.
            if (along > -r && along < 3.0 * r && radial < r) {
                let w = (1.0 - radial / r) * output;
                v = vec4<f32>(mix(v.xyz, e.dir.xyz * speed, clamp(w, 0.0, 1.0)), v.w + 40.0 * w * dt);
            }
        } else if (e.pos.w < 1.5) {
            // Hazer: a slow fill around it, drifting the way it faces.
            let d = length(rel);
            if (d < 2.0 * r) {
                let w = (1.0 - d / (2.0 * r)) * output;
                v = vec4<f32>(mix(v.xyz, e.dir.xyz * speed, clamp(0.3 * w, 0.0, 1.0)), v.w + 0.8 * w * dt);
            }
        } else {
            // Fan: wind in a column ahead of it, no smoke.
            if (along > 0.0 && along < 8.0 * r && radial < r) {
                let w = (1.0 - radial / r) * output;
                v = vec4<f32>(mix(v.xyz, e.dir.xyz * speed, clamp(0.5 * w, 0.0, 1.0)), v.w);
            }
        }
    }
    // Never let a bad value spread: a runaway or NaN cell starts again as still, clear air.
    if (!all(abs(v) < vec4<f32>(1e4))) { v = vec4<f32>(0.0); }
    let speed = length(v.xyz);
    if (speed > 20.0) { v = vec4<f32>(v.xyz * (20.0 / speed), v.w); }
    textureStore(dst, vec3<i32>(id), v);
}
"#;

// Vorticity confinement: puts back the small whirls the coarse grid and advection smooth away,
// pushing the air around wherever it already turns.
const VORTICITY: &str = r#"
@group(0) @binding(1) var vel: texture_3d<f32>;
@group(0) @binding(2) var dst: texture_storage_3d<rgba16float, write>;

fn u(c: vec3<i32>) -> vec3<f32> {
    let d = vec3<i32>(sim.dims.xyz);
    return textureLoad(vel, clamp(c, vec3<i32>(0), d - 1), 0).xyz;
}

fn curl(c: vec3<i32>) -> vec3<f32> {
    let h = 2.0 * sim.cell.xyz;
    let dx = (u(c + vec3(1, 0, 0)) - u(c - vec3(1, 0, 0))) / h.x;
    let dy = (u(c + vec3(0, 1, 0)) - u(c - vec3(0, 1, 0))) / h.y;
    let dz = (u(c + vec3(0, 0, 1)) - u(c - vec3(0, 0, 1))) / h.z;
    return vec3<f32>(dy.z - dz.y, dz.x - dx.z, dx.y - dy.x);
}

@compute @workgroup_size(4, 4, 4)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if (any(id >= sim.dims.xyz)) { return; }
    let c = vec3<i32>(id);
    let here = textureLoad(vel, c, 0);
    let swirl = sim.counts.z;
    if (swirl <= 0.0) {
        textureStore(dst, c, here);
        return;
    }
    let w = curl(c);
    let h = 2.0 * sim.cell.xyz;
    let g = vec3<f32>(
        (length(curl(c + vec3(1, 0, 0))) - length(curl(c - vec3(1, 0, 0)))) / h.x,
        (length(curl(c + vec3(0, 1, 0))) - length(curl(c - vec3(0, 1, 0)))) / h.y,
        (length(curl(c + vec3(0, 0, 1))) - length(curl(c - vec3(0, 0, 1)))) / h.z,
    );
    let n = g / (length(g) + 1e-5);
    let f = swirl * 2.0 * min(min(sim.cell.x, sim.cell.y), sim.cell.z) * cross(n, w);
    // Capped per step: confinement feeds on the whirls it makes, and unchecked it runs away.
    var dv = f * sim.cell.w;
    let m = length(dv);
    if (m > 0.15) { dv = dv * (0.15 / m); }
    let v = here.xyz + dv;
    textureStore(dst, c, vec4<f32>(v, here.w));
}
"#;

const DIVERGENCE: &str = r#"
@group(0) @binding(1) var vel: texture_3d<f32>;
@group(0) @binding(2) var dst: texture_storage_3d<r32float, write>;

// Velocity at a neighbour: none through the walls and floor; the open top passes it on.
fn at(c: vec3<i32>, here: vec3<f32>) -> vec3<f32> {
    if (c.y >= i32(sim.dims.y)) { return here; }
    if (outside(c)) { return vec3<f32>(0.0); }
    return textureLoad(vel, c, 0).xyz;
}

@compute @workgroup_size(4, 4, 4)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if (any(id >= sim.dims.xyz)) { return; }
    let c = vec3<i32>(id);
    let here = textureLoad(vel, c, 0).xyz;
    let cell = sim.cell.xyz;
    let dx = (at(c + vec3(1, 0, 0), here).x - at(c - vec3(1, 0, 0), here).x) / (2.0 * cell.x);
    let dy = (at(c + vec3(0, 1, 0), here).y - at(c - vec3(0, 1, 0), here).y) / (2.0 * cell.y);
    let dz = (at(c + vec3(0, 0, 1), here).z - at(c - vec3(0, 0, 1), here).z) / (2.0 * cell.z);
    textureStore(dst, c, vec4<f32>(dx + dy + dz, 0.0, 0.0, 0.0));
}
"#;

const JACOBI_SRC: &str = r#"
@group(0) @binding(1) var pin: texture_3d<f32>;
@group(0) @binding(2) var div: texture_3d<f32>;
@group(0) @binding(3) var dst: texture_storage_3d<r32float, write>;

// Pressure at a neighbour: as here at the walls and floor, zero above the open top.
fn p(c: vec3<i32>, here: f32) -> f32 {
    if (c.y >= i32(sim.dims.y)) { return 0.0; }
    if (outside(c)) { return here; }
    return textureLoad(pin, c, 0).x;
}

@compute @workgroup_size(4, 4, 4)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if (any(id >= sim.dims.xyz)) { return; }
    let c = vec3<i32>(id);
    let here = textureLoad(pin, c, 0).x;
    let h = sim.cell.xyz;
    let wx = 1.0 / (h.x * h.x);
    let wy = 1.0 / (h.y * h.y);
    let wz = 1.0 / (h.z * h.z);
    let sum = (p(c + vec3(1, 0, 0), here) + p(c - vec3(1, 0, 0), here)) * wx
        + (p(c + vec3(0, 1, 0), here) + p(c - vec3(0, 1, 0), here)) * wy
        + (p(c + vec3(0, 0, 1), here) + p(c - vec3(0, 0, 1), here)) * wz;
    let d = textureLoad(div, c, 0).x;
    textureStore(dst, c, vec4<f32>((sum - d) / (2.0 * (wx + wy + wz)), 0.0, 0.0, 0.0));
}
"#;

const PROJECT: &str = r#"
@group(0) @binding(1) var vel: texture_3d<f32>;
@group(0) @binding(2) var pres: texture_3d<f32>;
@group(0) @binding(3) var dst: texture_storage_3d<rgba16float, write>;

fn p(c: vec3<i32>, here: f32) -> f32 {
    if (c.y >= i32(sim.dims.y)) { return 0.0; }
    if (outside(c)) { return here; }
    return textureLoad(pres, c, 0).x;
}

@compute @workgroup_size(4, 4, 4)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if (any(id >= sim.dims.xyz)) { return; }
    let c = vec3<i32>(id);
    var v = textureLoad(vel, c, 0);
    let here = textureLoad(pres, c, 0).x;
    let h = sim.cell.xyz;
    let grad = vec3<f32>(
        (p(c + vec3(1, 0, 0), here) - p(c - vec3(1, 0, 0), here)) / (2.0 * h.x),
        (p(c + vec3(0, 1, 0), here) - p(c - vec3(0, 1, 0), here)) / (2.0 * h.y),
        (p(c + vec3(0, 0, 1), here) - p(c - vec3(0, 0, 1), here)) / (2.0 * h.z));
    var u = v.xyz - grad;
    // Nothing through the walls or the floor.
    let d = vec3<i32>(sim.dims.xyz);
    if (c.x == 0 || c.x == d.x - 1) { u.x = 0.0; }
    if (c.y == 0) { u.y = max(u.y, 0.0); }
    if (c.z == 0 || c.z == d.z - 1) { u.z = 0.0; }
    textureStore(dst, c, vec4<f32>(u, max(v.w, 0.0)));
}
"#;

#[repr(C)]
#[derive(Clone, Copy, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct EmitU {
    pos: [f32; 4],
    dir: [f32; 4],
    params: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct SimU {
    dims: [u32; 4],
    cell: [f32; 4],
    origin: [f32; 4],
    counts: [f32; 4],
    emit: [EmitU; MAX_EMITTERS],
}

struct Volume {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

fn volume(device: &wgpu::Device, format: wgpu::TextureFormat, label: &str) -> Volume {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width: DIMS[0], height: DIMS[1], depth_or_array_layers: DIMS[2] },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D3,
        format,
        usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    Volume { texture, view }
}

/// One world's smoke.
pub struct Smoke {
    /// Velocity (xyz, m/s) and smoke density (w), ping-ponged; `cur` is the latest.
    fields: [Volume; 2],
    pressure: [Volume; 2],
    divergence: Volume,
    cur: usize,
    /// Steps taken, counted from the transport's zero.
    steps: u64,
    uniforms: wgpu::Buffer,
}

impl Smoke {
    /// The latest field (density in alpha) for drawing.
    pub fn view(&self) -> &wgpu::TextureView {
        &self.fields[self.cur].view
    }

    #[allow(dead_code)]
    pub fn texture(&self) -> &wgpu::Texture {
        &self.fields[self.cur].texture
    }
}

/// The compute pipelines, shared by every world.
pub struct Solver {
    advect: (wgpu::ComputePipeline, wgpu::BindGroupLayout),
    vorticity: (wgpu::ComputePipeline, wgpu::BindGroupLayout),
    divergence: (wgpu::ComputePipeline, wgpu::BindGroupLayout),
    jacobi: (wgpu::ComputePipeline, wgpu::BindGroupLayout),
    project: (wgpu::ComputePipeline, wgpu::BindGroupLayout),
    sampler: wgpu::Sampler,
}

fn tex(binding: u32, filterable: bool) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable },
            view_dimension: wgpu::TextureViewDimension::D3,
            multisampled: false,
        },
        count: None,
    }
}

fn storage(binding: u32, format: wgpu::TextureFormat) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::StorageTexture { access: wgpu::StorageTextureAccess::WriteOnly, format, view_dimension: wgpu::TextureViewDimension::D3 },
        count: None,
    }
}

fn uniform() -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding: 0,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
        count: None,
    }
}

impl Solver {
    pub fn new(device: &wgpu::Device) -> Self {
        let make = |label: &str, src: &str, entries: &[wgpu::BindGroupLayoutEntry]| {
            let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some(label), entries });
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(format!("{COMMON}{src}").into()),
            });
            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some(label), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
            let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(label),
                layout: Some(&pipeline_layout),
                module: &module,
                entry_point: Some("main"),
                compilation_options: Default::default(),
                cache: None,
            });
            (pipeline, layout)
        };
        let sampler_entry = wgpu::BindGroupLayoutEntry {
            binding: 2,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        Self {
            advect: make("smoke advect", ADVECT, &[uniform(), tex(1, true), sampler_entry, storage(3, FIELD)]),
            vorticity: make("smoke vorticity", VORTICITY, &[uniform(), tex(1, false), storage(2, FIELD)]),
            divergence: make("smoke divergence", DIVERGENCE, &[uniform(), tex(1, false), storage(2, SCALAR)]),
            jacobi: make("smoke pressure", JACOBI_SRC, &[uniform(), tex(1, false), tex(2, false), storage(3, SCALAR)]),
            project: make("smoke project", PROJECT, &[uniform(), tex(1, false), tex(2, false), storage(3, FIELD)]),
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("smoke"),
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                address_mode_u: wgpu::AddressMode::ClampToEdge,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                address_mode_w: wgpu::AddressMode::ClampToEdge,
                ..Default::default()
            }),
        }
    }

    pub fn create(&self, device: &wgpu::Device) -> Smoke {
        Smoke {
            fields: [volume(device, FIELD, "smoke a"), volume(device, FIELD, "smoke b")],
            pressure: [volume(device, SCALAR, "pressure a"), volume(device, SCALAR, "pressure b")],
            divergence: volume(device, SCALAR, "divergence"),
            cur: 0,
            steps: 0,
            uniforms: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("smoke"),
                size: size_of::<SimU>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
        }
    }

    /// Brings `smoke` up to the transport's `seconds`: at most a few steps a frame; a jump back
    /// starts it again with clear air, a jump ahead skips.
    pub fn advance(&self, device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, smoke: &mut Smoke, world: &World, air: (Air, Transform), seconds: f64) {
        let target = (seconds.max(0.0) * RATE).floor() as u64;
        if target < smoke.steps {
            // The transport went back: clear air from there.
            *smoke = self.create(device);
        }
        if target - smoke.steps > RATE as u64 {
            smoke.steps = target;
        }
        let steps = (target - smoke.steps).min(CATCH_UP);
        smoke.steps = target;
        if steps == 0 {
            return;
        }
        queue.write_buffer(&smoke.uniforms, 0, bytemuck::bytes_of(&sim_uniforms(world, air)));
        for _ in 0..steps {
            self.step(device, encoder, smoke);
        }
    }

    fn step(&self, device: &wgpu::Device, encoder: &mut wgpu::CommandEncoder, s: &mut Smoke) {
        let groups = [DIMS[0].div_ceil(4), DIMS[1].div_ceil(4), DIMS[2].div_ceil(4)];
        let bind = |layout: &wgpu::BindGroupLayout, views: &[(u32, wgpu::BindingResource)]| {
            let mut entries = vec![wgpu::BindGroupEntry { binding: 0, resource: s.uniforms.as_entire_binding() }];
            entries.extend(views.iter().map(|(b, r)| wgpu::BindGroupEntry { binding: *b, resource: r.clone() }));
            device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("smoke"), layout, entries: &entries })
        };
        fn view(v: &Volume) -> wgpu::BindingResource<'_> {
            wgpu::BindingResource::TextureView(&v.view)
        }
        let (a, b) = (s.cur, 1 - s.cur);
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("smoke"), timestamp_writes: None });
        let run = |pass: &mut wgpu::ComputePass, (pipeline, _): &(wgpu::ComputePipeline, wgpu::BindGroupLayout), group: &wgpu::BindGroup| {
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, group, &[]);
            pass.dispatch_workgroups(groups[0], groups[1], groups[2]);
        };
        // 1. Advect and inject: a -> b.
        let g = bind(&self.advect.1, &[(1, view(&s.fields[a])), (2, wgpu::BindingResource::Sampler(&self.sampler)), (3, view(&s.fields[b]))]);
        run(&mut pass, &self.advect, &g);
        // 2. Vorticity confinement: b -> a.
        let g = bind(&self.vorticity.1, &[(1, view(&s.fields[b])), (2, view(&s.fields[a]))]);
        run(&mut pass, &self.vorticity, &g);
        // 3. Divergence of a.
        let g = bind(&self.divergence.1, &[(1, view(&s.fields[a])), (2, view(&s.divergence))]);
        run(&mut pass, &self.divergence, &g);
        // 4. Pressure, ping-ponging; ends in pressure[0] (an even count).
        for i in 0..JACOBI {
            let (from, to) = (i % 2, 1 - i % 2);
            let g = bind(&self.jacobi.1, &[(1, view(&s.pressure[from])), (2, view(&s.divergence)), (3, view(&s.pressure[to]))]);
            run(&mut pass, &self.jacobi, &g);
        }
        // 5. Project a -> b.
        let g = bind(&self.project.1, &[(1, view(&s.fields[a])), (2, view(&s.pressure[JACOBI % 2])), (3, view(&s.fields[b]))]);
        run(&mut pass, &self.project, &g);
        drop(pass);
        s.cur = b;
    }
}

/// The solver's settings for this world: the grid over the air box and its emitters.
fn sim_uniforms(world: &World, (air, t): (Air, Transform)) -> SimU {
    let size = Vec3::from(t.scale).max(Vec3::splat(0.5));
    let min = Vec3::from(t.position) - size * 0.5;
    let cell = size / Vec3::new(DIMS[0] as f32, DIMS[1] as f32, DIMS[2] as f32);
    let dt = 1.0 / RATE as f32;
    let keep = (-dt / air.lifetime.max(0.1) * 1.1).exp();
    let mut emit = [EmitU::default(); MAX_EMITTERS];
    let mut n = 0;
    for o in &world.objects {
        let Kind::Emitter(e) = &o.kind else { continue };
        if n == MAX_EMITTERS {
            break;
        }
        let kind = match e.kind {
            EmitterKind::Fog => 0.0,
            EmitterKind::Hazer => 1.0,
            EmitterKind::Fan => 2.0,
        };
        let p = o.transform.position;
        let d = o.transform.forward();
        emit[n] = EmitU { pos: [p[0], p[1], p[2], kind], dir: [d.x, d.y, d.z, e.size.max(0.05)], params: [e.output, e.speed, 0.0, 0.0] };
        n += 1;
    }
    SimU {
        dims: [DIMS[0], DIMS[1], DIMS[2], 0],
        cell: [cell.x, cell.y, cell.z, dt],
        origin: [min.x, min.y, min.z, keep],
        counts: [n as f32, air.rise, air.swirl.max(0.0), 0.0],
        emit,
    }
}

/// Where the smoke box is, for drawing: its lowest corner and size.
pub fn bounds(t: &Transform) -> (Vec3, Vec3) {
    let size = Vec3::from(t.scale).max(Vec3::splat(0.5));
    (Vec3::from(t.position) - size * 0.5, size)
}

/// A 1x1x1 empty volume to bind when a world has no air (textures start zeroed).
pub fn empty(device: &wgpu::Device) -> wgpu::TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("no smoke"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: FIELD,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
        .create_view(&Default::default())
}
