//! Draws 3D worlds (ADR-83, W1 and W3) into a node's RGBA16F picture, with depth and 4x MSAA.
//!
//! One render pass per world view, in this order:
//! 1. **Surfaces**: instanced primitives, lit by point lights, suns and every beam fixture as a
//!    spot light. LED strip pixels are drawn here too, as small emissive cells; pixels whose
//!    colours come from a node read them from the light texture (below).
//! 2. **LED screens**: rectangles showing a node's picture.
//! 3. **Beams**: each beam fixture's cone, front faces only, depth-tested against the
//!    surfaces. The fragment finds where the view ray leaves the cone and marches the haze in
//!    between: light per area of the beam's cross-section, a soft edge, forward scattering
//!    (beams brighten toward the camera) and drifting noise in the haze. Added on top.
//! 4. **Lasers**: each beam of each scan pattern as a thin ribbon facing the camera, added on.
//!
//! Before the pass, the **light texture** (one texel per LED pixel) is filled by sampling each
//! node-coloured strip's line across its node's picture on the GPU. L1 reads the same texture
//! back to send the real strips what the drawn ones show.
//!
//! Each render (a World node's camera, or the editor's view of it) has its own buffers and
//! targets, keyed by the caller, so two renders of one frame don't overwrite each other's
//! uniforms before the frame is submitted.

use std::collections::HashMap;

use glam::{Mat3, Mat4, Quat, Vec3};
use wgpu::util::DeviceExt;

use super::smoke;
use crate::world::{Eye, FixtureKind, Kind, LaserPattern, LightKind, LightOutput, NodeRef, Patch, Shape, StripColors, World};

/// A patched strip's pixels this frame, for the real lights (L1).
pub struct StripPlan {
    pub output: LightOutput,
    pub patch: Patch,
    /// The dimmer with strobe, applied to the colours.
    pub level: f32,
    pub colors: StripSource,
}

pub enum StripSource {
    /// Worked out here (solid and gradient strips).
    Cpu(Vec<[f32; 3]>),
    /// In the light texture, from `start`, `count` texels (strips coloured from a node).
    Texture { start: u32, count: u32 },
}

/// What a world render hands the real lights: its patched strips and heads.
#[derive(Default)]
pub struct LightPlans {
    pub strips: Vec<StripPlan>,
    pub dmx: Vec<crate::lights::DmxFrame>,
}

impl LightPlans {
    pub fn is_empty(&self) -> bool {
        self.strips.is_empty() && self.dmx.is_empty()
    }
}

const SAMPLES: u32 = 4;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
/// Each pixel's distance from the eye to its surface (for the smoke).
const DIST: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// Where nothing is drawn.
const FAR: f64 = 10000.0;
/// Lights in the surface shader: point lights, suns, and beam fixtures as spots.
const MAX_LIGHTS: usize = 32;
/// The light texture's format (LED pixel colours).
const LIGHT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// How bright a beam fixture at dimmer 1 is (as a spot light, and in the haze).
const BEAM_POWER: f32 = 60.0;
/// Beams and lasers end on the floor, or this far away.
const THROW: f32 = 40.0;
/// Spots with shadows: the brightest few, each with a depth map this size.
const SHADOWS: usize = 4;
const SHADOW_SIZE: u32 = 512;

/// The scene's depth from a spot.
const SHADOW_DEPTH: &str = r#"
struct S { m: mat4x4<f32> };
@group(0) @binding(0) var<uniform> light: S;

@vertex
fn vs(@location(0) pos: vec3<f32>, @location(2) m0: vec4<f32>, @location(3) m1: vec4<f32>, @location(4) m2: vec4<f32>, @location(5) m3: vec4<f32>) -> @builtin(position) vec4<f32> {
    return light.m * (mat4x4<f32>(m0, m1, m2, m3) * vec4<f32>(pos, 1.0));
}
"#;

/// Node gobos: how many a world can use, and their size.
const GOBO_LAYERS: u32 = 4;
const GOBO_SIZE: u32 = 128;

/// A node's picture drawn into a gobo layer.
const GOBO_BLIT: &str = r#"
@group(0) @binding(0) var picture: texture_2d<f32>;
@group(0) @binding(1) var picture_sampler: sampler;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fs(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(textureSampleLevel(picture, picture_sampler, p.xy / 128.0, 0.0).rgb, 1.0);
}
"#;

const COMMON: &str = r#"
struct LightU { pos: vec4<f32>, color: vec4<f32>, dir: vec4<f32>, spot: vec4<f32> };
struct Frame {
    view_proj: mat4x4<f32>,
    // xyz: eye position; w: seconds.
    eye: vec4<f32>,
    // rgb: ambient; w: haze.
    ambient: vec4<f32>,
    counts: vec4<u32>,
    // The smoke box: xyz its lowest corner, w 1 when there is smoke; xyz its size.
    smoke_min: vec4<f32>,
    smoke_size: vec4<f32>,
    lights: array<LightU, 32>,
    // World to clip space for the shadowed spots' depth maps.
    shadows: array<mat4x4<f32>, 4>,
    // Clip to world, for the smoke pass's rays.
    inv_view_proj: mat4x4<f32>,
};
@group(0) @binding(0) var<uniform> frame: Frame;
@group(0) @binding(5) var shadow_tex: texture_depth_2d_array;
@group(0) @binding(6) var shadow_sampler: sampler_comparison;

// How much of shadowed spot `layer` (1 and up; 0 not shadowed) reaches `x`: 1 lit, 0 blocked.
fn shadow(layer: f32, x: vec3<f32>) -> f32 {
    let l = i32(layer + 0.5) - 1;
    if (l < 0) { return 1.0; }
    let c = frame.shadows[l] * vec4<f32>(x, 1.0);
    if (c.w <= 1e-4) { return 1.0; }
    let n = c.xyz / c.w;
    let uv = vec2<f32>(n.x * 0.5 + 0.5, 0.5 - n.y * 0.5);
    if (any(uv < vec2<f32>(0.0)) || any(uv > vec2<f32>(1.0)) || n.z > 1.0) { return 1.0; }
    return textureSampleCompareLevel(shadow_tex, shadow_sampler, uv, l, n.z - 0.0002);
}
@group(0) @binding(2) var smoke_tex: texture_3d<f32>;
@group(0) @binding(3) var smoke_sampler: sampler;

// Simulated smoke at a point (0 outside the box or without one).
fn smoke_at(x: vec3<f32>) -> f32 {
    if (frame.smoke_min.w < 0.5) { return 0.0; }
    let uvw = (x - frame.smoke_min.xyz) / frame.smoke_size.xyz;
    if (any(uvw < vec3<f32>(0.0)) || any(uvw > vec3<f32>(1.0))) { return 0.0; }
    return max(textureSampleLevel(smoke_tex, smoke_sampler, uvw, 0.0).a, 0.0);
}

fn hash3(p: vec3<f32>) -> f32 {
    let q = fract(p * 0.3183099 + vec3<f32>(0.1, 0.2, 0.3));
    let r = q * 17.0;
    return fract(r.x * r.y * r.z * (r.x + r.y + r.z));
}

fn noise3(p: vec3<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    return mix(
        mix(mix(hash3(i), hash3(i + vec3(1.0, 0.0, 0.0)), u.x), mix(hash3(i + vec3(0.0, 1.0, 0.0)), hash3(i + vec3(1.0, 1.0, 0.0)), u.x), u.y),
        mix(mix(hash3(i + vec3(0.0, 0.0, 1.0)), hash3(i + vec3(1.0, 0.0, 1.0)), u.x), mix(hash3(i + vec3(0.0, 1.0, 1.0)), hash3(i + vec3(1.0, 1.0, 1.0)), u.x), u.y),
        u.z);
}

@group(0) @binding(4) var gobo_tex: texture_2d_array<f32>;

// Surfaces write their colour and how far they are from the eye (for the smoke pass).
struct FOut { @location(0) color: vec4<f32>, @location(1) dist: vec4<f32> };

fn distance_to(world: vec3<f32>) -> vec4<f32> {
    return vec4<f32>(length(world - frame.eye.xyz), 0.0, 0.0, 1.0);
}

// A beam's pattern across its cross-section, `uv0` in the unit disk, turned by `angle`:
// 0 open, 1 dots, 2 breakup, 3 lines, 4 star, 5 ring, 6 and up a node's picture (layer - 6).
fn gobo(pattern: f32, angle: f32, uv0: vec2<f32>) -> f32 {
    let p = i32(pattern + 0.5);
    if (p <= 0) { return 1.0; }
    let c = cos(angle);
    let s = sin(angle);
    let uv = vec2<f32>(c * uv0.x - s * uv0.y, s * uv0.x + c * uv0.y);
    let r = length(uv);
    if (p == 1) {
        let g = fract(uv * 2.5 + 0.5) - 0.5;
        return 1.0 - smoothstep(0.2, 0.28, length(g));
    }
    if (p == 2) {
        return smoothstep(0.42, 0.58, noise3(vec3<f32>(uv * 3.0, 0.5)));
    }
    if (p == 3) {
        return smoothstep(0.35, 0.5, abs(fract(uv.x * 2.5) - 0.5) * 2.0);
    }
    if (p == 4) {
        let a = atan2(uv.y, uv.x);
        return max(smoothstep(0.85, 0.93, abs(cos(a * 3.0))), 1.0 - smoothstep(0.08, 0.12, r));
    }
    if (p == 5) {
        return 1.0 - smoothstep(0.07, 0.12, abs(r - 0.6));
    }
    let t = textureSampleLevel(gobo_tex, smoke_sampler, uv * 0.5 + 0.5, p - 6, 0.0).rgb;
    return clamp(dot(t, vec3<f32>(0.2126, 0.7152, 0.0722)), 0.0, 1.0);
}

