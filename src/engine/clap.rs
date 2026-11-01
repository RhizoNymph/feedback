//! CLAP plugins as engine nodes (via clack-host).
//!
//! CLAP splits a plugin cleanly by thread: the instance stays on the UI thread (parameters,
//! state, GUI), and its audio processor is moved to the audio thread inside a `ClapProcessor`.
//! When the node goes away, the audio thread stops processing (`Processor::stop`), the
//! processor is dropped on the UI thread with the garbage, and the instance is then
//! deactivated and dropped there too.

use std::ffi::CString;

use clack_extensions::gui::{GuiApiType, GuiConfiguration, PluginGui};
use clack_extensions::params::{ParamInfoBuffer, PluginParams};
use clack_extensions::state::PluginState;
use clack_host::events::event_types::{MidiEvent, NoteOffEvent, NoteOnEvent, ParamValueEvent};
use clack_host::events::Match;
use clack_host::prelude::*;

use super::{Ctx, MAX_BLOCK, Processor};

pub struct ClapShared;

impl SharedHandler<'_> for ClapShared {
    fn request_restart(&self) {}
    fn request_process(&self) {}
    fn request_callback(&self) {}
}

pub struct ClapHost;

impl HostHandlers for ClapHost {
    type Shared<'a> = ClapShared;
    type MainThread<'a> = ();
    type AudioProcessor<'a> = ();
}

/// A parameter as the plugin describes it (CLAP values are plain, not normalised).
#[derive(Clone, Debug)]
pub struct ClapParam {
    pub id: u32,
    pub name: String,
    pub min: f64,
    pub max: f64,
    pub default: f64,
}

/// The UI-thread half of a loaded plugin.
pub struct LoadedClap {
    pub instance: PluginInstance<ClapHost>,
    pub name: String,
    pub params: Vec<ClapParam>,
    gui_open: bool,
    // Keeps the library loaded for as long as the instance lives.
    _entry: PluginEntry,
}

/// Lists the plugins (id, name, is instrument) in a `.clap` file.
pub fn describe(path: &std::path::Path) -> anyhow::Result<Vec<(String, String, bool)>> {
    // SAFETY: loading a plugin library runs its code; the user chose this file.
    let entry = unsafe { PluginEntry::load(path) }.map_err(|e| anyhow::anyhow!("{e}"))?;
    let factory = entry.get_plugin_factory().ok_or_else(|| anyhow::anyhow!("no plugin factory"))?;
    Ok(factory
        .plugin_descriptors()
        .filter_map(|d| {
            let id = d.id()?.to_string_lossy().into_owned();
            let name = d.name().map_or(id.clone(), |n| n.to_string_lossy().into_owned());
            let instrument = d.features().any(|f| f.to_bytes() == b"instrument" || f.to_bytes() == b"synthesizer");
            Some((id, name, instrument))
        })
        .collect())
}

/// Loads a `.clap` file and instantiates `plugin_id` (or the first plugin).
pub fn load(path: &std::path::Path, plugin_id: Option<&str>, sample_rate: f32) -> anyhow::Result<(LoadedClap, ClapProcessor)> {
    // SAFETY: as above.
    let entry = unsafe { PluginEntry::load(path) }.map_err(|e| anyhow::anyhow!("{e}"))?;
    instantiate(entry, plugin_id, sample_rate)
}

