// Kuramoto sync: N oscillators, each with its own natural tempo, pulling on each other's
// phase. With little coupling they drift apart and fire as a loose, shifting polyrhythm; past
// a threshold they lock and their hits collapse into one chord on the pulse.
//
// Each oscillator plays a note when its phase wraps: pitch from its place in the ensemble,
// velocity from how in step the whole group is.
uniform float coupling; // 0..3 = 0.8
uniform float detune;   // 0..0.5 = 0.15
uniform float rate;     // 0.25..2 = 1
uniform float scatter;  // 0..1 = 0
out float sync;         // the order parameter r: 0 scattered, 1 in step
out float phase;        // the mean phase, 0..1
out float pulse;        // jumps to 1 on every hit, then decays

const int N = 8;
float theta[N];   // phases, radians
float omega[N];   // natural tempo offsets, -1..1 (scaled by detune)
float flash;
bool scattered;

void init() {
    float sum = 0.0;
    for (int i = 0; i < N; i++) {
        theta[i] = rand() * TAU;
        omega[i] = rand() * 2.0 - 1.0;
        sum += omega[i];
    }
    // Centred, so a locked group moves at exactly `rate` and its pulse doesn't drift
    // against the beat.
    for (int i = 0; i < N; i++) {
        omega[i] -= sum / float(N);
    }
}

void update(float dt) {
    // The mean field: r e^(i psi) is the average of e^(i theta).
    vec2 m = vec2(0.0);
    for (int i = 0; i < N; i++) {
        m += vec2(cos(theta[i]), sin(theta[i]));
    }
    m /= float(N);
    float r = length(m);
    float psi = atan(m.y, m.x);

    // Raising `scatter` past half throws every phase somewhere random, once.
    if (scatter > 0.5 && !scattered) {
        for (int i = 0; i < N; i++) {
            theta[i] = rand() * TAU;
        }
    }
    scattered = scatter > 0.5;

    // `rate` hits per beat on average; coupling is relative to that speed.
    float bpm = iBPM > 0.0 ? iBPM : 120.0;
    float base = TAU * rate * bpm / 60.0;
    for (int i = 0; i < N; i++) {
        float w = base * (1.0 + detune * omega[i]);
        theta[i] += dt * (w + coupling * base * r * sin(psi - theta[i]));
        if (theta[i] >= TAU) {
            theta[i] -= TAU;
            hit(float(i) / float(N - 1), 0.3 + 0.7 * r);
            flash = 1.0;
        }
    }
    flash *= exp(-dt * 10.0);

    sync = r;
    phase = psi / TAU + 0.5;
    pulse = flash;
}

void plot() {
    // The oscillators on the unit circle, and the mean field as a line from the centre.
    for (int i = 0; i < N; i++) {
        point(0.85 * cos(theta[i]), 0.85 * sin(theta[i]));
    }
    vec2 m = vec2(0.0);
    for (int i = 0; i < N; i++) {
        m += vec2(cos(theta[i]), sin(theta[i]));
    }
    m *= 0.85 / float(N);
    for (int k = 1; k <= 6; k++) {
        point(m.x * float(k) / 6.0, m.y * float(k) / 6.0);
    }
}
