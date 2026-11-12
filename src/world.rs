//! 3D worlds (ADR-83, phase W1): objects placed in a scene, seen through its active camera.
//!
//! A world belongs to a World node (`Node::world`). The renderer draws it from its active
//! camera into the node's picture, so everything downstream treats it like any other node.
//! Units are metres; Y is up; right-handed, so a camera with no rotation looks down -Z.
//! Rotations are in degrees: yaw about Y, then pitch about X, then roll about Z.
//!
//! Object properties can follow controls (`Binding`), so modulators, MIDI, audio, takes and
//! Live move things in the world the way they move anything else.
//!
//! Camera paths (W2): a `Path` object is a spline through key poses. A camera rides one, timed
//! by bars of the transport's beat or by its `Along` property (0..1, which can be a control).
//! The active camera can be a control too (`Prop::Camera`), so takes, scenes and MIDI cut
//! between cameras.
//!
//! Stage light (W3): fixtures (beam heads, lasers, LED strips and screens) and groups of
//! them. A fixture faces along its -Z like a camera, so its pan is the yaw and its tilt the
//! pitch. Beams and lasers show in the world's haze (`World::haze`); strips and screens can
//! take their colours from any node's picture.
//!
//! Smoke (W4): an `Air` volume holds simulated smoke, fed by `Emitter`s (fog machines, hazers,
//! fans). The renderer runs the simulation on the GPU, stepped from the transport, and beams
//! and lasers show it on top of the even haze.

use std::sync::Arc;

use glam::{EulerRot, Mat4, Quat, Vec3};
use serde::{Deserialize, Serialize};

use crate::graph::ParamId;

pub type ObjectId = u32;

/// A node in the graph (an LED strip or screen's picture comes from one).
pub type NodeRef = crate::graph::NodeId;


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
    /// Haze in the air, 0..1: how much beams and lasers show.
    #[serde(default)]
    pub haze: f32,
    /// Ways out to real lights (L1).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<LightOutput>,
    /// Fixture types read from GDTF files (heads with `Profile::Custom` refer to them).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fixture_types: Vec<FixtureType>,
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
    Path(Path),
    Fixture(Fixture),
    Group(Group),
    /// The box smoke lives in: centred on its position, its size its scale (metres).
    Air(Air),
    Emitter(Emitter),
}

/// Simulated air (one per world; the first counts).
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Air {
    /// Seconds for smoke to fade to a third.
    pub lifetime: f32,
    /// How fast smoke sinks (negative) or rises, metres per second.
    pub rise: f32,
    /// How much the smoke itself shows in the room's light (beyond the beams), 0..1.
    #[serde(default = "default_glow")]
    pub glow: f32,
    /// How much the smoke curls (vorticity confinement), 0 smooth .. 2 very turbulent.
    #[serde(default = "default_swirl")]
    pub swirl: f32,
}

fn default_glow() -> f32 {
    0.3
}

fn default_swirl() -> f32 {
    0.4
}

impl Default for Air {
    fn default() -> Self {
        Self { lifetime: 30.0, rise: -0.05, glow: default_glow(), swirl: default_swirl() }
    }
}

/// Something that puts smoke or wind into the air, along its facing (-Z).
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Emitter {
    pub kind: EmitterKind,
    /// 0 off .. 1 full (a fog machine's button, a fan's speed).
    pub output: f32,
    /// How fast it blows, metres per second.
    pub speed: f32,
    /// The radius of what it puts out, metres.
    pub size: f32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum EmitterKind {
    /// A jet of thick smoke.
    Fog,
    /// A slow, even fill of fine haze.
    Hazer,
    /// Wind, no smoke.
    Fan,
}

impl EmitterKind {
    pub const ALL: [EmitterKind; 3] = [EmitterKind::Fog, EmitterKind::Hazer, EmitterKind::Fan];

    pub fn label(self) -> &'static str {
        match self {
            EmitterKind::Fog => "fog machine",
            EmitterKind::Hazer => "hazer",
            EmitterKind::Fan => "fan",
        }
    }
}

impl Emitter {
    pub fn new(kind: EmitterKind) -> Self {
        match kind {
            EmitterKind::Fog => Self { kind, output: 0.6, speed: 4.0, size: 0.25 },
            EmitterKind::Hazer => Self { kind, output: 0.5, speed: 0.6, size: 0.6 },
            EmitterKind::Fan => Self { kind, output: 0.5, speed: 3.0, size: 0.5 },
        }
    }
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
            Kind::Path(_) => "path",
            Kind::Fixture(f) => match f.kind {
                FixtureKind::Beam { zoom, .. } if zoom >= 30.0 => "wash",
                FixtureKind::Beam { .. } => "beam",
                FixtureKind::Laser { .. } => "laser",
                FixtureKind::Strip { .. } => "LED strip",
                FixtureKind::Screen { .. } => "LED screen",
            },
            Kind::Group(_) => "group",
            Kind::Air(_) => "air",
            Kind::Emitter(e) => e.kind.label(),
        }
    }
}

/// A stage fixture.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Fixture {
    pub kind: FixtureKind,
    /// Linear RGB (a strip's first colour).
    pub color: [f32; 3],
    /// 0..1 (more for very bright).
    pub dimmer: f32,
    /// Flashes per second, 0 = steady.
    #[serde(default)]
    pub strobe: f32,
    /// Where the real fixture is reached (L1); `None`: drawn only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<Patch>,
    /// A beam's gobo: the pattern cut into its light, in the haze and where it lands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gobo: Option<Gobo>,
}

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Gobo {
    pub pattern: GoboPattern,
    /// Turns per bar; negative the other way.
    #[serde(default)]
    pub spin: f32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum GoboPattern {
    Dots,
    Breakup,
    Lines,
    Star,
    Ring,
    /// A node's picture, by its brightness (up to four node gobos per world).
    Node(NodeRef),
}

impl GoboPattern {
    pub const BUILT_IN: [GoboPattern; 5] = [GoboPattern::Dots, GoboPattern::Breakup, GoboPattern::Lines, GoboPattern::Star, GoboPattern::Ring];

    pub fn label(self) -> &'static str {
        match self {
            GoboPattern::Dots => "dots",
            GoboPattern::Breakup => "breakup",
            GoboPattern::Lines => "lines",
            GoboPattern::Star => "star",
            GoboPattern::Ring => "ring",
            GoboPattern::Node(_) => "node",
        }
    }

    /// The shader's number for a built-in pattern (node gobos are 6 and up, by layer).
    pub fn code(self) -> f32 {
        match self {
            GoboPattern::Dots => 1.0,
            GoboPattern::Breakup => 2.0,
            GoboPattern::Lines => 3.0,
            GoboPattern::Star => 4.0,
            GoboPattern::Ring => 5.0,
            GoboPattern::Node(_) => 0.0,
        }
    }
}

