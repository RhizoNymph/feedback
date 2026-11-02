//! Native effects. Every parameter is normalised 0..1. Buffers are allocated when the effect
//! is created (on the UI thread), never while processing.

use super::synth::{cutoff_hz, fmt_pct};
use super::{Ctx, ParamDesc, Processor};

/// One-pole smoothing towards a target, per block.
fn smooth(current: &mut f32, target: f32, frames: usize, sr: f32) {
    *current += (target - *current) * (1.0 - (-(frames as f32) / (0.015 * sr)).exp());
}

fn fmt_cutoff(v: f32) -> String {
    let hz = cutoff_hz(v);
    if hz >= 1000.0 { format!("{:.1}k", hz / 1000.0) } else { format!("{hz:.0} Hz") }
}

// --- Filter --------------------------------------------------------------------------

pub const FILTER_PARAMS: &[ParamDesc] = &[
    ParamDesc { name: "mode", default: 0.0, display: |v| ["low", "band", "high"][filter_mode(v)].into() },
    ParamDesc { name: "cutoff", default: 0.6, display: fmt_cutoff },
    ParamDesc { name: "reso", default: 0.3, display: fmt_pct },
    ParamDesc { name: "mix", default: 1.0, display: fmt_pct },
];

fn filter_mode(v: f32) -> usize {
    ((v * 3.0) as usize).min(2)
}

pub struct Filter {
    p: [f32; 4],
    cutoff: f32,
    ic1: [f32; 2],
    ic2: [f32; 2],
}

impl Default for Filter {
    fn default() -> Self {
        let mut p = [0.0; 4];
        for (x, d) in p.iter_mut().zip(FILTER_PARAMS) {
            *x = d.default;
        }
        Self { cutoff: p[1], p, ic1: [0.0; 2], ic2: [0.0; 2] }
    }
}

impl Processor for Filter {
    fn set_param(&mut self, index: u32, value: f32) {
        if let Some(p) = self.p.get_mut(index as usize) {
            *p = value.clamp(0.0, 1.0);
        }
    }

    fn process(&mut self, ctx: &Ctx, input: [&[f32]; 2], out: [&mut [f32]; 2]) {
        let sr = ctx.sample_rate;
        smooth(&mut self.cutoff, self.p[1], ctx.frames, sr);
        let g = (std::f32::consts::PI * cutoff_hz(self.cutoff).min(sr * 0.45) / sr).tan();
        let k = 2.0 - 2.0 * (self.p[2] * 0.97);
        let (mode, mix) = (filter_mode(self.p[0]), self.p[3]);
        for (c, o) in out.into_iter().enumerate() {
            for i in 0..ctx.frames {
                let x = input[c].get(i).copied().unwrap_or(0.0);
                let v3 = x - self.ic2[c];
                let v1 = (self.ic1[c] + g * v3) / (1.0 + g * (g + k));
                let v2 = self.ic2[c] + g * v1;
                self.ic1[c] = 2.0 * v1 - self.ic1[c];
                self.ic2[c] = 2.0 * v2 - self.ic2[c];
                let y = match mode {
                    0 => v2,
                    1 => v1,
                    _ => x - k * v1 - v2,
                };
                o[i] = x + (y - x) * mix;
            }
        }
    }
}

// --- Delay ---------------------------------------------------------------------------

/// Delay times in beats, picked by the "time" parameter.
const DELAY_BEATS: [f32; 8] = [0.125, 0.25, 0.375, 0.5, 0.75, 1.0, 1.5, 2.0];

pub const DELAY_PARAMS: &[ParamDesc] = &[
    ParamDesc { name: "time", default: 0.45, display: |v| crate::modulation::beats_label(delay_beats(v), 4) },
    ParamDesc { name: "feedback", default: 0.45, display: fmt_pct },
    ParamDesc { name: "ping-pong", default: 1.0, display: |v| if v >= 0.5 { "on".into() } else { "off".into() } },
    ParamDesc { name: "mix", default: 0.35, display: fmt_pct },
];

fn delay_beats(v: f32) -> f32 {
    DELAY_BEATS[((v * DELAY_BEATS.len() as f32) as usize).min(DELAY_BEATS.len() - 1)]
}

