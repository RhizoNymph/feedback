//! The example projects in `examples/`, built from code so they stay in step with the project
//! format. `cargo test examples` checks they compile and behave;
//! `cargo test write_examples -- --ignored` rewrites them.

use std::collections::HashMap;
use std::path::PathBuf;

use crate::engine::NodeKind;
use crate::graph::{AudioBinding, ControlKind, Graph, Scope};
use crate::modulation::{Julia, JuliaFeature, Lfo, ModKind, ProbeFeature, Rate, Shape};
use crate::notes::{Scale, Target, Timing};

const JULIA: &str = include_str!("../examples/julia-music/shaders/julia1.glsl");
const TRAILS: &str = include_str!("../examples/julia-music/shaders/trails1.glsl");

/// Julia music: a Julia set whose c (the `seed` pad) circles in and out of the Mandelbrot set.
/// Its critical orbit, stepped in 16ths, plays a melody (angle → pitch, radius → velocity) with
/// rests where the orbit has escaped. Where the orbit settles into a cycle, the pattern is that
/// cycle and its period sets the pattern length (3 steps against 4/4, and so on) and the synth's
/// oscillator mix. Tension sets note length (legato while connected, staccato as the set breaks
/// up), opens the filter and brightens the picture; the shader's interior fraction and the
/// trails' motion (probes) shape the synth and the reverb.
pub fn julia_music() -> Graph {
    let mut g = Graph { resolution: [1280, 720], ..Default::default() };
    g.tempo.bpm = 96.0;
    let julia = g.add_node("julia", [40.0, 60.0], JULIA);
    let trails = g.add_node("trails", [320.0, 60.0], TRAILS);
    g.connect(julia, trails, 0);
    g.connect(trails, trails, 1);

    let param = |g: &mut Graph, kind, name: &str, value: [f32; 2], range: [f32; 2], scope: Scope| {
        let id = g.add_param(kind, scope);
        let p = g.param_mut(id).unwrap();
        p.name = name.into();
        p.value = value;
        p.default = value;
        [p.min, p.max] = range;
        id
    };
    let seed = param(&mut g, ControlKind::XyPad, "seed", [-0.5, 0.0], [-1.5, 1.5], Scope::Nodes(vec![julia]));
    let glow = param(&mut g, ControlKind::Knob, "glow", [0.3, 0.0], [0.0, 1.0], Scope::Nodes(vec![julia]));
    // The orbit point being played, for the shader to draw (set by orbit_x / orbit_y below).
    let step = param(&mut g, ControlKind::XyPad, "step", [-2.0, -2.0], [-2.0, 2.0], Scope::Nodes(vec![julia]));

    // c circles (-0.5, 0) with radius 0.72 every 32 beats: through the period-2 bulb, the
    // main cardioid and out into dust above and below.
    let lfo = |g: &mut Graph, phase: f32, pos| {
        g.add_modulator(ModKind::Lfo(Lfo { shape: Shape::Sine, rate: Rate::Beats(32.0), phase, bipolar: true }), pos)
    };
    let cx = lfo(&mut g, 0.0, [40.0, 300.0]);
    let cy = lfo(&mut g, 0.25, [40.0, 450.0]);
    g.add_route(cx, seed, 0);
    g.add_route(cy, seed, 1);
    for (i, r) in g.param_mut(seed).unwrap().mods.iter_mut().enumerate() {
        r.axis = i;
        r.depth = 0.24; // 0.24 of the 3-wide range = 0.72
    }

    // Orbit patterns follow the period: where the orbit settles into a cycle they play that
    // cycle; elsewhere the first 8 steps.
    let julia_mod = |g: &mut Graph, feature, name: &str, pos| {
        let id = g.add_modulator(
            ModKind::Julia(Julia { feature, control: Some(seed), c: [0.0, 0.0], rate: 0.25, length: 8, follow_period: true }),
            pos,
        );
        g.modulator_mut(id).unwrap().name = name.into();
        id
    };
    let melody = julia_mod(&mut g, JuliaFeature::OrbitAngle, "melody", [320.0, 300.0]);
    let rhythm = julia_mod(&mut g, JuliaFeature::OrbitAlive, "rhythm", [320.0, 460.0]);
    let accent = julia_mod(&mut g, JuliaFeature::OrbitRadius, "accent", [320.0, 620.0]);
    let tension = julia_mod(&mut g, JuliaFeature::Tension, "tension", [320.0, 780.0]);
    let period = julia_mod(&mut g, JuliaFeature::Period, "period", [320.0, 920.0]);
    let orbit_x = julia_mod(&mut g, JuliaFeature::OrbitX, "orbit_x", [40.0, 600.0]);
    let orbit_y = julia_mod(&mut g, JuliaFeature::OrbitY, "orbit_y", [40.0, 760.0]);
    // orbit x/y are -2..2 mapped to 0..1; at depth 100% from the bottom of the pad's -2..2
    // range they land on the point itself.
    g.add_route(orbit_x, step, 0);
    g.add_route(orbit_y, step, 1);
    for (i, r) in g.param_mut(step).unwrap().mods.iter_mut().enumerate() {
        r.axis = i;
        r.depth = 1.0;
    }

    // Audio: synth → delay → reverb → speakers.
    let synth = g.add_audio_node(NodeKind::Synth, [900.0, 300.0]);
    let delay = g.add_audio_node(NodeKind::Delay, [1140.0, 300.0]);
    let reverb = g.add_audio_node(NodeKind::Reverb, [1380.0, 300.0]);
    g.connect_audio(synth, delay).unwrap();
    g.connect_audio(delay, reverb).unwrap();
    for n in &mut g.audio_nodes {
        n.output = n.id == reverb;
    }
    if let Some(n) = g.audio_node_mut(synth) {
        n.params[0] = 0.66; // wave 1: square-ish
        n.params[7] = 0.02; // attack
        n.params[8] = 0.35; // decay
        n.params[9] = 0.3; // sustain
        n.params[10] = 0.35; // release
    }

    let notes = g.add_modulator(ModKind::new(6), [600.0, 360.0]);
    if let Some(m) = g.modulator_mut(notes) {
        m.name = "notes".into();
        if let ModKind::Notes(n) = &mut m.kind {
            n.timing = Timing::Every(0.25);
            n.scale = Scale::PentatonicMinor;
            n.root = 9;
            n.low = 57;
            n.range = 24;
            n.length = 0.6;
            n.dynamics = 0.6;
            n.target = Target::Instrument(synth);
        }
    }
    g.add_mod_route(melody, notes).unwrap(); // pitch
    g.add_mod_route(rhythm, notes).unwrap(); // gate
    g.add_mod_route(accent, notes).unwrap(); // velocity: far from the origin plays louder
    g.add_mod_route(tension, notes).unwrap(); // length: legato while connected
    // Velocity reaches down to 40% (the notes' dyn setting), so points near 0 still sound.
    g.modulator_mut(notes).unwrap().mods[3].depth = 0.9;

    // Tension → filter cutoff and glow.
    let cutoff = param(&mut g, ControlKind::Knob, "cutoff", [0.3, 0.0], [0.0, 1.0], Scope::Nodes(vec![]));
    g.param_mut(cutoff).unwrap().audio.push(AudioBinding { node: synth, index: 4 });
    g.add_route(tension, cutoff, 0);
    g.add_route(tension, glow, 0);
    for p in [cutoff, glow] {
        g.param_mut(p).unwrap().mods[0].depth = 0.6;
    }

    // Period → oscillator mix: longer cycles sound richer (0.2 + period / 16).
    let richness = param(&mut g, ControlKind::Knob, "richness", [0.2, 0.0], [0.0, 1.0], Scope::Nodes(vec![]));
    g.param_mut(richness).unwrap().audio.push(AudioBinding { node: synth, index: 3 });
    g.add_route(period, richness, 0);
    g.param_mut(richness).unwrap().mods[0].depth = 1.0;

    // Probes: the shader's interior fraction → resonance; the trails' motion → reverb.
    let probe = |g: &mut Graph, node, feature, smoothing, name: &str, pos| {
        let id = g.add_modulator(ModKind::new(7), pos);
        let m = g.modulator_mut(id).unwrap();
        m.name = name.into();
        if let ModKind::Probe(p) = &mut m.kind {
            p.node = Some(node);
            p.feature = feature;
            p.smoothing = smoothing;
        }
        id
    };
    let interior = probe(&mut g, julia, ProbeFeature::Output(0), 0.8, "interior", [600.0, 620.0]);
    let motion = probe(&mut g, trails, ProbeFeature::Motion, 0.9, "motion", [600.0, 780.0]);
    let body = param(&mut g, ControlKind::Knob, "body", [0.15, 0.0], [0.0, 1.0], Scope::Nodes(vec![]));
    g.param_mut(body).unwrap().audio.push(AudioBinding { node: synth, index: 5 });
    g.add_route(interior, body, 0);
    let space = param(&mut g, ControlKind::Knob, "space", [0.2, 0.0], [0.0, 1.0], Scope::Nodes(vec![]));
    g.param_mut(space).unwrap().audio.push(AudioBinding { node: reverb, index: 3 });
    g.add_route(motion, space, 0);
    for p in [body, space] {
        g.param_mut(p).unwrap().mods[0].depth = 0.7;
    }
    g
}

