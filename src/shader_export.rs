//! Exporting one node's shader to other tools: Shadertoy (controls baked in as constants) and
//! ISF (controls become ISF inputs: float, bool, event, point2D).

use crate::graph::{ControlKind, Param};

fn num(v: f32) -> String {
    let s = format!("{v:.6}");
    let s = s.trim_end_matches('0');
    if s.ends_with('.') { format!("{s}0") } else { s.to_string() }
}

/// Transport uniforms in terms of time, for hosts that don't have them.
fn transport_defines(bpm: f64, beats_per_bar: u32, time: &str) -> String {
    format!(
        "#define iBPM {bpm}\n#define iBeat ({time} * {bpm} / 60.0)\n#define iBar (iBeat / {bpb}.0)\n",
        bpm = num(bpm as f32),
        bpb = beats_per_bar.max(1),
    )
}

/// A Shadertoy "Image" shader: paste into shadertoy.com. Controls are baked in at their
/// current values; `iChannel0..3` stay as they are (wire the same inputs there); `iAudio`
/// maps to `iChannel3` (give it a Shadertoy audio input).
pub fn shadertoy(name: &str, source: &str, params: &[&Param], bpm: f64, beats_per_bar: u32) -> String {
    let mut out = format!("// {name}, exported from feedback.\n// Controls are baked in as constants at their current values.\n");
    for p in params {
        match p.kind {
            ControlKind::XyPad => out.push_str(&format!("const vec2 {} = vec2({}, {});\n", p.name, num(p.value[0]), num(p.value[1]))),
            _ => out.push_str(&format!("const float {} = {};\n", p.name, num(p.value[0]))),
        }
    }
    out.push_str(&transport_defines(bpm, beats_per_bar, "iTime"));
    if source.contains("iAudio") {
        out.push_str("// iAudio: put a Shadertoy audio input (Music/Microphone) on iChannel3.\n#define iAudio iChannel3\n");
    }
    if source.contains("iMask") {
        out.push_str("// iMask: put a mask (e.g. a Buffer) on iChannel3; r is coverage.\n#define iMask iChannel3\n");
    }
    if source.contains("iVideo") {
        let what = match crate::video::Spec::parse(source) {
            Some(crate::video::Spec::Image(path)) => format!("a Texture input with your picture ({path})"),
            _ => "a Webcam or Video input".to_string(),
        };
        out.push_str(&format!("// iVideo: put {what} on iChannel2.\n#define iVideo iChannel2\n#define iVideoResolution iChannelResolution[2].xy\n"));
    }
    out.push('\n');
    out.push_str(source);
    out
}

