//! MIDI mappings: what a hardware control drives, and the logic that turns incoming messages
//! into actions (relative encoders, 14-bit CCs, notes, takeover, fineness) and current state
//! back into LED/ring feedback. Pure logic; the device layer lives in `midi.rs`.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::graph::{ControlKind, Graph, NodeId, ParamId};

/// A parsed channel message (channel is 0-based).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Message {
    NoteOn { channel: u8, note: u8, velocity: u8 },
    NoteOff { channel: u8, note: u8 },
    Cc { channel: u8, cc: u8, value: u8 },
    /// 0..16383, centre 8192.
    PitchBend { channel: u8, value: u16 },
}

impl Message {
    pub fn parse(bytes: &[u8]) -> Option<Message> {
        let status = *bytes.first()?;
        let channel = status & 0x0f;
        let d1 = bytes.get(1).copied().unwrap_or(0) & 0x7f;
        let d2 = bytes.get(2).copied().unwrap_or(0) & 0x7f;
        Some(match status & 0xf0 {
            0x90 if d2 > 0 => Message::NoteOn { channel, note: d1, velocity: d2 },
            0x90 | 0x80 => Message::NoteOff { channel, note: d1 },
            0xb0 => Message::Cc { channel, cc: d1, value: d2 },
            0xe0 => Message::PitchBend { channel, value: (d2 as u16) << 7 | d1 as u16 },
            _ => return None,
        })
    }

    pub fn channel(&self) -> u8 {
        match *self {
            Message::NoteOn { channel, .. }
            | Message::NoteOff { channel, .. }
            | Message::Cc { channel, .. }
            | Message::PitchBend { channel, .. } => channel,
        }
    }

    /// The raw bytes (for recording into takes).
    pub fn to_bytes(&self) -> [u8; 3] {
        match *self {
            Message::NoteOn { channel, note, velocity } => [0x90 | channel, note, velocity],
            Message::NoteOff { channel, note } => [0x80 | channel, note, 0],
            Message::Cc { channel, cc, value } => [0xb0 | channel, cc, value],
            Message::PitchBend { channel, value } => [0xe0 | channel, (value & 0x7f) as u8, (value >> 7) as u8],
        }
    }

    pub fn describe(&self) -> String {
        match *self {
            Message::NoteOn { channel, note, velocity } => format!("ch{} note {note} on {velocity}", channel + 1),
            Message::NoteOff { channel, note } => format!("ch{} note {note} off", channel + 1),
            Message::Cc { channel, cc, value } => format!("ch{} CC{cc} = {value}", channel + 1),
            Message::PitchBend { channel, value } => format!("ch{} bend {value}", channel + 1),
        }
    }
}

/// Which messages a mapping listens to.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub enum Source {
    Cc(u8),
    /// A 14-bit pair: CC n (coarse) and CC n+32 (fine).
    Cc14(u8),
    Note(u8),
    PitchBend,
}

impl Source {
    pub fn label(&self) -> String {
        match self {
            Source::Cc(n) => format!("CC{n}"),
            Source::Cc14(n) => format!("CC{n}/{} 14-bit", n + 32),
            Source::Note(n) => format!("note {n}"),
            Source::PitchBend => "pitch bend".into(),
        }
    }
}

/// How relative encoders encode a step.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Encoding {
    /// 1..63 up, 127..65 down (127 = -1). Push 2, most DAW-mode encoders.
    TwosComplement,
    /// 64 is still: 65 = +1, 63 = -1.
    BinaryOffset,
    /// 1..63 up, 65..127 down (65 = -1).
    SignMagnitude,
}

impl Encoding {
    pub const ALL: [Encoding; 3] = [Encoding::TwosComplement, Encoding::BinaryOffset, Encoding::SignMagnitude];

