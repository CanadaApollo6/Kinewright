import ctypes as c
from copy import deepcopy
import json
import os
import sys
import time
from difflib import unified_diff
from pathlib import Path


def project(*spans):
    monitor = dict(primaries="bt709", transfer="bt709", matrix="rgb", range="full",
                   white_point="d65", bit_depth="float16", confidence_basis_points=10000,
                   provenance="application_default")
    colors = dict(pipeline_state="managed_sdr_v1", monitoring=monitor,
                  working=dict(monitor, transfer="linear"),
                  delivery=dict(monitor, matrix="bt709", range="limited", bit_depth=8))
    tracks = []
    for lane, solid in enumerate([dict(r=255, g=0, b=0), dict(r=0, g=0, b=255)], 1):
        clips = [
            dict(id=lane + 2 * i, link=i + 1, asset=0, content=dict(solid=solid),
                 timeline_start=start, source_range=dict(start=start, end=end),
                 effects=[], transition_in=None)
            for i, (start, end) in enumerate(spans)
        ]
        tracks.append(dict(id=lane, kind="Video", clips=clips))
    return dict(format_version=4, tracks=tracks, media_pool=[], color_context=colors,
                fps=dict(numerator=30, denominator=1), resolution=[160, 90], duration=spans[-1][1])


def edit(copies):
    x = c.CDLL("libX11.so.6")
    xt = c.CDLL("libXtst.so.6")
    x.XOpenDisplay.restype = c.c_void_p
    x.XStringToKeysym.restype = c.c_ulong
    x.XKeysymToKeycode.argtypes = [c.c_void_p, c.c_ulong]
    x.XKeysymToKeycode.restype = c.c_ubyte
    display = c.c_void_p(x.XOpenDisplay(None))
    if not display:
        raise SystemExit("Cannot open private display")

    def send(*keys):
        codes = [x.XKeysymToKeycode(display, x.XStringToKeysym(key.encode())) for key in keys]
        for down, order in [(1, codes), (0, reversed(codes))]:
            for code in order:
                if not code or not xt.XTestFakeKeyEvent(display, code, down, 0):
                    raise SystemExit(f"Cannot send {keys}")

    def save(number):
        before = source.stat().st_ino
        send("Control_L", "s")
        x.XSync(display, 0)
        deadline = time.monotonic() + 10
        while source.stat().st_ino == before:
            if time.monotonic() >= deadline:
                raise SystemExit(f"Timed out waiting for save {number}")
            time.sleep(0.05)
        copies[number - 1].write_bytes(source.read_bytes())

    def pointer(start, *moves, fine=False, modifier=None):
        def move(point):
            return xt.XTestFakeMotionEvent(display, 0, *point, 0)

        shift = x.XKeysymToKeycode(display, x.XStringToKeysym(b"Shift_L"))
        mod = x.XKeysymToKeycode(display, x.XStringToKeysym(modifier)) if modifier else None
        if not (move(start) and (not modifier or xt.XTestFakeKeyEvent(display, mod, 1, 0))
                and xt.XTestFakeButtonEvent(display, 1, 1, 0)
                and (not fine or xt.XTestFakeKeyEvent(display, shift, 1, 0))
                and all(map(move, moves))
                and (not fine or xt.XTestFakeKeyEvent(display, shift, 0, 0))
                and xt.XTestFakeButtonEvent(display, 1, 0, 0)
                and (not modifier or xt.XTestFakeKeyEvent(display, mod, 0, 0))):
            raise SystemExit(f"Cannot send pointer gesture at {start}")

    pointer((600, 795))
    send("Home")
    send("Right")
    send("s")
    save(1)
    send("End")
    send("o")
    save(2)
    send("Control_L", "z")
    save(3)
    send("Control_L", "y")
    save(4)
    send("Control_L", "x")
    save(5)
    send("Control_L", "v")
    save(6)
    send("End")
    send("Control_L", "m")
    send("Control_L", "a")
    pointer((68, 795))
    send("Control_L", "c")
    send("Delete")
    save(7)
    send("Control_L", "z")
    pointer((68, 795))
    send("Shift_L", "Delete")
    save(8)
    send("End")
    send("Control_L", "v")
    save(9)
    trace = Path("player.log")
    offset = trace.stat().st_size
    pointer((600, 795))
    send("Home")
    send("p")
    x.XSync(display, 0)
    deadline = time.monotonic() + 10
    while b"Submitted 0 clock=" not in trace.read_bytes()[offset:]:
        if time.monotonic() >= deadline:
            raise SystemExit("No paused Program frame")
        time.sleep(.05)
    pointer((480, 330), (508, 298), (536, 267))
    save(10)
    send("Control_L", "z")
    save(11)
    pointer((1062, 105))
    pointer((1110, 150), (1120, 150))
    save(12)
    pointer((1004, 105))
    pointer((1110, 279), (1130, 279), fine=True)
    for _ in range(3):
        pointer((1173, 192))
    save(13)
    pointer((983, 150))
    pointer((983, 192))
    for _ in range(20):
        send("Right")
    pointer((480, 330), (508, 298), (536, 267))
    save(14)
    send("Control_L", "z")
    save(15)
    send("Control_L", "y")
    save(16)
    pointer((1182, 366))
    pointer((1123, 366))
    save(17)
    pointer((1214, 366))
    pointer((983, 150))
    save(18)
    send("Control_L", "z")
    pointer((1024, 403), (1044, 403), (1064, 403))
    send("Shift_L", "Left")
    pointer((1123, 109))
    pointer((1063, 517), (1077, 470), (1091, 405))
    save(19)
    send("Control_L", "z")
    save(20)
    send("Control_L", "y")
    save(21)
    pointer((1080, 228), (1024, 228), (975, 228))
    pointer((1091, 405), (1077, 470))
    pointer((1123, 190))
    pointer((984, 228), (994, 228), (1004, 228))
    send("Shift_L", "Left")
    save(22)
    send("Control_L", "c")
    pointer((1123, 228))
    send("Control_L", "v")
    save(23)
    send("Control_L", "z")
    save(24)
    send("Control_L", "y")
    pointer((1002, 228))
    pointer((1123, 228), modifier=b"Control_L")
    send("Shift_L", "Right")
    save(25)
    pointer((1079, 228))
    pointer((1200, 228), modifier=b"Shift_L")
    send("Shift_L", "Left")
    save(26)
    send("Escape")
    send("Home")
    for _ in range(10):
        send("Right")
    send("Shift_L", "Right")
    for _ in range(36):
        send("Right")
    send("Shift_L", "Left")
    save(27)
    send("Control_L", "c")
    send("Control_L", "a")
    send("End")
    send("Control_L", "v")
    save(28)
    x.XCloseDisplay(display)


