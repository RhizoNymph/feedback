//! GDTF fixture types and MVR rigs (FU-66).
//!
//! A `.gdtf` file is a zip with `description.xml`: the fixture type, its DMX modes (each a list
//! of channels, coarse and fine, with what each one does and its default) and its geometry
//! (the beam angle). Each mode becomes a `world::FixtureType`: its channels mapped onto what a
//! world head drives (pan, tilt, dimmer, strobe, colour, zoom), the rest held at their defaults.
//!
//! An `.mvr` file is a zip with `GeneralSceneDescription.xml` and the GDTF files it uses: every
//! fixture's place (a matrix in millimetres, Z up), its type and mode, and its DMX address.
//! Importing one adds each fixture as a beam head where it hangs, patched to an Art-Net output.

use std::io::Read as _;
use std::path::Path;

use anyhow::{Context as _, Result, anyhow};
use glam::Vec3;

use crate::world::{Channel, DmxChannel, Fixture, FixtureKind, FixtureType, Head, Kind, LightOutput, ObjectId, Patch, Profile, Protocol, Transform, World};

/// What one DMX channel's attribute (GDTF's names) means here.
fn channel_for(attribute: &str) -> Option<Channel> {
    Some(match attribute {
        "Pan" => Channel::Pan,
        "Tilt" => Channel::Tilt,
        "Dimmer" => Channel::Dimmer,
        "Shutter1" | "Shutter1Strobe" | "StrobeFrequency" | "StrobeModeShutter" => Channel::Strobe,
        "ColorAdd_R" | "ColorRGB_Red" => Channel::Red,
        "ColorAdd_G" | "ColorRGB_Green" => Channel::Green,
        "ColorAdd_B" | "ColorRGB_Blue" => Channel::Blue,
        "ColorAdd_W" | "ColorRGB_White" => Channel::White,
        "ColorSub_C" | "ColorRGB_Cyan" => Channel::Cyan,
        "ColorSub_M" | "ColorRGB_Magenta" => Channel::Magenta,
        "ColorSub_Y" | "ColorRGB_Yellow" => Channel::Yellow,
        "Zoom" => Channel::Zoom,
        _ => return None,
    })
}

/// The fine channel that follows a coarse one, where there is one.
fn fine_of(c: Channel) -> Option<Channel> {
    match c {
        Channel::Pan => Some(Channel::PanFine),
        Channel::Tilt => Some(Channel::TiltFine),
        Channel::Dimmer => Some(Channel::DimmerFine),
        _ => None,
    }
}

/// A GDTF DMX value ("32768/2": a value and how many bytes it's given in, or a plain byte) as
/// `bytes` bytes, coarse first.
fn dmx_value(text: &str, bytes: usize) -> Vec<u8> {
    let (v, n) = match text.split_once('/') {
        Some((v, n)) => (v.trim().parse::<u64>().unwrap_or(0), n.trim().parse::<usize>().unwrap_or(1).clamp(1, 4)),
        None => (text.trim().parse::<u64>().unwrap_or(0), 1),
    };
    let v = if bytes >= n { v << (8 * (bytes - n)) } else { v >> (8 * (n - bytes)) };
    (0..bytes).rev().map(|k| (v >> (8 * k)) as u8).collect()
}

fn attr<'a>(n: roxmltree::Node<'a, 'a>, name: &str) -> Option<&'a str> {
    n.attribute(name)
}

fn number(n: roxmltree::Node, name: &str) -> Option<f32> {
    n.attribute(name).and_then(|v| v.trim().parse().ok())
}

