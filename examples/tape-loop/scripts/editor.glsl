// The editor: cuts the tape to the beat. Every 16th it may switch to another look (how
// often follows `density`, how wildly `chaos`); the bar always starts straight, and now and
// then it freezes for a 16th (a stutter). Each cut plays a note, so the edit is the rhythm:
// the look picks the pitch, and a bigger jump between looks plays louder.
uniform float chaos;   // 0..1 = 0.45
uniform float stutter; // 0..1 = 0.25
uniform float density; // 0..1 = 0.6
out float fx;          // the look / 5
out float hold;        // 1 while frozen
out float punch;       // flash on each cut
out float seg;         // kaleidoscope segments / 12
out float split;       // RGB split amount

float last;
float f;
float pu;
float h;
float sg;

void init() {
    last = -1.0;
    sg = 6.0;
}

void update(float dt) {
    float s = floor(iBeat * 4.0);
    if (s != last) {
        last = s;
        float inBar = mod(s, 16.0);
        bool beat = mod(inBar, 4.0) < 0.5;
        h = 0.0;
        if (inBar < 0.5) {
            // The downbeat: straight, and the low note.
            f = 0.0;
            hit(0.0, 1.0);
            pu = 1.0;
        } else if (f > 0.5 && rand() < stutter * 0.5) {
            // A stutter: hold the frame and repeat the note, quieter.
            h = 1.0;
            hit(f / 10.0, 0.35);
            pu = 0.3;
        } else if (rand() < density * (0.3 + 0.7 * chaos)) {
            float n = floor(rand() * 5.0) + 1.0;
            // Calmer edits keep to kaleidoscope on the beat and the split between.
            if (rand() > chaos) {
                n = beat ? 2.0 : 3.0;
            }
            float jump = abs(n - f);
            f = n;
            if (f == 2.0) {
                sg = 3.0 + floor(rand() * 6.0);
            }
            hit(f / 10.0 + (beat ? 0.0 : 0.3), 0.45 + 0.1 * jump);
            pu = 0.5 + 0.1 * jump;
        }
    }
    pu *= exp(-dt * 10.0);
    fx = f / 5.0;
    hold = h;
    punch = pu;
    seg = sg / 12.0;
    split = 0.5 + 0.5 * sin(iBeat * 3.14159265);
}
