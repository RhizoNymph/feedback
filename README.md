# feedback

A TouchDesigner-style node graph for GLSL, built on gpui (via `gpui-kit`) and wgpu.
Every node shows a live preview of its output.

```
cargo run --release -- [project-dir]   # defaults to the current directory
```

## Using it

- **Select a node** to open its GLSL in the side editor. Edits compile live; if a
  compile fails, the error shows under the editor and the last working version keeps running.
- **Ctrl+S** saves `project.json` and the shader files (`shaders/<name>.glsl`).
- **BG / PANE** on a node header show that node full-size behind the graph or in its own pane.
- **Wiring:** drag from an orange output to a green input. Grab a connected input to move or
  remove its wire. Wiring a node into itself (or any cycle) reads the previous frame, so that
  is how you build feedback loops.
- **Zoom:** the mouse wheel over the graph zooms around the pointer (30% to 250%);
  double-click empty space to go back to 100%.
- **Resizing:** drag the left edge of the editor or the pane.
- **Ctrl+N** adds a node fed by the selected one, **Ctrl+D** (or **⧉** on a node's header)
  duplicates the selected node beside it (same code, inputs and controls; its own shader
  file, wired into itself if the original is), **Ctrl+P** plays/stops the transport,
  **Ctrl+Shift+P** restarts it, **Ctrl+Delete** deletes the selected node (or selected
  modulators), and **Esc** closes the editor. **Ctrl+B**, **Ctrl+Alt+B**, **Ctrl+J** and
  **Ctrl+K Ctrl+M** fold the sidebars and maximize panes (see
  [Layout](#layout-collapsing-sidebars-and-maximizing-panes)).
- **Undo / redo:** **Ctrl+Z** undoes graph edits (adding, deleting, wiring, moving, routing,
  renaming). **Ctrl+Shift+Z** or **Ctrl+Y** redoes. Control values and editor text aren't part
  of this history; the editor has its own undo.
- **Rename:** double-click a node's name. A shader node's file follows the new name when you
  save.
- **iMouse:** press and drag in the pane to drive `iMouse` for the shaders, or Alt-drag on the
  graph background to drive it over the background view. As in Shadertoy, xy is the current
  position, zw is the click position, and zw goes negative on release.
- **ALL / VISUAL / AUDIO** (top-left of the graph) filter the view. Modulators show in every
  view. Click the resolution button in the toolbar to cycle through resolutions.
- **Control bar:** cards wrap onto up to two rows; scroll over the bar for the rest. The
  **controls: 2 rows / 1 row** toggle in the toolbar keeps it to one row, and **▴ hide** at its
  top right folds it to a slim strip (click **▾ controls** to bring it back).

## Projects: the File menu

A project is a folder: `project.json`, `shaders/`, `scripts/`, `plugins/` (plugin states),
`media/` and so on. The app opens the folder given on the command line (or the current one), and
the **File** menu at the very top manages projects from then on without restarting:

| | | |
|---|---|---|
| **New Project…** | Ctrl+Shift+N | Pick where its folder goes; it starts as the starter patch. |
| **Open Project…** | Ctrl+O | Pick a project folder. |
| **Save** | Ctrl+S | Writes the project (and plugin states) where it is. |
| **Save As…** | Ctrl+Shift+S | Copies the project folder (media, plugin states, library...) to a new folder, saves into it and carries on there. |
| **Exit** | Ctrl+Q | Closes the app. |

(Ctrl+N still adds a node.) New, Open, Exit and the window's close button first ask about unsaved
changes: Save, Don't Save or Cancel. The window title and the bar beside File show the project,
with • while there are unsaved changes.

Switching projects keeps the audio device, MIDI ports, Push 2, the Live bridge and the audio
card's source connected. Everything that belongs to the project starts afresh: its graph and
renderer, audio nodes and plugins, undo, selection, views, output windows and the library
panel's open sections. A switch takes about two thirds of a second, while the new renderer
compiles.

## Layout: collapsing sidebars and maximizing panes

The window has a primary sidebar on the left (the **Library**, **MIDI** or **PERFORM** panel),
the panes in the middle (the **graph**, the **viewer pane** a node's PANE button opens, and the
**code editor**), and a bottom panel (the **timeline** drawer of a take). The code editor is
also the secondary sidebar on the right.

- **Collapse a sidebar:** click its **hide** toggle (**◂ hide** at the top of the left sidebar,
  **▸ hide** in the editor's header, **▾ hide** in the timeline's header, **▴ hide** on the
  control bar). It folds to a slim strip with an arrow and its name; click the strip to bring
  it back. Which sidebars are collapsed is remembered between runs (in
  `%APPDATA%/feedback/settings.json`).
- **Maximize a pane:** the maximize icon at the top right of the graph, the viewer pane or the
  editor makes that pane fill the whole pane area. The restore icon in the same place puts the
  layout back exactly as it was: same widths, same sidebars. Maximizing isn't remembered
  between runs. The control bar and the timeline stay where they are; fold them separately.
  Panes hidden behind a maximized one aren't rendered, so maximizing the viewer also saves
  the GPU work of the graph's previews.
- **Shortcuts** (as in VS Code):

  | Keys | Does |
  | --- | --- |
  | **Ctrl+B** | Collapse or expand the primary (left) sidebar. With no panel open, opens the library. |
  | **Ctrl+Alt+B** | Collapse or expand the secondary (right) sidebar, the code editor. |
  | **Ctrl+J** | Collapse or expand the bottom panel (the timeline); with none open, opens the last take's. |
  | **Ctrl+K Ctrl+M** | Maximize the pane you last clicked in, or restore the layout. |
  | **Ctrl+Shift+M** | The same as Ctrl+K Ctrl+M, in one keystroke. |

  Ctrl+K Ctrl+M is VS Code's "maximize editor group". A sidebar shortcut pressed while a pane
  is maximized restores the layout and shows that sidebar. The toolbar's Library, MIDI and
  PERFORM buttons also bring a collapsed sidebar back.

## Controls (shared uniforms)

The bar under the toolbar holds the project's controls. Each one is a uniform that every node
in its scope can read by name, e.g. `uniform float speed` or `uniform vec2 drift`.

- **Kinds:**
  - **Slider** and **Knob** (`float`): drag a knob vertically. Double-click either to reset it.
  - **Toggle** (`float`): 0 or 1.
  - **Button** (`float`): 1 only while held.
  - **XY pad** (`vec2`).
  - **Text:** a line of text, not a uniform. A `// @segment {name}` line looks for what it
    says (see Segmentation). Type into it and press Enter (or click away) to apply.
- **Scope:** a new control is shared with all nodes. If you ctrl-click several nodes first, it
  is shared with just those. The purple chip on the card shows the scope. Click it to switch
  between "all" and the current selection. Hovering a card outlines the nodes it reaches. In the
  editor, the `uniforms:` row lets you add or remove the open node from each control's scope.
- **Editing:** ✎ edits the name and the min/max range. Renaming (on Enter) also rewrites the
  name in every shader that uses the control.
- **Saving:** controls are saved in `project.json`.

## Transport

The toolbar's transport is the clock for everything: shaders, modulators and (later) audio.

- **⇤** restarts at bar 1 (and `iTime` 0), **▶ / ❚❚** plays and stops. Stopping freezes
  `iTime`, the beat and every modulator.
- **BPM:** type a tempo, or click **TAP** in time (four or more taps average out).
- **Meter:** the `4/4` button cycles beats per bar from 2 to 7.
- The counter shows `bar.beat.sixteenth`, with a dot per beat.
- Shaders get `iBPM`, `iBeat` (beats since restart, fractional) and `iBar` (bars, fractional).
- Tempo and meter are saved in `project.json`.
- **LINK** joins an Ableton Link session (Live, Resolume, and others on the same network).
  Tempo, beat and play/stop are shared both ways; the button shows how many peers are
  connected. Visuals run 33 ms ahead of the Link clock to make up for display latency.
- **LIVE** shows how many tracks in Live have the Feedback Bridge plugin on them. While one of
  them is processing, the visuals follow Live's song position, tempo, meter and play state (see
  [Live: the Feedback Bridge plugin](#live-the-feedback-bridge-plugin)). Click it to keep the
  app's own clock instead (saved with the project).

## Modulators

Modulators are control nodes in the graph. Add them from **MODULATORS** at the top of the
library, then drag a modulator's teal **●** output onto any control card to route it.

- **Kinds:**
  - **LFO:** sine, triangle, saw, ramp or square, synced to the beat (1/32 note to 32 bars)
    or free in Hz, with phase offset.
  - **Envelope:** ADSR plus a gate length (H), all in beats so it follows the tempo. It
    retriggers every N beats, on **FIRE**, or when a Button or Toggle control turns on
    (cycle the trigger chip to `on <control>`).
  - **Steps:** a step sequencer. Click or drag in its plot to draw the steps.
  - **Random:** sample-and-hold noise, with glide between values.
  - **Audio band:** follows a frequency band of the audio input.
  - **Julia:** a feature of the Julia set z² + c, with c taken from an XY pad (`c = <pad>`
    chip), the same pad your fractal shader reads. `connected` is 1 while the set is in one
    piece; `tension` rises as c nears the Mandelbrot boundary; `period` is the cycle the
    critical orbit settles into. The orbit features step through the critical orbit z₁…zₙ
    along the beat (`1/16 each`, `8 steps`): `orbit angle`, `radius`, `x` and `y` make
    melodies, and `orbit alive` is a rhythm (1 until the orbit escapes). With `follow period`,
    an orbit that settles into a cycle plays that cycle instead, so the period sets the
    pattern length. The plot shows the orbit, the current step and c (orange).
  - **Notes:** plays notes from what you route into it. Each route is an input; its chip cycles
    `pitch`, `gate`, `vel` or `len` (new routes take the first free one). `len` is the note
    length as a fraction of the step; `dyn` sets how far velocity can fall (60% keeps quiet
    inputs audible). Pitch 0..1 spreads across
    the scale degrees from the low note up the range; notes play every N beats while the gate
    is above half, or `on change` of the quantised pitch. The `→` chip picks an instrument or
    a MIDI output port (to Live through a loopback port such as loopMIDI). Notes are made on
    the audio thread, so they're sample-accurate and identical in export. As a modulator, its
    output is the note envelope.
  - **Probe:** measures a node's image: brightness, red/green/blue, coverage, contrast,
    motion, centre x/y, or one of the shader's outputs (see `mainOutputs` under Shader
    format). Live it lags a frame or two; exports measure every frame exactly, and when probes
    drive audio the export renders the picture twice so the soundtrack follows it exactly.
  - **Script:** your own system, written in a few lines of GLSL (see Script modulators below).
- **Example:** `examples/julia-music` wires all of this together: a Julia set circling in and
  out of the Mandelbrot set plays its own orbit as a melody (angle → pitch, radius →
  velocity, rests where it escapes, patterns as long as its cycle). Tension sets note length
  and opens the filter, the period sets the oscillator mix, and probes on the shader's
  interior and the trails' motion shape the synth and reverb. The bright dot in the picture
  is the point being played. It's laid out for playing: the `path` script draws c's loop
  around the `seed` pad (its `radius`, `wobble` and `circle` knobs are in the bar), the look
  is on knobs (`view`, `hue`, `trail`, `swirl`), and Push's first page of encoders is the
  performance set: seed x/y, radius, wobble, glow, cutoff, space, trail. Page right for the
  rest.
- **Amount:** every modulator has an `amt` chip (output level). Drop another modulator's
  output on a modulator to drive its amount, e.g. a slow LFO swelling a fast one. Routes that
  would loop back are refused.
- **Settings:** click a chip to cycle it (shape, sync/free, trigger, ±1/0–1 range); drag a
  numeric chip sideways to change it.
- **Routing:** the control card gets a chip per route, such as `lfo1 +50%`. Drag the chip
  sideways to set the depth (a fraction of the control's range), double-click it to flip
  the direction, and × removes it. On XY pads, the `x`/`y` part picks the axis.
- **What you see:** the control shows your value plus a teal marker where modulation has taken
  it, and the footer reads `base → modulated`. Hovering a modulator outlines the controls it
  drives, and hovering a control outlines the modulators feeding it.
- **Export:** modulators are pure functions of the beat, so exports reproduce them exactly.
  Hand-fired and control-fired envelopes aren't recorded yet and stay silent in exports.
- **Views:** ALL, VISUAL and AUDIO each keep their own node layout; moving a node in one view
  doesn't move it in the others.

## Script modulators

When none of the built-in kinds fits, write the system yourself. Add **Script** from the
library: it starts as a bouncing ball, and its **edit** chip opens the file in the editor
(edits apply live; Ctrl+S writes `scripts/<name>.glsl`). A script is GLSL without textures:
floats, ints, bools, vectors, fixed-size arrays, `if`, loops and functions. Globals keep their
values between calls, so they are the script's state.

```glsl
uniform float coupling; // 0..3 = 0.8   a knob on the node; modulators can drive it
out float sync;         //              an output with its own ● port (up to 8)
float theta[8];         //              state
void init() { ... }     // optional: on load, when the transport restarts, and on `restart`
void update(float dt) { ... } // 1000 times a second of play, dt = 0.001
void plot() { point(x, y); }  // optional: the node's picture, -1..1
```

- **Predeclared:** `iTime`, `iBeat`, `iBPM`, `PI`, `TAU`, `rand()` (0..1, the same sequence
  every run), `hit(pitch, velocity)` and `point(x, y)`.
- **Notes:** `hit(pitch, velocity)` (both 0..1) plays a note through a Notes modulator set to
  `on hits`. Dragging a script onto a fresh Notes modulator sets that up for you. Hits are
  polyphonic (16 voices); `len` is in beats.
- **Routing:** each output has its own port. Drag a modulator onto the script to drive a knob;
  click the route chip's label to pick which one.
- **Editing:** edits keep the script running; globals that still exist keep their values
  (Restart starts over). See Tweaking numbers live below.
- **Where it runs:** on the audio thread (or the UI thread when no audio device is open), so
  hits are sample-accurate. The picture reads its outputs a frame later. Export runs the
  scripts once from the start and replays that run in both the picture and the soundtrack.
- **Limits:** no recursion, `out` parameters, matrices, structs or `switch`. Each `update` call
  may run about 60,000 instructions; a script that runs longer stops and shows why, until you
  restart it.
- **Example:** `examples/kuramoto` is Kuramoto sync with nothing built in for it: eight coupled
  oscillators, each playing a note when its phase wraps. A slow LFO raises their coupling and
  lowers it again, so a loose polyrhythm draws into flams, locks into one chord on the pulse,
  and comes apart. Its `sync`, `phase` and `pulse` outputs drive a ring of lights, the filter
  and the reverb.
- **More examples**, each a different idea for a script:
  - `examples/lorenz`: the Lorenz attractor as a melody. A note at the top of every loop
    around a wing (pitch from how high it climbed, register from the wing); the picture is the
    flight painted as it goes, and the sound pans with it. An LFO breathes `rho` across the
    edge of chaos, so the melody settles onto one note and breaks out again.
  - `examples/automaton`: a cellular automaton as a step sequencer. Sixteen cells, a playhead
    in 16ths, the next generation every bar by `rule` (90, 30, 110, 184...); the picture is the
    history scrolling down, so you watch the score you've played.
  - `examples/ecology`: predator and prey (Lotka-Volterra) as two devices on two tracks. The
    meadow script runs the model and plays the rabbits; its foxes output drives the den
    script's knob, which plays the bass. One script playing through another.
  - `examples/gray-scott`: reaction-diffusion read like a music box. The gardener script
    walks feed and kill through four seasons and drips in seeds; the shader reports how much
    pattern sits under four points on the playhead, probes carry that back into the script,
    and it plays where the playhead crosses into pattern. A lookup node recolours the ink
    through a colour ramp node wired into its iChannel1 (`amount`, `shift`, `spread`).
  - `examples/phase`: Piano Phase. Two players, one twelve-note figure; the second drifts a
    note ahead, locks in step for `hold` bars, and drifts on. Two rings of the figure turn
    against each other and click into place at each lock.

## Tweaking numbers live

In the code editor, hold **Ctrl** over any number in a shader or script: it's outlined. Drag
left or right to change it while the picture and sound follow (**Shift** for fine steps);
let go and the new value is written into the code (Ctrl+Z undoes it). Shaders don't
recompile while you drag, so even heavy ones stay smooth.

When a number turns out to matter, press **Alt+K** with the cursor on it (or while holding
Ctrl over it) and it becomes a knob, ready for modulators:

- `float r0 = 0.32;` becomes the knob `r0` (the line goes away; in a script, a global like
  that becomes `uniform float r0; // 0..1 = 0.32`).
- In a script the knob also appears in the control bar (labelled with the script's name), so
  Push, MIDI and XY pads work on it. Alt+K on an existing `uniform float` line puts that knob
  in the bar without changing the code.
- Any other number becomes a knob named after what it's assigned to (`col_k`), or `k`.
- The range is 0 to about twice the value; change it on the control card.

**Stepping per feedback pass (ADR-80):** ✎ on a knob, slider or XY pad has a **step** field.
The step is added to the control's value on every feedback pass, wrapping around within its
min..max (a pass is a frame: each frame, every feedback loop reads its last output once more).
For example, a silhouette goes through an HSV node with a hue control `h` (0..1) into a feedback
node that scales its last frame up. With `h`'s step at 0.012, every new layer of the trail gets
the next hue, so the silhouettes come out as a rainbow. The step adds on top of modulation,
starts again at ⇤ (restart), and runs once per frame in exports too, so they match. The card
shows the stepped value.
- If the HSV node is inside the feedback loop instead, a fixed hue shift already compounds on
  every pass (older layers are shifted more times), with no step needed.

**Arranging controls (ADR-77):**
- **Moving:** drag a card by its name to move it within the bar, into a group, or onto a node
  in control mode.
- **Groups:** shift-click cards to pick them, then **group (n)** in the toolbar. A group is a
  rounded box in its colour with a legend bar across the top. Its cards wrap inside it and it
  stays together in the bar. Click its dot for another colour, double-click its name to rename
  it, and × ungroups. Drop a card on a group to add it, or on bare bar space to take it out.
- **Control mode:** ⊞ in a node's header turns its body into a panel of controls. Drag cards
  onto it to move them off the bar, and drag them back onto the bar to return them. The ⊞
  shows how many it holds while the node shows its picture. Deleting the node sends its
  controls back to the bar.
- **Node size:** drag a shader node's bottom-right corner to make it wider or narrower (the
  preview keeps the project's aspect ratio). Double-click the corner for the usual size.

**Following a lighting console** (ADR-89): **← DMX in** in a control's ✎ panel makes it follow
a DMX channel arriving over Art-Net or sACN: type `universe/channel` (channels 1..512), and
**16** reads that channel and the next as 16-bit. The channel's 0..255 maps across the
control's min..max each frame. The listener (ports 6454 and 5568) starts the first time a
control uses it; if another app has the port, the status line says so.

**XY pads from two knobs:** Shift-click two knob or slider names in the bar, then **make XY
pad** in the toolbar. The first becomes x, the second y. Modulation, MIDI mappings and script
knobs move over, and shaders are rewritten to read `pad.x` / `pad.y` (or `mix(min, max,
pad.x)` when the ranges differ), so nothing jumps. Ctrl+Z undoes it.

Editing a script no longer restarts it: variables that still exist keep their values, so a
locked Kuramoto group stays locked while you tweak it. **Restart** starts it over.

## MIDI

**MIDI** in the toolbar opens the MIDI panel (in place of the library). Every MIDI input is
opened automatically and devices are picked up when plugged in.

- **Learn:** click **MIDI learn**, click a control card (or a target in the panel's list:
  play/stop, restart, tap, tempo, fine, background, audio, modulator amounts, envelope fire,
  snapshots), then move a hardware control. Knobs, faders, endless encoders (all three common
  relative encodings), 14-bit CC pairs, notes and pitch bend are recognised. XY pads learn x,
  then y. Mapped cards show a `MIDI` badge.
- **Mappings** are saved per project, keyed by device, channel and message. Each row has:
  - **mode:** absolute, or a relative encoding;
  - **steps** (relative): 64, 128, 512 or 2048 clicks for the full range; holding a control
    mapped to *fine* makes steps 8× smaller;
  - **takeover** (absolute): *jump* follows the hardware as soon as it moves; *pickup* waits
    until it reaches the current value;
  - **any device / this device:** whether the same message from another device also works;
  - **×** removes it.
- **Feedback:** mapped faders, buttons and pads get their values and LEDs sent back (only on
  change, at most ~30 times a second per control).
- **Snapshots:** eight slots of control values. Click to recall, ctrl-click to store, or map
  them to pads.
- **Clock out:** the *clock* chip on an output sends it MIDI clock (24 ppqn) and start/stop,
  following the transport (and Link).
- **Push 2:** **Map Push 2** puts encoders 1-8 on the control bar a page of eight at a time
  (**Page ◀ ▶** on Push steps through; the cards show E1..E8 and the bar scrolls to them;
  click a card's E chip to bring its page). Touching an encoder lights its card; the buttons
  under the display press toggles and buttons or reset a knob. It also sets up the tempo
  encoder, Play/Tap/New/Shift, snapshot pads, envelope pads, audio pads and background pads
  (ADR-19, ADR-60). Other controllers can use the same pages: learn *encoder N (page)* and
  *next/previous page of controls* in the MIDI panel. Quit Live first: Windows lets only one app open a MIDI port.
- **Push 2 display:** while Live is closed, the display shows the node whose control you
  last turned (live), the bar position and tempo, and the eight encoders' targets and values.
- **Audio files from MIDI:** next/previous file steps through `<project>/audio/`.

## Library

**Library** in the toolbar toggles the preset panel. Click a preset to add it to the graph.
The new node is fed by the selected node, and feedback presets (marked ↻) are wired into
themselves. Most presets keep their tweakables as `const`s at the top of the shader.

For colour, **Color → HSV Adjust** shifts hue, saturation and value; **Color → Color Ramp**
maps brightness (or a channel, or hue) through four colour stops; **Generate → Gradient Ramp**
draws a linear, radial, angular or diamond gradient through four stops.

**Search:** the box at the top of the panel searches everything in it (modulators, scripts,
devices, audio nodes, plugins and shader presets) by name, group and description. Every word
you type has to match somewhere. Results replace the sections and show their full path, e.g.
`FILTER › BLUR & SHARPEN › Blur`, with names that start with what you typed first. Click one to
add it, or press Enter for the first. The × in the box clears it.

**Groups:** within the shader categories, presets are grouped under small headings (Generate:
Patterns, Noise, Fractals, Light; Video: Sources, Motion, Effects; Color: Adjust, Map, Reduce;
Composite: Blend, Key & Mask; Transform: Geometry, Distort, Glitch; Filter: Blur & Sharpen,
Edges, Lens & Screen; Feedback: Trails, Simulations).

**Motion and glitch presets:**
- **Video → Motion → Optical Flow ↻** measures where things in iChannel0 move (Lucas-Kanade on
  a 5x5 patch, against its own last frame). Red and green are the motion, 0.5 = still (`SCALE`
  sets how far a pixel per frame reads), and its outputs give the average speed and direction
  for probes. Wire it into **Transform → Distort → Displace**'s iChannel1 to push a picture
  along the motion, or into **Flow View** to see it as colour (hue = direction).
- **Transform → Glitch → Pixel Sort ↻** sorts runs of pixels by brightness, 8 swap steps a frame
  (`STEPS`), so the sort spreads as you watch. Pixels outside `LOW`..`HIGH` stay put and split
  the runs. `VERTICAL` and `REVERSE` change the direction, and `REFRESH` restarts that share
  of rows from the picture every frame (raise it for video).

Every section of the panel (Modulators, Scripts, Devices, Audio Nodes, VST3 Plugins and each
shader category) starts closed: click its header to open it. **▾ expand all** and **▸ collapse
all** stay at the top while you scroll. Which sections are open is remembered per project
folder (in `%APPDATA%/feedback/library-sections.json`, not in the project, so it isn't undone
and doesn't need saving).

**→ Library** in the editor saves the current node to `<project>/library/<name>.glsl`, and it
then shows up under *Project*. Two special comments are recognised: the first `//` line becomes
the description, and `// @self N` wires a new node's output into its own `iChannelN`.

## Audio

The audio card at the start of the control bar takes input from **Mic** (the default input
device) or **File…** (wav, mp3, flac, ogg, aac/m4a and more). A file plays through the default
output with play/pause, loop and seek.

- **Audio band** (in *Add control*) adds a slider driven by an Audio band modulator at 100%
  depth, so it follows the level of a frequency range between its min and max. New ones cycle
  through bass, lowmid, mid, high and air. Tune the band on the modulator node; with an Audio
  band modulator selected you can also drag across the spectrum to set its range.
- **`iAudio`** is a texture available to every shader, laid out Shadertoy-style: row 0
  (`y = 0.25`) is the spectrum, linear from 0 to about 12 kHz, and row 1 (`y = 0.75`) is the
  waveform. See the Audio presets.

## Live: the Feedback Bridge plugin

A VST3 (and CLAP) plugin for Live that sends a track's audio, its MIDI and Live's transport to
the app through shared memory, so the visuals can follow a song made in Live. It never waits on
the app: with the app closed, or stalled, Live plays on as if the plugin weren't there.

- **Two plugins** come in one file:
  - **Feedback Bridge** (an audio effect): put it on any track, a group or the master. It
    passes the audio through untouched.
  - **Feedback Bridge MIDI** (an instrument that makes no sound): put it on a MIDI track to
    send the track's notes and controllers. Live doesn't give MIDI to audio effects.
- **Installing:** `.\plugin\bundle.ps1` builds them into `target\bundled`. Either run
  `.\plugin\bundle.ps1 -Install` from an administrator PowerShell (it copies them into
  `C:\Program Files\Common Files\VST3`), or in Live's Preferences → Plug-Ins switch on
  **Use VST3 Plug-in Custom Folder**, pick `target\bundled` and rescan. They're under
  Plug-Ins → Feedback.
- **Clock:** while a bridged track is processing, the transport follows Live (see **LIVE** under
  Transport), so `iBeat`, `iBar`, `iTime` and every beat-synced modulator are on Live's
  timeline, including loops and jumps. `iTime` is Live's song position in seconds.
  - The audio engine follows it too: the app's sequences, recorded MIDI and beat-synced sound
    sit at the same point in the song as Live, with LINK on or off. (Link on its own only
    shares tempo and the beat within a bar; it can't say where the song is. The plugin can.)
  - **Lining up with the sound:** the visuals are drawn for when Live's audio reaches the
    speakers, assuming 10 ms of output latency. If yours differs (Live shows it in Preferences →
    Audio), set `"live_latency_ms"` in `%APPDATA%\feedback\settings.json`.
- **Audio:** the AUDIO card's **Live** chip listens to the bridged tracks. Its footer has a chip
  for **all** of them (summed) and one per track. Click a chip to listen to that track;
  double-click it to name the track. The name is kept in the plugin, so it's saved with the
  Live set.
- **One track per band:** once a track is bridged, an Audio band modulator shows a **← card**
  chip. Click it to follow one track instead (**← Live · Drums**); click again for the next
  track, and back to the card. So the kick can drive one control while the vocal drives
  another, whatever the card listens to.
- **MIDI:** each track's MIDI arrives as an input called `Live · <track>`, for MIDI learn,
  mappings and the instruments' MIDI menus.
- **Sending controls to Live:** any control can send its value as MIDI CC, so whatever moves
  it (a modulator, MIDI, a script, the audio) can move any parameter in Live.
  - **Once:** make a loopback MIDI port, either in Windows MIDI Settings (Windows 11's MIDI
    Services: add a loopback endpoint) or with loopMIDI. In Live's Preferences → Link, Tempo &
    MIDI, switch on **Remote** for its input.
  - **Per control:** ✎ on the card, then **→ Live (MIDI CC)**. It picks a port with "loop",
    "live" or "feedback" in its name and the next free CC from 20. Click the port to pick
    another, **ch** for the channel, type the CC, and **14** for 14-bit (CC pairs `n` and
    `n + 32`, smoother; in Live set the mapping's mode to 14-bit).
  - **In Live:** press Ctrl+M, click the parameter, then move the control (or click **send**),
    and Ctrl+M again. The value sent is the control's value after modulation, scaled from its
    min..max to the parameter's range in Live.
- **Without Live:** `cargo run --release -p feedback-plugin --example fake_host -- 30 120 Drums`
  loads the plugin in a stand-in host and plays it a beat in real time (needs a release build of
  the plugin).

## 3D worlds

A **World** node holds a 3D world and draws it from its active camera. Its picture goes on
like any node's: into effects, feedback, tracks, BG, OUT, NDI and export. Library → **3D** adds
one: **World: stage** (a floor, back wall, stage, LED wall, pillars, a ball, three lights and
two cameras) or **World: empty** (just a camera). Units are metres, with Y up.

- **The pane** shows the world through the editor's own camera, with a floor grid, a cross for
  each light and the viewing cone of each camera (the active one in blue):
  - drag empty space to orbit; Shift-drag or right-drag to pan; the wheel zooms
  - click an object to select it (its axes are drawn); drag it to move it across the floor, or
    Shift-drag to move it up and down
  - **editor ▸ camera** in the pane's header switches to the node's own picture
- **The right panel** (with the World node selected):
  - **ADD**: box, plane, sphere, cylinder, point light, sun, camera
  - **ACTIVE CAMERA**: which camera the node's picture comes from
  - **WORLD**: ambient light and background
  - **OBJECTS**: click to select
  - **SELECTED**: drag a number sideways to change it (position, rotation, scale, colour,
    brightness, field of view, roughness, range). For cameras, **← view** puts the camera
    where the editor's view is and **look through** does the opposite. There are also
    **duplicate** and **×**.
- **◇ beside a property makes it a control**: a knob over the property's range, set to its
  value, which then drives it (◆). From there it's like any control: modulators, audio bands,
  MIDI, scripts, takes and scenes, and Live all move objects, lights and cameras. Click ◆ to let go.
- **Camera paths:**
  - **+ path** adds a path with one key where the editor's view is.
  - With the path selected, **+ key from view** adds a key at the view, after the selected key. Each key in the list can be looked through, set from the view (**← view**) or deleted (**×**).
  - **open / closed loop** joins the last key back to the first.
  - Keys can be dragged in the pane (Shift: up and down).
  - The path goes smoothly through its keys and is travelled at an even speed, easing the turn and zoom (field of view) from key to key.
- **A camera rides a path:** under **rides**, pick the path instead of **fixed**.
  - **bars** is how long one trip takes on the transport's beat, starting at **start bar**. It either **loops** or goes **once, then holds**.
  - With **bars** at 0, the camera sits at **along** (0..1). Make that a control (◇) to drive it with a knob, an LFO, the timeline's keyframes or Live.
  - The stage starter has one: **dolly1** sweeps across the front in 8 bars.
- **Cutting between cameras:** click a camera under ACTIVE CAMERA. **◇ as control** turns the active camera into a control (0, 1, 2... in camera order). Cuts then go into takes, scenes and the timeline, and MIDI or a modulator can cut.
- **Stage light** (ADR-86): ADD has **beam**, **wash**, **laser**, **LED strip**, **LED screen**
  and **group**. Fixtures face along their -Z, so a fixture's yaw is its pan and its pitch its
  tilt. New ones hang 5 m up, aimed at the floor.
  - **Beam and wash heads** throw a cone of light: **zoom** is the beam's angle (a beam under
    10°, a wash 30° and up) and **softness** its edge. They light the surfaces they hit, and in
    **haze** (WORLD) they show as shafts: brighter where they point toward the camera, with the
    haze drifting through them. They stop at the floor.
  - **Lasers** draw beams in a pattern (**fan**, **cone**, **sheet**, **wave**) with a number of
    **beams**, a **spread** and a **speed** in turns per bar. They show more in haze.
  - **LED strips** are a row of pixels along their local X (**length**, **pixels**). Their colours
    come from the fixture's colour (**solid**), a **gradient** to an end colour, or **from** any
    node's picture: sampled along a line across it (**from u/v**, **to u/v**; v runs up). A
    shader then plays the strip.
  - **LED screens** show a node's picture (**shows**). Their size is the scale's x and y.
  - Every fixture has **brightness** (the dimmer) and **strobe** (flashes per second), and a
    colour.
  - A **group** moves its member fixtures together. It adds **pan** (yaw) and **tilt** (pitch),
    spread across the members first to last (**pan spread**, **tilt spread**), multiplies their
    **brightness** and colour, and runs a **chase**: a wave of brightness through the members,
    as strong as **chase**, at **chase phase**. Drive the phase with an LFO to run it. Click
    fixtures under **members** to add or take them out.
  - Like everything else, any of these can be a control (◇), haze included.
  - The stage starter has a rig to start from: a truss with six beam heads fanned by a group,
    a wash, two lasers and two LED strips along the stage front, in light haze.
  - Light from the world is high dynamic range, so a Glow node after the World node blooms
    the beams and lasers.
- **Smoke** (ADR-87): **+ air** adds the box smoke lives in (**width**, **height**, **depth**;
  smoke fades over its **lifetime** and sinks or rises at **rise**).
  - **+ fog machine** blows a jet of thick smoke, **+ hazer** a slow, even fill, **+ fan** wind
    without smoke, each along its facing, at its **output** (0..1, the fog button), **blow**
    (speed, m/s) and **size**.
  - The air is simulated on the GPU: smoke drifts, swirls around and fills the room, stopped by
    the floor and walls of the box and open at the top. Beams and lasers show it on top of the
    even **haze**, so a fog burst lights up where the beams cross it.
  - It's stepped 30 times a second from the transport: it starts again when the transport goes
    back to the start, and the same take gives the same smoke. Make **output** a control (◇) to
    fire the fog machine on the beat or from MIDI.
  - The stage starter has an air box with a fog machine on the stage and a hazer at the side.
- **Real lights** (ADR-88): LED strips can drive real ones. In the World node's right panel,
  **REAL LIGHTS**:
  - **+ raw UDP**, **+ Art-Net**, **+ sACN** or **+ DDP** adds an output. Click its address to
    type `ip:port` (sACN: leave empty for multicast).
  - Per output: **order** (the colour byte order; BGR is the default for SK9822), **gamma** (1 =
    linear, as drawn), **max** (a cap on every channel, a power limit for home-built strips;
    0.6 to start), **delay ms** (holds the lights back to line up with sound and screen), and
    **on**/**off**. Art-Net and sACN have a first **universe**.
  - Select a strip: **sends to** picks the output. Then **strip id** (raw UDP), **+ universe**
    (Art-Net, sACN: 170 pixels a universe, running on into the next) or **start pixel** (DDP),
    and **forward**/**reversed** for strips wired from the other end.
  - What's sent is what's drawn: solid and gradient colours, colours sampled from a node, the
    dimmer, strobe, groups and chases. Strips coloured from a node are read back from the GPU
    with the frame (about 16 ms later than the picture; use **delay ms** on faster paths to
    match).
  - **blackout** turns every real light off; they also go dark when the app closes or the
    project changes.
  - **Raw UDP** is for the user's SK9822 firmware. Each strip is one datagram per frame:
    `[strip id][pixel count, 2 bytes big-endian]`, then 4 bytes per pixel, `[brightness 0..31]`
    and the colour bytes in the output's order. With **5-bit HDR** on, dim pixels use a low
    brightness and keep full colour resolution, so fades stay smooth; off, the brightness is
    31 (0 for black).
- **Moving heads, washes and pars over DMX** (ADR-89): select a beam or wash, **sends to** an
  Art-Net or sACN output. Then set the **+ universe**, the **DMX address**, the channel layout
  (**moving head 16-bit (11 ch)**: pan, pan fine, tilt, tilt fine, dimmer, strobe, R, G, B, W,
  zoom; **moving head 8-bit (9 ch)**; **RGBW par**; **RGB par**: dimmer, R, G, B, strobe;
  **dimmer**), and the head's calibration.
  - **Calibration:** **home pan** and **home tilt** are the yaw and pitch it points at with
    pan and tilt centred (by default straight down: tilt -90), and **pan range** and **tilt
    range** are what the full range covers (540 and 270 by default).
  - The real head then follows the drawn one: its aim, dimmer (under the output's max), strobe,
    colour (white taken out for RGBW) and zoom, groups and chases included. All heads on a
    universe go out together as one 512-channel packet.
- **Models** (ADR-89): **+ model…** imports a glTF file (`.glb`, or `.gltf` with its files) into
  the project's `models/` folder and places it. It's drawn with its own colours, tinted by the
  object's colour, lit like everything else and picked by its bounds. Truss, stages, set pieces.
  Base colour textures are drawn too.
- **Gobos** (FU-66): on a beam, **gobo** picks **dots**, **breakup**, **lines**, **star**,
  **ring**, or **from** a node (its brightness; up to four node gobos per world), and **gobo
  spin** turns it (turns per bar; a control can drive it). The pattern shows in the beam's
  haze and where it lands.
- **Shadows** (FU-66): the four brightest spots get shadow maps. Their light stops at whatever
  is in the way, on surfaces and in the beam (a board halfway down cuts the beam below it).
- **Light scripts** (FU-66): on a group, **light script → + script** opens the code editor in
  the inspector with a `light(i, n)` function, run every frame for each member (`i` its place,
  `n` how many). It sets any of `pan`, `tilt` (degrees, added after the group's own), `dimmer`
  (multiplied), `red`, `green`, `blue` (replacing the colour) and `zoom`. `iBeat`, `iTime`,
  `iBPM`, `rand()` and globals (state per member) work as in script modulators; errors show
  under the editor with their line. Real heads follow what the script does.
- **GDTF and MVR** (FU-66): **+ GDTF/MVR…** imports a `.gdtf` fixture (every DMX mode becomes a
  layout to choose in the head's patch, with the fixture's real pan, tilt and zoom ranges and
  beam angle; channels a head doesn't drive, like gobo wheels, hold their defaults and the
  shutter stays open unless strobing) and places one head. An `.mvr` places, aims and patches
  every fixture in it (from its matrix and DMX address) on the first Art-Net or sACN output,
  or on a new Art-Net output that starts off.
- **Smoke** (FU-66, ADR-91): the fog machine puts out thick fog, drawn as a volume after the
  scene: it stops at the nearest surface, hides what's behind it as it thickens, and is lit
  by every light in its colour. Point lights, suns and the room light it all around them;
  spots light it only inside their cones, with their gobos and shadows, so beams stand out
  where the fog rolls through them. **swirl** on the air curls it (vorticity confinement), and
  **glow** sets how much the room's ambient light shows it. Point lights, suns and the
  ambient light also glow in the haze.
- The world is saved inside `project.json` with its node, and undo covers it.
- **Cost:** about 200 objects with 8 lights at 1080p take 1.2 ms of render work (median, RTX
  3050 Ti), with 4x anti-aliasing.
- **Example:** `examples/light-show` puts it together: six 144-pixel SK9822 strips (strip ids 1
  to 6) coloured from a pattern node and patched to a raw UDP output, six scripted heads with
  gobos and shadows patched to Art-Net, lasers, an LED screen, textured speaker models, fog and
  haze, a dolly camera, and Glow after. The fog machine blows across the stage under the heads
  in bursts (the `fog` control, eight beats on and eight off from the `fog bursts` LFO), over a
  low haze, so you can watch the beams catch it. Both outputs start off: set the raw UDP output's
  address to your boards, set each strip's length, and turn it on. `rig/demo-rig.mvr` is a
  made-up two-fixture rig to try **+ GDTF/MVR…** on.

## Audio engine and instruments

The app runs its own real-time audio engine. It plays the audio card's file, and runs
instruments and effects placed in the graph.

- **Audio nodes:** **AUDIO** in the library adds a native Synth, Filter, Delay, Reverb, Drive
  or Gain.
  - Drag a node's pink output to an effect's input to chain them. Adding an effect while an
    audio node is selected does this for you.
  - **OUT** sends a node to the speakers.
  - Instruments have a **MIDI** chip to pick their input (all ports, one port, or off). They
    default to a connected keyboard.
- **Parameters:** drag a parameter chip sideways to change it; double-click resets it.
  Ctrl-click turns it into a control: it then appears in the control bar, where MIDI, LFOs and
  snapshots can drive it. Add shader nodes to that control's scope and the same value moves the
  picture too.
- **Plugins:** **VST3 PLUGINS** in the library lists installed VST3 and CLAP plugins.
  - VST3 plugins are found in `C:\Program Files\Common Files\VST3` (the standard place),
    `C:\Program Files\VSTPlugins`, `C:\Program Files\Steinberg\VSTPlugins` and
    `%LOCALAPPDATA%\Programs\Common\VST3`; CLAP in the CLAP folders. **rescan** picks up
    plugins installed while feedback is running.
  - **Edit** opens the plugin's own window.
  - After you turn a knob in that window, the node shows that parameter; ctrl-click it to make
    it a control. CLAP nodes list their first parameters as `↑` chips instead.
  - Plugin states are saved in `plugins/` next to `project.json`.
  - Loading big instruments takes a few seconds.
- **Timing:** the audio engine keeps the transport and Ableton Link. Visuals are drawn for the
  moment the sound is heard, so audio output latency doesn't put them out of sync.
- **Audio card ⚙:** output device, microphone, and **exclusive mode**. Exclusive mode gives
  about 12 ms of latency instead of about 40, but takes the device away from other apps,
  Live included.
- **Analysis sources:**
  - **Out** analyses the engine's own output (synths, plugins).
  - **System** analyses everything Windows plays, e.g. Live running alongside.
  - Drag an audio node's output onto an Audio band modulator to make that modulator follow
    just that node.

## Devices and tracks

A **device** is a group of nodes (shaders, modulators, instruments and effects) with a face:
its controls. Every device is a **track**, and the tracks are mixed, picture and sound.

- **TRACKS** (next to ALL / VISUAL / AUDIO) swaps the graph for the tracks: a column per
  device with its picture, **opacity** and **blend** (normal, add, screen, multiply, lighten,
  difference), **volume** and **mute**, and its controls. **MIX** at the end is every track's
  picture over the ones before it; put it on **BG** or **OUT**. It's the `mix` node in the
  graph, so NDI and export work on it too.
- **+ make a device** groups the nodes you ctrl-clicked (two or more), or everything not yet
  in a device. Its picture is the end of its chain; its face is the controls that belong to
  it. Double-click a track's name to rename it; **×** ungroups it (the nodes stay).
- **Focus:** click a track and the control bar (and Push's encoder pages) show just its
  controls. Click it again for everything.
- **Order:** drag a track's **⠿** grip sideways over another track to move it. Later tracks
  are blended over earlier ones; the order is saved with the project.
- **Modulation and MIDI:** **~** beside opacity or volume lists the modulators; pick one to
  route it (the chip under the fader sets depth like a control's). In MIDI learn, click a
  fader or **mute** and move a hardware control. Volume stays smooth (ramped per audio block).
- **→ library** on a track saves the device to your library. Under **DEVICES** in the
  library panel, click one to add it to any project as a new track. Its controls are renamed
  if the project already has them (`seed` becomes `seed2`, and its shaders follow).
- A saved device is a small project folder, so you can open one as a project, and any
  project folder dropped into the library's `devices/` loads as a device.

## Script library

**→ Library** in the script editor saves the script to your library. **SCRIPTS** in the
library panel lists the built-ins (bounce, kuramoto, path) and yours; click one to add it as a
Script modulator. The library lives in `%APPDATA%/feedback/library/` (`scripts/` and
`devices/`) and is the same in every project. Your scripts and devices have **rename** and
**×** (click twice; it moves to the library's `trash/` folder), and **open folder** on SCRIPTS
and DEVICES opens the folder. Saved devices list their controls under their name. Messages
from every action appear in the status bar along the bottom of the window.

## Performing and recording

**PERFORM** in the toolbar opens the performance panel.

- **Takes:** **● Record take** restarts at bar 1 and records until you press it again (or a
  MIDI control mapped to *record take*).
  - It records control moves (mouse, MIDI, snapshots, scenes), envelope fires, the background
    node, notes played into instruments and, when the audio source is Mic, the microphone.
  - **▶** plays a take back: the controls move as recorded and the instruments replay the
    notes.
  - **edit** opens the take in the timeline drawer below the graph. Each control is a lane:
    click to add a keyframe, drag one to move it in time and value, ctrl-click to delete it.
    **step**/**glide** chooses whether values jump or slide between keyframes.
- **Scenes:**
  - Ctrl-click a slot to store the current control values, background node and audio position.
  - Click a slot to launch it now, on the next beat or on the next bar (the *launch* chips).
  - Scenes can be mapped to MIDI pads.
- **Arrangement:** pick a scene slot, then click bars to place it. With **song mode** on, the
  scenes launch as playback reaches their bars.
- **Cues:** **+ cue here** marks the audio file's current position; click a cue to jump there
  (also mappable). Ctrl-click removes one.
- **Export:**
  - **Replay** picks what's rendered: live values, a take, or the song. Each frame shows
    exactly the recorded state at its beat.
  - **Soundtrack: render the audio graph** renders the built-in instruments and effects, the
    file and the take's notes offline, muxes the result, and drives the audio-reactive parts
    from it.

## Export

**Export…** in the toolbar renders one node offline into `<project>/exports/`.

- **Deterministic:** time steps exactly 1/fps per frame from zero, and feedback starts empty,
  so the same project always exports the same frames.
- **Controls and audio:** controls hold their current values. If an audio file is loaded,
  audio bands and `iAudio` are re-analysed from the file at every frame, and the audio is
  muxed into the MP4.
- **Settings:** resolution (separate from the preview), 24/30/60 fps, and duration (defaults
  to the audio file's length).
- **MP4** needs ffmpeg (`winget install Gyan.FFmpeg`, or point `FFMPEG` at `ffmpeg.exe`). It
  uses NVENC when the GPU supports it, libx264 otherwise. Without ffmpeg you get a PNG
  sequence.
- **Save still** writes a node's current live frame at full project resolution.

- **Formats:** MP4 (H.264), ProRes 422 HQ, ProRes 4444 with alpha, HAP, HAP Alpha, or image
  sequences (PNG, PNG with alpha, 16-bit PNG, EXR). Alpha and 16-bit/EXR come straight from
  the node's float texture. **snap to bars** rounds the duration to whole bars for loops.
- **Still at export size** re-renders a still at the chosen resolution, with two seconds of
  warm-up so feedback nodes look as they do live.
- **Zip project** packs the project folder (minus `exports/`) into a zip.

## Video in

Any shader can take a picture from outside: add one line and it gets `iVideo` (and
`iVideoResolution`, zero until the first frame arrives). Library → **Video** has ready-made
**Image**, **Camera**, **Video File**, **NDI In** and **Spout In** nodes that fit the picture to the
frame (`FIT`, `MIRROR`, `ZOOM`), plus **Motion** (lights up what moved, and reports motion per
side for probes), **Slit Scan** and **Chroma Key**.

```glsl
// @video camera              the first camera (camera:1, or camera:<part of its name>)
// @video file:clips/a.mp4    a video file, relative to the project, looping in real time
// @video image:pics/a.png    a picture (PNG, JPEG, BMP, GIF, WebP), reloaded when the file changes
// @video ndi:PC (OBS)        an NDI source on the network (ndi alone: the first found)
// @video spout:TDSyphonSpoutOut   a Spout sender on this PC (spout alone: the active one)
```

- Above the code of a video node, a row shows what it's getting (or why not), **source ▾**
  lists the cameras, NDI sources and Spout senders found, and **file…** picks a video or
  picture file. Picking rewrites the line; Ctrl+S saves it with the shader.
- **Drop files on the graph** (from Explorer) to add an Image node per picture and a Video File
  node per video, at the pointer and named after the file.
- Pictures keep their transparency (the Image preset fits them inside the frame with
  transparent bars) and work with `// @segment` like any video. Animated GIFs show their first
  frame (FU-58).
- Each source runs on its own thread and only hands over its newest frame, so a slow camera
  or network never slows rendering. Sources stop a few seconds after no node uses them.
- Cameras and files use Windows' own decoders (H.264, HEVC, MJPEG...), so nothing else is
  needed. NDI needs an NDI runtime (as for NDI output). Spout works with TouchDesigner,
  Resolume, OBS's Spout plugin and others.
- Files play their picture only, on their own clock (FU-42).
- **Video examples:**
  - `motion-orchestra`: play by moving. Left of the camera plays the bass, right an
    arpeggio, the bottom a drum, reaching up a shimmer; still is silent.
  - `time-painter`: slit-scan photography; a script sweeps the slit across the room,
    freezes it on beats and plays where it is.
  - `tape-loop`: a video file (a bundled procedural loop) cut up to the beat: an editor
    script picks one of six looks every 16th and each cut plays a note.
  - `remote-mix`: camera, NDI and Spout as three tracks, crossfaded by a VJ script.

## Segmentation

A node with a `// @segment` line finds things by name in the picture wired into its
iChannel0 (a camera, a video file, an Image node, any other node) and gets `iMask`, a mask of
every instance of those prompts. `iVideo` is the frame each mask was made from, so the two
stay in step. A node with a `// @video` line as well segments that source directly instead.

```glsl
// @segment {who}                a text control's text: type the prompts into the control bar
// @segment person; red cup      or prompts written out, separated by ; or ,
// @segment {who}; red cup       or both
// iMask.r  coverage, 0..1 with soft edges
// iMask.g  which instance: int(g * 255.0 + 0.5), 1.., stable while it's tracked
// iMask.b  which prompt:   int(b * 255.0 + 0.5), 1.. in the order written
```

- Library → **Segment** (fed by the selected node, like other presets, and each with its own
  text control, `prompt`, `prompt2`... holding "person"):
  - **Segment Mask** is white where something was found; wire it into a composite's mask
    input.
  - **Segment Cutout** keeps only the found parts.
  - **Segment Preview** tints and outlines each instance.
  - All three report amount, x, y and top as outputs for probes and scripts.
- **Composite → Masked Blend** blends iChannel1 over iChannel0 only where iChannel2 (the
  mask) is bright, or only outside it with `INVERT`.
- **One-time setup:** the local pipeline runs in Python on your NVIDIA GPU. Run
  `segment\setup.ps1` (about 3 GB). Until then the node's row says it isn't set up. Models
  download the first time a node segments.
- **What the row shows:** the prompts, what's found (`person ×2`), masks per second and the
  pipeline.
- **How it finds things:** YOLOE-26 finds the instances (open vocabulary). A leading colour
  word ("red car") is also checked against the colour inside each mask. Instances keep their
  number from frame to frame by overlap, and up to 8 are tracked.
- **Faces and hands:** YOLOE barely knows faces or hands as objects, so the prompts `face`
  and `hand` (or `faces`, `hands`) go to MediaPipe's face and hand landmarkers instead. A
  face is its oval (forehead to chin) and a hand is its outline with the fingers. They're
  found on the whole frame and around each person, so they work at webcam distance and
  across a room, and mix with other prompts (`face; hand; person`). Faces in profile aren't
  found (ADR-75).
- **Changing prompts:** typing into the text control (or editing the line) switches the
  running pipeline to the new prompts in about half a second; only a new picture or a first
  run starts one (a few seconds). Nodes with the same picture and prompts share a pipeline.
- **Cost:** a wired picture is read back from the GPU only when the pipeline is ready for
  another, and a picture that holds still goes to it once a second (ADR-76).
- **Coming later:** remote pipelines that ship the work to a GPU server, and click
  refinement (ADR-71, FU-44 to FU-48).
- **Example:** `spotlight` cuts you out of the camera and puts you in front of two lamps that
  follow you and widen as you come closer, with an echo of your outline behind you.
  `silver-ramp` blacks out the people in a picture and washes the rest with a white, silver
  and blue ramp that glitters in the silver and glows in the blue, keeping faces and hands
  as they are. The ramp is its own node (`angle`, `silver_at`) wired into the wash's second
  input: wire any picture there instead, and the wash glitters where it's silvery and glows
  where it's blue.

## Claude pane

**Claude** in the toolbar opens a pane right of the graph running [Claude Code](https://claude.com/claude-code)
(the `claude` CLI, which must be on PATH) with the project folder as its working directory, so
you can ask it to write or change shaders and scripts while the instrument runs.

- Click the pane to type into it. While it has focus every key goes to Claude, including
  Ctrl+C, Ctrl+S, Esc and Shift+Tab; click the graph to give the keys back to feedback.
  Ctrl+V pastes text (with an image on the clipboard, Claude reads it itself). Shift+Enter
  makes a new line. The wheel scrolls back through the output.
- Drag the pane's left edge to resize it; Claude re-lays out to fit. **restart** starts a fresh
  session; **×** (or the toolbar button again) closes the pane and ends the session and
  everything it started. Quitting feedback ends it too.
- Files Claude (or any editor) changes in the project folder are picked up within half a
  second: a changed shader or script reloads and recompiles live (and in the editor), and a
  changed `project.json` reloads the graph in place, so new nodes, wires and controls appear
  while the session keeps running. Where you have unsaved changes of your own, feedback asks
  first (**Reload** or **Keep Mine**). Each reload is one Ctrl+Z (ADR-93). No mouse selection
  yet (FU-50); see ADR-72 for how it works.

## Live output and shader export

- **OUT** on a node header opens an output window showing that node. It goes fullscreen on
  another display when there is one, otherwise it opens as a window. Open as many as you like;
  double-click one to close it, or **right-click OUT** to close every output window showing
  that node.
- **NDI** on a node header publishes it as an NDI source (`feedback · <node>`) for Resolume,
  OBS and others. This needs an NDI runtime installed (NDI Tools, or apps like TouchDesigner
  that include it).
- **→ Shadertoy** / **→ ISF** in the editor write the node's shader to `exports/`.
  - Shadertoy: controls become constants at their current values.
  - ISF: controls become ISF inputs (sliders and knobs → float, toggles → bool, buttons →
    event, XY → point2D), and `iChannel0` becomes `inputImage`.
  - `iVideo` becomes Shadertoy's `iChannel2` (give it a Webcam or Video input) and ISF's
    `videoImage` input.

See [ROADMAP.md](ROADMAP.md) for what's planned next.

## Shader format

Shaders are Shadertoy-style. These are predeclared for you:

```glsl
void mainImage(out vec4 fragColor, in vec2 fragCoord);   // you write this
uniform vec3 iResolution; uniform float iTime, iTimeDelta, iFrameRate; uniform int iFrame;
uniform float iBPM, iBeat, iBar;                          // transport: tempo, beats, bars
uniform vec4 iMouse;                                      // pane drag / Alt-drag on background
sampler2D iChannel0..iChannel3;                           // the node's inputs
sampler2D iAudio;                                         // spectrum (y=0.25) + waveform (y=0.75)
sampler2D iVideo; uniform vec2 iVideoResolution;          // with a `// @video` line (see Video in)
// plus one uniform per control in scope for this node (after modulation)

// Optional: values for Probe modulators to read (x, y, z, w). Runs once per frame as a
// single pixel, with the same inputs and controls. Name them with a comment:
// outputs: interior, spikiness
void mainOutputs(out vec4 values);
```

## How it renders

- A dedicated render thread owns the wgpu device. It asks for the high-performance adapter,
  and the exe exports `NvOptimusEnablement` so Optimus laptops use the dGPU.
- The UI (gpui, Direct3D 11) runs on the minimum-power adapter: on hybrid laptops that is the
  iGPU, which drives the displays. This leaves the dGPU to the shaders, and the UI isn't copied
  across PCIe every frame (ADR-50; patched in `third_party/gpui-pre-windows`).
  `FEEDBACK_UI_GPU=high` puts the UI back on the dGPU.
- Each node renders at project resolution into a ping-pong pair of RGBA16F textures. Float
  textures keep feedback loops from banding.
- Previews and the BG/PANE views are downsampled on the GPU into small BGRA8 targets, read
  back, and handed to gpui as images. Readback is never larger than the view's on-screen size
  or the project resolution. On an RTX 3050 Ti the default scene runs at a steady 60 fps.
- GLSL is compiled with naga's GLSL frontend, so errors are reported per line.

## Performance

- Frames are pipelined: the GPU renders the next frame while the previous one is copied out
  for display, so previews are one frame behind.
- Only nodes that something on screen depends on are rendered (visible previews, the BG/PANE
  views and their inputs). A node scrolled off screen that feeds nothing visible pauses.
- Under load (render work over 80% of the frame), nodes seen only as graph previews cook on
  alternate frames. Anything feeding BG, PANE, OUT or NDI still cooks every frame (ADR-49).
- `FEEDBACK_STATS=1` logs fps and render-thread time every two seconds, whole-run fps and late
  frames, and any stall over 100 ms.
- `FEEDBACK_GPU_PROFILE=1` adds GPU time per node pass (timestamp queries) every 120 frames.
- Measured on the RTX 3050 Ti laptop (2026-10-31): the 38-node 1080p benchmark project plus a
  9-node audio chain, with a 2560×1440 output window open, holds 60.00 fps over 95 s with
  3 late frames. Render work is about 4 ms per frame, with 0 audio overruns.
- Benchmarks (ignored tests): `cargo test --release bench_ -- --ignored --nocapture`.