// The gobo at `rel` (from the apex) in a cone along `axis` whose half angle has tangent `k`.
fn gobo_at(pattern: f32, angle: f32, axis: vec3<f32>, rel: vec3<f32>, k: f32) -> f32 {
    if (pattern < 0.5) { return 1.0; }
    let up = select(vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(1.0, 0.0, 0.0), abs(axis.y) > 0.99);
    let x = normalize(cross(up, axis));
    let y = cross(axis, x);
    let along = max(dot(rel, axis), 1e-4);
    return gobo(pattern, angle, vec2<f32>(dot(rel, x), dot(rel, y)) / (along * max(k, 1e-4)));
}
"#;

/// Lighting for surfaces: ambient, then every light (point, sun, spot), then emissive.
const LIGHTING: &str = r#"
fn shade(world: vec3<f32>, normal: vec3<f32>, albedo: vec3<f32>, roughness: f32, emissive: f32) -> vec3<f32> {
    let view = normalize(frame.eye.xyz - world);
    // Two-sided: a surface seen from behind (a plane from below) is lit as its near side.
    var n = normalize(normal);
    if (dot(n, view) < 0.0) { n = -n; }
    let rough = clamp(roughness, 0.02, 1.0);
    let shininess = mix(256.0, 4.0, rough);
    let spec_amount = mix(0.6, 0.03, rough);
    var lit = frame.ambient.rgb * albedo;
    for (var k = 0u; k < frame.counts.x; k = k + 1u) {
        let l = frame.lights[k];
        var dir: vec3<f32>;
        var falloff = 1.0;
        if (l.pos.w > 0.5 && l.pos.w < 1.5) {
            dir = normalize(l.pos.xyz);
        } else {
            let to = l.pos.xyz - world;
            let d = length(to);
            dir = to / max(d, 1e-4);
            let f = clamp(1.0 - pow(d / max(l.color.w, 1e-3), 4.0), 0.0, 1.0);
            falloff = f * f / (d * d + 1.0);
            if (l.pos.w > 1.5) {
                // A spot: inside its cone, softly to the edge.
                let c = dot(-dir, l.dir.xyz);
                falloff = falloff * smoothstep(l.dir.w, l.spot.x, c);
                falloff = falloff * shadow(l.spot.w, world + n * 0.02);
                if (l.spot.y > 0.5) {
                    let ch = l.dir.w;
                    let k = sqrt(max(1.0 - ch * ch, 0.0)) / max(ch, 1e-4);
                    falloff = falloff * gobo_at(l.spot.y, l.spot.z, l.dir.xyz, world - l.pos.xyz, k);
                }
            }
        }
        let diffuse = max(dot(n, dir), 0.0);
        let h = normalize(dir + view);
        let spec = select(0.0, pow(max(dot(n, h), 0.0), shininess) * spec_amount, diffuse > 0.0);
        lit = lit + l.color.rgb * falloff * (albedo * diffuse + vec3<f32>(spec));
    }
    return lit + albedo * emissive;
}

// Light the haze between the eye and `world` scatters toward the eye: from point lights (the
// closed form of a point light's in-scatter along a ray in an even medium), suns (forward
// scattering, toward them) and the room's ambient. Spots are left to their beams.
fn airlight(world: vec3<f32>) -> vec3<f32> {
    let haze = frame.ambient.w;
    if (haze <= 0.0) { return vec3<f32>(0.0); }
    let o = frame.eye.xyz;
    let ray = world - o;
    let len = length(ray);
    let d = ray / max(len, 1e-4);
    var sum = frame.ambient.rgb * len * 0.05;
    for (var k = 0u; k < frame.counts.x; k = k + 1u) {
        let l = frame.lights[k];
        if (l.pos.w < 0.5) {
            let b = dot(l.pos.xyz - o, d);
            // Softened near the light like the surfaces' falloff (1 / (d^2 + 1)).
            let h = sqrt(dot(l.pos.xyz - o - d * b, l.pos.xyz - o - d * b) + 1.0);
            let s = (atan((len - b) / h) - atan(-b / h)) / h;
            sum = sum + l.color.rgb * s * 0.003;
        } else if (l.pos.w < 1.5) {
            let g = 0.5;
            let cos_t = dot(normalize(l.pos.xyz), d);
            let phase = (1.0 - g * g) / pow(1.0 + g * g - 2.0 * g * cos_t, 1.5);
            sum = sum + l.color.rgb * len * phase * 0.004;
        }
    }
    return sum * haze;
}
"#;

const SURFACE: &str = r#"
@group(0) @binding(1) var light_tex: texture_2d<f32>;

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
    // An LED pixel coloured from a node: its colour is in the light texture.
    if (v.material.z > 0.5) {
        let led = textureLoad(light_tex, vec2<i32>(i32(v.material.y), 0), 0).rgb;
        o.color = vec4<f32>(led, v.color.a);
    }
    return o;
}

@fragment
fn fs(i: VOut) -> FOut {
    return FOut(vec4<f32>(shade(i.world, i.normal, i.color.rgb, i.material.x, i.color.a) + airlight(i.world), 1.0), distance_to(i.world));
}
"#;

/// Model parts with a base colour texture.
const TEXTURED: &str = r#"
@group(1) @binding(0) var base_tex: texture_2d<f32>;
@group(1) @binding(1) var base_sampler: sampler;

struct TIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(11) uv: vec2<f32>,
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
struct TOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec4<f32>,
    @location(3) material: vec4<f32>,
    @location(4) uv: vec2<f32>,
};

@vertex
fn vs(v: TIn) -> TOut {
    let m = mat4x4<f32>(v.m0, v.m1, v.m2, v.m3);
    let wp = m * vec4<f32>(v.pos, 1.0);
    var o: TOut;
    o.clip = frame.view_proj * wp;
    o.world = wp.xyz;
    o.normal = mat3x3<f32>(v.n0.xyz, v.n1.xyz, v.n2.xyz) * v.normal;
    o.color = v.color;
    o.material = v.material;
    o.uv = v.uv;
    return o;
}

@fragment
fn fs(i: TOut) -> FOut {
    let albedo = i.color.rgb * textureSample(base_tex, base_sampler, i.uv).rgb;
    return FOut(vec4<f32>(shade(i.world, i.normal, albedo, i.material.x, i.color.a) + airlight(i.world), 1.0), distance_to(i.world));
}
"#;

const SCREEN: &str = r#"
struct Screen { model: mat4x4<f32>, level: vec4<f32> };
@group(1) @binding(0) var<uniform> screen: Screen;
@group(1) @binding(1) var picture: texture_2d<f32>;
@group(1) @binding(2) var picture_sampler: sampler;

struct SOut { @builtin(position) clip: vec4<f32>, @location(0) uv: vec2<f32>, @location(1) world: vec3<f32> };

@vertex
fn vs(@builtin(vertex_index) i: u32) -> SOut {
    var corners = array<vec2<f32>, 6>(vec2(-0.5, -0.5), vec2(0.5, -0.5), vec2(0.5, 0.5), vec2(-0.5, -0.5), vec2(0.5, 0.5), vec2(-0.5, 0.5));
    let c = corners[i];
    var o: SOut;
    let w = screen.model * vec4<f32>(c, 0.0, 1.0);
    o.clip = frame.view_proj * w;
    o.world = w.xyz;
    o.uv = c + vec2<f32>(0.5);
    return o;
}

@fragment
fn fs(i: SOut) -> FOut {
    return FOut(vec4<f32>(textureSample(picture, picture_sampler, i.uv).rgb * screen.level.x, 1.0), distance_to(i.world));
}
"#;

const BEAM: &str = r#"
struct BIn {
    @location(0) pos: vec3<f32>,
    // xyz: apex; w: tan of the half angle.
    @location(1) apex: vec4<f32>,
    // xyz: axis (unit); w: length.
    @location(2) axis: vec4<f32>,
    // rgb: light per unit of cross-section; a: softness.
    @location(3) color: vec4<f32>,
    @location(4) side: vec4<f32>,
};
struct BOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) apex: vec4<f32>,
    @location(2) axis: vec4<f32>,
    @location(3) color: vec4<f32>,
    // x: gobo; y: its turn.
    @location(4) side: vec4<f32>,
};

@vertex
fn vs(v: BIn) -> BOut {
    // The unit cone (apex at 0, base radius 1 at z = -1) placed along the axis.
    let up = select(vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(1.0, 0.0, 0.0), abs(v.axis.y) > 0.99);
    let x = normalize(cross(up, v.axis.xyz));
    let y = cross(v.axis.xyz, x);
    // A little wider than the cone so its soft edge isn't clipped.
    let r = v.apex.w * v.axis.w * 1.05;
    let p = v.apex.xyz + x * v.pos.x * r + y * v.pos.y * r + v.axis.xyz * v.pos.z * v.axis.w;
    var o: BOut;
    o.clip = frame.view_proj * vec4<f32>(p, 1.0);
    o.world = p;
    o.apex = v.apex;
    o.axis = v.axis;
    o.color = v.color;
    o.side = v.side;
    return o;
}

