//! Video in: cameras, video files, NDI and Spout, as the `iVideo` texture of any node whose
//! source has a `// @video <source>` line (ADR-70).
//!
//! Each source runs on its own capture thread and only ever publishes its latest frame, so a
//! slow camera or a stalled network source can't hold up rendering: the render thread just
//! uploads whatever is newest when a node draws. Sources start when a node first asks for one
//! and stop a few seconds after the last node stops asking.
//!
//! Sources, as written after `@video`:
//! - `camera` (the first camera), `camera:1`, or `camera:<part of its name>`
//! - `file:<path>`, relative to the project folder, looping in real time
//! - `image:<path>`, a still picture (PNG, JPEG, BMP, GIF, WebP), reloaded when the file changes
//! - `ndi:<source name>` (as NDI lists it, e.g. `MACHINE (OBS)`); `ndi` alone takes the first
//! - `spout:<sender name>`; `spout` alone takes the active sender

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(windows)]
pub(crate) mod mf;
mod ndi_in;
#[cfg(windows)]
mod spout;

/// A source as written in a shader's `// @video` line.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Spec {
    Camera(String),
    File(String),
    Image(String),
    Ndi(String),
    Spout(String),
}

impl Spec {
    /// The `// @video ...` line of a shader, if it has one.
    pub fn parse(source: &str) -> Option<Spec> {
        source.lines().find_map(|l| Spec::from_text(l.trim().strip_prefix("// @video")?))
    }

    /// `camera:1`, `file:clip.mp4`, ... (see the module docs).
    pub fn from_text(text: &str) -> Option<Spec> {
        let text = text.trim();
        let (kind, arg) = text.split_once(':').unwrap_or((text, ""));
        let arg = arg.trim().to_string();
        Some(match kind.trim() {
            "camera" => Spec::Camera(arg),
            "file" => Spec::File(arg),
            "image" => Spec::Image(arg),
            "ndi" => Spec::Ndi(arg),
            "spout" => Spec::Spout(arg),
            _ => return None,
        })
    }

    pub fn text(&self) -> String {
        let (kind, arg) = self.parts();
        if arg.is_empty() { kind.to_string() } else { format!("{kind}:{arg}") }
    }

    fn parts(&self) -> (&'static str, &str) {
        match self {
            Spec::Camera(a) => ("camera", a),
            Spec::File(a) => ("file", a),
            Spec::Image(a) => ("image", a),
            Spec::Ndi(a) => ("ndi", a),
            Spec::Spout(a) => ("spout", a),
        }
    }

    /// The same spec with a relative file path made absolute against `root`.
    pub fn resolved(&self, root: Option<&Path>) -> Spec {
        match (self, root) {
            (Spec::File(p), Some(root)) if !p.is_empty() && Path::new(p).is_relative() => {
                Spec::File(root.join(p).to_string_lossy().into_owned())
            }
            (Spec::Image(p), Some(root)) if !p.is_empty() && Path::new(p).is_relative() => {
                Spec::Image(root.join(p).to_string_lossy().into_owned())
            }
            _ => self.clone(),
        }
    }
}

/// Replaces (or adds, after the first comment line) a shader's `// @video` line.
pub fn set_spec(source: &str, spec: &Spec) -> String {
    let line = format!("// @video {}", spec.text());
    let mut out = Vec::new();
    let mut done = false;
    for l in source.lines() {
        if !done && l.trim().starts_with("// @video") {
            out.push(line.clone());
            done = true;
        } else {
            out.push(l.to_string());
        }
    }
    if !done {
        let at = usize::from(out.first().is_some_and(|l| l.trim_start().starts_with("//")));
        out.insert(at, line);
    }
    let mut s = out.join("\n");
    if source.ends_with('\n') {
        s.push('\n');
    }
    s
}

/// One decoded frame: tightly packed BGRA, bottom row first (the way node textures are
/// stored, so `texture(iVideo, uv)` is upright with Shadertoy coordinates).
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    /// Increases with every new frame from this source.
    pub seq: u64,
}

