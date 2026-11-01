//! Probe modulators (ADR-53, ADR-54): numbers measured from node images and read from shader
//! outputs. The GPU boils each probed node down to a small image (a box-filtered 64×36) and
//! each `mainOutputs` shader writes one float pixel; both are read back with the frame's other
//! readbacks, and the statistics are computed here on the render thread.

use std::collections::{HashMap, HashSet};

use crate::graph::NodeId;
use crate::modulation::{ModKind, Modulator, Probe, ProbeFeature};

/// Size of the measured image.
pub const PROBE_SIZE: [u32; 2] = [64, 36];

/// Statistics of one probed image.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stats {
    pub rgb: [f32; 3],
    pub brightness: f32,
    pub coverage: f32,
    pub contrast: f32,
    pub center: [f32; 2],
    pub motion: f32,
}

/// Rec. 709 luma of 0..1 RGB.
fn luma(r: f32, g: f32, b: f32) -> f32 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// Stats of a BGRA image (top row first); `prev` holds the last image's lumas for motion and
/// is replaced with this one's.
pub fn stats(bgra: &[u8], [w, h]: [u32; 2], prev: &mut Vec<f32>) -> Stats {
    let n = (w * h) as usize;
    if n == 0 || bgra.len() < n * 4 {
        return Stats::default();
    }
    let mut lumas = Vec::with_capacity(n);
    let (mut rgb, mut sum, mut sum2, mut bright, mut cx, mut cy) = ([0.0f32; 3], 0.0, 0.0, 0usize, 0.0, 0.0);
    for (i, p) in bgra.chunks_exact(4).take(n).enumerate() {
        let (b, g, r) = (p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0);
        let l = luma(r, g, b);
        lumas.push(l);
        rgb[0] += r;
        rgb[1] += g;
        rgb[2] += b;
        sum += l;
        sum2 += l * l;
        if l > 0.5 {
            bright += 1;
        }
        let (x, y) = ((i as u32 % w) as f32 + 0.5, (i as u32 / w) as f32 + 0.5);
        cx += l * x / w as f32;
        cy += l * (1.0 - y / h as f32);
    }
    let nf = n as f32;
    let mean = sum / nf;
    let motion = if prev.len() == n {
        // Mean absolute change, scaled so a quarter of the image flipping black↔white is ~1.
        lumas.iter().zip(prev.iter()).map(|(a, b)| (a - b).abs()).sum::<f32>() / nf * 4.0
    } else {
        0.0
    };
    *prev = lumas;
    Stats {
        rgb: rgb.map(|c| c / nf),
        brightness: mean,
        coverage: bright as f32 / nf,
        // Standard deviation; 0.5 (a black-and-white half/half image) maps to 1.
        contrast: ((sum2 / nf - mean * mean).max(0.0).sqrt() * 2.0),
        center: if sum > 1e-6 { [cx / sum, cy / sum] } else { [0.5, 0.5] },
        motion,
    }
}

/// What the probes measure, and their smoothed levels. One for live rendering; each export
/// starts its own so exports are deterministic.
#[derive(Default)]
pub struct ProbeState {
    prev: HashMap<NodeId, Vec<f32>>,
    /// Smoothed 0..1 level of each probe modulator.
    pub levels: HashMap<NodeId, f32>,
}

/// Nodes whose image is measured, and nodes whose shader outputs are read.
pub fn wanted(modulators: &[Modulator]) -> (HashSet<NodeId>, HashSet<NodeId>) {
    let (mut images, mut outputs) = (HashSet::new(), HashSet::new());
    for m in modulators {
        if let ModKind::Probe(Probe { node: Some(n), feature, .. }) = &m.kind {
            if matches!(feature, ProbeFeature::Output(_)) {
                outputs.insert(*n);
            } else {
                images.insert(*n);
            }
        }
    }
    (images, outputs)
}

