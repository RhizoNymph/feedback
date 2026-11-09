//! Segmentation: a node whose shader has a `// @segment person; red car` line gets `iMask`,
//! a mask of every instance of those prompts in its picture (ADR-71). The picture is its
//! `// @video <source>` if it has that line, and otherwise whatever is wired into iChannel0
//! (ADR-76). Either way `iVideo` is the frame the newest mask was made from, so the two stay
//! in step.
//!
//! A prompt written `{name}` is the text of the text control called `name`, so prompts can
//! be typed into the control bar: `// @segment {who}` or `// @segment {who}; red car`.
//!
//! `iMask` channels (bottom row first, like `iVideo`, so the same uv samples both):
//! - `r`: coverage, 0..1 with soft edges, of all instances together
//! - `g`: which instance, `int(g * 255.0 + 0.5)`, 1.. (0 is background); stable while tracked
//! - `b`: which prompt it matched, `int(b * 255.0 + 0.5)`, 1.. in the order written
//!
//! The work runs in a pipeline: something that takes frames and prompts and hands back
//! masks. Only [`Kind::Local`] exists so far (a Python worker on this machine's GPU, see
//! `local.rs`); a remote pipeline that ships frames to a GPU server slots in as another
//! [`Kind`] with its own `run`.
//!
//! Like video sources, a segmentation starts when a node first asks for it and stops a few
//! seconds after the last node stops asking; nodes with the same source, prompts and
//! pipeline share one.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::video::{self, Frame};

mod local;

/// A shader's `// @segment` line: what to look for.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Spec {
    /// In the order written; `iMask.b` numbers them from 1.
    pub prompts: Vec<String>,
}

impl Spec {
    pub fn parse(source: &str) -> Option<Spec> {
        source.lines().find_map(|l| Spec::from_text(l.trim().strip_prefix("// @segment")?))
    }

    /// `person; red car` (`;` or `,` between prompts).
    pub fn from_text(text: &str) -> Option<Spec> {
        let prompts: Vec<String> = text
            .split([';', ','])
            .map(|p| p.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|p| !p.is_empty())
            .collect();
        (!prompts.is_empty()).then_some(Spec { prompts })
    }

    pub fn text(&self) -> String {
        self.prompts.join("; ")
    }

    /// Whether a prompt is `{name}`.
    pub fn refers_to(&self, name: &str) -> bool {
        self.prompts.iter().any(|p| text_ref(p) == Some(name))
    }

    /// The prompts with every `{name}` replaced by the prompts in that text control's text
    /// (`text_of(name)`; one that's missing or empty adds nothing). None if nothing is left.
    pub fn resolve<'a>(&self, text_of: impl Fn(&str) -> Option<&'a str>) -> Option<Spec> {
        let mut prompts = Vec::new();
        for p in &self.prompts {
            match text_ref(p) {
                Some(name) => prompts.extend(text_of(name).and_then(Spec::from_text).map(|s| s.prompts).unwrap_or_default()),
                None => prompts.push(p.clone()),
            }
        }
        (!prompts.is_empty()).then_some(Spec { prompts })
    }
}

/// `name` for a prompt written `{name}`.
fn text_ref(prompt: &str) -> Option<&str> {
    prompt.strip_prefix('{')?.strip_suffix('}').map(str::trim)
}

/// One tracked instance in a mask.
#[derive(Clone, Debug, PartialEq)]
pub struct Instance {
    /// Its value in `iMask.g` (1..).
    pub slot: u8,
    /// Index into the spec's prompts.
    pub prompt: usize,
    pub score: f32,
}

/// A mask for one video frame: RGBA8 as described in the module docs, bottom row first.
pub struct Mask {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// The `seq` of the video frame it was made from.
    pub seq: u64,
    pub instances: Vec<Instance>,
}

/// A mask and the video frame it belongs to, so a node can show the two in step.
#[derive(Clone)]
pub struct Aligned {
    pub mask: Arc<Mask>,
    pub video: Option<Arc<Frame>>,
    /// When the pipeline published it.
    pub at: Instant,
}

/// Where segmentation runs. Chosen in code for now ([`Kind::current`]).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    /// YOLOE detector + EdgeTAM tracker in a Python worker on this machine's GPU.
    Local,
}

impl Kind {
    pub fn current() -> Kind {
        Kind::Local
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Local => "local",
        }
    }

    /// A pipeline's body: runs on its own thread until `io` is stopped or it fails.
    fn run(self, spec: &Spec, io: &Io) -> Result<(), String> {
        match self {
            Kind::Local => local::run(spec, io),
        }
    }
}

