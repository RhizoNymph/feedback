//! The MIDI panel (devices, learn, mappings, snapshots, Push 2 setup) and the glue between
//! incoming MIDI, the mapping engine and the app.

use std::time::Duration;

use crate::mapping::{
    self, Action, AudioAction, Encoding, FeedbackState, Learner, Mapping, Message, Mode, Source,
    Takeover, Target, TransportAction, FINENESS,
};
use crate::midi::{ClockShared, InEvent, MidiHub, PortStatus};
use crate::modulation::ModKind;

use super::*;

const PANEL_W: f32 = 300.0;
const RESCAN: Duration = Duration::from_secs(2);
/// A CC learn finishes this long after the first message even if fewer than four arrived.
const LEARN_WINDOW: Duration = Duration::from_millis(400);
pub(super) const SNAPSHOT_SLOTS: usize = 8;
/// Controls per bank page (Push's eight encoders).
const BANK: usize = 8;
const AUDIO_DIR: &str = "audio";

/// MIDI learn in progress.
pub(super) struct Learn {
    /// What the next hardware move gets mapped to.
    pub target: Option<Target>,
    learner: Learner,
    started: Option<Instant>,
}

impl Learn {
    pub(super) fn new() -> Self {
        Self { target: None, learner: Learner::default(), started: None }
    }

    fn arm(&mut self, target: Target) {
        *self = Self { target: Some(target), learner: Learner::default(), started: None };
    }
}

pub(super) struct MidiState {
    pub hub: MidiHub,
    pub engine: mapping::Engine,
    pub learn: Option<Learn>,
    /// The last message seen, for the activity line.
    pub last: Option<(String, Message)>,
}

impl MidiState {
    pub(super) fn new(engine_midi: Option<crate::engine::MidiQueue>) -> (Self, flume::Receiver<InEvent>) {
        let (hub, rx) = MidiHub::new(engine_midi);
        (Self { hub, engine: mapping::Engine::default(), learn: None, last: None }, rx)
    }
}

