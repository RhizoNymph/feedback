// Colours the reaction (iChannel0: red = 1 - u, green = v) like ink on wet paper, `hue` turning
// the palette. The gardener's playhead is the faint column at `scan`, with the four heights
// it listens at marked; they light up on each note (`flash`).
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec2 c = texture(iChannel0, uv).rg;
    float v = smoothstep(0.05, 0.4, c.y);
    vec3 paper = vec3(0.93, 0.9, 0.84);
    vec3 ink = 0.5 + 0.5 * cos(6.2831853 * (hue + vec3(0.0, 0.1, 0.25)) + (1.0 - c.x) * 2.0);
    vec3 col = mix(paper, ink * 0.35, v);
    // Shading from the gradient of v, so the pattern looks raised.
    vec2 px = 1.0 / iResolution.xy;
    float gx = texture(iChannel0, uv + vec2(px.x, 0.0)).g - texture(iChannel0, uv - vec2(px.x, 0.0)).g;
    col *= 1.0 - 2.0 * gx;

    float aspect = iResolution.x / iResolution.y;
    float dx = abs(uv.x - scan) * aspect;
    col = mix(col, vec3(0.1, 0.12, 0.2), 0.25 * smoothstep(0.004, 0.0, dx));
    for (int k = 0; k < 4; k++) {
        vec2 m = vec2((uv.x - scan) * aspect, uv.y - (0.2 + 0.2 * float(k)));
        float ring = smoothstep(0.004, 0.0, abs(length(m) - 0.018));
        col = mix(col, vec3(0.9, 0.25, 0.2), ring * (0.35 + 0.65 * flash));
    }
    fragColor = vec4(col, 1.0);
}
