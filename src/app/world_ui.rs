//! Editing 3D worlds (ADR-83, W1). A World node's pane shows the world through the editor's
//! orbit camera, with a grid, markers for lights and cameras, and the selection's axes drawn
//! over it. Drag empty space to orbit (Shift or the right button pans, the wheel zooms), drag
//! an object to move it across the floor (Shift: up and down), click to select. "camera"
//! switches the pane to the node's own picture. The right panel lists the objects and edits the
//! selected one; any property can become a control.

use glam::Vec3;
use gpui_kit::component::input::Input;

use crate::graph::{ControlKind, NodeId, Scope};
use crate::world::{self, ColorOrder, EmitterKind, Fixture, FixtureKind, Kind, LaserPattern, LightKind, LightOutput, Mesh, ObjectId, Orbit, PathKey, Prop, Protocol, Shape, StripColors, Transform, World};

use super::*;

/// Fields the inspector scrubs: an object's properties, and a few that aren't bindable.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum WField {
    Prop(Prop),
    Roughness,
    Range,
    /// The world's ambient light (all three channels together).
    Ambient,
    /// The world's background brightness.
    Background,
    /// A camera rig's trip length in bars (0: by its `along` instead).
    Bars,
    /// The bar a camera rig's trip starts on.
    StartBar,
    /// The world's haze.
    Haze,
    /// A beam's soft edge.
    Softness,
    /// A beam's gobo turns per bar.
    GoboSpin,
    /// A laser's number of beams.
    Beams,
    /// An LED strip's length (m) and pixel count.
    Length,
    Pixels,
    /// A gradient strip's end colour, one channel.
    EndColor(usize),
    /// Where a node-coloured strip samples its node: 0, 1 the start's u, v; 2, 3 the end's.
    Line(usize),
    /// The air's size along x, y, z (its scale).
    AirSize(usize),
    /// The air's smoke lifetime (s) and rise (m/s).
    Lifetime,
    Rise,
    /// An emitter's size (radius, m).
    EmitSize,
    /// How much the smoke glows in the room light.
    Glow,
    /// How much the smoke curls.
    Swirl,
    /// A light output's setting: 0 universe, 1 gamma, 2 limit, 3 delay (ms).
    Out(u32, usize),
    /// A strip's patch: its strip id (or universe offset), and its DDP start pixel (a head's DMX
    /// address).
    PatchStrip,
    PatchStart,
    /// A head's calibration: 0 home pan, 1 home tilt, 2 pan range, 3 tilt range.
    Head(usize),
}

impl WField {
    /// Change per pixel of drag.
    fn step(self) -> f32 {
        match self {
            WField::Prop(Prop::X | Prop::Y | Prop::Z) => 0.02,
            WField::Prop(Prop::Yaw | Prop::Pitch | Prop::Roll) => 0.5,
            WField::Prop(Prop::Fov) => 0.25,
            WField::Prop(Prop::Brightness) | WField::Range => 0.02,
            WField::Prop(Prop::Scale) => 0.01,
            WField::Bars | WField::StartBar => 0.05,
            WField::Beams | WField::Pixels => 0.2,
            WField::AirSize(_) => 0.05,
            WField::Lifetime => 0.2,
            WField::Rise | WField::EmitSize => 0.005,
            WField::Out(_, 0) | WField::PatchStrip => 0.1,
            WField::Out(_, 3) => 0.5,
            WField::PatchStart => 0.5,
            WField::Head(_) => 0.5,
            WField::Out(..) => 0.004,
            WField::Length => 0.02,
            _ => 0.004,
        }
    }
}

/// The editor's state for worlds, kept outside the graph (not saved, not undone).
#[derive(Default)]
pub(super) struct WorldUi {
    /// The editor camera, per World node.
    pub orbits: HashMap<NodeId, Orbit>,
    /// The selected object, per World node.
    pub selected: HashMap<NodeId, ObjectId>,
    /// World nodes whose pane shows their own camera's picture instead of the editor view.
    pub camera_view: HashSet<NodeId>,
    /// The selected key of the selected path, per World node.
    pub key: HashMap<NodeId, usize>,
    /// Every real light dark.
    pub blackout: bool,
    /// Typing a light output's address: (node, output, input).
    pub addr_edit: Option<(NodeId, u32, Entity<InputState>, Subscription)>,
    /// The group whose light script the code editor is showing: (node, group).
    pub script_edit: Option<(NodeId, ObjectId)>,
}

impl FeedbackApp {
    /// Whether the code editor is showing a group's light script (of the selected world, with
    /// that group selected).
    pub(super) fn editing_light_script(&self) -> bool {
        self.world_ui.script_edit.is_some_and(|(node, group)| self.selected == Some(node) && self.world_ui.selected.get(&node) == Some(&group))
    }

    /// The code editor changed while showing a light script.
    pub(super) fn set_light_script(&mut self, text: String) {
        let Some((node, group)) = self.world_ui.script_edit else { return };
        if let Some(Kind::Group(g)) = self.world_mut(node).and_then(|w| w.object_mut(group)).map(|o| &mut o.kind) {
            g.script = Some(text);
        }
        self.push_scene();
    }

    /// The renderer's view of a node's world: the world, and its bindings by control name.
    pub(super) fn world_desc(&self, n: &crate::graph::Node) -> Option<world::WorldDesc> {
        let w = n.world.as_ref()?;
        let bound = w
            .bindings
            .iter()
            .filter_map(|b| self.graph.param(b.param).map(|p| (b.object, b.prop, p.name.clone())))
            .collect::<Vec<_>>();
        Some(world::WorldDesc { world: Arc::new(w.clone()), bound: bound.into() })
    }

    pub(super) fn is_world(&self, id: NodeId) -> bool {
        self.graph.node(id).is_some_and(|n| n.world.is_some())
    }

    /// The editor eye for a World node's pane, when it shows the editor view.
    pub(super) fn world_pane_eye(&self, id: NodeId) -> Option<world::Eye> {
        (self.is_world(id) && !self.world_ui.camera_view.contains(&id))
            .then(|| self.world_ui.orbits.get(&id).copied().unwrap_or_default().eye())
    }

    fn world(&self, node: NodeId) -> Option<&World> {
        self.graph.node(node)?.world.as_ref()
    }

    fn world_mut(&mut self, node: NodeId) -> Option<&mut World> {
        self.graph.node_mut(node)?.world.as_mut()
    }

    /// Adds a World node in the middle of the view.
    pub(super) fn add_world(&mut self, starter: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.checkpoint();
        let pos = [self.graph_centre()[0] - NODE_W / 2.0, self.graph_centre()[1] - 80.0];
        let w = if starter { World::starter() } else { World::empty() };
        let id = self.graph.add_world_node("world", self.free_spot(pos), w);
        self.selection = BTreeSet::from([id]);
        self.select(Some(id), window, cx);
        // Its pane opens on the editor view.
        self.pane = Some(id);
        self.status = Some("a 3D world: edit it in the pane (drag to orbit, drag objects to move them) and on the right".into());
        self.push_scene();
        cx.notify();
    }

    /// Where the pane's picture sits (the project's aspect, centred): origin and size, window
    /// coordinates.
    fn pane_picture(&self) -> (f32, f32, f32, f32) {
        let b = self.pane_bounds.get();
        let [w, h] = self.graph.resolution.map(|v| v as f32);
        let (bw, bh) = (f32::from(b.size.width), f32::from(b.size.height));
        let s = (bw / w).min(bh / h).max(1e-6);
        let (pw, ph) = (w * s, h * s);
        (f32::from(b.origin.x) + (bw - pw) / 2.0, f32::from(b.origin.y) + (bh - ph) / 2.0, pw, ph)
    }

    /// The editor ray under a window position.
    fn pane_ray(&self, node: NodeId, pos: Point<Pixels>) -> (Vec3, Vec3) {
        let (x, y, w, h) = self.pane_picture();
        let eye = self.world_ui.orbits.get(&node).copied().unwrap_or_default().eye();
        eye.ray(f32::from(pos.x) - x, f32::from(pos.y) - y, w, h)
    }

    /// A press in a World node's editor view: on an object, select it and start moving it;
    /// elsewhere, orbit (or pan with Shift or the right button).
    pub(super) fn world_pane_press(&mut self, node: NodeId, ev: &MouseDownEvent, cx: &mut Context<Self>) {
        let right = ev.button == MouseButton::Right;
        let (origin, dir) = self.pane_ray(node, ev.position);
        if !right && self.press_path_key(node, ev) {
            cx.notify();
            return;
        }
        let hit = (!right).then(|| self.world(node).and_then(|w| w.pick(origin, dir))).flatten();
        match hit {
            Some((object, t)) => {
                self.world_ui.selected.insert(node, object);
                let Some(pos) = self.world(node).and_then(|w| w.object(object)).map(|o| Vec3::from(o.transform.position)) else { return };
                // Move across the floor, or (Shift) up and down in a plane facing the view.
                let normal = if ev.modifiers.shift {
                    let f = self.world_ui.orbits.get(&node).copied().unwrap_or_default().eye().rotation * Vec3::NEG_Z;
                    Vec3::new(f.x, 0.0, f.z).normalize_or(Vec3::Z)
                } else {
                    Vec3::Y
                };
                let grab = origin + dir * t;
                let on_plane = ray_plane(origin, dir, pos, normal).unwrap_or(grab);
                self.checkpoint();
                self.drag = Some(Drag::WorldMove { node, object, plane_point: pos, normal, offset: pos - on_plane });
            }
            None => {
                if !right {
                    self.world_ui.selected.remove(&node);
                }
                self.drag = Some(Drag::WorldOrbit { node, last: ev.position, pan: right || ev.modifiers.shift });
            }
        }
        cx.notify();
    }

    /// A press near one of the selected path's keys selects it and starts moving it.
    fn press_path_key(&mut self, node: NodeId, ev: &MouseDownEvent) -> bool {
        let Some(path) = self.world_ui.selected.get(&node).copied() else { return false };
        let Some(Kind::Path(p)) = self.world(node).and_then(|w| w.object(path)).map(|o| &o.kind) else { return false };
        let (x, y, w, h) = self.pane_picture();
        let eye = self.world_ui.orbits.get(&node).copied().unwrap_or_default().eye();
        let (mx, my) = (f32::from(ev.position.x) - x, f32::from(ev.position.y) - y);
        let near = p.keys.iter().enumerate().filter_map(|(i, k)| {
            let q = eye.project(Vec3::from(k.position), w, h)?;
            let d = ((q[0] - mx).powi(2) + (q[1] - my).powi(2)).sqrt();
            (d < 12.0).then_some((i, d))
        });
        let Some((key, _)) = near.min_by(|a, b| a.1.total_cmp(&b.1)) else { return false };
        let pos = Vec3::from(p.keys[key].position);
        let normal = if ev.modifiers.shift {
            let f = eye.rotation * Vec3::NEG_Z;
            Vec3::new(f.x, 0.0, f.z).normalize_or(Vec3::Z)
        } else {
            Vec3::Y
        };
        let (origin, dir) = self.pane_ray(node, ev.position);
        let on_plane = ray_plane(origin, dir, pos, normal).unwrap_or(pos);
        self.world_ui.key.insert(node, key);
        self.checkpoint();
        self.drag = Some(Drag::WorldKey { node, object: path, key, plane_point: pos, normal, offset: pos - on_plane });
        true
    }

