import hashlib
import json
from pathlib import Path

from verify_finishing import make_pointer
from verify_matte import (
    FRAMES, FRAME_BYTES, HEIGHT, RATE, SOURCE_NAME, STRIDE, WIDTH,
    assert_close, box_mean, sample_program,
)
from verify_motion import ANCHOR, BLUE, check_keys, moving_plane, pose, target
from verify_paths import encode, frames, prepare as prepare_plate


INSERT_NAME = "insert.mp4"
PIN_SCALE = 200_000
PIN_TOL = 10
PIN_CHANNELS = ("tl_x", "tl_y", "tr_x", "tr_y", "br_x", "br_y", "bl_x", "bl_y")
MOTION_NAMES = (
    "mask_tx", "mask_ty", "mask_xx", "mask_xy", "mask_yx", "mask_yy", "mask_px", "mask_py",
)
MOTION_SCALE = (1_000_000, 1_000_000, 62_500, 62_500, 62_500, 62_500, 62_500, 62_500)
MASK = dict(
    shape_token=1,
    center_x_percent=50,
    center_y_percent=50,
    width_percent=60,
    height_percent=60,
    feather_percent=0,
    invert=0,
)
HALF_W = WIDTH * MASK["width_percent"] / 200.0
HALF_H = HEIGHT * MASK["height_percent"] / 200.0
CORNERS = (
    (-HALF_W, -HALF_H),
    (HALF_W, -HALF_H),
    (HALF_W, HALF_H),
    (-HALF_W, HALF_H),
)
PLATE_BLUE = BLUE
TL_RED = (255, 0, 0)
TR_GREEN = (0, 255, 0)
BR_YELLOW = (255, 255, 0)
BL_MAGENTA = (255, 0, 255)
CENTER_WHITE = (255, 255, 255)
CENTER_X0, CENTER_X1 = 308, 332
CENTER_Y0, CENTER_Y1 = 168, 192
FAR_CORNERS = (
    (16, 16, 32, 32),
    (608, 16, 624, 32),
    (16, 328, 32, 344),
    (608, 328, 624, 344),
)
PROBES = (
    ("center", 0.0, 0.0, CENTER_WHITE),
    ("quad_tl", -96.0, -54.0, TL_RED),
    ("quad_tr", 96.0, -54.0, TR_GREEN),
    ("quad_br", 96.0, 54.0, BR_YELLOW),
    ("quad_bl", -96.0, 54.0, BL_MAGENTA),
    ("seam_v_tl", -9.6, -54.0, TL_RED),
    ("seam_v_tr", 9.6, -54.0, TR_GREEN),
    ("seam_v_bl", -9.6, 54.0, BL_MAGENTA),
    ("seam_v_br", 9.6, 54.0, BR_YELLOW),
    ("seam_h_tl", -96.0, -9.6, TL_RED),
    ("seam_h_bl", -96.0, 9.6, BL_MAGENTA),
    ("seam_h_tr", 96.0, -9.6, TR_GREEN),
    ("seam_h_br", 96.0, 9.6, BR_YELLOW),
    ("in_top_l", -90.0, -96.0, TL_RED),
    ("in_top_r", 90.0, -96.0, TR_GREEN),
    ("in_right_t", 180.0, -55.0, TR_GREEN),
    ("in_right_b", 180.0, 55.0, BR_YELLOW),
    ("in_bot_r", 90.0, 96.0, BR_YELLOW),
    ("in_bot_l", -90.0, 96.0, BL_MAGENTA),
    ("in_left_b", -180.0, 55.0, BL_MAGENTA),
    ("in_left_t", -180.0, -55.0, TL_RED),
    ("out_top_l", -90.0, -120.0, PLATE_BLUE),
    ("out_top_r", 90.0, -120.0, PLATE_BLUE),
    ("out_right_t", 204.0, -55.0, PLATE_BLUE),
    ("out_right_b", 204.0, 55.0, PLATE_BLUE),
    ("out_bot_r", 90.0, 120.0, PLATE_BLUE),
    ("out_bot_l", -90.0, 120.0, PLATE_BLUE),
    ("out_left_b", -204.0, 55.0, PLATE_BLUE),
    ("out_left_t", -204.0, -55.0, PLATE_BLUE),
)


def insert_card():
    buf = bytearray(FRAME_BYTES)
    half_x = WIDTH // 2
    half_y = HEIGHT // 2
    top_row = bytes(TL_RED) * half_x + bytes(TR_GREEN) * (WIDTH - half_x)
    bot_row = bytes(BL_MAGENTA) * half_x + bytes(BR_YELLOW) * (WIDTH - half_x)
    for y in range(half_y):
        buf[y * STRIDE:(y + 1) * STRIDE] = top_row
    for y in range(half_y, HEIGHT):
        buf[y * STRIDE:(y + 1) * STRIDE] = bot_row
    marker = bytes(CENTER_WHITE) * (CENTER_X1 - CENTER_X0)
    for y in range(CENTER_Y0, CENTER_Y1):
        buf[y * STRIDE + CENTER_X0 * 3:y * STRIDE + CENTER_X1 * 3] = marker
    return bytes(buf)


