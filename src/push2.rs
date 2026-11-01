//! Ableton Push 2's 960x160 display, driven over USB (Ableton's published protocol): a frame
//! header, then 160 lines of 960 BGR565 pixels padded to 2048 bytes and XOR-masked.
//!
//! A background thread finds the device (retrying every couple of seconds, e.g. while Live
//! holds it), composes frames from what the app sends, and resends the last frame often
//! enough that the display doesn't blank.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::RenderImage;

pub const WIDTH: usize = 960;
pub const HEIGHT: usize = 160;
const LINE_BYTES: usize = 2048;
const VENDOR: u16 = 0x2982;
const PRODUCT: u16 = 0x1967;
const ENDPOINT: u8 = 0x01;
const HEADER: [u8; 16] = [0xFF, 0xCC, 0xAA, 0x88, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
const MASK: [u8; 4] = [0xE7, 0xF3, 0xE7, 0xFF];
/// The display blanks after ~2 s without a frame.
const KEEPALIVE: Duration = Duration::from_millis(500);
const RETRY: Duration = Duration::from_secs(2);

/// One encoder's column under its knob.
#[derive(Clone, Default, PartialEq)]
pub struct Column {
    pub name: String,
    /// Normalised base value for the bar.
    pub value: Option<f32>,
    /// Where modulation has taken it, drawn as a second marker.
    pub modulated: Option<f32>,
    pub text: String,
}

#[derive(Clone, Default)]
pub struct DisplayFrame {
    /// The focus node's latest preview (BGRA).
    pub image: Option<Arc<RenderImage>>,
    pub title: String,
    pub columns: Vec<Column>,
}

pub struct Push2Display {
    tx: flume::Sender<DisplayFrame>,
    connected: Arc<AtomicBool>,
}

impl Push2Display {
    pub fn spawn() -> Self {
        let (tx, rx) = flume::bounded::<DisplayFrame>(1);
        let connected = Arc::new(AtomicBool::new(false));
        let flag = connected.clone();
        std::thread::Builder::new()
            .name("push2-display".into())
            .spawn(move || run(rx, flag))
            .expect("spawn push2 display");
        Self { tx, connected }
    }

    pub fn connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    /// Queues a frame; dropped if the previous one hasn't been sent yet.
    pub fn show(&self, frame: DisplayFrame) {
        let _ = self.tx.try_send(frame);
    }
}

fn open() -> Option<nusb::Interface> {
    let info = nusb::list_devices().ok()?.find(|d| d.vendor_id() == VENDOR && d.product_id() == PRODUCT)?;
    info.open().ok()?.claim_interface(0).ok()
}

fn run(rx: flume::Receiver<DisplayFrame>, connected: Arc<AtomicBool>) {
    let mut iface: Option<nusb::Interface> = None;
    let mut last_try: Option<Instant> = None;
    let mut frame = DisplayFrame::default();
    let mut buf = vec![0u8; HEIGHT * LINE_BYTES];
    loop {
        match rx.recv_timeout(KEEPALIVE) {
            Ok(f) => frame = f,
            Err(flume::RecvTimeoutError::Timeout) => {}
            Err(flume::RecvTimeoutError::Disconnected) => return,
        }
        if iface.is_none() && last_try.is_none_or(|t| t.elapsed() >= RETRY) {
            last_try = Some(Instant::now());
            iface = open();
            connected.store(iface.is_some(), Ordering::Relaxed);
        }
        let Some(i) = &iface else { continue };
        encode(&compose(&frame), &mut buf);
        let ok = pollster::block_on(i.bulk_out(ENDPOINT, HEADER.to_vec())).into_result().is_ok()
            && pollster::block_on(i.bulk_out(ENDPOINT, buf.clone())).into_result().is_ok();
        if !ok {
            iface = None;
            connected.store(false, Ordering::Relaxed);
        }
    }
}

/// RGB pixels, row-major.
pub fn compose(f: &DisplayFrame) -> Vec<[u8; 3]> {
    let mut px = vec![[0u8; 3]; WIDTH * HEIGHT];
    if let Some(image) = &f.image {
        draw_cover(&mut px, image);
    }
    // Title strip and the column band get a dark backing so text stays readable.
    shade(&mut px, 0, 0, WIDTH, 22, 0.35);
    shade(&mut px, 0, 100, WIDTH, HEIGHT - 100, 0.3);
    text(&mut px, 6, 3, &f.title, 2, [235, 235, 240], WIDTH - 12);
    for (i, c) in f.columns.iter().enumerate().take(8) {
        let x = i * 120;
        if i > 0 {
            fill(&mut px, x, 104, 1, HEIGHT - 108, [60, 64, 74]);
        }
        text(&mut px, x + 4, 106, &c.name, 2, [230, 232, 238], 114);
        if let Some(v) = c.value {
            fill(&mut px, x + 6, 128, 108, 6, [40, 44, 52]);
            fill(&mut px, x + 6, 128, (108.0 * v.clamp(0.0, 1.0)) as usize, 6, [79, 163, 255]);
            if let Some(m) = c.modulated {
                fill(&mut px, x + 5 + (108.0 * m.clamp(0.0, 1.0)) as usize, 125, 3, 12, [61, 214, 181]);
            }
        }
        text(&mut px, x + 4, 140, &c.text, 2, [150, 156, 170], 114);
    }
    px
}

/// Scales the image to cover the display (centre crop), dimmed so text reads on top.
fn draw_cover(px: &mut [[u8; 3]], image: &RenderImage) {
    let size = image.size(0);
    let (w, h) = (size.width.0 as usize, size.height.0 as usize);
    let Some(bytes) = image.as_bytes(0) else { return };
    if w == 0 || h == 0 || bytes.len() < w * h * 4 {
        return;
    }
    let scale = (WIDTH as f32 / w as f32).max(HEIGHT as f32 / h as f32);
    let (ox, oy) = ((w as f32 * scale - WIDTH as f32) / 2.0, (h as f32 * scale - HEIGHT as f32) / 2.0);
    for y in 0..HEIGHT {
        let sy = (((y as f32 + oy) / scale) as usize).min(h - 1);
        for x in 0..WIDTH {
            let sx = (((x as f32 + ox) / scale) as usize).min(w - 1);
            let i = (sy * w + sx) * 4;
            // BGRA in, RGB out, at 70% brightness.
            px[y * WIDTH + x] = [bytes[i + 2], bytes[i + 1], bytes[i]].map(|c| (c as u16 * 7 / 10) as u8);
        }
    }
}

fn shade(px: &mut [[u8; 3]], x: usize, y: usize, w: usize, h: usize, keep: f32) {
    for yy in y..(y + h).min(HEIGHT) {
        for xx in x..(x + w).min(WIDTH) {
            let p = &mut px[yy * WIDTH + xx];
            *p = p.map(|c| (c as f32 * keep) as u8);
        }
    }
}

fn fill(px: &mut [[u8; 3]], x: usize, y: usize, w: usize, h: usize, color: [u8; 3]) {
    for yy in y..(y + h).min(HEIGHT) {
        for xx in x..(x + w).min(WIDTH) {
            px[yy * WIDTH + xx] = color;
        }
    }
}

/// 8x8 bitmap text at `scale`, clipped to `max_w` pixels (with an ellipsis dot).
fn text(px: &mut [[u8; 3]], x: usize, y: usize, s: &str, scale: usize, color: [u8; 3], max_w: usize) {
    let cell = 8 * scale;
    let fits = max_w / cell;
    for (i, ch) in s.chars().enumerate() {
        if i >= fits {
            break;
        }
        let ch = if i + 1 == fits && s.chars().count() > fits { '.' } else { ch };
        let glyph = font8x8::legacy::BASIC_LEGACY.get(ch as usize).copied().unwrap_or([0; 8]);
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..8 {
                if bits >> col & 1 == 1 {
                    fill(px, x + i * cell + col * scale, y + row * scale, scale, scale, color);
                }
            }
        }
    }
}

