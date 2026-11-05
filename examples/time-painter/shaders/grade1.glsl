// The finished picture: the slit scan (iChannel0) with a colour wash turning through `hue`,
// a vignette, a lift on each note (`flash`), and the live camera (iChannel1) small in the
// corner with the slit marked on it, so you can see where the painting comes from.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec3 col = texture(iChannel0, uv).rgb;
    vec3 tint = 0.5 + 0.5 * cos(6.2831853 * (hue + vec3(0.0, 0.33, 0.67)));
    col = mix(col, col * tint * 1.5, 0.35) + flash * 0.06;
    col *= smoothstep(1.15, 0.35, length(uv - 0.5));

    if (inset > 0.5) {
        vec2 q = (uv - vec2(0.02, 0.03)) / 0.22;
        if (all(greaterThan(q, vec2(0.0))) && all(lessThan(q, vec2(1.0)))) {
            vec3 c = texture(iChannel1, q).rgb;
            bool vert = vertical > 0.5;
            float d = abs((vert ? q.y : q.x) - slit) * 0.22 * (vert ? iResolution.y : iResolution.x);
            col = mix(c, vec3(1.0, 0.2, 0.3), smoothstep(1.5, 0.0, d));
        }
        // A thin frame round the inset.
        vec2 e = abs(q - 0.5) - 0.5;
        float frame = max(e.x * 0.22 * iResolution.x, e.y * 0.22 * iResolution.y);
        col = mix(col, vec3(0.9), smoothstep(1.5, 0.0, abs(frame)) * step(frame, 1.5));
    }
    fragColor = vec4(col, 1.0);
}