/// Where a real fixture is reached: an output, and its place on it.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Patch {
    /// `LightOutput::id`.
    pub output: u32,
    /// Raw UDP: the strip id in each packet. Art-Net and sACN: the universe after the output's
    /// first one. DDP: unused.
    pub strip: u8,
    /// DDP: the first pixel on the device.
    #[serde(default)]
    pub start: u32,
    /// Send the pixels last to first (a strip wired from the other end).
    #[serde(default)]
    pub reverse: bool,
    /// Beam, wash and par heads on Art-Net or sACN: their DMX layout. `start` is then the DMX
    /// address (1..512) and `strip` the universe after the output's first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<Head>,
}

/// A head's DMX channels and how its movement maps onto them.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Head {
    pub profile: Profile,
    /// The yaw and pitch the head points at with pan and tilt in the middle of their range.
    pub home_pan: f32,
    pub home_tilt: f32,
    /// Degrees the full pan and tilt range covers.
    pub pan_range: f32,
    pub tilt_range: f32,
    /// The beam angles (degrees) at zoom 0 and 255.
    pub zoom_range: [f32; 2],
}

impl Default for Head {
    fn default() -> Self {
        Self { profile: Profile::MovingHead16, home_pan: 0.0, home_tilt: -90.0, pan_range: 540.0, tilt_range: 270.0, zoom_range: [4.0, 40.0] }
    }
}

/// Common DMX layouts.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Profile {
    /// Pan, pan fine, tilt, tilt fine, dimmer, strobe, red, green, blue, white, zoom.
    MovingHead16,
    /// Pan, tilt, dimmer, strobe, red, green, blue, white, zoom.
    MovingHead8,
    /// Red, green, blue, white.
    RgbwPar,
    /// Dimmer, red, green, blue, strobe.
    RgbPar,
    /// One channel: brightness.
    Dimmer,
    /// A fixture type from a GDTF file (`World::fixture_types`, by id).
    Custom(u32),
}

/// A fixture type from GDTF: one DMX mode's channels and what the head can do.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct FixtureType {
    pub id: u32,
    /// "Fixture · mode".
    pub name: String,
    pub mode: String,
    /// In address order from the head's start address.
    pub channels: Vec<DmxChannel>,
    pub pan_range: f32,
    pub tilt_range: f32,
    pub zoom_range: [f32; 2],
    pub beam_angle: f32,
}

/// A channel of a fixture type: what it does, and what it sends when nothing sets it.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct DmxChannel {
    pub channel: Channel,
    pub default: u8,
}

/// One DMX channel's meaning.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Channel {
    Pan,
    PanFine,
    Tilt,
    TiltFine,
    Dimmer,
    Strobe,
    Red,
    Green,
    Blue,
    White,
    Zoom,
    /// The low byte of a 16-bit dimmer.
    DimmerFine,
    /// Subtractive colour (CMY mixing): how much of red, green, blue is taken out.
    Cyan,
    Magenta,
    Yellow,
    /// Something a world head doesn't drive (a gobo wheel, a prism): held at its default.
    Fixed,
}

impl Profile {
    pub const ALL: [Profile; 5] = [Profile::MovingHead16, Profile::MovingHead8, Profile::RgbwPar, Profile::RgbPar, Profile::Dimmer];

    pub fn label(self) -> &'static str {
        match self {
            Profile::MovingHead16 => "moving head 16-bit (11 ch)",
            Profile::MovingHead8 => "moving head 8-bit (9 ch)",
            Profile::RgbwPar => "RGBW par (4 ch)",
            Profile::RgbPar => "RGB par (5 ch)",
            Profile::Dimmer => "dimmer (1 ch)",
            Profile::Custom(_) => "GDTF",
        }
    }

    pub fn channels(self) -> &'static [Channel] {
        use Channel::*;
        match self {
            Profile::MovingHead16 => &[Pan, PanFine, Tilt, TiltFine, Dimmer, Strobe, Red, Green, Blue, White, Zoom],
            Profile::MovingHead8 => &[Pan, Tilt, Dimmer, Strobe, Red, Green, Blue, White, Zoom],
            Profile::RgbwPar => &[Red, Green, Blue, White],
            Profile::RgbPar => &[Dimmer, Red, Green, Blue, Strobe],
            Profile::Dimmer => &[Dimmer],
            Profile::Custom(_) => &[],
        }
    }

    /// The channels, with their defaults (a custom profile's from its fixture type).
    pub fn dmx_channels(self, types: &[FixtureType]) -> Vec<DmxChannel> {
        match self {
            Profile::Custom(id) => types.iter().find(|t| t.id == id).map(|t| t.channels.clone()).unwrap_or_default(),
            p => p.channels().iter().map(|c| DmxChannel { channel: *c, default: 0 }).collect(),
        }
    }
}

impl Head {
    /// The channel values for a head pointing at `yaw`, `pitch`, with `fixture`'s settings.
    pub fn dmx(&self, yaw: f32, pitch: f32, fixture: &Fixture, limit: f32, types: &[FixtureType]) -> Vec<u8> {
        let channels = self.profile.dmx_channels(types);
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        // Pan and tilt as 0..1 of their range, centred on home; yaw wrapped near home.
        let rel_yaw = (yaw - self.home_pan + 180.0).rem_euclid(360.0) - 180.0;
        let pan = (rel_yaw / self.pan_range.max(1.0) + 0.5).clamp(0.0, 1.0);
        let tilt = ((pitch - self.home_tilt) / self.tilt_range.max(1.0) + 0.5).clamp(0.0, 1.0);
        let (pan16, tilt16) = ((pan * 65535.0).round() as u16, (tilt * 65535.0).round() as u16);
        let has_dimmer = channels.iter().any(|c| c.channel == Channel::Dimmer);
        let has_white = channels.iter().any(|c| c.channel == Channel::White);
        // Without a dimmer channel the colour carries the brightness.
        let level = (fixture.dimmer * limit).clamp(0.0, 1.0);
        let mut rgb = fixture.color.map(|c| c.clamp(0.0, 1.0) * if has_dimmer { 1.0 } else { level });
        let white = if has_white { rgb[0].min(rgb[1]).min(rgb[2]) } else { 0.0 };
        for c in &mut rgb {
            *c -= white;
        }
        let zoom = match fixture.kind {
            FixtureKind::Beam { zoom, .. } => (zoom - self.zoom_range[0]) / (self.zoom_range[1] - self.zoom_range[0]).max(0.1),
            _ => 0.0,
        };
        let level16 = (level * 65535.0).round() as u16;
        channels
            .iter()
            .map(|c| match c.channel {
                Channel::Pan => (pan16 >> 8) as u8,
                Channel::PanFine => pan16 as u8,
                Channel::Tilt => (tilt16 >> 8) as u8,
                Channel::TiltFine => tilt16 as u8,
                Channel::Dimmer => (level16 >> 8) as u8,
                Channel::DimmerFine => level16 as u8,
                // Steady: its default (open); flashing, faster up to 255 at 20 a second.
                Channel::Strobe if fixture.strobe <= 0.0 => c.default,
                Channel::Strobe => byte(fixture.strobe / 20.0),
                Channel::Cyan => byte(1.0 - rgb[0] - white),
                Channel::Magenta => byte(1.0 - rgb[1] - white),
                Channel::Yellow => byte(1.0 - rgb[2] - white),
                Channel::Fixed => c.default,
                Channel::Red => byte(rgb[0]),
                Channel::Green => byte(rgb[1]),
                Channel::Blue => byte(rgb[2]),
                Channel::White => byte(white),
                Channel::Zoom => byte(zoom),
            })
            .collect()
    }
}

