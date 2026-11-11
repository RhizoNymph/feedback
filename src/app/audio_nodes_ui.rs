//! Audio nodes (instruments and effects) in the graph, and keeping the engine in step with
//! them: processors, parameters, routing, instrument MIDI and the audio-side modulation
//! program.

use crate::engine::modprog::ModProgram;
use crate::engine::{Command, NodeKind, Routing};
use crate::graph::{AudioBinding, AudioKind, MidiIn};

use super::*;

/// An installed VST3 or CLAP plugin, from the plugin scan.
#[derive(Clone)]
pub(super) struct PluginEntry {
    pub name: String,
    pub vendor: String,
    pub path: String,
    pub instrument: bool,
    /// Set for CLAP plugins: the plugin's id within its .clap file.
    pub clap_id: Option<String>,
}

/// Lists installed VST3 plugins without loading any: walks the standard folders for
/// `.vst3` files and bundles, reading `moduleinfo.json` where a bundle has one. For plugins
/// without it, instrument-or-effect is guessed from the name and corrected when loaded.
pub(super) fn scan_plugins() -> Vec<PluginEntry> {
    let mut found = Vec::new();
    for r in &vst3_roots() {
        walk_vst3(r, 0, &mut found);
    }
    let mut list: Vec<PluginEntry> = found
        .into_iter()
        .map(|path| {
            let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let info = std::fs::read_to_string(path.join("Contents").join("Resources").join("moduleinfo.json")).ok();
            let (instrument, vendor) = match &info {
                Some(text) => {
                    let vendor = text
                        .split("\"Vendor\": \"")
                        .nth(1)
                        .and_then(|rest| rest.split('"').next())
                        .unwrap_or("")
                        .to_string();
                    (text.contains("\"Instrument\""), vendor)
                }
                None => (!looks_like_effect(&name), String::new()),
            };
            PluginEntry { name, vendor, path: path.to_string_lossy().into_owned(), instrument, clap_id: None }
        })
        .collect();
    list.extend(scan_clap());
    list.sort_by(|a, b| (!a.instrument, a.name.to_lowercase()).cmp(&(!b.instrument, b.name.to_lowercase())));
    list.dedup_by(|a, b| a.path == b.path && a.clap_id == b.clap_id);
    list
}

/// Where VST3 plugins are looked for: the standard folders, plus the VSTPlugins folders many
/// installers and DAWs (Ableton's custom folder, Steinberg) use. Only `.vst3` is picked up
/// there, so the VST2 `.dll`s that usually share those folders are ignored.
pub(super) fn vst3_roots() -> Vec<std::path::PathBuf> {
    let mut roots: Vec<std::path::PathBuf> = [
        r"C:\Program Files\Common Files\VST3",
        r"C:\Program Files\VSTPlugins",
        r"C:\Program Files\Steinberg\VSTPlugins",
    ]
    .into_iter()
    .map(std::path::PathBuf::from)
    .collect();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        roots.push(std::path::PathBuf::from(local).join("Programs").join("Common").join("VST3"));
    }
    roots
}

/// Collects `.vst3` files and bundles under `dir`. A bundle counts only if it has a Windows
/// binary inside (`Contents/x86_64-win/*.vst3`); an empty or wrapper folder named `.vst3`
/// (as left by unzipping) is searched into instead of listed.
fn walk_vst3(dir: &std::path::Path, depth: usize, found: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let path = e.path();
        let is_vst = path.extension().is_some_and(|x| x.eq_ignore_ascii_case("vst3"));
        if is_vst && (path.is_file() || has_windows_binary(&path)) {
            found.push(path);
        } else if depth < 3 && path.is_dir() {
            walk_vst3(&path, depth + 1, found);
        }
    }
}

fn has_windows_binary(bundle: &std::path::Path) -> bool {
    std::fs::read_dir(bundle.join("Contents").join("x86_64-win"))
        .map(|d| d.flatten().any(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("vst3"))))
        .unwrap_or(false)
}

