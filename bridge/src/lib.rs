//! Shared memory between the Feedback Bridge plugin, running inside Live (or any VST3 or CLAP
//! host), and the Feedback app.
//!
//! One named mapping holds [`SLOTS`] slots. Each plugin instance claims a slot and, every
//! block, writes its track's audio into the slot's ring, its MIDI into another ring, and the
//! host's transport into a seqlock. The app reads them at its own pace. Neither side ever waits
//! for the other: the plugin's audio thread only does relaxed atomic stores, so a stalled or
//! missing app can't glitch the host.
//!
//! Whichever side starts first creates the mapping (the OS zero-fills it); the other opens the
//! same one. The layout's version is part of the name, so mismatched builds never share one.
//!
//! Times are nanoseconds on the performance counter, which is the same in every process.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// The mapping's name (session-local, so Live and the app must run as the same user).
pub const NAME: &str = "Local\\FeedbackBridge-1";
const MAGIC: u32 = u32::from_le_bytes(*b"FBBR");
/// Plugin instances that can be connected at once.
pub const SLOTS: usize = 32;
/// Audio ring per slot, in stereo frames (341 ms at 48 kHz).
pub const RING: usize = 1 << 14;
/// MIDI ring per slot, in messages.
pub const MIDI_RING: usize = 1024;
/// Longest track name kept, in bytes.
pub const NAME_BYTES: usize = 64;
/// How often the plugin says it's still there.
pub const HEARTBEAT_NS: u64 = 250_000_000;
/// A slot that hasn't said so for this long is gone (its host crashed or hung).
pub const STALE_NS: u64 = 3_000_000_000;

const FREE: u32 = 0;
const OWNED: u32 = 1;

const PLAYING: u32 = 1;
const HAS_TEMPO: u32 = 2;
const HAS_BEAT: u32 = 4;
const HAS_SAMPLES: u32 = 8;
const RECORDING: u32 = 16;
const HAS_SIG: u32 = 32;

#[repr(C)]
struct Header {
    magic: AtomicU32,
    slots: AtomicU32,
    _reserved: [AtomicU32; 14],
}

/// A short string behind a seqlock.
#[repr(C)]
struct Text {
    seq: AtomicU32,
    len: AtomicU32,
    bytes: [AtomicU32; NAME_BYTES / 4],
}

impl Text {
    fn write(&self, s: &str) {
        let mut end = s.len().min(NAME_BYTES);
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        let mut buf = [0u8; NAME_BYTES];
        buf[..end].copy_from_slice(&s.as_bytes()[..end]);
        self.seq.fetch_add(1, Ordering::AcqRel);
        self.len.store(end as u32, Ordering::Relaxed);
        for (word, chunk) in self.bytes.iter().zip(buf.chunks(4)) {
            word.store(u32::from_le_bytes(chunk.try_into().unwrap()), Ordering::Relaxed);
        }
        self.seq.fetch_add(1, Ordering::AcqRel);
    }

    /// The text and its sequence number (which changes with every write).
    fn read(&self) -> (u32, String) {
        for _ in 0..1000 {
            let s1 = self.seq.load(Ordering::Acquire);
            if s1 % 2 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let len = (self.len.load(Ordering::Relaxed) as usize).min(NAME_BYTES);
            let mut buf = [0u8; NAME_BYTES];
            for (word, chunk) in self.bytes.iter().zip(buf.chunks_mut(4)) {
                chunk.copy_from_slice(&word.load(Ordering::Relaxed).to_le_bytes());
            }
            if self.seq.load(Ordering::Acquire) == s1 {
                return (s1, String::from_utf8_lossy(&buf[..len]).into_owned());
            }
        }
        (0, String::new())
    }
}

#[repr(C)]
struct Slot {
    state: AtomicU32,
    /// The host is processing (the device is on).
    active: AtomicU32,
    /// The plugin instance's id, kept in the host's project so it survives reloads.
    instance: AtomicU64,
    heartbeat: AtomicU64,
    /// When the slot was claimed: of two slots with the same instance, the later is the copy.
    claimed: AtomicU64,
    sample_rate: AtomicU32,
    _pad: AtomicU32,
    /// The name the plugin keeps (and saves with the host's project).
    name: Text,
    /// A new name asked for by the app; the plugin adopts it.
    rename: Text,
    // The latest block's transport, behind `t_seq`.
    t_seq: AtomicU32,
    t_flags: AtomicU32,
    t_tempo: AtomicU64,
    t_beat: AtomicU64,
    t_samples: AtomicU64,
    t_at: AtomicU64,
    t_frames: AtomicU32,
    t_sig: AtomicU32,
    audio_written: AtomicU64,
    audio: [AtomicU32; RING * 2],
    midi_written: AtomicU64,
    midi: [AtomicU64; MIDI_RING],
}

