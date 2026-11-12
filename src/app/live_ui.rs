//! Live through the Feedback Bridge plugin (`crate::live_bridge`): the per-frame update, the
//! LIVE chip in the transport, the track chips in the AUDIO card, and audio-band modulators
//! that follow one track.

use gpui_kit::component::input::Input;

use crate::audio::{self, Source};
use crate::live_bridge::{self, DEFAULT_OUTPUT_LATENCY_MS};
use crate::modulation::ModKind;

use super::*;

impl FeedbackApp {
    /// Takes in the bridged tracks' audio and keeps the transport display in step with Live.
    /// Called every frame, before the audio analysis.
    pub(super) fn live_frame(&mut self, cx: &mut Context<Self>) {
        let before: Vec<(u64, String, bool)> =
            self.bridge.peers.iter().map(|p| (p.instance, p.name.clone(), p.active)).collect();
        let hub = &mut self.midi.hub;
        self.bridge.frame(|device| hub.port_id(device));
        let after: Vec<(u64, String, bool)> =
            self.bridge.peers.iter().map(|p| (p.instance, p.name.clone(), p.active)).collect();
        if before != after {
            cx.notify();
        }
        // The audio engine follows Live's song position too, so the app's sequences, synced
        // effects and Link line up with the song, not just with the beat.
        let clock = self.live_clock();
        let key = clock.as_ref().map(|c| c.key());
        if self.live_engine_key != Some(key) && self.audio.engine.is_some() {
            self.live_engine_key = Some(key);
            self.engine_command(crate::engine::Command::LiveClock(clock.map(Box::new)));
        }
        if let Some(t) = self.live_clock().and_then(|c| c.at(Instant::now())) {
            // Like Link: Live's tempo, meter and play state win while it's the clock.
            if let Some(bpm) = t.bpm {
                if (bpm - self.graph.tempo.bpm).abs() > 0.005 {
                    self.graph.tempo.bpm = (bpm * 100.0).round() / 100.0;
                    self.bpm_stale = true;
                }
            }
            if let Some(per_bar) = t.beats_per_bar {
                self.graph.tempo.beats_per_bar = per_bar;
            }
            self.playing = t.playing;
        }
    }

    /// Live's transport, when a bridged track reports one and the project follows it.
    pub(super) fn live_clock(&self) -> Option<live_bridge::LiveClock> {
        if self.graph.own_clock {
            return None;
        }
        self.bridge.clock(self.audio.settings.live_latency_ms.unwrap_or(DEFAULT_OUTPUT_LATENCY_MS))
    }

    /// Bridged tracks that audio-band modulators follow, analysed for this frame.
    pub(super) fn update_live_bands(&mut self, fps: f32) {
        let wanted: HashSet<u64> = self
            .graph
            .modulators
            .iter()
            .filter(|m| matches!(m.kind, ModKind::AudioBand(_)))
            .filter_map(|m| m.live)
            .collect();
        if wanted.is_empty() {
            return;
        }
        self.bridge.analyze(&wanted, fps);
        for m in &self.graph.modulators {
            let (ModKind::AudioBand(band), Some(track)) = (&m.kind, m.live) else { continue };
            let target = self
                .bridge
                .analyzer(track)
                .map_or(0.0, |a| (a.band_level(band) * band.gain).clamp(0.0, 1.0));
            let level = self.mod_band_levels.entry(m.id).or_insert(0.0);
            audio::follow(level, target, band, fps);
        }
    }

    /// Points an audio-band modulator at one bridged track (`None`: back to the audio card).
    pub(super) fn set_band_live(&mut self, id: NodeId, track: Option<u64>, cx: &mut Context<Self>) {
        self.checkpoint();
        let name = track.and_then(|t| self.bridge.peer(t)).map(live_bridge::label);
        if let Some(m) = self.graph.modulator_mut(id) {
            m.live = track;
            if track.is_some() {
                m.source = None;
            }
            self.status = Some(match name {
                Some(n) => format!("{} follows {n} in Live (click its chip for the next track)", m.name).into(),
                None => format!("{} follows the audio card again", m.name).into(),
            });
        }
        cx.notify();
    }

    /// The next choice for a modulator's Live chip: the audio card, then each track in turn.
    pub(super) fn next_live_track(&self, current: Option<u64>) -> Option<u64> {
        let ids: Vec<u64> = self.bridge.peers.iter().map(|p| p.instance).collect();
        match current.and_then(|c| ids.iter().position(|i| *i == c)) {
            None if current.is_none() => ids.first().copied(),
            None => None,
            Some(i) => ids.get(i + 1).copied(),
        }
    }

    /// The label of a modulator's track, or "gone" while Live (or the track) is away.
    pub(super) fn live_track_label(&self, track: u64) -> String {
        self.bridge.peer(track).map_or("track not connected".into(), live_bridge::label)
    }