/// CLAP plugins: `.clap` files in the standard folders. CLAP has no metadata files, so each
/// library is loaded to list its plugins (cheap by design; runs off the UI thread).
fn scan_clap() -> Vec<PluginEntry> {
    let mut roots = vec![std::path::PathBuf::from(r"C:\Program Files\Common Files\CLAP")];
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        roots.push(std::path::PathBuf::from(local).join("Programs").join("Common").join("CLAP"));
    }
    let mut files = Vec::new();
    fn walk(dir: &std::path::Path, depth: usize, files: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for e in entries.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("clap")) {
                files.push(p);
            } else if depth < 3 && p.is_dir() {
                walk(&p, depth + 1, files);
            }
        }
    }
    for r in &roots {
        walk(r, 0, &mut files);
    }
    files
        .into_iter()
        .flat_map(|path| {
            let plugins = crate::engine::clap::describe(&path).unwrap_or_default();
            plugins.into_iter().map(move |(id, name, instrument)| PluginEntry {
                name,
                vendor: "CLAP".into(),
                path: path.to_string_lossy().into_owned(),
                instrument,
                clap_id: Some(id),
            })
        })
        .collect()
}

/// Name-based guess for plugins without metadata (Arturia ships effects named this way).
fn looks_like_effect(name: &str) -> bool {
    const WORDS: [&str; 22] = [
        "comp", "delay", "dist", "eq", "filter", "chorus", "flanger", "phaser", "reverb", "rev ",
        "bus", "efx", "pre ", "tape", "limiter", "gate", "verb", "echo", "mix", "satur", "drive", "fx",
    ];
    let n = name.to_lowercase();
    WORDS.iter().any(|w| n.starts_with(w) || n.contains(&format!(" {w}")))
}

/// Audio ports, wires and highlights.
pub(super) const AUDIO_COLOR: u32 = 0xe86fb0;

/// What the engine currently has for the graph's audio nodes.
#[derive(Default)]
pub(super) struct AudioSync {
    slots: HashMap<NodeId, (usize, AudioKind)>,
    sent: HashMap<(NodeId, u32), f32>,
    pub(super) program: Option<ModProgram>,
    /// MIDI output ports of the program on the audio thread, for the notes-out thread.
    pub notes_ports: Arc<std::sync::Mutex<Vec<String>>>,
    /// Loaded VST3 instances (shared with their engine processors).
    pub plugins: HashMap<NodeId, crate::engine::vst::SharedPlugin>,
    /// Open plugin editor windows.
    pub windows: HashMap<NodeId, vst3_host::window::PluginWindow>,
    /// The parameter last moved in each plugin's own editor: (id, name, value).
    pub touched: HashMap<NodeId, (u32, String, f64)>,
    /// Plugins that failed to load (not retried every frame).
    failed: HashSet<NodeId>,
    /// Loaded CLAP instances (their processors live on the audio thread).
    pub claps: HashMap<NodeId, crate::engine::clap::LoadedClap>,
    /// Removed CLAP instances waiting for their processor to come back.
    dying_claps: Vec<crate::engine::clap::LoadedClap>,
    /// Audio node -> analysis tap index (for audio-band modulators following a node).
    pub taps: HashMap<NodeId, usize>,
    /// Latest samples and spectrum per tapped node.
    pub node_analysis: HashMap<NodeId, (std::collections::VecDeque<f32>, crate::audio::Analyzer)>,
}

