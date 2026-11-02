//! The Notes modulator (ADR-52): turns modulation signals into notes. Its inputs are routes
//! like any other modulator's, sorted into four slots by the route's `axis`: pitch (0),
//! gate (1), velocity (2) and length (3, overriding the `length` setting; ADR-55). Pitch picks a degree of a scale across a range; the gate decides
//! whether a step sounds. Notes are generated on the audio thread (sample-accurate, identical
//! in offline export) and go to an instrument in the graph or out of a MIDI port. With
//! `Timing::Hits` they come from a script's `hit(pitch, velocity)` calls instead (ADR-57),
//! polyphonically.

use serde::{Deserialize, Serialize};

use crate::graph::NodeId;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Scale {
    Chromatic,
    Major,
    Minor,
    Dorian,
    Phrygian,
    Lydian,
    Mixolydian,
    HarmonicMinor,
    PentatonicMajor,
    PentatonicMinor,
    Blues,
    WholeTone,
}

impl Scale {
    pub const ALL: [Scale; 12] = [
        Scale::PentatonicMinor,
        Scale::PentatonicMajor,
        Scale::Minor,
        Scale::Major,
        Scale::Dorian,
        Scale::Phrygian,
        Scale::Lydian,
        Scale::Mixolydian,
        Scale::HarmonicMinor,
        Scale::Blues,
        Scale::WholeTone,
        Scale::Chromatic,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Scale::Chromatic => "chromatic",
            Scale::Major => "major",
            Scale::Minor => "minor",
            Scale::Dorian => "dorian",
            Scale::Phrygian => "phrygian",
            Scale::Lydian => "lydian",
            Scale::Mixolydian => "mixolydian",
            Scale::HarmonicMinor => "harm. minor",
            Scale::PentatonicMajor => "penta major",
            Scale::PentatonicMinor => "penta minor",
            Scale::Blues => "blues",
            Scale::WholeTone => "whole tone",
        }
    }

    /// Semitones above the root that belong to the scale.
    fn steps(self) -> &'static [u8] {
        match self {
            Scale::Chromatic => &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
            Scale::Major => &[0, 2, 4, 5, 7, 9, 11],
            Scale::Minor => &[0, 2, 3, 5, 7, 8, 10],
            Scale::Dorian => &[0, 2, 3, 5, 7, 9, 10],
            Scale::Phrygian => &[0, 1, 3, 5, 7, 8, 10],
            Scale::Lydian => &[0, 2, 4, 6, 7, 9, 11],
            Scale::Mixolydian => &[0, 2, 4, 5, 7, 9, 10],
            Scale::HarmonicMinor => &[0, 2, 3, 5, 7, 8, 11],
            Scale::PentatonicMajor => &[0, 2, 4, 7, 9],
            Scale::PentatonicMinor => &[0, 3, 5, 7, 10],
            Scale::Blues => &[0, 3, 5, 6, 7, 10],
            Scale::WholeTone => &[0, 2, 4, 6, 8, 10],
        }
    }

    fn contains(self, root: u8, note: u8) -> bool {
        self.steps().contains(&((note + 12 - root % 12) % 12))
    }
}

pub const NOTE_NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];

pub fn note_name(n: u8) -> String {
    format!("{}{}", NOTE_NAMES[(n % 12) as usize], n as i32 / 12 - 1)
}

/// When notes are played.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub enum Timing {
    /// One note every N beats (if the gate is open), lasting `length` of the step.
    Every(f32),
    /// A new note whenever the quantised pitch changes, held until the next one.
    OnChange,
    /// A note for every `hit(pitch, velocity)` of the script routed in, lasting `length`
    /// beats, up to `POLY` at once.
    Hits,
}

/// Notes a generator can hold at once (`Timing::Hits`).
pub const POLY: usize = 16;

