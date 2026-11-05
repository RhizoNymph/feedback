// The foxes: pairs of amber eyes in the dark, as many as there are foxes (`foxes`, from the
// meadow script), drifting and blinking. Each bass note (`glow`) makes them glow. On its
// own it's mostly black, so its track blends over the meadow with `add` or `screen`.
float hash(vec2 p) {
    return fract(sin(dot(p, vec2(41.3, 289.1))) * 15731.743);
}

void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 p = fragCoord / iResolution.y;
    vec3 col = vec3(0.0);
    vec2 g = p * vec2(5.0, 5.0) + vec2(iTime * 0.05, 0.0);
    vec2 cell = floor(g);
    float r = hash(cell);
    float here = step(r, foxes);
    vec2 at = vec2(hash(cell + 2.0), hash(cell + 5.0)) * 0.5 + 0.25;
    at += 0.06 * vec2(sin(iTime * 0.7 + r * 9.0), cos(iTime * 0.5 + r * 7.0));
    vec2 q = fract(g) - at;
    float blink = step(0.06, fract(iTime * 0.21 + r));
    float eyes = 0.0;
    for (int s = -1; s <= 1; s += 2) {
        vec2 e = (q - vec2(0.045 * float(s), 0.0)) * vec2(1.0, 1.8);
        eyes += 0.0006 / (dot(e, e) + 0.0004);
    }
    col += vec3(1.0, 0.55, 0.12) * eyes * blink * here * (0.35 + 0.65 * glow);
    fragColor = vec4(col, 1.0);
}
