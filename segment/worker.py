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

Faces and hands (ADR-75) go to MediaPipe's face and hand landmarkers instead: YOLOE scores
"face" at 0.01-0.06, far under CONF, because its training data labels whole people and
hardly ever faces. The landmarkers look at the whole frame (for close-ups, like a hand in
front of a webcam) and at a crop around each person YOLOE finds (their detectors shrink the
frame to 128-192 px, so a face across the room is otherwise a few pixels). A face mask is
the face-oval polygon; a hand mask is the palm polygon plus a thick stroke along each bone.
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


FACE_PROMPTS = {"face", "faces", "human face", "human faces", "person face"}
HAND_PROMPTS = {"hand", "hands", "human hand", "human hands"}


def part_of(prompt):
    """"face", "hand" or None: which prompts MediaPipe answers instead of YOLOE."""
    p = " ".join(prompt.lower().split())
    return "face" if p in FACE_PROMPTS else "hand" if p in HAND_PROMPTS else None


class Detector:
    def __init__(self, torch):
        from ultralytics import YOLOE
        from ultralytics.utils import ops

        self.torch = torch
        self.ops = ops
        self.device = "cuda" if torch.cuda.is_available() else "cpu"
        self.model = YOLOE(MODEL)
        self.prompts = []
        # YOLOE's classes: the prompts it answers, plus "person" (not shown) when faces or
        # hands need people to crop around. to_prompt maps a class to its prompt (or None).
        self.classes = []
        self.to_prompt = []
        self.person_class = None
        self.colours = []
        self.parts = {}

    def set_prompts(self, prompts):
        self.prompts = prompts
        self.parts = {part_of(p): i for i, p in enumerate(prompts) if part_of(p)}
        self.classes = [p for p in prompts if not part_of(p)]
        self.to_prompt = [i for i, p in enumerate(prompts) if not part_of(p)]
        self.person_class = next((c for c, p in enumerate(self.classes) if p.lower().strip() == "person"), None)
        if self.parts and self.person_class is None:
            self.person_class = len(self.classes)
            self.classes.append("person")
            self.to_prompt.append(None)
        if self.classes:
            self.model.set_classes(self.classes, self.model.get_text_pe(self.classes))
        self.colours = [p.split()[0].lower() if p.split()[0].lower() in COLOURS and len(p.split()) > 1 else None for p in self.classes]

    def detect(self, rgb, out_w, out_h):
        """Instances in `rgb` (HxWx3 uint8) as (prompt, score, soft mask at out_w x out_h), and
        the boxes (x0, y0, x1, y1 in `rgb` pixels) of the people found."""
        torch = self.torch
        if not self.classes:
            return [], []
        # ultralytics expects BGR, like OpenCV.
        results = self.model.predict(
            rgb[:, :, ::-1], imgsz=IMGSZ, conf=CONF, half=self.device == "cuda", device=self.device, verbose=False,
        )
        r = results[0]
        if r.masks is None or len(r.boxes) == 0:
            return [], []
        people = [b for c, b in zip(r.boxes.cls.int().tolist(), r.boxes.xyxy.tolist()) if c == self.person_class]
        # N x H x W at the model's (letterboxed) input size, 0/1: cropped and scaled straight to
        # the output size, which is much cheaper than full-size masks; bilinear scaling gives
        # soft edges.
        masks = self.ops.scale_masks(r.masks.data.float()[None], (out_h, out_w))[0].clamp(0.0, 1.0)
        classes = r.boxes.cls.int().tolist()
        scores = r.boxes.conf.tolist()
        dets = []
        frame = None
        for i, (c, s) in enumerate(zip(classes, scores)):
            if c >= len(self.classes) or self.to_prompt[c] is None:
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
            dets.append((self.to_prompt[c], s, masks[i]))
        return dets, people


MEDIAPIPE_MODELS = {
    "face": "https://storage.googleapis.com/mediapipe-models/face_landmarker/face_landmarker/float16/latest/face_landmarker.task",
    "hand": "https://storage.googleapis.com/mediapipe-models/hand_landmarker/hand_landmarker/float16/latest/hand_landmarker.task",
}
# Most people looked at around each frame for faces and hands, biggest first.
PART_PEOPLE = 4
# Landmarkers running side by side (MediaPipe runs on the CPU here).
PART_THREADS = 4
# A face or hand found by two passes (the whole frame and a crop) is kept once.
PART_SAME_IOU = 0.3


