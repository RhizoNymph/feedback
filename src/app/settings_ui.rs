//! Audio device settings: output device and mode, microphone. Machine-level (see
//! `settings.rs`), applied by restarting the engine.

use crate::engine::Engine;
use crate::settings::Settings;

use super::*;

/// The settings being edited, and the device lists read when the dialog opened.
pub(super) struct AudioSettingsDialog {
    draft: Settings,
    outputs: Vec<String>,
    inputs: Vec<String>,
}

type SetDevice = fn(&mut Settings, Option<String>);

impl FeedbackApp {
    pub(super) fn open_audio_settings(&mut self, cx: &mut Context<Self>) {
        self.audio_settings = Some(AudioSettingsDialog {
            draft: self.audio.settings.clone(),
            outputs: Engine::output_devices(),
            inputs: Engine::input_devices(),
        });
        cx.notify();
    }

    fn engine_summary(&self) -> String {
        match (&self.audio.engine, &self.audio.engine_error) {
            (Some(e), err) => format!(
                "{} @ {} Hz, {} mode, {:.0} ms output latency{}",
                e.device_name,
                e.sample_rate,
                if e.exclusive { "exclusive" } else { "shared" },
                e.latency.as_secs_f32() * 1000.0,
                err.as_ref().map_or(String::new(), |e| format!(" ({e})")),
            ),
            (None, Some(e)) => format!("audio engine not running: {e}"),
            (None, None) => "audio engine not running".into(),
        }
    }

    fn apply_audio_settings(&mut self, cx: &mut Context<Self>) {
        let Some(mut d) = self.audio_settings.take() else { return };
        // The draft was copied when the dialog opened; keep the layout as it is now.
        d.draft.layout = self.layout;
        if let Err(e) = d.draft.save() {
            self.status = Some(format!("could not save settings: {e:#}").into());
        }
        let restart = d.draft.output_device != self.audio.settings.output_device
            || d.draft.exclusive != self.audio.settings.exclusive;
        let mic_changed = d.draft.input_device != self.audio.settings.input_device;
        if restart {
            self.audio.restart(d.draft);
            // The audio thread starts empty: re-add nodes, resend the transport and Link.
            self.audio_sync = Default::default();
            self.sync_engine_transport();
        } else {
            self.audio.settings = d.draft;
        }
        if mic_changed && matches!(self.audio.source, crate::audio::Source::Mic(_)) {
            if let Err(e) = self.audio.start_mic() {
                self.status = Some(format!("microphone: {e:#}").into());
            }
        }
        self.status = Some(format!("audio: {}", self.engine_summary()).into());
        self.push_scene();
        cx.notify();
    }

    fn device_list(
        &self,
        prefix: &'static str,
        names: &[String],
        current: &Option<String>,
        set: SetDevice,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut items: Vec<AnyElement> = vec![settings_choice(format!("{prefix}-default"), "system default".into(), current.is_none())
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(d) = &mut this.audio_settings {
                    set(&mut d.draft, None);
                }
                cx.notify();
            }))
            .into_any_element()];
        for (i, name) in names.iter().enumerate() {
            let n = name.clone();
            items.push(
                settings_choice(format!("{prefix}-{i}"), name.clone(), current.as_deref() == Some(name))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(d) = &mut this.audio_settings {
                            set(&mut d.draft, Some(n.clone()));
                        }
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        div().flex().flex_wrap().gap_1().children(items)
    }

    pub(super) fn render_audio_settings(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let d = self.audio_settings.as_ref()?;
        let exclusive = d.draft.exclusive;
        let label = |t: &'static str| div().text_xs().text_color(rgb(colors::MUTED)).child(t);
        Some(
            div()
                .id("audio-settings-overlay")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(0x0b0c0fcc))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .w(px(620.))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_4()
                        .rounded_lg()
                        .border_1()
                        .border_color(rgb(colors::BORDER))
                        .bg(rgb(colors::PANEL))
                        .text_color(rgb(colors::TEXT))
                        .child(div().text_sm().child("Audio settings"))
                        .child(div().text_xs().text_color(rgb(colors::MUTED)).child(format!("now: {}", self.engine_summary())))
                        .child(label("Output"))
                        .child(self.device_list("out", &d.outputs, &d.draft.output_device, |s, v| s.output_device = v, cx))
                        .child(label("Mode"))
                        .child(
                            div()
                                .flex()
                                .gap_1()
                                .child(settings_choice("mode-shared".into(), "shared (works alongside Live)".into(), !exclusive).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        if let Some(d) = &mut this.audio_settings {
                                            d.draft.exclusive = false;
                                        }
                                        cx.notify();
                                    }),
                                ))
                                .child(settings_choice("mode-excl".into(), "exclusive (low latency)".into(), exclusive).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        if let Some(d) = &mut this.audio_settings {
                                            d.draft.exclusive = true;
                                        }
                                        cx.notify();
                                    }),
                                )),
                        )
                        .child(label(
                            "Exclusive mode gives this app the device alone (no other app, Live included, can play through it) for a few ms of latency instead of about 40.",
                        ))
                        .child(label("Microphone"))
                        .child(self.device_list("in", &d.inputs, &d.draft.input_device, |s, v| s.input_device = v, cx))
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .pt_1()
                                .child(div().flex_1())
                                .child(Button::new("audio-cancel").small().ghost().label("Cancel").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.audio_settings = None;
                                        cx.notify();
                                    }),
                                ))
                                .child(
                                    Button::new("audio-apply")
                                        .small()
                                        .primary()
                                        .label("Apply")
                                        .on_click(cx.listener(|this, _, _, cx| this.apply_audio_settings(cx))),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }
}

fn settings_choice(key: String, label: String, on: bool) -> Stateful<Div> {
    div()
        .id(SharedString::from(key))
        .px_2()
        .py(px(2.))
        .rounded_md()
        .text_sm()
        .cursor_pointer()
        .border_1()
        .border_color(rgb(if on { colors::ACCENT } else { colors::BORDER }))
        .text_color(rgb(if on { colors::ACCENT } else { colors::TEXT }))
        .bg(rgb(if on { 0x22344d } else { colors::BG }))
        .hover(|s| s.border_color(rgb(colors::ACCENT)))
        .child(label)
}