#[test]
fn julia_music_compiles_and_plays() {
    let g = julia_music();
    for n in &g.nodes {
        let params: Vec<crate::shaders::ParamDecl> = g
            .params_for(n.id)
            .map(|p| crate::shaders::ParamDecl { name: p.name.clone(), ty: p.kind.glsl_type() })
            .collect();
        crate::shaders::compile_entry(&n.source, &params, false).unwrap_or_else(|e| panic!("{}: {e}", n.name));
        if crate::shaders::has_outputs(&n.source) {
            crate::shaders::compile_entry(&n.source, &params, true).unwrap_or_else(|e| panic!("{} outputs: {e}", n.name));
        }
    }
    // Over a full circle of c (32 beats), the orbit plays notes with rests between.
    let slots: HashMap<_, _> = g.audio_order().into_iter().enumerate().map(|(i, id)| (id, i)).collect();
    let mut prog = crate::engine::modprog::ModProgram::compile(&g, &slots, &HashMap::new()).unwrap();
    let (mut ons, mut steps) = (0, 0);
    let mut pitches = std::collections::HashSet::new();
    let mut velocities = std::collections::HashSet::new();
    // Frames from note-on to note-off, at 64 frames per 16th.
    let mut lengths = std::collections::HashSet::new();
    let mut on_at = 0usize;
    for i in 0..128 {
        let beat = i as f64 * 0.25;
        let clock = crate::modulation::Clock { beat, seconds: beat * 60.0 / g.tempo.bpm };
        let block = crate::engine::modprog::Block { span_beats: 0.25, frames: 64, playing: true };
        steps += 1;
        prog.run(clock, block, |_, _, _| {}, |_, m, o| {
            let at = i * 64 + o;
            if m[0] & 0xf0 == 0x90 {
                ons += 1;
                pitches.insert(m[1]);
                velocities.insert(m[2]);
                on_at = at;
            } else {
                lengths.insert((at - on_at) / 8);
            }
        });
    }
    assert!(ons > 16 && ons < steps, "{ons} notes in {steps} steps");
    assert!(pitches.len() >= 4, "a melody, not a drone: {pitches:?}");
    assert!(velocities.len() >= 3, "accents vary: {velocities:?}");
    assert!(lengths.len() >= 2, "note lengths vary: {lengths:?}");
}