/// A way out to real lights.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct LightOutput {
    pub id: u32,
    pub name: String,
    pub protocol: Protocol,
    /// `ip:port` (raw UDP, DDP, Art-Net; sACN: an IP for unicast, empty for multicast).
    pub address: String,
    /// Art-Net and sACN: the first universe.
    #[serde(default)]
    pub universe: u16,
    pub order: ColorOrder,
    /// Applied to each colour (1: linear, as drawn).
    pub gamma: f32,
    /// The most any channel gets, 0..1 (a power cap for home-built strips).
    pub limit: f32,
    /// Held back this long, to line up with the sound and the screen.
    pub delay_ms: f32,
    pub enabled: bool,
    /// Raw UDP (SK9822/APA102): use the 5-bit brightness for dim pixels so fades stay smooth;
    /// otherwise it's always 31.
    #[serde(default)]
    pub hdr: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Protocol {
    /// The user's SK9822 firmware: per strip, [strip id][pixels, 2 bytes big-endian], then per
    /// pixel [brightness 0..31][3 colour bytes].
    RawUdp,
    ArtNet,
    Sacn,
    Ddp,
}

impl Protocol {
    pub const ALL: [Protocol; 4] = [Protocol::RawUdp, Protocol::ArtNet, Protocol::Sacn, Protocol::Ddp];

    pub fn label(self) -> &'static str {
        match self {
            Protocol::RawUdp => "raw UDP",
            Protocol::ArtNet => "Art-Net",
            Protocol::Sacn => "sACN",
            Protocol::Ddp => "DDP",
        }
    }

    /// The usual address for a new output.
    pub fn default_address(self) -> &'static str {
        match self {
            Protocol::RawUdp => "192.168.1.50:7777",
            Protocol::ArtNet => "255.255.255.255:6454",
            Protocol::Sacn => "",
            Protocol::Ddp => "192.168.1.50:4048",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum ColorOrder {
    Rgb,
    Rbg,
    Grb,
    Gbr,
    Brg,
    Bgr,
}

impl ColorOrder {
    pub const ALL: [ColorOrder; 6] = [ColorOrder::Rgb, ColorOrder::Rbg, ColorOrder::Grb, ColorOrder::Gbr, ColorOrder::Brg, ColorOrder::Bgr];

    pub fn label(self) -> &'static str {
        match self {
            ColorOrder::Rgb => "RGB",
            ColorOrder::Rbg => "RBG",
            ColorOrder::Grb => "GRB",
            ColorOrder::Gbr => "GBR",
            ColorOrder::Brg => "BRG",
            ColorOrder::Bgr => "BGR",
        }
    }

    /// Which of r, g, b goes first, second, third.
    pub fn indices(self) -> [usize; 3] {
        match self {
            ColorOrder::Rgb => [0, 1, 2],
            ColorOrder::Rbg => [0, 2, 1],
            ColorOrder::Grb => [1, 0, 2],
            ColorOrder::Gbr => [1, 2, 0],
            ColorOrder::Brg => [2, 0, 1],
            ColorOrder::Bgr => [2, 1, 0],
        }
    }
}

impl LightOutput {
    pub fn new(id: u32, protocol: Protocol) -> Self {
        Self {
            id,
            name: format!("{} {id}", protocol.label()),
            protocol,
            address: protocol.default_address().to_string(),
            universe: if protocol == Protocol::Sacn { 1 } else { 0 },
            // SK9822 strips are wired blue, green, red.
            order: if protocol == Protocol::RawUdp { ColorOrder::Bgr } else { ColorOrder::Rgb },
            gamma: 1.0,
            limit: 0.6,
            delay_ms: 0.0,
            enabled: true,
            hdr: protocol == Protocol::RawUdp,
        }
    }
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum FixtureKind {
    /// A moving head, spot, par or wash: a cone of light along its facing.
    Beam {
        /// Full beam angle, degrees (narrow beams under 10, washes 30 and up).
        zoom: f32,
        /// 0 a hard edge, 1 soft.
        softness: f32,
    },
    /// A laser projector scanning `beams` lines in a pattern.
    Laser {
        pattern: LaserPattern,
        beams: u32,
        /// How far the pattern opens, degrees.
        spread: f32,
        /// Turns (or sweeps) per bar; negative goes the other way.
        speed: f32,
    },
    /// Pixels in a line along its local X, centred on its position.
    Strip { length: f32, pixels: u32, colors: StripColors },
    /// A rectangle showing a node's picture; its size is its scale's x (width) and y (height).
    Screen { source: Option<NodeRef> },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum LaserPattern {
    /// Beams side by side in a flat fan, sweeping left and right.
    Fan,
    /// Beams around a cone, turning.
    Cone,
    /// A fan of so many beams it reads as a sheet of light.
    Sheet,
    /// A fan whose beams wave up and down.
    Wave,
}

impl LaserPattern {
    pub const ALL: [LaserPattern; 4] = [LaserPattern::Fan, LaserPattern::Cone, LaserPattern::Sheet, LaserPattern::Wave];

    pub fn label(self) -> &'static str {
        match self {
            LaserPattern::Fan => "fan",
            LaserPattern::Cone => "cone",
            LaserPattern::Sheet => "sheet",
            LaserPattern::Wave => "wave",
        }
    }
}

/// Where an LED strip's colours come from.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum StripColors {
    /// The fixture's colour.
    Solid,
    /// From the fixture's colour at one end to this at the other.
    Gradient([f32; 3]),
    /// Sampled along a line across a node's picture (uv 0..1, y up), from `from` to `to`.
    Node { node: NodeRef, from: [f32; 2], to: [f32; 2] },
}