impl FeedbackApp {
    /// Starts the MIDI listeners: messages as they arrive, and a periodic device rescan.
    pub(super) fn start_midi(&mut self, rx: flume::Receiver<InEvent>, cx: &mut Context<Self>) {
        let disabled = self.graph.midi.disabled_inputs.clone();
        self.midi.hub.rescan(&disabled);
        cx.spawn(async move |this, cx| {
            while let Ok(ev) = rx.recv_async().await {
                if this.update(cx, |this, cx| this.on_midi(ev, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(RESCAN).await;
            let alive = this.update(cx, |this, cx| {
                let disabled = this.graph.midi.disabled_inputs.clone();
                if this.midi.hub.rescan(&disabled) {
                    // A device (re)appeared: send it the current state.
                    this.midi.hub.resend_all();
                    cx.notify();
                }
            });
            if alive.is_err() {
                break;
            }
        })
        .detach();
    }

    fn on_midi(&mut self, ev: InEvent, cx: &mut Context<Self>) {
        self.midi.last = Some((ev.device.clone(), ev.msg));
        if let Some(learn) = &mut self.midi.learn {
            if let Some(target) = learn.target {
                learn.started.get_or_insert_with(Instant::now);
                if learn.learner.push(&ev.device, ev.msg) {
                    self.finish_learn(target, cx);
                }
                cx.notify();
                return;
            }
        }
        if self.perform.recording.is_some() {
            self.record_midi(&ev.device, &ev.msg);
        }
        self.midi.engine.bank = self.bank().0;
        let actions = self.midi.engine.process(&self.graph.midi, &self.graph, &ev.device, &ev.msg);
        if !actions.is_empty() {
            for a in actions {
                self.apply_midi_action(a, cx);
            }
            self.push_scene();
        }
        cx.notify();
    }

    /// Ends a CC learn that has gone quiet (called every frame).
    pub(super) fn tick_learn(&mut self, cx: &mut Context<Self>) {
        let Some(learn) = &self.midi.learn else { return };
        if let (Some(target), Some(start)) = (learn.target, learn.started) {
            if start.elapsed() >= LEARN_WINDOW && learn.learner.started() {
                self.finish_learn(target, cx);
            }
        }
    }

    fn finish_learn(&mut self, target: Target, cx: &mut Context<Self>) {
        let Some(learn) = &mut self.midi.learn else { return };
        let mapping = learn.learner.finish(target);
        learn.target = None;
        learn.started = None;
        learn.learner = Learner::default();
        let Some(mut m) = mapping else { return };
        // Notes on sliders/knobs use velocity; on everything else they're switches.
        if matches!(m.source, Source::Note(_)) {
            if let Target::Param { id, .. } = target {
                m.velocity = self
                    .graph
                    .param(id)
                    .is_some_and(|p| matches!(p.kind, ControlKind::Slider | ControlKind::Knob));
            }
            if matches!(target, Target::TrackOpacity(_) | Target::TrackVolume(_)) {
                m.velocity = true;
            }
        }
        let label = format!("{} {} → {}", short_device(&m.device), m.source.label(), self.target_label(&target));
        self.graph.midi.add(m);
        self.status = Some(format!("mapped {label}").into());
        // XY pads learn x, then y.
        if let Target::Param { id, axis: 0 } = target {
            if self.graph.param(id).is_some_and(|p| p.kind == ControlKind::XyPad) {
                if let Some(learn) = &mut self.midi.learn {
                    learn.arm(Target::Param { id, axis: 1 });
                    self.status = Some(format!("mapped {label}; now move the control for y").into());
                }
            }
        }
        self.midi.hub.resend_all();
        cx.notify();
    }

    fn apply_midi_action(&mut self, action: Action, cx: &mut Context<Self>) {
        match action {
            Action::Param { id, axis, t } => {
                if let Some(p) = self.graph.param_mut(id) {
                    p.set_normalized(axis, t);
                }
                self.focus_param(id);
            }
            Action::Press { id, down } => {
                let Some(p) = self.graph.param_mut(id) else { return };
                let on = match p.kind {
                    ControlKind::Toggle if down => {
                        p.value[0] = if p.value[0] > 0.5 { 0.0 } else { 1.0 };
                        p.value[0] > 0.5
                    }
                    ControlKind::Toggle => false,
                    _ => {
                        p.value[0] = if down { 1.0 } else { 0.0 };
                        down
                    }
                };
                if on {
                    self.fire_control_triggers(id);
                }
            }
            Action::ModAmount { id, value } => {
                if let Some(m) = self.graph.modulator_mut(id) {
                    m.amount = value;
                }
            }
            // Track faders: the routing (volume, ramped per block) and the mix uniform
            // (opacity) follow on the next frame; nothing recompiles.
            Action::TrackOpacity { id, value } => {
                if let Some(d) = self.graph.device_mut(id) {
                    d.track.opacity = value;
                }
            }
            Action::TrackVolume { id, value } => {
                if let Some(d) = self.graph.device_mut(id) {
                    d.track.volume = value;
                }
            }
            Action::TrackMute(id) => {
                if let Some(d) = self.graph.device_mut(id) {
                    d.track.mute = !d.track.mute;
                }
            }
            Action::Fire(id) => {
                let beat = self.beat_now();
                if let Some(m) = self.graph.modulator_mut(id) {
                    m.fired_at = Some(beat);
                }
            }
            Action::Transport(TransportAction::PlayStop) => self.play_pause(cx),
            Action::Transport(TransportAction::Restart) => self.restart_transport(cx),
            Action::Transport(TransportAction::Tap) => self.tap(cx),
            Action::SetTempo(bpm) => self.set_tempo(bpm, cx),
            Action::NudgeTempo(d) => self.set_tempo(self.graph.tempo.bpm + d, cx),
            Action::Background(id) => self.background = Some(id),
            Action::StepBackground(d) => {
                let ids: Vec<NodeId> = self.graph.nodes.iter().map(|n| n.id).collect();
                if !ids.is_empty() {
                    let i = self.background.and_then(|b| ids.iter().position(|id| *id == b));
                    let next = match i {
                        Some(i) => (i as i32 + d).rem_euclid(ids.len() as i32) as usize,
                        None => 0,
                    };
                    self.background = Some(ids[next]);
                }
            }
            Action::Audio(a) => self.midi_audio(a, cx),
            Action::Scene(i) => self.launch_scene(i, cx),
            Action::Cue(i) => self.jump_to_cue(i),
            Action::Record => self.toggle_record(cx),
            Action::BankPage(d) => {
                let (_, page, pages) = self.bank();
                self.show_bank_page((page as i32 + d).clamp(0, pages as i32 - 1) as usize, cx);
            }
            Action::BankTouch { slot, down } => {
                if down {
                    self.push_touch = Some(slot);
                    if let Some(Target::Param { id, .. }) = self.bank().0.get(slot) {
                        self.focus_param(*id);
                    }
                } else if self.push_touch == Some(slot) {
                    self.push_touch = None;
                }
            }
            Action::Snapshot { slot, store } => {
                if store {
                    self.store_snapshot(slot);
                } else {
                    self.recall_snapshot(slot);
                }
            }
        }
    }

    fn midi_audio(&mut self, action: AudioAction, cx: &mut Context<Self>) {
        match action {
            AudioAction::PlayPause => {
                if let Some((playing, ..)) = self.audio.transport() {
                    self.audio.set_playing(!playing);
                }
            }
            AudioAction::UseMic => self.use_mic(cx),
            AudioAction::NextFile | AudioAction::PrevFile => {
                let step = if action == AudioAction::NextFile { 1 } else { -1 };
                let files = audio_files(&self.project_dir.join(AUDIO_DIR));
                if files.is_empty() {
                    self.status = Some(format!("put audio files in {}/ to step through them", AUDIO_DIR).into());
                    return;
                }
                let current = self.audio.file().map(|f| f.path);
                let i = current.and_then(|c| files.iter().position(|f| *f == c));
                let next = match i {
                    Some(i) => (i as i32 + step).rem_euclid(files.len() as i32) as usize,
                    None => 0,
                };
                self.load_audio(files[next].clone(), cx);
            }
        }
    }

    /// Every control axis bank encoders can drive, in control bar order (an XY pad is two).
    fn bank_slots(&self) -> Vec<Target> {
        // The bar's controls: the focused track's face, or all.
        self.bar_params()
            .into_iter()
            .filter(|p| p.kind != ControlKind::Audio)
            .flat_map(|p| {
                let n = if p.kind == ControlKind::XyPad { 2 } else { 1 };
                (0..n).map(move |axis| Target::Param { id: p.id, axis })
            })
            .collect()
    }

    /// The current page's targets, the page and the page count.
    pub(super) fn bank(&self) -> (Vec<Target>, usize, usize) {
        let slots = self.bank_slots();
        let pages = slots.len().div_ceil(BANK).max(1);
        let page = self.push_page.min(pages - 1);
        (slots.into_iter().skip(page * BANK).take(BANK).collect(), page, pages)
    }

    /// Whether anything is mapped to bank encoders (so the control bar shows them).
    pub(super) fn banked(&self) -> bool {
        self.graph.midi.mappings.iter().any(|m| matches!(m.target, Target::Bank(_)))
    }

    /// The encoders (1-8) on this control in the current page.
    pub(super) fn bank_encoders(&self, id: ParamId) -> Vec<usize> {
        if !self.banked() {
            return Vec::new();
        }
        let (bank, ..) = self.bank();
        bank.iter()
            .enumerate()
            .filter(|(_, t)| matches!(t, Target::Param { id: p, .. } if *p == id))
            .map(|(i, _)| i + 1)
            .collect()
    }

    /// Bank encoders move to `page`; the control bar scrolls to show it.
    fn show_bank_page(&mut self, page: usize, cx: &mut Context<Self>) {
        self.push_page = page;
        self.push_touch = None;
        let (bank, page, pages) = self.bank();
        if let Some(Target::Param { id, .. }) = bank.first() {
            if let Some(i) = self.bar_params().iter().position(|p| p.id == *id) {
                // The audio card is the bar's first child.
                self.bar_scroll.scroll_to_item(i + 1);
            }
            self.focus_param(*id);
        }
        let first = page * BANK + 1;
        let last = (first + bank.len()).saturating_sub(1).max(first);
        self.status = Some(format!("encoders: page {} of {pages} (controls {first}-{last})", page + 1).into());
        cx.notify();
    }

    /// Puts the page holding this control on the bank encoders.
    pub(super) fn show_page_of(&mut self, id: ParamId, cx: &mut Context<Self>) {
        let Some(i) = self.bank_slots().iter().position(|t| matches!(t, Target::Param { id: p, .. } if *p == id)) else {
            return;
        };
        self.show_bank_page(i / BANK, cx);
    }

    /// The Push 2 display shows the node a control was just turned for.
    fn focus_param(&mut self, id: ParamId) {
        let Some(p) = self.graph.param(id) else { return };
        let node = match &p.scope {
            crate::graph::Scope::Nodes(ids) => ids.first().copied(),
            crate::graph::Scope::All => self.push_focus.or(self.background),
        };
        if node.is_some() {
            self.push_focus = node;
        }
    }

    /// The node shown on the Push 2 display.
    pub(super) fn display_node(&self) -> Option<NodeId> {
        self.push_focus.filter(|id| self.graph.node(*id).is_some()).or(self.background).or(self.selected)
    }

    /// Sends the Push 2 display its next frame (only while one is connected).
    pub(super) fn push2_frame(&self) {
        if !self.push2.connected() {
            return;
        }
        let node = self.display_node();
        let (bank, page, pages) = self.bank();
        let columns = (0..8u8)
            .map(|i| {
                let m = self.graph.midi.mappings.iter().find(|m| {
                    m.device.contains("Push 2") && m.source == Source::Cc(71 + i)
                });
                let target = match m.map(|m| m.target) {
                    Some(Target::Bank(slot)) => bank.get(slot).copied(),
                    t => t,
                };
                let Some(target) = target else { return crate::push2::Column::default() };
                let mut c = crate::push2::Column { name: self.target_label(&target), ..Default::default() };
                if let Target::Param { id, axis } = target {
                    if let Some(p) = self.graph.param(id) {
                        c.value = Some(p.normalized(axis));
                        let modulated = self.modulated_value(p);
                        c.modulated = modulated.map(|v| {
                            if p.max == p.min { 0.0 } else { (v[axis] - p.min) / (p.max - p.min) }
                        });
                        c.text = format!("{:.3}", modulated.unwrap_or(p.value)[axis]);
                    }
                }
                c
            })
            .collect();
        let mut title = format!(
            "{}   {}   {} BPM",
            node.and_then(|id| self.graph.node(id)).map_or("feedback", |n| n.name.as_str()),
            self.clock.position(self.graph.tempo.beats_per_bar),
            transport_ui::fmt_bpm(self.graph.tempo.bpm),
        );
        if pages > 1 && self.banked() {
            title.push_str(&format!("   page {}/{pages}", page + 1));
        }
        self.push2.show(crate::push2::DisplayFrame {
            image: node.and_then(|id| self.previews.get(&id).cloned()),
            title,
            columns,
        });
    }

    pub(super) fn store_snapshot(&mut self, slot: usize) {
        if self.graph.snapshots.len() < SNAPSHOT_SLOTS {
            self.graph.snapshots.resize(SNAPSHOT_SLOTS, None);
        }
        self.graph.snapshots[slot] = Some(self.graph.params.iter().map(|p| (p.id, p.value)).collect());
        self.status = Some(format!("stored snapshot {}", slot + 1).into());
    }

    pub(super) fn recall_snapshot(&mut self, slot: usize) {
        let Some(Some(values)) = self.graph.snapshots.get(slot).cloned() else {
            self.status = Some(format!("snapshot {} is empty (ctrl-click to store)", slot + 1).into());
            return;
        };
        for p in &mut self.graph.params {
            if let Some(v) = values.get(&p.id) {
                p.value = *v;
            }
        }
        // Hardware positions no longer match anything.
        self.midi.engine.reset_pickup();
        self.status = Some(format!("recalled snapshot {}", slot + 1).into());
    }

    /// Sends each control that has a CC send whose value changed: its value after modulation,
    /// so whatever moves the control (modulators, MIDI, scripts, steps) moves Live too.
    fn send_controls(&mut self) {
        let mut live = HashSet::new();
        for p in &self.graph.params {
            let Some(send) = &p.send else { continue };
            let axes = p.kind.axes();
            let value = self.modulated.get(&p.name).copied().unwrap_or(p.value);
            let span = (p.max - p.min).abs().max(1e-9);
            let t: Vec<f32> = (0..axes).map(|a| ((value[a] - p.min.min(p.max)) / span).clamp(0.0, 1.0)).collect();
            let levels = if send.fine { 16383.0 } else { 127.0 };
            let mut changed = false;
            for (a, t) in t.iter().enumerate() {
                let q = (t * levels).round() as u16;
                live.insert((p.id, a));
                if self.cc_sent.insert((p.id, a), q) != Some(q) {
                    changed = true;
                }
            }
            if changed {
                self.midi.hub.send(&send.port, &send.messages(&t));
            }
        }
        self.cc_sent.retain(|k, _| live.contains(k));
    }

    /// Controls following DMX channels (Art-Net or sACN from a console) take their values.
    fn dmx_in_frame(&mut self) {
        let wanted: Vec<(crate::graph::ParamId, crate::graph::DmxIn)> =
            self.graph.params.iter().filter_map(|p| p.dmx_in.map(|d| (p.id, d))).collect();
        if wanted.is_empty() {
            return;
        }
        let input = self.dmx_input.get_or_insert_with(|| {
            let input = crate::lights::Input::start();
            if let Some(e) = &input.error {
                self.status = Some(format!("DMX in: {e} (another app may have the port)").into());
            }
            input
        });
        *input.watch.lock().unwrap() = wanted.iter().map(|(_, d)| d.universe).collect();
        let values: Vec<(crate::graph::ParamId, f32)> =
            wanted.iter().filter_map(|(id, d)| input.value(d.universe, d.channel, d.fine).map(|v| (*id, v))).collect();
        for (id, v) in values {
            if let Some(p) = self.graph.param_mut(id) {
                p.value[0] = p.min + (p.max - p.min) * v;
            }
        }
    }

    /// Sends LED/fader feedback and publishes the clock. Called every frame.
    pub(super) fn midi_frame(&mut self) {
        self.dmx_in_frame();
        self.send_controls();
        let filled: Vec<bool> =
            (0..SNAPSHOT_SLOTS).map(|i| self.graph.snapshots.get(i).is_some_and(|s| s.is_some())).collect();
        let (bank, page, pages) = self.bank();
        let state = FeedbackState {
            bank: &bank,
            page: (page, pages),
            graph: &self.graph,
            playing: self.playing,
            background: self.background,
            snapshots: &filled,
            fine: self.midi.engine.fine,
            audio_playing: self.audio.transport().is_some_and(|t| t.0),
        };
        let out: Vec<(String, [u8; 3])> = self
            .graph
            .midi
            .mappings
            .iter()
            .filter_map(|m| Some((m.device.clone(), mapping::feedback(m, &state)?)))
            .collect();
        for (device, msg) in out {
            self.midi.hub.feedback(&device, msg);
        }
        self.midi.hub.flush();
        self.midi.hub.set_clock(ClockShared {
            ports: self.graph.midi.clock_out.clone(),
            playing: self.playing,
            bpm: self.graph.tempo.bpm,
            beat: self.clock.beat,
            at: Some(self.clock_at),
        });
    }

    pub(super) fn target_label(&self, t: &Target) -> String {
        let param = |id| self.graph.param(id).map_or("?".to_string(), |p| p.name.clone());
        let modu = |id| self.graph.modulator(id).map_or("?".to_string(), |m| m.name.clone());
        let node = |id| self.graph.node(id).map_or("?".to_string(), |n| n.name.clone());
        let track = |id| self.graph.device(id).map_or("?".to_string(), |d| d.name.clone());
        match *t {
            Target::Param { id, axis } => {
                let xy = self.graph.param(id).is_some_and(|p| p.kind == ControlKind::XyPad);
                if xy { format!("{}.{}", param(id), if axis == 0 { "x" } else { "y" }) } else { param(id) }
            }
            Target::ModAmount(id) => format!("{} amount", modu(id)),
            Target::Fire(id) => format!("fire {}", modu(id)),
            Target::Transport(TransportAction::PlayStop) => "play/stop".into(),
            Target::Transport(TransportAction::Restart) => "restart".into(),
            Target::Transport(TransportAction::Tap) => "tap tempo".into(),
            Target::Tempo => "tempo".into(),
            Target::Background(id) => format!("BG {}", node(id)),
            Target::BackgroundStep => "BG next/prev".into(),
            Target::Audio(AudioAction::PlayPause) => "audio play/pause".into(),
            Target::Audio(AudioAction::UseMic) => "audio: mic".into(),
            Target::Audio(AudioAction::NextFile) => "audio: next file".into(),
            Target::Audio(AudioAction::PrevFile) => "audio: previous file".into(),
            Target::Snapshot { slot, store: false } => format!("recall snapshot {}", slot + 1),
            Target::Snapshot { slot, store: true } => format!("store snapshot {}", slot + 1),
            Target::Fine => "fine (hold)".into(),
            Target::Scene(i) => format!("scene {}", i + 1),
            Target::Cue(i) => format!("cue {}", i + 1),
            Target::Record => "record take".into(),
            Target::Bank(i) => format!("encoder {} (page)", i + 1),
            Target::BankButton(i) => format!("button under encoder {}", i + 1),
            Target::BankTouch(i) => format!("touch encoder {}", i + 1),
            Target::BankPage { next: true } => "next page of controls".into(),
            Target::BankPage { next: false } => "previous page of controls".into(),
            Target::TrackOpacity(id) => format!("{} opacity", track(id)),
            Target::TrackVolume(id) => format!("{} volume", track(id)),
            Target::TrackMute(id) => format!("mute {}", track(id)),
        }
    }

    /// Arms learn for a target (used by control cards and the panel's target list).
    pub(super) fn arm_learn(&mut self, target: Target, cx: &mut Context<Self>) {
        if let Some(learn) = &mut self.midi.learn {
            learn.arm(target);
            self.status = Some(format!("move a hardware control for {}", self.target_label(&target)).into());
            cx.notify();
        }
    }

    pub(super) fn learning(&self, target: &Target) -> bool {
        self.midi.learn.as_ref().is_some_and(|l| l.target.as_ref() == Some(target))
    }

    /// Whether any mapping drives this param.
    pub(super) fn param_mapped(&self, id: ParamId) -> bool {
        self.graph.midi.mappings.iter().any(|m| matches!(m.target, Target::Param { id: p, .. } if p == id))
    }

    /// Creates mappings for Ableton Push 2: encoders on the first eight control axes, tempo
    /// and master encoders, play/shift/tap buttons, and pads for backgrounds, snapshots,
    /// envelopes and audio.
    fn map_push2(&mut self, cx: &mut Context<Self>) {
        let device = self
            .midi
            .hub
            .input_status
            .iter()
            .map(|(n, _)| n.clone())
            .find(|n| n == "Ableton Push 2")
            .unwrap_or_else(|| "Ableton Push 2".into());
        let base = |source, target, mode| Mapping {
            id: 0,
            device: device.clone(),
            any_device: false,
            channel: 0,
            source,
            target,
            mode,
            steps: 128,
            range: [0.0, 1.0],
            takeover: Takeover::Jump,
            velocity: false,
            led: None,
        };
        let rel = Mode::Relative(Encoding::TwosComplement);
        let mut maps = Vec::new();
        // Encoders 1-8 (CC 71-78) on the control bar, a page of eight at a time; touching one
        // (notes 0-7) highlights its card; the buttons below the display (CC 20-27) press or
        // reset it; Page left/right (CC 62/63) step through the pages.
        for i in 0..8u8 {
            maps.push(base(Source::Cc(71 + i), Target::Bank(i as usize), rel));
            maps.push(base(Source::Note(i), Target::BankTouch(i as usize), Mode::Absolute));
            maps.push(Mapping {
                led: Some([124, 126]),
                ..base(Source::Cc(20 + i), Target::BankButton(i as usize), Mode::Absolute)
            });
        }
        maps.push(Mapping { led: Some([0, 127]), ..base(Source::Cc(62), Target::BankPage { next: false }, Mode::Absolute) });
        maps.push(Mapping { led: Some([0, 127]), ..base(Source::Cc(63), Target::BankPage { next: true }, Mode::Absolute) });
        maps.push(base(Source::Cc(14), Target::Tempo, rel));
        maps.push(base(Source::Cc(79), Target::BackgroundStep, rel));
        let button = |cc, t| Mapping { led: Some([0, 127]), ..base(Source::Cc(cc), t, Mode::Absolute) };
        maps.push(button(85, Target::Transport(TransportAction::PlayStop)));
        maps.push(button(3, Target::Transport(TransportAction::Tap)));
        maps.push(button(87, Target::Transport(TransportAction::Restart)));
        maps.push(button(49, Target::Fine));
        // Pads: notes 36 (bottom left) to 99 (top right), eight per row.
        // Palette: 0 off, 124 dark grey, 125 blue, 126 green, 127 red.
        let pad = |row: u8, col: u8, t, led| Mapping {
            led: Some(led),
            ..base(Source::Note(36 + row * 8 + col), t, Mode::Absolute)
        };
        for slot in 0..8u8 {
            maps.push(pad(0, slot, Target::Snapshot { slot: slot as usize, store: false }, [124, 125]));
            maps.push(pad(1, slot, Target::Snapshot { slot: slot as usize, store: true }, [0, 127]));
        }
        let envelopes: Vec<NodeId> = self
            .graph
            .modulators
            .iter()
            .filter(|m| matches!(m.kind, ModKind::Envelope(_)))
            .map(|m| m.id)
            .take(8)
            .collect();
        for (i, id) in envelopes.into_iter().enumerate() {
            maps.push(pad(2, i as u8, Target::Fire(id), [124, 124]));
        }
        maps.push(pad(3, 0, Target::Audio(AudioAction::PlayPause), [124, 126]));
        maps.push(pad(3, 1, Target::Audio(AudioAction::UseMic), [124, 124]));
        maps.push(pad(3, 2, Target::Audio(AudioAction::PrevFile), [124, 124]));
        maps.push(pad(3, 3, Target::Audio(AudioAction::NextFile), [124, 124]));
        let nodes: Vec<NodeId> = self.graph.nodes.iter().map(|n| n.id).take(32).collect();
        for (i, id) in nodes.into_iter().enumerate() {
            maps.push(pad(4 + i as u8 / 8, i as u8 % 8, Target::Background(id), [124, 126]));
        }
        let n = maps.len();
        for m in maps {
            self.graph.midi.add(m);
        }
        self.midi.hub.resend_all();
        self.status = Some(
            format!("mapped Push 2: {n} controls; encoders follow the control bar, ◀ ▶ on Push page through it").into(),
        );
        cx.notify();
    }

    pub(super) fn render_midi_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let learn_on = self.midi.learn.is_some();
        let section = |title: &'static str| {
            div().px_3().pt_3().pb_1().text_xs().text_color(rgb(MOD_COLOR)).child(title)
        };

        let activity = self.midi.last.as_ref().map_or("no MIDI yet".to_string(), |(d, m)| {
            format!("{} · {}", short_device(d), m.describe())
        });

        let devices = self.midi.hub.input_status.iter().map(|(name, status)| {
            let (label, color) = match status {
                PortStatus::Open => ("on", MOD_COLOR),
                PortStatus::Busy(_) => ("busy", colors::ERROR),
                PortStatus::Off => ("off", colors::MUTED),
            };
            let name2 = name.clone();
            let tooltip = match status {
                PortStatus::Busy(e) => format!("{name}: in use by another app? ({e})"),
                _ => name.clone(),
            };
            row_item(format!("in-{name}"))
                .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().child(short_device(name)))
                .child(
                    small_chip(format!("in-st-{name}"), label.into(), color)
                        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let off = &mut this.graph.midi.disabled_inputs;
                                if let Some(i) = off.iter().position(|n| *n == name2) {
                                    off.remove(i);
                                } else {
                                    off.push(name2.clone());
                                }
                                let disabled = off.clone();
                                this.midi.hub.rescan(&disabled);
                                cx.notify();
                            }),
                        ),
                )
        })
        .collect::<Vec<_>>();

        let clock_outs = self.midi.hub.output_names.iter().map(|name| {
            let on = self.graph.midi.clock_out.contains(name);
            let name2 = name.clone();
            row_item(format!("out-{name}"))
                .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().child(short_device(name)))
                .child(
                    small_chip(format!("clk-{name}"), if on { "clock on" } else { "clock" }.into(), if on { MOD_COLOR } else { colors::MUTED })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let clk = &mut this.graph.midi.clock_out;
                                if let Some(i) = clk.iter().position(|n| *n == name2) {
                                    clk.remove(i);
                                } else {
                                    clk.push(name2.clone());
                                }
                                cx.notify();
                            }),
                        ),
                )
        })
        .collect::<Vec<_>>();

        // Learn targets that aren't control cards.
        let mut targets: Vec<Target> = vec![
            Target::Transport(TransportAction::PlayStop),
            Target::Transport(TransportAction::Restart),
            Target::Transport(TransportAction::Tap),
            Target::Tempo,
            Target::Fine,
            Target::BackgroundStep,
            Target::Audio(AudioAction::PlayPause),
            Target::Audio(AudioAction::UseMic),
            Target::Audio(AudioAction::PrevFile),
            Target::Audio(AudioAction::NextFile),
            Target::BankPage { next: false },
            Target::BankPage { next: true },
        ];
        targets.extend((0..BANK).map(Target::Bank));
        targets.extend((0..BANK).map(Target::BankButton));
        for m in &self.graph.modulators {
            targets.push(Target::ModAmount(m.id));
            if matches!(m.kind, ModKind::Envelope(_)) {
                targets.push(Target::Fire(m.id));
            }
        }
        for d in &self.graph.devices {
            targets.extend([Target::TrackOpacity(d.id), Target::TrackVolume(d.id), Target::TrackMute(d.id)]);
        }
        targets.extend(self.graph.nodes.iter().map(|n| Target::Background(n.id)));
        targets.extend((0..SNAPSHOT_SLOTS).map(|slot| Target::Snapshot { slot, store: false }));
        targets.extend((0..SNAPSHOT_SLOTS).map(|slot| Target::Snapshot { slot, store: true }));
        targets.push(Target::Record);
        targets.extend((0..8).map(Target::Scene));
        targets.extend((0..8).map(Target::Cue));
        let target_chips = targets.into_iter().enumerate().map(|(i, t)| {
            let armed = self.learning(&t);
            small_chip(format!("lt-{i}"), self.target_label(&t), if armed { colors::PORT_OUT } else { colors::TEXT })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.arm_learn(t, cx)),
                )
        })
        .collect::<Vec<_>>();

        let mappings: Vec<_> = self.graph.midi.mappings.iter().map(|m| self.render_mapping(m, cx)).collect();

        let snapshots = (0..SNAPSHOT_SLOTS).map(|slot| {
            let filled = self.graph.snapshots.get(slot).is_some_and(|s| s.is_some());
            small_chip(format!("snap-{slot}"), format!("{}", slot + 1), if filled { MOD_COLOR } else { colors::MUTED })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        if ev.modifiers.control || ev.modifiers.shift {
                            this.store_snapshot(slot);
                        } else {
                            this.recall_snapshot(slot);
                        }
                        this.push_scene();
                        cx.notify();
                    }),
                )
        })
        .collect::<Vec<_>>();

        let has_push = self.midi.hub.input_status.iter().any(|(n, _)| n.contains("Push 2"));

        div()
            .id("midi-panel")
            .w(px(PANEL_W))
            .flex_shrink_0()
            .h_full()
            .overflow_y_scroll()
            .bg(rgb(colors::PANEL))
            .border_r_1()
            .border_color(rgb(colors::BORDER))
            .pb_4()
            .text_xs()
            .child(
                div()
                    .px_3()
                    .pt_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("learn")
                            .small()
                            .when(learn_on, |b| b.primary())
                            .label(if learn_on { "Learning…" } else { "MIDI learn" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.midi.learn = if this.midi.learn.is_some() { None } else { Some(Learn::new()) };
                                this.status = Some(if this.midi.learn.is_some() {
                                    "MIDI learn: click a control card or a target below, then move a hardware control".into()
                                } else {
                                    "MIDI learn off".into()
                                });
                                cx.notify();
                            })),
                    )
                    .when(has_push, |d| {
                        d.child(
                            Button::new("push2")
                                .small()
                                .ghost()
                                .label("Map Push 2")
                                .on_click(cx.listener(|this, _, _, cx| this.map_push2(cx))),
                        )
                    }),
            )
            .child(div().px_3().pt_1().text_color(rgb(colors::MUTED)).child(activity))
            .child(section("SNAPSHOTS · click recalls, ctrl-click stores"))
            .child(div().px_3().flex().flex_wrap().gap_1().children(snapshots))
            .when(learn_on, |d| {
                d.child(section("LEARN TARGETS · or click a control card"))
                    .child(div().px_3().flex().flex_wrap().gap_1().children(target_chips))
            })
            .child(section("MAPPINGS"))
            .when(self.graph.midi.mappings.is_empty(), |d| {
                d.child(div().px_3().text_color(rgb(colors::MUTED)).child("none yet: turn on MIDI learn"))
            })
            .children(mappings)
            .child(section("INPUTS"))
            .children(devices)
            .child(section("OUTPUTS"))
            .children(clock_outs)
    }

    fn render_mapping(&self, m: &Mapping, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let id = m.id;
        let mode_label = match m.mode {
            Mode::Absolute => "abs",
            Mode::Relative(e) => e.label(),
        };
        let relative = matches!(m.mode, Mode::Relative(_));
        div()
            .id(SharedString::from(format!("map-{id}")))
            .mx_2()
            .px_1()
            .py(px(3.))
            .rounded_sm()
            .hover(|s| s.bg(rgb(colors::NODE)))
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(div().text_color(rgb(colors::MUTED)).child(format!(
                        "{} ch{} {}",
                        short_device(&m.device),
                        m.channel + 1,
                        m.source.label()
                    )))
                    .child(div().text_color(rgb(colors::TEXT)).child(format!("→ {}", self.target_label(&m.target)))),
            )
            .child(
                div()
                    .flex()
                    .gap_1()
                    .pt(px(2.))
                    .child(small_chip(format!("mode-{id}"), mode_label.into(), colors::TEXT).on_mouse_down(
                        MouseButton::Left,
                        edit_mapping(id, cx, |m| {
                            m.mode = match m.mode {
                                Mode::Absolute => Mode::Relative(Encoding::TwosComplement),
                                Mode::Relative(e) => {
                                    let i = Encoding::ALL.iter().position(|x| *x == e).unwrap_or(0);
                                    Encoding::ALL.get(i + 1).map_or(Mode::Absolute, |e| Mode::Relative(*e))
                                }
                            }
                        }),
                    ))
                    .when(relative, |d| {
                        d.child(small_chip(format!("steps-{id}"), format!("{} steps", m.steps), colors::TEXT).on_mouse_down(
                            MouseButton::Left,
                            edit_mapping(id, cx, |m| {
                                let i = FINENESS.iter().position(|s| *s == m.steps).unwrap_or(1);
                                m.steps = FINENESS[(i + 1) % FINENESS.len()];
                            }),
                        ))
                    })
                    .when(!relative, |d| {
                        d.child(
                            small_chip(
                                format!("take-{id}"),
                                if m.takeover == Takeover::Jump { "jump" } else { "pickup" }.into(),
                                colors::TEXT,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                edit_mapping(id, cx, |m| {
                                    m.takeover = match m.takeover {
                                        Takeover::Jump => Takeover::Pickup,
                                        Takeover::Pickup => Takeover::Jump,
                                    }
                                }),
                            ),
                        )
                    })
                    .child(
                        small_chip(
                            format!("any-{id}"),
                            if m.any_device { "any device" } else { "this device" }.into(),
                            if m.any_device { colors::TEXT } else { colors::MUTED },
                        )
                        .on_mouse_down(MouseButton::Left, edit_mapping(id, cx, |m| m.any_device = !m.any_device)),
                    )
                    .child(div().flex_1())
                    .child(small_chip(format!("unmap-{id}"), "×".into(), colors::MUTED).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.graph.midi.mappings.retain(|m| m.id != id);
                            cx.notify();
                        }),
                    )),
            )
    }
}

