//! The example projects in `examples/`, built from code so they stay in step with the project
//! format. `cargo test examples` checks they compile and behave;
//! `cargo test write_examples -- --ignored` rewrites them.

use std::collections::HashMap;
use std::path::PathBuf;

use crate::engine::NodeKind;
use crate::graph::{AudioBinding, ControlKind, Graph, ParamId, Scope, ScriptBinding};
use crate::modulation::{Julia, JuliaFeature, Lfo, ModKind, ProbeFeature, Rate, Script, Shape};
use crate::notes::{Scale, Target, Timing};

const JULIA: &str = include_str!("../examples/julia-music/shaders/julia1.glsl");
const TRAILS: &str = include_str!("../examples/julia-music/shaders/trails1.glsl");
const PATH: &str = include_str!("../examples/julia-music/scripts/path.glsl");
const SWARM: &str = include_str!("../examples/kuramoto/shaders/swarm1.glsl");
const SWARM_TRAILS: &str = include_str!("../examples/kuramoto/shaders/trails1.glsl");

fn param(g: &mut Graph, kind: ControlKind, name: &str, value: [f32; 2], range: [f32; 2], scope: Scope) -> crate::graph::ParamId {
    let id = g.add_param(kind, scope);
    let p = g.param_mut(id).unwrap();
    p.name = name.into();
    p.value = value;
    p.default = value;
    [p.min, p.max] = range;
    id
}

/// Kuramoto sync, with nothing built in for it: a script modulator (ADR-56) integrates eight
/// coupled oscillators and plays a note each time one completes a cycle. A slow LFO raises
/// their coupling and lowers it again: a loose polyrhythm draws together into flams, then
/// locks into one chord on the pulse, then comes apart. The script's outputs (sync, mean
/// phase, pulse) drive a ring of lights and the synth's filter and reverb.
pub fn kuramoto() -> Graph {
    let mut g = Graph { resolution: [1280, 720], ..Default::default() };
    g.tempo.bpm = 100.0;
    let swarm = g.add_node("swarm", [40.0, 60.0], SWARM);
    let trails = g.add_node("trails", [320.0, 60.0], SWARM_TRAILS);
    g.connect(swarm, trails, 0);
    g.connect(trails, trails, 1);

    let script = Script::new(PathBuf::from(crate::graph::SCRIPT_DIR).join("kuramoto.glsl"), crate::script::KURAMOTO);
    let kura = g.add_modulator(ModKind::Script(script), [320.0, 300.0]);
    let m = g.modulator_mut(kura).unwrap();
    m.name = "kuramoto".into();
    if let ModKind::Script(s) = &mut m.kind {
        s.set_value("coupling", 0.1);
        s.set_value("detune", 0.15);
        s.set_value("rate", 0.5);
    }
    // Coupling rises from 0.1 to about 0.46 and back every 64 beats (16 bars): it crosses the
    // threshold where the group locks on the way up and comes apart on the way down.
    let tide = g.add_modulator(ModKind::Lfo(Lfo { shape: Shape::Sine, rate: Rate::Beats(64.0), phase: 0.0, bipolar: false }), [40.0, 300.0]);
    g.modulator_mut(tide).unwrap().name = "tide".into();
    g.add_mod_route(tide, kura, 0).unwrap(); // the first knob: coupling
    g.modulator_mut(kura).unwrap().mods[0].depth = 0.12; // of the 0..3 range

    // The outputs, as controls the swarm shader reads.
    let sync = param(&mut g, ControlKind::Knob, "sync", [0.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![swarm]));
    let mean = param(&mut g, ControlKind::Knob, "mean", [0.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![swarm]));
    let pulse = param(&mut g, ControlKind::Knob, "pulse", [0.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![swarm]));
    for (p, output) in [(sync, 0), (mean, 1), (pulse, 2)] {
        g.add_route(kura, p, 0, output);
        g.param_mut(p).unwrap().mods[0].depth = 1.0;
    }

    // Audio: synth → delay → reverb → speakers, played by the oscillators' hits.
    let synth = g.add_audio_node(NodeKind::Synth, [900.0, 300.0]);
    let delay = g.add_audio_node(NodeKind::Delay, [1140.0, 300.0]);
    let reverb = g.add_audio_node(NodeKind::Reverb, [1380.0, 300.0]);
    g.connect_audio(synth, delay).unwrap();
    g.connect_audio(delay, reverb).unwrap();
    for n in &mut g.audio_nodes {
        n.output = n.id == reverb;
    }
    if let Some(n) = g.audio_node_mut(synth) {
        n.params[0] = 0.25; // wave 1: towards triangle
        n.params[7] = 0.005; // attack
        n.params[8] = 0.4; // decay
        n.params[9] = 0.1; // sustain
        n.params[10] = 0.5; // release
    }
    let notes = g.add_modulator(ModKind::new(6), [600.0, 300.0]);
    if let Some(m) = g.modulator_mut(notes) {
        m.name = "notes".into();
        if let ModKind::Notes(n) = &mut m.kind {
            n.scale = Scale::PentatonicMinor;
            n.root = 9;
            n.low = 57;
            n.range = 24;
            n.length = 0.3;
            n.dynamics = 0.7;
            n.target = Target::Instrument(synth);
        }
    }
    // A script into fresh Notes plays its hits.
    g.add_mod_route(kura, notes, 0).unwrap();

    // In step: a brighter filter and a drier sound; scattered: darker and washier.
    let cutoff = param(&mut g, ControlKind::Knob, "cutoff", [0.25, 0.0], [0.0, 1.0], Scope::Nodes(vec![]));
    g.param_mut(cutoff).unwrap().audio.push(AudioBinding { node: synth, index: 4 });
    g.add_route(kura, cutoff, 0, 0);
    g.param_mut(cutoff).unwrap().mods[0].depth = 0.45;
    let space = param(&mut g, ControlKind::Knob, "space", [0.55, 0.0], [0.0, 1.0], Scope::Nodes(vec![]));
    g.param_mut(space).unwrap().audio.push(AudioBinding { node: reverb, index: 3 });
    g.add_route(kura, space, 0, 0);
    g.param_mut(space).unwrap().mods[0].depth = -0.35;
    g
}

/// (beat, note) for every note `g` plays over `beats`, in 10 ms blocks.
fn play(g: &Graph, beats: f64) -> Vec<(f64, u8)> {
    let slots: HashMap<_, _> = g.audio_order().into_iter().enumerate().map(|(i, id)| (id, i)).collect();
    let mut prog = crate::engine::modprog::ModProgram::compile(g, &slots, &HashMap::new()).unwrap();
    let bpm = g.tempo.bpm;
    let dt = 0.01;
    let mut out = Vec::new();
    for i in 0..(beats * 60.0 / bpm / dt).round() as usize {
        let seconds = i as f64 * dt;
        let clock = crate::modulation::Clock { beat: seconds * bpm / 60.0, seconds };
        let block = crate::engine::modprog::Block { span_beats: dt * bpm / 60.0, frames: 480, playing: true, seconds: dt };
        prog.run(clock, block, |_, _, _| {}, |_, m, o| {
            if m[0] & 0xf0 == 0x90 {
                out.push((clock.beat + o as f64 / 480.0 * dt * bpm / 60.0, m[1]));
            }
        });
    }
    out
}

#[test]
fn kuramoto_compiles_and_locks() {
    let g = kuramoto();
    for n in &g.nodes {
        let params: Vec<crate::shaders::ParamDecl> = g
            .params_for(n.id)
            .map(|p| crate::shaders::ParamDecl { name: p.name.clone(), ty: p.kind.glsl_type() })
            .collect();
        crate::shaders::compile_entry(&n.source, &params, false).unwrap_or_else(|e| panic!("{}: {e}", n.name));
    }
    let notes = play(&g, 64.0);
    // Notes that start within a 32nd of another: chords and flams rather than lone hits.
    let together = |from: f64, to: f64| {
        let span: Vec<f64> = notes.iter().map(|n| n.0).filter(|b| (from..to).contains(b)).collect();
        let close = span.iter().filter(|b| span.iter().filter(|c| (*c - *b).abs() < 0.125).count() >= 3).count();
        (span.len(), close as f64 / span.len().max(1) as f64)
    };
    let (loose_n, loose) = together(0.0, 8.0);
    let (locked_n, locked) = together(28.0, 36.0);
    assert!(loose_n > 20 && locked_n > 20, "it plays throughout: {loose_n}, {locked_n}");
    assert!(loose < 0.5, "weak coupling: scattered hits ({loose:.2} land together)");
    assert!(locked > 0.9, "strong coupling: chords ({locked:.2} land together)");
    let pitches: std::collections::HashSet<u8> = notes.iter().map(|n| n.1).collect();
    assert_eq!(pitches.len(), 8, "one pitch per oscillator: {pitches:?}");
}

#[test]
#[ignore]
fn print_kuramoto() {
    let notes = play(&kuramoto(), 64.0);
    for bar in 0..16 {
        let line: String = (0..32)
            .map(|k| {
                let (a, b) = (bar as f64 * 4.0 + k as f64 / 8.0, bar as f64 * 4.0 + (k + 1) as f64 / 8.0);
                match notes.iter().filter(|n| (a..b).contains(&n.0)).count() {
                    0 => '.',
                    n if n < 10 => char::from_digit(n as u32, 10).unwrap(),
                    _ => '+',
                }
            })
            .collect();
        println!("bar {:>2}: {line}", bar + 1);
    }
}

/// A control in the bar driving a script's knob (as Alt+K on its `uniform` line makes).
fn script_knob(g: &mut Graph, script: crate::graph::NodeId, name: &str, value: f32, range: [f32; 2]) -> ParamId {
    let id = param(g, ControlKind::Knob, name, [value, 0.0], range, Scope::Nodes(Vec::new()));
    g.param_mut(id).unwrap().scripts.push(ScriptBinding { script, uniform: name.into(), axis: 0 });
    id
}

