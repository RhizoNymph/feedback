//! Real lights (ADR-83, L1): what the world's patched fixtures show, sent to the hardware.
//!
//! The renderer hands over each frame's strips: their output, their place on it, and their
//! pixels' colours (linear, as drawn). A thread of its own turns them into packets and sends
//! them over UDP, each output held back by its delay, so a slow frame never stalls the lights
//! and the lights can be lined up with the sound. Protocols:
//! - **Raw UDP** (the user's SK9822 firmware): per strip one datagram, `[strip id][pixel count,
//!   2 bytes big-endian]`, then per pixel `[brightness 0..31][colour bytes in the strip's order]`.
//! - **Art-Net** (ArtDmx) and **sACN** (E1.31): 170 RGB pixels a universe, a strip running on
//!   into the next universes.
//! - **DDP** (WLED and others): RGB at a pixel offset, up to 480 pixels a packet.
//!
//! On blackout, or when the sender is dropped (the app closes, the project changes), every
//! strip it has sent to gets zeros.

use std::collections::HashMap;
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};

use crate::world::{LightOutput, Patch, Protocol};

/// One strip's pixels for one frame.
#[derive(Clone, Debug)]
pub struct StripFrame {
    pub output: LightOutput,
    pub patch: Patch,
    /// Linear colour, 0..1 (more is clipped).
    pub pixels: Vec<[f32; 3]>,
}

/// A head's channels for one frame: on `output`, in `universe` (absolute), from `start`
/// (1-based).
#[derive(Clone, Debug)]
pub struct DmxFrame {
    pub output: LightOutput,
    pub universe: u16,
    pub start: u16,
    pub bytes: Vec<u8>,
}

/// A pixel ready for the wire: three colour bytes in the strip's order and a 5-bit level.
fn wire_pixel(out: &LightOutput, c: [f32; 3]) -> ([u8; 3], u8) {
    let c = c.map(|v| (v.max(0.0) * out.limit.clamp(0.0, 1.0)).min(1.0).powf(out.gamma.max(0.1)));
    let ordered = out.order.indices().map(|i| c[i]);
    if out.protocol == Protocol::RawUdp && out.hdr {
        // SK9822/APA102: the dimmest global level that still holds the brightest channel, so
        // dim pixels keep all 256 steps of colour.
        let peak = ordered.iter().cloned().fold(0.0f32, f32::max);
        if peak <= 0.0 {
            return ([0; 3], 0);
        }
        let level = ((peak * 31.0).ceil() as u8).clamp(1, 31);
        let scale = 31.0 / level as f32;
        (ordered.map(|v| (v * scale * 255.0).round().clamp(0.0, 255.0) as u8), level)
    } else {
        let bytes = ordered.map(|v| (v * 255.0).round() as u8);
        // Black is all zeros, level included.
        (bytes, if bytes == [0; 3] { 0 } else { 31 })
    }
}

