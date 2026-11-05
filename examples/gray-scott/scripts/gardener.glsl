// The gardener tends a reaction-diffusion and plays what grows. Its playhead sweeps across
// the picture; four probes report how much pattern is under four points on that column
// (`low` .. `top`, wired in from the rd node's outputs), and wherever the column crosses
// into pattern the gardener plays that height's note: a music box reading a roll that
// grows while it plays.
//
// It also gardens. Every `season` bars it moves feed and kill to the next of four places on
// Pearson's map (coral, maze, labyrinth, worms), easing across the last bar,
// and every `rain` bars it drips fresh v somewhere at random (with a low note).
uniform float low;       // 0..1 = 0
uniform float mid;       // 0..1 = 0
uniform float high;      // 0..1 = 0
uniform float top;       // 0..1 = 0
uniform float season;    // 1..16 = 8
uniform float sweep;     // 1..8 = 2     bars per sweep of the playhead
uniform float rain;      // 0.5..8 = 1
uniform float threshold; // 0.05..0.5 = 0.18
out float feed;          // normalised into the rd node's feed range (0.01..0.1)
out float kill;          // and kill (0.04..0.07)
out float dropx;
out float dropy;
out float drip;
out float scan;          // the playhead, 0..1 across
out float flash;

float F[4];
float K[4];
float wasOn[4];
float lastStep;
float lastRain;
float dr;
float fl;

void init() {
    F[0] = 0.0545; K[0] = 0.062;  // coral
    F[1] = 0.029;  K[1] = 0.057;  // maze
    F[2] = 0.039;  K[2] = 0.058;  // labyrinth
    F[3] = 0.062;  K[3] = 0.061;  // worms
    lastStep = -1.0;
    lastRain = -1.0;
    for (int k = 0; k < 4; k++) {
        wasOn[k] = 0.0;
    }
}

void update(float dt) {
    // Seasons: hold for `season` bars, easing into the next over the last bar.
    float bars = iBeat / 4.0;
    float s = floor(season + 0.5);
    float at = bars / s;
    int i = int(mod(floor(at), 4.0));
    int j = i == 3 ? 0 : i + 1;
    float ease = smoothstep(1.0 - 1.0 / s, 1.0, fract(at));
    float f = mix(F[i], F[j], ease);
    float k = mix(K[i], K[j], ease);
    feed = (f - 0.01) / 0.09;
    kill = (k - 0.04) / 0.03;

    // Rain: a drop somewhere new, with a low note. The first falls straight away.
    float r = floor(bars / rain);
    if (r != lastRain) {
        lastRain = r;
        dropx = 0.15 + 0.7 * rand();
        dropy = 0.15 + 0.7 * rand();
        dr = 1.0;
        hit(0.0, 0.8);
    }
    dr *= exp(-dt * 3.0);
    drip = dr;

    // The playhead sweeps continuously; notes fall on 16ths where the column has just
    // crossed into pattern at that height.
    scan = fract(iBeat / (4.0 * sweep));
    float st = floor(iBeat * 4.0);
    if (st != lastStep) {
        lastStep = st;
        float heard[4];
        heard[0] = low;
        heard[1] = mid;
        heard[2] = high;
        heard[3] = top;
        for (int h = 0; h < 4; h++) {
            float on = heard[h] > threshold ? 1.0 : 0.0;
            if (on > 0.5 && wasOn[h] < 0.5) {
                // Four heights, two scale steps apart; the chord climbs a step each quarter sweep.
                float degree = 2.0 + 2.0 * float(h) + floor(scan * 4.0);
                hit(degree / 12.0, clamp(heard[h] * 2.5, 0.3, 1.0));
                fl = 1.0;
            }
            wasOn[h] = on;
        }
    }
    fl *= exp(-dt * 8.0);
    flash = fl;
}

void plot() {
    // Where the season sits on the feed/kill map, and the four places it visits.
    for (int n = 0; n < 4; n++) {
        point((F[n] - 0.01) / 0.09 * 2.0 - 1.0, (K[n] - 0.04) / 0.03 * 2.0 - 1.0);
    }
    point(feed * 2.0 - 1.0, kill * 2.0 - 1.0);
    point(scan * 2.0 - 1.0, -0.95);
}
