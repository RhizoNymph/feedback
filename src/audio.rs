//! Audio input for audio-reactive uniforms: a decoded file played through the default output,
//! or the default microphone. Whatever is heard/captured is mirrored (as mono) into a ring
//! buffer that the UI thread analyses once per frame.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use realfft::{RealFftPlanner, RealToComplex};

/// Analysis window. At 48 kHz that's ~43 ms and 23 Hz per bin.
pub const FFT_SIZE: usize = 2048;
const BINS: usize = FFT_SIZE / 2;
/// Spectrum display/texture range in dB (full-scale sine = 0 dB).
const DB_FLOOR: f32 = -80.0;
const DB_CEIL: f32 = -10.0;
/// Like WebAudio's `smoothingTimeConstant`, for the spectrum texture and display.
const SPECTRUM_SMOOTHING: f32 = 0.75;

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

struct Track {
    /// Interleaved samples.
    samples: Vec<f32>,
    channels: usize,
    rate: u32,
    /// Playback position in source frames (fractional for resampling).
    pos: f64,
    playing: bool,
    looping: bool,
}

impl Track {
    fn frames(&self) -> usize {
        self.samples.len() / self.channels.max(1)
    }
}

struct Ring {
    samples: VecDeque<f32>,
    rate: u32,
}

impl Ring {
    fn push(&mut self, s: f32) {
        if self.samples.len() == FFT_SIZE {
            self.samples.pop_front();
        }
        self.samples.push_back(s);
    }
}

#[derive(Clone, PartialEq)]
pub enum Source {
    None,
    Mic(String),
    File(String),
}

pub struct AudioEngine {
    ring: Arc<Mutex<Ring>>,
    track: Arc<Mutex<Option<Track>>>,
    stream: Option<cpal::Stream>,
    pub source: Source,
    fft: Arc<dyn RealToComplex<f32>>,
    window: Vec<f32>,
    window_sum: f32,
    /// Smoothed, dB-normalised (0..1) spectrum over all bins.
    spectrum: Vec<f32>,
    /// Raw linear magnitudes of the latest frame, for band levels.
    magnitudes: Vec<f32>,
    waveform: Vec<f32>,
}

