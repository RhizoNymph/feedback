//! The real-time audio engine.
//!
//! One output stream runs for the life of the app. The audio thread owns a table of node
//! processors and a routing order; the UI thread changes them only by sending commands over a
//! lock-free ring. Anything the audio thread replaces (old processors, old routing) is sent
//! back over a second ring so it's freed on the UI thread. The callback never locks, never
//! allocates and never frees.

#[cfg(windows)]
mod exclusive;
pub mod modprog;
pub mod nodes;
pub mod synth;
pub mod vst;
pub mod clap;
pub mod fx;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rtrb::{Consumer, Producer, RingBuffer};

use modprog::ModProgram;

/// Frames processed per internal block; device buffers are split into blocks of at most this.
pub const MAX_BLOCK: usize = 512;
/// Node slots on the audio thread (preallocated).
pub const MAX_NODES: usize = 128;
const COMMANDS: usize = 1024;
const TAP: usize = 1 << 15;
/// Requested device buffer (frames). WASAPI shared mode may ignore it.
const PREFERRED_BUFFER: u32 = 256;

/// A node parameter: normalised 0..1, shown through `display`.
pub struct ParamDesc {
    pub name: &'static str,
    pub default: f32,
    pub display: fn(f32) -> String,
}

/// The built-in node types.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, serde::Serialize, serde::Deserialize)]
pub enum NodeKind {
    Synth,
    Filter,
    Delay,
    Reverb,
    Drive,
    Gain,
}

impl NodeKind {
    pub const ALL: [NodeKind; 6] =
        [NodeKind::Synth, NodeKind::Filter, NodeKind::Delay, NodeKind::Reverb, NodeKind::Drive, NodeKind::Gain];

    pub fn label(self) -> &'static str {
        match self {
            NodeKind::Synth => "Synth",
            NodeKind::Filter => "Filter",
            NodeKind::Delay => "Delay",
            NodeKind::Reverb => "Reverb",
            NodeKind::Drive => "Drive",
            NodeKind::Gain => "Gain",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            NodeKind::Synth => "8-voice subtractive synth, played from MIDI.",
            NodeKind::Filter => "Resonant low/band/high-pass.",
            NodeKind::Delay => "Tempo-synced stereo delay, optional ping-pong.",
            NodeKind::Reverb => "Freeverb-style room.",
            NodeKind::Drive => "Saturation with a tone control.",
            NodeKind::Gain => "Level and pan.",
        }
    }

    pub fn params(self) -> &'static [ParamDesc] {
        match self {
            NodeKind::Synth => synth::PARAMS,
            NodeKind::Filter => fx::FILTER_PARAMS,
            NodeKind::Delay => fx::DELAY_PARAMS,
            NodeKind::Reverb => fx::REVERB_PARAMS,
            NodeKind::Drive => fx::DRIVE_PARAMS,
            NodeKind::Gain => fx::GAIN_PARAMS,
        }
    }

    /// Instruments take MIDI and no audio input.
    pub fn instrument(self) -> bool {
        self == NodeKind::Synth
    }

    /// Builds the processor (on the UI thread: this allocates).
    pub fn create(self, sample_rate: f32) -> Box<dyn Processor> {
        match self {
            NodeKind::Synth => Box::new(synth::Synth::default()),
            NodeKind::Filter => Box::new(fx::Filter::default()),
            NodeKind::Delay => Box::new(fx::Delay::new(sample_rate)),
            NodeKind::Reverb => Box::new(fx::Reverb::new(sample_rate)),
            NodeKind::Drive => Box::new(fx::Drive::default()),
            NodeKind::Gain => Box::new(fx::Gain::default()),
        }
    }
}

/// Timing and transport for one block.
#[derive(Clone, Copy, Debug, Default)]
pub struct Ctx {
    pub sample_rate: f32,
    pub frames: usize,
    /// Transport at the first frame of the block.
    pub beat: f64,
    pub bpm: f64,
    pub playing: bool,
}

/// A node's DSP. Planar stereo in and out; `input` is the sum of the node's inputs.
pub trait Processor: Send {
    fn process(&mut self, ctx: &Ctx, input: [&[f32]; 2], out: [&mut [f32]; 2]);
    /// A normalised (0..1) parameter value.
    fn set_param(&mut self, _index: u32, _value: f32) {}
    /// A raw MIDI channel message at `offset` frames into the next block.
    fn midi(&mut self, _msg: [u8; 3], _offset: usize) {}
    /// Called on the audio thread just before the processor is handed back to the UI thread
    /// (plugins must stop processing on the audio thread).
    fn stop(&mut self) {}
}

/// Processing order: each entry renders one slot from the sum of its input slots.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Routing {
    pub order: Vec<(usize, Vec<usize>)>,
    /// Slots summed into the device output, with their levels (track volumes).
    pub master: Vec<(usize, f32)>,
    /// Instruments and which MIDI input port (by `MidiQueue` port id) they hear; `None` = all.
    pub midi: Vec<(usize, Option<u16>)>,
    /// Slots whose output is copied (mono) to a per-node analysis tap: (slot, tap index).
    pub taps: Vec<(usize, usize)>,
}

/// An audio graph to render offline (export): native nodes only.
pub struct OfflineSpec {
    pub sample_rate: u32,
    pub bpm: f64,
    pub beats_per_bar: u32,
    /// (kind, params, input indices into this list, sent to the master, MIDI: None = deaf,
    /// Some(None) = all ports, Some(Some(port)) = one port by name).
    pub nodes: Vec<(NodeKind, Vec<f32>, Vec<usize>, bool, Option<Option<String>>)>,
    /// The audio card's file, played from 0 if present.
    pub file: Option<crate::audio::FileAudio>,
    /// Recorded instrument MIDI (beat, port name, message).
    pub midi: Vec<(f64, String, [u8; 3])>,
    /// Bound-parameter modulation, compiled with node indices as slots.
    pub program: Option<modprog::ModProgram>,
    /// Level of each node sent to the master (track volumes); missing entries are 1.
    pub master_gain: Vec<f32>,
}

