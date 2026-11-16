// A white -> silver -> blue ramp across the frame, top to bottom; `angle` turns it. Wire it into
// the wash's iChannel1. Any picture can go there instead: the wash glitters where it's silvery
// and glows where it's blue.
//   angle      degrees the ramp turns (0: white at the top, blue at the bottom)
//   silver_at  where along the ramp silver is purest (white 0, blue 1)
const vec3 WHITE = vec3(1.0, 1.0, 1.0);
const vec3 SILVER = vec3(0.72, 0.75, 0.80);
const vec3 BLUE = vec3(0.08, 0.32, 1.0);
const float SPREAD = 1.0;        // above 1 squeezes the ramp toward the middle, below 1 stretches it

// 0 at the white end, 1 at the blue end, across the whole frame whatever the angle.
float along(vec2 fragCoord) {
    float aspect = iResolution.x / iResolution.y;
    vec2 p = fragCoord / iResolution.y - vec2(0.5 * aspect, 0.5);
    float a = radians(angle);
    vec2 d = vec2(sin(a), -cos(a));
    float half_span = 0.5 * (abs(d.x) * aspect + abs(d.y));
    return clamp(0.5 + SPREAD * dot(p, d) / (2.0 * half_span), 0.0, 1.0);
}

vec3 ramp(float t) {
    return t < silver_at ? mix(WHITE, SILVER, smoothstep(0.0, silver_at, t))
                         : mix(SILVER, BLUE, smoothstep(silver_at, 1.0, t));
}

void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    fragColor = vec4(ramp(along(fragCoord)), 1.0);
}
