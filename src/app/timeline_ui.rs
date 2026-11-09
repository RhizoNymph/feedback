//! The timeline drawer: a take's control keyframes, one lane per control. Click a lane to add
//! a keyframe, drag one to move it in time and value, ctrl-click to delete.

use crate::perform::RecEvent;

use super::*;

const DRAWER_H: f32 = 210.0;
const LANE_H: f32 = 34.0;
const LABEL_W: f32 = 120.0;
/// How close (px) a click must be to grab a keyframe.
const GRAB: f32 = 7.0;

impl FeedbackApp {
    /// Beats shown across a lane.
    fn timeline_span(&self, take: usize) -> f64 {
        let len = self.graph.perform.takes.get(take).map_or(0.0, |t| t.length);
        let bar = self.graph.tempo.beats_per_bar.max(1) as f64;
        (len.max(bar) / bar).ceil() * bar
    }

    /// (beat, normalised value) under `pos` in a lane's bounds.
    fn lane_point(&self, take: usize, b: Bounds<Pixels>, pos: Point<Pixels>) -> (f64, f32) {
        let x = (f32::from(pos.x - b.origin.x) / f32::from(b.size.width).max(1.0)).clamp(0.0, 1.0);
        let y = (f32::from(pos.y - b.origin.y) / f32::from(b.size.height).max(1.0)).clamp(0.0, 1.0);
        (x as f64 * self.timeline_span(take), 1.0 - y)
    }

    fn lane_press(&mut self, take: usize, param: ParamId, ev: &MouseDownEvent, cx: &mut Context<Self>) {
        let Some(b) = self.timeline_bounds.borrow().get(&param).copied() else { return };
        let span = self.timeline_span(take);
        let width = f32::from(b.size.width).max(1.0);
        let Some(p) = self.graph.param(param).cloned() else { return };
        let norm = |v: f32| if p.max == p.min { 0.0 } else { ((v - p.min) / (p.max - p.min)).clamp(0.0, 1.0) };
        let Some(t) = self.graph.perform.takes.get_mut(take) else { return };
        // The nearest keyframe within reach, if any.
        let hit = t.keyframes(param).into_iter().find(|(_, beat, value)| {
            let kx = b.origin.x + px((*beat / span) as f32 * width);
            let ky = b.origin.y + px((1.0 - norm(value[0])) * f32::from(b.size.height));
            f32::from(ev.position.x - kx).abs() <= GRAB && f32::from(ev.position.y - ky).abs() <= GRAB
        });
        match hit {
            Some((index, ..)) if ev.modifiers.control => {
                t.events.remove(index);
            }
            Some((index, ..)) => self.drag = Some(Drag::Keyframe { take, param, index }),
            None => {
                let x = (f32::from(ev.position.x - b.origin.x) / width).clamp(0.0, 1.0);
                let y = (f32::from(ev.position.y - b.origin.y) / f32::from(b.size.height).max(1.0)).clamp(0.0, 1.0);
                let beat = x as f64 * span;
                let value = p.min + (p.max - p.min) * (1.0 - y);
                t.push(beat, RecEvent::Param { id: param, value: [value, p.value[1]] });
                let index = t.events.iter().position(|e| e.beat == beat && matches!(e.event, RecEvent::Param { id, .. } if id == param));
                if let Some(index) = index {
                    self.drag = Some(Drag::Keyframe { take, param, index });
                }
            }
        }
        cx.notify();
    }

    /// Moves the dragged keyframe to the pointer (time and value).
    pub(super) fn drag_keyframe(&mut self, take: usize, param: ParamId, index: usize, pos: Point<Pixels>) -> usize {
        let Some(b) = self.timeline_bounds.borrow().get(&param).copied() else { return index };
        let (beat, t) = self.lane_point(take, b, pos);
        let Some(p) = self.graph.param(param).cloned() else { return index };
        let Some(take) = self.graph.perform.takes.get_mut(take) else { return index };
        let index = take.move_event(index, beat);
        if let Some(RecEvent::Param { value, .. }) = take.events.get_mut(index).map(|e| &mut e.event) {
            value[0] = p.min + (p.max - p.min) * t;
        }
        index
    }

