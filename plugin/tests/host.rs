//! Loads the built plugin as a VST3 (the way Live does), plays audio, MIDI and a transport
//! through it, and checks what the app's side of the bridge sees.
//!
//! The plugin opens the real bridge mapping, so if Live is running with Feedback Bridge
//! instances these tests look only at the slot their own plugin claims.

#![cfg(windows)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use feedback_bridge::{Peer, Reader, Shared};
use vst3_host::audio::AudioBuffers;
use vst3_host::midi::MidiEvent;
use vst3_host::plugin::TransportPosition;

const RATE: f64 = 48_000.0;
const BLOCK: usize = 256;

/// Lays the built library out as a VST3 bundle in a scratch folder.
fn bundle(tag: &str) -> PathBuf {
    let target = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target");
    let profile = if cfg!(debug_assertions) { "debug" } else { "release" };
    let dll = target.join(profile).join("feedback_bridge_plugin.dll");
    assert!(dll.exists(), "build the plugin first: {}", dll.display());
    let dir = target.join("test-bundle").join(format!("{}-{tag}", std::process::id()));
    let bin = dir.join("Feedback Bridge.vst3").join("Contents").join("x86_64-win");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::copy(&dll, bin.join("Feedback Bridge.vst3")).unwrap();
    dir.join("Feedback Bridge.vst3")
}

fn until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(start.elapsed() < Duration::from_secs(5), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The slot that appeared since `before` was taken.
fn new_peer(shared: &Shared, before: &[Peer]) -> Peer {
    until("the plugin's slot", || {
        shared.peers().into_iter().find(|p| !before.iter().any(|b| b.slot == p.slot && b.instance == p.instance))
    })
}

/// The tests tell their plugin's slot from others by which one appeared, so one at a time.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn class_hex(id: &[u8; 16]) -> String {
    id.iter().map(|b| format!("{b:02X}")).collect()
}

#[test]
fn the_audio_bridge_passes_audio_through_and_sends_audio_transport_and_names() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let shared = Shared::open().unwrap();
    let mut reader = Reader::new(shared.clone());
    let before = shared.peers();
    let mut plugin = vst3_host::simple::load_plugin_with_settings(bundle("audio"), RATE, BLOCK).unwrap();
    assert_eq!(plugin.info().name, "Feedback Bridge");
    plugin.set_tempo(128.0).unwrap();
    plugin.set_time_signature(3, 4).unwrap();
    plugin.set_playing(true).unwrap();
    plugin.set_transport_position(TransportPosition { samples: 48_000, quarter_notes: 8.0 }).unwrap();
    plugin.start_processing().unwrap();
    let peer = new_peer(&shared, &before);
    assert_ne!(peer.instance, 0);
    assert_eq!(peer.sample_rate, 48_000);
    let mut audio = Vec::new();
    reader.audio(peer.slot, &mut audio); // start the cursor here

    let mut buffers = AudioBuffers::new(2, 2, BLOCK, RATE);
    let mut sent = Vec::new();
    for b in 0..20 {
        for i in 0..BLOCK {
            let n = (b * BLOCK + i) as f32;
            buffers.inputs[0][i] = (n * 0.01).sin();
            buffers.inputs[1][i] = (n * 0.02).cos() * 0.5;
            sent.push([buffers.inputs[0][i], buffers.inputs[1][i]]);
        }
        plugin.process_audio(&mut buffers).unwrap();
        // Passed through untouched.
        assert_eq!(buffers.outputs[0], buffers.inputs[0]);
        assert_eq!(buffers.outputs[1], buffers.inputs[1]);
    }
    reader.audio(peer.slot, &mut audio);
    assert_eq!(audio, sent, "the app gets exactly the track's audio");

    let block = shared.block(peer.slot).unwrap();
    let t = block.transport;
    assert!(t.playing);
    assert_eq!(t.tempo, Some(128.0));
    assert_eq!(t.sig, Some((3, 4)));
    // 20 blocks in from quarter note 8 at 128 bpm: the last block started 19 blocks later.
    let expected = 8.0 + 19.0 * BLOCK as f64 / RATE * 128.0 / 60.0;
    assert!((t.beat.unwrap() - expected).abs() < 1e-6, "beat {:?} vs {expected}", t.beat);
    assert_eq!(block.frames, BLOCK as u32);
    let peer = shared.peers().into_iter().find(|p| p.slot == peer.slot).unwrap();
    assert!(peer.active);

    // A name given in the app is taken up by the plugin and saved with the host's project.
    shared.rename(peer.slot, "Drums");
    until("the new name", || shared.peers().into_iter().find(|p| p.slot == peer.slot && p.name == "Drums"));
    let state = plugin.save_state().unwrap();
    let text = String::from_utf8_lossy(&state);
    assert!(text.contains("Drums"), "saved state: {text}");
    assert!(text.contains(&peer.instance.to_string()), "saved state keeps the instance id: {text}");

    // A second copy loaded from that state (a duplicated track) gets an id of its own but
    // keeps the name.
    let before = shared.peers();
    let mut copy = vst3_host::simple::load_plugin_with_settings(bundle("copy"), RATE, BLOCK).unwrap();
    copy.load_state(&state).unwrap();
    copy.start_processing().unwrap();
    let twin = new_peer(&shared, &before);
    let twin = until("the copy's own id", || {
        shared.peers().into_iter().find(|p| p.slot == twin.slot && p.instance != peer.instance && p.name == "Drums")
    });
    assert_ne!(twin.instance, peer.instance);
    let original = shared.peers().into_iter().find(|p| p.slot == peer.slot).unwrap();
    assert_eq!(original.instance, peer.instance, "the original keeps its id");

    copy.stop_processing().unwrap();
    drop(copy);
    plugin.stop_processing().unwrap();
    drop(plugin);
    until("the slots to go", || {
        let peers = shared.peers();
        (!peers.iter().any(|p| p.slot == peer.slot || p.slot == twin.slot)).then_some(())
    });
}