const SIZE: usize = size_of::<Header>() + SLOTS * size_of::<Slot>();

/// The host's transport for one block, as the plugin API reported it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Transport {
    pub playing: bool,
    pub recording: bool,
    pub tempo: Option<f64>,
    /// Song position in quarter notes at the block's first frame.
    pub beat: Option<f64>,
    /// Song position in samples at the block's first frame.
    pub samples: Option<i64>,
    /// Time signature (numerator, denominator).
    pub sig: Option<(u16, u16)>,
}

/// A slot's latest block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Block {
    pub transport: Transport,
    /// When the host handed the block to the plugin.
    pub at_ns: u64,
    pub frames: u32,
    pub sample_rate: u32,
}

impl Block {
    /// Song position (beats, seconds since the block) at `at_ns` if `heard_ns` is when the
    /// block's first frame reaches the speakers. Stopped, it stays where it is.
    pub fn beat_at(&self, at_ns: u64, heard_ns: u64) -> Option<f64> {
        let beat = self.transport.beat?;
        if !self.transport.playing {
            return Some(beat);
        }
        let dt = (at_ns as f64 - heard_ns as f64) * 1e-9;
        Some(beat + dt * self.transport.tempo.unwrap_or(120.0) / 60.0)
    }

    /// The block's length in nanoseconds.
    pub fn duration_ns(&self) -> u64 {
        (self.frames as u64 * 1_000_000_000) / self.sample_rate.max(1) as u64
    }
}

/// A connected plugin instance, as the app sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct Peer {
    pub slot: usize,
    pub instance: u64,
    /// Empty until someone names it.
    pub name: String,
    pub active: bool,
    pub sample_rate: u32,
    pub block: Option<Block>,
}

/// The mapping.
pub struct Shared {
    view: *mut u8,
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
}

// Everything in the view is atomics.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

impl Shared {
    /// Creates or opens the bridge's mapping.
    pub fn open() -> std::io::Result<Arc<Shared>> {
        Self::open_named(NAME)
    }

