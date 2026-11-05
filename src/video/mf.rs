//! Cameras and video files through Media Foundation's source reader, which decodes (H.264,
//! HEVC, MJPEG...) and converts to RGB32 with Windows' own codecs, so nothing is bundled.

use std::path::Path;
use std::time::{Duration, Instant};

use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::core::{HSTRING, Interface, PWSTR};

use super::{Frame, Sink};

const VIDEO_STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const ALL_STREAMS: u32 = MF_SOURCE_READER_ALL_STREAMS.0 as u32;

/// COM and Media Foundation for the current thread, released on drop.
struct MfThread;

impl MfThread {
    fn start() -> Result<MfThread, String> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().map_err(|e| e.to_string())?;
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).map_err(|e| format!("Media Foundation: {e}"))?;
        }
        Ok(MfThread)
    }
}

impl Drop for MfThread {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}

fn err(e: windows::core::Error) -> String {
    e.message().to_string()
}

/// The video capture devices, in Windows' order.
unsafe fn devices() -> windows::core::Result<Vec<(String, IMFActivate)>> {
    unsafe {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs = attrs.unwrap();
        attrs.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID)?;
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        MFEnumDeviceSources(&attrs, &mut list, &mut count)?;
        let mut out = Vec::new();
        for i in 0..count as usize {
            if let Some(activate) = (*list.add(i)).take() {
                let mut name = PWSTR::null();
                let mut len = 0u32;
                let label = if activate.GetAllocatedString(&MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, &mut name, &mut len).is_ok() {
                    let s = name.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(name.0 as _));
                    s
                } else {
                    format!("camera {i}")
                };
                out.push((label, activate));
            }
        }
        CoTaskMemFree(Some(list as _));
        Ok(out)
    }
}

/// Names of the cameras, for the source menu.
pub fn cameras() -> Vec<String> {
    let Ok(_mf) = MfThread::start() else { return Vec::new() };
    unsafe { devices() }.map(|d| d.into_iter().map(|(n, _)| n).collect()).unwrap_or_default()
}

fn pair(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, v as u32)
}

/// A reader configured to deliver RGB32 frames, and their size.
struct Reader {
    reader: IMFSourceReader,
    width: u32,
    height: u32,
    /// Bytes from one row to the next in a locked contiguous buffer; negative when the
    /// buffer is bottom-up (the usual case for RGB32).
    stride: i32,
    fps: f32,
}

unsafe fn reader_attributes(low_latency: bool) -> windows::core::Result<IMFAttributes> {
    unsafe {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 2)?;
        let attrs = attrs.unwrap();
        // Decoding plus YUV -> RGB32 conversion in the reader.
        attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
        if low_latency {
            attrs.SetUINT32(&MF_LOW_LATENCY, 1)?;
        }
        Ok(attrs)
    }
}

impl Reader {
    /// Picks the camera's best native format: up to 1080p, preferring at least 24 fps and
    /// then the most pixels.
    unsafe fn choose_native(reader: &IMFSourceReader) {
        unsafe {
            let mut best: Option<(IMFMediaType, (bool, u64, f32))> = None;
            for i in 0.. {
                let Ok(t) = reader.GetNativeMediaType(VIDEO_STREAM, i) else { break };
                let (w, h) = t.GetUINT64(&MF_MT_FRAME_SIZE).map(pair).unwrap_or((0, 0));
                let (n, d) = t.GetUINT64(&MF_MT_FRAME_RATE).map(pair).unwrap_or((0, 1));
                let fps = n as f32 / d.max(1) as f32;
                let area = w as u64 * h as u64;
                if area == 0 || area > 1920 * 1080 {
                    continue;
                }
                let score = (fps >= 23.9, area, fps.min(60.0));
                if best.as_ref().is_none_or(|(_, s)| score > *s) {
                    best = Some((t, score));
                }
            }
            if let Some((t, _)) = best {
                let _ = reader.SetCurrentMediaType(VIDEO_STREAM, None, &t);
            }
        }
    }