/// The fixture types (one per DMX mode) in a GDTF `description.xml`.
pub fn parse_description(xml: &str) -> Result<Vec<FixtureType>> {
    let doc = roxmltree::Document::parse(xml).context("reading description.xml")?;
    let ft = doc.descendants().find(|n| n.has_tag_name("FixtureType")).ok_or_else(|| anyhow!("no FixtureType in description.xml"))?;
    let name = attr(ft, "LongName").filter(|s| !s.is_empty()).or_else(|| attr(ft, "Name")).unwrap_or("fixture").to_string();
    let beam_angle = ft.descendants().filter(|n| n.has_tag_name("Beam")).find_map(|n| number(n, "BeamAngle")).unwrap_or(15.0);
    let mut types = Vec::new();
    for mode in ft.descendants().filter(|n| n.has_tag_name("DMXMode")) {
        let mode_name = attr(mode, "Name").unwrap_or("mode");
        // Slot by offset (1-based); unknown slots stay 0.
        let mut slots: Vec<Option<DmxChannel>> = Vec::new();
        let (mut pan_range, mut tilt_range, mut zoom_range) = (540.0, 270.0, [beam_angle, beam_angle]);
        for ch in mode.descendants().filter(|n| n.has_tag_name("DMXChannel")) {
            // Only the first DMX break (one footprint at one address).
            if attr(ch, "DMXBreak").is_some_and(|b| b.trim() != "1") {
                continue;
            }
            let offsets: Vec<usize> = match attr(ch, "Offset") {
                Some(o) if !o.trim().eq_ignore_ascii_case("none") && !o.trim().is_empty() => o.split(',').filter_map(|s| s.trim().parse().ok()).filter(|o| *o >= 1).collect(),
                _ => continue,
            };
            if offsets.is_empty() {
                continue;
            }
            let logical = ch.children().find(|n| n.has_tag_name("LogicalChannel"));
            let function = logical.and_then(|l| l.children().find(|n| n.has_tag_name("ChannelFunction")));
            let attribute = logical.and_then(|l| attr(l, "Attribute")).unwrap_or("");
            let default = attr(ch, "Default").or_else(|| function.and_then(|f| attr(f, "Default"))).unwrap_or("0");
            let defaults = dmx_value(default, offsets.len());
            let kind = channel_for(attribute);
            if let (Some(f), Some(k)) = (function, kind) {
                let range = || Some((number(f, "PhysicalFrom")?, number(f, "PhysicalTo")?));
                match (k, range()) {
                    (Channel::Pan, Some((a, b))) if (b - a).abs() > 1.0 => pan_range = (b - a).abs(),
                    (Channel::Tilt, Some((a, b))) if (b - a).abs() > 1.0 => tilt_range = (b - a).abs(),
                    (Channel::Zoom, Some((a, b))) if a > 0.0 && b > 0.0 => zoom_range = [a, b],
                    _ => {}
                }
            }
            for (k, offset) in offsets.iter().enumerate() {
                let channel = match (kind, k) {
                    (Some(c), 0) => c,
                    (Some(c), 1) => fine_of(c).unwrap_or(Channel::Fixed),
                    _ => Channel::Fixed,
                };
                if slots.len() < *offset {
                    slots.resize(*offset, None);
                }
                slots[offset - 1] = Some(DmxChannel { channel, default: defaults[k] });
            }
        }
        let channels: Vec<DmxChannel> = slots.into_iter().map(|s| s.unwrap_or(DmxChannel { channel: Channel::Fixed, default: 0 })).collect();
        if channels.is_empty() {
            continue;
        }
        types.push(FixtureType { id: 0, name: format!("{name} · {mode_name}"), mode: mode_name.to_string(), channels, pan_range, tilt_range, zoom_range, beam_angle });
    }
    if types.is_empty() {
        return Err(anyhow!("{name} has no DMX modes with channels"));
    }
    Ok(types)
}

/// The fixture types in a `.gdtf` file's bytes.
pub fn read_gdtf(bytes: &[u8]) -> Result<Vec<FixtureType>> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).context("a GDTF file is a zip")?;
    let mut xml = String::new();
    zip.by_name("description.xml").context("no description.xml in the GDTF file")?.read_to_string(&mut xml)?;
    parse_description(&xml)
}

/// One fixture in an MVR scene.
#[derive(Clone, Debug, PartialEq)]
pub struct MvrFixture {
    pub name: String,
    /// Where it hangs (metres, Y up) and which way its beam points at rest.
    pub position: Vec3,
    pub aim: Vec3,
    pub gdtf: String,
    pub mode: String,
    /// Universe (from 1) and address (1..512).
    pub address: Option<(u16, u16)>,
}

/// "{1,0,0}{0,1,0}{0,0,1}{x,y,z}": the axes and the origin.
fn matrix(text: &str) -> Option<[Vec3; 4]> {
    let rows: Vec<Vec3> = text
        .split('}')
        .filter_map(|r| {
            let v: Vec<f32> = r.trim().trim_start_matches('{').split(',').filter_map(|x| x.trim().parse().ok()).collect();
            (v.len() == 3).then(|| Vec3::new(v[0], v[1], v[2]))
        })
        .collect();
    (rows.len() == 4).then(|| [rows[0], rows[1], rows[2], rows[3]])
}

/// MVR's Z-up to the world's Y-up.
fn y_up(v: Vec3) -> Vec3 {
    Vec3::new(v.x, v.z, -v.y)
}

