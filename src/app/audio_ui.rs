//! Audio source card in the control bar, and per-frame audio analysis feeding the
//! "Audio band" controls and the `iAudio` texture.

use crate::audio::{self, AudioEngine, Source};
use crate::modulation::ModKind;
use crate::renderer::AUDIO_TEXTURE_WIDTH;

use super::*;

pub(super) const AUDIO_CARD_W: f32 = 330.0;
const SPECTRUM_COLUMNS: usize = 96;
const MIN_HZ: f32 = 20.0;
const MAX_HZ: f32 = 20_000.0;

/// Position (0..1) of a frequency on the spectrum's log axis, and back.
pub(super) fn hz_to_x(hz: f32) -> f32 {
    ((hz.max(MIN_HZ) / MIN_HZ).ln() / (MAX_HZ / MIN_HZ).ln()).clamp(0.0, 1.0)
}

pub(super) fn x_to_hz(x: f32) -> f32 {
    MIN_HZ * (MAX_HZ / MIN_HZ).powf(x.clamp(0.0, 1.0))
}

impl FeedbackApp {
    /// Analyse the latest audio and drive every audio-band control. Called once per frame.
    pub(super) fn update_audio(&mut self) {
        // The live loop runs at roughly 60 fps; use the measured rate so smoothing stays right.
        let fps = self.fps.clamp(1.0, 240.0);
        self.update_node_taps(fps);
        self.update_live_bands(fps);
        if !self.audio.active() {
            if self.audio_texture.is_some() || self.mod_band_levels.values().any(|l| *l > 0.0) {
                // Silence: zero spectrum, flat waveform, band modulators at zero.
                self.audio_texture = Some(audio::silent_texture(AUDIO_TEXTURE_WIDTH as usize).into());
                let sourced: HashSet<NodeId> =
                    self.graph.modulators.iter().filter(|m| m.source.is_some() || m.live.is_some() || matches!(m.kind, crate::modulation::ModKind::Probe(_))).map(|m| m.id).collect();
                self.mod_band_levels.retain(|id, _| sourced.contains(id));
            }
            return;
        }
        match super::live_ui::is_live(&self.audio.source) {
            Some(track) => self.analyze_live(track, fps),
            None => self.audio.analyze(fps),
        }
        for m in &self.graph.modulators {
            let crate::modulation::ModKind::AudioBand(band) = m.kind else { continue };
            if m.source.is_some() || m.live.is_some() {
                continue; // follows its own node (update_node_taps) or track (update_live_bands)
            }
            let target = (self.audio.analyzer.band_level(&band) * band.gain).clamp(0.0, 1.0);
            let level = self.mod_band_levels.entry(m.id).or_insert(0.0);
            audio::follow(level, target, &band, fps);
        }
        self.audio_texture =
            Some(self.audio.analyzer.texture_bytes(AUDIO_TEXTURE_WIDTH as usize).into());
    }

    /// Analyses each audio node an audio-band modulator follows, from its own engine tap.
    fn update_node_taps(&mut self, fps: f32) {
        let Some(engine) = self.audio.engine.as_mut() else { return };
        let rate = engine.sample_rate as f32;
        let sync = &mut self.audio_sync;
        let by_tap: HashMap<usize, NodeId> = sync.taps.iter().map(|(n, t)| (*t, *n)).collect();
        for (i, rx) in engine.node_taps.iter_mut().enumerate() {
            // Always drain, so an unused tap never fills up.
            let Some(node) = by_tap.get(&i) else {
                while rx.pop().is_ok() {}
                continue;
            };
            let (window, analyzer) = sync
                .node_analysis
                .entry(*node)
                .or_insert_with(|| (std::collections::VecDeque::with_capacity(audio::FFT_SIZE), audio::Analyzer::new()));
            while let Ok(s) = rx.pop() {
                if window.len() == audio::FFT_SIZE {
                    window.pop_front();
                }
                window.push_back(s);
            }
            let samples: Vec<f32> = window.iter().copied().collect();
            analyzer.analyze(&samples, rate, fps);
        }
        sync.node_analysis.retain(|n, _| sync.taps.contains_key(n));
        for m in &self.graph.modulators {
            let (crate::modulation::ModKind::AudioBand(band), Some(src)) = (&m.kind, m.source) else { continue };
            let band = *band;
            let target = sync
                .node_analysis
                .get(&src)
                .map_or(0.0, |(_, a)| (a.band_level(&band) * band.gain).clamp(0.0, 1.0));
            let level = self.mod_band_levels.entry(m.id).or_insert(0.0);
            audio::follow(level, target, &band, fps);
        }
    }

    /// Sets an audio-band modulator's range from a drag across the spectrum.
    pub(super) fn drag_band(&mut self, id: NodeId, start_hz: f32, position: Point<Pixels>) {
        let b = self.spectrum_bounds.get();
        let x = f32::from(position.x - b.origin.x) / f32::from(b.size.width).max(1.0);
        let hz = x_to_hz(x);
        if let Some(ModKind::AudioBand(band)) = self.graph.modulator_mut(id).map(|m| &mut m.kind) {
            band.low_hz = start_hz.min(hz);
            band.high_hz = start_hz.max(hz).max(band.low_hz + 1.0);
        }
    }