    pub fn delta(self, v: u8) -> i32 {
        let v = v as i32;
        match self {
            Encoding::TwosComplement => if v < 64 { v } else { v - 128 },
            Encoding::BinaryOffset => v - 64,
            Encoding::SignMagnitude => if v < 64 { v } else { -(v - 64) },
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Encoding::TwosComplement => "rel 2's",
            Encoding::BinaryOffset => "rel 64",
            Encoding::SignMagnitude => "rel ±",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Mode {
    /// The control's position is the value (faders, pots, 14-bit, pitch bend).
    Absolute,
    /// Endless encoder steps.
    Relative(Encoding),
}

/// Absolute controls when the software value has moved away from the hardware's position.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Takeover {
    /// The next hardware move sets the value (it jumps).
    Jump,
    /// Ignore the hardware until it passes through the current value.
    Pickup,
}

/// Steps across the full range for relative encoders.
pub const FINENESS: [u32; 4] = [64, 128, 512, 2048];
/// While a "fine" button is held, relative steps are this much smaller.
pub const FINE_DIVISOR: f32 = 8.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum TransportAction {
    PlayStop,
    Restart,
    Tap,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum AudioAction {
    PlayPause,
    UseMic,
    NextFile,
    PrevFile,
}

/// What a mapping drives.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub enum Target {
    Param { id: ParamId, axis: usize },
    /// A modulator's amount (0..1).
    ModAmount(NodeId),
    /// Fires an envelope.
    Fire(NodeId),
    Transport(TransportAction),
    /// Absolute: 60..180 BPM; relative: 0.5 BPM per step (0.1 with fine).
    Tempo,
    /// Shows this node in the background.
    Background(NodeId),
    /// Steps the background through the nodes (relative), or next on press.
    BackgroundStep,
    Audio(AudioAction),
    /// Recall a snapshot (or store, when the store flag is set).
    Snapshot { slot: usize, store: bool },
    /// Held: relative encoders move in finer steps.
    Fine,
    /// Launch a scene (quantized).
    Scene(usize),
    /// Jump the audio file to a cue point.
    Cue(usize),
    /// Start/stop recording a take.
    Record,
    /// Encoder `n` of the bank: the n-th control in the current page of eight (the control
    /// bar's order; an XY pad takes two). Paging moves every bank mapping together.
    Bank(usize),
    /// The button under encoder `n`: presses a button or toggle, resets anything else.
    BankButton(usize),
    /// Touching encoder `n` (Push encoders are touch-sensitive): highlights its control.
    BankTouch(usize),
    /// The next or previous page of eight.
    BankPage { next: bool },
    /// A track's picture opacity (0..1), by device id.
    TrackOpacity(NodeId),
    /// A track's volume (0..1), by device id.
    TrackVolume(NodeId),
    /// Mutes or unmutes a track (on press).
    TrackMute(NodeId),
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Mapping {
    pub id: u64,
    /// Input port name the mapping was learned on.
    pub device: String,
    /// Also answer the same message from other devices when none of their own mappings match.
    #[serde(default = "yes")]
    pub any_device: bool,
    pub channel: u8,
    pub source: Source,
    pub target: Target,
    pub mode: Mode,
    /// Relative encoders: steps for the full range.
    #[serde(default = "default_steps")]
    pub steps: u32,
    /// Absolute controls: the part of the target's range the hardware covers (normalised).
    #[serde(default = "full_range")]
    pub range: [f32; 2],
    #[serde(default = "jump")]
    pub takeover: Takeover,
    /// Notes: velocity sets the value instead of on = max.
    #[serde(default)]
    pub velocity: bool,
    /// Feedback values for off and on (LEDs). Push 2 pads take palette indices.
    #[serde(default)]
    pub led: Option<[u8; 2]>,
}

fn yes() -> bool {
    true
}
fn default_steps() -> u32 {
    128
}
fn full_range() -> [f32; 2] {
    [0.0, 1.0]
}
fn jump() -> Takeover {
    Takeover::Jump
}

impl Mapping {
    pub fn matches(&self, msg: &Message) -> bool {
        if msg.channel() != self.channel {
            return false;
        }
        match (self.source, *msg) {
            (Source::Cc(n), Message::Cc { cc, .. }) => cc == n,
            (Source::Cc14(n), Message::Cc { cc, .. }) => cc == n || cc == n + 32,
            (Source::Note(n), Message::NoteOn { note, .. } | Message::NoteOff { note, .. }) => note == n,
            (Source::PitchBend, Message::PitchBend { .. }) => true,
            _ => false,
        }
    }
}

/// Saved with the project.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct MidiMap {
    pub mappings: Vec<Mapping>,
    pub next_id: u64,
    /// Output ports that receive MIDI clock and start/stop.
    #[serde(default)]
    pub clock_out: Vec<String>,
    /// Input ports the user switched off (left free for other apps).
    #[serde(default)]
    pub disabled_inputs: Vec<String>,
}

impl MidiMap {
    pub fn add(&mut self, mut m: Mapping) -> u64 {
        m.id = self.next_id;
        self.next_id += 1;
        // One mapping per physical control and target: relearning replaces. Bank targets
        // can have one per device (Push and another controller paging together).
        let shared = matches!(
            m.target,
            Target::Bank(_) | Target::BankButton(_) | Target::BankTouch(_) | Target::BankPage { .. }
        );
        self.mappings.retain(|o| {
            !(o.device == m.device && o.channel == m.channel && o.source == m.source)
                && (o.target != m.target || (shared && o.device != m.device))
        });
        let id = m.id;
        self.mappings.push(m);
        id
    }

    /// Mappings that answer `msg` from `device`: that device's own, otherwise any-device ones.
    pub fn for_message(&self, device: &str, msg: &Message) -> Vec<&Mapping> {
        let own: Vec<&Mapping> =
            self.mappings.iter().filter(|m| m.device == device && m.matches(msg)).collect();
        if !own.is_empty() {
            return own;
        }
        self.mappings.iter().filter(|m| m.any_device && m.device != device && m.matches(msg)).collect()
    }

    /// Drops mappings whose target no longer exists.
    pub fn retain_valid(&mut self, graph: &Graph) {
        self.mappings.retain(|m| match m.target {
            Target::Param { id, .. } => graph.param(id).is_some(),
            Target::ModAmount(id) | Target::Fire(id) => graph.modulator(id).is_some(),
            Target::Background(id) => graph.node(id).is_some(),
            Target::TrackOpacity(id) | Target::TrackVolume(id) | Target::TrackMute(id) => graph.device(id).is_some(),
            _ => true,
        });
    }
}

/// What the app should do in response to a message.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Action {
    /// Set a param axis to a normalised 0..1 value.
    Param { id: ParamId, axis: usize, t: f32 },
    /// A button param pressed or released / a toggle flipped (on press).
    Press { id: ParamId, down: bool },
    ModAmount { id: NodeId, value: f32 },
    Fire(NodeId),
    Transport(TransportAction),
    SetTempo(f64),
    NudgeTempo(f64),
    Background(NodeId),
    StepBackground(i32),
    Audio(AudioAction),
    Snapshot { slot: usize, store: bool },
    Scene(usize),
    Cue(usize),
    Record,
    BankPage(i32),
    BankTouch { slot: usize, down: bool },
    TrackOpacity { id: NodeId, value: f32 },
    TrackVolume { id: NodeId, value: f32 },
    TrackMute(NodeId),
}

#[derive(Clone, Copy, Default)]
struct Pickup {
    /// Hardware position last seen, and whether it's currently "holding" the value.
    hw: Option<f32>,
}

/// Runtime state of the mapping engine (not saved).
#[derive(Default)]
pub struct Engine {
    pickup: HashMap<u64, Pickup>,
    /// 14-bit pairs: last coarse value per (device, channel, msb).
    msb: HashMap<(String, u8, u8), u8>,
    /// Whether a 14-bit mapping has ever received its fine half.
    seen_lsb: HashMap<u64, bool>,
    /// Momentary and toggle edge state per mapping (CC buttons send 127/0).
    held: HashMap<u64, bool>,
    /// A "fine" button is held.
    pub fine: bool,
    /// What bank encoders drive right now: the current page's controls (`Target::Param`s),
    /// set by the app before each message.
    pub bank: Vec<Target>,
}

impl Engine {
    /// Turns one incoming message into actions. `graph` supplies current values for relative
    /// moves and pickup.
    pub fn process(&mut self, map: &MidiMap, graph: &Graph, device: &str, msg: &Message) -> Vec<Action> {
        if let Message::Cc { channel, cc, value } = *msg {
            if cc < 32 {
                self.msb.insert((device.to_string(), channel, cc), value);
            }
        }
        let mut out = Vec::new();
        for m in map.for_message(device, msg) {
            self.apply(m, graph, device, msg, &mut out);
        }
        out
    }