    /// Drags in the editor view (called from `on_drag_move`).
    pub(super) fn world_drag(&mut self, position: Point<Pixels>) {
        if let Some(Drag::WorldOrbit { node, last, pan }) = &mut self.drag {
            let (node, pan) = (*node, *pan);
            let (dx, dy) = (f32::from(position.x - last.x), f32::from(position.y - last.y));
            *last = position;
            let (_, _, _, h) = self.pane_picture();
            let o = self.world_ui.orbits.entry(node).or_default();
            if pan {
                o.pan(dx, dy, h);
            } else {
                o.yaw -= dx * 0.3;
                o.pitch = (o.pitch - dy * 0.3).clamp(-89.0, 89.0);
            }
        } else if let Some(Drag::WorldMove { node, object, plane_point, normal, offset }) = &self.drag {
            let (node, object, plane_point, normal, offset) = (*node, *object, *plane_point, *normal, *offset);
            let (origin, dir) = self.pane_ray(node, position);
            if let Some(hit) = ray_plane(origin, dir, plane_point, normal) {
                let to = hit + offset;
                if let Some(o) = self.world_mut(node).and_then(|w| w.object_mut(object)) {
                    o.transform.position = to.into();
                }
            }
        } else if let Some(Drag::WorldKey { node, object, key, plane_point, normal, offset }) = &self.drag {
            let (node, object, key, plane_point, normal, offset) = (*node, *object, *key, *plane_point, *normal, *offset);
            let (origin, dir) = self.pane_ray(node, position);
            if let Some(hit) = ray_plane(origin, dir, plane_point, normal) {
                if let Some(Kind::Path(p)) = self.world_mut(node).and_then(|w| w.object_mut(object)).map(|o| &mut o.kind) {
                    if let Some(k) = p.keys.get_mut(key) {
                        k.position = (hit + offset).into();
                    }
                }
            }
        } else if let Some(Drag::WorldField { node, object, field, start_x, start }) = &self.drag {
            let (node, object, field) = (*node, *object, *field);
            let v = *start + f32::from(position.x - *start_x) * field.step();
            self.set_world_field(node, object, field, v);
        }
        self.push_scene();
    }

    /// The wheel over the editor view: zoom toward the target.
    pub(super) fn world_wheel(&mut self, node: NodeId, ev: &ScrollEvent, cx: &mut Context<Self>) {
        let dy = f32::from(ev.delta.pixel_delta(px(16.)).y);
        let o = self.world_ui.orbits.entry(node).or_default();
        o.distance = (o.distance * (1.0 - dy * 0.002)).clamp(0.3, 400.0);
        self.push_scene();
        cx.notify();
    }

    /// A field's value: a bound property shows its control's.
    fn world_field(&self, node: NodeId, object: Option<ObjectId>, field: WField) -> f32 {
        let Some(w) = self.world(node) else { return 0.0 };
        let o = object.and_then(|id| w.object(id));
        match field {
            WField::Prop(p) => {
                let Some(o) = o else { return 0.0 };
                match self.binding(node, o.id, p) {
                    Some(param) => self
                        .graph
                        .param(param)
                        .map(|c| self.modulated.get(&c.name).map_or(c.value[0], |v| v[0]))
                        .unwrap_or(0.0),
                    None => o.get(p),
                }
            }
            WField::Roughness => match o.map(|o| &o.kind) {
                Some(Kind::Mesh(m)) => m.roughness,
                _ => 0.0,
            },
            WField::Range => match o.map(|o| &o.kind) {
                Some(Kind::Light(l)) => l.range,
                _ => 0.0,
            },
            WField::Ambient => w.ambient[0],
            WField::Background => w.background[0],
            WField::Haze => match self.binding(node, 0, Prop::Haze).and_then(|p| self.graph.param(p)) {
                Some(c) => self.modulated.get(&c.name).map_or(c.value[0], |v| v[0]),
                None => w.haze,
            },
            WField::GoboSpin => o.map_or(0.0, |o| o.get(Prop::GoboSpin)),
            WField::Softness | WField::Beams | WField::Length | WField::Pixels | WField::EndColor(_) | WField::Line(_) => match o.map(|o| &o.kind) {
                Some(Kind::Fixture(f)) => match (&f.kind, field) {
                    (FixtureKind::Beam { softness, .. }, WField::Softness) => *softness,
                    (FixtureKind::Laser { beams, .. }, WField::Beams) => *beams as f32,
                    (FixtureKind::Strip { length, .. }, WField::Length) => *length,
                    (FixtureKind::Strip { pixels, .. }, WField::Pixels) => *pixels as f32,
                    (FixtureKind::Strip { colors: StripColors::Gradient(end), .. }, WField::EndColor(i)) => end[i.min(2)],
                    (FixtureKind::Strip { colors: StripColors::Node { from, to, .. }, .. }, WField::Line(i)) => [from[0], from[1], to[0], to[1]][i.min(3)],
                    _ => 0.0,
                },
                _ => 0.0,
            },
            WField::AirSize(i) => o.map_or(0.0, |o| o.transform.scale[i.min(2)]),
            WField::Out(out, k) => w.outputs.iter().find(|x| x.id == out).map_or(0.0, |x| match k {
                0 => x.universe as f32,
                1 => x.gamma,
                2 => x.limit,
                _ => x.delay_ms,
            }),
            WField::Head(k) => match o.map(|o| &o.kind) {
                Some(Kind::Fixture(Fixture { patch: Some(world::Patch { head: Some(h), .. }), .. })) => [h.home_pan, h.home_tilt, h.pan_range, h.tilt_range][k.min(3)],
                _ => 0.0,
            },
            WField::PatchStrip | WField::PatchStart => match o.map(|o| &o.kind) {
                Some(Kind::Fixture(Fixture { patch: Some(p), .. })) => if field == WField::PatchStrip { p.strip as f32 } else { p.start as f32 },
                _ => 0.0,
            },
            WField::Lifetime | WField::Rise | WField::EmitSize | WField::Glow | WField::Swirl => match o.map(|o| &o.kind) {
                Some(Kind::Air(a)) if field == WField::Glow => a.glow,
                Some(Kind::Air(a)) if field == WField::Swirl => a.swirl,
                Some(Kind::Air(a)) if field == WField::Lifetime => a.lifetime,
                Some(Kind::Air(a)) if field == WField::Rise => a.rise,
                Some(Kind::Emitter(e)) if field == WField::EmitSize => e.size,
                _ => 0.0,
            },
            WField::Bars | WField::StartBar => match o.map(|o| &o.kind) {
                Some(Kind::Camera(world::Camera { rig: Some(r), .. })) => if field == WField::Bars { r.bars } else { r.start_bar },
                _ => 0.0,
            },
        }
    }

    fn set_world_field(&mut self, node: NodeId, object: Option<ObjectId>, field: WField, v: f32) {
        // A bound property moves its control instead.
        if let (WField::Prop(p), Some(id)) = (field, object) {
            if let Some(param) = self.binding(node, id, p) {
                if let Some(c) = self.graph.param_mut(param) {
                    c.value[0] = v.clamp(c.min.min(c.max), c.min.max(c.max));
                }
                return;
            }
        }
        if field == WField::Haze {
            if let Some(param) = self.binding(node, 0, Prop::Haze) {
                if let Some(c) = self.graph.param_mut(param) {
                    c.value[0] = v.clamp(c.min.min(c.max), c.min.max(c.max));
                }
                return;
            }
        }
        let Some(w) = self.world_mut(node) else { return };
        if let WField::Out(out, k) = field {
            if let Some(x) = w.outputs.iter_mut().find(|x| x.id == out) {
                match k {
                    0 => x.universe = v.round().clamp(0.0, 32767.0) as u16,
                    1 => x.gamma = v.clamp(0.2, 4.0),
                    2 => x.limit = v.clamp(0.0, 1.0),
                    _ => x.delay_ms = v.clamp(0.0, 1000.0),
                }
            }
            return;
        }
        match field {
            WField::Haze => w.haze = v.clamp(0.0, 1.0),
            WField::Ambient => w.ambient = [v.max(0.0); 3],
            WField::Background => w.background = [v.max(0.0); 3],
            _ => {
                let Some(o) = object.and_then(|id| w.object_mut(id)) else { return };
                match (field, &mut o.kind) {
                    (WField::Prop(p), _) => o.set(p, v),
                    (WField::Roughness, Kind::Mesh(m)) => m.roughness = v.clamp(0.0, 1.0),
                    (WField::Range, Kind::Light(l)) => l.range = v.max(0.1),
                    (WField::AirSize(i), Kind::Air(_)) => o.transform.scale[i.min(2)] = v.max(0.5),
                    (WField::Lifetime, Kind::Air(a)) => a.lifetime = v.max(0.5),
                    (WField::Rise, Kind::Air(a)) => a.rise = v.clamp(-2.0, 2.0),
                    (WField::Glow, Kind::Air(a)) => a.glow = v.clamp(0.0, 1.0),
                    (WField::Swirl, Kind::Air(a)) => a.swirl = v.clamp(0.0, 4.0),
                    (WField::EmitSize, Kind::Emitter(e)) => e.size = v.clamp(0.05, 5.0),
                    (WField::PatchStrip, Kind::Fixture(Fixture { patch: Some(p), .. })) => p.strip = v.round().clamp(0.0, 255.0) as u8,
                    (WField::PatchStart, Kind::Fixture(Fixture { patch: Some(p), .. })) => {
                        p.start = if p.head.is_some() { v.round().clamp(1.0, 512.0) as u32 } else { v.round().max(0.0) as u32 };
                    }
                    (WField::Head(k), Kind::Fixture(Fixture { patch: Some(world::Patch { head: Some(h), .. }), .. })) => match k {
                        0 => h.home_pan = v,
                        1 => h.home_tilt = v,
                        2 => h.pan_range = v.clamp(10.0, 720.0),
                        _ => h.tilt_range = v.clamp(10.0, 360.0),
                    },
                    (_, Kind::Fixture(f)) => match (&mut f.kind, field) {
                        (FixtureKind::Beam { softness, .. }, WField::Softness) => *softness = v.clamp(0.0, 1.0),
                        (FixtureKind::Laser { beams, .. }, WField::Beams) => *beams = v.round().clamp(1.0, 64.0) as u32,
                        (FixtureKind::Strip { length, .. }, WField::Length) => *length = v.max(0.05),
                        (FixtureKind::Strip { pixels, .. }, WField::Pixels) => *pixels = v.round().clamp(1.0, 2048.0) as u32,
                        (FixtureKind::Strip { colors: StripColors::Gradient(end), .. }, WField::EndColor(i)) => end[i.min(2)] = v.clamp(0.0, 1.0),
                        (FixtureKind::Strip { colors: StripColors::Node { from, to, .. }, .. }, WField::Line(i)) => {
                            let v = v.clamp(0.0, 1.0);
                            match i {
                                0 => from[0] = v,
                                1 => from[1] = v,
                                2 => to[0] = v,
                                _ => to[1] = v,
                            }
                        }
                        _ => {}
                    },
                    (WField::Bars, Kind::Camera(world::Camera { rig: Some(r), .. })) => r.bars = (v * 4.0).round().max(0.0) / 4.0,
                    (WField::StartBar, Kind::Camera(world::Camera { rig: Some(r), .. })) => r.start_bar = v.round(),
                    _ => {}
                }
            }
        }
    }