    pub(super) fn use_mic(&mut self, cx: &mut Context<Self>) {
        self.status = Some(match self.audio.start_mic() {
            Ok(()) => "listening to the microphone".into(),
            Err(e) => format!("microphone: {e:#}").into(),
        });
        cx.notify();
    }

    fn open_audio_file(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open audio".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |this, cx| this.load_audio(path, cx));
        })
        .detach();
    }

    /// Decodes a file in the background and plays it.
    pub(super) fn load_audio(&mut self, path: std::path::PathBuf, cx: &mut Context<Self>) {
        self.audio_loading = true;
        self.status = Some(format!("decoding {}…", path.display()).into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let decoded = cx
                .background_executor()
                .spawn(async move { AudioEngine::decode(&path) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.audio_loading = false;
                this.status = Some(match decoded.and_then(|f| this.audio.play_file(f)) {
                    Ok(()) => "playing".into(),
                    Err(e) => format!("audio file: {e:#}").into(),
                });
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_audio_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let columns: Vec<f32> = (0..SPECTRUM_COLUMNS)
            .map(|i| {
                let lo = x_to_hz(i as f32 / SPECTRUM_COLUMNS as f32);
                let hi = x_to_hz((i + 1) as f32 / SPECTRUM_COLUMNS as f32);
                self.audio.analyzer.spectrum_at(lo).max(self.audio.analyzer.spectrum_at(hi))
            })
            .collect();
        // A selected audio-band modulator's range can be dragged out on the spectrum.
        let editing_band = match self.selection.iter().collect::<Vec<_>>()[..] {
            [id] => self
                .graph
                .modulator(*id)
                .filter(|m| matches!(m.kind, ModKind::AudioBand(_)))
                .map(|m| m.id),
            _ => None,
        };
        // Controls fed by the hovered control's band modulators light up too.
        let hovered_sources: Vec<NodeId> = self
            .hover_param
            .and_then(|p| self.graph.param(p))
            .map(|p| p.mods.iter().map(|r| r.source).collect())
            .unwrap_or_default();
        // (start x, end x, emphasised) for every band.
        let bands: Vec<(f32, f32, bool)> = self
            .graph
            .modulators
            .iter()
            .filter_map(|m| {
                let ModKind::AudioBand(b) = m.kind else { return None };
                let hot = self.hover_mod == Some(m.id)
                    || editing_band == Some(m.id)
                    || hovered_sources.contains(&m.id);
                Some((hz_to_x(b.low_hz), hz_to_x(b.high_hz), hot))
            })
            .collect();
        let spectrum_bounds = self.spectrum_bounds.clone();
        let seek_bounds = self.seek_bounds.clone();
        let transport = self.audio.transport();

        let source_label: SharedString = match (&self.audio.source, self.audio_loading) {
            (_, true) => "decoding…".into(),
            (Source::None, _) => "no audio input".into(),
            (Source::Mic(name), _) => format!("mic · {name}").into(),
            (Source::File(name), _) => name.clone().into(),
            (Source::Output, _) => "engine output (synths, plugins)".into(),
            (Source::System(name), _) => format!("system · {name}").into(),
            (Source::Live(track), _) => self.live_source_label(*track).into(),
        };

        let header = div()
            .flex()
            .items_center()
            .gap_1()
            .h(px(18.))
            .child(div().text_xs().text_color(rgb(colors::ACCENT)).child("AUDIO"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(rgb(colors::MUTED))
                    .child(source_label),
            )
            .child(chip("mic", "Mic", matches!(self.audio.source, Source::Mic(_))).on_click(
                cx.listener(|this, _, _, cx| this.use_mic(cx)),
            ))
            .child(chip("file", "File…", matches!(self.audio.source, Source::File(_))).on_click(
                cx.listener(|this, _, _, cx| this.open_audio_file(cx)),
            ))
            .child(chip("system", "System", matches!(self.audio.source, Source::System(_))).on_click(
                cx.listener(|this, _, _, cx| {
                    this.status = Some(match this.audio.start_loopback() {
                        Ok(()) => "listening to everything Windows plays (loopback)".into(),
                        Err(e) => format!("loopback: {e:#}").into(),
                    });
                    cx.notify();
                }),
            ))
            .child(chip("live", "Live", matches!(self.audio.source, Source::Live(_))).on_click(cx.listener(|this, _, _, cx| this.use_live(None, cx))))
            .child(chip("settings", "⚙", false).on_click(cx.listener(|this, _, _, cx| this.open_audio_settings(cx))))
            .child(chip("out", "Out", self.audio.source == Source::Output).on_click(cx.listener(
                |this, _, _, cx| {
                    // Analyse the engine's own output (keeps a loaded file playing).
                    if !matches!(this.audio.source, Source::File(_)) {
                        this.audio.stop();
                    }
                    this.audio.source = Source::Output;
                    cx.notify();
                },
            )))
            .when(self.audio.active(), |d| {
                d.child(chip("stop", "Stop", false).on_click(cx.listener(|this, _, _, cx| {
                    this.audio.stop();
                    cx.notify();
                })))
            });

        let spectrum = div()
            .relative()
            .h(px(52.))
            .w_full()
            .rounded_sm()
            .bg(rgb(colors::BG))
            .when(editing_band.is_some(), |d| d.cursor_ew_resize())
            .child(
                canvas(
                    move |b, _, _| spectrum_bounds.set(b),
                    move |b, (), window, _| paint_spectrum(window, b, &columns, &bands),
                )
                .absolute()
                .size_full(),
            )
            .when_some(editing_band, |d, id| {
                d.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        let b = this.spectrum_bounds.get();
                        let x = f32::from(ev.position.x - b.origin.x) / f32::from(b.size.width);
                        let start_hz = x_to_hz(x);
                        this.drag = Some(Drag::Band { id, start_hz });
                        this.drag_band(id, start_hz, ev.position);
                        cx.notify();
                    }),
                )
            });

        let footer = match transport {
            Some((playing, looping, pos, dur)) => div()
                .flex()
                .items_center()
                .gap_1()
                .h(px(18.))
                .child(chip("play", if playing { "❚❚" } else { "▶" }, false).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.audio.set_playing(!playing);
                        cx.notify();
                    }),
                ))
                .child(chip("loop", "loop", looping).on_click(cx.listener(move |this, _, _, cx| {
                    this.audio.set_looping(!looping);
                    cx.notify();
                })))
                .child(
                    div()
                        .id("seek")
                        .relative()
                        .flex_1()
                        .h(px(6.))
                        .rounded_full()
                        .bg(rgb(colors::BG))
                        .cursor_pointer()
                        .child(
                            canvas(move |b, _, _| seek_bounds.set(b), |_, _, _, _| {})
                                .absolute()
                                .size_full(),
                        )
                        .child(
                            div()
                                .h_full()
                                .rounded_full()
                                .bg(rgb(colors::ACCENT))
                                .w(relative((pos / dur.max(0.001)).clamp(0.0, 1.0))),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                let b = this.seek_bounds.get();
                                let x = f32::from(ev.position.x - b.origin.x) / f32::from(b.size.width);
                                this.audio.seek(x);
                                cx.notify();
                            }),
                        ),
                )
                .child(
                    div()
                        .font_family("Consolas")
                        .text_xs()
                        .text_color(rgb(colors::MUTED))
                        .child(format!("{} / {}", fmt_time(pos), fmt_time(dur))),
                )
                .into_any_element(),
            None if editing_band.is_none() && matches!(self.audio.source, Source::Live(_)) => {
                let track = super::live_ui::is_live(&self.audio.source).flatten();
                self.render_live_tracks(track, cx)
            }
            None => div()
                .h(px(18.))
                .text_xs()
                .text_color(rgb(colors::MUTED))
                .child(if editing_band.is_some() {
                    "drag across the spectrum to set the band"
                } else {
                    "add an Audio band modulator to follow the sound"
                })
                .into_any_element(),
        };

        div()
            .w(px(AUDIO_CARD_W))
            .flex_shrink_0()
            .h(px(super::controls::CARD_H))
            .flex()
            .flex_col()
            .justify_between()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(rgb(colors::BORDER))
            .bg(rgb(colors::NODE))
            .child(header)
            .child(spectrum)
            .child(footer)
    }
}