    fn apply(&mut self, m: &Mapping, graph: &Graph, device: &str, msg: &Message, out: &mut Vec<Action>) {
        // Normalised position for absolute sources, or relative steps.
        enum Input {
            Abs(f32),
            Rel(i32),
            Note(Option<u8>),
        }
        let input = match (*msg, m.mode) {
            (Message::NoteOn { velocity, .. }, _) => Input::Note(Some(velocity)),
            (Message::NoteOff { .. }, _) => Input::Note(None),
            (Message::PitchBend { value, .. }, _) => Input::Abs(value as f32 / 16383.0),
            (Message::Cc { cc, value, channel }, Mode::Absolute) => match m.source {
                Source::Cc14(n) => {
                    let lsb = cc == n + 32;
                    if lsb {
                        self.seen_lsb.insert(m.id, true);
                    } else if self.seen_lsb.get(&m.id).copied().unwrap_or(false) {
                        return; // wait for the fine half
                    }
                    let hi = self.msb.get(&(device.to_string(), channel, n)).copied().unwrap_or(0);
                    let lo = if lsb { value } else { 0 };
                    Input::Abs(((hi as u16) << 7 | lo as u16) as f32 / 16383.0)
                }
                _ => Input::Abs(value as f32 / 127.0),
            },
            (Message::Cc { value, .. }, Mode::Relative(enc)) => Input::Rel(enc.delta(value)),
        };
        // Buttons: notes, or CCs used as switches.
        let pressed = |held: &mut HashMap<u64, bool>, input: &Input| -> Option<bool> {
            let down = match input {
                Input::Note(v) => v.is_some(),
                Input::Abs(t) => *t >= 0.5,
                Input::Rel(d) => *d > 0,
            };
            let was = held.insert(m.id, down).unwrap_or(false);
            (down != was).then_some(down)
        };

        match m.target {
            Target::Bank(slot) => {
                let Some(&target @ Target::Param { id, .. }) = self.bank.get(slot) else { return };
                let Some(p) = graph.param(id) else { return };
                match (p.kind, &input) {
                    // An encoder turns a toggle on (right) or off (left).
                    (ControlKind::Toggle, Input::Rel(d)) => {
                        if (*d > 0) != (p.value[0] > 0.5) && *d != 0 {
                            out.push(Action::Press { id, down: true });
                        }
                    }
                    (ControlKind::Button, Input::Rel(_)) => {}
                    _ => {
                        let resolved = Mapping { target, ..m.clone() };
                        self.apply(&resolved, graph, device, msg, out);
                    }
                }
            }
            Target::BankButton(slot) => {
                let Some(down) = pressed(&mut self.held, &input) else { return };
                let Some(&Target::Param { id, axis }) = self.bank.get(slot) else { return };
                let Some(p) = graph.param(id) else { return };
                match p.kind {
                    ControlKind::Button | ControlKind::Toggle => out.push(Action::Press { id, down }),
                    _ if down => {
                        let t = if p.max == p.min { 0.0 } else { (p.default[axis] - p.min) / (p.max - p.min) };
                        out.push(Action::Param { id, axis, t: t.clamp(0.0, 1.0) });
                    }
                    _ => {}
                }
            }
            Target::BankTouch(slot) => {
                if let Some(down) = pressed(&mut self.held, &input) {
                    out.push(Action::BankTouch { slot, down });
                }
            }
            Target::BankPage { next } => {
                let step = if next { 1 } else { -1 };
                match input {
                    Input::Rel(d) if d != 0 => out.push(Action::BankPage(d.signum())),
                    _ => {
                        if pressed(&mut self.held, &input) == Some(true) {
                            out.push(Action::BankPage(step));
                        }
                    }
                }
            }
            Target::Param { id, axis } => {
                let Some(p) = graph.param(id) else { return };
                match p.kind {
                    ControlKind::Button | ControlKind::Toggle => {
                        if let Some(down) = pressed(&mut self.held, &input) {
                            out.push(Action::Press { id, down });
                        }
                    }
                    _ => {
                        let current = p.normalized(axis);
                        let t = match input {
                            Input::Abs(t) => {
                                let t = m.range[0] + (m.range[1] - m.range[0]) * t;
                                if !self.allow(m, current, t) {
                                    return;
                                }
                                t
                            }
                            Input::Rel(d) => current + self.step(m, d),
                            Input::Note(Some(v)) => {
                                if m.velocity { v as f32 / 127.0 } else { m.range[1] }
                            }
                            Input::Note(None) => return,
                        };
                        out.push(Action::Param { id, axis, t: t.clamp(0.0, 1.0) });
                    }
                }
            }
            Target::ModAmount(id) => {
                let Some(current) = graph.modulator(id).map(|m| m.amount) else { return };
                let value = match input {
                    Input::Abs(t) => t,
                    Input::Rel(d) => current + self.step(m, d),
                    Input::Note(Some(v)) => v as f32 / 127.0,
                    Input::Note(None) => return,
                };
                out.push(Action::ModAmount { id, value: value.clamp(0.0, 1.0) });
            }
            Target::TrackOpacity(id) | Target::TrackVolume(id) => {
                let opacity = matches!(m.target, Target::TrackOpacity(_));
                let Some(t) = graph.device(id).map(|d| &d.track) else { return };
                let current = if opacity { t.opacity } else { t.volume };
                let value = match input {
                    Input::Abs(t) => {
                        let t = m.range[0] + (m.range[1] - m.range[0]) * t;
                        if !self.allow(m, current, t) {
                            return;
                        }
                        t
                    }
                    Input::Rel(d) => current + self.step(m, d),
                    Input::Note(Some(v)) => {
                        if m.velocity { v as f32 / 127.0 } else { m.range[1] }
                    }
                    Input::Note(None) => return,
                };
                let value = value.clamp(0.0, 1.0);
                out.push(if opacity { Action::TrackOpacity { id, value } } else { Action::TrackVolume { id, value } });
            }
            Target::Tempo => match input {
                Input::Abs(t) => out.push(Action::SetTempo((60.0 + 120.0 * t as f64).round())),
                Input::Rel(d) => out.push(Action::NudgeTempo(d as f64 * if self.fine { 0.1 } else { 0.5 })),
                Input::Note(_) => {}
            },
            Target::BackgroundStep => match input {
                Input::Rel(d) if d != 0 => out.push(Action::StepBackground(d.signum())),
                _ => {
                    if pressed(&mut self.held, &input) == Some(true) {
                        out.push(Action::StepBackground(1));
                    }
                }
            },
            Target::Fine => {
                if let Some(down) = pressed(&mut self.held, &input) {
                    self.fine = down;
                }
            }
            // Everything else fires on press.
            target => {
                if pressed(&mut self.held, &input) != Some(true) {
                    return;
                }
                out.push(match target {
                    Target::Fire(id) => Action::Fire(id),
                    Target::Transport(a) => Action::Transport(a),
                    Target::Background(id) => Action::Background(id),
                    Target::Audio(a) => Action::Audio(a),
                    Target::Snapshot { slot, store } => Action::Snapshot { slot, store },
                    Target::Scene(i) => Action::Scene(i),
                    Target::Cue(i) => Action::Cue(i),
                    Target::Record => Action::Record,
                    Target::TrackMute(id) => Action::TrackMute(id),
                    _ => return,
                });
            }
        }
    }

