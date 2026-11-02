// A script modulator: a ball bouncing on the floor. Replace it with any system you like.
//
//   uniform float name; // min..max = default   a knob on the node; modulators can drive it
//   out float name;                              an output you can route (up to 8)
//   void init()          optional: on load and whenever the transport restarts
//   void update(float dt) runs 1000 times a second while playing (dt in seconds)
//   void plot()          optional: draw the node's picture with point(x, y), -1..1
//
// Also available: iTime, iBeat, iBPM, PI, TAU, rand() (0..1), and hit(pitch, velocity)
// (both 0..1), which a Notes modulator set to "on hits" turns into notes.
uniform float gravity; // 1..40 = 12
uniform float bounce;  // 0.5..0.98 = 0.8
out float height;

float y;
float v;

void init() {
    y = 1.0;
    v = 0.0;
}

void update(float dt) {
    v -= gravity * dt;
    y += v * dt;
    if (y < 0.0) {
        y = -y;
        float speed = -v;
        v = speed * bounce;
        hit(0.5, clamp(speed / 6.0, 0.0, 1.0));
        // Come to rest: drop it again.
        if (v < 0.3) {
            y = 1.0;
            v = 0.0;
        }
    }
    height = clamp(y, 0.0, 1.0);
}

void plot() {
    point(0.0, y * 1.8 - 0.9);
}
