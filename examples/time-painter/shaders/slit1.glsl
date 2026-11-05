// Slit scan: every frame slides the picture along by `speed` pixels and paints a fresh slit
// of the camera (iChannel0) at the leading edge, so across the frame is time, not space:
// still things become stripes, moving things smear into shapes. `slit` is where in the
// camera the slit is taken, `vertical` turns the scan through 90 degrees, and speed 0
// freezes it. iChannel1 is this node's last frame.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec2 px = 1.0 / iResolution.xy;
    float v = step(0.5, vertical);
    float s = max(speed, 0.0);
    // The leading edge is the right side (the top, scanning vertically).
    float along = mix(uv.x, uv.y, v);
    float edge = s * mix(px.x, px.y, v);
    if (along > 1.0 - edge) {
        vec2 at = mix(vec2(slit, uv.y), vec2(uv.x, slit), v);
        fragColor = vec4(texture(iChannel0, at).rgb, 1.0);
    } else {
        fragColor = texture(iChannel1, uv + s * mix(vec2(px.x, 0.0), vec2(0.0, px.y), v));
    }
}