/// RGB to the display's masked BGR565 line format.
pub fn encode(px: &[[u8; 3]], out: &mut [u8]) {
    for y in 0..HEIGHT {
        let line = &mut out[y * LINE_BYTES..(y + 1) * LINE_BYTES];
        for x in 0..WIDTH {
            let [r, g, b] = px[y * WIDTH + x];
            let v = (b as u16 >> 3) << 11 | (g as u16 >> 2) << 5 | (r as u16 >> 3);
            line[x * 2] = v as u8;
            line[x * 2 + 1] = (v >> 8) as u8;
        }
        line[WIDTH * 2..].fill(0);
        for (i, b) in line.iter_mut().enumerate() {
            *b ^= MASK[i % 4];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_bgr565_with_mask() {
        let mut px = vec![[0u8; 3]; WIDTH * HEIGHT];
        px[0] = [255, 0, 0]; // pure red -> low 5 bits
        px[1] = [0, 0, 255]; // pure blue -> high 5 bits
        let mut out = vec![0u8; HEIGHT * LINE_BYTES];
        encode(&px, &mut out);
        let unmask = |i: usize| out[i] ^ MASK[i % 4];
        assert_eq!(u16::from_le_bytes([unmask(0), unmask(1)]), 0x001f);
        assert_eq!(u16::from_le_bytes([unmask(2), unmask(3)]), 0xf800);
        // Padding is zero before masking.
        assert_eq!(unmask(WIDTH * 2), 0);
    }

    /// Writes a sample frame to PUSH2_PNG for eyeballing the layout.
    #[test]
    #[ignore]
    fn sample_frame_png() {
        let (w, h) = (320u32, 180u32);
        let mut img = image::RgbaImage::new(w, h);
        for (x, y, p) in img.enumerate_pixels_mut() {
            // BGRA, like the renderer's readback.
            *p = image::Rgba([(y * 255 / h) as u8, 90, (x * 255 / w) as u8, 255]);
        }
        let image = Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(img)]));
        let names = ["speed", "aberration", "decay", "drift.x", "drift.y", "", "", ""];
        let f = DisplayFrame {
            image: Some(image),
            title: "chroma1   3.2.1   120 BPM".into(),
            columns: names
                .iter()
                .enumerate()
                .map(|(i, n)| Column {
                    name: n.to_string(),
                    value: (!n.is_empty()).then_some(i as f32 / 5.0),
                    modulated: (i == 1).then_some(0.7),
                    text: if n.is_empty() { String::new() } else { format!("{:.3}", i as f32 / 5.0) },
                })
                .collect(),
        };
        let px = compose(&f);
        let mut out = image::RgbImage::new(WIDTH as u32, HEIGHT as u32);
        for (i, p) in px.iter().enumerate() {
            out.put_pixel((i % WIDTH) as u32, (i / WIDTH) as u32, image::Rgb(*p));
        }
        out.save(std::env::var("PUSH2_PNG").unwrap()).unwrap();
    }

    #[test]
    fn composes_columns() {
        let f = DisplayFrame {
            title: "plasma".into(),
            columns: vec![Column { name: "speed".into(), value: Some(1.0), modulated: None, text: "1.00".into() }],
            ..Default::default()
        };
        let px = compose(&f);
        // The full value bar is drawn in the accent colour.
        assert_eq!(px[130 * WIDTH + 100], [79, 163, 255]);
    }
}