impl FeedbackApp {
    /// Brings the engine in line with the graph's audio nodes. Cheap when nothing changed;
    /// called every frame.
    pub(super) fn sync_audio(&mut self) {
        let Some(engine) = self.audio.engine.as_mut() else { return };
        let sample_rate = engine.sample_rate as f32;
        let sync = &mut self.audio_sync;

        // Removed (or retyped) nodes.
        let gone: Vec<NodeId> = sync
            .slots
            .iter()
            .filter(|(id, (_, kind))| self.graph.audio_node(**id).is_none_or(|n| n.kind != *kind))
            .map(|(id, _)| *id)
            .collect();
        for id in gone {
            if let Some((slot, _)) = sync.slots.remove(&id) {
                engine.remove(slot);
            }
            sync.sent.retain(|(n, _), _| *n != id);
            // Close the editor before the plugin goes (on this thread, which created it).
            sync.windows.remove(&id);
            sync.plugins.remove(&id);
            sync.touched.remove(&id);
            // CLAP instances are deactivated once their processor comes back (see below).
            if let Some(c) = sync.claps.remove(&id) {
                sync.dying_claps.push(c);
            }
        }
        // The engine hands removed processors back with its garbage; after that the instance
        // can be deactivated and dropped.
        engine.collect_garbage();
        sync.dying_claps.retain_mut(|c| !c.try_shutdown());
        let mut messages = Vec::new();
        // Plugins whose real instrument/effect role differs from the scan's guess.
        let mut corrected: Vec<(NodeId, bool)> = Vec::new();

        // Controls bound to a parameter drive it through the modulation program instead.
        let bound: HashSet<(NodeId, u32)> =
            self.graph.params.iter().flat_map(|p| p.audio.iter().map(|b| (b.node, b.index))).collect();

        for node in &self.graph.audio_nodes {
            let slot = match sync.slots.get(&node.id) {
                Some((slot, _)) => *slot,
                None => {
                    if sync.failed.contains(&node.id) {
                        continue;
                    }
                    let processor: Box<dyn crate::engine::Processor> = match &node.kind {
                        AudioKind::Native(k) => k.create(sample_rate),
                        AudioKind::Vst3 { path, name, .. } => {
                            match crate::engine::vst::load(std::path::Path::new(path), sample_rate) {
                                Ok(plugin) => {
                                    let state = self.project_dir.join(crate::graph::PLUGIN_STATE_DIR).join(format!("{}.vststate", node.id));
                                    if let Ok(bytes) = std::fs::read(&state) {
                                        if let Err(e) = plugin.lock().unwrap().load_state(&bytes) {
                                            messages.push(format!("{name}: couldn't restore its state ({e})"));
                                        }
                                    }
                                    {
                                        let p = plugin.lock().unwrap();
                                        let info = p.info();
                                        let is_instrument = info.audio_inputs == 0 || info.category.to_lowercase().contains("instrument");
                                        if is_instrument != node.kind.instrument() {
                                            corrected.push((node.id, is_instrument));
                                        }
                                    }
                                    sync.plugins.insert(node.id, plugin.clone());
                                    Box::new(crate::engine::vst::Vst3Processor::new(plugin, sample_rate))
                                }
                                Err(e) => {
                                    sync.failed.insert(node.id);
                                    messages.push(format!("{name} failed to load: {e:#}"));
                                    continue;
                                }
                            }
                        }
                        AudioKind::Clap { path, id, name, .. } => {
                            match crate::engine::clap::load(std::path::Path::new(path), Some(id), sample_rate) {
                                Ok((mut loaded, processor)) => {
                                    let state = self.project_dir.join(crate::graph::PLUGIN_STATE_DIR).join(format!("{}.clapstate", node.id));
                                    if let Ok(bytes) = std::fs::read(&state) {
                                        if let Err(e) = loaded.load_state(&bytes) {
                                            messages.push(format!("{name}: couldn't restore its state ({e:#})"));
                                        }
                                    }
                                    sync.claps.insert(node.id, loaded);
                                    Box::new(processor)
                                }
                                Err(e) => {
                                    sync.failed.insert(node.id);
                                    messages.push(format!("{name} failed to load: {e:#}"));
                                    continue;
                                }
                            }
                        }
                    };
                    let Some(slot) = engine.add(processor) else { continue };
                    sync.slots.insert(node.id, (slot, node.kind.clone()));
                    slot
                }
            };
            for (i, v) in node.params.iter().enumerate() {
                let key = (node.id, i as u32);
                if !bound.contains(&key) && sync.sent.get(&key) != Some(v) {
                    engine.send(Command::Param { slot, index: i as u32, value: *v });
                    sync.sent.insert(key, *v);
                }
            }
        }

        if let Some(m) = messages.pop() {
            self.status = Some(m.into());
        }
        for (id, is_instrument) in corrected {
            if let Some(AudioKind::Vst3 { instrument, .. }) = self.graph.audio_node_mut(id).map(|n| &mut n.kind) {
                *instrument = is_instrument;
            }
            let kind = self.graph.audio_node(id).map(|n| n.kind.clone());
            if let (Some(kind), Some(entry)) = (kind, self.audio_sync.slots.get_mut(&id)) {
                entry.1 = kind;
            }
        }
        let sync = &mut self.audio_sync;

        // Routing: every node after its inputs; outputs to the master; instrument MIDI.
        let mut routing = Routing::default();
        for id in self.graph.audio_order() {
            let (Some(node), Some((slot, _))) = (self.graph.audio_node(id), sync.slots.get(&id)) else { continue };
            let inputs = node.inputs.iter().filter_map(|i| sync.slots.get(i).map(|(s, _)| *s)).collect();
            routing.order.push((*slot, inputs));
            if node.output {
                routing.master.push((*slot, self.graph.output_gain(id)));
            }
            if node.kind.instrument() {
                match &node.midi {
                    MidiIn::None => {}
                    MidiIn::All => routing.midi.push((*slot, None)),
                    MidiIn::Port(name) => routing.midi.push((*slot, Some(self.midi.hub.port_id(name)))),
                }
            }
        }
        // Audio-band modulators following one node get that node's own analysis tap.
        let mut taps: HashMap<NodeId, usize> = HashMap::new();
        for m in &self.graph.modulators {
            if let (crate::modulation::ModKind::AudioBand(_), Some(src)) = (&m.kind, m.source) {
                if let (Some((slot, _)), false) = (sync.slots.get(&src), taps.contains_key(&src)) {
                    if taps.len() < crate::engine::NODE_TAPS {
                        let tap = taps.len();
                        taps.insert(src, tap);
                        routing.taps.push((*slot, tap));
                    }
                }
            }
        }
        sync.taps = taps;
        self.audio.set_graph_routing(routing);

        // Modulation for bound parameters, resent only when it changed.
        self.graph.sync_script_knobs();
        let slots: HashMap<NodeId, usize> = sync.slots.iter().map(|(id, (s, _))| (*id, *s)).collect();
        let mut program = ModProgram::compile(&self.graph, &slots, &self.mod_band_levels);
        let changed = match (&program, &sync.program) {
            (Some(a), Some(b)) => !a.same_as(b),
            (None, None) => false,
            _ => true,
        };
        if changed {
            // Same scripts: keep publishing to the board the UI is reading. Programs can be
            // resent every frame (probe levels), faster than scripts publish, and a fresh
            // board each time would leave the UI reading an empty one.
            if let (Some(new), Some(old)) = (&mut program, &self.audio_sync.program) {
                if new.scripts.iter().map(|s| s.id).eq(old.scripts.iter().map(|s| s.id)) {
                    new.board = old.board.clone();
                }
            }
            if self.audio.engine.is_none() {
                // Without an engine the UI runs the scripts (`update_scripts`): keep them going.
                if let (Some(new), Some(old)) = (&mut program, &mut self.audio_sync.program) {
                    new.adopt(old, |_, _, _| {});
                }
            }
            if let Some(engine) = self.audio.engine.as_mut() {
                // Port names first, so notes from the new program are never sent by index
                // to the old program's ports.
                *self.audio_sync.notes_ports.lock().unwrap() = program.as_ref().map(|p| p.ports.clone()).unwrap_or_default();
                engine.send(Command::Program(program.clone().map(Box::new)));
            }
            self.audio_sync.program = program;
        }
    }

