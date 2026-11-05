// An elementary cellular automaton as a step sequencer. Sixteen cells sit in a ring; a
// playhead walks across them in 16ths and every live cell it passes plays a note. After
// `repeats` bars the row becomes its next generation by `rule` (Wolfram's numbering, 0..255):
// 90 grows Sierpinski triangles, 30 is chaos, 110 can compute, 184 is traffic, 150 is lace.
// The picture is the history, so the score you've played scrolls down the screen.
//
// Pitch is the cell's place, stepped by fifths round the ring so a full row is a melody, not
// a scale. Cells born this generation are accented. `thin` drops unaccented notes at random,
// and raising `reseed` past half starts again from one cell (from a random row while `rule`
// is odd: odd rules turn a blank row solid, so one cell wouldn't do).
uniform float rule;    // 0..255 = 90
uniform float repeats; // 1..4 = 1
uniform float thin;    // 0..1 = 0.2
uniform float reseed;  // 0..1 = 0
out float row;         // this generation's cells as bits: cell i adds 2^i / 65536
out float head;        // the playhead, 0..1 across the row
out float fresh;       // the cells born this generation, as bits the same way
out float alive;       // the fraction of cells alive
out float gen;         // generations so far, counting up in 64ths and wrapping
out float flash;       // 1 on each note, then decays

const int N = 16;
float cell[N];
float last[N];
float lastStep;
float bar;
float fl;
float g;
bool seeded;

void seed() {
    bool random = mod(floor(rule + 0.5), 2.0) > 0.5;
    for (int i = 0; i < N; i++) {
        cell[i] = random ? (rand() < 0.4 ? 1.0 : 0.0) : 0.0;
        last[i] = 0.0;
    }
    if (!random) {
        cell[N / 2] = 1.0;
    }
    g = mod(g + 1.0, 64.0);
}

void init() {
    seed();
    lastStep = -1.0;
    bar = 0.0;
}

void evolve() {
    float r = floor(rule + 0.5);
    float next[N];
    for (int i = 0; i < N; i++) {
        int l = i == 0 ? N - 1 : i - 1;
        int rr = i == N - 1 ? 0 : i + 1;
        float k = cell[l] * 4.0 + cell[i] * 2.0 + cell[rr];
        next[i] = mod(floor(r / exp2(k)), 2.0);
    }
    float any = 0.0;
    for (int i = 0; i < N; i++) {
        last[i] = cell[i];
        cell[i] = next[i];
        any += next[i];
    }
    g = mod(g + 1.0, 64.0);
    // A row that dies starts again, so the life of a seed is a phrase: on 16 cells rule 90
    // lives 8 bars, folding back on itself before it vanishes.
    if (any < 0.5) {
        seed();
    }
}

void update(float dt) {
    if (reseed > 0.5 && !seeded) {
        seed();
    }
    seeded = reseed > 0.5;

    float s = floor(iBeat * 4.0);
    if (s != lastStep) {
        lastStep = s;
        int i = int(mod(s, float(N)));
        if (i == 0 && s > 0.0) {
            bar += 1.0;
            if (bar >= floor(repeats + 0.5)) {
                bar = 0.0;
                evolve();
            }
        }
        if (cell[i] > 0.5) {
            bool newborn = last[i] < 0.5;
            if (newborn || rand() >= thin) {
                hit(mod(float(i) * 5.0, float(N)) / float(N - 1), newborn ? 1.0 : 0.55);
                fl = 1.0;
            }
        }
        head = float(i) / float(N - 1);
    }
    fl *= exp(-dt * 8.0);

    float bits = 0.0;
    float b = 0.0;
    float a = 0.0;
    for (int i = 0; i < N; i++) {
        bits += cell[i] * exp2(float(i));
        b += cell[i] * (1.0 - last[i]) * exp2(float(i));
        a += cell[i];
    }
    row = bits / 65536.0;
    fresh = b / 65536.0;
    alive = a / float(N);
    gen = g / 64.0;
    flash = fl;
}

void plot() {
    // The row as a ring of cells, the playhead's cell drawn twice.
    for (int i = 0; i < N; i++) {
        if (cell[i] > 0.5) {
            float t = TAU * float(i) / float(N);
            point(0.8 * sin(t), 0.8 * cos(t));
        }
    }
    float t = TAU * head * float(N - 1) / float(N);
    point(0.5 * sin(t), 0.5 * cos(t));
}