    fn binding(&self, node: NodeId, object: ObjectId, prop: Prop) -> Option<crate::graph::ParamId> {
        self.world(node)?.bindings.iter().find(|b| b.object == object && b.prop == prop).map(|b| b.param)
    }

    /// Turns a property into a control (a knob over the property's range, at its value), or
    /// unbinds it (the control stays) if it already is one.
    fn toggle_binding(&mut self, node: NodeId, object: ObjectId, prop: Prop, cx: &mut Context<Self>) {
        self.checkpoint();
        if let Some(param) = self.binding(node, object, prop) {
            let value = self.graph.param(param).map(|c| c.value[0]);
            if let Some(w) = self.world_mut(node) {
                w.bindings.retain(|b| !(b.object == object && b.prop == prop));
                // The property keeps where the control left it.
                if let Some(v) = value {
                    if prop == Prop::Camera {
                        w.set_camera_index(v);
                    } else if prop == Prop::Haze {
                        w.haze = v;
                    } else if let Some(o) = w.object_mut(object) {
                        o.set(prop, v);
                    }
                }
            }
            self.status = Some(format!("{} no longer follows its control", prop.label()).into());
            self.push_scene();
            cx.notify();
            return;
        }
        let target = if prop == Prop::Haze {
            let node_name = self.graph.node(node).map(|n| n.name.clone()).unwrap_or_default();
            self.world(node).map(|w| (node_name, w.haze))
        } else if prop == Prop::Camera {
            let node_name = self.graph.node(node).map(|n| n.name.clone()).unwrap_or_default();
            self.world(node).map(|w| (node_name, w.camera.and_then(|c| w.camera_ids().iter().position(|i| *i == c)).unwrap_or(0) as f32))
        } else {
            self.world(node).and_then(|w| w.object(object)).map(|o| (o.name.clone(), o.get(prop)))
        };
        let Some((oname, current)) = target else { return };
        let base: String = format!("{oname}_{}", prop.label()).chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
        let name = (0..).map(|i| if i == 0 { base.clone() } else { format!("{base}{i}") }).find(|n| self.graph.params.iter().all(|p| &p.name != n)).unwrap();
        let (lo, hi) = match prop {
            Prop::Camera => (0.0, self.world(node).map_or(1, |w| w.camera_ids().len().max(2) - 1) as f32),
            _ => prop.range(),
        };
        let id = self.graph.add_param(ControlKind::Knob, Scope::Nodes(vec![node]));
        if let Some(p) = self.graph.param_mut(id) {
            p.name = name.clone();
            p.min = lo.min(current);
            p.max = hi.max(current);
            p.value = [current, 0.0];
            p.default = [current, 0.0];
        }
        if let Some(w) = self.world_mut(node) {
            w.bindings.push(world::Binding { object, prop, param: id });
        }
        self.status = Some(format!("{oname}'s {} follows the control `{name}` (modulate it, map it to MIDI, record it)", prop.label()).into());
        self.push_scene();
        cx.notify();
    }

    fn add_object(&mut self, node: NodeId, what: &str, cx: &mut Context<Self>) {
        if what == "model…" {
            self.import_model(node, cx);
            return;
        }
        if what == "GDTF/MVR…" {
            self.import_rig(node, cx);
            return;
        }
        self.checkpoint();
        let orbit = self.world_ui.orbits.get(&node).copied().unwrap_or_default();
        let (target, eye) = (orbit.target, orbit.eye());
        // A new screen shows the first shader node that isn't this world.
        let self_node_source = self.graph.nodes.iter().find(|n| n.id != node && n.world.is_none()).map(|n| n.id);
        let at = Transform::at([target.x, 0.5, target.z]);
        let id = self.world_mut(node).map(|w| match what {
            "point light" => w.add("light", Transform::at([target.x, 3.0, target.z]), Kind::Light(world::Light { kind: LightKind::Point, color: [1.0; 3], intensity: 5.0, range: 10.0 })),
            "sun" => {
                let t = Transform { rotation: [30.0, -45.0, 0.0], ..Default::default() };
                w.add("sun", t, Kind::Light(world::Light { kind: LightKind::Directional, color: [1.0; 3], intensity: 1.0, range: 0.0 }))
            }
            "camera" => w.add("camera", Transform::at([target.x, 1.6, target.z + 6.0]), Kind::Camera(world::Camera::default())),
            "path" => w.add("path", Transform::default(), Kind::Path(world::Path { keys: vec![key_from(&eye)], closed: false })),
            // Fixtures hang 5 m up, aimed down at the floor in front of them.
            "beam" | "wash" => {
                let t = Transform { position: [target.x, 5.0, target.z], rotation: [0.0, -70.0, 0.0], ..Default::default() };
                let zoom = if what == "wash" { 40.0 } else { 6.0 };
                w.add(what, t, Kind::Fixture(Fixture::beam(zoom, [1.0, 1.0, 1.0])))
            }
            "laser" => {
                let t = Transform { position: [target.x, 4.0, target.z], rotation: [0.0, -10.0, 0.0], ..Default::default() };
                let kind = FixtureKind::Laser { pattern: LaserPattern::Fan, beams: 7, spread: 60.0, speed: 0.25 };
                w.add("laser", t, Kind::Fixture(Fixture { kind, color: [0.1, 1.0, 0.2], dimmer: 1.0, strobe: 0.0, patch: None, gobo: None }))
            }
            "LED strip" => {
                let kind = FixtureKind::Strip { length: 1.0, pixels: 144, colors: StripColors::Gradient([0.1, 0.3, 1.0]) };
                w.add("strip", Transform::at([target.x, 1.0, target.z]), Kind::Fixture(Fixture { kind, color: [1.0, 0.1, 0.5], dimmer: 1.0, strobe: 0.0, patch: None, gobo: None }))
            }
            "LED screen" => {
                let t = Transform { position: [target.x, 2.0, target.z], scale: [3.2, 1.8, 1.0], ..Default::default() };
                let source = self_node_source;
                w.add("screen", t, Kind::Fixture(Fixture { kind: FixtureKind::Screen { source }, color: [1.0; 3], dimmer: 1.0, strobe: 0.0, patch: None, gobo: None }))
            }
            "air" => {
                let t = Transform { position: [target.x, 3.0, target.z], scale: [12.0, 6.0, 12.0], ..Default::default() };
                w.add("air", t, Kind::Air(world::Air::default()))
            }
            "fog machine" | "hazer" | "fan" => {
                let kind = EmitterKind::ALL.into_iter().find(|k| k.label() == what).unwrap_or(EmitterKind::Fog);
                let t = Transform { position: [target.x, 0.5, target.z], rotation: [0.0, 10.0, 0.0], ..Default::default() };
                let base = match kind {
                    EmitterKind::Fog => "fog",
                    EmitterKind::Hazer => "hazer",
                    EmitterKind::Fan => "fan",
                };
                w.add(base, t, Kind::Emitter(world::Emitter::new(kind)))
            }
            "group" => {
                let members = w.objects.iter().filter(|o| matches!(o.kind, Kind::Fixture(Fixture { kind: FixtureKind::Beam { .. }, .. }))).map(|o| o.id).collect();
                w.add("group", Transform::default(), Kind::Group(world::Group { members, ..Default::default() }))
            }
            shape => {
                let shape = Shape::ALL.into_iter().find(|s| s.label() == shape).unwrap_or(Shape::Box);
                w.add(shape.label(), at, Kind::Mesh(Mesh::new(shape, [0.7, 0.7, 0.72])))
            }
        });
        if let Some(id) = id {
            self.world_ui.selected.insert(node, id);
        }
        self.push_scene();
        cx.notify();
    }