    pub(super) fn add_audio_node(&mut self, kind: NodeKind, cx: &mut Context<Self>) {
        self.checkpoint();
        let pos = self.free_spot(self.view_center());
        let id = self.graph.add_audio_node(kind, pos);
        self.place_audio_node(id, cx);
    }

    /// Adds a VST3 plugin from the catalog. It loads on the next frame (Arturia instruments
    /// take a few seconds; the UI waits for them).
    pub(super) fn add_plugin(&mut self, entry: PluginEntry, cx: &mut Context<Self>) {
        self.checkpoint();
        let pos = self.free_spot(self.view_center());
        let kind = match entry.clap_id {
            Some(id) => AudioKind::Clap { path: entry.path, id, name: entry.name.clone(), instrument: entry.instrument },
            None => AudioKind::Vst3 { path: entry.path, name: entry.name.clone(), instrument: entry.instrument },
        };
        let id = self.graph.add_audio_node_of(kind, pos);
        self.place_audio_node(id, cx);
        self.status = Some(format!("loading {}…", entry.name).into());
    }

    fn view_center(&self) -> [f32; 2] {
        [
            self.graph_centre()[0] - NODE_W / 2.0,
            self.graph_centre()[1] - 60.0,
        ]
    }

    /// Wiring defaults for a new audio node: effects go after the selected audio node;
    /// instruments listen to a keyboard-like MIDI input.
    fn place_audio_node(&mut self, id: NodeId, cx: &mut Context<Self>) {
        let instrument = self.graph.audio_node(id).is_some_and(|n| n.kind.instrument());
        // An effect goes after the selected audio node, taking over its output.
        if !instrument {
            let from = self.selection.iter().copied().find(|s| self.graph.audio_node(*s).is_some());
            if let Some(from) = from {
                if self.graph.connect_audio(from, id).is_ok() {
                    if let Some(n) = self.graph.audio_node_mut(from) {
                        n.output = false;
                    }
                }
            }
        }
        // Instruments default to the keyboard-like inputs rather than every port.
        if instrument {
            let keyboard = self.midi.hub.input_status.iter().map(|(n, _)| n.clone()).find(|n| {
                let n = n.to_lowercase();
                (n.contains("keylab") || n.contains("kl essential") || n.contains("minilab")) && !n.starts_with("midiin")
            });
            if let (Some(k), Some(node)) = (keyboard, self.graph.audio_node_mut(id)) {
                node.midi = MidiIn::Port(k);
            }
        }
        if self.audio.source == crate::audio::Source::None {
            self.audio.source = crate::audio::Source::Output;
        }
        self.selection = BTreeSet::from([id]);
        let name = self.graph.audio_node(id).map(|n| n.name.clone()).unwrap_or_default();
        self.status = Some(
            if self.audio.engine.is_none() {
                format!("added {name}, but the audio engine isn't running")
            } else if instrument {
                format!("added {name}; play it from MIDI (its MIDI chip picks the input)")
            } else {
                format!("added {name}; wire an audio output into it")
            }
            .into(),
        );
        self.push_scene();
        cx.notify();
    }

