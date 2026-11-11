//! Audio input for audio-reactive uniforms: a decoded file played through the default output,
//! or the default microphone. Whatever is heard/captured is mirrored (as mono) into a ring
//! buffer that the UI thread analyses once per frame. Exports analyse the decoded file
//! directly at each frame's timestamp instead (see `FileAudio::window_at`).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use realfft::{RealFftPlanner, RealToComplex};

/// Analysis window. At 48 kHz that's ~43 ms and 23 Hz per bin.
pub const FFT_SIZE: usize = 2048;
const BINS: usize = FFT_SIZE / 2;
/// Spectrum display/texture range in dB (full-scale sine = 0 dB).
const DB_FLOOR: f32 = -80.0;
const DB_CEIL: f32 = -10.0;
/// Like WebAudio's `smoothingTimeConstant`, for the spectrum texture and display (at 60 fps).
const SPECTRUM_SMOOTHING: f32 = 0.75;
/// Frame rate the smoothing constants are tuned for; other rates are scaled to match.
const REFERENCE_FPS: f32 = 60.0;

/// A frequency band that drives an "Audio band" control.
#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub struct Band {
    pub low_hz: f32,
    pub high_hz: f32,
    /// Multiplies the 0..1 band level before clamping.
    pub gain: f32,
    /// 0 = instant, 0.99 = very slow fall-off. Rises are always quick.
    pub smoothing: f32,
}

/// Default bands, handed out in order as audio controls are added.
pub const BAND_PRESETS: [(&str, Band); 5] = [
    ("bass", Band { low_hz: 20.0, high_hz: 150.0, gain: 1.0, smoothing: 0.85 }),
    ("lowmid", Band { low_hz: 150.0, high_hz: 500.0, gain: 1.0, smoothing: 0.85 }),
    ("mid", Band { low_hz: 500.0, high_hz: 2000.0, gain: 1.0, smoothing: 0.8 }),
    ("high", Band { low_hz: 2000.0, high_hz: 8000.0, gain: 1.2, smoothing: 0.75 }),
    ("air", Band { low_hz: 8000.0, high_hz: 16000.0, gain: 1.5, smoothing: 0.7 }),
];

/// Per-frame smoothing coefficient `c` (tuned at 60 fps) adjusted for `fps`.
fn per_frame(c: f32, fps: f32) -> f32 {
    c.powf(REFERENCE_FPS / fps.max(1.0))
}

/// Moves a smoothed band level toward `target`: fast attack, `band.smoothing` release.
pub fn follow(level: &mut f32, target: f32, band: &Band, fps: f32) {
    *level = if target > *level {
        let attack = 1.0 - per_frame(0.4, fps);
        *level + (target - *level) * attack
    } else {
        let release = per_frame(band.smoothing, fps);
        *level * release + target * (1.0 - release)
    };
}

/// A decoded audio file, shared between playback and offline export.
#[derive(Clone)]
pub struct FileAudio {
    pub path: PathBuf,
    pub name: String,
    /// Interleaved samples.
    pub samples: Arc<[f32]>,
    pub channels: usize,
    pub rate: u32,
}

impl FileAudio {
    pub fn frames(&self) -> usize {
        self.samples.len() / self.channels.max(1)
    }

    pub fn duration(&self) -> f32 {
        self.frames() as f32 / self.rate as f32
    }

    /// The `FFT_SIZE` mono samples ending at `seconds` (zero before the start).
    pub fn window_at(&self, seconds: f32) -> Vec<f32> {
        let end = (seconds.max(0.0) * self.rate as f32) as usize;
        let mut out = Vec::with_capacity(FFT_SIZE);
        for f in end as isize - FFT_SIZE as isize..end as isize {
            if f < 0 || f as usize >= self.frames() {
                out.push(0.0);
                continue;
            }
            let i = f as usize * self.channels;
            let sum: f32 = self.samples[i..i + self.channels].iter().sum();
            out.push(sum / self.channels as f32);
        }
        out
    }
}

