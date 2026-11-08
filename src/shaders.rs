//! GLSL wrapping and compilation. Node shaders are written Shadertoy-style:
//! `void mainImage(out vec4 fragColor, in vec2 fragCoord)` with `iTime`, `iResolution`,
//! `iChannel0..3` and friends predeclared, plus the transport (`iBPM`, `iBeat`, `iBar`).

use wgpu::naga;

use crate::graph::ParamType;

const PRELUDE: &str = r#"#version 450
layout(location = 0) out vec4 feedback_out_color;
layout(set = 0, binding = 0, std140) uniform Globals {
    vec3 iResolution;
    float iTime;
    vec4 iMouse;
    float iTimeDelta;
    int iFrame;
    float iFrameRate;
    float iBPM;
    float iBeat;
    float iBar;
    vec2 iVideoResolution;
};
layout(set = 0, binding = 1) uniform sampler feedback_sampler;
layout(set = 0, binding = 2) uniform texture2D feedback_ch0;
layout(set = 0, binding = 3) uniform texture2D feedback_ch1;
layout(set = 0, binding = 4) uniform texture2D feedback_ch2;
layout(set = 0, binding = 5) uniform texture2D feedback_ch3;
#define iChannel0 sampler2D(feedback_ch0, feedback_sampler)
#define iChannel1 sampler2D(feedback_ch1, feedback_sampler)
#define iChannel2 sampler2D(feedback_ch2, feedback_sampler)
#define iChannel3 sampler2D(feedback_ch3, feedback_sampler)
layout(set = 0, binding = 7) uniform texture2D feedback_audio;
#define iAudio sampler2D(feedback_audio, feedback_sampler)
layout(set = 0, binding = 8) uniform texture2D feedback_video;
#define iVideo sampler2D(feedback_video, feedback_sampler)
layout(set = 0, binding = 9) uniform texture2D feedback_mask;
#define iMask sampler2D(feedback_mask, feedback_sampler)
"#;

const EPILOGUE: &str = r#"
void main() {
    vec4 color = vec4(0.0, 0.0, 0.0, 1.0);
    mainImage(color, gl_FragCoord.xy);
    feedback_out_color = color;
}
"#;

/// For shaders that define `void mainOutputs(out vec4 values)`: a second entry point,
/// rendered into one float pixel, whose four values probes can read (ADR-54).
const EPILOGUE_OUTPUTS: &str = r#"
void main() {
    vec4 values = vec4(0.0);
    mainOutputs(values);
    feedback_out_color = values;
}
"#;

/// Whether a shader writes outputs for probes.
pub fn has_outputs(source: &str) -> bool {
    source.contains("mainOutputs")
}

/// Names for a shader's four outputs, from a `// outputs: a, b, c, d` comment.
pub fn output_names(source: &str) -> Vec<String> {
    source
        .lines()
        .find_map(|l| l.trim().strip_prefix("//")?.trim().strip_prefix("outputs:").map(str::to_string))
        .map(|l| l.split(',').map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).take(4).collect())
        .unwrap_or_default()
}

/// Uniform block matching `Globals` in the prelude (std140).
#[repr(C)]
#[derive(Clone, Copy, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Globals {
    pub resolution: [f32; 3],
    pub time: f32,
    pub mouse: [f32; 4],
    pub time_delta: f32,
    pub frame: i32,
    pub frame_rate: f32,
    pub bpm: f32,
    /// Beats since the transport restarted, fractional.
    pub beat: f32,
    /// Bars since the transport restarted, fractional.
    pub bar: f32,
    /// Size of this node's `iVideo` frame in pixels; zero until its source delivers one.
    pub video_resolution: [f32; 2],
}

/// A user uniform as seen by one node's shader.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct ParamDecl {
    pub name: String,
    pub ty: ParamType,
}

/// std140 byte offsets of each param in the `FeedbackParams` block, and the block size
/// (never zero, so a buffer can always be bound).
pub fn param_layout(params: &[ParamDecl]) -> (Vec<usize>, usize) {
    let mut offset: usize = 0;
    let offsets = params
        .iter()
        .map(|p| {
            let (size, align) = match p.ty {
                ParamType::Float => (4, 4),
                ParamType::Vec2 => (8, 8),
            };
            offset = offset.next_multiple_of(align);
            let at = offset;
            offset += size;
            at
        })
        .collect();
    (offsets, offset.next_multiple_of(16).max(16))
}

fn prelude(params: &[ParamDecl]) -> String {
    let mut s = PRELUDE.to_string();
    if !params.is_empty() {
        s.push_str("layout(set = 0, binding = 6, std140) uniform FeedbackParams {\n");
        for p in params {
            s.push_str(&format!("    {} {};\n", p.ty.glsl(), p.name));
        }
        s.push_str("};\n");
    }
    s
}

/// Wraps user source and compiles it to a validated naga module.
/// Errors are reported with line numbers relative to the user's source.
#[cfg(test)]
pub fn compile(user_source: &str, params: &[ParamDecl]) -> Result<naga::Module, String> {
    compile_entry(user_source, params, false)
}