    pub(super) fn delete_audio_node(&mut self, id: NodeId, cx: &mut Context<Self>) {
        self.checkpoint();
        self.graph.remove_audio_node(id);
        self.selection.remove(&id);
        cx.notify();
    }

    /// Port centre (graph-local). `out`: right edge; else the input on the left.
    pub(super) fn audio_port_pos(&self, id: NodeId, out: bool) -> Option<Point<Pixels>> {
        let n = self.graph.audio_node(id)?;
        let p = n.pos_in(self.graph_view);
        Some(self.screen([p[0] + if out { NODE_W } else { 0.0 }, p[1] + HEADER_H / 2.0]))
    }

    /// Which control (if any) is bound to a node parameter.
    fn binding_of(&self, node: NodeId, index: u32) -> Option<&crate::graph::Param> {
        self.graph.params.iter().find(|p| p.audio.contains(&AudioBinding { node, index }))
    }

    /// Makes a control for a node parameter, so MIDI, modulators and snapshots can drive it
    /// (and shaders can read it too, by adding nodes to its scope).
    fn expose_param(&mut self, node: NodeId, index: u32, cx: &mut Context<Self>) {
        self.checkpoint();
        if let Some(p) = self.binding_of(node, index) {
            self.status = Some(format!("already a control: {}", p.name).into());
            cx.notify();
            return;
        }
        let Some(n) = self.graph.audio_node(node) else { return };
        // (parameter name, current value, default), all normalised.
        let (pname, value, default) = match &n.kind {
            AudioKind::Native(kind) => {
                let Some(desc) = kind.params().get(index as usize) else { return };
                (desc.name.to_string(), n.params.get(index as usize).copied().unwrap_or(desc.default), desc.default)
            }
            AudioKind::Vst3 { .. } => {
                let Some(plugin) = self.audio_sync.plugins.get(&node) else { return };
                let Some(p) = plugin.lock().unwrap().get_parameters().ok().and_then(|ps| ps.into_iter().find(|p| p.id == index)) else {
                    return;
                };
                (p.name, p.value as f32, p.default as f32)
            }
            AudioKind::Clap { .. } => {
                let Some(p) = self.audio_sync.claps.get(&node).and_then(|c| c.params.iter().find(|p| p.id == index)) else { return };
                let norm = if p.max > p.min { ((p.default - p.min) / (p.max - p.min)) as f32 } else { 0.0 };
                (p.name.clone(), norm, norm)
            }
        };
        let base: String = format!("{}_{}", n.name, pname)
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let name = (1..)
            .map(|i| if i == 1 { base.clone() } else { format!("{base}{i}") })
            .find(|n| self.graph.params.iter().all(|p| &p.name != n))
            .unwrap();
        let id = self.graph.add_param(ControlKind::Knob, Scope::Nodes(Vec::new()));
        if let Some(p) = self.graph.param_mut(id) {
            p.name = name.clone();
            p.value = [value, 0.0];
            p.default = [default, 0.0];
            p.audio.push(AudioBinding { node, index });
        }
        self.status = Some(format!("{name} is now a control: map it, modulate it, or add shader nodes to its scope").into());
        self.push_scene();
        cx.notify();
    }