/// The packets for one strip (destination, bytes).
pub fn packets(frame: &StripFrame, seq: u8) -> Vec<(SocketAddr, Vec<u8>)> {
    let out = &frame.output;
    let mut pixels: Vec<([u8; 3], u8)> = frame.pixels.iter().map(|c| wire_pixel(out, *c)).collect();
    if frame.patch.reverse {
        pixels.reverse();
    }
    let addr = |default_port: u16| -> Option<SocketAddr> {
        let a = out.address.trim();
        if a.is_empty() {
            return None;
        }
        let with_port = if a.contains(':') { a.to_string() } else { format!("{a}:{default_port}") };
        with_port.to_socket_addrs().ok()?.next()
    };
    match out.protocol {
        Protocol::RawUdp => {
            let Some(to) = addr(7777) else { return Vec::new() };
            let n = pixels.len().min(u16::MAX as usize);
            let mut b = Vec::with_capacity(3 + n * 4);
            b.push(frame.patch.strip);
            b.extend_from_slice(&(n as u16).to_be_bytes());
            for (c, level) in &pixels[..n] {
                b.push(*level);
                b.extend_from_slice(c);
            }
            vec![(to, b)]
        }
        Protocol::ArtNet => {
            let Some(to) = addr(6454) else { return Vec::new() };
            let first = out.universe as u32 + frame.patch.strip as u32;
            pixels
                .chunks(170)
                .enumerate()
                .map(|(i, chunk)| {
                    let universe = (first + i as u32) as u16;
                    let data: Vec<u8> = chunk.iter().flat_map(|(c, _)| *c).collect();
                    (to, artdmx(universe, seq, &data))
                })
                .collect()
        }
        Protocol::Sacn => {
            let first = out.universe.max(1) as u32 + frame.patch.strip as u32;
            pixels
                .chunks(170)
                .enumerate()
                .filter_map(|(i, chunk)| {
                    let universe = (first + i as u32) as u16;
                    // Unicast to the address, or the universe's multicast group.
                    let to = addr(5568).or_else(|| format!("239.255.{}.{}:5568", universe >> 8, universe & 0xff).parse().ok())?;
                    let data: Vec<u8> = chunk.iter().flat_map(|(c, _)| *c).collect();
                    Some((to, sacn_packet(universe, seq, &data)))
                })
                .collect()
        }
        Protocol::Ddp => {
            let Some(to) = addr(4048) else { return Vec::new() };
            let data: Vec<u8> = pixels.iter().flat_map(|(c, _)| *c).collect();
            let chunks: Vec<&[u8]> = data.chunks(480 * 3).collect();
            let start = frame.patch.start as usize * 3;
            let mut offset = 0;
            chunks
                .iter()
                .enumerate()
                .map(|(i, chunk)| {
                    let last = i + 1 == chunks.len();
                    let mut b = Vec::with_capacity(10 + chunk.len());
                    // Version 1, push on the last packet; RGB, 8 bits per channel; output 1.
                    b.extend_from_slice(&[if last { 0x41 } else { 0x40 }, seq & 0x0f, 0x0b, 0x01]);
                    b.extend_from_slice(&((start + offset) as u32).to_be_bytes());
                    b.extend_from_slice(&(chunk.len() as u16).to_be_bytes());
                    b.extend_from_slice(chunk);
                    offset += chunk.len();
                    (to, b)
                })
                .collect()
        }
    }
}

/// An ArtDmx packet for `universe` carrying `data` (padded to an even length).
fn artdmx(universe: u16, seq: u8, data: &[u8]) -> Vec<u8> {
    let mut data = data.to_vec();
    if data.len() % 2 == 1 {
        data.push(0);
    }
    let mut b = Vec::with_capacity(18 + data.len());
    b.extend_from_slice(b"Art-Net\0");
    b.extend_from_slice(&0x5000u16.to_le_bytes());
    b.extend_from_slice(&[0, 14, seq, 0]);
    b.extend_from_slice(&[(universe & 0xff) as u8, ((universe >> 8) & 0x7f) as u8]);
    b.extend_from_slice(&(data.len() as u16).to_be_bytes());
    b.extend_from_slice(&data);
    b
}

/// A whole universe (512 channels) on an Art-Net or sACN output.
pub fn universe_packet(output: &LightOutput, universe: u16, data: &[u8; 512], seq: u8) -> Option<(SocketAddr, Vec<u8>)> {
    let addr = |default_port: u16| -> Option<SocketAddr> {
        let a = output.address.trim();
        if a.is_empty() {
            return None;
        }
        let with_port = if a.contains(':') { a.to_string() } else { format!("{a}:{default_port}") };
        with_port.to_socket_addrs().ok()?.next()
    };
    match output.protocol {
        Protocol::ArtNet => Some((addr(6454)?, artdmx(universe, seq, data))),
        Protocol::Sacn => {
            let to = addr(5568).or_else(|| format!("239.255.{}.{}:5568", universe >> 8, universe & 0xff).parse().ok())?;
            Some((to, sacn_packet(universe, seq, data)))
        }
        _ => None,
    }
}