    unsafe fn new(reader: IMFSourceReader, camera: bool) -> Result<Reader, String> {
        unsafe {
            reader.SetStreamSelection(ALL_STREAMS, false).map_err(err)?;
            reader.SetStreamSelection(VIDEO_STREAM, true).map_err(err)?;
            if camera {
                Self::choose_native(&reader);
            }
            let out = MFCreateMediaType().map_err(err)?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(err)?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32).map_err(err)?;
            reader
                .SetCurrentMediaType(VIDEO_STREAM, None, &out)
                .map_err(|e| format!("can't decode this video to RGB: {}", err(e)))?;
            let mut r = Reader { reader, width: 0, height: 0, stride: 0, fps: 0.0 };
            r.refresh()?;
            Ok(r)
        }
    }

    /// Re-reads the output size (after opening, or when the stream says it changed).
    unsafe fn refresh(&mut self) -> Result<(), String> {
        unsafe {
            let t = self.reader.GetCurrentMediaType(VIDEO_STREAM).map_err(err)?;
            let (w, h) = t.GetUINT64(&MF_MT_FRAME_SIZE).map(pair).map_err(err)?;
            let (n, d) = t.GetUINT64(&MF_MT_FRAME_RATE).map(pair).unwrap_or((0, 1));
            self.width = w;
            self.height = h;
            self.fps = n as f32 / d.max(1) as f32;
            // RGB32 defaults to bottom-up when the type doesn't say.
            self.stride = t.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|s| s as i32).unwrap_or(-(w as i32 * 4));
            Ok(())
        }
    }

    /// Copies a sample out as a bottom-up BGRA frame.
    unsafe fn frame(&self, sample: &IMFSample, seq: u64) -> Result<Frame, String> {
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer().map_err(err)?;
            let (w, h) = (self.width, self.height);
            let row = w as usize * 4;
            // Prefer the 2D interface: it gives the real pitch and where the top row is.
            if let Ok(b2) = buffer.cast::<IMF2DBuffer>() {
                let mut scan0 = std::ptr::null_mut();
                let mut pitch = 0i32;
                b2.Lock2D(&mut scan0, &mut pitch).map_err(err)?;
                let frame = copy_rows(w, h, scan0, pitch as isize, seq);
                let _ = b2.Unlock2D();
                return Ok(frame);
            }
            let mut data = std::ptr::null_mut();
            let mut len = 0u32;
            buffer.Lock(&mut data, None, Some(&mut len)).map_err(err)?;
            let frame = if (len as usize) < row * h as usize {
                Err("short video buffer".to_string())
            } else if self.stride < 0 {
                // Bottom-up: the top row is the last one in memory.
                let top = data.add(row * (h as usize - 1));
                Ok(copy_rows(w, h, top, -(row as isize), seq))
            } else {
                Ok(copy_rows(w, h, data, row as isize, seq))
            };
            let _ = buffer.Unlock();
            frame
        }
    }
}

/// `h` rows of `w` BGRX pixels starting at the top row `top`, `pitch` bytes apart (negative
/// for bottom-up memory), into a bottom-up opaque frame.
unsafe fn copy_rows(w: u32, h: u32, top: *const u8, pitch: isize, seq: u64) -> Frame {
    let row = w as usize * 4;
    let mut bgra = vec![0u8; row * h as usize];
    for y in 0..h as usize {
        let src = unsafe { std::slice::from_raw_parts(top.offset(y as isize * pitch), row) };
        let d = (h as usize - 1 - y) * row;
        let dst = &mut bgra[d..d + row];
        dst.copy_from_slice(src);
        for a in dst.iter_mut().skip(3).step_by(4) {
            *a = 255;
        }
    }
    Frame { width: w, height: h, bgra, seq }
}

