//! `examples/light-show`: the 3D stage and its real-light outputs together (ADR-83 to ADR-89,
//! FU-66). One World node draws a stage from a camera riding a dolly path:
//! - six LED strips (SK9822, 144 pixels each, strip ids 1 to 6) coloured from a pattern
//!   node, patched to a raw UDP output for the custom boards
//! - six moving heads on a truss, programmed by a light script, with gobos (a spinning breakup
//!   and one drawn by a node), shadows, and DMX patches on an Art-Net output
//! - two lasers, a wash, an LED screen showing the pattern, and textured speaker stacks (a
//!   glTF model the example writes)
//! - smoke from a fog machine and a hazer, curling (swirl), glowing in the room light
//!
//! Both outputs start off, so opening the project sends nothing until you turn one on.

use std::path::Path;

use super::*;
use crate::world::{self, Air, Fixture, FixtureKind, Gobo, GoboPattern, Head, Kind, LightOutput, Mesh, Patch, Profile, Prop, Protocol, Shape, StripColors, Transform, World};

/// Moving bars of colour on the beat, a white flash on each downbeat: the strips, the screen
/// and the wash of colour across the stage all come from this.
const PATTERN: &str = r#"// Bars of colour scrolling across on the beat, with a flash on each bar's downbeat.
// The six LED strips each read a column of this picture (left strip, left column).
// Controls: speed (bars per beat), flash (the downbeat flash).
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    float x = uv.x * 3.0 - iBeat * speed * 0.25;
    vec3 c = 0.5 + 0.5 * cos(6.28318 * (fract(x) + vec3(0.0, 0.33, 0.67)));
    // Each bar fades toward its edge, and climbs the strips over a beat.
    float bar = smoothstep(0.0, 0.25, fract(x)) * smoothstep(1.0, 0.75, fract(x));
    float climb = smoothstep(0.0, 0.2, fract(uv.y - iBeat));
    c *= mix(0.15, 1.0, bar) * mix(0.4, 1.0, climb);
    c += flash * pow(1.0 - fract(iBeat / 4.0), 8.0);
    fragColor = vec4(c, 1.0);
}
"#;

/// A spiral, as a gobo: the bright parts let light through.
const SPIRAL: &str = r#"// A gobo for the middle heads: three arms of a spiral, turning slowly.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 p = fragCoord / iResolution.xy * 2.0 - 1.0;
    float a = atan(p.y, p.x);
    float r = length(p);
    float arm = sin(3.0 * a + r * 9.0 - iBeat * 0.5);
    float open = smoothstep(0.1, 0.4, arm) * smoothstep(1.0, 0.85, r);
    fragColor = vec4(vec3(open), 1.0);
}
"#;

/// The six heads' program.
pub const HEADS_SCRIPT: &str = "// The six heads, every frame. i: which head (0..5, left to right), n: how many.
// A fan that opens and closes over two bars, a wave of tilt running along the truss, colour
// drifting around the wheel, and a lift on each bar's downbeat.
void light(float i, float n) {
    float t = iBeat * PI / 4.0;
    float place = i / max(n - 1.0, 1.0) - 0.5;
    pan = place * 80.0 * (0.5 + 0.5 * sin(t));
    tilt = 18.0 * sin(t * 2.0 + i * 0.9);
    float hue = fract(iBeat / 16.0 + i / n);
    red = 0.5 + 0.5 * cos(TAU * hue);
    green = 0.5 + 0.5 * cos(TAU * (hue - 0.333));
    blue = 0.5 + 0.5 * cos(TAU * (hue - 0.667));
    dimmer = 0.6 + 0.4 * pow(1.0 - fract(iBeat / 4.0), 6.0);
}
";

/// The speaker model's file, under the project's `models/`.
pub const SPEAKER: &str = "models/speaker.gltf";

