//! MIDI devices: opens every input port (rescanning for hot-plug), sends feedback to the
//! matching output ports with rate limiting, and runs a MIDI clock thread.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use midir::{Ignore, MidiInput, MidiInputConnection, MidiOutput, MidiOutputConnection};

use crate::mapping::Message;

/// A message from a device.
#[derive(Clone, Debug)]
pub struct InEvent {
    pub device: String,
    pub msg: Message,
}

#[derive(Clone, PartialEq, Debug)]
pub enum PortStatus {
    Open,
    /// Couldn't open it, usually because another app (e.g. Live) has it.
    Busy(String),
    /// Switched off by the user.
    Off,
}

/// Feedback for one control goes out at most this often; the latest value always gets sent.
const FEEDBACK_INTERVAL: Duration = Duration::from_millis(33);

type Outputs = Arc<Mutex<HashMap<String, MidiOutputConnection>>>;

pub struct MidiHub {
    inputs: HashMap<String, MidiInputConnection<()>>,
    outputs: Outputs,
    /// Every input port seen on the last scan, with its state.
    pub input_status: Vec<(String, PortStatus)>,
    pub output_names: Vec<String>,
    tx: flume::Sender<InEvent>,
    /// (output, status, data1) -> (last value sent, when), and values waiting for the
    /// rate limit.
    sent: HashMap<(String, u8, u8), (u8, Instant)>,
    pending: HashMap<(String, u8, u8), u8>,
    clock: Arc<Mutex<ClockShared>>,
    /// Instruments' MIDI goes straight from the device threads to the audio thread.
    engine_midi: Option<crate::engine::MidiQueue>,
    /// Stable small ids for input ports (instruments filter on these).
    port_ids: HashMap<String, u16>,
}

impl MidiHub {
    pub fn new(engine_midi: Option<crate::engine::MidiQueue>) -> (Self, flume::Receiver<InEvent>) {
        let (tx, rx) = flume::unbounded();
        let outputs: Outputs = Arc::default();
        let clock = Arc::new(Mutex::new(ClockShared::default()));
        spawn_clock(clock.clone(), outputs.clone());
        let hub = Self {
            inputs: HashMap::new(),
            outputs,
            input_status: Vec::new(),
            output_names: Vec::new(),
            tx,
            sent: HashMap::new(),
            pending: HashMap::new(),
            clock,
            engine_midi,
            port_ids: HashMap::new(),
        };
        (hub, rx)
    }

    /// Opens new ports and drops vanished ones. Returns true if anything changed. Ports that
    /// failed to open are retried on every scan, so a device freed by another app comes in.
    pub fn rescan(&mut self, disabled: &[String]) -> bool {
        let Ok(probe) = MidiInput::new("feedback-scan") else { return false };
        let names: Vec<String> = probe.ports().iter().filter_map(|p| probe.port_name(p).ok()).collect();
        let before = self.input_status.clone();

        self.inputs.retain(|name, _| names.contains(name) && !disabled.contains(name));
        let mut status = Vec::new();
        for name in &names {
            if disabled.contains(name) {
                status.push((name.clone(), PortStatus::Off));
                continue;
            }
            if self.inputs.contains_key(name) {
                status.push((name.clone(), PortStatus::Open));
                continue;
            }
            status.push((name.clone(), match self.open_input(name) {
                Ok(conn) => {
                    self.inputs.insert(name.clone(), conn);
                    PortStatus::Open
                }
                Err(e) => PortStatus::Busy(e),
            }));
        }
        self.input_status = status;

        if let Ok(probe) = MidiOutput::new("feedback-scan") {
            let outs: Vec<String> = probe.ports().iter().filter_map(|p| probe.port_name(p).ok()).collect();
            let mut outputs = self.outputs.lock().unwrap();
            outputs.retain(|name, _| outs.contains(name));
            self.output_names = outs;
        }
        before != self.input_status
    }

    /// Where input messages go, for inputs that aren't ports (Live through the bridge).
    pub fn sender(&self) -> flume::Sender<InEvent> {
        self.tx.clone()
    }

    /// The id the audio thread knows this input port by.
    pub fn port_id(&mut self, name: &str) -> u16 {
        let next = self.port_ids.len() as u16;
        *self.port_ids.entry(name.to_string()).or_insert(next)
    }

