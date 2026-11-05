//! Script modulators (ADR-56): small stateful programs, written in a subset of GLSL, that run
//! on the audio thread at a fixed control rate and publish named outputs.
//!
//! A script is GLSL without textures: floats, ints, bools, vectors, fixed-size arrays, `if`,
//! loops and functions (no recursion, no `out` parameters, no matrices or structs). Globals keep
//! their values between calls, so they are the script's state. It declares:
//!
//! ```glsl
//! uniform float coupling;  // 0..4 = 1.5   a knob on the node, which modulators can drive
//! out float sync;          //              an output, routable like any modulator (up to 8)
//! void init() { ... }      //              optional: on load and whenever the transport restarts
//! void update(float dt) {} //              required: TICK_HZ times a second while playing
//! void plot() { ... }      //              optional: draws the node's picture with point(x, y)
//! ```
//!
//! Predeclared: `iTime`, `iBeat`, `iBPM`, `PI`, `TAU`, `rand()` (0..1, deterministic per
//! modulator), `hit(pitch, velocity)` (a note event, both 0..1, played by a Notes modulator set
//! to "on hits") and `point(x, y)` (-1..1, in `plot`).
//!
//! The source is parsed and validated by naga's GLSL frontend (the same one that compiles node
//! shaders), then compiled to a small register bytecode over one flat `f32` memory. Every
//! function gets its own fixed slots (GLSL forbids recursion), so running a script never
//! allocates; every call has an instruction budget, so a runaway loop can't stall the audio.

use std::collections::HashMap;
use std::sync::Arc;

use wgpu::naga::{self, Handle};

/// Outputs a script can declare.
pub const MAX_OUTPUTS: usize = 8;
/// Uniforms (knobs) a script can declare.
pub const MAX_UNIFORMS: usize = 12;
/// Points `plot` can draw.
pub const MAX_POINTS: usize = 256;
/// `update` calls per second of play.
pub const TICK_HZ: f64 = 1000.0;
/// Instruction budgets per call. `update` runs a thousand times a second on the audio thread,
/// so its budget is what keeps a heavy script from causing dropouts.
const INIT_BUDGET: u32 = 5_000_000;
const UPDATE_BUDGET: u32 = 60_000;
const PLOT_BUDGET: u32 = 200_000;

const PRELUDE: &str = "#version 450
layout(local_size_x = 1) in;
const float PI = 3.14159265358979;
const float TAU = 6.28318530717959;
float iTime;
float iBeat;
float iBPM;
float rand() { return 0.0; }
void hit(float pitch, float velocity) {}
void point(float x, float y) {}
";

/// A knob declared with `uniform float name; // min..max = default`.
#[derive(Clone, PartialEq, Debug)]
pub struct Uniform {
    pub name: String,
    pub min: f32,
    pub max: f32,
    pub default: f32,
}

/// A compiled script, shared by every instance of it.
#[derive(Debug)]
pub struct Compiled {
    ops: Vec<Op>,
    /// Memory at load: constants and global initialisers.
    image: Vec<f32>,
    pub uniforms: Vec<Uniform>,
    uniform_slots: Vec<u32>,
    pub outputs: Vec<String>,
    output_slots: Vec<u32>,
    /// iTime, iBeat, iBPM.
    time_slots: [u32; 3],
    init: Option<u32>,
    update: u32,
    update_dt: u32,
    plot: Option<u32>,
    depth: usize,
    /// Each named global: (name, slot, slots, kind), for carrying state into edited code.
    state: Vec<(String, u32, u32, K)>,
    /// Hash of the source: a changed hash means the code was edited.
    pub hash: u64,
}

impl Compiled {
    pub fn has_plot(&self) -> bool {
        self.plot.is_some()
    }
}

/// Something a script did besides updating its state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    Hit(f32, f32),
    Point(f32, f32),
}

/// One running copy of a script: its memory (the state) and random generator.
#[derive(Debug)]
pub struct Instance {
    pub code: Arc<Compiled>,
    mem: Vec<f32>,
    stack: Vec<u32>,
    rng: u64,
    /// Set when a call ran out of budget; the script then stays stopped until reset.
    pub error: Option<&'static str>,
}

// By hand: a derived clone would give `stack` no spare capacity, and `exec` uses capacity as
// the depth limit (it never allocates), so a clone couldn't call a function at all.
impl Clone for Instance {
    fn clone(&self) -> Self {
        let mut stack = Vec::with_capacity(self.code.depth + 1);
        stack.extend_from_slice(&self.stack);
        Self { code: self.code.clone(), mem: self.mem.clone(), stack, rng: self.rng, error: self.error }
    }
}

impl Instance {
    pub fn new(code: Arc<Compiled>) -> Self {
        let mem = code.image.clone();
        let stack = Vec::with_capacity(code.depth + 1);
        Self { code, mem, stack, rng: 0, error: None }
    }

    /// Back to the loaded state, then `init()`.
    pub fn reset(&mut self, seed: u64) {
        self.mem.copy_from_slice(&self.code.image);
        self.rng = seed ^ 0x5DEE_CE66_D1CE_4E5B;
        self.error = None;
        if let Some(pc) = self.code.init {
            self.run(pc, INIT_BUDGET, &mut |_| {});
        }
    }

    pub fn set_uniform(&mut self, i: usize, v: f32) {
        if let Some(&s) = self.code.uniform_slots.get(i) {
            self.mem[s as usize] = v;
        }
    }

    pub fn set_time(&mut self, seconds: f64, beat: f64, bpm: f64) {
        let [t, b, m] = self.code.time_slots;
        self.mem[t as usize] = seconds as f32;
        self.mem[b as usize] = beat as f32;
        self.mem[m as usize] = bpm as f32;
    }

    /// One `update(dt)`; `hit` receives the notes it plays.
    pub fn update(&mut self, dt: f32, hit: &mut dyn FnMut(f32, f32)) {
        if self.error.is_some() {
            return;
        }
        self.mem[self.code.update_dt as usize] = dt;
        self.run(self.code.update, UPDATE_BUDGET, &mut |e| {
            if let Event::Hit(p, v) = e {
                hit(p, v)
            }
        });
    }

    /// After an edit: keeps the values of every global that `old` also has, with the same name,
    /// size and kind (and its random sequence). Globals that are new, resized or retyped keep
    /// what `reset` gave them. Allocation-free.
    pub fn carry_from(&mut self, old: &Instance) {
        for (name, slot, n, k) in &self.code.state {
            if let Some((_, from, _, _)) = old.code.state.iter().find(|(m, _, on, ok)| m == name && on == n && ok == k) {
                let (a, b, n) = (*slot as usize, *from as usize, *n as usize);
                self.mem[a..a + n].copy_from_slice(&old.mem[b..b + n]);
            }
        }
        self.rng = old.rng;
    }

    /// Output `k`, with NaN and infinities read as 0.
    pub fn output(&self, k: usize) -> f32 {
        let v = self.code.output_slots.get(k).map_or(0.0, |s| self.mem[*s as usize]);
        if v.is_finite() { v } else { 0.0 }
    }

    /// Runs `plot()` into `points`, returning how many it drew.
    pub fn plot(&mut self, points: &mut [[f32; 2]]) -> usize {
        let Some(pc) = self.code.plot else { return 0 };
        if self.error.is_some() {
            return 0;
        }
        let mut n = 0;
        // rand() in plot doesn't disturb the sequence update sees.
        let rng = self.rng;
        self.run(pc, PLOT_BUDGET, &mut |e| {
            if let Event::Point(x, y) = e {
                if n < points.len() && x.is_finite() && y.is_finite() {
                    points[n] = [x, y];
                    n += 1;
                }
            }
        });
        self.rng = rng;
        n
    }

    fn run(&mut self, pc: u32, budget: u32, ev: &mut dyn FnMut(Event)) {
        if let Err(e) = exec(&self.code.ops, &mut self.mem, &mut self.stack, &mut self.rng, pc, budget, ev) {
            self.error = Some(e);
        }
    }

    /// The whole state (for tests).
    #[cfg(test)]
    fn global(&self, slot: u32) -> f32 {
        self.mem[slot as usize]
    }
}

// ---------------------------------------------------------------------------------------------
// Bytecode