/// Captures from the camera picked by `which` (empty: the first; a number: that index;
/// otherwise the first whose name contains it).
pub fn camera(which: &str, sink: &Sink) -> Result<(), String> {
    let _mf = MfThread::start()?;
    unsafe {
        let devices = devices().map_err(err)?;
        if devices.is_empty() {
            return Err("no camera found".into());
        }
        let found = if which.is_empty() {
            devices.first()
        } else if let Ok(i) = which.parse::<usize>() {
            devices.get(i)
        } else {
            let w = which.to_lowercase();
            devices.iter().find(|(n, _)| n.to_lowercase().contains(&w))
        };
        let (name, activate) = found.ok_or_else(|| format!("no camera \"{which}\""))?;
        let source: IMFMediaSource =
            activate.ActivateObject().map_err(|e| format!("{name}: {} (in use, or blocked in Windows privacy settings?)", err(e)))?;
        let attrs = reader_attributes(true).map_err(err)?;
        let reader = MFCreateSourceReaderFromMediaSource(&source, &attrs).map_err(err)?;
        let mut r = Reader::new(reader, true)?;
        sink.status(Ok(format!("{name} {}×{} {:.0} fps", r.width, r.height, r.fps)));
        let result = read_loop(&mut r, sink, false).map(|_| ());
        let _ = source.Shutdown();
        let _ = activate.ShutdownObject();
        result
    }
}

/// Plays a video file in real time, looping.
pub fn file(path: &Path, sink: &Sink) -> Result<(), String> {
    let _mf = MfThread::start()?;
    if !path.is_file() {
        return Err(format!("no file at {}", path.display()));
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    loop {
        let mut r = unsafe {
            let attrs = reader_attributes(false).map_err(err)?;
            let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), &attrs)
                .map_err(|e| format!("{name}: {}", err(e)))?;
            Reader::new(reader, false)?
        };
        sink.status(Ok(format!("{name} {}×{} {:.0} fps", r.width, r.height, r.fps)));
        // Reopening at the end of the stream is the simplest reliable loop.
        if !unsafe { read_loop(&mut r, sink, true)? } {
            return Ok(());
        }
    }
}

/// Reads frames until stopped (returns false) or, for files, the end (returns true). Files
/// are paced by their timestamps; cameras deliver in real time on their own.
unsafe fn read_loop(r: &mut Reader, sink: &Sink, paced: bool) -> Result<bool, String> {
    let mut start: Option<(Instant, i64)> = None;
    loop {
        if sink.stopped() {
            return Ok(false);
        }
        let mut flags = 0u32;
        let mut ts = 0i64;
        let mut sample = None;
        unsafe {
            r.reader
                .ReadSample(VIDEO_STREAM, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample))
                .map_err(err)?;
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            return Ok(true);
        }
        if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
            unsafe { r.refresh()? };
        }
        let Some(sample) = sample else { continue };
        if paced {
            let (t0, ts0) = *start.get_or_insert((Instant::now(), ts));
            let due = t0 + Duration::from_nanos(((ts - ts0).max(0) as u64) * 100);
            let now = Instant::now();
            if due > now && !sink.sleep(due - now) {
                return Ok(false);
            }
        }
        let frame = unsafe { r.frame(&sample, sink.next_seq())? };
        sink.publish(frame);
    }
}