/// FFT analysis of a window of mono samples: smoothed spectrum, band levels and the `iAudio`
/// texture.
pub struct Analyzer {
    fft: Arc<dyn RealToComplex<f32>>,
    window: Vec<f32>,
    window_sum: f32,
    rate: f32,
    /// Smoothed, dB-normalised (0..1) spectrum over all bins.
    spectrum: Vec<f32>,
    /// Raw linear magnitudes of the latest frame, for band levels.
    magnitudes: Vec<f32>,
    waveform: Vec<f32>,
}

impl Analyzer {
    pub fn new() -> Self {
        let window: Vec<f32> = (0..FFT_SIZE)
            .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / FFT_SIZE as f32).cos())
            .collect();
        Self {
            fft: RealFftPlanner::<f32>::new().plan_fft_forward(FFT_SIZE),
            window_sum: window.iter().sum(),
            window,
            rate: 48_000.0,
            spectrum: vec![0.0; BINS],
            magnitudes: vec![0.0; BINS],
            waveform: vec![0.0; FFT_SIZE],
        }
    }

    /// Analyses `samples` (the most recent last; left-padded with silence if short).
    pub fn analyze(&mut self, samples: &[f32], rate: f32, fps: f32) {
        self.rate = rate;
        let mut input = vec![0.0; FFT_SIZE.saturating_sub(samples.len())];
        input.extend_from_slice(&samples[samples.len().saturating_sub(FFT_SIZE)..]);
        self.waveform.copy_from_slice(&input);
        for (s, w) in input.iter_mut().zip(&self.window) {
            *s *= w;
        }
        let mut output = self.fft.make_output_vec();
        if self.fft.process(&mut input, &mut output).is_err() {
            return;
        }
        let norm = 2.0 / self.window_sum;
        let smoothing = per_frame(SPECTRUM_SMOOTHING, fps);
        for i in 0..BINS {
            let mag = output[i].norm() * norm;
            self.magnitudes[i] = mag;
            let db = 20.0 * mag.max(1e-9).log10();
            let level = ((db - DB_FLOOR) / (DB_CEIL - DB_FLOOR)).clamp(0.0, 1.0);
            self.spectrum[i] = self.spectrum[i] * smoothing + level * (1.0 - smoothing);
        }
    }

    /// Instantaneous 0..1 level of a band (before gain and smoothing).
    pub fn band_level(&self, band: &Band) -> f32 {
        let hz_per_bin = self.rate / FFT_SIZE as f32;
        let lo = ((band.low_hz / hz_per_bin).floor() as usize).clamp(1, BINS - 1);
        let hi = ((band.high_hz / hz_per_bin).ceil() as usize).clamp(lo + 1, BINS);
        let power: f32 = self.magnitudes[lo..hi].iter().map(|m| m * m).sum();
        let db = 10.0 * power.max(1e-12).log10();
        // Band energy sits a bit higher than single bins, so use a slightly higher window.
        ((db - (DB_FLOOR + 10.0)) / (DB_CEIL - DB_FLOOR)).clamp(0.0, 1.0)
    }

    /// Smoothed spectrum (0..1) sampled at `hz`.
    pub fn spectrum_at(&self, hz: f32) -> f32 {
        let bin = hz / (self.rate / FFT_SIZE as f32);
        self.spectrum[(bin as usize).min(BINS - 1)]
    }

    /// Bytes for the `iAudio` texture: `width` spectrum texels (linear bins from 0 Hz, like
    /// Shadertoy), then `width` waveform texels (0.5 = silence).
    pub fn texture_bytes(&self, width: usize) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(width * 2);
        bytes.extend(self.spectrum[..width.min(BINS)].iter().map(|v| (v * 255.0) as u8));
        bytes.resize(width, 0);
        let step = FFT_SIZE as f32 / width as f32;
        bytes.extend((0..width).map(|i| {
            let s = self.waveform[(i as f32 * step) as usize];
            ((s * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0) as u8
        }));
        bytes
    }
}

