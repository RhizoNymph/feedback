// The foxes' part: a bass line on 8ths that gets busier and climbs higher the more foxes
// there are. `foxes` is driven by the meadow script's foxes output (a script feeding a
// script), so this plays whatever the meadow's model is doing. When the foxes are few it
// keeps to the root on the bar; at a peak it prowls.
uniform float foxes; // 0..1 = 0.3
uniform float prowl; // 0..1 = 0.6   how far the line wanders at a peak
out float flash;     // 1 on each note, then decays
out float pitch;     // the last note's pitch, 0..1

float lastStep;
float fl;
float p;

void init() {
    lastStep = -1.0;
}

void update(float dt) {
    float s = floor(iBeat * 2.0);
    if (s != lastStep) {
        lastStep = s;
        bool downbeat = mod(s, 8.0) < 0.5;
        if (downbeat || rand() < foxes * 0.9) {
            // The root on the bar; otherwise a step up the scale, further when crowded.
            p = downbeat ? 0.0 : floor(rand() * (1.0 + 6.0 * foxes * prowl)) / 7.0;
            hit(p, downbeat ? 1.0 : 0.5 + 0.4 * foxes);
            fl = 1.0;
        }
    }
    fl *= exp(-dt * 5.0);
    flash = fl;
    pitch = p;
}
