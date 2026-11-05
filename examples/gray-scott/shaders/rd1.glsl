// Gray-Scott reaction-diffusion: two chemicals, u feeding v, diffusing at different speeds.
// Stored as red = 1 - u and green = v: both sit near 0 almost everywhere, where the node's
// 16-bit floats are most precise (u itself sits near 1, where they'd lose the small steps). One step per frame on this node's previous frame (iChannel0). Depending
// on `feed` and `kill` the same rule grows coral, mazes, labyrinths or worms;
// the `gardener` script walks those through the seasons and drips v in at `drop` when
// `drip` pulses.
//
// The music is read back out of the picture: mainOutputs samples v at four heights along
// the column at `scan` (the gardener's playhead), and four probes carry those to the
// gardener, which plays a note wherever the column crosses into pattern.
// outputs: low, mid, high, top
// (u, v) at a point.
vec2 at(vec2 uv) {
    vec2 s = texture(iChannel0, uv).rg;
    return vec2(1.0 - s.x, s.y);
}

void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 px = 1.0 / iResolution.xy;
    vec2 uv = fragCoord * px;
    vec2 c = at(uv);
    vec2 lap = -c
        + 0.2 * (at(uv + vec2(px.x, 0.0)) + at(uv - vec2(px.x, 0.0)) + at(uv + vec2(0.0, px.y)) + at(uv - vec2(0.0, px.y)))
        + 0.05 * (at(uv + px) + at(uv - px) + at(uv + vec2(px.x, -px.y)) + at(uv + vec2(-px.x, px.y)));
    float reaction = c.x * c.y * c.y;
    float u = c.x + 1.0 * lap.x - reaction + feed * (1.0 - c.x);
    float v = c.y + 0.5 * lap.y + reaction - (feed + kill) * c.y;

    // A drop of v: a small disc wherever the gardener is pointing.
    vec2 d = (uv - drop) * vec2(iResolution.x / iResolution.y, 1.0);
    if (drip > 0.1 && length(d) < 0.04) {
        u = 0.5;
        v = 0.25 + 0.5 * drip;
    }
    fragColor = vec4(clamp(1.0 - u, 0.0, 1.0), clamp(v, 0.0, 1.0), 0.0, 1.0);
}

void mainOutputs(out vec4 values) {
    // v along the scan column at four heights, each averaged over a short stretch so a thin
    // stripe still registers.
    for (int k = 0; k < 4; k++) {
        float y = 0.2 + 0.2 * float(k);
        float sum = 0.0;
        for (int j = -3; j <= 3; j++) {
            sum += texture(iChannel0, vec2(scan, y + float(j) * 0.006)).g;
        }
        values[k] = sum / 7.0;
    }
}