/// The stage, from the starter world: strips, heads, outputs, screen, speakers and air.
pub fn light_show_world(pattern: crate::graph::NodeId, spiral: crate::graph::NodeId) -> World {
    let mut w = World::starter();
    // The starter's two short strips and its LED wall mesh make way for the real six and a
    // screen.
    w.objects.retain(|o| !matches!(o.kind, Kind::Fixture(Fixture { kind: FixtureKind::Strip { .. }, .. })) && !o.name.starts_with("led wall"));

    // Outputs, off until you turn them on: the strips' boards over raw UDP (strip id, then
    // brightness and colour per pixel), and the heads over Art-Net.
    let mut strips = LightOutput::new(1, Protocol::RawUdp);
    strips.name = "LED strips (SK9822)".into();
    strips.enabled = false;
    let mut heads_out = LightOutput::new(2, Protocol::ArtNet);
    heads_out.name = "moving heads".into();
    heads_out.enabled = false;
    w.outputs = vec![strips, heads_out];

    // Six strips standing along the back of the stage, 1 m each (144 pixels at 144 per metre;
    // set the length to yours). Strip k reads column k of the pattern, bottom to top.
    for k in 0..6u8 {
        let x = -3.75 + k as f32 * 1.5;
        let u = (k as f32 + 0.5) / 6.0;
        let kind = FixtureKind::Strip { length: 1.0, pixels: 144, colors: StripColors::Node { node: pattern, from: [u, 0.0], to: [u, 1.0] } };
        let t = Transform { position: [x, 1.15, -3.9], rotation: [0.0, 0.0, 90.0], ..Default::default() };
        let patch = Some(Patch { output: 1, strip: k + 1, start: 0, reverse: false, head: None });
        w.add("strip", t, Kind::Fixture(Fixture { kind, color: [1.0; 3], dimmer: 1.0, strobe: 0.0, patch, gobo: None }));
    }

    // The heads: gobos (a spinning breakup on the outer four, the spiral node on the middle
    // two), DMX patches 11 channels apart, and the group's light script instead of a fixed fan.
    let heads: Vec<world::ObjectId> = w.objects.iter().filter(|o| matches!(o.kind, Kind::Fixture(Fixture { kind: FixtureKind::Beam { zoom, .. }, .. }) if zoom < 10.0)).map(|o| o.id).collect();
    for (i, id) in heads.iter().enumerate() {
        let Some(Kind::Fixture(f)) = w.object_mut(*id).map(|o| &mut o.kind) else { continue };
        f.gobo = Some(if i == 2 || i == 3 { Gobo { pattern: GoboPattern::Node(spiral), spin: 0.0 } } else { Gobo { pattern: GoboPattern::Breakup, spin: if i % 2 == 0 { 0.5 } else { -0.5 } } });
        if let FixtureKind::Beam { zoom, .. } = &mut f.kind {
            *zoom = 9.0;
        }
        let head = Head { profile: Profile::MovingHead16, home_tilt: -75.0, ..Head::default() };
        f.patch = Some(Patch { output: 2, strip: 0, start: 1 + 11 * i as u32, reverse: false, head: Some(head) });
    }
    for o in &mut w.objects {
        if let Kind::Group(g) = &mut o.kind {
            g.pan_spread = 0.0;
            g.script = Some(HEADS_SCRIPT.into());
        }
    }

    // The LED screen behind the band, showing the pattern.
    let screen = Transform { position: [0.0, 3.4, -4.85], scale: [6.0, 3.0, 1.0], ..Default::default() };
    w.add("screen", screen, Kind::Fixture(Fixture { kind: FixtureKind::Screen { source: Some(pattern) }, color: [1.0; 3], dimmer: 1.0, strobe: 0.0, patch: None, gobo: None }));

    // Speaker stacks either side of the stage: the glTF model, textured.
    for x in [-5.6f32, 5.6] {
        let mesh = Mesh { model: Some(SPEAKER.into()), bounds: Some([[-0.45, 0.0, -0.35], [0.45, 1.6, 0.35]]), ..Mesh::new(Shape::Box, [1.0; 3]) };
        let t = Transform { position: [x, 0.0, -0.5], rotation: [if x < 0.0 { 15.0 } else { -15.0 }, 0.0, 0.0], ..Default::default() };
        w.add("speaker", t, Kind::Mesh(mesh));
    }

    // Smoke that curls; the fog machine at the stage's left edge, low, blowing across the stage
    // under the heads (its output is a control, pulsed in bursts), and the hazer turned down so
    // the fog stands out.
    for o in &mut w.objects {
        match &mut o.kind {
            Kind::Air(a) => *a = Air { swirl: 0.8, glow: 0.4, ..*a },
            Kind::Emitter(e) if e.kind == world::EmitterKind::Fog => {
                o.transform = Transform { position: [-4.6, 0.9, -1.6], rotation: [-90.0, 2.0, 0.0], ..Default::default() };
                e.output = 0.0;
                e.speed = 3.0;
                e.size = 0.3;
            }
            Kind::Emitter(e) if e.kind == world::EmitterKind::Hazer => e.output = 0.25,
            _ => {}
        }
    }
    // Start on the dolly.
    w.camera = w.camera_ids().last().copied();
    w
}