    /// The LIVE chip beside LINK: how many tracks are bridged; click to follow Live's clock or
    /// keep the app's own.
    pub(super) fn render_live_chip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tracks = self.bridge.peers.len();
        let following = tracks > 0 && !self.graph.own_clock && self.live_clock().is_some();
        Button::new("live-bridge")
            .small()
            .when(following, |b| b.primary())
            .label(if tracks > 0 { format!("LIVE {tracks}") } else { "LIVE".into() })
            .tooltip(if self.graph.own_clock {
                "Feedback Bridge: keeping the app's own clock. Click to follow Live's song position"
            } else {
                "Feedback Bridge: the visuals follow Live's song position while a track with the plugin plays. Click to keep the app's own clock"
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.graph.own_clock = !this.graph.own_clock;
                this.status = Some(if this.graph.own_clock {
                    "keeping the app's own clock".into()
                } else if this.bridge.peers.is_empty() {
                    "following Live once a track has the Feedback Bridge plugin on it".into()
                } else {
                    "following Live's song position".into()
                });
                this.push_scene();
                cx.notify();
            }))
    }

    /// Listens to Live: all bridged tracks, or one.
    pub(super) fn use_live(&mut self, track: Option<u64>, cx: &mut Context<Self>) {
        self.audio.use_live(track);
        self.status = Some(match (track, self.bridge.peers.is_empty()) {
            (_, true) => "no tracks yet: put the Feedback Bridge plugin on a track in Live".into(),
            (None, false) => "listening to every bridged track in Live".into(),
            (Some(t), false) => format!("listening to {} in Live", self.live_track_label(t)).into(),
        });
        cx.notify();
    }

    /// The AUDIO card's footer while it listens to Live: a chip per track (double-click to
    /// name it; the plugin keeps the name in the Live set).
    pub(super) fn render_live_tracks(&self, current: Option<u64>, cx: &mut Context<Self>) -> AnyElement {
        if let Some((_, input, _)) = &self.live_rename {
            return div().h(px(18.)).w_full().child(Input::new(input).small()).into_any_element();
        }
        if self.bridge.peers.is_empty() {
            let why = match &self.bridge.error {
                Some(e) => format!("bridge unavailable: {e}"),
                None => "put the Feedback Bridge plugin on a track in Live".into(),
            };
            return div().h(px(18.)).text_xs().text_color(rgb(colors::MUTED)).child(why).into_any_element();
        }
        let chip = |id: String, label: String, on: bool| super::modulators_ui::chip(id, label, on);
        div()
            .h(px(18.))
            .flex()
            .items_center()
            .gap_1()
            .overflow_hidden()
            .child(chip("live-all".into(), "all".into(), current.is_none()).on_click(cx.listener(|this, _, _, cx| this.use_live(None, cx))))
            .children(self.bridge.peers.iter().map(|p| {
                let (instance, slot) = (p.instance, p.slot);
                let label = live_bridge::label(p);
                chip(format!("live-{instance}"), label, current == Some(instance))
                    .when(!p.active, |c| c.opacity(0.5))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                            if ev.click_count >= 2 {
                                this.begin_live_rename(slot, instance, window, cx);
                            } else {
                                this.use_live(Some(instance), cx);
                            }
                        }),
                    )
            }))
            .into_any_element()
    }

    fn begin_live_rename(&mut self, slot: usize, instance: u64, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.bridge.peer(instance).map(live_bridge::label).unwrap_or_default();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name));
        let sub = cx.subscribe_in(&input, window, move |this, input, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                let new = input.read(cx).value().trim().to_string();
                if !new.is_empty() && this.bridge.peer(instance).is_some_and(|p| p.slot == slot) {
                    this.bridge.rename(slot, &new);
                    this.status = Some(format!("named the track {new} (saved with the Live set)").into());
                }
                this.live_rename = None;
                cx.notify();
            }
        });
        input.update(cx, |i, cx| i.focus(window, cx));
        self.live_rename = Some((slot, input, sub));
        cx.notify();
    }

    /// The audio card's source line while it listens to Live.
    pub(super) fn live_source_label(&self, track: Option<u64>) -> String {
        match (track, self.bridge.peers.len()) {
            (_, 0) => "Live · no bridged tracks".into(),
            (None, n) => format!("Live · all {n} track{}", if n == 1 { "" } else { "s" }),
            (Some(t), _) => format!("Live · {}", self.live_track_label(t)),
        }
    }

    /// Analyses Live for the audio card, in place of `AudioEngine::analyze`.
    pub(super) fn analyze_live(&mut self, track: Option<u64>, fps: f32) {
        let window = self.bridge.window(track);
        let rate = self.bridge.sample_rate();
        self.audio.analyze_window(&window, rate, fps);
    }
}

pub(super) fn is_live(source: &Source) -> Option<Option<u64>> {
    match source {
        Source::Live(t) => Some(*t),
        _ => None,
    }
}