/// Where the notes go.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize, Default)]
pub enum Target {
    #[default]
    None,
    /// An instrument in the graph.
    Instrument(NodeId),
    /// A MIDI output port (another app such as Live, through a loopback port).
    Port(String),
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Notes {
    pub timing: Timing,
    pub scale: Scale,
    /// Pitch class of the scale's root (0 = C).
    pub root: u8,
    /// Lowest note (MIDI number).
    pub low: u8,
    /// Range in semitones above `low`.
    pub range: u8,
    /// Fraction of the step a note lasts (`Every`), or beats (`Hits`).
    pub length: f32,
    /// MIDI channel, 0..15.
    pub channel: u8,
    /// How far the velocity input reaches down: 1 = the full range, 0.6 = velocities from
    /// 40% up (so a low input stays audible).
    #[serde(default = "full")]
    pub dynamics: f32,
    pub target: Target,
}

impl Default for Notes {
    fn default() -> Self {
        Self {
            timing: Timing::Every(0.25),
            scale: Scale::PentatonicMinor,
            root: 9,
            low: 57,
            range: 24,
            length: 0.5,
            channel: 0,
            dynamics: 1.0,
            target: Target::None,
        }
    }
}

impl Notes {
    /// The note for a pitch input (0..1 spreads over the scale degrees in range).
    pub fn quantize(&self, pitch: f32) -> u8 {
        let hi = (self.low as u16 + self.range as u16).min(127) as u8;
        let count = (self.low..=hi).filter(|n| self.scale.contains(self.root, *n)).count();
        if count == 0 {
            return self.low;
        }
        let k = (pitch.clamp(0.0, 1.0) * (count - 1) as f32).round() as usize;
        (self.low..=hi).filter(|n| self.scale.contains(self.root, *n)).nth(k).unwrap_or(self.low)
    }

    pub fn velocity(&self, v: Option<f32>) -> u8 {
        let d = self.dynamics.clamp(0.0, 1.0);
        v.map_or(100, |v| ((1.0 - d + d * v.clamp(0.0, 1.0)) * 126.0).round() as u8 + 1)
    }

    pub fn gate_open(gate: Option<f32>) -> bool {
        gate.is_none_or(|g| g > 0.5)
    }

    /// Note length as a fraction of the step: the length input when routed, else the setting.
    pub fn length_with(&self, input: Option<f32>) -> f32 {
        input.unwrap_or(self.length).clamp(0.05, 1.0)
    }

    /// How long a note lasts, for display.
    pub fn length_label(&self) -> String {
        match self.timing {
            Timing::Hits => format!("len {:.2} beat", self.length.clamp(0.05, 1.0)),
            _ => format!("len {:.0}%", self.length * 100.0),
        }
    }

    /// The output as a modulator: a decaying hit on each note (`Every`), or the gate
    /// (`OnChange`). Uses the gate as it is now.
    pub fn envelope(&self, beat: f64, gate: Option<f32>, length: Option<f32>) -> f32 {
        if !Self::gate_open(gate) {
            return 0.0;
        }
        match self.timing {
            Timing::Every(rate) => {
                let f = (beat / rate.max(1e-3) as f64).rem_euclid(1.0) as f32;
                let len = self.length_with(length);
                if f < len { 1.0 - f / len } else { 0.0 }
            }
            Timing::OnChange => 1.0,
            Timing::Hits => 0.0,
        }
    }
}

fn full() -> f32 {
    1.0
}

/// Where the audio thread sends a generator's notes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dest {
    /// An engine slot.
    Slot(usize),
    /// Index into the program's port names.
    Port(u16),
}

/// A generator's playing state on the audio thread. Kept across program swaps (by modulator
/// id) so held notes are never orphaned.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NoteState {
    pub id: NodeId,
    pub dest: Dest,
    pub channel: u8,
    /// The sounding note and the beat its note-off is due (infinite for `OnChange`).
    pub held: Option<(u8, f64)>,
    /// Index of the last step played (`Every`).
    pub last_step: i64,
    /// Where the previous block ended, to notice transport jumps.
    pub prev_end: f64,
    /// `Hits`: sounding notes and the beat each one's note-off is due.
    pub voices: [Option<(u8, f64)>; POLY],
}

impl NoteState {
    pub fn new(id: NodeId, dest: Dest, channel: u8) -> Self {
        Self { id, dest, channel, held: None, last_step: i64::MIN, prev_end: f64::NAN, voices: [None; POLY] }
    }

    fn off(&mut self, offset: usize, emit: &mut impl FnMut(Dest, [u8; 3], usize)) {
        if let Some((note, _)) = self.held.take() {
            emit(self.dest, [0x80 | self.channel, note, 0], offset);
        }
    }

    /// Releases whatever is sounding.
    pub fn silence(&mut self, emit: &mut impl FnMut(Dest, [u8; 3], usize)) {
        self.off(0, emit);
        for v in &mut self.voices {
            if let Some((note, _)) = v.take() {
                emit(self.dest, [0x80 | self.channel, note, 0], 0);
            }
        }
    }

