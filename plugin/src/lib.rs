//! Feedback Bridge: a plugin that sends its track's audio, MIDI and the host's transport to
//! the Feedback app through shared memory (see the `feedback-bridge` crate), so the app's
//! visuals can follow a song made in Live.
//!
//! Two plugins come out of one library:
//! - **Feedback Bridge**, an audio effect. It passes audio through untouched and sends a copy.
//! - **Feedback Bridge MIDI**, an instrument that makes no sound, for MIDI tracks (Live
//!   doesn't give MIDI to audio effects). It sends the notes and controllers it receives.
//!
//! The audio thread only writes to the shared memory; a small thread of the plugin's own keeps
//! the slot alive and carries names between the app and the host's project.

// nih-plug's export macros end in a semicolon the compiler warns about.
#![allow(semicolon_in_expressions_from_non_local_macros)]

use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use feedback_bridge as bridge;
use nih_plug::midi::MidiResult;
use nih_plug::prelude::*;
use parking_lot::RwLock;

/// What differs between the two plugins.
pub trait Kind: 'static + Send + Sync {
    const NAME: &'static str;
    const CLAP_ID: &'static str;
    const DESCRIPTION: &'static str;
    const VST3_CLASS_ID: [u8; 16];
    const LAYOUTS: &'static [AudioIOLayout];
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory];
    const CLAP_FEATURES: &'static [ClapFeature];
}

pub struct AudioKind;
pub struct MidiKind;

impl Kind for AudioKind {
    const NAME: &'static str = "Feedback Bridge";
    const CLAP_ID: &'static str = "org.feedback.bridge";
    const DESCRIPTION: &'static str = "Sends the track's audio, MIDI and the transport to the Feedback app";
    const VST3_CLASS_ID: [u8; 16] = *b"FeedbackBridgeFx";
    const LAYOUTS: &'static [AudioIOLayout] = &[
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(2),
            main_output_channels: NonZeroU32::new(2),
            aux_input_ports: &[],
            aux_output_ports: &[],
            names: PortNames::const_default(),
        },
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(1),
            main_output_channels: NonZeroU32::new(1),
            ..AudioIOLayout::const_default()
        },
    ];
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[Vst3SubCategory::Fx, Vst3SubCategory::Analyzer];
    const CLAP_FEATURES: &'static [ClapFeature] =
        &[ClapFeature::AudioEffect, ClapFeature::Analyzer, ClapFeature::Stereo, ClapFeature::Mono];
}

impl Kind for MidiKind {
    const NAME: &'static str = "Feedback Bridge MIDI";
    const CLAP_ID: &'static str = "org.feedback.bridge-midi";
    const DESCRIPTION: &'static str = "Sends the track's MIDI and the transport to the Feedback app (silent)";
    const VST3_CLASS_ID: [u8; 16] = *b"FeedbackBridgeMi";
    const LAYOUTS: &'static [AudioIOLayout] = &[AudioIOLayout {
        main_input_channels: None,
        main_output_channels: NonZeroU32::new(2),
        aux_input_ports: &[],
        aux_output_ports: &[],
        names: PortNames::const_default(),
    }];
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[Vst3SubCategory::Instrument, Vst3SubCategory::Tools];
    const CLAP_FEATURES: &'static [ClapFeature] = &[ClapFeature::Instrument, ClapFeature::Utility, ClapFeature::Stereo];
}

/// Nothing to automate yet; just what's saved with the host's project.
#[derive(Params, Default)]
pub struct BridgeParams {
    /// Stays the same across saves and reloads, so the app remembers what follows this track.
    #[persist = "instance"]
    pub instance: AtomicU64,
    /// The name given in the app.
    #[persist = "name"]
    pub name: RwLock<String>,
}

