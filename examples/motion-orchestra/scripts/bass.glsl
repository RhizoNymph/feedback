// The bass: whatever moves in the left half of the camera plays it. Still, it's silent;
// a little movement plays the root on the bar; the more you move, the busier the line gets
// on 8ths and the further it walks up the scale. `left` comes from a probe on the motion
// node's first output.
uniform float left;  // 0..1 = 0
uniform float gate;  // 0..0.5 = 0.06   motion below this is camera noise
uniform float reach; // 0..1 = 0.7      how far the line can walk at full motion
out float flash;     // 1 on each note, then decays
out float energy;    // smoothed motion, 0..1

float lastStep;
float fl;
float walk;
float en;

void init() {
    lastStep = -1.0;
    walk = 0.0;
}

void update(float dt) {
    float m = clamp((left - gate) / (1.0 - gate), 0.0, 1.0);
    en += (m - en) * min(1.0, dt * 4.0);
    float s = floor(iBeat * 2.0);
    if (s != lastStep) {
        lastStep = s;
        bool bar = mod(s, 8.0) < 0.5;
        // On the bar any movement plays; between, the chance grows with the motion.
        if (en > 0.02 && (bar || rand() < en * 1.2)) {
            float top = 1.0 + 9.0 * reach * en;
            walk = bar ? 0.0 : clamp(walk + floor(rand() * 5.0) - 2.0, 0.0, top);
            hit(walk / 14.0, 0.55 + 0.45 * en);
            fl = 1.0;
        }
    }
    fl *= exp(-dt * 6.0);
    flash = fl;
    energy = en;
}