impl Frame {
    /// Packs `height` rows of `pitch` bytes (top row first) into a bottom-up frame, forcing
    /// alpha to opaque (RGB32 and BGRX leave it undefined).
    pub fn from_top_down(width: u32, height: u32, data: &[u8], pitch: usize, seq: u64, keep_alpha: bool) -> Frame {
        let row = width as usize * 4;
        let mut bgra = vec![0u8; row * height as usize];
        for y in 0..height as usize {
            let src = &data[y * pitch..y * pitch + row];
            let dst_row = height as usize - 1 - y;
            let dst = &mut bgra[dst_row * row..dst_row * row + row];
            dst.copy_from_slice(src);
            if !keep_alpha {
                for a in dst.iter_mut().skip(3).step_by(4) {
                    *a = 255;
                }
            }
        }
        Frame { width, height, bgra, seq }
    }
}

/// What a capture thread shares with the hub.
#[derive(Default)]
pub struct Latest {
    pub frame: Option<Arc<Frame>>,
    /// A one-line description once running ("Surface Camera 1280×720"), or why it failed.
    pub status: Option<Result<String, String>>,
}

/// Handed to a capture thread: where to publish, and when to stop.
#[derive(Clone)]
pub struct Sink {
    latest: Arc<Mutex<Latest>>,
    stop: Arc<AtomicBool>,
    seq: Arc<std::sync::atomic::AtomicU64>,
}

impl Sink {
    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    pub fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub fn publish(&self, frame: Frame) {
        self.latest.lock().unwrap().frame = Some(Arc::new(frame));
    }

    pub fn status(&self, status: Result<String, String>) {
        self.latest.lock().unwrap().status = Some(status);
    }

    /// Sleeps up to `d`, waking early if stopped. Returns false once stopped.
    pub fn sleep(&self, d: Duration) -> bool {
        let end = Instant::now() + d;
        while Instant::now() < end {
            if self.stopped() {
                return false;
            }
            std::thread::sleep((end - Instant::now()).min(Duration::from_millis(50)));
        }
        !self.stopped()
    }
}

struct Worker {
    latest: Arc<Mutex<Latest>>,
    stop: Arc<AtomicBool>,
    last_wanted: Instant,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// How long a source keeps running after the last node stops asking for it, so editing a
/// shader (which briefly drops its directive) or switching views doesn't restart a camera.
const LINGER: Duration = Duration::from_secs(3);

/// The running sources, owned by the render thread.
#[derive(Default)]
pub struct Hub {
    workers: HashMap<Spec, Worker>,
}

impl Hub {
    /// The newest frame from `spec` (starting it if needed) and its status line.
    pub fn latest(&mut self, spec: &Spec) -> (Option<Arc<Frame>>, Option<Result<String, String>>) {
        let worker = self.workers.entry(spec.clone()).or_insert_with(|| start(spec.clone()));
        worker.last_wanted = Instant::now();
        let latest = worker.latest.lock().unwrap();
        (latest.frame.clone(), latest.status.clone())
    }

    /// Stops sources nobody has asked for lately.
    pub fn tidy(&mut self) {
        self.workers.retain(|_, w| w.last_wanted.elapsed() < LINGER);
    }
}

fn start(spec: Spec) -> Worker {
    let latest = Arc::new(Mutex::new(Latest::default()));
    let stop = Arc::new(AtomicBool::new(false));
    let sink = Sink { latest: latest.clone(), stop: stop.clone(), seq: Default::default() };
    let name = format!("video {}", spec.text());
    let spawned = std::thread::Builder::new().name(name).spawn(move || {
        let failed = sink.clone();
        if let Err(e) = run(&spec, &sink) {
            failed.status(Err(e));
        }
    });
    if let Err(e) = spawned {
        latest.lock().unwrap().status = Some(Err(e.to_string()));
    }
    Worker { latest, stop, last_wanted: Instant::now() }
}

/// A capture thread's body: runs until `sink` is stopped or the source fails.
fn run(spec: &Spec, sink: &Sink) -> Result<(), String> {
    match spec {
        #[cfg(windows)]
        Spec::Camera(which) => mf::camera(which, sink),
        #[cfg(windows)]
        Spec::File(path) => {
            if path.is_empty() {
                return Err("no file chosen".into());
            }
            mf::file(Path::new(path), sink)
        }
        Spec::Image(path) => still(Path::new(path), sink),
        Spec::Ndi(name) => ndi_in::receive(name, sink),
        #[cfg(windows)]
        Spec::Spout(name) => spout::receive(name, sink),
        #[cfg(not(windows))]
        _ => Err("cameras, files and Spout need Windows for now".into()),
    }
}

/// Sources that can be picked right now, for the editor's menu. Takes about a second (NDI
/// discovery waits for announcements), so call it off the UI thread.
pub fn available() -> Vec<(String, Spec)> {
    let mut out = Vec::new();
    #[cfg(windows)]
    for (i, name) in mf::cameras().into_iter().enumerate() {
        out.push((format!("Camera: {name}"), Spec::Camera(if i == 0 { String::new() } else { i.to_string() })));
    }
    for name in ndi_in::sources(Duration::from_millis(1200)) {
        out.push((format!("NDI: {name}"), Spec::Ndi(name)));
    }
    #[cfg(windows)]
    for name in spout::senders() {
        out.push((format!("Spout: {name}"), Spec::Spout(name)));
    }
    out
}

/// Video file extensions offered when choosing a file.
pub const FILE_EXTENSIONS: &[&str] = &["mp4", "mov", "m4v", "avi", "wmv", "mkv", "webm"];

/// Picture extensions, read as `image:` sources.
pub const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "bmp", "gif", "webp"];

