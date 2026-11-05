//! Spout receive (TouchDesigner, Resolume, OBS with the Spout plugin...). Spout senders share
//! a D3D11 texture and announce it in shared memory: the `SpoutSenderNames` map lists the
//! senders, `ActiveSenderName` holds the most recent one, and a map named after each sender
//! holds its texture's share handle and size. We open that texture on our own D3D11 device,
//! copy it to a staging texture and read it back for the node renderer (which runs on wgpu,
//! so a CPU hop is the portable bridge; at 1080p60 it's well within a capture thread's budget).

use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory1};
use windows::Win32::System::Memory::{FILE_MAP_READ, MEMORY_BASIC_INFORMATION, MapViewOfFile, OpenFileMappingA, UnmapViewOfFile, VirtualQuery};
use windows::Win32::System::Threading::{OpenMutexW, ReleaseMutex, SYNCHRONIZATION_SYNCHRONIZE, WaitForSingleObject};
use windows::core::{HSTRING, Interface, PCSTR};

use super::{Frame, Sink};

const NAME_LEN: usize = 256;

/// A read-only view of a named shared-memory map, unmapped on drop.
struct View {
    handle: HANDLE,
    ptr: *const u8,
    len: usize,
}

impl View {
    fn open(name: &str) -> Option<View> {
        let cname = std::ffi::CString::new(name).ok()?;
        unsafe {
            let handle = OpenFileMappingA(FILE_MAP_READ.0, false, PCSTR(cname.as_ptr() as _)).ok()?;
            let view = MapViewOfFile(handle, FILE_MAP_READ, 0, 0, 0);
            if view.Value.is_null() {
                let _ = CloseHandle(handle);
                return None;
            }
            let mut info = MEMORY_BASIC_INFORMATION::default();
            VirtualQuery(Some(view.Value), &mut info, size_of::<MEMORY_BASIC_INFORMATION>());
            Some(View { handle, ptr: view.Value as *const u8, len: info.RegionSize })
        }
    }

    fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(windows::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS { Value: self.ptr as _ });
            let _ = CloseHandle(self.handle);
        }
    }
}

fn c_string(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

/// The senders currently announced.
pub fn senders() -> Vec<String> {
    let Some(view) = View::open("SpoutSenderNames") else { return Vec::new() };
    view.bytes()
        .chunks(NAME_LEN)
        .map(c_string)
        .take_while(|n| !n.is_empty())
        .collect()
}

fn active_sender() -> Option<String> {
    View::open("ActiveSenderName").map(|v| c_string(&v.bytes()[..NAME_LEN.min(v.len)])).filter(|n| !n.is_empty())
}

/// The start of Spout's `SharedTextureInfo`.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Info {
    share: u32,
    width: u32,
    height: u32,
    format: u32,
}

fn info(name: &str) -> Option<Info> {
    let view = View::open(name)?;
    let b = view.bytes();
    if b.len() < 16 {
        return None;
    }
    let u = |i: usize| u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap());
    Some(Info { share: u(0), width: u(1), height: u(2), format: u(3) })
}

/// Our D3D11 device and the sender's texture opened on it.
struct Opened {
    context: ID3D11DeviceContext,
    shared: ID3D11Texture2D,
    staging: ID3D11Texture2D,
    desc: D3D11_TEXTURE2D_DESC,
}

fn devices() -> Vec<(ID3D11Device, ID3D11DeviceContext)> {
    // Shared textures open only on the adapter that made them, so try each.
    let mut adapters: Vec<Option<IDXGIAdapter>> = vec![None];
    if let Ok(factory) = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() } {
        for i in 0.. {
            match unsafe { factory.EnumAdapters1(i) } {
                Ok(a) => adapters.push(a.cast().ok()),
                Err(_) => break,
            }
        }
    }
    adapters
        .into_iter()
        .filter_map(|adapter| {
            let mut device = None;
            let mut context = None;
            let driver = if adapter.is_some() { D3D_DRIVER_TYPE_UNKNOWN } else { D3D_DRIVER_TYPE_HARDWARE };
            unsafe {
                D3D11CreateDevice(
                    adapter.as_ref(),
                    driver,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
                .ok()?;
            }
            Some((device?, context?))
        })
        .collect()
}

