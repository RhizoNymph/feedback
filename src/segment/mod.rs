//! Segmentation: a node whose shader has a `// @video <source>` line and a
//! `// @segment person; red car` line gets `iMask`, a mask of every instance of those
//! prompts in its video, kept in step with `iVideo` (ADR-71).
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
}

#[derive(Default)]
struct Output {
    latest: Option<Aligned>,
    status: Option<Result<String, String>>,
}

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

    /// Publishes a mask, paired with the frame it was made from if that's still around.
    pub fn publish(&self, mask: Mask) {
        let video = self.input.0.lock().unwrap().recent.iter().find(|f| f.seq == mask.seq).cloned();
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

/// Identifies a running segmentation.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Key {
    pub video: video::Spec,
    pub spec: Spec,
    pub kind: Kind,
}

/// The running segmentations, owned by the render thread.
#[derive(Default)]
pub struct Hub {
    sessions: HashMap<Key, Session>,
}

impl Hub {
    /// Hands `frame` (the newest from the node's video source) to the segmentation for `key`,
    /// starting it if needed, and returns its newest mask and status line.
    pub fn update(&mut self, key: &Key, frame: Option<&Arc<Frame>>) -> (Option<Aligned>, Option<Result<String, String>>) {
        let session = self.sessions.entry(key.clone()).or_insert_with(|| start(key.clone()));
        session.last_wanted = Instant::now();
        if let Some(f) = frame {
            let (lock, cvar) = &*session.input;
            let mut input = lock.lock().unwrap();
            if input.frame.as_ref().is_none_or(|old| old.seq != f.seq) {
                input.frame = Some(f.clone());
                cvar.notify_all();
            }
        }
        let output = session.output.lock().unwrap();
        (output.latest.clone(), output.status.clone())
    }

    /// Stops segmentations nobody has asked for lately.
    pub fn tidy(&mut self) {
        self.sessions.retain(|_, s| s.last_wanted.elapsed() < LINGER);
    }
}

fn start(key: Key) -> Session {
    let input: Arc<(Mutex<Input>, Condvar)> = Default::default();
    let output: Arc<Mutex<Output>> = Default::default();
    let stop = Arc::new(AtomicBool::new(false));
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