def lines(doc):
    return json.dumps(doc, sort_keys=True, indent=2).splitlines(keepends=True)


if (os.environ.get("DISPLAY") != ":186" or Path("/dev/dri").exists()
        or len(sys.argv) != 3 or Path(sys.argv[2]).parent != Path("/out")):
    raise SystemExit("Use record --verify-edits")

mode, name = sys.argv[1:]
source = Path(name)
original = json.dumps(project((0, 120))).encode()
copies = [source.with_stem(f"{source.stem} - Edit {i}") for i in range(1, 29)]
if mode == "solids":
    with source.open("x") as file:
        json.dump(dict(project((0, 120)), resolution=[640, 360]), file)
elif mode == "prepare":
    with source.open("xb") as file:
        file.write(original)
elif mode == "edit":
    edit(copies)
elif mode == "check":
    if source.read_bytes() != copies[-1].read_bytes():
        raise SystemExit("The final save did not update the open project")
    split = project((0, 1), (1, 120))
    trimmed = project((0, 1), (1, 119))
    expected_edits = [split, trimmed, split, trimmed, project((0, 1)), trimmed]
    for offset, pasted in [(0, False), (1, False), (1, True)]:
        doc = project((0, 1), (1, 119))
        doc["duration"] += int(pasted) - offset
        for track in doc["tracks"]:
            first, second = track["clips"]
            second["timeline_start"] -= offset
            track["clips"] = [second]
            if pasted:
                track["clips"].append(dict(first, id=second["id"] + 2, link=3, timeline_start=118))
        doc["markers"] = [dict(id=1, position=118 - offset, label="Marker 1", color_token=0)]
        expected_edits.append(doc)
    moved = deepcopy(expected_edits[-1])
    moved["tracks"][0]["clips"][0]["effects"] = [dict(
        id=1, name="transform",
        parameters=dict(x_percent=0, y_percent=0, x_basis_points=625, y_basis_points=-1250,
                        scale_percent=100, scale_fine_hundredths=10000, scale_x_percent=100,
                        scale_y_percent=100, rotation_centidegrees=0,
                        anchor_x_basis_points=5000, anchor_y_basis_points=5000),
    )]
    cropped = deepcopy(expected_edits[-1])
    cropped["tracks"][0]["clips"][0]["effects"] = [dict(
        id=1, name="crop",
        parameters=dict(left_percent=10, right_percent=0, top_percent=0, bottom_percent=0),
    )]
    fine = deepcopy(cropped)
    transform = deepcopy(moved["tracks"][0]["clips"][0]["effects"][0])
    transform["id"] = 2
    transform["parameters"].update(x_basis_points=0, y_basis_points=75, rotation_centidegrees=20)
    fine["tracks"][0]["clips"][0]["effects"].append(transform)
    expected_edits.extend([moved, expected_edits[-1], cropped, fine])
    keyed = deepcopy(fine)
    curves = {}
    keyed["tracks"][0]["clips"][0]["effects"][1]["keyframes"] = curves
    for name, first, last in [("x_basis_points", 0, 625), ("y_basis_points", 75, -1175)]:
        curves[name] = dict(keyframes=[dict(at=0, value=first, interpolation="linear"),
                                       dict(at=20, value=last, interpolation="linear")])
    undone = deepcopy(keyed)
    for curve in undone["tracks"][0]["clips"][0]["effects"][1]["keyframes"].values():
        curve["keyframes"].pop()
    expected_edits.extend([keyed, undone, keyed])

    def x_keys(doc):
        transform = doc["tracks"][0]["clips"][0]["effects"][1]
        return transform["keyframes"]["x_basis_points"]["keyframes"]

    eased = deepcopy(keyed)
    x_keys(eased)[0]["interpolation"] = "ease_in"
    removed = deepcopy(eased)
    x_keys(removed).pop()
    retimed = deepcopy(eased)
    x_keys(retimed)[1]["at"] = 39
    shaped = deepcopy(retimed)
    x_keys(shaped)[0]["interpolation"] = dict(bezier=dict(x1=117, y1=128, x2=170, y2=85))
    expected_edits.extend([eased, removed, shaped, retimed, shaped])
    for frames in [(9, 48), (9, 48, 70, 109), (9, 48), (10, 48, 71, 109),
                   (10, 47, 70, 108), (11, 46, 70, 108)]:
        group = deepcopy(shaped)
        x_keys(group)[:] = [dict(x_keys(shaped)[i % 2], at=at) for i, at in enumerate(frames)]
        expected_edits.append(group)
    appended = deepcopy(expected_edits[-1])
    for track in appended["tracks"]:
        track["clips"].append(dict(track["clips"][0], id=track["id"] + 6, link=4, timeline_start=119))
    appended["duration"] = 237
    expected_edits.append(appended)
    for path, expected in zip(copies, expected_edits, strict=True):
        actual = json.loads(path.read_bytes())
        diff = unified_diff(lines(expected), lines(actual), "expected", str(path))
        if mismatch := "".join(diff):
            raise SystemExit(mismatch)
    print("PASS linked split, trim out, Undo, Redo, Cut, Copy, Paste, Delete, ripple, marker, canvas move, Inspector crop, fine rotation, repeated steps, keyed position, key navigation, easing, key removal, retime, frame nudge, curve drag, box, sparse and range selection, group moves, key copy and paste, playhead nudges, clip paste with selected keys, 28 in-place saves and clean close")
else:
    raise SystemExit("Use record --verify-edits")
