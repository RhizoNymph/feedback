// Lights up what moved since the last frame of iChannel0 (wire a camera in); outputs motion per side.
// @self 1
// outputs: left, right, bottom, top
// Alpha keeps this frame's brightness so the next frame can compare against it.
const vec3 COLOR = vec3(1.0, 0.35, 0.1);
const float GAIN = 6.0;
const float DIM = 0.35;
float luma(vec3 c) { return dot(c, vec3(0.299, 0.587, 0.114)); }
float moved(vec2 uv) {
    return abs(luma(texture(iChannel0, uv).rgb) - texture(iChannel1, uv).a);
}
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec3 src = texture(iChannel0, uv).rgb;
    float m = clamp(moved(uv) * GAIN - 0.1, 0.0, 1.0);
    fragColor = vec4(mix(src * DIM, COLOR, m), luma(src));
}
// How much moved in each half of the frame, 0..1, for probes.
void mainOutputs(out vec4 values) {
    vec4 sum = vec4(0.0);
    for (int y = 0; y < 12; y++) {
        for (int x = 0; x < 12; x++) {
            vec2 uv = (vec2(x, y) + 0.5) / 12.0;
            float m = clamp(moved(uv) * GAIN - 0.1, 0.0, 1.0);
            sum += m * vec4(step(uv.x, 0.5), step(0.5, uv.x), step(uv.y, 0.5), step(0.5, uv.y));
        }
    }
    values = clamp(sum / 72.0 * 3.0, 0.0, 1.0);
}