/// Fixtures moved together: pan and tilt added to each, spread across the group (first
/// member at -half the spread, last at +half), the dimmer and colour multiplied, and a chase
/// that runs a wave of brightness through the members.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Group {
    pub members: Vec<ObjectId>,
    pub pan: f32,
    pub tilt: f32,
    pub pan_spread: f32,
    pub tilt_spread: f32,
    pub dimmer: f32,
    pub tint: [f32; 3],
    /// How much of the chase shows, 0 (none) .. 1 (members dark between the wave's peaks).
    pub chase: f32,
    /// Where the chase is, 0..1 around the group (drive it with an LFO to run it).
    pub chase_phase: f32,
    /// A light script (`light_script`): a function run for each member after the above.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
}

impl Default for Group {
    fn default() -> Self {
        Self { members: Vec::new(), pan: 0.0, tilt: 0.0, pan_spread: 0.0, tilt_spread: 0.0, dimmer: 1.0, tint: [1.0; 3], chase: 0.0, chase_phase: 0.0, script: None }
    }
}

impl Fixture {
    pub fn beam(zoom: f32, color: [f32; 3]) -> Self {
        Self { kind: FixtureKind::Beam { zoom, softness: 0.3 }, color, dimmer: 1.0, strobe: 0.0, patch: None, gobo: None }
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

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Mesh {
    pub shape: Shape,
    /// Linear RGB.
    pub color: [f32; 3],
    /// Light of its own, times `color` (an LED panel, a lit screen).
    pub emissive: f32,
    /// 0 mirror-like highlights, 1 matte.
    pub roughness: f32,
    /// A glTF model (relative to the project, in `models/`) drawn instead of the shape, tinted
    /// by `color`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The model's bounds in its own space (for picking).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<[[f32; 3]; 2]>,
}

impl Mesh {
    pub fn new(shape: Shape, color: [f32; 3]) -> Self {
        Self { shape, color, emissive: 0.0, roughness: 0.6, model: None, bounds: None }
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Camera {
    /// Vertical field of view, degrees.
    pub fov: f32,
    pub near: f32,
    pub far: f32,
    /// Riding a path instead of standing at its own transform.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rig: Option<Rig>,
}

impl Default for Camera {
    fn default() -> Self {
        Self { fov: 50.0, near: 0.05, far: 500.0, rig: None }
    }
}

/// A camera on a path.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Rig {
    pub path: ObjectId,
    /// Bars for one trip along the path, on the transport's beat; 0 = by `along` instead.
    pub bars: f32,
    /// Start again at the end (otherwise stay there).
    pub looped: bool,
    /// The bar the trip starts on (counting from 0, as `iBar` does).
    pub start_bar: f32,
    /// Where along the path, 0..1, when `bars` is 0 (`Prop::Along`, usually a control).
    pub along: f32,
}

impl Rig {
    /// How far along its path the camera is at `beat`: by bars from `start_bar`, looping or
    /// held at the ends, or `along` when untimed.
    pub fn progress(&self, beat: f64, beats_per_bar: u32) -> f32 {
        if self.bars <= 0.0 {
            return self.along.clamp(0.0, 1.0);
        }
        let bars = beat / beats_per_bar.max(1) as f64 - self.start_bar as f64;
        let t = bars / self.bars as f64;
        if self.looped { t.rem_euclid(1.0) as f32 } else { t.clamp(0.0, 1.0) as f32 }
    }
}

/// A key pose on a path.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct PathKey {
    pub position: [f32; 3],
    /// Degrees, as `Transform::rotation`.
    pub rotation: [f32; 3],
    pub fov: f32,
}

/// A spline through key poses: Catmull-Rom through the positions, taken by distance along it
/// (so a camera moves evenly), turning and zooming between the keys as it passes them.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct Path {
    pub keys: Vec<PathKey>,
    /// Back from the last key to the first.
    #[serde(default)]
    pub closed: bool,
}

/// Samples per segment for the distance table.
const PATH_SAMPLES: usize = 24;

impl Path {
    fn segments(&self) -> usize {
        match self.keys.len() {
            0 | 1 => 0,
            n if self.closed => n,
            n => n - 1,
        }
    }

    fn key(&self, i: isize) -> &PathKey {
        let n = self.keys.len() as isize;
        let i = if self.closed { i.rem_euclid(n) } else { i.clamp(0, n - 1) };
        &self.keys[i as usize]
    }

    /// The position on segment `seg` (from key `seg` to the next) at `u` in 0..1: centripetal
    /// Catmull-Rom, which never loops or overshoots between unevenly spaced keys. An open
    /// path's ends are continued in a straight line past the first and last keys.
    fn point(&self, seg: usize, u: f32) -> Vec3 {
        let s = seg as isize;
        let n = self.keys.len() as isize;
        let p = |i: isize| Vec3::from(self.key(i).position);
        let (p1, p2) = (p(s), p(s + 1));
        let p0 = if !self.closed && s == 0 { 2.0 * p1 - p2 } else { p(s - 1) };
        let p3 = if !self.closed && s + 2 >= n { 2.0 * p2 - p1 } else { p(s + 2) };
        // Knots spaced by the square root of the distances (Barry and Goldman's form).
        let gap = |a: Vec3, b: Vec3| (a - b).length().sqrt().max(1e-4);
        let (t0, t1) = (0.0, gap(p0, p1));
        let t2 = t1 + gap(p1, p2);
        let t3 = t2 + gap(p2, p3);
        let t = t1 + (t2 - t1) * u;
        let lerp = |a: Vec3, b: Vec3, ta: f32, tb: f32| a * ((tb - t) / (tb - ta)) + b * ((t - ta) / (tb - ta));
        let a1 = lerp(p0, p1, t0, t1);
        let a2 = lerp(p1, p2, t1, t2);
        let a3 = lerp(p2, p3, t2, t3);
        let b1 = lerp(a1, a2, t0, t2);
        let b2 = lerp(a2, a3, t1, t3);
        lerp(b1, b2, t1, t2)
    }

    /// Points along the whole path (for drawing it), `per` per segment.
    pub fn polyline(&self, per: usize) -> Vec<Vec3> {
        let segs = self.segments();
        if segs == 0 {
            return self.keys.iter().map(|k| Vec3::from(k.position)).collect();
        }
        let mut out = Vec::with_capacity(segs * per + 1);
        for s in 0..segs {
            for j in 0..per {
                out.push(self.point(s, j as f32 / per as f32));
            }
        }
        out.push(self.point(segs - 1, 1.0));
        out
    }