    fn open_input(&mut self, name: &str) -> Result<MidiInputConnection<()>, String> {
        let port_id = self.port_id(name);
        let engine = self.engine_midi.clone();
        let mut input = MidiInput::new("feedback").map_err(|e| e.to_string())?;
        input.ignore(Ignore::All);
        let port = input
            .ports()
            .into_iter()
            .find(|p| input.port_name(p).ok().as_deref() == Some(name))
            .ok_or("port vanished")?;
        let tx = self.tx.clone();
        let device = name.to_string();
        input
            .connect(
                &port,
                "feedback-in",
                move |_, bytes, _| {
                    if let (Some(q), Some(&status)) = (&engine, bytes.first()) {
                        if (0x80..0xf0).contains(&status) {
                            let mut msg = [0u8; 3];
                            for (m, b) in msg.iter_mut().zip(bytes) {
                                *m = *b;
                            }
                            let _ = q.push(crate::engine::RtMidi { port: port_id, msg });
                        }
                    }
                    if let Some(msg) = Message::parse(bytes) {
                        let _ = tx.send(InEvent { device: device.clone(), msg });
                    }
                },
                (),
            )
            .map_err(|e| e.to_string())
    }

    /// The output port that talks to the same device as `input` (Windows names the n-th
    /// port pair "MIDIIN2 (X)" / "MIDIOUT2 (X)"; the first pair shares one name).
    pub fn output_for(&self, input: &str) -> Option<String> {
        let guess = input.replacen("MIDIIN", "MIDIOUT", 1);
        self.output_names.iter().find(|o| **o == guess).cloned()
    }

    fn with_output<R>(&self, name: &str, f: impl FnOnce(&mut MidiOutputConnection) -> R) -> Option<R> {
        let mut outputs = self.outputs.lock().unwrap();
        if !outputs.contains_key(name) {
            let out = MidiOutput::new("feedback").ok()?;
            let port = out.ports().into_iter().find(|p| out.port_name(p).ok().as_deref() == Some(name))?;
            let conn = out.connect(&port, "feedback-out").ok()?;
            outputs.insert(name.to_string(), conn);
        }
        outputs.get_mut(name).map(f)
    }

    /// Sends messages to an output port now (opening it the first time). Ports that aren't
    /// there are skipped without trying to open them.
    pub fn send(&self, output: &str, msgs: &[[u8; 3]]) {
        if !self.output_names.iter().any(|o| o == output) {
            return;
        }
        self.with_output(output, |c| {
            for m in msgs {
                let _ = c.send(m);
            }
        });
    }

    /// Queues LED/fader feedback for the device behind `input`. Only changes are sent, and
    /// each control at most every 33 ms (the newest value wins).
    pub fn feedback(&mut self, input: &str, msg: [u8; 3]) {
        let Some(output) = self.output_for(input) else { return };
        let key = (output, msg[0], msg[1]);
        if self.sent.get(&key).is_some_and(|(v, _)| *v == msg[2]) {
            self.pending.remove(&key);
            return;
        }
        self.pending.insert(key, msg[2]);
    }

    /// Sends queued feedback whose rate limit has passed. Call once per frame.
    pub fn flush(&mut self) {
        let now = Instant::now();
        let due: Vec<((String, u8, u8), u8)> = self
            .pending
            .iter()
            .filter(|(k, _)| self.sent.get(*k).is_none_or(|(_, at)| now - *at >= FEEDBACK_INTERVAL))
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        for (key, value) in due {
            self.pending.remove(&key);
            self.with_output(&key.0, |c| {
                let _ = c.send(&[key.1, key.2, value]);
            });
            self.sent.insert(key, (value, now));
        }
    }

    /// Forget what was sent, so everything is re-sent (after a device reconnects).
    pub fn resend_all(&mut self) {
        self.sent.clear();
    }