/// What a pipeline thread shares with the hub: frames in, masks and status out.
pub struct Io {
    input: Arc<(Mutex<Input>, Condvar)>,
    output: Arc<Mutex<Output>>,
    stop: Arc<AtomicBool>,
}

#[derive(Default)]
struct Input {
    frame: Option<Arc<Frame>>,
    /// Frames handed to the pipeline lately, to pair masks with.
    recent: VecDeque<Arc<Frame>>,
    /// The newest frame's `seq` the pipeline has taken.
    taken: u64,
    /// The `seq` of the frame handed over before the newest one, and when the newest came.
    previous: u64,
    handed_at: Option<Instant>,
    /// New prompts for a running pipeline, until it picks them up.
    prompts: Option<Spec>,
    /// Masks of frames up to this `seq` were made with old prompts and are dropped.
    stale_through: u64,
}

#[derive(Default)]
struct Output {
    latest: Option<Aligned>,
    status: Option<Result<String, String>>,
}

/// Pictures wired into a segmenting node are shrunk to at most this wide (and high) before
/// they're read back; the models work at 480 to 640 pixels.
pub const FRAME_WIDTH: u32 = 960;

/// How many frames a pipeline may be behind before its mask can't be paired with its frame.
const RECENT: usize = 12;

impl Io {
    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Waits up to `timeout` for a frame newer than `after` (a `seq`) and takes it.
    pub fn next_frame(&self, after: u64, timeout: Duration) -> Option<Arc<Frame>> {
        let (lock, cvar) = &*self.input;
        let end = Instant::now() + timeout;
        let mut input = lock.lock().unwrap();
        loop {
            if let Some(f) = input.frame.as_ref().filter(|f| f.seq > after).cloned() {
                input.taken = f.seq;
                if input.recent.len() == RECENT {
                    input.recent.pop_front();
                }
                input.recent.push_back(f.clone());
                return Some(f);
            }
            let now = Instant::now();
            if now >= end || self.stopped() {
                return None;
            }
            input = cvar.wait_timeout(input, (end - now).min(Duration::from_millis(50))).unwrap().0;
        }
    }

    /// Prompts the pipeline should switch to, if they've changed since it last asked. Masks
    /// of the frames it was given before (`last_sent` and earlier) are dropped from then on,
    /// since they were made with the old prompts.
    pub fn new_prompts(&self, last_sent: u64) -> Option<Spec> {
        let mut input = self.input.0.lock().unwrap();
        let new = input.prompts.take()?;
        input.stale_through = last_sent;
        Some(new)
    }

    /// Publishes a mask, paired with the frame it was made from if that's still around.
    pub fn publish(&self, mask: Mask) {
        let input = self.input.0.lock().unwrap();
        if mask.seq <= input.stale_through {
            return;
        }
        let video = input.recent.iter().find(|f| f.seq == mask.seq).cloned();
        drop(input);
        self.output.lock().unwrap().latest = Some(Aligned { mask: Arc::new(mask), video, at: Instant::now() });
    }

    pub fn status(&self, status: Result<String, String>) {
        self.output.lock().unwrap().status = Some(status);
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

struct Session {
    input: Arc<(Mutex<Input>, Condvar)>,
    output: Arc<Mutex<Output>>,
    stop: Arc<AtomicBool>,
    last_wanted: Instant,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.input.1.notify_all();
    }
}

/// Keeps a segmentation running through brief edits (see `video::LINGER`). Longer than for
/// video, since a pipeline takes a while to load its models.
const LINGER: Duration = Duration::from_secs(10);

/// Where a segmentation's frames come from.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Source {
    /// A `// @video` source.
    Video(video::Spec),
    /// The node wired into the segmenting node's iChannel0, read back from the GPU.
    Input(crate::graph::NodeId),
}

/// Identifies a running segmentation.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Key {
    pub source: Source,
    pub spec: Spec,
    pub kind: Kind,
}

/// The running segmentations, owned by the render thread.
#[derive(Default)]
pub struct Hub {
    sessions: HashMap<Key, Session>,
    /// Which segmentation each node asked for last.
    asked: HashMap<crate::graph::NodeId, Key>,
}

