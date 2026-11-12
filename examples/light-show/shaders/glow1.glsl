// Adds a soft bloom around the bright parts of iChannel0.
const float THRESHOLD = 0.6;
const float INTENSITY = 1.0;
const float RADIUS = 12.0;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec3 base = texture(iChannel0, uv).rgb;
    vec3 glow = vec3(0.0);
    float wsum = 0.0;
    for (int i = 0; i < 24; i++) {
        float a = float(i) * 2.39996;
        float r = sqrt(float(i) / 24.0) * RADIUS;
        vec2 o = vec2(cos(a), sin(a)) * r / iResolution.xy;
        vec3 s = texture(iChannel0, uv + o).rgb;
        glow += max(s - THRESHOLD, 0.0);
        wsum += 1.0;
    }
    fragColor = vec4(base + glow / wsum * INTENSITY * 4.0, 1.0);
}
