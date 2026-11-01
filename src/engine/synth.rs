//! A native polyphonic subtractive synth: two band-limited oscillators, a resonant
//! state-variable lowpass with its own envelope, an amp envelope, pitch bend and mod wheel.
//! Parameters are normalised 0..1 (so controls, MIDI and modulators drive them directly).

use super::{Ctx, ParamDesc, Processor};

const VOICES: usize = 8;

pub const PARAMS: &[ParamDesc] = &[
    ParamDesc { name: "wave 1", default: 0.0, display: fmt_wave },
    ParamDesc { name: "wave 2", default: 0.34, display: fmt_wave },
    ParamDesc { name: "detune", default: 0.52, display: fmt_detune },
    ParamDesc { name: "mix", default: 0.5, display: fmt_pct },
    ParamDesc { name: "cutoff", default: 0.55, display: fmt_cutoff },
    ParamDesc { name: "reso", default: 0.25, display: fmt_pct },
    ParamDesc { name: "env amt", default: 0.65, display: fmt_bipolar },
    ParamDesc { name: "attack", default: 0.1, display: fmt_time },
    ParamDesc { name: "decay", default: 0.6, display: fmt_time },
    ParamDesc { name: "sustain", default: 0.6, display: fmt_pct },
    ParamDesc { name: "release", default: 0.6, display: fmt_time },
    ParamDesc { name: "flt decay", default: 0.55, display: fmt_time },
    ParamDesc { name: "level", default: 0.6, display: fmt_pct },
];

const WAVE1: usize = 0;
const WAVE2: usize = 1;
const DETUNE: usize = 2;
const MIX: usize = 3;
const CUTOFF: usize = 4;
const RESO: usize = 5;
const ENV_AMT: usize = 6;
const ATTACK: usize = 7;
const DECAY: usize = 8;
const SUSTAIN: usize = 9;
const RELEASE: usize = 10;
const FLT_DECAY: usize = 11;
const LEVEL: usize = 12;

fn fmt_wave(v: f32) -> String {
    ["sine", "tri", "saw", "square"][wave(v)].into()
}
fn fmt_detune(v: f32) -> String {
    format!("{:+.1} st", detune(v))
}
pub fn fmt_pct(v: f32) -> String {
    format!("{:.0}%", v * 100.0)
}
fn fmt_bipolar(v: f32) -> String {
    format!("{:+.0}%", (v * 2.0 - 1.0) * 100.0)
}
fn fmt_cutoff(v: f32) -> String {
    let hz = cutoff_hz(v);
    if hz >= 1000.0 { format!("{:.1}k", hz / 1000.0) } else { format!("{hz:.0} Hz") }
}
pub fn fmt_time(v: f32) -> String {
    let s = env_time(v);
    if s >= 1.0 { format!("{s:.2} s") } else { format!("{:.0} ms", s * 1000.0) }
}

fn wave(v: f32) -> usize {
    ((v * 4.0) as usize).min(3)
}
fn detune(v: f32) -> f32 {
    (v * 2.0 - 1.0) * 12.0
}
pub fn cutoff_hz(v: f32) -> f32 {
    20.0 * 1000f32.powf(v.clamp(0.0, 1.0))
}
/// 1 ms to 8 s, exponential.
pub fn env_time(v: f32) -> f32 {
    0.001 * 8000f32.powf(v.clamp(0.0, 1.0))
}

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    Off,
    Attack,
    Decay,
    Sustain,
    Release,
}

#[derive(Clone, Copy)]
struct Env {
    stage: Stage,
    level: f32,
}

impl Env {
    const OFF: Env = Env { stage: Stage::Off, level: 0.0 };

    /// One sample; times in seconds.
    fn next(&mut self, a: f32, d: f32, s: f32, r: f32, dt: f32) -> f32 {
        match self.stage {
            Stage::Off => {}
            Stage::Attack => {
                self.level += dt / a.max(1e-4);
                if self.level >= 1.0 {
                    self.level = 1.0;
                    self.stage = Stage::Decay;
                }
            }
            Stage::Decay => {
                // Exponential approach, ~99% of the way in `d` seconds.
                self.level = s + (self.level - s) * (-4.6 * dt / d.max(1e-4)).exp();
                if (self.level - s).abs() < 1e-4 {
                    self.stage = Stage::Sustain;
                }
            }
            Stage::Sustain => self.level = s,
            Stage::Release => {
                self.level *= (-4.6 * dt / r.max(1e-4)).exp();
                if self.level < 1e-4 {
                    *self = Env::OFF;
                }
            }
        }
        self.level
    }
}

#[derive(Clone, Copy)]
struct Voice {
    note: u8,
    velocity: f32,
    phase: [f32; 2],
    amp: Env,
    flt: Env,
    // SVF state per channel.
    ic1: [f32; 2],
    ic2: [f32; 2],
    age: u64,
    held: bool,
}

