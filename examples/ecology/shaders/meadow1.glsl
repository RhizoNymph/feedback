// The meadow: grass that sways, and a rabbit (a soft white blob) in each patch of a grid,
// as many patches lit as there are rabbits (`rabbits`, from the meadow script). Each note
// (`hop`) makes them hop. `lush` greens the grass; the grass browns when rabbits are many
// (they're eating it).
float hash(vec2 p) {
    return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453);
}

void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec2 p = fragCoord / iResolution.y;
    float sway = sin(p.x * 18.0 + iTime * 1.3) * 0.5 + sin(p.x * 41.0 - iTime * 2.1) * 0.25;
    float blades = 0.5 + 0.5 * sin(p.x * 220.0 + sway * 3.0 + p.y * 6.0);
    vec3 green = mix(vec3(0.05, 0.16, 0.05), vec3(0.18, 0.42, 0.1), lush);
    vec3 brown = vec3(0.24, 0.2, 0.08);
    vec3 grass = mix(green, brown, rabbits * 0.8) * (0.55 + 0.45 * blades) * (0.4 + 0.6 * uv.y);

    // Rabbits: one per cell, lit in a random order up to the population.
    vec2 g = p * vec2(9.0, 9.0);
    vec2 cell = floor(g);
    float r = hash(cell);
    float here = step(r, rabbits);
    vec2 at = vec2(hash(cell + 3.1), hash(cell + 7.7)) * 0.6 + 0.2;
    at.y += 0.18 * hop * hash(cell + 1.3);
    float d = length((fract(g) - at) * vec2(1.0, 1.3));
    float body = smoothstep(0.13, 0.08, d);
    vec3 col = mix(grass, vec3(0.95, 0.92, 0.85), body * here);
    fragColor = vec4(col, 1.0);
}
