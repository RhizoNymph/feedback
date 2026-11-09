//! Performance: recording takes, playing them back, scenes (quantized launching), the
//! arrangement (song mode) and audio cue points, plus the PERFORM panel.

use crate::engine::{Command, Sequence};
use crate::perform::{Quantize, RecEvent, Scene, Take};

use super::*;

const PANEL_W: f32 = 300.0;
const SCENE_SLOTS: usize = 16;
const ARRANGEMENT_BARS: u32 = 32;
const TAKES_DIR: &str = "takes";

/// A take being recorded, with what was last seen so only changes are recorded.
pub(super) struct Recording {
    take: Take,
    params: HashMap<ParamId, [f32; 2]>,
    background: Option<NodeId>,
    fired: HashMap<NodeId, f64>,
}

#[derive(Default)]
pub(super) struct PerformState {
    pub recording: Option<Recording>,
    /// Index of the take playing back.
    pub playing_take: Option<usize>,
    /// Beat up to which playback events have been applied.
    cursor: f64,
    /// A scene waiting for its quantized launch beat.
    pending_scene: Option<(usize, f64)>,
    /// Song mode: the arrangement launches scenes as the bars pass.
    pub song: bool,
    last_beat: f64,
    /// The scene the arrangement editor places.
    selected_scene: usize,
}

impl FeedbackApp {
    fn base_values(&self) -> HashMap<ParamId, [f32; 2]> {
        self.graph.params.iter().map(|p| (p.id, p.value)).collect()
    }

    /// Starts recording from bar 1 (restarting the transport so takes line up with export).
    pub(super) fn start_recording(&mut self, cx: &mut Context<Self>) {
        self.stop_take(cx);
        let n = self.graph.perform.takes.len() + 1;
        let take = Take { name: format!("take {n}"), initial: self.base_values(), ..Default::default() };
        let fired = self
            .graph
            .modulators
            .iter()
            .filter_map(|m| Some((m.id, m.fired_at?)))
            .collect();
        self.perform.recording = Some(Recording { take, params: self.base_values(), background: self.background, fired });
        if matches!(self.audio.source, crate::audio::Source::Mic(_)) {
            self.audio.capture = Some(Vec::new());
        }
        self.restart_transport(cx);
        if !self.playing {
            self.play_pause(cx);
        }
        self.status = Some(format!("recording take {n}…").into());
        cx.notify();
    }

    pub(super) fn stop_recording(&mut self, cx: &mut Context<Self>) {
        let Some(mut rec) = self.perform.recording.take() else { return };
        rec.take.length = rec.take.length.max(self.beat_now());
        if let Some(samples) = self.audio.capture.take() {
            let file = format!("{TAKES_DIR}/{}.wav", rec.take.name);
            match crate::audio::write_wav(&self.project_dir.join(&file), &samples, self.audio.capture_rate) {
                Ok(()) => rec.take.audio = Some(file),
                Err(e) => self.status = Some(format!("couldn't save the take's audio: {e:#}").into()),
            }
        }
        let events = rec.take.events.len();
        let bars = rec.take.length / self.graph.tempo.beats_per_bar.max(1) as f64;
        self.status = Some(format!("{}: {events} events, {bars:.1} bars", rec.take.name).into());
        self.graph.perform.takes.push(rec.take);
        cx.notify();
    }

    pub(super) fn toggle_record(&mut self, cx: &mut Context<Self>) {
        if self.perform.recording.is_some() {
            self.stop_recording(cx);
        } else {
            self.start_recording(cx);
        }
    }

    /// Records instrument MIDI as it arrives (called from `on_midi`).
    pub(super) fn record_midi(&mut self, port: &str, msg: &crate::mapping::Message) {
        let beat = self.beat_now();
        if let Some(rec) = &mut self.perform.recording {
            rec.take.push(beat, RecEvent::Midi { port: port.to_string(), msg: msg.to_bytes() });
        }
    }

    pub(super) fn play_take(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(take) = self.graph.perform.takes.get(index).cloned() else { return };
        if self.perform.recording.is_some() {
            self.stop_recording(cx);
        }
        for p in &mut self.graph.params {
            if let Some(v) = take.initial.get(&p.id) {
                p.value = *v;
            }
        }
        let events: Vec<(f64, u16, [u8; 3])> = take
            .midi()
            .into_iter()
            .map(|(beat, port, msg)| (beat, self.midi.hub.port_id(&port), msg))
            .collect();
        self.engine_command(Command::Sequence(Some(Box::new(Sequence::new(events)))));
        self.perform.playing_take = Some(index);
        self.perform.cursor = -1.0;
        self.restart_transport(cx);
        if !self.playing {
            self.play_pause(cx);
        }
        self.status = Some(format!("playing {}", take.name).into());
        cx.notify();
    }

