// The picture in iChannel0 washed with the ramp in iChannel1 (the ramp node, or any picture).
// It glitters where the ramp is silvery and glows where it's blue, each as strongly as the ramp
// is silver or blue there (so they fade in and out along the gradient together with the colour).
//   amount     how much of the ramp goes over the picture
//   glitter    sparkle in the silver
//   glow       bloom and haze in the blue
//   threshold  how bright the picture must be to bloom
const vec3 WHITE = vec3(1.0, 1.0, 1.0);
const vec3 SILVER = vec3(0.72, 0.75, 0.80);
const vec3 BLUE = vec3(0.08, 0.32, 1.0);
const float MODE = 1.0;          // 0 mix, 1 overlay (keeps the picture's shading, but darks stay dark), 2 screen, 3 multiply
const float SPARKLE_CELLS = 40.0; // glitter grid cells across the frame's height
const float TWINKLE = 1.5;       // twinkles per second
const float GLOW_RADIUS = 22.0;  // pixels

float hash(vec2 p) { return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453); }
vec2 hash2(vec2 p) { return vec2(hash(p), hash(p + 17.31)); }
float luma(vec3 c) { return dot(c, vec3(0.299, 0.587, 0.114)); }

// How far a colour has gone from silver toward `to`, 0..1 (0 when it heads the other way).
float toward(vec3 c, vec3 to) {
    vec3 d = to - SILVER;
    return clamp(dot(c - SILVER, d) / dot(d, d), 0.0, 1.0);
}

vec3 blend(vec3 a, vec3 b) {
    if (MODE > 2.5) return a * b;
    if (MODE > 1.5) return 1.0 - (1.0 - a) * (1.0 - b);
    if (MODE > 0.5) return mix(2.0 * a * b, 1.0 - 2.0 * (1.0 - a) * (1.0 - b), step(0.5, a));
    return b;
}

// Glints: one per grid cell at a random spot, each twinkling on its own clock, with a cross.
float sparkle(vec2 fragCoord, float cells, float seed) {
    vec2 p = fragCoord / iResolution.y * cells;
    vec2 cell = floor(p);
    float s = 0.0;
    for (int y = -1; y <= 1; y++) {
        for (int x = -1; x <= 1; x++) {
            vec2 c = cell + vec2(x, y);
            vec2 at = c + 0.15 + 0.7 * hash2(c + seed);
            float phase = hash(c * 1.7 + seed);
            float rate = 0.6 + 0.8 * hash(c * 2.3 + seed);
            float on = pow(max(0.0, sin(6.2832 * (iTime * TWINKLE * rate + phase))), 16.0);
            // In tenths of a cell: a dot about a tenth across, with arms about a third long.
            vec2 q = (p - at) * 10.0;
            float core = exp(-dot(q, q) * 1.5);
            float cross = exp(-abs(q.x) * 4.0 - abs(q.y) * 0.35) + exp(-abs(q.y) * 4.0 - abs(q.x) * 0.35);
            s += on * (core + 0.5 * cross);
        }
    }
    return s;
}

void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec3 pic = texture(iChannel0, uv).rgb;
    vec3 ramp = texture(iChannel1, uv).rgb;
    // How silver and how blue the ramp is here, 0..1: the glitter and glow follow these.
    float blue = toward(ramp, BLUE);
    float silver = 1.0 - max(toward(ramp, WHITE), blue);

    vec3 col = mix(pic, blend(pic, ramp), amount);

    // Glitter, brighter on the picture's highlights, a little cool.
    float g = sparkle(fragCoord, SPARKLE_CELLS, 0.0) + 0.6 * sparkle(fragCoord, SPARKLE_CELLS * 2.3, 9.0);
    col += vec3(0.92, 0.96, 1.0) * g * silver * glitter * (0.4 + luma(pic));

    // Glow: the picture's bright parts bloomed in blue, plus a soft breathing haze.
    vec3 bloom = vec3(0.0);
    for (int i = 0; i < 24; i++) {
        float a = float(i) * 2.39996;
        float r = sqrt((float(i) + 0.5) / 24.0) * GLOW_RADIUS;
        vec2 o = vec2(cos(a), sin(a)) * r / iResolution.xy;
        bloom += vec3(max(luma(texture(iChannel0, uv + o).rgb) - threshold, 0.0));
    }
    bloom /= 24.0;
    float breathe = 0.85 + 0.15 * sin(iTime * 1.3 + blue * 4.0);
    col += BLUE * blue * glow * (bloom * 5.0 + 0.18 * breathe);

    fragColor = vec4(col, 1.0);
}
