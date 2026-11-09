// The washed picture (iChannel0) with what the first mask (iChannel2) finds turned black, and
// the original picture (iChannel1) brought back wherever the optional second mask (iChannel3)
// finds something, over the black too.
//   black  how black the first mask's parts go (0 leaves them washed)
//   keep   how much of the original comes back in the second mask (0 ignores it)
const vec3 FILL = vec3(0.0);   // the colour the first mask's parts become
const float FEATHER = 0.1;     // softens the mask edges
const float GROW = 3.0;        // pixels the first mask grows by, to cover the rim the model leaves
float mask(vec4 m) {
    return smoothstep(0.5 - FEATHER, 0.5 + FEATHER, dot(m.rgb, vec3(0.299, 0.587, 0.114)));
}
// The first mask, grown: the most of it within GROW pixels.
float grown(vec2 uv) {
    float m = mask(texture(iChannel2, uv));
    for (int i = 0; i < 8; i++) {
        float a = float(i) * 0.7854;
        m = max(m, mask(texture(iChannel2, uv + vec2(cos(a), sin(a)) * GROW / iResolution.xy)));
    }
    return m;
}
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec3 col = mix(texture(iChannel0, uv).rgb, FILL, grown(uv) * black);
    col = mix(col, texture(iChannel1, uv).rgb, mask(texture(iChannel3, uv)) * keep);
    fragColor = vec4(col, 1.0);
}
