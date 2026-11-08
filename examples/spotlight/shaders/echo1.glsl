// Echoes of you: the mask (iChannel0), smeared up and fading into colour, so every move
// leaves a glowing ghost behind. iChannel1 is this node's last frame.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    float now = texture(iChannel0, uv).r;
    vec3 before = texture(iChannel1, (uv - 0.5) * 0.995 + 0.5 + vec2(0.0, -0.002)).rgb * echo;
    // The ghost's hue turns slowly with the bar.
    vec3 tint = 0.5 + 0.5 * cos(6.2831 * (iBar * 0.125 + vec3(0.0, 0.33, 0.67)));
    // Only the outline of the mask feeds the echo, so the ghost is a trace of the edges.
    float px = 2.0 / iResolution.y;
    float edge = abs(now - texture(iChannel0, uv + vec2(px, 0.0)).r) + abs(now - texture(iChannel0, uv + vec2(0.0, px)).r);
    fragColor = vec4(max(before, tint * clamp(edge * 2.0, 0.0, 1.0)), 1.0);
}
