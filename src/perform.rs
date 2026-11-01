//! Performance: recorded takes, scenes and the arrangement, all on the transport's beat
//! timeline. Pure data and timing logic; the app records into it and plays it back, and
//! export replays it frame-exactly.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::graph::{NodeId, ParamId};

/// Something that happened during a performance.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum RecEvent {
    /// A control's base value (from the mouse, MIDI, a snapshot or a scene).
    Param { id: ParamId, value: [f32; 2] },
    /// An envelope was fired.
    Fire(NodeId),
    /// A MIDI channel message for instruments, from an input port (by name).
    Midi { port: String, msg: [u8; 3] },
    /// The background node changed.
    Background(Option<NodeId>),
    /// A scene was launched.
    Scene(usize),
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct TimedEvent {
    pub beat: f64,
    pub event: RecEvent,
}

/// A recorded performance.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct Take {
    pub name: String,
    /// Sorted by beat.
    pub events: Vec<TimedEvent>,
    /// Beat the recording ended at.
    pub length: f64,
    /// Control values when recording started, so playback and export start from the same
    /// state.
    #[serde(default)]
    pub initial: HashMap<ParamId, [f32; 2]>,
    /// Microphone recorded alongside (WAV, relative to the project), if any.
    #[serde(default)]
    pub audio: Option<String>,
    /// Glide between control keyframes instead of stepping.
    #[serde(default)]
    pub smooth: bool,
}

impl Take {
    /// Adds an event at `beat` (recording appends in order; out-of-order inserts are sorted).
    pub fn push(&mut self, beat: f64, event: RecEvent) {
        let at = self.events.partition_point(|e| e.beat <= beat);
        self.events.insert(at, TimedEvent { beat, event });
        self.length = self.length.max(beat);
    }

    /// Events in `(from, to]`, for playback stepping a frame or block at a time.
    pub fn between(&self, from: f64, to: f64) -> &[TimedEvent] {
        let a = self.events.partition_point(|e| e.beat <= from);
        let b = self.events.partition_point(|e| e.beat <= to);
        &self.events[a..b.max(a)]
    }

    /// The state at `beat`: control values, the latest fire of each envelope, the background.
    /// What export uses so every frame is reproducible without stepping through time.
    pub fn state_at(&self, beat: f64) -> TakeState {
        let mut s = TakeState { params: self.initial.clone(), ..Default::default() };
        let upto = self.events.partition_point(|e| e.beat <= beat);
        // Last keyframe at or before `beat` per control, for gliding to the next one.
        let mut last: HashMap<ParamId, (f64, [f32; 2])> = HashMap::new();
        for e in &self.events[..upto] {
            match &e.event {
                RecEvent::Param { id, value } => {
                    s.params.insert(*id, *value);
                    last.insert(*id, (e.beat, *value));
                }
                RecEvent::Fire(m) => {
                    s.fired.insert(*m, e.beat);
                }
                RecEvent::Background(b) => s.background = Some(*b),
                RecEvent::Midi { .. } | RecEvent::Scene(_) => {}
            }
        }
        if self.smooth {
            for (id, (b0, v0)) in last {
                let next = self.events[upto..].iter().find_map(|e| match &e.event {
                    RecEvent::Param { id: i, value } if *i == id => Some((e.beat, *value)),
                    _ => None,
                });
                if let Some((b1, v1)) = next {
                    let t = ((beat - b0) / (b1 - b0).max(1e-9)) as f32;
                    s.params.insert(id, [v0[0] + (v1[0] - v0[0]) * t, v0[1] + (v1[1] - v0[1]) * t]);
                }
            }
        }
        s
    }

    /// Control keyframes as (event index, beat, value) for one control (timeline editing).
    pub fn keyframes(&self, id: ParamId) -> Vec<(usize, f64, [f32; 2])> {
        self.events
            .iter()
            .enumerate()
            .filter_map(|(i, e)| match &e.event {
                RecEvent::Param { id: p, value } if *p == id => Some((i, e.beat, *value)),
                _ => None,
            })
            .collect()
    }