    #[cfg(windows)]
    pub fn open_named(name: &str) -> std::io::Result<Arc<Shared>> {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, PAGE_READWRITE};
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let size = SIZE as u64;
        // SAFETY: plain Win32 calls; the view is checked before use.
        unsafe {
            let handle = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                (size >> 32) as u32,
                size as u32,
                wide.as_ptr(),
            );
            if handle.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let view = MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, SIZE).Value as *mut u8;
            if view.is_null() {
                let e = std::io::Error::last_os_error();
                CloseHandle(handle);
                return Err(e);
            }
            let shared = Shared { view, handle };
            let h = shared.header();
            match h.magic.compare_exchange(0, MAGIC, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => h.slots.store(SLOTS as u32, Ordering::Release),
                Err(MAGIC) => {}
                Err(_) => return Err(std::io::Error::other("the bridge's shared memory has an unknown layout")),
            }
            Ok(Arc::new(shared))
        }
    }

    #[cfg(not(windows))]
    pub fn open_named(_name: &str) -> std::io::Result<Arc<Shared>> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "the bridge is Windows-only so far"))
    }

    fn header(&self) -> &Header {
        // SAFETY: the view is at least SIZE bytes, page-aligned, and all-atomic.
        unsafe { &*(self.view as *const Header) }
    }

    fn slot(&self, i: usize) -> &Slot {
        assert!(i < SLOTS);
        // SAFETY: as above; slot i lies within SIZE.
        unsafe { &*(self.view.add(size_of::<Header>() + i * size_of::<Slot>()) as *const Slot) }
    }

    /// Slot `i`'s latest block, if it has processed one.
    pub fn block(&self, i: usize) -> Option<Block> {
        let s = self.slot(i);
        for _ in 0..1000 {
            let s1 = s.t_seq.load(Ordering::Acquire);
            if s1 % 2 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let flags = s.t_flags.load(Ordering::Relaxed);
            let f64_if = |bit: u32, v: &AtomicU64| (flags & bit != 0).then(|| f64::from_bits(v.load(Ordering::Relaxed)));
            let sig = s.t_sig.load(Ordering::Relaxed);
            let block = Block {
                transport: Transport {
                    playing: flags & PLAYING != 0,
                    recording: flags & RECORDING != 0,
                    tempo: f64_if(HAS_TEMPO, &s.t_tempo),
                    beat: f64_if(HAS_BEAT, &s.t_beat),
                    samples: (flags & HAS_SAMPLES != 0).then(|| s.t_samples.load(Ordering::Relaxed) as i64),
                    sig: (flags & HAS_SIG != 0).then_some(((sig >> 16) as u16, sig as u16)),
                },
                at_ns: s.t_at.load(Ordering::Relaxed),
                frames: s.t_frames.load(Ordering::Relaxed),
                sample_rate: s.sample_rate.load(Ordering::Relaxed),
            };
            if s.t_seq.load(Ordering::Acquire) == s1 {
                return (block.at_ns != 0).then_some(block);
            }
        }
        None
    }

    /// The connected plugin instances: claimed slots whose plugin is still there.
    pub fn peers(&self) -> Vec<Peer> {
        let now = now_ns();
        (0..SLOTS)
            .filter_map(|i| {
                let s = self.slot(i);
                if s.state.load(Ordering::Acquire) != OWNED || !fresh(s.heartbeat.load(Ordering::Acquire), now) {
                    return None;
                }
                Some(Peer {
                    slot: i,
                    instance: s.instance.load(Ordering::Acquire),
                    name: s.name.read().1,
                    active: s.active.load(Ordering::Acquire) != 0,
                    sample_rate: s.sample_rate.load(Ordering::Acquire),
                    block: self.block(i),
                })
            })
            .collect()
    }

    /// Asks the plugin in slot `i` to take a new name (it saves it with the host's project).
    pub fn rename(&self, i: usize, name: &str) {
        self.slot(i).rename.write(name);
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        #[cfg(windows)]
        // SAFETY: the view and handle came from open_named and are released once.
        unsafe {
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.view as *mut _ });
            CloseHandle(self.handle);
        }
    }
}

fn fresh(heartbeat: u64, now: u64) -> bool {
    heartbeat != 0 && now.saturating_sub(heartbeat) < STALE_NS
}

/// Nanoseconds on the performance counter, comparable across processes.
#[cfg(windows)]
pub fn now_ns() -> u64 {
    use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    let (mut count, mut freq) = (0i64, 0i64);
    // SAFETY: plain out-parameter calls.
    unsafe {
        QueryPerformanceCounter(&mut count);
        QueryPerformanceFrequency(&mut freq);
    }
    (count as u128 * 1_000_000_000 / freq.max(1) as u128) as u64
}

#[cfg(not(windows))]
pub fn now_ns() -> u64 {
    use std::sync::OnceLock;
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_nanos() as u64 + 1
}

/// A fresh random-enough instance id (never 0).
pub fn new_instance_id() -> u64 {
    let local = 0u8;
    let seed = now_ns() ^ (std::process::id() as u64) << 32 ^ (&local as *const u8 as u64);
    // splitmix64
    let mut z = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    (z ^ (z >> 31)).max(1)
}

/// The plugin side of a slot: what the audio thread writes. Releases the slot when dropped.
pub struct Writer {
    shared: Arc<Shared>,
    slot: usize,
    audio_pos: u64,
    midi_pos: u64,
}

impl Writer {
    /// Claims a free slot (or one whose plugin is gone) for `instance`. Not real-time safe:
    /// call it from the host's setup calls, not the audio thread.
    pub fn claim(shared: Arc<Shared>, instance: u64, sample_rate: u32) -> Option<Writer> {
        let now = now_ns();
        for i in 0..SLOTS {
            let s = shared.slot(i);
            let won = s.state.compare_exchange(FREE, OWNED, Ordering::AcqRel, Ordering::Acquire).is_ok() || {
                let beat = s.heartbeat.load(Ordering::Acquire);
                s.state.load(Ordering::Acquire) == OWNED
                    && beat != 0
                    && !fresh(beat, now)
                    && s.heartbeat.compare_exchange(beat, now, Ordering::AcqRel, Ordering::Acquire).is_ok()
            };
            if !won {
                continue;
            }
            s.heartbeat.store(now, Ordering::Release);
            s.claimed.store(now, Ordering::Release);
            s.instance.store(instance, Ordering::Release);
            s.sample_rate.store(sample_rate, Ordering::Release);
            s.active.store(0, Ordering::Release);
            s.t_at.store(0, Ordering::Release);
            s.name.write("");
            // A rename left for the slot's previous owner isn't for this one.
            let _ = s.rename.read();
            let audio_pos = s.audio_written.load(Ordering::Acquire);
            let midi_pos = s.midi_written.load(Ordering::Acquire);
            return Some(Writer { shared, slot: i, audio_pos, midi_pos });
        }
        None
    }