/// Instantiates and activates a plugin from an already-loaded entry.
pub fn instantiate(entry: PluginEntry, plugin_id: Option<&str>, sample_rate: f32) -> anyhow::Result<(LoadedClap, ClapProcessor)> {
    let factory = entry.get_plugin_factory().ok_or_else(|| anyhow::anyhow!("no plugin factory"))?;
    let descriptor = factory
        .plugin_descriptors()
        .find(|d| plugin_id.is_none_or(|id| d.id().is_some_and(|x| x.to_bytes() == id.as_bytes())))
        .ok_or_else(|| anyhow::anyhow!("plugin not found in this file"))?;
    let id: CString = descriptor.id().ok_or_else(|| anyhow::anyhow!("plugin has no id"))?.to_owned();
    let name = descriptor.name().map_or_else(|| id.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned());
    let host = HostInfo::new("feedback", "feedback", "https://github.com/", env!("CARGO_PKG_VERSION"))
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let mut instance = PluginInstance::<ClapHost>::new(|_| ClapShared, |_| (), &entry, &id, &host)
        .map_err(|e| anyhow::anyhow!("couldn't create {name}: {e}"))?;

    let mut params = Vec::new();
    {
        let handle = instance.plugin_handle();
        if let Some(ext) = handle.get_extension::<PluginParams>() {
            let mut buffer = ParamInfoBuffer::new();
            for i in 0..ext.count(&handle) {
                if let Some(info) = ext.get_info(&handle, i, &mut buffer) {
                    params.push(ClapParam {
                        id: info.id.get(),
                        name: String::from_utf8_lossy(info.name).trim_end_matches('\0').to_string(),
                        min: info.min_value,
                        max: info.max_value,
                        default: info.default_value,
                    });
                }
            }
        }
    }

    let config = PluginAudioConfiguration { sample_rate: sample_rate as f64, min_frames_count: 1, max_frames_count: MAX_BLOCK as u32 };
    let processor = instance
        .activate(|_, _| (), config)
        .map_err(|e| anyhow::anyhow!("couldn't activate {name}: {e}"))?;
    let ranges = params.iter().map(|p| (p.id, p.min, p.max)).collect();
    let block = || vec![0.0f32; MAX_BLOCK];
    Ok((
        LoadedClap { instance, name, params, gui_open: false, _entry: entry },
        ClapProcessor {
            processor: Some(processor.into()),
            events: EventBuffer::with_capacity(1024),
            out_events: EventBuffer::with_capacity(1024),
            inputs: AudioPorts::with_capacity(2, 1),
            outputs: AudioPorts::with_capacity(2, 1),
            in_buf: [block(), block()],
            out_buf: [block(), block()],
            ranges,
            steady: 0,
        },
    ))
}

impl LoadedClap {
    /// Saves the plugin's state.
    pub fn save_state(&mut self) -> anyhow::Result<Vec<u8>> {
        let mut handle = self.instance.plugin_handle();
        let ext = handle.get_extension::<PluginState>().ok_or_else(|| anyhow::anyhow!("plugin has no state"))?;
        let mut out = Vec::new();
        ext.save(&mut handle, &mut out).map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(out)
    }

    pub fn load_state(&mut self, bytes: &[u8]) -> anyhow::Result<()> {
        let mut handle = self.instance.plugin_handle();
        let ext = handle.get_extension::<PluginState>().ok_or_else(|| anyhow::anyhow!("plugin has no state"))?;
        ext.load(&mut handle, &mut std::io::Cursor::new(bytes)).map_err(|e| anyhow::anyhow!("{e}"))
    }

    /// Opens the plugin's own window (floating: the plugin owns the window). Toggles.
    pub fn toggle_gui(&mut self) -> anyhow::Result<()> {
        let mut handle = self.instance.plugin_handle();
        let gui = handle.get_extension::<PluginGui>().ok_or_else(|| anyhow::anyhow!("plugin has no GUI"))?;
        if self.gui_open {
            gui.destroy(&mut handle);
            self.gui_open = false;
            return Ok(());
        }
        let config = GuiConfiguration { api_type: GuiApiType::default_for_current_platform().unwrap_or(GuiApiType::WIN32), is_floating: true };
        if !gui.is_api_supported(&mut handle, config) {
            anyhow::bail!("this plugin only offers an embedded editor, which isn't supported yet (FU-12)");
        }
        gui.create(&mut handle, config).map_err(|e| anyhow::anyhow!("{e}"))?;
        if let Ok(title) = CString::new(self.name.clone()) {
            gui.suggest_title(&mut handle, &title);
        }
        gui.show(&mut handle).map_err(|e| anyhow::anyhow!("{e}"))?;
        self.gui_open = true;
        Ok(())
    }

