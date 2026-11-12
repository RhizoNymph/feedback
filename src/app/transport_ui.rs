//! The transport in the toolbar: play/stop, restart, tempo (typed or tapped), meter, and
//! the bar/beat counter.

use std::time::Duration;

use gpui_kit::component::input::Input;

use crate::engine::{Command, TransportCommand};
use crate::modulation::{MAX_BPM, MIN_BPM};

use super::*;

/// Taps further apart than this start a new count.
const TAP_RESET: Duration = Duration::from_secs(2);
const TAPS_KEPT: usize = 6;

pub(super) fn fmt_bpm(bpm: f64) -> String {
    let s = format!("{bpm:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

impl FeedbackApp {
    pub(super) fn toggle_pause(&mut self, _: &TogglePause, _: &mut Window, cx: &mut Context<Self>) {
        self.play_pause(cx);
    }

    pub(super) fn play_pause(&mut self, cx: &mut Context<Self>) {
        self.playing = !self.playing;
        self.engine_command(Command::Transport(TransportCommand::Play(self.playing)));
        self.push_scene();
        cx.notify();
    }

    pub(super) fn restart(&mut self, _: &Restart, _: &mut Window, cx: &mut Context<Self>) {
        self.restart_transport(cx);
    }

    /// Back to bar 1, beat 1 (and `iTime` 0).
    pub(super) fn restart_transport(&mut self, cx: &mut Context<Self>) {
        self.restart += 1;
        self.engine_command(Command::Transport(TransportCommand::Restart));
        for m in &mut self.graph.modulators {
            m.fired_at = None;
        }
        self.push_scene();
        cx.notify();
    }

    pub(super) fn engine_command(&mut self, command: Command) {
        if let Some(e) = &mut self.audio.engine {
            e.send(command);
        }
    }

    /// Sends the whole transport state to the engine (at startup).
    pub(super) fn sync_engine_transport(&mut self) {
        let t = self.graph.tempo;
        self.engine_command(Command::Transport(TransportCommand::Tempo(t.bpm)));
        self.engine_command(Command::Transport(TransportCommand::BeatsPerBar(t.beats_per_bar)));
        self.engine_command(Command::Transport(TransportCommand::Play(self.playing)));
        self.sync_link();
        // A restarted engine needs Live's clock again (sent by the next frame).
        self.live_engine_key = None;
    }

    /// Joins or leaves the Link session to match the project setting. The Link instance is
    /// created here and handed to the audio thread, which runs it.
    pub(super) fn sync_link(&mut self) {
        if self.graph.link {
            let link = Box::new(crate::link::Link::new(self.graph.tempo.bpm));
            self.engine_command(Command::LinkOn(link));
        } else {
            self.engine_command(Command::LinkOff);
            self.link_peers = None;
        }
    }

    /// Beat position right now, between frames.
    pub(super) fn beat_now(&self) -> f64 {
        if self.playing {
            self.clock.beat + self.clock_at.elapsed().as_secs_f64() * self.graph.tempo.bpm / 60.0
        } else {
            self.clock.beat
        }
    }

    pub(super) fn set_bpm_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let Ok(bpm) = text.trim().parse::<f64>() else { return };
        if (MIN_BPM..=MAX_BPM).contains(&bpm) && bpm != self.graph.tempo.bpm {
            self.graph.tempo.bpm = bpm;
            self.engine_command(Command::Transport(TransportCommand::Tempo(bpm)));
            self.push_scene();
            cx.notify();
        }
    }

    /// The BPM field needs a window to update, so taps refresh it on the next render.
    pub(super) fn sync_bpm_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.bpm_stale) {
            let text = fmt_bpm(self.graph.tempo.bpm);
            self.bpm_input.update(cx, |s, cx| s.set_value(text, window, cx));
        }
    }

    /// Sets the tempo from MIDI or code (pushed to Link like a typed tempo).
    pub(super) fn set_tempo(&mut self, bpm: f64, cx: &mut Context<Self>) {
        let bpm = (bpm.clamp(MIN_BPM, MAX_BPM) * 100.0).round() / 100.0;
        if bpm != self.graph.tempo.bpm {
            self.graph.tempo.bpm = bpm;
            self.engine_command(Command::Transport(TransportCommand::Tempo(bpm)));
            self.bpm_stale = true;
            self.push_scene();
            cx.notify();
        }
    }

    pub(super) fn tap(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        if self.taps.last().is_some_and(|t| now - *t > TAP_RESET) {
            self.taps.clear();
        }
        self.taps.push(now);
        if self.taps.len() > TAPS_KEPT {
            self.taps.remove(0);
        }
        if let [first, .., last] = self.taps[..] {
            let interval = (last - first).as_secs_f64() / (self.taps.len() - 1) as f64;
            let bpm = (60.0 / interval).clamp(MIN_BPM, MAX_BPM);
            self.graph.tempo.bpm = (bpm * 10.0).round() / 10.0;
            self.engine_command(Command::Transport(TransportCommand::Tempo(self.graph.tempo.bpm)));
            self.bpm_stale = true;
            self.push_scene();
        }
        cx.notify();
    }

    pub(super) fn render_transport(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let per_bar = self.graph.tempo.beats_per_bar;
        let beat_in_bar = (self.clock.beat.max(0.0) % per_bar as f64) as u32;
        div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                Button::new("restart")
                    .small()
                    .ghost()
                    .label("⇤")
                    .tooltip("Back to bar 1 (Ctrl+Shift+P)")
                    .on_click(cx.listener(|this, _, window, cx| this.restart(&Restart, window, cx))),
            )
            .child(
                Button::new("play")
                    .small()
                    .when(self.playing, |b| b.primary())
                    .label(if self.playing { "❚❚" } else { "▶" })
                    .tooltip("Play / stop (Ctrl+P)")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_pause(&TogglePause, window, cx)
                    })),
            )
            .child(div().w(px(58.)).child(Input::new(&self.bpm_input).small()))
            .child(div().text_xs().text_color(rgb(colors::MUTED)).child("BPM"))
            .child(
                Button::new("tap")
                    .small()
                    .ghost()
                    .label("TAP")
                    .on_click(cx.listener(|this, _, _, cx| this.tap(cx))),
            )
            .child(
                Button::new("meter")
                    .small()
                    .ghost()
                    .label(format!("{per_bar}/4"))
                    .tooltip("Beats per bar")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let t = &mut this.graph.tempo;
                        t.beats_per_bar = if t.beats_per_bar >= 7 { 2 } else { t.beats_per_bar + 1 };
                        let n = t.beats_per_bar;
                        this.engine_command(Command::Transport(TransportCommand::BeatsPerBar(n)));
                        this.push_scene();
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .w(px(58.))
                    .font_family("Consolas")
                    .text_sm()
                    .text_color(rgb(if self.playing { colors::TEXT } else { colors::MUTED }))
                    .child(self.clock.position(per_bar)),
            )
            .child(
                Button::new("link")
                    .small()
                    .when(self.graph.link, |b| b.primary())
                    .label(match (self.link_peers, self.graph.link) {
                        (Some(n), true) if n > 0 => format!("LINK {n}"),
                        _ => "LINK".into(),
                    })
                    .tooltip("Ableton Link: share tempo, beat and play/stop with Live and other apps on this network")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.graph.link = !this.graph.link;
                        if this.audio.engine.is_none() && this.graph.link {
                            this.status = Some("Link needs the audio engine, which isn't running (no output device?)".into());
                        }
                        this.sync_link();
                        this.push_scene();
                        cx.notify();
                    })),
            )
            .child(self.render_live_chip(cx))
            .child(div().flex().gap(px(3.)).children((0..per_bar).map(|i| {
                let on = i == beat_in_bar;
                div().size(px(7.)).rounded_full().bg(rgb(match (on, i) {
                    (true, 0) => colors::PORT_OUT,
                    (true, _) => colors::ACCENT,
                    _ => colors::BORDER,
                }))
            })))
    }
}
