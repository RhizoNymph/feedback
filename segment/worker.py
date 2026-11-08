"""feedback's local segmentation worker (ADR-71).

Started by the app (src/segment/local.rs) with the Python from segment/setup.ps1. Reads
frames and prompts on stdin, writes one mask per frame on stdout, in little-endian messages
`u32 length, u8 kind, payload`:

  to us:   PROMPTS  JSON {"prompts": [...]}
           FRAME    u64 seq, u32 w, u32 h, RGB bytes (top row first)
  from us: STATUS   JSON {"status": "..."} or {"error": "..."}; "ready": true once frames
                    can be sent (stdin isn't read before that)
           MASK     u64 seq, u32 w, u32 h, u32 json length, JSON, coverage plane, slot plane
                    (w * h bytes each, top row first; w = h = 0 for a frame we skipped)

The pipeline: a YOLOE-26 open-vocabulary segmenter finds every instance of the prompts in
the newest frame, and a registry keeps each instance's slot (its number in iMask.g) stable
from frame to frame by matching masks on overlap. Frames that arrive while we're busy are
skipped, so we're always working on the newest one.

EdgeTAM as a per-frame tracker between detector passes (the design's split) is left for
when it's fast enough here: in plain PyTorch it took ~320 ms a frame for one object on the
laptop's RTX 3050 Ti (on battery), against ~30 ms for YOLOE with masks (FU-44).
"""

import colorsys
import json
import os
import struct
import sys
import threading
import time
import traceback

PROMPTS, FRAME, STATUS, MASK = 1, 2, 3, 4

# Detector settings.
MODEL = os.environ.get("FEEDBACK_SEGMENT_MODEL", "yoloe-26s-seg.pt")
IMGSZ = int(os.environ.get("FEEDBACK_SEGMENT_IMGSZ", "480"))
CONF = 0.25
# Registry settings.
MAX_INSTANCES = 8
MATCH_IOU = 0.3
# A tracked instance the detector misses is kept (showing its last mask) for this many
# frames, which hides single-frame dropouts; after that it's gone.
HOLD = 2

_out_lock = threading.Lock()
# The protocol gets its own copy of stdout; everything else that prints (ultralytics logs to
# stdout, as can native code) goes to stderr, which the app shows as the worker's log.
_wire = os.fdopen(os.dup(1), "wb", buffering=0)
os.dup2(2, 1)
sys.stdout = sys.stderr


def send(kind, payload):
    with _out_lock:
        _wire.write(struct.pack("<IB", len(payload) + 1, kind) + payload)


def status(text):
    send(STATUS, json.dumps({"status": text}).encode())


def error(text):
    send(STATUS, json.dumps({"error": text}).encode())


def read_exact(stream, n):
    data = b""
    while len(data) < n:
        chunk = stream.read(n - len(data))
        if not chunk:
            raise EOFError
        data += chunk
    return data


class Inbox:
    """The newest frame and the current prompts, filled by a reader thread."""

    def __init__(self):
        self.cond = threading.Condition()
        self.frame = None
        self.prompts = None
        self.closed = False

    def read_forever(self):
        stream = sys.stdin.buffer
        try:
            while True:
                length, kind = struct.unpack("<IB", read_exact(stream, 5))
                body = read_exact(stream, length - 1)
                with self.cond:
                    if kind == PROMPTS:
                        self.prompts = json.loads(body)["prompts"]
                    elif kind == FRAME:
                        seq, w, h = struct.unpack_from("<QII", body)
                        if self.frame is not None:
                            skip(self.frame[0])
                        self.frame = (seq, w, h, memoryview(body)[16:])
                    self.cond.notify_all()
        except EOFError:
            pass
        with self.cond:
            self.closed = True
            self.cond.notify_all()

    def take(self):
        """Waits for a frame; returns (prompts or None if unchanged, frame) or None when closed."""
        with self.cond:
            while self.frame is None and not self.closed:
                self.cond.wait()
            if self.closed:
                return None
            frame, self.frame = self.frame, None
            prompts, self.prompts = self.prompts, None
            return prompts, frame


def skip(seq):
    send(MASK, struct.pack("<QIII", seq, 0, 0, 2) + b"{}")