/// Bytes for an `iAudio` texture with no audio: empty spectrum, flat waveform.
pub fn silent_texture(width: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; width];
    bytes.resize(2 * width, 128);
    bytes
}

#[derive(Clone, PartialEq)]
pub enum Source {
    None,
    Mic(String),
    File(String),
    /// Whatever the engine plays (synths, plugins, the file).
    Output,
    /// Whatever Windows plays (WASAPI loopback), e.g. Live running alongside.
    System(String),
    /// Tracks in Live with the Feedback Bridge plugin on them: one (by instance) or, with
    /// `None`, all of them summed.
    Live(Option<u64>),
}

/// The audio card's playback and analysis, on top of the real-time engine: the file plays as
/// an engine node; analysis reads lock-free taps of the engine output or the microphone.
pub struct AudioEngine {
    pub engine: Option<crate::engine::Engine>,
    /// Why the engine isn't running, if it isn't.
    pub engine_error: Option<String>,
    file: Option<(FileAudio, Arc<crate::engine::nodes::FileStatus>, usize)>,
    mic: Option<(cpal::Stream, rtrb::Consumer<f32>, u32)>,
    /// Latest samples of whatever is being analysed.
    window: VecDeque<f32>,
    /// Slots and order from the audio graph; the file slot is added on top.
    graph_routing: crate::engine::Routing,
    pub source: Source,
    pub analyzer: Analyzer,
    /// Microphone samples kept while a take records (mono, at `capture_rate`).
    pub capture: Option<Vec<f32>>,
    pub capture_rate: u32,
    /// Instrument MIDI; outlives engine restarts.
    pub midi_queue: crate::engine::MidiQueue,
    /// Notes generated for MIDI output ports, drained by the MIDI hub; outlives restarts.
    pub notes_queue: crate::engine::MidiQueue,
    pub settings: crate::settings::Settings,
}

impl AudioEngine {
    pub fn new(settings: crate::settings::Settings) -> Self {
        let midi_queue = crate::engine::Engine::new_midi_queue();
        let notes_queue = crate::engine::Engine::new_midi_queue();
        let (engine, engine_error) = Self::open(&settings, &midi_queue, &notes_queue);
        Self {
            engine,
            engine_error,
            midi_queue,
            notes_queue,
            settings,
            capture: None,
            capture_rate: 48_000,
            file: None,
            mic: None,
            window: VecDeque::with_capacity(FFT_SIZE),
            graph_routing: Default::default(),
            source: Source::None,
            analyzer: Analyzer::new(),
        }
    }

    /// Opens the configured device; exclusive mode falls back to shared if it can't start.
    fn open(
        settings: &crate::settings::Settings,
        midi: &crate::engine::MidiQueue,
        notes: &crate::engine::MidiQueue,
    ) -> (Option<crate::engine::Engine>, Option<String>) {
        let device = settings.output_device.as_deref();
        match crate::engine::Engine::start(device, settings.exclusive, midi.clone(), notes.clone()) {
            Ok(e) => (Some(e), None),
            Err(e) if settings.exclusive => match crate::engine::Engine::start(device, false, midi.clone(), notes.clone()) {
                Ok(shared) => (Some(shared), Some(format!("exclusive mode failed ({e:#}); using shared mode"))),
                Err(e2) => (None, Some(format!("{e2:#}"))),
            },
            Err(e) => (None, Some(format!("{e:#}"))),
        }
    }