    fn step(&self, m: &Mapping, delta: i32) -> f32 {
        let per = 1.0 / m.steps.max(1) as f32;
        delta as f32 * per / if self.fine { FINE_DIVISOR } else { 1.0 }
    }

    /// Takeover for absolute controls. Jump always lets the hardware through. Pickup waits
    /// until the hardware reaches or crosses the current value.
    fn allow(&mut self, m: &Mapping, current: f32, hw: f32) -> bool {
        let state = self.pickup.entry(m.id).or_default();
        let previous = state.hw.replace(hw);
        if m.takeover == Takeover::Jump {
            return true;
        }
        const CLOSE: f32 = 1.5 / 127.0;
        if (hw - current).abs() <= CLOSE {
            return true;
        }
        // Crossed the value between two messages: picked up.
        previous.is_some_and(|p| (p - current).signum() != (hw - current).signum())
    }

    /// Forget pickup positions (e.g. after a snapshot recall, everything is out of sync).
    pub fn reset_pickup(&mut self) {
        for s in self.pickup.values_mut() {
            s.hw = None;
        }
    }
}

/// State the feedback needs beyond the graph.
pub struct FeedbackState<'a> {
    pub graph: &'a Graph,
    pub playing: bool,
    pub background: Option<NodeId>,
    pub snapshots: &'a [bool],
    pub fine: bool,
    pub audio_playing: bool,
    /// The bank's current page of targets, and (page, pages).
    pub bank: &'a [Target],
    pub page: (usize, usize),
}

