//! NDI receive: finds sources on the network and pulls BGRA frames from one, through the same
//! installed NDI runtime the sender uses (nothing proprietary is bundled).

use std::ffi::{CStr, CString, c_char, c_void};
use std::time::{Duration, Instant};

use super::{Frame, Sink};
use crate::ndi::{FOURCC_BGRA, Runtime, VideoFrameV2};

#[repr(C)]
struct FindCreate {
    show_local_sources: bool,
    groups: *const c_char,
    extra_ips: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Source {
    name: *const c_char,
    url: *const c_char,
}

#[repr(C)]
struct RecvCreateV3 {
    source: Source,
    color_format: i32,
    bandwidth: i32,
    allow_video_fields: bool,
    name: *const c_char,
}

const COLOR_BGRX_BGRA: i32 = 0;
const BANDWIDTH_HIGHEST: i32 = 100;
const FRAME_VIDEO: i32 = 1;
const FOURCC_BGRX: u32 = u32::from_le_bytes(*b"BGRX");

type FindCreateFn = unsafe extern "C" fn(*const FindCreate) -> *mut c_void;
type FindWait = unsafe extern "C" fn(*mut c_void, u32) -> bool;
type FindSources = unsafe extern "C" fn(*mut c_void, *mut u32) -> *const Source;
type FindDestroy = unsafe extern "C" fn(*mut c_void);
type RecvCreate = unsafe extern "C" fn(*const RecvCreateV3) -> *mut c_void;
type RecvCapture = unsafe extern "C" fn(*mut c_void, *mut VideoFrameV2, *mut c_void, *mut c_void, u32) -> i32;
type RecvFree = unsafe extern "C" fn(*mut c_void, *const VideoFrameV2);
type RecvDestroy = unsafe extern "C" fn(*mut c_void);

fn symbol<T: Copy>(rt: &Runtime, name: &[u8]) -> Result<T, String> {
    unsafe { rt.lib.get::<T>(name).map(|s| *s).map_err(|e| e.to_string()) }
}

/// A running NDI finder.
struct Finder<'a> {
    rt: &'a Runtime,
    find: *mut c_void,
}

impl<'a> Finder<'a> {
    fn new(rt: &'a Runtime) -> Result<Finder<'a>, String> {
        let create: FindCreateFn = symbol(rt, b"NDIlib_find_create_v2\0")?;
        let settings = FindCreate { show_local_sources: true, groups: std::ptr::null(), extra_ips: std::ptr::null() };
        let find = unsafe { create(&settings) };
        if find.is_null() {
            return Err("NDI couldn't start looking for sources".into());
        }
        Ok(Finder { rt, find })
    }

    fn wait(&self, ms: u32) {
        if let Ok(wait) = symbol::<FindWait>(self.rt, b"NDIlib_find_wait_for_sources\0") {
            unsafe { wait(self.find, ms) };
        }
    }

    /// The sources seen so far, with their names (valid until the next call).
    fn sources(&self) -> Vec<(String, Source)> {
        let Ok(get) = symbol::<FindSources>(self.rt, b"NDIlib_find_get_current_sources\0") else { return Vec::new() };
        let mut n = 0u32;
        let list = unsafe { get(self.find, &mut n) };
        (0..n as usize)
            .filter_map(|i| {
                let s = unsafe { *list.add(i) };
                (!s.name.is_null()).then(|| (unsafe { CStr::from_ptr(s.name) }.to_string_lossy().into_owned(), s))
            })
            .collect()
    }
}

impl Drop for Finder<'_> {
    fn drop(&mut self) {
        if let Ok(destroy) = symbol::<FindDestroy>(self.rt, b"NDIlib_find_destroy\0") {
            unsafe { destroy(self.find) };
        }
    }
}

/// NDI source names visible within `wait`. Empty without a runtime.
pub fn sources(wait: Duration) -> Vec<String> {
    let Some(rt) = Runtime::load() else { return Vec::new() };
    let Ok(finder) = Finder::new(&rt) else { return Vec::new() };
    let end = Instant::now() + wait;
    while Instant::now() < end {
        finder.wait(200);
    }
    finder.sources().into_iter().map(|(n, _)| n).collect()
}