    /// The pose at `t` (0..1 of the path's length): position, rotation, field of view.
    pub fn sample(&self, t: f32) -> Option<(Vec3, Quat, f32)> {
        let rot = |k: &PathKey| Transform { rotation: k.rotation, ..Default::default() }.rotation_quat();
        match self.keys.len() {
            0 => return None,
            1 => return Some((Vec3::from(self.keys[0].position), rot(&self.keys[0]), self.keys[0].fov)),
            _ => {}
        }
        // Distance table: cumulative length at each sample.
        let segs = self.segments();
        let mut lengths = Vec::with_capacity(segs * PATH_SAMPLES + 1);
        let mut total = 0.0;
        let mut last = self.point(0, 0.0);
        lengths.push(0.0);
        for s in 0..segs {
            for j in 1..=PATH_SAMPLES {
                let p = self.point(s, j as f32 / PATH_SAMPLES as f32);
                total += (p - last).length();
                lengths.push(total);
                last = p;
            }
        }
        let want = t.clamp(0.0, 1.0) * total;
        let i = lengths.partition_point(|l| *l < want).clamp(1, lengths.len() - 1);
        let (l0, l1) = (lengths[i - 1], lengths[i]);
        let f = if l1 > l0 { (want - l0) / (l1 - l0) } else { 0.0 };
        let sample = (i - 1) as f32 + f;
        let seg = ((sample / PATH_SAMPLES as f32) as usize).min(segs - 1);
        let u = (sample / PATH_SAMPLES as f32 - seg as f32).clamp(0.0, 1.0);
        let (a, b) = (self.key(seg as isize), self.key(seg as isize + 1));
        // Ease the turn and zoom through each key.
        let e = u * u * (3.0 - 2.0 * u);
        Some((self.point(seg, u), rot(a).slerp(rot(b), e), a.fov + (b.fov - a.fov) * e))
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
    /// Where a camera is along its path, 0..1 (when its trip isn't timed in bars).
    Along,
    /// The world's active camera, by its place among the cameras (0, 1, 2...). Bound on the
    /// world itself (object 0).
    Camera,
    /// A beam's angle, degrees.
    Zoom,
    /// Flashes per second (0 steady).
    Strobe,
    /// A laser's turns per bar.
    Speed,
    /// How far a laser's pattern opens, degrees.
    Spread,
    /// A group's pan and tilt spread across its members, degrees.
    PanSpread,
    TiltSpread,
    /// A group's chase: how much, and where it is.
    Chase,
    ChasePhase,
    /// The world's haze (object 0).
    Haze,
    /// An emitter's output (fog machine button, fan speed), 0..1.
    Output,
    /// An emitter's speed, metres per second.
    Speed2,
    /// A beam's gobo turns per bar.
    GoboSpin,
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
            Prop::Along => "along",
            Prop::Camera => "camera",
            Prop::Zoom => "zoom",
            Prop::Strobe => "strobe",
            Prop::Speed => "speed",
            Prop::Spread => "spread",
            Prop::PanSpread => "pan spread",
            Prop::TiltSpread => "tilt spread",
            Prop::Chase => "chase",
            Prop::ChasePhase => "chase phase",
            Prop::Haze => "haze",
            Prop::Output => "output",
            Prop::Speed2 => "blow",
            Prop::GoboSpin => "gobo spin",
        }
    }

    /// The properties an object of `kind` has.
    pub fn of(kind: &Kind) -> &'static [Prop] {
        use Prop::*;
        match kind {
            Kind::Mesh(_) => &[X, Y, Z, Yaw, Pitch, Roll, Scale, Red, Green, Blue, Brightness],
            Kind::Camera(c) if c.rig.is_some() => &[Along, Fov],
            Kind::Camera(_) => &[X, Y, Z, Yaw, Pitch, Roll, Fov],
            Kind::Light(_) => &[X, Y, Z, Yaw, Pitch, Red, Green, Blue, Brightness],
            Kind::Path(_) => &[],
            Kind::Fixture(f) => match f.kind {
                FixtureKind::Beam { .. } => &[X, Y, Z, Yaw, Pitch, Red, Green, Blue, Brightness, Zoom, Strobe, GoboSpin],
                FixtureKind::Laser { .. } => &[X, Y, Z, Yaw, Pitch, Red, Green, Blue, Brightness, Spread, Speed, Strobe],
                FixtureKind::Strip { .. } => &[X, Y, Z, Yaw, Pitch, Roll, Red, Green, Blue, Brightness, Strobe],
                FixtureKind::Screen { .. } => &[X, Y, Z, Yaw, Pitch, Roll, Brightness],
            },
            Kind::Group(_) => &[Yaw, Pitch, PanSpread, TiltSpread, Brightness, Red, Green, Blue, Chase, ChasePhase],
            Kind::Air(_) => &[X, Y, Z],
            Kind::Emitter(_) => &[X, Y, Z, Yaw, Pitch, Output, Speed2],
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
            Prop::Along => (0.0, 1.0),
            Prop::Camera => (0.0, 3.0),
            Prop::Zoom => (2.0, 60.0),
            Prop::Strobe => (0.0, 20.0),
            Prop::Speed => (-4.0, 4.0),
            Prop::Spread => (0.0, 120.0),
            Prop::PanSpread => (-90.0, 90.0),
            Prop::TiltSpread => (-60.0, 60.0),
            Prop::Chase | Prop::ChasePhase | Prop::Haze | Prop::Output => (0.0, 1.0),
            Prop::Speed2 => (0.0, 10.0),
            Prop::GoboSpin => (-4.0, 4.0),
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
        let rgb = |i: usize| match &self.kind {
            Kind::Mesh(m) => m.color[i],
            Kind::Light(l) => l.color[i],
            Kind::Fixture(f) => f.color[i],
            Kind::Group(g) => g.tint[i],
            Kind::Camera(_) | Kind::Path(_) | Kind::Air(_) | Kind::Emitter(_) => 0.0,
        };
        match (prop, &self.kind) {
            (Prop::Yaw, Kind::Group(g)) => g.pan,
            (Prop::Pitch, Kind::Group(g)) => g.tilt,
            (Prop::X, _) => t.position[0],
            (Prop::Y, _) => t.position[1],
            (Prop::Z, _) => t.position[2],
            (Prop::Yaw, _) => t.rotation[0],
            (Prop::Pitch, _) => t.rotation[1],
            (Prop::Roll, _) => t.rotation[2],
            (Prop::Scale, _) => t.scale[0],
            (Prop::Red, _) => rgb(0),
            (Prop::Green, _) => rgb(1),
            (Prop::Blue, _) => rgb(2),
            (Prop::Brightness, Kind::Mesh(m)) => m.emissive,
            (Prop::Brightness, Kind::Light(l)) => l.intensity,
            (Prop::Brightness, Kind::Fixture(f)) => f.dimmer,
            (Prop::Brightness, Kind::Group(g)) => g.dimmer,
            (Prop::Fov, Kind::Camera(c)) => c.fov,
            (Prop::Along, Kind::Camera(Camera { rig: Some(r), .. })) => r.along,
            (Prop::Zoom, Kind::Fixture(Fixture { kind: FixtureKind::Beam { zoom, .. }, .. })) => *zoom,
            (Prop::Strobe, Kind::Fixture(f)) => f.strobe,
            (Prop::Speed, Kind::Fixture(Fixture { kind: FixtureKind::Laser { speed, .. }, .. })) => *speed,
            (Prop::Spread, Kind::Fixture(Fixture { kind: FixtureKind::Laser { spread, .. }, .. })) => *spread,
            (Prop::PanSpread, Kind::Group(g)) => g.pan_spread,
            (Prop::TiltSpread, Kind::Group(g)) => g.tilt_spread,
            (Prop::Chase, Kind::Group(g)) => g.chase,
            (Prop::ChasePhase, Kind::Group(g)) => g.chase_phase,
            (Prop::Output, Kind::Emitter(e)) => e.output,
            (Prop::Speed2, Kind::Emitter(e)) => e.speed,
            (Prop::GoboSpin, Kind::Fixture(Fixture { gobo: Some(g), .. })) => g.spin,
            _ => 0.0,
        }
    }