class Parts:
    """Faces and hands from MediaPipe's landmarkers, as polygons drawn into soft masks."""

    def __init__(self, torch, device):
        import cv2
        import mediapipe as mp
        import numpy as np
        from mediapipe.tasks.python import BaseOptions, vision

        self.torch, self.device, self.cv2, self.mp, self.np, self.vision = torch, device, cv2, mp, np, vision
        self.BaseOptions = BaseOptions
        self.oval = [c.start for c in vision.FaceLandmarksConnections.FACE_LANDMARKS_FACE_OVAL]
        self.bones = [(c.start, c.end) for c in vision.HandLandmarksConnections.HAND_CONNECTIONS]
        # Video mode for the whole frame, which tracks from frame to frame instead of
        # detecting every time (one per part, used by one job at a time); image mode for the
        # crops, which move (one per part per pool thread, since they run side by side).
        self.video = {}
        self.last_ms = {}
        self.local = threading.local()
        self.lock = threading.Lock()
        from concurrent.futures import ThreadPoolExecutor

        self.pool = ThreadPoolExecutor(PART_THREADS, thread_name_prefix="parts")

    def landmarker(self, part, video):
        made = self.video if video else self.local.__dict__
        if part not in made:
            path = f"{part}_landmarker.task"
            with self.lock:
                if not os.path.exists(path):
                    status(f"downloading the {part} model…")
                    import urllib.request

                    urllib.request.urlretrieve(MEDIAPIPE_MODELS[part], path + ".part")
                    os.replace(path + ".part", path)
            v = self.vision
            mode = v.RunningMode.VIDEO if video else v.RunningMode.IMAGE
            base = self.BaseOptions(model_asset_path=path)
            if part == "face":
                options = v.FaceLandmarkerOptions(base_options=base, running_mode=mode, num_faces=MAX_INSTANCES if video else 2,
                                                  min_face_detection_confidence=0.4)
                made[part] = v.FaceLandmarker.create_from_options(options)
            else:
                options = v.HandLandmarkerOptions(base_options=base, running_mode=mode, num_hands=MAX_INSTANCES if video else 2,
                                                  min_hand_detection_confidence=0.4)
                made[part] = v.HandLandmarker.create_from_options(options)
        return made[part]

    def find(self, part, rgb, x0, y0, sx, sy, video):
        """(score, points) per face or hand in `rgb`, points mapped by x0 + x * sx (x in 0..1)."""
        image = self.mp.Image(image_format=self.mp.ImageFormat.SRGB, data=self.np.ascontiguousarray(rgb))
        lm = self.landmarker(part, video)
        if video:
            # Timestamps have to keep rising.
            ms = max(self.last_ms.get(part, 0) + 1, int(time.monotonic() * 1000))
            self.last_ms[part] = ms
            result = lm.detect_for_video(image, ms)
        else:
            result = lm.detect(image)
        found = []
        if part == "face":
            for points in result.face_landmarks:
                found.append((0.9, [(x0 + p.x * sx, y0 + p.y * sy) for p in points]))
        else:
            for points, handed in zip(result.hand_landmarks, result.handedness):
                found.append((handed[0].score, [(x0 + p.x * sx, y0 + p.y * sy) for p in points]))
        return found

    def start(self, parts, rgb, people):
        """Starts looking for faces and hands in `rgb` on the pool, around `people` (boxes,
        biggest first, usually from the frame before: YOLOE runs meanwhile). `parts` maps
        "face" and "hand" to their prompt numbers. Hand the result to finish()."""
        h, w = rgb.shape[:2]
        jobs = []
        biggest = sorted(people, key=lambda b: -(b[2] - b[0]) * (b[3] - b[1]))[:PART_PEOPLE]
        for part, prompt in parts.items():
            jobs.append((part, prompt, self.pool.submit(self.find, part, rgb, 0, 0, w, h, True)))
            for x0, y0, x1, y1 in biggest:
                for cx0, cy0, cx1, cy1 in crops(part, x0, y0, x1, y1, w, h):
                    crop = rgb[cy0:cy1, cx0:cx1]
                    jobs.append((part, prompt, self.pool.submit(self.find, part, crop, cx0, cy0, cx1 - cx0, cy1 - cy0, False)))
        return (w, h, jobs)

    def finish(self, started, out_w, out_h):
        """(prompt, score, soft mask at out_w x out_h) per face and hand."""
        w, h, jobs = started
        found = {}
        for part, prompt, job in jobs:
            found.setdefault((part, prompt), []).extend(job.result())
        dets = []
        for (part, prompt), hits in found.items():
            kept = []
            for score, points in sorted(hits, key=lambda f: -f[0]):
                if all(box_iou(bounds(points), bounds(k)) < PART_SAME_IOU for _, k in kept):
                    kept.append((score, points))
            for score, points in kept[:MAX_INSTANCES]:
                mask = self.draw(part, [(x * out_w / w, y * out_h / h) for x, y in points], out_w, out_h)
                dets.append((prompt, score, mask))
        return dets

    def draw(self, part, points, out_w, out_h):
        cv2, np = self.cv2, self.np
        # Drawn at twice the size and scaled down, for soft edges like YOLOE's.
        k = 2
        canvas = np.zeros((out_h * k, out_w * k), dtype=np.uint8)
        pts = np.array([(x * k, y * k) for x, y in points], dtype=np.float32)
        if part == "face":
            cv2.fillPoly(canvas, [pts[self.oval].round().astype(np.int32)], 255, cv2.LINE_AA)
        else:
            cv2.fillPoly(canvas, [pts[[0, 1, 5, 9, 13, 17]].round().astype(np.int32)], 255, cv2.LINE_AA)
            # Finger width from the palm's length (wrist to the middle finger's knuckle).
            palm = float(np.linalg.norm(pts[9] - pts[0]))
            width = max(2, int(0.3 * palm))
            for a, b in self.bones:
                p, q = tuple(pts[a].round().astype(int)), tuple(pts[b].round().astype(int))
                cv2.line(canvas, p, q, 255, width, cv2.LINE_AA)
        small = cv2.resize(canvas, (out_w, out_h), interpolation=cv2.INTER_AREA)
        return self.torch.from_numpy(small).to(self.device).float() / 255.0