@fragment
fn fs(i: BOut) -> @location(0) vec4<f32> {
    let o = frame.eye.xyz;
    let d = normalize(i.world - o);
    let a = i.apex.xyz;
    let v = i.axis.xyz;
    let k = i.apex.w;
    let len = i.axis.w;
    // The stretch of the ray inside the cone: between the roots of the cone's quadratic
    // (or beyond the far root, if the stretch between them is outside), clipped to the apex
    // and the far end, and starting no nearer than this face.
    let t_in = length(i.world - o);
    let c2 = 1.0 / (1.0 + k * k);
    let co = o - a;
    let dv = dot(d, v);
    let cov = dot(co, v);
    let qa = dv * dv - c2;
    let qb = 2.0 * (dv * cov - dot(d, co) * c2);
    let qc = cov * cov - dot(co, co) * c2;
    var t0 = t_in;
    var t1 = t_in + 2.0 * len;
    let disc = qb * qb - 4.0 * qa * qc;
    if (disc > 0.0 && abs(qa) > 1e-6) {
        let s = sqrt(disc);
        let lo = min((-qb - s) / (2.0 * qa), (-qb + s) / (2.0 * qa));
        let hi = max((-qb - s) / (2.0 * qa), (-qb + s) / (2.0 * qa));
        let m = o + d * (0.5 * (lo + hi)) - a;
        let m_along = dot(m, v);
        let inside = m_along > 0.0 && length(m - v * m_along) <= m_along * k;
        if (inside) { t0 = max(t0, lo); t1 = min(t1, hi); } else { t0 = max(t0, hi); }
    }
    if (abs(dv) > 1e-5) {
        let t_apex = -cov / dv;
        let t_cap = (len - cov) / dv;
        if (dv > 0.0) { t0 = max(t0, t_apex); t1 = min(t1, t_cap); } else { t0 = max(t0, t_cap); t1 = min(t1, t_apex); }
    }
    let span = max(t1 - t0, 0.0);
    let t_in2 = t0;
    // 8 steps through each beam: the lean tier (ADR-83).
    let step = span / f32(8u);
    let haze = frame.ambient.w;
    let time = frame.eye.w;
    // Henyey-Greenstein, g = 0.5: light scattered from along the beam toward the eye.
    let g = 0.5;
    let cos_t = dot(v, -d);
    let phase = (1.0 - g * g) / pow(1.0 + g * g - 2.0 * g * cos_t, 1.5);
    var sum = 0.0;
    for (var s = 0u; s < 8u; s = s + 1u) {
        let x = o + d * (t_in2 + (f32(s) + 0.5) * step);
        let along = dot(x - a, v);
        if (along <= 0.0 || along > len) { continue; }
        let radial = length(x - a - v * along);
        let edge = along * k;
        let soft = max(i.color.a, 0.02);
        let across = (1.0 - smoothstep(1.0 - soft, 1.0, radial / max(edge, 1e-4))) * gobo_at(i.side.x, i.side.y, v, x - a, k) * shadow(i.side.z, x);
        // The light spreads over the beam's cross-section as it travels.
        let area = 3.14159 * edge * edge + 0.01;
        let density = haze * (0.55 + 0.9 * noise3(x * 0.8 + vec3<f32>(0.0, time * 0.15, time * 0.07)));
        sum = sum + across * density / area;
    }
    let light = i.color.rgb * sum * step * phase * 0.015;
    return vec4<f32>(light, 0.0);
}
"#;

/// The simulated smoke, drawn after the scene: marched from where the view enters the smoke box
/// to the nearest surface (from the distance the surfaces wrote), front to back. It scatters
/// the light of every point light, sun and the room's ambient along the way, and of each spot
/// inside its cone (with its gobo and shadow), and dims what's behind it.
const SMOKE: &str = r#"
@group(1) @binding(0) var dist_tex: texture_2d<f32>;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}

// How much smoke dims and scatters, per unit of density per metre.
const EXTINCTION: f32 = 0.9;
const STEPS: u32 = 24u;

// Henyey-Greenstein, g = 0.35, scaled so even scattering is 1. `c`: cosine between the light's
// travel and the way to the eye.
fn fog_phase(c: f32) -> f32 {
    let g = 0.35;
    return (1.0 - g * g) / pow(1.0 + g * g - 2.0 * g * c, 1.5);
}

// Interleaved gradient noise: an even spread of offsets between neighbouring pixels.
fn pixel_hash(p: vec2<f32>) -> f32 {
    return fract(52.9829189 * fract(dot(p, vec2<f32>(0.06711056, 0.00583715))));
}

// The light at `x` from the room, point lights and suns, toward the eye along `d`.
fn room_light(x: vec3<f32>, d: vec3<f32>) -> vec3<f32> {
    let glow = frame.smoke_size.w;
    var sum = frame.ambient.rgb * (1.0 + 12.0 * glow) + vec3<f32>(0.004 * glow);
    for (var k = 0u; k < frame.counts.x; k = k + 1u) {
        let l = frame.lights[k];
        if (l.pos.w < 0.5) {
            let to = l.pos.xyz - x;
            let dist = length(to);
            let f = clamp(1.0 - pow(dist / max(l.color.w, 1e-3), 4.0), 0.0, 1.0);
            sum = sum + l.color.rgb * (0.35 * f * f / (dist * dist + 1.0)) * fog_phase(dot(to / max(dist, 1e-4), d));
        } else if (l.pos.w < 1.5) {
            sum = sum + l.color.rgb * fog_phase(dot(normalize(l.pos.xyz), d));
        }
    }
    return sum;
}

@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    if (frame.smoke_min.w < 0.5) { return vec4<f32>(0.0); }
    let size = vec2<f32>(f32(frame.counts.y), f32(frame.counts.z));
    let ndc = vec2<f32>(pos.x / size.x * 2.0 - 1.0, 1.0 - pos.y / size.y * 2.0);
    let far = frame.inv_view_proj * vec4<f32>(ndc, 1.0, 1.0);
    let o = frame.eye.xyz;
    let d = normalize(far.xyz / far.w - o);
    let surface = textureLoad(dist_tex, vec2<i32>(pos.xy), 0).r;
    let lo = (frame.smoke_min.xyz - o) / d;
    let hi = (frame.smoke_min.xyz + frame.smoke_size.xyz - o) / d;
    let t_near = max(max(max(min(lo.x, hi.x), min(lo.y, hi.y)), min(lo.z, hi.z)), 0.0);
    let t_far = min(min(min(max(lo.x, hi.x), max(lo.y, hi.y)), max(lo.z, hi.z)), surface);
    if (t_far <= t_near) { return vec4<f32>(0.0); }
    let step = (t_far - t_near) / f32(STEPS);
    // A different offset per pixel (and frame): banding becomes fine grain.
    let jitter = pixel_hash(pos.xy + vec2<f32>(5.588238 * f32(u32(frame.eye.w * 60.0) % 64u)));
    var trans = 1.0;
    var col = vec3<f32>(0.0);
    // How much gets through to the start of each step, for the spots below.
    var through: array<f32, 25>;
    through[0] = 1.0;
    for (var s = 0u; s < STEPS; s = s + 1u) {
        let x = o + d * (t_near + (f32(s) + jitter) * step);
        let rho = smoke_at(x);
        if (rho > 1e-4) {
            let tau = rho * EXTINCTION * step;
            let a = 1.0 - exp(-tau);
            col = col + trans * a * room_light(x, d);
            trans = trans * exp(-tau);
        }
        through[s + 1u] = trans;
    }
    // Spots: only inside their cones, where they light the smoke (with gobo and shadow).
    for (var k = 0u; k < frame.counts.x; k = k + 1u) {
        let l = frame.lights[k];
        if (l.pos.w < 1.5) { continue; }
        let a = l.pos.xyz;
        let v = l.dir.xyz;
        let ch = l.dir.w;
        let kk = sqrt(max(1.0 - ch * ch, 0.0)) / max(ch, 1e-4);
        let c2 = 1.0 / (1.0 + kk * kk);
        let co = o - a;
        let dv = dot(d, v);
        let cov = dot(co, v);
        let qa = dv * dv - c2;
        let qb = 2.0 * (dv * cov - dot(d, co) * c2);
        let qc = cov * cov - dot(co, co) * c2;
        var t0 = t_near;
        var t1 = t_far;
        let disc = qb * qb - 4.0 * qa * qc;
        if (disc <= 0.0 || abs(qa) < 1e-6) { continue; }
        let sq = sqrt(disc);
        let r0 = min((-qb - sq) / (2.0 * qa), (-qb + sq) / (2.0 * qa));
        let r1 = max((-qb - sq) / (2.0 * qa), (-qb + sq) / (2.0 * qa));
        let m = o + d * (0.5 * (r0 + r1)) - a;
        let m_along = dot(m, v);
        if (m_along > 0.0 && length(m - v * m_along) <= m_along * kk) { t0 = max(t0, r0); t1 = min(t1, r1); } else { t0 = max(t0, r1); }
        if (abs(dv) > 1e-5) {
            let t_apex = -cov / dv;
            if (dv > 0.0) { t0 = max(t0, t_apex); } else { t1 = min(t1, t_apex); }
        }
        if (t1 <= t0) { continue; }
        let span = (t1 - t0) / 4.0;
        for (var s = 0u; s < 4u; s = s + 1u) {
            let t = t0 + (f32(s) + jitter) * span;
            let x = o + d * t;
            let rho = smoke_at(x);
            if (rho < 1e-4) { continue; }
            let to = a - x;
            let dist = length(to);
            let f = clamp(1.0 - pow(dist / max(l.color.w, 1e-3), 4.0), 0.0, 1.0);
            let cone = smoothstep(l.dir.w, l.spot.x, dot(-to / max(dist, 1e-4), v));
            let lit = l.color.rgb * (f * f / (dist * dist + 1.0)) * cone * gobo_at(l.spot.y, l.spot.z, v, x - a, kk) * shadow(l.spot.w, x);
            let at = clamp(u32((t - t_near) / step), 0u, STEPS);
            col = col + through[at] * rho * EXTINCTION * span * lit * fog_phase(dot(to / max(dist, 1e-4), d));
        }
    }
    return vec4<f32>(col, 1.0 - trans);
}
"#;

