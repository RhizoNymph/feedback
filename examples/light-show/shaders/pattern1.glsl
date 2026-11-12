// Bars of colour scrolling across on the beat, with a flash on each bar's downbeat.
// The six LED strips each read a column of this picture (left strip, left column).
// Controls: speed (bars per beat), flash (the downbeat flash).
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    float x = uv.x * 3.0 - iBeat * speed * 0.25;
    vec3 c = 0.5 + 0.5 * cos(6.28318 * (fract(x) + vec3(0.0, 0.33, 0.67)));
    // Each bar fades toward its edge, and climbs the strips over a beat.
    float bar = smoothstep(0.0, 0.25, fract(x)) * smoothstep(1.0, 0.75, fract(x));
    float climb = smoothstep(0.0, 0.2, fract(uv.y - iBeat));
    c *= mix(0.15, 1.0, bar) * mix(0.4, 1.0, climb);
    c += flash * pow(1.0 - fract(iBeat / 4.0), 8.0);
    fragColor = vec4(c, 1.0);
}