    /// Asks for a glTF file, copies it into the project's models folder and places it where
    /// the editor view is looking.
    fn import_model(&mut self, node: NodeId, cx: &mut Context<Self>) {
        let pick = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some("Import a glTF model (.glb or .gltf)".into()) });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = pick.await else { return };
            let Some(file) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |this, cx| {
                let result = crate::model::import(&file, &this.project_dir).and_then(|rel| crate::model::load(&this.project_dir.join(&rel)).map(|m| (rel, m.bounds)));
                match result {
                    Ok((rel, bounds)) => {
                        this.checkpoint();
                        let target = this.world_ui.orbits.get(&node).copied().unwrap_or_default().target;
                        let name = file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "model".into());
                        let mesh = Mesh { model: Some(rel.to_string_lossy().replace('\\', "/")), bounds: Some(bounds), ..Mesh::new(Shape::Box, [1.0, 1.0, 1.0]) };
                        let id = this.world_mut(node).map(|w| w.add(&name, Transform::at([target.x, 0.0, target.z]), Kind::Mesh(mesh)));
                        if let Some(id) = id {
                            this.world_ui.selected.insert(node, id);
                        }
                        this.status = Some(format!("imported {} into models/", file.display()).into());
                        this.push_scene();
                    }
                    Err(e) => this.status = Some(format!("couldn't import the model: {e:#}").into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// A GDTF fixture (a head of that type, every mode to choose from) or an MVR rig (every
    /// fixture placed, aimed and patched).
    fn import_rig(&mut self, node: NodeId, cx: &mut Context<Self>) {
        let pick = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some("Import a GDTF fixture or an MVR rig".into()) });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = pick.await else { return };
            let Some(file) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |this, cx| {
                this.checkpoint();
                let target = this.world_ui.orbits.get(&node).copied().unwrap_or_default().target;
                let result = this.world_mut(node).map(|w| crate::gdtf::import(&file, w, Vec3::new(target.x, 0.0, target.z)));
                match result {
                    Some(Ok((summary, added))) => {
                        if let Some(first) = added.first() {
                            this.world_ui.selected.insert(node, *first);
                        }
                        this.status = Some(format!("imported {summary}; patch outputs are under OUTPUTS").into());
                        this.push_scene();
                    }
                    Some(Err(e)) => this.status = Some(format!("couldn't import {}: {e:#}", file.display()).into()),
                    None => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn delete_object(&mut self, node: NodeId, object: ObjectId, cx: &mut Context<Self>) {
        self.checkpoint();
        let params: Vec<_> = self.world(node).map(|w| w.bindings.iter().filter(|b| b.object == object).map(|b| b.param).collect()).unwrap_or_default();
        if let Some(w) = self.world_mut(node) {
            w.remove(object);
        }
        // Its controls go with it.
        for p in params {
            self.graph.remove_param(p);
        }
        self.world_ui.selected.remove(&node);
        self.push_scene();
        cx.notify();
    }

    fn duplicate_object(&mut self, node: NodeId, object: ObjectId, cx: &mut Context<Self>) {
        self.checkpoint();
        let id = self.world_mut(node).and_then(|w| {
            let o = w.object(object)?.clone();
            let mut t = o.transform;
            t.position[0] += 1.0;
            let base = o.name.trim_end_matches(|c: char| c.is_ascii_digit()).to_string();
            Some(w.add(&base, t, o.kind))
        });
        if let Some(id) = id {
            self.world_ui.selected.insert(node, id);
        }
        self.push_scene();
        cx.notify();
    }

    /// Path keys: add one at the editor view (after the selected key, or at the end), set one to
    /// the view, look through one, delete one.
    fn path_key_action(&mut self, node: NodeId, path: ObjectId, key: Option<usize>, action: &str, cx: &mut Context<Self>) {
        let eye = self.world_ui.orbits.get(&node).copied().unwrap_or_default().eye();
        if action == "look" {
            if let Some(k) = key.and_then(|k| match self.world(node).and_then(|w| w.object(path)).map(|o| &o.kind) {
                Some(Kind::Path(p)) => p.keys.get(k).copied(),
                _ => None,
            }) {
                self.look_from(node, Vec3::from(k.position), Transform { rotation: k.rotation, ..Default::default() }.rotation_quat());
                self.world_ui.key.insert(node, key.unwrap());
            }
            cx.notify();
            return;
        }
        self.checkpoint();
        let selected_key = self.world_ui.key.get(&node).copied();
        let mut new_selected = selected_key;
        if let Some(Kind::Path(p)) = self.world_mut(node).and_then(|w| w.object_mut(path)).map(|o| &mut o.kind) {
            match (action, key) {
                ("add", _) => {
                    let at = selected_key.map_or(p.keys.len(), |k| (k + 1).min(p.keys.len()));
                    p.keys.insert(at, key_from(&eye));
                    new_selected = Some(at);
                }
                ("set", Some(k)) if k < p.keys.len() => p.keys[k] = key_from(&eye),
                ("delete", Some(k)) if k < p.keys.len() => {
                    p.keys.remove(k);
                    new_selected = None;
                }
                ("closed", _) => p.closed = !p.closed,
                _ => {}
            }
        }
        match new_selected {
            Some(k) => self.world_ui.key.insert(node, k),
            None => self.world_ui.key.remove(&node),
        };
        self.push_scene();
        cx.notify();
    }

    /// Puts the editor view at `position`, looking along `rotation`.
    fn look_from(&mut self, node: NodeId, position: Vec3, rotation: glam::Quat) {
        let o = self.world_ui.orbits.entry(node).or_default();
        let (y, p, _) = rotation.to_euler(glam::EulerRot::YXZ);
        o.yaw = y.to_degrees();
        o.pitch = p.to_degrees().clamp(-89.0, 89.0);
        o.target = position + rotation * Vec3::NEG_Z * o.distance;
        self.push_scene();
    }

    /// Puts a camera on a path (or takes it off, with `None`): a 4-bar loop from bar 0.
    fn set_rig(&mut self, node: NodeId, camera: ObjectId, path: Option<ObjectId>, cx: &mut Context<Self>) {
        self.checkpoint();
        if let Some(Kind::Camera(c)) = self.world_mut(node).and_then(|w| w.object_mut(camera)).map(|o| &mut o.kind) {
            c.rig = path.map(|path| match c.rig {
                Some(r) => world::Rig { path, ..r },
                None => world::Rig { path, bars: 4.0, looped: true, start_bar: 0.0, along: 0.0 },
            });
        }
        self.push_scene();
        cx.notify();
    }

    /// Copies the editor view onto the selected camera, or the selected camera onto the view.
    fn camera_from_view(&mut self, node: NodeId, object: ObjectId, cx: &mut Context<Self>) {
        let eye = self.world_ui.orbits.get(&node).copied().unwrap_or_default().eye();
        self.checkpoint();
        if let Some(o) = self.world_mut(node).and_then(|w| w.object_mut(object)) {
            o.transform.position = eye.position.into();
            let (y, p, r) = eye.rotation.to_euler(glam::EulerRot::YXZ);
            o.transform.rotation = [y.to_degrees(), p.to_degrees(), r.to_degrees()];
        }
        self.push_scene();
        cx.notify();
    }

    fn view_from_camera(&mut self, node: NodeId, object: ObjectId, cx: &mut Context<Self>) {
        let Some(t) = self.world(node).and_then(|w| w.object(object)).map(|o| o.transform) else { return };
        let o = self.world_ui.orbits.entry(node).or_default();
        let (y, p, _) = t.rotation_quat().to_euler(glam::EulerRot::YXZ);
        o.yaw = y.to_degrees();
        o.pitch = p.to_degrees();
        // Keep the distance; put the target in front of the camera.
        o.target = Vec3::from(t.position) + t.forward() * o.distance;
        self.push_scene();
        cx.notify();
    }

    /// Lines and markers over the editor view: the floor grid, lights and cameras, the
    /// selection's axes. Painted in window coordinates over the pane's picture.
    pub(super) fn world_overlay(&self, node: NodeId) -> impl IntoElement + use<> {
        let (x, y, w, h) = self.pane_picture();
        let eye = self.world_ui.orbits.get(&node).copied().unwrap_or_default().eye();
        let world = self.world(node).cloned();
        let selected = self.world_ui.selected.get(&node).copied();
        let selected_key = self.world_ui.key.get(&node).copied();
        let (beat, per_bar) = (self.beat_now(), self.graph.tempo.beats_per_bar);
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let Some(world) = world else { return };
                // Only over the picture, not the rest of the window.
                let mask = ContentMask { bounds: Bounds::new(point(px(x), px(y)), size(px(w), px(h))) };
                window.with_content_mask(Some(mask), |window| {
                let at = |p: Vec3| eye.project(p, w, h).map(|q| point(px(x + q[0]), px(y + q[1])));
                let inside = |q: Point<Pixels>| {
                    let (qx, qy) = (f32::from(q.x), f32::from(q.y));
                    qx >= x - 200.0 && qx <= x + w + 200.0 && qy >= y - 200.0 && qy <= y + h + 200.0
                };
                let mut line = |a: Vec3, b: Vec3, color: u32, width: f32| {
                    // Clip to in front of the eye so lines behind don't fold over the view.
                    let fwd = eye.rotation * Vec3::NEG_Z;
                    let (da, db) = ((a - eye.position).dot(fwd) - eye.near, (b - eye.position).dot(fwd) - eye.near);
                    if da < 0.0 && db < 0.0 {
                        return;
                    }
                    let (a, b) = if da < 0.0 { (a + (b - a) * (da / (da - db)), b) } else if db < 0.0 { (a, a + (b - a) * (da / (da - db))) } else { (a, b) };
                    let (Some(pa), Some(pb)) = (at(a), at(b)) else { return };
                    if !inside(pa) && !inside(pb) {
                        return;
                    }
                    let mut path = gpui_kit::PathBuilder::stroke(px(width));
                    path.move_to(pa);
                    path.line_to(pb);
                    if let Ok(p) = path.build() {
                        window.paint_path(p, rgba(color));
                    }
                };
                // Floor grid, 1 m, out to 20 m.
                for i in -20..=20 {
                    let f = i as f32;
                    let c = if i == 0 { 0xffffff40 } else { 0xffffff16 };
                    line(Vec3::new(f, 0.0, -20.0), Vec3::new(f, 0.0, 20.0), c, 1.0);
                    line(Vec3::new(-20.0, 0.0, f), Vec3::new(20.0, 0.0, f), c, 1.0);
                }
                for o in &world.objects {
                    let p = Vec3::from(o.transform.position);
                    let sel = selected == Some(o.id);
                    match &o.kind {
                        Kind::Light(l) => {
                            let c = 0xffd060ff;
                            for d in [Vec3::X, Vec3::Y, Vec3::Z] {
                                line(p - d * 0.25, p + d * 0.25, c, if sel { 2.0 } else { 1.0 });
                            }
                            if l.kind == LightKind::Directional {
                                line(p, p + o.transform.forward() * 1.5, c, 1.0);
                            }
                        }
                        Kind::Camera(_) => {
                            // Its frustum, 1 m deep, where it is now (cameras on paths move).
                            let Some(now) = world.camera_eye(o.id, beat, per_bar) else { continue };
                            let (p, q) = (now.position, now.rotation);
                            let t = (now.fov.to_radians() * 0.5).tan();
                            let (hw, hh) = (t * 16.0 / 9.0, t);
                            let corners = [(-hw, -hh), (hw, -hh), (hw, hh), (-hw, hh)].map(|(a, b)| p + q * Vec3::new(a, b, -1.0));
                            let active = world.camera == Some(o.id);
                            let col = if active { 0x60c0ffff } else { 0x8090a0ff };
                            let wdt = if sel { 2.0 } else { 1.0 };
                            for k in 0..4 {
                                line(p, corners[k], col, wdt);
                                line(corners[k], corners[(k + 1) % 4], col, wdt);
                            }
                        }
                        Kind::Fixture(f) => {
                            let rgb = |c: [f32; 3]| {
                                let b = |v: f32| (v.clamp(0.0, 1.0) * 200.0 + 55.0) as u32;
                                (b(c[0]) << 24) | (b(c[1]) << 16) | (b(c[2]) << 8) | 0xff
                            };
                            let c = rgb(f.color);
                            let w = if sel { 2.0 } else { 1.0 };
                            match &f.kind {
                                FixtureKind::Beam { .. } | FixtureKind::Laser { .. } => {
                                    // A small box for the head, and where it points.
                                    for d in [Vec3::X, Vec3::Y, Vec3::Z] {
                                        line(p - d * 0.15, p + d * 0.15, c, w);
                                    }
                                    line(p, p + o.transform.forward() * 1.2, c, w);
                                }
                                FixtureKind::Strip { length, .. } => {
                                    let q = o.transform.rotation_quat();
                                    line(p - q * Vec3::X * (length * 0.5), p + q * Vec3::X * (length * 0.5), c, w + 1.0);
                                }
                                FixtureKind::Screen { .. } => {
                                    let m = o.transform.matrix();
                                    let k = [(-0.5, -0.5), (0.5, -0.5), (0.5, 0.5), (-0.5, 0.5)].map(|(x, y)| m.transform_point3(Vec3::new(x, y, 0.0)));
                                    for i in 0..4 {
                                        line(k[i], k[(i + 1) % 4], 0x8090a0ff, w);
                                    }
                                }
                            }
                        }
                        Kind::Air(_) => {
                            // The smoke box.
                            let size = Vec3::from(o.transform.scale) * 0.5;
                            let col = if sel { 0x9fb4ffff } else { 0x9fb4ff50 };
                            let corner = |x: f32, y: f32, z: f32| p + size * Vec3::new(x, y, z);
                            for (a, b) in [
                                ((-1., -1., -1.), (1., -1., -1.)), ((-1., 1., -1.), (1., 1., -1.)), ((-1., -1., 1.), (1., -1., 1.)), ((-1., 1., 1.), (1., 1., 1.)),
                                ((-1., -1., -1.), (-1., 1., -1.)), ((1., -1., -1.), (1., 1., -1.)), ((-1., -1., 1.), (-1., 1., 1.)), ((1., -1., 1.), (1., 1., 1.)),
                                ((-1., -1., -1.), (-1., -1., 1.)), ((1., -1., -1.), (1., -1., 1.)), ((-1., 1., -1.), (-1., 1., 1.)), ((1., 1., -1.), (1., 1., 1.)),
                            ] {
                                line(corner(a.0, a.1, a.2), corner(b.0, b.1, b.2), col, 1.0);
                            }
                            continue;
                        }
                        Kind::Emitter(e) => {
                            let col = match e.kind {
                                EmitterKind::Fan => 0xa0e0ffff,
                                _ => 0xe0e0e0ff,
                            };
                            let w = if sel { 2.0 } else { 1.0 };
                            for d in [Vec3::X, Vec3::Z] {
                                line(p - d * 0.2, p + d * 0.2, col, w);
                            }
                            line(p, p + o.transform.forward() * (0.6 + e.speed * 0.15), col, w);
                        }
                        Kind::Group(g) => {
                            // Lines from the selected group to its members.
                            if sel {
                                for m in g.members.iter().filter_map(|m| world.object(*m)) {
                                    let mp = Vec3::from(m.transform.position);
                                    line(mp + Vec3::Y * 0.3, mp - Vec3::Y * 0.3, 0xffffffff, 2.0);
                                }
                            }
                            continue;
                        }
                        Kind::Path(path) => {
                            let col = if sel { 0x40f0e0ff } else { 0x40f0e080 };
                            let pts = path.polyline(16);
                            for pair in pts.windows(2) {
                                line(pair[0], pair[1], col, if sel { 2.0 } else { 1.0 });
                            }
                            // Keys: a small square each (the selected key bigger), and which way it looks.
                            for (i, k) in path.keys.iter().enumerate() {
                                let kp = Vec3::from(k.position);
                                let r = if sel && selected_key == Some(i) { 0.25 } else { 0.12 };
                                let (dx, dz) = (Vec3::X * r, Vec3::Z * r);
                                line(kp - dx - dz, kp + dx - dz, col, 2.0);
                                line(kp + dx - dz, kp + dx + dz, col, 2.0);
                                line(kp + dx + dz, kp - dx + dz, col, 2.0);
                                line(kp - dx + dz, kp - dx - dz, col, 2.0);
                                let look = Transform { rotation: k.rotation, ..Default::default() }.forward();
                                line(kp, kp + look * 0.6, col, 1.0);
                            }
                            continue;
                        }
                        Kind::Mesh(_) => {}
                    }
                    if sel {
                        // Its axes, 1 m: x red, y green, z blue.
                        let q = o.transform.rotation_quat();
                        line(p, p + q * Vec3::X, 0xff4050ff, 2.0);
                        line(p, p + q * Vec3::Y, 0x50e070ff, 2.0);
                        line(p, p + q * Vec3::Z, 0x4080ffff, 2.0);
                    }
                }
                });
            },
        )
        .absolute()
        .size_full()
    }

    /// The right panel for a World node: what to add, the camera, the objects and the
    /// selected object's properties.
    pub(super) fn render_world_editor(&self, id: NodeId, cx: &mut Context<Self>) -> impl IntoElement {
        use super::modulators_ui::chip;
        let node = self.graph.node(id).unwrap();
        let world = node.world.clone().unwrap_or_else(World::empty);
        let selected = self.world_ui.selected.get(&id).copied().filter(|s| world.object(*s).is_some());

        let section = |title: &'static str| div().mt_2().px_2().text_xs().text_color(rgb(colors::MUTED)).child(title);
        let adds = div().px_2().flex().flex_wrap().gap_1().children(["box", "plane", "sphere", "cylinder", "model…", "GDTF/MVR…", "point light", "sun", "camera", "path", "beam", "wash", "laser", "LED strip", "LED screen", "group", "air", "fog machine", "hazer", "fan"].into_iter().map(|what| {
            chip(format!("w-add-{what}"), format!("+ {what}"), false).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.add_object(id, what, cx);
                }),
            )
        }));

        let camera_control = self.binding(id, 0, Prop::Camera).and_then(|p| self.graph.param(p)).map(|p| (p.id, p.name.clone()));
        // With the camera as a control, the picture follows the control's value.
        let shown = match &camera_control {
            Some((_, name)) => {
                let v = self.modulated.get(name).map(|v| v[0]).or_else(|| self.graph.params.iter().find(|p| &p.name == name).map(|p| p.value[0])).unwrap_or(0.0);
                let ids = world.camera_ids();
                (!ids.is_empty()).then(|| ids[(v.round().max(0.0) as usize).min(ids.len() - 1)])
            }
            None => world.camera,
        };
        let cameras = div()
            .px_2()
            .flex()
            .flex_wrap()
            .gap_1()
            .children(world.cameras().enumerate().map(|(i, c)| {
                let cid = c.id;
                let control = camera_control.as_ref().map(|c| c.0);
                chip(format!("w-cam-{cid}"), c.name.clone(), shown == Some(cid)).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.checkpoint();
                        match control {
                            // A cut is a change of the control, so takes and scenes keep it.
                            Some(param) => {
                                if let Some(p) = this.graph.param_mut(param) {
                                    p.value[0] = i as f32;
                                }
                            }
                            None => {
                                if let Some(w) = this.world_mut(id) {
                                    w.camera = Some(cid);
                                }
                            }
                        }
                        this.push_scene();
                        cx.notify();
                    }),
                )
            }))
            .child(
                chip(format!("w-cam-bind-{id}"), if camera_control.is_some() { "◆ control".into() } else { "◇ as control".into() }, camera_control.is_some())
                    .tooltip(|window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new("The active camera as a control: cuts go into takes, scenes and the timeline, and MIDI or a modulator can cut")
                            .build(window, cx)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_binding(id, 0, Prop::Camera, cx);
                        }),
                    ),
            );

        let outliner = div().px_1().flex().flex_col().children(world.objects.iter().map(|o| {
            let oid = o.id;
            let on = selected == Some(oid);
            div()
                .id(SharedString::from(format!("w-obj-{oid}")))
                .px_2()
                .py(px(2.))
                .rounded_sm()
                .flex()
                .gap_2()
                .cursor_pointer()
                .when(on, |d| d.bg(rgb(0x22344d)))
                .hover(|s| s.bg(rgb(colors::NODE)))
                .child(div().flex_1().text_sm().text_color(rgb(colors::TEXT)).child(o.name.clone()))
                .child(div().text_xs().text_color(rgb(colors::MUTED)).child(o.kind.label()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.world_ui.selected.insert(id, oid);
                    cx.notify();
                }))
        }));

        let field = |label: String, object: Option<ObjectId>, f: WField, bindable: Option<Prop>, cx: &mut Context<Self>| {
            let v = self.world_field(id, object, f);
            let bound = bindable.zip(object).and_then(|(p, o)| self.binding(id, o, p)).and_then(|p| self.graph.param(p)).map(|p| p.name.clone());
            let key = format!("w-f-{}-{:?}-{label}", object.unwrap_or(0), f);
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(div().w(px(70.)).text_xs().text_color(rgb(colors::MUTED)).child(label))
                .child(
                    div()
                        .id(SharedString::from(key.clone()))
                        .flex_1()
                        .px_1()
                        .rounded_sm()
                        .bg(rgb(colors::BG))
                        .cursor_ew_resize()
                        .font_family("Consolas")
                        .text_xs()
                        .text_color(rgb(if bound.is_some() { MOD_COLOR } else { colors::TEXT }))
                        .child(format!("{v:.3}"))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                this.checkpoint();
                                let start = this.world_field(id, object, f);
                                this.drag = Some(Drag::WorldField { node: id, object, field: f, start_x: ev.position.x, start });
                                cx.notify();
                            }),
                        ),
                )
                .children(bindable.zip(object).map(|(p, o)| {
                    chip(format!("{key}-bind"), if bound.is_some() { "◆".into() } else { "◇".into() }, bound.is_some())
                        .tooltip(move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(if bound.is_some() {
                                "follows a control: click to let go"
                            } else {
                                "make this a control (modulate it, map it, record it)"
                            })
                            .build(window, cx)
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_binding(id, o, p, cx);
                            }),
                        )
                }))
        };

        let inspector = selected.and_then(|oid| world.object(oid)).map(|o| {
            let oid = o.id;
            let mut d = div().px_2().flex().flex_col().gap_1().child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().flex_1().text_sm().text_color(rgb(colors::TEXT)).child(o.name.clone()))
                    .children(matches!(o.kind, Kind::Camera(_)).then(|| {
                        div()
                            .flex()
                            .gap_1()
                            .child(chip(format!("w-cfv-{oid}"), "← view".into(), false).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.camera_from_view(id, oid, cx);
                                }),
                            ))
                            .child(chip(format!("w-vfc-{oid}"), "look through".into(), false).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.view_from_camera(id, oid, cx);
                                }),
                            ))
                    }))
                    .child(chip(format!("w-dup-{oid}"), "duplicate".into(), false).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.duplicate_object(id, oid, cx);
                        }),
                    ))
                    .child(chip(format!("w-del-{oid}"), "×".into(), false).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.delete_object(id, oid, cx);
                        }),
                    )),
            );
            if let Kind::Mesh(m) = &o.kind {
                let shape = m.shape;
                d = d.child(
                    div().flex().gap_1().children(Shape::ALL.into_iter().map(|s| {
                        chip(format!("w-shape-{oid}-{}", s.label()), s.label().into(), s == shape).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.checkpoint();
                                if let Some(Kind::Mesh(m)) = this.world_mut(id).and_then(|w| w.object_mut(oid)).map(|o| &mut o.kind) {
                                    m.shape = s;
                                }
                                this.push_scene();
                                cx.notify();
                            }),
                        )
                    })),
                );
            }
            for p in Prop::of(&o.kind) {
                d = d.child(field(p.label().to_string(), Some(oid), WField::Prop(*p), Some(*p), cx));
            }
            if let Kind::Camera(c) = &o.kind {
                let rig = c.rig;
                let paths: Vec<(ObjectId, String)> = world.objects.iter().filter(|p| matches!(p.kind, Kind::Path(_))).map(|p| (p.id, p.name.clone())).collect();
                d = d.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .child(div().w(px(70.)).text_xs().text_color(rgb(colors::MUTED)).child("rides"))
                        .child(chip(format!("w-rig-none-{oid}"), "fixed".into(), rig.is_none()).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.set_rig(id, oid, None, cx);
                            }),
                        ))
                        .children(paths.into_iter().map(|(pid, name)| {
                            chip(format!("w-rig-{oid}-{pid}"), name, rig.is_some_and(|r| r.path == pid)).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.set_rig(id, oid, Some(pid), cx);
                                }),
                            )
                        })),
                );
                if let Some(r) = rig {
                    d = d
                        .child(field("bars (0: along)".into(), Some(oid), WField::Bars, None, cx))
                        .child(field("start bar".into(), Some(oid), WField::StartBar, None, cx))
                        .child(chip(format!("w-loop-{oid}"), if r.looped { "loops".into() } else { "once, then holds".into() }, r.looped).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.checkpoint();
                                if let Some(Kind::Camera(world::Camera { rig: Some(r), .. })) = this.world_mut(id).and_then(|w| w.object_mut(oid)).map(|o| &mut o.kind) {
                                    r.looped = !r.looped;
                                }
                                this.push_scene();
                                cx.notify();
                            }),
                        ));
                }
            }
            if let Kind::Fixture(f) = &o.kind {
                d = d.child(self.fixture_rows(id, oid, f, &world, cx));
            }
            if matches!(o.kind, Kind::Air(_)) {
                for (label, f) in [("width m", WField::AirSize(0)), ("height m", WField::AirSize(1)), ("depth m", WField::AirSize(2)), ("lifetime s", WField::Lifetime), ("rise m/s", WField::Rise), ("glow", WField::Glow), ("swirl", WField::Swirl)] {
                    d = d.child(field(label.into(), Some(oid), f, None, cx));
                }
            }
            if let Kind::Emitter(e) = &o.kind {
                let current = e.kind;
                d = d
                    .child(div().flex().gap_1().children(EmitterKind::ALL.into_iter().map(|k| {
                        chip(format!("w-em-{oid}-{}", k.label()), k.label().into(), k == current).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.checkpoint();
                                if let Some(Kind::Emitter(e)) = this.world_mut(id).and_then(|w| w.object_mut(oid)).map(|o| &mut o.kind) {
                                    e.kind = k;
                                }
                                this.push_scene();
                                cx.notify();
                            }),
                        )
                    })))
                    .child(field("size m".into(), Some(oid), WField::EmitSize, None, cx));
            }
            if let Kind::Group(g) = &o.kind {
                let fixtures: Vec<(ObjectId, String)> = world.objects.iter().filter(|x| matches!(x.kind, Kind::Fixture(_))).map(|x| (x.id, x.name.clone())).collect();
                d = d.child(div().text_xs().text_color(rgb(colors::MUTED)).child("members (click to add or take out; spreads run first to last)")).child(
                    div().flex().flex_wrap().gap_1().children(fixtures.into_iter().map(|(fid, name)| {
                        let member = g.members.contains(&fid);
                        chip(format!("w-grp-{oid}-{fid}"), name, member).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.checkpoint();
                                if let Some(Kind::Group(g)) = this.world_mut(id).and_then(|w| w.object_mut(oid)).map(|o| &mut o.kind) {
                                    if member {
                                        g.members.retain(|m| *m != fid);
                                    } else {
                                        g.members.push(fid);
                                    }
                                }
                                this.push_scene();
                                cx.notify();
                            }),
                        )
                    })),
                );
                // The light script: a function per member (light_script.rs).
                let editing = self.editing_light_script() && self.world_ui.script_edit == Some((id, oid));
                let has = g.script.is_some();
                let script_chip = |key: &'static str, label: &'static str, on: bool, cx: &mut Context<Self>| {
                    chip(format!("w-ls-{key}-{oid}"), label.into(), on).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            match key {
                                "off" => {
                                    this.checkpoint();
                                    this.world_ui.script_edit = None;
                                    if let Some(Kind::Group(g)) = this.world_mut(id).and_then(|w| w.object_mut(oid)).map(|o| &mut o.kind) {
                                        g.script = None;
                                    }
                                    this.push_scene();
                                }
                                _ => {
                                    this.checkpoint();
                                    let mut source = String::new();
                                    if let Some(Kind::Group(g)) = this.world_mut(id).and_then(|w| w.object_mut(oid)).map(|o| &mut o.kind) {
                                        source = g.script.get_or_insert_with(|| crate::light_script::NEW_LIGHT_SCRIPT.to_string()).clone();
                                    }
                                    if this.world_ui.script_edit == Some((id, oid)) {
                                        this.world_ui.script_edit = None;
                                    } else {
                                        // Showing it first, so the change it causes lands here.
                                        this.world_ui.script_edit = Some((id, oid));
                                        this.editor.update(cx, |e, cx| e.set_value(source, window, cx));
                                    }
                                    this.push_scene();
                                }
                            }
                            cx.notify();
                        }),
                    )
                };
                d = d.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_1()
                        .child(div().w(px(70.)).text_xs().text_color(rgb(colors::MUTED)).child("light script"))
                        .child(script_chip("off", "off", !has, cx))
                        .child(script_chip("edit", if has { "edit" } else { "+ script" }, editing, cx)),
                );
                if editing {
                    let status = match g.script.as_deref().map(crate::light_script::LightScripts::check) {
                        Some(Err(e)) => (colors::ERROR, e),
                        _ => (colors::MUTED, "runs every frame for each member: light(i, n) sets pan, tilt, dimmer, red, green, blue, zoom".to_string()),
                    };
                    d = d
                        .child(div().h(px(260.)).border_1().border_color(rgb(colors::BORDER)).child(Editor::new(&self.editor).h_full().bordered(false)))
                        .child(div().font_family("Consolas").text_xs().text_color(rgb(status.0)).child(status.1));
                }
            }
            if let Kind::Path(p) = &o.kind {
                let selected_key = self.world_ui.key.get(&id).copied();
                d = d.child(
                    div()
                        .flex()
                        .gap_1()
                        .child(chip(format!("w-key-add-{oid}"), "+ key from view".into(), false).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.path_key_action(id, oid, None, "add", cx);
                            }),
                        ))
                        .child(chip(format!("w-key-closed-{oid}"), if p.closed { "closed loop".into() } else { "open".into() }, p.closed).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.path_key_action(id, oid, None, "closed", cx);
                            }),
                        )),
                );
                for (k, key) in p.keys.iter().enumerate() {
                    let on = selected_key == Some(k);
                    d = d.child(
                        div()
                            .id(SharedString::from(format!("w-key-{oid}-{k}")))
                            .flex()
                            .items_center()
                            .gap_1()
                            .px_1()
                            .rounded_sm()
                            .when(on, |d| d.bg(rgb(0x22344d)))
                            .child(div().w(px(46.)).text_xs().text_color(rgb(colors::TEXT)).child(format!("key {}", k + 1)))
                            .child(div().flex_1().font_family("Consolas").text_xs().text_color(rgb(colors::MUTED)).child(format!(
                                "{:.1} {:.1} {:.1}",
                                key.position[0], key.position[1], key.position[2]
                            )))
                            .child(chip(format!("w-key-look-{oid}-{k}"), "look".into(), false).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.path_key_action(id, oid, Some(k), "look", cx);
                                }),
                            ))
                            .child(chip(format!("w-key-set-{oid}-{k}"), "← view".into(), false).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.path_key_action(id, oid, Some(k), "set", cx);
                                }),
                            ))
                            .child(chip(format!("w-key-del-{oid}-{k}"), "×".into(), false).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.path_key_action(id, oid, Some(k), "delete", cx);
                                }),
                            ))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.world_ui.key.insert(id, k);
                                cx.notify();
                            })),
                    );
                }
            }
            match &o.kind {
                Kind::Mesh(_) => d = d.child(field("roughness".into(), Some(oid), WField::Roughness, None, cx)),
                Kind::Light(l) if l.kind == LightKind::Point => d = d.child(field("range".into(), Some(oid), WField::Range, None, cx)),
                _ => {}
            }
            d
        });

        self.panel_frame(Panel::Editor, cx).child(
            div()
                .id("world-editor")
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .overflow_y_scroll()
                .pb_4()
                .bg(rgb(colors::PANEL))
                .child(
                    div()
                        .h(px(36.))
                        .px_2()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().text_sm().text_color(rgb(colors::TEXT)).child(format!("{} · 3D world", node.name)))
                        .child(self.maximize_button(PaneKind::Editor, cx))
                        .child(Button::new("close-world-editor").xsmall().ghost().label("×").on_click(cx.listener(|this, _, window, cx| {
                            this.select(None, window, cx);
                            cx.notify();
                        }))),
                )
                .child(section("ADD"))
                .child(adds)
                .child(section("ACTIVE CAMERA (the node's picture)"))
                .child(cameras)
                .child(section("WORLD"))
                .child(div().px_2().flex().flex_col().gap_1().child(self.haze_row(id, cx))
                .child(field("ambient".into(), None, WField::Ambient, None, cx)).child(field("background".into(), None, WField::Background, None, cx)))
                .child(section("REAL LIGHTS"))
                .child(self.outputs_section(id, &world, cx))
                .child(section("OBJECTS"))
                .child(outliner)
                .children(inspector.map(|i| div().child(section("SELECTED")).child(i))),
        )
    }
}