#[test]
#[ignore]
fn write_examples() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples");
    julia_music().save(&root.join("julia-music")).unwrap();
}

#[test]
fn follow_period_plays_the_cycle() {
    // The rabbit (c ≈ -0.12 + 0.75i) settles into a 3-cycle: the pattern is that cycle.
    let j = Julia { feature: JuliaFeature::OrbitAngle, control: None, c: [-0.12, 0.75], rate: 0.25, length: 8, follow_period: true };
    assert_eq!(j.pattern(j.c), (crate::julia::SETTLE, 3));
    let notes: Vec<u32> = (0..9).map(|i| (j.value(j.c, i as f64 * 0.25) * 1000.0) as u32).collect();
    assert_eq!(notes[0..3], notes[3..6], "repeats every 3 steps");
    assert_eq!(notes[3..6], notes[6..9]);
    assert!(notes[0] != notes[1] && notes[1] != notes[2], "three different points");
    // Outside the set there is no cycle: the first 8 steps.
    assert_eq!(j.pattern([0.4, 0.0]), (1, 8));
}

#[test]
#[ignore]
fn print_julia_music() {
    let g = julia_music();
    let slots: HashMap<_, _> = g.audio_order().into_iter().enumerate().map(|(i, id)| (id, i)).collect();
    let mut prog = crate::engine::modprog::ModProgram::compile(&g, &slots, &HashMap::new()).unwrap();
    let mut bar = String::new();
    for i in 0..128 {
        let beat = i as f64 * 0.25;
        let clock = crate::modulation::Clock { beat, seconds: beat * 60.0 / g.tempo.bpm };
        let block = crate::engine::modprog::Block { span_beats: 0.25, frames: 64, playing: true };
        let mut cell = "  .    ".to_string();
        prog.run(clock, block, |_, _, _| {}, |_, m, _| {
            if m[0] & 0xf0 == 0x90 {
                cell = format!("{:<4}{:>3}", crate::notes::note_name(m[1]), m[2]);
            }
        });
        bar.push_str(&cell);
        bar.push(' ');
        if i % 16 == 15 {
            println!("bar {:>2}: {bar}", i / 16 + 1);
            bar.clear();
        }
    }
}
