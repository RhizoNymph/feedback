// The drum: stamp, bob or wave across the bottom of the frame for a thump on the beat; move
// more and it doubles up on the 8ths with a ghost note before the bar. `bottom` comes from a
// probe on the motion node.
uniform float bottom; // 0..1 = 0
uniform float gate;   // 0..0.5 = 0.06
out float flash;

float lastStep;
float fl;

void init() {
    lastStep = -1.0;
}

void update(float dt) {
    float m = clamp((bottom - gate) / (1.0 - gate), 0.0, 1.0);
    float s = floor(iBeat * 4.0);
    if (s != lastStep) {
        lastStep = s;
        float in_bar = mod(s, 16.0);
        bool beat = mod(s, 4.0) < 0.5;
        bool eighth = mod(s, 2.0) < 0.5;
        if (m > 0.02 && beat) {
            hit(0.0, 0.6 + 0.4 * m);
            fl = 1.0;
        } else if (m > 0.35 && eighth) {
            hit(0.0, 0.35 * m);
            fl = 0.5;
        } else if (m > 0.6 && in_bar == 15.0) {
            // A pickup into the next bar, a step up.
            hit(0.5, 0.45);
            fl = 0.6;
        }
    }
    fl *= exp(-dt * 10.0);
    flash = fl;
}
