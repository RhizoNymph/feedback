//! Light scripts (FU-66): a group's members programmed by one function, for patterns spreads
//! and chases can't express. The script is the script language of ADR-56 with one required
//! function, called for each member every frame on the render thread:
//!
//! ```glsl
//! void light(float i, float n) {   // i: the member's place in the group (0..n-1)
//!     pan = sin(iBeat * PI / 2.0 + i / n * TAU) * 30.0;
//!     dimmer = 0.5 + 0.5 * sin(iBeat * PI + i);
//! }
//! ```
//!
//! It sets any of `pan`, `tilt` (degrees, added to the member's aim after the group's own),
//! `dimmer` (multiplied in), `red`, `green`, `blue` (the colour, replacing it) and `zoom` (a
//! beam's angle); what it leaves unset stays as the group made it. `iTime`, `iBeat`, `iBPM`,
//! `rand()` and globals (state, per member) work as in script modulators.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::script::{self, Compiled, Instance};
use crate::world::{FixtureKind, Kind, ObjectId, World};

/// What a light script can set, in the order the wrapper declares them.
pub const OUTPUTS: [&str; 7] = ["pan", "tilt", "dimmer", "red", "green", "blue", "zoom"];
/// Lines the wrapper puts before the user's source.
const HEADER_LINES: usize = 3;
/// An output the script didn't set this call.
const KEEP: f32 = 1.0e30;

/// A starting point for a new light script.
pub const NEW_LIGHT_SCRIPT: &str = "// Each member of the group, every frame. i: its place (0..n-1).
// Set any of pan, tilt (degrees, added), dimmer (x), red, green, blue, zoom.
void light(float i, float n) {
    float t = iBeat * PI / 2.0 + i / n * TAU;
    pan = sin(t) * 40.0;
    tilt = cos(t) * 15.0;
    red = 0.5 + 0.5 * sin(t);
    green = 0.5 + 0.5 * sin(t + TAU / 3.0);
    blue = 0.5 + 0.5 * sin(t + 2.0 * TAU / 3.0);
}
";

fn wrap(source: &str) -> String {
    let unset: String = OUTPUTS.iter().map(|o| format!("{o} = 1e30; ")).collect();
    format!(
        "out float {};\nuniform float lightI; // 0..1000000\nuniform float lightN; // 0..1000000\n{source}\nvoid update(float dt) {{ {unset}light(lightI, lightN); }}\n",
        OUTPUTS.join(", ")
    )
}

/// Compiles a light script; errors carry line numbers in its own source.
pub fn compile(source: &str) -> Result<Arc<Compiled>, String> {
    if !source.contains("light(") {
        return Err("a light script needs `void light(float i, float n) { ... }`".into());
    }
    script::compile(&wrap(source)).map(Arc::new).map_err(|e| {
        // Back to the user's line numbers.
        e.lines()
            .map(|l| match l.strip_prefix("line ").and_then(|r| r.split_once(':')) {
                Some((n, rest)) => match n.parse::<usize>() {
                    Ok(n) if n > HEADER_LINES => format!("line {}:{rest}", n - HEADER_LINES),
                    _ => l.to_string(),
                },
                None => l.to_string(),
            })
            .collect::<Vec<_>>()
            .join("\n")
    })
}

struct Running {
    instance: Instance,
    seconds: f64,
    /// What it set last (`KEEP` where it set nothing), for views that don't run it again.
    last: [f32; OUTPUTS.len()],
}

/// The render thread's light scripts: compiled code by source, and each member's running copy
/// by (world, group, place).
#[derive(Default)]
pub struct LightScripts {
    code: HashMap<String, Result<Arc<Compiled>, String>>,
    running: HashMap<(u64, ObjectId, usize), Running>,
}