/// Receives from the source called `wanted` (or containing it; empty: the first found),
/// waiting for it to appear.
pub fn receive(wanted: &str, sink: &Sink) -> Result<(), String> {
    let rt = Runtime::load().ok_or("no NDI runtime found (install NDI Tools, see UA-10)")?;
    let finder = Finder::new(&rt)?;
    let label = if wanted.is_empty() { "any NDI source".to_string() } else { wanted.to_string() };
    sink.status(Ok(format!("looking for {label}…")));
    let lower = wanted.to_lowercase();
    let (name, source) = loop {
        if sink.stopped() {
            return Ok(());
        }
        finder.wait(250);
        let list = finder.sources();
        let pick = list
            .iter()
            .find(|(n, _)| n == wanted)
            .or_else(|| list.iter().find(|(n, _)| n.to_lowercase().contains(&lower)));
        if let Some(found) = pick {
            break found.clone();
        }
    };

    let create: RecvCreate = symbol(&rt, b"NDIlib_recv_create_v3\0")?;
    let capture: RecvCapture = symbol(&rt, b"NDIlib_recv_capture_v2\0")?;
    let free: RecvFree = symbol(&rt, b"NDIlib_recv_free_video_v2\0")?;
    let destroy: RecvDestroy = symbol(&rt, b"NDIlib_recv_destroy\0")?;
    let recv_name = CString::new("feedback").unwrap();
    let settings = RecvCreateV3 {
        source,
        color_format: COLOR_BGRX_BGRA,
        bandwidth: BANDWIDTH_HIGHEST,
        allow_video_fields: false,
        name: recv_name.as_ptr(),
    };
    let recv = unsafe { create(&settings) };
    // The finder owns the source strings; keep it alive until connected.
    drop(finder);
    if recv.is_null() {
        return Err(format!("NDI couldn't connect to {name}"));
    }
    sink.status(Ok(format!("{name} (connecting)")));
    let mut size = (0, 0);
    while !sink.stopped() {
        let mut frame: VideoFrameV2 = unsafe { std::mem::zeroed() };
        let kind = unsafe { capture(recv, &mut frame, std::ptr::null_mut(), std::ptr::null_mut(), 250) };
        if kind != FRAME_VIDEO {
            continue;
        }
        let (w, h) = (frame.xres.max(0) as u32, frame.yres.max(0) as u32);
        let ok = (frame.fourcc == FOURCC_BGRA || frame.fourcc == FOURCC_BGRX) && w > 0 && h > 0 && !frame.data.is_null();
        if ok {
            let pitch = frame.line_stride_in_bytes.max(w as i32 * 4) as usize;
            let data = unsafe { std::slice::from_raw_parts(frame.data, pitch * h as usize) };
            let out = Frame::from_top_down(w, h, data, pitch, sink.next_seq(), frame.fourcc == FOURCC_BGRA);
            if size != (w, h) {
                size = (w, h);
                sink.status(Ok(format!("{name} {w}×{h}")));
            }
            sink.publish(out);
        }
        unsafe { free(recv, &frame) };
    }
    unsafe { destroy(recv) };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sends a gradient with our own NDI sender and receives it back. Needs an NDI runtime:
    /// `cargo test ndi_loopback -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn ndi_loopback() {
        use gpui_kit::RenderImage;
        use std::sync::Arc;
        let name = format!("feedback loopback {}", std::process::id());
        let sender = crate::ndi::NdiSender::start(&name).expect("NDI runtime");
        let (w, h) = (64u32, 32u32);
        // Top row red, the rest blue, in BGRA.
        let mut bytes = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                bytes[i..i + 4].copy_from_slice(if y == 0 { &[0, 0, 255, 255] } else { &[255, 0, 0, 255] });
            }
        }
        let buffer = image::RgbaImage::from_raw(w, h, bytes).unwrap();
        let image = Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(buffer)]));
        let mut hub = crate::video::Hub::default();
        let spec = crate::video::Spec::Ndi(name.clone());
        let end = Instant::now() + Duration::from_secs(15);
        loop {
            sender.send(image.clone());
            let (frame, status) = hub.latest(&spec);
            if let Some(f) = frame {
                println!("status: {status:?}");
                assert_eq!((f.width, f.height), (w, h));
                // Bottom-up: the last row in the frame is the top row sent (red).
                let top = ((h - 1) * w * 4) as usize;
                // NDI compresses, so compare loosely.
                let near = |got: &[u8], want: [u8; 3]| got.iter().zip(want).all(|(g, w)| (*g as i32 - w as i32).abs() < 40);
                // Take pixels away from the top edge's chroma bleed.
                let top_mid = top + (w as usize / 2) * 4;
                println!("top {:?} bottom {:?}", &f.bgra[top_mid..top_mid + 4], &f.bgra[0..4]);
                assert!(near(&f.bgra[top_mid..top_mid + 3], [0, 0, 255]) || f.bgra[top_mid + 2] > f.bgra[top_mid], "top row should be red");
                assert!(near(&f.bgra[0..3], [255, 0, 0]), "bottom row should be blue");
                break;
            }
            assert!(Instant::now() < end, "no frame; status {status:?}");
            std::thread::sleep(Duration::from_millis(30));
        }
    }
}