/// A mouse-down listener that changes one mapping.
fn edit_mapping(
    id: u64,
    cx: &mut Context<FeedbackApp>,
    f: fn(&mut Mapping),
) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
    cx.listener(move |this: &mut FeedbackApp, _: &MouseDownEvent, _, cx| {
        if let Some(m) = this.graph.midi.mappings.iter_mut().find(|m| m.id == id) {
            f(m);
        }
        cx.notify();
    })
}

/// "MIDIIN2 (Ableton Push 2)" -> "Push 2 (2)"; trims vendor noise for the narrow panel.
pub(super) fn short_device(name: &str) -> String {
    let (port, base) = match name.strip_prefix("MIDIIN").or_else(|| name.strip_prefix("MIDIOUT")) {
        Some(rest) => {
            let n: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            let inner = rest.trim_start_matches(|c: char| c.is_ascii_digit()).trim().trim_matches(['(', ')']);
            (Some(n), inner.to_string())
        }
        None => (None, name.to_string()),
    };
    let base = base.trim_start_matches("Ableton ").to_string();
    match port {
        Some(n) => format!("{base} ({n})"),
        None => base,
    }
}

fn audio_files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    const EXT: [&str; 7] = ["wav", "mp3", "flac", "ogg", "m4a", "aac", "aif"];
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension().and_then(|e| e.to_str()).is_some_and(|e| EXT.contains(&e.to_ascii_lowercase().as_str()))
        })
        .collect();
    files.sort();
    files
}

fn row_item(id: String) -> Stateful<Div> {
    div().id(SharedString::from(id)).px_3().py(px(2.)).flex().items_center().gap_1()
}

fn small_chip(id: String, label: String, color: u32) -> Stateful<Div> {
    div()
        .id(SharedString::from(id))
        .px_1()
        .rounded_sm()
        .whitespace_nowrap()
        .cursor_pointer()
        .text_color(rgb(color))
        .bg(rgb(colors::BG))
        .hover(|s| s.bg(rgb(colors::BORDER)))
        .child(label)
}

#[cfg(test)]
mod tests {
    #[test]
    fn short_device_names() {
        assert_eq!(super::short_device("MIDIIN2 (Ableton Push 2)"), "Push 2 (2)");
        assert_eq!(super::short_device("Ableton Push 2"), "Push 2");
        assert_eq!(super::short_device("KL Essential 49 mk3"), "KL Essential 49 mk3");
    }
}
