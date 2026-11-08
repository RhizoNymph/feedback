//! The Claude pane: an interactive `claude` session in the project folder (ADR-72).

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::Sizable;
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{FeedbackApp, Panel, colors};
use crate::terminal::{Program, TerminalView};

pub const CLAUDE_W: f32 = 640.0;

impl FeedbackApp {
    /// Opens the pane (starting `claude` in the project folder) or closes it, which ends the
    /// session and everything it started.
    pub(super) fn toggle_claude(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.claude.take().is_some() {
            window.focus(&self.focus, cx);
        } else {
            let program = Program {
                command: "claude".into(),
                args: Vec::new(),
                cwd: self.project_dir.clone(),
            };
            let view = cx.new(|cx| TerminalView::new(program, cx));
            let focus = view.read(cx).focus_handle().clone();
            window.focus(&focus, cx);
            self.claude = Some(view);
        }
        cx.notify();
    }

    pub(super) fn render_claude(&self, view: Entity<TerminalView>, cx: &mut Context<Self>) -> impl IntoElement {
        let folder = self
            .project_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.project_dir.display().to_string());
        let (title, exited) = {
            let v = view.read(cx);
            (v.title().to_string(), v.exited())
        };
        let restart_view = view.clone();
        div()
            .w(px(self.claude_width))
            .flex_shrink_0()
            .h_full()
            .flex()
            .child(self.resize_handle(Panel::Claude, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .h(px(28.))
                            .px_2()
                            .gap_2()
                            .flex()
                            .items_center()
                            .bg(rgb(colors::PANEL))
                            .text_sm()
                            .text_color(rgb(colors::TEXT))
                            .child("Claude")
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_xs()
                                    .text_color(rgb(colors::MUTED))
                                    .child(if title.is_empty() { folder } else { format!("{folder} · {title}") }),
                            )
                            .child(
                                Button::new("claude-restart")
                                    .xsmall()
                                    .ghost()
                                    .label(if exited { "start" } else { "restart" })
                                    .tooltip("End this Claude session and start a new one in the project folder")
                                    .on_click(cx.listener(move |_, _, window, cx| {
                                        restart_view.update(cx, |v, cx| v.restart(cx));
                                        let focus = restart_view.read(cx).focus_handle().clone();
                                        window.focus(&focus, cx);
                                    })),
                            )
                            .child(
                                Button::new("close-claude")
                                    .xsmall()
                                    .ghost()
                                    .label("×")
                                    .tooltip("Close the pane and end the session")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.claude = None;
                                        window.focus(&this.focus, cx);
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(div().flex_1().min_h_0().child(view)),
            )
    }
}
