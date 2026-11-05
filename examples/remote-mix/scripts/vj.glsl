// The VJ: three sources as three tracks (the camera, whatever NDI source is first, and the
// active Spout sender), and this script brings one forward every `phrase` bars, crossfading
// over `fade` beats. With `cuts` up it cuts on the beat instead, and with `strobe` up the
// track in front flickers out on the off-beats. Its outputs drive the tracks' opacity.
uniform float phrase; // 1..16 = 4    bars per source
uniform float fade;   // 0..8 = 2     crossfade, beats
uniform float cuts;   // 0..1 = 0     1: hard cuts on the beat
uniform float strobe; // 0..1 = 0
out float camera;
out float ndi;
out float spout;
out float beat;       // 1 on each beat, decaying

float level(float k, float pos, float len) {
    // pos: beats since this phrase started; which = k-th source in front.
    float which = mod(floor(iBeat / len), 3.0);
    float prev = mod(which + 2.0, 3.0);
    float into = clamp(pos / max(fade, 0.001), 0.0, 1.0);
    if (cuts > 0.5) {
        into = 1.0;
    }
    float v = k == which ? into : (k == prev ? 1.0 - into : 0.0);
    return v;
}

void update(float dt) {
    float len = max(phrase, 1.0) * 4.0;
    float pos = mod(iBeat, len);
    float off = fract(iBeat) > 0.5 ? 1.0 : 0.0;
    float flick = 1.0 - strobe * off;
    camera = level(0.0, pos, len) * flick;
    ndi = level(1.0, pos, len) * flick;
    spout = level(2.0, pos, len) * flick;
    beat = exp(-fract(iBeat) * 6.0);
}
