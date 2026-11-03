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

