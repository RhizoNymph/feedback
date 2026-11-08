// Beams from two lamps at the top corners of the stage, swinging to meet wherever the
// segmentation finds you (`aim`, the mask's centre across the frame) and opening wider the
// more of the frame you fill (`size`). Haze drifts through them; they pulse on the beat.
float hash(vec2 p) { return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453); }
float noise(vec2 p) {
    vec2 i = floor(p);
    vec2 f = fract(p);
    vec2 u = f * f * (3.0 - 2.0 * f);
    return mix(mix(hash(i), hash(i + vec2(1.0, 0.0)), u.x),
               mix(hash(i + vec2(0.0, 1.0)), hash(i + vec2(1.0, 1.0)), u.x), u.y);
}
float beam(vec2 p, vec2 from, vec2 to, float width) {
    vec2 d = normalize(to - from);
    vec2 q = p - from;
    float along = dot(q, d);
    float across = abs(q.x * d.y - q.y * d.x);
    // Widening cone, fading with distance from the lamp.
    float w = width * (0.2 + along);
    return along > 0.0 ? smoothstep(w, 0.0, across) * exp(-along * 0.9) : 0.0;
}
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    float aspect = iResolution.x / iResolution.y;
    vec2 p = fragCoord / iResolution.y;
    float smoke = noise(p * 3.0 + vec2(0.0, -iTime * 0.15)) * 0.6 + noise(p * 8.0 - iTime * 0.25) * 0.4;
    float pulse = 0.65 + 0.35 * exp(-fract(iBeat) * 3.0);
    vec2 target = vec2(aim * aspect, 0.35);
    float width = 0.04 + 0.25 * size;
    vec3 warm = vec3(1.0, 0.55, 0.2);
    vec3 cool = vec3(0.25, 0.5, 1.0);
    vec3 col = warm * beam(p, vec2(0.0, 1.05), target, width) + cool * beam(p, vec2(aspect, 1.05), target, width);
    col *= (0.35 + smoke * 1.1) * pulse;
    // A pool of light on the floor under you.
    col += mix(warm, cool, 0.5) * 0.25 * exp(-length((p - vec2(target.x, 0.05)) * vec2(1.0, 4.0)) * (6.0 - 4.0 * size));
    fragColor = vec4(col + vec3(0.015, 0.012, 0.02), 1.0);
}