    pub(super) fn render_timeline(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let take_i = self.timeline?;
        let take = self.graph.perform.takes.get(take_i)?;
        if self.layout.bottom {
            // Folded to a strip (Ctrl+J), like the control bar.
            return Some(
                div()
                    .h(px(super::layout::STRIP))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .bg(rgb(colors::PANEL))
                    .border_t_1()
                    .border_color(rgb(colors::BORDER))
                    .child(
                        super::layout::fold_toggle("timeline-expand", format!("▴ timeline · {}", take.name), "Show the timeline (Ctrl+J)".into())
                            .on_click(cx.listener(|this, _, _, cx| this.set_layout(|l| l.bottom = false, cx))),
                    )
                    .into_any_element(),
            );
        }
        let span = self.timeline_span(take_i);
        let bpb = self.graph.tempo.beats_per_bar.max(1) as f64;
        let playing_this = self.perform.playing_take == Some(take_i);
        let head = playing_this.then(|| (self.clock.beat / span).clamp(0.0, 1.0) as f32);
        // Lanes: every control with keyframes, then the rest (so new lanes can be started).
        let mut lanes: Vec<ParamId> = self.graph.params.iter().filter(|p| !take.keyframes(p.id).is_empty()).map(|p| p.id).collect();
        lanes.extend(self.graph.params.iter().filter(|p| take.keyframes(p.id).is_empty()).map(|p| p.id));

        let rows: Vec<AnyElement> = lanes
            .into_iter()
            .filter_map(|id| {
                let p = self.graph.param(id)?;
                let norm = |v: f32| if p.max == p.min { 0.0 } else { ((v - p.min) / (p.max - p.min)).clamp(0.0, 1.0) };
                let initial = take.initial.get(&id).map_or(norm(p.value[0]), |v| norm(v[0]));
                let points: Vec<(f32, f32)> = take.keyframes(id).iter().map(|(_, b, v)| ((*b / span) as f32, norm(v[0]))).collect();
                let smooth = take.smooth;
                let bounds = self.timeline_bounds.clone();
                let has_keys = !points.is_empty();
                Some(
                    div()
                        .flex()
                        .items_center()
                        .h(px(LANE_H))
                        .border_b_1()
                        .border_color(rgb(colors::BORDER))
                        .child(
                            div()
                                .w(px(LABEL_W))
                                .flex_shrink_0()
                                .px_2()
                                .font_family("Consolas")
                                .text_xs()
                                .text_color(rgb(if has_keys { colors::TEXT } else { colors::MUTED }))
                                .overflow_hidden()
                                .child(p.name.clone()),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("lane-{id}")))
                                .relative()
                                .flex_1()
                                .h(px(LANE_H - 6.0))
                                .bg(rgb(colors::BG))
                                .cursor_crosshair()
                                .child(
                                    canvas(
                                        move |b, _, _| {
                                            bounds.borrow_mut().insert(id, b);
                                        },
                                        move |b, (), window, _| paint_lane(window, b, initial, &points, smooth, head),
                                    )
                                    .absolute()
                                    .size_full(),
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.lane_press(take_i, id, ev, cx);
                                    }),
                                ),
                        )
                        .into_any_element(),
                )
            })
            .collect();

        Some(
            div()
                .id("timeline")
                .h(px(DRAWER_H))
                .flex_shrink_0()
                .flex()
                .flex_col()
                .bg(rgb(colors::PANEL))
                .border_t_1()
                .border_color(rgb(colors::BORDER))
                .child(
                    div()
                        .h(px(28.))
                        .px_2()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .child(div().text_color(rgb(MOD_COLOR)).child(format!("TIMELINE · {}", take.name)))
                        .child(div().text_color(rgb(colors::MUTED)).child(format!(
                            "{:.0} bars · click a lane to add a keyframe, drag to move, ctrl-click to delete",
                            span / bpb
                        )))
                        .child(div().flex_1())
                        .child(
                            Button::new("glide")
                                .xsmall()
                                .when(take.smooth, |b| b.primary())
                                .label(if take.smooth { "glide" } else { "step" })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(t) = this.graph.perform.takes.get_mut(take_i) {
                                        t.smooth = !t.smooth;
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            super::layout::fold_toggle("timeline-collapse", "▾ hide", "Collapse the timeline (Ctrl+J)".into())
                                .on_click(cx.listener(|this, _, _, cx| this.set_layout(|l| l.bottom = true, cx))),
                        )
                        .child(Button::new("timeline-close").xsmall().ghost().label("×").on_click(cx.listener(|this, _, _, cx| {
                            this.timeline = None;
                            cx.notify();
                        }))),
                )
                .child(div().id("timeline-lanes").flex_1().overflow_y_scroll().children(rows))
                .into_any_element(),
        )
    }
}

fn paint_lane(window: &mut Window, b: Bounds<Pixels>, initial: f32, points: &[(f32, f32)], smooth: bool, head: Option<f32>) {
    let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
    let at = |x: f32, y: f32| point(b.origin.x + px(x * w), b.origin.y + px((1.0 - y) * h));
    // The value over time: initial, then each keyframe (stepped or glided).
    let mut path = PathBuilder::stroke(px(1.5));
    path.move_to(at(0.0, initial));
    let mut last = initial;
    for &(x, y) in points {
        if smooth {
            path.line_to(at(x, y));
        } else {
            path.line_to(at(x, last));
            path.line_to(at(x, y));
        }
        last = y;
    }
    path.line_to(at(1.0, last));
    if let Ok(path) = path.build() {
        window.paint_path(path, rgb(MOD_COLOR));
    }
    for &(x, y) in points {
        let c = at(x, y);
        window.paint_quad(fill(Bounds::new(c - point(px(3.5), px(3.5)), size(px(7.0), px(7.0))), rgb(colors::TEXT)).corner_radii(px(3.5)));
    }
    if let Some(head) = head {
        window.paint_quad(fill(Bounds::new(at(head, 1.0), size(px(1.0), b.size.height)), rgb(colors::PORT_OUT)));
    }
}