/// `compile`, with `main` calling `mainOutputs` instead of `mainImage` when `outputs`.
pub fn compile_entry(user_source: &str, params: &[ParamDecl], outputs: bool) -> Result<naga::Module, String> {
    let prelude = prelude(params);
    let prelude_lines = prelude.lines().count();
    let epilogue = if outputs { EPILOGUE_OUTPUTS } else { EPILOGUE };
    // naga reports locations against the concatenated text; remapped below.
    let full = format!("{prelude}{user_source}\n{epilogue}");

    let mut frontend = naga::front::glsl::Frontend::default();
    let options = naga::front::glsl::Options::from(naga::ShaderStage::Fragment);
    let module = frontend.parse(&options, &full).map_err(|errors| {
        errors
            .errors
            .iter()
            .map(|e| {
                let line = e.location(&full).map(|l| l.line_number as usize);
                match line {
                    Some(l) if l > prelude_lines => {
                        format!("line {}: {}", l - prelude_lines, e.kind)
                    }
                    _ => format!("{}", e.kind),
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    })?;

    naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::default(),
    )
    .validate(&module)
    .map_err(|e| {
        let msg = e.emit_to_string(&full);
        // The full report includes the prelude; keep the first, most useful lines.
        msg.lines().take(12).collect::<Vec<_>>().join("\n")
    })?;

    Ok(module)
}

pub const NEW_NODE: &str = r#"// iChannel0..3 are this node's inputs. Wire them up in the graph.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec4 src = texture(iChannel0, uv);
    fragColor = vec4(src.rgb, 1.0);
}
"#;

pub const PLASMA: &str = r#"// A generator: no inputs. `speed` is a knob shared by every node.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = (fragCoord - 0.5 * iResolution.xy) / iResolution.y;
    float t = iTime * 0.6 * speed;
    float v = sin(uv.x * 6.0 + t)
            + sin(uv.y * 7.0 - t * 1.3)
            + sin(length(uv * 9.0) - t * 2.0)
            + sin((uv.x + uv.y) * 5.0 + t * 0.7);
    vec3 col = 0.5 + 0.5 * cos(v * 1.4 + vec3(0.0, 2.1, 4.2));
    fragColor = vec4(col, 1.0);
}
"#;

pub const CHROMA: &str = r#"// An effect on iChannel0. `aberration` (slider) and `flash` (button) are
// scoped to this node only.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec2 d = (uv - 0.5) * aberration * (1.0 + sin(iTime * speed));
    float r = texture(iChannel0, uv + d).r;
    float g = texture(iChannel0, uv).g;
    float b = texture(iChannel0, uv - d).b;
    float vig = smoothstep(0.9, 0.3, length(uv - 0.5));
    vec3 col = vec3(r, g, b) * vig;
    fragColor = vec4(mix(col, 1.0 - col, flash), 1.0);
}
"#;

pub const FEEDBACK: &str = r#"// Feedback: iChannel1 is wired to this node itself, so it reads the previous frame.
// `decay` (slider), `drift` (XY pad) and `freeze` (toggle) are scoped to this node.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec2 c = uv - 0.5;
    float a = 0.004;
    vec2 rot = mat2(cos(a), -sin(a), sin(a), cos(a)) * c * 0.985 + 0.5 - drift * 0.02;
    vec3 prev = texture(iChannel1, rot).rgb;
    vec3 src = texture(iChannel0, uv).rgb;
    float mask = step(0.82, fract(src.r * 3.0 + iTime * 0.2)) * (1.0 - freeze);
    fragColor = vec4(mix(prev * decay, src, mask * 0.6), 1.0);
}
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::ParamType;

    #[test]
    fn builtin_shaders_compile() {
        let params: Vec<ParamDecl> = [
            ("speed", ParamType::Float),
            ("aberration", ParamType::Float),
            ("flash", ParamType::Float),
            ("decay", ParamType::Float),
            ("drift", ParamType::Vec2),
            ("freeze", ParamType::Float),
        ]
        .into_iter()
        .map(|(name, ty)| ParamDecl { name: name.into(), ty })
        .collect();
        for src in [NEW_NODE, PLASMA, CHROMA, FEEDBACK] {
            compile(src, &params).unwrap();
        }
    }

    #[test]
    fn errors_use_user_line_numbers() {
        // With params the prelude grows; line numbers must still match the user's source.
        let params = [ParamDecl { name: "k".into(), ty: ParamType::Float }];
        let err = compile("void mainImage(out vec4 c, in vec2 p) {\n  c = nope;\n}\n", &params)
            .unwrap_err();
        assert!(err.contains("line 2"), "{err}");
    }

    #[test]
    fn std140_layout() {
        let decl = |ty| ParamDecl { name: "p".into(), ty };
        let (offsets, size) =
            param_layout(&[decl(ParamType::Float), decl(ParamType::Vec2), decl(ParamType::Float)]);
        assert_eq!(offsets, [0, 8, 16]);
        assert_eq!(size, 32);
        assert_eq!(param_layout(&[]).1, 16);
    }
}
