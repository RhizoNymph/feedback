// The stage: what moved, with smoky trails, and each voice lighting its own edge of the
// frame as it plays: bass on the left, lead on the right, drum along the bottom, shimmer
// across the top. iChannel0 is the motion node, iChannel1 this node's last frame.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec3 now = texture(iChannel0, uv).rgb;
    // The trails rise slowly, like smoke, and fade by `trail`.
    vec3 before = texture(iChannel1, uv - vec2(0.0, 0.0015)).rgb * trail;
    vec3 col = max(now, before);
    vec3 cb = vec3(1.0, 0.25, 0.1);
    vec3 cl = vec3(0.15, 0.55, 1.0);
    vec3 cd = vec3(1.0, 0.75, 0.2);
    vec3 cs = vec3(0.75, 0.4, 1.0);
    col += cb * bass * exp(-uv.x * 7.0) * 0.5;
    col += cl * lead * exp(-(1.0 - uv.x) * 7.0) * 0.5;
    col += cd * drum * exp(-uv.y * 9.0) * 0.6;
    col += cs * shimmer * exp(-(1.0 - uv.y) * 9.0) * 0.6;
    // The split between the bass and lead halves, faintly.
    float aspect = iResolution.x / iResolution.y;
    col += vec3(0.08) * smoothstep(0.003, 0.0, abs(uv.x - 0.5) * aspect);
    fragColor = vec4(col, 1.0);
}