const LASER: &str = r#"
struct LIn { @location(0) pos: vec3<f32>, @location(1) color: vec4<f32> };
struct LOut { @builtin(position) clip: vec4<f32>, @location(0) color: vec4<f32>, @location(1) world: vec3<f32> };

@vertex
fn vs(v: LIn) -> LOut {
    var o: LOut;
    o.clip = frame.view_proj * vec4<f32>(v.pos, 1.0);
    o.color = v.color;
    o.world = v.pos;
    return o;
}

@fragment
fn fs(i: LOut) -> @location(0) vec4<f32> {
    // a: -1..1 across the ribbon: bright core, soft sides. A beam shows where there's haze or
    // smoke to catch it.
    let across = 1.0 - abs(i.color.a);
    let caught = 0.08 + 0.9 * (frame.ambient.w + smoke_at(i.world));
    return vec4<f32>(i.color.rgb * across * across * caught, 0.0);
}
"#;

const SAMPLE: &str = r#"
struct Line { from_to: vec4<f32>, range: vec4<f32> };
@group(0) @binding(0) var<uniform> line: Line;
@group(0) @binding(1) var picture: texture_2d<f32>;
@group(0) @binding(2) var picture_sampler: sampler;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fs(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    // Texel `start + i` is pixel i of the strip: sampled at its place along the line.
    let i = floor(p.x) - line.range.x;
    let t = (i + 0.5) / max(line.range.y, 1.0);
    let uv = mix(line.from_to.xy, line.from_to.zw, t);
    return vec4<f32>(textureSampleLevel(picture, picture_sampler, uv, 0.0).rgb, 1.0);
}
"#;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Vertex {
    pos: [f32; 3],
    normal: [f32; 3],
}

