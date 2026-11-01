// Feedback trails: iChannel0 is the Julia set, iChannel1 this node's previous frame.
// The `motion` probe measures how much this image changes, which opens the reverb.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec2 c = uv - 0.5;
    float a = 0.003;
    vec2 rot = mat2(cos(a), -sin(a), sin(a), cos(a)) * c * 0.992 + 0.5;
    vec3 prev = texture(iChannel1, rot).rgb * 0.94;
    vec3 src = texture(iChannel0, uv).rgb;
    fragColor = vec4(max(prev, src), 1.0);
}
