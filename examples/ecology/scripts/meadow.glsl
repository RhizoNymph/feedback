// Lotka-Volterra: rabbits breed, foxes eat rabbits, and foxes starve without them. The two
// populations chase each other round a cycle: rabbits boom, foxes follow, rabbits crash,
// foxes starve, and around again. A little `noise` keeps every turn different.
//
// This script is the meadow: it runs the model and plays the rabbits, a quick high part
// whose busyness is the rabbit population. Its `foxes` output drives the `den` script, which
// plays the foxes' bass line. `cycle` is roughly how many beats one turn takes; `birth` and
// `hunger` tilt the balance (more birth: bigger booms; more hunger: deeper crashes).
uniform float birth;  // 0.3..2 = 1
uniform float hunger; // 0.3..2 = 1
uniform float cycle;  // 8..128 = 32
uniform float noise;  // 0..1 = 0.3
out float rabbits;    // 0..1
out float foxes;      // 0..1
out float flash;      // 1 on each rabbit note, then decays
out float season;     // where in the cycle: 0..1 round the loop

// Logs of the populations relative to equilibrium: the model is neat in these, and they
// can't go negative.
float u;
float v;
float lastStep;
float walk;
float fl;

void init() {
    u = -0.9;
    v = 0.4;
    lastStep = -1.0;
    walk = 0.5;
}

void update(float dt) {
    float bpm = iBPM > 0.0 ? iBPM : 120.0;
    float a = birth;
    float g = hunger;
    // One small turn of the cycle lasts about 2 pi / sqrt(a g) time units: scale to `cycle`.
    float h = dt * bpm / 60.0 / cycle * TAU / sqrt(a * g);
    // dx/dt = a x (1 - y), dy/dt = g y (x - 1), with x = e^u, y = e^v.
    float du = a * (1.0 - exp(v));
    float dv = g * (exp(u) - 1.0);
    u = clamp(u + h * du, -4.0, 2.5);
    v = clamp(v + h * dv, -4.0, 2.5);

    float x = exp(u);
    float y = exp(v);
    rabbits = clamp(x / 3.0, 0.0, 1.0);
    foxes = clamp(y / 3.0, 0.0, 1.0);
    season = atan(v, u) / TAU + 0.5;

    float s = floor(iBeat * 4.0);
    if (s != lastStep) {
        lastStep = s;
        // A nudge every 16th, so no two turns are the same.
        u += noise * 0.04 * (rand() - 0.5);
        v += noise * 0.04 * (rand() - 0.5);
        // Rabbits hop: a random walk over the scale, more likely to play the more there are.
        if (rand() < 0.08 + 0.9 * rabbits) {
            walk = clamp(walk + (rand() - 0.5) * 0.35, 0.0, 1.0);
            hit(walk, 0.4 + 0.6 * rand() * rabbits);
            fl = 1.0;
        }
    }
    fl *= exp(-dt * 10.0);
    flash = fl;
}

void plot() {
    // The cycle in phase space: rabbits across, foxes up, and where we are on it.
    point(rabbits * 2.0 - 1.0, foxes * 2.0 - 1.0);
    point(1.0 / 3.0 * 2.0 - 1.0, 1.0 / 3.0 * 2.0 - 1.0);
}
