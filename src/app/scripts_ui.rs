//! Script modulators in the app (ADR-56): reading what the audio program publishes, running the
//! scripts on the UI thread when there's no audio engine, and the script editor panel.

use crate::engine::modprog::{Block, Snapshot};
use crate::modulation::{Clock, ModKind};

use super::*;

impl FeedbackApp {
    /// Once per frame: the scripts' latest outputs and pictures, from the audio thread's board
    /// (or from running them here, when no audio device is open).
    pub(super) fn update_scripts(&mut self) {
        let has_scripts = self.graph.modulators.iter().any(|m| matches!(m.kind, ModKind::Script(_)));
        if !has_scripts {
            self.script_snaps.clear();
            self.scripts_run_at = None;
            return;
        }
        if self.audio.engine.is_none() {
            let now = Instant::now();
            let dt = self.scripts_run_at.map_or(0.0, |t| now.duration_since(t).as_secs_f64()).min(0.1);
            self.scripts_run_at = Some(now);
            let bpm = self.graph.tempo.bpm;
            if let Some(program) = &mut self.audio_sync.program {
                let clock = Clock { beat: self.clock.beat, seconds: self.clock.seconds };
                let block = Block { span_beats: dt * bpm / 60.0, frames: 1, playing: self.playing, seconds: dt };
                program.run(clock, block, |_, _, _| {}, |_, _, _| {});
            }
        }
        let Some(program) = &self.audio_sync.program else { return };
        for slot in &program.board.slots {
            let snap: Snapshot = slot.lock().unwrap().clone();
            self.script_snaps.insert(snap.id, snap);
        }
        let ids: Vec<NodeId> = program.scripts.iter().map(|s| s.id).collect();
        self.script_snaps.retain(|id, _| ids.contains(id));
    }

    /// The editor panel for a script modulator.
    pub(super) fn render_script_editor(&self, id: NodeId, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(m) = self.graph.modulator(id) else { return div() };
        let ModKind::Script(s) = &m.kind else { return div() };
        let error = s
            .error()
            .map(str::to_string)
            .or_else(|| self.script_snaps.get(&id).and_then(|snap| snap.error).map(|e| format!("stopped: {e} (restart it from the node)")));
        let (uniforms, outputs) = s.interface();
        let summary = format!(
            "{} knob{}, {} output{}",
            uniforms.len(),
            if uniforms.len() == 1 { "" } else { "s" },
            outputs.len(),
            if outputs.len() == 1 { "" } else { "s" }
        );
        self.panel_frame(Panel::Editor, cx)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .bg(rgb(colors::PANEL))
                    .child(
                        div()
                            .min_h(px(36.))
                            .flex_wrap()
                            .py_1()
                            .px_2()
                            .gap_2()
                            .flex()
                            .items_center()
                            .text_color(rgb(colors::TEXT))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(140.))
                                    .flex()
                                    .flex_col()
                                    .child(div().text_sm().child(format!("{} · script", m.name)))
                                    .child(div().text_xs().text_color(rgb(colors::MUTED)).child(format!("{} · {summary}", s.file.display()))),
                            )
                            .child(
                                Button::new("save-script")
                                    .small()
                                    .primary()
                                    .label(if s.dirty { "Save*" } else { "Save" })
                                    .on_click(cx.listener(|this, _, window, cx| this.save(&Save, window, cx))),
                            )
                            .child(
                                Button::new("script-to-library")
                                    .small()
                                    .ghost()
                                    .label("→ Library")
                                    .tooltip("Save this script to your library: it's listed under SCRIPTS in every project")
                                    .on_click(cx.listener(move |this, _, _, cx| this.save_script_to_library(id, cx))),
                            )
                            .child(
                                Button::new("restart-script")
                                    .small()
                                    .ghost()
                                    .label("Restart")
                                    .on_click(cx.listener(move |this, _, _, cx| this.restart_script(id, cx))),
                            )
                            .child(self.maximize_button(PaneKind::Editor, cx))
                            .when(self.maximized_pane().is_none(), |d| d.child(self.editor_collapse_button(cx)))
                            .child(
                                Button::new("close-script-editor")
                                    .small()
                                    .ghost()
                                    .label("×")
                                    .on_click(cx.listener(|this, _, window, cx| this.close_editor(&CloseEditor, window, cx))),
                            ),
                    )
                    .child(self.tweakable_editor(cx))
                    .child(
                        div()
                            .max_h(px(160.))
                            .overflow_hidden()
                            .px_3()
                            .py_2()
                            .border_t_1()
                            .border_color(rgb(colors::BORDER))
                            .font_family("Consolas")
                            .text_xs()
                            .map(|d| match error {
                                Some(e) => d.text_color(rgb(colors::ERROR)).child(e),
                                None => d.text_color(rgb(colors::MUTED)).child(
                                    "compiled ✓  — runs 1000×/s while playing; edits keep its state; Ctrl-drag a number to tweak it, Alt+K makes it a knob",
                                ),
                            }),
                    ),
            )
    }

    /// Starts a script over from `init()`.
    pub(super) fn restart_script(&mut self, id: NodeId, cx: &mut Context<Self>) {
        if let Some(ModKind::Script(s)) = self.graph.modulator_mut(id).map(|m| &mut m.kind) {
            s.generation = s.generation.wrapping_add(1);
        }
        self.push_scene();
        cx.notify();
    }
}