    pub fn set(&mut self, prop: Prop, v: f32) {
        let t = &mut self.transform;
        match (prop, &mut self.kind) {
            (Prop::Yaw, Kind::Group(g)) => g.pan = v,
            (Prop::Pitch, Kind::Group(g)) => g.tilt = v,
            (Prop::X, _) => t.position[0] = v,
            (Prop::Y, _) => t.position[1] = v,
            (Prop::Z, _) => t.position[2] = v,
            (Prop::Yaw, _) => t.rotation[0] = v,
            (Prop::Pitch, _) => t.rotation[1] = v,
            (Prop::Roll, _) => t.rotation[2] = v,
            (Prop::Scale, _) => t.scale = [v; 3],
            (Prop::Red | Prop::Green | Prop::Blue, kind) => {
                let i = prop as usize - Prop::Red as usize;
                match kind {
                    Kind::Mesh(m) => m.color[i] = v,
                    Kind::Light(l) => l.color[i] = v,
                    Kind::Fixture(f) => f.color[i] = v,
                    Kind::Group(g) => g.tint[i] = v,
                    Kind::Camera(_) | Kind::Path(_) | Kind::Air(_) | Kind::Emitter(_) => {}
                }
            }
            (Prop::Brightness, Kind::Mesh(m)) => m.emissive = v.max(0.0),
            (Prop::Brightness, Kind::Light(l)) => l.intensity = v.max(0.0),
            (Prop::Brightness, Kind::Fixture(f)) => f.dimmer = v.max(0.0),
            (Prop::Brightness, Kind::Group(g)) => g.dimmer = v.max(0.0),
            (Prop::Fov, Kind::Camera(c)) => c.fov = v.clamp(1.0, 170.0),
            (Prop::Along, Kind::Camera(Camera { rig: Some(r), .. })) => r.along = v,
            (Prop::Zoom, Kind::Fixture(Fixture { kind: FixtureKind::Beam { zoom, .. }, .. })) => *zoom = v.clamp(0.5, 120.0),
            (Prop::Strobe, Kind::Fixture(f)) => f.strobe = v.max(0.0),
            (Prop::Speed, Kind::Fixture(Fixture { kind: FixtureKind::Laser { speed, .. }, .. })) => *speed = v,
            (Prop::Spread, Kind::Fixture(Fixture { kind: FixtureKind::Laser { spread, .. }, .. })) => *spread = v.clamp(0.0, 180.0),
            (Prop::PanSpread, Kind::Group(g)) => g.pan_spread = v,
            (Prop::TiltSpread, Kind::Group(g)) => g.tilt_spread = v,
            (Prop::Chase, Kind::Group(g)) => g.chase = v.clamp(0.0, 1.0),
            (Prop::ChasePhase, Kind::Group(g)) => g.chase_phase = v,
            (Prop::Output, Kind::Emitter(e)) => e.output = v.clamp(0.0, 1.0),
            (Prop::Speed2, Kind::Emitter(e)) => e.speed = v.max(0.0),
            (Prop::GoboSpin, Kind::Fixture(Fixture { gobo: Some(g), .. })) => g.spin = v.clamp(-16.0, 16.0),
            // The world's own (`Camera`, `Haze`) are set on the world.
            _ => {}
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
        for o in &mut self.objects {
            if let Kind::Group(g) = &mut o.kind {
                g.members.retain(|m| *m != id);
            }
        }
        for o in &mut self.objects {
            if let Kind::Camera(c) = &mut o.kind {
                if c.rig.is_some_and(|r| r.path == id) {
                    c.rig = None;
                }
            }
        }
        self.bindings.retain(|b| b.object != id);
        if self.camera == Some(id) {
            self.camera = self.objects.iter().find(|o| matches!(o.kind, Kind::Camera(_))).map(|o| o.id);
        }
    }

    pub fn cameras(&self) -> impl Iterator<Item = &Object> {
        self.objects.iter().filter(|o| matches!(o.kind, Kind::Camera(_)))
    }

    /// The eye of the active camera when it stands still (or a default view of the origin).
    #[cfg(test)]
    pub fn eye(&self) -> Eye {
        self.eye_at(0.0, 4)
    }

    /// The eye of the active camera at transport beat `beat` (cameras on paths move with it).
    pub fn eye_at(&self, beat: f64, beats_per_bar: u32) -> Eye {
        self.camera.and_then(|id| self.camera_eye(id, beat, beats_per_bar)).unwrap_or_else(|| Orbit::default().eye())
    }

    /// Camera `id`'s eye at `beat`: on its path if it rides one, else at its transform.
    pub fn camera_eye(&self, id: ObjectId, beat: f64, beats_per_bar: u32) -> Option<Eye> {
        let o = self.object(id)?;
        let Kind::Camera(c) = &o.kind else { return None };
        let still = Eye { position: Vec3::from(o.transform.position), rotation: o.transform.rotation_quat(), fov: c.fov, near: c.near, far: c.far };
        let Some(rig) = c.rig else { return Some(still) };
        let Some(Kind::Path(path)) = self.object(rig.path).map(|p| &p.kind) else { return Some(still) };
        let t = rig.progress(beat, beats_per_bar);
        let Some((position, rotation, fov)) = path.sample(t) else { return Some(still) };
        Some(Eye { position, rotation, fov, ..still })
    }

    /// The cameras' ids in list order (what `Prop::Camera` counts).
    pub fn camera_ids(&self) -> Vec<ObjectId> {
        self.cameras().map(|o| o.id).collect()
    }

    /// Makes the camera at `index` among the cameras (rounded, clamped) the active one.
    pub fn set_camera_index(&mut self, index: f32) {
        let ids = self.camera_ids();
        if !ids.is_empty() {
            self.camera = Some(ids[(index.round().max(0.0) as usize).min(ids.len() - 1)]);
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
                    let (bmin, bmax) = match (m.bounds, m.shape) {
                        (Some([a, b]), _) => (Vec3::from(a), Vec3::from(b)),
                        (None, Shape::Plane) => (Vec3::new(-0.5, -0.02, -0.5), Vec3::new(0.5, 0.02, 0.5)),
                        _ => (Vec3::splat(-0.5), Vec3::splat(0.5)),
                    };
                    ray_box(lo, ld, bmin, bmax).map(|t| {
                        // Back to a world distance.
                        (o.transform.matrix().transform_point3(lo + ld * t) - origin).length()
                    })
                }
                Kind::Fixture(Fixture { kind: FixtureKind::Screen { .. }, .. }) => {
                    let inv = o.transform.matrix().inverse();
                    let (lo, ld) = (inv.transform_point3(origin), inv.transform_vector3(dir));
                    ray_box(lo, ld, Vec3::new(-0.5, -0.5, -0.05), Vec3::new(0.5, 0.5, 0.05))
                        .map(|t| (o.transform.matrix().transform_point3(lo + ld * t) - origin).length())
                }
                // Groups have no place of their own.
                Kind::Group(_) => None,
                // A path is picked by its keys.
                Kind::Path(p) => p
                    .keys
                    .iter()
                    .filter_map(|k| ray_sphere(origin, dir, Vec3::from(k.position), 0.3))
                    .min_by(f32::total_cmp),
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
        let mut w = World { objects: Vec::new(), next_id: 1, camera: None, background: [0.01, 0.01, 0.015], ambient: [0.03, 0.03, 0.04], bindings: Vec::new(), haze: 0.0, outputs: Vec::new(), fixture_types: Vec::new() };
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
        // The rig: a truss over the stage with six beam heads in a group (fanned out by the
        // group's pan spread), a wash, two lasers at the front, and LED strips along the stage's
        // front edge, all in a light haze.
        w.haze = 0.35;
        let mut truss = Transform::at([0.0, 5.6, -1.5]);
        truss.scale = [9.0, 0.3, 0.3];
        w.add("truss", truss, Kind::Mesh(Mesh { roughness: 0.4, ..Mesh::new(Shape::Box, [0.25, 0.25, 0.27]) }));
        let mut heads = Vec::new();
        for i in 0..6 {
            let x = -3.75 + i as f32 * 1.5;
            let t = Transform { position: [x, 5.3, -1.5], rotation: [0.0, -75.0, 0.0], ..Default::default() };
            let colour = if i % 2 == 0 { [1.0, 0.25, 0.8] } else { [0.3, 0.6, 1.0] };
            heads.push(w.add("head", t, Kind::Fixture(Fixture::beam(5.0, colour))));
        }
        w.add("heads", Transform::default(), Kind::Group(Group { members: heads, pan_spread: 50.0, ..Default::default() }));
        let wash = Transform { position: [0.0, 5.5, 3.0], rotation: [0.0, -60.0, 0.0], ..Default::default() };
        w.add("wash", wash, Kind::Fixture(Fixture { dimmer: 0.4, ..Fixture::beam(40.0, [1.0, 0.85, 0.7]) }));
        for (x, yaw) in [(-3.5f32, 20.0f32), (3.5, -20.0)] {
            let t = Transform { position: [x, 0.7, 0.2], rotation: [yaw + 180.0, 8.0, 0.0], ..Default::default() };
            let kind = FixtureKind::Laser { pattern: LaserPattern::Fan, beams: 9, spread: 50.0, speed: 0.25 };
            w.add("laser", t, Kind::Fixture(Fixture { kind, color: [0.1, 1.0, 0.25], dimmer: 0.8, strobe: 0.0, patch: None, gobo: None }));
        }
        for x in [-2.0f32, 2.0] {
            let kind = FixtureKind::Strip { length: 3.6, pixels: 144, colors: StripColors::Gradient([0.2, 0.4, 1.0]) };
            w.add("strip", Transform::at([x, 0.62, 0.02]), Kind::Fixture(Fixture { kind, color: [1.0, 0.1, 0.5], dimmer: 1.0, strobe: 0.0, patch: None, gobo: None }));
        }
        // Simulated smoke over the stage and the front of the audience: a fog machine at the
        // front of the stage blowing back across it, and a hazer at the side.
        let air = Transform { position: [0.0, 3.5, 0.5], scale: [14.0, 7.0, 11.0], ..Default::default() };
        w.add("air", air, Kind::Air(Air::default()));
        let fog = Transform { position: [-3.0, 0.75, 0.5], rotation: [-30.0, 5.0, 0.0], ..Default::default() };
        w.add("fog", fog, Kind::Emitter(Emitter::new(EmitterKind::Fog)));
        let hazer = Transform { position: [5.5, 1.0, -2.5], rotation: [70.0, 10.0, 0.0], ..Default::default() };
        w.add("hazer", hazer, Kind::Emitter(Emitter::new(EmitterKind::Hazer)));
        // A dolly: a sweep across the front of the stage, an 8-bar loop.
        let key = |position: [f32; 3], yaw: f32, pitch: f32, fov: f32| PathKey { position, rotation: [yaw, pitch, 0.0], fov };
        let sweep = Path {
            keys: vec![
                key([-7.0, 1.2, 6.0], -40.0, -2.0, 55.0),
                key([-2.5, 2.4, 3.5], -15.0, -12.0, 45.0),
                key([2.5, 2.4, 3.5], 15.0, -12.0, 45.0),
                key([7.0, 1.2, 6.0], 40.0, -2.0, 55.0),
            ],
            closed: false,
        };
        let path = w.add("sweep", Transform::default(), Kind::Path(sweep));
        let rig = Rig { path, bars: 8.0, looped: true, start_bar: 0.0, along: 0.0 };
        w.add("dolly", Transform::at([0.0, 2.0, 5.0]), Kind::Camera(Camera { rig: Some(rig), ..Camera::default() }));
        w.camera = Some(cam);
        w
    }

    pub fn empty() -> World {
        let mut w = World { objects: Vec::new(), next_id: 1, camera: None, background: [0.02, 0.02, 0.025], ambient: [0.15, 0.15, 0.17], bindings: Vec::new(), haze: 0.0, outputs: Vec::new(), fixture_types: Vec::new() };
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
        let mut w = (*self.world).clone();
        for (object, prop, name) in self.bound.iter() {
            let Some(v) = values.get(name) else { continue };
            match prop {
                Prop::Camera => w.set_camera_index(v[0]),
                Prop::Haze => w.haze = v[0].clamp(0.0, 1.0),
                _ => {
                    if let Some(o) = w.object_mut(*object) {
                        o.set(*prop, v[0]);
                    }
                }
            }
        }
        w.apply_groups();
        w
    }
}

impl World {
    /// Applies every group to its members (call on a resolved copy, once).
    pub fn apply_groups(&mut self) {
        let groups: Vec<Group> = self.objects.iter().filter_map(|o| match &o.kind {
            Kind::Group(g) => Some(g.clone()),
            _ => None,
        }).collect();
        for g in groups {
            let members: Vec<ObjectId> = g.members.iter().copied().filter(|m| matches!(self.object(*m).map(|o| &o.kind), Some(Kind::Fixture(_)))).collect();
            let n = members.len();
            for (i, id) in members.iter().enumerate() {
                let f = if n > 1 { i as f32 / (n - 1) as f32 - 0.5 } else { 0.0 };
                let wave = 0.5 + 0.5 * (std::f32::consts::TAU * (g.chase_phase - i as f32 / n.max(1) as f32)).cos();
                let Some(o) = self.object_mut(*id) else { continue };
                o.transform.rotation[0] += g.pan + g.pan_spread * f;
                o.transform.rotation[1] += g.tilt + g.tilt_spread * f;
                if let Kind::Fixture(fx) = &mut o.kind {
                    fx.dimmer *= g.dimmer * (1.0 - g.chase + g.chase * wave);
                    for c in 0..3 {
                        fx.color[c] *= g.tint[c];
                    }
                }
            }
        }
    }