def expected_motion(i):
    x, y, a, b, p, q = pose(i)
    raw = (
        (x - WIDTH / 2.0) / WIDTH,
        (y - HEIGHT / 2.0) / HEIGHT,
        a,
        -b * HEIGHT / WIDTH,
        b * WIDTH / HEIGHT,
        a,
        p * WIDTH,
        q * HEIGHT,
    )
    return tuple(round(v * scale) for v, scale in zip(raw, MOTION_SCALE, strict=True))


def expected_corners(i):
    values = []
    for u, v in CORNERS:
        x, y = target(i, u, v)
        values.append(round(x / WIDTH * PIN_SCALE))
        values.append(round(y / HEIGHT * PIN_SCALE))
    return tuple(values)


def prepare(path):
    prepare_plate(path, moving_plane)
    insert = path.with_name(INSERT_NAME)
    card = insert_card()
    encode(insert, [], lambda *_: card)
    data = insert.read_bytes()
    doc = json.loads(path.read_bytes())
    asset, = doc["media_pool"]
    doc["media_pool"].append(dict(
        asset, id=2, name=insert.name, path=str(insert),
        source_fingerprint=dict(content_sha256=hashlib.sha256(data).hexdigest(), byte_len=len(data)),
    ))
    lower, upper = (track["clips"][0] for track in doc["tracks"])
    lower.pop("content")
    lower["asset"] = 1
    upper["asset"] = 2
    upper["effects"] = [dict(id=2, name="corner_pin", enabled=False, parameters={"tl_x": 40000})]
    samples = [expected_motion(i) for i in range(FRAMES)]
    curves = {
        name: dict(keyframes=[
            dict(at=i, value=sample[axis], interpolation="linear")
            for i, sample in enumerate(samples)
        ]) for axis, name in enumerate(MOTION_NAMES)
    }
    lower["effects"] = [dict(id=1, name="mask", parameters=MASK, keyframes=curves)]
    path.write_text(json.dumps(doc))


def edit_pins(ui, key, expect, path):
    pointer = make_pointer(ui, key)
    program = sample_program(ui)

    def saved():
        expect(r"Saved /out/rough\.kinewright", "Control_L", "s")
        return [track["clips"][0]["effects"] for track in json.loads(path.read_bytes())["tracks"]]

    pointer(250, 758)
    expect("Seek 40", "Home", steps=ANCHOR)
    key("f")
    pointer(1160, 64)
    pointer(1110, 134)
    program((80, 140, TL_RED), (760, 140, TR_GREEN))
    disabled = saved()
    assert disabled[1][0]["enabled"] is False
    pointer(1195, 134)
    before = saved()
    assert before == [disabled[0], []], "Reset left the disabled pin behind"
    key("Control_L", "z")
    assert saved() == disabled
    key("Control_L", "y")
    assert saved() == before
    pointer(5, 78, 650, dy=305)
    assert saved() == before, "crossed pin changed the clip"
    program((80, 140, TL_RED), (760, 140, TR_GREEN))
    pointer(5, 78, 110, dy=65)
    lower, effects = saved()
    pin, = effects
    assert pin["name"] == "corner_pin" and not pin.get("keyframes")
    x, y = (pin["parameters"][axis] / PIN_SCALE for axis in ("tl_x", "tl_y"))
    assert .10 < x < .14 and .10 < y < .14, pin
    pointer(1125, 212, 20)
    _, (scrubbed,) = saved()
    assert scrubbed["parameters"]["tl_x"] == pin["parameters"]["tl_x"] + 4000
    key("Control_L", "z")
    assert saved() == [lower, effects]
    key("Control_L", "z")
    assert saved() == [lower, []]
    pointer(1009, 175)
    program((80, 330, BLUE), (310, 220, TL_RED), (610, 430, BR_YELLOW))
    tracked = saved()
    check_saved(path)
    key("Control_L", "z")
    assert saved() == [lower, []]
    key("Control_L", "y")
    assert saved() == tracked
    pointer(1195, 134)
    assert saved() == [tracked[0], []], "Reset changed the background or left the pin behind"
    key("Control_L", "z")
    assert saved() == tracked
    pointer(183, 175, -32, dy=-20, cancel=True)
    assert saved() == tracked
    pointer(183, 175, -32, dy=-20)
    _, (adjusted,) = saved()
    original = tracked[1][0]["keyframes"]
    changed = adjusted["keyframes"]
    for name in PIN_CHANNELS:
        edits = [i for i in range(FRAMES) if eval_curve(changed[name], i) != eval_curve(original[name], i)]
        assert edits == ([ANCHOR] if name in ("tl_x", "tl_y") else []), (name, edits)
    key("Control_L", "z")
    assert saved() == tracked
    pointer(250, 794)
    pointer(955, 134)
    pointer(1009, 175)
    assert saved() == [lower, tracked[1]]
    key("Control_L", "z")
    assert saved() == tracked
    expect("Seek 79", "End")
    program((80, 330, BLUE), (310, 220, TL_RED), (610, 430, BR_YELLOW))
    print("PASS crossed drag, static drag, numeric scrub, transfer, Reset, Escape, pose correction, mask restore, Undo, Redo and Program")