    pub(super) fn stop_take(&mut self, cx: &mut Context<Self>) {
        if self.perform.playing_take.take().is_some() {
            self.engine_command(Command::Sequence(None));
            cx.notify();
        }
    }

    pub(super) fn store_scene(&mut self, slot: usize) {
        let scenes = &mut self.graph.perform.scenes;
        if scenes.len() <= slot {
            scenes.resize(slot + 1, Scene::default());
        }
        let cue = self.audio.transport().map(|(_, _, pos, _)| pos);
        scenes[slot] = Scene {
            name: format!("scene {}", slot + 1),
            params: self.graph.params.iter().map(|p| (p.id, p.value)).collect(),
            background: self.background,
            cue,
        };
        self.status = Some(format!("stored scene {}", slot + 1).into());
    }

    /// Launches a scene on the next beat/bar (per the quantize setting).
    pub(super) fn launch_scene(&mut self, slot: usize, cx: &mut Context<Self>) {
        if self.graph.perform.scenes.get(slot).is_none_or(|s| s.params.is_empty()) {
            self.status = Some(format!("scene {} is empty (ctrl-click to store)", slot + 1).into());
            cx.notify();
            return;
        }
        let q = self.graph.perform.quantize;
        if q == Quantize::Immediate || !self.playing {
            self.apply_scene(slot);
        } else {
            let at = q.next(self.beat_now(), self.graph.tempo.beats_per_bar);
            self.perform.pending_scene = Some((slot, at));
        }
        cx.notify();
    }

    fn apply_scene(&mut self, slot: usize) {
        let Some(scene) = self.graph.perform.scenes.get(slot).cloned() else { return };
        for p in &mut self.graph.params {
            if let Some(v) = scene.params.get(&p.id) {
                p.value = *v;
            }
        }
        if scene.background.is_some_and(|b| self.graph.node(b).is_some()) {
            self.background = scene.background;
        }
        if let (Some(cue), Some((_, _, _, dur))) = (scene.cue, self.audio.transport()) {
            self.audio.seek(cue / dur.max(0.001));
        }
        self.midi.engine.reset_pickup();
        self.perform.pending_scene = None;
        let beat = self.beat_now();
        if let Some(rec) = &mut self.perform.recording {
            rec.take.push(beat, RecEvent::Scene(slot));
        }
        self.status = Some(format!("scene {}", slot + 1).into());
    }

    fn current_file_key(&self) -> Option<String> {
        self.audio.file().map(|f| f.path.to_string_lossy().into_owned())
    }

    pub(super) fn add_cue(&mut self) {
        let (Some(key), Some((_, _, pos, _))) = (self.current_file_key(), self.audio.transport()) else {
            self.status = Some("load an audio file to set cue points".into());
            return;
        };
        let cues = self.graph.perform.cues.entry(key).or_default();
        cues.push(pos);
        cues.sort_by(f32::total_cmp);
        self.status = Some(format!("cue at {pos:.2} s").into());
    }

    pub(super) fn jump_to_cue(&mut self, index: usize) {
        let Some(key) = self.current_file_key() else { return };
        let Some(&cue) = self.graph.perform.cues.get(&key).and_then(|c| c.get(index)) else {
            self.status = Some(format!("no cue {}", index + 1).into());
            return;
        };
        if let Some((_, _, _, dur)) = self.audio.transport() {
            self.audio.seek(cue / dur.max(0.001));
            self.audio.set_playing(true);
        }
    }

