// The automaton's history: the top band is the current generation (`row`, 16 cells packed as
// bits by the `rule` script; `fresh` marks the ones born this generation). When `gen`
// changes, everything moves down one band, exactly, so each generation stays a crisp row of
// the classic picture. iChannel0 is this node's previous frame; its alpha remembers `gen`.
// Stored plain (red = alive, green = born); the `cells` node colours it.
const float ROWS = 24.0;

float bit(float bits, float i) {
    return mod(floor(bits * 65536.0 / exp2(i)), 2.0);
}

void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    float band = floor(iResolution.y / ROWS);
    float before = texture(iChannel0, vec2(0.5) / iResolution.xy).a;
    bool moved = abs(before - gen) > 0.25 / 64.0;
    if (fragCoord.y >= iResolution.y - band) {
        float i = floor(fragCoord.x / iResolution.x * 16.0);
        fragColor = vec4(bit(row, i), bit(fresh, i), 0.0, gen);
    } else {
        vec2 from = fragCoord + vec2(0.0, moved ? band : 0.0);
        fragColor = vec4(texture(iChannel0, from / iResolution.xy).rgb, gen);
    }
}
