//! 3D worlds (ADR-83, phase W1): objects placed in a scene, seen through its active camera.
//!
//! A world belongs to a World node (`Node::world`). The renderer draws it from its active
//! camera into the node's picture, so everything downstream treats it like any other node.
//! Units are metres; Y is up; right-handed, so a camera with no rotation looks down -Z.
//! Rotations are in degrees: yaw about Y, then pitch about X, then roll about Z.
//!
//! Object properties can follow controls (`Binding`), so modulators, MIDI, audio, takes and
//! Live move things in the world the way they move anything else.

use std::sync::Arc;

use glam::{EulerRot, Mat4, Quat, Vec3};
use serde::{Deserialize, Serialize};

use crate::graph::ParamId;

pub type ObjectId = u32;

/// Lights a world can have; more are ignored (the first ones by list order count).
pub const MAX_LIGHTS: usize = 16;

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct World {
    pub objects: Vec<Object>,
    pub next_id: ObjectId,
    /// The camera the node's picture comes from (`None`: a default view of the origin).
    #[serde(default)]
    pub camera: Option<ObjectId>,
    /// Clear colour, linear RGB.
    pub background: [f32; 3],
    /// Light everywhere, linear RGB.
    pub ambient: [f32; 3],
    /// Properties that follow controls.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bindings: Vec<Binding>,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Object {
    pub id: ObjectId,
    pub name: String,
    pub transform: Transform,
    pub kind: Kind,
}

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Transform {
    pub position: [f32; 3],
    /// Degrees: yaw (about Y), pitch (about X), roll (about Z), applied in that order.
    pub rotation: [f32; 3],
    pub scale: [f32; 3],
}

impl Default for Transform {
    fn default() -> Self {
        Self { position: [0.0; 3], rotation: [0.0; 3], scale: [1.0; 3] }
    }
}

impl Transform {
    pub fn at(position: [f32; 3]) -> Self {
        Self { position, ..Default::default() }
    }

    pub fn rotation_quat(&self) -> Quat {
        let [y, p, r] = self.rotation.map(f32::to_radians);
        Quat::from_euler(EulerRot::YXZ, y, p, r)
    }

    /// Object to world: scale, then rotate, then move.
    pub fn matrix(&self) -> Mat4 {
        Mat4::from_scale_rotation_translation(Vec3::from(self.scale), self.rotation_quat(), Vec3::from(self.position))
    }