    /// Opens (or closes) a plugin's own editor window.
    fn toggle_plugin_editor(&mut self, id: NodeId, cx: &mut Context<Self>) {
        if let Some(c) = self.audio_sync.claps.get_mut(&id) {
            if let Err(e) = c.toggle_gui() {
                self.status = Some(format!("{e:#}").into());
            }
            cx.notify();
            return;
        }
        if self.audio_sync.windows.remove(&id).is_some() {
            cx.notify();
            return;
        }
        let Some(plugin) = self.audio_sync.plugins.get(&id).cloned() else {
            self.status = Some("the plugin isn't loaded".into());
            cx.notify();
            return;
        };
        let mut window = vst3_host::window::PluginWindow::new(plugin);
        match window.open() {
            Ok(()) => {
                self.audio_sync.windows.insert(id, window);
            }
            Err(e) => self.status = Some(format!("couldn't open the editor: {e}").into()),
        }
        cx.notify();
    }

    /// Per-frame plugin housekeeping on the UI thread: editor windows (resize requests,
    /// closed by the user) and parameters moved in the plugins' own editors. Never blocks on
    /// a plugin the audio thread is using.
    pub(super) fn service_plugins(&mut self) {
        let sync = &mut self.audio_sync;
        sync.windows.retain(|_, w| {
            let _ = w.service_platform_events();
            w.is_open() && !w.closed_by_user()
        });
        for (id, plugin) in &sync.plugins {
            let Ok(mut p) = plugin.try_lock() else { continue };
            let _ = p.service_host_requests();
            let edits = p.take_parameter_edits();
            if let Some(edit) = edits.iter().rev().find(|e| e.value.is_some()) {
                let name = p
                    .get_parameters()
                    .ok()
                    .and_then(|ps| ps.into_iter().find(|x| x.id == edit.id))
                    .map_or(format!("#{}", edit.id), |x| x.name);
                sync.touched.insert(*id, (edit.id, name, edit.value.unwrap_or(0.0)));
            }
        }
    }

    /// Writes every loaded plugin's state next to the project (called on save).
    pub(super) fn save_plugin_states(&mut self) -> anyhow::Result<()> {
        if self.audio_sync.plugins.is_empty() && self.audio_sync.claps.is_empty() {
            return Ok(());
        }
        let dir = self.project_dir.join(crate::graph::PLUGIN_STATE_DIR);
        std::fs::create_dir_all(&dir)?;
        for (id, plugin) in &self.audio_sync.plugins {
            let state = plugin.lock().unwrap().save_state().map_err(|e| anyhow::anyhow!("{e}"))?;
            std::fs::write(dir.join(format!("{id}.vststate")), state)?;
        }
        for (id, clap) in &mut self.audio_sync.claps {
            // Plugins without the state extension simply have nothing to save.
            if let Ok(state) = clap.save_state() {
                std::fs::write(dir.join(format!("{id}.clapstate")), state)?;
            }
        }
        Ok(())
    }

    pub(super) fn drag_audio_param(&mut self, node: NodeId, index: u32, start: f32, dx: f32) {
        if let Some(v) = self.graph.audio_node_mut(node).and_then(|n| n.params.get_mut(index as usize)) {
            *v = (start + dx / 150.0).clamp(0.0, 1.0);
        }
    }

    pub(super) fn render_audio_node(&self, id: NodeId, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let n = self.graph.audio_node(id).unwrap();
        let p = n.pos_in(self.graph_view);
        let pos = self.screen(p);
        let z = self.zoom;
        let zp = move |v: f32| px(v * z);
        let selected = self.selection.contains(&id);
        let native: &'static [crate::engine::ParamDesc] = match &n.kind {
            AudioKind::Native(kind) => kind.params(),
            AudioKind::Vst3 { .. } | AudioKind::Clap { .. } => &[],
        };
        let is_plugin = !matches!(n.kind, AudioKind::Native(_));
        let loaded = self.audio_sync.plugins.contains_key(&id) || self.audio_sync.claps.contains_key(&id);
        // CLAP plugins list their parameters up front: offer the first few for exposing.
        let clap_params: Vec<(u32, String)> = self
            .audio_sync
            .claps
            .get(&id)
            .map(|c| c.params.iter().take(12).map(|p| (p.id, p.name.clone())).collect())
            .unwrap_or_default();
        let touched = self.audio_sync.touched.get(&id).cloned();
        let output = n.output;
        let instrument = n.kind.instrument();

        let chip = |key: String, label: String, color: u32| {
            div()
                .id(SharedString::from(key))
                .px_1()
                .rounded_sm()
                .text_xs()
                .whitespace_nowrap()
                .cursor_pointer()
                .text_color(rgb(color))
                .bg(rgb(colors::BG))
                .hover(|s| s.bg(rgb(colors::BORDER)))
                .child(label)
        };

