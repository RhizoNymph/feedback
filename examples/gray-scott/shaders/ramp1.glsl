// A colour ramp across the frame, left to right: deep indigo through teal and cream to amber and
// red. Wire it into the lookup's iChannel1. The lookup only reads the row across the middle, so
// any picture can stand in for it (a gradient image, a camera, another node).
const vec3 STOPS[5] = vec3[5](
    vec3(0.06, 0.04, 0.18),  // indigo
    vec3(0.05, 0.42, 0.48),  // teal
    vec3(0.95, 0.92, 0.80),  // cream
    vec3(0.96, 0.62, 0.18),  // amber
    vec3(0.72, 0.10, 0.12)   // red
);

vec3 ramp(float t) {
    float x = clamp(t, 0.0, 1.0) * 4.0;
    int i = min(int(x), 3);
    return mix(STOPS[i], STOPS[i + 1], smoothstep(0.0, 1.0, x - float(i)));
}

void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    fragColor = vec4(ramp(fragCoord.x / iResolution.x), 1.0);
}