/// The spec for a chosen or dropped file, by its extension: `file:` for videos, `image:` for
/// pictures, stored relative to `root` when it's inside it. `None` for anything else.
pub fn spec_for_file(path: &Path, root: &Path) -> Option<Spec> {
    let ext = path.extension()?.to_string_lossy().to_lowercase();
    let rel = relative_to(path, root).to_string_lossy().replace('\\', "/");
    if FILE_EXTENSIONS.contains(&ext.as_str()) {
        Some(Spec::File(rel))
    } else if IMAGE_EXTENSIONS.contains(&ext.as_str()) {
        Some(Spec::Image(rel))
    } else {
        None
    }
}

const MAX_STILL: u32 = 4096;

/// Decodes a picture into a bottom-up BGRA frame.
fn load_still(path: &Path, seq: u64) -> Result<Frame, String> {
    let mut img = image::open(path).map_err(|e| format!("couldn't read {}: {e}", path.display()))?.to_rgba8();
    // Keep it within what every GPU takes as a texture.
    let (w, h) = img.dimensions();
    if w.max(h) > MAX_STILL {
        let k = MAX_STILL as f32 / w.max(h) as f32;
        let (nw, nh) = (((w as f32 * k) as u32).max(1), ((h as f32 * k) as u32).max(1));
        img = image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle);
    }
    let (w, h) = img.dimensions();
    let mut data = img.into_raw();
    for px in data.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    Ok(Frame::from_top_down(w, h, &data, w as usize * 4, seq, true))
}

/// An `image:` source: publishes the picture, then again whenever the file changes (so
/// editing it in another program shows up live). It also re-sends it once a second as a new
/// frame, so whatever follows the stream (a `// @segment` pipeline and its status) stays live.
fn still(path: &Path, sink: &Sink) -> Result<(), String> {
    if path.as_os_str().is_empty() {
        return Err("no picture chosen".into());
    }
    let modified = || std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let mut seen = None;
    let mut picture: Option<Frame> = None;
    let mut sent = Instant::now();
    loop {
        let now = modified();
        if now.is_none() && seen.is_none() {
            return Err(format!("{} not found", path.display()));
        }
        if now != seen {
            // A program may still be writing it: keep the last picture and retry shortly.
            match load_still(path, 0) {
                Ok(frame) => {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    sink.status(Ok(format!("{name} {}×{}", frame.width, frame.height)));
                    picture = Some(frame);
                    seen = now;
                    sent = Instant::now() - Duration::from_secs(2);
                }
                Err(e) if seen.is_none() => return Err(e),
                Err(_) => {}
            }
        }
        if let Some(p) = picture.as_ref().filter(|_| sent.elapsed() >= Duration::from_secs(1)) {
            sink.publish(Frame { width: p.width, height: p.height, bgra: p.bgra.clone(), seq: sink.next_seq() });
            sent = Instant::now();
        }
        if !sink.sleep(Duration::from_millis(250)) {
            return Ok(());
        }
    }
}