/// A model vertex with texture coordinates.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct TexVertex {
    pos: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Instance {
    model: [[f32; 4]; 4],
    normal: [[f32; 4]; 3],
    /// rgb, emissive.
    color: [f32; 4],
    /// roughness, light texture index, 1 = colour from the light texture.
    material: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct LightU {
    /// xyz: position, or direction toward the light (suns); w: 0 point, 1 sun, 2 spot.
    pos: [f32; 4],
    /// rgb x intensity, w: range.
    color: [f32; 4],
    /// Spots: xyz the axis, w the cosine of the outer edge.
    dir: [f32; 4],
    /// Spots: x the cosine where the soft edge starts.
    spot: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct FrameU {
    view_proj: [[f32; 4]; 4],
    eye: [f32; 4],
    ambient: [f32; 4],
    counts: [u32; 4],
    smoke_min: [f32; 4],
    smoke_size: [f32; 4],
    lights: [LightU; MAX_LIGHTS],
    shadows: [[[f32; 4]; 4]; SHADOWS],
    inv_view_proj: [[f32; 4]; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct BeamInstance {
    apex: [f32; 4],
    axis: [f32; 4],
    color: [f32; 4],
    side: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct LaserVertex {
    pos: [f32; 3],
    color: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct ScreenU {
    model: [[f32; 4]; 4],
    level: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct LineU {
    from_to: [f32; 4],
    range: [f32; 4],
}

struct MeshGpu {
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    count: u32,
}

/// One render's buffers and targets.
struct Slot {
    uniforms: wgpu::Buffer,
    instances: wgpu::Buffer,
    capacity: usize,
    size: [u32; 2],
    color: wgpu::TextureView,
    depth: wgpu::TextureView,
    /// Each pixel's distance to the nearest surface (multisampled, and resolved).
    dist: wgpu::TextureView,
    dist_resolved: wgpu::TextureView,
    /// LED pixel colours, one texel each, and how many it holds.
    light: wgpu::Texture,
    light_view: wgpu::TextureView,
    light_len: u32,
    /// Seen this frame (slots not used for a while are dropped).
    used: u64,
}

pub struct WorldRenderer {
    pipeline: wgpu::RenderPipeline,
    screen_pipeline: wgpu::RenderPipeline,
    beam_pipeline: wgpu::RenderPipeline,
    laser_pipeline: wgpu::RenderPipeline,
    smoke_pipeline: wgpu::RenderPipeline,
    smoke_layout: wgpu::BindGroupLayout,
    textured_pipeline: wgpu::RenderPipeline,
    texture_layout: wgpu::BindGroupLayout,
    /// Shadowed spots: the scene's depth from each, for plain and textured vertices.
    shadow_pipelines: [wgpu::RenderPipeline; 2],
    shadow_layout: wgpu::BindGroupLayout,
    _shadow_texture: wgpu::Texture,
    shadow_view: wgpu::TextureView,
    shadow_layers: Vec<wgpu::TextureView>,
    shadow_sampler: wgpu::Sampler,
    /// Node gobos: each frame's node pictures, drawn into the layers of one texture.
    gobo_pipeline: wgpu::RenderPipeline,
    _gobo_texture: wgpu::Texture,
    gobo_view: wgpu::TextureView,
    gobo_layers: Vec<wgpu::TextureView>,
    sample_pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    screen_layout: wgpu::BindGroupLayout,
    sample_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    /// For model textures, which tile.
    repeat_sampler: wgpu::Sampler,
    solver: smoke::Solver,
    /// Each World node's smoke, by node.
    smokes: HashMap<u64, smoke::Smoke>,
    no_smoke: wgpu::TextureView,
    meshes: Vec<MeshGpu>,
    cone: MeshGpu,
    /// glTF models by file, each part with its base colour and texture; `None` if it failed to
    /// load.
    models: HashMap<std::path::PathBuf, Option<Vec<(MeshGpu, [f32; 3], Option<wgpu::BindGroup>)>>>,
    slots: HashMap<u64, Slot>,
    frame: u64,
}

/// What a world render needs to know about the moment and the other nodes.
pub struct Moment<'a> {
    pub seconds: f64,
    pub beat: f64,
    pub beats_per_bar: u32,
    /// Node pictures (for strips and screens).
    pub picture: &'a dyn Fn(NodeRef) -> Option<&'a wgpu::TextureView>,
    /// Whose smoke this is (the World node), and whether this render moves it on.
    pub smoke: u64,
    pub step_smoke: bool,
    /// Where models' relative paths start.
    pub project_dir: Option<&'a std::path::Path>,
}

fn uniform_entry(binding: u32, visibility: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
        count: None,
    }
}

fn texture_entry(binding: u32, visibility: wgpu::ShaderStages, filterable: bool) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn sampler_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
        count: None,
    }
}

/// Over the scene: added on, depth-tested but not written.
fn additive() -> wgpu::BlendState {
    wgpu::BlendState {
        color: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::One, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Add },
        alpha: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Zero, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Add },
    }
}

impl WorldRenderer {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let both = wgpu::ShaderStages::VERTEX_FRAGMENT;
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("world"),
            entries: &[
                uniform_entry(0, both),
                texture_entry(1, wgpu::ShaderStages::VERTEX, false),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D3,
                        multisampled: false,
                    },
                    count: None,
                },
                sampler_entry(3),
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 6,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                    count: None,
                },
            ],
        });
        let screen_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("world screen"),
            entries: &[uniform_entry(0, both), texture_entry(1, wgpu::ShaderStages::FRAGMENT, true), sampler_entry(2)],
        });
        let sample_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("world led sample"),
            entries: &[uniform_entry(0, wgpu::ShaderStages::FRAGMENT), texture_entry(1, wgpu::ShaderStages::FRAGMENT, true), sampler_entry(2)],
        });
        let module = |label: &str, body: &str| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(format!("{COMMON}{body}").into()),
            })
        };
        let pipeline_layout = |layouts: &[Option<&wgpu::BindGroupLayout>]| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("world"), bind_group_layouts: layouts, immediate_size: 0 })
        };
        let depth = |write: bool| wgpu::DepthStencilState {
            format: DEPTH,
            depth_write_enabled: Some(write),
            depth_compare: Some(wgpu::CompareFunction::Less),
            stencil: Default::default(),
            bias: Default::default(),
        };
        let multisample = wgpu::MultisampleState { count: SAMPLES, ..Default::default() };

        let surface = module("world surfaces", &format!("{LIGHTING}{SURFACE}"));
        let vertex_attrs = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3];
        let instance_attrs = wgpu::vertex_attr_array![
            2 => Float32x4, 3 => Float32x4, 4 => Float32x4, 5 => Float32x4,
            6 => Float32x4, 7 => Float32x4, 8 => Float32x4,
            9 => Float32x4, 10 => Float32x4
        ];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("world surfaces"),
            layout: Some(&pipeline_layout(&[Some(&layout)])),
            vertex: wgpu::VertexState {
                module: &surface,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[
                    Some(wgpu::VertexBufferLayout { array_stride: size_of::<Vertex>() as u64, step_mode: wgpu::VertexStepMode::Vertex, attributes: &vertex_attrs }),
                    Some(wgpu::VertexBufferLayout { array_stride: size_of::<Instance>() as u64, step_mode: wgpu::VertexStepMode::Instance, attributes: &instance_attrs }),
                ],
            },
            fragment: Some(wgpu::FragmentState {
                module: &surface,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL }), Some(wgpu::ColorTargetState { format: DIST, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            primitive: wgpu::PrimitiveState { cull_mode: None, ..Default::default() },
            depth_stencil: Some(depth(true)),
            multisample,
            multiview_mask: None,
            cache: None,
        });

        let screen = module("world screens", SCREEN);
        let screen_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("world screens"),
            layout: Some(&pipeline_layout(&[Some(&layout), Some(&screen_layout)])),
            vertex: wgpu::VertexState { module: &screen, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState {
                module: &screen,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL }), Some(wgpu::ColorTargetState { format: DIST, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            primitive: wgpu::PrimitiveState { cull_mode: None, ..Default::default() },
            depth_stencil: Some(depth(true)),
            multisample,
            multiview_mask: None,
            cache: None,
        });

        let beam = module("world beams", BEAM);
        let cone_attrs = wgpu::vertex_attr_array![0 => Float32x3];
        let beam_attrs = wgpu::vertex_attr_array![1 => Float32x4, 2 => Float32x4, 3 => Float32x4, 4 => Float32x4];
        let beam_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("world beams"),
            layout: Some(&pipeline_layout(&[Some(&layout)])),
            vertex: wgpu::VertexState {
                module: &beam,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[
                    Some(wgpu::VertexBufferLayout { array_stride: size_of::<Vertex>() as u64, step_mode: wgpu::VertexStepMode::Vertex, attributes: &cone_attrs }),
                    Some(wgpu::VertexBufferLayout { array_stride: size_of::<BeamInstance>() as u64, step_mode: wgpu::VertexStepMode::Instance, attributes: &beam_attrs }),
                ],
            },
            fragment: Some(wgpu::FragmentState {
                module: &beam,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format, blend: Some(additive()), write_mask: wgpu::ColorWrites::ALL }), Some(wgpu::ColorTargetState { format: DIST, blend: None, write_mask: wgpu::ColorWrites::empty() })],
            }),
            // Only the faces toward the camera, so each beam is counted once. The clip-space Y
            // flip turns counter-clockwise faces clockwise.
            primitive: wgpu::PrimitiveState { front_face: wgpu::FrontFace::Cw, cull_mode: Some(wgpu::Face::Back), ..Default::default() },
            depth_stencil: Some(depth(false)),
            multisample,
            multiview_mask: None,
            cache: None,
        });

        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("world model texture"),
            entries: &[texture_entry(0, wgpu::ShaderStages::FRAGMENT, true), sampler_entry(1)],
        });
        let textured = module("world textured", &format!("{LIGHTING}{TEXTURED}"));
        let tex_vertex_attrs = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 11 => Float32x2];
        let textured_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("world textured"),
            layout: Some(&pipeline_layout(&[Some(&layout), Some(&texture_layout)])),
            vertex: wgpu::VertexState {
                module: &textured,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[
                    Some(wgpu::VertexBufferLayout { array_stride: size_of::<TexVertex>() as u64, step_mode: wgpu::VertexStepMode::Vertex, attributes: &tex_vertex_attrs }),
                    Some(wgpu::VertexBufferLayout { array_stride: size_of::<Instance>() as u64, step_mode: wgpu::VertexStepMode::Instance, attributes: &instance_attrs }),
                ],
            },
            fragment: Some(wgpu::FragmentState {
                module: &textured,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL }), Some(wgpu::ColorTargetState { format: DIST, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            primitive: wgpu::PrimitiveState { cull_mode: None, ..Default::default() },
            depth_stencil: Some(depth(true)),
            multisample,
            multiview_mask: None,
            cache: None,
        });
        let gobo_blit = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("world gobo"), source: wgpu::ShaderSource::Wgsl(GOBO_BLIT.into()) });
        let gobo_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("world gobo"),
            layout: Some(&pipeline_layout(&[Some(&texture_layout)])),
            vertex: wgpu::VertexState { module: &gobo_blit, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState {
                module: &gobo_blit,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: LIGHT_FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let gobo_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("world gobos"),
            size: wgpu::Extent3d { width: GOBO_SIZE, height: GOBO_SIZE, depth_or_array_layers: GOBO_LAYERS },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: LIGHT_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let gobo_view = gobo_texture.create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::D2Array), ..Default::default() });
        let gobo_layers = (0..GOBO_LAYERS)
            .map(|l| {
                gobo_texture.create_view(&wgpu::TextureViewDescriptor {
                    dimension: Some(wgpu::TextureViewDimension::D2),
                    base_array_layer: l,
                    array_layer_count: Some(1),
                    ..Default::default()
                })
            })
            .collect();
        let shadow_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("world shadow"),
            entries: &[uniform_entry(0, wgpu::ShaderStages::VERTEX)],
        });
        let shadow_module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("world shadow"), source: wgpu::ShaderSource::Wgsl(SHADOW_DEPTH.into()) });
        let shadow_instance_attrs = wgpu::vertex_attr_array![2 => Float32x4, 3 => Float32x4, 4 => Float32x4, 5 => Float32x4];
        let shadow_pos_attrs = wgpu::vertex_attr_array![0 => Float32x3];
        // One for plain vertices and one for textured ones (a wider stride).
        let shadow_pipelines = [size_of::<Vertex>(), size_of::<TexVertex>()].map(|stride| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("world shadow"),
                layout: Some(&pipeline_layout(&[Some(&shadow_layout)])),
                vertex: wgpu::VertexState {
                    module: &shadow_module,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[
                        Some(wgpu::VertexBufferLayout { array_stride: stride as u64, step_mode: wgpu::VertexStepMode::Vertex, attributes: &shadow_pos_attrs }),
                        Some(wgpu::VertexBufferLayout { array_stride: size_of::<Instance>() as u64, step_mode: wgpu::VertexStepMode::Instance, attributes: &shadow_instance_attrs }),
                    ],
                },
                fragment: None,
                primitive: wgpu::PrimitiveState { cull_mode: None, ..Default::default() },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::Less),
                    stencil: Default::default(),
                    bias: wgpu::DepthBiasState { constant: 2, slope_scale: 2.0, clamp: 0.0 },
                }),
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        });
        let shadow_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("world shadows"),
            size: wgpu::Extent3d { width: SHADOW_SIZE, height: SHADOW_SIZE, depth_or_array_layers: SHADOWS as u32 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let shadow_view = shadow_texture.create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::D2Array), ..Default::default() });
        let shadow_layers = (0..SHADOWS as u32)
            .map(|l| {
                shadow_texture.create_view(&wgpu::TextureViewDescriptor {
                    dimension: Some(wgpu::TextureViewDimension::D2),
                    base_array_layer: l,
                    array_layer_count: Some(1),
                    ..Default::default()
                })
            })
            .collect();
        let shadow_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("world shadows"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });
        let smoke_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("world smoke"),
            entries: &[texture_entry(0, wgpu::ShaderStages::FRAGMENT, false)],
        });
        let smoke_module = module("world smoke", SMOKE);
        let smoke_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("world smoke"),
            layout: Some(&pipeline_layout(&[Some(&layout), Some(&smoke_layout)])),
            vertex: wgpu::VertexState { module: &smoke_module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState {
                module: &smoke_module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                // Premultiplied: what it scatters, over what's behind dimmed by how thick it is.
                targets: &[Some(wgpu::ColorTargetState { format, blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING), write_mask: wgpu::ColorWrites::COLOR })],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let laser = module("world lasers", LASER);
        let laser_attrs = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x4];
        let laser_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("world lasers"),
            layout: Some(&pipeline_layout(&[Some(&layout)])),
            vertex: wgpu::VertexState {
                module: &laser,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout { array_stride: size_of::<LaserVertex>() as u64, step_mode: wgpu::VertexStepMode::Vertex, attributes: &laser_attrs })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &laser,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format, blend: Some(additive()), write_mask: wgpu::ColorWrites::ALL }), Some(wgpu::ColorTargetState { format: DIST, blend: None, write_mask: wgpu::ColorWrites::empty() })],
            }),
            primitive: wgpu::PrimitiveState { cull_mode: None, ..Default::default() },
            depth_stencil: Some(depth(false)),
            multisample,
            multiview_mask: None,
            cache: None,
        });

        let sample = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("world led sample"),
            source: wgpu::ShaderSource::Wgsl(SAMPLE.into()),
        });
        let sample_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("world led sample"),
            layout: Some(&pipeline_layout(&[Some(&sample_layout)])),
            vertex: wgpu::VertexState { module: &sample, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState {
                module: &sample,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: LIGHT_FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("world"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });
        let meshes = Shape::ALL.iter().map(|s| upload_mesh(device, &shape_mesh(*s))).collect();
        let cone = upload_mesh(device, &cone_mesh());
        Self {
            pipeline,
            screen_pipeline,
            beam_pipeline,
            laser_pipeline,
            smoke_pipeline,
            smoke_layout,
            textured_pipeline,
            texture_layout,
            shadow_pipelines,
            shadow_layout,
            _shadow_texture: shadow_texture,
            shadow_view,
            shadow_layers,
            shadow_sampler,
            gobo_pipeline,
            _gobo_texture: gobo_texture,
            gobo_view,
            gobo_layers,
            sample_pipeline,
            layout,
            screen_layout,
            sample_layout,
            sampler,
            repeat_sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("world model textures"),
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                address_mode_u: wgpu::AddressMode::Repeat,
                address_mode_v: wgpu::AddressMode::Repeat,
                ..Default::default()
            }),
            solver: smoke::Solver::new(device),
            smokes: HashMap::new(),
            no_smoke: smoke::empty(device),
            meshes,
            cone,
            models: HashMap::new(),
            slots: HashMap::new(),
            frame: 0,
        }
    }

    /// Call once per frame, before the encodes: forgets renders unused for a while.
    pub fn begin_frame(&mut self) {
        self.frame += 1;
        let frame = self.frame;
        self.slots.retain(|_, s| frame - s.used < 120);
    }

    /// The light texture of render `key` and how many LED pixels it holds (for L1's readback).
    pub fn light_texture(&self, key: u64) -> Option<(&wgpu::Texture, u32)> {
        self.slots.get(&key).map(|s| (&s.light, s.light_len))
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
        moment: &Moment,
    ) -> LightPlans {
        let mut plans = Vec::new();
        let mut dmx = Vec::new();
        // Surfaces: meshes by shape, then LED pixels as small boxes.
        let mut groups: Vec<Vec<Instance>> = vec![Vec::new(); Shape::ALL.len()];
        let col = |v: Vec3| [v.x, v.y, v.z, 0.0];
        let push = |groups: &mut Vec<Vec<Instance>>, shape: Shape, model: Mat4, color: [f32; 4], material: [f32; 4]| {
            let n = Mat3::from_mat4(model).inverse().transpose();
            groups[shape as usize].push(Instance {
                model: model.to_cols_array_2d(),
                normal: [col(n.x_axis), col(n.y_axis), col(n.z_axis)],
                color,
                material,
            });
        };
        let mut lines: Vec<LineU> = Vec::new();
        let mut line_sources: Vec<NodeRef> = Vec::new();
        let mut led_len = 0u32;
        let mut screens: Vec<(ScreenU, NodeRef)> = Vec::new();
        let mut beams: Vec<BeamInstance> = Vec::new();
        let mut laser_verts: Vec<LaserVertex> = Vec::new();
        // Spots that could have shadows: how bright, its light, its beam, and its view.
        let mut shadow_candidates: Vec<(f32, usize, Option<usize>, Mat4)> = Vec::new();
        // Node gobos this frame, by layer.
        let mut gobo_nodes: Vec<NodeRef> = Vec::new();
        let per_px = 2.0 * (eye.fov.to_radians() * 0.5).tan() / size[1].max(1) as f32;
        let mut lights = [LightU::default(); MAX_LIGHTS];
        let mut count = 0;
        // Beams show in haze (the smoke pass lights simulated smoke).
        let in_air = false;
        // Models: their objects' instances, by file, drawn after the shapes.
        let mut model_objects: Vec<(std::path::PathBuf, Instance)> = Vec::new();
        for o in &world.objects {
            match &o.kind {
                Kind::Mesh(m) if m.model.is_some() => {
                    let path = moment.project_dir.map_or_else(|| std::path::PathBuf::from(m.model.as_ref().unwrap()), |d| d.join(m.model.as_ref().unwrap()));
                    let model = o.transform.matrix();
                    let n = Mat3::from_mat4(model).inverse().transpose();
                    model_objects.push((path, Instance {
                        model: model.to_cols_array_2d(),
                        normal: [col(n.x_axis), col(n.y_axis), col(n.z_axis)],
                        color: [m.color[0], m.color[1], m.color[2], m.emissive],
                        material: [m.roughness, 0.0, 0.0, 0.0],
                    }));
                }
                Kind::Mesh(m) => push(&mut groups, m.shape, o.transform.matrix(), [m.color[0], m.color[1], m.color[2], m.emissive], [m.roughness, 0.0, 0.0, 0.0]),
                Kind::Light(l) if count < MAX_LIGHTS => {
                    let c = l.color.map(|c| c * l.intensity);
                    lights[count] = match l.kind {
                        LightKind::Point => LightU { pos: [o.transform.position[0], o.transform.position[1], o.transform.position[2], 0.0], color: [c[0], c[1], c[2], l.range], ..Default::default() },
                        LightKind::Directional => {
                            let to = -o.transform.forward();
                            LightU { pos: [to.x, to.y, to.z, 1.0], color: [c[0], c[1], c[2], 0.0], ..Default::default() }
                        }
                    };
                    count += 1;
                }
                Kind::Fixture(f) => {
                    let level = f.dimmer * World::strobe_level(f, moment.seconds);
                    let pos = Vec3::from(o.transform.position);
                    let axis = o.transform.forward();
                    match &f.kind {
                        FixtureKind::Beam { zoom, softness } => {
                            // Patched with a DMX layout to Art-Net or sACN: the real head moves too.
                            if let Some((patch, head)) = f.patch.and_then(|p| p.head.map(|h| (p, h))) {
                                if let Some(out) = world.outputs.iter().find(|o| o.id == patch.output && o.enabled) {
                                    let universe = out.universe.saturating_add(patch.strip as u16);
                                    let bytes = head.dmx(o.transform.rotation[0], o.transform.rotation[1], f, out.limit, &world.fixture_types);
                                    dmx.push(crate::lights::DmxFrame { output: out.clone(), universe, start: patch.start.clamp(1, 512) as u16, bytes });
                                }
                            }
                            let half = (zoom * 0.5).to_radians().clamp(0.002, 1.4);
                            let (gobo, turn) = match f.gobo {
                                Some(g) => {
                                    let code = match g.pattern {
                                        crate::world::GoboPattern::Node(n) if (moment.picture)(n).is_some() => match gobo_nodes.iter().position(|m| *m == n) {
                                            Some(l) => 6.0 + l as f32,
                                            None if gobo_nodes.len() < GOBO_LAYERS as usize => {
                                                gobo_nodes.push(n);
                                                5.0 + gobo_nodes.len() as f32
                                            }
                                            None => 0.0,
                                        },
                                        crate::world::GoboPattern::Node(_) => 0.0,
                                        p => p.code(),
                                    };
                                    let turns = moment.beat / moment.beats_per_bar.max(1) as f64 * g.spin as f64;
                                    (code, (turns.fract() * std::f64::consts::TAU) as f32)
                                }
                                None => (0.0, 0.0),
                            };
                            if count < MAX_LIGHTS {
                                let c = f.color.map(|c| c * level * BEAM_POWER);
                                lights[count] = LightU {
                                    pos: [pos.x, pos.y, pos.z, 2.0],
                                    color: [c[0], c[1], c[2], THROW],
                                    dir: [axis.x, axis.y, axis.z, half.cos()],
                                    spot: [(half * (1.0 - softness.clamp(0.0, 1.0) * 0.8)).cos(), gobo, turn, 0.0],
                                };
                                if level > 0.0 {
                                    let up = if axis.y.abs() > 0.99 { Vec3::X } else { Vec3::Y };
                                    let view = Mat4::look_to_rh(pos, axis, up);
                                    let proj = Mat4::perspective_rh((half * 2.0 * 1.15).min(3.0), 1.0, 0.1, THROW * 1.5);
                                    let score = level * (f.color[0] + f.color[1] + f.color[2]);
                                    let beam = (level > 0.0 && (world.haze > 0.0 || in_air)).then_some(beams.len());
                                    shadow_candidates.push((score, count, beam, proj * view));
                                }
                                count += 1;
                            }
                            if level > 0.0 && (world.haze > 0.0 || in_air) {
                                let c = f.color.map(|c| c * level * BEAM_POWER);
                                beams.push(BeamInstance {
                                    apex: [pos.x, pos.y, pos.z, half.tan()],
                                    axis: [axis.x, axis.y, axis.z, throw(pos, axis)],
                                    color: [c[0], c[1], c[2], *softness],
                                    side: [gobo, turn, 0.0, 0.0],
                                });
                            }
                        }
                        FixtureKind::Laser { pattern, beams: n, spread, speed } => {
                            let turn = (moment.beat / moment.beats_per_bar.max(1) as f64 * *speed as f64) as f32;
                            // Haze and smoke are added in the shader, along the beam.
                            let c = f.color.map(|c| c * level);
                            for dir in laser_directions(*pattern, *n, *spread, turn, o.transform.rotation_quat()) {
                                laser_ribbon(&mut laser_verts, pos, pos + dir * throw(pos, dir), eye.position, per_px, c);
                            }
                        }
                        FixtureKind::Strip { length, pixels, colors } => {
                            let n = (*pixels).max(1);
                            let pitch = length / n as f32;
                            let base = o.transform.matrix();
                            let from_node = match colors {
                                StripColors::Node { node, from, to } if (moment.picture)(*node).is_some() => {
                                    lines.push(LineU { from_to: [from[0], from[1], to[0], to[1]], range: [led_len as f32, n as f32, 0.0, 0.0] });
                                    line_sources.push(*node);
                                    Some(led_len)
                                }
                                _ => None,
                            };
                            for i in 0..n {
                                let x = (i as f32 + 0.5) * pitch - length * 0.5;
                                let cell = base * Mat4::from_scale_rotation_translation(Vec3::new(pitch * 0.8, 0.03, 0.03), Quat::IDENTITY, Vec3::new(x, 0.0, 0.0));
                                let t = i as f32 / (n - 1).max(1) as f32;
                                let color = match colors {
                                    StripColors::Gradient(end) => [0, 1, 2].map(|k| f.color[k] + (end[k] - f.color[k]) * t),
                                    _ => f.color,
                                };
                                let material = match from_node {
                                    Some(start) => [0.4, (start + i) as f32, 1.0, 0.0],
                                    None => [0.4, 0.0, 0.0, 0.0],
                                };
                                push(&mut groups, Shape::Box, cell, [color[0], color[1], color[2], level * 4.0], material);
                            }
                            // Patched to an output: what's drawn goes to the real strip too.
                            let output = f.patch.and_then(|p| world.outputs.iter().find(|o| o.id == p.output && o.enabled).map(|o| (p, o.clone())));
                            if let Some((patch, output)) = output {
                                let colors = match from_node {
                                    Some(start) => StripSource::Texture { start, count: n },
                                    None => StripSource::Cpu(
                                        (0..n)
                                            .map(|i| {
                                                let t = i as f32 / (n - 1).max(1) as f32;
                                                match colors {
                                                    StripColors::Gradient(end) => [0, 1, 2].map(|k| f.color[k] + (end[k] - f.color[k]) * t),
                                                    _ => f.color,
                                                }
                                            })
                                            .collect(),
                                    ),
                                };
                                plans.push(StripPlan { output, patch, level, colors });
                            }
                            if from_node.is_some() {
                                led_len += n;
                            }
                        }
                        FixtureKind::Screen { source: Some(node) } if (moment.picture)(*node).is_some() => {
                            let mut t = o.transform;
                            t.scale[2] = 1.0;
                            screens.push((ScreenU { model: t.matrix().to_cols_array_2d(), level: [f.dimmer, 0.0, 0.0, 0.0] }, *node));
                        }
                        FixtureKind::Screen { .. } => {
                            // No picture: a dark panel.
                            let mut t = o.transform;
                            t.scale[2] = 0.04;
                            push(&mut groups, Shape::Box, t.matrix(), [0.02, 0.02, 0.025, 0.0], [0.5, 0.0, 0.0, 0.0]);
                        }
                    }
                }
                _ => {}
            }
        }
        // Each model's parts, one instance per object per part, tinted by the part's colour.
        let mut model_draws: Vec<(std::path::PathBuf, usize, u32)> = Vec::new();
        let mut model_instances: Vec<Instance> = Vec::new();
        for (path, _) in &model_objects {
            if !self.models.contains_key(path) {
                let loaded = crate::model::load(path).ok().map(|m| {
                    m.parts
                        .iter()
                        .map(|p| match &p.texture {
                            Some(tex) => {
                                let vertices: Vec<TexVertex> = (0..p.positions.len())
                                    .map(|i| TexVertex { pos: p.positions[i], normal: p.normals[i], uv: p.uvs.get(i).copied().unwrap_or_default() })
                                    .collect();
                                let mesh = MeshGpu {
                                    vertices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("model"), contents: bytemuck::cast_slice(&vertices), usage: wgpu::BufferUsages::VERTEX }),
                                    indices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("model indices"), contents: bytemuck::cast_slice(&p.indices), usage: wgpu::BufferUsages::INDEX }),
                                    count: p.indices.len() as u32,
                                };
                                let texture = device.create_texture_with_data(
                                    queue,
                                    &wgpu::TextureDescriptor {
                                        label: Some("model texture"),
                                        size: wgpu::Extent3d { width: tex.width, height: tex.height, depth_or_array_layers: 1 },
                                        mip_level_count: 1,
                                        sample_count: 1,
                                        dimension: wgpu::TextureDimension::D2,
                                        format: wgpu::TextureFormat::Rgba8UnormSrgb,
                                        usage: wgpu::TextureUsages::TEXTURE_BINDING,
                                        view_formats: &[],
                                    },
                                    wgpu::util::TextureDataOrder::LayerMajor,
                                    &tex.rgba,
                                );
                                let view = texture.create_view(&Default::default());
                                let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                                    label: Some("model texture"),
                                    layout: &self.texture_layout,
                                    entries: &[
                                        wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.repeat_sampler) },
                                    ],
                                });
                                (mesh, p.color, Some(bind))
                            }
                            None => {
                                let vertices: Vec<Vertex> = p.positions.iter().zip(&p.normals).map(|(pos, n)| Vertex { pos: *pos, normal: *n }).collect();
                                (upload_mesh(device, &(vertices, p.indices.clone())), p.color, None)
                            }
                        })
                        .collect()
                });
                self.models.insert(path.clone(), loaded);
            }
        }
        let mut paths: Vec<&std::path::PathBuf> = model_objects.iter().map(|(p, _)| p).collect();
        paths.sort();
        paths.dedup();
        for path in paths {
            let Some(Some(parts)) = self.models.get(path) else { continue };
            for (i, (_, color, _)) in parts.iter().enumerate() {
                let mut count = 0;
                for (_, inst) in model_objects.iter().filter(|(p, _)| p == path) {
                    let mut inst = *inst;
                    for k in 0..3 {
                        inst.color[k] *= color[k];
                    }
                    model_instances.push(inst);
                    count += 1;
                }
                model_draws.push((path.clone(), i, count));
            }
        }
        let total: usize = groups.iter().map(Vec::len).sum::<usize>() + model_instances.len();

        // The brightest spots get shadows.
        shadow_candidates.sort_by(|a, b| b.0.total_cmp(&a.0));
        shadow_candidates.truncate(SHADOWS);
        let mut shadow_mats = [[[0.0f32; 4]; 4]; SHADOWS];
        for (layer, (_, light, beam, m)) in shadow_candidates.iter().enumerate() {
            lights[*light].spot[3] = layer as f32 + 1.0;
            if let Some(b) = beam.and_then(|b| beams.get_mut(b)) {
                b.side[2] = layer as f32 + 1.0;
            }
            shadow_mats[layer] = m.to_cols_array_2d();
        }

        self.ensure_slot(device, key, size, total, led_len.max(1), format);
        let air = world.air();
        let has_smoke = air.is_some();
        match air {
            Some(air) if moment.step_smoke => {
                let smoke = self.smokes.entry(moment.smoke).or_insert_with(|| self.solver.create(device));
                self.solver.advance(device, queue, encoder, smoke, world, air, moment.seconds);
            }
            Some(_) => {}
            None => {
                self.smokes.remove(&moment.smoke);
            }
        }
        let (smoke_min, smoke_size) = air.map_or((Vec3::ZERO, Vec3::ONE), |(_, t)| smoke::bounds(&t));
        let smoke_view = self.smokes.get(&moment.smoke).filter(|_| has_smoke).map_or(&self.no_smoke, |s| s.view());
        let slot = &self.slots[&key];
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("world"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: slot.uniforms.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&slot.light_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(smoke_view) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&self.gobo_view) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&self.shadow_view) },
                wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::Sampler(&self.shadow_sampler) },
            ],
        });

        // Node gobos: each picture into its layer.
        for (layer, node) in gobo_nodes.iter().enumerate() {
            let Some(picture) = (moment.picture)(*node) else { continue };
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gobo"),
                layout: &self.texture_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(picture) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                ],
            });
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("gobo"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.gobo_layers[layer],
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.gobo_pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }

        // The light texture: each node-coloured strip's line, sampled from its node.
        for (line, node) in lines.iter().zip(&line_sources) {
            let Some(picture) = (moment.picture)(*node) else { continue };
            let uniforms = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("led line"), contents: bytemuck::bytes_of(line), usage: wgpu::BufferUsages::UNIFORM });
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("led line"),
                layout: &self.sample_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(picture) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                ],
            });
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("led sample"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &slot.light_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.sample_pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.set_viewport(line.range[0], 0.0, line.range[1], 1.0, 0.0, 1.0);
            pass.draw(0..3, 0..1);
        }

        let aspect = size[0] as f32 / size[1].max(1) as f32;
        // Node pictures are stored bottom row first (Shadertoy's fragCoord, flipped on
        // display), so the world is drawn upside down in clip space to match.
        let view_proj = Mat4::from_scale(Vec3::new(1.0, -1.0, 1.0)) * eye.view_proj(aspect);
        let u = FrameU {
            view_proj: view_proj.to_cols_array_2d(),
            inv_view_proj: view_proj.inverse().to_cols_array_2d(),
            eye: [eye.position.x, eye.position.y, eye.position.z, moment.seconds as f32],
            ambient: [world.ambient[0], world.ambient[1], world.ambient[2], world.haze],
            counts: [count as u32, size[0], size[1], 0],
            smoke_min: [smoke_min.x, smoke_min.y, smoke_min.z, if has_smoke { 1.0 } else { 0.0 }],
            smoke_size: [smoke_size.x, smoke_size.y, smoke_size.z, air.map_or(0.0, |(a, _)| a.glow)],
            lights,
            shadows: shadow_mats,
        };
        queue.write_buffer(&slot.uniforms, 0, bytemuck::bytes_of(&u));
        let flat: Vec<Instance> = groups.iter().flatten().copied().chain(model_instances.iter().copied()).collect();
        if !flat.is_empty() {
            queue.write_buffer(&slot.instances, 0, bytemuck::cast_slice(&flat));
        }

        // Each shadowed spot's depth map: every shape and model, seen from the spot.
        for (layer, (_, _, _, m)) in shadow_candidates.iter().enumerate() {
            let uniforms = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("shadow"), contents: bytemuck::bytes_of(&m.to_cols_array_2d()), usage: wgpu::BufferUsages::UNIFORM });
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("shadow"),
                layout: &self.shadow_layout,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() }],
            });
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("shadow"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.shadow_layers[layer],
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            pass.set_bind_group(0, &bind, &[]);
            pass.set_vertex_buffer(1, slot.instances.slice(..));
            pass.set_pipeline(&self.shadow_pipelines[0]);
            let mut first = 0u32;
            for (shape, group) in groups.iter().enumerate() {
                if group.is_empty() {
                    continue;
                }
                let mesh = &self.meshes[shape];
                pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..mesh.count, 0, first..first + group.len() as u32);
                first += group.len() as u32;
            }
            for (path, part, count) in &model_draws {
                let Some(Some(parts)) = self.models.get(path) else { continue };
                let (mesh, _, texture) = &parts[*part];
                pass.set_pipeline(&self.shadow_pipelines[usize::from(texture.is_some())]);
                pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..mesh.count, 0, first..first + count);
                first += count;
            }
        }
        let beam_buffer = (!beams.is_empty()).then(|| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("beams"), contents: bytemuck::cast_slice(&beams), usage: wgpu::BufferUsages::VERTEX })
        });
        let laser_buffer = (!laser_verts.is_empty()).then(|| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("lasers"), contents: bytemuck::cast_slice(&laser_verts), usage: wgpu::BufferUsages::VERTEX })
        });
        let screen_binds: Vec<wgpu::BindGroup> = screens
            .iter()
            .filter_map(|(s, node)| {
                let picture = (moment.picture)(*node)?;
                let uniforms = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("screen"), contents: bytemuck::bytes_of(s), usage: wgpu::BufferUsages::UNIFORM });
                Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("screen"),
                    layout: &self.screen_layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(picture) },
                        wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                    ],
                }))
            })
            .collect();

        let [r, g, b] = world.background.map(f64::from);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("world"),
            color_attachments: &[
                Some(wgpu::RenderPassColorAttachment {
                    view: &slot.color,
                    depth_slice: None,
                    resolve_target: Some(out),
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color { r, g, b, a: 1.0 }), store: wgpu::StoreOp::Discard },
                }),
                Some(wgpu::RenderPassColorAttachment {
                    view: &slot.dist,
                    depth_slice: None,
                    resolve_target: Some(&slot.dist_resolved),
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color { r: FAR, g: 0.0, b: 0.0, a: 1.0 }), store: wgpu::StoreOp::Discard },
                }),
            ],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &slot.depth,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Discard }),
                stencil_ops: None,
            }),
            ..Default::default()
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &bind_group, &[]);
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
        for (path, part, count) in &model_draws {
            let Some(Some(parts)) = self.models.get(path) else { continue };
            let (mesh, _, texture) = &parts[*part];
            match texture {
                Some(bind) => {
                    pass.set_pipeline(&self.textured_pipeline);
                    pass.set_bind_group(0, &bind_group, &[]);
                    pass.set_bind_group(1, bind, &[]);
                }
                None => {
                    pass.set_pipeline(&self.pipeline);
                    pass.set_bind_group(0, &bind_group, &[]);
                }
            }
            pass.set_vertex_buffer(0, mesh.vertices.slice(..));
            pass.set_vertex_buffer(1, slot.instances.slice(..));
            pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(0..mesh.count, 0, first..first + count);
            first += count;
        }
        if !screen_binds.is_empty() {
            pass.set_pipeline(&self.screen_pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            for bind in &screen_binds {
                pass.set_bind_group(1, bind, &[]);
                pass.draw(0..6, 0..1);
            }
        }
        if let Some(buffer) = &beam_buffer {
            pass.set_pipeline(&self.beam_pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.set_vertex_buffer(0, self.cone.vertices.slice(..));
            pass.set_vertex_buffer(1, buffer.slice(..));
            pass.set_index_buffer(self.cone.indices.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(0..self.cone.count, 0, 0..beams.len() as u32);
        }
        if let Some(buffer) = &laser_buffer {
            pass.set_pipeline(&self.laser_pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(0..laser_verts.len() as u32, 0..1);
        }
        drop(pass);
        // The smoke, over the resolved picture.
        if has_smoke {
            let dist = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("world smoke"),
                layout: &self.smoke_layout,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&slot.dist_resolved) }],
            });
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("world smoke"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: out,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.smoke_pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.set_bind_group(1, &dist, &[]);
            pass.draw(0..3, 0..1);
        }
        LightPlans { strips: plans, dmx }
    }

    fn ensure_slot(&mut self, device: &wgpu::Device, key: u64, size: [u32; 2], instances: usize, leds: u32, format: wgpu::TextureFormat) {
        let frame = self.frame;
        if !self.slots.contains_key(&key) {
            let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("world frame"),
                size: size_of::<FrameU>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let (light, light_view) = light_texture(device, 64);
            let (color, depth, dist, dist_resolved) = targets(device, size, format);
            let capacity = instances.max(64);
            self.slots.insert(key, Slot {
                uniforms,
                instances: instance_buffer(device, capacity),
                capacity,
                size,
                color,
                depth,
                dist,
                dist_resolved,
                light,
                light_view,
                light_len: 0,
                used: frame,
            });
        }
        let layout_needs = {
            let slot = &self.slots[&key];
            leds > slot.light.width()
        };
        if layout_needs {
            let (light, light_view) = light_texture(device, leds.next_power_of_two());
            let slot = self.slots.get_mut(&key).unwrap();
            (slot.light, slot.light_view) = (light, light_view);
        }
        let slot = self.slots.get_mut(&key).unwrap();
        slot.light_len = leds;
        if slot.size != size {
            (slot.color, slot.depth, slot.dist, slot.dist_resolved) = targets(device, size, format);
            slot.size = size;
        }
        if instances > slot.capacity {
            slot.capacity = instances.next_power_of_two();
            slot.instances = instance_buffer(device, slot.capacity);
        }
        slot.used = frame;
    }
}