    /// Deactivates once the audio processor has been stopped and dropped.
    pub fn try_shutdown(&mut self) -> bool {
        if self.gui_open {
            let mut handle = self.instance.plugin_handle();
            if let Some(gui) = handle.get_extension::<PluginGui>() {
                gui.destroy(&mut handle);
            }
            self.gui_open = false;
        }
        !self.instance.is_active() || self.instance.try_deactivate().is_ok()
    }
}

/// The audio-thread half.
pub struct ClapProcessor {
    processor: Option<PluginAudioProcessor<ClapHost>>,
    events: EventBuffer,
    out_events: EventBuffer,
    inputs: AudioPorts,
    outputs: AudioPorts,
    in_buf: [Vec<f32>; 2],
    out_buf: [Vec<f32>; 2],
    /// (param id, min, max), to turn normalised values into plain ones.
    ranges: Vec<(u32, f64, f64)>,
    steady: u64,
}

// The processor half is designed to move to the audio thread.
unsafe impl Send for ClapProcessor {}

impl Processor for ClapProcessor {
    fn set_param(&mut self, index: u32, value: f32) {
        let Some(&(id, min, max)) = self.ranges.iter().find(|r| r.0 == index) else { return };
        let plain = min + (max - min) * value.clamp(0.0, 1.0) as f64;
        self.events.push(&ParamValueEvent::new(0, ClapId::new(id), Pckn::match_all(), plain));
    }

    fn midi(&mut self, msg: [u8; 3], offset: usize) {
        let t = offset as u32;
        let ch = (msg[0] & 0x0f) as u16;
        match (msg[0] & 0xf0, msg[2]) {
            (0x90, v) if v > 0 => {
                self.events.push(&NoteOnEvent::new(t, Pckn::new(0u16, ch, msg[1] as u16, Match::All), v as f64 / 127.0))
            }
            (0x80, v) | (0x90, v) => {
                self.events.push(&NoteOffEvent::new(t, Pckn::new(0u16, ch, msg[1] as u16, Match::All), v as f64 / 127.0))
            }
            _ => self.events.push(&MidiEvent::new(t, 0, msg)),
        }
    }

    fn stop(&mut self) {
        if let Some(p) = &mut self.processor {
            let _ = p.stop_processing();
        }
        // Dropped later on the UI thread, with the rest of this processor.
    }