/// Tempo-synced stereo delay (up to 4 s).
pub struct Delay {
    p: [f32; 4],
    buf: [Vec<f32>; 2],
    pos: usize,
    /// Current delay in samples, glided so tempo or time changes don't click.
    time: f32,
}

impl Delay {
    pub fn new(sample_rate: f32) -> Self {
        let len = (sample_rate * 4.0) as usize + 1;
        let mut p = [0.0; 4];
        for (x, d) in p.iter_mut().zip(DELAY_PARAMS) {
            *x = d.default;
        }
        Self { p, buf: [vec![0.0; len], vec![0.0; len]], pos: 0, time: 0.0 }
    }
}

impl Processor for Delay {
    fn set_param(&mut self, index: u32, value: f32) {
        if let Some(p) = self.p.get_mut(index as usize) {
            *p = value.clamp(0.0, 1.0);
        }
    }

    fn process(&mut self, ctx: &Ctx, input: [&[f32]; 2], out: [&mut [f32]; 2]) {
        let len = self.buf[0].len();
        let bpm = if ctx.bpm > 0.0 { ctx.bpm as f32 } else { 120.0 };
        let target = (delay_beats(self.p[0]) * 60.0 / bpm * ctx.sample_rate).clamp(1.0, (len - 2) as f32);
        if self.time == 0.0 {
            self.time = target;
        }
        let (fb, ping, mix) = (self.p[1] * 0.95, self.p[2] >= 0.5, self.p[3]);
        let [l, r] = out;
        for i in 0..ctx.frames {
            self.time += (target - self.time) * 0.0005;
            let read = (self.pos as f32 - self.time).rem_euclid(len as f32);
            // In f32 a tiny negative position wraps to exactly `len`: wrap the index too.
            let (a, frac) = ((read as usize) % len, read.fract());
            let tap = |b: &Vec<f32>| b[a] + (b[(a + 1) % len] - b[a]) * frac;
            let (dl, dr) = (tap(&self.buf[0]), tap(&self.buf[1]));
            let (xl, xr) = (input[0].get(i).copied().unwrap_or(0.0), input[1].get(i).copied().unwrap_or(0.0));
            if ping {
                // Input enters on the left; each repeat swaps sides.
                self.buf[0][self.pos] = (xl + xr) * 0.5 + dr * fb;
                self.buf[1][self.pos] = dl * fb;
            } else {
                self.buf[0][self.pos] = xl + dl * fb;
                self.buf[1][self.pos] = xr + dr * fb;
            }
            l[i] = xl * (1.0 - mix) + dl * mix;
            r[i] = xr * (1.0 - mix) + dr * mix;
            self.pos = (self.pos + 1) % len;
        }
    }
}

// --- Reverb (Freeverb-style) ---------------------------------------------------------

pub const REVERB_PARAMS: &[ParamDesc] = &[
    ParamDesc { name: "size", default: 0.7, display: fmt_pct },
    ParamDesc { name: "damp", default: 0.4, display: fmt_pct },
    ParamDesc { name: "width", default: 1.0, display: fmt_pct },
    ParamDesc { name: "mix", default: 0.3, display: fmt_pct },
];

const COMBS: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
const ALLPASSES: [usize; 4] = [556, 441, 341, 225];
const SPREAD: usize = 23;

struct Comb {
    buf: Vec<f32>,
    pos: usize,
    store: f32,
}

struct Allpass {
    buf: Vec<f32>,
    pos: usize,
}

pub struct Reverb {
    p: [f32; 4],
    combs: [Vec<Comb>; 2],
    allpasses: [Vec<Allpass>; 2],
}

impl Reverb {
    pub fn new(sample_rate: f32) -> Self {
        // Freeverb's tunings are for 44.1 kHz.
        let scale = sample_rate / 44_100.0;
        let len = |n: usize, side: usize| (((n + side * SPREAD) as f32 * scale) as usize).max(1);
        let mut p = [0.0; 4];
        for (x, d) in p.iter_mut().zip(REVERB_PARAMS) {
            *x = d.default;
        }
        let side = |s: usize| -> (Vec<Comb>, Vec<Allpass>) {
            (
                COMBS.iter().map(|n| Comb { buf: vec![0.0; len(*n, s)], pos: 0, store: 0.0 }).collect(),
                ALLPASSES.iter().map(|n| Allpass { buf: vec![0.0; len(*n, s)], pos: 0 }).collect(),
            )
        };
        let (cl, al) = side(0);
        let (cr, ar) = side(1);
        Self { p, combs: [cl, cr], allpasses: [al, ar] }
    }
}

