//! The app's side of the Feedback Bridge plugin (`plugin/`, over `feedback-bridge`): the
//! tracks in Live (or any plugin host) that have the plugin on them.
//!
//! - **Audio:** each track's audio, for the audio card's analysis and for audio-band
//!   modulators that follow one track.
//! - **MIDI:** each track's MIDI arrives as an input device called "Live · <track>", for
//!   mappings, MIDI learn and instruments.
//! - **Transport:** the host's song position, tempo and play state, which the visuals follow
//!   instead of the app's own clock (when the project says so).
//!
//! Nothing here waits on the host, and the host never waits on this.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use feedback_bridge::{Peer, Reader, Shared};

use crate::audio::{Analyzer, FFT_SIZE};
use crate::modulation::Clock;

/// How long after the host hands the plugin a block it's heard, beyond the block itself: the
/// audio interface's output latency. Live shows it in Preferences → Audio ("Output Latency").
pub const DEFAULT_OUTPUT_LATENCY_MS: f32 = 10.0;

/// A track's MIDI input: (slot, instance, engine port id, device name).
type MidiPorts = Arc<Mutex<Vec<(usize, u64, u16, String)>>>;

pub struct LiveBridge {
    reader: Option<Reader>,
    /// Why the bridge isn't available, if it isn't.
    pub error: Option<String>,
    /// The connected tracks, as of this frame.
    pub peers: Vec<Peer>,
    /// The latest mono samples of each track, by instance.
    windows: HashMap<u64, VecDeque<f32>>,
    analyzers: HashMap<u64, Analyzer>,
    midi_ports: MidiPorts,
    midi_stop: Arc<AtomicBool>,
}

impl Drop for LiveBridge {
    fn drop(&mut self) {
        self.midi_stop.store(true, Ordering::Release);
    }
}

impl LiveBridge {
    pub fn new() -> Self {
        let (reader, error) = match Shared::open() {
            Ok(shared) => (Some(Reader::new(shared)), None),
            Err(e) => (None, Some(e.to_string())),
        };
        Self {
            reader,
            error,
            peers: Vec::new(),
            windows: HashMap::new(),
            analyzers: HashMap::new(),
            midi_ports: Arc::default(),
            midi_stop: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Forwards the tracks' MIDI from a thread of its own (polling every millisecond, like
    /// device input): to instruments through `engine`, and to mappings through `events`.
    pub fn start_midi(&self, engine: crate::engine::MidiQueue, events: flume::Sender<crate::midi::InEvent>) {
        let Some(reader) = &self.reader else { return };
        let mut reader = Reader::new(reader.shared().clone());
        let (ports, stop) = (self.midi_ports.clone(), self.midi_stop.clone());
        let _ = std::thread::Builder::new().name("live-bridge-midi".into()).spawn(move || {
            let mut msgs = Vec::new();
            let mut known: HashSet<(usize, u64)> = HashSet::new();
            while !stop.load(Ordering::Acquire) {
                let ports = ports.lock().unwrap().clone();
                for (slot, instance, port, device) in &ports {
                    msgs.clear();
                    reader.midi(*slot, &mut msgs);
                    // The first look at a track only sets where reading starts.
                    if known.insert((*slot, *instance)) {
                        continue;
                    }
                    for msg in &msgs {
                        if (0x80..0xf0).contains(&msg[0]) {
                            let _ = engine.push(crate::engine::RtMidi { port: *port, msg: *msg });
                        }
                        if let Some(m) = crate::mapping::Message::parse(msg) {
                            let _ = events.send(crate::midi::InEvent { device: device.clone(), msg: m });
                        }
                    }
                }
                known.retain(|k| ports.iter().any(|p| (p.0, p.1) == *k));
                std::thread::sleep(Duration::from_millis(1));
            }
        });
    }

    /// Call once per frame: finds the connected tracks and takes in their audio. `port_id`
    /// gives each track's MIDI device its engine port id.
    pub fn frame(&mut self, mut port_id: impl FnMut(&str) -> u16) {
        let Some(reader) = &mut self.reader else { return };
        self.peers = reader.shared().peers();
        let mut audio = Vec::new();
        for p in &self.peers {
            audio.clear();
            reader.audio(p.slot, &mut audio);
            let w = self.windows.entry(p.instance).or_insert_with(|| VecDeque::with_capacity(FFT_SIZE));
            for [l, r] in &audio {
                if w.len() == FFT_SIZE {
                    w.pop_front();
                }
                w.push_back((l + r) * 0.5);
            }
        }
        let live: HashSet<u64> = self.peers.iter().map(|p| p.instance).collect();
        self.windows.retain(|i, _| live.contains(i));
        self.analyzers.retain(|i, _| live.contains(i));
        let ports = self.peers.iter().map(|p| {
            let device = device_name(p);
            (p.slot, p.instance, port_id(&device), device)
        });
        *self.midi_ports.lock().unwrap() = ports.collect();
    }

    pub fn peer(&self, instance: u64) -> Option<&Peer> {
        self.peers.iter().find(|p| p.instance == instance)
    }

    /// The tracks' sample rate (the host runs them all at one).
    pub fn sample_rate(&self) -> u32 {
        self.peers.first().map_or(48_000, |p| p.sample_rate.max(1))
    }

    /// The latest mono window of one track, or of every track summed when `instance` is None.
    pub fn window(&self, instance: Option<u64>) -> Vec<f32> {
        let mut out = vec![0.0; FFT_SIZE];
        for (i, w) in &self.windows {
            if instance.is_some_and(|want| want != *i) {
                continue;
            }
            // Aligned at the newest sample: every track's audio comes from the same host blocks.
            for (o, s) in out.iter_mut().rev().zip(w.iter().rev()) {
                *o += s;
            }
        }
        out
    }

    /// Analyses the tracks in `instances` (the ones modulators follow) for this frame.
    pub fn analyze(&mut self, instances: &HashSet<u64>, fps: f32) {
        let rate = self.sample_rate() as f32;
        for i in instances {
            if self.peer(*i).is_none() {
                continue;
            }
            let window = self.window(Some(*i));
            self.analyzers.entry(*i).or_insert_with(Analyzer::new).analyze(&window, rate, fps);
        }
    }

    pub fn analyzer(&self, instance: u64) -> Option<&Analyzer> {
        self.analyzers.get(&instance)
    }

    /// The host's transport, from the first track that's processing and reports a position.
    pub fn clock(&self, output_latency_ms: f32) -> Option<LiveClock> {
        let reader = self.reader.as_ref()?;
        let p = self.peers.iter().find(|p| p.active && p.block.is_some_and(|b| b.transport.beat.is_some()))?;
        Some(LiveClock {
            shared: reader.shared().clone(),
            slot: p.slot,
            output_latency_ns: (output_latency_ms.max(0.0) * 1e6) as u64,
        })
    }

    /// Names a track; the plugin keeps the name in the host's project.
    pub fn rename(&self, slot: usize, name: &str) {
        if let Some(r) = &self.reader {
            r.shared().rename(slot, name);
        }
    }
}

/// What a track is called in the app.
pub fn label(p: &Peer) -> String {
    if p.name.trim().is_empty() { format!("track {}", p.slot + 1) } else { p.name.trim().to_string() }
}

/// The MIDI input device a track's notes arrive from.
pub fn device_name(p: &Peer) -> String {
    format!("Live · {}", label(p))
}

/// The host's transport, read fresh wherever the clock is needed (the render thread).
#[derive(Clone)]
pub struct LiveClock {
    shared: Arc<Shared>,
    slot: usize,
    output_latency_ns: u64,
}

impl std::fmt::Debug for LiveClock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveClock").field("slot", &self.slot).finish()
    }
}

