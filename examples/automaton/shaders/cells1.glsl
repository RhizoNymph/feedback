// Colours the automaton's history (iChannel0): each generation a row of rounded cells, cooling
// from `hue` as it scrolls down and ages; cells born that generation burn white. On the top
// row, the playhead (`head`) glows and every note (`flash`) lights its cell.
const float ROWS = 24.0;

void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    float band = floor(iResolution.y / ROWS);
    vec2 grid = vec2(uv.x * 16.0, (iResolution.y - fragCoord.y) / band);
    vec2 cell = floor(grid);
    vec2 f = fract(grid) - 0.5;
    vec2 centre = vec2((cell.x + 0.5) / 16.0, (iResolution.y - (cell.y + 0.5) * band) / iResolution.y);
    vec4 c = texture(iChannel0, centre);

    float age = cell.y / ROWS;
    vec3 warm = 0.55 + 0.45 * cos(6.2831853 * (hue + vec3(0.0, 0.33, 0.67)));
    vec3 cool = vec3(0.1, 0.16, 0.3);
    vec3 tint = mix(warm, cool, sqrt(age));
    float shape = smoothstep(0.48, 0.4, max(abs(f.x), abs(f.y) * 1.2));
    vec3 col = c.r * shape * mix(tint, vec3(1.0), c.g * (1.0 - age) * 0.7);

    // The playhead's column on the current row.
    if (cell.y < 1.0) {
        float at = floor(head * 15.0 + 0.5);
        float here = 1.0 - step(0.5, abs(cell.x - at));
        col += here * (0.15 + 0.85 * flash * c.r) * vec3(1.0, 0.9, 0.7) * smoothstep(0.7, 0.0, length(f));
    }
    col += vec3(0.02, 0.025, 0.04);
    fragColor = vec4(col, 1.0);
}