/// An ISF fragment shader (for Resolume, VDMX, MadMapper, etc.). Controls become inputs;
/// `iChannel0` becomes the `inputImage` input (effects), other channels become image inputs.
pub fn isf(name: &str, description: &str, source: &str, params: &[&Param], bpm: f64, beats_per_bar: u32) -> String {
    let mut inputs = Vec::new();
    let mut defines = String::new();
    for i in 0..4 {
        if source.contains(&format!("iChannel{i}")) {
            let input = if i == 0 { "inputImage".to_string() } else { format!("image{i}") };
            inputs.push(format!("{{ \"NAME\": \"{input}\", \"TYPE\": \"image\" }}"));
            defines.push_str(&format!("#define iChannel{i} {input}\n"));
        }
    }
    if source.contains("iMask") {
        inputs.push("{ \"NAME\": \"maskImage\", \"TYPE\": \"image\" }".to_string());
        defines.push_str("#define iMask maskImage\n");
    }
    if source.contains("iVideo") {
        inputs.push("{ \"NAME\": \"videoImage\", \"TYPE\": \"image\" }".to_string());
        defines.push_str("#define iVideoResolution IMG_SIZE(videoImage)\n#define iVideo videoImage\n");
    }
    for p in params {
        let (lo, hi) = (num(p.min), num(p.max));
        match p.kind {
            ControlKind::Slider | ControlKind::Knob | ControlKind::Audio => inputs.push(format!(
                "{{ \"NAME\": \"{}\", \"TYPE\": \"float\", \"DEFAULT\": {}, \"MIN\": {lo}, \"MAX\": {hi} }}",
                p.name,
                num(p.value[0])
            )),
            ControlKind::Toggle => {
                inputs.push(format!(
                    "{{ \"NAME\": \"{}_on\", \"TYPE\": \"bool\", \"DEFAULT\": {} }}",
                    p.name,
                    p.value[0] > 0.5
                ));
                defines.push_str(&format!("#define {0} ({0}_on ? 1.0 : 0.0)\n", p.name));
            }
            ControlKind::Button => {
                inputs.push(format!("{{ \"NAME\": \"{}_event\", \"TYPE\": \"event\" }}", p.name));
                defines.push_str(&format!("#define {0} ({0}_event ? 1.0 : 0.0)\n", p.name));
            }
            ControlKind::XyPad => inputs.push(format!(
                "{{ \"NAME\": \"{}\", \"TYPE\": \"point2D\", \"DEFAULT\": [{}, {}], \"MIN\": [{lo}, {lo}], \"MAX\": [{hi}, {hi}] }}",
                p.name,
                num(p.value[0]),
                num(p.value[1])
            )),
            // Not a uniform (and not passed here).
            ControlKind::Text => {}
        }
    }
    let header = format!(
        "/*{{\n  \"DESCRIPTION\": \"{}\",\n  \"CREDIT\": \"feedback ({name})\",\n  \"ISFVSN\": \"2\",\n  \"CATEGORIES\": [\"feedback\"],\n  \"INPUTS\": [\n    {}\n  ]\n}}*/\n",
        description.replace('"', "'"),
        inputs.join(",\n    ")
    );
    let mut out = header;
    out.push_str("#define iResolution vec3(RENDERSIZE, 1.0)\n#define iTime TIME\n#define iTimeDelta TIMEDELTA\n#define iFrame FRAMEINDEX\n#define iFrameRate (1.0 / max(TIMEDELTA, 1e-4))\n#define iMouse vec4(0.0)\n");
    out.push_str(&transport_defines(bpm, beats_per_bar, "TIME"));
    out.push_str(&defines);
    // ISF reads images through IMG_NORM_PIXEL; channels are only ever passed to texture().
    if source.contains("iChannel") || source.contains("iVideo") || source.contains("iMask") {
        out.push_str("#define texture(img, uv) IMG_NORM_PIXEL(img, uv)\n");
    }
    out.push('\n');
    out.push_str(source);
    out.push_str("\n\nvoid main() {\n    vec4 color = vec4(0.0, 0.0, 0.0, 1.0);\n    mainImage(color, gl_FragCoord.xy);\n    gl_FragColor = color;\n}\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::Graph;

    #[test]
    fn exports_controls() {
        let g = Graph::starter();
        let fb = &g.nodes[2];
        let params: Vec<&Param> = g.params_for(fb.id).collect();
        let toy = shadertoy("feedback1", &fb.source, &params, 120.0, 4);
        assert!(toy.contains("const float decay = 0.975"));
        assert!(toy.contains("const vec2 drift = vec2(0.0, 0.0);"));
        assert!(toy.contains("#define iBeat (iTime * 120.0 / 60.0)"));
        // The Shadertoy version compiles with our own GLSL front end once the uniforms that
        // Shadertoy provides are declared.
        crate::shaders::compile(&toy, &[]).unwrap();

        let isf = isf("feedback1", "Feedback", &fb.source, &params, 120.0, 4);
        let json_end = isf.find("}*/").unwrap();
        let json: serde_json::Value = serde_json::from_str(&isf[2..json_end + 1]).expect("valid ISF JSON");
        let names: Vec<&str> = json["INPUTS"].as_array().unwrap().iter().map(|i| i["NAME"].as_str().unwrap()).collect();
        assert!(names.contains(&"inputImage"));
        assert!(names.contains(&"freeze_on"));
        assert!(names.contains(&"drift"));
        assert!(isf.contains("#define freeze (freeze_on ? 1.0 : 0.0)"));
        assert!(isf.contains("gl_FragColor = color;"));
    }
}
