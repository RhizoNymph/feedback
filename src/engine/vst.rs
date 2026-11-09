//! VST3 plugins as engine nodes (via vst3-host).
//!
//! The plugin is shared between the UI thread (editor window, parameter names, state) and the
//! audio thread (processing) through a mutex. The audio thread only ever `try_lock`s it: if the
//! UI happens to hold it (opening an editor, say), that block is silent instead of waiting.
//! Uncontended, `try_lock` is a single atomic operation.

use std::sync::{Arc, Mutex};

use vst3_host::Plugin;
use vst3_host::audio::AudioBuffers;
use vst3_host::midi::MidiEvent;

use super::{Ctx, MAX_BLOCK, Processor};

pub type SharedPlugin = Arc<Mutex<Plugin>>;

/// Loads a plugin for the engine's rate and block size and starts it processing. Call on the
/// UI thread (it owns the plugin's COM objects and editor).
pub fn load(path: &std::path::Path, sample_rate: f32) -> anyhow::Result<SharedPlugin> {
    let mut plugin = vst3_host::simple::load_plugin_with_settings(path, sample_rate as f64, MAX_BLOCK)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    // The host only switches on buses a plugin marks "default active"; an instrument that
    // leaves its MIDI input off would never get notes. Turn the first event input on (plugins
    // without one just return an error).
    let _ = plugin.set_bus_active(vst3_host::audio::MediaType::Event, vst3_host::audio::BusDirection::Input, 0, true);
    plugin.start_processing().map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(Arc::new(Mutex::new(plugin)))
}

pub struct Vst3Processor {
    plugin: SharedPlugin,
    buffers: AudioBuffers,
    tempo: f64,
    playing: Option<bool>,
}

impl Vst3Processor {
    pub fn new(plugin: SharedPlugin, sample_rate: f32) -> Self {
        let mut buffers = AudioBuffers::new(2, 2, MAX_BLOCK, sample_rate as f64);
        for b in buffers.inputs.iter_mut().chain(buffers.outputs.iter_mut()) {
            b.reserve(MAX_BLOCK);
        }
        Self { plugin, buffers, tempo: 0.0, playing: None }
    }
}

impl Processor for Vst3Processor {
    fn set_param(&mut self, index: u32, value: f32) {
        if let Ok(mut p) = self.plugin.try_lock() {
            let _ = p.set_parameter_at(index, value.clamp(0.0, 1.0) as f64, 0);
        }
    }

    fn midi(&mut self, msg: [u8; 3], offset: usize) {
        let Some(event) = MidiEvent::from_midi_bytes(&msg) else { return };
        if let Ok(mut p) = self.plugin.try_lock() {
            let sent = p.send_midi_event_at(event, offset as i32);
            #[cfg(test)]
            if let Err(e) = &sent {
                eprintln!("send_midi_event_at: {e:?}");
            }
            let _ = sent;
        }
    }

    fn process(&mut self, ctx: &Ctx, input: [&[f32]; 2], out: [&mut [f32]; 2]) {
        let n = ctx.frames.min(MAX_BLOCK);
        let Ok(mut p) = self.plugin.try_lock() else {
            return; // UI thread busy with the plugin: this block stays silent.
        };
        if ctx.bpm > 0.0 && ctx.bpm != self.tempo {
            self.tempo = ctx.bpm;
            let _ = p.set_tempo(ctx.bpm);
        }
        if self.playing != Some(ctx.playing) {
            self.playing = Some(ctx.playing);
            let _ = p.set_playing(ctx.playing);
        }
        // Lengths change with the block; capacity was reserved, so nothing allocates.
        for (c, b) in self.buffers.inputs.iter_mut().enumerate() {
            b.clear();
            b.extend((0..n).map(|i| input[c].get(i).copied().unwrap_or(0.0)));
        }
        for b in &mut self.buffers.outputs {
            b.clear();
            b.resize(n, 0.0);
        }
        self.buffers.block_size = n;
        let done = p.process_audio(&mut self.buffers);
        #[cfg(test)]
        if let Err(e) = &done {
            eprintln!("process_audio: {e:?}");
        }
        if done.is_ok() {
            let [l, r] = out;
            l[..n].copy_from_slice(&self.buffers.outputs[0][..n]);
            r[..n].copy_from_slice(&self.buffers.outputs[1.min(self.buffers.outputs.len() - 1)][..n]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Loads an installed instrument and plays a note through the processor. Needs plugins:
    /// `VST3_TEST=<path to .vst3> cargo test vst_instrument -- --ignored --nocapture`.
    /// `VST3_NOTE=36` plays another note; `VST3_PARAMS=1` lists the parameters.
    #[test]
    #[ignore]
    fn vst_instrument_plays() {
        let path = std::env::var("VST3_TEST").expect("set VST3_TEST");
        let t = std::time::Instant::now();
        let plugin = load(std::path::Path::new(&path), 48_000.0).expect("load");
        { let p = plugin.lock().unwrap(); let i = p.info(); println!("loaded {} in {:?}: category {:?}, {} audio in, {} out", i.name, t.elapsed(), i.category, i.audio_inputs, i.audio_outputs); }
        let params = plugin.lock().unwrap().get_parameters().unwrap_or_default();
        println!("{} parameters", params.len());
        if std::env::var_os("VST3_PARAMS").is_some() {
            for q in &params {
                println!("  param {} {} = {:.3}", q.id, q.name, q.value);
            }
        }
        println!("audio buses: {:?}", plugin.lock().unwrap().audio_bus_layout());
        let mut proc = Vst3Processor::new(plugin.clone(), 48_000.0);
        let ctx = Ctx { sample_rate: 48_000.0, frames: 441, bpm: 120.0, playing: true, ..Default::default() };
        let (mut l, mut r) = (vec![0.0; 441], vec![0.0; 441]);
        let silent: [&[f32]; 2] = [&[], &[]];
        let mut peak = 0f32;
        for i in 0..200 {
            if i == 2 {
                let note = std::env::var("VST3_NOTE").ok().and_then(|n| n.parse().ok()).unwrap_or(60u8);
                proc.midi([0x90, note, 110], 0);
            }
            proc.process(&ctx, silent, [&mut l, &mut r]);
            peak = l.iter().chain(&r).fold(peak, |m, s| m.max(s.abs()));
        }
        println!("peak {peak}");
        assert!(peak > 1e-3, "plugin stayed silent");
        drop(proc);
    }
}