def crops(part, x0, y0, x1, y1, w, h):
    """Where to look for a face or hands on the person in box (x0, y0, x1, y1) of a w x h frame.

    Faces: two squares at the top of the box, one about as wide as the person (for a box
    that's only head and shoulders) and one about a head and a half (for a whole body, where
    the first leaves the face too small for the 128 px face detector). Hands: the whole
    person, unless that's most of the frame, which the whole-frame pass already covers."""
    bw, bh = x1 - x0, y1 - y0
    cx = (x0 + x1) / 2
    if part == "face":
        sides = {int(min(max(bw, 0.5 * bh), bh) * 1.2), int(0.3 * bh)}
        boxes = [(cx - s / 2, y0 - 0.1 * s, cx + s / 2, y0 + 0.9 * s) for s in sides if s >= 24]
    else:
        pad = 0.15 * max(bw, bh)
        boxes = [(x0 - pad, y0 - pad, x1 + pad, y1 + pad)]
    out = []
    for a, b, c, d in boxes:
        a, b, c, d = int(max(0, a)), int(max(0, b)), int(min(w, c)), int(min(h, d))
        if c - a < 16 or d - b < 16 or (c - a) * (d - b) > 0.8 * w * h:
            continue
        out.append((a, b, c, d))
    return out


def bounds(points):
    xs = [p[0] for p in points]
    ys = [p[1] for p in points]
    return min(xs), min(ys), max(xs), max(ys)


def box_iou(a, b):
    ix = max(0.0, min(a[2], b[2]) - max(a[0], b[0]))
    iy = max(0.0, min(a[3], b[3]) - max(a[1], b[1]))
    inter = ix * iy
    union = (a[2] - a[0]) * (a[3] - a[1]) + (b[2] - b[0]) * (b[3] - b[1]) - inter
    return inter / union if union > 0 else 0.0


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
    # Faces and hands: loaded the first time a prompt asks for them; False if MediaPipe
    # isn't installed.
    parts = None
    size = None
    people = []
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
            if detector.parts and parts is None:
                status("loading MediaPipe for faces and hands…")
                try:
                    parts = Parts(torch, detector.device)
                except ImportError as e:
                    error(f"missing {e.name} (for faces and hands): run segment\\setup.ps1")
                    parts = False
        if not detector.prompts:
            skip(seq)
            continue
        started = time.perf_counter()
        frame = np.frombuffer(rgb, dtype=np.uint8).reshape(h, w, 3)
        out_w, out_h = max(1, w // 2), max(1, h // 2)
        if (out_w, out_h) != size:
            # The tracks' masks are the old size (a new source, or one that changed size).
            registry, size, people = Registry(torch), (out_w, out_h), []
        with torch.inference_mode():
            # Faces and hands run on the CPU while YOLOE runs on the GPU, around where it
            # found people last frame.
            started_parts = parts.start(detector.parts, frame, people) if detector.parts and parts else None
            dets, people = detector.detect(frame, out_w, out_h)
            if started_parts:
                dets += parts.finish(started_parts, out_w, out_h)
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