/// Encodes `frames` frames of `w`×`h` at `fps` to an H.264 MP4 with Windows' encoder. `draw`
/// fills each frame as top-row-first BGRA. Used to make test and example clips.
#[cfg(test)]
pub fn encode_clip(path: &Path, w: u32, h: u32, fps: u32, frames: u32, bitrate: u32, mut draw: impl FnMut(u32, &mut [u8])) -> Result<(), String> {
    let _mf = MfThread::start()?;
    unsafe {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 1).map_err(err)?;
        let attrs = attrs.unwrap();
        attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1).map_err(err)?;
        let writer = MFCreateSinkWriterFromURL(&HSTRING::from(path.as_os_str()), None, &attrs).map_err(err)?;
        let size = ((w as u64) << 32) | h as u64;
        let rate = ((fps as u64) << 32) | 1;
        let out = MFCreateMediaType().map_err(err)?;
        out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(err)?;
        out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).map_err(err)?;
        out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate).map_err(err)?;
        out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(err)?;
        out.SetUINT64(&MF_MT_FRAME_SIZE, size).map_err(err)?;
        out.SetUINT64(&MF_MT_FRAME_RATE, rate).map_err(err)?;
        out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1 << 32) | 1).map_err(err)?;
        let stream = writer.AddStream(&out).map_err(err)?;
        let input = MFCreateMediaType().map_err(err)?;
        input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(err)?;
        input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32).map_err(err)?;
        input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(err)?;
        input.SetUINT64(&MF_MT_FRAME_SIZE, size).map_err(err)?;
        input.SetUINT64(&MF_MT_FRAME_RATE, rate).map_err(err)?;
        input.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1 << 32) | 1).map_err(err)?;
        // Positive stride: our rows are top first.
        input.SetUINT32(&MF_MT_DEFAULT_STRIDE, w * 4).map_err(err)?;
        writer.SetInputMediaType(stream, &input, None).map_err(err)?;
        writer.BeginWriting().map_err(err)?;
        let len = w * h * 4;
        let duration = 10_000_000 / fps as i64;
        let mut pixels = vec![0u8; len as usize];
        for i in 0..frames {
            draw(i, &mut pixels);
            let buffer = MFCreateMemoryBuffer(len).map_err(err)?;
            let mut data = std::ptr::null_mut();
            buffer.Lock(&mut data, None, None).map_err(err)?;
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), data, len as usize);
            buffer.Unlock().map_err(err)?;
            buffer.SetCurrentLength(len).map_err(err)?;
            let sample = MFCreateSample().map_err(err)?;
            sample.AddBuffer(&buffer).map_err(err)?;
            sample.SetSampleTime(i as i64 * duration).map_err(err)?;
            sample.SetSampleDuration(duration).map_err(err)?;
            writer.WriteSample(stream, &sample).map_err(err)?;
        }
        writer.Finalize().map_err(err)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Encodes a short clip (top half red, bottom half blue) and plays it back through the hub.
    #[test]
    fn a_file_plays_back_upright_and_loops() {
        let dir = std::env::temp_dir().join(format!("feedback-clip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("clip.mp4");
        let (w, h) = (160u32, 96u32);
        encode_clip(&path, w, h, 30, 15, 2_000_000, |_, px| {
            for (i, p) in px.chunks_exact_mut(4).enumerate() {
                let top = (i as u32 / w) < h / 2;
                p.copy_from_slice(if top { &[0, 0, 255, 255] } else { &[255, 0, 0, 255] });
            }
        })
        .unwrap();
        let mut hub = crate::video::Hub::default();
        let spec = crate::video::Spec::File(path.to_string_lossy().into_owned());
        let end = Instant::now() + Duration::from_secs(5);
        let mut seqs = std::collections::HashSet::new();
        // 15 frames at 30 fps is half a second, so over 1.5 s it has to loop.
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(1500) {
            let (frame, status) = hub.latest(&spec);
            if let Some(Err(e)) = &status {
                panic!("{e}");
            }
            if let Some(f) = frame {
                assert_eq!((f.width, f.height), (w, h));
                // Bottom-up: row 0 is the bottom (blue), the last row the top (red).
                let mid = (w / 2 * 4) as usize;
                let top = ((h - 1) * w * 4) as usize + mid;
                assert!(f.bgra[mid] > 200 && f.bgra[mid + 2] < 60, "bottom should be blue: {:?}", &f.bgra[mid..mid + 4]);
                assert!(f.bgra[top + 2] > 200 && f.bgra[top] < 60, "top should be red: {:?}", &f.bgra[top..top + 4]);
                seqs.insert(f.seq);
            }
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(seqs.len() > 20, "{} frames in 1.5 s: didn't loop?", seqs.len());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Lists cameras and grabs frames from the first one for a moment. Only checks that frames
    /// arrive with a sensible size (nothing is saved). Needs a camera:
    /// `cargo test camera_delivers_frames -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn camera_delivers_frames() {
        println!("cameras: {:?}", cameras());
        let mut hub = crate::video::Hub::default();
        let spec = crate::video::Spec::Camera(String::new());
        let end = Instant::now() + Duration::from_secs(6);
        let mut seqs = std::collections::HashSet::new();
        while Instant::now() < end {
            let (frame, status) = hub.latest(&spec);
            if let Some(f) = frame {
                assert_eq!(f.bgra.len(), (f.width * f.height * 4) as usize);
                seqs.insert(f.seq);
            }
            if let Some(Err(e)) = &status {
                panic!("camera failed: {e}");
            }
            std::thread::sleep(Duration::from_millis(16));
            if seqs.len() > 20 {
                println!("status: {status:?}");
                break;
            }
        }
        assert!(seqs.len() > 20, "only {} distinct frames", seqs.len());
    }
}