/// How far a beam goes from `from` along `dir`: to the floor, or `THROW`.
fn throw(from: Vec3, dir: Vec3) -> f32 {
    if dir.y < -1e-3 && from.y > 0.0 { (from.y / -dir.y).min(THROW) } else { THROW }
}

/// The directions of a laser's beams this frame, in the world.
pub fn laser_directions(pattern: LaserPattern, beams: u32, spread: f32, turn: f32, facing: Quat) -> Vec<Vec3> {
    let n = match pattern {
        LaserPattern::Sheet => 48,
        _ => beams.clamp(1, 64),
    };
    let half = (spread * 0.5).to_radians();
    let tau = std::f32::consts::TAU;
    (0..n)
        .map(|i| {
            let f = if n > 1 { i as f32 / (n - 1) as f32 - 0.5 } else { 0.0 };
            let local = match pattern {
                // Side to side across the spread, the whole fan swinging with `turn`.
                LaserPattern::Fan | LaserPattern::Sheet => {
                    let a = f * 2.0 * half + (turn * tau).sin() * half * 0.5;
                    Vec3::new(a.sin(), 0.0, -a.cos())
                }
                // Around a cone, turning.
                LaserPattern::Cone => {
                    let a = (i as f32 / n as f32 + turn) * tau;
                    Vec3::new(a.cos() * half.sin(), a.sin() * half.sin(), -half.cos())
                }
                // A fan whose beams rise and fall in a travelling wave.
                LaserPattern::Wave => {
                    let a = f * 2.0 * half;
                    let up = (turn * tau + f * tau).sin() * half * 0.4;
                    Vec3::new(a.sin() * up.cos(), up.sin(), -a.cos() * up.cos())
                }
            };
            (facing * local).normalize()
        })
        .collect()
}

