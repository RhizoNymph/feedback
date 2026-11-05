// A video file, looping in real time. Choose the file above the code.
// @video file:media/loop.mp4
const float FIT = 1.0;    // 0 stretch, 1 fill the frame (crops), 2 fit inside (bars)
const float MIRROR = 0.0; // 1 flips left-right, like a mirror
const float ZOOM = 1.0;
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    if (iVideoResolution.x <= 0.0) {
        // Waiting for the source (its status is shown above the code).
        float s = step(0.5, fract((fragCoord.x + fragCoord.y) / 48.0 - iTime * 0.5));
        fragColor = vec4(vec3(0.05 + 0.03 * s), 1.0);
        return;
    }
    if (MIRROR > 0.5) uv.x = 1.0 - uv.x;
    float frame = iResolution.x / iResolution.y;
    float video = iVideoResolution.x / iVideoResolution.y;
    vec2 scale = vec2(1.0);
    if (FIT > 0.5 && FIT < 1.5) scale = frame > video ? vec2(1.0, video / frame) : vec2(frame / video, 1.0);
    if (FIT >= 1.5) scale = frame > video ? vec2(frame / video, 1.0) : vec2(1.0, video / frame);
    vec2 v = (uv - 0.5) * scale / ZOOM + 0.5;
    bool inside = all(greaterThanEqual(v, vec2(0.0))) && all(lessThanEqual(v, vec2(1.0)));
    fragColor = inside ? vec4(texture(iVideo, v).rgb, 1.0) : vec4(0.0, 0.0, 0.0, 1.0);
}
