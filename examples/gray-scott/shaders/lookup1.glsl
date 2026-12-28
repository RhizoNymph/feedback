// The picture in iChannel0 recoloured through the ramp in iChannel1: each pixel's brightness
// picks a colour along the ramp's middle row (dark at the left end, bright at the right).
//   amount  how much of the ramp's colour replaces the picture's
//   shift   slides along the ramp; past either end it bounces back, so it never jumps
//   spread  above 1 stretches the picture's brightness over more of the ramp
float luma(vec3 c) { return dot(c, vec3(0.299, 0.587, 0.114)); }

void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec3 pic = texture(iChannel0, uv).rgb;
    float t = (luma(pic) - 0.5) * spread + 0.5 + shift;
    // Mirrored wrap: 0..1..2 runs along the ramp and back.
    t = 1.0 - abs(1.0 - mod(t, 2.0));
    // Keep to texel centres so the ends don't blend with the edge.
    float w = float(textureSize(iChannel1, 0).x);
    float x = (0.5 + t * (w - 1.0)) / w;
    vec3 col = texture(iChannel1, vec2(x, 0.5)).rgb;
    fragColor = vec4(mix(pic, col, amount), 1.0);
}