/// A thin ribbon from `a` to `b`, turned to face the eye, with -1..1 across it in alpha.
/// `per_px` is a pixel's size one metre from the eye, so the ribbon is about two pixels wide
/// at any distance and resolution.
fn laser_ribbon(out: &mut Vec<LaserVertex>, a: Vec3, b: Vec3, eye: Vec3, per_px: f32, color: [f32; 3]) {
    let along = (b - a).normalize_or_zero();
    let mid = (a + b) * 0.5;
    let side = along.cross(eye - mid).normalize_or_zero();
    let wa = 1.2 * per_px * (a - eye).length().max(0.1);
    let wb = 1.2 * per_px * (b - eye).length().max(0.1);
    let v = |p: Vec3, edge: f32| LaserVertex { pos: p.into(), color: [color[0], color[1], color[2], edge] };
    let (a0, a1, b0, b1) = (a - side * wa, a + side * wa, b - side * wb, b + side * wb);
    out.extend([v(a0, -1.0), v(a1, 1.0), v(b1, 1.0), v(a0, -1.0), v(b1, 1.0), v(b0, -1.0)]);
}

fn light_texture(device: &wgpu::Device, width: u32) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("world leds"),
        size: wgpu::Extent3d { width: width.max(1), height: 1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: LIGHT_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    (texture, view)
}