/// The fixtures in an MVR `GeneralSceneDescription.xml`.
pub fn parse_scene(xml: &str) -> Result<Vec<MvrFixture>> {
    let doc = roxmltree::Document::parse(xml).context("reading GeneralSceneDescription.xml")?;
    let mut out = Vec::new();
    for f in doc.descendants().filter(|n| n.has_tag_name("Fixture")) {
        let text = |tag: &str| f.children().find(|n| n.has_tag_name(tag)).and_then(|n| n.text()).map(|t| t.trim().to_string());
        let Some(gdtf) = text("GDTFSpec") else { continue };
        let [_, _, w, o] = text("Matrix").as_deref().and_then(matrix).unwrap_or([Vec3::X, Vec3::Y, Vec3::Z, Vec3::ZERO]);
        let address = f
            .descendants()
            .find(|n| n.has_tag_name("Address"))
            .and_then(|n| n.text())
            .and_then(|t| {
                let t = t.trim();
                match t.split_once('.') {
                    Some((u, a)) => Some((u.parse().ok()?, a.parse().ok()?)),
                    None => {
                        let abs: u32 = t.parse().ok()?;
                        let abs = abs.max(1) - 1;
                        Some(((abs / 512 + 1) as u16, (abs % 512 + 1) as u16))
                    }
                }
            });
        out.push(MvrFixture {
            name: f.attribute("name").filter(|s| !s.is_empty()).unwrap_or("fixture").to_string(),
            position: y_up(o) / 1000.0,
            // GDTF fixtures hang with the beam along their -Z.
            aim: y_up(-w).normalize_or(Vec3::NEG_Y),
            gdtf,
            mode: text("GDTFMode").unwrap_or_default(),
            address,
        });
    }
    Ok(out)
}

/// The yaw and pitch (degrees) that point a transform's forward along `aim`.
pub fn aim_angles(aim: Vec3) -> (f32, f32) {
    let d = aim.normalize_or(Vec3::NEG_Y);
    let pitch = d.y.clamp(-1.0, 1.0).asin().to_degrees();
    let yaw = if d.x.abs() + d.z.abs() < 1e-5 { 0.0 } else { (-d.x).atan2(-d.z).to_degrees() };
    (yaw, pitch)
}

/// Adds the types in `found` to the world (reusing ones it has by name); their ids.
fn add_types(w: &mut World, found: Vec<FixtureType>) -> Vec<u32> {
    found
        .into_iter()
        .map(|mut t| match w.fixture_types.iter().find(|x| x.name == t.name) {
            Some(x) => x.id,
            None => {
                t.id = w.fixture_types.iter().map(|x| x.id).max().unwrap_or(0) + 1;
                let id = t.id;
                w.fixture_types.push(t);
                id
            }
        })
        .collect()
}

/// A beam head of type `t` at `position`, aimed along `aim`.
fn add_head(w: &mut World, name: &str, t: &FixtureType, position: Vec3, aim: Vec3, patch: Option<(u32, u8, u32)>) -> ObjectId {
    let (yaw, pitch) = aim_angles(aim);
    let head = Head { profile: Profile::Custom(t.id), home_pan: yaw, home_tilt: pitch, pan_range: t.pan_range, tilt_range: t.tilt_range, zoom_range: t.zoom_range };
    let fixture = Fixture {
        kind: FixtureKind::Beam { zoom: t.beam_angle, softness: 0.3 },
        patch: patch.map(|(output, strip, start)| Patch { output, strip, start, reverse: false, head: Some(head) }),
        ..Fixture::beam(t.beam_angle, [1.0; 3])
    };
    w.add(name, Transform { position: position.into(), rotation: [yaw, pitch, 0.0], ..Default::default() }, Kind::Fixture(fixture))
}

/// The world's first Art-Net or sACN output, or a new Art-Net one (off until you turn it on).
fn dmx_output(w: &mut World) -> u32 {
    if let Some(o) = w.outputs.iter().find(|o| matches!(o.protocol, Protocol::ArtNet | Protocol::Sacn)) {
        return o.id;
    }
    let id = w.outputs.iter().map(|o| o.id).max().unwrap_or(0) + 1;
    let mut out = LightOutput::new(id, Protocol::ArtNet);
    out.name = "Art-Net (from MVR)".into();
    out.enabled = false;
    w.outputs.push(out);
    id
}