    /// Sends notes the audio thread generated for output ports (Notes modulators) from a
    /// thread of their own, polling every millisecond. `ports` names the program's ports.
    pub fn forward_notes(&self, queue: crate::engine::MidiQueue, ports: Arc<Mutex<Vec<String>>>) {
        let outputs = self.outputs.clone();
        std::thread::Builder::new()
            .name("notes-out".into())
            .spawn(move || {
                loop {
                    while let Some(ev) = queue.pop() {
                        let Some(name) = ports.lock().unwrap().get(ev.port as usize).cloned() else { continue };
                        let mut outs = outputs.lock().unwrap();
                        if !outs.contains_key(&name) {
                            let Ok(out) = MidiOutput::new("feedback") else { continue };
                            let Some(port) =
                                out.ports().into_iter().find(|p| out.port_name(p).ok().as_deref() == Some(name.as_str()))
                            else {
                                continue;
                            };
                            let Ok(conn) = out.connect(&port, "feedback-notes") else { continue };
                            outs.insert(name.clone(), conn);
                        }
                        if let Some(c) = outs.get_mut(&name) {
                            let _ = c.send(&ev.msg);
                        }
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            })
            .expect("spawn notes-out thread");
    }

    /// Publishes the transport for the clock thread (call every frame).
    pub fn set_clock(&self, state: ClockShared) {
        *self.clock.lock().unwrap() = state;
    }
}

/// The transport as the clock thread sees it.
#[derive(Clone, Default)]
pub struct ClockShared {
    /// Output ports that get clock.
    pub ports: Vec<String>,
    pub playing: bool,
    pub bpm: f64,
    /// Beat at `at`.
    pub beat: f64,
    pub at: Option<Instant>,
}

/// 24 pulses per quarter note, plus Start/Continue/Stop and song position on transport
/// changes. Runs its own thread so ticks don't wait for frames.
fn spawn_clock(shared: Arc<Mutex<ClockShared>>, outputs: Outputs) {
    std::thread::Builder::new()
        .name("midi-clock".into())
        .spawn(move || {
            let mut was_playing = false;
            let mut last_tick: Option<i64> = None;
            let mut free_next = Instant::now();
            loop {
                let s = shared.lock().unwrap().clone();
                let (Some(at), false) = (s.at, s.ports.is_empty()) else {
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                };
                let bpm = s.bpm.max(1.0);
                let tick_len = Duration::from_secs_f64(60.0 / bpm / 24.0);
                let send = |bytes: &[u8]| {
                    let mut outs = outputs.lock().unwrap();
                    for p in &s.ports {
                        if let Some(c) = outs.get_mut(p) {
                            let _ = c.send(bytes);
                        }
                    }
                };
                if s.playing != was_playing {
                    if s.playing {
                        // Song position is in sixteenths.
                        let spp = (s.beat.max(0.0) * 4.0).round() as u16 & 0x3fff;
                        send(&[0xf2, (spp & 0x7f) as u8, (spp >> 7) as u8]);
                        send(&[if spp == 0 { 0xfa } else { 0xfb }]);
                        last_tick = None;
                    } else {
                        send(&[0xfc]);
                    }
                    was_playing = s.playing;
                }
                let now = Instant::now();
                if s.playing {
                    // Follow the transport's beat so ticks stay locked to it (and to Link).
                    let beat = s.beat + (now - at).as_secs_f64() * bpm / 60.0;
                    let tick = (beat * 24.0).floor() as i64;
                    match last_tick {
                        Some(t) if tick > t => {
                            for _ in t..tick.min(t + 4) {
                                send(&[0xf8]);
                            }
                            last_tick = Some(tick);
                        }
                        None => last_tick = Some(tick),
                        _ => {}
                    }
                    let next_beat = (tick + 1) as f64 / 24.0;
                    let wait = ((next_beat - beat) * 60.0 / bpm).clamp(0.0, 0.05);
                    std::thread::sleep(Duration::from_secs_f64(wait));
                } else {
                    // Stopped: keep ticking at the tempo so gear can show it.
                    if now >= free_next {
                        send(&[0xf8]);
                        free_next = (free_next + tick_len).max(now);
                    }
                    std::thread::sleep((free_next - Instant::now().min(free_next)).min(Duration::from_millis(50)));
                }
            }
        })
        .expect("spawn midi clock");
}

#[cfg(test)]
mod tests {
    /// Lists every port and whether it opened. Hardware-dependent, so ignored by default:
    /// `cargo test midi::tests::ports -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn ports() {
        let (mut hub, rx) = super::MidiHub::new(None);
        hub.rescan(&[]);
        for (name, status) in &hub.input_status {
            println!("in  {name}: {status:?} -> out {:?}", hub.output_for(name));
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
        println!("{} messages in 0.5 s", rx.len());
    }
}
