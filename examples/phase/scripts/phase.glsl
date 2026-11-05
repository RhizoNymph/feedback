// Phasing, after Steve Reich's Piano Phase: two players repeat the same twelve-note figure.
// The first keeps strict 16ths; the second plays a little faster (`drift`), slides ahead,
// and when it has gained exactly one note it locks in step for `hold` bars before drifting
// on. Between the locks the figure blurs into ripples; at each lock a new pattern appears
// from the same twelve notes, until after twelve locks they're back in unison.
//
// The second player plays an octave up so you can follow them apart. `solo` above half
// mutes the second player (the figure alone).
uniform float drift; // 0..0.08 = 0.02
uniform float hold;  // 0..8 = 2
uniform float solo;  // 0..1 = 0
out float a;         // the first player's place in the figure, 0..1
out float b;         // the second's
out float ahead;     // how far ahead the second is, in figures (0..1, wrapping)
out float aflash;
out float bflash;
out float locked;    // 1 while in step, easing to 0 while drifting

const int N = 12;
float P[N];
float sa;
float pb;
float gained;
float holdLeft;
float lastA;
float lastB;
float fa;
float fb;
float lk;

void init() {
    // E F# B C# D F# E C# B F# D C#, in semitones above E.
    P[0] = 0.0; P[1] = 2.0; P[2] = 7.0; P[3] = 9.0; P[4] = 10.0; P[5] = 2.0;
    P[6] = 0.0; P[7] = 9.0; P[8] = 7.0; P[9] = 2.0; P[10] = 10.0; P[11] = 9.0;
    pb = iBeat * 4.0;
    gained = 0.0;
    holdLeft = 0.0;
    lastA = -1.0;
    lastB = -1.0;
}

void update(float dt) {
    float bpm = iBPM > 0.0 ? iBPM : 120.0;
    float steps = dt * bpm / 60.0 * 4.0;
    sa = iBeat * 4.0;

    // The second player: in step while holding, a little faster otherwise. Once it has
    // gained a whole note it snaps exactly onto the grid and holds.
    if (holdLeft > 0.0) {
        holdLeft -= steps;
        pb = sa + gained;
    } else {
        pb += steps * (1.0 + drift);
        if (pb - sa >= gained + 1.0) {
            gained += 1.0;
            pb = sa + gained;
            holdLeft = hold * 16.0;
        }
    }
    if (gained >= float(N)) {
        gained -= float(N);
        pb -= float(N);
    }

    float ia = floor(sa);
    if (ia != lastA) {
        lastA = ia;
        int k = int(mod(ia, float(N)));
        hit(P[k] / 24.0, 0.75 + 0.25 * (k == 0 ? 1.0 : 0.0));
        fa = 1.0;
    }
    float ib = floor(pb + 1e-4);
    if (ib != lastB) {
        lastB = ib;
        if (solo < 0.5) {
            int k = int(mod(ib, float(N)));
            hit((P[k] + 12.0) / 24.0, 0.6);
            fb = 1.0;
        }
    }
    fa *= exp(-dt * 9.0);
    fb *= exp(-dt * 9.0);
    lk += ((holdLeft > 0.0 ? 1.0 : 0.0) - lk) * min(1.0, dt * 3.0);

    a = mod(sa, float(N)) / float(N);
    b = mod(pb, float(N)) / float(N);
    ahead = mod(pb - sa, float(N)) / float(N);
    aflash = fa;
    bflash = fb;
    locked = lk;
}

void plot() {
    // The two players on one ring, the second outside.
    for (int i = 0; i < N; i++) {
        float t = TAU * float(i) / float(N);
        point(0.6 * sin(t), 0.6 * cos(t));
    }
    point(0.45 * sin(TAU * a), 0.45 * cos(TAU * a));
    point(0.85 * sin(TAU * b), 0.85 * cos(TAU * b));
}
