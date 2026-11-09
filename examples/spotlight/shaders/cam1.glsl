// A mask of everything matching the prompts in the picture wired into iChannel0: white where
// found. Wire the mask into a Composite's mask input (Mask, Masked Blend).
// The prompts are the text control named on the @segment line (`;` between several): type
// into it in the control bar. Add a // @video line to segment a source directly instead.
// @segment {who}
const float VIEW = 3.0;   // 0 mask (white where found), 1 cutout (video only there), 2 preview (instances tinted), 3 the video as is, in step with the mask
const float SOFT = 1.0;   // 1 soft edges, 0 hard
const float FIT = 1.0;    // 0 stretch, 1 fill the frame (crops), 2 fit inside (bars)
const float MIRROR = 0.0; // 1 flips left-right, like a mirror
const float ZOOM = 1.0;
// iMask: r coverage, g instance (int(g * 255.0 + 0.5), 1..), b prompt (1.. in the order written).
// outputs: amount, x, y, top
vec2 videoUv(vec2 uv) {
    if (MIRROR > 0.5) uv.x = 1.0 - uv.x;
    float frame = iResolution.x / iResolution.y;
    float video = iVideoResolution.x / iVideoResolution.y;
    vec2 scale = vec2(1.0);
    if (FIT > 0.5 && FIT < 1.5) scale = frame > video ? vec2(1.0, video / frame) : vec2(frame / video, 1.0);
    if (FIT >= 1.5) scale = frame > video ? vec2(frame / video, 1.0) : vec2(1.0, video / frame);
    return (uv - 0.5) * scale / ZOOM + 0.5;
}
float coverage(vec2 v) {
    float m = texture(iMask, v).r;
    return SOFT > 0.5 ? m : step(0.5, m);
}
vec3 instanceColor(float i) { return 0.55 + 0.45 * cos(6.2831 * (i * 0.618 + vec3(0.0, 0.33, 0.67))); }
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    if (iVideoResolution.x <= 0.0) {
        float s = step(0.5, fract((fragCoord.x + fragCoord.y) / 48.0 - iTime * 0.5));
        fragColor = vec4(vec3(0.05 + 0.03 * s), 1.0);
        return;
    }
    vec2 v = videoUv(uv);
    if (any(lessThan(v, vec2(0.0))) || any(greaterThan(v, vec2(1.0)))) {
        fragColor = vec4(0.0, 0.0, 0.0, 1.0);
        return;
    }
    float a = coverage(v);
    vec3 video = texture(iVideo, v).rgb;
    if (VIEW < 0.5) {
        fragColor = vec4(vec3(a), 1.0);
    } else if (VIEW < 1.5) {
        fragColor = vec4(video * a, a);
    } else if (VIEW > 2.5) {
        fragColor = vec4(video, 1.0);
    } else {
        ivec2 size = textureSize(iMask, 0);
        ivec2 p = clamp(ivec2(v * vec2(size)), ivec2(0), size - 1);
        float id = floor(texelFetch(iMask, p, 0).g * 255.0 + 0.5);
        // Outline where the instance changes.
        float edge = 0.0;
        for (int k = 0; k < 4; k++) {
            ivec2 o = ivec2(k == 0 ? 2 : k == 1 ? -2 : 0, k == 2 ? 2 : k == 3 ? -2 : 0);
            edge = max(edge, step(0.5, abs(floor(texelFetch(iMask, clamp(p + o, ivec2(0), size - 1), 0).g * 255.0 + 0.5) - id)));
        }
        vec3 tint = id > 0.0 ? mix(video, instanceColor(id), 0.45 * a) : video * 0.6;
        fragColor = vec4(mix(tint, vec3(1.0), edge), 1.0);
    }
}
// How much of the frame the instances cover, their centre (0..1) and their highest point.
void mainOutputs(out vec4 values) {
    float total = 0.0;
    vec2 centre = vec2(0.0);
    float top = 0.0;
    for (int y = 0; y < 16; y++) {
        for (int x = 0; x < 16; x++) {
            vec2 uv = (vec2(x, y) + 0.5) / 16.0;
            vec2 v = videoUv(uv);
            float a = step(0.5, texture(iMask, clamp(v, 0.0, 1.0)).r);
            total += a;
            centre += a * uv;
            if (a > 0.0) top = max(top, uv.y);
        }
    }
    values = vec4(total / 256.0, total > 0.0 ? centre / total : vec2(0.5), top);
}