/// Julia music: a Julia set whose c (the `seed` pad) circles in and out of the Mandelbrot set.
/// Its critical orbit, stepped in 16ths, plays a melody (angle → pitch, radius → velocity) with
/// rests where the orbit has escaped. Where the orbit settles into a cycle, the pattern is that
/// cycle and its period sets the pattern length (3 steps against 4/4, and so on) and the synth's
/// oscillator mix. Tension sets note length (legato while connected, staccato as the set breaks
/// up), opens the filter and brightens the picture; the shader's interior fraction and the
/// trails' motion (probes) shape the synth and the reverb.
///
/// Laid out for playing: a `path` script draws c's loop (radius, speed and a rose-shaped
/// wobble are knobs in the bar), the shaders' look is on knobs (view, hue, trail, swirl), and
/// the bar is ordered so Push's first page of eight is the performance set: seed (x, y),
/// radius, wobble, glow, cutoff, space, trail. The second page is the deeper one.
pub fn julia_music() -> Graph {
    let mut g = Graph { resolution: [1280, 720], ..Default::default() };
    g.tempo.bpm = 96.0;
    let julia = g.add_node("julia", [40.0, 60.0], JULIA);
    let trails = g.add_node("trails", [320.0, 60.0], TRAILS);
    g.connect(julia, trails, 0);
    g.connect(trails, trails, 1);

    let seed = param(&mut g, ControlKind::XyPad, "seed", [-0.5, 0.0], [-1.5, 1.5], Scope::Nodes(vec![julia]));
    let glow = param(&mut g, ControlKind::Knob, "glow", [0.3, 0.0], [0.0, 1.0], Scope::Nodes(vec![julia]));
    param(&mut g, ControlKind::Knob, "view", [1.6, 0.0], [0.6, 3.0], Scope::Nodes(vec![julia]));
    param(&mut g, ControlKind::Knob, "hue", [3.0, 0.0], [0.0, 6.28], Scope::Nodes(vec![julia]));
    param(&mut g, ControlKind::Knob, "trail", [0.94, 0.0], [0.8, 0.99], Scope::Nodes(vec![trails]));
    param(&mut g, ControlKind::Knob, "swirl", [0.003, 0.0], [-0.02, 0.02], Scope::Nodes(vec![trails]));
    // The orbit point being played, for the shader to draw (set by orbit_x / orbit_y below).
    let step = param(&mut g, ControlKind::XyPad, "step", [-2.0, -2.0], [-2.0, 2.0], Scope::Nodes(vec![julia]));

    // c circles the seed (-0.5, 0) with radius 0.72 every 32 beats: through the period-2
    // bulb, the main cardioid and out into dust above and below. The path script draws it.
    let script = Script::new(PathBuf::from(crate::graph::SCRIPT_DIR).join("path.glsl"), PATH);
    let path = g.add_modulator(ModKind::Script(script), [40.0, 300.0]);
    g.modulator_mut(path).unwrap().name = "path".into();
    script_knob(&mut g, path, "radius", 0.72, [0.0, 1.2]);
    script_knob(&mut g, path, "wobble", 0.0, [0.0, 0.6]);
    script_knob(&mut g, path, "circle", 32.0, [4.0, 64.0]);
    g.add_route(path, seed, 0, 0);
    g.add_route(path, seed, 1, 1);
    for (i, r) in g.param_mut(seed).unwrap().mods.iter_mut().enumerate() {
        r.axis = i;
        r.depth = 1.0 / 3.0; // one unit of output is one unit of c (the pad is 3 wide)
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
    let orbit_x = julia_mod(&mut g, JuliaFeature::OrbitX, "orbit_x", [40.0, 640.0]);
    let orbit_y = julia_mod(&mut g, JuliaFeature::OrbitY, "orbit_y", [40.0, 800.0]);
    // orbit x/y are -2..2 mapped to 0..1; at depth 100% from the bottom of the pad's -2..2
    // range they land on the point itself.
    g.add_route(orbit_x, step, 0, 0);
    g.add_route(orbit_y, step, 1, 0);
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
    g.add_mod_route(melody, notes, 0).unwrap(); // pitch
    g.add_mod_route(rhythm, notes, 0).unwrap(); // gate
    g.add_mod_route(accent, notes, 0).unwrap(); // velocity: far from the origin plays louder
    g.add_mod_route(tension, notes, 0).unwrap(); // length: legato while connected
    // Velocity reaches down to 40% (the notes' dyn setting), so points near 0 still sound.
    g.modulator_mut(notes).unwrap().mods[3].depth = 0.9;

    // Tension → filter cutoff and glow.
    let cutoff = param(&mut g, ControlKind::Knob, "cutoff", [0.3, 0.0], [0.0, 1.0], Scope::Nodes(vec![]));
    g.param_mut(cutoff).unwrap().audio.push(AudioBinding { node: synth, index: 4 });
    g.add_route(tension, cutoff, 0, 0);
    g.add_route(tension, glow, 0, 0);
    for p in [cutoff, glow] {
        g.param_mut(p).unwrap().mods[0].depth = 0.6;
    }

    // Period → oscillator mix: longer cycles sound richer (0.2 + period / 16).
    let richness = param(&mut g, ControlKind::Knob, "richness", [0.2, 0.0], [0.0, 1.0], Scope::Nodes(vec![]));
    g.param_mut(richness).unwrap().audio.push(AudioBinding { node: synth, index: 3 });
    g.add_route(period, richness, 0, 0);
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
    g.add_route(interior, body, 0, 0);
    let space = param(&mut g, ControlKind::Knob, "space", [0.2, 0.0], [0.0, 1.0], Scope::Nodes(vec![]));
    g.param_mut(space).unwrap().audio.push(AudioBinding { node: reverb, index: 3 });
    g.add_route(motion, space, 0, 0);
    for p in [body, space] {
        g.param_mut(p).unwrap().mods[0].depth = 0.7;
    }

    // The bar in Push pages of eight (an XY pad takes two encoders). `step` is driven by the
    // orbit, so it goes last, out of the way.
    let order = [
        "seed", "radius", "wobble", "glow", "cutoff", "space", "trail", // page 1
        "circle", "view", "hue", "swirl", "body", "richness", "step", // page 2
    ];
    g.params.sort_by_key(|p| order.iter().position(|n| *n == p.name).unwrap_or(order.len()));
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
        let block = crate::engine::modprog::Block { span_beats: 0.25, frames: 64, playing: true, seconds: 15.0 / g.tempo.bpm };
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

pub mod light_show;
pub use light_show::light_show;

fn examples_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples")
}

#[test]
#[ignore]
fn write_examples() {
    write_julia_music();
    write_kuramoto();
}

#[test]
#[ignore]
fn write_julia_music() {
    julia_music().save(&examples_dir().join("julia-music")).unwrap();
}

#[test]
#[ignore]
fn write_kuramoto() {
    kuramoto().save(&examples_dir().join("kuramoto")).unwrap();
}

#[test]
fn julia_music_pages_are_laid_out_for_push() {
    let g = julia_music();
    let names: Vec<&str> = g.params.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names[..7], ["seed", "radius", "wobble", "glow", "cutoff", "space", "trail"]);
    // Two pages of eight encoder slots exactly (seed and step are two each).
    let slots: usize = g.params.iter().map(|p| if p.kind == ControlKind::XyPad { 2 } else { 1 }).sum();
    assert_eq!(slots, 16);
    // The path's knobs are bound to its script.
    let path = g.modulators.iter().find(|m| m.name == "path").unwrap().id;
    for k in ["radius", "wobble", "circle"] {
        assert!(g.script_control(path, k).is_some(), "{k}");
    }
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
        let block = crate::engine::modprog::Block { span_beats: 0.25, frames: 64, playing: true, seconds: 15.0 / g.tempo.bpm };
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

#[test]
fn path_script_compiles() {
    crate::script::compile(PATH).unwrap();
}

// --- More examples: each a different idea for a script to drive. ---

const LORENZ: &str = include_str!("../examples/lorenz/scripts/lorenz.glsl");
const WINGS: &str = include_str!("../examples/lorenz/shaders/wings1.glsl");
const RULE: &str = include_str!("../examples/automaton/scripts/rule.glsl");
const HISTORY: &str = include_str!("../examples/automaton/shaders/history1.glsl");
const CELLS: &str = include_str!("../examples/automaton/shaders/cells1.glsl");
const MEADOW_SCRIPT: &str = include_str!("../examples/ecology/scripts/meadow.glsl");
const DEN: &str = include_str!("../examples/ecology/scripts/den.glsl");
const MEADOW: &str = include_str!("../examples/ecology/shaders/meadow1.glsl");
const FOXES: &str = include_str!("../examples/ecology/shaders/foxes1.glsl");
const GARDENER: &str = include_str!("../examples/gray-scott/scripts/gardener.glsl");
const RD: &str = include_str!("../examples/gray-scott/shaders/rd1.glsl");
const INK: &str = include_str!("../examples/gray-scott/shaders/ink1.glsl");
const GS_RAMP: &str = include_str!("../examples/gray-scott/shaders/ramp1.glsl");
const LOOKUP: &str = include_str!("../examples/gray-scott/shaders/lookup1.glsl");
const PHASE: &str = include_str!("../examples/phase/scripts/phase.glsl");
const RINGS: &str = include_str!("../examples/phase/shaders/rings1.glsl");

type Id = crate::graph::NodeId;

/// A script modulator from `scripts/<file>`.
fn script(g: &mut Graph, name: &str, file: &str, source: &str, pos: [f32; 2]) -> Id {
    let s = Script::new(PathBuf::from(crate::graph::SCRIPT_DIR).join(file), source);
    let id = g.add_modulator(ModKind::Script(s), pos);
    g.modulator_mut(id).unwrap().name = name.into();
    id
}

/// Routes output `output` of `source` into `param` (on `axis`) at `depth`.
fn drive(g: &mut Graph, source: Id, output: u8, param: ParamId, axis: usize, depth: f32) {
    assert!(g.add_route(source, param, axis, output));
    let r = g.param_mut(param).unwrap().mods.last_mut().unwrap();
    r.axis = axis;
    r.depth = depth;
}

/// A control in the bar driving parameter `index` of an audio node.
fn audio_knob(g: &mut Graph, name: &str, value: f32, node: Id, index: usize) -> ParamId {
    let id = param(g, ControlKind::Knob, name, [value, 0.0], [0.0, 1.0], Scope::Nodes(vec![]));
    g.param_mut(id).unwrap().audio.push(AudioBinding { node, index: index as u32 });
    id
}

/// synth → each of `fx` → speakers, left to right from `at`. Returns every node, synth first.
fn chain(g: &mut Graph, at: [f32; 2], fx: &[NodeKind]) -> Vec<Id> {
    let mut ids = vec![g.add_audio_node(NodeKind::Synth, at)];
    for (i, k) in fx.iter().enumerate() {
        let id = g.add_audio_node(*k, [at[0] + 240.0 * (i + 1) as f32, at[1]]);
        g.connect_audio(*ids.last().unwrap(), id).unwrap();
        ids.push(id);
    }
    let last = *ids.last().unwrap();
    for n in &mut g.audio_nodes {
        if ids.contains(&n.id) {
            n.output = n.id == last;
        }
    }
    ids
}

/// Sets parameters of an audio node by index (for a synth, see `engine::synth::PARAMS`).
fn set(g: &mut Graph, node: Id, settings: &[(usize, f32)]) {
    let n = g.audio_node_mut(node).unwrap();
    for (i, v) in settings {
        n.params[*i] = *v;
    }
}

/// A Notes modulator playing `source`'s hits on `synth`: `low` up `range` semitones of `scale`.
#[allow(clippy::too_many_arguments)]
fn hits(g: &mut Graph, source: Id, synth: Id, scale: Scale, root: u8, low: u8, range: u8, length: f32, pos: [f32; 2]) -> Id {
    let id = g.add_modulator(ModKind::new(6), pos);
    let m = g.modulator_mut(id).unwrap();
    m.name = "notes".into();
    if let ModKind::Notes(n) = &mut m.kind {
        n.scale = scale;
        n.root = root;
        n.low = low;
        n.range = range;
        n.length = length;
        n.dynamics = 0.7;
        n.target = Target::Instrument(synth);
    }
    g.add_mod_route(source, id, 0).unwrap();
    assert!(matches!(g.modulator(id).map(|m| &m.kind), Some(ModKind::Notes(n)) if n.timing == Timing::Hits));
    id
}

fn sort_bar(g: &mut Graph, order: &[&str]) {
    g.params.sort_by_key(|p| order.iter().position(|n| *n == p.name).unwrap_or(order.len()));
}

/// Lorenz: the strange attractor as a melody. A script integrates the Lorenz system and plays
/// a note at the top of every loop around a wing (pitch from the height of the peak, register
/// from the wing), so the line is deterministic chaos: never repeating, but with a grammar
/// (Lorenz's return map). The picture is the flight itself, painted as it goes, and the sound
/// pans with it. A slow LFO breathes `rho` across the edge of chaos (about 24.7): the melody
/// settles towards one note, then breaks out again.
pub fn lorenz() -> Graph {
    let mut g = Graph { resolution: [1280, 720], ..Default::default() };
    g.tempo.bpm = 84.0;
    let wings = g.add_node("wings", [40.0, 60.0], WINGS);
    g.connect(wings, wings, 0);
    let on = || Scope::Nodes(vec![wings]);
    let head = param(&mut g, ControlKind::XyPad, "head", [0.0, 0.0], [-1.0, 1.0], on());
    let tail = param(&mut g, ControlKind::XyPad, "tail", [0.0, 0.0], [-1.0, 1.0], on());
    let height = param(&mut g, ControlKind::Knob, "height", [0.0, 0.0], [0.0, 1.0], on());
    let tail_height = param(&mut g, ControlKind::Knob, "tail_height", [0.0, 0.0], [0.0, 1.0], on());
    let wing = param(&mut g, ControlKind::Knob, "wing", [0.0, 0.0], [0.0, 1.0], on());
    let flash = param(&mut g, ControlKind::Knob, "flash", [0.0, 0.0], [0.0, 1.0], on());
    param(&mut g, ControlKind::Knob, "fade", [0.993, 0.0], [0.9, 0.999], on());
    param(&mut g, ControlKind::Knob, "turn", [0.06, 0.0], [-0.5, 0.5], on());

    let lz = script(&mut g, "lorenz", "lorenz.glsl", LORENZ, [40.0, 300.0]);
    let rho = script_knob(&mut g, lz, "rho", 28.0, [10.0, 60.0]);
    script_knob(&mut g, lz, "speed", 1.5, [0.2, 4.0]);
    script_knob(&mut g, lz, "grid", 0.0, [0.0, 1.0]);
    // Outputs: x y z tx ty tz wing flash. The pads are -1..1, so depth 0.5 is one to one.
    drive(&mut g, lz, 0, head, 0, 0.5);
    drive(&mut g, lz, 1, head, 1, 0.5);
    drive(&mut g, lz, 2, height, 0, 1.0);
    drive(&mut g, lz, 3, tail, 0, 0.5);
    drive(&mut g, lz, 4, tail, 1, 0.5);
    drive(&mut g, lz, 5, tail_height, 0, 1.0);
    drive(&mut g, lz, 6, wing, 0, 1.0);
    drive(&mut g, lz, 7, flash, 0, 1.0);

    // rho breathes 22..34 every 64 beats (16 bars), across the edge of chaos and back.
    let tide = g.add_modulator(ModKind::Lfo(Lfo { shape: Shape::Sine, rate: Rate::Beats(64.0), phase: 0.0, bipolar: true }), [40.0, 520.0]);
    g.modulator_mut(tide).unwrap().name = "tide".into();
    drive(&mut g, tide, 0, rho, 0, 6.0 / 50.0);

    // Audio: a glassy pluck that pans with the flight.
    let a = chain(&mut g, [700.0, 300.0], &[NodeKind::Delay, NodeKind::Gain, NodeKind::Reverb]);
    set(&mut g, a[0], &[(0, 0.5), (1, 0.0), (3, 0.3), (5, 0.4), (7, 0.003), (8, 0.62), (9, 0.0), (10, 0.7), (11, 0.35)]);
    hits(&mut g, lz, a[0], Scale::Dorian, 2, 50, 31, 0.5, [420.0, 300.0]);
    let pan = audio_knob(&mut g, "pan", 0.5, a[2], 1);
    drive(&mut g, lz, 0, pan, 0, 0.4);
    let cutoff = audio_knob(&mut g, "cutoff", 0.25, a[0], 4);
    drive(&mut g, lz, 2, cutoff, 0, 0.6);
    let space = audio_knob(&mut g, "space", 0.35, a[3], 3);
    drive(&mut g, lz, 6, space, 0, 0.15);
    audio_knob(&mut g, "echo", 0.3, a[1], 3);

    sort_bar(&mut g, &["rho", "speed", "grid", "fade", "turn", "cutoff", "space", "echo", "pan", "head", "tail", "height", "tail_height", "wing", "flash"]);
    g
}

/// Automaton: an elementary cellular automaton as a step sequencer. Sixteen cells in a ring;
/// the playhead walks them in 16ths and every live cell plays (pitches stepped by fifths
/// round the ring). Each bar the row becomes its next generation by `rule`, and the picture
/// is the history scrolling down, the classic Wolfram diagram, so you watch the score you've
/// played. Rule 90 grows Sierpinski triangles, 30 is chaos, 110 computes, 184 is traffic.
pub fn automaton() -> Graph {
    let mut g = Graph { resolution: [1280, 720], ..Default::default() };
    g.tempo.bpm = 112.0;
    let history = g.add_node("history", [40.0, 60.0], HISTORY);
    let cells = g.add_node("cells", [320.0, 60.0], CELLS);
    g.connect(history, history, 0);
    g.connect(history, cells, 0);
    let row = param(&mut g, ControlKind::Knob, "row", [0.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![history]));
    let fresh = param(&mut g, ControlKind::Knob, "fresh", [0.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![history]));
    let generation = param(&mut g, ControlKind::Knob, "gen", [0.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![history]));
    let head = param(&mut g, ControlKind::Knob, "head", [0.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![cells]));
    let flash = param(&mut g, ControlKind::Knob, "flash", [0.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![cells]));
    let hue = param(&mut g, ControlKind::Knob, "hue", [0.05, 0.0], [0.0, 1.0], Scope::Nodes(vec![cells]));

    let rule = script(&mut g, "rule", "rule.glsl", RULE, [40.0, 300.0]);
    script_knob(&mut g, rule, "rule", 90.0, [0.0, 255.0]);
    script_knob(&mut g, rule, "repeats", 1.0, [1.0, 4.0]);
    script_knob(&mut g, rule, "thin", 0.2, [0.0, 1.0]);
    script_knob(&mut g, rule, "reseed", 0.0, [0.0, 1.0]);
    // Outputs: row head fresh alive gen flash.
    drive(&mut g, rule, 0, row, 0, 1.0);
    drive(&mut g, rule, 1, head, 0, 1.0);
    drive(&mut g, rule, 2, fresh, 0, 1.0);
    drive(&mut g, rule, 4, generation, 0, 1.0);
    drive(&mut g, rule, 5, flash, 0, 1.0);
    // The more alive, the warmer the colour.
    drive(&mut g, rule, 3, hue, 0, 0.12);

    // Audio: a mallet through a ping-pong delay; the more cells alive, the brighter.
    let a = chain(&mut g, [700.0, 300.0], &[NodeKind::Delay, NodeKind::Reverb]);
    set(&mut g, a[0], &[(0, 0.33), (1, 0.66), (2, 0.6), (3, 0.25), (5, 0.3), (6, 0.8), (7, 0.002), (8, 0.5), (9, 0.0), (10, 0.5), (11, 0.3)]);
    set(&mut g, a[1], &[(0, 0.3)]);
    hits(&mut g, rule, a[0], Scale::PentatonicMajor, 2, 62, 24, 0.2, [420.0, 300.0]);
    let cutoff = audio_knob(&mut g, "cutoff", 0.3, a[0], 4);
    drive(&mut g, rule, 3, cutoff, 0, 0.4);
    audio_knob(&mut g, "echo", 0.25, a[1], 3);
    audio_knob(&mut g, "space", 0.3, a[2], 3);

    sort_bar(&mut g, &["rule", "repeats", "thin", "reseed", "hue", "cutoff", "echo", "space", "row", "fresh", "gen", "head", "flash"]);
    g
}

/// Ecology: Lotka-Volterra predator and prey as two devices, two tracks. The meadow script
/// runs the model and plays the rabbits (busier the more there are); its foxes output drives
/// the den script, which plays the foxes' bass line, so one script plays through another.
/// Rabbits boom, foxes follow, rabbits crash, foxes starve: the song's form is the cycle.
/// In TRACKS the foxes' eyes blend over the meadow (add), and each has its own fader.
pub fn ecology() -> Graph {
    let mut g = Graph { resolution: [1280, 720], ..Default::default() };
    g.tempo.bpm = 118.0;

    // The meadow: shader, model, a pluck.
    let meadow = g.add_node("meadow", [40.0, 60.0], MEADOW);
    let rabbits = param(&mut g, ControlKind::Knob, "rabbits", [0.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![meadow]));
    let hop = param(&mut g, ControlKind::Knob, "hop", [0.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![meadow]));
    param(&mut g, ControlKind::Knob, "lush", [0.6, 0.0], [0.0, 1.0], Scope::Nodes(vec![meadow]));
    let model = script(&mut g, "meadow", "meadow.glsl", MEADOW_SCRIPT, [40.0, 300.0]);
    script_knob(&mut g, model, "birth", 1.0, [0.3, 2.0]);
    script_knob(&mut g, model, "hunger", 1.0, [0.3, 2.0]);
    script_knob(&mut g, model, "cycle", 32.0, [8.0, 128.0]);
    script_knob(&mut g, model, "noise", 0.3, [0.0, 1.0]);
    // Outputs: rabbits foxes flash season.
    drive(&mut g, model, 0, rabbits, 0, 1.0);
    drive(&mut g, model, 2, hop, 0, 1.0);
    let r = chain(&mut g, [700.0, 300.0], &[NodeKind::Delay, NodeKind::Reverb]);
    set(&mut g, r[0], &[(0, 0.2), (1, 0.5), (3, 0.2), (7, 0.002), (8, 0.42), (9, 0.0), (10, 0.4), (11, 0.3)]);
    let rn = hits(&mut g, model, r[0], Scale::PentatonicMajor, 7, 67, 24, 0.12, [420.0, 300.0]);
    let bright = audio_knob(&mut g, "bright", 0.45, r[0], 4);
    drive(&mut g, model, 0, bright, 0, 0.3);
    audio_knob(&mut g, "meadow_space", 0.25, r[2], 3);

    // The den: shader, bass line, a growl.
    let foxes = g.add_node("foxes", [40.0, 700.0], FOXES);
    let fox_count = param(&mut g, ControlKind::Knob, "foxes", [0.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![foxes]));
    let glow = param(&mut g, ControlKind::Knob, "glow", [0.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![foxes]));
    let den = script(&mut g, "den", "den.glsl", DEN, [40.0, 940.0]);
    if let Some(ModKind::Script(s)) = g.modulator_mut(den).map(|m| &mut m.kind) {
        s.set_value("foxes", 0.0);
    }
    script_knob(&mut g, den, "prowl", 0.6, [0.0, 1.0]);
    // The meadow's foxes output plays the den: a script driving a script's knob.
    g.add_mod_route(model, den, 1).unwrap();
    g.modulator_mut(den).unwrap().mods[0].depth = 1.0;
    drive(&mut g, model, 1, fox_count, 0, 1.0);
    drive(&mut g, den, 0, glow, 0, 1.0);
    let f = chain(&mut g, [700.0, 940.0], &[NodeKind::Drive, NodeKind::Reverb]);
    set(&mut g, f[0], &[(0, 0.66), (1, 0.66), (2, 0.55), (4, 0.2), (5, 0.45), (6, 0.5), (7, 0.005), (8, 0.4), (9, 0.3), (10, 0.25), (11, 0.3)]);
    set(&mut g, f[2], &[(3, 0.12)]);
    let fnotes = hits(&mut g, den, f[0], Scale::PentatonicMinor, 9, 33, 12, 0.45, [420.0, 940.0]);
    let growl = audio_knob(&mut g, "growl", 0.3, f[1], 0);
    drive(&mut g, model, 1, growl, 0, 0.4);

    let m_dev = g.make_device(&[vec![meadow, model, rn], r].concat()).unwrap();
    let f_dev = g.make_device(&[vec![foxes, den, fnotes], f].concat()).unwrap();
    g.device_mut(m_dev).unwrap().name = "meadow".into();
    let d = g.device_mut(f_dev).unwrap();
    d.name = "den".into();
    d.track.blend = crate::device::Blend::Add;
    d.track.volume = 0.7;
    g.sync_mix();

    sort_bar(&mut g, &["birth", "hunger", "cycle", "noise", "lush", "bright", "meadow_space", "prowl", "growl", "rabbits", "hop", "foxes", "glow"]);
    g
}

/// Gray-Scott: reaction-diffusion read like a music box. A shader grows the pattern (coral,
/// mazes, labyrinths, worms, as the gardener script moves feed and kill through
/// the seasons and drips in seeds); the same shader reports how much pattern sits under four
/// points on the gardener's playhead column, four probes carry that back into the script, and
/// the script plays wherever the column crosses into pattern. The picture is the score, and it
/// grows while it plays. A lookup node recolours the ink through a colour ramp (its own node in
/// the lookup's iChannel1, so any picture can be the ramp).
pub fn gray_scott() -> Graph {
    let mut g = Graph { resolution: [960, 540], ..Default::default() };
    g.tempo.bpm = 90.0;
    let rd = g.add_node("rd", [40.0, 60.0], RD);
    let ink = g.add_node("ink", [320.0, 60.0], INK);
    g.connect(rd, rd, 0);
    g.connect(rd, ink, 0);
    let feed = param(&mut g, ControlKind::Knob, "feed", [0.01, 0.0], [0.01, 0.1], Scope::Nodes(vec![rd]));
    let kill = param(&mut g, ControlKind::Knob, "kill", [0.04, 0.0], [0.04, 0.07], Scope::Nodes(vec![rd]));
    let drop = param(&mut g, ControlKind::XyPad, "drop", [0.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![rd]));
    let drip = param(&mut g, ControlKind::Knob, "drip", [0.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![rd]));
    let scan = param(&mut g, ControlKind::Knob, "scan", [0.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![rd, ink]));
    let flash = param(&mut g, ControlKind::Knob, "flash", [0.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![ink]));
    param(&mut g, ControlKind::Knob, "hue", [0.55, 0.0], [0.0, 1.0], Scope::Nodes(vec![ink]));

    let gardener = script(&mut g, "gardener", "gardener.glsl", GARDENER, [320.0, 300.0]);
    // The picture into the script: four probes on the rd node's outputs, into its first four
    // knobs (low, mid, high, top).
    for k in 0..4u8 {
        let id = g.add_modulator(ModKind::new(7), [40.0, 300.0 + 120.0 * k as f32]);
        let m = g.modulator_mut(id).unwrap();
        m.name = ["low", "mid", "high", "top"][k as usize].into();
        if let ModKind::Probe(p) = &mut m.kind {
            p.node = Some(rd);
            p.feature = ProbeFeature::Output(k);
            p.smoothing = 0.0;
        }
        g.add_mod_route(id, gardener, 0).unwrap();
        let r = g.modulator_mut(gardener).unwrap().mods.last_mut().unwrap();
        assert_eq!(r.axis, k as usize);
        r.depth = 1.0;
    }
    script_knob(&mut g, gardener, "season", 8.0, [1.0, 16.0]);
    script_knob(&mut g, gardener, "sweep", 2.0, [1.0, 8.0]);
    script_knob(&mut g, gardener, "rain", 1.0, [0.5, 8.0]);
    script_knob(&mut g, gardener, "threshold", 0.18, [0.05, 0.5]);
    // Outputs: feed kill dropx dropy drip scan flash.
    drive(&mut g, gardener, 0, feed, 0, 1.0);
    drive(&mut g, gardener, 1, kill, 0, 1.0);
    drive(&mut g, gardener, 2, drop, 0, 1.0);
    drive(&mut g, gardener, 3, drop, 1, 1.0);
    drive(&mut g, gardener, 4, drip, 0, 1.0);
    drive(&mut g, gardener, 5, scan, 0, 1.0);
    drive(&mut g, gardener, 6, flash, 0, 1.0);

    // Audio: a soft bell, long and wet.
    let a = chain(&mut g, [900.0, 300.0], &[NodeKind::Delay, NodeKind::Reverb]);
    set(&mut g, a[0], &[(0, 0.0), (1, 0.34), (2, 0.56), (3, 0.35), (4, 0.4), (7, 0.01), (8, 0.8), (9, 0.15), (10, 0.9), (11, 0.5)]);
    set(&mut g, a[2], &[(0, 0.85), (3, 0.4)]);
    // 13 notes from C3 to E5, so the script's degree / 12 lands on that degree exactly.
    hits(&mut g, gardener, a[0], Scale::PentatonicMajor, 0, 48, 28, 0.6, [620.0, 300.0]);
    audio_knob(&mut g, "cutoff", 0.4, a[0], 4);
    audio_knob(&mut g, "space", 0.4, a[2], 3);

    // The ink recoloured through a colour ramp: its own node in the lookup's iChannel1, so any
    // picture can be the ramp.
    let ramp = g.add_node("ramp", [320.0, -200.0], GS_RAMP);
    let lookup = g.add_node("lookup", [600.0, 60.0], LOOKUP);
    g.connect(ink, lookup, 0);
    g.connect(ramp, lookup, 1);
    param(&mut g, ControlKind::Knob, "amount", [1.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![lookup]));
    param(&mut g, ControlKind::Knob, "shift", [0.0, 0.0], [-1.0, 1.0], Scope::Nodes(vec![lookup]));
    param(&mut g, ControlKind::Knob, "spread", [1.0, 0.0], [0.25, 4.0], Scope::Nodes(vec![lookup]));

    sort_bar(&mut g, &["season", "sweep", "rain", "threshold", "hue", "cutoff", "space", "amount", "shift", "spread", "feed", "kill", "drop", "drip", "scan", "flash"]);
    g
}

/// Phase: two players and one twelve-note figure, after Steve Reich's Piano Phase. One keeps
/// time; the other plays slightly faster, slides a note ahead, locks in step for a while, and
/// slides on, so the same notes keep regrouping into new patterns. The picture is two rings of
/// the figure turning against each other, clicking into place at each lock.
pub fn phase() -> Graph {
    let mut g = Graph { resolution: [1280, 720], ..Default::default() };
    g.tempo.bpm = 72.0;
    let rings = g.add_node("rings", [40.0, 60.0], RINGS);
    let trails = g.add_node("trails", [320.0, 60.0], TRAILS);
    g.connect(rings, trails, 0);
    g.connect(trails, trails, 1);
    let on = || Scope::Nodes(vec![rings]);
    let [a, b, ahead, af, bf, locked] =
        ["a", "b", "ahead", "aflash", "bflash", "locked"].map(|n| param(&mut g, ControlKind::Knob, n, [0.0, 0.0], [0.0, 1.0], on()));
    param(&mut g, ControlKind::Knob, "hue", [0.6, 0.0], [0.0, 1.0], on());
    param(&mut g, ControlKind::Knob, "trail", [0.85, 0.0], [0.8, 0.99], Scope::Nodes(vec![trails]));
    param(&mut g, ControlKind::Knob, "swirl", [0.0, 0.0], [-0.02, 0.02], Scope::Nodes(vec![trails]));

    let ph = script(&mut g, "phase", "phase.glsl", PHASE, [40.0, 300.0]);
    script_knob(&mut g, ph, "drift", 0.02, [0.0, 0.08]);
    script_knob(&mut g, ph, "hold", 2.0, [0.0, 8.0]);
    script_knob(&mut g, ph, "solo", 0.0, [0.0, 1.0]);
    for (i, p) in [a, b, ahead, af, bf, locked].into_iter().enumerate() {
        drive(&mut g, ph, i as u8, p, 0, 1.0);
    }

    // Audio: an electric piano-ish tone; both players on one instrument, as in the piece.
    let s = chain(&mut g, [700.0, 300.0], &[NodeKind::Reverb]);
    set(&mut g, s[0], &[(0, 0.0), (1, 0.34), (2, 0.5), (3, 0.3), (4, 0.45), (6, 0.4), (7, 0.002), (8, 0.7), (9, 0.2), (10, 0.5), (11, 0.4)]);
    // From E4 up two octaves, chromatic: pitch = semitones / 24 exactly.
    hits(&mut g, ph, s[0], Scale::Chromatic, 4, 64, 24, 0.22, [420.0, 300.0]);
    audio_knob(&mut g, "cutoff", 0.45, s[0], 4);
    audio_knob(&mut g, "space", 0.25, s[1], 3);
    // Locks sound a little brighter.
    let shine = audio_knob(&mut g, "shine", 0.3, s[0], 6);
    drive(&mut g, ph, 5, shine, 0, 0.3);

    sort_bar(&mut g, &["drift", "hold", "solo", "hue", "trail", "cutoff", "space", "shine", "swirl", "a", "b", "ahead", "aflash", "bflash", "locked"]);
    g
}

fn compiles(g: &Graph) {
    for n in &g.nodes {
        let params: Vec<crate::shaders::ParamDecl> = g
            .params_for(n.id)
            .map(|p| crate::shaders::ParamDecl { name: p.name.clone(), ty: p.kind.glsl_type() })
            .chain(g.mix_uniforms(n.id).into_iter().map(|name| crate::shaders::ParamDecl { name, ty: crate::graph::ParamType::Float }))
            .collect();
        crate::shaders::compile_entry(&n.source, &params, false).unwrap_or_else(|e| panic!("{}: {e}", n.name));
        if crate::shaders::has_outputs(&n.source) {
            crate::shaders::compile_entry(&n.source, &params, true).unwrap_or_else(|e| panic!("{} outputs: {e}", n.name));
        }
    }
    for m in &g.modulators {
        if let ModKind::Script(s) = &m.kind {
            crate::script::compile(&s.source).unwrap_or_else(|e| panic!("{}: {e}", m.name));
        }
    }
}

/// (beat, note, velocity) for every note-on over `beats`, in 10 ms blocks.
fn notes_played(g: &Graph, beats: f64) -> Vec<(f64, u8, u8)> {
    let slots: HashMap<_, _> = g.audio_order().into_iter().enumerate().map(|(i, id)| (id, i)).collect();
    let mut prog = crate::engine::modprog::ModProgram::compile(g, &slots, &HashMap::new()).unwrap();
    let bpm = g.tempo.bpm;
    let dt = 0.01;
    let mut out = Vec::new();
    for i in 0..(beats * 60.0 / bpm / dt).round() as usize {
        let seconds = i as f64 * dt;
        let clock = crate::modulation::Clock { beat: seconds * bpm / 60.0, seconds };
        let block = crate::engine::modprog::Block { span_beats: dt * bpm / 60.0, frames: 480, playing: true, seconds: dt };
        prog.run(clock, block, |_, _, _| {}, |_, m, o| {
            if m[0] & 0xf0 == 0x90 {
                out.push((clock.beat + o as f64 / 480.0 * dt * bpm / 60.0, m[1], m[2]));
            }
        });
    }
    out
}

#[test]
fn lorenz_plays_chaos() {
    let g = lorenz();
    compiles(&g);
    let notes = notes_played(&g, 64.0);
    let pitches: std::collections::HashSet<u8> = notes.iter().map(|n| n.1).collect();
    assert!(notes.len() > 30, "{} notes", notes.len());
    assert!(pitches.len() >= 6, "a melody across both wings: {pitches:?}");
}

#[test]
fn automaton_plays_its_rows() {
    let g = automaton();
    compiles(&g);
    let notes = notes_played(&g, 32.0);
    // Rule 90 from one cell: bar 1 is one note, and the rows grow from there.
    let in_bar = |b: usize| notes.iter().filter(|n| (n.0 / 4.0) as usize == b).count();
    assert_eq!(in_bar(0), 1, "{notes:?}");
    assert!(in_bar(3) >= 2 && in_bar(7) > in_bar(0), "{:?}", (0..8).map(in_bar).collect::<Vec<_>>());
}

#[test]
fn ecology_is_two_tracks_and_both_play() {
    let g = ecology();
    compiles(&g);
    assert_eq!(g.devices.len(), 2);
    assert_eq!(g.mix.len(), 1);
    let notes = notes_played(&g, 128.0);
    let low = notes.iter().filter(|n| n.1 < 50).count();
    let high = notes.iter().filter(|n| n.1 >= 60).count();
    assert!(low > 10 && high > 30, "foxes {low}, rabbits {high}");
    // The rabbits' part follows the cycle: some bars are much busier than others.
    let per_bar: Vec<usize> = (0..32).map(|b| notes.iter().filter(|n| n.1 >= 60 && (n.0 / 4.0) as usize == b).count()).collect();
    assert!(per_bar.iter().max().unwrap() >= &(per_bar.iter().min().unwrap() + 6), "{per_bar:?}");
}

#[test]
fn gray_scott_compiles_and_rains() {
    let g = gray_scott();
    compiles(&g);
    // Without a picture the probes read 0, so only the rain plays: a low note every bar.
    let notes = notes_played(&g, 32.0);
    assert_eq!(notes.len(), 8, "{notes:?}");
    assert!(notes.iter().all(|n| n.1 == 48));
}

#[test]
fn phase_drifts_a_note_and_locks() {
    let g = phase();
    compiles(&g);
    let notes = notes_played(&g, 48.0);
    let first: Vec<f64> = notes.iter().filter(|n| n.1 < 76).map(|n| n.0).collect();
    let second: Vec<f64> = notes.iter().filter(|n| n.1 >= 76).map(|n| n.0).collect();
    // The first player keeps strict 16ths.
    assert!((first.len() as i32 - 192).abs() <= 1, "{}", first.len());
    // The second gains: more notes than the first over the same time.
    assert!(second.len() > first.len(), "{} vs {}", second.len(), first.len());
    // And much of the time it is locked exactly on the grid with the first.
    let on_grid = second.iter().filter(|b| ((*b * 4.0) - (*b * 4.0).round()).abs() < 0.01).count();
    assert!(on_grid > 32, "{on_grid} of {} on the grid", second.len());
}

#[test]
#[ignore]
fn write_new_examples() {
    lorenz().save(&examples_dir().join("lorenz")).unwrap();
    automaton().save(&examples_dir().join("automaton")).unwrap();
    ecology().save(&examples_dir().join("ecology")).unwrap();
    gray_scott().save(&examples_dir().join("gray-scott")).unwrap();
    phase().save(&examples_dir().join("phase")).unwrap();
}


#[test]
#[ignore]
fn print_new_examples() {
    for (name, g, beats) in [("lorenz", lorenz(), 128.0), ("automaton", automaton(), 48.0), ("ecology", ecology(), 256.0), ("phase", phase(), 64.0)] {
        let notes = notes_played(&g, beats);
        println!("== {name}: {} notes", notes.len());
        for bar in 0..(beats / 4.0) as usize {
            let line: Vec<String> = notes.iter().filter(|n| (n.0 / 4.0) as usize == bar).map(|n| crate::notes::note_name(n.1).to_string()).collect();
            println!("bar {:>2} ({:>2}): {}", bar + 1, line.len(), line.join(" "));
        }
    }
}


// ------------------------------------------------------------------------- video examples

const BASS: &str = include_str!("../examples/motion-orchestra/scripts/bass.glsl");
const LEAD: &str = include_str!("../examples/motion-orchestra/scripts/lead.glsl");
const DRUM: &str = include_str!("../examples/motion-orchestra/scripts/drum.glsl");
const STAGE: &str = include_str!("../examples/motion-orchestra/shaders/stage1.glsl");
const SLIT: &str = include_str!("../examples/time-painter/shaders/slit1.glsl");
const GRADE: &str = include_str!("../examples/time-painter/shaders/grade1.glsl");
const PAINTER: &str = include_str!("../examples/time-painter/scripts/painter.glsl");
const CUTUP: &str = include_str!("../examples/tape-loop/shaders/cutup1.glsl");
const EDITOR: &str = include_str!("../examples/tape-loop/scripts/editor.glsl");
const VJ: &str = include_str!("../examples/remote-mix/scripts/vj.glsl");
const BEAMS: &str = include_str!("../examples/spotlight/shaders/beams1.glsl");
const ECHO: &str = include_str!("../examples/spotlight/shaders/echo1.glsl");
const WASH: &str = include_str!("../examples/silver-ramp/shaders/wash1.glsl");
const SILVER_RAMP: &str = include_str!("../examples/silver-ramp/shaders/ramp1.glsl");
const SILVER_COMP: &str = include_str!("../examples/silver-ramp/shaders/comp1.glsl");

/// A built-in library preset's source.
fn preset(name: &str) -> String {
    crate::library::builtin().into_iter().find(|p| p.name == name).unwrap_or_else(|| panic!("no preset {name}")).source
}

/// The Camera preset, mirrored (so moving left moves left on screen).
fn mirrored_camera() -> String {
    let s = preset("Camera");
    assert!(s.contains("const float MIRROR = 0.0;"));
    s.replace("const float MIRROR = 0.0;", "const float MIRROR = 1.0;")
}

/// A probe on `node` reading `feature`, feeding the next free knob of `script` one to one.
fn probe_into(g: &mut Graph, node: Id, feature: ProbeFeature, name: &str, script: Id, pos: [f32; 2]) -> Id {
    let id = g.add_modulator(ModKind::new(7), pos);
    let m = g.modulator_mut(id).unwrap();
    m.name = name.into();
    if let ModKind::Probe(p) = &mut m.kind {
        p.node = Some(node);
        p.feature = feature;
        p.smoothing = 0.0;
    }
    g.add_mod_route(id, script, 0).unwrap();
    g.modulator_mut(script).unwrap().mods.last_mut().unwrap().depth = 1.0;
    id
}

/// Motion orchestra: play music by moving in front of the camera. The Motion preset lights up
/// what changed since the last frame and reports how much moved in each half of the picture;
/// four probes carry that to three scripts. Movement on the left plays the bass (busier and
/// wider the more you move), on the right an arpeggio over a four-bar progression, along the
/// bottom a drum, and reaching into the top a high shimmer. Keep still and it's silent. The
/// stage shows the motion with smoky trails, each voice lighting its own edge as it plays.
pub fn motion_orchestra() -> Graph {
    let mut g = Graph { resolution: [1280, 720], ..Default::default() };
    g.tempo.bpm = 100.0;
    let cam = g.add_node("cam", [40.0, 60.0], &mirrored_camera());
    let motion = g.add_node("motion", [320.0, 60.0], &preset("Motion"));
    g.connect(cam, motion, 0);
    g.connect(motion, motion, 1);
    let stage = g.add_node("stage", [600.0, 60.0], STAGE);
    g.connect(motion, stage, 0);
    g.connect(stage, stage, 1);
    let on = || Scope::Nodes(vec![stage]);
    let [bass_light, lead_light, drum_light, shimmer_light] =
        ["bass", "lead", "drum", "shimmer"].map(|n| param(&mut g, ControlKind::Knob, n, [0.0, 0.0], [0.0, 1.0], on()));
    param(&mut g, ControlKind::Knob, "trail", [0.9, 0.0], [0.7, 0.99], on());

    // Motion outputs: left, right, bottom, top.
    let bass = script(&mut g, "bass", "bass.glsl", BASS, [40.0, 300.0]);
    probe_into(&mut g, motion, ProbeFeature::Output(0), "left", bass, [40.0, 540.0]);
    let lead = script(&mut g, "lead", "lead.glsl", LEAD, [320.0, 300.0]);
    probe_into(&mut g, motion, ProbeFeature::Output(1), "right", lead, [320.0, 540.0]);
    probe_into(&mut g, motion, ProbeFeature::Output(3), "top", lead, [320.0, 660.0]);
    let drum = script(&mut g, "drum", "drum.glsl", DRUM, [600.0, 300.0]);
    probe_into(&mut g, motion, ProbeFeature::Output(2), "bottom", drum, [600.0, 540.0]);
    // One gate for all three: how much motion counts (raise it in a busy room).
    let gate = script_knob(&mut g, bass, "gate", 0.06, [0.0, 0.5]);
    for s in [lead, drum] {
        g.param_mut(gate).unwrap().scripts.push(ScriptBinding { script: s, uniform: "gate".into(), axis: 0 });
    }
    script_knob(&mut g, bass, "reach", 0.7, [0.0, 1.0]);
    drive(&mut g, bass, 0, bass_light, 0, 1.0);
    drive(&mut g, lead, 0, lead_light, 0, 1.0);
    drive(&mut g, lead, 1, shimmer_light, 0, 1.0);
    drive(&mut g, drum, 0, drum_light, 0, 1.0);

    // Audio. Bass: a round saw, A minor from A1.
    let b = chain(&mut g, [1000.0, 300.0], &[NodeKind::Drive, NodeKind::Reverb]);
    set(&mut g, b[0], &[(0, 0.66), (1, 1.0), (2, 0.5), (3, 0.3), (4, 0.28), (5, 0.35), (6, 0.6), (7, 0.002), (8, 0.62), (9, 0.3), (10, 0.5), (11, 0.5), (12, 0.7)]);
    set(&mut g, b[2], &[(3, 0.12)]);
    hits(&mut g, bass, b[0], Scale::Minor, 9, 33, 24, 0.4, [800.0, 300.0]);
    let growl = audio_knob(&mut g, "growl", 0.25, b[1], 0);
    drive(&mut g, bass, 1, growl, 0, 0.4);
    // Lead: a bright pluck with echoes, from A3.
    let l = chain(&mut g, [1000.0, 540.0], &[NodeKind::Delay, NodeKind::Reverb]);
    set(&mut g, l[0], &[(0, 0.34), (1, 0.66), (2, 0.55), (3, 0.4), (4, 0.45), (6, 0.4), (7, 0.003), (8, 0.6), (9, 0.2), (10, 0.6), (11, 0.5), (12, 0.5)]);
    hits(&mut g, lead, l[0], Scale::Minor, 9, 57, 36, 0.2, [800.0, 540.0]);
    let bright = audio_knob(&mut g, "bright", 0.4, l[0], 4);
    drive(&mut g, lead, 2, bright, 0, 0.4);
    audio_knob(&mut g, "echo", 0.3, l[1], 3);
    // Drum: a sine thump with a fast filter snap.
    let d = chain(&mut g, [1000.0, 780.0], &[NodeKind::Drive]);
    set(&mut g, d[0], &[(0, 0.0), (1, 0.0), (3, 0.5), (4, 0.3), (5, 0.1), (6, 0.9), (7, 0.001), (8, 0.55), (9, 0.0), (10, 0.45), (11, 0.4), (12, 0.9)]);
    hits(&mut g, drum, d[0], Scale::Minor, 9, 33, 12, 0.15, [800.0, 780.0]);

    sort_bar(&mut g, &["gate", "reach", "trail", "growl", "bright", "echo", "bass", "lead", "drum", "shimmer"]);
    g
}

/// Time painter: slit-scan photography from the camera. Each frame the picture slides along
/// and a fresh one-pixel slit of the camera is painted at the edge, so across the frame is
/// time: still things become stripes and moving things smear into shapes. A script sweeps the
/// slit across the room and back, freezes the scan for a 16th on some beats (hard stripes) and
/// turns it between sideways and upward every few bars; it plays an arpeggio from where the
/// slit is, louder when the room is brighter (a probe on the camera). The live camera sits in
/// the corner with the slit marked.
pub fn time_painter() -> Graph {
    let mut g = Graph { resolution: [1280, 720], ..Default::default() };
    g.tempo.bpm = 76.0;
    let cam = g.add_node("cam", [40.0, 60.0], &mirrored_camera());
    let slit = g.add_node("slit", [320.0, 60.0], SLIT);
    g.connect(cam, slit, 0);
    g.connect(slit, slit, 1);
    let grade = g.add_node("grade", [600.0, 60.0], GRADE);
    g.connect(slit, grade, 0);
    g.connect(cam, grade, 1);
    let speed = param(&mut g, ControlKind::Knob, "speed", [0.0, 0.0], [0.0, 8.0], Scope::Nodes(vec![slit]));
    let at = param(&mut g, ControlKind::Knob, "slit", [0.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![slit, grade]));
    let vertical = param(&mut g, ControlKind::Knob, "vertical", [0.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![slit, grade]));
    let flash = param(&mut g, ControlKind::Knob, "flash", [0.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![grade]));
    let hue = param(&mut g, ControlKind::Knob, "hue", [0.08, 0.0], [0.0, 1.0], Scope::Nodes(vec![grade]));
    param(&mut g, ControlKind::Toggle, "inset", [1.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![grade]));

    let painter = script(&mut g, "painter", "painter.glsl", PAINTER, [40.0, 300.0]);
    probe_into(&mut g, cam, ProbeFeature::Brightness, "light", painter, [40.0, 540.0]);
    script_knob(&mut g, painter, "sweep", 4.0, [1.0, 16.0]);
    script_knob(&mut g, painter, "turn", 8.0, [0.0, 32.0]);
    script_knob(&mut g, painter, "pace", 2.0, [0.5, 8.0]);
    script_knob(&mut g, painter, "stutter", 0.4, [0.0, 1.0]);
    // Outputs: speed (pixels, so 1/8 of the 0..8 knob), slit, vertical, flash.
    drive(&mut g, painter, 0, speed, 0, 1.0 / 8.0);
    drive(&mut g, painter, 1, at, 0, 1.0);
    drive(&mut g, painter, 2, vertical, 0, 1.0);
    drive(&mut g, painter, 3, flash, 0, 1.0);
    // The wash turns slowly round the colour wheel.
    let drift = g.add_modulator(ModKind::Lfo(Lfo { shape: Shape::Saw, rate: Rate::Beats(256.0), phase: 0.0, bipolar: false }), [320.0, 540.0]);
    g.modulator_mut(drift).unwrap().name = "drift".into();
    drive(&mut g, drift, 0, hue, 0, 1.0);

    // Audio: a soft, slightly detuned pluck with long echoes, D major pentatonic from D3.
    let a = chain(&mut g, [800.0, 300.0], &[NodeKind::Delay, NodeKind::Reverb]);
    set(&mut g, a[0], &[(0, 0.66), (1, 0.34), (2, 0.56), (3, 0.5), (4, 0.35), (5, 0.2), (6, 0.5), (7, 0.02), (8, 0.7), (9, 0.3), (10, 0.75), (11, 0.6), (12, 0.55)]);
    hits(&mut g, painter, a[0], Scale::PentatonicMajor, 2, 50, 24, 0.45, [600.0, 300.0]);
    audio_knob(&mut g, "echo", 0.4, a[1], 3);
    audio_knob(&mut g, "space", 0.45, a[2], 3);

    sort_bar(&mut g, &["sweep", "turn", "pace", "stutter", "hue", "inset", "echo", "space", "speed", "slit", "vertical", "flash"]);
    g
}

/// Tape loop: a video file cut up to the beat. The tape is `media/loop.mp4`, a short
/// procedural loop made for this example (choose your own with "file…" above the tape node's
/// code). An editor script picks one of six looks every 16th (straight, mirrored,
/// kaleidoscope, RGB split, posterized blocks, negative), starts every bar straight, and
/// sometimes freezes a frame for a stutter. Each cut plays a note, so the edit is the rhythm.
pub fn tape_loop() -> Graph {
    let mut g = Graph { resolution: [1280, 720], ..Default::default() };
    g.tempo.bpm = 124.0;
    let source = preset("Video File");
    assert!(source.contains("// @video file:\n"));
    let tape = g.add_node("tape", [40.0, 60.0], &source.replace("// @video file:\n", "// @video file:media/loop.mp4\n"));
    let cut = g.add_node("cutup", [320.0, 60.0], CUTUP);
    g.connect(tape, cut, 0);
    g.connect(cut, cut, 1);
    let on = || Scope::Nodes(vec![cut]);
    let fx = param(&mut g, ControlKind::Knob, "fx", [0.0, 0.0], [0.0, 5.0], on());
    let hold = param(&mut g, ControlKind::Knob, "hold", [0.0, 0.0], [0.0, 1.0], on());
    let punch = param(&mut g, ControlKind::Knob, "punch", [0.0, 0.0], [0.0, 1.0], on());
    let seg = param(&mut g, ControlKind::Knob, "seg", [0.0, 0.0], [0.0, 12.0], on());
    let split = param(&mut g, ControlKind::Knob, "split", [0.0, 0.0], [0.0, 1.0], on());

    let editor = script(&mut g, "editor", "editor.glsl", EDITOR, [40.0, 300.0]);
    script_knob(&mut g, editor, "chaos", 0.45, [0.0, 1.0]);
    script_knob(&mut g, editor, "stutter", 0.25, [0.0, 1.0]);
    script_knob(&mut g, editor, "density", 0.6, [0.0, 1.0]);
    for (i, p) in [fx, hold, punch, seg, split].into_iter().enumerate() {
        drive(&mut g, editor, i as u8, p, 0, 1.0);
    }

    // Audio: square blips through drive and a short echo, E Phrygian from E2.
    let a = chain(&mut g, [700.0, 300.0], &[NodeKind::Drive, NodeKind::Delay]);
    set(&mut g, a[0], &[(0, 1.0), (1, 0.66), (2, 0.6), (3, 0.4), (4, 0.4), (5, 0.45), (6, 0.8), (7, 0.002), (8, 0.55), (9, 0.0), (10, 0.5), (11, 0.45), (12, 0.6)]);
    hits(&mut g, editor, a[0], Scale::Phrygian, 4, 40, 24, 0.1, [500.0, 300.0]);
    audio_knob(&mut g, "crunch", 0.35, a[1], 0);
    audio_knob(&mut g, "echo", 0.25, a[2], 3);

    sort_bar(&mut g, &["chaos", "stutter", "density", "crunch", "echo", "fx", "hold", "punch", "seg", "split"]);
    g
}

/// Remote mix: three video sources as three tracks: the camera (edge-traced), the first NDI
/// source on the network (through a kaleidoscope) and the active Spout sender on this PC
/// (colour-shifted). A VJ script brings one forward every few bars with a crossfade, or cuts
/// on the beat, and can strobe the one in front; its outputs move the tracks' opacity. With
/// nothing sending NDI or Spout those tracks show a dim waiting pattern: start OBS's NDI
/// output, or a Syphon Spout Out TOP in TouchDesigner, and they pick it up.
pub fn remote_mix() -> Graph {
    let mut g = Graph { resolution: [1280, 720], ..Default::default() };
    g.tempo.bpm = 120.0;
    let cam = g.add_node("cam", [40.0, 60.0], &mirrored_camera());
    let edges = g.add_node("edges", [320.0, 60.0], &preset("Edge Detect"));
    g.connect(cam, edges, 0);
    let ndi = g.add_node("ndi", [40.0, 300.0], &preset("NDI In"));
    let kaleido = g.add_node("kaleido", [320.0, 300.0], &preset("Kaleidoscope"));
    g.connect(ndi, kaleido, 0);
    let spout = g.add_node("spout", [40.0, 540.0], &preset("Spout In"));
    let hsv = g.add_node("hsv", [320.0, 540.0], &preset("HSV Adjust"));
    g.connect(spout, hsv, 0);

    let vj = script(&mut g, "vj", "vj.glsl", VJ, [40.0, 800.0]);
    script_knob(&mut g, vj, "phrase", 4.0, [1.0, 16.0]);
    script_knob(&mut g, vj, "fade", 2.0, [0.0, 8.0]);
    script_knob(&mut g, vj, "cuts", 0.0, [0.0, 1.0]);
    script_knob(&mut g, vj, "strobe", 0.0, [0.0, 1.0]);

    use crate::device::Blend;
    let tracks = [("camera", vec![cam, edges], Blend::Normal), ("ndi", vec![ndi, kaleido], Blend::Screen), ("spout", vec![spout, hsv], Blend::Screen)];
    for (k, (name, members, blend)) in tracks.into_iter().enumerate() {
        let id = g.make_device(&members).unwrap();
        let d = g.device_mut(id).unwrap();
        d.name = name.into();
        d.track.blend = blend;
        d.track.opacity = 0.0;
        d.track.opacity_mods.push(crate::modulation::ModRoute { source: vj, depth: 1.0, axis: 0, output: k as u8 });
    }
    g.sync_mix();
    sort_bar(&mut g, &["phrase", "fade", "cuts", "strobe"]);
    g
}

/// A Segment preset, mirrored, showing `view` (0 mask, 3 the video in step with it).
/// A Segment Mask (segmenting what's wired into iChannel0) showing `view`, looking for the
/// text control `text` (VIEW 0 mask, 3 the picture in step with the mask).
fn wired_segment(view: &str, text: &str) -> String {
    let s = preset("Segment Mask");
    assert!(s.contains("const float VIEW = 0.0;") && s.contains("// @segment {prompt}\n") && crate::video::Spec::parse(&s).is_none());
    s.replace("const float VIEW = 0.0;", &format!("const float VIEW = {view};")).replace("// @segment {prompt}\n", &format!("// @segment {{{text}}}\n"))
}

/// A text control called `name` holding `text`.
fn text_control(g: &mut Graph, name: &str, text: &str) -> crate::graph::ParamId {
    let id = param(g, ControlKind::Text, name, [0.0, 0.0], [0.0, 1.0], Scope::All);
    g.param_mut(id).unwrap().text = text.into();
    id
}

/// Spotlight: you, cut out of the camera by segmentation, in front of a stage you control by
/// standing in it. Two lamps swing their beams to wherever you are and open up the closer you
/// come (probes on the mask's centre and coverage), and every move leaves a glowing echo of
/// your outline behind you. The mirrored camera is wired into two segmenting nodes looking for
/// the text control `who` (they share one pipeline): `mask`, and `cam`, the camera in step with
/// the mask. A Masked Blend puts the camera only where you are and the stage everywhere else.
pub fn spotlight() -> Graph {
    let mut g = Graph { resolution: [1280, 720], ..Default::default() };
    g.tempo.bpm = 96.0;
    let camera = g.add_node("camera", [40.0, 300.0], &mirrored_camera());
    let mask = g.add_node("mask", [320.0, 60.0], &wired_segment("0.0", "who"));
    let cam = g.add_node("cam", [320.0, 300.0], &wired_segment("3.0", "who"));
    g.connect(camera, mask, 0);
    g.connect(camera, cam, 0);
    let beams = g.add_node("beams", [600.0, 60.0], BEAMS);
    let echo = g.add_node("echo", [600.0, 300.0], ECHO);
    g.connect(mask, echo, 0);
    g.connect(echo, echo, 1);
    let back = g.add_node("back", [880.0, 60.0], &preset("Blend Modes"));
    g.connect(beams, back, 0);
    g.connect(echo, back, 1);
    let comp = g.add_node("comp", [1160.0, 60.0], &preset("Masked Blend"));
    g.connect(back, comp, 0);
    g.connect(cam, comp, 1);
    g.connect(mask, comp, 2);

    text_control(&mut g, "who", "person");
    let aim = param(&mut g, ControlKind::Knob, "aim", [0.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![beams]));
    let size = param(&mut g, ControlKind::Knob, "size", [0.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![beams]));
    param(&mut g, ControlKind::Knob, "echo", [0.93, 0.0], [0.6, 0.99], Scope::Nodes(vec![echo]));
    // The mask's outputs: amount, x, y, top.
    for (output, name, target, depth, pos) in [(1u8, "where", aim, 1.0, [600.0, 540.0]), (0, "how much", size, 2.5, [880.0, 540.0])] {
        let id = g.add_modulator(ModKind::new(7), pos);
        let m = g.modulator_mut(id).unwrap();
        m.name = name.into();
        if let ModKind::Probe(p) = &mut m.kind {
            p.node = Some(mask);
            p.feature = ProbeFeature::Output(output);
            p.smoothing = 0.85;
        }
        drive(&mut g, id, 0, target, 0, depth);
    }
    g
}

/// The silver-ramp example's picture (relative to the project).
const SILVER_PICTURE: &str = "media/apollo11.jpg";

/// Silver ramp: a picture with its people blacked out and everything else washed with a white,
/// silver and blue ramp that glitters where it's silver and glows where it's blue, in step with
/// the colour. The ramp is its own node (turn it with `angle`) wired into the wash's iChannel1,
/// so any picture can take its place. The picture is wired into two segmenting nodes: `people`
/// looks for the text control `who` (blacked out) and `keep` for `spare` (faces and hands),
/// which brings the original picture back, over the black too; set `keep` to 0 or empty
/// `spare` to drop it.
pub fn silver_ramp() -> Graph {
    let mut g = Graph { resolution: [1280, 1006], ..Default::default() };
    let image = preset("Image");
    assert!(image.contains("// @video image:\n") && image.contains("const float FIT = 2.0;"));
    // Fill the frame, like the masks, so they line up at any output size.
    let image = image.replace("// @video image:\n", &format!("// @video image:{SILVER_PICTURE}\n")).replace("const float FIT = 2.0;", "const float FIT = 1.0;");
    let pic = g.add_node("pic", [40.0, 60.0], &image);
    let people = g.add_node("people", [320.0, 300.0], &wired_segment("0.0", "who"));
    let keep = g.add_node("keep", [320.0, 540.0], &wired_segment("0.0", "spare"));
    g.connect(pic, people, 0);
    g.connect(pic, keep, 0);
    text_control(&mut g, "who", "person");
    text_control(&mut g, "spare", "face; hand");
    let ramp = g.add_node("ramp", [40.0, -200.0], SILVER_RAMP);
    let wash = g.add_node("wash", [320.0, 60.0], WASH);
    g.connect(pic, wash, 0);
    g.connect(ramp, wash, 1);
    let comp = g.add_node("comp", [600.0, 60.0], SILVER_COMP);
    g.connect(wash, comp, 0);
    g.connect(pic, comp, 1);
    g.connect(people, comp, 2);
    g.connect(keep, comp, 3);
    param(&mut g, ControlKind::Knob, "angle", [0.0, 0.0], [-180.0, 180.0], Scope::Nodes(vec![ramp]));
    param(&mut g, ControlKind::Knob, "silver_at", [0.5, 0.0], [0.0, 1.0], Scope::Nodes(vec![ramp]));
    param(&mut g, ControlKind::Knob, "amount", [0.65, 0.0], [0.0, 1.0], Scope::Nodes(vec![wash]));
    param(&mut g, ControlKind::Knob, "glitter", [0.6, 0.0], [0.0, 2.0], Scope::Nodes(vec![wash]));
    param(&mut g, ControlKind::Knob, "glow", [0.6, 0.0], [0.0, 2.0], Scope::Nodes(vec![wash]));
    param(&mut g, ControlKind::Knob, "threshold", [0.45, 0.0], [0.0, 1.0], Scope::Nodes(vec![wash]));
    param(&mut g, ControlKind::Knob, "black", [1.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![comp]));
    param(&mut g, ControlKind::Knob, "keep", [1.0, 0.0], [0.0, 1.0], Scope::Nodes(vec![comp]));
    g
}

/// A script's outputs over time at 120 BPM: (beat, outputs) every `step` beats.
fn script_outputs(source: &str, beats: f64, step: f64) -> Vec<(f64, Vec<f32>)> {
    let code = std::sync::Arc::new(crate::script::compile(source).unwrap());
    let mut i = crate::script::Instance::new(code);
    i.reset(1);
    let bpm = 120.0;
    let dt = 0.005;
    let mut out = Vec::new();
    let mut next = 0.0;
    let mut t = 0.0;
    while t * bpm / 60.0 < beats {
        i.set_time(t, t * bpm / 60.0, bpm);
        i.update(dt as f32, &mut |_, _| {});
        if t * bpm / 60.0 >= next {
            out.push((t * bpm / 60.0, (0..8).map(|k| i.output(k)).collect()));
            next += step;
        }
        t += dt;
    }
    out
}

/// Sets a script modulator's knob (its base value; a probe adds to it).
fn set_knob(g: &mut Graph, name: &str, uniform: &str, v: f32) {
    let id = g.modulators.iter().find(|m| m.name == name).unwrap().id;
    if let Some(ModKind::Script(s)) = g.modulator_mut(id).map(|m| &mut m.kind) {
        s.set_value(uniform, v);
    }
}

#[test]
fn motion_orchestra_is_silent_until_you_move() {
    let g = motion_orchestra();
    compiles(&g);
    assert!(notes_played(&g, 16.0).is_empty(), "notes while nothing moves");
    // Movement on the left: the bass, between A1 and A3.
    let mut left = g.clone();
    set_knob(&mut left, "bass", "left", 0.8);
    let notes = notes_played(&left, 16.0);
    assert!(notes.len() >= 16, "{}", notes.len());
    assert!(notes.iter().all(|n| (33..=57).contains(&n.1)), "{notes:?}");
    assert!(notes.iter().map(|n| n.1).collect::<std::collections::HashSet<_>>().len() > 3, "the line should walk");
    // On the right: the arpeggio, higher up.
    let mut right = g.clone();
    set_knob(&mut right, "lead", "right", 0.8);
    let notes = notes_played(&right, 16.0);
    assert!(notes.len() >= 48, "{}", notes.len());
    assert!(notes.iter().all(|n| n.1 >= 57), "{notes:?}");
    // Along the bottom: the drum on the beat.
    let mut bottom = g.clone();
    set_knob(&mut bottom, "drum", "bottom", 0.3);
    let notes = notes_played(&bottom, 16.0);
    // (The beat at time zero can fall before the first block.)
    assert!((15..=16).contains(&notes.len()), "{notes:?}");
}

#[test]
fn time_painter_sweeps_and_plays_the_slit() {
    let g = time_painter();
    compiles(&g);
    let notes = notes_played(&g, 32.0);
    // Every 8th, pitched by where the slit is: low at the left, high at the right.
    assert_eq!(notes.len(), 64, "{}", notes.len());
    let lowest = notes.iter().map(|n| n.1).min().unwrap();
    let highest = notes.iter().map(|n| n.1).max().unwrap();
    assert!(lowest <= 52 && highest >= 70, "{lowest}..{highest}");
    let out = script_outputs(PAINTER, 64.0, 0.25);
    // The slit sweeps 0.08..0.92; the scan freezes on some beats; it turns after 8 bars.
    let slits: Vec<f32> = out.iter().map(|o| o.1[1]).collect();
    assert!(slits.iter().cloned().fold(1.0, f32::min) < 0.1 && slits.iter().cloned().fold(0.0, f32::max) > 0.9);
    assert!(out.iter().any(|o| o.1[0] == 0.0) && out.iter().any(|o| o.1[0] == 2.0));
    assert!(out.iter().filter(|o| o.0 < 31.9).all(|o| o.1[2] == 0.0));
    assert!(out.iter().filter(|o| o.0 > 32.1).all(|o| o.1[2] == 1.0));
}

#[test]
fn tape_loop_cuts_on_the_beat() {
    let g = tape_loop();
    compiles(&g);
    assert!(g.nodes[0].source.contains("// @video file:media/loop.mp4"));
    let notes = notes_played(&g, 32.0);
    // Every bar starts straight, on the low note.
    let downbeats: Vec<_> = notes.iter().filter(|n| (n.0 % 4.0) < 0.01).collect();
    assert_eq!(downbeats.len(), 8, "{notes:?}");
    assert!(downbeats.iter().all(|n| n.1 == 40), "{downbeats:?}");
    assert!(notes.len() > 30, "{}", notes.len());
    let out = script_outputs(EDITOR, 32.0, 0.25);
    let looks: std::collections::HashSet<i32> = out.iter().map(|o| (o.1[0] * 5.0).round() as i32).collect();
    assert!(looks.len() >= 5, "{looks:?}");
    assert!(out.iter().any(|o| o.1[1] == 1.0), "no stutter");
}

#[test]
fn remote_mix_is_three_video_tracks_taking_turns() {
    let g = remote_mix();
    compiles(&g);
    assert_eq!(g.devices.len(), 3);
    let specs: Vec<_> = g.nodes.iter().filter_map(|n| crate::video::Spec::parse(&n.source)).collect();
    assert_eq!(specs.len(), 3, "{specs:?}");
    // Two beats into each 16-beat phrase the fade is done: one track fully up, the rest down.
    let out = script_outputs(VJ, 48.0, 0.5);
    for phrase in 0..3 {
        let at = out.iter().find(|o| o.0 >= phrase as f64 * 16.0 + 2.5).unwrap();
        let levels = &at.1[..3];
        assert!(levels[phrase] > 0.99, "phrase {phrase}: {levels:?}");
        assert_eq!(levels.iter().filter(|v| **v < 0.01).count(), 2, "{levels:?}");
    }
    // Mid-fade, two tracks share the picture.
    let mid = out.iter().find(|o| o.0 >= 17.0).unwrap();
    assert!(mid.1[0] > 0.2 && mid.1[1] > 0.2, "{:?}", &mid.1[..3]);
}

/// Writes the procedural clip `examples/tape-loop/media/loop.mp4`: eight seconds that loop
/// seamlessly (bands of colour scrolling, three blobs orbiting, a bar bouncing).
#[cfg(windows)]
#[test]
#[ignore]
fn write_tape_loop_clip() {
    let (w, h, fps, seconds) = (640u32, 360u32, 30u32, 8u32);
    let frames = fps * seconds;
    let path = examples_dir().join("tape-loop").join("media").join("loop.mp4");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let tau = std::f32::consts::TAU;
    crate::video::mf::encode_clip(&path, w, h, fps, frames, 1_200_000, |i, px| {
        let t = i as f32 / frames as f32;
        let blobs: Vec<(f32, f32)> = (0..3)
            .map(|k| {
                let a = tau * (t * (k as f32 + 1.0) + k as f32 / 3.0);
                (0.5 + 0.3 * a.cos() * (1.0 - 0.2 * k as f32), 0.5 + 0.28 * (2.0 * a).sin())
            })
            .collect();
        let bar = 0.12 + 0.76 * (tau * t * 2.0).sin().abs();
        for y in 0..h {
            for x in 0..w {
                let (u, v) = (x as f32 / w as f32, y as f32 / h as f32);
                let band = ((u * 3.0 + v * 2.0 - t * 4.0).rem_euclid(1.0) * 6.0).floor() / 6.0;
                let mut c = [0.5 + 0.5 * (tau * band).cos(), 0.5 + 0.5 * (tau * (band + 0.33)).cos(), 0.5 + 0.5 * (tau * (band + 0.67)).cos()];
                c = c.map(|x| x * 0.45);
                let field: f32 = blobs.iter().map(|(bx, by)| 0.012 / (((u - bx) * 16.0 / 9.0).powi(2) + (v - by).powi(2) + 1e-4)).sum();
                if field > 1.0 {
                    let edge = (field - 1.0).min(1.0);
                    c = c.map(|x| x * (1.0 - edge) + edge);
                } else if field > 0.85 {
                    c = [0.0; 3];
                }
                if (v - bar).abs() < 0.03 {
                    c = [1.0, 0.95, 0.3];
                }
                let p = ((y * w + x) * 4) as usize;
                px[p..p + 4].copy_from_slice(&[(c[2] * 255.0) as u8, (c[1] * 255.0) as u8, (c[0] * 255.0) as u8, 255]);
            }
        }
    })
    .unwrap();
}

#[test]
#[ignore]
fn write_video_examples() {
    motion_orchestra().save(&examples_dir().join("motion-orchestra")).unwrap();
    time_painter().save(&examples_dir().join("time-painter")).unwrap();
    tape_loop().save(&examples_dir().join("tape-loop")).unwrap();
    remote_mix().save(&examples_dir().join("remote-mix")).unwrap();
}

#[test]
#[ignore]
fn write_spotlight() {
    spotlight().save(&examples_dir().join("spotlight")).unwrap();
}

#[test]
#[ignore]
fn write_silver_ramp() {
    // FEEDBACK_EXAMPLE_OUT writes it somewhere else (to try it without touching the example).
    let dir = std::env::var_os("FEEDBACK_EXAMPLE_OUT").map_or_else(|| examples_dir().join("silver-ramp"), PathBuf::from);
    silver_ramp().save(&dir).unwrap();
}

#[test]
fn silver_ramp_blacks_out_people_and_keeps_faces_and_hands() {
    let g = silver_ramp();
    compiles(&g);
    let node = |name: &str| g.nodes.iter().find(|n| n.name == format!("{name}1")).unwrap();
    let picture = crate::video::Spec::Image("media/apollo11.jpg".into());
    let texts = |name: &str| g.text_param(name).map(|p| p.text.as_str());
    for (name, prompts) in [("people", vec!["person"]), ("keep", vec!["face", "hand"])] {
        let src = &node(name).source;
        // Wired, with prompts from a text control.
        assert_eq!(crate::video::Spec::parse(src), None);
        assert_eq!(crate::segment::Spec::parse(src).unwrap().resolve(texts).unwrap().prompts, prompts);
        assert_eq!(node(name).inputs[0], Some(node("pic").id));
    }
    assert_eq!(crate::video::Spec::parse(&node("pic").source), Some(picture));
    // The composite takes the wash, the picture, the people and the faces and hands.
    let ids = |n: &str| Some(node(n).id);
    assert_eq!(node("comp").inputs, [ids("wash"), ids("pic"), ids("people"), ids("keep")]);
    assert_eq!(node("wash").inputs[0], ids("pic"));
    assert_eq!(node("wash").inputs[1], ids("ramp"));
    assert!(node("ramp").inputs.iter().all(Option::is_none));
    assert!(examples_dir().join("silver-ramp/media/apollo11.jpg").exists());
}

#[test]
fn spotlight_segments_the_camera_into_a_masked_blend() {
    let g = spotlight();
    compiles(&g);
    let node = |name: &str| g.nodes.iter().find(|n| n.name == format!("{name}1")).unwrap();
    let texts = |name: &str| g.text_param(name).map(|p| p.text.as_str());
    let camera = node("camera");
    assert_eq!(crate::video::Spec::parse(&camera.source), Some(crate::video::Spec::Camera(String::new())));
    let mut specs = Vec::new();
    for name in ["mask", "cam"] {
        let n = node(name);
        assert_eq!(crate::video::Spec::parse(&n.source), None);
        assert_eq!(n.inputs[0], Some(camera.id));
        let spec = crate::segment::Spec::parse(&n.source).unwrap();
        assert_eq!(spec.resolve(texts).unwrap().prompts, vec!["person"]);
        specs.push(spec);
    }
    // The same source and prompts, so they share one pipeline.
    assert_eq!(specs[0], specs[1]);
    // The composite takes the stage, the camera and the mask, in that order.
    let comp = node("comp");
    let ids = |n: &str| Some(node(n).id);
    assert_eq!(&comp.inputs[..3], &[ids("back"), ids("cam"), ids("mask")]);
    assert!(comp.source.contains("iChannel2"));
    assert_eq!(g.modulators.iter().filter(|m| matches!(m.kind, ModKind::Probe(_))).count(), 2);
}