    /// Reopens the output with new settings. Everything on the audio thread is lost: the
    /// caller must re-add its nodes and resend the transport. The loaded file carries over.
    pub fn restart(&mut self, settings: crate::settings::Settings) {
        self.engine = None;
        self.settings = settings;
        let (engine, error) = Self::open(&self.settings, &self.midi_queue, &self.notes_queue);
        self.engine = engine;
        self.engine_error = error;
        self.graph_routing = Default::default();
        if let Some((file, status, _)) = self.file.take() {
            use std::sync::atomic::Ordering::Relaxed;
            status.seek.store(status.pos.load(Relaxed), Relaxed);
            if let Some(e) = &mut self.engine {
                let player = crate::engine::nodes::FilePlayer::new(file.clone(), status.clone());
                if let Some(slot) = e.add(Box::new(player)) {
                    self.file = Some((file, status, slot));
                }
            }
        }
        self.push_routing();
    }

    /// Sets the audio graph's routing; the file player is mixed in too.
    pub fn set_graph_routing(&mut self, routing: crate::engine::Routing) {
        if routing != self.graph_routing {
            self.graph_routing = routing;
            self.push_routing();
        }
    }

    fn push_routing(&mut self) {
        let mut r = self.graph_routing.clone();
        if let Some((_, _, slot)) = &self.file {
            r.order.push((*slot, Vec::new()));
            r.master.push((*slot, 1.0));
        }
        if let Some(e) = &mut self.engine {
            e.send(crate::engine::Command::Routing(Box::new(r)));
        }
    }

    pub fn stop(&mut self) {
        if let (Some((_, _, slot)), Some(e)) = (self.file.take(), &mut self.engine) {
            e.remove(slot);
        }
        self.push_routing();
        self.mic = None;
        self.window.clear();
        self.source = Source::None;
    }

    pub fn start_mic(&mut self) -> Result<()> {
        self.stop();
        let host = cpal::default_host();
        let device = match &self.settings.input_device {
            Some(name) => host
                .input_devices()?
                .find(|d| d.description().ok().is_some_and(|n| n.name() == name))
                .ok_or_else(|| anyhow!("microphone {name} not found"))?,
            None => host.default_input_device().ok_or_else(|| anyhow!("no microphone found"))?,
        };
        self.capture(device, false)
    }

    /// Captures whatever Windows plays on the output device (WASAPI loopback).
    pub fn start_loopback(&mut self) -> Result<()> {
        self.stop();
        let host = cpal::default_host();
        let device = match &self.settings.output_device {
            Some(name) => host
                .output_devices()?
                .find(|d| d.description().ok().is_some_and(|n| n.name() == name))
                .ok_or_else(|| anyhow!("output {name} not found"))?,
            None => host.default_output_device().ok_or_else(|| anyhow!("no output device"))?,
        };
        self.capture(device, true)
    }