    /// Records changes, plays back takes, fires pending scene launches and song mode.
    /// Called every frame.
    pub(super) fn perform_frame(&mut self, cx: &mut Context<Self>) {
        let now = self.beat_now();

        if let Some(rec) = &mut self.perform.recording {
            for p in &self.graph.params {
                if rec.params.get(&p.id) != Some(&p.value) {
                    rec.params.insert(p.id, p.value);
                    rec.take.push(now, RecEvent::Param { id: p.id, value: p.value });
                }
            }
            if rec.background != self.background {
                rec.background = self.background;
                rec.take.push(now, RecEvent::Background(self.background));
            }
            for m in &self.graph.modulators {
                if let Some(at) = m.fired_at {
                    if rec.fired.get(&m.id) != Some(&at) {
                        rec.fired.insert(m.id, at);
                        rec.take.push(at, RecEvent::Fire(m.id));
                    }
                }
            }
            rec.take.length = rec.take.length.max(now);
        }

        if let Some(i) = self.perform.playing_take {
            let Some(take) = self.graph.perform.takes.get(i).cloned() else {
                self.stop_take(cx);
                return;
            };
            if now < self.perform.cursor {
                self.perform.cursor = -1.0; // restarted: replay from the top
            }
            for e in take.between(self.perform.cursor, now) {
                match &e.event {
                    RecEvent::Param { id, value } => {
                        if let Some(p) = self.graph.param_mut(*id) {
                            p.value = *value;
                        }
                    }
                    RecEvent::Fire(m) => {
                        if let Some(m) = self.graph.modulator_mut(*m) {
                            m.fired_at = Some(e.beat);
                        }
                    }
                    RecEvent::Background(b) => self.background = *b,
                    RecEvent::Scene(_) | RecEvent::Midi { .. } => {} // scenes arrive as params; MIDI plays on the audio thread
                }
            }
            if take.smooth {
                // Gliding takes set every keyframed control each frame.
                for (id, v) in take.state_at(now).params {
                    if let Some(p) = self.graph.param_mut(id) {
                        p.value = v;
                    }
                }
            }
            self.perform.cursor = now;
            if now > take.length + 0.5 {
                self.stop_take(cx);
                self.status = Some(format!("{} finished", take.name).into());
            }
        }

        if let Some((slot, at)) = self.perform.pending_scene {
            if now >= at {
                self.apply_scene(slot);
            }
        }

        if self.perform.song && self.playing {
            let bpb = self.graph.tempo.beats_per_bar;
            for slot in self.graph.perform.arrangement.launches_between(self.perform.last_beat, now, bpb) {
                self.apply_scene(slot);
            }
        }
        self.perform.last_beat = now;
    }

    pub(super) fn render_perform_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let section = |title: String| div().px_3().pt_3().pb_1().text_xs().text_color(rgb(MOD_COLOR)).child(title);
        let chip = |key: String, label: String, color: u32, on: bool| {
            div()
                .id(SharedString::from(key))
                .px_1()
                .rounded_sm()
                .text_xs()
                .whitespace_nowrap()
                .cursor_pointer()
                .text_color(rgb(color))
                .bg(rgb(if on { 0x1b3532 } else { colors::BG }))
                .hover(|s| s.bg(rgb(colors::BORDER)))
                .child(label)
        };
        let recording = self.perform.recording.is_some();
        let bpb = self.graph.tempo.beats_per_bar.max(1) as f64;