pub fn light_show() -> Graph {
    let mut g = Graph { resolution: [1280, 720], ..Default::default() };
    g.tempo.bpm = 124.0;
    let pattern = g.add_node("pattern", [40.0, 60.0], PATTERN);
    let spiral = g.add_node("spiral", [40.0, 300.0], SPIRAL);
    param(&mut g, ControlKind::Knob, "speed", [1.0, 0.0], [0.0, 4.0], Scope::Nodes(vec![pattern]));
    param(&mut g, ControlKind::Knob, "flash", [0.6, 0.0], [0.0, 1.0], Scope::Nodes(vec![pattern]));
    let stage = g.add_world_node("stage", [320.0, 60.0], light_show_world(pattern, spiral));
    let glow = g.add_node("glow", [600.0, 60.0], &preset("Glow"));
    g.connect(stage, glow, 0);

    // Controls on the world: the haze (breathing with a slow LFO), which camera, and the rig's
    // dimmer.
    let haze = param(&mut g, ControlKind::Knob, "haze", [0.12, 0.0], [0.0, 1.0], Scope::Nodes(vec![stage]));
    let fog = param(&mut g, ControlKind::Knob, "fog", [0.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![stage]));
    let machine = g.node(stage).and_then(|n| n.world.as_ref()).and_then(|w| w.objects.iter().find(|o| matches!(&o.kind, Kind::Emitter(e) if e.kind == world::EmitterKind::Fog))).map(|o| o.id).unwrap();
    let camera = param(&mut g, ControlKind::Knob, "camera", [2.0, 0.0], [0.0, 2.0], Scope::Nodes(vec![stage]));
    let rig = param(&mut g, ControlKind::Knob, "rig", [1.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![stage]));
    let group = g.node(stage).and_then(|n| n.world.as_ref()).and_then(|w| w.objects.iter().find(|o| matches!(o.kind, Kind::Group(_)))).map(|o| o.id).unwrap();
    if let Some(w) = g.node_mut(stage).and_then(|n| n.world.as_mut()) {
        w.bindings.push(world::Binding { object: 0, prop: Prop::Haze, param: haze });
        w.bindings.push(world::Binding { object: 0, prop: Prop::Camera, param: camera });
        w.bindings.push(world::Binding { object: group, prop: Prop::Brightness, param: rig });
        w.bindings.push(world::Binding { object: machine, prop: Prop::Output, param: fog });
    }
    let breath = g.add_modulator(ModKind::Lfo(Lfo { shape: crate::modulation::Shape::Sine, rate: Rate::Beats(32.0), phase: 0.0, bipolar: true }), [320.0, 360.0]);
    g.modulator_mut(breath).unwrap().name = "breath".into();
    g.add_route(breath, haze, 0, 0);
    g.param_mut(haze).unwrap().mods[0].depth = 0.06;
    // The fog machine's button: eight beats on, eight off.
    let bursts = g.add_modulator(ModKind::Lfo(Lfo { shape: crate::modulation::Shape::Square, rate: Rate::Beats(16.0), phase: 0.0, bipolar: false }), [600.0, 360.0]);
    g.modulator_mut(bursts).unwrap().name = "fog bursts".into();
    g.add_route(bursts, fog, 0, 0);
    g.param_mut(fog).unwrap().mods[0].depth = 1.0;
    g
}