/// The raw MIDI message that shows a mapping's current state on the hardware, if it has one.
/// Relative encoders get none (their LED rings, where they exist, need device-specific data).
pub fn feedback(m: &Mapping, s: &FeedbackState) -> Option<[u8; 3]> {
    let [off, on] = m.led.unwrap_or([0, 127]);
    let switch = |b: bool| if b { on } else { off };
    let value: u8 = match m.target {
        Target::Param { id, axis } => {
            let p = s.graph.param(id)?;
            match p.kind {
                ControlKind::Button | ControlKind::Toggle => switch(p.value[0] > 0.5),
                _ if matches!(m.mode, Mode::Relative(_)) => return None,
                _ => {
                    let t = p.normalized(axis);
                    let span = (m.range[1] - m.range[0]).abs().max(1e-6);
                    (((t - m.range[0].min(m.range[1])) / span).clamp(0.0, 1.0) * 127.0).round() as u8
                }
            }
        }
        Target::ModAmount(id) if m.mode == Mode::Absolute => {
            (s.graph.modulator(id)?.amount.clamp(0.0, 1.0) * 127.0).round() as u8
        }
        Target::TrackOpacity(id) | Target::TrackVolume(id) if m.mode == Mode::Absolute => {
            let t = &s.graph.device(id)?.track;
            let v = if matches!(m.target, Target::TrackOpacity(_)) { t.opacity } else { t.volume };
            let span = (m.range[1] - m.range[0]).abs().max(1e-6);
            (((v - m.range[0].min(m.range[1])) / span).clamp(0.0, 1.0) * 127.0).round() as u8
        }
        // Lit while the track plays.
        Target::TrackMute(id) => switch(!s.graph.device(id)?.track.mute),
        Target::Transport(TransportAction::PlayStop) => switch(s.playing),
        Target::Background(id) => switch(s.background == Some(id)),
        Target::Snapshot { slot, store: false } => switch(s.snapshots.get(slot).copied().unwrap_or(false)),
        // Store pads stay lit so they're easy to find.
        Target::Snapshot { store: true, .. } => on,
        Target::Fine => switch(s.fine),
        Target::Audio(AudioAction::PlayPause) => switch(s.audio_playing),
        // Lit while there's a page to go to.
        Target::BankPage { next } => switch(if next { s.page.0 + 1 < s.page.1 } else { s.page.0 > 0 }),
        // Dark when nothing's there; lit (on) for a toggle that's on.
        Target::BankButton(slot) => match s.bank.get(slot) {
            Some(Target::Param { id, .. }) => {
                let p = s.graph.param(*id)?;
                switch(matches!(p.kind, ControlKind::Toggle | ControlKind::Button) && p.value[0] > 0.5)
            }
            _ => 0,
        },
        _ => return None,
    };
    let ch = m.channel & 0x0f;
    Some(match m.source {
        Source::Note(n) => [0x90 | ch, n, value],
        Source::Cc(n) | Source::Cc14(n) => [0xb0 | ch, n, value],
        Source::PitchBend => return None,
    })
}

/// Collects the first messages of a hardware move during MIDI learn and decides what kind of
/// control it is.
#[derive(Default)]
pub struct Learner {
    events: Vec<Message>,
    device: Option<String>,
}