    /// Moves event `index` to `beat` (keeping the list sorted); returns its new index.
    pub fn move_event(&mut self, index: usize, beat: f64) -> usize {
        if index >= self.events.len() {
            return index;
        }
        let mut e = self.events.remove(index);
        e.beat = beat.max(0.0);
        let at = self.events.partition_point(|x| x.beat <= e.beat);
        self.events.insert(at, e);
        self.length = self.length.max(beat);
        at
    }

    /// Note and controller messages as (beat, port, message), for the audio engine.
    pub fn midi(&self) -> Vec<(f64, String, [u8; 3])> {
        self.events
            .iter()
            .filter_map(|e| match &e.event {
                RecEvent::Midi { port, msg } => Some((e.beat, port.clone(), *msg)),
                _ => None,
            })
            .collect()
    }
}

#[derive(Clone, Default, Debug, PartialEq)]
pub struct TakeState {
    pub params: HashMap<ParamId, [f32; 2]>,
    /// Envelope -> beat it was last fired at.
    pub fired: HashMap<NodeId, f64>,
    /// `Some(x)` if the take set the background (to `x`).
    pub background: Option<Option<NodeId>>,
}

/// A launchable state: control values, the background node, and optionally an audio cue.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct Scene {
    pub name: String,
    pub params: HashMap<ParamId, [f32; 2]>,
    #[serde(default)]
    pub background: Option<NodeId>,
    /// Jump the audio file to this cue (seconds) when launched.
    #[serde(default)]
    pub cue: Option<f32>,
}

/// Launch timing for scenes.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum Quantize {
    Immediate,
    Beat,
    #[default]
    Bar,
}

impl Quantize {
    /// The first beat at or after `beat` on the grid.
    pub fn next(self, beat: f64, beats_per_bar: u32) -> f64 {
        let grid = match self {
            Quantize::Immediate => return beat,
            Quantize::Beat => 1.0,
            Quantize::Bar => beats_per_bar.max(1) as f64,
        };
        // A hair past a grid line still counts as on it (a launch from a pad on the beat).
        ((beat - 1e-6) / grid).ceil() * grid
    }

    pub fn label(self) -> &'static str {
        match self {
            Quantize::Immediate => "now",
            Quantize::Beat => "beat",
            Quantize::Bar => "bar",
        }
    }
}

/// Song mode: scenes placed on bars.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct Arrangement {
    /// (bar, scene index), sorted by bar.
    pub slots: Vec<(u32, usize)>,
}

impl Arrangement {
    pub fn set(&mut self, bar: u32, scene: Option<usize>) {
        self.slots.retain(|(b, _)| *b != bar);
        if let Some(s) = scene {
            let at = self.slots.partition_point(|(b, _)| *b < bar);
            self.slots.insert(at, (bar, s));
        }
    }

    /// Scenes whose bar starts in `(from_beat, to_beat]`.
    pub fn launches_between(&self, from_beat: f64, to_beat: f64, beats_per_bar: u32) -> Vec<usize> {
        let bpb = beats_per_bar.max(1) as f64;
        self.slots
            .iter()
            .filter(|(bar, _)| {
                let b = *bar as f64 * bpb;
                b > from_beat && b <= to_beat || (*bar == 0 && from_beat < 0.0 && to_beat >= 0.0)
            })
            .map(|(_, s)| *s)
            .collect()
    }

    /// The scene in effect at `beat` (the last one placed at or before its bar).
    pub fn scene_at(&self, beat: f64, beats_per_bar: u32) -> Option<usize> {
        let bar = (beat / beats_per_bar.max(1) as f64).floor().max(0.0) as u32;
        self.slots.iter().rev().find(|(b, _)| *b <= bar).map(|(_, s)| *s)
    }
}

