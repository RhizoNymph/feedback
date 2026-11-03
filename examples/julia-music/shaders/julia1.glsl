// A Julia set whose constant c is the `seed` XY pad. The same control drives the Julia
// modulators, so what you hear is computed from exactly the set you see.
// The critical orbit (z0 = 0, z -> z^2 + c) is drawn as faint dots (its first 8 steps). The
// bright dot is `step`: the orbit point the melody is playing right now, set by the orbit_x and
// orbit_y modulators, so it lands exactly where the notes come from (on the orbit's cycle once
// it settles, since the patterns follow the period).
// Knobs: `view` is how much of the plane fits the screen, `hue` turns the palette and
// `glow` lifts the colour (tension drives it).
// outputs: interior
const int ITER = 128;

vec2 csq(vec2 z) { return vec2(z.x * z.x - z.y * z.y, 2.0 * z.x * z.y); }

void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 z = view * (fragCoord - 0.5 * iResolution.xy) / iResolution.y;
    vec2 p = z;
    vec2 c = seed;
    float n = 0.0;
    for (int i = 0; i < ITER; i++) {
        z = csq(z) + c;
        if (dot(z, z) > 16.0) break;
        n += 1.0;
    }
    float t = n / float(ITER);
    vec3 col = 0.5 + 0.5 * cos(hue + t * 12.0 + vec3(0.0, 0.6, 1.0));
    col *= step(t, 0.999) * (0.35 + 0.65 * glow);

    // The orbit: 8 steps from z1 = c, faint.
    vec2 o = vec2(0.0);
    for (int k = 0; k < 8; k++) {
        o = csq(o) + c;
        if (dot(o, o) > 4.0) break;
        col += 0.35 * vec3(1.0, 0.9, 0.7) * smoothstep(0.025, 0.0, length(p - o));
    }
    // The point being played, with a halo.
    float d = length(p - step);
    col += vec3(1.0, 0.85, 0.5) * (smoothstep(0.045, 0.0, d) + 0.25 * smoothstep(0.15, 0.0, d));
    fragColor = vec4(col, 1.0);
}

// Read by the `interior` probe: the fraction of a 16x16 grid over the view that stays
// bounded, i.e. how much of the set is "solid".
void mainOutputs(out vec4 values) {
    float inside = 0.0;
    for (int y = 0; y < 16; y++) {
        for (int x = 0; x < 16; x++) {
            vec2 z = view * (vec2(float(x), float(y)) / 15.0 - 0.5) * vec2(iResolution.x / iResolution.y, 1.0);
            float bounded = 1.0;
            for (int i = 0; i < 64; i++) {
                z = csq(z) + seed;
                if (dot(z, z) > 16.0) {
                    bounded = 0.0;
                    break;
                }
            }
            inside += bounded;
        }
    }
    values = vec4(inside / 256.0, 0.0, 0.0, 0.0);
}