/// Renders `seconds` of the graph offline, deterministically: the same `Rt` the device runs,
/// stepped by hand from beat 0. Returns interleaved stereo.
pub fn render_offline(spec: OfflineSpec, seconds: f64) -> Vec<f32> {
    let (mut tx, rx) = RingBuffer::new(MAX_NODES * 2 + 16);
    let (gtx, _garbage) = RingBuffer::new(MAX_NODES * 2 + 16);
    let (ttx, _tap) = RingBuffer::new(16);
    let rate = spec.sample_rate as f32;
    let mut rt = Rt::new(rx, gtx, ttx, Arc::new(SharedClock::new()), Arc::default(), rate);
    let mut routing = Routing::default();
    let mut port_ids: HashMap<String, u16> = HashMap::new();
    for (i, (kind, params, inputs, output, midi)) in spec.nodes.iter().enumerate() {
        let mut p = kind.create(rate);
        for (j, v) in params.iter().enumerate() {
            p.set_param(j as u32, *v);
        }
        let _ = tx.push(Command::Add { slot: i, processor: p });
        routing.order.push((i, inputs.clone()));
        if *output {
            routing.master.push((i, spec.master_gain.get(i).copied().unwrap_or(1.0)));
        }
        match midi {
            None => {}
            Some(None) => routing.midi.push((i, None)),
            Some(Some(port)) => {
                let next = port_ids.len() as u16;
                let id = *port_ids.entry(port.clone()).or_insert(next);
                routing.midi.push((i, Some(id)));
            }
        }
    }
    let file_slot = spec.nodes.len();
    if let Some(file) = spec.file {
        let status = nodes::FileStatus::new();
        status.looping.store(false, Ordering::Relaxed);
        let _ = tx.push(Command::Add { slot: file_slot, processor: Box::new(nodes::FilePlayer::new(file, status)) });
        routing.order.push((file_slot, Vec::new()));
        routing.master.push((file_slot, 1.0));
    }
    let midi: Vec<(f64, u16, [u8; 3])> = spec
        .midi
        .into_iter()
        .map(|(beat, port, msg)| {
            let next = port_ids.len() as u16;
            (beat, *port_ids.entry(port).or_insert(next), msg)
        })
        .collect();
    let _ = tx.push(Command::Routing(Box::new(routing)));
    let _ = tx.push(Command::Sequence(Some(Box::new(Sequence::new(midi)))));
    let _ = tx.push(Command::Program(spec.program.map(Box::new)));
    let _ = tx.push(Command::Transport(TransportCommand::Tempo(spec.bpm)));
    let _ = tx.push(Command::Transport(TransportCommand::BeatsPerBar(spec.beats_per_bar)));
    let _ = tx.push(Command::Transport(TransportCommand::Restart));
    let _ = tx.push(Command::Transport(TransportCommand::Play(true)));
    let total = (seconds * spec.sample_rate as f64) as usize;
    let mut out = vec![0.0f32; total * 2];
    let now = Instant::now();
    for chunk in out.chunks_mut(MAX_BLOCK * 2) {
        rt.render(chunk, 2, now);
    }
    out
}

/// Delivers a generated note: to an instrument slot at its frame offset, or onto the MIDI
/// output queue.
fn send_note(
    slots: &mut [Option<Box<dyn Processor>>],
    out: &Option<MidiQueue>,
    dest: crate::notes::Dest,
    msg: [u8; 3],
    offset: usize,
) {
    match dest {
        crate::notes::Dest::Slot(slot) => {
            if let Some(p) = slots.get_mut(slot).and_then(|s| s.as_mut()) {
                p.midi(msg, offset);
            }
        }
        crate::notes::Dest::Port(port) => {
            if let Some(q) = out {
                let _ = q.push(RtMidi { port, msg });
            }
        }
    }
}

/// Per-node analysis taps available (for audio-band modulators following one node).
pub const NODE_TAPS: usize = 8;

/// A MIDI channel message from a device callback, on its way to the audio thread.
#[derive(Clone, Copy, Debug)]
pub struct RtMidi {
    pub port: u16,
    pub msg: [u8; 3],
}

/// Lock-free multi-producer queue from MIDI input threads to the audio thread.
pub type MidiQueue = Arc<crossbeam_queue::ArrayQueue<RtMidi>>;

pub enum Command {
    Add { slot: usize, processor: Box<dyn Processor> },
    Remove { slot: usize },
    Routing(Box<Routing>),
    Param { slot: usize, index: u32, value: f32 },
    Transport(TransportCommand),
    /// Join a Link session (the instance is created on the UI thread).
    LinkOn(Box<crate::link::Link>),
    LinkOff,
    /// Follow Live's song position through the Feedback Bridge plugin (`None`: keep our own,
    /// or Link's). Ahead of Link: Link shares tempo and phase but not where the song is.
    LiveClock(Option<Box<crate::live_bridge::LiveClock>>),
    /// Modulation for bound audio parameters (`None` when nothing is bound).
    Program(Option<Box<modprog::ModProgram>>),
    /// Recorded MIDI to play along the transport (`None` stops, silencing held notes).
    Sequence(Option<Box<Sequence>>),
}

/// Recorded instrument MIDI on the beat timeline, played sample-accurately.
#[derive(Clone, Debug, Default)]
pub struct Sequence {
    /// (beat, input port id, message), sorted by beat.
    pub events: Vec<(f64, u16, [u8; 3])>,
    next: usize,
    last_beat: f64,
}

impl Sequence {
    pub fn new(mut events: Vec<(f64, u16, [u8; 3])>) -> Self {
        events.sort_by(|a, b| a.0.total_cmp(&b.0));
        Self { events, next: 0, last_beat: f64::NEG_INFINITY }
    }