impl Hub {
    /// Hands `frame` (the newest from the node's picture) to the segmentation for `key`,
    /// starting it if needed, and returns its newest mask and status line. A node whose
    /// prompts changed takes its old segmentation along (switching its prompts, which is
    /// much quicker than starting another) when no other node is using it.
    pub fn update(&mut self, node: crate::graph::NodeId, key: &Key, frame: Option<&Arc<Frame>>) -> (Option<Aligned>, Option<Result<String, String>>) {
        if let Some(old) = self.asked.insert(node, key.clone()).filter(|old| old != key) {
            let shared = self.asked.iter().any(|(n, k)| *n != node && *k == old);
            let same_pipeline = old.source == key.source && old.kind == key.kind;
            if !shared && same_pipeline && !self.sessions.contains_key(key) {
                if let Some(session) = self.sessions.remove(&old) {
                    session.input.0.lock().unwrap().prompts = Some(key.spec.clone());
                    session.input.1.notify_all();
                    session.output.lock().unwrap().latest = None;
                    self.sessions.insert(key.clone(), session);
                }
            }
        }
        let session = self.sessions.entry(key.clone()).or_insert_with(|| start(key.clone()));
        session.last_wanted = Instant::now();
        if let Some(f) = frame {
            let (lock, cvar) = &*session.input;
            let mut input = lock.lock().unwrap();
            if input.frame.as_ref().is_none_or(|old| old.seq != f.seq) {
                input.previous = input.frame.as_ref().map_or(0, |old| old.seq);
                input.handed_at = Some(Instant::now());
                input.frame = Some(f.clone());
                cvar.notify_all();
            }
        }
        let output = session.output.lock().unwrap();
        (output.latest.clone(), output.status.clone())
    }

    /// Whether the segmentation for `key` is ready for another frame, so one is worth reading
    /// back from the GPU: it has taken the newest and finished the one before (two in flight,
    /// so the worker never waits), or it has been a second (a frame it skipped).
    pub fn wants_frame(&self, key: &Key) -> bool {
        self.sessions.get(key).is_none_or(|s| {
            let input = s.input.0.lock().unwrap();
            let Some(f) = &input.frame else { return true };
            let done = s.output.lock().unwrap().latest.as_ref().map_or(0, |a| a.mask.seq);
            let stale = input.handed_at.is_none_or(|t| t.elapsed() > Duration::from_secs(1));
            stale || (input.taken >= f.seq && done >= input.previous)
        })
    }

    /// Stops segmentations nobody has asked for lately.
    pub fn tidy(&mut self) {
        self.sessions.retain(|_, s| s.last_wanted.elapsed() < LINGER);
        let sessions = &self.sessions;
        self.asked.retain(|_, k| sessions.contains_key(k));
    }
}

#[cfg(test)]
thread_local! {
    /// Set by tests that only check the hub's bookkeeping, so no worker is started.
    static NO_PIPELINES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn start(key: Key) -> Session {
    let input: Arc<(Mutex<Input>, Condvar)> = Default::default();
    let output: Arc<Mutex<Output>> = Default::default();
    let stop = Arc::new(AtomicBool::new(false));
    #[cfg(test)]
    if NO_PIPELINES.get() {
        return Session { input, output, stop, last_wanted: Instant::now() };
    }
    let io = Io { input: input.clone(), output: output.clone(), stop: stop.clone() };
    let name = format!("segment {} ({})", key.spec.text(), key.kind.name());
    let spawned = std::thread::Builder::new().name(name).spawn(move || {
        if let Err(e) = key.kind.run(&key.spec, &io) {
            io.status(Err(e));
        }
    });
    if let Err(e) = spawned {
        output.lock().unwrap().status = Some(Err(e.to_string()));
    }
    Session { input, output, stop, last_wanted: Instant::now() }
}

/// Turns a pipeline's top-down planes (coverage 0..255 and instance slot per pixel) into
/// `iMask` RGBA, bottom row first. `prompt_of[slot]` is the prompt number (1..) per slot.
pub fn pack(width: u32, height: u32, coverage: &[u8], slots: &[u8], prompt_of: &[u8; 256]) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        let src = y * w;
        let dst = (h - 1 - y) * w;
        for x in 0..w {
            let slot = slots[src + x];
            let px = &mut rgba[(dst + x) * 4..(dst + x) * 4 + 4];
            px[0] = coverage[src + x];
            px[1] = slot;
            px[2] = prompt_of[slot as usize];
            px[3] = 255;
        }
    }
    rgba
}

