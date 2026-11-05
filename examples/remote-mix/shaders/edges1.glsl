// Sobel edges of iChannel0.
const float STRENGTH = 2.0;
float luma(vec2 uv) { return dot(texture(iChannel0, uv).rgb, vec3(0.299, 0.587, 0.114)); }
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec2 e = 1.0 / iResolution.xy;
    float tl = luma(uv + e * vec2(-1.0, 1.0));
    float t  = luma(uv + e * vec2(0.0, 1.0));
    float tr = luma(uv + e * vec2(1.0, 1.0));
    float l  = luma(uv + e * vec2(-1.0, 0.0));
    float r  = luma(uv + e * vec2(1.0, 0.0));
    float bl = luma(uv + e * vec2(-1.0, -1.0));
    float b  = luma(uv + e * vec2(0.0, -1.0));
    float br = luma(uv + e * vec2(1.0, -1.0));
    float gx = -tl - 2.0 * l - bl + tr + 2.0 * r + br;
    float gy = -tl - 2.0 * t - tr + bl + 2.0 * b + br;
    fragColor = vec4(vec3(length(vec2(gx, gy)) * STRENGTH), 1.0);
}
