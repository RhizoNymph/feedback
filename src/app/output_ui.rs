//! Output windows: a node's live image in its own window, fullscreen on another display
//! (projectors, second screens). Any number can be open, each showing any node.

use super::*;

/// The window's content: the latest image, scaled to fit.
pub(super) struct OutputView {
    pub image: Option<Arc<RenderImage>>,
    /// The window's size in device pixels, for the render request.
    pub size: Rc<Cell<[u32; 2]>>,
}

impl Render for OutputView {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let scale = window.scale_factor();
        let v = window.viewport_size();
        self.size.set([(f32::from(v.width) * scale) as u32, (f32::from(v.height) * scale) as u32]);
        div()
            .size_full()
            .bg(rgb(0x000000))
            .children(self.image.clone().map(|i| img(i).size_full().object_fit(ObjectFit::Contain)))
            .on_mouse_down(MouseButton::Left, |ev: &MouseDownEvent, window, _| {
                // Double-click closes the output.
                if ev.click_count >= 2 {
                    window.remove_window();
                }
            })
    }
}

pub(super) struct Output {
    pub window: AnyWindowHandle,
    pub view: Entity<OutputView>,
    pub node: NodeId,
    pub size: Rc<Cell<[u32; 2]>>,
}

impl FeedbackApp {
    /// Opens an output window for `node`: fullscreen on a display other than the main
    /// window's when there is one, otherwise a movable window.
    pub(super) fn open_output(&mut self, node: NodeId, window: &Window, cx: &mut Context<Self>) {
        let displays = cx.displays();
        let main = window.display(cx).map(|d| d.id());
        let others: Vec<_> = displays.iter().filter(|d| Some(d.id()) != main).cloned().collect();
        // Spread outputs over the other displays.
        let target = (!others.is_empty()).then(|| others[self.outputs.len() % others.len()].clone());
        let name = self.graph.node(node).map_or("output".to_string(), |n| n.name.clone());
        let options = match &target {
            Some(d) => WindowOptions {
                window_bounds: Some(WindowBounds::Fullscreen(d.bounds())),
                titlebar: None,
                display_id: Some(d.id()),
                ..Default::default()
            },
            None => WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(960.), px(540.)), cx))),
                titlebar: Some(TitlebarOptions { title: Some(format!("output · {name}").into()), ..Default::default() }),
                ..Default::default()
            },
        };
        let size = Rc::new(Cell::new([1920, 1080]));
        let view_size = size.clone();
        match gpui_kit::open_window(options, cx, move |_, cx| cx.new(|_| OutputView { image: None, size: view_size })) {
            Ok((handle, view)) => {
                self.outputs.push(Output { window: handle, view, node, size });
                self.status = Some(match target {
                    Some(_) => format!("{name} is fullscreen on another display (double-click it, or right-click OUT, to close)").into(),
                    None => format!("{name} is in an output window (only one display; double-click it, or right-click OUT, to close)").into(),
                });
            }
            Err(e) => self.status = Some(format!("couldn't open an output window: {e}").into()),
        }
        self.push_scene();
        cx.notify();
    }

    /// Right-click on OUT: closes every output window showing `node`.
    pub(super) fn close_outputs(&mut self, node: NodeId, cx: &mut Context<Self>) {
        let mut closed = 0;
        self.outputs.retain(|o| {
            if o.node != node {
                return true;
            }
            let _ = o.window.update(cx, |_, window, _| window.remove_window());
            closed += 1;
            false
        });
        let name = self.graph.node(node).map_or(String::new(), |n| n.name.clone());
        self.status = Some(match closed {
            0 => format!("{name} isn't on another screen (click OUT to put it there)").into(),
            1 => format!("closed {name}'s output window").into(),
            n => format!("closed {name}'s {n} output windows").into(),
        });
        self.push_scene();
        cx.notify();
    }

    /// Hands each output window its new image; forgets windows the user closed.
    pub(super) fn feed_outputs(&mut self, cx: &mut Context<Self>) {
        let alive: Vec<bool> = self.outputs.iter().map(|o| o.window.update(cx, |_, _, _| ()).is_ok()).collect();
        let mut i = 0;
        self.outputs.retain(|_| {
            i += 1;
            alive[i - 1]
        });
        for (i, o) in self.outputs.iter().enumerate() {
            let image = self.views.get(&ViewSlot::Output(i as u8)).cloned();
            o.view.update(cx, |v, cx| {
                v.image = image;
                cx.notify();
            });
        }
    }
}
