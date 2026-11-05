// Folds iChannel0 into a rotating kaleidoscope.
const float SEGMENTS = 8.0;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 p = (fragCoord - 0.5 * iResolution.xy) / iResolution.y;
    float r = length(p);
    float a = atan(p.y, p.x) + iTime * 0.1;
    float seg = 6.2831 / SEGMENTS;
    a = mod(a, seg);
    a = abs(a - seg * 0.5);
    vec2 q = r * vec2(cos(a), sin(a));
    q.x *= iResolution.y / iResolution.x;
    fragColor = vec4(texture(iChannel0, q + 0.5).rgb, 1.0);
}
