// The Lorenz attractor: three coupled equations whose flight never repeats and never settles,
// a butterfly with two wings. Every loop around a wing climbs to a peak, and each peak plays
// a note: its pitch is how high it climbed (Lorenz's own return map, so the melody is chaos
// with a grammar) in the register of the wing it's on. Changing wings is the accent.
//
// `rho` is the chaos. Below about 24.7 the flight spirals into one wing and the melody
// settles onto one note; at 28 it's the butterfly; far above, it locks into periodic loops.
// `speed` is how fast it flies (time units per beat). With `grid` above half, each note
// waits for the next 16th.
uniform float rho;   // 10..60 = 28
uniform float speed; // 0.2..4 = 1.5
uniform float grid;  // 0..1 = 0
out float x;         // where it is now: x, y (-1..1) and height (0..1)
out float y;
out float z;
out float tx;        // where it was 20 ms ago, so a picture can draw the last stretch
out float ty;
out float tz;
out float wing;      // 0 on the left wing, 1 on the right, eased
out float flash;     // 1 on each note, then decays

const int TAIL = 20;
const int H = 128;
float px;
float py;
float pz;
float dzPrev;
float side;
float w;
float fl;
float pendP;
float pendV;
bool pend;
float lastStep;
float rx[TAIL];
float ry[TAIL];
float rz[TAIL];
int ri;
float hx[H];
float hz[H];
int hi;
float since;

void init() {
    px = 1.0 + rand();
    py = 1.0;
    pz = 20.0;
    side = 1.0;
    pend = false;
    lastStep = -1.0;
    for (int i = 0; i < TAIL; i++) {
        rx[i] = px;
        ry[i] = py;
        rz[i] = pz;
    }
    for (int i = 0; i < H; i++) {
        hx[i] = px;
        hz[i] = pz;
    }
}

vec3 flow(vec3 p) {
    return vec3(10.0 * (p.y - p.x), p.x * (rho - p.z) - p.y, p.x * p.y - 8.0 / 3.0 * p.z);
}

void note(float pitch, float velocity) {
    if (grid > 0.5) {
        pendP = pitch;
        pendV = velocity;
        pend = true;
    } else {
        hit(pitch, velocity);
        fl = 1.0;
    }
}

void update(float dt) {
    float bpm = iBPM > 0.0 ? iBPM : 120.0;
    float h = dt * speed * bpm / 60.0;
    vec3 p = vec3(px, py, pz);
    vec3 k1 = flow(p);
    vec3 k2 = flow(p + 0.5 * h * k1);
    p += h * k2;
    float dz = p.z - pz;
    px = p.x;
    py = p.y;
    pz = p.z;

    // A peak in height: the end of one loop around a wing.
    if (dzPrev > 0.0 && dz <= 0.0) {
        float s = px >= 0.0 ? 1.0 : -1.0;
        float climb = clamp((pz / max(rho, 1.0) - 1.0) / 0.6, 0.0, 1.0);
        float reg = s > 0.0 ? 0.5 : 0.0;
        note(reg + 0.5 * climb, s != side ? 1.0 : 0.55);
        side = s;
    }
    dzPrev = dz;
    float st = floor(iBeat * 4.0);
    if (pend && st != lastStep) {
        hit(pendP, pendV);
        fl = 1.0;
        pend = false;
    }
    lastStep = st;

    w += ((px >= 0.0 ? 1.0 : 0.0) - w) * min(1.0, dt * 4.0);
    fl *= exp(-dt * 6.0);

    // 20 ms of history (one tick per ms) for the tail, and a slower trail for the plot.
    rx[ri] = px;
    ry[ri] = py;
    rz[ri] = pz;
    ri += 1;
    if (ri >= TAIL) {
        ri = 0;
    }
    since += dt;
    if (since > 0.03) {
        since = 0.0;
        hx[hi] = px;
        hz[hi] = pz;
        hi += 1;
        if (hi >= H) {
            hi = 0;
        }
    }

    x = clamp(px / 22.0, -1.0, 1.0);
    y = clamp(py / 30.0, -1.0, 1.0);
    z = clamp(pz / 60.0, 0.0, 1.0);
    tx = clamp(rx[ri] / 22.0, -1.0, 1.0);
    ty = clamp(ry[ri] / 30.0, -1.0, 1.0);
    tz = clamp(rz[ri] / 60.0, 0.0, 1.0);
    wing = w;
    flash = fl;
}

void plot() {
    // The last few seconds of flight, seen from the front (x across, height up).
    for (int i = 0; i < H; i++) {
        point(hx[i] / 22.0, hz[i] / 30.0 - 1.0);
    }
}
