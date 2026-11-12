//! Starter GLSL nodes. Built-in presets plus any `.glsl` files in the project's `library/`
//! folder (where "Save to library" writes).
//!
//! Directives in a preset's leading comments:
//! - the first `//` line is shown as the description
//! - `// @self N` wires the new node's output back into its own `iChannelN` (feedback)

use std::path::{Path, PathBuf};

pub const LIBRARY_DIR: &str = "library";

#[derive(Clone)]
pub struct Preset {
    pub category: String,
    /// A group within the category ("Blur & Sharpen"), or empty.
    pub subcategory: String,
    pub name: String,
    pub description: String,
    pub source: String,
}

impl Preset {
    /// Input port that should be wired to the node itself, from `// @self N`.
    pub fn self_input(&self) -> Option<usize> {
        self.source.lines().find_map(|l| {
            l.trim().strip_prefix("// @self")?.trim().parse().ok()
        })
    }

    pub fn uses_input0(&self) -> bool {
        self.source.contains("iChannel0") && self.self_input() != Some(0)
    }

    /// Lowercase identifier-ish base for node names.
    pub fn node_name(&self) -> String {
        let s: String = self
            .name
            .to_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        s.trim_matches('_').to_string()
    }
}

fn description_of(source: &str) -> String {
    source
        .lines()
        .next()
        .and_then(|l| l.trim().strip_prefix("//"))
        .map(|d| d.trim().to_string())
        .unwrap_or_default()
}

pub fn builtin() -> Vec<Preset> {
    BUILTIN
        .iter()
        .map(|(category, name, source)| Preset {
            category: category.to_string(),
            subcategory: subcategory(category, name).to_string(),
            name: name.to_string(),
            description: description_of(source),
            source: source.to_string(),
        })
        .collect()
}

/// The built-in presets' groups within their categories, in panel order.
const SUBCATEGORIES: &[(&str, &str, &[&str])] = &[
    ("Generate", "Patterns", &["Gradient", "Gradient Ramp", "Grid", "Rings", "Shapes"]),
    ("Generate", "Noise", &["Noise FBM", "Voronoi"]),
    ("Generate", "Fractals", &["Julia"]),
    ("Generate", "Light", &["Laser"]),
    ("Video", "Sources", &["Camera", "Video File", "Image", "NDI In", "Spout In"]),
    ("Video", "Motion", &["Motion", "Optical Flow", "Flow View"]),
    ("Video", "Effects", &["Chroma Key", "Slit Scan"]),
    ("Color", "Adjust", &["HSV Adjust", "Levels", "Invert"]),
    ("Color", "Map", &["Color Ramp", "Gradient Map"]),
    ("Color", "Reduce", &["Posterize", "Threshold"]),
    ("Composite", "Blend", &["Mix", "Blend Modes", "Masked Blend"]),
    ("Composite", "Key & Mask", &["Luma Key", "Mask"]),
    ("Transform", "Geometry", &["Transform", "Mirror", "Kaleidoscope", "Polar"]),
    ("Transform", "Distort", &["Displace", "Wave Distort"]),
    ("Transform", "Glitch", &["Pixelate", "Pixel Sort"]),
    ("Filter", "Blur & Sharpen", &["Blur", "Sharpen", "Glow"]),
    ("Filter", "Edges", &["Edge Detect"]),
    ("Filter", "Lens & Screen", &["Chromatic Aberration", "CRT"]),
    ("Feedback", "Trails", &["Trails", "Zoom Tunnel", "Smear"]),
    ("Feedback", "Simulations", &["Reaction Diffusion", "Game of Life"]),
];

/// The group a built-in preset is in within its category ("" for none).
pub fn subcategory(category: &str, name: &str) -> &'static str {
    SUBCATEGORIES.iter().find(|(c, _, names)| *c == category && names.contains(&name)).map_or("", |(_, s, _)| s)
}

/// The order of a category's groups in the panel (ungrouped presets come first).
pub fn subcategory_rank(category: &str, sub: &str) -> usize {
    if sub.is_empty() {
        return 0;
    }
    SUBCATEGORIES.iter().filter(|(c, _, _)| *c == category).position(|(_, s, _)| *s == sub).map_or(usize::MAX, |i| i + 1)
}

/// Built-ins followed by the project's own saved presets.
pub fn load(project_dir: &Path) -> Vec<Preset> {
    let mut presets = builtin();
    let mut user: Vec<Preset> = std::fs::read_dir(project_dir.join(LIBRARY_DIR))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "glsl"))
        .filter_map(|e| {
            let source = std::fs::read_to_string(e.path()).ok()?;
            Some(Preset {
                category: "Project".into(),
                subcategory: String::new(),
                name: e.path().file_stem()?.to_string_lossy().into_owned(),
                description: description_of(&source),
                source,
            })
        })
        .collect();
    user.sort_by(|a, b| a.name.cmp(&b.name));
    presets.extend(user);
    presets
}

/// The library that goes with you between projects: `%APPDATA%/feedback/library` (or
/// `~/.config/feedback/library`), with `scripts/` and `devices/`. Shader presets saved from a
/// project stay in that project's `library/`.
pub fn user_dir() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("feedback").join("library"))
}

/// A script to start a Script modulator from.
#[derive(Clone)]
pub struct ScriptPreset {
    pub name: String,
    pub description: String,
    pub source: String,
    pub builtin: bool,
}

/// The `// @segment` line of the Segment presets and how to change it. `{prompt}` is a text
/// control; adding the preset makes one for the node (`Graph::add_prompt_control`).
macro_rules! segment_head {
    () => {
        "// The prompts are the text control named on the @segment line (`;` between several): type\n// into it in the control bar. Add a // @video line to segment a source directly instead.\n// @segment {prompt}\n"
    };
}

/// The body shared by the Segment presets: the segmented picture (`iVideo`, the frame the
/// newest mask was made from) fitted to the frame like `video_source_body`, with its `iMask`
/// shown three ways (`VIEW`), and outputs for probes.
macro_rules! segment_body {
    ($view:literal) => {
        concat!("const float VIEW = ", $view, r#";   // 0 mask (white where found), 1 cutout (video only there), 2 preview (instances tinted), 3 the video as is, in step with the mask
const float SOFT = 1.0;   // 1 soft edges, 0 hard
const float FIT = 1.0;    // 0 stretch, 1 fill the frame (crops), 2 fit inside (bars)
const float MIRROR = 0.0; // 1 flips left-right, like a mirror
const float ZOOM = 1.0;
// iMask: r coverage, g instance (int(g * 255.0 + 0.5), 1..), b prompt (1.. in the order written).
// outputs: amount, x, y, top
vec2 videoUv(vec2 uv) {
    if (MIRROR > 0.5) uv.x = 1.0 - uv.x;
    float frame = iResolution.x / iResolution.y;
    float video = iVideoResolution.x / iVideoResolution.y;
    vec2 scale = vec2(1.0);
    if (FIT > 0.5 && FIT < 1.5) scale = frame > video ? vec2(1.0, video / frame) : vec2(frame / video, 1.0);
    if (FIT >= 1.5) scale = frame > video ? vec2(frame / video, 1.0) : vec2(1.0, video / frame);
    return (uv - 0.5) * scale / ZOOM + 0.5;
}
float coverage(vec2 v) {
    float m = texture(iMask, v).r;
    return SOFT > 0.5 ? m : step(0.5, m);
}
vec3 instanceColor(float i) { return 0.55 + 0.45 * cos(6.2831 * (i * 0.618 + vec3(0.0, 0.33, 0.67))); }
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    if (iVideoResolution.x <= 0.0) {
        float s = step(0.5, fract((fragCoord.x + fragCoord.y) / 48.0 - iTime * 0.5));
        fragColor = vec4(vec3(0.05 + 0.03 * s), 1.0);
        return;
    }
    vec2 v = videoUv(uv);
    if (any(lessThan(v, vec2(0.0))) || any(greaterThan(v, vec2(1.0)))) {
        fragColor = vec4(0.0, 0.0, 0.0, 1.0);
        return;
    }
    float a = coverage(v);
    vec3 video = texture(iVideo, v).rgb;
    if (VIEW < 0.5) {
        fragColor = vec4(vec3(a), 1.0);
    } else if (VIEW < 1.5) {
        fragColor = vec4(video * a, a);
    } else if (VIEW > 2.5) {
        fragColor = vec4(video, 1.0);
    } else {
        ivec2 size = textureSize(iMask, 0);
        ivec2 p = clamp(ivec2(v * vec2(size)), ivec2(0), size - 1);
        float id = floor(texelFetch(iMask, p, 0).g * 255.0 + 0.5);
        // Outline where the instance changes.
        float edge = 0.0;
        for (int k = 0; k < 4; k++) {
            ivec2 o = ivec2(k == 0 ? 2 : k == 1 ? -2 : 0, k == 2 ? 2 : k == 3 ? -2 : 0);
            edge = max(edge, step(0.5, abs(floor(texelFetch(iMask, clamp(p + o, ivec2(0), size - 1), 0).g * 255.0 + 0.5) - id)));
        }
        vec3 tint = id > 0.0 ? mix(video, instanceColor(id), 0.45 * a) : video * 0.6;
        fragColor = vec4(mix(tint, vec3(1.0), edge), 1.0);
    }
}
// How much of the frame the instances cover, their centre (0..1) and their highest point.
void mainOutputs(out vec4 values) {
    float total = 0.0;
    vec2 centre = vec2(0.0);
    float top = 0.0;
    for (int y = 0; y < 16; y++) {
        for (int x = 0; x < 16; x++) {
            vec2 uv = (vec2(x, y) + 0.5) / 16.0;
            vec2 v = videoUv(uv);
            float a = step(0.5, texture(iMask, clamp(v, 0.0, 1.0)).r);
            total += a;
            centre += a * uv;
            if (a > 0.0) top = max(top, uv.y);
        }
    }
    values = vec4(total / 256.0, total > 0.0 ? centre / total : vec2(0.5), top);
}
"#)
    };
}