impl AudioEngine {
    pub fn new() -> Self {
        let window: Vec<f32> = (0..FFT_SIZE)
            .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / FFT_SIZE as f32).cos())
            .collect();
        Self {
            ring: Arc::new(Mutex::new(Ring { samples: VecDeque::with_capacity(FFT_SIZE), rate: 48_000 })),
            track: Arc::new(Mutex::new(None)),
            stream: None,
            source: Source::None,
            fft: RealFftPlanner::<f32>::new().plan_fft_forward(FFT_SIZE),
            window_sum: window.iter().sum(),
            window,
            spectrum: vec![0.0; BINS],
            magnitudes: vec![0.0; BINS],
            waveform: vec![0.0; FFT_SIZE],
        }
    }

    pub fn stop(&mut self) {
        self.stream = None;
        *self.track.lock().unwrap() = None;
        self.ring.lock().unwrap().samples.clear();
        self.source = Source::None;
    }

    pub fn start_mic(&mut self) -> Result<()> {
        self.stop();
        let device = cpal::default_host()
            .default_input_device()
            .ok_or_else(|| anyhow!("no microphone found"))?;
        let name = device
            .description()
            .map(|d| d.to_string())
            .unwrap_or_else(|_| "microphone".into());
        let config = device.default_input_config()?;
        let channels = config.channels() as usize;
        self.ring.lock().unwrap().rate = config.sample_rate();
        let ring = self.ring.clone();
        let err = |e| eprintln!("audio input error: {e}");
        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => device.build_input_stream(
                config.config(),
                move |data: &[f32], _: &_| push_mono(&ring, data.iter().copied(), channels),
                err,
                None,
            )?,
            cpal::SampleFormat::I16 => device.build_input_stream(
                config.config(),
                move |data: &[i16], _: &_| {
                    push_mono(&ring, data.iter().map(|s| *s as f32 / 32768.0), channels)
                },
                err,
                None,
            )?,
            format => return Err(anyhow!("unsupported microphone sample format {format}")),
        };
        stream.play()?;
        self.stream = Some(stream);
        self.source = Source::Mic(name);
        Ok(())
    }

    /// Decodes the whole file up front (call off the UI thread), then starts playback.
    pub fn decode(path: &Path) -> Result<DecodedFile> {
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
        Ok(DecodedFile {
            name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            samples,
            rate,
            channels,
        })
    }

    pub fn play_file(&mut self, file: DecodedFile) -> Result<()> {
        self.stop();
        let device = cpal::default_host()
            .default_output_device()
            .ok_or_else(|| anyhow!("no audio output device"))?;
        let config = device.default_output_config()?;
        if config.sample_format() != cpal::SampleFormat::F32 {
            return Err(anyhow!("unsupported output sample format {}", config.sample_format()));
        }
        let out_channels = config.channels() as usize;
        let out_rate = config.sample_rate();
        self.ring.lock().unwrap().rate = out_rate;
        *self.track.lock().unwrap() = Some(Track {
            samples: file.samples,
            channels: file.channels,
            rate: file.rate,
            pos: 0.0,
            playing: true,
            looping: true,
        });

        let (track, ring) = (self.track.clone(), self.ring.clone());
        let stream = device.build_output_stream(
            config.config(),
            move |out: &mut [f32], _: &_| render_output(&track, &ring, out, out_channels, out_rate),
            |e| eprintln!("audio output error: {e}"),
            None,
        )?;
        stream.play()?;
        self.stream = Some(stream);
        self.source = Source::File(file.name);
        Ok(())
    }

    /// (playing, looping, position seconds, duration seconds) of the loaded file.
    pub fn transport(&self) -> Option<(bool, bool, f32, f32)> {
        let track = self.track.lock().unwrap();
        track.as_ref().map(|t| {
            (t.playing, t.looping, (t.pos / t.rate as f64) as f32, t.frames() as f32 / t.rate as f32)
        })
    }

    pub fn set_playing(&self, playing: bool) {
        if let Some(t) = self.track.lock().unwrap().as_mut() {
            if playing && t.pos as usize >= t.frames() {
                t.pos = 0.0;
            }
            t.playing = playing;
        }
    }

    pub fn set_looping(&self, looping: bool) {
        if let Some(t) = self.track.lock().unwrap().as_mut() {
            t.looping = looping;
        }
    }

    pub fn seek(&self, fraction: f32) {
        if let Some(t) = self.track.lock().unwrap().as_mut() {
            t.pos = (fraction.clamp(0.0, 1.0) as f64 * t.frames() as f64).floor();
        }
    }

    /// Runs the FFT over the latest window. Call once per frame.
    pub fn analyze(&mut self) {
        let (mut input, rate) = {
            let ring = self.ring.lock().unwrap();
            let mut v: Vec<f32> = vec![0.0; FFT_SIZE - ring.samples.len()];
            v.extend(ring.samples.iter().copied());
            (v, ring.rate)
        };
        let _ = rate;
        self.waveform.copy_from_slice(&input);
        for (s, w) in input.iter_mut().zip(&self.window) {
            *s *= w;
        }
        let mut output = self.fft.make_output_vec();
        if self.fft.process(&mut input, &mut output).is_err() {
            return;
        }
        let norm = 2.0 / self.window_sum;
        for i in 0..BINS {
            let mag = output[i].norm() * norm;
            self.magnitudes[i] = mag;
            let db = 20.0 * mag.max(1e-9).log10();
            let level = ((db - DB_FLOOR) / (DB_CEIL - DB_FLOOR)).clamp(0.0, 1.0);
            self.spectrum[i] = self.spectrum[i] * SPECTRUM_SMOOTHING + level * (1.0 - SPECTRUM_SMOOTHING);
        }
    }

    pub fn sample_rate(&self) -> f32 {
        self.ring.lock().unwrap().rate as f32
    }

    pub fn active(&self) -> bool {
        self.source != Source::None
    }

    /// Instantaneous 0..1 level of a band (before gain and smoothing).
    pub fn band_level(&self, band: &Band) -> f32 {
        let hz_per_bin = self.sample_rate() / FFT_SIZE as f32;
        let lo = ((band.low_hz / hz_per_bin).floor() as usize).clamp(1, BINS - 1);
        let hi = ((band.high_hz / hz_per_bin).ceil() as usize).clamp(lo + 1, BINS);
        let power: f32 = self.magnitudes[lo..hi].iter().map(|m| m * m).sum();
        let db = 10.0 * power.max(1e-12).log10();
        // Band energy sits a bit higher than single bins, so use a slightly higher window.
        ((db - (DB_FLOOR + 10.0)) / (DB_CEIL - DB_FLOOR)).clamp(0.0, 1.0)
    }

    /// Smoothed spectrum (0..1) sampled at `hz`.
    pub fn spectrum_at(&self, hz: f32) -> f32 {
        let bin = hz / (self.sample_rate() / FFT_SIZE as f32);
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

pub struct DecodedFile {
    name: String,
    samples: Vec<f32>,
    rate: u32,
    channels: usize,
}

fn push_mono(ring: &Mutex<Ring>, samples: impl Iterator<Item = f32>, channels: usize) {
    let mut ring = ring.lock().unwrap();
    let mut acc = 0.0;
    for (i, s) in samples.enumerate() {
        acc += s;
        if (i + 1) % channels == 0 {
            ring.push(acc / channels as f32);
            acc = 0.0;
        }
    }
}

/// Output callback: linear-resampled playback, mirrored into the analysis ring.
fn render_output(
    track: &Mutex<Option<Track>>,
    ring: &Mutex<Ring>,
    out: &mut [f32],
    out_channels: usize,
    out_rate: u32,
) {
    let mut guard = track.lock().unwrap();
    let mut ring = ring.lock().unwrap();
    let Some(t) = guard.as_mut().filter(|t| t.playing) else {
        out.fill(0.0);
        for _ in 0..out.len() / out_channels {
            ring.push(0.0);
        }
        return;
    };
    let step = t.rate as f64 / out_rate as f64;
    let frames = t.frames();
    for frame in out.chunks_mut(out_channels) {
        let i = t.pos as usize;
        if i + 1 >= frames {
            if t.looping {
                t.pos = 0.0;
            } else {
                t.playing = false;
                frame.fill(0.0);
                ring.push(0.0);
                continue;
            }
        }
        let i = t.pos as usize;
        let frac = (t.pos - i as f64) as f32;
        let mut mono = 0.0;
        for (c, out) in frame.iter_mut().enumerate() {
            let src = c % t.channels;
            let a = t.samples[i * t.channels + src];
            let b = t.samples[(i + 1) * t.channels + src];
            *out = a + (b - a) * frac;
        }
        for c in 0..t.channels {
            let a = t.samples[i * t.channels + c];
            let b = t.samples[(i + 1) * t.channels + c];
            mono += a + (b - a) * frac;
        }
        ring.push(mono / t.channels as f32);
        t.pos += step;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A full-scale sine inside a band should read near the top; outside it, near the bottom.
    #[test]
    fn band_level_tracks_a_sine() {
        let mut engine = AudioEngine::new();
        {
            let mut ring = engine.ring.lock().unwrap();
            ring.rate = 48_000;
            for i in 0..FFT_SIZE {
                ring.push((std::f32::consts::TAU * 80.0 * i as f32 / 48_000.0).sin() * 0.5);
            }
        }
        engine.analyze();
        let bass = engine.band_level(&BAND_PRESETS[0].1);
        let high = engine.band_level(&BAND_PRESETS[3].1);
        assert!(bass > 0.7, "bass {bass}");
        assert!(high < 0.2, "high {high}");
        assert_eq!(engine.texture_bytes(512).len(), 1024);
    }
}