fn chip(id: &'static str, label: &'static str, on: bool) -> Stateful<Div> {
    div()
        .id(id)
        .px_1()
        .rounded_sm()
        .text_xs()
        .cursor_pointer()
        .whitespace_nowrap()
        .text_color(rgb(if on { colors::ACCENT } else { colors::TEXT }))
        .bg(rgb(if on { 0x22344d } else { colors::BG }))
        .hover(|s| s.bg(rgb(colors::BORDER)))
        .child(label)
}

fn fmt_time(seconds: f32) -> String {
    let s = seconds.max(0.0) as u32;
    format!("{}:{:02}", s / 60, s % 60)
}

fn paint_spectrum(window: &mut Window, b: Bounds<Pixels>, columns: &[f32], bands: &[(f32, f32, bool)]) {
    let w = f32::from(b.size.width);
    let h = f32::from(b.size.height);
    for &(x0, x1, hot) in bands {
        let color = if hot { rgba(0xc77dff55) } else { rgba(0xc77dff1f) };
        window.paint_quad(fill(
            Bounds::new(
                point(b.origin.x + px(x0 * w), b.origin.y),
                size(px(((x1 - x0) * w).max(1.0)), b.size.height),
            ),
            color,
        ));
    }
    let col_w = w / columns.len() as f32;
    for (i, v) in columns.iter().enumerate() {
        let bar_h = (v * h).max(1.0);
        window.paint_quad(fill(
            Bounds::new(
                point(b.origin.x + px(i as f32 * col_w), b.origin.y + px(h - bar_h)),
                size(px((col_w - 1.0).max(1.0)), px(bar_h)),
            ),
            rgb(colors::ACCENT),
        ));
    }
}