impl Processor for Reverb {
    fn set_param(&mut self, index: u32, value: f32) {
        if let Some(p) = self.p.get_mut(index as usize) {
            *p = value.clamp(0.0, 1.0);
        }
    }

    fn process(&mut self, ctx: &Ctx, input: [&[f32]; 2], out: [&mut [f32]; 2]) {
        let feedback = 0.7 + self.p[0] * 0.28;
        let damp = self.p[1] * 0.4;
        let (width, mix) = (self.p[2], self.p[3]);
        let [l, r] = out;
        for i in 0..ctx.frames {
            let (xl, xr) = (input[0].get(i).copied().unwrap_or(0.0), input[1].get(i).copied().unwrap_or(0.0));
            let x = (xl + xr) * 0.015;
            let mut wet = [0.0f32; 2];
            for side in 0..2 {
                for c in &mut self.combs[side] {
                    let y = c.buf[c.pos];
                    c.store = y * (1.0 - damp) + c.store * damp;
                    c.buf[c.pos] = x + c.store * feedback;
                    c.pos = (c.pos + 1) % c.buf.len();
                    wet[side] += y;
                }
                for a in &mut self.allpasses[side] {
                    let b = a.buf[a.pos];
                    a.buf[a.pos] = wet[side] + b * 0.5;
                    a.pos = (a.pos + 1) % a.buf.len();
                    wet[side] = b - wet[side];
                }
            }
            let w1 = width * 0.5 + 0.5;
            let w2 = (1.0 - width) * 0.5;
            let (wl, wr) = (wet[0] * w1 + wet[1] * w2, wet[1] * w1 + wet[0] * w2);
            l[i] = xl * (1.0 - mix) + wl * mix * 3.0;
            r[i] = xr * (1.0 - mix) + wr * mix * 3.0;
        }
    }
}

// --- Drive ---------------------------------------------------------------------------

pub const DRIVE_PARAMS: &[ParamDesc] = &[
    ParamDesc { name: "drive", default: 0.4, display: |v| format!("{:.0} dB", v * 36.0) },
    ParamDesc { name: "tone", default: 0.7, display: fmt_cutoff },
    ParamDesc { name: "mix", default: 1.0, display: fmt_pct },
];

pub struct Drive {
    p: [f32; 3],
    lp: [f32; 2],
}

impl Default for Drive {
    fn default() -> Self {
        Self { p: [0.4, 0.7, 1.0], lp: [0.0; 2] }
    }
}

impl Processor for Drive {
    fn set_param(&mut self, index: u32, value: f32) {
        if let Some(p) = self.p.get_mut(index as usize) {
            *p = value.clamp(0.0, 1.0);
        }
    }

    fn process(&mut self, ctx: &Ctx, input: [&[f32]; 2], out: [&mut [f32]; 2]) {
        let gain = 10f32.powf(self.p[0] * 36.0 / 20.0);
        let a = (-std::f32::consts::TAU * cutoff_hz(self.p[1]) / ctx.sample_rate).exp();
        let mix = self.p[2];
        for (c, o) in out.into_iter().enumerate() {
            for i in 0..ctx.frames {
                let x = input[c].get(i).copied().unwrap_or(0.0);
                let y = (x * gain).tanh() / gain.sqrt().max(1.0);
                self.lp[c] = y + (self.lp[c] - y) * a;
                o[i] = x + (self.lp[c] - x) * mix;
            }
        }
    }
}

// --- Gain / pan ----------------------------------------------------------------------

pub const GAIN_PARAMS: &[ParamDesc] = &[
    ParamDesc { name: "gain", default: 0.75, display: |v| format!("{:+.1} dB", gain_db(v)) },
    ParamDesc { name: "pan", default: 0.5, display: |v| format!("{:+.0}", (v * 2.0 - 1.0) * 100.0) },
];

fn gain_db(v: f32) -> f32 {
    // 0 -> -inf (shown as -48), 0.75 -> 0 dB, 1 -> +12 dB.
    if v <= 0.0 { -48.0 } else { (v - 0.75) * 48.0 }
}