    fn process(&mut self, ctx: &Ctx, input: [&[f32]; 2], out: [&mut [f32]; 2]) {
        let n = ctx.frames.min(MAX_BLOCK);
        let Some(processor) = &mut self.processor else { return };
        let Ok(started) = processor.ensure_processing_started() else { return };
        for c in 0..2 {
            for (i, s) in self.in_buf[c][..n].iter_mut().enumerate() {
                *s = input[c].get(i).copied().unwrap_or(0.0);
            }
            self.out_buf[c][..n].fill(0.0);
        }
        let [in_l, in_r] = &mut self.in_buf;
        let input_audio = self.inputs.with_input_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_input_only([InputChannel::variable(&mut in_l[..n]), InputChannel::variable(&mut in_r[..n])]),
        }]);
        let [out_l, out_r] = &mut self.out_buf;
        let mut output_audio = self.outputs.with_output_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_output_only([&mut out_l[..n], &mut out_r[..n]].into_iter()),
        }]);
        let input_events = InputEvents::from_buffer(&self.events);
        let mut output_events = OutputEvents::from_buffer(&mut self.out_events);
        let _ = started.process(&input_audio, &mut output_audio, &input_events, &mut output_events, Some(self.steady), None);
        self.steady += n as u64;
        self.events.clear();
        self.out_events.clear();
        let [l, r] = out;
        l[..n].copy_from_slice(&self.out_buf[0][..n]);
        r[..n].copy_from_slice(&self.out_buf[1][..n]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clack_plugin::prelude::*;

    /// A tiny CLAP instrument for testing the host in-process: outputs `gain` (param 0)
    /// while a note is held.
    struct TestSynth;
    struct TestMain;
    struct TestProc {
        on: bool,
        gain: f32,
    }

    impl clack_plugin::plugin::PluginMainThread<'_, ()> for TestMain {}

    impl clack_plugin::plugin::Plugin for TestSynth {
        type AudioProcessor<'a> = TestProc;
        type Shared<'a> = ();
        type MainThread<'a> = TestMain;
    }

    impl DefaultPluginFactory for TestSynth {
        fn get_descriptor() -> clack_plugin::plugin::PluginDescriptor {
            use clack_plugin::plugin::features::*;
            clack_plugin::plugin::PluginDescriptor::new("feedback.test-synth", "Test Synth").with_features([INSTRUMENT, SYNTHESIZER])
        }
        fn new_shared(_: HostSharedHandle<'_>) -> Result<(), PluginError> {
            Ok(())
        }
        fn new_main_thread<'a>(_: HostMainThreadHandle<'a>, _: &'a ()) -> Result<TestMain, PluginError> {
            Ok(TestMain)
        }
    }

    impl<'a> clack_plugin::plugin::PluginAudioProcessor<'a, (), TestMain> for TestProc {
        fn activate(
            _: HostAudioProcessorHandle<'a>,
            _: &TestMain,
            _: &'a (),
            _: clack_plugin::prelude::PluginAudioConfiguration,
        ) -> Result<Self, PluginError> {
            Ok(TestProc { on: false, gain: 0.25 })
        }

        fn process(&mut self, _: Process, mut audio: Audio, events: Events) -> Result<ProcessStatus, PluginError> {
            use clack_plugin::events::spaces::CoreEventSpace;
            for e in events.input {
                match e.as_core_event() {
                    Some(CoreEventSpace::NoteOn(_)) => self.on = true,
                    Some(CoreEventSpace::NoteOff(_)) => self.on = false,
                    Some(CoreEventSpace::ParamValue(p)) => self.gain = p.value() as f32,
                    _ => {}
                }
            }
            let level = if self.on { self.gain } else { 0.0 };
            for mut pair in &mut audio {
                let Some(channels) = pair.channels()?.into_f32() else { continue };
                for ch in channels {
                    match ch {
                        ChannelPair::OutputOnly(b) | ChannelPair::InPlace(b) | ChannelPair::InputOutput(_, b) => b.fill(level),
                        ChannelPair::InputOnly(_) => {}
                    }
                }
            }
            Ok(ProcessStatus::Continue)
        }
    }

    #[test]
    fn hosts_a_clap_instrument() {
        let entry = PluginEntry::load_from_clack::<SinglePluginEntry<TestSynth>>(c"test.clap").unwrap();
        let (mut loaded, mut proc) = instantiate(entry, None, 48_000.0).unwrap();
        assert_eq!(loaded.name, "Test Synth");
        // No params extension in the test plugin; give the processor a range for param 0.
        proc.ranges.push((0, 0.0, 2.0));
        let ctx = Ctx { sample_rate: 48_000.0, frames: 64, ..Default::default() };
        let (mut l, mut r) = (vec![0.0; 64], vec![0.0; 64]);
        let run = |proc: &mut ClapProcessor, l: &mut Vec<f32>, r: &mut Vec<f32>| {
            proc.process(&ctx, [&[], &[]], [l.as_mut_slice(), r.as_mut_slice()]);
        };
        run(&mut proc, &mut l, &mut r);
        assert!(l.iter().all(|s| *s == 0.0));
        proc.midi([0x90, 60, 100], 0);
        run(&mut proc, &mut l, &mut r);
        assert!((l[10] - 0.25).abs() < 1e-6, "{}", l[10]);
        // A bound parameter at 0.5 of a 0..2 range is a plain value of 1.0.
        proc.set_param(0, 0.5);
        run(&mut proc, &mut l, &mut r);
        assert!((r[10] - 1.0).abs() < 1e-6, "{}", r[10]);
        proc.midi([0x80, 60, 0], 0);
        run(&mut proc, &mut l, &mut r);
        assert!(l.iter().all(|s| *s == 0.0));
        // Teardown in the right order: stop on the "audio thread", drop, then deactivate.
        proc.stop();
        drop(proc);
        assert!(loaded.try_shutdown());
    }
}