    /// Releases the voices due before `beat`, earliest first.
    fn release_due(&mut self, beat: f64, at: &impl Fn(f64) -> usize, emit: &mut impl FnMut(Dest, [u8; 3], usize)) {
        loop {
            let due = self
                .voices
                .iter()
                .enumerate()
                .filter_map(|(i, v)| v.filter(|v| v.1 < beat).map(|v| (i, v)))
                .min_by(|a, b| a.1 .1.total_cmp(&b.1 .1));
            let Some((i, (note, off))) = due else { return };
            emit(self.dest, [0x80 | self.channel, note, 0], at(off));
            self.voices[i] = None;
        }
    }

    /// `Timing::Hits`: plays one block's hits, each (frame offset, pitch 0..1, velocity 0..1).
    /// A negative pitch uses the pitch input instead.
    #[allow(clippy::too_many_arguments)]
    pub fn hits_block(
        &mut self,
        notes: &Notes,
        inputs: [Option<f32>; 4],
        hits: &[(usize, f32, f32)],
        beat: f64,
        span: f64,
        frames: usize,
        playing: bool,
        emit: &mut impl FnMut(Dest, [u8; 3], usize),
    ) {
        let end = beat + span;
        let at = |b: f64| -> usize {
            if span <= 0.0 { 0 } else { (((b - beat) / span) * frames as f64).clamp(0.0, frames.saturating_sub(1) as f64) as usize }
        };
        let jumped = !(beat - self.prev_end).abs().le(&(span.max(1e-9) * 0.5 + 1e-9));
        self.prev_end = end;
        // Left over from another timing, a stop or a jump.
        if self.held.is_some() || !playing || jumped {
            self.silence(emit);
        }
        if !playing {
            return;
        }
        let len = notes.length_with(inputs[3]).max(0.02) as f64;
        for &(offset, pitch, velocity) in hits {
            let t = beat + span * offset as f64 / frames.max(1) as f64;
            self.release_due(t, &at, emit);
            let note = notes.quantize(if pitch < 0.0 { inputs[0].unwrap_or(0.0) } else { pitch });
            // The same note again restarts it; otherwise a free voice, or the one ending soonest.
            let slot = match self.voices.iter().position(|v| v.is_some_and(|v| v.0 == note)) {
                Some(i) => i,
                None => match self.voices.iter().position(Option::is_none) {
                    Some(i) => i,
                    None => (0..POLY).min_by(|a, b| self.voices[*a].unwrap().1.total_cmp(&self.voices[*b].unwrap().1)).unwrap(),
                },
            };
            if let Some((old, _)) = self.voices[slot].take() {
                emit(self.dest, [0x80 | self.channel, old, 0], offset);
            }
            emit(self.dest, [0x90 | self.channel, note, notes.velocity(Some(velocity))], offset);
            self.voices[slot] = Some((note, t + len));
        }
        self.release_due(end, &at, emit);
    }