/// Imports a `.gdtf` (its first mode as a head where `at` is, every mode as a type to choose)
/// or an `.mvr` (every fixture, placed and patched) into `w`. Returns a summary and the objects
/// added.
pub fn import(file: &Path, w: &mut World, at: Vec3) -> Result<(String, Vec<ObjectId>)> {
    let bytes = std::fs::read(file).with_context(|| format!("reading {}", file.display()))?;
    let ext = file.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if ext == "gdtf" {
        let types = read_gdtf(&bytes)?;
        let n = types.len();
        let ids = add_types(w, types);
        let t = w.fixture_types.iter().find(|t| t.id == ids[0]).cloned().unwrap();
        let output = dmx_output(w);
        let name = t.name.split(" · ").next().unwrap_or("head").to_string();
        let id = add_head(w, &name, &t, at + Vec3::Y * 4.0, Vec3::NEG_Y, Some((output, 0, 1)));
        return Ok((format!("{name}: {n} mode{} ({} channels in the first)", if n == 1 { "" } else { "s" }, t.channels.len()), vec![id]));
    }
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(&bytes[..])).context("an MVR file is a zip")?;
    let mut xml = String::new();
    zip.by_name("GeneralSceneDescription.xml").context("no GeneralSceneDescription.xml in the MVR file")?.read_to_string(&mut xml)?;
    let fixtures = parse_scene(&xml)?;
    let mut types_by_file: std::collections::HashMap<String, Vec<u32>> = Default::default();
    let output = dmx_output(w);
    let mut added = Vec::new();
    let mut missing = 0;
    for f in &fixtures {
        if !types_by_file.contains_key(&f.gdtf) {
            let with_ext = if f.gdtf.to_ascii_lowercase().ends_with(".gdtf") { f.gdtf.clone() } else { format!("{}.gdtf", f.gdtf) };
            let mut buf = Vec::new();
            let found = zip.by_name(&with_ext).ok().map(|mut e| e.read_to_end(&mut buf)).is_some();
            let ids = if found { read_gdtf(&buf).map(|t| add_types(w, t)).unwrap_or_default() } else { Vec::new() };
            types_by_file.insert(f.gdtf.clone(), ids);
        }
        let ids = &types_by_file[&f.gdtf];
        let types: Vec<&FixtureType> = w.fixture_types.iter().filter(|t| ids.contains(&t.id)).collect();
        let Some(t) = types.iter().find(|t| t.mode == f.mode).or(types.first()).map(|t| (*t).clone()) else {
            missing += 1;
            continue;
        };
        let patch = f.address.map(|(u, a)| (output, u.saturating_sub(1).min(255) as u8, a.clamp(1, 512) as u32));
        added.push(add_head(w, &f.name, &t, f.position, f.aim, patch));
    }
    let mut summary = format!("{} fixture{} from the MVR", added.len(), if added.len() == 1 { "" } else { "s" });
    if missing > 0 {
        summary.push_str(&format!(", {missing} without a GDTF file in it (left out)"));
    }
    Ok((summary, added))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::Write as _;

    /// A small GDTF description: a 16-bit pan/tilt spot, dimmer, shutter (open at 32), RGB,
    /// a zoom from 8 to 40 degrees, and an unknown gobo wheel (default 0) between them.
    pub const DESCRIPTION: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<GDTF DataVersion="1.1">
  <FixtureType Name="Spot" LongName="Test Spot 300" FixtureTypeID="00000000-0000-0000-0000-000000000001">
    <Geometries>
      <Geometry Name="Base"><Axis Name="Yoke"><Axis Name="Head"><Beam Name="Beam" BeamAngle="18.5"/></Axis></Axis></Geometry>
    </Geometries>
    <DMXModes>
      <DMXMode Name="Extended" Geometry="Base">
        <DMXChannels>
          <DMXChannel DMXBreak="1" Offset="1,2" Geometry="Yoke">
            <LogicalChannel Attribute="Pan"><ChannelFunction Attribute="Pan" Default="32768/2" PhysicalFrom="-270" PhysicalTo="270"/></LogicalChannel>
          </DMXChannel>
          <DMXChannel DMXBreak="1" Offset="3,4" Geometry="Head">
            <LogicalChannel Attribute="Tilt"><ChannelFunction Attribute="Tilt" Default="32768/2" PhysicalFrom="-135" PhysicalTo="135"/></LogicalChannel>
          </DMXChannel>
          <DMXChannel DMXBreak="1" Offset="5" Geometry="Beam">
            <LogicalChannel Attribute="Shutter1"><ChannelFunction Attribute="Shutter1" Default="32/1"/></LogicalChannel>
          </DMXChannel>
          <DMXChannel DMXBreak="1" Offset="6" Geometry="Beam">
            <LogicalChannel Attribute="Dimmer"><ChannelFunction Attribute="Dimmer" Default="0/1"/></LogicalChannel>
          </DMXChannel>
          <DMXChannel DMXBreak="1" Offset="7" Geometry="Beam">
            <LogicalChannel Attribute="Gobo1"><ChannelFunction Attribute="Gobo1" Default="0/1"/></LogicalChannel>
          </DMXChannel>
          <DMXChannel DMXBreak="1" Offset="8" Geometry="Beam"><LogicalChannel Attribute="ColorAdd_R"><ChannelFunction Attribute="ColorAdd_R"/></LogicalChannel></DMXChannel>
          <DMXChannel DMXBreak="1" Offset="9" Geometry="Beam"><LogicalChannel Attribute="ColorAdd_G"><ChannelFunction Attribute="ColorAdd_G"/></LogicalChannel></DMXChannel>
          <DMXChannel DMXBreak="1" Offset="10" Geometry="Beam"><LogicalChannel Attribute="ColorAdd_B"><ChannelFunction Attribute="ColorAdd_B"/></LogicalChannel></DMXChannel>
          <DMXChannel DMXBreak="1" Offset="11" Geometry="Beam">
            <LogicalChannel Attribute="Zoom"><ChannelFunction Attribute="Zoom" Default="0/1" PhysicalFrom="8" PhysicalTo="40"/></LogicalChannel>
          </DMXChannel>
          <DMXChannel DMXBreak="1" Offset="None" Geometry="Beam"><LogicalChannel Attribute="NoFeature"/></DMXChannel>
        </DMXChannels>
      </DMXMode>
      <DMXMode Name="Basic" Geometry="Base">
        <DMXChannels>
          <DMXChannel DMXBreak="1" Offset="1" Geometry="Beam"><LogicalChannel Attribute="Dimmer"><ChannelFunction Attribute="Dimmer"/></LogicalChannel></DMXChannel>
        </DMXChannels>
      </DMXMode>
    </DMXModes>
  </FixtureType>