/// `path` relative to `root` when it's inside it (so projects can move), else as is.
pub fn relative_to(path: &Path, root: &Path) -> PathBuf {
    path.strip_prefix(root).map(Path::to_path_buf).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_and_videos_get_their_own_specs() {
        assert_eq!(Spec::parse("// @video image: pics/a.png"), Some(Spec::Image("pics/a.png".into())));
        assert_eq!(Spec::Image("a.png".into()).text(), "image:a.png");
        let root = Path::new("C:/proj");
        assert_eq!(spec_for_file(Path::new("C:/proj/pics/A.JPG"), root), Some(Spec::Image("pics/A.JPG".into())));
        assert_eq!(spec_for_file(Path::new("C:/proj/clip.mp4"), root), Some(Spec::File("clip.mp4".into())));
        assert_eq!(spec_for_file(Path::new("C:/proj/notes.txt"), root), None);
    }

    #[test]
    fn a_still_loads_bottom_up_bgra_with_its_alpha() {
        let dir = std::env::temp_dir().join(format!("feedback-still-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("two.png");
        // Top row red and opaque, bottom row blue and half transparent.
        let img = image::RgbaImage::from_raw(1, 2, vec![255, 0, 0, 255, 0, 0, 255, 128]).unwrap();
        img.save(&path).unwrap();
        let f = load_still(&path, 7).unwrap();
        assert_eq!((f.width, f.height, f.seq), (1, 2, 7));
        assert_eq!(f.bgra, vec![255, 0, 0, 128, 0, 0, 255, 255]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn specs_parse_and_round_trip() {
        assert_eq!(Spec::parse("// x\n// @video camera\nvoid main"), Some(Spec::Camera(String::new())));
        assert_eq!(Spec::parse("// @video camera:1"), Some(Spec::Camera("1".into())));
        assert_eq!(Spec::parse("// @video ndi:PC (OBS)"), Some(Spec::Ndi("PC (OBS)".into())));
        assert_eq!(Spec::parse("// @video file: clips/a b.mp4"), Some(Spec::File("clips/a b.mp4".into())));
        assert_eq!(Spec::parse("// @video spout"), Some(Spec::Spout(String::new())));
        assert_eq!(Spec::parse("// @video nonsense"), None);
        assert_eq!(Spec::parse("void mainImage() {}"), None);
        for s in ["camera", "camera:2", "file:a.mp4", "ndi:X (Y)", "spout:TD"] {
            assert_eq!(Spec::from_text(s).unwrap().text(), s);
        }
    }

    #[test]
    fn set_spec_replaces_or_inserts() {
        let src = "// A camera.\n// @video camera\nvoid mainImage() {}\n";
        assert_eq!(
            set_spec(src, &Spec::Ndi("PC (OBS)".into())),
            "// A camera.\n// @video ndi:PC (OBS)\nvoid mainImage() {}\n"
        );
        let plain = "// Title\nvoid mainImage() {}";
        assert_eq!(set_spec(plain, &Spec::Spout(String::new())), "// Title\n// @video spout\nvoid mainImage() {}");
        assert_eq!(set_spec("void f();", &Spec::Camera(String::new())), "// @video camera\nvoid f();");
    }

    #[test]
    fn relative_files_resolve_against_the_project() {
        let root = Path::new("C:/proj");
        assert_eq!(Spec::File("clips/a.mp4".into()).resolved(Some(root)), Spec::File(root.join("clips/a.mp4").to_string_lossy().into_owned()));
        assert_eq!(Spec::Camera("1".into()).resolved(Some(root)), Spec::Camera("1".into()));
    }

    #[test]
    fn frames_flip_to_bottom_up_and_turn_opaque() {
        // 1×2: top pixel red-ish, bottom blue-ish, with a padded pitch.
        let data = [1, 2, 3, 0, 9, 9, 10, 20, 30, 0, 9, 9];
        let f = Frame::from_top_down(1, 2, &data, 6, 1, false);
        assert_eq!(f.bgra, vec![10, 20, 30, 255, 1, 2, 3, 255]);
    }
}