# Colour words a prompt can start with, checked against the mean colour inside each mask,
# since YOLOE's text matching often ignores them ("red car" finds every car).
COLOURS = {
    "red": (0.0, "hue"), "orange": (30.0, "hue"), "yellow": (55.0, "hue"), "green": (120.0, "hue"),
    "blue": (220.0, "hue"), "purple": (280.0, "hue"), "pink": (330.0, "hue"),
    "white": (None, "white"), "black": (None, "black"), "gray": (None, "gray"), "grey": (None, "gray"),
}


def colour_matches(word, rgb):
    hue, kind = COLOURS[word]
    h, s, v = colorsys.rgb_to_hsv(*rgb)
    if kind == "white":
        return v > 0.65 and s < 0.25
    if kind == "black":
        return v < 0.25
    if kind == "gray":
        return s < 0.2 and 0.2 <= v <= 0.75
    if s < 0.25 or v < 0.15:
        return False
    d = abs(h * 360.0 - hue) % 360.0
    return min(d, 360.0 - d) < 35.0


class Detector:
    def __init__(self, torch):
        from ultralytics import YOLOE
        from ultralytics.utils import ops

        self.torch = torch
        self.ops = ops
        self.device = "cuda" if torch.cuda.is_available() else "cpu"
        self.model = YOLOE(MODEL)
        self.prompts = []
        self.colours = []

    def set_prompts(self, prompts):
        self.prompts = prompts
        self.model.set_classes(prompts, self.model.get_text_pe(prompts))
        self.colours = [p.split()[0].lower() if p.split()[0].lower() in COLOURS and len(p.split()) > 1 else None for p in prompts]

    def detect(self, rgb, out_w, out_h):
        """Instances in `rgb` (HxWx3 uint8) as (prompt, score, soft mask at out_w x out_h)."""
        torch = self.torch
        # ultralytics expects BGR, like OpenCV.
        results = self.model.predict(
            rgb[:, :, ::-1], imgsz=IMGSZ, conf=CONF, half=self.device == "cuda", device=self.device, verbose=False,
        )
        r = results[0]
        if r.masks is None or len(r.boxes) == 0:
            return []
        # N x H x W at the model's (letterboxed) input size, 0/1: cropped and scaled straight to
        # the output size, which is much cheaper than full-size masks; bilinear scaling gives
        # soft edges.
        masks = self.ops.scale_masks(r.masks.data.float()[None], (out_h, out_w))[0].clamp(0.0, 1.0)
        classes = r.boxes.cls.int().tolist()
        scores = r.boxes.conf.tolist()
        dets = []
        frame = None
        for i, (c, s) in enumerate(zip(classes, scores)):
            if c >= len(self.prompts):
                continue
            word = self.colours[c]
            if word is not None:
                if frame is None:
                    small = torch.from_numpy(rgb).to(masks.device).permute(2, 0, 1)[None].float() / 255.0
                    frame = torch.nn.functional.interpolate(small, size=(out_h, out_w), mode="area")[0]
                m = masks[i]
                total = float(m.sum())
                if total < 1.0:
                    continue
                mean = (frame * m).sum(dim=(1, 2)) / total
                if not colour_matches(word, tuple(mean.tolist())):
                    continue
            dets.append((c, s, masks[i]))
        return dets


class Track:
    def __init__(self, slot, prompt, score, mask):
        self.slot = slot
        self.prompt = prompt
        self.score = score
        self.mask = mask
        self.misses = 0


class Registry:
    """Which instances exist, each keeping its slot while the detector keeps finding it."""

    def __init__(self, torch):
        self.torch = torch
        self.tracks = []

    def update(self, dets):
        torch = self.torch
        matched_tracks, matched_dets = set(), set()
        if self.tracks and dets:
            a = torch.stack([(t.mask > 0.5).flatten().float() for t in self.tracks])
            b = torch.stack([(m > 0.5).flatten().float() for _, _, m in dets])
            inter = a @ b.T
            union = a.sum(1, keepdim=True) + b.sum(1)[None] - inter
            iou = (inter / union.clamp(min=1.0)).tolist()
            # Greedy by overlap: with at most a handful of instances that's as good as
            # Hungarian assignment.
            pairs = sorted(
                ((iou[i][j], i, j) for i in range(len(self.tracks)) for j in range(len(dets))),
                reverse=True,
            )
            for v, i, j in pairs:
                if v < MATCH_IOU or i in matched_tracks or j in matched_dets:
                    continue
                if self.tracks[i].prompt != dets[j][0]:
                    continue
                t = self.tracks[i]
                t.score, t.mask, t.misses = dets[j][1], dets[j][2], 0
                matched_tracks.add(i)
                matched_dets.add(j)
        for i, t in enumerate(self.tracks):
            if i not in matched_tracks:
                t.misses += 1
        self.tracks = [t for t in self.tracks if t.misses <= HOLD]
        used = {t.slot for t in self.tracks}
        for j in sorted((j for j in range(len(dets)) if j not in matched_dets), key=lambda j: -dets[j][1]):
            if len(self.tracks) >= MAX_INSTANCES:
                break
            slot = next(s for s in range(1, 256) if s not in used)
            used.add(slot)
            c, s, m = dets[j]
            self.tracks.append(Track(slot, c, s, m))
        return self.tracks