#[test]
fn the_midi_bridge_is_silent_and_sends_notes() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let shared = Shared::open().unwrap();
    let mut reader = Reader::new(shared.clone());
    let before = shared.peers();
    let mut host = vst3_host::Vst3Host::builder().sample_rate(RATE).block_size(BLOCK).input_channels(0).output_channels(2).build().unwrap();
    let id = class_hex(b"FeedbackBridgeMi");
    let mut plugin = host.load_plugin_class(bundle("midi"), &id).unwrap_or_else(|e| panic!("load class {id}: {e}"));
    assert_eq!(plugin.info().name, "Feedback Bridge MIDI");
    let _ = plugin.set_bus_active(vst3_host::audio::MediaType::Event, vst3_host::audio::BusDirection::Input, 0, true);
    plugin.start_processing().unwrap();
    let peer = new_peer(&shared, &before);
    let mut midi = Vec::new();
    reader.midi(peer.slot, &mut midi);

    let mut buffers = AudioBuffers::new(0, 2, BLOCK, RATE);
    buffers.outputs[0].fill(0.7);
    plugin.send_midi_event_at(MidiEvent::from_midi_bytes(&[0x90, 60, 100]).unwrap(), 10).unwrap();
    plugin.send_midi_event_at(MidiEvent::from_midi_bytes(&[0xb1, 7, 64]).unwrap(), 20).unwrap();
    plugin.process_audio(&mut buffers).unwrap();
    plugin.send_midi_event_at(MidiEvent::from_midi_bytes(&[0x80, 60, 0]).unwrap(), 0).unwrap();
    plugin.process_audio(&mut buffers).unwrap();
    assert!(buffers.outputs.iter().all(|ch| ch.iter().all(|s| *s == 0.0)), "silent");
    reader.midi(peer.slot, &mut midi);
    assert_eq!(midi, vec![[0x90, 60, 100], [0xb1, 7, 64], [0x80, 60, 0]]);
    plugin.stop_processing().unwrap();
}
