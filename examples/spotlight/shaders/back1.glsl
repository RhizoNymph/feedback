// Blends iChannel1 over iChannel0. MODE: 0 add, 1 multiply, 2 screen, 3 difference, 4 overlay.
const int MODE = 2;
const float OPACITY = 1.0;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec3 a = texture(iChannel0, uv).rgb;
    vec3 b = texture(iChannel1, uv).rgb;
    vec3 r = a + b;
    if (MODE == 1) { r = a * b; }
    else if (MODE == 2) { r = 1.0 - (1.0 - a) * (1.0 - b); }
    else if (MODE == 3) { r = abs(a - b); }
    else if (MODE == 4) { r = mix(2.0 * a * b, 1.0 - 2.0 * (1.0 - a) * (1.0 - b), step(0.5, a)); }
    fragColor = vec4(mix(a, r, OPACITY), 1.0);
}