def eval_curve(curve, at):
    keys = curve["keyframes"]
    last = next(k for k in reversed(keys) if k["at"] <= at)
    if last["at"] != at:
        after = next(k for k in keys if k["at"] > at)
        assert last["value"] == after["value"]
    return last["value"]


def check_saved(path):
    path = Path(path)
    doc = json.loads(path.read_bytes())
    assert doc["format_version"] == 4 and doc["duration"] == FRAMES
    assert doc["resolution"] == [WIDTH, HEIGHT]
    assert doc["fps"] == dict(numerator=RATE, denominator=1)
    assert [a["name"] for a in doc["media_pool"]] == [SOURCE_NAME, INSERT_NAME]
    assert all(Path(a["path"]).is_absolute() for a in doc["media_pool"])
    lower, upper = doc["tracks"]
    assert lower["kind"] == "Video" and upper["kind"] == "Video"
    lower_clip, = lower["clips"]
    upper_clip, = upper["clips"]
    assert lower_clip["asset"] == 1 and upper_clip["asset"] == 2
    mask, = lower_clip["effects"]
    assert mask["name"] == "mask", mask["name"]
    assert mask.get("enabled", True) is False, f"lower mask still enabled: {mask.get('enabled', True)}"
    assert mask.get("enabled_curve") is None, mask.get("enabled_curve")
    for key, value in MASK.items():
        assert mask["parameters"].get(key) == value, (key, mask["parameters"].get(key), value)
    assert set(MOTION_NAMES).issubset(mask.get("keyframes", {})), sorted(set(MOTION_NAMES) - set(mask.get("keyframes", {})))
    check_keys(mask)
    pin, = upper_clip["effects"]
    assert pin["name"] == "corner_pin", pin["name"]
    assert pin.get("enabled", True) is True, f"corner_pin disabled: {pin.get('enabled')}"
    assert pin.get("enabled_curve") is None, pin.get("enabled_curve")
    assert isinstance(pin["id"], int) and pin["id"] > 0 and pin["id"] != mask["id"], pin["id"]
    curves = pin.get("keyframes", {})
    assert set(PIN_CHANNELS).issubset(curves), sorted(set(PIN_CHANNELS) - set(curves))
    for name in PIN_CHANNELS:
        keys = curves[name]["keyframes"]
        assert keys[0]["at"] <= 0 and keys[-1]["at"] >= FRAMES - 1, (name, keys[0], keys[-1])
        for key in keys:
            assert isinstance(key["value"], int) and not isinstance(key["value"], bool), (name, key)
    worst = 0
    for i in range(FRAMES):
        want = expected_corners(i)
        got = tuple(eval_curve(curves[name], i) for name in PIN_CHANNELS)
        for name, actual, expected in zip(PIN_CHANNELS, got, want, strict=True):
            err = abs(actual - expected)
            worst = max(worst, err)
            assert err <= PIN_TOL, (i, name, actual, expected, err)
        pts = [(got[k], got[k + 1]) for k in range(0, 8, 2)]
        for k in range(4):
            a, b, c = pts[k], pts[(k + 1) % 4], pts[(k + 2) % 4]
            cross = (b[0] - a[0]) * (c[1] - b[1]) - (b[1] - a[1]) * (c[0] - b[0])
            assert cross > 0, (i, k, pts)
    print(f"PASS saved pin, disabled lower mask, 8 corner_pin curves, worst error {worst}/{PIN_SCALE}")


def check_movie(path):
    path = Path(path)
    assert path.name not in (SOURCE_NAME, INSERT_NAME), path
    worst = 0.0
    seen = 0
    for i, frame in frames(path):
        seen += 1
        for k, box in enumerate(FAR_CORNERS):
            got = box_mean(frame, box)
            assert_close(f"far corner {k}", got, PLATE_BLUE, i)
            worst = max(worst, max(abs(a - b) for a, b in zip(got, PLATE_BLUE, strict=True)))
        for label, u, v, want in PROBES:
            px, py = target(i, u, v)
            x, y = round(px), round(py)
            assert 2 <= x < WIDTH - 2 and 2 <= y < HEIGHT - 2, (i, label, x, y)
            got = box_mean(frame, (x - 2, y - 2, x + 2, y + 2))
            assert_close(f"{label} at {x},{y}", got, want, i)
            worst = max(worst, max(abs(a - b) for a, b in zip(got, want, strict=True)))
    assert seen == FRAMES, (path, seen)
    print(f"PASS {FRAMES} H.264 frames after reopen, pinned projective insert and unmasked plate, worst delta {worst:.2f}")