impl Learner {
    /// Feeds a message; returns true once enough has been seen to decide.
    pub fn push(&mut self, device: &str, msg: Message) -> bool {
        if matches!(msg, Message::NoteOff { .. }) {
            return false;
        }
        if self.device.as_deref().is_some_and(|d| d != device) {
            return false;
        }
        self.device.get_or_insert_with(|| device.to_string());
        self.events.push(msg);
        // Notes and bends are unambiguous; CCs need a few messages to tell knobs from encoders.
        match msg {
            Message::NoteOn { .. } | Message::PitchBend { .. } => true,
            Message::Cc { .. } => self.events.iter().filter(|e| matches!(e, Message::Cc { .. })).count() >= 4,
            Message::NoteOff { .. } => false,
        }
    }

    pub fn started(&self) -> bool {
        !self.events.is_empty()
    }

    /// The mapping implied by what was seen (target and defaults filled in by the caller).
    pub fn finish(&self, target: Target) -> Option<Mapping> {
        let first = *self.events.first()?;
        let device = self.device.clone()?;
        let mut m = Mapping {
            id: 0,
            device,
            any_device: true,
            channel: first.channel(),
            source: Source::PitchBend,
            target,
            mode: Mode::Absolute,
            steps: 128,
            range: [0.0, 1.0],
            takeover: Takeover::Jump,
            velocity: false,
            led: None,
        };
        match first {
            Message::NoteOn { note, .. } | Message::NoteOff { note, .. } => m.source = Source::Note(note),
            Message::PitchBend { .. } => {}
            Message::Cc { cc, .. } => {
                let values: Vec<u8> = self
                    .events
                    .iter()
                    .filter_map(|e| match *e {
                        Message::Cc { cc: c, value, .. } if c == cc => Some(value),
                        _ => None,
                    })
                    .collect();
                let has_lsb = cc < 32
                    && self.events.iter().any(|e| matches!(*e, Message::Cc { cc: c, .. } if c == cc + 32));
                m.source = if has_lsb { Source::Cc14(cc) } else { Source::Cc(cc) };
                m.mode = detect_mode(&values);
            }
        }
        Some(m)
    }
}

