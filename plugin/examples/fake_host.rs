//! Stands in for Live: loads the built Feedback Bridge VST3 and plays it a beat in real time,
//! with a playing transport, so the app's LIVE features can be tried without a DAW.
//!
//!   cargo build -p feedback-plugin
//!   cargo run -p feedback-plugin --example fake_host -- [seconds] [bpm] [name]
//!
//! A kick on every beat, a hat on the offbeats (audio), and MIDI note 36 on every beat and 60
//! on every bar.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use vst3_host::audio::AudioBuffers;
use vst3_host::midi::MidiEvent;

const RATE: f64 = 48_000.0;
const BLOCK: usize = 256;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let seconds: f64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(30.0);
    let bpm: f64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(120.0);
    let name = args.get(3).cloned();

    let target = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target");
    let profile = if cfg!(debug_assertions) { "debug" } else { "release" };
    let dll = target.join(profile).join("feedback_bridge_plugin.dll");
    let dir = target.join("test-bundle").join(format!("fake-host-{}", std::process::id()));
    let bin = dir.join("Feedback Bridge.vst3").join("Contents").join("x86_64-win");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::copy(&dll, bin.join("Feedback Bridge.vst3")).unwrap_or_else(|e| panic!("{}: {e}", dll.display()));

    let mut plugin = vst3_host::simple::load_plugin_with_settings(dir.join("Feedback Bridge.vst3"), RATE, BLOCK).unwrap();
    plugin.set_tempo(bpm).unwrap();
    plugin.set_time_signature(4, 4).unwrap();
    plugin.set_playing(true).unwrap();
    plugin.start_processing().unwrap();
    // Find this plugin's slot (the newest block) and, optionally, name the track the way the
    // app does: through the bridge.
    let shared = feedback_bridge::Shared::open().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    if let Some(p) = shared.peers().into_iter().max_by_key(|p| p.block.map_or(0, |b| b.at_ns)) {
        println!("instance {} slot {}", p.instance, p.slot);
        if let Some(name) = &name {
            shared.rename(p.slot, name);
        }
    }
    println!("playing {seconds} s at {bpm} bpm");

    let mut buffers = AudioBuffers::new(2, 2, BLOCK, RATE);
    let start = Instant::now();
    let mut frame = 0u64;
    let mut noise = 0x1234_5678u32;
    let beat_len = RATE * 60.0 / bpm;
    while start.elapsed().as_secs_f64() < seconds {
        for i in 0..BLOCK {
            let n = (frame + i as u64) as f64;
            let in_beat = n % beat_len;
            let beat = (n / beat_len) as u64;
            if in_beat < 1.0 {
                let _ = plugin.send_midi_event_at(MidiEvent::from_midi_bytes(&[0x90, 36, 110]).unwrap(), i as i32);
                if beat % 4 == 0 {
                    let _ = plugin.send_midi_event_at(MidiEvent::from_midi_bytes(&[0x90, 60, 100]).unwrap(), i as i32);
                }
            }
            if (in_beat - beat_len * 0.25).abs() < 0.5 {
                let _ = plugin.send_midi_event_at(MidiEvent::from_midi_bytes(&[0x80, 36, 0]).unwrap(), i as i32);
            }
            let t = in_beat / RATE;
            let kick = (std::f64::consts::TAU * (50.0 + 80.0 * (-t * 30.0).exp()) * t).sin() * (-t * 9.0).exp();
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            let off = ((n + beat_len * 0.5) % beat_len) / RATE;
            let hat = (noise as f64 / u32::MAX as f64 * 2.0 - 1.0) * (-off * 60.0).exp() * 0.3;
            let s = (kick * 0.8 + hat) as f32;
            buffers.inputs[0][i] = s;
            buffers.inputs[1][i] = s;
        }
        plugin.process_audio(&mut buffers).unwrap();
        frame += BLOCK as u64;
        // Keep to real time, like an audio interface would.
        let due = start + Duration::from_secs_f64(frame as f64 / RATE);
        if let Some(wait) = due.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
    }
    plugin.stop_processing().unwrap();
}