/// An E1.31 data packet for `universe` carrying `data` (starting at channel 1).
fn sacn_packet(universe: u16, seq: u8, data: &[u8]) -> Vec<u8> {
    let n = data.len();
    let total = 126 + n;
    let flags = |len: usize| (0x7000u16 | (len as u16 & 0x0fff)).to_be_bytes();
    let mut b = Vec::with_capacity(total);
    // Root layer.
    b.extend_from_slice(&[0x00, 0x10, 0x00, 0x00]);
    b.extend_from_slice(b"ASC-E1.17\0\0\0");
    b.extend_from_slice(&flags(total - 16));
    b.extend_from_slice(&4u32.to_be_bytes());
    b.extend_from_slice(b"feedback-lights\0"); // CID, 16 bytes
    // Framing layer.
    b.extend_from_slice(&flags(total - 38));
    b.extend_from_slice(&2u32.to_be_bytes());
    let mut name = [0u8; 64];
    name[..8].copy_from_slice(b"feedback");
    b.extend_from_slice(&name);
    b.extend_from_slice(&[100, 0, 0, seq, 0]);
    b.extend_from_slice(&universe.to_be_bytes());
    // DMP layer.
    b.extend_from_slice(&flags(total - 115));
    b.extend_from_slice(&[0x02, 0xa1, 0x00, 0x00, 0x00, 0x01]);
    b.extend_from_slice(&((n + 1) as u16).to_be_bytes());
    b.push(0x00);
    b.extend_from_slice(data);
    b
}

enum Message {
    Frame { at: Instant, strips: Vec<StripFrame>, dmx: Vec<DmxFrame>, blackout: bool },
    Stop,
}

/// Something waiting to be sent.
enum Item {
    Strip(StripFrame),
    /// A whole universe on an output.
    Universe(LightOutput, u16, Box<[u8; 512]>),
}

/// Sends strips from a thread of its own. Dropping it blacks out what it has lit.
pub struct Sender {
    tx: Option<flume::Sender<Message>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Sender {
    pub fn spawn() -> Self {
        let (tx, rx) = flume::bounded::<Message>(8);
        let thread = std::thread::Builder::new()
            .name("lights".into())
            .spawn(move || run(rx))
            .ok();
        Self { tx: Some(tx), thread }
    }

    /// Queues a frame's strips and heads (dropped if the thread is behind: the next frame
    /// replaces it).
    pub fn send(&self, strips: Vec<StripFrame>, dmx: Vec<DmxFrame>, blackout: bool) {
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(Message::Frame { at: Instant::now(), strips, dmx, blackout });
        }
    }
}