    /// Which way the object faces (its -Z), for cameras and lights.
    pub fn forward(&self) -> Vec3 {
        self.rotation_quat() * Vec3::NEG_Z
    }
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum Kind {
    Mesh(Mesh),
    Camera(Camera),
    Light(Light),
}

impl Kind {
    pub fn label(&self) -> &'static str {
        match self {
            Kind::Mesh(m) => m.shape.label(),
            Kind::Camera(_) => "camera",
            Kind::Light(l) => match l.kind {
                LightKind::Point => "point light",
                LightKind::Directional => "sun",
            },
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Shape {
    /// A 1 m cube centred on its origin.
    Box,
    /// 1 m square in XZ, facing up.
    Plane,
    /// 1 m across.
    Sphere,
    /// 1 m across and 1 m tall, centred.
    Cylinder,
}

impl Shape {
    pub const ALL: [Shape; 4] = [Shape::Box, Shape::Plane, Shape::Sphere, Shape::Cylinder];

    pub fn label(self) -> &'static str {
        match self {
            Shape::Box => "box",
            Shape::Plane => "plane",
            Shape::Sphere => "sphere",
            Shape::Cylinder => "cylinder",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Mesh {
    pub shape: Shape,
    /// Linear RGB.
    pub color: [f32; 3],
    /// Light of its own, times `color` (an LED panel, a lit screen).
    pub emissive: f32,
    /// 0 mirror-like highlights, 1 matte.
    pub roughness: f32,
}

impl Mesh {
    pub fn new(shape: Shape, color: [f32; 3]) -> Self {
        Self { shape, color, emissive: 0.0, roughness: 0.6 }
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Camera {
    /// Vertical field of view, degrees.
    pub fov: f32,
    pub near: f32,
    pub far: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self { fov: 50.0, near: 0.05, far: 500.0 }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum LightKind {
    /// From its position in every direction, fading out by `range`.
    Point,
    /// From far away along its facing direction, like the sun.
    Directional,
}

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Light {
    pub kind: LightKind,
    pub color: [f32; 3],
    pub intensity: f32,
    /// Metres (point lights).
    pub range: f32,
}

/// A property that can follow a control.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub enum Prop {
    X,
    Y,
    Z,
    Yaw,
    Pitch,
    Roll,
    /// All three axes at once.
    Scale,
    Red,
    Green,
    Blue,
    /// Emissive for meshes, intensity for lights.
    Brightness,
    /// Field of view for cameras.
    Fov,
}

impl Prop {
    pub fn label(self) -> &'static str {
        match self {
            Prop::X => "x",
            Prop::Y => "y",
            Prop::Z => "z",
            Prop::Yaw => "yaw",
            Prop::Pitch => "pitch",
            Prop::Roll => "roll",
            Prop::Scale => "scale",
            Prop::Red => "red",
            Prop::Green => "green",
            Prop::Blue => "blue",
            Prop::Brightness => "brightness",
            Prop::Fov => "fov",
        }
    }

    /// The properties an object of `kind` has.
    pub fn of(kind: &Kind) -> &'static [Prop] {
        use Prop::*;
        match kind {
            Kind::Mesh(_) => &[X, Y, Z, Yaw, Pitch, Roll, Scale, Red, Green, Blue, Brightness],
            Kind::Camera(_) => &[X, Y, Z, Yaw, Pitch, Roll, Fov],
            Kind::Light(_) => &[X, Y, Z, Yaw, Pitch, Red, Green, Blue, Brightness],
        }
    }

    /// A sensible control range for the property.
    pub fn range(self) -> (f32, f32) {
        match self {
            Prop::X | Prop::Y | Prop::Z => (-10.0, 10.0),
            Prop::Yaw | Prop::Roll => (-180.0, 180.0),
            Prop::Pitch => (-90.0, 90.0),
            Prop::Scale => (0.0, 4.0),
            Prop::Red | Prop::Green | Prop::Blue => (0.0, 1.0),
            Prop::Brightness => (0.0, 10.0),
            Prop::Fov => (10.0, 120.0),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Binding {
    pub object: ObjectId,
    pub prop: Prop,
    pub param: ParamId,
}

impl Object {
    pub fn get(&self, prop: Prop) -> f32 {
        let t = &self.transform;
        match prop {
            Prop::X => t.position[0],
            Prop::Y => t.position[1],
            Prop::Z => t.position[2],
            Prop::Yaw => t.rotation[0],
            Prop::Pitch => t.rotation[1],
            Prop::Roll => t.rotation[2],
            Prop::Scale => t.scale[0],
            Prop::Red | Prop::Green | Prop::Blue => {
                let c = match &self.kind {
                    Kind::Mesh(m) => m.color,
                    Kind::Light(l) => l.color,
                    Kind::Camera(_) => [0.0; 3],
                };
                c[prop as usize - Prop::Red as usize]
            }
            Prop::Brightness => match &self.kind {
                Kind::Mesh(m) => m.emissive,
                Kind::Light(l) => l.intensity,
                Kind::Camera(_) => 0.0,
            },
            Prop::Fov => match &self.kind {
                Kind::Camera(c) => c.fov,
                _ => 0.0,
            },
        }
    }

    pub fn set(&mut self, prop: Prop, v: f32) {
        let t = &mut self.transform;
        match prop {
            Prop::X => t.position[0] = v,
            Prop::Y => t.position[1] = v,
            Prop::Z => t.position[2] = v,
            Prop::Yaw => t.rotation[0] = v,
            Prop::Pitch => t.rotation[1] = v,
            Prop::Roll => t.rotation[2] = v,
            Prop::Scale => t.scale = [v; 3],
            Prop::Red | Prop::Green | Prop::Blue => {
                let i = prop as usize - Prop::Red as usize;
                match &mut self.kind {
                    Kind::Mesh(m) => m.color[i] = v,
                    Kind::Light(l) => l.color[i] = v,
                    Kind::Camera(_) => {}
                }
            }
            Prop::Brightness => match &mut self.kind {
                Kind::Mesh(m) => m.emissive = v.max(0.0),
                Kind::Light(l) => l.intensity = v.max(0.0),
                Kind::Camera(_) => {}
            },
            Prop::Fov => {
                if let Kind::Camera(c) = &mut self.kind {
                    c.fov = v.clamp(1.0, 170.0);
                }
            }
        }
    }
}

/// Where a view is seen from: a camera object, or the editor's orbit camera.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Eye {
    pub position: Vec3,
    pub rotation: Quat,
    pub fov: f32,
    pub near: f32,
    pub far: f32,
}

impl Eye {
    pub fn view(&self) -> Mat4 {
        Mat4::from_rotation_translation(self.rotation, self.position).inverse()
    }

    pub fn projection(&self, aspect: f32) -> Mat4 {
        Mat4::perspective_rh(self.fov.to_radians(), aspect.max(1e-3), self.near, self.far)
    }

    /// World to clip space (wgpu: depth 0..1).
    pub fn view_proj(&self, aspect: f32) -> Mat4 {
        self.projection(aspect) * self.view()
    }

    /// Where `p` lands in a `w` x `h` view, in pixels from the top left, or `None` behind the
    /// eye.
    pub fn project(&self, p: Vec3, w: f32, h: f32) -> Option<[f32; 2]> {
        let c = self.view_proj(w / h.max(1.0)) * p.extend(1.0);
        if c.w <= 1e-4 {
            return None;
        }
        let n = c.truncate() / c.w;
        Some([(n.x * 0.5 + 0.5) * w, (0.5 - n.y * 0.5) * h])
    }

    /// The ray through pixel (x, y) of a `w` x `h` view: origin and direction.
    pub fn ray(&self, x: f32, y: f32, w: f32, h: f32) -> (Vec3, Vec3) {
        let ndc = Vec3::new(x / w.max(1.0) * 2.0 - 1.0, 1.0 - y / h.max(1.0) * 2.0, 1.0);
        let inv = self.view_proj(w / h.max(1.0)).inverse();
        let far = inv.project_point3(ndc);
        (self.position, (far - self.position).normalize_or_zero())
    }
}

/// The editor's camera: orbiting a point.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Orbit {
    pub target: Vec3,
    /// Degrees.
    pub yaw: f32,
    pub pitch: f32,
    pub distance: f32,
}

impl Default for Orbit {
    fn default() -> Self {
        Self { target: Vec3::new(0.0, 1.0, 0.0), yaw: 30.0, pitch: -25.0, distance: 14.0 }
    }
}

impl Orbit {
    pub fn eye(&self) -> Eye {
        let rotation = Quat::from_euler(EulerRot::YXZ, self.yaw.to_radians(), self.pitch.to_radians(), 0.0);
        let position = self.target - rotation * Vec3::NEG_Z * self.distance;
        Eye { position, rotation, fov: 50.0, near: 0.05, far: 1000.0 }
    }

    /// Moves the target across the view by a drag of (dx, dy) pixels in a view `h` tall.
    pub fn pan(&mut self, dx: f32, dy: f32, h: f32) {
        let eye = self.eye();
        let per_px = 2.0 * self.distance * (eye.fov.to_radians() * 0.5).tan() / h.max(1.0);
        let right = eye.rotation * Vec3::X;
        let up = eye.rotation * Vec3::Y;
        self.target += (-right * dx + up * dy) * per_px;
    }
}

impl World {
    pub fn object(&self, id: ObjectId) -> Option<&Object> {
        self.objects.iter().find(|o| o.id == id)
    }

    pub fn object_mut(&mut self, id: ObjectId) -> Option<&mut Object> {
        self.objects.iter_mut().find(|o| o.id == id)
    }

    /// Adds an object with a unique name built from `base`; returns its id.
    pub fn add(&mut self, base: &str, transform: Transform, kind: Kind) -> ObjectId {
        let id = self.next_id.max(1);
        self.next_id = id + 1;
        let name = (1..).map(|i| format!("{base}{i}")).find(|n| self.objects.iter().all(|o| &o.name != n)).unwrap();
        self.objects.push(Object { id, name, transform, kind });
        id
    }

    pub fn remove(&mut self, id: ObjectId) {
        self.objects.retain(|o| o.id != id);
        self.bindings.retain(|b| b.object != id);
        if self.camera == Some(id) {
            self.camera = self.objects.iter().find(|o| matches!(o.kind, Kind::Camera(_))).map(|o| o.id);
        }
    }

    pub fn cameras(&self) -> impl Iterator<Item = &Object> {
        self.objects.iter().filter(|o| matches!(o.kind, Kind::Camera(_)))
    }

    /// The eye of the active camera (or a default view of the origin).
    pub fn eye(&self) -> Eye {
        match self.camera.and_then(|id| self.object(id)) {
            Some(Object { transform, kind: Kind::Camera(c), .. }) => Eye {
                position: Vec3::from(transform.position),
                rotation: transform.rotation_quat(),
                fov: c.fov,
                near: c.near,
                far: c.far,
            },
            _ => Orbit::default().eye(),
        }
    }

    /// The nearest object whose bounds the ray hits, with the distance along it. Lights and
    /// cameras count as small spheres so they can be picked too.
    pub fn pick(&self, origin: Vec3, dir: Vec3) -> Option<(ObjectId, f32)> {
        let mut best: Option<(ObjectId, f32)> = None;
        for o in &self.objects {
            let hit = match &o.kind {
                Kind::Mesh(m) => {
                    // The ray in the object's own space, against its unit shape's box.
                    let inv = o.transform.matrix().inverse();
                    let lo = inv.transform_point3(origin);
                    let ld = inv.transform_vector3(dir);
                    let half = match m.shape {
                        Shape::Plane => Vec3::new(0.5, 0.02, 0.5),
                        _ => Vec3::splat(0.5),
                    };
                    ray_box(lo, ld, -half, half).map(|t| {
                        // Back to a world distance.
                        (o.transform.matrix().transform_point3(lo + ld * t) - origin).length()
                    })
                }
                _ => ray_sphere(origin, dir, Vec3::from(o.transform.position), 0.35),
            };
            if let Some(t) = hit {
                if best.is_none_or(|(_, b)| t < b) {
                    best = Some((o.id, t));
                }
            }
        }
        best
    }

    /// A small stage to start from: floor, back wall, risers, a few lights and two cameras.
    pub fn starter() -> World {
        let mut w = World { objects: Vec::new(), next_id: 1, camera: None, background: [0.01, 0.01, 0.015], ambient: [0.03, 0.03, 0.04], bindings: Vec::new() };
        let mut floor = Transform::at([0.0, 0.0, 0.0]);
        floor.scale = [16.0, 1.0, 12.0];
        w.add("floor", floor, Kind::Mesh(Mesh { roughness: 0.9, ..Mesh::new(Shape::Plane, [0.08, 0.08, 0.09]) }));
        let mut wall = Transform::at([0.0, 3.0, -5.0]);
        wall.scale = [16.0, 6.0, 0.2];
        w.add("wall", wall, Kind::Mesh(Mesh::new(Shape::Box, [0.05, 0.05, 0.06])));
        let mut stage = Transform::at([0.0, 0.3, -2.0]);
        stage.scale = [8.0, 0.6, 4.0];
        w.add("stage", stage, Kind::Mesh(Mesh::new(Shape::Box, [0.12, 0.12, 0.13])));
        // An LED wall behind the stage and two pillars.
        let mut led = Transform::at([0.0, 3.2, -4.85]);
        led.scale = [6.0, 3.0, 0.05];
        w.add("led wall", led, Kind::Mesh(Mesh { emissive: 1.5, ..Mesh::new(Shape::Box, [0.2, 0.3, 1.0]) }));
        for x in [-4.5f32, 4.5] {
            let mut pillar = Transform::at([x, 2.5, -3.5]);
            pillar.scale = [0.4, 5.0, 0.4];
            w.add("pillar", pillar, Kind::Mesh(Mesh::new(Shape::Cylinder, [0.3, 0.3, 0.32])));
        }
        w.add("ball", Transform { position: [0.0, 1.35, -1.5], scale: [0.9; 3], ..Default::default() }, Kind::Mesh(Mesh { roughness: 0.2, ..Mesh::new(Shape::Sphere, [0.8, 0.8, 0.85]) }));
        for (x, c) in [(-3.0f32, [1.0, 0.2, 0.6]), (3.0, [0.2, 0.6, 1.0])] {
            w.add("light", Transform::at([x, 4.0, 0.0]), Kind::Light(Light { kind: LightKind::Point, color: c, intensity: 40.0, range: 14.0 }));
        }
        // A warm front wash over the audience.
        w.add("wash", Transform::at([0.0, 5.0, 5.0]), Kind::Light(Light { kind: LightKind::Point, color: [1.0, 0.85, 0.7], intensity: 30.0, range: 16.0 }));
        let mut sun = Transform::default();
        sun.rotation = [30.0, -50.0, 0.0];
        w.add("moon", sun, Kind::Light(Light { kind: LightKind::Directional, color: [0.5, 0.55, 0.7], intensity: 0.25, range: 0.0 }));
        let front = Transform { position: [0.0, 1.7, 9.0], rotation: [0.0, -5.0, 0.0], ..Default::default() };
        let cam = w.add("camera", front, Kind::Camera(Camera::default()));
        let side = Transform { position: [7.0, 3.0, 5.0], rotation: [50.0, -15.0, 0.0], ..Default::default() };
        w.add("camera", side, Kind::Camera(Camera::default()));
        w.camera = Some(cam);
        w
    }

    pub fn empty() -> World {
        let mut w = World { objects: Vec::new(), next_id: 1, camera: None, background: [0.02, 0.02, 0.025], ambient: [0.15, 0.15, 0.17], bindings: Vec::new() };
        let cam = w.add("camera", Transform { position: [0.0, 1.6, 6.0], ..Default::default() }, Kind::Camera(Camera::default()));
        w.camera = Some(cam);
        w
    }
}

fn ray_box(o: Vec3, d: Vec3, lo: Vec3, hi: Vec3) -> Option<f32> {
    let inv = d.recip();
    let (t1, t2) = ((lo - o) * inv, (hi - o) * inv);
    let (tmin, tmax) = (t1.min(t2).max_element(), t1.max(t2).min_element());
    (tmax >= tmin.max(0.0)).then_some(tmin.max(0.0))
}

fn ray_sphere(o: Vec3, d: Vec3, c: Vec3, r: f32) -> Option<f32> {
    let oc = o - c;
    let b = oc.dot(d);
    let disc = b * b - (oc.length_squared() - r * r);
    if disc < 0.0 {
        return None;
    }
    let t = -b - disc.sqrt();
    (t >= 0.0).then_some(t)
}

/// What the renderer gets for a World node: the world with its bindings by control name.
#[derive(Clone, Debug)]
pub struct WorldDesc {
    pub world: Arc<World>,
    /// (object, property, control name).
    pub bound: Arc<[(ObjectId, Prop, String)]>,
}

impl WorldDesc {
    /// The world as this frame's control values set it.
    pub fn resolve(&self, values: &std::collections::HashMap<String, [f32; 2]>) -> World {
        if self.bound.is_empty() {
            return (*self.world).clone();
        }
        let mut w = (*self.world).clone();
        for (object, prop, name) in self.bound.iter() {
            if let (Some(v), Some(o)) = (values.get(name), w.object_mut(*object)) {
                o.set(*prop, v[0]);
            }
        }
        w
    }
}

/// The shader a World node carries in place of its own (the renderer draws the world instead).
pub const NODE_SOURCE: &str = "// A 3D world: select the node to edit it; the picture is drawn from its active camera.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    fragColor = vec4(0.0, 0.0, 0.0, 1.0);
}
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cameras_look_down_minus_z_and_project_what_they_face() {
        let w = World::starter();
        let eye = w.eye();
        // The front camera at z = 9 faces the stage: the ball is in view, in the middle third.
        let ball = w.objects.iter().find(|o| o.name == "ball1").unwrap();
        let p = eye.project(Vec3::from(ball.transform.position), 1920.0, 1080.0).unwrap();
        assert!((640.0..1280.0).contains(&p[0]) && (300.0..800.0).contains(&p[1]), "{p:?}");
        // Behind it: nothing.
        assert!(eye.project(Vec3::new(0.0, 1.7, 20.0), 1920.0, 1080.0).is_none());
    }

    #[test]
    fn picking_finds_the_nearest_object_under_the_pointer() {
        let w = World::starter();
        let eye = w.eye();
        let ball = w.objects.iter().find(|o| o.name == "ball1").unwrap();
        let at = eye.project(Vec3::from(ball.transform.position), 1920.0, 1080.0).unwrap();
        let (o, d) = eye.ray(at[0], at[1], 1920.0, 1080.0);
        assert_eq!(w.pick(o, d).map(|h| h.0), Some(ball.id));
        // Straight up: nothing there.
        assert_eq!(w.pick(Vec3::new(0.0, 10.0, 8.0), Vec3::Y), None);
    }

    #[test]
    fn bindings_set_properties_from_controls() {
        let mut w = World::starter();
        let ball = w.objects.iter().find(|o| o.name == "ball1").unwrap().id;
        w.bindings.push(Binding { object: ball, prop: Prop::Y, param: 7 });
        let desc = WorldDesc { world: Arc::new(w.clone()), bound: vec![(ball, Prop::Y, "h".to_string())].into() };
        let r = desc.resolve(&std::collections::HashMap::from([("h".to_string(), [3.5, 0.0])]));
        assert_eq!(r.object(ball).unwrap().transform.position[1], 3.5);
        // Removing the object drops its bindings.
        w.remove(ball);
        assert!(w.bindings.is_empty());
    }

    #[test]
    fn orbit_pan_moves_the_target_sideways() {
        let mut o = Orbit { yaw: 0.0, pitch: 0.0, ..Default::default() };
        let before = o.target;
        o.pan(-100.0, 0.0, 1000.0);
        // Looking down -Z, dragging left moves the target to +X (the view follows the hand).
        assert!(o.target.x > before.x && (o.target.y - before.y).abs() < 1e-5);
    }
}
