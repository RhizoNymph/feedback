// The cut-up: the tape (iChannel0) through one of six looks, picked by the editor script on
// the 16ths: 0 straight, 1 mirrored, 2 kaleidoscope (`seg` segments), 3 RGB split (`split`),
// 4 posterized blocks, 5 negative. `hold` freezes the last frame (iChannel1, this node's
// own) for a stutter; `punch` flashes on each cut.
vec3 tape(vec2 uv) {
    return texture(iChannel0, uv).rgb;
}

void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    if (hold > 0.5) {
        fragColor = texture(iChannel1, uv);
        return;
    }
    int f = int(fx + 0.5);
    float aspect = iResolution.x / iResolution.y;
    vec3 col;
    if (f == 1) {
        col = tape(vec2(0.5 - abs(uv.x - 0.5), uv.y));
    } else if (f == 2) {
        vec2 p = (uv - 0.5) * vec2(aspect, 1.0);
        float n = max(2.0, floor(seg + 0.5));
        float w = 6.2831853 / n;
        float a = atan(p.y, p.x) + iBeat * 0.25;
        a = abs(mod(a, w) - 0.5 * w);
        vec2 q = length(p) * vec2(cos(a), sin(a));
        col = tape(q / vec2(aspect, 1.0) + 0.5);
    } else if (f == 3) {
        vec2 d = vec2(0.03 * split, 0.004);
        col = vec3(tape(uv + d).r, tape(uv).g, tape(uv - d).b);
    } else if (f == 4) {
        vec2 cells = vec2(48.0, 27.0);
        vec3 c = tape((floor(uv * cells) + 0.5) / cells);
        col = floor(c * 4.0 + 0.5) / 4.0;
    } else if (f == 5) {
        col = 1.0 - tape(uv);
    } else {
        col = tape(uv);
    }
    col += punch * 0.2;
    fragColor = vec4(col, 1.0);
}