impl Voice {
    const IDLE: Voice = Voice {
        note: 0,
        velocity: 0.0,
        phase: [0.0; 2],
        amp: Env::OFF,
        flt: Env::OFF,
        ic1: [0.0; 2],
        ic2: [0.0; 2],
        age: 0,
        held: false,
    };
}

pub struct Synth {
    params: [f32; 13],
    voices: [Voice; VOICES],
    counter: u64,
    bend: f32,
    modwheel: f32,
    sustain_pedal: bool,
    /// Smoothed cutoff (normalised), so knob moves and modulation don't zipper.
    cutoff: f32,
}

impl Default for Synth {
    fn default() -> Self {
        let mut params = [0.0; 13];
        for (p, d) in params.iter_mut().zip(PARAMS) {
            *p = d.default;
        }
        Self {
            params,
            voices: [Voice::IDLE; VOICES],
            counter: 0,
            bend: 0.0,
            modwheel: 0.0,
            sustain_pedal: false,
            cutoff: params[CUTOFF],
        }
    }
}

/// PolyBLEP residual for band-limiting discontinuities.
fn blep(t: f32, dt: f32) -> f32 {
    if t < dt {
        let t = t / dt;
        t + t - t * t - 1.0
    } else if t > 1.0 - dt {
        let t = (t - 1.0) / dt;
        t * t + t + t + 1.0
    } else {
        0.0
    }
}

fn osc(shape: usize, phase: f32, dt: f32) -> f32 {
    match shape {
        0 => (phase * std::f32::consts::TAU).sin(),
        1 => 1.0 - 4.0 * (phase - 0.5).abs(),
        2 => 2.0 * phase - 1.0 - blep(phase, dt),
        _ => {
            let sq = if phase < 0.5 { 1.0 } else { -1.0 };
            sq + blep(phase, dt) - blep((phase + 0.5).fract(), dt)
        }
    }
}

impl Synth {
    fn note_on(&mut self, note: u8, velocity: u8) {
        self.counter += 1;
        // Reuse a voice on the same note, else a free one, else the oldest.
        let i = self
            .voices
            .iter()
            .position(|v| v.amp.stage != Stage::Off && v.note == note)
            .or_else(|| self.voices.iter().position(|v| v.amp.stage == Stage::Off))
            .unwrap_or_else(|| {
                (0..VOICES).min_by_key(|i| self.voices[*i].age).unwrap_or(0)
            });
        let v = &mut self.voices[i];
        let fresh = v.amp.stage == Stage::Off;
        *v = Voice {
            note,
            velocity: velocity as f32 / 127.0,
            age: self.counter,
            held: true,
            amp: Env { stage: Stage::Attack, level: if fresh { 0.0 } else { v.amp.level } },
            flt: Env { stage: Stage::Attack, level: 0.0 },
            ..*v
        };
    }

    fn note_off(&mut self, note: u8) {
        for v in &mut self.voices {
            if v.note == note && v.held {
                v.held = false;
                if !self.sustain_pedal && v.amp.stage != Stage::Off {
                    v.amp.stage = Stage::Release;
                    v.flt.stage = Stage::Release;
                }
            }
        }
    }
}

impl Processor for Synth {
    fn set_param(&mut self, index: u32, value: f32) {
        if let Some(p) = self.params.get_mut(index as usize) {
            *p = value.clamp(0.0, 1.0);
        }
    }

    fn midi(&mut self, msg: [u8; 3], _offset: usize) {
        match (msg[0] & 0xf0, msg[1], msg[2]) {
            (0x90, n, v) if v > 0 => self.note_on(n, v),
            (0x80, n, _) | (0x90, n, _) => self.note_off(n),
            (0xe0, lo, hi) => self.bend = ((hi as u16) << 7 | lo as u16) as f32 / 8192.0 - 1.0,
            (0xb0, 1, v) => self.modwheel = v as f32 / 127.0,
            (0xb0, 64, v) => {
                self.sustain_pedal = v >= 64;
                if !self.sustain_pedal {
                    for v in &mut self.voices {
                        if !v.held && v.amp.stage != Stage::Off {
                            v.amp.stage = Stage::Release;
                            v.flt.stage = Stage::Release;
                        }
                    }
                }
            }
            (0xb0, 123, _) => {
                for v in &mut self.voices {
                    v.held = false;
                    if v.amp.stage != Stage::Off {
                        v.amp.stage = Stage::Release;
                    }
                }
            }
            _ => {}
        }
    }