    /// Events starting in `[beat, beat + span)`, with their frame offsets.
    fn due(&mut self, beat: f64, span: f64, frames: usize, mut f: impl FnMut(usize, u16, [u8; 3])) {
        if beat < self.last_beat {
            // The transport jumped back (restart): find our place again.
            self.next = self.events.partition_point(|e| e.0 < beat);
        }
        self.last_beat = beat;
        while let Some(&(b, port, msg)) = self.events.get(self.next) {
            if b >= beat + span {
                break;
            }
            let offset = if span > 0.0 { (((b - beat) / span) * frames as f64).max(0.0) as usize } else { 0 };
            f(offset.min(frames.saturating_sub(1)), port, msg);
            self.next += 1;
        }
    }
}

/// Changes to the audio-thread transport. With Link on, these are pushed into the session.
#[derive(Clone, Copy, Debug)]
pub enum TransportCommand {
    Play(bool),
    Restart,
    Tempo(f64),
    BeatsPerBar(u32),
}

enum Garbage {
    Processor(#[allow(dead_code)] Box<dyn Processor>),
    Routing(#[allow(dead_code)] Box<Routing>),
    Link(#[allow(dead_code)] Box<crate::link::Link>),
    LiveClock(#[allow(dead_code)] Box<crate::live_bridge::LiveClock>),
    Program(#[allow(dead_code)] Box<modprog::ModProgram>),
    Sequence(#[allow(dead_code)] Box<Sequence>),
}

/// The transport as last written by the audio thread: the beat at the start of the latest
/// block and the moment that block will be heard. A seqlock, so readers never block it.
pub struct SharedClock {
    seq: AtomicU64,
    beat: AtomicU64,
    seconds: AtomicU64,
    bpm: AtomicU64,
    playing: AtomicBool,
    /// Nanoseconds after `epoch` when the block's first frame reaches the speakers.
    heard_at: AtomicU64,
    epoch: Instant,
}

/// A consistent read of `SharedClock`.
#[derive(Clone, Copy, Debug)]
pub struct ClockSample {
    pub beat: f64,
    pub seconds: f64,
    pub bpm: f64,
    pub playing: bool,
    pub heard_at: Instant,
}

impl ClockSample {
    /// Transport position for what is being heard at `at`.
    pub fn at(&self, at: Instant) -> (f64, f64) {
        if !self.playing {
            return (self.beat, self.seconds);
        }
        let dt = if at >= self.heard_at {
            (at - self.heard_at).as_secs_f64()
        } else {
            -(self.heard_at - at).as_secs_f64()
        };
        (self.beat + dt * self.bpm / 60.0, self.seconds + dt)
    }
}

impl SharedClock {
    fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            beat: AtomicU64::new(0),
            seconds: AtomicU64::new(0),
            bpm: AtomicU64::new(120f64.to_bits()),
            playing: AtomicBool::new(false),
            heard_at: AtomicU64::new(0),
            epoch: Instant::now(),
        }
    }

    fn write(&self, beat: f64, seconds: f64, bpm: f64, playing: bool, heard_at: Instant) {
        self.seq.fetch_add(1, Ordering::AcqRel);
        self.beat.store(beat.to_bits(), Ordering::Relaxed);
        self.seconds.store(seconds.to_bits(), Ordering::Relaxed);
        self.bpm.store(bpm.to_bits(), Ordering::Relaxed);
        self.playing.store(playing, Ordering::Relaxed);
        let ns = heard_at.saturating_duration_since(self.epoch).as_nanos() as u64;
        self.heard_at.store(ns, Ordering::Relaxed);
        self.seq.fetch_add(1, Ordering::AcqRel);
    }

    pub fn read(&self) -> ClockSample {
        loop {
            let s1 = self.seq.load(Ordering::Acquire);
            if s1 % 2 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let sample = ClockSample {
                beat: f64::from_bits(self.beat.load(Ordering::Relaxed)),
                seconds: f64::from_bits(self.seconds.load(Ordering::Relaxed)),
                bpm: f64::from_bits(self.bpm.load(Ordering::Relaxed)),
                playing: self.playing.load(Ordering::Relaxed),
                heard_at: self.epoch + Duration::from_nanos(self.heard_at.load(Ordering::Relaxed)),
            };
            if self.seq.load(Ordering::Acquire) == s1 {
                return sample;
            }
        }
    }
}

/// Stats the audio thread publishes for the UI.
#[derive(Default)]
pub struct Stats {
    /// Worst callback time as a fraction of its deadline, in thousandths, since last read.
    pub load_permille: AtomicU32,
    /// Callbacks that ran out of time since start.
    pub overruns: AtomicU64,
    /// Link peers, or u64::MAX when Link is off.
    pub link_peers: AtomicU64,
}

/// The UI thread's handle on the engine.
pub struct Engine {
    commands: Producer<Command>,
    garbage: Consumer<Garbage>,
    /// Mono copy of the output, for analysis.
    pub tap: Consumer<f32>,
    /// Mono copies of individual nodes (see `Routing::taps`).
    pub node_taps: Vec<Consumer<f32>>,
    pub clock: Arc<SharedClock>,
    pub stats: Arc<Stats>,
    pub sample_rate: u32,
    pub device_name: String,
    /// Device buffer plus the output latency the device reports.
    pub latency: Duration,
    /// Running in WASAPI exclusive mode.
    pub exclusive: bool,
    free_slots: Vec<usize>,
    _output: Output,
}

/// Keeps the device stream alive.
enum Output {
    Shared(#[allow(dead_code)] cpal::Stream),
    #[cfg(windows)]
    Exclusive(#[allow(dead_code)] exclusive::Exclusive),
}

impl Engine {
    /// Opens the named output device (default when `None`), in WASAPI shared mode through
    /// cpal, or exclusively for low latency. `midi` outlives engine restarts so MIDI inputs
    /// don't need reopening.
    pub fn start(device_name: Option<&str>, exclusive: bool, midi: MidiQueue, notes_out: MidiQueue) -> Result<Engine> {
        let (commands, command_rx) = RingBuffer::new(COMMANDS);
        let (garbage_tx, garbage) = RingBuffer::new(COMMANDS);
        let (tap_tx, tap) = RingBuffer::new(TAP);
        let (node_tap_tx, node_taps): (Vec<_>, Vec<_>) = (0..NODE_TAPS).map(|_| RingBuffer::new(TAP)).unzip();
        let clock = Arc::new(SharedClock::new());
        let stats = Arc::new(Stats::default());
        stats.link_peers.store(u64::MAX, Ordering::Relaxed);
        let (rt_clock, rt_stats, rt_midi) = (clock.clone(), stats.clone(), midi.clone());
        let make_rt = move |rate: f32| {
            let mut rt = Rt::new(command_rx, garbage_tx, tap_tx, rt_clock, rt_stats, rate);
            rt.midi = Some(rt_midi);
            rt.notes_out = Some(notes_out);
            rt.node_taps = node_tap_tx;
            rt
        };
        let engine = |sample_rate, device_name, latency, output| Engine {
            commands,
            garbage,
            tap,
            node_taps,
            clock: clock.clone(),
            stats: stats.clone(),
            sample_rate,
            device_name,
            latency,
            exclusive,
            free_slots: (0..MAX_NODES).rev().collect(),
            _output: output,
        };

        #[cfg(windows)]
        if exclusive {
            let (stream, opened) = exclusive::start(device_name.map(str::to_string), make_rt)?;
            return Ok(engine(opened.sample_rate, opened.name, opened.latency, Output::Exclusive(stream)));
        }

        let host = cpal::default_host();
        let device = match device_name {
            Some(name) => host
                .output_devices()?
                .find(|d| d.description().ok().is_some_and(|n| n.name() == name))
                .ok_or_else(|| anyhow!("output device {name} not found"))?,
            None => host.default_output_device().ok_or_else(|| anyhow!("no audio output device"))?,
        };
        let name = device.description().map(|d| d.name().to_string()).unwrap_or_else(|_| "output".into());
        let supported = device.default_output_config()?;
        if supported.sample_format() != cpal::SampleFormat::F32 {
            return Err(anyhow!("unsupported output sample format {}", supported.sample_format()));
        }
        let mut config = supported.config();
        if let cpal::SupportedBufferSize::Range { min, max } = supported.buffer_size() {
            if (*min..=*max).contains(&PREFERRED_BUFFER) {
                config.buffer_size = cpal::BufferSize::Fixed(PREFERRED_BUFFER);
            }
        }
        let channels = config.channels as usize;
        let sample_rate = config.sample_rate;
        let latency = Arc::new(AtomicU64::new(0));
        let latency_out = latency.clone();
        let mut rt = make_rt(sample_rate as f32);
        let stream = device.build_output_stream(
            config,
            move |out: &mut [f32], info: &cpal::OutputCallbackInfo| {
                let ts = info.timestamp();
                let ahead = ts.playback.duration_since(ts.callback);
                latency_out.store(ahead.as_nanos() as u64, Ordering::Relaxed);
                rt.render(out, channels, Instant::now() + ahead);
            },
            |e| eprintln!("audio output error: {e}"),
            None,
        )?;
        stream.play()?;
        // Let one callback run so the reported latency is real.
        std::thread::sleep(Duration::from_millis(60));
        let latency = Duration::from_nanos(latency.load(Ordering::Relaxed));
        Ok(engine(sample_rate, name, latency, Output::Shared(stream)))
    }

    /// Output device names (for settings).
    pub fn output_devices() -> Vec<String> {
        cpal::default_host()
            .output_devices()
            .map(|it| it.filter_map(|d| d.description().ok().map(|n| n.name().to_string())).collect())
            .unwrap_or_default()
    }

    pub fn input_devices() -> Vec<String> {
        cpal::default_host()
            .input_devices()
            .map(|it| it.filter_map(|d| d.description().ok().map(|n| n.name().to_string())).collect())
            .unwrap_or_default()
    }

    /// A MIDI queue for instruments; create once and pass to every `start`.
    pub fn new_midi_queue() -> MidiQueue {
        Arc::new(crossbeam_queue::ArrayQueue::new(4096))
    }

    pub fn send(&mut self, command: Command) {
        if self.commands.push(command).is_err() {
            eprintln!("audio command queue full; dropped a command");
        }
        self.collect_garbage();
    }

    /// Installs a processor; returns its slot.
    pub fn add(&mut self, processor: Box<dyn Processor>) -> Option<usize> {
        let slot = self.free_slots.pop()?;
        self.send(Command::Add { slot, processor });
        Some(slot)
    }

    pub fn remove(&mut self, slot: usize) {
        self.send(Command::Remove { slot });
        self.free_slots.push(slot);
    }

    /// Frees whatever the audio thread handed back. Called on every send and every frame.
    pub fn collect_garbage(&mut self) {
        while let Ok(g) = self.garbage.pop() {
            drop(g);
        }
    }
}

/// Audio-thread state.
struct Rt {
    commands: Consumer<Command>,
    garbage: Producer<Garbage>,
    tap: Producer<f32>,
    clock: Arc<SharedClock>,
    stats: Arc<Stats>,
    sample_rate: f32,
    slots: Vec<Option<Box<dyn Processor>>>,
    buffers: Vec<[Vec<f32>; 2]>,
    scratch: [Vec<f32>; 2],
    mix: [Vec<f32>; 2],
    routing: Box<Routing>,
    /// The level each slot was last summed at, ramped towards the routing's per block so
    /// fader moves don't click.
    gains: Vec<f32>,
    // Transport.
    beat: f64,
    seconds: f64,
    bpm: f64,
    playing: bool,
    beats_per_bar: u32,
    link: Option<Box<crate::link::Link>>,
    link_edits: crate::link::AudioEdits,
    live: Option<Box<crate::live_bridge::LiveClock>>,
    program: Option<Box<modprog::ModProgram>>,
    midi: Option<MidiQueue>,
    /// Notes generated for MIDI output ports (`RtMidi::port` indexes the program's ports).
    notes_out: Option<MidiQueue>,
    node_taps: Vec<Producer<f32>>,
    sequence: Option<Box<Sequence>>,
}

impl Rt {
    fn new(
        commands: Consumer<Command>,
        garbage: Producer<Garbage>,
        tap: Producer<f32>,
        clock: Arc<SharedClock>,
        stats: Arc<Stats>,
        sample_rate: f32,
    ) -> Self {
        let block = || [vec![0.0; MAX_BLOCK], vec![0.0; MAX_BLOCK]];
        Self {
            commands,
            garbage,
            tap,
            clock,
            stats,
            sample_rate,
            slots: (0..MAX_NODES).map(|_| None).collect(),
            buffers: (0..MAX_NODES).map(|_| block()).collect(),
            scratch: block(),
            mix: block(),
            routing: Box::new(Routing {
                order: Vec::with_capacity(MAX_NODES),
                master: Vec::with_capacity(MAX_NODES),
                midi: Vec::with_capacity(MAX_NODES),
                taps: Vec::with_capacity(NODE_TAPS),
            }),
            gains: vec![1.0; MAX_NODES],
            beat: 0.0,
            seconds: 0.0,
            bpm: 120.0,
            playing: true,
            beats_per_bar: 4,
            link: None,
            link_edits: Default::default(),
            live: None,
            program: None,
            midi: None,
            notes_out: None,
            node_taps: Vec::new(),
            sequence: None,
        }
    }

    fn apply_commands(&mut self) {
        // Bounded, so a flood of commands can't stall the callback.
        for _ in 0..COMMANDS {
            let Ok(cmd) = self.commands.pop() else { break };
            match cmd {
                Command::Add { slot, processor } => {
                    if let Some(mut old) = self.slots[slot].replace(processor) {
                        old.stop();
                        let _ = self.garbage.push(Garbage::Processor(old));
                    }
                }
                Command::Remove { slot } => {
                    if let Some(mut old) = self.slots[slot].take() {
                        old.stop();
                        let _ = self.garbage.push(Garbage::Processor(old));
                    }
                }
                Command::Routing(r) => {
                    let old = std::mem::replace(&mut self.routing, r);
                    let _ = self.garbage.push(Garbage::Routing(old));
                }
                Command::Param { slot, index, value } => {
                    if let Some(p) = &mut self.slots[slot] {
                        p.set_param(index, value);
                    }
                }
                Command::Transport(t) => match t {
                    TransportCommand::Play(p) => {
                        self.playing = p;
                        self.link_edits.playing = Some(p);
                    }
                    TransportCommand::Restart => {
                        self.beat = 0.0;
                        self.seconds = 0.0;
                        self.link_edits.restart = true;
                    }
                    TransportCommand::Tempo(bpm) => {
                        self.bpm = bpm.max(1.0);
                        self.link_edits.tempo = Some(self.bpm);
                    }
                    TransportCommand::BeatsPerBar(n) => self.beats_per_bar = n.max(1),
                },
                Command::LinkOn(link) => {
                    // Joining adopts the session; earlier edits aren't pushed.
                    self.link_edits = Default::default();
                    if let Some(old) = self.link.replace(link) {
                        let _ = self.garbage.push(Garbage::Link(old));
                    }
                }
                Command::Sequence(s) => {
                    if s.is_none() {
                        // Release whatever the sequence was holding.
                        for &(slot, _) in &self.routing.midi {
                            if let Some(p) = &mut self.slots[slot] {
                                for ch in 0..16u8 {
                                    p.midi([0xb0 | ch, 123, 0], 0);
                                }
                            }
                        }
                    }
                    if let Some(old) = std::mem::replace(&mut self.sequence, s) {
                        let _ = self.garbage.push(Garbage::Sequence(old));
                    }
                }
                Command::Program(mut p) => {
                    if let Some(mut old) = self.program.take() {
                        // Notes keep playing across the swap; generators that went away
                        // release their notes.
                        let (slots, out) = (&mut self.slots, &self.notes_out);
                        let emit = |d, msg, offset| send_note(slots, out, d, msg, offset);
                        match &mut p {
                            Some(new) => new.adopt(&mut old, emit),
                            None => ModProgram::default().adopt(&mut old, emit),
                        }
                        let _ = self.garbage.push(Garbage::Program(old));
                    }
                    self.program = p;
                }
                Command::LiveClock(clock) => {
                    if let Some(old) = std::mem::replace(&mut self.live, clock) {
                        let _ = self.garbage.push(Garbage::LiveClock(old));
                    }
                }
                Command::LinkOff => {
                    if let Some(old) = self.link.take() {
                        let _ = self.garbage.push(Garbage::Link(old));
                    }
                    self.stats.link_peers.store(u64::MAX, Ordering::Relaxed);
                }
            }
        }
    }

    /// Fills an interleaved device buffer. `heard_at` is when its first frame plays.
    fn render(&mut self, out: &mut [f32], channels: usize, heard_at: Instant) {
        let start = Instant::now();
        self.apply_commands();
        let total = out.len() / channels.max(1);
        let mut done = 0;
        while done < total {
            let frames = (total - done).min(MAX_BLOCK);
            let block_heard = heard_at + Duration::from_secs_f64(done as f64 / self.sample_rate as f64);
            if let Some(link) = &mut self.link {
                // Link's timeline at the moment this block is heard.
                let ahead = block_heard.saturating_duration_since(Instant::now()).as_micros() as i64;
                let edits = std::mem::take(&mut self.link_edits);
                let snap = link.audio_update(link.now() + ahead, self.beats_per_bar as f64, edits);
                self.bpm = snap.tempo;
                self.playing = snap.playing;
                if snap.playing {
                    self.beat = snap.beat;
                }
                self.stats.link_peers.store(snap.peers, Ordering::Relaxed);
            } else {
                self.link_edits = Default::default();
            }
            // Live's song position (read from shared memory: atomics only) for when this block
            // is heard. It wins over Link, which only knows the beat within a bar.
            if let Some(t) = self.live.as_ref().and_then(|l| l.at(block_heard)) {
                self.beat = t.clock.beat;
                self.seconds = t.clock.seconds;
                self.playing = t.playing;
                if let Some(bpm) = t.bpm {
                    self.bpm = bpm;
                }
                if let Some(n) = t.beats_per_bar {
                    self.beats_per_bar = n;
                }
            }
            self.clock.write(self.beat, self.seconds, self.bpm, self.playing, block_heard);
            let ctx = Ctx {
                sample_rate: self.sample_rate,
                frames,
                beat: self.beat,
                bpm: self.bpm,
                playing: self.playing,
            };
            self.process_block(&ctx);
            for i in 0..frames {
                let (l, r) = (self.mix[0][i], self.mix[1][i]);
                let frame = &mut out[(done + i) * channels..(done + i + 1) * channels];
                for (c, s) in frame.iter_mut().enumerate() {
                    *s = match c {
                        0 => l,
                        1 => r,
                        _ => 0.0,
                    };
                }
                let _ = self.tap.push((l + r) * 0.5);
            }
            if self.playing {
                let dt = frames as f64 / self.sample_rate as f64;
                self.seconds += dt;
                self.beat += dt * self.bpm / 60.0;
            }
            done += frames;
        }
        let budget = total as f64 / self.sample_rate as f64;
        let load = (start.elapsed().as_secs_f64() / budget * 1000.0) as u32;
        self.stats.load_permille.fetch_max(load, Ordering::Relaxed);
        if load >= 1000 {
            self.stats.overruns.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn process_block(&mut self, ctx: &Ctx) {
        let n = ctx.frames;
        // MIDI for instruments (bounded so a flood can't stall the block).
        if let Some(q) = &self.midi {
            for _ in 0..256 {
                let Some(ev) = q.pop() else { break };
                for &(slot, port) in &self.routing.midi {
                    if port.is_none_or(|p| p == ev.port) {
                        if let Some(p) = &mut self.slots[slot] {
                            p.midi(ev.msg, 0);
                        }
                    }
                }
            }
        }
        // Recorded MIDI due in this block, at its exact frame.
        if let (Some(seq), true) = (&mut self.sequence, ctx.playing) {
            let span = n as f64 / ctx.sample_rate as f64 * ctx.bpm / 60.0;
            let (slots, routing) = (&mut self.slots, &self.routing);
            seq.due(ctx.beat, span, n, |offset, port, msg| {
                for &(slot, filter) in &routing.midi {
                    if filter.is_none_or(|p| p == port) {
                        if let Some(p) = &mut slots[slot] {
                            p.midi(msg, offset);
                        }
                    }
                }
            });
        }
        // Bound parameters follow their controls and modulators at this block's beat.
        if let Some(mut program) = self.program.take() {
            let clock = crate::modulation::Clock { beat: ctx.beat, seconds: self.seconds };
            let block = modprog::Block {
                span_beats: n as f64 / ctx.sample_rate as f64 * ctx.bpm / 60.0,
                frames: n,
                playing: ctx.playing,
                seconds: n as f64 / ctx.sample_rate as f64,
            };
            let slots = std::cell::RefCell::new(&mut self.slots);
            let out = &self.notes_out;
            program.run(
                clock,
                block,
                |slot, index, v| {
                    if let Some(p) = slots.borrow_mut().get_mut(slot).and_then(|s| s.as_mut()) {
                        p.set_param(index, v);
                    }
                },
                |d, msg, offset| send_note(&mut slots.borrow_mut(), out, d, msg, offset),
            );
            self.program = Some(program);
        }
        for m in &mut self.mix {
            m[..n].fill(0.0);
        }
        for (slot, inputs) in &self.routing.order {
            let slot = *slot;
            if self.slots[slot].is_none() {
                continue;
            }
            for c in 0..2 {
                self.scratch[c][..n].fill(0.0);
                for &i in inputs {
                    for (s, x) in self.scratch[c][..n].iter_mut().zip(&self.buffers[i][c][..n]) {
                        *s += *x;
                    }
                }
            }
            let [out_l, out_r] = &mut self.buffers[slot];
            out_l[..n].fill(0.0);
            out_r[..n].fill(0.0);
            let input = [&self.scratch[0][..n], &self.scratch[1][..n]];
            if let Some(p) = &mut self.slots[slot] {
                p.process(ctx, input, [&mut out_l[..n], &mut out_r[..n]]);
            }
        }
        for &(slot, gain) in &self.routing.master {
            // A modulated track volume replaces the fader's, still ramped across the block.
            let gain = self.program.as_ref().and_then(|p| p.track_gain(slot)).unwrap_or(gain);
            let from = self.gains[slot];
            let step = (gain - from) / n.max(1) as f32;
            for c in 0..2 {
                for (i, (m, x)) in self.mix[c][..n].iter_mut().zip(&self.buffers[slot][c][..n]).enumerate() {
                    *m += *x * (from + step * (i + 1) as f32);
                }
            }
            self.gains[slot] = gain;
        }
        for &(slot, tap) in &self.routing.taps {
            if let Some(tx) = self.node_taps.get_mut(tap) {
                let [l, r] = &self.buffers[slot];
                for i in 0..n {
                    let _ = tx.push((l[i] + r[i]) * 0.5);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dc(f32);
    impl Processor for Dc {
        fn process(&mut self, ctx: &Ctx, _: [&[f32]; 2], out: [&mut [f32]; 2]) {
            for o in out {
                o[..ctx.frames].fill(self.0);
            }
        }
        fn set_param(&mut self, _: u32, v: f32) {
            self.0 = v;
        }
    }

    struct Gain(f32);
    impl Processor for Gain {
        fn process(&mut self, ctx: &Ctx, input: [&[f32]; 2], out: [&mut [f32]; 2]) {
            for (i, o) in input.iter().zip(out) {
                for (x, y) in i.iter().zip(o.iter_mut()).take(ctx.frames) {
                    *y = x * self.0;
                }
            }
        }
    }

    /// An offline render of a recorded note through a synth is deterministic and audible.
    #[test]
    fn offline_render_plays_recorded_notes() {
        let spec = || OfflineSpec {
            sample_rate: 48_000,
            bpm: 120.0,
            beats_per_bar: 4,
            nodes: vec![
                (NodeKind::Synth, NodeKind::Synth.params().iter().map(|p| p.default).collect(), vec![], false, Some(Some("kb".into()))),
                (NodeKind::Reverb, NodeKind::Reverb.params().iter().map(|p| p.default).collect(), vec![0], true, None),
            ],
            file: None,
            midi: vec![(1.0, "kb".into(), [0x90, 57, 100]), (2.0, "kb".into(), [0x80, 57, 0])],
            program: None,
            master_gain: Vec::new(),
        };
        let a = render_offline(spec(), 2.0);
        let b = render_offline(spec(), 2.0);
        assert_eq!(a.len(), 2 * 96_000);
        assert_eq!(a, b, "deterministic");
        // Silent before beat 1 (0.5 s at 120 BPM), sounding after.
        assert!(a[..2 * 23_000].iter().all(|s| s.abs() < 1e-6));
        assert!(a[2 * 30_000..2 * 40_000].iter().any(|s| s.abs() > 0.01));
    }

    /// A sequence plays its notes in the right block, then again after a restart.
    #[test]
    fn sequence_plays_on_the_beat() {
        let mut seq = Sequence::new(vec![(1.0, 0, [0x90, 60, 100]), (0.25, 0, [0x90, 64, 100])]);
        let mut hits = Vec::new();
        // 120 BPM at 48 kHz: a 512-frame block spans 0.02133 beats.
        let span = 512.0 / 48_000.0 * 2.0;
        let mut beat = 0.0;
        while beat < 1.5 {
            seq.due(beat, span, 512, |off, _, msg| hits.push((beat, off, msg[1])));
            beat += span;
        }
        assert_eq!(hits.iter().map(|h| h.2).collect::<Vec<_>>(), vec![64, 60]);
        // Event at beat 1.0 lands at the right frame within its block.
        let (b, off, _) = hits[1];
        assert!(((b + off as f64 / 512.0 * span) - 1.0).abs() < span / 512.0 * 2.0);
        // Jumping back replays.
        seq.due(0.0, span, 512, |_, _, _| {});
        let mut again = 0;
        let mut beat = 0.0;
        while beat < 1.5 {
            seq.due(beat, span, 512, |_, _, _| again += 1);
            beat += span;
        }
        assert_eq!(again, 2);
    }

    /// DSP cost: 8 synths x 8 held voices into delay and reverb, as a share of real time.
    /// `cargo test --release bench_dsp -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bench_dsp() {
        let (mut tx, rx) = RingBuffer::new(64);
        let (gtx, _g) = RingBuffer::new(64);
        let (ttx, _t) = RingBuffer::new(1 << 20);
        let mut rt = Rt::new(rx, gtx, ttx, Arc::new(SharedClock::new()), Arc::default(), 48_000.0);
        for s in 0..8 {
            let mut synth = NodeKind::Synth.create(48_000.0);
            synth.set_param(1, 0.6); // saws: the costliest oscillator path
            for n in 0..8 {
                synth.midi([0x90, 40 + n * 5 + s, 100], 0);
            }
            let _ = tx.push(Command::Add { slot: s as usize, processor: synth });
        }
        let _ = tx.push(Command::Add { slot: 8, processor: NodeKind::Delay.create(48_000.0) });
        let _ = tx.push(Command::Add { slot: 9, processor: NodeKind::Reverb.create(48_000.0) });
        let _ = tx.push(Command::Routing(Box::new(Routing {
            order: (0..8).map(|s| (s, vec![])).chain([(8, (0..8).collect()), (9, vec![8])]).collect(),
            master: vec![(9, 1.0)],
            ..Default::default()
        })));
        let mut out = vec![0.0; 2 * 512];
        let blocks = 48_000 * 5 / 512;
        let start = Instant::now();
        for _ in 0..blocks {
            rt.render(&mut out, 2, Instant::now());
        }
        let cpu = start.elapsed().as_secs_f64();
        println!("64 voices + delay + reverb: {:.1}% of real time", cpu / 5.0 * 100.0);
    }

    /// A note pushed by a MIDI device thread reaches a routed synth and comes out of the mix;
    /// a synth filtered to another port stays silent.
    #[test]
    fn midi_queue_plays_routed_instruments() {
        let (mut tx, rx) = RingBuffer::new(16);
        let (gtx, _g) = RingBuffer::new(16);
        let (ttx, _t) = RingBuffer::new(1 << 16);
        let mut rt = Rt::new(rx, gtx, ttx, Arc::new(SharedClock::new()), Arc::default(), 48_000.0);
        let q: MidiQueue = Arc::new(crossbeam_queue::ArrayQueue::new(64));
        rt.midi = Some(q.clone());
        let _ = tx.push(Command::Add { slot: 3, processor: NodeKind::Synth.create(48_000.0) });
        let _ = tx.push(Command::Add { slot: 4, processor: NodeKind::Synth.create(48_000.0) });
        let _ = tx.push(Command::Routing(Box::new(Routing {
            order: vec![(3, vec![]), (4, vec![])],
            master: vec![(3, 1.0), (4, 1.0)],
            midi: vec![(3, Some(1)), (4, Some(2))],
            ..Default::default()
        })));
        let mut out = vec![0.0; 2 * 512];
        rt.render(&mut out, 2, Instant::now());
        assert!(out.iter().all(|s| *s == 0.0));
        q.push(RtMidi { port: 1, msg: [0x90, 60, 110] }).unwrap();
        rt.render(&mut out, 2, Instant::now());
        rt.render(&mut out, 2, Instant::now());
        assert!(out.iter().any(|s| s.abs() > 0.01), "port-1 synth sounds");
        // Only slot 3 heard it.
        assert!(rt.buffers[4][0].iter().all(|s| *s == 0.0));
    }

    /// With Link on, the audio-thread transport follows another peer's tempo and start.
    #[test]
    fn audio_transport_follows_link() {
        let _session = crate::link::TEST_SESSION.lock().unwrap_or_else(|e| e.into_inner());
        let (mut tx, rx) = RingBuffer::new(16);
        let (gtx, _grx) = RingBuffer::new(16);
        let (ttx, _trx) = RingBuffer::new(1 << 16);
        let clock = Arc::new(SharedClock::new());
        let stats = Arc::new(Stats::default());
        let mut rt = Rt::new(rx, gtx, ttx, clock.clone(), stats.clone(), 48_000.0);
        let _ = tx.push(Command::LinkOn(Box::new(crate::link::Link::new(120.0))));
        let mut peer = crate::link::Link::new(120.0);
        let mut out = vec![0.0; 2 * 480];
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut asked = false;
        while Instant::now() < deadline {
            rt.render(&mut out, 2, Instant::now());
            std::thread::sleep(Duration::from_millis(10));
            if stats.link_peers.load(Ordering::Relaxed) == 0 || stats.link_peers.load(Ordering::Relaxed) == u64::MAX {
                continue;
            }
            if !asked {
                peer.set_tempo(97.0);
                peer.set_playing(true, 4.0);
                asked = true;
            }
            let c = clock.read();
            if (c.bpm - 97.0).abs() < 0.01 && c.playing && c.beat > 0.2 {
                return;
            }
        }
        if asked {
            panic!("audio transport didn't follow the peer: {:?}", clock.read());
        }
        eprintln!("link peers never met (multicast blocked?); skipping");
    }

    /// Drives `Rt` directly (no device): commands, routing, mixing, transport and the clock.
    #[test]
    fn graph_mixes_and_clock_advances() {
        let (mut tx, rx) = RingBuffer::new(16);
        let (gtx, mut grx) = RingBuffer::new(16);
        let (ttx, mut trx) = RingBuffer::new(4096);
        let clock = Arc::new(SharedClock::new());
        let mut rt = Rt::new(rx, gtx, ttx, clock.clone(), Arc::default(), 48_000.0);
        let _ = tx.push(Command::Add { slot: 0, processor: Box::new(Dc(0.25)) });
        let _ = tx.push(Command::Add { slot: 1, processor: Box::new(Gain(2.0)) });
        let _ = tx.push(Command::Routing(Box::new(Routing { order: vec![(0, vec![]), (1, vec![0])], master: vec![(1, 1.0)], ..Default::default() })));
        let _ = tx.push(Command::Transport(TransportCommand::Tempo(120.0)));
        let mut out = vec![0.0; 2 * 1200];
        let now = Instant::now();
        rt.render(&mut out, 2, now);
        assert!(out.iter().all(|s| (*s - 0.5).abs() < 1e-6));
        assert!(trx.pop().is_ok(), "analysis tap gets samples");
        // 1200 frames at 48 kHz is 25 ms; the clock was written at the last block's start
        // (frame 1024, in blocks of 512), heard 1024 frames after `now`.
        let c = clock.read();
        assert!((c.beat - 1024.0 / 48_000.0 * 2.0).abs() < 1e-9, "{c:?}");
        let (beat, _) = c.at(now + Duration::from_millis(500));
        assert!((beat - 1.0).abs() < 1e-6, "half a second at 120 BPM from frame 0 is beat 1: {beat}");
        // Replacing the routing returns the old one as garbage.
        let _ = tx.push(Command::Routing(Box::default()));
        rt.render(&mut out, 2, now);
        assert!(grx.pop().is_ok());
        assert!(out.iter().all(|s| *s == 0.0));
    }

    /// With Live bridged, the engine's transport is Live's song position (bar 17 here), even
    /// with Link on, which only knows the beat within a bar.
    #[cfg(windows)]
    #[test]
    fn the_engine_follows_live_song_position() {
        use feedback_bridge::{Shared, Transport, Writer};
        let shared = Shared::open_named(&format!("Local\\FeedbackBridgeEngineTest-{}", std::process::id())).unwrap();
        let mut w = Writer::claim(shared.clone(), 5, 48_000).unwrap();
        let t = Transport { playing: true, tempo: Some(100.0), beat: Some(64.0), samples: Some(0), sig: Some((4, 4)), ..Default::default() };
        w.block(&t, 480, &[], &[]);
        let (mut tx, rx) = RingBuffer::new(16);
        let (gtx, mut grx) = RingBuffer::new(16);
        let (ttx, _trx) = RingBuffer::new(4096);
        let clock = Arc::new(SharedClock::new());
        let mut rt = Rt::new(rx, gtx, ttx, clock.clone(), Arc::default(), 48_000.0);
        let _ = tx.push(Command::LinkOn(Box::new(crate::link::Link::new(120.0))));
        let live = crate::live_bridge::LiveClock::new(shared.clone(), w.slot(), 0);
        let _ = tx.push(Command::LiveClock(Some(Box::new(live.clone()))));
        let mut out = vec![0.0; 2 * 512];
        // Rendered for when Live's block is heard: its own length (10 ms) after it was written.
        let heard = Instant::now() + Duration::from_millis(10);
        rt.render(&mut out, 2, heard);
        let c = clock.read();
        // Within 30 ms at 100 bpm: the time between writing Live's block and rendering this one.
        assert!((c.beat - 64.0).abs() < 0.05, "engine at Live's beat 64: {c:?}");
        assert_eq!(c.bpm, 100.0);
        assert!(c.playing);
        // Live jumps back to bar 1: the engine goes with it.
        w.block(&Transport { beat: Some(0.0), ..t }, 480, &[], &[]);
        rt.render(&mut out, 2, Instant::now() + Duration::from_millis(10));
        assert!(clock.read().beat.abs() < 0.05, "{:?}", clock.read());
        // Unbridged, the old clock goes back to the UI thread to be freed.
        let _ = tx.push(Command::LiveClock(None));
        rt.render(&mut out, 2, Instant::now());
        let mut freed = 0;
        while let Ok(g) = grx.pop() {
            freed += matches!(g, Garbage::LiveClock(_)) as u32;
        }
        assert_eq!(freed, 1);
    }
}
