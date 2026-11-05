// The tracks' pictures, each blended over the ones before it at its opacity.
// Generated from the tracks view; edits here are replaced.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec3 c = vec3(0.0);
    c = mix(c, texture(iChannel0, uv).rgb, feedback_mix_12); // meadow: normal
    c = mix(c, c + texture(iChannel1, uv).rgb, feedback_mix_14); // den: add
    fragColor = vec4(clamp(c, 0.0, 1.0), 1.0);
}