    pub fn slot(&self) -> usize {
        self.slot
    }

    /// A handle for the plugin's other threads (heartbeat, names).
    pub fn handle(&self) -> SlotHandle {
        SlotHandle { shared: self.shared.clone(), slot: self.slot }
    }

    /// Says whether the host is processing. Real-time safe.
    pub fn set_active(&self, active: bool) {
        self.shared.slot(self.slot).active.store(active as u32, Ordering::Relaxed);
    }

    /// Publishes one block of `frames`: its transport and its audio (`right` may be `left` for
    /// mono; a plugin with no audio passes empty slices). Real-time safe.
    pub fn block(&mut self, transport: &Transport, frames: usize, left: &[f32], right: &[f32]) {
        let s = self.shared.slot(self.slot);
        let audio = left.len().min(right.len()).min(frames);
        let mut flags = 0;
        let mut set = |bit: bool, f: u32| {
            if bit {
                flags |= f;
            }
        };
        set(transport.playing, PLAYING);
        set(transport.recording, RECORDING);
        set(transport.tempo.is_some(), HAS_TEMPO);
        set(transport.beat.is_some(), HAS_BEAT);
        set(transport.samples.is_some(), HAS_SAMPLES);
        set(transport.sig.is_some(), HAS_SIG);
        s.t_seq.fetch_add(1, Ordering::AcqRel);
        s.t_flags.store(flags, Ordering::Relaxed);
        s.t_tempo.store(transport.tempo.unwrap_or(0.0).to_bits(), Ordering::Relaxed);
        s.t_beat.store(transport.beat.unwrap_or(0.0).to_bits(), Ordering::Relaxed);
        s.t_samples.store(transport.samples.unwrap_or(0) as u64, Ordering::Relaxed);
        s.t_at.store(now_ns(), Ordering::Relaxed);
        s.t_frames.store(frames as u32, Ordering::Relaxed);
        let (n, d) = transport.sig.unwrap_or((0, 0));
        s.t_sig.store((n as u32) << 16 | d as u32, Ordering::Relaxed);
        s.t_seq.fetch_add(1, Ordering::AcqRel);

        // Only the last RING frames of a huge block could be kept anyway.
        let skip = audio.saturating_sub(RING);
        self.audio_pos += skip as u64;
        for i in skip..audio {
            let at = (self.audio_pos as usize % RING) * 2;
            s.audio[at].store(left[i].to_bits(), Ordering::Relaxed);
            s.audio[at + 1].store(right[i].to_bits(), Ordering::Relaxed);
            self.audio_pos += 1;
        }
        s.audio_written.store(self.audio_pos, Ordering::Release);
    }

    /// Publishes a MIDI channel message. Real-time safe.
    pub fn midi(&mut self, msg: [u8; 3]) {
        let s = self.shared.slot(self.slot);
        let packed = msg[0] as u64 | (msg[1] as u64) << 8 | (msg[2] as u64) << 16;
        s.midi[self.midi_pos as usize % MIDI_RING].store(packed, Ordering::Relaxed);
        self.midi_pos += 1;
        s.midi_written.store(self.midi_pos, Ordering::Release);
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let s = self.shared.slot(self.slot);
        s.active.store(0, Ordering::Release);
        s.heartbeat.store(0, Ordering::Release);
        s.state.store(FREE, Ordering::Release);
    }
}

/// A claimed slot, for the plugin's non-audio threads.
#[derive(Clone)]
pub struct SlotHandle {
    shared: Arc<Shared>,
    slot: usize,
}

impl SlotHandle {
    fn s(&self) -> &Slot {
        self.shared.slot(self.slot)
    }

    /// Says the plugin is still there; call at least every [`HEARTBEAT_NS`].
    pub fn heartbeat(&self) {
        self.s().heartbeat.store(now_ns(), Ordering::Release);
    }