const BUILTIN_SCRIPTS: &[(&str, &str)] = &[
    ("bounce", crate::script::NEW_SCRIPT),
    ("kuramoto", include_str!("scripts/kuramoto.glsl")),
    ("path", include_str!("../examples/julia-music/scripts/path.glsl")),
];

/// The two kinds of things in the user library.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// `scripts/<name>.glsl`
    Script,
    /// `devices/<name>/` (a small project)
    Device,
}

impl Kind {
    pub fn folder(self) -> &'static str {
        match self {
            Kind::Script => "scripts",
            Kind::Device => "devices",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Script => "script",
            Kind::Device => "device",
        }
    }
}

fn root() -> anyhow::Result<PathBuf> {
    user_dir().ok_or_else(|| anyhow::anyhow!("no library folder"))
}

/// Where an item called `name` lives under `root`.
fn item_path(root: &Path, kind: Kind, name: &str) -> PathBuf {
    let dir = root.join(kind.folder());
    match kind {
        Kind::Script => dir.join(format!("{}.glsl", file_name(name))),
        Kind::Device => dir.join(file_name(name)),
    }
}

/// Built-in scripts, then yours (`<library>/scripts/*.glsl`), by name.
pub fn scripts() -> Vec<ScriptPreset> {
    let mut list: Vec<ScriptPreset> = BUILTIN_SCRIPTS
        .iter()
        .map(|(name, source)| ScriptPreset {
            name: name.to_string(),
            description: description_of(source),
            source: source.to_string(),
            builtin: true,
        })
        .collect();
    if let Some(root) = user_dir() {
        list.extend(user_scripts(&root));
    }
    list
}

fn user_scripts(root: &Path) -> Vec<ScriptPreset> {
    let mut user: Vec<ScriptPreset> = std::fs::read_dir(root.join(Kind::Script.folder()))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "glsl"))
        .filter_map(|e| {
            let source = std::fs::read_to_string(e.path()).ok()?;
            Some(ScriptPreset {
                name: e.path().file_stem()?.to_string_lossy().into_owned(),
                description: description_of(&source),
                source,
                builtin: false,
            })
        })
        .collect();
    user.sort_by(|a, b| a.name.cmp(&b.name));
    user
}

/// Saves a script to the user library (replacing one of the same name).
pub fn save_script(name: &str, source: &str) -> anyhow::Result<PathBuf> {
    let path = item_path(&root()?, Kind::Script, name);
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(&path, source)?;
    Ok(path)
}

/// A saved device: a folder holding a small project.
#[derive(Clone)]
pub struct DevicePreset {
    pub name: String,
    pub dir: PathBuf,
    /// Its face: the names of the controls it shows when its track is focused.
    pub controls: Vec<String>,
}

/// Your saved devices (`<library>/devices/<name>/`), by name.
pub fn devices() -> Vec<DevicePreset> {
    user_dir().map(|root| devices_in(&root)).unwrap_or_default()
}

fn devices_in(root: &Path) -> Vec<DevicePreset> {
    let mut list: Vec<DevicePreset> = std::fs::read_dir(root.join(Kind::Device.folder()))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join(crate::graph::PROJECT_FILE).exists())
        .map(|e| DevicePreset {
            name: e.file_name().to_string_lossy().into_owned(),
            controls: face_of(&e.path()),
            dir: e.path(),
        })
        .collect();
    list.sort_by(|a, b| a.name.cmp(&b.name));
    list
}

/// The control names of a saved device's face, read straight from its project.json (the
/// list is built when the library changes, not every frame). A project with no device in it
/// comes in whole, so its face is every control.
fn face_of(dir: &Path) -> Vec<String> {
    let Ok(json) = std::fs::read_to_string(dir.join(crate::graph::PROJECT_FILE)) else { return Vec::new() };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&json) else { return Vec::new() };
    let params = v["params"].as_array().cloned().unwrap_or_default();
    let name_of = |id: &serde_json::Value| {
        params.iter().find(|p| p["id"] == *id).and_then(|p| p["name"].as_str()).map(str::to_string)
    };
    match v["devices"].get(0) {
        Some(d) => d["controls"].as_array().into_iter().flatten().filter_map(name_of).collect(),
        None => params.iter().filter_map(|p| p["name"].as_str().map(str::to_string)).collect(),
    }
}

/// Where a device called `name` is saved (an existing one of that name is replaced).
pub fn device_dir(name: &str) -> anyhow::Result<PathBuf> {
    Ok(item_path(&root()?, Kind::Device, name))
}

/// The folder holding one kind of item (made if it isn't there yet), for "open folder".
pub fn folder(kind: Kind) -> anyhow::Result<PathBuf> {
    let dir = root()?.join(kind.folder());
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Opens a folder in the system's file manager.
pub fn open_folder(dir: &Path) -> anyhow::Result<()> {
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(program).arg(dir).spawn()?;
    Ok(())
}

/// Deletes one of your scripts or devices: it moves to `<library>/trash/` (replacing whatever
/// of the same name was there), so a slip can be undone by hand. Returns where it went.
pub fn delete(kind: Kind, name: &str) -> anyhow::Result<PathBuf> {
    delete_in(&root()?, kind, name)
}

fn delete_in(root: &Path, kind: Kind, name: &str) -> anyhow::Result<PathBuf> {
    if kind == Kind::Script && is_builtin_script(name) && !item_path(root, kind, name).exists() {
        anyhow::bail!("{name} is built in");
    }
    let from = item_path(root, kind, name);
    if !from.exists() {
        anyhow::bail!("there's no {} called {name} in the library", kind.label());
    }
    let to = root.join("trash").join(kind.folder()).join(from.file_name().unwrap());
    std::fs::create_dir_all(to.parent().unwrap())?;
    if to.is_dir() {
        std::fs::remove_dir_all(&to)?;
    } else if to.exists() {
        std::fs::remove_file(&to)?;
    }
    std::fs::rename(&from, &to)?;
    Ok(to)
}

/// Renames one of your scripts or devices (a device's own name inside it follows). Refuses a
/// name that's taken, or a built-in script's. Returns the new name (made file-safe).
pub fn rename(kind: Kind, old: &str, new: &str) -> anyhow::Result<String> {
    rename_in(&root()?, kind, old, new)
}

fn rename_in(root: &Path, kind: Kind, old: &str, new: &str) -> anyhow::Result<String> {
    let new = file_name(new);
    let from = item_path(root, kind, old);
    let to = item_path(root, kind, &new);
    if !from.exists() {
        anyhow::bail!("there's no {} called {old} in the library", kind.label());
    }
    if new == old {
        return Ok(new);
    }
    if kind == Kind::Script && is_builtin_script(&new) {
        anyhow::bail!("{new} is the name of a built-in script");
    }
    // A change of case only is the same file on Windows and macOS.
    if to.exists() && new.to_lowercase() != old.to_lowercase() {
        anyhow::bail!("there's already a {} called {new}", kind.label());
    }
    std::fs::rename(&from, &to)?;
    if kind == Kind::Device {
        // The name it comes in as.
        let file = to.join(crate::graph::PROJECT_FILE);
        if let Ok(mut v) = std::fs::read_to_string(&file).map_err(anyhow::Error::from).and_then(|j| Ok(serde_json::from_str::<serde_json::Value>(&j)?)) {
            if let Some(d) = v.get_mut("devices").and_then(|d| d.get_mut(0)) {
                d["name"] = serde_json::Value::String(new.clone());
                std::fs::write(&file, serde_json::to_string_pretty(&v)?)?;
            }
        }
    }
    Ok(new)
}

fn is_builtin_script(name: &str) -> bool {
    BUILTIN_SCRIPTS.iter().any(|(n, _)| n.eq_ignore_ascii_case(name))
}

/// A name safe to use as a file name.
fn file_name(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' || c == ' ' { c } else { '_' }).collect();
    let s = s.trim().to_string();
    if s.is_empty() { "untitled".into() } else { s }
}

pub fn save(project_dir: &Path, name: &str, source: &str) -> anyhow::Result<std::path::PathBuf> {
    let dir = project_dir.join(LIBRARY_DIR);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{name}.glsl"));
    std::fs::write(&path, source)?;
    Ok(path)
}

/// The body shared by the video source presets: fits `iVideo` to the frame, with a dim
/// moving pattern until the source delivers its first frame.
macro_rules! video_source_body {
    () => {
        r#"const float FIT = 1.0;    // 0 stretch, 1 fill the frame (crops), 2 fit inside (bars)
const float MIRROR = 0.0; // 1 flips left-right, like a mirror
const float ZOOM = 1.0;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    if (iVideoResolution.x <= 0.0) {
        // Waiting for the source (its status is shown above the code).
        float s = step(0.5, fract((fragCoord.x + fragCoord.y) / 48.0 - iTime * 0.5));
        fragColor = vec4(vec3(0.05 + 0.03 * s), 1.0);
        return;
    }
    if (MIRROR > 0.5) uv.x = 1.0 - uv.x;
    float frame = iResolution.x / iResolution.y;
    float video = iVideoResolution.x / iVideoResolution.y;
    vec2 scale = vec2(1.0);
    if (FIT > 0.5 && FIT < 1.5) scale = frame > video ? vec2(1.0, video / frame) : vec2(frame / video, 1.0);
    if (FIT >= 1.5) scale = frame > video ? vec2(frame / video, 1.0) : vec2(1.0, video / frame);
    vec2 v = (uv - 0.5) * scale / ZOOM + 0.5;
    bool inside = all(greaterThanEqual(v, vec2(0.0))) && all(lessThanEqual(v, vec2(1.0)));
    fragColor = inside ? vec4(texture(iVideo, v).rgb, 1.0) : vec4(0.0, 0.0, 0.0, 1.0);
}
"#
    };
}