def compose(torch, tracks, w, h, device):
    coverage = torch.zeros((h, w), device=device)
    slots = torch.zeros((h, w), dtype=torch.uint8, device=device)
    # Highest score painted last, so it wins where instances overlap.
    for t in sorted(tracks, key=lambda t: t.score):
        coverage = torch.maximum(coverage, t.mask)
        slots[t.mask > 0.5] = t.slot
    coverage = (coverage * 255.0 + 0.5).clamp(0, 255).to(torch.uint8)
    return coverage.cpu().numpy().tobytes(), slots.cpu().numpy().tobytes()


def main():
    # On Windows a thread blocked reading the stdin pipe stalls other threads touching their
    # standard handles (importing torch does), so stdin is only read once everything is
    # loaded; the app waits for "ready" before sending frames.
    inbox = Inbox()

    status("loading PyTorch…")
    try:
        import numpy as np
        import torch
    except ImportError as e:
        error(f"missing {e.name}: run segment\\setup.ps1")
        return 1
    status(f"loading {MODEL} (the first run downloads it)…")
    try:
        detector = Detector(torch)
    except ImportError as e:
        error(f"missing {e.name}: run segment\\setup.ps1")
        return 1
    registry = Registry(torch)
    gpu = torch.cuda.get_device_name(0) if detector.device == "cuda" else "CPU (no CUDA GPU found)"
    send(STATUS, json.dumps({"status": f"waiting for frames ({gpu})", "ready": True}).encode())
    threading.Thread(target=inbox.read_forever, daemon=True).start()

    count, busy, window_start, last_status, warm = 0, 0.0, time.perf_counter(), "", False
    while True:
        got = inbox.take()
        if got is None:
            return 0
        prompts, (seq, w, h, rgb) = got
        if prompts is not None:
            status(f"reading the prompts: {'; '.join(prompts)}…")
            detector.set_prompts(prompts)
            registry = Registry(torch)
        if not detector.prompts:
            skip(seq)
            continue
        started = time.perf_counter()
        frame = np.frombuffer(rgb, dtype=np.uint8).reshape(h, w, 3)
        out_w, out_h = max(1, w // 2), max(1, h // 2)
        with torch.inference_mode():
            dets = detector.detect(frame, out_w, out_h)
            tracks = registry.update(dets)
            coverage, slots = compose(torch, tracks, out_w, out_h, detector.device)
        if warm:
            busy += time.perf_counter() - started
            count += 1
        else:
            # The first frame includes CUDA warm-up (seconds); leave it out of the rate.
            warm, window_start = True, time.perf_counter()

        info = {"instances": [{"slot": t.slot, "prompt": t.prompt, "score": round(t.score, 3)} for t in tracks]}
        now = time.perf_counter()
        if now - window_start >= 0.5 and count:
            found = ", ".join(
                f"{p} ×{sum(1 for t in tracks if t.prompt == i)}" for i, p in enumerate(detector.prompts)
            )
            text = f"{found} · {count / (now - window_start):.0f} masks/s, {1000 * busy / count:.0f} ms each · {MODEL.removesuffix('.pt')} on {gpu}"
            if text != last_status:
                info["status"] = text
                last_status = text
            count, busy, window_start = 0, 0.0, now
        payload = json.dumps(info).encode()
        send(MASK, struct.pack("<QIII", seq, out_w, out_h, len(payload)) + payload + coverage + slots)


if __name__ == "__main__":
    try:
        code = main()
        # Straight out: CUDA teardown with the stdin reader still blocked can hang on Windows.
        _wire.flush()
        os._exit(code)
    except Exception as e:  # noqa: BLE001 - report anything to the app
        traceback.print_exc()
        try:
            error(f"segmentation worker failed: {e}")
        except Exception:  # noqa: BLE001
            pass
        os._exit(1)