impl LightScripts {
    /// Runs every group's script for its members and applies what it sets (`step`), or applies
    /// what the last run set (`!step`: another view of the same world this frame).
    pub fn apply(&mut self, key: u64, w: &mut World, seconds: f64, beat: f64, bpm: f64, step: bool) {
        let groups: Vec<(ObjectId, Vec<ObjectId>, String)> = w
            .objects
            .iter()
            .filter_map(|o| match &o.kind {
                Kind::Group(g) => g.script.as_ref().filter(|s| !s.trim().is_empty()).map(|s| (o.id, g.members.clone(), s.clone())),
                _ => None,
            })
            .collect();
        let mut seen = HashSet::new();
        for (gid, members, source) in groups {
            if self.code.len() > 64 && !self.code.contains_key(&source) {
                self.code.clear();
            }
            let Ok(code) = self.code.entry(source.clone()).or_insert_with(|| compile(&source)).clone() else { continue };
            let members: Vec<ObjectId> = members.into_iter().filter(|m| matches!(w.object(*m).map(|o| &o.kind), Some(Kind::Fixture(_)))).collect();
            let n = members.len();
            for (i, id) in members.into_iter().enumerate() {
                let k = (key, gid, i);
                seen.insert(k);
                let values = if step {
                    let r = self.running.entry(k).or_insert_with(|| {
                        let mut instance = Instance::new(code.clone());
                        instance.reset(gid as u64 * 977 + i as u64);
                        Running { instance, seconds, last: [KEEP; OUTPUTS.len()] }
                    });
                    if !Arc::ptr_eq(&r.instance.code, &code) {
                        // Edited: the new code, keeping the state it shares with the old.
                        let mut instance = Instance::new(code.clone());
                        instance.reset(gid as u64 * 977 + i as u64);
                        instance.carry_from(&r.instance);
                        r.instance = instance;
                    }
                    let dt = (seconds - r.seconds).clamp(0.0, 0.1) as f32;
                    r.seconds = seconds;
                    r.instance.set_uniform(0, i as f32);
                    r.instance.set_uniform(1, n as f32);
                    r.instance.set_time(seconds, beat, bpm);
                    r.instance.update(dt, &mut |_, _| {});
                    for (o, v) in r.last.iter_mut().enumerate() {
                        *v = r.instance.output(o);
                    }
                    r.last
                } else {
                    match self.running.get(&k) {
                        Some(r) => r.last,
                        None => continue,
                    }
                };
                let Some(o) = w.object_mut(id) else { continue };
                let set = |v: f32| (v < KEEP * 0.5).then_some(v);
                if let Some(v) = set(values[0]) {
                    o.transform.rotation[0] += v;
                }
                if let Some(v) = set(values[1]) {
                    o.transform.rotation[1] += v;
                }
                if let Kind::Fixture(f) = &mut o.kind {
                    if let Some(v) = set(values[2]) {
                        f.dimmer *= v.max(0.0);
                    }
                    for c in 0..3 {
                        if let Some(v) = set(values[3 + c]) {
                            f.color[c] = v.max(0.0);
                        }
                    }
                    if let (Some(v), FixtureKind::Beam { zoom, .. }) = (set(values[6]), &mut f.kind) {
                        *zoom = v.clamp(0.5, 120.0);
                    }
                }
            }
        }
        if step {
            self.running.retain(|k, _| k.0 != key || seen.contains(k));
        }
    }

    /// Whether `source` compiles (for the editor), and why not.
    pub fn check(source: &str) -> Result<(), String> {
        compile(source).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::{Fixture, Group, Transform};

    fn rig(script: &str) -> (World, Vec<ObjectId>, ObjectId) {
        let mut w = World::empty();
        let heads: Vec<ObjectId> = (0..4).map(|i| w.add("head", Transform::at([i as f32, 4.0, 0.0]), Kind::Fixture(Fixture::beam(10.0, [1.0; 3])))).collect();
        let g = w.add("group", Transform::default(), Kind::Group(Group { members: heads.clone(), script: Some(script.into()), ..Default::default() }));
        (w, heads, g)
    }

    #[test]
    fn a_light_script_sets_each_member_by_its_place() {
        let (mut w, heads, _) = rig("void light(float i, float n) { pan = i * 10.0; dimmer = i / n; red = 0.25; zoom = 5.0 + i; }");
        let mut s = LightScripts::default();
        s.apply(1, &mut w, 0.0, 0.0, 120.0, true);
        for (i, h) in heads.iter().enumerate() {
            let o = w.object(*h).unwrap();
            assert_eq!(o.transform.rotation[0], i as f32 * 10.0);
            let Kind::Fixture(f) = &o.kind else { panic!() };
            assert_eq!(f.dimmer, i as f32 / 4.0);
            // Red set; green and blue left as they were.
            assert_eq!(f.color, [0.25, 1.0, 1.0]);
            assert_eq!(f.kind, FixtureKind::Beam { zoom: 5.0 + i as f32, softness: 0.3 });
        }
    }

    #[test]
    fn a_light_script_keeps_state_follows_the_beat_and_another_view_reuses_its_result() {
        let src = "float count = 0.0;\nvoid light(float i, float n) { count += 1.0; tilt = count; pan = iBeat; }";
        let mut s = LightScripts::default();
        let (w0, heads, _) = rig(src);
        let mut w = w0.clone();
        s.apply(1, &mut w, 0.0, 0.0, 120.0, true);
        let mut w = w0.clone();
        s.apply(1, &mut w, 0.5, 1.0, 120.0, true);
        assert_eq!(w.object(heads[0]).unwrap().transform.rotation, [1.0, 2.0, 0.0]);
        // A view of the same world this frame: the same result, and no step.
        let mut v = w0.clone();
        s.apply(1, &mut v, 0.5, 1.0, 120.0, false);
        assert_eq!(v.object(heads[3]).unwrap().transform.rotation, [1.0, 2.0, 0.0]);
        let mut w = w0.clone();
        s.apply(1, &mut w, 1.0, 2.0, 120.0, true);
        assert_eq!(w.object(heads[0]).unwrap().transform.rotation[1], 3.0);
    }

    #[test]
    fn a_broken_light_script_reports_its_own_line_and_changes_nothing() {
        let e = compile("void light(float i, float n) {\n    pan = nope;\n}").unwrap_err();
        assert!(e.contains("line 2"), "{e}");
        assert!(compile("void update(float dt) {}").is_err());
        let (w0, heads, _) = rig("void light(float i, float n) { pan = nope; }");
        let mut w = w0.clone();
        LightScripts::default().apply(1, &mut w, 0.0, 0.0, 120.0, true);
        assert_eq!(w.object(heads[2]).unwrap().transform.rotation, w0.object(heads[2]).unwrap().transform.rotation);
        assert!(compile(NEW_LIGHT_SCRIPT).is_ok());
    }
}
