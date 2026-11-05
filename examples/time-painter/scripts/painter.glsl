// The painter: sweeps the slit across the camera and back every `sweep` bars, so the picture
// is a scan of the room from side to side; on the beat it sometimes freezes for a 16th (a
// hard stripe), and every `turn` bars it turns the scan between sideways and upward. It plays
// where the slit is: an arpeggio that climbs as the slit moves right and falls as it comes
// back, louder in the light (`light` comes from a probe on the camera's brightness).
uniform float light;   // 0..1 = 0.5
uniform float sweep;   // 1..16 = 4      bars for the slit to cross and come back
uniform float turn;    // 0..32 = 8      bars between turns (0 never turns)
uniform float pace;    // 0.5..8 = 2     scan speed, pixels per frame
uniform float stutter; // 0..1 = 0.4     chance of a freeze on each beat
out float speed;       // pixels per frame, 0 while frozen
out float slit;        // where the slit is, 0..1
out float vertical;    // 0 sideways, 1 upward
out float flash;

float last;
float fl;
float frozen;

void init() {
    last = -1.0;
}

void update(float dt) {
    float bars = iBeat / 4.0;
    slit = 0.5 - 0.42 * cos(6.2831853 * bars / max(sweep, 1.0));
    vertical = turn > 0.5 ? mod(floor(bars / turn), 2.0) : 0.0;
    float s = floor(iBeat * 4.0);
    if (s != last) {
        last = s;
        bool beat = mod(s, 4.0) < 0.5;
        // A freeze lasts the 16th it starts on.
        frozen = beat && rand() < stutter ? 1.0 : 0.0;
        if (mod(s, 2.0) < 0.5) {
            float degree = floor(slit * 10.0 + 0.5);
            hit(degree / 10.0, 0.3 + 0.6 * light);
            fl = 1.0;
        }
    }
    speed = frozen > 0.5 ? 0.0 : pace;
    fl *= exp(-dt * 5.0);
    flash = fl;
}
