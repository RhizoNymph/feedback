// Two rings of the same twelve notes: the first player inside, the second outside, turned
// by how far ahead it is (`ahead`), so the rings slide against each other while drifting
// and click into a new alignment at each lock. Each dot's colour is its pitch; `a` and `b`
// are where each player is, lighting on each note (`aflash`, `bflash`). While `locked`,
// spokes join the notes the two players sound together.
float figure(int i) {
    // E F# B C# D F# E C# B F# D C#, as in the phase script.
    if (i == 0 || i == 6) return 0.0;
    if (i == 1 || i == 5 || i == 9) return 2.0;
    if (i == 2 || i == 8) return 7.0;
    if (i == 3 || i == 7 || i == 11) return 9.0;
    return 10.0;
}

vec3 colour(float semis) {
    return 0.55 + 0.45 * cos(6.2831853 * (semis / 12.0 + hue + vec3(0.0, 0.33, 0.67)));
}

void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 p = (fragCoord - 0.5 * iResolution.xy) / iResolution.y;
    vec3 col = vec3(0.015, 0.015, 0.025);
    float ra = 0.22;
    float rb = 0.36;
    float turn = -ahead * 6.2831853;
    for (int i = 0; i < 12; i++) {
        float t = 6.2831853 * float(i) / 12.0;
        vec2 qa = ra * vec2(sin(t), cos(t));
        vec2 qb = rb * vec2(sin(t + turn), cos(t + turn));
        float semis = figure(i);
        float na = float(i) == mod(floor(a * 12.0 + 0.001), 12.0) ? 1.0 : 0.0;
        float nb = float(i) == mod(floor(b * 12.0 + 0.001), 12.0) ? 1.0 : 0.0;
        float da = length(p - qa);
        float db = length(p - qb);
        col += colour(semis) * (0.0004 + 0.0025 * na * aflash) / (da * da + 0.0006);
        col += colour(semis + 12.0) * (0.0003 + 0.0025 * nb * bflash) / (db * db + 0.0006);
        // Spokes out from each inner note, reaching the outer note sounding with it while
        // locked.
        vec2 ab = (rb - ra) * vec2(sin(t), cos(t));
        float s = clamp(dot(p - qa, ab) / dot(ab, ab), 0.0, 1.0);
        float dl = length(p - qa - ab * s);
        col += colour(semis) * 0.35 * locked * smoothstep(0.003, 0.0, dl);
    }
    fragColor = vec4(col * 0.6, 1.0);
}
