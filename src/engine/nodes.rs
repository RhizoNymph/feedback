//! Built-in node processors.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::{Ctx, Processor};
use crate::audio::FileAudio;

/// Playback state of the audio card's file, shared with the UI through atomics.
#[derive(Default)]
pub struct FileStatus {
    pub playing: AtomicBool,
    pub looping: AtomicBool,
    /// Position in source frames.
    pub pos: AtomicU64,
    /// A pending seek, in source frames (u64::MAX = none).
    pub seek: AtomicU64,
}

impl FileStatus {
    pub fn new() -> Arc<Self> {
        let s = Self::default();
        s.playing.store(true, Ordering::Relaxed);
        s.looping.store(true, Ordering::Relaxed);
        s.seek.store(u64::MAX, Ordering::Relaxed);
        Arc::new(s)
    }
}

/// Plays a decoded file, linearly resampled to the device rate.
pub struct FilePlayer {
    file: FileAudio,
    pos: f64,
    status: Arc<FileStatus>,
}

impl FilePlayer {
    pub fn new(file: FileAudio, status: Arc<FileStatus>) -> Self {
        Self { file, pos: 0.0, status }
    }
}

impl Processor for FilePlayer {
    fn process(&mut self, ctx: &Ctx, _: [&[f32]; 2], out: [&mut [f32]; 2]) {
        let seek = self.status.seek.swap(u64::MAX, Ordering::Relaxed);
        if seek != u64::MAX {
            self.pos = seek as f64;
        }
        let [l, r] = out;
        let frames = self.file.frames();
        let channels = self.file.channels.max(1);
        let step = self.file.rate as f64 / ctx.sample_rate as f64;
        let looping = self.status.looping.load(Ordering::Relaxed);
        let mut playing = self.status.playing.load(Ordering::Relaxed);
        for i in 0..ctx.frames {
            if !playing || frames < 2 {
                l[i] = 0.0;
                r[i] = 0.0;
                continue;
            }
            if self.pos as usize + 1 >= frames {
                if looping {
                    self.pos = 0.0;
                } else {
                    playing = false;
                    self.status.playing.store(false, Ordering::Relaxed);
                    continue;
                }
            }
            let at = self.pos as usize;
            let frac = (self.pos - at as f64) as f32;
            let s = &self.file.samples;
            let sample = |c: usize| {
                let a = s[at * channels + c];
                a + (s[(at + 1) * channels + c] - a) * frac
            };
            l[i] = sample(0);
            r[i] = sample(1.min(channels - 1));
            self.pos += step;
        }
        self.status.pos.store(self.pos as u64, Ordering::Relaxed);
    }
}