/// The plugin's own thread: heartbeat, instance id and name.
struct Keeper {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Keeper {
    fn spawn(handle: bridge::SlotHandle, params: Arc<BridgeParams>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = std::thread::Builder::new()
            .name("feedback-bridge".into())
            .spawn(move || {
                let mut seen = 0;
                // A rename left over from before this plugin claimed the slot isn't for it.
                let _ = handle.rename_request(&mut seen);
                while !stopped.load(Ordering::Acquire) {
                    handle.heartbeat();
                    let mut id = params.instance.load(Ordering::Acquire);
                    if id == 0 || handle.duplicate() {
                        id = bridge::new_instance_id();
                        params.instance.store(id, Ordering::Release);
                    }
                    handle.set_instance(id);
                    if let Some(name) = handle.rename_request(&mut seen) {
                        *params.name.write() = name;
                    }
                    handle.set_name(&params.name.read());
                    std::thread::sleep(Duration::from_millis(100));
                }
            })
            .ok();
        Self { stop, thread }
    }
}

impl Drop for Keeper {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub struct Bridge<K: Kind> {
    params: Arc<BridgeParams>,
    // The keeper goes before the writer releases the slot (fields drop in order).
    keeper: Option<Keeper>,
    writer: Option<bridge::Writer>,
    _kind: std::marker::PhantomData<K>,
}

impl<K: Kind> Default for Bridge<K> {
    fn default() -> Self {
        Self { params: Arc::new(BridgeParams::default()), keeper: None, writer: None, _kind: std::marker::PhantomData }
    }
}

impl<K: Kind> Plugin for Bridge<K> {
    const NAME: &'static str = K::NAME;
    const VENDOR: &'static str = "Feedback";
    const URL: &'static str = "https://github.com/";
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");
    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = K::LAYOUTS;
    const MIDI_INPUT: MidiConfig = MidiConfig::MidiCCs;
    const SAMPLE_ACCURATE_AUTOMATION: bool = false;

    type SysExMessage = ();
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    fn initialize(
        &mut self,
        _layout: &AudioIOLayout,
        config: &BufferConfig,
        _context: &mut impl InitContext<Self>,
    ) -> bool {
        let rate = config.sample_rate.round() as u32;
        if self.writer.is_none() {
            // Without the bridge (out of slots, say) the plugin still passes audio through.
            match bridge::Shared::open() {
                Ok(shared) => {
                    let mut id = self.params.instance.load(Ordering::Acquire);
                    if id == 0 {
                        id = bridge::new_instance_id();
                        self.params.instance.store(id, Ordering::Release);
                    }
                    self.writer = bridge::Writer::claim(shared, id, rate);
                    if self.writer.is_none() {
                        nih_log!("Feedback Bridge: all {} slots are taken", bridge::SLOTS);
                    }
                }
                Err(e) => nih_log!("Feedback Bridge: can't open the shared memory: {e}"),
            }
            if let Some(w) = &self.writer {
                self.keeper = Some(Keeper::spawn(w.handle(), self.params.clone()));
            }
        }
        if let Some(w) = &self.writer {
            w.handle().set_sample_rate(rate);
        }
        true
    }

    fn process(
        &mut self,
        buffer: &mut Buffer,
        _aux: &mut AuxiliaryBuffers,
        context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        let Some(w) = &mut self.writer else {
            while context.next_event().is_some() {}
            return ProcessStatus::Normal;
        };
        while let Some(event) = context.next_event() {
            if let Some(MidiResult::Basic(msg)) = event.as_midi() {
                w.midi(msg);
            }
        }
        if K::LAYOUTS[0].main_input_channels.is_none() {
            // The MIDI version is an instrument that makes no sound.
            for ch in buffer.as_slice() {
                ch.fill(0.0);
            }
        }
        let t = context.transport();
        let transport = bridge::Transport {
            playing: t.playing,
            recording: t.recording,
            tempo: t.tempo,
            beat: t.pos_beats(),
            samples: t.pos_samples(),
            sig: t.time_sig_numerator.zip(t.time_sig_denominator).map(|(n, d)| (n as u16, d as u16)),
        };
        let frames = buffer.samples();
        w.set_active(true);
        match buffer.as_slice_immutable() {
            [] => w.block(&transport, frames, &[], &[]),
            [mono] => w.block(&transport, frames, mono, mono),
            [left, right, ..] => w.block(&transport, frames, left, right),
        }
        ProcessStatus::Normal
    }

    fn deactivate(&mut self) {
        if let Some(w) = &self.writer {
            w.handle().set_active(false);
        }
    }
}

impl<K: Kind> ClapPlugin for Bridge<K> {
    const CLAP_ID: &'static str = K::CLAP_ID;
    const CLAP_DESCRIPTION: Option<&'static str> = Some(K::DESCRIPTION);
    const CLAP_MANUAL_URL: Option<&'static str> = None;
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = K::CLAP_FEATURES;
}

impl<K: Kind> Vst3Plugin for Bridge<K> {
    const VST3_CLASS_ID: [u8; 16] = K::VST3_CLASS_ID;
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = K::VST3_SUBCATEGORIES;
}

pub type AudioBridge = Bridge<AudioKind>;
pub type MidiBridge = Bridge<MidiKind>;

nih_export_clap!(AudioBridge, MidiBridge);
nih_export_vst3!(AudioBridge, MidiBridge);
