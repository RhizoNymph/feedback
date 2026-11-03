//! Graph zoom: the wheel scales the graph around the pointer. Positions and fixed sizes are
//! multiplied by the zoom; everything sized in rems (text, padding, gaps) scales through
//! [`Zoomed`], which lays its child out with a scaled rem size.

use super::*;

const MIN_ZOOM: f32 = 0.3;
const MAX_ZOOM: f32 = 2.5;

/// Lays out and paints its child with the rem size scaled by `scale`.
pub(super) struct Zoomed {
    child: AnyElement,
    scale: f32,
}

pub(super) fn zoomed(child: impl IntoElement, scale: f32) -> Zoomed {
    Zoomed { child: child.into_any_element(), scale }
}

impl IntoElement for Zoomed {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Zoomed {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let rem = window.rem_size() * self.scale;
        let child = &mut self.child;
        (window.with_rem_size(Some(rem), |window| child.request_layout(window, cx)), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let rem = window.rem_size() * self.scale;
        let child = &mut self.child;
        window.with_rem_size(Some(rem), |window| child.prepaint(window, cx));
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        _prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let rem = window.rem_size() * self.scale;
        let child = &mut self.child;
        window.with_rem_size(Some(rem), |window| child.paint(window, cx));
    }
}

impl FeedbackApp {
    /// A point in graph coordinates, as a graph-local screen position.
    pub(super) fn screen(&self, p: [f32; 2]) -> Point<Pixels> {
        point(px(p[0] * self.zoom), px(p[1] * self.zoom)) + self.pan
    }

    /// A graph-local screen position, in graph coordinates.
    pub(super) fn unscreen(&self, local: Point<Pixels>) -> [f32; 2] {
        let q = local - self.pan;
        [f32::from(q.x) / self.zoom, f32::from(q.y) / self.zoom]
    }

    /// The graph's centre in graph coordinates (where new things go).
    pub(super) fn graph_centre(&self) -> [f32; 2] {
        let b = self.graph_bounds.get();
        self.unscreen(point(b.size.width / 2.0, b.size.height / 2.0))
    }

    /// Wheel over the graph: zoom around the pointer.
    pub(super) fn wheel_zoom(&mut self, ev: &ScrollEvent, cx: &mut Context<Self>) {
        let steps = match ev.delta {
            ScrollDelta::Lines(l) => l.y,
            ScrollDelta::Pixels(p) => f32::from(p.y) / 50.0,
        };
        if steps == 0.0 {
            return;
        }
        let local = self.local(ev.position);
        let anchor = self.unscreen(local);
        self.zoom = (self.zoom * 1.12f32.powf(steps)).clamp(MIN_ZOOM, MAX_ZOOM);
        // Keep the point under the pointer where it is.
        self.pan = local - point(px(anchor[0] * self.zoom), px(anchor[1] * self.zoom));
        self.status = Some(format!("zoom {:.0}% (wheel; double-click empty space to reset)", self.zoom * 100.0).into());
        cx.notify();
    }

    /// Back to 100%, keeping the graph's centre in place.
    pub(super) fn reset_zoom(&mut self, cx: &mut Context<Self>) {
        let centre = self.graph_centre();
        let b = self.graph_bounds.get();
        self.zoom = 1.0;
        self.pan = point(b.size.width / 2.0, b.size.height / 2.0) - point(px(centre[0]), px(centre[1]));
        self.status = Some("zoom 100%".into());
        cx.notify();
    }
}
