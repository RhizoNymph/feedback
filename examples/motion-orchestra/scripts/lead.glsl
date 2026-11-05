// The lead: the right half of the camera plays an arpeggio over a four-bar progression
// (i, VI, III, VII), faster and louder the more you move; reaching into the top of the
// frame adds a high shimmer on the off-beats. `right` and `top` come from probes on the
// motion node.
uniform float right; // 0..1 = 0
uniform float top;   // 0..1 = 0
uniform float gate;  // 0..0.5 = 0.06
out float flash;     // the arpeggio
out float shimmer;   // the high notes
out float energy;

const int N = 4;
float ROOT[N];
float lastStep;
float fl;
float fs;
float en;
float idx;

void init() {
    // Scale degrees (of the minor scale) of each bar's chord root.
    ROOT[0] = 0.0; ROOT[1] = 5.0; ROOT[2] = 2.0; ROOT[3] = 6.0;
    lastStep = -1.0;
}

void update(float dt) {
    float m = clamp((right - gate) / (1.0 - gate), 0.0, 1.0);
    float t = clamp((top - gate) / (1.0 - gate), 0.0, 1.0);
    en += (m - en) * min(1.0, dt * 4.0);
    float s = floor(iBeat * 4.0);
    if (s != lastStep) {
        lastStep = s;
        int bar = int(mod(floor(iBeat / 4.0), float(N)));
        // 8ths when calm, 16ths when moving a lot.
        bool on8 = mod(s, 2.0) < 0.5;
        if (en > 0.03 && (on8 || en > 0.45)) {
            // Up and down the chord: root, third, fifth, octave.
            idx = mod(idx + 1.0, 6.0);
            float step = idx < 4.0 ? idx : 6.0 - idx;
            float off = step < 0.5 ? 0.0 : (step < 1.5 ? 2.0 : (step < 2.5 ? 4.0 : 7.0));
            float degree = ROOT[bar] + off;
            hit(degree / 21.0, 0.4 + 0.5 * en);
            fl = 1.0;
        }
        if (t > 0.05 && !on8 && rand() < t * 1.5) {
            // Two octaves up, on a chord tone.
            hit(min(21.0, ROOT[bar] + 14.0 + 2.0 * floor(rand() * 3.0)) / 21.0, 0.3 + 0.4 * t);
            fs = 1.0;
        }
    }
    fl *= exp(-dt * 8.0);
    fs *= exp(-dt * 3.0);
    flash = fl;
    shimmer = fs;
    energy = en;
}