    pub fn set_active(&self, active: bool) {
        self.s().active.store(active as u32, Ordering::Release);
    }

    pub fn set_instance(&self, instance: u64) {
        self.s().instance.store(instance, Ordering::Release);
    }

    pub fn set_sample_rate(&self, rate: u32) {
        self.s().sample_rate.store(rate, Ordering::Release);
    }

    /// Publishes the name the plugin keeps.
    pub fn set_name(&self, name: &str) {
        if self.s().name.read().1 != name {
            self.s().name.write(name);
        }
    }

    /// A new name the app asked for since the last call (`seen` holds the last sequence).
    pub fn rename_request(&self, seen: &mut u32) -> Option<String> {
        let (seq, name) = self.s().rename.read();
        if seq == *seen {
            return None;
        }
        *seen = seq;
        Some(name)
    }

    /// Another live slot claimed earlier has the same instance id: the host duplicated a
    /// track (and its saved state), so this copy needs an id of its own.
    pub fn duplicate(&self) -> bool {
        let me = self.s();
        let (id, mine) = (me.instance.load(Ordering::Acquire), (me.claimed.load(Ordering::Acquire), self.slot));
        let now = now_ns();
        (0..SLOTS).filter(|i| *i != self.slot).any(|i| {
            let o = self.shared.slot(i);
            o.state.load(Ordering::Acquire) == OWNED
                && fresh(o.heartbeat.load(Ordering::Acquire), now)
                && o.instance.load(Ordering::Acquire) == id
                && (o.claimed.load(Ordering::Acquire), i) < mine
        })
    }
}

/// The app side: reads each slot's audio and MIDI from where it last left off.
pub struct Reader {
    shared: Arc<Shared>,
    /// Per slot: (instance, audio cursor, MIDI cursor).
    cursors: Vec<(u64, u64, u64)>,
}

impl Reader {
    pub fn new(shared: Arc<Shared>) -> Self {
        Self { shared, cursors: vec![(0, 0, 0); SLOTS] }
    }

    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    /// Starts a cursor at the newest data when a slot changes hands.
    fn cursor(&mut self, slot: usize) -> &mut (u64, u64, u64) {
        let s = self.shared.slot(slot);
        let instance = s.instance.load(Ordering::Acquire);
        let c = &mut self.cursors[slot];
        if c.0 != instance {
            *c = (instance, s.audio_written.load(Ordering::Acquire), s.midi_written.load(Ordering::Acquire));
        }
        c
    }

    /// Appends the audio slot `slot` wrote since the last call. When more than a ring's worth
    /// came in between (the app stalled), the oldest is skipped.
    pub fn audio(&mut self, slot: usize, out: &mut Vec<[f32; 2]>) {
        let shared = self.shared.clone();
        let s = shared.slot(slot);
        let c = self.cursor(slot);
        let written = s.audio_written.load(Ordering::Acquire);
        if written < c.1 {
            c.1 = written; // the writer restarted its count
        }
        // Leave a margin: the writer may be overwriting the oldest frames right now.
        let from = c.1.max(written.saturating_sub(RING as u64 * 3 / 4));
        let start = out.len();
        for pos in from..written {
            let at = (pos as usize % RING) * 2;
            out.push([f32::from_bits(s.audio[at].load(Ordering::Relaxed)), f32::from_bits(s.audio[at + 1].load(Ordering::Relaxed))]);
        }
        // Anything the writer lapped while it was being copied is garbage: drop it.
        let now = s.audio_written.load(Ordering::Acquire);
        let lapped = now.saturating_sub(RING as u64).saturating_sub(from) as usize;
        if lapped > 0 {
            out.drain(start..(start + lapped).min(out.len()));
        }
        c.1 = written;
    }