/// Absolute knobs send changing positions; encoders repeat small step values. Repeats near 64
/// mean binary offset, repeats near 0/127 two's complement (sign-magnitude looks the same going
/// up and can be picked by hand).
pub fn detect_mode(values: &[u8]) -> Mode {
    let repeats = values.windows(2).filter(|w| w[0] == w[1]).count();
    let step_like = |v: u8| v <= 15 || v >= 113 || (49..=79).contains(&v) && v != 64;
    // Absolute controls only send on change, so any repeat means an encoder.
    if repeats >= 1 && values.iter().all(|v| step_like(*v)) {
        if values.iter().all(|v| (49..=79).contains(v)) {
            return Mode::Relative(Encoding::BinaryOffset);
        }
        return Mode::Relative(Encoding::TwosComplement);
    }
    Mode::Absolute
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::Scope;

    fn cc(cc: u8, value: u8) -> Message {
        Message::Cc { channel: 0, cc, value }
    }

    fn graph_with(kind: ControlKind) -> (Graph, ParamId) {
        let mut g = Graph::default();
        let id = g.add_param(kind, Scope::All);
        (g, id)
    }

    fn map_to(target: Target, source: Source, mode: Mode) -> MidiMap {
        let mut map = MidiMap::default();
        map.add(Mapping {
            id: 0,
            device: "dev".into(),
            any_device: true,
            channel: 0,
            source,
            target,
            mode,
            steps: 128,
            range: [0.0, 1.0],
            takeover: Takeover::Jump,
            velocity: false,
            led: None,
        });
        map
    }

    #[test]
    fn parse_messages() {
        assert_eq!(Message::parse(&[0x91, 60, 100]), Some(Message::NoteOn { channel: 1, note: 60, velocity: 100 }));
        assert_eq!(Message::parse(&[0x90, 60, 0]), Some(Message::NoteOff { channel: 0, note: 60 }));
        assert_eq!(Message::parse(&[0xb0, 7, 99]), Some(cc(7, 99)));
        assert_eq!(Message::parse(&[0xe0, 0, 64]), Some(Message::PitchBend { channel: 0, value: 8192 }));
        assert_eq!(Message::parse(&[0xf8]), None);
    }

    #[test]
    fn encodings() {
        assert_eq!(Encoding::TwosComplement.delta(1), 1);
        assert_eq!(Encoding::TwosComplement.delta(127), -1);
        assert_eq!(Encoding::BinaryOffset.delta(65), 1);
        assert_eq!(Encoding::BinaryOffset.delta(63), -1);
        assert_eq!(Encoding::SignMagnitude.delta(65), -1);
    }

    #[test]
    fn learn_tells_knobs_from_encoders() {
        assert_eq!(detect_mode(&[40, 41, 43, 44]), Mode::Absolute);
        assert_eq!(detect_mode(&[1, 2, 3, 4]), Mode::Absolute, "a knob turned up from the bottom");
        assert_eq!(detect_mode(&[1, 1, 1, 2]), Mode::Relative(Encoding::TwosComplement));
        assert_eq!(detect_mode(&[127, 127, 126, 127]), Mode::Relative(Encoding::TwosComplement));
        assert_eq!(detect_mode(&[65, 65, 66, 65]), Mode::Relative(Encoding::BinaryOffset));

        let mut l = Learner::default();
        for v in [10, 0, 11, 0] {
            // A 14-bit fader: coarse CC 7 then fine CC 39.
            l.push("dev", cc(if v == 0 { 39 } else { 7 }, v));
        }
        let m = l.finish(Target::Tempo).unwrap();
        assert_eq!(m.source, Source::Cc14(7));

        let mut l = Learner::default();
        assert!(l.push("dev", Message::NoteOn { channel: 2, note: 36, velocity: 90 }));
        let m = l.finish(Target::Tempo).unwrap();
        assert_eq!((m.source, m.channel), (Source::Note(36), 2));
    }

    #[test]
    fn absolute_and_relative_drive_params() {
        let (g, id) = graph_with(ControlKind::Knob);
        let mut e = Engine::default();
        let abs = map_to(Target::Param { id, axis: 0 }, Source::Cc(20), Mode::Absolute);
        assert_eq!(e.process(&abs, &g, "dev", &cc(20, 127)), vec![Action::Param { id, axis: 0, t: 1.0 }]);
        // Knob starts at 0.5; two encoder clicks up at 128 steps.
        let rel = map_to(Target::Param { id, axis: 0 }, Source::Cc(20), Mode::Relative(Encoding::TwosComplement));
        let a = e.process(&rel, &g, "dev", &cc(20, 2));
        let Action::Param { t, .. } = a[0] else { panic!() };
        assert!((t - (0.5 + 2.0 / 128.0)).abs() < 1e-6);
        // Fine held: eight times smaller.
        e.fine = true;
        let Action::Param { t, .. } = e.process(&rel, &g, "dev", &cc(20, 127))[0] else { panic!() };
        assert!((t - (0.5 - 1.0 / 128.0 / 8.0)).abs() < 1e-6);
    }

    #[test]
    fn fourteen_bit_and_bend() {
        let (g, id) = graph_with(ControlKind::Slider);
        let mut e = Engine::default();
        let map = map_to(Target::Param { id, axis: 0 }, Source::Cc14(1), Mode::Absolute);
        e.process(&map, &g, "dev", &cc(1, 64));
        let a = e.process(&map, &g, "dev", &cc(33, 0));
        let Action::Param { t, .. } = a[0] else { panic!() };
        assert!((t - 8192.0 / 16383.0).abs() < 1e-6);
        // After an LSB has been seen, a lone MSB waits for its pair.
        assert!(e.process(&map, &g, "dev", &cc(1, 10)).is_empty());
    }

    #[test]
    fn pickup_waits_for_the_hardware_to_reach_the_value() {
        let (g, id) = graph_with(ControlKind::Slider); // at 0.5
        let mut map = map_to(Target::Param { id, axis: 0 }, Source::Cc(7), Mode::Absolute);
        map.mappings[0].takeover = Takeover::Pickup;
        let mut e = Engine::default();
        assert!(e.process(&map, &g, "dev", &cc(7, 10)).is_empty());
        assert!(e.process(&map, &g, "dev", &cc(7, 40)).is_empty());
        // Crossing 0.5 (63.5) picks it up.
        assert_eq!(e.process(&map, &g, "dev", &cc(7, 70)).len(), 1);
        // Jump (the default) follows immediately.
        map.mappings[0].takeover = Takeover::Jump;
        let mut e = Engine::default();
        assert_eq!(e.process(&map, &g, "dev", &cc(7, 10)).len(), 1);
    }

    #[test]
    fn notes_press_buttons_and_fire_on_press_only() {
        let (g, id) = graph_with(ControlKind::Button);
        let mut e = Engine::default();
        let map = map_to(Target::Param { id, axis: 0 }, Source::Note(36), Mode::Absolute);
        let on = Message::NoteOn { channel: 0, note: 36, velocity: 100 };
        let off = Message::NoteOff { channel: 0, note: 36 };
        assert_eq!(e.process(&map, &g, "dev", &on), vec![Action::Press { id, down: true }]);
        assert_eq!(e.process(&map, &g, "dev", &off), vec![Action::Press { id, down: false }]);
        let map = map_to(Target::Transport(TransportAction::PlayStop), Source::Cc(85), Mode::Absolute);
        assert_eq!(e.process(&map, &g, "dev", &cc(85, 127)).len(), 1);
        assert!(e.process(&map, &g, "dev", &cc(85, 0)).is_empty());
    }

    #[test]
    fn track_faders_and_mute_map_to_midi() {
        let mut g = Graph::default();
        let n = g.add_node("a", [0.0; 2], "");
        let dev = g.make_device(&[n]).unwrap();
        let mut e = Engine::default();
        let vol = map_to(Target::TrackVolume(dev), Source::Cc(7), Mode::Absolute);
        assert_eq!(e.process(&vol, &g, "dev", &cc(7, 127)), vec![Action::TrackVolume { id: dev, value: 1.0 }]);
        let op = map_to(Target::TrackOpacity(dev), Source::Cc(8), Mode::Relative(Encoding::TwosComplement));
        // Opacity starts at 1: turning right stays there, left comes down a step.
        assert_eq!(e.process(&op, &g, "dev", &cc(8, 127)), vec![Action::TrackOpacity { id: dev, value: 1.0 - 1.0 / 128.0 }]);
        let mute = map_to(Target::TrackMute(dev), Source::Note(36), Mode::Absolute);
        let on = Message::NoteOn { channel: 0, note: 36, velocity: 100 };
        assert_eq!(e.process(&mute, &g, "dev", &on), vec![Action::TrackMute(dev)]);
        // Feedback: the fader's level, and the pad lit while the track plays.
        g.device_mut(dev).unwrap().track.volume = 0.5;
        let s = FeedbackState { graph: &g, playing: false, background: None, snapshots: &[], fine: false, audio_playing: false, bank: &[], page: (0, 1) };
        assert_eq!(feedback(&vol.mappings[0], &s), Some([0xb0, 7, 64]));
        assert_eq!(feedback(&mute.mappings[0], &s), Some([0x90, 36, 127]));
        // Mappings go with their track.
        g.midi = vol.clone();
        g.ungroup_device(dev);
        assert!(g.midi.mappings.is_empty());
    }

    #[test]
    fn device_mappings_win_over_any_device() {
        let mut map = map_to(Target::Tempo, Source::Cc(1), Mode::Absolute);
        let mut other = map.mappings[0].clone();
        other.device = "other".into();
        other.target = Target::Fine;
        map.add(other);
        assert_eq!(map.for_message("other", &cc(1, 5))[0].target, Target::Fine);
        assert_eq!(map.for_message("dev", &cc(1, 5))[0].target, Target::Tempo);
        // A third device falls back to any-device mappings.
        assert_eq!(map.for_message("third", &cc(1, 5)).len(), 2);
        map.mappings.iter_mut().for_each(|m| m.any_device = false);
        assert!(map.for_message("third", &cc(1, 5)).is_empty());
    }

    #[test]
    fn feedback_for_absolute_and_switches() {
        let (mut g, id) = graph_with(ControlKind::Slider);
        g.param_mut(id).unwrap().value = [1.0, 0.0];
        let map = map_to(Target::Param { id, axis: 0 }, Source::Cc(7), Mode::Absolute);
        let s = FeedbackState { graph: &g, playing: true, background: None, snapshots: &[], fine: false, audio_playing: false, bank: &[], page: (0, 1) };
        assert_eq!(feedback(&map.mappings[0], &s), Some([0xb0, 7, 127]));
        let mut play = map_to(Target::Transport(TransportAction::PlayStop), Source::Note(85), Mode::Absolute);
        play.mappings[0].led = Some([1, 122]);
        assert_eq!(feedback(&play.mappings[0], &s), Some([0x90, 85, 122]));
        let rel = map_to(Target::Param { id, axis: 0 }, Source::Cc(7), Mode::Relative(Encoding::TwosComplement));
        assert_eq!(feedback(&rel.mappings[0], &s), None);
    }

    #[test]
    fn bank_encoders_follow_the_page() {
        let mut g = Graph::default();
        let a = g.add_param(ControlKind::Slider, Scope::All);
        let b = g.add_param(ControlKind::Toggle, Scope::All);
        let map = map_to(Target::Bank(0), Source::Cc(71), Mode::Relative(Encoding::TwosComplement));
        let mut e = Engine { bank: vec![Target::Param { id: a, axis: 0 }], ..Default::default() };
        let out = e.process(&map, &g, "dev", &cc(71, 1));
        assert!(matches!(out[..], [Action::Param { id, axis: 0, .. }] if id == a));
        // Next page: the same encoder now drives the toggle; turning right switches it on.
        e.bank = vec![Target::Param { id: b, axis: 0 }];
        let out = e.process(&map, &g, "dev", &cc(71, 1));
        assert_eq!(out, vec![Action::Press { id: b, down: true }]);
        // Already off: turning left does nothing.
        assert!(e.process(&map, &g, "dev", &cc(71, 127)).is_empty());
        // Nothing in that slot.
        e.bank.clear();
        assert!(e.process(&map, &g, "dev", &cc(71, 1)).is_empty());
        let page = map_to(Target::BankPage { next: true }, Source::Cc(63), Mode::Absolute);
        assert_eq!(e.process(&page, &g, "dev", &cc(63, 127)), vec![Action::BankPage(1)]);
        assert!(e.process(&page, &g, "dev", &cc(63, 0)).is_empty());
    }
}