impl FeedbackApp {
    /// The world's haze: a number to drag, and ◇ to make it a control.
    fn haze_row(&self, id: NodeId, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        use super::modulators_ui::chip;
        let v = self.world_field(id, None, WField::Haze);
        let bound = self.binding(id, 0, Prop::Haze).is_some();
        div()
            .flex()
            .items_center()
            .gap_1()
            .child(div().w(px(70.)).text_xs().text_color(rgb(colors::MUTED)).child("haze"))
            .child(
                div()
                    .id(SharedString::from(format!("w-haze-{id}")))
                    .flex_1()
                    .px_1()
                    .rounded_sm()
                    .bg(rgb(colors::BG))
                    .cursor_ew_resize()
                    .font_family("Consolas")
                    .text_xs()
                    .text_color(rgb(if bound { MOD_COLOR } else { colors::TEXT }))
                    .child(format!("{v:.3}"))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.checkpoint();
                            let start = this.world_field(id, None, WField::Haze);
                            this.drag = Some(Drag::WorldField { node: id, object: None, field: WField::Haze, start_x: ev.position.x, start });
                            cx.notify();
                        }),
                    ),
            )
            .child(chip(format!("w-haze-bind-{id}"), if bound { "◆".into() } else { "◇".into() }, bound).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.toggle_binding(id, 0, Prop::Haze, cx);
                }),
            ))
    }

    /// A fixture's own settings beyond its properties: softness, laser pattern and beams,
    /// strip length, pixels and colours, a screen's picture.
    fn fixture_rows(&self, id: NodeId, oid: ObjectId, f: &Fixture, _world: &World, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        use super::modulators_ui::chip;
        let scrub = |label: &'static str, field: WField, cx: &mut Context<Self>| {
            let v = self.world_field(id, Some(oid), field);
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(div().w(px(70.)).text_xs().text_color(rgb(colors::MUTED)).child(label))
                .child(
                    div()
                        .id(SharedString::from(format!("w-fx-{oid}-{field:?}")))
                        .flex_1()
                        .px_1()
                        .rounded_sm()
                        .bg(rgb(colors::BG))
                        .cursor_ew_resize()
                        .font_family("Consolas")
                        .text_xs()
                        .text_color(rgb(colors::TEXT))
                        .child(format!("{v:.3}"))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                this.checkpoint();
                                let start = this.world_field(id, Some(oid), field);
                                this.drag = Some(Drag::WorldField { node: id, object: Some(oid), field, start_x: ev.position.x, start });
                                cx.notify();
                            }),
                        ),
                )
        };
        let nodes: Vec<(NodeId, String)> = self.graph.nodes.iter().filter(|n| n.id != id && n.world.is_none()).map(|n| (n.id, n.name.clone())).collect();
        let mut d = div().flex().flex_col().gap_1();
        match &f.kind {
            FixtureKind::Beam { .. } => {
                let current = f.gobo.map(|g| g.pattern);
                let chip_for = |key: String, label: String, pattern: Option<world::GoboPattern>, cx: &mut Context<Self>| {
                    chip(key, label.into(), current == pattern).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.checkpoint();
                            if let Some(Kind::Fixture(fx)) = this.world_mut(id).and_then(|w| w.object_mut(oid)).map(|o| &mut o.kind) {
                                let spin = fx.gobo.map_or(0.0, |g| g.spin);
                                fx.gobo = pattern.map(|pattern| world::Gobo { pattern, spin });
                            }
                            this.push_scene();
                            cx.notify();
                        }),
                    )
                };
                let mut chips = div().flex().flex_wrap().gap_1().child(div().w(px(70.)).text_xs().text_color(rgb(colors::MUTED)).child("gobo"));
                chips = chips.child(chip_for(format!("w-gobo-open-{oid}"), "open".into(), None, cx));
                for p in world::GoboPattern::BUILT_IN {
                    chips = chips.child(chip_for(format!("w-gobo-{oid}-{}", p.label()), p.label().into(), Some(p), cx));
                }
                for (nid, name) in nodes.iter().cloned() {
                    chips = chips.child(chip_for(format!("w-gobo-{oid}-n{nid}"), format!("from {name}"), Some(world::GoboPattern::Node(nid)), cx));
                }
                d = d.child(scrub("softness", WField::Softness, cx)).child(chips);
                if f.gobo.is_some() {
                    d = d.child(scrub("gobo spin", WField::GoboSpin, cx));
                }
                d = d.child(self.patch_rows(id, oid, f, cx));
            }
            FixtureKind::Laser { pattern, .. } => {
                let current = *pattern;
                d = d
                    .child(div().flex().gap_1().children(LaserPattern::ALL.into_iter().map(|p| {
                        chip(format!("w-lp-{oid}-{}", p.label()), p.label().into(), p == current).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.edit_fixture(id, oid, move |k| {
                                    if let FixtureKind::Laser { pattern, .. } = k {
                                        *pattern = p;
                                    }
                                }, cx);
                            }),
                        )
                    })))
                    .child(scrub("beams", WField::Beams, cx));
            }
            FixtureKind::Strip { colors, .. } => {
                d = d.child(self.patch_rows(id, oid, f, cx));
                let which = match colors {
                    StripColors::Solid => "solid".to_string(),
                    StripColors::Gradient(_) => "gradient".to_string(),
                    StripColors::Node { node, .. } => format!("node {node}"),
                };
                d = d.child(scrub("length m", WField::Length, cx)).child(scrub("pixels", WField::Pixels, cx)).child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_1()
                        .child(chip(format!("w-sc-solid-{oid}"), "solid".into(), which == "solid").on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.edit_fixture(id, oid, |k| {
                                    if let FixtureKind::Strip { colors, .. } = k {
                                        *colors = StripColors::Solid;
                                    }
                                }, cx);
                            }),
                        ))
                        .child(chip(format!("w-sc-grad-{oid}"), "gradient".into(), which == "gradient").on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.edit_fixture(id, oid, |k| {
                                    if let FixtureKind::Strip { colors, .. } = k {
                                        *colors = StripColors::Gradient([0.1, 0.3, 1.0]);
                                    }
                                }, cx);
                            }),
                        ))
                        .children(nodes.iter().cloned().map(|(nid, name)| {
                            chip(format!("w-sc-node-{oid}-{nid}"), format!("from {name}"), which == format!("node {nid}")).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    // Across the middle of the picture, left to right.
                                    this.edit_fixture(id, oid, move |k| {
                                        if let FixtureKind::Strip { colors, .. } = k {
                                            *colors = StripColors::Node { node: nid, from: [0.0, 0.5], to: [1.0, 0.5] };
                                        }
                                    }, cx);
                                    this.graph_changed_sources();
                                }),
                            )
                        })),
                );
                match colors {
                    StripColors::Gradient(_) => {
                        d = d.child(scrub("end red", WField::EndColor(0), cx)).child(scrub("end green", WField::EndColor(1), cx)).child(scrub("end blue", WField::EndColor(2), cx));
                    }
                    StripColors::Node { .. } => {
                        d = d
                            .child(scrub("from u", WField::Line(0), cx))
                            .child(scrub("from v", WField::Line(1), cx))
                            .child(scrub("to u", WField::Line(2), cx))
                            .child(scrub("to v", WField::Line(3), cx));
                    }
                    StripColors::Solid => {}
                }
            }
            FixtureKind::Screen { source } => {
                let current = *source;
                d = d.child(div().flex().flex_wrap().gap_1().child(div().text_xs().text_color(rgb(colors::MUTED)).child("shows")).children(nodes.into_iter().map(|(nid, name)| {
                    chip(format!("w-scr-{oid}-{nid}"), name, current == Some(nid)).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.edit_fixture(id, oid, move |k| {
                                if let FixtureKind::Screen { source } = k {
                                    *source = Some(nid);
                                }
                            }, cx);
                            this.graph_changed_sources();
                        }),
                    )
                })));
            }
        }
        d
    }

    /// The world's outputs to real lights: blackout, adding one, and each one's settings.
    fn outputs_section(&self, id: NodeId, world: &World, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        use super::modulators_ui::chip;
        let blackout = self.world_ui.blackout;
        let mut d = div().px_2().flex().flex_col().gap_1().child(
            div()
                .flex()
                .flex_wrap()
                .gap_1()
                .child(
                    chip(format!("w-blackout-{id}"), if blackout { "BLACKOUT".into() } else { "blackout".into() }, blackout)
                        .when(blackout, |c| c.text_color(rgb(colors::PORT_OUT)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.world_ui.blackout = !this.world_ui.blackout;
                                this.push_scene();
                                cx.notify();
                            }),
                        ),
                )
                .children(Protocol::ALL.into_iter().map(|p| {
                    chip(format!("w-out-add-{id}-{}", p.label()), format!("+ {}", p.label()), false).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.checkpoint();
                            if let Some(w) = this.world_mut(id) {
                                let next = w.outputs.iter().map(|o| o.id + 1).max().unwrap_or(1);
                                w.outputs.push(LightOutput::new(next, p));
                            }
                            this.push_scene();
                            cx.notify();
                        }),
                    )
                })),
        );
        if world.outputs.is_empty() {
            d = d.child(div().text_xs().text_color(rgb(colors::MUTED)).child("Add an output, then patch LED strips to it (select a strip: sends to)."));
        }
        for out in &world.outputs {
            let oid = out.id;
            let editing = self.world_ui.addr_edit.as_ref().filter(|(n, o, _, _)| *n == id && *o == oid).map(|(_, _, input, _)| input.clone());
            let scrub = |label: &'static str, k: usize, cx: &mut Context<Self>| {
                let field = WField::Out(oid, k);
                let v = self.world_field(id, None, field);
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().w(px(70.)).text_xs().text_color(rgb(colors::MUTED)).child(label))
                    .child(
                        div()
                            .id(SharedString::from(format!("w-out-{id}-{oid}-{k}")))
                            .flex_1()
                            .px_1()
                            .rounded_sm()
                            .bg(rgb(colors::BG))
                            .cursor_ew_resize()
                            .font_family("Consolas")
                            .text_xs()
                            .text_color(rgb(colors::TEXT))
                            .child(format!("{v:.3}"))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.checkpoint();
                                    let start = this.world_field(id, None, field);
                                    this.drag = Some(Drag::WorldField { node: id, object: None, field, start_x: ev.position.x, start });
                                    cx.notify();
                                }),
                            ),
                    )
            };
            let (protocol, order, enabled, hdr) = (out.protocol, out.order, out.enabled, out.hdr);
            let mut row = div()
                .mt_1()
                .p_1()
                .rounded_md()
                .border_1()
                .border_color(rgb(colors::BORDER))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .child(div().text_sm().text_color(rgb(colors::TEXT)).child(out.name.clone()))
                        .child(div().flex_1())
                        .child(chip(format!("w-out-on-{id}-{oid}"), if enabled { "on".into() } else { "off".into() }, enabled).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.edit_output(id, oid, |o| o.enabled = !o.enabled, cx);
                            }),
                        ))
                        .child(chip(format!("w-out-del-{id}-{oid}"), "×".into(), false).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.checkpoint();
                                if let Some(w) = this.world_mut(id) {
                                    w.outputs.retain(|o| o.id != oid);
                                    for o in &mut w.objects {
                                        if let Kind::Fixture(f) = &mut o.kind {
                                            if f.patch.is_some_and(|p| p.output == oid) {
                                                f.patch = None;
                                            }
                                        }
                                    }
                                }
                                this.push_scene();
                                cx.notify();
                            }),
                        )),
                );
            row = match editing {
                Some(input) => row.child(Input::new(&input).xsmall()),
                None => row.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(div().w(px(70.)).text_xs().text_color(rgb(colors::MUTED)).child("address"))
                        .child(
                            chip(format!("w-out-addr-{id}-{oid}"), if out.address.is_empty() { "(multicast)".into() } else { out.address.clone() }, false)
                                .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("click to type ip:port").build(window, cx))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.begin_addr_edit(id, oid, window, cx);
                                    }),
                                ),
                        ),
                ),
            };
            row = row.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .child(chip(format!("w-out-order-{id}-{oid}"), format!("order {}", order.label()), false).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.edit_output(id, oid, |o| {
                                let i = ColorOrder::ALL.iter().position(|c| *c == o.order).unwrap_or(0);
                                o.order = ColorOrder::ALL[(i + 1) % ColorOrder::ALL.len()];
                            }, cx);
                        }),
                    ))
                    .when(protocol == Protocol::RawUdp, |d| {
                        d.child(chip(format!("w-out-hdr-{id}-{oid}"), "5-bit HDR".into(), hdr).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.edit_output(id, oid, |o| o.hdr = !o.hdr, cx);
                            }),
                        ))
                    }),
            );
            if matches!(protocol, Protocol::ArtNet | Protocol::Sacn) {
                row = row.child(scrub("universe", 0, cx));
            }
            row = row.child(scrub("gamma", 1, cx)).child(scrub("max", 2, cx)).child(scrub("delay ms", 3, cx));
            d = d.child(row);
        }
        d
    }

    fn edit_output(&mut self, node: NodeId, out: u32, f: impl FnOnce(&mut LightOutput), cx: &mut Context<Self>) {
        self.checkpoint();
        if let Some(o) = self.world_mut(node).and_then(|w| w.outputs.iter_mut().find(|o| o.id == out)) {
            f(o);
        }
        self.push_scene();
        cx.notify();
    }

    fn begin_addr_edit(&mut self, node: NodeId, out: u32, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.world(node).and_then(|w| w.outputs.iter().find(|o| o.id == out)).map(|o| o.address.clone()).unwrap_or_default();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(current).placeholder("ip:port"));
        let sub = cx.subscribe_in(&input, window, move |this, input, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                let text = input.read(cx).value().trim().to_string();
                this.world_ui.addr_edit = None;
                this.edit_output(node, out, |o| o.address = text, cx);
            }
        });
        input.update(cx, |i, cx| i.focus(window, cx));
        self.world_ui.addr_edit = Some((node, out, input, sub));
        cx.notify();
    }

    /// Which output a strip sends to, and its place there.
    fn patch_rows(&self, id: NodeId, oid: ObjectId, f: &Fixture, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        use super::modulators_ui::chip;
        let is_head = matches!(f.kind, FixtureKind::Beam { .. });
        let outputs: Vec<(u32, String, Protocol)> = self
            .world(id)
            .map(|w| w.outputs.iter().filter(|o| !is_head || matches!(o.protocol, Protocol::ArtNet | Protocol::Sacn)).map(|o| (o.id, o.name.clone(), o.protocol)).collect())
            .unwrap_or_default();
        let patch = f.patch;
        let types: Vec<world::FixtureType> = self.world(id).map(|w| w.fixture_types.clone()).unwrap_or_default();
        let set_patch = move |this: &mut Self, p: Option<world::Patch>, cx: &mut Context<Self>| {
            this.checkpoint();
            if let Some(Kind::Fixture(fx)) = this.world_mut(id).and_then(|w| w.object_mut(oid)).map(|o| &mut o.kind) {
                fx.patch = p;
            }
            this.push_scene();
            cx.notify();
        };
        let mut d = div().flex().flex_col().gap_1().child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1()
                .child(div().w(px(70.)).text_xs().text_color(rgb(colors::MUTED)).child("sends to"))
                .child(chip(format!("w-patch-none-{oid}"), "nothing".into(), patch.is_none()).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        set_patch(this, None, cx);
                    }),
                ))
                .children(outputs.iter().cloned().map(|(out, name, _)| {
                    chip(format!("w-patch-{oid}-{out}"), name, patch.is_some_and(|p| p.output == out)).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            let p = match patch {
                                Some(p) => world::Patch { output: out, ..p },
                                None if is_head => world::Patch { output: out, strip: 0, start: 1, reverse: false, head: Some(world::Head::default()) },
                                None => world::Patch { output: out, strip: 0, start: 0, reverse: false, head: None },
                            };
                            set_patch(this, Some(p), cx);
                        }),
                    )
                })),
        );
        if let Some(p) = patch {
            let protocol = outputs.iter().find(|o| o.0 == p.output).map(|o| o.2);
            let scrub = |label: &'static str, field: WField, cx: &mut Context<Self>| {
                let v = self.world_field(id, Some(oid), field);
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().w(px(70.)).text_xs().text_color(rgb(colors::MUTED)).child(label))
                    .child(
                        div()
                            .id(SharedString::from(format!("w-patch-{oid}-{field:?}")))
                            .flex_1()
                            .px_1()
                            .rounded_sm()
                            .bg(rgb(colors::BG))
                            .cursor_ew_resize()
                            .font_family("Consolas")
                            .text_xs()
                            .text_color(rgb(colors::TEXT))
                            .child(format!("{v:.0}"))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.checkpoint();
                                    let start = this.world_field(id, Some(oid), field);
                                    this.drag = Some(Drag::WorldField { node: id, object: Some(oid), field, start_x: ev.position.x, start });
                                    cx.notify();
                                }),
                            ),
                    )
            };
            if let Some(head) = p.head {
                d = d
                    .child(scrub("+ universe", WField::PatchStrip, cx))
                    .child(scrub("DMX address", WField::PatchStart, cx))
                    .child(div().flex().flex_wrap().gap_1().children(world::Profile::ALL.into_iter().map(|profile| {
                        chip(format!("w-prof-{oid}-{}", profile.label()), profile.label().into(), profile == head.profile).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                set_patch(this, Some(world::Patch { head: Some(world::Head { profile, ..head }), ..p }), cx);
                            }),
                        )
                    })).children(types.into_iter().map(|t| {
                        // A GDTF type: its channels, and its ranges.
                        let profile = world::Profile::Custom(t.id);
                        let label = format!("{} ({} ch)", t.name, t.channels.len());
                        chip(format!("w-prof-{oid}-t{}", t.id), label.into(), profile == head.profile).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                let h = world::Head { profile, pan_range: t.pan_range, tilt_range: t.tilt_range, zoom_range: t.zoom_range, ..head };
                                set_patch(this, Some(world::Patch { head: Some(h), ..p }), cx);
                            }),
                        )
                    })))
                    .child(scrub("home pan", WField::Head(0), cx))
                    .child(scrub("home tilt", WField::Head(1), cx))
                    .child(scrub("pan range", WField::Head(2), cx))
                    .child(scrub("tilt range", WField::Head(3), cx));
                return d;
            }
            match protocol {
                Some(Protocol::Ddp) => d = d.child(scrub("start pixel", WField::PatchStart, cx)),
                Some(Protocol::ArtNet | Protocol::Sacn) => d = d.child(scrub("+ universe", WField::PatchStrip, cx)),
                _ => d = d.child(scrub("strip id", WField::PatchStrip, cx)),
            }
            d = d.child(chip(format!("w-patch-rev-{oid}"), if p.reverse { "reversed".into() } else { "forward".into() }, p.reverse).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    set_patch(this, Some(world::Patch { reverse: !p.reverse, ..p }), cx);
                }),
            ));
        }
        d
    }

    /// Changes a fixture's kind-specific settings (undoable).
    fn edit_fixture(&mut self, node: NodeId, object: ObjectId, f: impl FnOnce(&mut FixtureKind), cx: &mut Context<Self>) {
        self.checkpoint();
        if let Some(Kind::Fixture(fx)) = self.world_mut(node).and_then(|w| w.object_mut(object)).map(|o| &mut o.kind) {
            f(&mut fx.kind);
        }
        self.push_scene();
        cx.notify();
    }

    /// A world's picture sources changed: the render order follows on the next scene push.
    fn graph_changed_sources(&mut self) {
        self.push_scene();
    }
}

/// A path key at the editor view's pose.
fn key_from(eye: &world::Eye) -> PathKey {
    let (y, p, r) = eye.rotation.to_euler(glam::EulerRot::YXZ);
    PathKey { position: eye.position.into(), rotation: [y.to_degrees(), p.to_degrees(), r.to_degrees()], fov: eye.fov }
}

/// Where a ray meets a plane (through `p`, facing `n`), if in front.
fn ray_plane(origin: Vec3, dir: Vec3, p: Vec3, n: Vec3) -> Option<Vec3> {
    let denom = dir.dot(n);
    if denom.abs() < 1e-5 {
        return None;
    }
    let t = (p - origin).dot(n) / denom;
    (t > 0.0).then(|| origin + dir * t)
}