</GDTF>"#;

    fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut out);
            for (name, data) in files {
                z.start_file(*name, zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored)).unwrap();
                z.write_all(data).unwrap();
            }
            z.finish().unwrap();
        }
        out.into_inner()
    }

    pub fn gdtf_bytes() -> Vec<u8> {
        zip_of(&[("description.xml", DESCRIPTION.as_bytes())])
    }

    /// An MVR with two of the test spots: one hanging straight down 5 m up at (1, 2) m, one
    /// on the floor pointing up, on universe 2 at address 101, and one with no GDTF.
    pub fn mvr_bytes() -> Vec<u8> {
        let scene = r#"<?xml version="1.0" encoding="UTF-8"?>
<GeneralSceneDescription verMajor="1" verMinor="5">
  <Scene><Layers><Layer name="Rig"><ChildList>
    <Fixture name="Spot 1" uuid="a">
      <Matrix>{1,0,0}{0,1,0}{0,0,1}{1000,2000,5000}</Matrix>
      <GDTFSpec>Test Spot.gdtf</GDTFSpec><GDTFMode>Extended</GDTFMode>
      <Addresses><Address break="0">1</Address></Addresses>
    </Fixture>
    <Fixture name="Floor spot" uuid="b">
      <Matrix>{1,0,0}{0,-1,0}{0,0,-1}{0,0,0}</Matrix>
      <GDTFSpec>Test Spot</GDTFSpec><GDTFMode>Basic</GDTFMode>
      <Addresses><Address break="0">2.101</Address></Addresses>
    </Fixture>
    <Fixture name="Ghost" uuid="c"><GDTFSpec>Missing.gdtf</GDTFSpec></Fixture>
  </ChildList></Layer></Layers></Scene>
</GeneralSceneDescription>"#;
        zip_of(&[("GeneralSceneDescription.xml", scene.as_bytes()), ("Test Spot.gdtf", &gdtf_bytes())])
    }

    #[test]
    fn a_gdtf_mode_becomes_channels_with_their_ranges_and_defaults() {
        let types = read_gdtf(&gdtf_bytes()).unwrap();
        assert_eq!(types.len(), 2);
        let t = &types[0];
        assert_eq!(t.name, "Test Spot 300 · Extended");
        let kinds: Vec<Channel> = t.channels.iter().map(|c| c.channel).collect();
        use Channel::*;
        assert_eq!(kinds, vec![Pan, PanFine, Tilt, TiltFine, Strobe, Dimmer, Fixed, Red, Green, Blue, Zoom]);
        // Pan's default (half of 16 bits) split coarse and fine; the shutter's open value.
        assert_eq!((t.channels[0].default, t.channels[1].default, t.channels[4].default), (128, 0, 32));
        assert_eq!((t.pan_range, t.tilt_range, t.zoom_range, t.beam_angle), (540.0, 270.0, [8.0, 40.0], 18.5));
        assert_eq!(types[1].channels.len(), 1);
        assert_eq!(dmx_value("1/1", 2), vec![1, 0]);
        assert_eq!(dmx_value("65535/2", 1), vec![255]);
    }

    #[test]
    fn a_custom_head_sends_its_channels_with_the_shutter_open_by_default() {
        let mut w = World::empty();
        let ids = add_types(&mut w, read_gdtf(&gdtf_bytes()).unwrap());
        let t = w.fixture_types[0].clone();
        let head = Head { profile: Profile::Custom(ids[0]), home_pan: 0.0, home_tilt: -90.0, pan_range: t.pan_range, tilt_range: t.tilt_range, zoom_range: t.zoom_range };
        let f = Fixture { dimmer: 1.0, ..Fixture::beam(40.0, [1.0, 0.5, 0.0]) };
        let b = head.dmx(0.0, -90.0, &f, 1.0, &w.fixture_types);
        assert_eq!(b.len(), 11);
        // Centred pan and tilt, shutter at its default (open), full dimmer, the gobo wheel at
        // its default, colour, and the widest zoom.
        assert_eq!(b, vec![128, 0, 128, 0, 32, 255, 0, 255, 128, 0, 255]);
        // Strobing: the shutter channel follows the rate instead.
        let s = head.dmx(0.0, -90.0, &Fixture { strobe: 10.0, ..f.clone() }, 1.0, &w.fixture_types);
        assert_eq!(s[4], 128);
        // A type the world no longer has: nothing.
        assert!(Head { profile: Profile::Custom(99), ..head }.dmx(0.0, -90.0, &f, 1.0, &w.fixture_types).is_empty());
    }

    #[test]
    fn an_mvr_places_aims_and_patches_its_fixtures() {
        let dir = std::env::temp_dir().join(format!("feedback-mvr-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("rig.mvr");
        std::fs::write(&file, mvr_bytes()).unwrap();
        let mut w = World::empty();
        let (summary, added) = import(&file, &mut w, Vec3::ZERO).unwrap();
        assert_eq!(added.len(), 2, "{summary}");
        assert!(summary.contains("1 without"), "{summary}");
        // Both modes of the one GDTF, added once.
        assert_eq!(w.fixture_types.len(), 2);
        let out = &w.outputs[0];
        assert_eq!((out.protocol, out.enabled), (Protocol::ArtNet, false));
        let spot = w.object(added[0]).unwrap();
        // 5 m up (Z up there, Y here), 1 m along x, 2 m along MVR's y (our -z).
        assert_eq!(spot.transform.position, [1.0, 5.0, -2.0]);
        assert!((spot.transform.forward() - Vec3::NEG_Y).length() < 1e-4);
        let Kind::Fixture(f) = &spot.kind else { panic!() };
        let p = f.patch.unwrap();
        assert_eq!((p.output, p.strip, p.start), (out.id, 0, 1));
        assert_eq!(p.head.unwrap().profile, Profile::Custom(w.fixture_types[0].id));
        let floor = w.object(added[1]).unwrap();
        assert!((floor.transform.forward() - Vec3::Y).length() < 1e-4, "{:?}", floor.transform.forward());
        let Kind::Fixture(f) = &floor.kind else { panic!() };
        let p = f.patch.unwrap();
        assert_eq!((p.strip, p.start), (1, 101));
        assert_eq!(p.head.unwrap().profile, Profile::Custom(w.fixture_types[1].id));
        // Aims come back as yaw and pitch that point a transform's forward there.
        for d in [Vec3::new(1.0, -1.0, 0.0), Vec3::new(0.0, -0.5, -1.0), Vec3::new(-1.0, 0.2, 1.0)] {
            let (yaw, pitch) = aim_angles(d);
            let t = Transform { rotation: [yaw, pitch, 0.0], ..Default::default() };
            assert!((t.forward() - d.normalize()).length() < 1e-4, "{d:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