    /// Appends the MIDI messages slot `slot` wrote since the last call.
    pub fn midi(&mut self, slot: usize, out: &mut Vec<[u8; 3]>) {
        let shared = self.shared.clone();
        let s = shared.slot(slot);
        let c = self.cursor(slot);
        let written = s.midi_written.load(Ordering::Acquire);
        if written < c.2 {
            c.2 = written;
        }
        let from = c.2.max(written.saturating_sub(MIDI_RING as u64 / 2));
        for pos in from..written {
            let v = s.midi[pos as usize % MIDI_RING].load(Ordering::Relaxed);
            out.push([v as u8, (v >> 8) as u8, (v >> 16) as u8]);
        }
        c.2 = written;
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn unique() -> Arc<Shared> {
        Shared::open_named(&format!("Local\\FeedbackBridgeTest-{}-{}", std::process::id(), new_instance_id())).unwrap()
    }

    #[test]
    fn a_plugin_shows_up_and_its_audio_midi_and_transport_come_through() {
        let shared = unique();
        let mut reader = Reader::new(shared.clone());
        assert!(shared.peers().is_empty());
        let mut w = Writer::claim(shared.clone(), 42, 48_000).unwrap();
        let h = w.handle();
        h.set_name("Drums");
        h.set_active(true);
        let peers = shared.peers();
        assert_eq!(peers.len(), 1);
        assert_eq!((peers[0].instance, peers[0].name.as_str(), peers[0].active), (42, "Drums", true));
        assert_eq!(peers[0].block, None);

        // Nothing written before the reader first looked comes through.
        let mut audio = Vec::new();
        reader.audio(w.slot(), &mut audio);
        assert!(audio.is_empty());
        let t = Transport { playing: true, tempo: Some(128.0), beat: Some(16.5), sig: Some((7, 8)), ..Default::default() };
        let left: Vec<f32> = (0..256).map(|i| i as f32).collect();
        let right: Vec<f32> = (0..256).map(|i| -(i as f32)).collect();
        w.block(&t, 256, &left, &right);
        w.midi([0x90, 60, 100]);
        reader.audio(w.slot(), &mut audio);
        assert_eq!(audio.len(), 256);
        assert_eq!(audio[10], [10.0, -10.0]);
        let mut midi = Vec::new();
        reader.midi(w.slot(), &mut midi);
        assert_eq!(midi, vec![[0x90, 60, 100]]);
        let b = shared.block(w.slot()).unwrap();
        assert_eq!(b.transport, t);
        assert_eq!((b.frames, b.sample_rate), (256, 48_000));
        // Playing: the position moves on at the tempo from when the block is heard.
        assert_eq!(b.beat_at(b.at_ns + 500_000_000, b.at_ns), Some(16.5 + 0.5 * 128.0 / 60.0));

        // A stall longer than the ring: the reader skips to recent audio instead of garbage.
        for _ in 0..(RING / 256 * 2) {
            w.block(&t, 256, &left, &right);
        }
        audio.clear();
        reader.audio(w.slot(), &mut audio);
        assert!(audio.len() <= RING * 3 / 4 && audio.len() >= RING / 2);
        assert_eq!(audio.last().unwrap(), &[255.0, -255.0]);

        // Renames reach the plugin once.
        let mut seen = 0;
        let _ = h.rename_request(&mut seen);
        shared.rename(w.slot(), "Bass");
        assert_eq!(h.rename_request(&mut seen).as_deref(), Some("Bass"));
        assert_eq!(h.rename_request(&mut seen), None);

        // A copy of the same instance (a duplicated track) knows it's the copy.
        let w2 = Writer::claim(shared.clone(), 42, 48_000).unwrap();
        assert!(w2.handle().duplicate());
        assert!(!h.duplicate());
        drop(w2);

        drop(w);
        assert!(shared.peers().is_empty());
    }

    #[test]
    fn a_slot_whose_plugin_died_is_reclaimed() {
        let shared = unique();
        let w = Writer::claim(shared.clone(), 1, 48_000).unwrap();
        let slot = w.slot();
        // Simulate a crashed host: the slot stays claimed but the heartbeat is old.
        shared.slot(slot).heartbeat.store(now_ns() - STALE_NS - 1, Ordering::Release);
        std::mem::forget(w);
        assert!(shared.peers().is_empty());
        let again = Writer::claim(shared.clone(), 2, 48_000).unwrap();
        assert_eq!(again.slot(), slot);
        assert_eq!(shared.peers()[0].instance, 2);
    }

    #[test]
    fn both_sides_see_the_same_memory_through_separate_mappings() {
        let name = format!("Local\\FeedbackBridgeTest-{}-{}", std::process::id(), new_instance_id());
        let a = Shared::open_named(&name).unwrap();
        let b = Shared::open_named(&name).unwrap();
        let w = Writer::claim(a, 7, 44_100).unwrap();
        assert_eq!(b.peers()[0].instance, 7);
        drop(w);
    }
}