pub struct Gain {
    p: [f32; 2],
    g: [f32; 2],
}

impl Default for Gain {
    fn default() -> Self {
        Self { p: [0.75, 0.5], g: [0.707; 2] }
    }
}

impl Processor for Gain {
    fn set_param(&mut self, index: u32, value: f32) {
        if let Some(p) = self.p.get_mut(index as usize) {
            *p = value.clamp(0.0, 1.0);
        }
    }

    fn process(&mut self, ctx: &Ctx, input: [&[f32]; 2], out: [&mut [f32]; 2]) {
        let g = if self.p[0] <= 0.0 { 0.0 } else { 10f32.powf(gain_db(self.p[0]) / 20.0) };
        let pan = self.p[1] * std::f32::consts::FRAC_PI_2;
        let target = [g * pan.cos() * std::f32::consts::SQRT_2, g * pan.sin() * std::f32::consts::SQRT_2];
        for (c, o) in out.into_iter().enumerate() {
            let step = (target[c] - self.g[c]) / ctx.frames.max(1) as f32;
            for i in 0..ctx.frames {
                self.g[c] += step;
                o[i] = input[c].get(i).copied().unwrap_or(0.0) * self.g[c];
            }
            self.g[c] = target[c];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(p: &mut dyn Processor, input: &[f32]) -> Vec<f32> {
        let mut l = vec![0.0; input.len()];
        let mut r = vec![0.0; input.len()];
        let ctx = Ctx { sample_rate: 48_000.0, frames: input.len(), bpm: 120.0, ..Default::default() };
        p.process(&ctx, [input, input], [&mut l, &mut r]);
        l
    }

    #[test]
    fn delay_read_position_never_runs_off_the_end() {
        // Reading a hair behind the write position wraps, in f32, to exactly the length.
        let mut d = Delay::new(48_000.0);
        d.pos = 24_000;
        d.time = 24_000.004;
        d.p[0] = 0.7; // one beat at 120 BPM: 24000 samples, so the glide barely moves
        let input = vec![0.5; 64];
        let out = run(&mut d, &input);
        assert!(out.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn lowpass_cuts_highs() {
        let mut f = Filter::default();
        f.set_param(1, 0.2); // ~80 Hz
        let hiss: Vec<f32> = (0..4096).map(|i| if i % 2 == 0 { 0.5 } else { -0.5 }).collect();
        for _ in 0..20 {
            run(&mut f, &hiss);
        }
        let y = run(&mut f, &hiss);
        assert!(y.iter().all(|s| s.abs() < 0.01), "nyquist tone passed: {}", y[100]);
    }

    #[test]
    fn delay_repeats_after_its_synced_time() {
        let mut d = Delay::new(48_000.0);
        d.set_param(0, 0.4); // 1/8 note = 0.25 s at 120 BPM = 12000 samples
        d.set_param(2, 0.0);
        d.set_param(3, 1.0);
        let mut impulse = vec![0.0; 24_000];
        impulse[0] = 1.0;
        let y = run(&mut d, &impulse);
        let peak = y.iter().enumerate().max_by(|a, b| a.1.abs().total_cmp(&b.1.abs())).unwrap().0;
        assert!((peak as i32 - 12_000).abs() <= 2, "echo at {peak}");
    }

    #[test]
    fn reverb_and_drive_stay_bounded() {
        let mut rv = Reverb::new(48_000.0);
        let mut dr = Drive::default();
        dr.set_param(0, 1.0);
        let noise: Vec<f32> = (0..48_000).map(|i| ((i * 7919) % 200) as f32 / 100.0 - 1.0).collect();
        let y = run(&mut rv, &noise);
        assert!(y.iter().all(|s| s.is_finite() && s.abs() < 4.0));
        let y = run(&mut dr, &noise);
        assert!(y.iter().all(|s| s.abs() <= 1.0));
    }

    #[test]
    fn gain_unity_at_default() {
        let mut g = Gain::default();
        run(&mut g, &[0.5; 64]);
        let y = run(&mut g, &[0.5; 64]);
        assert!((y[10] - 0.5).abs() < 1e-3, "{}", y[10]);
    }
}
