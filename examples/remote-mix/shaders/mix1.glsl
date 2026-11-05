// The tracks' pictures, each blended over the ones before it at its opacity.
// Generated from the tracks view; edits here are replaced.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec3 c = vec3(0.0);
    c = mix(c, texture(iChannel0, uv).rgb, feedback_mix_7); // camera: normal
    c = mix(c, 1.0 - (1.0 - c) * (1.0 - texture(iChannel1, uv).rgb), feedback_mix_9); // ndi: screen
    c = mix(c, 1.0 - (1.0 - c) * (1.0 - texture(iChannel2, uv).rgb), feedback_mix_10); // spout: screen
    fragColor = vec4(clamp(c, 0.0, 1.0), 1.0);
}