    fn capture(&mut self, device: cpal::Device, loopback: bool) -> Result<()> {
        let name = device
            .description()
            .map(|d| d.to_string())
            .unwrap_or_else(|_| "microphone".into());
        let config = if loopback { device.default_output_config()? } else { device.default_input_config()? };
        let channels = config.channels() as usize;
        let rate = config.sample_rate();
        let (tx, rx) = rtrb::RingBuffer::new(1 << 15);
        // Every integer and float format cpal delivers, converted to f32.
        fn build<T: cpal::SizedSample + cpal::Sample>(
            device: &cpal::Device,
            config: &cpal::StreamConfig,
            mut tx: rtrb::Producer<f32>,
            channels: usize,
        ) -> Result<cpal::Stream>
        where
            f32: cpal::FromSample<T>,
        {
            Ok(device.build_input_stream(
                config.clone(),
                move |data: &[T], _: &_| push_mono(&mut tx, data.iter().map(|s| s.to_sample::<f32>()), channels),
                |e| eprintln!("audio input error: {e}"),
                None,
            )?)
        }
        let c = config.config();
        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => build::<f32>(&device, &c, tx, channels)?,
            cpal::SampleFormat::F64 => build::<f64>(&device, &c, tx, channels)?,
            cpal::SampleFormat::I8 => build::<i8>(&device, &c, tx, channels)?,
            cpal::SampleFormat::I16 => build::<i16>(&device, &c, tx, channels)?,
            cpal::SampleFormat::I32 => build::<i32>(&device, &c, tx, channels)?,
            cpal::SampleFormat::I64 => build::<i64>(&device, &c, tx, channels)?,
            cpal::SampleFormat::U8 => build::<u8>(&device, &c, tx, channels)?,
            cpal::SampleFormat::U16 => build::<u16>(&device, &c, tx, channels)?,
            cpal::SampleFormat::U32 => build::<u32>(&device, &c, tx, channels)?,
            cpal::SampleFormat::U64 => build::<u64>(&device, &c, tx, channels)?,
            format => return Err(anyhow!("unsupported microphone sample format {format}")),
        };
        stream.play()?;
        self.mic = Some((stream, rx, rate));
        self.source = if loopback { Source::System(name) } else { Source::Mic(name) };
        Ok(())
    }

    /// Decodes the whole file up front (call off the UI thread), then starts playback.
    pub fn decode(path: &Path) -> Result<FileAudio> {
        use symphonia::core::codecs::audio::AudioDecoderOptions;
        use symphonia::core::formats::TrackType;
        use symphonia::core::formats::probe::Hint;
        use symphonia::core::io::MediaSourceStream;

        let file = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let mss = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        let mut format = symphonia::default::get_probe()
            .probe(&hint, mss, Default::default(), Default::default())
            .context("unrecognised audio format")?;
        let track = format
            .default_track(TrackType::Audio)
            .ok_or_else(|| anyhow!("no audio track"))?;
        let track_id = track.id;
        let params = track
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .ok_or_else(|| anyhow!("no audio codec parameters"))?;
        let mut decoder = symphonia::default::get_codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .context("unsupported codec")?;

        let mut samples = Vec::new();
        let mut spec = None;
        let mut chunk: Vec<f32> = Vec::new();
        while let Ok(Some(packet)) = format.next_packet() {
            if packet.track_id != track_id {
                continue;
            }
            match decoder.decode(&packet) {
                Ok(buf) => {
                    spec.get_or_insert_with(|| (buf.spec().rate(), buf.spec().channels().count()));
                    chunk.resize(buf.samples_interleaved(), 0.0);
                    buf.copy_to_slice_interleaved(&mut chunk);
                    samples.extend_from_slice(&chunk);
                }
                Err(symphonia::core::errors::Error::DecodeError(_)) => {}
                Err(e) => return Err(e.into()),
            }
        }
        let (rate, channels) = spec.ok_or_else(|| anyhow!("file contained no audio"))?;
        Ok(FileAudio {
            path: path.to_path_buf(),
            name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            samples: samples.into(),
            rate,
            channels,
        })
    }

    pub fn play_file(&mut self, file: FileAudio) -> Result<()> {
        self.stop();
        let error = self.engine_error.clone().unwrap_or_default();
        let engine = self.engine.as_mut().ok_or_else(|| anyhow!("no audio output: {error}"))?;
        let status = crate::engine::nodes::FileStatus::new();
        let player = crate::engine::nodes::FilePlayer::new(file.clone(), status.clone());
        let slot = engine.add(Box::new(player)).ok_or_else(|| anyhow!("too many audio nodes"))?;
        let name = file.name.clone();
        self.file = Some((file, status, slot));
        self.push_routing();
        self.source = Source::File(name);
        Ok(())
    }

    /// The loaded file, if the source is a file (for offline export).
    pub fn file(&self) -> Option<FileAudio> {
        self.file.as_ref().map(|(f, ..)| f.clone())
    }

    /// (playing, looping, position seconds, duration seconds) of the loaded file.
    pub fn transport(&self) -> Option<(bool, bool, f32, f32)> {
        use std::sync::atomic::Ordering::Relaxed;
        self.file.as_ref().map(|(f, s, _)| {
            let pos = s.pos.load(Relaxed) as f32 / f.rate as f32;
            (s.playing.load(Relaxed), s.looping.load(Relaxed), pos, f.duration())
        })
    }

    pub fn set_playing(&self, playing: bool) {
        use std::sync::atomic::Ordering::Relaxed;
        if let Some((f, s, _)) = &self.file {
            if playing && s.pos.load(Relaxed) as usize + 1 >= f.frames() {
                s.seek.store(0, Relaxed);
            }
            s.playing.store(playing, Relaxed);
        }
    }

    pub fn set_looping(&self, looping: bool) {
        if let Some((_, s, _)) = &self.file {
            s.looping.store(looping, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub fn seek(&self, fraction: f32) {
        if let Some((f, s, _)) = &self.file {
            let frame = (fraction.clamp(0.0, 1.0) as f64 * f.frames() as f64) as u64;
            s.seek.store(frame, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Pulls new samples from the taps and runs the FFT over the latest window. Call once
    /// per frame.
    pub fn analyze(&mut self, fps: f32) {
        // Always drain the output tap so it never fills up.
        let mut out = Vec::new();
        let mut rate = 48_000;
        if let Some(e) = &mut self.engine {
            rate = e.sample_rate;
            while let Ok(s) = e.tap.pop() {
                out.push(s);
            }
            e.collect_garbage();
        }
        let samples = match (&self.source, &mut self.mic) {
            (Source::Mic(_) | Source::System(_), Some((_, rx, mic_rate))) => {
                rate = *mic_rate;
                let mut v = Vec::with_capacity(rx.slots());
                while let Ok(s) = rx.pop() {
                    v.push(s);
                }
                if let Some(c) = &mut self.capture {
                    c.extend_from_slice(&v);
                    self.capture_rate = rate;
                }
                v
            }
            _ => out,
        };
        for s in samples {
            if self.window.len() == FFT_SIZE {
                self.window.pop_front();
            }
            self.window.push_back(s);
        }
        let window: Vec<f32> = self.window.iter().copied().collect();
        self.analyzer.analyze(&window, rate as f32, fps);
    }

    /// Listens to Live through the Feedback Bridge plugin (`None` = every bridged track).
    pub fn use_live(&mut self, track: Option<u64>) {
        self.stop();
        self.source = Source::Live(track);
    }

    /// Analyses `window` (audio from the bridge) instead of a tap. Call once per frame, in
    /// place of `analyze`; the engine's tap is still drained.
    pub fn analyze_window(&mut self, window: &[f32], rate: u32, fps: f32) {
        if let Some(e) = &mut self.engine {
            while e.tap.pop().is_ok() {}
            e.collect_garbage();
        }
        self.analyzer.analyze(window, rate as f32, fps);
    }

    pub fn active(&self) -> bool {
        self.source != Source::None
    }
}

/// Writes mono samples as a 16-bit WAV.
pub fn write_wav(path: &Path, samples: &[f32], rate: u32) -> Result<()> {
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32_767.0) as i16).to_le_bytes());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, out)?;
    Ok(())
}

fn push_mono(tx: &mut rtrb::Producer<f32>, samples: impl Iterator<Item = f32>, channels: usize) {
    let mut acc = 0.0;
    for (i, s) in samples.enumerate() {
        acc += s;
        if (i + 1) % channels == 0 {
            let _ = tx.push(acc / channels as f32);
            acc = 0.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_file(hz: f32) -> FileAudio {
        let rate = 48_000;
        let samples: Vec<f32> = (0..rate)
            .map(|i| (std::f32::consts::TAU * hz * i as f32 / rate as f32).sin() * 0.5)
            .collect();
        FileAudio { path: "sine.wav".into(), name: "sine".into(), samples: samples.into(), channels: 1, rate: rate as u32 }
    }

    /// A sine inside a band should read near the top; outside it, near the bottom.
    #[test]
    fn band_level_tracks_a_sine() {
        let file = sine_file(80.0);
        let mut analyzer = Analyzer::new();
        analyzer.analyze(&file.window_at(0.5), file.rate as f32, 60.0);
        let bass = analyzer.band_level(&BAND_PRESETS[0].1);
        let high = analyzer.band_level(&BAND_PRESETS[3].1);
        assert!(bass > 0.7, "bass {bass}");
        assert!(high < 0.2, "high {high}");
        assert_eq!(analyzer.texture_bytes(512).len(), 1024);
    }

    #[test]
    fn window_at_pads_before_start() {
        let file = sine_file(80.0);
        let w = file.window_at(0.0);
        assert_eq!(w.len(), FFT_SIZE);
        assert!(w.iter().all(|s| *s == 0.0));
    }

    /// Smoothing should take the same wall-clock time to decay at 30 and 60 fps.
    #[test]
    fn follow_is_frame_rate_independent() {
        let band = BAND_PRESETS[0].1;
        let decay = |fps: f32| {
            let mut level = 1.0;
            for _ in 0..(fps as usize / 2) {
                follow(&mut level, 0.0, &band, fps);
            }
            level
        };
        assert!((decay(30.0) - decay(60.0)).abs() < 1e-3);
    }
}

#[cfg(test)]
mod device_tests {
    use super::*;

    /// Plays a quiet 80 Hz tone through the real output device and checks the analysis tap
    /// sees it. Needs an audio device: `cargo test audio_engine_plays -- --ignored`.
    #[test]
    #[ignore]
    fn audio_engine_plays_through_the_device() {
        let rate = 48_000;
        let samples: Vec<f32> = (0..rate * 2)
            .map(|i| (std::f32::consts::TAU * 80.0 * i as f32 / rate as f32).sin() * 0.05)
            .collect();
        let file = FileAudio { path: "t.wav".into(), name: "t".into(), samples: samples.into(), channels: 1, rate: rate as u32 };
        let mut a = AudioEngine::new(Default::default());
        let e = a.engine.as_ref().expect("audio engine started");
        println!("device {} @ {} Hz, latency {:?}", e.device_name, e.sample_rate, e.latency);
        a.play_file(file).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(400));
        a.analyze(60.0);
        let bass = a.analyzer.band_level(&BAND_PRESETS[0].1);
        let high = a.analyzer.band_level(&BAND_PRESETS[3].1);
        let (playing, _, pos, _) = a.transport().unwrap();
        println!("bass {bass:.2} high {high:.2} pos {pos:.2}s");
        assert!(playing && pos > 0.2);
        assert!(bass > 0.3 && high < 0.2);
        a.stop();
    }
}

#[cfg(test)]
mod exclusive_tests {
    use super::*;

    /// Exclusive mode opens, plays and reports low latency. Hardware-dependent:
    /// `cargo test exclusive_mode -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn exclusive_mode_plays_with_low_latency() {
        let rate = 48_000;
        let samples: Vec<f32> = (0..rate)
            .map(|i| (std::f32::consts::TAU * 80.0 * i as f32 / rate as f32).sin() * 0.05)
            .collect();
        let file = FileAudio { path: "t.wav".into(), name: "t".into(), samples: samples.into(), channels: 1, rate: rate as u32 };
        let settings = crate::settings::Settings { exclusive: true, ..Default::default() };
        let mut a = AudioEngine::new(settings);
        let e = a.engine.as_ref().expect("engine");
        println!("exclusive={} {} @ {} Hz, latency {:?}, error {:?}", e.exclusive, e.device_name, e.sample_rate, e.latency, a.engine_error);
        assert!(e.exclusive, "{:?}", a.engine_error);
        a.play_file(file).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(400));
        a.analyze(60.0);
        let bass = a.analyzer.band_level(&BAND_PRESETS[0].1);
        println!("bass {bass:.2}");
        assert!(bass > 0.3);
        assert!(a.engine.as_ref().unwrap().latency < std::time::Duration::from_millis(20));
    }
}