const BUILTIN: &[(&str, &str, &str)] = &[
    // ---------------------------------------------------------------- Generate
    ("Generate", "Gradient", r#"// Animated two-colour gradient. Tweak the colours and angle.
const vec3 COLOR_A = vec3(0.05, 0.10, 0.35);
const vec3 COLOR_B = vec3(0.95, 0.35, 0.20);
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    float a = iTime * 0.2;
    float t = dot(uv - 0.5, vec2(cos(a), sin(a))) + 0.5;
    fragColor = vec4(mix(COLOR_A, COLOR_B, clamp(t, 0.0, 1.0)), 1.0);
}
"#),
    ("Generate", "Gradient Ramp", r#"// A gradient through four colour stops: linear, radial, angular or diamond.
const vec3 COLOR0 = vec3(0.05, 0.10, 0.35);  const float POS0 = 0.0;
const vec3 COLOR1 = vec3(0.20, 0.60, 0.85);  const float POS1 = 0.4;
const vec3 COLOR2 = vec3(0.95, 0.80, 0.45);  const float POS2 = 0.75;
const vec3 COLOR3 = vec3(0.95, 0.35, 0.20);  const float POS3 = 1.0;
const float SHAPE = 0.0;    // 0 linear, 1 radial, 2 angular (around the centre), 3 diamond
const float ANGLE = 0.0;    // degrees: the direction (linear) or where the seam starts (angular)
const vec2 CENTER = vec2(0.5, 0.5);
const float SCALE = 1.0;    // below 1 the ramp ends sooner
const float BLEND = 1.0;    // between stops: 0 hard steps, 1 linear, 2 smooth
const float REPEAT = 0.0;   // 0 holds the end colours, 1 repeats the ramp, 2 mirrors it back and forth
const float SPEED = 0.0;    // ramps per second, sliding the stops along
vec3 between(vec3 a, vec3 b, float p0, float p1, float t) {
    float f = clamp((t - p0) / max(p1 - p0, 1e-5), 0.0, 1.0);
    if (BLEND < 0.5) f = step(1.0, f);
    else if (BLEND > 1.5) f = smoothstep(0.0, 1.0, f);
    return mix(a, b, f);
}
vec3 ramp(float t) {
    if (t <= POS0) return COLOR0;
    if (t < POS1) return between(COLOR0, COLOR1, POS0, POS1, t);
    if (t < POS2) return between(COLOR1, COLOR2, POS1, POS2, t);
    if (t < POS3) return between(COLOR2, COLOR3, POS2, POS3, t);
    return COLOR3;
}
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    float aspect = iResolution.x / iResolution.y;
    vec2 p = fragCoord / iResolution.xy - CENTER;
    p.x *= aspect;
    float a = radians(ANGLE);
    vec2 dir = vec2(cos(a), sin(a));
    float t;
    if (SHAPE < 0.5) {
        // 0 on one edge of the frame, 1 on the opposite edge, along dir.
        float reach = 0.5 * (abs(dir.x) * aspect + abs(dir.y));
        t = dot(p, dir) / (2.0 * reach) + 0.5;
    } else if (SHAPE < 1.5) {
        t = length(p) / (0.5 * length(vec2(aspect, 1.0)));
    } else if (SHAPE < 2.5) {
        t = fract(atan(p.y, p.x) / 6.2831853 - ANGLE / 360.0);
    } else {
        t = (abs(p.x) + abs(p.y)) / (0.5 * (aspect + 1.0));
    }
    t = t / SCALE + iTime * SPEED;
    if (REPEAT > 1.5) t = 1.0 - abs(fract(t * 0.5) * 2.0 - 1.0);
    else if (REPEAT > 0.5) t = fract(t);
    else t = clamp(t, 0.0, 1.0);
    fragColor = vec4(ramp(t), 1.0);
}
"#),
    ("Generate", "Noise FBM", r#"// Fractal value noise, drifting. Good as a displacement or mask source.
const float SCALE = 4.0;
float hash(vec2 p) { return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453); }
float noise(vec2 p) {
    vec2 i = floor(p);
    vec2 f = fract(p);
    vec2 u = f * f * (3.0 - 2.0 * f);
    return mix(mix(hash(i), hash(i + vec2(1.0, 0.0)), u.x),
               mix(hash(i + vec2(0.0, 1.0)), hash(i + vec2(1.0, 1.0)), u.x), u.y);
}
float fbm(vec2 p) {
    float v = 0.0;
    float a = 0.5;
    for (int i = 0; i < 6; i++) {
        v += a * noise(p);
        p = p * 2.03 + vec2(1.7, 9.2);
        a *= 0.5;
    }
    return v;
}
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.y * SCALE;
    float n = fbm(uv + vec2(iTime * 0.15, iTime * 0.05) + fbm(uv + iTime * 0.1));
    fragColor = vec4(vec3(n), 1.0);
}
"#),
    ("Generate", "Voronoi", r#"// Animated cellular (Voronoi) pattern: r = distance to edge, g = cell id.
const float SCALE = 6.0;
vec2 hash2(vec2 p) {
    p = vec2(dot(p, vec2(127.1, 311.7)), dot(p, vec2(269.5, 183.3)));
    return fract(sin(p) * 43758.5453);
}
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 p = fragCoord / iResolution.y * SCALE;
    vec2 i = floor(p);
    vec2 f = fract(p);
    float d1 = 8.0;
    float d2 = 8.0;
    float id = 0.0;
    for (int y = -1; y <= 1; y++) {
        for (int x = -1; x <= 1; x++) {
            vec2 g = vec2(float(x), float(y));
            vec2 o = hash2(i + g);
            o = 0.5 + 0.5 * sin(iTime + 6.2831 * o);
            float d = length(g + o - f);
            if (d < d1) { d2 = d1; d1 = d; id = hash2(i + g).x; }
            else if (d < d2) { d2 = d; }
        }
    }
    float edge = smoothstep(0.0, 0.08, d2 - d1);
    vec3 col = (0.5 + 0.5 * cos(6.2831 * id + vec3(0.0, 2.0, 4.0))) * edge;
    fragColor = vec4(col, 1.0);
}
"#),
    ("Generate", "Grid", r#"// Scrolling checkerboard with grid lines.
const float CELLS = 12.0;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.y * CELLS + vec2(iTime * 0.5, 0.0);
    vec2 c = floor(uv);
    float checker = mod(c.x + c.y, 2.0);
    vec2 f = abs(fract(uv) - 0.5);
    float line = smoothstep(0.47, 0.5, max(f.x, f.y));
    fragColor = vec4(vec3(0.15 + 0.6 * checker) + line, 1.0);
}
"#),
    ("Generate", "Rings", r#"// Concentric rings pulsing outward.
const float FREQ = 30.0;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 p = (fragCoord - 0.5 * iResolution.xy) / iResolution.y;
    float r = length(p);
    float v = 0.5 + 0.5 * sin(r * FREQ - iTime * 4.0);
    vec3 col = 0.5 + 0.5 * cos(r * 6.0 - iTime + vec3(0.0, 2.0, 4.0));
    fragColor = vec4(col * smoothstep(0.3, 0.7, v), 1.0);
}
"#),
    ("Generate", "Shapes", r#"// Signed-distance shapes: a rounded box morphing into a circle.
float sdBox(vec2 p, vec2 b, float r) {
    vec2 q = abs(p) - b + r;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 p = (fragCoord - 0.5 * iResolution.xy) / iResolution.y;
    float a = iTime * 0.5;
    p = mat2(cos(a), -sin(a), sin(a), cos(a)) * p;
    float m = 0.5 + 0.5 * sin(iTime);
    float d = sdBox(p, vec2(0.25), 0.25 * m);
    float fill = smoothstep(0.004, 0.0, d);
    float outline = smoothstep(0.004, 0.0, abs(d - 0.05) - 0.004);
    fragColor = vec4(vec3(fill) + vec3(0.3, 0.6, 1.0) * outline, 1.0);
}
"#),
    ("Generate", "Julia", r#"// Animated Julia set fractal.
const int ITER = 96;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 z = 1.4 * (fragCoord - 0.5 * iResolution.xy) / iResolution.y;
    vec2 c = 0.7885 * vec2(cos(iTime * 0.2), sin(iTime * 0.2));
    float n = 0.0;
    for (int i = 0; i < ITER; i++) {
        z = vec2(z.x * z.x - z.y * z.y, 2.0 * z.x * z.y) + c;
        if (dot(z, z) > 16.0) break;
        n += 1.0;
    }
    float t = n / float(ITER);
    vec3 col = 0.5 + 0.5 * cos(3.0 + t * 12.0 + vec3(0.0, 0.6, 1.0));
    fragColor = vec4(col * step(t, 0.999), 1.0);
}
"#),
    ("Generate", "Laser", r#"// A fan of laser beams sweeping through haze from a source at the bottom, pulsing on the beat.
const vec3 COLOR = vec3(0.1, 1.0, 0.25);
const float BEAMS = 7.0;
const float SPREAD = 0.9;
const float SWEEP = 0.5;
const float WIDTH = 0.0015;
const float HAZE = 0.6;
const float PULSE = 0.5;
float hash(vec2 p) { return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453); }
float noise(vec2 p) {
    vec2 i = floor(p);
    vec2 f = fract(p);
    vec2 u = f * f * (3.0 - 2.0 * f);
    return mix(mix(hash(i), hash(i + vec2(1.0, 0.0)), u.x),
               mix(hash(i + vec2(0.0, 1.0)), hash(i + vec2(1.0, 1.0)), u.x), u.y);
}
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 p = (fragCoord - vec2(0.5 * iResolution.x, 0.0)) / iResolution.y;
    vec2 src = vec2(0.0, 0.02);
    // Smoke drifting up: the beams only show where they hit it.
    float smoke = noise(p * 3.0 + vec2(0.0, -iTime * 0.2)) * 0.6 + noise(p * 9.0 - iTime * 0.3) * 0.4;
    float haze = mix(1.0, smoke * 1.6, HAZE);
    float beat = fract(iBeat);
    float pulse = 1.0 - PULSE * (1.0 - exp(-beat * 4.0));
    float sweep = SPREAD * 0.35 * sin(iBeat * 3.14159265 * SWEEP);
    vec3 col = vec3(0.0);
    for (int i = 0; i < 16; i++) {
        float fi = float(i);
        if (fi >= BEAMS) break;
        float t = BEAMS > 1.0 ? fi / (BEAMS - 1.0) - 0.5 : 0.0;
        // Alternate beams sweep against each other.
        float a = t * SPREAD * 2.0 + sweep * (mod(fi, 2.0) < 0.5 ? 1.0 : -1.0);
        vec2 dir = vec2(sin(a), cos(a));
        vec2 q = p - src;
        float along = dot(q, dir);
        if (along < 0.0) continue;
        float d = abs(q.x * dir.y - q.y * dir.x);
        // Beams spread slightly and fade with distance.
        float w = WIDTH * (1.0 + along * 2.0);
        float fall = exp(-along * 0.6);
        float core = exp(-d * d / (w * w));
        float glow = w * 6.0 / (d + w * 6.0);
        float flick = 0.85 + 0.15 * hash(vec2(fi, floor(iTime * 30.0)));
        col += (core * vec3(1.0) * 0.8 + core * COLOR + glow * glow * COLOR * 0.35 * haze) * fall * flick;
    }
    // The aperture.
    float r = length(p - src);
    col += COLOR * 0.02 / (r + 0.01) + vec3(1.0) * smoothstep(0.012, 0.0, r);
    col += COLOR * 0.04 * smoke * HAZE;
    col *= pulse;
    // Soft tone map so overlapping beams saturate to white instead of clipping.
    fragColor = vec4(1.0 - exp(-col * 1.5), 1.0);
}
"#),
    // ---------------------------------------------------------------- Audio
    ("Audio", "Spectrum Bars", r#"// Frequency bars from the audio input (iAudio row 0 = spectrum).
const float BARS = 64.0;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    float bar = floor(uv.x * BARS) / BARS;
    // Log-ish frequency spread so the bass doesn't hog the left edge.
    float f = texture(iAudio, vec2(pow(bar, 2.0) * 0.8 + 0.002, 0.25)).r;
    float inBar = step(fract(uv.x * BARS), 0.85) * step(uv.y, f);
    vec3 col = mix(vec3(0.1, 0.8, 1.0), vec3(1.0, 0.2, 0.5), uv.y);
    fragColor = vec4(col * inBar, 1.0);
}
"#),
    ("Audio", "Oscilloscope", r#"// Waveform line from the audio input (iAudio row 1 = waveform).
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    float w = texture(iAudio, vec2(uv.x, 0.75)).r;
    float d = abs(uv.y - w);
    float line = smoothstep(0.012, 0.0, d) + 0.3 * smoothstep(0.06, 0.0, d);
    fragColor = vec4(vec3(0.3, 1.0, 0.6) * line, 1.0);
}
"#),
    ("Audio", "Bass Blob", r#"// A blob whose size follows the low end of the spectrum.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 p = (fragCoord - 0.5 * iResolution.xy) / iResolution.y;
    float bass = 0.0;
    for (int i = 0; i < 8; i++) {
        bass += texture(iAudio, vec2((float(i) + 0.5) / 512.0, 0.25)).r;
    }
    bass /= 8.0;
    float a = atan(p.y, p.x);
    float r = 0.12 + 0.25 * bass + 0.03 * sin(a * 6.0 + iTime * 3.0) * bass;
    float d = length(p) - r;
    vec3 col = mix(vec3(1.0, 0.3, 0.2), vec3(1.0, 0.9, 0.3), bass);
    fragColor = vec4(col * smoothstep(0.01, 0.0, d) + col * 0.02 / max(d, 0.01), 1.0);
}
"#),
    // ---------------------------------------------------------------- Video
    ("Video", "Image", r#"// A picture file (PNG, JPEG, BMP, GIF, WebP), fitted to the frame; transparency is kept.
// Choose the file above the code, or drop one on the graph. It reloads when the file changes.
// @video image:
const float FIT = 2.0;    // 0 stretch, 1 fill the frame (crops), 2 fit inside (transparent bars)
const float MIRROR = 0.0; // 1 flips left-right
const float ZOOM = 1.0;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    if (iVideoResolution.x <= 0.0) {
        // Waiting for the picture (its status is shown above the code).
        float s = step(0.5, fract((fragCoord.x + fragCoord.y) / 48.0 - iTime * 0.5));
        fragColor = vec4(vec3(0.05 + 0.03 * s), 1.0);
        return;
    }
    if (MIRROR > 0.5) uv.x = 1.0 - uv.x;
    float frame = iResolution.x / iResolution.y;
    float pic = iVideoResolution.x / iVideoResolution.y;
    vec2 scale = vec2(1.0);
    if (FIT > 0.5 && FIT < 1.5) scale = frame > pic ? vec2(1.0, pic / frame) : vec2(frame / pic, 1.0);
    if (FIT >= 1.5) scale = frame > pic ? vec2(frame / pic, 1.0) : vec2(1.0, pic / frame);
    vec2 v = (uv - 0.5) * scale / ZOOM + 0.5;
    bool inside = all(greaterThanEqual(v, vec2(0.0))) && all(lessThanEqual(v, vec2(1.0)));
    fragColor = inside ? texture(iVideo, v) : vec4(0.0);
}
"#),
    ("Video", "Camera", concat!("// A camera, fitted to the frame. Pick the source above the code.\n// @video camera\n", video_source_body!())),
    ("Video", "Video File", concat!("// A video file, looping in real time. Choose the file above the code.\n// @video file:\n", video_source_body!())),
    ("Video", "NDI In", concat!("// Video from an NDI source on the network (OBS, a phone, another machine).\n// @video ndi\n", video_source_body!())),
    ("Video", "Spout In", concat!("// Video shared by a Spout sender on this PC (TouchDesigner, Resolume, OBS).\n// @video spout\n", video_source_body!())),
    ("Video", "Motion", r#"// Lights up what moved since the last frame of iChannel0 (wire a camera in); outputs motion per side.
// @self 1
// outputs: left, right, bottom, top
// Alpha keeps this frame's brightness so the next frame can compare against it.
const vec3 COLOR = vec3(1.0, 0.35, 0.1);
const float GAIN = 6.0;
const float DIM = 0.35;
float luma(vec3 c) { return dot(c, vec3(0.299, 0.587, 0.114)); }
float moved(vec2 uv) {
    return abs(luma(texture(iChannel0, uv).rgb) - texture(iChannel1, uv).a);
}
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec3 src = texture(iChannel0, uv).rgb;
    float m = clamp(moved(uv) * GAIN - 0.1, 0.0, 1.0);
    fragColor = vec4(mix(src * DIM, COLOR, m), luma(src));
}
// How much moved in each half of the frame, 0..1, for probes.
void mainOutputs(out vec4 values) {
    vec4 sum = vec4(0.0);
    for (int y = 0; y < 12; y++) {
        for (int x = 0; x < 12; x++) {
            vec2 uv = (vec2(x, y) + 0.5) / 12.0;
            float m = clamp(moved(uv) * GAIN - 0.1, 0.0, 1.0);
            sum += m * vec4(step(uv.x, 0.5), step(0.5, uv.x), step(uv.y, 0.5), step(0.5, uv.y));
        }
    }
    values = clamp(sum / 72.0 * 3.0, 0.0, 1.0);
}
"#),
    ("Video", "Optical Flow", r#"// Where things in iChannel0 are moving (Lucas-Kanade): red/green = motion, for Displace.
// @self 1
// Wire a camera or video into iChannel0; iChannel1 is this node's last frame (its alpha keeps
// last frame's brightness). Red/green are the motion, 0.5 = still, scaled by SCALE: feed this
// into Displace's iChannel1 to push a picture along the motion, or into Flow View to see it.
// outputs: speed, x, y (0.5 = still)
const float SPACING = 2.0;  // pixels between the 5x5 samples each pixel looks at (bigger: faster motion, coarser)
const float SCALE = 0.02;   // output per pixel per frame of motion (0.02: 25 px/frame fills the range)
const float SMOOTH = 0.5;   // 0 raw, 0.9 very steady over time
const float FLOOR = 0.0005; // motion in flat areas is ignored below this much texture
float lum(vec2 uv) { return dot(texture(iChannel0, uv).rgb, vec3(0.299, 0.587, 0.114)); }
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 px = 1.0 / iResolution.xy;
    vec2 uv = fragCoord * px;
    vec2 dx = vec2(SPACING * px.x, 0.0), dy = vec2(0.0, SPACING * px.y);
    // Least squares over the patch: [sum IxIx sum IxIy; sum IxIy sum IyIy] v = -[sum IxIt; sum IyIt].
    float xx = 0.0, xy = 0.0, yy = 0.0, xt = 0.0, yt = 0.0;
    for (int j = -2; j <= 2; j++) {
        for (int i = -2; i <= 2; i++) {
            vec2 q = uv + vec2(float(i)) * dx + vec2(float(j)) * dy;
            float ix = (lum(q + dx) - lum(q - dx)) * 0.5;
            float iy = (lum(q + dy) - lum(q - dy)) * 0.5;
            float it = lum(q) - texture(iChannel1, q).a;
            xx += ix * ix; xy += ix * iy; yy += iy * iy;
            xt += ix * it; yt += iy * it;
        }
    }
    float det = xx * yy - xy * xy;
    vec2 v = vec2(0.0);
    if (det > FLOOR * FLOOR) {
        // In samples per frame; times SPACING for pixels.
        v = -vec2(yy * xt - xy * yt, xx * yt - xy * xt) / det * SPACING;
    }
    vec2 flow = clamp(0.5 + v * SCALE, 0.0, 1.0);
    flow = mix(flow, texture(iChannel1, uv).rg, iFrame < 2 ? 0.0 : SMOOTH);
    fragColor = vec4(flow, 0.5, lum(uv));
}
// The average motion over the frame, for probes.
void mainOutputs(out vec4 values) {
    vec2 sum = vec2(0.0);
    for (int y = 0; y < 8; y++) {
        for (int x = 0; x < 8; x++) {
            sum += texture(iChannel1, (vec2(x, y) + 0.5) / 8.0).rg - 0.5;
        }
    }
    vec2 m = sum / 64.0;
    values = vec4(clamp(length(m) * 8.0, 0.0, 1.0), clamp(m * 4.0 + 0.5, 0.0, 1.0), 0.0);
}
"#),
    ("Video", "Flow View", r#"// Shows Optical Flow's motion as colour: the hue is the direction, the brightness the speed.
// Wire Optical Flow into iChannel0.
const float GAIN = 6.0;
vec3 hue(float h) { return clamp(abs(mod(h * 6.0 + vec3(0.0, 4.0, 2.0), 6.0) - 3.0) - 1.0, 0.0, 1.0); }
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 f = texture(iChannel0, fragCoord / iResolution.xy).rg - 0.5;
    float speed = clamp(length(f) * GAIN, 0.0, 1.0);
    fragColor = vec4(hue(atan(f.y, f.x) / 6.2831853 + 0.5) * speed, 1.0);
}
"#),
    ("Video", "Slit Scan", r#"// Time smear: each frame slides the picture along and paints a fresh slit of iChannel0 at the edge.
// @self 1
const float SPEED = 2.0;      // pixels per frame
const float VERTICAL = 0.0;   // 1 slides upward instead of to the left
const float SLIT = 0.5;       // where in the source the slit is taken, 0..1
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec2 px = 1.0 / iResolution.xy;
    bool vertical = VERTICAL > 0.5;
    float along = vertical ? 1.0 - uv.y : uv.x;
    float edge = vertical ? SPEED * px.y : SPEED * px.x;
    if (along > 1.0 - edge) {
        // The newest slit, taken from the source's centre line.
        vec2 s = vertical ? vec2(uv.x, SLIT) : vec2(SLIT, uv.y);
        fragColor = vec4(texture(iChannel0, s).rgb, 1.0);
    } else {
        vec2 shift = vertical ? vec2(0.0, -SPEED * px.y) : vec2(SPEED * px.x, 0.0);
        fragColor = texture(iChannel1, uv + shift);
    }
}
"#),
    ("Video", "Chroma Key", r#"// Green screen: shows iChannel1 wherever iChannel0 is close to KEY.
const vec3 KEY = vec3(0.1, 0.8, 0.2);
const float THRESHOLD = 0.25;
const float SOFTNESS = 0.1;
const float SPILL = 0.5;      // pulls green spill out of the edges
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec3 fg = texture(iChannel0, uv).rgb;
    vec3 bg = texture(iChannel1, uv).rgb;
    // Compare colour, not brightness, so shadows on the screen still key.
    vec2 cfg = vec2(fg.r - fg.g, fg.b - fg.g);
    vec2 ckey = vec2(KEY.r - KEY.g, KEY.b - KEY.g);
    float d = length(cfg - ckey);
    float a = smoothstep(THRESHOLD, THRESHOLD + SOFTNESS, d);
    float g = max(fg.r, fg.b);
    fg.g = mix(fg.g, min(fg.g, g), SPILL * (1.0 - a));
    fragColor = vec4(mix(bg, fg, a), 1.0);
}
"#),
    // ---------------------------------------------------------------- Color
    // ---------------------------------------------------------------- Segment
    ("Segment", "Segment Mask", concat!("// A mask of everything matching the prompts in the picture wired into iChannel0: white where\n// found. Wire the mask into a Composite's mask input (Mask, Masked Blend).\n", segment_head!(), segment_body!("0.0"))),
    ("Segment", "Segment Cutout", concat!("// Only the parts of the picture wired into iChannel0 that match the prompts, on black (alpha\n// is the mask).\n", segment_head!(), segment_body!("1.0"))),
    ("Segment", "Segment Preview", concat!("// Each instance matching the prompts in the picture wired into iChannel0, tinted and outlined,\n// to see what the model finds.\n", segment_head!(), segment_body!("2.0"))),
    ("Color", "HSV Adjust", r#"// Hue, saturation and value of iChannel0. Leaves alpha alone; 0/1/1 changes nothing.
const float HUE = 0.0;         // hue offset in turns (0.5 swaps to the opposite colours)
const float HUE_SPEED = 0.0;   // turns per second, to cycle the hue
const float SATURATION = 1.0;  // 0 grey, 1 as is, above 1 more vivid
const float VALUE = 1.0;       // brightness multiplier
const float GAMMA = 1.0;       // above 1 lifts the darks, below 1 deepens them
vec3 rgb2hsv(vec3 c) {
    vec4 K = vec4(0.0, -1.0 / 3.0, 2.0 / 3.0, -1.0);
    vec4 p = mix(vec4(c.bg, K.wz), vec4(c.gb, K.xy), step(c.b, c.g));
    vec4 q = mix(vec4(p.xyw, c.r), vec4(c.r, p.yzx), step(p.x, c.r));
    float d = q.x - min(q.w, q.y);
    return vec3(abs(q.z + (q.w - q.y) / (6.0 * d + 1e-10)), d / (q.x + 1e-10), q.x);
}
vec3 hsv2rgb(vec3 c) {
    vec3 p = abs(fract(c.xxx + vec3(1.0, 2.0 / 3.0, 1.0 / 3.0)) * 6.0 - 3.0);
    return c.z * mix(vec3(1.0), clamp(p - 1.0, 0.0, 1.0), c.y);
}
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec4 src = texture(iChannel0, fragCoord / iResolution.xy);
    vec3 hsv = rgb2hsv(max(src.rgb, 0.0));
    hsv.x = fract(hsv.x + HUE + iTime * HUE_SPEED);
    hsv.y = clamp(hsv.y * SATURATION, 0.0, 1.0);
    hsv.z = pow(hsv.z, 1.0 / GAMMA) * VALUE;
    fragColor = vec4(hsv2rgb(hsv), src.a);
}
"#),
    ("Color", "Levels", r#"// Black/white point, gamma and contrast for iChannel0.
const float BLACK = 0.05;
const float WHITE = 0.95;
const float GAMMA = 1.0;
const float CONTRAST = 1.2;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec3 c = texture(iChannel0, fragCoord / iResolution.xy).rgb;
    c = clamp((c - BLACK) / (WHITE - BLACK), 0.0, 1.0);
    c = pow(c, vec3(1.0 / GAMMA));
    c = (c - 0.5) * CONTRAST + 0.5;
    fragColor = vec4(c, 1.0);
}
"#),
    ("Color", "Invert", r#"// Inverts iChannel0.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec3 c = texture(iChannel0, fragCoord / iResolution.xy).rgb;
    fragColor = vec4(1.0 - c, 1.0);
}
"#),
    ("Color", "Posterize", r#"// Quantises iChannel0 to a few levels per channel.
const float LEVELS = 5.0;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec3 c = texture(iChannel0, fragCoord / iResolution.xy).rgb;
    fragColor = vec4(floor(c * LEVELS + 0.5) / LEVELS, 1.0);
}
"#),
    ("Color", "Gradient Map", r#"// Maps iChannel0's brightness through a cosine palette.
const vec3 A = vec3(0.5, 0.5, 0.5);
const vec3 B = vec3(0.5, 0.5, 0.5);
const vec3 C = vec3(1.0, 1.0, 1.0);
const vec3 D = vec3(0.0, 0.33, 0.67);
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec3 c = texture(iChannel0, fragCoord / iResolution.xy).rgb;
    float l = dot(c, vec3(0.299, 0.587, 0.114));
    fragColor = vec4(A + B * cos(6.2831 * (C * l + D)), 1.0);
}
"#),
    ("Color", "Color Ramp", r#"// Maps iChannel0 through four colour stops: dark goes to COLOR0, bright to COLOR3.
// Move the POS values (0..1, in order) to squeeze or stretch each band. Keeps alpha.
const vec3 COLOR0 = vec3(0.02, 0.01, 0.08);  const float POS0 = 0.0;
const vec3 COLOR1 = vec3(0.45, 0.05, 0.45);  const float POS1 = 0.35;
const vec3 COLOR2 = vec3(1.00, 0.45, 0.10);  const float POS2 = 0.7;
const vec3 COLOR3 = vec3(1.00, 0.95, 0.75);  const float POS3 = 1.0;
const float INPUT = 0.0;    // what drives it: 0 brightness, 1 red, 2 green, 3 blue, 4 alpha, 5 hue
const float BLEND = 1.0;    // between stops: 0 hard steps, 1 linear, 2 smooth
const float OFFSET = 0.0;   // slides the input along the ramp
const float CYCLE = 0.0;    // ramps per second; with REPEAT the bands flow
const float REPEAT = 0.0;   // 1 wraps around instead of holding the end colours
const float MIX = 1.0;      // 0 the original, 1 fully mapped
float hue(vec3 c) {
    vec4 K = vec4(0.0, -1.0 / 3.0, 2.0 / 3.0, -1.0);
    vec4 p = mix(vec4(c.bg, K.wz), vec4(c.gb, K.xy), step(c.b, c.g));
    vec4 q = mix(vec4(p.xyw, c.r), vec4(c.r, p.yzx), step(p.x, c.r));
    float d = q.x - min(q.w, q.y);
    return abs(q.z + (q.w - q.y) / (6.0 * d + 1e-10));
}
vec3 between(vec3 a, vec3 b, float p0, float p1, float t) {
    float f = clamp((t - p0) / max(p1 - p0, 1e-5), 0.0, 1.0);
    if (BLEND < 0.5) f = step(1.0, f);
    else if (BLEND > 1.5) f = smoothstep(0.0, 1.0, f);
    return mix(a, b, f);
}
vec3 ramp(float t) {
    if (t <= POS0) return COLOR0;
    if (t < POS1) return between(COLOR0, COLOR1, POS0, POS1, t);
    if (t < POS2) return between(COLOR1, COLOR2, POS1, POS2, t);
    if (t < POS3) return between(COLOR2, COLOR3, POS2, POS3, t);
    return COLOR3;
}
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec4 src = texture(iChannel0, fragCoord / iResolution.xy);
    float t = dot(src.rgb, vec3(0.299, 0.587, 0.114));
    if (INPUT > 0.5 && INPUT < 1.5) t = src.r;
    if (INPUT > 1.5 && INPUT < 2.5) t = src.g;
    if (INPUT > 2.5 && INPUT < 3.5) t = src.b;
    if (INPUT > 3.5 && INPUT < 4.5) t = src.a;
    if (INPUT > 4.5) t = hue(max(src.rgb, 0.0));
    t += OFFSET + iTime * CYCLE;
    t = REPEAT > 0.5 ? fract(t) : clamp(t, 0.0, 1.0);
    fragColor = vec4(mix(src.rgb, ramp(t), MIX), src.a);
}
"#),
    ("Color", "Threshold", r#"// Hard black/white threshold on iChannel0's brightness.
const float LEVEL = 0.5;
const float SOFTNESS = 0.02;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec3 c = texture(iChannel0, fragCoord / iResolution.xy).rgb;
    float l = dot(c, vec3(0.299, 0.587, 0.114));
    fragColor = vec4(vec3(smoothstep(LEVEL - SOFTNESS, LEVEL + SOFTNESS, l)), 1.0);
}
"#),
    // ---------------------------------------------------------------- Transform
    ("Transform", "Transform", r#"// Offset, zoom and rotate iChannel0 around the centre.
const vec2 OFFSET = vec2(0.0, 0.0);
const float ZOOM = 1.0;
const float ROTATE = 0.0;    // radians
const float SPIN = 0.2;      // radians per second
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    float aspect = iResolution.x / iResolution.y;
    vec2 p = fragCoord / iResolution.xy - 0.5;
    p.x *= aspect;
    float a = ROTATE + iTime * SPIN;
    p = mat2(cos(a), -sin(a), sin(a), cos(a)) * p / ZOOM - OFFSET;
    p.x /= aspect;
    fragColor = vec4(texture(iChannel0, p + 0.5).rgb, 1.0);
}
"#),
    ("Transform", "Kaleidoscope", r#"// Folds iChannel0 into a rotating kaleidoscope.
const float SEGMENTS = 8.0;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 p = (fragCoord - 0.5 * iResolution.xy) / iResolution.y;
    float r = length(p);
    float a = atan(p.y, p.x) + iTime * 0.1;
    float seg = 6.2831 / SEGMENTS;
    a = mod(a, seg);
    a = abs(a - seg * 0.5);
    vec2 q = r * vec2(cos(a), sin(a));
    q.x *= iResolution.y / iResolution.x;
    fragColor = vec4(texture(iChannel0, q + 0.5).rgb, 1.0);
}
"#),
    ("Transform", "Mirror", r#"// Mirrors iChannel0 left-to-right (and optionally top-to-bottom).
const bool MIRROR_Y = false;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    uv.x = 0.5 - abs(uv.x - 0.5);
    if (MIRROR_Y) { uv.y = 0.5 - abs(uv.y - 0.5); }
    fragColor = vec4(texture(iChannel0, uv).rgb, 1.0);
}
"#),
    ("Transform", "Pixelate", r#"// Chunky pixels from iChannel0.
const float PIXELS = 80.0;   // across the width
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 cells = vec2(PIXELS, PIXELS * iResolution.y / iResolution.x);
    vec2 uv = (floor(fragCoord / iResolution.xy * cells) + 0.5) / cells;
    fragColor = vec4(texture(iChannel0, uv).rgb, 1.0);
}
"#),
    ("Transform", "Pixel Sort", r#"// Sorts runs of iChannel0's pixels by brightness, a few swaps a frame, so the sort grows.
// @self 1
// iChannel1 is this node's last frame. Pixels darker than LOW or brighter than HIGH stay put
// and split the rows into runs; the rest slide past each other until each run is in order.
// REFRESH starts that share of rows over from the picture each frame (raise it for video).
const float LOW = 0.25;
const float HIGH = 1.0;
const float VERTICAL = 0.0; // 1 sorts columns instead of rows
const float REVERSE = 0.0;  // 1 puts bright first
const float REFRESH = 0.01;
#define STEPS 8             // swap steps per frame (the reach of each pixel's look around)
float hash(vec2 p) { return fract(sin(dot(p, vec2(12.9898, 78.233))) * 43758.5453); }
float bright(vec4 c) { return dot(c.rgb, vec3(0.299, 0.587, 0.114)); }
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 axis = VERTICAL > 0.5 ? vec2(0.0, 1.0) : vec2(1.0, 0.0);
    float pos = floor(dot(fragCoord, axis));
    float len = dot(iResolution.xy, axis);
    float line = floor(dot(fragCoord, axis.yx));
    bool fresh = iFrame < 2 || hash(vec2(line, float(iFrame))) < REFRESH;
    // Odd-even transposition sort: after STEPS steps a pixel depends only on the STEPS pixels
    // either side, so each pixel runs those steps on its own neighbourhood.
    vec4 c[2 * STEPS + 1];
    float k[2 * STEPS + 1];
    bool on[2 * STEPS + 1];
    for (int j = 0; j <= 2 * STEPS; j++) {
        float at = pos + float(j - STEPS);
        vec2 uv = (fragCoord + axis * float(j - STEPS)) / iResolution.xy;
        bool inside = at >= 0.0 && at < len;
        c[j] = inside ? (fresh ? texture(iChannel0, uv) : texture(iChannel1, uv)) : vec4(0.0);
        k[j] = bright(c[j]);
        on[j] = inside && k[j] >= LOW && k[j] <= HIGH;
    }
    for (int s = 0; s < STEPS; s++) {
        float phase = float(iFrame * STEPS + s);
        for (int j = 0; j < 2 * STEPS; j++) {
            float at = pos + float(j - STEPS);
            if (mod(at + phase, 2.0) != 0.0 || !on[j] || !on[j + 1]) continue;
            if ((k[j] > k[j + 1]) != (REVERSE > 0.5)) {
                vec4 tc = c[j]; c[j] = c[j + 1]; c[j + 1] = tc;
                float tk = k[j]; k[j] = k[j + 1]; k[j + 1] = tk;
            }
        }
    }
    fragColor = vec4(c[STEPS].rgb, 1.0);
}
"#),
    ("Transform", "Wave Distort", r#"// Sine-wave ripples through iChannel0.
const float AMOUNT = 0.02;
const float FREQ = 12.0;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    uv += AMOUNT * vec2(sin(uv.y * FREQ + iTime * 2.0), cos(uv.x * FREQ + iTime * 1.7));
    fragColor = vec4(texture(iChannel0, uv).rgb, 1.0);
}
"#),
    ("Transform", "Polar", r#"// Wraps iChannel0 around the centre (rectangular to polar).
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 p = (fragCoord - 0.5 * iResolution.xy) / iResolution.y;
    float a = atan(p.y, p.x) / 6.2831 + 0.5;
    float r = length(p) * 2.0;
    fragColor = vec4(texture(iChannel0, vec2(a, fract(r - iTime * 0.1))).rgb, 1.0);
}
"#),
    ("Transform", "Displace", r#"// Pushes iChannel0 around using iChannel1's red/green as a vector field (Optical Flow's too).
const float AMOUNT = 0.05;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec2 d = texture(iChannel1, uv).rg - 0.5;
    fragColor = vec4(texture(iChannel0, uv + d * AMOUNT).rgb, 1.0);
}
"#),
    // ---------------------------------------------------------------- Filter
    ("Filter", "Blur", r#"// Gaussian-ish blur of iChannel0. RADIUS is in pixels.
const float RADIUS = 6.0;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 px = RADIUS / 3.0 / iResolution.xy;
    vec3 sum = vec3(0.0);
    float wsum = 0.0;
    for (int y = -3; y <= 3; y++) {
        for (int x = -3; x <= 3; x++) {
            vec2 o = vec2(float(x), float(y));
            float w = exp(-dot(o, o) / 4.5);
            sum += texture(iChannel0, (fragCoord / iResolution.xy) + o * px).rgb * w;
            wsum += w;
        }
    }
    fragColor = vec4(sum / wsum, 1.0);
}
"#),
    ("Filter", "Edge Detect", r#"// Sobel edges of iChannel0.
const float STRENGTH = 2.0;
float luma(vec2 uv) { return dot(texture(iChannel0, uv).rgb, vec3(0.299, 0.587, 0.114)); }
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec2 e = 1.0 / iResolution.xy;
    float tl = luma(uv + e * vec2(-1.0, 1.0));
    float t  = luma(uv + e * vec2(0.0, 1.0));
    float tr = luma(uv + e * vec2(1.0, 1.0));
    float l  = luma(uv + e * vec2(-1.0, 0.0));
    float r  = luma(uv + e * vec2(1.0, 0.0));
    float bl = luma(uv + e * vec2(-1.0, -1.0));
    float b  = luma(uv + e * vec2(0.0, -1.0));
    float br = luma(uv + e * vec2(1.0, -1.0));
    float gx = -tl - 2.0 * l - bl + tr + 2.0 * r + br;
    float gy = -tl - 2.0 * t - tr + bl + 2.0 * b + br;
    fragColor = vec4(vec3(length(vec2(gx, gy)) * STRENGTH), 1.0);
}
"#),
    ("Filter", "Sharpen", r#"// Unsharp mask on iChannel0.
const float AMOUNT = 1.0;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec2 e = 1.0 / iResolution.xy;
    vec3 c = texture(iChannel0, uv).rgb;
    vec3 n = texture(iChannel0, uv + vec2(e.x, 0.0)).rgb + texture(iChannel0, uv - vec2(e.x, 0.0)).rgb
           + texture(iChannel0, uv + vec2(0.0, e.y)).rgb + texture(iChannel0, uv - vec2(0.0, e.y)).rgb;
    fragColor = vec4(c + (c - n * 0.25) * AMOUNT, 1.0);
}
"#),
    ("Filter", "Glow", r#"// Adds a soft bloom around the bright parts of iChannel0.
const float THRESHOLD = 0.6;
const float INTENSITY = 1.0;
const float RADIUS = 12.0;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec3 base = texture(iChannel0, uv).rgb;
    vec3 glow = vec3(0.0);
    float wsum = 0.0;
    for (int i = 0; i < 24; i++) {
        float a = float(i) * 2.39996;
        float r = sqrt(float(i) / 24.0) * RADIUS;
        vec2 o = vec2(cos(a), sin(a)) * r / iResolution.xy;
        vec3 s = texture(iChannel0, uv + o).rgb;
        glow += max(s - THRESHOLD, 0.0);
        wsum += 1.0;
    }
    fragColor = vec4(base + glow / wsum * INTENSITY * 4.0, 1.0);
}
"#),
    ("Filter", "Chromatic Aberration", r#"// Splits iChannel0's RGB channels outward from the centre.
const float AMOUNT = 0.01;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec2 d = (uv - 0.5) * AMOUNT;
    fragColor = vec4(texture(iChannel0, uv + d).r,
                     texture(iChannel0, uv).g,
                     texture(iChannel0, uv - d).b, 1.0);
}
"#),
    ("Filter", "CRT", r#"// Scanlines, grain and vignette over iChannel0.
const float SCANLINES = 0.25;
const float GRAIN = 0.08;
float hash(vec2 p) { return fract(sin(dot(p, vec2(12.9898, 78.233))) * 43758.5453); }
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec3 c = texture(iChannel0, uv).rgb;
    c *= 1.0 - SCANLINES * (0.5 + 0.5 * sin(fragCoord.y * 3.1416));
    c += (hash(fragCoord + fract(iTime) * 100.0) - 0.5) * GRAIN;
    c *= smoothstep(0.85, 0.3, length(uv - 0.5));
    fragColor = vec4(c, 1.0);
}
"#),
    // ---------------------------------------------------------------- Composite
    ("Composite", "Mix", r#"// Crossfades iChannel0 -> iChannel1.
const float MIX = 0.5;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    fragColor = vec4(mix(texture(iChannel0, uv).rgb, texture(iChannel1, uv).rgb, MIX), 1.0);
}
"#),
    ("Composite", "Blend Modes", r#"// Blends iChannel1 over iChannel0. MODE: 0 add, 1 multiply, 2 screen, 3 difference, 4 overlay.
const int MODE = 2;
const float OPACITY = 1.0;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec3 a = texture(iChannel0, uv).rgb;
    vec3 b = texture(iChannel1, uv).rgb;
    vec3 r = a + b;
    if (MODE == 1) { r = a * b; }
    else if (MODE == 2) { r = 1.0 - (1.0 - a) * (1.0 - b); }
    else if (MODE == 3) { r = abs(a - b); }
    else if (MODE == 4) { r = mix(2.0 * a * b, 1.0 - 2.0 * (1.0 - a) * (1.0 - b), step(0.5, a)); }
    fragColor = vec4(mix(a, r, OPACITY), 1.0);
}
"#),
    ("Composite", "Mask", r#"// Shows iChannel0 where iChannel2 is bright and iChannel1 where it is dark.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    float m = dot(texture(iChannel2, uv).rgb, vec3(0.299, 0.587, 0.114));
    fragColor = vec4(mix(texture(iChannel1, uv).rgb, texture(iChannel0, uv).rgb, m), 1.0);
}
"#),
    ("Composite", "Masked Blend", r#"// Blends iChannel1 over iChannel0 only where iChannel2 (a mask, e.g. Segment Mask) is bright.
// MODE: 0 normal, 1 add, 2 multiply, 3 screen, 4 difference. INVERT 1 applies it outside the mask.
const int MODE = 0;
const float OPACITY = 1.0;
const float INVERT = 0.0;
const float FEATHER = 0.1;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec3 a = texture(iChannel0, uv).rgb;
    vec3 b = texture(iChannel1, uv).rgb;
    float m = dot(texture(iChannel2, uv).rgb, vec3(0.299, 0.587, 0.114));
    m = smoothstep(0.5 - FEATHER, 0.5 + FEATHER, m);
    if (INVERT > 0.5) m = 1.0 - m;
    vec3 r = b;
    if (MODE == 1) { r = a + b; }
    else if (MODE == 2) { r = a * b; }
    else if (MODE == 3) { r = 1.0 - (1.0 - a) * (1.0 - b); }
    else if (MODE == 4) { r = abs(a - b); }
    fragColor = vec4(mix(a, r, m * OPACITY), 1.0);
}
"#),
    ("Composite", "Luma Key", r#"// Keys out the dark parts of iChannel0, revealing iChannel1 behind.
const float LOW = 0.1;
const float HIGH = 0.3;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec3 fg = texture(iChannel0, uv).rgb;
    float k = smoothstep(LOW, HIGH, dot(fg, vec3(0.299, 0.587, 0.114)));
    fragColor = vec4(mix(texture(iChannel1, uv).rgb, fg, k), 1.0);
}
"#),
    // ---------------------------------------------------------------- Feedback
    ("Feedback", "Trails", r#"// Motion trails: iChannel0 is the source, iChannel1 its own previous frame.
// @self 1
const float DECAY = 0.94;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec3 src = texture(iChannel0, uv).rgb;
    vec3 prev = texture(iChannel1, uv).rgb * DECAY;
    fragColor = vec4(max(src, prev), 1.0);
}
"#),
    ("Feedback", "Zoom Tunnel", r#"// Previous frame zoomed and rotated each frame, with iChannel0 layered on top.
// @self 1
const float ZOOM = 0.98;
const float TWIST = 0.01;
const float DECAY = 0.97;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec2 c = uv - 0.5;
    c = mat2(cos(TWIST), -sin(TWIST), sin(TWIST), cos(TWIST)) * c * ZOOM;
    vec3 prev = texture(iChannel1, c + 0.5).rgb * DECAY;
    vec3 src = texture(iChannel0, uv).rgb;
    float k = smoothstep(0.4, 0.6, dot(src, vec3(0.333)));
    fragColor = vec4(mix(prev, src, k), 1.0);
}
"#),
    ("Feedback", "Smear", r#"// Smears the previous frame along iChannel0's brightness gradient.
// @self 1
const float AMOUNT = 2.0;
const float DECAY = 0.985;
float luma(vec2 uv) { return dot(texture(iChannel0, uv).rgb, vec3(0.333)); }
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec2 e = 2.0 / iResolution.xy;
    vec2 g = vec2(luma(uv + vec2(e.x, 0.0)) - luma(uv - vec2(e.x, 0.0)),
                  luma(uv + vec2(0.0, e.y)) - luma(uv - vec2(0.0, e.y)));
    vec3 prev = texture(iChannel1, uv - g * e * AMOUNT * 20.0).rgb * DECAY;
    vec3 src = texture(iChannel0, uv).rgb;
    fragColor = vec4(mix(prev, src, 0.04), 1.0);
}
"#),
    ("Feedback", "Reaction Diffusion", r#"// Gray-Scott reaction-diffusion running on its own previous frame. Colourise with Gradient Map.
// @self 0
const float FEED = 0.037;
const float KILL = 0.06;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec2 e = 1.0 / iResolution.xy;
    vec2 s = texture(iChannel0, uv).rg;
    if (iFrame < 2) {
        vec2 p = (fragCoord - 0.5 * iResolution.xy) / iResolution.y;
        fragColor = vec4(1.0, step(length(p), 0.05), 0.0, 1.0);
        return;
    }
    vec2 lap = texture(iChannel0, uv + vec2(e.x, 0.0)).rg * 0.2
             + texture(iChannel0, uv - vec2(e.x, 0.0)).rg * 0.2
             + texture(iChannel0, uv + vec2(0.0, e.y)).rg * 0.2
             + texture(iChannel0, uv - vec2(0.0, e.y)).rg * 0.2
             + texture(iChannel0, uv + e).rg * 0.05
             + texture(iChannel0, uv - e).rg * 0.05
             + texture(iChannel0, uv + vec2(e.x, -e.y)).rg * 0.05
             + texture(iChannel0, uv + vec2(-e.x, e.y)).rg * 0.05
             - s;
    float abb = s.x * s.y * s.y;
    float a = s.x + (1.0 * lap.x - abb + FEED * (1.0 - s.x));
    float b = s.y + (0.5 * lap.y + abb - (KILL + FEED) * s.y);
    fragColor = vec4(clamp(a, 0.0, 1.0), clamp(b, 0.0, 1.0), 0.0, 1.0);
}
"#),
    ("Feedback", "Game of Life", r#"// Conway's Game of Life on its own previous frame; iChannel1 (if wired) seeds live cells.
// @self 0
float cell(vec2 fragCoord, vec2 o) {
    return step(0.5, texture(iChannel0, (fragCoord + o) / iResolution.xy).r);
}
float hash(vec2 p) { return fract(sin(dot(p, vec2(12.9898, 78.233))) * 43758.5453); }
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    if (iFrame < 2) {
        fragColor = vec4(vec3(step(0.7, hash(fragCoord))), 1.0);
        return;
    }
    float n = 0.0;
    for (int y = -1; y <= 1; y++) {
        for (int x = -1; x <= 1; x++) {
            if (x != 0 || y != 0) { n += cell(fragCoord, vec2(float(x), float(y))); }
        }
    }
    float alive = cell(fragCoord, vec2(0.0));
    float next = (alive > 0.5) ? step(1.5, n) * step(n, 3.5) : step(2.5, n) * step(n, 3.5);
    float seed = step(0.8, dot(texture(iChannel1, fragCoord / iResolution.xy).rgb, vec3(0.333)));
    fragColor = vec4(vec3(max(next, seed)), 1.0);
}
"#),
];