        let params = native.iter().enumerate().map(|(i, desc)| {
            let index = i as u32;
            let (label, color) = match self.binding_of(id, index) {
                Some(p) => {
                    let v = self.modulated_value(p).map_or(p.normalized(0), |v| {
                        if p.max == p.min { 0.0 } else { (v[0] - p.min) / (p.max - p.min) }
                    });
                    (format!("{} {} ↔{}", desc.name, (desc.display)(v), p.name), MOD_COLOR)
                }
                None => {
                    let v = n.params.get(i).copied().unwrap_or(desc.default);
                    (format!("{} {}", desc.name, (desc.display)(v)), colors::TEXT)
                }
            };
            let start = n.params.get(i).copied().unwrap_or(desc.default);
            chip(format!("ap-{id}-{i}"), label, color).cursor_ew_resize().on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if ev.modifiers.control {
                        this.expose_param(id, index, cx);
                    } else if ev.click_count >= 2 {
                        let default = desc_default(id, index, this);
                        this.drag_audio_param(id, index, default, 0.0);
                        cx.notify();
                    } else {
                        this.drag = Some(Drag::AudioParam { id, index, start_x: ev.position.x, start });
                        cx.notify();
                    }
                }),
            )
        });

        let midi_label = match &n.midi {
            MidiIn::None => "MIDI off".to_string(),
            MidiIn::All => "MIDI all".to_string(),
            MidiIn::Port(p) => format!("MIDI {}", midi_ui::short_device(p)),
        };
        let mut ports: Vec<String> = self.midi.hub.input_status.iter().map(|(n, _)| n.clone()).collect();
        // Tracks in Live with the bridge plugin are inputs too.
        ports.extend(self.bridge.peers.iter().map(crate::live_bridge::device_name));

        div()
            .id(SharedString::from(format!("audio-{id}")))
            .absolute()
            .left(pos.x)
            .top(pos.y)
            .w(zp(NODE_W))
            .child(
                div()
                    .rounded_md()
                    .overflow_hidden()
                    .border_1()
                    .border_color(rgb(if selected { colors::ACCENT } else { colors::BORDER }))
                    .bg(rgb(0x2b2330))
                    .shadow_md()
                    .pb_1()
                    .child(
                        div()
                            .h(zp(HEADER_H))
                            .px_2()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_sm()
                            .child(div().size(zp(8.)).rounded_full().bg(rgb(AUDIO_COLOR)))
                            .child(
                                div()
                                    .id(SharedString::from(format!("aname-{id}")))
                                    .flex_shrink_0()
                                    .child(n.name.clone())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                            if ev.click_count >= 2 {
                                                cx.stop_propagation();
                                                this.drag = None;
                                                this.begin_rename(id, window, cx);
                                            }
                                        }),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_xs()
                                    .text_color(rgb(colors::MUTED))
                                    .child(n.kind.label()),
                            )
                            .child(
                                chip(format!("aout-{id}"), "OUT".into(), if output { AUDIO_COLOR } else { colors::MUTED })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            if let Some(n) = this.graph.audio_node_mut(id) {
                                                n.output = !n.output;
                                            }
                                            cx.notify();
                                        }),
                                    ),
                            )
                            .child(chip(format!("adel-{id}"), "×".into(), colors::MUTED).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.delete_audio_node(id, cx);
                                }),
                            )),
                    )
                    .child(
                        div()
                            .px_2()
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .when(instrument, |d| {
                                d.child(chip(format!("amidi-{id}"), midi_label, colors::PORT_OUT).on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        if let Some(n) = this.graph.audio_node_mut(id) {
                                            // All, each port, off.
                                            let mut options = vec![MidiIn::All];
                                            options.extend(ports.iter().cloned().map(MidiIn::Port));
                                            options.push(MidiIn::None);
                                            let i = options.iter().position(|o| *o == n.midi).unwrap_or(0);
                                            n.midi = options[(i + 1) % options.len()].clone();
                                        }
                                        cx.notify();
                                    }),
                                ))
                            })
                            .when(is_plugin, |d| {
                                d.child(
                                    chip(format!("aedit-{id}"), if loaded { "Edit".into() } else { "loading…".into() }, colors::ACCENT)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.toggle_plugin_editor(id, cx);
                                            }),
                                        ),
                                )
                                .children(clap_params.into_iter().map(|(pid, pname)| {
                                    chip(format!("aclap-{id}-{pid}"), format!("↑ {pname}"), colors::MUTED).on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.expose_param(id, pid, cx);
                                        }),
                                    )
                                }))
                                .children(touched.map(|(pid, name, value)| {
                                    chip(format!("atouch-{id}"), format!("{name} {:.0}% · ctrl-click: control", value * 100.0), colors::TEXT)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                                cx.stop_propagation();
                                                if ev.modifiers.control {
                                                    this.expose_param(id, pid, cx);
                                                } else {
                                                    this.status = Some("ctrl-click to turn this plugin parameter into a control".into());
                                                    cx.notify();
                                                }
                                            }),
                                        )
                                }))
                            })
                            .children(params),
                    ),
            )
            .when(!instrument, |d| {
                d.child(
                    port_dot(AUDIO_COLOR, !n.inputs.is_empty())
                        .left(px(-PORT / 2.0))
                        .top(zp(HEADER_H / 2.0) - px(PORT / 2.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                // Grabbing a wired input picks up its last wire.
                                let from = this.graph.audio_node_mut(id).and_then(|n| n.inputs.pop());
                                if let Some(from) = from {
                                    this.drag = Some(Drag::AudioWire { from, mouse: this.local(ev.position) });
                                }
                                cx.notify();
                            }),
                        )
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                if let Some(Drag::AudioWire { from, .. }) = this.drag {
                                    this.drag = None;
                                    this.checkpoint();
                                    match this.graph.connect_audio(from, id) {
                                        Ok(()) => {
                                            // Wiring into an effect usually means "through it".
                                            if let Some(n) = this.graph.audio_node_mut(from) {
                                                n.output = false;
                                            }
                                        }
                                        Err(e) => this.status = Some(e.into()),
                                    }
                                    cx.notify();
                                }
                            }),
                        ),
                )
            })
            .child(
                port_dot(AUDIO_COLOR, true)
                    .left(zp(NODE_W) - px(PORT / 2.0))
                    .top(zp(HEADER_H / 2.0) - px(PORT / 2.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.drag = Some(Drag::AudioWire { from: id, mouse: this.local(ev.position) });
                            cx.notify();
                        }),
                    ),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if ev.modifiers.control || ev.modifiers.shift {
                        if !this.selection.remove(&id) {
                            this.selection.insert(id);
                        }
                        cx.notify();
                        return;
                    }
                    this.selection = BTreeSet::from([id]);
                    let local = this.local(ev.position);
                    let node_pos = this
                        .graph
                        .audio_node(id)
                        .map(|n| {
                            let p = n.pos_in(this.graph_view);
                            this.screen(p)
                        })
                        .unwrap_or_default();
                    this.checkpoint();
                    this.drag = Some(Drag::AudioNode { id, grab: local - node_pos });
                    cx.notify();
                }),
            )
    }
}

