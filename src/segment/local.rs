//! The local pipeline: a Python worker (`segment/worker.py`, embedded here) running a YOLOE
//! detector and an EdgeTAM tracker on this machine's GPU (ADR-71).
//!
//! The worker is started with the Python in `%LOCALAPPDATA%\feedback\segment\venv` (made by
//! `segment\setup.ps1`), or `FEEDBACK_SEGMENT_PYTHON`; models live in `..\segment\models`. It talks over stdin/stdout in
//! little-endian messages, `u32 length, u8 kind, payload`:
//! - to the worker: `PROMPTS` (JSON `{"prompts": [..]}`), `FRAME` (`u64 seq, u32 w, u32 h`,
//!   then RGB, top row first)
//! - from it: `STATUS` (JSON `{"status": ".."}` or `{"error": ".."}`, with `"ready": true`
//!   once it has loaded its models and reads its input), and for every frame
//!   a `MASK` (`u64 seq, u32 w, u32 h, u32 json length`, JSON
//!   `{"instances": [{"slot", "prompt", "score"}], ..}`, then a coverage plane and a slot
//!   plane of `w * h` bytes each, top row first)
//!
//! At most two frames are in flight, so the worker has the next frame as soon as it's done;
//! it skips (replies with an empty mask to) any frame that's replaced while it's busy.

