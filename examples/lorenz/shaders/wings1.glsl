// The Lorenz butterfly, drawn by the `lorenz` script. `head` (x, y) and `height` are where
// the flight is now; `tail` and `tail_height` where it was 20 ms ago, so every frame paints
// the last stretch as a line, and iChannel0 (this node's previous frame) keeps the old ones,
// fading by `fade`. `turn` spins the camera round the attractor's axis. Each note brightens
// the line (`flash`); `wing` tints it by the wing it's on.
vec2 project(vec3 p) {
    float a = iTime * turn;
    float c = cos(a);
    float s = sin(a);
    float across = c * p.x - s * p.y;
    return vec2(across * 0.62, (p.z - 0.42) * 1.15);
}

float segment(vec2 p, vec2 a, vec2 b) {
    vec2 ab = b - a;
    float t = clamp(dot(p - a, ab) / max(dot(ab, ab), 1e-7), 0.0, 1.0);
    return length(p - a - ab * t);
}

void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec2 p = (fragCoord - 0.5 * iResolution.xy) / iResolution.y;
    vec3 prev = texture(iChannel0, uv).rgb * fade;
    vec2 a = project(vec3(head, height));
    vec2 b = project(vec3(tail, tail_height));
    float d = segment(p, a, b);
    vec3 tint = mix(vec3(0.3, 0.65, 1.0), vec3(1.0, 0.42, 0.22), wing);
    vec3 line = tint * (0.5 + 1.5 * flash) * smoothstep(0.0035, 0.0, d);
    vec3 halo = tint * 0.12 * flash * smoothstep(0.05, 0.0, d);
    fragColor = vec4(min(prev + line + halo, vec3(1.2)), 1.0);
}
