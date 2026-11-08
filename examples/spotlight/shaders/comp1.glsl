// Blends iChannel1 over iChannel0 only where iChannel2 (a mask, e.g. Segment Mask) is bright.
// MODE: 0 normal, 1 add, 2 multiply, 3 screen, 4 difference. INVERT 1 applies it outside the mask.
const int MODE = 0;
const float OPACITY = 1.0;
const float INVERT = 0.0;
const float FEATHER = 0.1;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec3 a = texture(iChannel0, uv).rgb;
    vec3 b = texture(iChannel1, uv).rgb;
    float m = dot(texture(iChannel2, uv).rgb, vec3(0.299, 0.587, 0.114));
    m = smoothstep(0.5 - FEATHER, 0.5 + FEATHER, m);
    if (INVERT > 0.5) m = 1.0 - m;
    vec3 r = b;
    if (MODE == 1) { r = a + b; }
    else if (MODE == 2) { r = a * b; }
    else if (MODE == 3) { r = 1.0 - (1.0 - a) * (1.0 - b); }
    else if (MODE == 4) { r = abs(a - b); }
    fragColor = vec4(mix(a, r, m * OPACITY), 1.0);
}