impl Drop for Sender {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Message::Stop);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(rx: flume::Receiver<Message>) {
    let Ok(socket) = UdpSocket::bind("0.0.0.0:0") else { return };
    let _ = socket.set_broadcast(true);
    let mut seq: u8 = 1;
    // Waiting out their output's delay: (due, item).
    let mut pending: Vec<(Instant, Item)> = Vec::new();
    // Every strip and universe lit so far, to black out at the end.
    let mut lit_strips: HashMap<(u32, u8, u32), StripFrame> = HashMap::new();
    let mut lit_universes: HashMap<(u32, u16), LightOutput> = HashMap::new();
    let send = |socket: &UdpSocket, item: &Item, seq: u8| match item {
        Item::Strip(f) => {
            for (to, bytes) in packets(f, seq) {
                let _ = socket.send_to(&bytes, to);
            }
        }
        Item::Universe(out, universe, data) => {
            if let Some((to, bytes)) = universe_packet(out, *universe, data, seq) {
                let _ = socket.send_to(&bytes, to);
            }
        }
    };
    let dark = |f: &StripFrame| StripFrame { pixels: vec![[0.0; 3]; f.pixels.len()], ..f.clone() };
    loop {
        let wait = pending.iter().map(|(due, _)| due.saturating_duration_since(Instant::now())).min().unwrap_or(Duration::from_millis(100));
        match rx.recv_timeout(wait) {
            Ok(Message::Frame { at, strips, dmx, blackout }) => {
                let due = |out: &LightOutput| at + Duration::from_secs_f32(out.delay_ms.max(0.0) / 1000.0);
                for f in strips.into_iter().filter(|f| f.output.enabled) {
                    let f = if blackout { dark(&f) } else { f };
                    pending.push((due(&f.output), Item::Strip(f)));
                }
                // Heads merge into whole universes per output.
                let mut universes: HashMap<(u32, u16), (LightOutput, Box<[u8; 512]>)> = HashMap::new();
                for d in dmx.into_iter().filter(|d| d.output.enabled) {
                    let entry = universes.entry((d.output.id, d.universe)).or_insert_with(|| (d.output.clone(), Box::new([0u8; 512])));
                    if !blackout {
                        let start = (d.start.max(1) - 1) as usize;
                        for (i, b) in d.bytes.iter().enumerate() {
                            if let Some(slot) = entry.1.get_mut(start + i) {
                                *slot = *b;
                            }
                        }
                    }
                }
                for ((_, universe), (out, data)) in universes {
                    pending.push((due(&out), Item::Universe(out, universe, data)));
                }
            }
            Ok(Message::Stop) | Err(flume::RecvTimeoutError::Disconnected) => break,
            Err(flume::RecvTimeoutError::Timeout) => {}
        }
        let now = Instant::now();
        let (due, later): (Vec<_>, Vec<_>) = pending.into_iter().partition(|(d, _)| *d <= now);
        pending = later;
        for (_, item) in due {
            send(&socket, &item, seq);
            match item {
                Item::Strip(f) => {
                    lit_strips.insert((f.output.id, f.patch.strip, f.patch.start), f);
                }
                Item::Universe(out, universe, _) => {
                    lit_universes.insert((out.id, universe), out);
                }
            }
        }
        seq = seq.wrapping_add(1).max(1);
    }
    // Lights out.
    for f in lit_strips.values() {
        send(&socket, &Item::Strip(dark(f)), seq);
    }
    for ((_, universe), out) in lit_universes {
        send(&socket, &Item::Universe(out, universe, Box::new([0u8; 512])), seq);
    }
}

/// The latest DMX of every universe heard, by universe.
pub type Universes = std::sync::Arc<std::sync::Mutex<HashMap<u16, [u8; 512]>>>;

/// Listens for Art-Net (port 6454) and sACN (port 5568, joining the multicast groups of
/// `watch`'s universes) and keeps the latest of each universe.
pub struct Input {
    pub universes: Universes,
    /// Universes whose sACN multicast groups to join (the ones controls follow).
    pub watch: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<u16>>>,
    /// Why a port couldn't be opened, if one couldn't.
    pub error: Option<String>,
}

impl Input {
    pub fn start() -> Self {
        Self::start_on(6454, 5568)
    }

