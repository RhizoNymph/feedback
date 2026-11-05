//! NDI output: sends node images over the network (Resolume, OBS, vMix...). Uses the NDI
//! runtime installed on the machine (NDI Tools or another app's copy), loaded at run time,
//! so nothing proprietary is bundled.

use std::ffi::{CString, c_char, c_void};
use std::sync::Arc;

use gpui_kit::RenderImage;

#[repr(C)]
struct SendCreate {
    name: *const c_char,
    groups: *const c_char,
    clock_video: bool,
    clock_audio: bool,
}

#[repr(C)]
pub(crate) struct VideoFrameV2 {
    pub xres: i32,
    pub yres: i32,
    pub fourcc: u32,
    pub frame_rate_n: i32,
    pub frame_rate_d: i32,
    pub picture_aspect_ratio: f32,
    pub frame_format_type: i32,
    pub timecode: i64,
    pub data: *mut u8,
    pub line_stride_in_bytes: i32,
    pub metadata: *const c_char,
    pub timestamp: i64,
}

pub(crate) const FOURCC_BGRA: u32 = u32::from_le_bytes(*b"BGRA");
const PROGRESSIVE: i32 = 1;
const TIMECODE_SYNTHESIZE: i64 = i64::MAX;

type Initialize = unsafe extern "C" fn() -> bool;
type SendCreateFn = unsafe extern "C" fn(*const SendCreate) -> *mut c_void;
type SendVideo = unsafe extern "C" fn(*mut c_void, *const VideoFrameV2);
type SendDestroy = unsafe extern "C" fn(*mut c_void);

/// The loaded runtime.
pub(crate) struct Runtime {
    pub lib: libloading::Library,
}

fn candidates() -> Vec<std::path::PathBuf> {
    const DLL: &str = "Processing.NDI.Lib.x64.dll";
    let mut out = Vec::new();
    for var in ["NDI_RUNTIME_DIR_V6", "NDI_RUNTIME_DIR_V5", "NDI_RUNTIME_DIR_V4"] {
        if let Some(dir) = std::env::var_os(var) {
            out.push(std::path::PathBuf::from(dir).join(DLL));
        }
    }
    for dir in [
        r"C:\Program Files\NDI\NDI 6 Runtime\v6",
        r"C:\Program Files\NDI\NDI 5 Runtime\v5",
        r"C:\Program Files\NDI\NDI 6 Tools\Runtime",
        r"C:\Program Files\Resolume Arena",
        r"C:\Program Files\Resolume Avenue",
        r"C:\Program Files\Derivative\TouchDesigner\bin",
        r"C:\Program Files\obs-studio\obs-plugins\64bit",
    ] {
        out.push(std::path::PathBuf::from(dir).join(DLL));
    }
    out
}

impl Runtime {
    pub fn load() -> Option<Runtime> {
        for path in candidates().into_iter().filter(|p| p.is_file()) {
            // SAFETY: loading the NDI runtime runs its initialisers; it's a well-known library.
            let Ok(lib) = (unsafe { libloading::Library::new(&path) }) else { continue };
            let ok = unsafe { lib.get::<Initialize>(b"NDIlib_initialize\0").map(|f| f()).unwrap_or(false) };
            if ok {
                return Some(Runtime { lib });
            }
        }
        None
    }
}

/// One NDI source, fed from its own thread (sending blocks while NDI compresses).
pub struct NdiSender {
    tx: flume::Sender<Arc<RenderImage>>,
    pub name: String,
}

impl NdiSender {
    /// Starts a source called `name`. Fails if no NDI runtime is installed.
    pub fn start(name: &str) -> Result<NdiSender, String> {
        let runtime = Runtime::load().ok_or("no NDI runtime found (install NDI Tools, see UA-10)")?;
        let (tx, rx) = flume::bounded::<Arc<RenderImage>>(1);
        let cname = CString::new(name).map_err(|e| e.to_string())?;
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("ndi".into())
            .spawn(move || unsafe {
                let create: libloading::Symbol<SendCreateFn> = match runtime.lib.get(b"NDIlib_send_create\0") {
                    Ok(f) => f,
                    Err(e) => return drop(ready_tx.send(Err(e.to_string()))),
                };
                let send: libloading::Symbol<SendVideo> = runtime.lib.get(b"NDIlib_send_send_video_v2\0").unwrap();
                let destroy: libloading::Symbol<SendDestroy> = runtime.lib.get(b"NDIlib_send_destroy\0").unwrap();
                let settings = SendCreate { name: cname.as_ptr(), groups: std::ptr::null(), clock_video: false, clock_audio: false };
                let sender = create(&settings);
                if sender.is_null() {
                    return drop(ready_tx.send(Err("NDI refused to create the sender".into())));
                }
                let _ = ready_tx.send(Ok(()));
                while let Ok(image) = rx.recv() {
                    let size = image.size(0);
                    let (w, h) = (size.width.0, size.height.0);
                    let Some(bytes) = image.as_bytes(0) else { continue };
                    let frame = VideoFrameV2 {
                        xres: w,
                        yres: h,
                        fourcc: FOURCC_BGRA,
                        frame_rate_n: 60_000,
                        frame_rate_d: 1000,
                        picture_aspect_ratio: w as f32 / h.max(1) as f32,
                        frame_format_type: PROGRESSIVE,
                        timecode: TIMECODE_SYNTHESIZE,
                        data: bytes.as_ptr() as *mut u8,
                        line_stride_in_bytes: w * 4,
                        metadata: std::ptr::null(),
                        timestamp: 0,
                    };
                    send(sender, &frame);
                }
                destroy(sender);
            })
            .map_err(|e| e.to_string())?;
        ready_rx.recv().map_err(|e| e.to_string())??;
        Ok(NdiSender { tx, name: name.to_string() })
    }

    /// Queues a frame; skipped if the previous one is still being sent.
    pub fn send(&self, image: Arc<RenderImage>) {
        let _ = self.tx.try_send(image);
    }
}

#[cfg(test)]
mod tests {
    /// Creates a sender and pushes a few frames. Needs an NDI runtime:
    /// `cargo test ndi_sends -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn ndi_sends() {
        let s = super::NdiSender::start("feedback test").expect("ndi");
        let img = image::RgbaImage::from_pixel(64, 36, image::Rgba([0, 128, 255, 255]));
        let img = std::sync::Arc::new(gpui_kit::RenderImage::new(smallvec::smallvec![image::Frame::new(img)]));
        for _ in 0..30 {
            s.send(img.clone());
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        println!("sent as '{}'", s.name);
    }
}