#[derive(Clone, Copy, Debug, PartialEq)]
enum Un {
    Neg,
    Not,
    BitNot,
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Sinh,
    Cosh,
    Tanh,
    Asinh,
    Acosh,
    Atanh,
    Radians,
    Degrees,
    Ceil,
    Floor,
    Round,
    Fract,
    Trunc,
    Exp,
    Exp2,
    Log,
    Log2,
    Sqrt,
    InvSqrt,
    Abs,
    Sign,
    Saturate,
    ToInt,
    ToBool,
    IsNan,
    IsInf,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Bin {
    Add,
    Sub,
    Mul,
    Div,
    IDiv,
    Rem,
    IRem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Min,
    Max,
    Atan2,
    Pow,
    Step,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Tri {
    Clamp,
    Mix,
    SmoothStep,
    Fma,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Red {
    Dot,
    Length,
    Distance,
    Any,
    All,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Op {
    Copy { dst: u32, src: u32, n: u32 },
    Fill { dst: u32, n: u32, v: f32 },
    Splat { dst: u32, src: u32, n: u32 },
    Swizzle { dst: u32, src: u32, n: u32, pat: [u8; 4] },
    Un { f: Un, dst: u32, a: u32, n: u32 },
    Bin { f: Bin, dst: u32, a: u32, b: u32, n: u32, sa: u32, sb: u32 },
    Tri { f: Tri, dst: u32, a: u32, b: u32, c: u32, n: u32, s: [u8; 3] },
    Reduce { f: Red, dst: u32, a: u32, b: u32, n: u32 },
    Normalize { dst: u32, a: u32, n: u32 },
    Cross { dst: u32, a: u32, b: u32 },
    Select { dst: u32, cond: u32, a: u32, b: u32, n: u32, sc: u32 },
    AddrZero { dst: u32 },
    AddrAdd { dst: u32, idx: u32, stride: u32, len: u32 },
    Load { dst: u32, base: u32, off: u32, n: u32 },
    Store { base: u32, off: u32, src: u32, n: u32 },
    Jump { to: u32 },
    JumpIf { cond: u32, to: u32, when: bool },
    Call { to: u32 },
    Ret,
    Rand { dst: u32 },
    Hit { a: u32, b: u32 },
    Point { a: u32, b: u32 },
}

fn truth(v: f32) -> f32 {
    if v != 0.0 { 1.0 } else { 0.0 }
}

fn un(f: Un, x: f32) -> f32 {
    match f {
        Un::Neg => -x,
        Un::Not => truth(x) * -1.0 + 1.0,
        Un::BitNot => !(x as i32) as f32,
        Un::Sin => x.sin(),
        Un::Cos => x.cos(),
        Un::Tan => x.tan(),
        Un::Asin => x.asin(),
        Un::Acos => x.acos(),
        Un::Atan => x.atan(),
        Un::Sinh => x.sinh(),
        Un::Cosh => x.cosh(),
        Un::Tanh => x.tanh(),
        Un::Asinh => x.asinh(),
        Un::Acosh => x.acosh(),
        Un::Atanh => x.atanh(),
        Un::Radians => x.to_radians(),
        Un::Degrees => x.to_degrees(),
        Un::Ceil => x.ceil(),
        Un::Floor => x.floor(),
        Un::Round => x.round_ties_even(),
        Un::Fract => x - x.floor(),
        Un::Trunc => x.trunc(),
        Un::Exp => x.exp(),
        Un::Exp2 => x.exp2(),
        Un::Log => x.ln(),
        Un::Log2 => x.log2(),
        Un::Sqrt => x.sqrt(),
        Un::InvSqrt => 1.0 / x.sqrt(),
        Un::Abs => x.abs(),
        Un::Sign => {
            if x > 0.0 {
                1.0
            } else if x < 0.0 {
                -1.0
            } else {
                0.0
            }
        }
        Un::Saturate => x.clamp(0.0, 1.0),
        Un::ToInt => {
            if x.is_finite() {
                x.trunc()
            } else {
                0.0
            }
        }
        Un::ToBool => truth(x),
        Un::IsNan => x.is_nan() as u8 as f32,
        Un::IsInf => x.is_infinite() as u8 as f32,
    }
}

fn bin(f: Bin, a: f32, b: f32) -> f32 {
    let bool = |v: bool| v as u8 as f32;
    match f {
        Bin::Add => a + b,
        Bin::Sub => a - b,
        Bin::Mul => a * b,
        Bin::Div => a / b,
        Bin::IDiv => {
            if b == 0.0 {
                0.0
            } else {
                (a / b).trunc()
            }
        }
        Bin::Rem => a % b,
        Bin::IRem => {
            if b == 0.0 {
                0.0
            } else {
                a % b
            }
        }
        Bin::Eq => bool(a == b),
        Bin::Ne => bool(a != b),
        Bin::Lt => bool(a < b),
        Bin::Le => bool(a <= b),
        Bin::Gt => bool(a > b),
        Bin::Ge => bool(a >= b),
        Bin::And => bool(a != 0.0 && b != 0.0),
        Bin::Or => bool(a != 0.0 || b != 0.0),
        Bin::BitAnd => ((a as i32) & (b as i32)) as f32,
        Bin::BitOr => ((a as i32) | (b as i32)) as f32,
        Bin::BitXor => ((a as i32) ^ (b as i32)) as f32,
        Bin::Shl => ((a as i32).wrapping_shl(b as u32)) as f32,
        Bin::Shr => ((a as i32).wrapping_shr(b as u32)) as f32,
        Bin::Min => a.min(b),
        Bin::Max => a.max(b),
        Bin::Atan2 => a.atan2(b),
        Bin::Pow => a.powf(b),
        Bin::Step => bool(b >= a),
    }
}

fn tri(f: Tri, a: f32, b: f32, c: f32) -> f32 {
    match f {
        Tri::Clamp => a.max(b).min(c),
        Tri::Mix => a + (b - a) * c,
        Tri::SmoothStep => {
            let t = ((c - a) / (b - a)).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        }
        Tri::Fma => a.mul_add(b, c),
    }
}

/// Runs from `pc` until the outermost `Ret`. Never allocates (`stack` has room for the
/// deepest call chain).
fn exec(
    ops: &[Op],
    mem: &mut [f32],
    stack: &mut Vec<u32>,
    rng: &mut u64,
    pc: u32,
    budget: u32,
    ev: &mut dyn FnMut(Event),
) -> Result<(), &'static str> {
    let mut pc = pc as usize;
    let mut left = budget;
    stack.clear();
    let u = |v: u32| v as usize;
    loop {
        if left == 0 {
            return Err("ran too long (an endless loop, or too much work per call)");
        }
        left -= 1;
        match ops[pc] {
            Op::Copy { dst, src, n } => mem.copy_within(u(src)..u(src + n), u(dst)),
            Op::Fill { dst, n, v } => mem[u(dst)..u(dst + n)].fill(v),
            Op::Splat { dst, src, n } => {
                let v = mem[u(src)];
                mem[u(dst)..u(dst + n)].fill(v);
            }
            Op::Swizzle { dst, src, n, pat } => {
                let mut t = [0.0; 4];
                for i in 0..u(n) {
                    t[i] = mem[u(src) + pat[i] as usize];
                }
                mem[u(dst)..u(dst + n)].copy_from_slice(&t[..u(n)]);
            }
            Op::Un { f, dst, a, n } => {
                for i in 0..u(n) {
                    mem[u(dst) + i] = un(f, mem[u(a) + i]);
                }
            }
            Op::Bin { f, dst, a, b, n, sa, sb } => {
                for i in 0..u(n) {
                    mem[u(dst) + i] = bin(f, mem[u(a) + i * u(sa)], mem[u(b) + i * u(sb)]);
                }
            }
            Op::Tri { f, dst, a, b, c, n, s } => {
                for i in 0..u(n) {
                    let x = mem[u(a) + i * s[0] as usize];
                    let y = mem[u(b) + i * s[1] as usize];
                    let z = mem[u(c) + i * s[2] as usize];
                    mem[u(dst) + i] = tri(f, x, y, z);
                }
            }
            Op::Reduce { f, dst, a, b, n } => {
                let (a, b, n) = (u(a), u(b), u(n));
                mem[u(dst)] = match f {
                    Red::Dot => (0..n).map(|i| mem[a + i] * mem[b + i]).sum(),
                    Red::Length => (0..n).map(|i| mem[a + i] * mem[a + i]).sum::<f32>().sqrt(),
                    Red::Distance => (0..n).map(|i| (mem[a + i] - mem[b + i]).powi(2)).sum::<f32>().sqrt(),
                    Red::Any => truth((0..n).any(|i| mem[a + i] != 0.0) as u8 as f32),
                    Red::All => truth((0..n).all(|i| mem[a + i] != 0.0) as u8 as f32),
                };
            }
            Op::Normalize { dst, a, n } => {
                let len = (0..u(n)).map(|i| mem[u(a) + i].powi(2)).sum::<f32>().sqrt();
                for i in 0..u(n) {
                    mem[u(dst) + i] = if len > 0.0 { mem[u(a) + i] / len } else { 0.0 };
                }
            }
            Op::Cross { dst, a, b } => {
                let (a, b) = (u(a), u(b));
                let (x, y) = ([mem[a], mem[a + 1], mem[a + 2]], [mem[b], mem[b + 1], mem[b + 2]]);
                mem[u(dst)] = x[1] * y[2] - x[2] * y[1];
                mem[u(dst) + 1] = x[2] * y[0] - x[0] * y[2];
                mem[u(dst) + 2] = x[0] * y[1] - x[1] * y[0];
            }
            Op::Select { dst, cond, a, b, n, sc } => {
                for i in 0..u(n) {
                    let c = mem[u(cond) + i * u(sc)] != 0.0;
                    mem[u(dst) + i] = if c { mem[u(a) + i] } else { mem[u(b) + i] };
                }
            }
            Op::AddrZero { dst } => mem[u(dst)] = 0.0,
            Op::AddrAdd { dst, idx, stride, len } => {
                let i = mem[u(idx)];
                let i = if i.is_finite() { (i as i64).clamp(0, len as i64 - 1) } else { 0 };
                mem[u(dst)] += (i as u32 * stride) as f32;
            }
            Op::Load { dst, base, off, n } => {
                let o = u(base) + mem[u(off)] as usize;
                mem.copy_within(o..o + u(n), u(dst));
            }
            Op::Store { base, off, src, n } => {
                let o = u(base) + mem[u(off)] as usize;
                mem.copy_within(u(src)..u(src + n), o);
            }
            Op::Jump { to } => {
                pc = u(to);
                continue;
            }
            Op::JumpIf { cond, to, when } => {
                if (mem[u(cond)] != 0.0) == when {
                    pc = u(to);
                    continue;
                }
            }
            Op::Call { to } => {
                if stack.len() == stack.capacity() {
                    return Err("calls nested too deeply");
                }
                stack.push(pc as u32 + 1);
                pc = u(to);
                continue;
            }
            Op::Ret => match stack.pop() {
                Some(r) => {
                    pc = u(r);
                    continue;
                }
                None => return Ok(()),
            },
            Op::Rand { dst } => {
                // splitmix64
                *rng = rng.wrapping_add(0x9E37_79B9_7F4A_7C15);
                let mut z = *rng;
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                z ^= z >> 31;
                mem[u(dst)] = (z >> 40) as f32 / (1u64 << 24) as f32;
            }
            Op::Hit { a, b } => ev(Event::Hit(mem[u(a)], mem[u(b)])),
            Op::Point { a, b } => ev(Event::Point(mem[u(a)], mem[u(b)])),
        }
        pc += 1;
    }
}

// ---------------------------------------------------------------------------------------------
// Declarations

/// Reads `uniform float ...;` and `out float ...;` lines and turns them into plain globals,
/// keeping every line where it was (so naga's line numbers still match the user's).
fn declarations(source: &str) -> Result<(String, Vec<Uniform>, Vec<String>), String> {
    let mut text = String::with_capacity(source.len());
    let mut uniforms = Vec::new();
    let mut outputs = Vec::new();
    for (i, line) in source.lines().enumerate() {
        let t = line.trim_start();
        let (is_uniform, rest) = if let Some(r) = t.strip_prefix("uniform ") {
            (true, r)
        } else if let Some(r) = t.strip_prefix("out ") {
            (false, r)
        } else {
            text.push_str(line);
            text.push('\n');
            continue;
        };
        let keyword = if is_uniform { "uniform" } else { "out" };
        let err = |m: &str| format!("line {}: {m}", i + 1);
        let (code, comment) = match rest.find("//") {
            Some(at) => (&rest[..at], &rest[at + 2..]),
            None => (rest, ""),
        };
        let code = code.trim();
        let Some(body) = code.strip_suffix(';') else {
            return Err(err(&format!("put each `{keyword}` declaration on one line, ending with `;`")));
        };
        let Some(names) = body.trim().strip_prefix("float ") else {
            return Err(err(&format!("{keyword}s are floats: `{keyword} float name;`")));
        };
        for name in names.split(',').map(str::trim) {
            if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') || name.starts_with(|c: char| c.is_ascii_digit()) {
                return Err(err(&format!("`{name}` isn't a name")));
            }
            if is_uniform {
                let (min, max, default) = range(comment);
                uniforms.push(Uniform { name: name.into(), min, max, default });
            } else {
                outputs.push(name.to_string());
            }
        }
        let indent = &line[..line.len() - t.len()];
        text.push_str(&format!("{indent}{}\n", &t[keyword.len() + 1..]));
    }
    if uniforms.len() > MAX_UNIFORMS {
        return Err(format!("at most {MAX_UNIFORMS} uniforms"));
    }
    if outputs.len() > MAX_OUTPUTS {
        return Err(format!("at most {MAX_OUTPUTS} outputs"));
    }
    Ok((text, uniforms, outputs))
}

/// `min..max = default` from a declaration's comment (0..1 when absent).
fn range(comment: &str) -> (f32, f32, f32) {
    let mut min_max = None;
    let mut default = None;
    // `0 .. 5` reads like `0..5`.
    let comment = comment.replace(" ..", "..").replace(".. ", "..");
    let tokens: Vec<&str> = comment.split_whitespace().collect();
    for (i, tok) in tokens.iter().enumerate() {
        if min_max.is_none() {
            if let Some((a, b)) = tok.split_once("..") {
                if let (Ok(a), Ok(b)) = (a.parse::<f32>(), b.parse::<f32>()) {
                    min_max = Some((a, b));
                    continue;
                }
            }
        }
        if min_max.is_some() && default.is_none() {
            if let Some(v) = tok.strip_prefix('=') {
                let v = if v.is_empty() { tokens.get(i + 1).copied().unwrap_or("") } else { v };
                default = v.parse::<f32>().ok();
            }
        }
    }
    let (min, max) = min_max.unwrap_or((0.0, 1.0));
    let (min, max) = if max > min { (min, max) } else { (min, min + 1.0) };
    (min, max, default.unwrap_or(min).clamp(min, max))
}

/// Whether the source defines `void name(`.
fn defines(source: &str, name: &str) -> bool {
    source.match_indices(name).any(|(at, _)| {
        let before = source[..at].trim_end();
        let after = source[at + name.len()..].trim_start();
        before.ends_with("void") && after.starts_with('(')
    })
}

/// The uniforms and outputs a source declares, without compiling it (for the UI while the
/// script has errors).
pub fn interface(source: &str) -> Option<(Vec<Uniform>, Vec<String>)> {
    declarations(source).ok().map(|(_, u, o)| (u, o))
}

/// Compiles a script. Errors carry line numbers in the user's source.
pub fn compile(source: &str) -> Result<Compiled, String> {
    use std::hash::{Hash, Hasher};
    let (text, uniforms, outputs) = declarations(source)?;
    if !defines(source, "update") {
        return Err("a script needs `void update(float dt) { ... }`".into());
    }
    let mut main = String::from("void main() {");
    if defines(source, "init") {
        main.push_str(" init();");
    }
    main.push_str(" update(0.0);");
    if defines(source, "plot") {
        main.push_str(" plot();");
    }
    main.push_str(" }\n");
    let prelude_lines = PRELUDE.lines().count();
    let full = format!("{PRELUDE}{text}\n{main}");

    let mut frontend = naga::front::glsl::Frontend::default();
    let options = naga::front::glsl::Options::from(naga::ShaderStage::Compute);
    let module = frontend.parse(&options, &full).map_err(|errors| {
        errors
            .errors
            .iter()
            .map(|e| match e.location(&full).map(|l| l.line_number as usize) {
                Some(l) if l > prelude_lines => format!("line {}: {}", l - prelude_lines, e.kind),
                _ => format!("{}", e.kind),
            })
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    let info = naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::default())
        .validate(&module)
        .map_err(|e| {
            let msg = e.emit_to_string(&full);
            msg.lines().take(12).collect::<Vec<_>>().join("\n")
        })?;

    let mut c = Compiler { module: &module, info: &info, ops: Vec::new(), image: Vec::new(), consts: HashMap::new(), globals: HashMap::new(), sigs: HashMap::new(), calls: Vec::new() };
    c.prepare()?;
    let name_of = |h: Handle<naga::Function>| module.functions[h].name.clone().unwrap_or_default();
    let mut entries: HashMap<String, u32> = HashMap::new();
    for (h, _) in module.functions.iter() {
        if c.sigs[&h].builtin.is_some() {
            continue;
        }
        let pc = c.function(h).map_err(|e| format!("in {}(): {e}", name_of(h)))?;
        entries.insert(name_of(h), pc);
    }
    for (at, f) in std::mem::take(&mut c.calls) {
        let to = entries[&name_of(f)];
        c.ops[at] = Op::Call { to };
    }
    let depth = c.depth()?;
    let global = |name: &str| -> Result<u32, String> {
        module
            .global_variables
            .iter()
            .find(|(_, g)| g.name.as_deref() == Some(name))
            .map(|(h, _)| c.globals[&h])
            .ok_or_else(|| format!("internal: no global `{name}`"))
    };
    let uniform_slots = uniforms.iter().map(|u| global(&u.name)).collect::<Result<Vec<_>, _>>()?;
    let mut state = Vec::new();
    for (h, g) in module.global_variables.iter() {
        if let Some(name) = &g.name {
            if !matches!(name.as_str(), "iTime" | "iBeat" | "iBPM") && !uniforms.iter().any(|u| &u.name == name) {
                let (n, k) = c.size_of(g.ty)?;
                state.push((name.clone(), c.globals[&h], n, k));
            }
        }
    }
    let output_slots = outputs.iter().map(|o| global(o)).collect::<Result<Vec<_>, _>>()?;
    let time_slots = [global("iTime")?, global("iBeat")?, global("iBPM")?];
    let (update_h, update_f) = module
        .functions
        .iter()
        .find(|(_, f)| f.name.as_deref() == Some("update"))
        .ok_or("a script needs `void update(float dt)`")?;
    if update_f.arguments.len() != 1 || update_f.result.is_some() {
        return Err("update takes one argument: `void update(float dt)`".into());
    }
    let update_dt = c.sigs[&update_h].args[0].0;
    let entry = |name: &str| -> Result<Option<u32>, String> {
        match module.functions.iter().find(|(_, f)| f.name.as_deref() == Some(name)) {
            None => Ok(None),
            Some((_, f)) if !f.arguments.is_empty() || f.result.is_some() => Err(format!("`{name}` takes nothing and returns nothing: `void {name}()`")),
            Some(_) => Ok(entries.get(name).copied()),
        }
    };
    let init = entry("init")?;
    let plot = entry("plot")?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    source.hash(&mut hasher);
    let mut image = c.image;
    for (u, s) in uniforms.iter().zip(&uniform_slots) {
        image[*s as usize] = u.default;
    }
    Ok(Compiled {
        ops: c.ops,
        image,
        uniforms,
        uniform_slots,
        outputs,
        output_slots,
        time_slots,
        init,
        update: entries["update"],
        update_dt,
        plot,
        depth,
        state,
        hash: hasher.finish(),
    })
}

// ---------------------------------------------------------------------------------------------
// Compiler

#[derive(Clone, Copy, Debug, PartialEq)]
enum K {
    F,
    I,
    B,
}

/// A value in memory: `n` consecutive slots from `slot`.
#[derive(Clone, Copy, Debug)]
struct Val {
    slot: u32,
    n: u32,
    k: K,
}

/// A place in memory: `base` plus dynamic (index slot, stride, length) terms.
#[derive(Clone, Debug)]
struct Ptr {
    base: u32,
    dynamic: Vec<(u32, u32, u32)>,
    n: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Builtin {
    Rand,
    Hit,
    Point,
}

struct Sig {
    args: Vec<(u32, u32, K)>,
    ret: Option<(u32, u32, K)>,
    builtin: Option<Builtin>,
}

struct Compiler<'a> {
    module: &'a naga::Module,
    info: &'a naga::valid::ModuleInfo,
    ops: Vec<Op>,
    image: Vec<f32>,
    consts: HashMap<Handle<naga::Constant>, Val>,
    globals: HashMap<Handle<naga::GlobalVariable>, u32>,
    sigs: HashMap<Handle<naga::Function>, Sig>,
    /// (op index, callee) to patch once every function has an address.
    calls: Vec<(usize, Handle<naga::Function>)>,
}

#[derive(Default)]
struct LoopCx {
    breaks: Vec<usize>,
    continues: Vec<usize>,
}

struct FnCx<'a> {
    f: &'a naga::Function,
    finfo: &'a naga::valid::FunctionInfo,
    vals: Vec<Option<Val>>,
    locals: HashMap<Handle<naga::LocalVariable>, u32>,
    loops: Vec<LoopCx>,
    returns: Vec<usize>,
    /// Locals initialised from an expression computed in the body (naga's GLSL frontend
    /// does this): (expression, local slot, slots), stored when the expression is.
    late_inits: Vec<(Handle<naga::Expression>, u32, u32)>,
    ret: Option<(u32, u32, K)>,
    args: Vec<(u32, u32, K)>,
}

fn kind(k: naga::ScalarKind) -> K {
    match k {
        naga::ScalarKind::Float | naga::ScalarKind::AbstractFloat => K::F,
        naga::ScalarKind::Bool => K::B,
        _ => K::I,
    }
}

fn literal(l: naga::Literal) -> (f32, K) {
    use naga::Literal as L;
    match l {
        L::F64(v) => (v as f32, K::F),
        L::F32(v) => (v, K::F),
        L::F16(v) => (f32::from(v), K::F),
        L::U16(v) => (v as f32, K::I),
        L::I16(v) => (v as f32, K::I),
        L::U32(v) => (v as f32, K::I),
        L::I32(v) => (v as f32, K::I),
        L::U64(v) => (v as f32, K::I),
        L::I64(v) => (v as f32, K::I),
        L::Bool(v) => (v as u8 as f32, K::B),
        L::AbstractInt(v) => (v as f32, K::I),
        L::AbstractFloat(v) => (v as f32, K::F),
    }
}

impl<'a> Compiler<'a> {
    fn alloc(&mut self, n: u32) -> u32 {
        let s = self.image.len() as u32;
        self.image.resize(self.image.len() + n as usize, 0.0);
        s
    }

    fn constant(&mut self, values: &[f32], k: K) -> Val {
        let slot = self.alloc(values.len() as u32);
        self.image[slot as usize..slot as usize + values.len()].copy_from_slice(values);
        Val { slot, n: values.len() as u32, k }
    }

    fn emit(&mut self, op: Op) -> usize {
        self.ops.push(op);
        self.ops.len() - 1
    }

    fn here(&self) -> u32 {
        self.ops.len() as u32
    }

    fn patch(&mut self, at: usize, to: u32) {
        match &mut self.ops[at] {
            Op::Jump { to: t } | Op::JumpIf { to: t, .. } => *t = to,
            _ => unreachable!(),
        }
    }

    /// (slots, kind) of a value type.
    fn size(&self, ty: &naga::TypeInner) -> Result<(u32, K), String> {
        use naga::TypeInner as T;
        match *ty {
            T::Scalar(s) => Ok((1, kind(s.kind))),
            T::Vector { size, scalar } => Ok((size as u32, kind(scalar.kind))),
            T::Array { base, size: naga::ArraySize::Constant(n), .. } => {
                let (w, k) = self.size(&self.module.types[base].inner)?;
                Ok((w * n.get(), k))
            }
            T::Matrix { .. } => Err("matrices aren't supported in scripts".into()),
            T::Struct { .. } => Err("structs aren't supported in scripts".into()),
            T::Array { .. } => Err("arrays need a constant size".into()),
            _ => Err("that type isn't available in scripts".into()),
        }
    }

    fn size_of(&self, ty: Handle<naga::Type>) -> Result<(u32, K), String> {
        self.size(&self.module.types[ty].inner)
    }

    /// (stride, length, element slots, kind) for indexing into a vector or array.
    fn elem(&self, ty: &naga::TypeInner) -> Result<(u32, u32, u32, K), String> {
        use naga::TypeInner as T;
        match *ty {
            T::Vector { size, scalar } => Ok((1, size as u32, 1, kind(scalar.kind))),
            T::Array { base, size: naga::ArraySize::Constant(n), .. } => {
                let (w, k) = self.size_of(base)?;
                Ok((w, n.get(), w, k))
            }
            _ => Err("indexing into this type isn't supported".into()),
        }
    }

    /// Constants, globals and function signatures.
    fn prepare(&mut self) -> Result<(), String> {
        let m = self.module;
        for (h, c) in m.constants.iter() {
            let (values, k) = self.const_value(c.init)?;
            let v = self.constant(&values, k);
            self.consts.insert(h, v);
        }
        for (h, g) in m.global_variables.iter() {
            if g.space != naga::AddressSpace::Private {
                return Err(format!("`{}`: only plain globals are available in scripts", g.name.clone().unwrap_or_default()));
            }
            let (n, _) = self.size_of(g.ty).map_err(|e| format!("`{}`: {e}", g.name.clone().unwrap_or_default()))?;
            let slot = self.alloc(n);
            if let Some(init) = g.init {
                let (values, _) = self.const_value(init)?;
                self.image[slot as usize..slot as usize + values.len()].copy_from_slice(&values);
            }
            self.globals.insert(h, slot);
        }
        for (h, f) in m.functions.iter() {
            let builtin = match f.name.as_deref() {
                Some("rand") => Some(Builtin::Rand),
                Some("hit") => Some(Builtin::Hit),
                Some("point") => Some(Builtin::Point),
                _ => None,
            };
            let mut args = Vec::new();
            for a in &f.arguments {
                if matches!(m.types[a.ty].inner, naga::TypeInner::Pointer { .. }) {
                    return Err(format!("{}(): `out` and `inout` parameters aren't supported; return a value instead", f.name.clone().unwrap_or_default()));
                }
                let (n, k) = self.size_of(a.ty)?;
                args.push((self.alloc(n), n, k));
            }
            let ret = match &f.result {
                Some(r) => {
                    let (n, k) = self.size_of(r.ty)?;
                    Some((self.alloc(n), n, k))
                }
                None => None,
            };
            self.sigs.insert(h, Sig { args, ret, builtin });
        }
        Ok(())
    }

    /// Evaluates a constant expression (in the module's global expression arena).
    fn const_value(&self, h: Handle<naga::Expression>) -> Result<(Vec<f32>, K), String> {
        use naga::Expression as E;
        let m = self.module;
        match &m.global_expressions[h] {
            E::Literal(l) => {
                let (v, k) = literal(*l);
                Ok((vec![v], k))
            }
            E::Constant(c) => self.const_value(m.constants[*c].init),
            E::ZeroValue(ty) => {
                let (n, k) = self.size_of(*ty)?;
                Ok((vec![0.0; n as usize], k))
            }
            E::Compose { ty, components } => {
                let (_, k) = self.size_of(*ty)?;
                let mut out = Vec::new();
                for c in components {
                    out.extend(self.const_value(*c)?.0);
                }
                Ok((out, k))
            }
            E::Splat { size, value } => {
                let (v, k) = self.const_value(*value)?;
                Ok((vec![v[0]; *size as usize], k))
            }
            _ => Err("that constant expression isn't supported in scripts".into()),
        }
    }

    /// The deepest call chain from any function (refusing recursion).
    fn depth(&self) -> Result<usize, String> {
        let m = self.module;
        let mut callees: HashMap<Handle<naga::Function>, Vec<Handle<naga::Function>>> = HashMap::new();
        fn walk(b: &naga::Block, out: &mut Vec<Handle<naga::Function>>) {
            for s in b.iter() {
                match s {
                    naga::Statement::Call { function, .. } => out.push(*function),
                    naga::Statement::Block(b) => walk(b, out),
                    naga::Statement::If { accept, reject, .. } => {
                        walk(accept, out);
                        walk(reject, out);
                    }
                    naga::Statement::Loop { body, continuing, .. } => {
                        walk(body, out);
                        walk(continuing, out);
                    }
                    _ => {}
                }
            }
        }
        for (h, f) in m.functions.iter() {
            let mut out = Vec::new();
            walk(&f.body, &mut out);
            callees.insert(h, out);
        }
        fn deepest(
            h: Handle<naga::Function>,
            callees: &HashMap<Handle<naga::Function>, Vec<Handle<naga::Function>>>,
            path: &mut Vec<Handle<naga::Function>>,
        ) -> Result<usize, Handle<naga::Function>> {
            if path.contains(&h) {
                return Err(h);
            }
            path.push(h);
            let mut d = 0;
            for c in &callees[&h] {
                d = d.max(1 + deepest(*c, callees, path)?);
            }
            path.pop();
            Ok(d)
        }
        let mut max = 0;
        for h in callees.keys() {
            match deepest(*h, &callees, &mut Vec::new()) {
                Ok(d) => max = max.max(d),
                Err(f) => return Err(format!("{}() calls itself; recursion isn't allowed in GLSL", m.functions[f].name.clone().unwrap_or_default())),
            }
        }
        Ok(max)
    }

    fn function(&mut self, fh: Handle<naga::Function>) -> Result<u32, String> {
        let f = &self.module.functions[fh];
        let finfo = &self.info[fh];
        let entry = self.here();
        let sig = &self.sigs[&fh];
        let mut cx = FnCx {
            f,
            finfo,
            vals: vec![None; f.expressions.len()],
            locals: HashMap::new(),
            loops: Vec::new(),
            returns: Vec::new(),
            late_inits: Vec::new(),
            ret: sig.ret,
            args: sig.args.clone(),
        };
        for (h, l) in f.local_variables.iter() {
            let (n, _) = self.size_of(l.ty).map_err(|e| format!("`{}`: {e}", l.name.clone().unwrap_or_default()))?;
            let slot = self.alloc(n);
            cx.locals.insert(h, slot);
        }
        // Expressions outside any Emit (literals, constants and what naga folded from them)
        // are computed once on entry.
        let mut emitted = vec![false; f.expressions.len()];
        fn mark(b: &naga::Block, emitted: &mut [bool]) {
            for s in b.iter() {
                match s {
                    naga::Statement::Emit(r) => {
                        for h in r.clone() {
                            emitted[h.index()] = true;
                        }
                    }
                    naga::Statement::Block(b) => mark(b, emitted),
                    naga::Statement::If { accept, reject, .. } => {
                        mark(accept, emitted);
                        mark(reject, emitted);
                    }
                    naga::Statement::Loop { body, continuing, .. } => {
                        mark(body, emitted);
                        mark(continuing, emitted);
                    }
                    naga::Statement::Switch { cases, .. } => {
                        for c in cases {
                            mark(&c.body, emitted);
                        }
                    }
                    _ => {}
                }
            }
        }
        mark(&f.body, &mut emitted);
        for (h, e) in f.expressions.iter() {
            if emitted[h.index()] || self.is_pointer(&cx, h) {
                continue;
            }
            match e {
                naga::Expression::CallResult(_) | naga::Expression::GlobalVariable(_) | naga::Expression::LocalVariable(_) => {}
                // Something left over and unused; computed only if it can be.
                _ => {
                    let _ = self.expr(&mut cx, h);
                }
            }
        }
        for (h, l) in f.local_variables.iter() {
            let slot = cx.locals[&h];
            let (n, _) = self.size_of(l.ty)?;
            match l.init.map(|i| (i, cx.vals[i.index()])) {
                Some((_, Some(v))) => {
                    self.emit(Op::Copy { dst: slot, src: v.slot, n });
                }
                Some((i, None)) => {
                    self.emit(Op::Fill { dst: slot, n, v: 0.0 });
                    cx.late_inits.push((i, slot, n));
                }
                None => {
                    self.emit(Op::Fill { dst: slot, n, v: 0.0 });
                }
            }
        }
        self.block(&mut cx, &f.body)?;
        let end = self.here();
        for at in std::mem::take(&mut cx.returns) {
            self.patch(at, end);
        }
        self.emit(Op::Ret);
        Ok(entry)
    }

    fn ty(&self, cx: &FnCx, h: Handle<naga::Expression>) -> naga::TypeInner {
        cx.finfo[h].ty.inner_with(&self.module.types).clone()
    }

    fn is_pointer(&self, cx: &FnCx, h: Handle<naga::Expression>) -> bool {
        matches!(self.ty(cx, h), naga::TypeInner::Pointer { .. } | naga::TypeInner::ValuePointer { .. })
    }

    /// The type a pointer expression points to.
    fn pointee(&self, cx: &FnCx, h: Handle<naga::Expression>) -> Result<naga::TypeInner, String> {
        match self.ty(cx, h) {
            naga::TypeInner::Pointer { base, .. } => Ok(self.module.types[base].inner.clone()),
            naga::TypeInner::ValuePointer { size: Some(size), scalar, .. } => Ok(naga::TypeInner::Vector { size, scalar }),
            naga::TypeInner::ValuePointer { size: None, scalar, .. } => Ok(naga::TypeInner::Scalar(scalar)),
            _ => Err("internal: not a pointer".into()),
        }
    }

    fn val(&self, cx: &FnCx, h: Handle<naga::Expression>) -> Result<Val, String> {
        cx.vals[h.index()].ok_or_else(|| format!("internal: {:?} used before it was computed", cx.f.expressions[h]))
    }

    fn ptr(&self, cx: &FnCx, h: Handle<naga::Expression>) -> Result<Ptr, String> {
        use naga::Expression as E;
        match &cx.f.expressions[h] {
            E::GlobalVariable(g) => {
                let (n, _) = self.size_of(self.module.global_variables[*g].ty)?;
                Ok(Ptr { base: self.globals[g], dynamic: Vec::new(), n })
            }
            E::LocalVariable(l) => {
                let (n, _) = self.size_of(cx.f.local_variables[*l].ty)?;
                Ok(Ptr { base: cx.locals[l], dynamic: Vec::new(), n })
            }
            E::Access { base, index } => {
                let mut p = self.ptr(cx, *base)?;
                let (stride, len, n, _) = self.elem(&self.pointee(cx, *base)?)?;
                p.dynamic.push((self.val(cx, *index)?.slot, stride, len));
                p.n = n;
                Ok(p)
            }
            E::AccessIndex { base, index } => {
                let mut p = self.ptr(cx, *base)?;
                let (stride, len, n, _) = self.elem(&self.pointee(cx, *base)?)?;
                p.base += stride * (*index).min(len - 1);
                p.n = n;
                Ok(p)
            }
            E::FunctionArgument(_) => Err("`out` and `inout` parameters aren't supported".into()),
            _ => Err("internal: unsupported pointer".into()),
        }
    }

    /// Emits the offset computation for a pointer's dynamic part, returning its slot.
    fn offset(&mut self, p: &Ptr) -> u32 {
        let off = self.alloc(1);
        self.emit(Op::AddrZero { dst: off });
        for &(idx, stride, len) in &p.dynamic {
            self.emit(Op::AddrAdd { dst: off, idx, stride, len });
        }
        off
    }

    fn expr(&mut self, cx: &mut FnCx, h: Handle<naga::Expression>) -> Result<(), String> {
        use naga::Expression as E;
        if cx.vals[h.index()].is_some() {
            return Ok(());
        }
        let v = match &cx.f.expressions[h] {
            E::Literal(l) => {
                let (v, k) = literal(*l);
                self.constant(&[v], k)
            }
            E::Constant(c) => self.consts[c],
            E::ZeroValue(ty) => {
                let (n, k) = self.size_of(*ty)?;
                self.constant(&vec![0.0; n as usize], k)
            }
            E::Compose { ty, components } => {
                let (n, k) = self.size_of(*ty)?;
                let dst = self.alloc(n);
                let mut off = 0;
                for c in components {
                    let v = self.val(cx, *c)?;
                    self.emit(Op::Copy { dst: dst + off, src: v.slot, n: v.n });
                    off += v.n;
                }
                Val { slot: dst, n, k }
            }
            E::Splat { size, value } => {
                let v = self.val(cx, *value)?;
                let n = *size as u32;
                let dst = self.alloc(n);
                self.emit(Op::Splat { dst, src: v.slot, n });
                Val { slot: dst, n, k: v.k }
            }
            E::Swizzle { size, vector, pattern } => {
                let v = self.val(cx, *vector)?;
                let n = *size as u32;
                let dst = self.alloc(n);
                let pat = pattern.map(|c| c as u8);
                self.emit(Op::Swizzle { dst, src: v.slot, n, pat });
                Val { slot: dst, n, k: v.k }
            }
            E::FunctionArgument(i) => {
                let (slot, n, k) = cx.args[*i as usize];
                Val { slot, n, k }
            }
            E::Access { base, index } => {
                let b = self.val(cx, *base)?;
                let (stride, len, n, k) = self.elem(&self.ty(cx, *base))?;
                let idx = self.val(cx, *index)?;
                let p = Ptr { base: b.slot, dynamic: vec![(idx.slot, stride, len)], n };
                let off = self.offset(&p);
                let dst = self.alloc(n);
                self.emit(Op::Load { dst, base: b.slot, off, n });
                Val { slot: dst, n, k }
            }
            E::AccessIndex { base, index } => {
                let b = self.val(cx, *base)?;
                let (stride, len, n, k) = self.elem(&self.ty(cx, *base))?;
                Val { slot: b.slot + stride * (*index).min(len - 1), n, k }
            }
            E::Load { pointer } => {
                let p = self.ptr(cx, *pointer)?;
                let (_, k) = self.size(&self.pointee(cx, *pointer)?)?;
                let dst = self.alloc(p.n);
                if p.dynamic.is_empty() {
                    self.emit(Op::Copy { dst, src: p.base, n: p.n });
                } else {
                    let off = self.offset(&p);
                    self.emit(Op::Load { dst, base: p.base, off, n: p.n });
                }
                Val { slot: dst, n: p.n, k }
            }
            E::Unary { op, expr } => {
                let a = self.val(cx, *expr)?;
                let f = match op {
                    naga::UnaryOperator::Negate => Un::Neg,
                    naga::UnaryOperator::LogicalNot => Un::Not,
                    naga::UnaryOperator::BitwiseNot => Un::BitNot,
                };
                self.un(f, a, a.k)
            }
            E::Binary { op, left, right } => {
                let (a, b) = (self.val(cx, *left)?, self.val(cx, *right)?);
                use naga::BinaryOperator as B;
                let int = a.k == K::I;
                let (f, k) = match op {
                    B::Add => (Bin::Add, a.k),
                    B::Subtract => (Bin::Sub, a.k),
                    B::Multiply => (Bin::Mul, a.k),
                    B::Divide => (if int { Bin::IDiv } else { Bin::Div }, a.k),
                    B::Modulo => (if int { Bin::IRem } else { Bin::Rem }, a.k),
                    B::Equal => (Bin::Eq, K::B),
                    B::NotEqual => (Bin::Ne, K::B),
                    B::Less => (Bin::Lt, K::B),
                    B::LessEqual => (Bin::Le, K::B),
                    B::Greater => (Bin::Gt, K::B),
                    B::GreaterEqual => (Bin::Ge, K::B),
                    B::LogicalAnd => (Bin::And, K::B),
                    B::LogicalOr => (Bin::Or, K::B),
                    B::And if a.k == K::B => (Bin::And, K::B),
                    B::InclusiveOr if a.k == K::B => (Bin::Or, K::B),
                    B::ExclusiveOr if a.k == K::B => (Bin::Ne, K::B),
                    B::And => (Bin::BitAnd, K::I),
                    B::InclusiveOr => (Bin::BitOr, K::I),
                    B::ExclusiveOr => (Bin::BitXor, K::I),
                    B::ShiftLeft => (Bin::Shl, K::I),
                    B::ShiftRight => (Bin::Shr, K::I),
                };
                self.bin(f, a, b, k)
            }
            E::Select { condition, accept, reject } => {
                let (c, a, b) = (self.val(cx, *condition)?, self.val(cx, *accept)?, self.val(cx, *reject)?);
                let dst = self.alloc(a.n);
                self.emit(Op::Select { dst, cond: c.slot, a: a.slot, b: b.slot, n: a.n, sc: (c.n > 1) as u32 });
                Val { slot: dst, n: a.n, k: a.k }
            }
            E::Relational { fun, argument } => {
                let a = self.val(cx, *argument)?;
                match fun {
                    naga::RelationalFunction::All => self.reduce(Red::All, a, a, K::B),
                    naga::RelationalFunction::Any => self.reduce(Red::Any, a, a, K::B),
                    naga::RelationalFunction::IsNan => self.un(Un::IsNan, a, K::B),
                    naga::RelationalFunction::IsInf => self.un(Un::IsInf, a, K::B),
                }
            }
            E::Math { fun, arg, arg1, arg2, .. } => {
                let a = self.val(cx, *arg)?;
                let b = arg1.map(|h| self.val(cx, h)).transpose()?;
                let c = arg2.map(|h| self.val(cx, h)).transpose()?;
                self.math(*fun, a, b, c)?
            }
            E::As { expr, kind: to, convert } => {
                let a = self.val(cx, *expr)?;
                if convert.is_none() {
                    return Err("bit casts aren't supported in scripts".into());
                }
                match (a.k, kind(*to)) {
                    (K::F, K::I) => self.un(Un::ToInt, a, K::I),
                    (_, K::B) => self.un(Un::ToBool, a, K::B),
                    (_, k) => Val { k, ..a },
                }
            }
            E::CallResult(_) => return Err("internal: call result before the call".into()),
            E::GlobalVariable(_) | E::LocalVariable(_) => return Ok(()),
            E::ImageSample { .. } | E::ImageLoad { .. } | E::ImageQuery { .. } => {
                return Err("textures aren't available in scripts".into());
            }
            E::Derivative { .. } => return Err("derivatives aren't available in scripts".into()),
            other => return Err(format!("{other:?} isn't supported in scripts")),
        };
        cx.vals[h.index()] = Some(v);
        Ok(())
    }

    fn un(&mut self, f: Un, a: Val, k: K) -> Val {
        let dst = self.alloc(a.n);
        self.emit(Op::Un { f, dst, a: a.slot, n: a.n });
        Val { slot: dst, n: a.n, k }
    }

    fn bin(&mut self, f: Bin, a: Val, b: Val, k: K) -> Val {
        let n = a.n.max(b.n);
        let dst = self.alloc(n);
        self.emit(Op::Bin { f, dst, a: a.slot, b: b.slot, n, sa: (a.n > 1) as u32, sb: (b.n > 1) as u32 });
        Val { slot: dst, n, k }
    }

    fn reduce(&mut self, f: Red, a: Val, b: Val, k: K) -> Val {
        let dst = self.alloc(1);
        self.emit(Op::Reduce { f, dst, a: a.slot, b: b.slot, n: a.n });
        Val { slot: dst, n: 1, k }
    }

    fn math(&mut self, fun: naga::MathFunction, a: Val, b: Option<Val>, c: Option<Val>) -> Result<Val, String> {
        use naga::MathFunction as M;
        let need = |v: Option<Val>| v.ok_or_else(|| format!("{fun:?}: missing argument"));
        let one = |s: &mut Self, f: Un| Ok(s.un(f, a, a.k));
        let two = |s: &mut Self, f: Bin| -> Result<Val, String> { Ok(s.bin(f, a, need(b)?, a.k)) };
        let three = |s: &mut Self, f: Tri| -> Result<Val, String> {
            let (b, c) = (need(b)?, need(c)?);
            let n = a.n.max(b.n).max(c.n);
            let dst = s.alloc(n);
            let st = |v: Val| (v.n > 1) as u8;
            s.emit(Op::Tri { f, dst, a: a.slot, b: b.slot, c: c.slot, n, s: [st(a), st(b), st(c)] });
            Ok(Val { slot: dst, n, k: a.k })
        };
        match fun {
            M::Abs => one(self, Un::Abs),
            M::Min => two(self, Bin::Min),
            M::Max => two(self, Bin::Max),
            M::Clamp => three(self, Tri::Clamp),
            M::Saturate => one(self, Un::Saturate),
            M::Cos => one(self, Un::Cos),
            M::Cosh => one(self, Un::Cosh),
            M::Sin => one(self, Un::Sin),
            M::Sinh => one(self, Un::Sinh),
            M::Tan => one(self, Un::Tan),
            M::Tanh => one(self, Un::Tanh),
            M::Acos => one(self, Un::Acos),
            M::Asin => one(self, Un::Asin),
            M::Atan => one(self, Un::Atan),
            M::Atan2 => two(self, Bin::Atan2),
            M::Asinh => one(self, Un::Asinh),
            M::Acosh => one(self, Un::Acosh),
            M::Atanh => one(self, Un::Atanh),
            M::Radians => one(self, Un::Radians),
            M::Degrees => one(self, Un::Degrees),
            M::Ceil => one(self, Un::Ceil),
            M::Floor => one(self, Un::Floor),
            M::Round => one(self, Un::Round),
            M::Fract => one(self, Un::Fract),
            M::Trunc => one(self, Un::Trunc),
            M::Exp => one(self, Un::Exp),
            M::Exp2 => one(self, Un::Exp2),
            M::Log => one(self, Un::Log),
            M::Log2 => one(self, Un::Log2),
            M::Pow => two(self, Bin::Pow),
            M::Dot => Ok(self.reduce(Red::Dot, a, need(b)?, a.k)),
            M::Cross => {
                let b = need(b)?;
                let dst = self.alloc(3);
                self.emit(Op::Cross { dst, a: a.slot, b: b.slot });
                Ok(Val { slot: dst, n: 3, k: a.k })
            }
            M::Distance => Ok(self.reduce(Red::Distance, a, need(b)?, K::F)),
            M::Length => Ok(self.reduce(Red::Length, a, a, K::F)),
            M::Normalize => {
                let dst = self.alloc(a.n);
                self.emit(Op::Normalize { dst, a: a.slot, n: a.n });
                Ok(Val { slot: dst, n: a.n, k: a.k })
            }
            M::Sign => one(self, Un::Sign),
            M::Fma => three(self, Tri::Fma),
            M::Mix => three(self, Tri::Mix),
            M::Step => two(self, Bin::Step),
            M::SmoothStep => three(self, Tri::SmoothStep),
            M::Sqrt => one(self, Un::Sqrt),
            M::InverseSqrt => one(self, Un::InvSqrt),
            other => Err(format!("{other:?} isn't supported in scripts")),
        }
    }

    fn block(&mut self, cx: &mut FnCx, b: &naga::Block) -> Result<(), String> {
        for s in b.iter() {
            self.stmt(cx, s)?;
        }
        Ok(())
    }

    fn stmt(&mut self, cx: &mut FnCx, s: &naga::Statement) -> Result<(), String> {
        use naga::Statement as S;
        match s {
            S::Emit(r) => {
                for h in r.clone() {
                    if !self.is_pointer(cx, h) {
                        self.expr(cx, h)?;
                        for i in 0..cx.late_inits.len() {
                            let (e, slot, n) = cx.late_inits[i];
                            if e == h {
                                let v = self.val(cx, h)?;
                                self.emit(Op::Copy { dst: slot, src: v.slot, n });
                            }
                        }
                    }
                }
            }
            S::Block(b) => self.block(cx, b)?,
            S::If { condition, accept, reject } => {
                let c = self.val(cx, *condition)?;
                let skip = self.emit(Op::JumpIf { cond: c.slot, to: 0, when: false });
                self.block(cx, accept)?;
                if reject.is_empty() {
                    let here = self.here();
                    self.patch(skip, here);
                } else {
                    let over = self.emit(Op::Jump { to: 0 });
                    let here = self.here();
                    self.patch(skip, here);
                    self.block(cx, reject)?;
                    let here = self.here();
                    self.patch(over, here);
                }
            }
            S::Loop { body, continuing, break_if } => {
                let top = self.here();
                cx.loops.push(LoopCx::default());
                self.block(cx, body)?;
                let cont = self.here();
                self.block(cx, continuing)?;
                if let Some(b) = break_if {
                    let c = self.val(cx, *b)?;
                    let at = self.emit(Op::JumpIf { cond: c.slot, to: 0, when: true });
                    cx.loops.last_mut().unwrap().breaks.push(at);
                }
                self.emit(Op::Jump { to: top });
                let end = self.here();
                let l = cx.loops.pop().unwrap();
                for at in l.breaks {
                    self.patch(at, end);
                }
                for at in l.continues {
                    self.patch(at, cont);
                }
            }
            S::Break => {
                let at = self.emit(Op::Jump { to: 0 });
                cx.loops.last_mut().ok_or("`break` outside a loop")?.breaks.push(at);
            }
            S::Continue => {
                let at = self.emit(Op::Jump { to: 0 });
                cx.loops.last_mut().ok_or("`continue` outside a loop")?.continues.push(at);
            }
            S::Return { value } => {
                if let (Some(v), Some((slot, n, _))) = (value, cx.ret) {
                    let v = self.val(cx, *v)?;
                    self.emit(Op::Copy { dst: slot, src: v.slot, n });
                }
                let at = self.emit(Op::Jump { to: 0 });
                cx.returns.push(at);
            }
            S::Store { pointer, value } => {
                let p = self.ptr(cx, *pointer)?;
                let v = self.val(cx, *value)?;
                if p.dynamic.is_empty() {
                    self.emit(Op::Copy { dst: p.base, src: v.slot, n: p.n });
                } else {
                    let off = self.offset(&p);
                    self.emit(Op::Store { base: p.base, off, src: v.slot, n: p.n });
                }
            }
            S::Call { function, arguments, result } => {
                let sig = &self.sigs[function];
                let (builtin, params, ret) = (sig.builtin, sig.args.clone(), sig.ret);
                let args = arguments.iter().map(|a| self.val(cx, *a)).collect::<Result<Vec<_>, _>>()?;
                match builtin {
                    Some(Builtin::Rand) => {
                        let dst = self.alloc(1);
                        self.emit(Op::Rand { dst });
                        if let Some(r) = result {
                            cx.vals[r.index()] = Some(Val { slot: dst, n: 1, k: K::F });
                        }
                    }
                    Some(Builtin::Hit) => {
                        self.emit(Op::Hit { a: args[0].slot, b: args[1].slot });
                    }
                    Some(Builtin::Point) => {
                        self.emit(Op::Point { a: args[0].slot, b: args[1].slot });
                    }
                    None => {
                        for (a, (slot, n, _)) in args.iter().zip(&params) {
                            self.emit(Op::Copy { dst: *slot, src: a.slot, n: *n });
                        }
                        let at = self.emit(Op::Call { to: 0 });
                        self.calls.push((at, *function));
                        if let (Some(r), Some((slot, n, k))) = (result, ret) {
                            let dst = self.alloc(n);
                            self.emit(Op::Copy { dst, src: slot, n });
                            cx.vals[r.index()] = Some(Val { slot: dst, n, k });
                        }
                    }
                }
            }
            S::Switch { .. } => return Err("`switch` isn't supported in scripts yet; use if/else".into()),
            S::Kill => return Err("`discard` isn't available in scripts".into()),
            _ => return Err("that statement isn't available in scripts".into()),
        }
        Ok(())
    }
}

/// What a new script modulator starts with: a bouncing ball, documenting the format.
pub const NEW_SCRIPT: &str = include_str!("scripts/bounce.glsl");

/// The Kuramoto example's script.
#[cfg(test)]
pub const KURAMOTO: &str = include_str!("../examples/kuramoto/scripts/kuramoto.glsl");

#[cfg(test)]
mod tests {
    use super::{compile, range, Instance};
    use std::sync::Arc;

    fn run(src: &str) -> Instance {
        let code = compile(src).unwrap_or_else(|e| panic!("{e}"));
        let mut i = Instance::new(Arc::new(code));
        i.reset(1);
        i
    }

    #[test]
    fn counts_and_keeps_state() {
        let mut i = run("out float n;\nvoid update(float dt) { n += dt; }");
        for _ in 0..10 {
            i.update(0.5, &mut |_, _| {});
        }
        assert_eq!(i.output(0), 5.0);
        assert_eq!(i.error, None);
    }

    #[test]
    fn a_clone_can_still_call_functions() {
        // The app runs clones of instances; a derived clone lost the stack's room for calls.
        let i = run("out float n;\nfloat twice(float x) { return 2.0 * x; }\nvoid bump() { n = twice(n + 1.0); }\nvoid update(float dt) { bump(); }");
        let mut c = i.clone();
        c.update(0.001, &mut |_, _| {});
        assert_eq!(c.error, None);
        assert_eq!(c.output(0), 2.0);
    }

    #[test]
    fn edits_carry_matching_state() {
        let mut old = run("out float n;
float xs[2];
void update(float dt) { n += 1.0; xs[1] += 1.0; }");
        for _ in 0..5 {
            old.update(0.001, &mut |_, _| {});
        }
        // `n` keeps its value; `xs` changed size, so it starts over; `m` is new and initialised.
        let code = Arc::new(compile("out float n;
out float x1;
out float m;
float xs[3];
void init() { m = 3.0; }
void update(float dt) { n += 2.0; xs[1] += 1.0; x1 = xs[1]; }").unwrap());
        let mut new = Instance::new(code);
        new.reset(1);
        new.carry_from(&old);
        new.update(0.001, &mut |_, _| {});
        assert_eq!([new.output(0), new.output(1), new.output(2)], [7.0, 1.0, 3.0]);
    }

    #[test]
    fn arrays_loops_functions_vectors() {
        let src = "
out float sum;
out float len;
out float m;
out float picked;
uniform float which; // 0 .. 4 = 2
const int N = 5;
float xs[N];
float sq(float x) { return x * x; }
void init() {
    for (int i = 0; i < N; i++) { xs[i] = float(i); }
}
void update(float dt) {
    sum = 0.0;
    int i = 0;
    while (true) {
        if (i >= N) break;
        if (i == 1) { i++; continue; }
        sum += sq(xs[i]);
        i++;
    }
    vec2 v = vec2(3.0, 4.0);
    len = length(v) + dot(v.yx, vec2(1.0, 0.0)) * 0.0;
    m = mod(-1.0, 3.0) + float(7 / 2) * 10.0 + float(-7 % 3) * 100.0;
    picked = xs[int(which)];
}";
        let mut i = run(src);
        i.update(0.0, &mut |_, _| {});
        assert_eq!(i.output(0), 0.0 + 4.0 + 9.0 + 16.0);
        assert_eq!(i.output(1), 5.0);
        assert_eq!(i.output(2), 2.0 + 30.0 - 100.0, "GLSL mod floors, int / and % truncate");
        assert_eq!(i.output(3), 2.0, "uniform default from the comment");
        i.set_uniform(0, 4.0);
        i.update(0.0, &mut |_, _| {});
        assert_eq!(i.output(3), 4.0);
        i.set_uniform(0, 99.0);
        i.update(0.0, &mut |_, _| {});
        assert_eq!(i.output(3), 4.0, "indices are clamped");
    }

    #[test]
    fn hits_points_rand_and_time() {
        let src = "
out float t;
float phase;
void update(float dt) {
    phase += dt;
    if (phase >= 1.0) { phase -= 1.0; hit(0.25, rand()); }
    t = iBeat;
}
void plot() { point(phase, -phase); point(1.0, 1.0); }";
        let mut a = run(src);
        let mut hits = Vec::new();
        for _ in 0..8 {
            a.set_time(0.0, 3.5, 120.0);
            a.update(0.25, &mut |p, v| hits.push((p, v)));
        }
        assert_eq!(hits.len(), 2);
        assert!(hits.iter().all(|h| h.0 == 0.25 && (0.0..1.0).contains(&h.1)));
        assert_ne!(hits[0].1, hits[1].1);
        assert_eq!(a.output(0), 3.5);
        let mut pts = [[0.0; 2]; 4];
        a.update(0.25, &mut |_, _| {});
        assert_eq!(a.plot(&mut pts), 2);
        assert_eq!(pts[0], [0.25, -0.25]);
        // Same seed, same randomness.
        let mut b = run(src);
        let mut again = Vec::new();
        for _ in 0..8 {
            b.update(0.25, &mut |p, v| again.push((p, v)));
        }
        assert_eq!(hits, again);
    }

    #[test]
    fn errors_point_at_the_line_and_runaway_loops_stop() {
        let e = compile("out float x;\nvoid update(float dt) {\n  x = undefined_thing;\n}").unwrap_err();
        assert!(e.contains("line 3"), "{e}");
        assert!(compile("void init() {}").unwrap_err().contains("update"));
        assert!(compile("uniform vec2 p;\nvoid update(float dt) {}").unwrap_err().contains("floats"));
        // Recursion: GLSL can't even name a function inside its own body.
        assert!(compile("float f(float x) { return f(x); }\nvoid update(float dt) { f(dt); }").is_err());
        let mut i = run("out float x;\nvoid update(float dt) { while (true) { x += 1.0; } }");
        i.update(0.0, &mut |_, _| {});
        assert!(i.error.is_some());
        i.reset(1);
        assert!(i.error.is_none());
    }

    #[test]
    fn declarations() {
        assert_eq!(range(" 0..4 = 1.5 coupling"), (0.0, 4.0, 1.5));
        assert_eq!(range(" -1..1"), (-1.0, 1.0, -1.0));
        assert_eq!(range(""), (0.0, 1.0, 0.0));
        assert_eq!(range("0.5..2 =3"), (0.5, 2.0, 2.0));
        let c = compile("uniform float a, b; // 1..3 = 2\nout float x, y;\nvoid update(float dt) { x = a; y = b; }").unwrap();
        assert_eq!(c.uniforms.len(), 2);
        assert_eq!(c.outputs, vec!["x".to_string(), "y".to_string()]);
        let mut i = Instance::new(Arc::new(c));
        i.reset(0);
        i.update(0.0, &mut |_, _| {});
        assert_eq!((i.output(0), i.output(1)), (2.0, 2.0));
        let _ = i.global(0);
    }

    #[test]
    fn the_templates_run() {
        let mut ball = run(super::NEW_SCRIPT);
        let mut hits = Vec::new();
        for _ in 0..3000 {
            ball.update(0.001, &mut |p, v| hits.push((p, v)));
        }
        assert_eq!(ball.error, None);
        assert!(hits.len() >= 3, "the ball bounces: {hits:?}");
        assert!(hits[0].1 > hits[1].1, "and loses energy");
    }

    #[test]
    fn kuramoto_syncs_with_coupling() {
        let code = Arc::new(compile(super::KURAMOTO).unwrap_or_else(|e| panic!("{e}")));
        let sync = code.outputs.iter().position(|o| o == "sync").unwrap();
        let coupling = code.uniforms.iter().position(|u| u.name == "coupling").unwrap();
        // Mean sync over the second half of 20 s, and the number of hits.
        let settle = |k: f32| {
            let mut i = Instance::new(code.clone());
            i.reset(42);
            i.set_uniform(coupling, k);
            let (mut hits, mut sum) = (0, 0.0);
            for t in 0..20_000 {
                i.set_time(t as f64 / 1000.0, t as f64 / 500.0, 120.0);
                i.update(0.001, &mut |_, _| hits += 1);
                if t >= 10_000 {
                    sum += i.output(sync);
                }
            }
            assert_eq!(i.error, None);
            (sum / 10_000.0, hits)
        };
        let (loose, hits) = settle(0.0);
        let (locked, _) = settle(code.uniforms[coupling].max);
        // 8 oscillators at about 2 Hz for 20 s.
        assert!((250..400).contains(&hits), "oscillators fire: {hits}");
        assert!(locked > 0.95, "strong coupling syncs: {locked}");
        assert!(loose < 0.6, "no coupling stays loose: {loose}");
    }
}