use std::io::{BufReader, BufWriter, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::{Instance, Io, Mask, Spec};
use crate::video::Frame;

pub const WORKER: &str = include_str!("../../segment/worker.py");

const PROMPTS: u8 = 1;
const FRAME: u8 = 2;
const STATUS: u8 = 3;
const MASK: u8 = 4;

/// Frames are shrunk to at most this wide before they're sent; the models work at 640 to
/// 1024 pixels anyway.
const MAX_WIDTH: u32 = 960;
const IN_FLIGHT: usize = 2;

fn base_dir() -> PathBuf {
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    local.join("feedback").join("segment")
}

fn python() -> Result<PathBuf, String> {
    if let Some(p) = std::env::var_os("FEEDBACK_SEGMENT_PYTHON") {
        return Ok(p.into());
    }
    let p = base_dir().join("venv").join("Scripts").join("python.exe");
    if p.exists() {
        Ok(p)
    } else {
        Err(format!("segmentation isn't set up: run segment\\setup.ps1 (no Python at {})", p.display()))
    }
}

/// Kills the worker when the pipeline stops.
struct Worker(Child);

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub fn run(spec: &Spec, io: &Io) -> Result<(), String> {
    let python = python()?;
    let dir = base_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let models = dir.join("models");
    std::fs::create_dir_all(&models).map_err(|e| format!("{}: {e}", models.display()))?;
    let script = dir.join("worker.py");
    if std::fs::read_to_string(&script).ok().as_deref() != Some(WORKER) {
        std::fs::write(&script, WORKER).map_err(|e| format!("{}: {e}", script.display()))?;
    }

    io.status(Ok("starting the local worker…".into()));
    let mut command = Command::new(&python);
    command
        .arg("-u")
        .arg(&script)
        // Models are downloaded into (and loaded from) the working directory.
        .current_dir(&models)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().map_err(|e| format!("couldn't start {}: {e}", python.display()))?;
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let mut worker = Worker(child);

    // The last lines the worker printed, for when it dies.
    let log: Arc<Mutex<Vec<String>>> = Default::default();
    {
        let log = log.clone();
        std::thread::Builder::new()
            .name("segment worker log".into())
            .spawn(move || {
                use std::io::BufRead;
                for line in std::io::BufReader::new(stderr).lines().map_while(Result::ok) {
                    eprintln!("segment worker: {line}");
                    let mut log = log.lock().unwrap();
                    if log.len() == 20 {
                        log.remove(0);
                    }
                    log.push(line);
                }
            })
            .map_err(|e| e.to_string())?;
    }

    let mut out = BufWriter::new(stdin);
    let mut prompts_json = serde_json::json!({ "prompts": spec.prompts }).to_string();

    let in_flight = AtomicUsize::new(0);
    // Nothing is written to the worker before it says it's ready (see worker.py), so a
    // worker stuck loading can't block us in a write.
    let ready = AtomicBool::new(false);
    // How many prompts there are now (a node's prompts can change while it runs).
    let prompts = AtomicUsize::new(spec.prompts.len());
    std::thread::scope(|scope| {
        let reader = std::thread::Builder::new()
            .name("segment worker read".into())
            .spawn_scoped(scope, || read_loop(BufReader::new(stdout), io, &in_flight, &ready, &prompts))
            .map_err(|e| e.to_string())?;

        let mut last = 0;
        let mut sent_prompts = false;
        let died = loop {
            if io.stopped() {
                break false;
            }
            if reader.is_finished() || matches!(worker.0.try_wait(), Ok(Some(_))) {
                break true;
            }
            if !ready.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            if let Some(new) = io.new_prompts(last) {
                prompts_json = serde_json::json!({ "prompts": new.prompts }).to_string();
                prompts.store(new.prompts.len(), Ordering::Release);
                sent_prompts = false;
            }
            if !sent_prompts {
                sent_prompts = true;
                if send(&mut out, PROMPTS, prompts_json.as_bytes()).is_err() {
                    break true;
                }
            }
            if in_flight.load(Ordering::Acquire) >= IN_FLIGHT {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            let Some(frame) = io.next_frame(last, Duration::from_millis(100)) else { continue };
            last = frame.seq;
            let payload = encode_frame(&frame);
            in_flight.fetch_add(1, Ordering::AcqRel);
            if send(&mut out, FRAME, &payload).is_err() {
                break true;
            }
        };
        // Killing the worker ends the reader.
        drop(out);
        drop(worker);
        let read_result = reader.join().unwrap_or_else(|_| Err("the reader panicked".into()));
        if !died {
            return Ok(());
        }
        let tail = log.lock().unwrap().iter().rev().find(|l| !l.trim().is_empty()).cloned();
        Err(match (read_result, tail) {
            (Err(e), _) => e,
            (Ok(()), Some(line)) => format!("the segmentation worker stopped: {line}"),
            (Ok(()), None) => "the segmentation worker stopped".into(),
        })
    })
}

fn send(out: &mut impl Write, kind: u8, payload: &[u8]) -> std::io::Result<()> {
    out.write_all(&(payload.len() as u32 + 1).to_le_bytes())?;
    out.write_all(&[kind])?;
    out.write_all(payload)?;
    out.flush()
}

/// `seq, w, h`, then RGB top row first, box-filtered down to at most `MAX_WIDTH` wide.
pub fn encode_frame(f: &Frame) -> Vec<u8> {
    let k = f.width.div_ceil(MAX_WIDTH).max(1) as usize;
    let (w, h) = (f.width as usize / k, f.height as usize / k);
    let mut out = Vec::with_capacity(16 + w * h * 3);
    out.extend_from_slice(&f.seq.to_le_bytes());
    out.extend_from_slice(&(w as u32).to_le_bytes());
    out.extend_from_slice(&(h as u32).to_le_bytes());
    let stride = f.width as usize * 4;
    let rows = f.height as usize;
    let n = (k * k) as u32;
    for y in 0..h {
        for x in 0..w {
            let mut sum = [0u32; 3];
            for dy in 0..k {
                // Frames are stored bottom row first.
                let row = rows - 1 - (y * k + dy);
                for dx in 0..k {
                    let i = row * stride + (x * k + dx) * 4;
                    sum[0] += f.bgra[i + 2] as u32;
                    sum[1] += f.bgra[i + 1] as u32;
                    sum[2] += f.bgra[i] as u32;
                }
            }
            out.extend(sum.map(|s| (s / n) as u8));
        }
    }
    out
}

fn read_loop(mut input: impl Read, io: &Io, in_flight: &AtomicUsize, ready: &AtomicBool, prompts: &AtomicUsize) -> Result<(), String> {
    loop {
        let mut head = [0u8; 5];
        if input.read_exact(&mut head).is_err() {
            return Ok(()); // The worker went away; `run` explains why.
        }
        let len = u32::from_le_bytes(head[..4].try_into().unwrap()) as usize;
        let mut body = vec![0u8; len.saturating_sub(1)];
        input.read_exact(&mut body).map_err(|e| e.to_string())?;
        match head[4] {
            STATUS => {
                let v: serde_json::Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
                if let Some(s) = v.get("status").and_then(|s| s.as_str()) {
                    io.status(Ok(s.to_string()));
                }
                if let Some(e) = v.get("error").and_then(|s| s.as_str()) {
                    io.status(Err(e.to_string()));
                }
                if v.get("ready").and_then(|r| r.as_bool()) == Some(true) {
                    ready.store(true, Ordering::Release);
                }
            }
            MASK => {
                // Every frame gets exactly one reply, and only this thread subtracts.
                if in_flight.load(Ordering::Acquire) > 0 {
                    in_flight.fetch_sub(1, Ordering::AcqRel);
                }
                if let Some((mask, status)) = decode_mask(&body, prompts.load(Ordering::Acquire)) {
                    if let Some(s) = status {
                        io.status(Ok(s));
                    }
                    io.publish(mask);
                }
            }
            _ => {}
        }
    }
}

/// A `MASK` message's body as a mask, and the status line the worker sent with it.
pub fn decode_mask(body: &[u8], prompts: usize) -> Option<(Mask, Option<String>)> {
    let u32_at = |i: usize| Some(u32::from_le_bytes(body.get(i..i + 4)?.try_into().ok()?));
    let seq = u64::from_le_bytes(body.get(..8)?.try_into().ok()?);
    let (w, h, json_len) = (u32_at(8)?, u32_at(12)?, u32_at(16)? as usize);
    if w == 0 || h == 0 {
        return None; // A frame the worker skipped.
    }
    let json: serde_json::Value = serde_json::from_slice(body.get(20..20 + json_len)?).ok()?;
    let n = (w * h) as usize;
    let planes = body.get(20 + json_len..20 + json_len + 2 * n)?;
    let (coverage, slots) = planes.split_at(n);
    let mut prompt_of = [0u8; 256];
    let mut instances = Vec::new();
    for i in json.get("instances").and_then(|v| v.as_array()).into_iter().flatten() {
        let slot = i.get("slot").and_then(|v| v.as_u64()).filter(|s| (1..256).contains(s))? as u8;
        let prompt = i.get("prompt").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        prompt_of[slot as usize] = (prompt.min(prompts.saturating_sub(1)) + 1) as u8;
        instances.push(Instance { slot, prompt, score: i.get("score").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32 });
    }
    let status = json.get("status").and_then(|s| s.as_str()).map(str::to_string);
    let rgba = super::pack(w, h, coverage, slots, &prompt_of);
    Some((Mask { width: w, height: h, rgba, seq, instances }, status))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_shrink_and_turn_top_down_rgb() {
        // 2000×2 → factor 3 → 666×0? No: height 2 / 3 = 0 rows; use 4 rows.
        let (w, h) = (1920u32, 4u32);
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        // Bottom-up storage: the last stored rows are the top of the picture; make them red.
        for row in 2..4 {
            for x in 0..w as usize {
                let i = (row * w as usize + x) * 4;
                bgra[i + 2] = 255;
            }
        }
        let msg = encode_frame(&Frame { width: w, height: h, bgra, seq: 7 });
        assert_eq!(u64::from_le_bytes(msg[..8].try_into().unwrap()), 7);
        assert_eq!(u32::from_le_bytes(msg[8..12].try_into().unwrap()), 960);
        assert_eq!(u32::from_le_bytes(msg[12..16].try_into().unwrap()), 2);
        assert_eq!(&msg[16..19], &[255, 0, 0], "top row is red");
        assert_eq!(&msg[16 + 960 * 3..16 + 960 * 3 + 3], &[0, 0, 0], "bottom row is black");
    }

    /// Runs the real worker on ultralytics' sample photo of people by a bus. Needs
    /// `segment\setup.ps1` (and downloads the model on first run).
    #[test]
    #[ignore]
    fn the_worker_finds_people() {
        use crate::segment::{Hub, Key, Kind};
        let python = python().unwrap();
        let png = std::env::temp_dir().join("feedback-segment-bus.png");
        let script = format!(
            "import ultralytics, os; from PIL import Image; Image.open(os.path.join(os.path.dirname(ultralytics.__file__), 'assets', 'bus.jpg')).convert('RGB').save(r'{}')",
            png.display()
        );
        assert!(Command::new(&python).args(["-c", &script]).status().unwrap().success());
        let img = image::open(&png).unwrap().to_rgba8();
        let (w, h) = img.dimensions();
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for (x, y, p) in img.enumerate_pixels() {
            let i = (((h - 1 - y) * w + x) * 4) as usize;
            bgra[i..i + 4].copy_from_slice(&[p[2], p[1], p[0], 255]);
        }
        let mut hub = Hub::default();
        let key = Key { source: crate::segment::Source::Video(crate::video::Spec::Camera(String::new())), spec: Spec { prompts: vec!["person".into(), "bus".into()] }, kind: Kind::Local };
        let start = std::time::Instant::now();
        let mut seq = 0;
        let found = loop {
            seq += 1;
            let frame = Arc::new(Frame { width: w, height: h, bgra: bgra.clone(), seq });
            let (aligned, status) = hub.update(0, &key, Some(&frame));
            if let Some(Err(e)) = &status {
                panic!("{e}");
            }
            if let Some(a) = aligned.filter(|a| !a.mask.instances.is_empty()) {
                break a;
            }
            assert!(start.elapsed() < Duration::from_secs(180), "no mask yet: {status:?}");
            std::thread::sleep(Duration::from_millis(30));
        };
        let people = found.mask.instances.iter().filter(|i| i.prompt == 0).count();
        let buses = found.mask.instances.iter().filter(|i| i.prompt == 1).count();
        eprintln!("{people} people, {buses} buses; {}×{}; {:?}", found.mask.width, found.mask.height, hub.update(0, &key, None).1);
        assert!(people >= 3 && buses == 1, "{:?}", found.mask.instances);
        assert!(found.video.is_some(), "the mask is paired with its frame");
        let covered = found.mask.rgba.chunks(4).filter(|p| p[0] > 128).count() as f32 / (found.mask.width * found.mask.height) as f32;
        assert!(covered > 0.2, "{covered}");
        // Slots and prompts agree with the instance list.
        for px in found.mask.rgba.chunks(4).filter(|p| p[1] > 0) {
            let inst = found.mask.instances.iter().find(|i| i.slot == px[1]).expect("a slot with no instance");
            assert_eq!(px[2] as usize, inst.prompt + 1);
        }
    }

    /// Switches a running worker's prompts (as typing into a text control does): the same
    /// session should start finding the new prompt without a restart. Needs `segment\setup.ps1`.
    #[test]
    #[ignore]
    fn the_worker_switches_prompts_live() {
        use crate::segment::{Hub, Key, Kind, Source};
        let python = python().unwrap();
        let png = std::env::temp_dir().join("feedback-segment-bus.png");
        let script = format!(
            "import ultralytics, os; from PIL import Image; Image.open(os.path.join(os.path.dirname(ultralytics.__file__), 'assets', 'bus.jpg')).convert('RGB').save(r'{}')",
            png.display()
        );
        assert!(Command::new(&python).args(["-c", &script]).status().unwrap().success());
        let img = image::open(&png).unwrap().to_rgba8();
        let (w, h) = img.dimensions();
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for (x, y, p) in img.enumerate_pixels() {
            let i = (((h - 1 - y) * w + x) * 4) as usize;
            bgra[i..i + 4].copy_from_slice(&[p[2], p[1], p[0], 255]);
        }
        let mut hub = Hub::default();
        let key = |p: &str| Key { source: Source::Input(1), spec: Spec { prompts: vec![p.into()] }, kind: Kind::Local };
        let mut seq = 0;
        let mut wait_for = |hub: &mut Hub, key: &Key, limit: Duration| -> (Vec<Instance>, Duration) {
            let start = std::time::Instant::now();
            loop {
                seq += 1;
                let frame = Arc::new(Frame { width: w, height: h, bgra: bgra.clone(), seq });
                let (aligned, status) = hub.update(7, key, Some(&frame));
                if let Some(Err(e)) = &status {
                    panic!("{e}");
                }
                if let Some(a) = aligned.filter(|a| !a.mask.instances.is_empty()) {
                    return (a.mask.instances.clone(), start.elapsed());
                }
                assert!(start.elapsed() < limit, "nothing found for {:?}: {status:?}", key.spec);
                std::thread::sleep(Duration::from_millis(30));
            }
        };
        let (people, first) = wait_for(&mut hub, &key("person"), Duration::from_secs(180));
        assert!(people.len() >= 3, "{people:?}");
        let (buses, switch) = wait_for(&mut hub, &key("bus"), Duration::from_secs(20));
        eprintln!("person: {} found after {first:?}; switched to bus: {} found after {switch:?}", people.len(), buses.len());
        assert_eq!(buses.len(), 1, "{buses:?}");
        assert!(switch < first, "switching ({switch:?}) should beat starting ({first:?})");
    }

    #[test]
    fn masks_decode() {
        let json = br#"{"instances":[{"slot":1,"prompt":1,"score":0.9}],"status":"ok"}"#;
        let mut body = Vec::new();
        body.extend_from_slice(&3u64.to_le_bytes());
        body.extend_from_slice(&1u32.to_le_bytes());
        body.extend_from_slice(&2u32.to_le_bytes());
        body.extend_from_slice(&(json.len() as u32).to_le_bytes());
        body.extend_from_slice(json);
        body.extend_from_slice(&[255, 0, 1, 0]);
        let (mask, status) = decode_mask(&body, 2).unwrap();
        assert_eq!(status.as_deref(), Some("ok"));
        assert_eq!(mask.seq, 3);
        assert_eq!(mask.instances, vec![Instance { slot: 1, prompt: 1, score: 0.9 }]);
        // Top pixel (instance 1, prompt 2) ends up in the last row.
        assert_eq!(mask.rgba, vec![0, 0, 0, 255, 255, 1, 2, 255]);
    }
}
