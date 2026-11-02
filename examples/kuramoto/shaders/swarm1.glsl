// Kuramoto swarm: eight lights on a ring, driven by the `kuramoto` script modulator.
// `sync` (its order parameter, 0..1) pulls the lights together around `mean` (the group's
// mean phase); `pulse` flashes on every hit. The line from the centre is the mean field:
// as long as the ring's radius when the group is in step, gone when it's scattered.
float hash(float n) {
    return fract(sin(n * 12.9898) * 43758.5453);
}

void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 p = (fragCoord - 0.5 * iResolution.xy) / iResolution.y;
    float r0 = 0.32;
    vec3 col = vec3(0.07, 0.1, 0.12) * smoothstep(0.004, 0.0, abs(length(p) - r0));
    float centre = mean * 6.2831853;
    for (int i = 0; i < 8; i++) {
        float fi = float(i);
        // Spread evenly around the ring when scattered, wandering a little; together when
        // in step.
        float wander = 0.6 * sin(iTime * (0.3 + 0.2 * hash(fi)) + fi * 1.7);
        float a = centre + (fi / 8.0 * 6.2831853 + wander) * (1.0 - sync);
        vec2 q = r0 * vec2(cos(a), sin(a));
        float d = length(p - q);
        vec3 tint = 0.55 + 0.45 * cos(6.2831853 * (fi / 8.0 + vec3(0.0, 0.33, 0.67)));
        col += tint * 0.0008 / (d * d + 0.0004) * (0.3 + 0.7 * pulse);
    }
    vec2 dir = vec2(cos(centre), sin(centre));
    float along = dot(p, dir);
    float across = abs(dot(p, vec2(-dir.y, dir.x)));
    col += vec3(0.9, 0.8, 0.6) * 0.8 * smoothstep(0.004, 0.0, across) * step(0.0, along) * step(along, r0 * sync);
    col += vec3(0.12, 0.08, 0.04) * pulse * smoothstep(0.7, 0.0, length(p));
    fragColor = vec4(col, 1.0);
}