#[cfg(test)]
mod tests {
    use super::Kind;

    #[test]
    fn user_items_rename_and_delete_to_the_trash() {
        let root = std::env::temp_dir().join(format!("feedback-userlib-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("scripts")).unwrap();
        std::fs::write(root.join("scripts/wobble.glsl"), "// wobbles
").unwrap();
        std::fs::write(root.join("scripts/other.glsl"), "// other
").unwrap();
        assert_eq!(super::rename_in(&root, Kind::Script, "wobble", "wig gle!").unwrap(), "wig gle_");
        assert!(root.join("scripts/wig gle_.glsl").exists() && !root.join("scripts/wobble.glsl").exists());
        assert!(super::rename_in(&root, Kind::Script, "wig gle_", "Kuramoto").is_err(), "a built-in's name");
        assert!(super::rename_in(&root, Kind::Script, "wig gle_", "other").is_err(), "taken");
        assert!(super::delete_in(&root, Kind::Script, "bounce").is_err(), "built in");
        let trash = super::delete_in(&root, Kind::Script, "wig gle_").unwrap();
        assert!(trash.exists());
        let names: Vec<String> = super::user_scripts(&root).into_iter().map(|s| s.name).collect();
        assert_eq!(names, ["other"]);

        // A device, saved the way the tracks view saves one.
        let mut g = crate::examples::julia_music();
        let dev = g.make_device(&[]).unwrap();
        let mut sub = g.extract_device(dev).unwrap();
        let face: Vec<String> =
            sub.devices[0].controls.iter().filter_map(|c| sub.param(*c)).map(|p| p.name.clone()).collect();
        assert!(!face.is_empty());
        sub.save(&root.join("devices").join("julia")).unwrap();
        let list = super::devices_in(&root);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].controls, face, "the face, read from project.json");
        assert_eq!(super::rename_in(&root, Kind::Device, "julia", "fractal").unwrap(), "fractal");
        let loaded = crate::graph::Graph::load(&root.join("devices").join("fractal")).unwrap();
        assert_eq!(loaded.devices[0].name, "fractal", "it comes in under its new name");
        super::delete_in(&root, Kind::Device, "fractal").unwrap();
        assert!(super::devices_in(&root).is_empty());
        assert!(root.join("trash").join("devices").join("fractal").join("project.json").exists());
        assert!(super::delete_in(&root, Kind::Device, "fractal").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
    #[test]
    fn every_builtin_compiles() {
        for preset in super::builtin() {
            if let Err(e) = crate::shaders::compile(&preset.source, &[]) {
                panic!("{} failed:\n{e}", preset.name);
            }
        }
    }

    #[test]
    fn every_preset_in_a_grouped_category_has_a_group() {
        for p in super::builtin() {
            let grouped = super::SUBCATEGORIES.iter().any(|(c, _, _)| *c == p.category);
            assert!(!grouped || !p.subcategory.is_empty(), "{} / {} has no group", p.category, p.name);
        }
        for (c, s, names) in super::SUBCATEGORIES {
            for n in *names {
                assert!(super::builtin().iter().any(|p| p.category == *c && p.name == *n), "{c} / {s} / {n} isn't a preset");
            }
        }
    }

    #[test]
    fn directives() {
        let presets = super::builtin();
        let trails = presets.iter().find(|p| p.name == "Trails").unwrap();
        assert_eq!(trails.self_input(), Some(1));
        assert!(trails.uses_input0());
        assert_eq!(trails.node_name(), "trails");
        let rd = presets.iter().find(|p| p.name == "Reaction Diffusion").unwrap();
        assert_eq!(rd.self_input(), Some(0));
        assert!(!rd.uses_input0());
    }
}
