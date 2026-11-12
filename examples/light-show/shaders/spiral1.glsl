// A gobo for the middle heads: three arms of a spiral, turning slowly.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 p = fragCoord / iResolution.xy * 2.0 - 1.0;
    float a = atan(p.y, p.x);
    float r = length(p);
    float arm = sin(3.0 * a + r * 9.0 - iBeat * 0.5);
    float open = smoothstep(0.1, 0.4, arm) * smoothstep(1.0, 0.85, r);
    fragColor = vec4(vec3(open), 1.0);
}