        let takes: Vec<AnyElement> = self
            .graph
            .perform
            .takes
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let playing = self.perform.playing_take == Some(i);
                div()
                    .px_3()
                    .py(px(2.))
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_xs()
                    .child(div().flex_1().child(format!(
                        "{} · {:.1} bars · {} events{}",
                        t.name,
                        t.length / bpb,
                        t.events.len(),
                        if t.audio.is_some() { " · mic" } else { "" }
                    )))
                    .child(chip(format!("tplay-{i}"), if playing { "■".into() } else { "▶".into() }, MOD_COLOR, playing).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            if this.perform.playing_take == Some(i) {
                                this.stop_take(cx);
                            } else {
                                this.play_take(i, cx);
                            }
                        }),
                    ))
                    .child(chip(format!("tedit-{i}"), "edit".into(), colors::TEXT, self.timeline == Some(i)).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            // A collapsed timeline unfolds rather than closing.
                            let shown = this.timeline == Some(i) && !this.layout.bottom;
                            this.timeline = if shown { None } else { Some(i) };
                            this.set_layout(|l| l.bottom = false, cx);
                        }),
                    ))
                    .child(chip(format!("tdel-{i}"), "×".into(), colors::MUTED, false).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            if this.perform.playing_take.is_some() {
                                this.stop_take(cx);
                            }
                            if i < this.graph.perform.takes.len() {
                                this.graph.perform.takes.remove(i);
                            }
                            this.timeline = None;
                            cx.notify();
                        }),
                    ))
                    .into_any_element()
            })
            .collect();

        let scenes: Vec<AnyElement> = (0..SCENE_SLOTS)
            .map(|slot| {
                let filled = self.graph.perform.scenes.get(slot).is_some_and(|s| !s.params.is_empty());
                let pending = self.perform.pending_scene.is_some_and(|(s, _)| s == slot);
                let selected = self.perform.selected_scene == slot;
                chip(
                    format!("scene-{slot}"),
                    format!("{}{}", slot + 1, if pending { "…" } else { "" }),
                    if filled { MOD_COLOR } else { colors::MUTED },
                    selected,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        this.perform.selected_scene = slot;
                        if ev.modifiers.control || ev.modifiers.shift {
                            this.store_scene(slot);
                        } else {
                            this.launch_scene(slot, cx);
                        }
                        this.push_scene();
                        cx.notify();
                    }),
                )
                .into_any_element()
            })
            .collect();

        let current_bar = (self.clock.beat / bpb).floor().max(0.0) as u32;
        let bars: Vec<AnyElement> = (0..ARRANGEMENT_BARS)
            .map(|bar| {
                let scene = self.graph.perform.arrangement.slots.iter().find(|(b, _)| *b == bar).map(|(_, s)| *s);
                let here = self.playing && bar == current_bar;
                div()
                    .id(("bar", bar as usize))
                    .w(px(30.))
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_sm()
                    .text_xs()
                    .cursor_pointer()
                    .border_1()
                    .border_color(rgb(if here { colors::PORT_OUT } else { colors::BORDER }))
                    .bg(rgb(if scene.is_some() { 0x1b3532 } else { colors::BG }))
                    .text_color(rgb(if scene.is_some() { MOD_COLOR } else { colors::MUTED }))
                    .child(scene.map_or(format!("{}", bar + 1), |s| format!("S{}", s + 1)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            let selected = this.perform.selected_scene;
                            let current = this.graph.perform.arrangement.slots.iter().find(|(b, _)| *b == bar).map(|(_, s)| *s);
                            let next = if current == Some(selected) { None } else { Some(selected) };
                            this.graph.perform.arrangement.set(bar, next);
                            cx.notify();
                        }),
                    )
                    .into_any_element()
            })
            .collect();

        let cues: Vec<AnyElement> = self
            .current_file_key()
            .and_then(|k| self.graph.perform.cues.get(&k).cloned())
            .unwrap_or_default()
            .into_iter()
            .enumerate()
            .map(|(i, t)| {
                chip(format!("cue-{i}"), format!("{} · {t:.1}s", i + 1), colors::TEXT, false)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            if ev.modifiers.control {
                                if let Some(k) = this.current_file_key() {
                                    if let Some(c) = this.graph.perform.cues.get_mut(&k) {
                                        if i < c.len() {
                                            c.remove(i);
                                        }
                                    }
                                }
                            } else {
                                this.jump_to_cue(i);
                            }
                            cx.notify();
                        }),
                    )
                    .into_any_element()
            })
            .collect();

        let quantize = self.graph.perform.quantize;
        div()
            .id("perform-panel")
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
                    .gap_2()
                    .child(
                        Button::new("record")
                            .small()
                            .when(recording, |b| b.danger())
                            .label(if recording { "■ Stop recording" } else { "● Record take" })
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_record(cx))),
                    ),
            )
            .child(div().px_3().pt_1().text_color(rgb(colors::MUTED)).child(
                "Recording restarts at bar 1 and captures control moves, envelope fires, the background, played MIDI and (with Mic) the microphone.",
            ))
            .child(section("TAKES".into()))
            .when(takes.is_empty(), |d| d.child(div().px_3().text_color(rgb(colors::MUTED)).child("none yet")))
            .children(takes)
            .child(section(format!("SCENES · click launches (on the next {}), ctrl-click stores", quantize.label())))
            .child(div().px_3().flex().flex_wrap().gap_1().children(scenes))
            .child(
                div().px_3().pt_1().flex().gap_1().children([Quantize::Immediate, Quantize::Beat, Quantize::Bar].map(|q| {
                    chip(format!("q-{}", q.label()), format!("launch: {}", q.label()), colors::TEXT, quantize == q).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.graph.perform.quantize = q;
                            cx.notify();
                        }),
                    )
                })),
            )
            .child(section(format!(
                "ARRANGEMENT · click a bar to place scene {} (again to clear)",
                self.perform.selected_scene + 1
            )))
            .child(
                div().px_3().flex().gap_1().child(
                    chip("song".into(), if self.perform.song { "song mode on".into() } else { "song mode off".into() }, MOD_COLOR, self.perform.song)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.perform.song = !this.perform.song;
                                this.perform.last_beat = -1.0;
                                cx.notify();
                            }),
                        ),
                ),
            )
            .child(div().px_3().pt_1().flex().flex_wrap().gap_1().children(bars))
            .child(section("CUES · for the loaded file; ctrl-click removes".into()))
            .child(
                div()
                    .px_3()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .child(chip("cue-add".into(), "+ cue here".into(), MOD_COLOR, false).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.add_cue();
                            cx.notify();
                        }),
                    ))
                    .children(cues),
            )
    }
}