    /// Plays one block `[beat, beat + span)` of `frames` frames, with the generator's inputs
    /// as they are at the block start.
    pub fn block(
        &mut self,
        notes: &Notes,
        inputs: [Option<f32>; 4],
        beat: f64,
        span: f64,
        frames: usize,
        playing: bool,
        emit: &mut impl FnMut(Dest, [u8; 3], usize),
    ) {
        let end = beat + span;
        let at = |b: f64| -> usize {
            if span <= 0.0 { 0 } else { (((b - beat) / span) * frames as f64).clamp(0.0, frames.saturating_sub(1) as f64) as usize }
        };
        let jumped = !(beat - self.prev_end).abs().le(&(span.max(1e-9) * 0.5 + 1e-9));
        self.prev_end = end;
        if !playing {
            self.off(0, emit);
            self.last_step = i64::MIN;
            return;
        }
        let gate = Notes::gate_open(inputs[1]);
        let pitch = inputs[0].unwrap_or(0.0);
        let velocity = notes.velocity(inputs[2]);
        match notes.timing {
            // Played by `hits_block`; nothing to do without hits.
            Timing::Hits => self.silence(emit),
            Timing::OnChange => {
                if !gate {
                    self.off(0, emit);
                    return;
                }
                let note = notes.quantize(pitch);
                if self.held.map(|h| h.0) != Some(note) {
                    self.off(0, emit);
                    emit(self.dest, [0x90 | self.channel, note, velocity], 0);
                    self.held = Some((note, f64::INFINITY));
                }
            }
            Timing::Every(rate) => {
                let rate = rate.max(1e-3) as f64;
                if jumped || self.last_step == i64::MIN {
                    // Start (or restart after a jump) at the first boundary in this block.
                    self.off(0, emit);
                    self.last_step = (beat / rate).ceil() as i64 - 1;
                }
                if self.held.is_some_and(|h| h.1.is_infinite()) {
                    self.off(0, emit); // left over from OnChange
                }
                loop {
                    let t_step = (self.last_step + 1) as f64 * rate;
                    let t_off = self.held.map_or(f64::INFINITY, |h| h.1);
                    let t = t_step.min(t_off);
                    if t >= end {
                        break;
                    }
                    if t_off <= t_step {
                        self.off(at(t_off), emit);
                        continue;
                    }
                    self.last_step += 1;
                    self.off(at(t_step), emit);
                    if gate {
                        let note = notes.quantize(pitch);
                        emit(self.dest, [0x90 | self.channel, note, velocity], at(t_step));
                        let len = notes.length_with(inputs[3]) as f64 * rate;
                        self.held = Some((note, t_step + len));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantizes_across_scale_degrees() {
        let n = Notes { scale: Scale::Major, root: 0, low: 60, range: 12, ..Default::default() };
        // C major from C4 to C5: 8 notes.
        assert_eq!(n.quantize(0.0), 60);
        assert_eq!(n.quantize(1.0), 72);
        assert_eq!(n.quantize(1.0 / 7.0), 62);
        assert_eq!(n.quantize(0.5), 67); // degree 3.5 rounds to 4 (C D E F G) → G
        let p = Notes { scale: Scale::PentatonicMinor, root: 9, low: 57, range: 12, ..Default::default() };
        let all: Vec<u8> = (0..=5).map(|i| p.quantize(i as f32 / 5.0)).collect();
        assert_eq!(all, vec![57, 60, 62, 64, 67, 69]); // A C D E G A
        assert_eq!(note_name(60), "C4");
        let soft = Notes { dynamics: 0.6, ..Default::default() };
        assert_eq!(soft.velocity(Some(0.0)), 51);
        assert_eq!(soft.velocity(Some(1.0)), 127);
        assert_eq!(soft.velocity(None), 100);
    }

    #[test]
    fn every_plays_on_the_beat_with_lengths() {
        let notes = Notes { timing: Timing::Every(1.0), length: 0.5, scale: Scale::Chromatic, root: 0, low: 60, range: 12, ..Default::default() };
        let mut st = NoteState::new(1, Dest::Slot(3), 0);
        let mut events = Vec::new();
        // Blocks of a quarter beat, 100 frames each, over two beats.
        for i in 0..8 {
            let beat = i as f64 * 0.25;
            st.block(&notes, [Some(0.0), None, None, None], beat, 0.25, 100, true, &mut |d, m, o| events.push((beat, d, m, o)));
        }
        let ons: Vec<f64> = events.iter().filter(|e| e.2[0] == 0x90).map(|e| e.0).collect();
        let offs: Vec<f64> = events.iter().filter(|e| e.2[0] == 0x80).map(|e| e.0).collect();
        assert_eq!(ons, vec![0.0, 1.0]);
        assert_eq!(offs, vec![0.5, 1.5]);
        assert!(events.iter().all(|e| e.1 == Dest::Slot(3) && e.3 == 0));
    }

    #[test]
    fn gate_and_offsets() {
        let notes = Notes { timing: Timing::Every(0.5), length: 1.0, ..Default::default() };
        let mut st = NoteState::new(1, Dest::Slot(0), 2);
        let mut events = Vec::new();
        // One block spanning beats 0.2..1.2: steps at 0.5 and 1.0 land 30% and 80% in.
        st.prev_end = 0.2;
        st.last_step = 0;
        st.block(&notes, [Some(1.0), Some(1.0), Some(1.0), None], 0.2, 1.0, 1000, true, &mut |_, m, o| events.push((m, o)));
        assert_eq!(events[0], ([0x92, notes.quantize(1.0), 127], 300));
        assert_eq!(events[1].0[0], 0x82);
        assert_eq!(events[1].1, 800);
        assert_eq!(events[2].0[0], 0x92);
        // Gate closed: the held note ends at the next step and nothing new starts.
        events.clear();
        st.block(&notes, [Some(1.0), Some(0.0), None, None], 1.2, 1.0, 1000, true, &mut |_, m, o| events.push((m, o)));
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].0[0], 0x82);
    }

    #[test]
    fn length_input_overrides_the_setting() {
        let notes = Notes { timing: Timing::Every(1.0), length: 0.5, ..Default::default() };
        let mut st = NoteState::new(1, Dest::Slot(0), 0);
        let mut offs = Vec::new();
        st.block(&notes, [Some(0.0), None, None, Some(0.25)], 0.0, 1.0, 1000, true, &mut |_, m, o| {
            if m[0] & 0xf0 == 0x80 {
                offs.push(o)
            }
        });
        assert_eq!(offs, vec![250], "a quarter of the step, not half");
        assert_eq!(notes.envelope(0.3, None, Some(0.25)), 0.0);
        assert!(notes.envelope(0.3, None, None) > 0.0);
    }

    #[test]
    fn hits_are_polyphonic_with_lengths() {
        let notes = Notes { timing: Timing::Hits, length: 0.5, scale: Scale::Chromatic, root: 0, low: 60, range: 12, ..Default::default() };
        let mut st = NoteState::new(1, Dest::Slot(0), 0);
        let mut ev = Vec::new();
        // A beat of 1000 frames: a chord of two at frame 0, the first note again at 250.
        let hits = [(0, 0.0, 1.0), (0, 1.0, 0.5), (250, 0.0, 1.0)];
        st.hits_block(&notes, [None; 4], &hits, 0.0, 1.0, 1000, true, &mut |_, m, o| ev.push((m[0] & 0xf0, m[1], o)));
        assert_eq!(
            ev,
            vec![
                (0x90, 60, 0),
                (0x90, 72, 0),
                (0x80, 60, 250), // restarted
                (0x90, 60, 250),
                (0x80, 72, 500), // half a beat
                (0x80, 60, 750),
            ]
        );
        // Stopping releases whatever still sounds.
        ev.clear();
        st.hits_block(&notes, [None; 4], &[(900, 0.5, 1.0)], 1.0, 1.0, 1000, true, &mut |_, m, o| ev.push((m[0] & 0xf0, m[1], o)));
        st.hits_block(&notes, [None; 4], &[], 2.0, 1.0, 1000, false, &mut |_, m, o| ev.push((m[0] & 0xf0, m[1], o)));
        assert_eq!(ev.last().map(|e| e.0), Some(0x80));
        assert!(st.voices.iter().all(Option::is_none));
        // More hits than voices steal the one ending soonest.
        let many: Vec<_> = (0..POLY + 2).map(|i| (i, i as f32 / 20.0, 1.0)).collect();
        let notes = Notes { range: 48, ..notes };
        let mut st = NoteState::new(1, Dest::Slot(0), 0);
        let mut ons = 0;
        st.hits_block(&notes, [None; 4], &many, 0.0, 0.01, 1000, true, &mut |_, m, _| ons += (m[0] & 0xf0 == 0x90) as usize);
        assert_eq!(ons, POLY + 2);
        assert_eq!(st.voices.iter().filter(|v| v.is_some()).count(), POLY);
    }

    #[test]
    fn on_change_holds_until_the_pitch_moves() {
        let notes = Notes { timing: Timing::OnChange, scale: Scale::Chromatic, root: 0, low: 60, range: 12, ..Default::default() };
        let mut st = NoteState::new(1, Dest::Port(0), 0);
        let mut events = Vec::new();
        for (i, p) in [0.0, 0.01, 0.5, 0.5].iter().enumerate() {
            st.block(&notes, [Some(*p), None, None, None], i as f64, 1.0, 64, true, &mut |_, m, _| events.push(m));
        }
        assert_eq!(events, vec![[0x90, 60, 100], [0x80, 60, 0], [0x90, 66, 100]]);
        events.clear();
        st.block(&notes, [Some(0.5), None, None, None], 4.0, 1.0, 64, false, &mut |_, m, _| events.push(m));
        assert_eq!(events, vec![[0x80, 66, 0]], "stopping the transport releases");
    }
}
