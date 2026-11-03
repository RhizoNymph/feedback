// The path c takes around the `seed` pad: a circle of `radius` once every `circle` beats,
// bent into a three-petal rose by `wobble`. It's routed into seed (x and y), so the pad sets
// the centre and this draws the loop around it: through the period-2 bulb, the main cardioid
// and out into dust. The Julia modulators read the result, so every knob here is heard.
uniform float radius; // 0..1.2 = 0.72
uniform float circle; // 4..64 = 32
uniform float wobble; // 0..0.6 = 0
out float x;
out float y;

float a;

void update(float dt) {
    float bpm = iBPM > 0.0 ? iBPM : 120.0;
    a += TAU * dt * bpm / 60.0 / circle;
    if (a >= TAU) {
        a -= TAU;
    }
    float r = radius * (1.0 + wobble * sin(3.0 * a));
    x = -r * cos(a);
    y = r * sin(a);
}

void plot() {
    // The loop, scaled to fill the plot, and where c is on it now.
    float s = 0.9 / max(radius * (1.0 + wobble), 0.001);
    for (int i = 0; i < 48; i++) {
        float t = TAU * float(i) / 48.0;
        float r = radius * (1.0 + wobble * sin(3.0 * t));
        point(-r * cos(t) * s, r * sin(t) * s);
    }
    point(x * s, y * s);
}