/// The host's transport for one moment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveTime {
    pub clock: Clock,
    pub playing: bool,
    pub bpm: Option<f64>,
    pub beats_per_bar: Option<u32>,
}

impl LiveClock {
    /// Reads slot `slot` of `shared`, taking blocks to be heard `output_latency_ns` after the
    /// block before them has played out.
    #[cfg(test)]
    pub fn new(shared: Arc<Shared>, slot: usize, output_latency_ns: u64) -> Self {
        Self { shared, slot, output_latency_ns }
    }

    /// Which slot it reads and with what latency: a new key means a new clock to hand out.
    pub fn key(&self) -> (usize, u64) {
        (self.slot, self.output_latency_ns)
    }

    /// The song position being heard at `at`. A block is heard once the one before it has
    /// played out (one block later) plus the interface's output latency.
    pub fn at(&self, at: Instant) -> Option<LiveTime> {
        let b = self.shared.block(self.slot)?;
        let beat = b.transport.beat?;
        let heard = b.at_ns + b.duration_ns() + self.output_latency_ns;
        let now_ns = feedback_bridge::now_ns();
        let target = if at >= Instant::now() {
            now_ns + (at - Instant::now()).as_nanos() as u64
        } else {
            now_ns.saturating_sub((Instant::now() - at).as_nanos() as u64)
        };
        let dt = if b.transport.playing { (target as f64 - heard as f64) * 1e-9 } else { 0.0 };
        let bpm = b.transport.tempo;
        let start_seconds = b.transport.samples.map_or(beat * 60.0 / bpm.unwrap_or(120.0), |s| s as f64 / b.sample_rate.max(1) as f64);
        Some(LiveTime {
            clock: Clock { beat: beat + dt * bpm.unwrap_or(120.0) / 60.0, seconds: start_seconds + dt },
            playing: b.transport.playing,
            bpm,
            // Bars of quarter notes, the way the app counts beats.
            beats_per_bar: b.transport.sig.filter(|s| s.1 > 0).map(|(n, d)| ((n as u32 * 4) / d as u32).max(1)),
        })
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use feedback_bridge::{Transport, Writer};

    #[test]
    fn the_clock_follows_the_host_from_when_its_blocks_are_heard() {
        let shared = Shared::open_named(&format!("Local\\FeedbackBridgeAppTest-{}", std::process::id())).unwrap();
        let mut w = Writer::claim(shared.clone(), 9, 48_000).unwrap();
        let t = Transport { playing: true, tempo: Some(120.0), beat: Some(32.0), samples: Some(48_000 * 16), sig: Some((6, 8)), ..Default::default() };
        w.block(&t, 480, &[0.0; 480], &[0.0; 480]);
        let clock = LiveClock { shared: shared.clone(), slot: w.slot(), output_latency_ns: 5_000_000 };
        let now = Instant::now();
        let a = clock.at(now).unwrap();
        // Just written: heard 10 ms (the block) + 5 ms from now, so a little before beat 32.
        assert!(a.clock.beat < 32.0 && a.clock.beat > 32.0 - 0.016 * 2.0, "{a:?}");
        let later = clock.at(now + Duration::from_millis(515)).unwrap();
        assert!((later.clock.beat - a.clock.beat - 1.03).abs() < 1e-3, "{later:?}");
        assert!((later.clock.seconds - a.clock.seconds - 0.515).abs() < 1e-3);
        assert_eq!(a.beats_per_bar, Some(3));
        // Stopped: it stays put.
        w.block(&Transport { playing: false, ..t }, 480, &[], &[]);
        assert_eq!(clock.at(now + Duration::from_secs(1)).unwrap().clock.beat, 32.0);
    }
}