/// Sets (or adds, after the `// @video` line or else the first comment line) a shader's
/// `// @segment` line.
#[allow(dead_code)]
pub fn set_spec(source: &str, spec: &Spec) -> String {
    let line = format!("// @segment {}", spec.text());
    let mut out: Vec<String> = Vec::new();
    let mut done = false;
    for l in source.lines() {
        if !done && l.trim().starts_with("// @segment") {
            out.push(line.clone());
            done = true;
        } else {
            out.push(l.to_string());
        }
    }
    if !done {
        let at = out
            .iter()
            .position(|l| l.trim().starts_with("// @video"))
            .map(|i| i + 1)
            .unwrap_or(usize::from(out.first().is_some_and(|l| l.trim_start().starts_with("//"))));
        out.insert(at, line);
    }
    let mut s = out.join("\n");
    if source.ends_with('\n') {
        s.push('\n');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs_parse() {
        assert_eq!(Spec::parse("// x\n// @video camera\n// @segment person;  red   car\n").unwrap().prompts, vec!["person", "red car"]);
        assert_eq!(Spec::parse("// @segment cat, dog").unwrap().text(), "cat; dog");
        assert_eq!(Spec::parse("// @segment  ;"), None);
        assert_eq!(Spec::parse("void mainImage() {}"), None);
    }

    #[test]
    fn set_spec_goes_after_the_video_line() {
        let src = "// Title\n// @video camera\nvoid f();\n";
        let spec = Spec { prompts: vec!["person".into()] };
        assert_eq!(set_spec(src, &spec), "// Title\n// @video camera\n// @segment person\nvoid f();\n");
        let again = set_spec(&set_spec(src, &spec), &Spec { prompts: vec!["cat".into(), "dog".into()] });
        assert_eq!(again, "// Title\n// @video camera\n// @segment cat; dog\nvoid f();\n");
    }

    #[test]
    fn pack_flips_and_numbers_prompts() {
        // 1×2: top pixel is instance 1 (prompt 2), bottom is background.
        let mut prompt_of = [0u8; 256];
        prompt_of[1] = 2;
        let rgba = pack(1, 2, &[200, 0], &[1, 0], &prompt_of);
        assert_eq!(rgba, vec![0, 0, 0, 255, 200, 1, 2, 255]);
    }

    #[test]
    fn text_controls_fill_in_prompts() {
        let spec = Spec::parse("// @segment {who}; red car").unwrap();
        assert!(spec.refers_to("who") && !spec.refers_to("car"));
        let texts = |name: &str| (name == "who").then_some("person, dog");
        assert_eq!(spec.resolve(texts).unwrap().prompts, vec!["person", "dog", "red car"]);
        // A missing or empty text adds nothing; nothing at all is no segmentation.
        assert_eq!(Spec::parse("// @segment {nobody}").unwrap().resolve(texts), None);
        assert_eq!(Spec::parse("// @segment { who }").unwrap().resolve(texts).unwrap().prompts, vec!["person", "dog"]);
    }

    #[test]
    fn a_node_takes_its_pipeline_along_when_its_prompts_change() {
        NO_PIPELINES.set(true);
        let mut hub = Hub::default();
        let key = |p: &str| Key { source: Source::Input(9), spec: Spec { prompts: vec![p.into()] }, kind: Kind::Local };
        hub.update(1, &key("cat"), None);
        hub.update(1, &key("dog"), None);
        assert_eq!(hub.sessions.len(), 1);
        assert_eq!(hub.sessions[&key("dog")].input.0.lock().unwrap().prompts.as_ref().unwrap().prompts, vec!["dog"]);
        // Shared with another node: the old one keeps running and the node gets its own.
        hub.update(2, &key("dog"), None);
        hub.update(1, &key("cow"), None);
        assert_eq!(hub.sessions.len(), 2);
    }

    #[test]
    fn masks_pair_with_their_frames() {
        let io = Io { input: Default::default(), output: Default::default(), stop: Default::default() };
        let frame = |seq| Arc::new(Frame { width: 1, height: 1, bgra: vec![0; 4], seq });
        io.input.0.lock().unwrap().frame = Some(frame(5));
        assert_eq!(io.next_frame(0, Duration::ZERO).unwrap().seq, 5);
        assert!(io.next_frame(5, Duration::ZERO).is_none());
        io.input.0.lock().unwrap().frame = Some(frame(6));
        io.next_frame(5, Duration::ZERO).unwrap();
        io.publish(Mask { width: 1, height: 1, rgba: vec![0; 4], seq: 5, instances: vec![] });
        assert_eq!(io.output.lock().unwrap().latest.as_ref().unwrap().video.as_ref().unwrap().seq, 5);
    }
}