fn desc_default(node: NodeId, index: u32, app: &FeedbackApp) -> f32 {
    match app.graph.audio_node(node).map(|n| n.kind.clone()) {
        Some(AudioKind::Native(k)) => k.params().get(index as usize).map_or(0.5, |d| d.default),
        _ => 0.5,
    }
}

#[cfg(test)]
mod tests {
    /// `cargo test --release scan_installed -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn scan_installed_plugins() {
        let t = std::time::Instant::now();
        let list = super::scan_plugins();
        println!("{} plugins in {:?}", list.len(), t.elapsed());
        for p in list.iter().take(5) {
            println!("  {} ({}) inst={} {}", p.name, p.vendor, p.instrument, p.path);
        }
    }
}

#[cfg(test)]
mod scan_tests {
    use super::walk_vst3;

    #[test]
    fn bundles_need_a_windows_binary_and_wrappers_are_searched() {
        let root = std::env::temp_dir().join(format!("feedback-vst-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let real = root.join("Real.vst3/Contents/x86_64-win");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("Real.vst3"), b"").unwrap();
        std::fs::create_dir_all(root.join("Empty.vst3")).unwrap();
        // Unzipped as a folder named like a bundle, with the bundle inside.
        let inner = root.join("Wrapped.zip.vst3/Inner.vst3/Contents/x86_64-win");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(inner.join("Inner.vst3"), b"").unwrap();
        std::fs::write(root.join("Single.vst3"), b"").unwrap();
        std::fs::write(root.join("Old.dll"), b"").unwrap();
        let mut found = Vec::new();
        walk_vst3(&root, 0, &mut found);
        let mut names: Vec<String> = found.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, ["Inner.vst3", "Real.vst3", "Single.vst3"]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