fn instance_buffer(device: &wgpu::Device, capacity: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("world instances"),
        size: (capacity * size_of::<Instance>()) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn targets(device: &wgpu::Device, [width, height]: [u32; 2], format: wgpu::TextureFormat) -> (wgpu::TextureView, wgpu::TextureView, wgpu::TextureView, wgpu::TextureView) {
    let make = |format, label, samples: u32| {
        device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: width.max(1), height: height.max(1), depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: samples,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: if samples == 1 { wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING } else { wgpu::TextureUsages::RENDER_ATTACHMENT },
                view_formats: &[],
            })
            .create_view(&Default::default())
    };
    (make(format, "world msaa", SAMPLES), make(DEPTH, "world depth", SAMPLES), make(DIST, "world distance", SAMPLES), make(DIST, "world distance resolved", 1))
}

fn upload_mesh(device: &wgpu::Device, (vertices, indices): &(Vec<Vertex>, Vec<u32>)) -> MeshGpu {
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

/// A unit cone for beams: apex at the origin, base of radius 1 at z = 1 (the vertex shader
/// lays it along the beam), with its base cap. Wound counter-clockwise seen from outside.
fn cone_mesh() -> (Vec<Vertex>, Vec<u32>) {
    let segs = 24u32;
    let mut v = vec![Vertex { pos: [0.0, 0.0, 0.0], normal: [0.0; 3] }];
    for s in 0..segs {
        let a = std::f32::consts::TAU * s as f32 / segs as f32;
        v.push(Vertex { pos: [a.cos(), a.sin(), 1.0], normal: [0.0; 3] });
    }
    let centre = v.len() as u32;
    v.push(Vertex { pos: [0.0, 0.0, 1.0], normal: [0.0; 3] });
    let mut i = Vec::new();
    for s in 0..segs {
        let (a, b) = (1 + s, 1 + (s + 1) % segs);
        i.extend([0, b, a]);
        i.extend([centre, a, b]);
    }
    (v, i)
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