    pub fn start_on(artnet: u16, sacn: u16) -> Self {
        let universes: Universes = Default::default();
        let watch: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<u16>>> = Default::default();
        let mut errors = Vec::new();
        for (port, is_sacn) in [(artnet, false), (sacn, true)] {
            let socket = match UdpSocket::bind(("0.0.0.0", port)) {
                Ok(s) => s,
                Err(e) => {
                    errors.push(format!("port {port}: {e}"));
                    continue;
                }
            };
            let _ = socket.set_read_timeout(Some(Duration::from_millis(250)));
            let (universes, watch) = (universes.clone(), watch.clone());
            let _ = std::thread::Builder::new().name(if is_sacn { "sacn-in" } else { "artnet-in" }.into()).spawn(move || {
                let mut buf = [0u8; 1500];
                let mut joined = std::collections::HashSet::new();
                loop {
                    if is_sacn {
                        for u in watch.lock().unwrap().iter().copied() {
                            if joined.insert(u) {
                                let group = std::net::Ipv4Addr::new(239, 255, (u >> 8) as u8, u as u8);
                                let _ = socket.join_multicast_v4(&group, &std::net::Ipv4Addr::UNSPECIFIED);
                            }
                        }
                    }
                    let Ok(n) = socket.recv(&mut buf) else { continue };
                    let parsed = if is_sacn { parse_sacn(&buf[..n]) } else { parse_artdmx(&buf[..n]) };
                    if let Some((universe, data)) = parsed {
                        let mut all = universes.lock().unwrap();
                        let slot = all.entry(universe).or_insert([0u8; 512]);
                        let len = data.len().min(512);
                        slot[..len].copy_from_slice(&data[..len]);
                    }
                }
            });
        }
        Self { universes, watch, error: (!errors.is_empty()).then(|| errors.join("; ")) }
    }

    /// A channel's value now (1-based channel), 0..1, 16-bit with `fine`.
    pub fn value(&self, universe: u16, channel: u16, fine: bool) -> Option<f32> {
        let all = self.universes.lock().unwrap();
        let u = all.get(&universe)?;
        let i = (channel.clamp(1, 512) - 1) as usize;
        Some(if fine && i + 1 < 512 { ((u[i] as u32) << 8 | u[i + 1] as u32) as f32 / 65535.0 } else { u[i] as f32 / 255.0 })
    }
}

/// An ArtDmx packet's universe and data.
pub fn parse_artdmx(b: &[u8]) -> Option<(u16, &[u8])> {
    if b.len() < 18 || &b[..8] != b"Art-Net\0" || u16::from_le_bytes([b[8], b[9]]) != 0x5000 {
        return None;
    }
    let universe = b[14] as u16 | ((b[15] as u16 & 0x7f) << 8);
    let len = (u16::from_be_bytes([b[16], b[17]]) as usize).min(b.len() - 18);
    Some((universe, &b[18..18 + len]))
}

