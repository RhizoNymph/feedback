// Shift hue, scale saturation and brightness of iChannel0.
const float HUE_SHIFT = 0.1;   // turns per second
const float SATURATION = 1.2;
const float BRIGHTNESS = 1.0;
vec3 rgb2hsv(vec3 c) {
    vec4 K = vec4(0.0, -1.0 / 3.0, 2.0 / 3.0, -1.0);
    vec4 p = mix(vec4(c.bg, K.wz), vec4(c.gb, K.xy), step(c.b, c.g));
    vec4 q = mix(vec4(p.xyw, c.r), vec4(c.r, p.yzx), step(p.x, c.r));
    float d = q.x - min(q.w, q.y);
    return vec3(abs(q.z + (q.w - q.y) / (6.0 * d + 1e-10)), d / (q.x + 1e-10), q.x);
}
vec3 hsv2rgb(vec3 c) {
    vec3 p = abs(fract(c.xxx + vec3(1.0, 2.0 / 3.0, 1.0 / 3.0)) * 6.0 - 3.0);
    return c.z * mix(vec3(1.0), clamp(p - 1.0, 0.0, 1.0), c.y);
}
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec3 hsv = rgb2hsv(texture(iChannel0, fragCoord / iResolution.xy).rgb);
    hsv.x = fract(hsv.x + iTime * HUE_SHIFT);
    hsv.y = clamp(hsv.y * SATURATION, 0.0, 1.0);
    hsv.z *= BRIGHTNESS;
    fragColor = vec4(hsv2rgb(hsv), 1.0);
}
