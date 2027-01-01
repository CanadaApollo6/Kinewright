import ctypes as c
import json
import subprocess
import time


def make_pointer(ui, key):
    xt = c.CDLL("libXtst.so.6")

    def pointer(x, y, delta=0, cancel=False, dy=0):
        def move(offset, vertical=0):
            if not xt.XTestFakeMotionEvent(ui.d, 0, x + offset, y + vertical, 0):
                raise SystemExit("Pointer move failed")
            ui.sync()
            time.sleep(.06)

        def press(down):
            if not xt.XTestFakeButtonEvent(ui.d, 1, down, 0):
                raise SystemExit("Pointer button failed")
            ui.sync()
            time.sleep(.12)

        move(0)
        press(1)
        if delta or dy:
            move(delta // 2, dy // 2)
            move(delta, dy)
            if cancel:
                key("Escape")
        press(0)

    return pointer


def finish(ui, key, expect, path):
    pointer = make_pointer(ui, key)

    def type_line(text):
        for char in text:
            key(char)
            time.sleep(.02)

    def save():
        expect("Saved /out/rough.kinewright", "Control_L", "s")
        return json.loads(path.read_bytes())

    expect("Seek 0", "Home")
    pointer(250, 759)
    key("f")
    pointer(1007, 64)
    pointer(1053, 181)
    pointer(963, 181)
    pointer(990, 136)
    pointer(1091, 64)
    pointer(1114, 172, -40)
    pointer(1114, 172, 32, cancel=True)
    graded = save()
    lower, upper = graded["tracks"]
    assert lower["clips"][0]["effects"] == []
    clip, = upper["clips"]
    assert clip["transition_in"] == {"name": "crossfade", "duration": 16}
    effect, = clip["effects"]
    assert effect["name"] == "primary_correction" and effect["parameters"]["exposure_milli_stops"] == -2000
    key("Control_L", "z")
    assert save()["tracks"][1]["clips"][0]["effects"] == []
    key("Control_L", "y")
    assert save() == graded
    pointer(1190, 135)
    reset = save()["tracks"][1]["clips"][0]
    assert reset["effects"][0]["parameters"]["exposure_milli_stops"] == 0
    key("Control_L", "z")
    pointer(1007, 64)
    pointer(1190, 135)
    assert save()["tracks"][1]["clips"][0]["transition_in"] is None
    key("Control_L", "z")
    assert save() == graded

    expect("Seek 0", "Home")
    key("Control_L", "t")
    type_line("cancel")
    for _ in range(5):
        key("Tab")
    key("Return")
    assert save() == graded

    key("Control_L", "t")
    expect("Edit refused: Enter some text", "Return")
    type_line("fight")
    key("Shift_L", "Return")
    type_line("cut")
    expect("Edited clips=3 selected=3 duration=120 dirty=true", "Return")
    pointer(1219, 266)
    pointer(967, 182)
    key("Control_L", "a")
    type_line("final")
    expect("Edited clips=3 selected=3 duration=120 dirty=true", "Return")
    expect("Seek 119", "End")
    key("Control_L", "Shift_L", "t")
    type_line("voice")
    expect("Edited clips=4 selected=4 duration=179 dirty=true", "Return")
    pointer(1061, 226)
    pointer(967, 182)
    key("Control_L", "a")
    type_line("sound")
    expect("Edited clips=4 selected=4 duration=179 dirty=true", "Return")
    doc = save()
    assert doc["duration"] == 179 and doc["tracks"][:2] == graded["tracks"]
    title, caption = doc["tracks"][2]["clips"]
    assert title["timeline_start"] == 0 and title["source_range"]["end"] == 90
    assert title["content"]["title"]["text"] == "final\ncut"
    assert title["content"]["title"]["font_size_token"] == 2
    assert caption["timeline_start"] == 119 and caption["source_range"]["end"] == 60
    assert caption["content"]["title"]["text"] == "sound"
    assert caption["content"]["title"]["caption_preset"] == "social"


def check_movie(path):
    with subprocess.Popen([
        "ffmpeg", "-nostdin", "-v", "error", "-threads", "1", "-i", path,
        "-filter_threads", "1", "-pix_fmt", "rgb24", "-f", "rawvideo", "-",
    ], stdout=subprocess.PIPE) as decoder:
        stride = 640 * 3
        for i in range(179):
            frame = decoder.stdout.read(stride * 360)
            assert len(frame) == stride * 360, i
            r, g, b = frame[:3]
            if i == 0:
                assert r > 230 and b < 12
            if i == 7:
                assert 130 < r < 220 and 45 < b < 110
            if 15 <= i < 120:
                assert r < 12 and g < 12 and 110 < b < 145, (i, r, g, b)
            if i in (0, 89, 90, 118, 119, 178):
                center = frame[94 * stride + 1:210 * stride:3]
                lower = frame[210 * stride + 1:311 * stride:3]
                assert (sum(g > 170 for g in center) > 150) == (i < 90), i
                assert (sum(g > 170 for g in lower) > 150) == (i >= 119), i
        assert not decoder.stdout.read(1) and decoder.wait() == 0
    print("PASS transition, grade drag, cancel, Undo, Redo, multiline title, caption, reopen and 179 exported frames")
