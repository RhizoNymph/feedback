# Roadmap

> **Status (2026-11-04): every phase, the Later list, Phase 8 (fractal music), Phase 9
> (script modulators), Phase 10 (live tweaking) and Phase 11 (devices and tracks) are cleared.** Each phase's final code is on its own branch
> (`phase-1-transport-modulation` to `phase-11-devices`), and `main` holds all of it. What's left:
> - Hardware and listening checks only you can do: `docs/user-actions/` (UA-1 to UA-38, each
>   with a `done` field).
> - Non-blocking improvements: `docs/follow-ups/` (FU-1 to FU-66).
> - Decisions you may want to overrule: `docs/decision/` (ADR-1 to ADR-92, each with an
>   `overruled` field).
> - **Performance (2026-10-31):** on the RTX 3050 Ti laptop, the heavy benchmark (38 nodes at
>   1080p plus a 9-node audio chain) holds 60.00 fps over 95 s with a 2560×1440 output window
>   open. That run had 3 late frames, about 4 ms of render work per frame and 0 audio overruns.
>   Without an output, it holds 60.00 fps over 87 s. The UI runs on the iGPU (ADR-50), and
>   preview-only nodes cook at half rate under load (ADR-49).

## Where this is going

One instrument for sound and image: TouchDesigner and Ableton in one app, built around a
live-performance workflow. Anything that moves the sound can move the picture, and the reverse.
An LFO on a synth's filter can also drive any shader control, and one control can steer both at
once. Hardware (Push 2 first, then the Arturia MiniLab 3 and KeyLab Essential 49 mk3) is a
two-way surface: it sends control changes in and gets lights, values and eventually node
previews back.

Three principles follow from that:

1. **One clock.** The app is the master clock. One transport (tempo, bar and beat position,
   playing or stopped) drives audio, shaders and modulators alike. Other gear follows it.
2. **Modulation is a function of time, not a message.** An LFO's value is computed from transport
   position. The audio thread samples it per block and the render thread per frame, so they stay
   in sync without talking to each other. Offline export stays deterministic for the same reason.
3. **Everything targets parameters.** Controls, MIDI mappings, modulators, plugin parameters and
   automation all go through one parameter layer. Nothing reaches into a shader or synth
   directly.

## Done

- **Node graph:** live previews, wiring, panning, multi-select, and feedback loops (any cycle
  reads the previous frame).
- **GLSL editor:** live compile with errors on your own line numbers, save to `.glsl`, and a
  resizable panel.
- **Views:** background and pane views for any node.
- **Controls bar:** slider, knob, toggle, button and XY pad uniforms, shared with all nodes or a
  chosen set.