    fn process(&mut self, ctx: &Ctx, _: [&[f32]; 2], out: [&mut [f32]; 2]) {
        let p = self.params;
        let sr = ctx.sample_rate;
        let dt = 1.0 / sr;
        let (a, d, s, r) = (env_time(p[ATTACK]), env_time(p[DECAY]), p[SUSTAIN], env_time(p[RELEASE]));
        let flt_decay = env_time(p[FLT_DECAY]);
        let (w1, w2) = (wave(p[WAVE1]), wave(p[WAVE2]));
        let ratio2 = 2f32.powf(detune(p[DETUNE]) / 12.0);
        let mix = p[MIX];
        let env_amt = p[ENV_AMT] * 2.0 - 1.0;
        let k = 2.0 - 2.0 * (p[RESO] * 0.97);
        let level = p[LEVEL] * p[LEVEL] * 0.5;
        let bend = 2f32.powf(self.bend * 2.0 / 12.0);
        // Per-block cutoff smoothing (one pole, ~10 ms).
        let smooth = 1.0 - (-(ctx.frames as f32) / (0.01 * sr)).exp();
        self.cutoff += (p[CUTOFF] - self.cutoff) * smooth;
        let base_cut = (self.cutoff + self.modwheel * 0.3).clamp(0.0, 1.0);
        let [l, rr] = out;
        for v in self.voices.iter_mut().filter(|v| v.amp.stage != Stage::Off) {
            let freq = 440.0 * 2f32.powf((v.note as f32 - 69.0) / 12.0) * bend;
            let inc = [freq * dt, freq * ratio2 * dt];
            for i in 0..ctx.frames {
                let amp = v.amp.next(a, d, s, r, dt);
                let fenv = v.flt.next(0.002, flt_decay, 0.0, flt_decay, dt);
                if v.amp.stage == Stage::Off {
                    break;
                }
                let o1 = osc(w1, v.phase[0], inc[0]);
                let o2 = osc(w2, v.phase[1], inc[1]);
                v.phase[0] = (v.phase[0] + inc[0]).fract();
                v.phase[1] = (v.phase[1] + inc[1]).fract();
                let x = o1 * (1.0 - mix) + o2 * mix;
                let cut = cutoff_hz((base_cut + env_amt * fenv * 0.6).clamp(0.0, 1.0)).min(sr * 0.45);
                let g = (std::f32::consts::PI * cut / sr).tan();
                let gain = amp * (0.4 + 0.6 * v.velocity) * level;
                // Topology-preserving SVF lowpass (Simper); both channels share it, with the
                // second oscillator panned slightly for width.
                for (c, buf) in [&mut *l, &mut *rr].into_iter().enumerate() {
                    let input = if c == 0 { x + 0.05 * o2 } else { x - 0.05 * o2 };
                    let v3 = input - v.ic2[c];
                    let v1 = (v.ic1[c] + g * v3) / (1.0 + g * (g + k));
                    let v2 = v.ic2[c] + g * v1;
                    v.ic1[c] = 2.0 * v1 - v.ic1[c];
                    v.ic2[c] = 2.0 * v2 - v.ic2[c];
                    buf[i] += v2 * gain;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(s: &mut Synth, frames: usize) -> Vec<f32> {
        let mut l = vec![0.0; frames];
        let mut r = vec![0.0; frames];
        let ctx = Ctx { sample_rate: 48_000.0, frames, ..Default::default() };
        s.process(&ctx, [&[], &[]], [&mut l, &mut r]);
        l
    }

    #[test]
    fn notes_sound_and_release() {
        let mut s = Synth::default();
        assert!(render(&mut s, 256).iter().all(|x| *x == 0.0), "silent with no notes");
        s.midi([0x90, 57, 100], 0);
        let on = render(&mut s, 4096);
        let peak = on.iter().fold(0f32, |m, x| m.max(x.abs()));
        assert!(peak > 0.05 && peak < 1.0, "peak {peak}");
        s.midi([0x80, 57, 0], 0);
        for _ in 0..200 {
            render(&mut s, 512);
        }
        assert!(render(&mut s, 512).iter().all(|x| x.abs() < 1e-3), "released to silence");
        assert!(s.voices.iter().all(|v| v.amp.stage == Stage::Off));
    }

    #[test]
    fn voices_are_stolen_not_dropped() {
        let mut s = Synth::default();
        for n in 40..52 {
            s.midi([0x90, n, 100], 0);
        }
        assert_eq!(s.voices.iter().filter(|v| v.amp.stage != Stage::Off).count(), VOICES);
        assert!(s.voices.iter().any(|v| v.note == 51), "newest note plays");
    }

    #[test]
    fn param_scales() {
        assert!((cutoff_hz(0.0) - 20.0).abs() < 1e-3);
        assert!((cutoff_hz(1.0) - 20_000.0).abs() < 1.0);
        assert!((env_time(0.0) - 0.001).abs() < 1e-6);
        assert_eq!(fmt_wave(0.6), "saw");
    }
}