    /// The air the world's smoke lives in (the first `Air`), and where it is.
    pub fn air(&self) -> Option<(Air, Transform)> {
        self.objects.iter().find_map(|o| match &o.kind {
            Kind::Air(a) => Some((*a, o.transform)),
            _ => None,
        })
    }

    /// The nodes whose pictures this world shows (LED strips and screens).
    pub fn sources(&self) -> Vec<NodeRef> {
        let mut out = Vec::new();
        for o in &self.objects {
            if let Kind::Fixture(f) = &o.kind {
                match &f.kind {
                    FixtureKind::Strip { colors: StripColors::Node { node, .. }, .. } => out.push(*node),
                    FixtureKind::Screen { source: Some(node) } => out.push(*node),
                    _ => {}
                }
                if let Some(Gobo { pattern: GoboPattern::Node(node), .. }) = f.gobo {
                    out.push(node);
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Fixture `o`'s brightness at `seconds`, strobe included.
    pub fn strobe_level(f: &Fixture, seconds: f64) -> f32 {
        if f.strobe <= 0.0 {
            return 1.0;
        }
        // A short flash at the start of each period.
        if (seconds * f.strobe as f64).fract() < 0.25 { 1.0 } else { 0.0 }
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

    fn key(x: f32, z: f32) -> PathKey {
        PathKey { position: [x, 1.5, z], rotation: [0.0; 3], fov: 50.0 }
    }

    #[test]
    fn paths_start_and_end_on_their_keys_and_move_evenly() {
        let p = Path { keys: vec![key(0.0, 0.0), key(1.0, 0.0), key(10.0, 0.0)], closed: false };
        let (a, _, _) = p.sample(0.0).unwrap();
        let (b, _, _) = p.sample(1.0).unwrap();
        assert!((a - Vec3::new(0.0, 1.5, 0.0)).length() < 1e-3 && (b - Vec3::new(10.0, 1.5, 0.0)).length() < 1e-3);
        // Equal steps of t cover equal distance, though the keys are unevenly spaced.
        let pts: Vec<Vec3> = (0..=10).map(|i| p.sample(i as f32 / 10.0).unwrap().0).collect();
        let steps: Vec<f32> = pts.windows(2).map(|w| (w[1] - w[0]).length()).collect();
        let (lo, hi) = steps.iter().fold((f32::MAX, 0.0f32), |(l, h), s| (l.min(*s), h.max(*s)));
        assert!(hi / lo < 1.1, "steps {steps:?}");
        // Field of view and turning ease between keys.
        let mut q = p.clone();
        q.keys[2].fov = 90.0;
        q.keys[2].rotation = [90.0, 0.0, 0.0];
        let (_, r, fov) = q.sample(1.0).unwrap();
        assert!((fov - 90.0).abs() < 1e-3);
        assert!((r * Vec3::NEG_Z - Vec3::NEG_X).length() < 1e-3, "faces -X at the end");
        // A closed path comes back to its start.
        let c = Path { closed: true, ..p };
        assert!((c.sample(1.0).unwrap().0 - Vec3::new(0.0, 1.5, 0.0)).length() < 1e-3);
    }

    #[test]
    fn rigs_time_trips_in_bars_or_by_along() {
        let r = Rig { path: 1, bars: 2.0, looped: true, start_bar: 1.0, along: 0.3 };
        // 4/4: bar 1 is beat 4; a 2-bar trip is 8 beats.
        assert_eq!(r.progress(4.0, 4), 0.0);
        assert_eq!(r.progress(8.0, 4), 0.5);
        assert_eq!(r.progress(12.0, 4), 0.0, "loops");
        let once = Rig { looped: false, ..r };
        assert_eq!(once.progress(20.0, 4), 1.0, "holds at the end");
        assert_eq!(once.progress(0.0, 4), 0.0, "waits at the start");
        let by_control = Rig { bars: 0.0, ..r };
        assert_eq!(by_control.progress(123.0, 4), 0.3);
    }

    #[test]
    fn a_camera_on_a_path_moves_with_the_beat_and_cuts_follow_the_camera_control() {
        let mut w = World::empty();
        let path = w.add("path", Transform::default(), Kind::Path(Path { keys: vec![key(-5.0, 4.0), key(5.0, 4.0)], closed: false }));
        let cam = w.camera.unwrap();
        if let Kind::Camera(c) = &mut w.object_mut(cam).unwrap().kind {
            c.rig = Some(Rig { path, bars: 1.0, looped: false, start_bar: 0.0, along: 0.0 });
        }
        assert!((w.eye_at(0.0, 4).position.x + 5.0).abs() < 1e-3);
        assert!(w.eye_at(2.0, 4).position.x.abs() < 0.05, "half way at beat 2");
        assert!((w.eye_at(4.0, 4).position.x - 5.0).abs() < 1e-3);
        // A second camera, and the active camera as a control.
        let other = w.add("camera", Transform::at([0.0, 9.0, 0.0]), Kind::Camera(Camera::default()));
        w.bindings.push(Binding { object: 0, prop: Prop::Camera, param: 3 });
        let desc = WorldDesc { world: Arc::new(w.clone()), bound: vec![(0, Prop::Camera, "cut".to_string())].into() };
        let r = desc.resolve(&std::collections::HashMap::from([("cut".to_string(), [1.0, 0.0])]));
        assert_eq!(r.camera, Some(other));
        assert_eq!(r.eye_at(0.0, 4).position.y, 9.0);
        // Deleting the path frees the camera.
        w.remove(path);
        assert!(matches!(w.object(cam).unwrap().kind, Kind::Camera(Camera { rig: None, .. })));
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