/// An E1.31 data packet's universe and data (start code 0 only).
pub fn parse_sacn(b: &[u8]) -> Option<(u16, &[u8])> {
    if b.len() < 126 || &b[4..16] != b"ASC-E1.17\0\0\0" || b[125] != 0 {
        return None;
    }
    let universe = u16::from_be_bytes([b[113], b[114]]);
    let count = (u16::from_be_bytes([b[123], b[124]]) as usize).saturating_sub(1).min(b.len() - 126);
    Some((universe, &b[126..126 + count]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::ColorOrder;

    #[test]
    fn what_goes_out_comes_back_in() {
        let data = [7u8; 300];
        let art = artdmx(9, 1, &data);
        let (u, d) = parse_artdmx(&art).unwrap();
        assert_eq!((u, d.len(), d[299]), (9, 300, 7));
        let acn = sacn_packet(300, 1, &data);
        let (u, d) = parse_sacn(&acn).unwrap();
        assert_eq!((u, d.len(), d[0]), (300, 300, 7));
        assert!(parse_artdmx(b"not art-net at all, sorry").is_none());
        // A listener on spare ports hears an Art-Net packet sent to it.
        let input = Input::start_on(16454, 15568);
        assert!(input.error.is_none(), "{:?}", input.error);
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut values = [0u8; 512];
        values[0] = 255;
        (values[9], values[10]) = (0x80, 0x00);
        let deadline = Instant::now() + Duration::from_secs(2);
        while input.value(3, 1, false).is_none() && Instant::now() < deadline {
            tx.send_to(&artdmx(3, 1, &values), "127.0.0.1:16454").unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(input.value(3, 1, false), Some(1.0));
        let fine = input.value(3, 10, true).unwrap();
        assert!((fine - 0.5).abs() < 1e-3, "16-bit: {fine}");
    }

    fn strip(protocol: Protocol, address: String, pixels: Vec<[f32; 3]>) -> StripFrame {
        let mut output = LightOutput::new(1, protocol);
        output.address = address;
        output.limit = 1.0;
        StripFrame { output, patch: Patch { output: 1, strip: 3, start: 0, reverse: false, head: None }, pixels }
    }

    #[test]
    fn raw_udp_packs_strip_id_count_and_brightness_colour_quads() {
        let mut f = strip(Protocol::RawUdp, "127.0.0.1:9".into(), vec![[1.0, 0.5, 0.0], [0.02, 0.0, 0.0], [0.0; 3]]);
        let p = packets(&f, 1);
        assert_eq!(p.len(), 1);
        let b = &p[0].1;
        assert_eq!(&b[..3], &[3, 0, 3], "strip 3, 3 pixels");
        // BGR order by default for SK9822; full red: level 31, bytes 0, 128, 255.
        assert_eq!(&b[3..7], &[31, 0, 128, 255]);
        // A dim red uses a low global level and keeps colour resolution (HDR on by default).
        let (level, red) = (b[7], b[10]);
        assert!(level < 31 && red > 100, "dim pixel: level {level}, red {red}");
        assert_eq!(&b[11..15], &[0, 0, 0, 0]);
        // HDR off: level 31, the colour byte carries the dimming.
        f.output.hdr = false;
        let b = &packets(&f, 1)[0].1;
        assert_eq!((b[7], b[10]), (31, 5));
        // Reversed and in RGB: last pixel first.
        f.output.order = ColorOrder::Rgb;
        f.patch.reverse = true;
        let b = &packets(&f, 1)[0].1;
        assert_eq!(&b[3..7], &[0, 0, 0, 0]);
        assert_eq!(&b[11..15], &[31, 255, 128, 0]);
    }

    #[test]
    fn art_net_sacn_and_ddp_split_strips_across_universes_and_packets() {
        let px = vec![[1.0, 0.0, 0.0]; 200];
        let a = packets(&strip(Protocol::ArtNet, "127.0.0.1".into(), px.clone()), 7);
        assert_eq!(a.len(), 2, "170 pixels a universe");
        let b = &a[0].1;
        assert_eq!(&b[..8], b"Art-Net\0");
        assert_eq!((b[8], b[9]), (0x00, 0x50));
        assert_eq!((b[14], b[15]), (3, 0), "universe 0 + strip 3");
        assert_eq!(u16::from_be_bytes([b[16], b[17]]), 510);
        assert_eq!(&b[18..21], &[255, 0, 0]);
        assert_eq!(a[1].1[14], 4, "the next universe");
        assert_eq!(a[0].0.port(), 6454);

        let s = packets(&strip(Protocol::Sacn, String::new(), px.clone()), 7);
        assert_eq!(s.len(), 2);
        let b = &s[0].1;
        assert_eq!(&b[4..16], b"ASC-E1.17\0\0\0");
        assert_eq!(u16::from_be_bytes([b[113], b[114]]), 4, "universe 1 + strip 3");
        assert_eq!(s[0].0.to_string(), "239.255.0.4:5568", "multicast group of the universe");
        assert_eq!(b.len(), 126 + 510);
        assert_eq!(b[125], 0, "start code");
        assert_eq!(&b[126..129], &[255, 0, 0]);

        let mut long = strip(Protocol::Ddp, "127.0.0.1".into(), vec![[0.0, 1.0, 0.0]; 600]);
        long.patch.start = 10;
        let d = packets(&long, 2);
        assert_eq!(d.len(), 2, "480 pixels a packet");
        assert_eq!(d[0].1[0], 0x40);
        assert_eq!(d[1].1[0], 0x41, "push on the last");
        assert_eq!(u32::from_be_bytes([d[0].1[4], d[0].1[5], d[0].1[6], d[0].1[7]]), 30, "pixel 10 is byte 30");
        assert_eq!(u32::from_be_bytes([d[1].1[4], d[1].1[5], d[1].1[6], d[1].1[7]]), 30 + 1440);
        assert_eq!(&d[0].1[10..13], &[0, 255, 0]);
        assert_eq!(d[0].0.port(), 4048);
    }

    #[test]
    fn heads_map_their_aim_and_colour_onto_dmx_channels() {
        use crate::world::{Fixture, Head, Profile};
        let head = Head::default();
        let f = Fixture { dimmer: 0.5, strobe: 0.0, ..Fixture::beam(22.0, [1.0, 0.5, 0.5]) };
        // Pointing straight down (home): pan and tilt mid-range.
        let b = head.dmx(0.0, -90.0, &f, 1.0, &[]);
        assert_eq!(b.len(), 11);
        assert_eq!((b[0], b[2]), (0x80, 0x80));
        // Dimmer 0.5; white takes the common part (0.5), leaving red 0.5.
        assert_eq!(b[4], 128);
        assert_eq!(&b[6..10], &[128, 0, 0, 128]);
        // Zoom 22 of 4..40 is half way.
        assert_eq!(b[10], 128);
        // A quarter turn of pan is 90 of 540 degrees: +1/6 of the range.
        let p = head.dmx(90.0, -90.0, &f, 1.0, &[]);
        let pan = (p[0] as u32) << 8 | p[1] as u32;
        assert!((pan as f32 / 65535.0 - (0.5 + 1.0 / 6.0)).abs() < 1e-3);
        // A par without a dimmer channel carries the dimmer in its colour; the output's cap applies.
        let par = Head { profile: Profile::RgbwPar, ..head };
        // Dimmer 0.5 x cap 0.8 = 0.4: red 0.4, white 0.2, so 0.2 red over white is 51.
        assert_eq!(par.dmx(0.0, 0.0, &f, 0.8, &[]), vec![51, 0, 0, 51]);
    }

    #[test]
    fn heads_on_one_universe_go_out_as_one_packet() {
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut out = LightOutput::new(5, Protocol::ArtNet);
        out.address = rx.local_addr().unwrap().to_string();
        let a = DmxFrame { output: out.clone(), universe: 2, start: 1, bytes: vec![10, 20] };
        let b = DmxFrame { output: out.clone(), universe: 2, start: 100, bytes: vec![30] };
        let sender = Sender::spawn();
        sender.send(Vec::new(), vec![a, b], false);
        let mut buf = [0u8; 1024];
        let n = rx.recv(&mut buf).unwrap();
        assert_eq!(n, 18 + 512);
        assert_eq!((buf[14], buf[15]), (2, 0));
        assert_eq!((buf[18], buf[19], buf[18 + 99]), (10, 20, 30));
        drop(sender);
        let n = rx.recv(&mut buf).unwrap();
        assert!(buf[18..n].iter().all(|v| *v == 0), "dark at the end");
    }

    #[test]
    fn the_sender_delays_frames_and_blacks_out_when_dropped() {
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut f = strip(Protocol::RawUdp, rx.local_addr().unwrap().to_string(), vec![[1.0, 1.0, 1.0]; 4]);
        f.output.delay_ms = 80.0;
        let sender = Sender::spawn();
        let sent = Instant::now();
        sender.send(vec![f], Vec::new(), false);
        let mut buf = [0u8; 2048];
        let n = rx.recv(&mut buf).unwrap();
        assert!(sent.elapsed() >= Duration::from_millis(75), "held back by the delay: {:?}", sent.elapsed());
        assert_eq!(n, 3 + 16);
        assert_eq!(&buf[3..7], &[31, 255, 255, 255]);
        drop(sender);
        let n = rx.recv(&mut buf).unwrap();
        assert_eq!(n, 3 + 16);
        assert!(buf[3..n].iter().all(|b| *b == 0), "dark at the end: {:?}", &buf[..n]);
    }
}