/// A speaker cabinet as a glTF with its buffer and texture beside it: a box 0.9 x 1.6 x 0.7 m
/// standing on its base, with a grille and two cones on the front.
pub fn write_speaker(models: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(models)?;
    let (w, h, d) = (0.9f32, 1.6f32, 0.7f32);
    let (mut pos, mut nor, mut uv, mut idx): (Vec<[f32; 3]>, Vec<[f32; 3]>, Vec<[f32; 2]>, Vec<u16>) = Default::default();
    // Each face: normal, and its two in-plane axes (half sizes). The front (+z) gets the whole
    // texture; the others a plain dark corner of it.
    let faces: [([f32; 3], [f32; 3], [f32; 3]); 6] = [
        ([0.0, 0.0, 1.0], [w / 2.0, 0.0, 0.0], [0.0, h / 2.0, 0.0]),
        ([0.0, 0.0, -1.0], [-w / 2.0, 0.0, 0.0], [0.0, h / 2.0, 0.0]),
        ([1.0, 0.0, 0.0], [0.0, 0.0, -d / 2.0], [0.0, h / 2.0, 0.0]),
        ([-1.0, 0.0, 0.0], [0.0, 0.0, d / 2.0], [0.0, h / 2.0, 0.0]),
        ([0.0, 1.0, 0.0], [w / 2.0, 0.0, 0.0], [0.0, 0.0, -d / 2.0]),
        ([0.0, -1.0, 0.0], [w / 2.0, 0.0, 0.0], [0.0, 0.0, d / 2.0]),
    ];
    let half = [w / 2.0, h / 2.0, d / 2.0];
    for (f, (n, a, b)) in faces.iter().enumerate() {
        let base = pos.len() as u16;
        for (su, sv) in [(-1.0f32, -1.0f32), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
            let p: [f32; 3] = std::array::from_fn(|k| n[k] * half[k] + a[k] * su + b[k] * sv + if k == 1 { h / 2.0 } else { 0.0 });
            pos.push(p);
            nor.push(*n);
            uv.push(if f == 0 { [(su + 1.0) / 2.0, (1.0 - sv) / 2.0] } else { [0.02, 0.02] });
        }
        idx.extend([base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    let mut bin: Vec<u8> = Vec::new();
    for v in pos.iter().chain(&nor) {
        bin.extend(v.iter().flat_map(|f| f.to_le_bytes()));
    }
    for v in &uv {
        bin.extend(v.iter().flat_map(|f| f.to_le_bytes()));
    }
    let idx_at = bin.len();
    bin.extend(idx.iter().flat_map(|i| i.to_le_bytes()));
    std::fs::write(models.join("speaker.bin"), &bin)?;

    // The front: a dark cabinet, a mesh grille, a small cone over a big one.
    let (tw, th) = (128u32, 224u32);
    let img = image::RgbaImage::from_fn(tw, th, |x, y| {
        let (fx, fy) = (x as f32 / tw as f32, y as f32 / th as f32);
        let edge = fx < 0.04 || fx > 0.96 || fy < 0.03 || fy > 0.97;
        if edge {
            return image::Rgba([18, 18, 20, 255]);
        }
        let cone = |cx: f32, cy: f32, r: f32| {
            let d = ((fx - cx).powi(2) + ((fy - cy) * th as f32 / tw as f32).powi(2)).sqrt();
            (d < r).then_some(d / r)
        };
        let grille = if (x / 3 + y / 3) % 2 == 0 { 34 } else { 26 };
        match cone(0.5, 0.28, 0.28).or_else(|| cone(0.5, 0.7, 0.4)) {
            Some(t) if t > 0.85 => image::Rgba([70, 70, 74, 255]),
            Some(t) => {
                let v = (14.0 + 30.0 * t) as u8;
                image::Rgba([v, v, v + 2, 255])
            }
            None => image::Rgba([grille, grille, grille + 3, 255]),
        }
    });
    img.save(models.join("speaker.png")).map_err(std::io::Error::other)?;

    let n = pos.len();
    let json = format!(
        r#"{{
  "asset": {{ "version": "2.0", "generator": "feedback examples" }},
  "scene": 0,
  "scenes": [{{ "nodes": [0] }}],
  "nodes": [{{ "mesh": 0, "name": "speaker" }}],
  "meshes": [{{ "primitives": [{{ "attributes": {{ "POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2 }}, "indices": 3, "material": 0 }}] }}],
  "materials": [{{ "pbrMetallicRoughness": {{ "baseColorFactor": [1, 1, 1, 1], "baseColorTexture": {{ "index": 0 }} }} }}],
  "textures": [{{ "source": 0 }}],
  "images": [{{ "uri": "speaker.png" }}],
  "buffers": [{{ "byteLength": {total}, "uri": "speaker.bin" }}],
  "bufferViews": [
    {{ "buffer": 0, "byteOffset": 0, "byteLength": {v3} }},
    {{ "buffer": 0, "byteOffset": {v3}, "byteLength": {v3} }},
    {{ "buffer": 0, "byteOffset": {uv_at}, "byteLength": {v2} }},
    {{ "buffer": 0, "byteOffset": {idx_at}, "byteLength": {ib} }}
  ],
  "accessors": [
    {{ "bufferView": 0, "componentType": 5126, "count": {n}, "type": "VEC3", "min": [{lx}, 0, {lz}], "max": [{hx}, {h}, {hz}] }},
    {{ "bufferView": 1, "componentType": 5126, "count": {n}, "type": "VEC3" }},
    {{ "bufferView": 2, "componentType": 5126, "count": {n}, "type": "VEC2" }},
    {{ "bufferView": 3, "componentType": 5123, "count": {ni}, "type": "SCALAR" }}
  ]
}}"#,
        total = bin.len(),
        v3 = n * 12,
        uv_at = n * 24,
        v2 = n * 8,
        ib = idx.len() * 2,
        ni = idx.len(),
        lx = -w / 2.0,
        hx = w / 2.0,
        lz = -d / 2.0,
        hz = d / 2.0,
    );
    std::fs::write(models.join("speaker.gltf"), json)
}

/// The whole example into `dir`: the project, its model, and a demo MVR rig to try the
/// importer on.
pub fn write_light_show_to(dir: &Path) {
    light_show().save(dir).unwrap();
    write_speaker(&dir.join("models")).unwrap();
    std::fs::create_dir_all(dir.join("rig")).unwrap();
    std::fs::write(dir.join("rig").join("demo-rig.mvr"), crate::gdtf::tests::mvr_bytes()).unwrap();
}

#[test]
#[ignore]
fn write_light_show() {
    // FEEDBACK_EXAMPLE_OUT writes it somewhere else.
    let dir = std::env::var_os("FEEDBACK_EXAMPLE_OUT").map_or_else(|| examples_dir().join("light-show"), PathBuf::from);
    write_light_show_to(&dir);
}

#[test]
fn light_show_has_its_rig_patched_and_everything_compiles() {
    let g = light_show();
    compiles(&g);
    let w = g.nodes.iter().find_map(|n| n.world.as_ref()).unwrap();
    // Six strips of 144, strip ids 1..6 on the (off) raw UDP output.
    let strips: Vec<(u8, u32)> = w
        .objects
        .iter()
        .filter_map(|o| match &o.kind {
            Kind::Fixture(Fixture { kind: FixtureKind::Strip { pixels, .. }, patch: Some(p), .. }) => Some((p.strip, *pixels)),
            _ => None,
        })
        .collect();
    assert_eq!(strips, (1..=6).map(|k| (k, 144)).collect::<Vec<_>>());
    assert!(w.outputs.iter().all(|o| !o.enabled), "nothing is sent until an output is turned on");
    // Six heads with gobos and DMX addresses 11 apart, and the group's script compiles.
    let starts: Vec<u32> = w.objects.iter().filter_map(|o| match &o.kind {
        Kind::Fixture(Fixture { patch: Some(Patch { start, head: Some(_), .. }), gobo: Some(_), .. }) => Some(*start),
        _ => None,
    }).collect();
    assert_eq!(starts, vec![1, 12, 23, 34, 45, 56]);
    crate::light_script::compile(HEADS_SCRIPT).unwrap();
    // The camera control's range covers the cameras, and starts on the dolly.
    assert_eq!(w.camera_ids().len(), 3);
    assert_eq!(w.camera, w.camera_ids().last().copied());
    // The model loads, textured.
    let dir = std::env::temp_dir().join(format!("feedback-light-show-{}", std::process::id()));
    write_speaker(&dir).unwrap();
    let m = crate::model::load(&dir.join("speaker.gltf")).unwrap();
    assert!(m.parts[0].texture.is_some());
    assert_eq!(m.bounds, [[-0.45, 0.0, -0.35], [0.45, 1.6, 0.35]]);
    let _ = std::fs::remove_dir_all(&dir);
}