fn open(info: Info) -> Result<Opened, String> {
    // Spout stores the (32-bit significant) handle truncated; widen it the way LongToHandle does.
    let handle = HANDLE(info.share as i32 as isize as *mut _);
    for (device, context) in devices() {
        let mut shared: Option<ID3D11Texture2D> = None;
        if unsafe { device.OpenSharedResource(handle, &mut shared) }.is_err() {
            continue;
        }
        let Some(shared) = shared else { continue };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { shared.GetDesc(&mut desc) };
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
            MipLevels: 1,
            ArraySize: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..desc
        };
        let mut staging = None;
        unsafe { device.CreateTexture2D(&staging_desc, None, Some(&mut staging)) }.map_err(|e| e.message().to_string())?;
        return Ok(Opened { context, shared, staging: staging.unwrap(), desc });
    }
    Err("couldn't open the sender's texture on any GPU".into())
}

/// Converts one mapped row to BGRA bytes.
fn convert_row(format: DXGI_FORMAT, src: &[u8], dst: &mut [u8]) -> bool {
    match format {
        DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB | DXGI_FORMAT_B8G8R8X8_UNORM | DXGI_FORMAT_B8G8R8A8_TYPELESS => {
            dst.copy_from_slice(&src[..dst.len()]);
            if format == DXGI_FORMAT_B8G8R8X8_UNORM {
                dst.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
            }
        }
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB | DXGI_FORMAT_R8G8B8A8_TYPELESS => {
            for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                d.copy_from_slice(&[s[2], s[1], s[0], s[3]]);
            }
        }
        DXGI_FORMAT_R16G16B16A16_FLOAT => {
            for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(8)) {
                let c = |i: usize| {
                    let v = half::f16::from_le_bytes([s[i * 2], s[i * 2 + 1]]).to_f32();
                    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
                };
                d.copy_from_slice(&[c(2), c(1), c(0), c(3)]);
            }
        }
        DXGI_FORMAT_R32G32B32A32_FLOAT => {
            for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(16)) {
                let c = |i: usize| {
                    let v = f32::from_le_bytes(s[i * 4..i * 4 + 4].try_into().unwrap());
                    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
                };
                d.copy_from_slice(&[c(2), c(1), c(0), c(3)]);
            }
        }
        DXGI_FORMAT_R10G10B10A2_UNORM => {
            for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                let v = u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
                let c = |shift: u32| (((v >> shift) & 1023) >> 2) as u8;
                d.copy_from_slice(&[c(20), c(10), c(0), 255]);
            }
        }
        _ => return false,
    }
    true
}

impl Opened {
    /// Copies the sender's texture out, holding its access mutex if it has one.
    fn read(&self, mutex: Option<HANDLE>, seq: u64) -> Result<Frame, String> {
        let (w, h) = (self.desc.Width, self.desc.Height);
        unsafe {
            if let Some(m) = mutex {
                WaitForSingleObject(m, 67);
            }
            self.context.CopyResource(&self.staging, &self.shared);
            if let Some(m) = mutex {
                let _ = ReleaseMutex(m);
            }
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).map_err(|e| e.message().to_string())?;
            let row = w as usize * 4;
            let mut bgra = vec![0u8; row * h as usize];
            let mut ok = true;
            for y in 0..h as usize {
                let src = std::slice::from_raw_parts((mapped.pData as *const u8).add(y * mapped.RowPitch as usize), mapped.RowPitch as usize);
                // D3D textures are top row first; frames are bottom-up.
                let d = (h as usize - 1 - y) * row;
                ok &= convert_row(self.desc.Format, src, &mut bgra[d..d + row]);
            }
            self.context.Unmap(&self.staging, 0);
            if !ok {
                return Err(format!("unsupported Spout texture format {}", self.desc.Format.0));
            }
            Ok(Frame { width: w, height: h, bgra, seq })
        }
    }
}