/// Everything performance-related, saved with the project.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct Performance {
    #[serde(default)]
    pub takes: Vec<Take>,
    #[serde(default)]
    pub scenes: Vec<Scene>,
    #[serde(default = "bar")]
    pub quantize: Quantize,
    #[serde(default)]
    pub arrangement: Arrangement,
    /// Cue points (seconds) per audio file path.
    #[serde(default)]
    pub cues: HashMap<String, Vec<f32>>,
}

fn bar() -> Quantize {
    Quantize::Bar
}

#[cfg(test)]
mod tests {
    use super::*;

    fn take() -> Take {
        let mut t = Take::default();
        t.initial.insert(1, [0.0, 0.0]);
        t.push(1.0, RecEvent::Param { id: 1, value: [0.5, 0.0] });
        t.push(2.0, RecEvent::Fire(9));
        t.push(3.0, RecEvent::Param { id: 1, value: [0.9, 0.0] });
        t.push(2.5, RecEvent::Midi { port: "kb".into(), msg: [0x90, 60, 100] });
        t
    }

    #[test]
    fn events_stay_sorted_and_step_in_windows() {
        let t = take();
        let beats: Vec<f64> = t.events.iter().map(|e| e.beat).collect();
        assert_eq!(beats, [1.0, 2.0, 2.5, 3.0]);
        assert_eq!(t.between(0.0, 1.0).len(), 1, "(from, to] includes the end");
        assert_eq!(t.between(1.0, 2.5).len(), 2);
        assert!(t.between(3.0, 10.0).is_empty());
        assert_eq!(t.length, 3.0);
        assert_eq!(t.midi(), vec![(2.5, "kb".to_string(), [0x90, 60, 100])]);
    }

    #[test]
    fn state_at_any_beat() {
        let t = take();
        assert_eq!(t.state_at(0.5).params[&1], [0.0, 0.0]);
        assert_eq!(t.state_at(2.0).params[&1], [0.5, 0.0]);
        assert_eq!(t.state_at(2.0).fired.get(&9), Some(&2.0));
        assert_eq!(t.state_at(1.5).fired.get(&9), None);
        assert_eq!(t.state_at(99.0).params[&1], [0.9, 0.0]);
    }

    #[test]
    fn smooth_takes_glide_between_keyframes() {
        let mut t = take();
        t.smooth = true;
        // Keyframes 0.5 @ beat 1 and 0.9 @ beat 3: halfway is 0.7.
        assert!((t.state_at(2.0).params[&1][0] - 0.7).abs() < 1e-6);
        assert_eq!(t.state_at(0.5).params[&1], [0.0, 0.0], "before the first keyframe: initial");
        assert_eq!(t.keyframes(1).len(), 2);
        let i = t.move_event(0, 2.5);
        assert_eq!(t.events[i].beat, 2.5);
        assert!(t.events.windows(2).all(|w| w[0].beat <= w[1].beat));
    }

    #[test]
    fn quantize_and_arrangement() {
        assert_eq!(Quantize::Bar.next(5.2, 4), 8.0);
        assert_eq!(Quantize::Bar.next(8.0, 4), 8.0);
        assert_eq!(Quantize::Beat.next(5.2, 4), 6.0);
        assert_eq!(Quantize::Immediate.next(5.2, 4), 5.2);
        let mut a = Arrangement::default();
        a.set(0, Some(1));
        a.set(4, Some(2));
        a.set(2, Some(0));
        assert_eq!(a.slots, vec![(0, 1), (2, 0), (4, 2)]);
        assert_eq!(a.scene_at(9.0, 4), Some(0), "bar 2 (beats 8..12)");
        assert_eq!(a.launches_between(7.9, 8.1, 4), vec![0]);
        assert_eq!(a.launches_between(-0.1, 0.1, 4), vec![1]);
        a.set(2, None);
        assert_eq!(a.scene_at(9.0, 4), Some(1));
    }
}