impl ProbeState {
    /// Takes one frame's measurements and moves every probe's level towards them. Probes
    /// whose node wasn't measured this frame keep their level.
    pub fn ingest(
        &mut self,
        modulators: &[Modulator],
        images: &[(NodeId, Vec<u8>, [u32; 2])],
        outputs: &HashMap<NodeId, [f32; 4]>,
    ) {
        let stats: HashMap<NodeId, Stats> = images
            .iter()
            .map(|(id, bgra, size)| (*id, stats(bgra, *size, self.prev.entry(*id).or_default())))
            .collect();
        self.prev.retain(|id, _| stats.contains_key(id));
        let live: HashSet<NodeId> = modulators.iter().map(|m| m.id).collect();
        self.levels.retain(|id, _| live.contains(id));
        for m in modulators {
            let ModKind::Probe(p) = &m.kind else { continue };
            let Some(node) = p.node else {
                self.levels.insert(m.id, 0.0);
                continue;
            };
            let raw = match p.feature {
                ProbeFeature::Output(i) => outputs.get(&node).map(|o| o[i.min(3) as usize]),
                f => stats.get(&node).map(|s| match f {
                    ProbeFeature::Brightness => s.brightness,
                    ProbeFeature::Red => s.rgb[0],
                    ProbeFeature::Green => s.rgb[1],
                    ProbeFeature::Blue => s.rgb[2],
                    ProbeFeature::Coverage => s.coverage,
                    ProbeFeature::Contrast => s.contrast,
                    ProbeFeature::Motion => s.motion,
                    ProbeFeature::CenterX => s.center[0],
                    ProbeFeature::CenterY => s.center[1],
                    ProbeFeature::Output(_) => unreachable!(),
                }),
            };
            let Some(raw) = raw else { continue };
            let [lo, hi] = p.range;
            let target = if (hi - lo).abs() > 1e-9 { ((raw - lo) / (hi - lo)).clamp(0.0, 1.0) } else { 0.0 };
            let target = if target.is_finite() { target } else { 0.0 };
            let level = self.levels.entry(m.id).or_insert(target);
            let s = p.smoothing.clamp(0.0, 0.99);
            *level = *level * s + target * (1.0 - s);
        }
    }
}

/// Box-filters a node texture down to the probe size: each output texel averages a 4×4 grid
/// of bilinear taps across its cell, so thin features still count.
pub const PROBE_WGSL: &str = r#"
@group(0) @binding(0) var samp: sampler;
@group(0) @binding(1) var src: texture_2d<f32>;

@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let cell = vec2<f32>(1.0 / 64.0, 1.0 / 36.0);
    var acc = vec3<f32>(0.0);
    for (var i = 0; i < 4; i++) {
        for (var j = 0; j < 4; j++) {
            let o = (vec2<f32>(f32(i), f32(j)) + 0.5) / 4.0 - 0.5;
            let p = uv + o * cell;
            acc += clamp(textureSampleLevel(src, samp, vec2<f32>(p.x, 1.0 - p.y), 0.0).rgb, vec3<f32>(0.0), vec3<f32>(1.0));
        }
    }
    return vec4<f32>(acc / 16.0, 1.0);
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn image(w: u32, h: u32, f: impl Fn(u32, u32) -> u8) -> Vec<u8> {
        let mut out = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let v = f(x, y);
                out.extend([v, v, v, 255]);
            }
        }
        out
    }

    #[test]
    fn image_statistics() {
        let mut prev = Vec::new();
        // Left half white.
        let s = stats(&image(8, 4, |x, _| if x < 4 { 255 } else { 0 }), [8, 4], &mut prev);
        assert!((s.brightness - 0.5).abs() < 1e-3);
        assert!((s.coverage - 0.5).abs() < 1e-6);
        assert!((s.contrast - 1.0).abs() < 1e-3);
        assert!((s.center[0] - 0.25).abs() < 1e-3 && (s.center[1] - 0.5).abs() < 1e-3);
        assert_eq!(s.motion, 0.0, "nothing to compare with yet");
        // Top row white: centre is high (y = 0 at the bottom). Half the pixels changed.
        let s = stats(&image(8, 4, |_, y| if y == 0 { 255 } else { 0 }), [8, 4], &mut prev);
        assert!(s.center[1] > 0.8, "{:?}", s.center);
        assert!(s.motion > 1.0);
    }

    #[test]
    fn levels_follow_with_smoothing_and_range() {
        let mut m = Modulator::new(5, "p".into(), [0.0; 2], ModKind::new(7));
        if let ModKind::Probe(p) = &mut m.kind {
            p.node = Some(1);
            p.feature = ProbeFeature::Output(2);
            p.smoothing = 0.5;
            p.range = [-1.0, 1.0];
        }
        let mods = vec![m];
        let mut st = ProbeState::default();
        st.ingest(&mods, &[], &HashMap::from([(1, [0.0, 0.0, 1.0, 0.0])]));
        assert_eq!(st.levels[&5], 1.0, "first value is taken as is");
        st.ingest(&mods, &[], &HashMap::from([(1, [0.0, 0.0, -1.0, 0.0])]));
        assert_eq!(st.levels[&5], 0.5);
        st.ingest(&mods, &[], &HashMap::new());
        assert_eq!(st.levels[&5], 0.5, "unmeasured frames hold");
    }
}