- **Node library:** built-in presets in grouped categories, with search, plus a per-project `library/` folder ("→ Library").
- **Audio:** mic or file input, audio band controls, and an `iAudio` spectrum/waveform texture.
- **Export v1:** an offline, deterministic render of one node to MP4 (via ffmpeg) or a PNG
  sequence, plus stills. See [Export v1 decisions](#export-v1-decisions) below.
  - **Loose ends:** the MP4/ffmpeg path, NVENC detection, audio muxing and the export dialog in the
    running app are untested. ffmpeg isn't installed on the dev machine yet. PNG export,
    determinism and stills pass a GPU test.

## Phase 1: Transport and modulation

Status (2026-10-31): **complete** (branch `phase-1-transport-modulation`).

- **Transport:** play/stop, restart, typed and tapped BPM, meter, bar counter,
  `iBPM`/`iBeat`/`iBar`.
- **Modulator nodes:** LFO, envelope, steps, random and audio band, routed onto any control
  with per-route depth, and onto each other's amount (ADR-15).
  - The UI shows base and modulated values.
  - Export evaluates modulators at exact frame times.
- **Envelope triggers:** manual FIRE, every N beats, or a button/toggle control. Note
  triggers come with MIDI in Phase 2.
- **Audio band controls** are now sliders driven by an audio-band modulator; old projects are
  migrated (ADR-14).
- **Ableton Link:** vendored and built without CMake (ADR-11 to ADR-13). Checking it
  against Live is UA-1.
- **ALL/VISUAL/AUDIO views,** each with its own node layout.
- **Performance pass** (ADR-9, ADR-10): pipelined GPU readback, and cooking only what's on
  screen. The 38-preset 1080p benchmark went from 30 to 60 fps.
- **Tests:** GPU tests check the uniforms and modulated values reach the shader; Link is
  tested peer-to-peer in-process.
- **Deferred:** FU-1 to FU-4.

The base everything else builds on. MIDI mappings, plugin automation and recording all target
what this phase creates, so it comes first.

**Transport**
- Tempo (BPM), time signature, play/stop/restart, and tap tempo.
- Transport bar in the toolbar: BPM field, beat/bar counter, play state.
- New shader uniforms: `iBPM`, `iBeat` (beats since start, fractional) and `iBar`.
  `iTime` keeps running in seconds as it does now.
- Saved in the project.

**Parameters with modulation**
- Every control becomes a *parameter*: a base value plus the sum of its modulation
  contributions (each source × depth), clamped to the control's range.
- The UI shows both: the base value you set, and the live modulated value (a ring on a knob, a
  ghost bar on a slider).
- Hardware and the mouse move the **base**. Modulators add on top of it.

**Modulators** are nodes in the graph, in the shared *control* domain (see
[The graph](#the-graph-unified-with-split-views)), each with its own controls:
- **LFO:** sine, triangle, saw, square and smooth-random shapes. Rate synced to beats (1/16 to
  16 bars) or free in Hz, with phase offset and bipolar/unipolar output.
- **Envelope:** ADSR, triggered by a button, a note, or every N beats.
- **Step sequencer:** N steps per bar, with values drawn per step.
- **Random / sample-and-hold:** a new value every N beats, optionally smoothed.
- **Audio band:** today's audio band controls become a modulator source, so a band can push any
  parameter instead of being a separate control.
- **Routing:** wire a modulator node to a parameter, or drag it onto a control card as a
  shortcut, then set depth. One source can feed many targets, and one target can take many
  sources.
- **Later:** modulators modulating modulators (an LFO's rate driven by another LFO).

**Determinism**
- Beat-synced modulators are pure functions of transport position, so export reproduces them
  exactly.
- Envelopes and anything triggered by an event depend on *when* the event happened. In export
  they behave like today's controls (held at current state) until Phase 5 records events.

**Ableton Link**
- Tempo and phase sync with Live, Resolume and others over the local network.
- **In v1.** Live will run alongside this app while the DAW side matures, so Link is how the two
  share a tempo and bar position. Either app can lead tempo changes.
- **Licensing:** Link is GPL-licensed, which works because the app will be released as free
  open-source software (see [Licensing](#licensing)).

## Phase 2: MIDI

Status (2026-10-31): **implemented** (branch `phase-2-midi`). Hardware checks pending
(UA-2 Push 2, UA-3 Arturia; UA-4 optional virtual ports).

- **Engine:** `mapping.rs` with 13 unit tests, covering learn detection, encodings, 14-bit,
  takeover, notes, device fallback and feedback.
- **Devices:** `midi.rs` handles hot-plug rescan every 2 s, busy-port reporting,
  rate-limited feedback and the clock thread.
- **Panel:** learn, mappings with mode/steps/takeover/device chips, snapshots, inputs (on/off)
  and outputs (clock), plus a Push 2 auto-map (ADR-19).
- **Envelope triggers:** notes fire envelopes directly (Fire target) or through a mapped
  button/toggle control.
- **Decisions:** ADR-16 to ADR-21. **Deferred:** FU-5 to FU-7.


Agreed decisions:

| Question | Decision |
| --- | --- |
| Direction | Both. Input for control, output for LED feedback and clock. |
| Where mappings live | Per project, keyed by device + channel + CC/note. A device-name fallback ("any device") can be switched off per mapping. |
| How mappings are made | MIDI learn: click a parameter's learn button, move the hardware control. |
| Hardware vs software disagree | Hardware wins, but only once it's moved again. Until then the software value stands. Applies to absolute faders and knobs. Endless encoders send relative steps, so they never disagree. |
| Resolution | 7-bit (128 steps) by default. 14-bit CC pairs supported where the device sends them. |
| Fineness | Per mapping, with presets: coarse (64 steps across the range), normal (128), fine (512), ultra (2048). For absolute faders this narrows the range instead, since a fader only has 128 positions. Shift (or a mapped button) for temporary fine adjustment. |
| What can be mapped | Any parameter (CC → slider/knob, note → button/toggle, velocity → value, two CCs → XY), modulator settings, node view choice (BG/pane), audio transport, and snapshots. |
| Audio transport mappings | Swap audio files, switch between file and mic, play/pause. Seeking to cue points waits for Phase 5. |
| Clock | The app is the clock master and sends MIDI clock and start/stop to external gear. |
| Ports | Windows MIDI ports are exclusive, and Live will run alongside for a while. Each controller belongs to one app at a time: to give Push 2 to this app, set Live's control surface for it to None and turn off its ports in Live's MIDI preferences. The Arturias can stay with whichever app you're working in. |

Work items:
- **Device layer:** `midir`. Input on a dedicated thread, timestamped, feeding the parameter
  layer. Device rescan and hot-plug (reconnect a mapping when its device returns).
- **Feedback out:** LED and ring values sent on change only, rate-limited to about 30 Hz per
  control, so moving a parameter (or a modulator moving it) shows on the hardware.
- **Encoder formats:** relative encoders come in several encodings (two's complement, binary
  offset, sign-magnitude). Pick one per mapping, with auto-detect during learn.
- **Mapping editor:** a list of all mappings with device, message, target, range, fineness and
  takeover, plus a way to delete or relearn.
- **Snapshots:** save and recall all parameter base values, mappable to pads.
- **Working next to Live:** virtual MIDI ports so Live's clips can send notes and CCs into this
  app (Windows MIDI Services can create them; loopMIDI as a fallback). See also loopback audio
  capture in Phase 4.
- **Generic MIDI first:** covers the MiniLab 3 and KeyLab Essential mk3 (whether their encoders
  are relative needs checking on the actual devices).
- **Push 2 layer** on top of the generic one: pads, encoders, buttons and the touch strip in
  User mode, with its LED colour palette, so the pad grid and encoders follow the app (for example,
  encoders bound to the selected node's parameters, pads to snapshots or nodes).

## Phase 3: Push 2 display

Status (2026-10-31): **implemented** (branch `phase-3-push2-display`). The USB protocol is
verified at 60 fps on this machine; looking at the screen is UA-5.

- **Display:** `push2.rs` uses nusb over WinUSB (no libusb), with a frame encoder test and a
  sample-frame PNG test.
- **What it shows:** the live preview of the last node a MIDI control was turned for, the
  transport, and eight encoder columns with value bars and modulated markers.
- **Decisions:** ADR-22, ADR-23. **Deferred:** FU-6 (banks), FU-8 (nicer text).


- The display is 960×160 and is driven over raw USB bulk transfers, not MIDI. Ableton publishes
  the protocol (`Ableton/push-interface` on GitHub).
- First: parameter names and values for the encoders, and the transport.
- Then: a live preview of the node whose control is being adjusted. Node frames are already read
  back from the GPU as BGRA images, so this is a resize, a pixel-format conversion and a USB
  transfer.
- **Needs checking:** the Windows USB driver situation. Live talks to the display through its own
  driver path, and a Rust app needs WinUSB/libusb access to the same interface.

## Phase 4: Real-time audio engine and instruments

Status (2026-10-31): **complete** (branch `phase-4-audio-engine`). Hardware/listening checks
are UA-6 (exclusive mode, System source), UA-7 (Arturia instrument) and UA-8 (a CLAP plugin).

- **Engine** (ADR-24): lock-free command and garbage rings, preallocated node table, and a
  callback that never locks or allocates.
  - DSP benchmark: 64 voices plus delay and reverb use 12% of one core.
  - App benchmark: 38 shader nodes plus audio run at 59.7 fps with zero audio overruns.
- **Transport and Link on the audio thread** (ADR-25, ADR-26). Visuals follow what is heard
  (audio latency plus 33 ms display latency).
- **Audio nodes:** native synth, filter, delay, reverb, drive and gain, with audio wires.
  - Instrument MIDI goes straight from the device threads to the audio thread (ADR-29).
  - Effects can be inserted after the selected node (ADR-30).
- **Exposed parameters** (ADR-28): any audio parameter can become a control. Modulators then
  drive it from the same beat-based functions as the visuals, evaluated per audio block.
- **Plugins:**
  - VST3 via vst3-host (ADR-33): editors, state saving, and turning the last-touched parameter
    into a control. Tested with Arturia CZ V and the ARP 2600 V3 editor.
  - CLAP via clack-host (ADR-36): tested in-process.
  - The plugin library comes from a file scan (ADR-35).
- **Devices** (ADR-27, ADR-31, ADR-32):
  - Output device and microphone selection.
  - WASAPI exclusive mode at about 12 ms against about 49 ms shared.
  - System loopback as an analysis source.
- **Graph domains:** an Audio band modulator can follow one audio node, through per-node
  engine taps.
  - The audio node to modulator wire is drawn in ALL and AUDIO.
  - In VISUAL, a `← node` chip stands in for the wire and jumps to the AUDIO view.
- **Deferred:**
  - Plugin loading freezes the UI for a few seconds (FU-10).
  - Out-of-process plugins (FU-11).
  - Embedded CLAP editors (FU-12).
  - Exclusive-mode buffer choice and ASIO (FU-9).

The original plan follows.

The current audio code is a playback setup, and its audio callback takes a lock. Synths and
plugins need a proper engine.

- **Engine:** an audio graph processed in fixed blocks on a real-time thread, with no locks or
  allocation in the callback. Graph changes are prepared on another thread and swapped in.
- **Shared modulation:** the Phase 1 modulators are evaluated per audio block from the same
  transport, so the LFO on a filter and the LFO on a shader are the same LFO.
- **Plugin hosting:** CLAP first (designed for host-side modulation, MIT-licensed), then VST3.
  Plugin parameters become ordinary parameters, so modulators, MIDI mappings and recording all
  work on them.
- **What can't be done:** a plugin's *internal* LFO can't be read from outside. The way around it
  is to modulate from the host side, which needs no native synths.
- **Native synths and effects:** for deeper integration where it pays off, such as per-voice
  modulation or exposing internal state (envelope levels, oscillator phase) to visuals.
- **Plugin crashes:** a crashing plugin takes down the whole process. The first version runs
  plugins in-process. Running them out-of-process (as Bitwig does) is designed for, but comes
  later.
- **Latency compensation:** visuals are evaluated at the moment the audio is actually *heard*
  (output latency included). Otherwise the picture leads the sound by 10 to 30 ms.
- **MIDI into instruments:** notes from the KeyLab/MiniLab/Push pads play synths, and the same
  notes can trigger envelopes for visuals.
- **Device selection** for audio input and output.
- **Loopback capture:** use the system output (WASAPI loopback) as an audio source, so visuals
  can follow whatever Live is playing without routing cables. Worth pulling forward if it's
  wanted before the engine work; it fits the current audio card as a third source next to Mic
  and File.

### The graph: unified, with split views

Max for Live–style: one project graph that holds everything, viewable as a whole or split.

- **Domains:** every node is *visual* (shaders), *audio* (synths, plugins, effects, audio files)
  or *control* (modulators, transport, MIDI inputs, audio analysis, controls).
- **Views:** **All** shows the whole graph. **Visual** and **Audio** each show their own domain
  plus every control node that touches it. A control node shared by both sides appears in
  both views, and it's the same node: edit it in one view and the other changes too.
- **Wires that leave the view** (for example, an LFO in the Visual view that also drives a synth
  filter) show as a stub on the port with a label naming the hidden target. Clicking it jumps to
  the other view.
- **Wire types are visually distinct:** video (textures), audio (signal) and control (values),
  as Max does with signal and message cables. Only matching ports connect, with explicit
  converter nodes where crossing makes sense (audio → band level, audio → `iAudio` texture).
- **Layout:** each view keeps its own node positions, so the visual view isn't cluttered by the
  audio side's layout. The All view has its own layout too.
- **Phase 1 groundwork:** modulator nodes introduce the control domain and the view filter, even
  before audio nodes exist. Today's control bar stays as the performance surface on top.

## Phase 5: Clips, arrangement and recording

Status (2026-10-31): **complete** (branch `phase-5-clips-recording`). Recording, playback and
the timeline are verified in the running app. Take replay in export is verified by a GPU
test, and offline audio rendering by a determinism test.

- **Takes** (PERFORM panel, or MIDI-mapped Record):
  - Recording starts at bar 1. It captures control moves, envelope fires, the background,
    played MIDI and, when the source is Mic, the microphone as a WAV.
  - Playback replays the controls each frame and the notes sample-accurately on the audio
    thread.
- **Timeline drawer:** a lane per control. Click to add keyframes, drag to move them, ctrl-click
  to delete; step or glide between keyframes (ADR-40). This covers "keyframes and a timeline
  editor".
- **Scenes:** 16 slots of control values, background and audio cue. Launches are quantized to
  now, the next beat or the next bar, and can be mapped to MIDI.
- **Arrangement:** 32 bars of scene slots; song mode launches them as the bars pass.
- **Cue points:** per audio file; MIDI targets can jump to them.
- **Export:**
  - Replays a take or the song frame-exactly.
  - Renders the audio graph offline (native nodes, the file or the take's mic, the recorded
    notes, bound modulation) as the soundtrack and the analysis source (ADR-38, ADR-39).
  - Plugin nodes in offline renders are FU-13.


- **Recording performances:** parameter moves, MIDI and trigger events, and mic audio, all on the
  transport timeline. This replaces the "recorded performance" item that was planned for
  Export v2.
- **Offline re-render:** a recorded performance exports at full quality, with event-triggered
  modulators reproduced exactly.
- **Audio clips and cue points:** jump to points in a file (the seeking deferred from Phase 2).
- **Clip launching and arrangement:** scenes of audio, parameter states and node setups.
- **Audio and video together:** export renders the synths and plugins offline alongside the
  video, so the soundtrack is the same performance rather than a separate file.

## Output and export (parallel track)

Status (2026-10-31): **complete** (branch `phase-6-output-export`). Formats that need ffmpeg
are untested here (UA-11).

- **Live output:**
  - **OUT** on a node opens an output window, fullscreen on another display. Several can be
    open at once, which also covers "multiple outputs" (ADR-41). Verified fullscreen on the
    second monitor.
  - **NDI** on a node starts an NDI source, using an installed NDI runtime (ADR-42).
  - Spout is FU-14.
- **Shader export:** **→ Shadertoy** bakes controls in as constants; **→ ISF** maps controls
  to ISF inputs (float, bool, event, point2D, image). Unit-tested, including compiling the
  Shadertoy output.
- **Project export:** **Zip project** in the export dialog saves, then zips everything except
  `exports/`.
- **Formats:**
  - Video: MP4/H.264, ProRes 422 HQ, ProRes 4444 with alpha, HAP and HAP Alpha.
  - Image sequences: PNG, PNG with alpha, 16-bit PNG and EXR (half float, unclamped).
  - Alpha and high bit depth read the node's RGBA16F texture directly (GPU-tested).
  - **snap to bars** makes durations whole bars for loops.
- **Still at any resolution:** re-rendered at the export size after two seconds of warm-up
  ending at the live time, so feedback has history.


These don't depend on the phases above and can slot in whenever they're needed.

- **Live output:** Spout (Windows) and/or NDI for Resolume, OBS and similar, and a borderless
  fullscreen output window for projectors.
- **Shader export:** a single node as a standalone Shadertoy shader (controls baked in as
  `const`s) or as ISF, with controls mapped to ISF inputs (float, bool, point2D, event).
- **Project export:** zip the project folder, including shaders, library and audio reference.
- **Formats:** 16-bit PNG and EXR, real alpha (ProRes 4444, PNG), HAP and ProRes for VJ software,
  and seamless-loop exports (duration snapped to a loop period, or to bars once there's a
  transport).
- **Still at any resolution:** needs a re-render, which conflicts with feedback history. It could
  warm up for N frames first.

## Later

Status (2026-10-31): **cleared** (branch `phase-7-later`). Decisions: ADR-45 to ADR-48.
Deferred: FU-16 (graph zoom), FU-17 (control groups / toolbar overflow).

- ~~Keyframes and a timeline editor~~: done in Phase 5 (timeline drawer, keyframe lanes).
- ~~`iMouse` from the background or pane view~~: done. Drag in the pane, or Alt-drag on the
  background (ADR-47).
- ~~Renaming nodes~~ (double-click the name, ADR-45) and ~~undo for graph edits~~ (Ctrl+Z,
  ADR-46): done. **Graph zoom** is moved to FU-16.
- ~~Control bar layout~~: a strip/rows toggle wraps the bar onto up to three rows (ADR-48).
  Groups and a dock are moved to FU-17.
- ~~Microphone sample formats beyond f32/i16~~: done. Every cpal sample format is converted to
  f32 on capture.
- ~~Multiple simultaneous outputs~~: done in the Output track (several OUT windows, plus NDI
  per node).

## Phase 8: Fractal music (visuals driving sound)

Status (2026-11-01): **done** (branch `phase-8-fractal-music`). Decisions: ADR-51 to ADR-55.
Follow-ups: FU-20 to FU-24. To try: UA-12.

- ~~Julia modulator~~: connectedness, tension, period, and the critical orbit stepped along the
  beat, computed from an XY control's c so picture and sound share one value (ADR-51).
- ~~Signal → notes~~: the Notes modulator quantises routed signals to a scale and plays an
  instrument or a MIDI port, sample-accurately on the audio thread (ADR-52).
- ~~Probe modulator~~: brightness, colour, coverage, contrast, motion and centre of any node's
  image, with exact per-frame measurement in export (ADR-53).
- ~~Shader outputs~~: `mainOutputs()` writes four values that probes read (ADR-54).
- ~~Example~~: `examples/julia-music` (rebuilt by `cargo test write_examples -- --ignored`).
- ~~Period, velocity and note length in the example~~: orbit patterns follow the period, radius
  → velocity, tension → note length, period → oscillator mix (ADR-55).
- Performance: the example holds 60 fps with ~1 ms render work. The orbit plot first used a
  stroked path, which made frames late; it is now drawn with quads (FU-22 checks other plots).

## Phase 9: Script modulators (new systems without new code)

Status (2026-11-01): **done** (branch `phase-9-script-modulators`). Decisions: ADR-56 to
ADR-58. Follow-ups: FU-25 to FU-29. To try: UA-13.

- ~~A language for modulators~~: a GLSL subset parsed by naga, compiled to a register bytecode
  that never allocates and has an instruction budget per call (ADR-56).
- ~~Stateful scripts~~: run in one place (the audio program) at 1 kHz along play time, restart
  with the transport, survive program swaps, and publish outputs and a picture (ADR-56).
- ~~Several outputs and knob inputs~~: routes name an output; routes into a script drive its
  uniforms.
- ~~Events~~: `hit(pitch, velocity)` into a Notes modulator `on hits`, 16 voices (ADR-57).
- ~~Export~~: scripts run once and are recorded; picture and soundtrack replay it (ADR-58).
- ~~Example~~: `examples/kuramoto`. Holds 60.00 fps with 0 late frames, ~0.9 ms render work and
  audio callback peaks of 3–6% of the deadline.
- Found on the way: the delay could index one past its buffer (f32 wrap) and kill the audio
  thread; fixed, with a test. FU-29 covers isolating such panics.

## Phase 10: Live tweaking (from a number to a control without breaking flow)

Status (2026-11-02): **done** (branch `phase-10-live-tweaking`). Decisions: ADR-59 to ADR-62.
Follow-ups: FU-30 to FU-36. To try: UA-14, UA-15.

- ~~Ctrl-drag numbers in the editor~~: shaders through a hidden uniform (one recompile per
  drag), scripts by rewriting; written back on release as one undo step.
- ~~Alt+K makes a knob~~: a never-reassigned `float NAME = ...;` becomes the knob NAME;
  other numbers get `<variable>_k`; range 0 to about twice the value.
- ~~Script edits keep state~~: globals matching by name, size and kind carry over.
- ~~Two-row control bar, Push pages~~: the bar wraps to two rows and scrolls vertically;
  Push encoders page through the controls (ADR-60).
- ~~Script knobs in the bar, XY pads from two knobs~~: Alt+K in scripts makes a bound bar
  control (and its range is read correctly now); shift-click two knobs to combine (ADR-61).
- ~~Graph zoom, right-click OUT closes outputs~~ (ADR-62).
- ~~julia-music retuned for this~~: a `path` script (radius, wobble, circle in the bar)
  replaces the two LFOs; view, hue, trail and swirl are knobs; the bar is two Push pages.
  Found on the way: a program resent every frame (probes) gave the UI an empty script board,
  so script outputs never reached the picture; the board now carries over (FU-36).
- Next: live variable values in the editor, click to make an output (FU-30).

## Phase 11: Devices and tracks (from patches to songs)

Status (2026-11-04): **steps 1 and 2 done** (branch `phase-11-devices`). Decisions: ADR-63 to
ADR-65. Follow-ups: FU-37, FU-38. To try: UA-16.

- ~~Devices~~: a group of nodes with a face; saved as a small project in the user library,
  loaded into any project with fresh ids and unique names (ADR-63).
- ~~Tracks view~~: a column per device with opacity/blend and volume/mute; pictures blended by
  generated `mix` nodes, audio summed at track volumes; focusing a track scopes the bar and
  Push pages to its face (ADR-64).
- ~~Script library~~: scripts and devices in `%APPDATA%/feedback/library`, listed in the
  library panel (ADR-65).
- ~~Polish~~ (branch `phase-11-followups`): drag to reorder tracks (ADR-68); track opacity and
  volume as modulation and MIDI targets, mute as a MIDI target (ADR-67); rename, delete and
  open folder in the library, devices listing their face (ADR-69); a status bar at the bottom
  and a wrapping toolbar (ADR-66). FU-38 done; new: FU-39, FU-40. To try: UA-17.
- Next: per-track clips (track × scene) and the Live bridge (a MIDI channel per device) (FU-37).

### Video in

Status (2026-11-05): **done** (branch `video-input`). Decision: ADR-70. Follow-ups: FU-41 to
FU-43. To try: UA-19.

- ~~Sources~~: a `// @video` line gives a node `iVideo` from a camera or video file (Media
  Foundation), an NDI source, or a Spout sender; capture threads hand over only their latest
  frame. A source menu and file chooser in the editor.
- ~~Presets~~: Camera, Video File, NDI In, Spout In, Motion, Slit Scan, Chroma Key.
- ~~Examples~~: motion-orchestra, time-painter, tape-loop, remote-mix.

### Segmentation

Status (2026-11-08): **local pipeline usable** (branch `segmentation`). Decision: ADR-71.
Follow-ups: FU-44 to FU-48. To try: UA-20.

- ~~Mask in shaders~~: a `// @segment` line on a video node gives `iMask` (coverage, instance,
  prompt) in step with `iVideo`; presets Segment Mask/Cutout/Preview, Composite → Masked
  Blend; example `spotlight`.
- ~~Local pipeline~~: Python worker (YOLOE-26s-seg + mask-overlap registry for stable IDs),
  set up by `segment/setup.ps1`.
- ~~Faces and hands~~ (branch `face-hand`, ADR-75, FU-60, UA-24): `face` and `hand` prompts
  go to MediaPipe's landmarkers on the whole frame and on crops around each person; example
  `silver-ramp`.
- ~~Wired pictures and typed prompts~~ (branch `segment-input`, ADR-76, FU-61, UA-25): a
  `// @segment` node segments what's wired into iChannel0; `{name}` prompts come from Text
  controls and switch the running pipeline live.
- Next: EdgeTAM per-frame tracking via TensorRT (FU-44), the remote pipeline (FU-45), click
  and scribble refinement (FU-46).

### Pictures, colour ramps and the library panel

Status (2026-11-08): **done** (branch `image-and-library`). Decision: ADR-74. Follow-up:
FU-58. To try: UA-23.

- ~~Image node~~: `// @video image:<path>`, Library → Video → Image, file… takes pictures,
  files dropped on the graph become Image or Video File nodes.
- ~~Colour~~: HSV Adjust reworked (still by default, keeps alpha); Color Ramp and Gradient
  Ramp with four colour stops.
- ~~Collapsible library~~: sections start closed, sticky expand all / collapse all, open
  sections remembered per project.

### Live plugin (Feedback Bridge)

Status (2026-11-11): **phase 1 done** (branch `live-bridge`). Decision: ADR-78. Follow-up:
FU-63. To try: UA-27.

The way to make the app usable with songs made in Live now, before songs can be made in the
app itself: a thin plugin in Live sends audio, MIDI and the transport to the running app, which
renders the visuals. The visuals never pass through Live (plugins can't carry pictures), and a
crash on the visual side can't take Live down.

- ~~Phase 1, the bridge~~: `feedback-bridge` (shared memory), the Feedback Bridge and
  Feedback Bridge MIDI plugins (nih-plug, VST3 and CLAP), and the app following Live's clock,
  analysing its tracks (all or one per Audio band) and taking their MIDI as inputs.
- ~~Song position for the engine and controls into Live~~ (branch `live-sync`, ADR-79,
  UA-28): the audio engine follows Live's song position through the bridge, ahead of Link;
  any control can send its value as MIDI CC for Live's MIDI Map mode.
- Phase 2, controls from Live: plugin parameters (macros) that Live can automate and map,
  arriving in the app as modulators; a preview of the app's picture in the plugin's window.
- Phase 3, the app's sound in Live: an instrument version that runs the app's audio graph
  (synths, effects, plugins) inside Live, so it's recorded, frozen and bounced like any
  instrument. Needs the engine split into its own crate.

### 3D world: stage, cameras, lights and smoke

Status (2026-11-11): **done** (W1 to W5 and L1, each on its own branch from `world-core` to
`rigs`). Decisions: ADR-83 (the plan) and ADR-84 to ADR-89.

A World node renders a 3D scene from its active camera into the graph like any other node, so
everything downstream (effects, feedback, tracks, OUT, NDI, export) works on it unchanged.

- ~~Phase L1, LED output~~ (branch `led-output`, ADR-88, UA-36): world LED strips patched to
  outputs (raw UDP for the user's SK9822 firmware, Art-Net, sACN, DDP) with colour order,
  gamma, a cap, a delay and blackout; what's drawn is what's sent, node colours read back from
  the GPU; a sender thread of its own.
- ~~Phase W1, world core~~ (branch `world-core`, ADR-84, UA-32): the data model, a mesh
  renderer for primitives with 4x MSAA and point and sun lights, cameras, the World node, the
  editor in the pane (orbit, pick, move) and the right panel (add, outliner, inspector,
  properties as controls). 197 meshes and 8 lights at 1080p: 1.19 ms median.
- ~~Phase W2, camera paths~~ (branch `camera-paths`, ADR-85, UA-33): path objects
  (centripetal Catmull-Rom by arc length), cameras riding them by bars or by a control,
  keys from the view and dragged in the pane, the active camera as a control.
- ~~Phase W3, stage light~~ (branch `stage-light`, ADR-86, UA-34): beam and wash heads (spot
  lights on surfaces, cone-marched shafts in haze), lasers in four patterns, LED strips (solid,
  gradient, or sampled from a node on the GPU) and screens, groups with spreads and a chase.
  The starter rig at 1280x720 through Glow: 60 fps, 1.2 ms of render work.
- ~~Phase W4, smoke~~ (branch `smoke`, ADR-87, UA-35): a stable-fluids solver on a 96x48x96
  grid in compute passes, stepped 30 times a second from the transport; fog machines, hazers
  and fans; beams and lasers show the smoke. About 0.1 ms a frame. Shadowed beams are left
  for later.
- ~~Phase W5, rigs~~ (branch `rigs`, ADR-89, FU-66, UA-37): beam/wash/par heads over DMX
  (five channel layouts, calibration, whole universes), glTF model import, controls
  following DMX from a console. Then (branch `rigs-more`, ADR-90, UA-38): light scripts,
  GDTF/MVR import, gobos, shadowed beams, model textures, smoke swirl and glow, haze lit by
  point lights, and the `examples/light-show` project. FU-66 is done.
- Decided with the user (2026-11-11): the world drives real lights, starting with their six
  LED strips; and it leans toward headroom, with a lean default tier that gives way before the
  2D graph does.

### Projects: the File menu

Status (2026-11-11): **done** (branch `project-menu`). Decision: ADR-82. Follow-up: FU-65.
To try: UA-31.

- ~~File menu~~: New, Open, Save, Save As, Exit, with unsaved-changes prompts (and on the
  window's close button); projects switch in place, keeping devices connected.

### Library search, groups, optical flow and pixel sort

Status (2026-11-11): **done** (branch `library-search`). Decision: ADR-81. To try: UA-30.

- ~~Search~~: one box over the whole library panel; results show their full path.
- ~~Groups~~: the shader categories split into subcategories with headings.
- ~~Optical Flow, Flow View, Pixel Sort~~ presets (Displace was already there and reads Optical
  Flow's output as is).

### Steps per feedback pass

Status (2026-11-11): **done** (branch `feedback-step`). Decision: ADR-80. To try: UA-29.

- ~~Control steps~~: a control adds its step on every feedback pass (frame), wrapping in its
  range, so each layer of a feedback trail can take the next hue, size or angle.

### Node controls and control groups

Status (2026-11-09): **done** (branch `node-controls`). Decision: ADR-77. Follow-up: FU-62.
To try: UA-26.

- ~~Resizable nodes~~: drag a shader node's corner; previews render at the widest node's size.
- ~~Control mode~~: ⊞ turns a node into a panel of the controls dragged into it from the bar.
- ~~Groups~~: coloured, labelled boxes of controls in the bar that stay together and wrap inside.

### Pane layout

Status (2026-11-08): **done** (branch `pane-layout`). Decision: ADR-73. Follow-ups: FU-55 to
FU-57. To try: UA-22.

- ~~Collapsing~~: the left sidebar (library, MIDI, PERFORM), the editor and the timeline fold
  to slim strips like the control bar, remembered in the settings file.
- ~~Maximizing~~: the graph, viewer pane and editor each have a maximize / restore icon.
- ~~Shortcuts~~: Ctrl+B, Ctrl+Alt+B, Ctrl+J, Ctrl+K Ctrl+M (or Ctrl+Shift+M).

### Claude pane

Status (2026-11-08): **done** (branch `claude-pane`). Decision: ADR-72. Follow-ups: FU-50 to
FU-54. To try: UA-21.

- ~~Terminal pane~~: the toolbar's Claude button runs the `claude` CLI on a ConPTY in the
  project folder, emulated by alacritty_terminal on its own thread and painted as a grid;
  keys reach it before the app's shortcuts while it has focus; a job object ends everything it
  started when the pane or the app closes.
- Next: pick up files it changes on disk (FU-52), mouse selection (FU-50).

## Licensing

The app will be distributed free. Including Link means it must be released under the GPL with
its source available. Free of charge alone isn't enough.

- **Plan:** license the project as GPL-3.0-or-later before the first release, and before Link is
  merged.
- **Compatibility:** the current dependencies (gpui, wgpu, naga, symphonia, cpal and others) are
  MIT/Apache-2.0, which GPL-3.0 can include. Apache-2.0 is not compatible with GPL-2.0-only, so
  GPL-3 is the right choice.
- **Plugin SDKs:** CLAP is MIT. The VST3 SDK moved to MIT with 3.8. Check the exact terms of
  both, and Link's, when each goes in.
- **Push 2:** Ableton's published display protocol is documentation, not a library, so it adds
  no license obligations.

---

## Export v1 decisions

Recorded from the export design discussion, for reference.

| Question | v1 decision |
| --- | --- |
| What is exported? | A video or image sequence of one node's output, plus stills. |
| Real-time capture or offline render? | **Offline and deterministic.** Time steps exactly `1/fps` per frame, independent of how long a frame takes. |
| Which node? | Chosen in the export dialog; defaults to the background node, then the selected node. |
| What drives the controls? | Their current values, held fixed. Audio band controls are recomputed per frame from the audio file at that frame's timestamp. |
| Audio | A loaded file is analysed offline per frame and muxed into the video. The microphone can't be rendered offline, so mic-driven bands stay frozen at their current value. |
| Starting state | Clean slate: `iTime` and `iFrame` start at 0 and feedback history is empty. Exports are reproducible. |
| Duration | Defaults to the audio file's length, otherwise 10 s. Editable. |
| Resolution / fps | Independent of the preview resolution. Presets range from 720p to 4K, at 24, 30 or 60 fps. |
| Format | MP4 via ffmpeg (h264_nvenc when available, otherwise libx264) when ffmpeg is on `PATH` or `FFMPEG` points at it. A PNG sequence otherwise, or on request. |
| Bit depth / alpha | 8-bit, opaque. |
| While exporting | A modal with progress and cancel. Live preview pauses, since the render thread is busy with the export. |
| Stills | "Save still" writes the live frame of a node at full project resolution as PNG. |

Implementation notes:

- The render thread gets a command channel. An export builds its own set of node textures, so
  the live state is untouched and resumes afterwards.
- Audio analysis is split out of the live engine so it can run on any window of samples. Band
  smoothing is scaled by fps so a 30 fps export moves like the 60 fps preview.
- Frames are read back as BGRA and piped to ffmpeg's stdin, or encoded to PNG.