/// Receives from the sender called `wanted` (empty: the active one), polling at 60 Hz and
/// reopening whenever the sender changes its texture.
pub fn receive(wanted: &str, sink: &Sink) -> Result<(), String> {
    let mut current: Option<(String, Info, Opened, Option<HANDLE>)> = None;
    let mut waiting = String::new();
    while !sink.stopped() {
        let name = if wanted.is_empty() { active_sender() } else { Some(wanted.to_string()) };
        let found = name.as_deref().and_then(|n| info(n).map(|i| (n.to_string(), i))).filter(|(_, i)| i.share != 0);
        let Some((name, inf)) = found else {
            let msg = if wanted.is_empty() { "waiting for a Spout sender…".to_string() } else { format!("waiting for Spout sender {wanted}…") };
            if waiting != msg {
                sink.status(Ok(msg.clone()));
                waiting = msg;
            }
            if let Some((.., Some(m))) = current.take() {
                unsafe { let _ = CloseHandle(m); }
            }
            if !sink.sleep(Duration::from_millis(500)) {
                break;
            }
            continue;
        };
        if current.as_ref().is_none_or(|(n, i, ..)| *n != name || *i != inf) {
            if let Some((.., Some(m))) = current.take() {
                unsafe { let _ = CloseHandle(m); }
            }
            let opened = open(inf)?;
            let mutex = unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, &HSTRING::from(format!("{name}_SpoutAccessMutex"))) }.ok();
            sink.status(Ok(format!("{name} {}×{}", inf.width, inf.height)));
            waiting.clear();
            current = Some((name, inf, opened, mutex));
        }
        let (_, _, opened, mutex) = current.as_ref().unwrap();
        sink.publish(opened.read(*mutex, sink.next_seq())?);
        if !sink.sleep(Duration::from_millis(16)) {
            break;
        }
    }
    if let Some((.., Some(m))) = current {
        unsafe { let _ = CloseHandle(m); }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::IDXGIResource;
    use windows::Win32::System::Memory::{CreateFileMappingA, FILE_MAP_ALL_ACCESS, PAGE_READWRITE};

    /// Plays a Spout sender ourselves (a shared D3D11 texture announced the way Spout does)
    /// and receives it through the hub.
    #[test]
    fn receives_a_spout_style_sender() {
        let name = format!("feedback-test-{}", std::process::id());
        let (device, context) = devices().into_iter().next().expect("a D3D11 device");
        let (w, h) = (8u32, 4u32);
        // Top row green, the rest red (BGRA).
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                pixels[i..i + 4].copy_from_slice(if y == 0 { &[0, 255, 0, 255] } else { &[0, 0, 255, 255] });
            }
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: D3D11_RESOURCE_MISC_SHARED.0 as u32,
        };
        let init = D3D11_SUBRESOURCE_DATA { pSysMem: pixels.as_ptr() as _, SysMemPitch: w * 4, SysMemSlicePitch: 0 };
        let mut texture = None;
        unsafe { device.CreateTexture2D(&desc, Some(&init), Some(&mut texture)) }.unwrap();
        let texture = texture.unwrap();
        unsafe { context.Flush() };
        let share = unsafe { texture.cast::<IDXGIResource>().unwrap().GetSharedHandle().unwrap() };

        let cname = std::ffi::CString::new(name.clone()).unwrap();
        let map = unsafe {
            CreateFileMappingA(HANDLE(-1isize as _), None, PAGE_READWRITE, 0, 280, PCSTR(cname.as_ptr() as _)).unwrap()
        };
        unsafe {
            let view = MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, 280);
            let words = [share.0 as usize as u32, w, h, DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32, 0];
            std::ptr::copy_nonoverlapping(words.as_ptr() as *const u8, view.Value as *mut u8, 20);
        }

        let mut hub = crate::video::Hub::default();
        let spec = crate::video::Spec::Spout(name);
        let end = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let (frame, status) = hub.latest(&spec);
            if let Some(f) = frame {
                assert_eq!((f.width, f.height), (w, h));
                let top = ((h - 1) * w * 4) as usize;
                assert_eq!(&f.bgra[top..top + 4], &[0, 255, 0, 255], "top row");
                assert_eq!(&f.bgra[0..4], &[0, 0, 255, 255], "bottom row");
                break;
            }
            if let Some(Err(e)) = status {
                panic!("{e}");
            }
            assert!(std::time::Instant::now() < end, "no frame");
            std::thread::sleep(Duration::from_millis(20));
        }
        unsafe { let _ = CloseHandle(map); }
    }
}
