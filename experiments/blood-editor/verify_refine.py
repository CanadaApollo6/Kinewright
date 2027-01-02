import json
from pathlib import Path
import time

from verify_finishing import make_pointer
from verify_movie import SAMPLES, check_pictures, correlation, load


def recording(name):
    duration, delay, pilot = (6, 0, 317) if name == "A" else (6.24, .2, 811)
    pulses = (.37, .63, 1.03, 1.16, 1.7, 2.28, 2.5, 2.73, 3.51, 3.92, 4.35, 4.42, 4.74, 5.44, 5.76)
    bands = (250, 600, 1300, 2700)
    common = "+".join(f"0.3*exp(-850*(t-{when+delay})^2)*sin(2*PI*{bands[i % 4]}*t)"
                      for i, when in enumerate(pulses))
    return duration, f"aevalsrc={common}|0.045*sin(2*PI*{pilot}*t):s=48000:d={duration}"


def clips(doc, kind):
    return sorted((c for t in doc["tracks"] if t["kind"] == kind for c in t["clips"]),
                  key=lambda c: c["timeline_start"])


def refine(ui, key, expect, choose, path):
    pointer = make_pointer(ui, key)

    def save():
        expect(r"Saved /out/rough\.kinewright", "Control_L", "s")
        return json.loads(path.read_bytes())

    def video(doc):
        return [(c["asset"], c["timeline_start"], c["source_range"]["start"]) for c in clips(doc, "Video")]

    def click(x, y, line):
        log = Path("player.log")
        offset = log.stat().st_size
        pointer(x, y)
        deadline = time.monotonic() + 10
        while line not in (delta := log.read_bytes()[offset:].decode(errors="replace")):
            assert time.monotonic() < deadline, (x, y, line, delta[-600:])
            time.sleep(.04)

    expect("Source 1", "Return")
    key("c")
    time.sleep(.2)
    pointer(1095, 63)
    pointer(960, 145)
    pointer(960, 222)
    click(965, 110, "Sound matched [0, 5]")
    click(1170, 110, "Edited clips=2")
    expect("Seek 20", "Home", steps=20)
    expect("Edited clips=3 .*duration=150 dirty=true", "2")
    choose(["s"], b"Save project", path, r"Saved /out/rough\.kinewright")
    cut = json.loads(path.read_bytes())
    assert [m["offset"] for m in cut["catalog"]["sync_groups"][0]["members"]] == [0, -5]
    assert video(cut) == [(1, 0, 0), (2, 20, 25)]
    pointer(1136, 109)
    click(1146, 150, "Edited clips=")
    moved = save()
    assert video(moved) == [(1, 0, 0), (2, 21, 26)], video(moved)
    click(1180, 153, "Edited clips=")
    removed = save()
    assert all(c["asset"] == 1 for c in clips(removed, "Video"))
    assert clips(removed, "Audio") == clips(cut, "Audio")
    expect("Edited .*", "Control_L", "z")
    assert save() == moved
    expect("Seek 25", "Home", steps=25)
    click(1158, 305, "Edited clips=")
    nudged = save()
    assert [m["offset"] for m in nudged["catalog"]["sync_groups"][0]["members"]] == [0, -6]
    assert video(nudged) == [(1, 0, 0), (2, 21, 27)], video(nudged)
    assert clips(nudged, "Audio") == clips(cut, "Audio")
    click(1180, 263, "Edited clips=")
    sound = save()
    audio, = clips(sound, "Audio")
    assert audio["asset"] == 2 and audio["source_range"] == {"start": 6, "end": 156}, audio
    assert video(sound) == video(nudged)
    click(1218, 305, "Edited clips=")
    later = save()
    assert clips(later, "Audio")[0]["source_range"] == {"start": 5, "end": 156}
    assert video(later) == video(moved)
    click(1195, 191, "Edited clips=")
    assert clips(save(), "Audio")[0]["asset"] == 1
    click(1195, 267, "Edited clips=")
    click(1158, 305, "Edited clips=")
    restored = save()
    assert clips(restored, "Audio")[0]["source_range"] == audio["source_range"]
    assert video(restored) == video(nudged)
    audio, = clips(restored, "Audio")
    print("PASS measured five frames, rolled and removed switch, Undo, offset nudge and continuous sound swap")
    key("Control_L", "a")
    time.sleep(.1)
    expect("Edited clips=2 .*", "Control_L", "g")
    expect("Edited clips=3 .*", "Control_L", "Shift_L", "g")
    click(1218, 305, "Edited clips=")
    expanded = save()
    assert len(expanded["composites"]) == 1 and video(expanded) == video(moved)
    assert clips(expanded, "Audio")[0]["source_range"] == {"start": 5, "end": 156}
    for count in (3, 2, 3):
        expect(f"Edited clips={count} .*", "Control_L", "z")
    assert save() == restored
    print("PASS adjusted picture and continuous sound after Break apart, then undid all three changes")
    pointer(960, 109)
    expect("Seek 40", "Home", steps=40)
    expect("Edited clips=4 .*", "1")
    expect("Edited clips=4 .*", "Control_L", "g")
    expect("Edited clips=1 .*duration=110 .*", "Control_L", "Return")
    key("Control_L", "a")
    time.sleep(.1)
    expect("Edited clips=1 .*", "Control_L", "g")
    expect("Edited clips=1 .*", "Control_L", "Return")
    key("b")
    time.sleep(.2)
    expect("Source 1", "Return")
    expect("Edited clips=2 .*duration=260 .*", "a")
    expect("Edited clips=1 .*duration=110 .*", "Control_L", "z")
    print("PASS reused a marked camera source inside a video-only shot")
    expect("Seek 8", "Home", steps=8)
    key("Control_L", "a")
    time.sleep(.1)
    expect("Edited clips=2 .*", "s")
    expect("Edited clips=1 .*", "Control_L", "z")
    expect("Edited clips=2 .*", "Control_L", "y")
    nested = save()
    assert nested["duration"] == 150 and len(nested["composites"]) == 2
    assert [c["timeline_start"] for c in clips(nested, "Video")] == [0, 21, 40]
    assert clips(nested, "Audio") == [audio]
    inner, = [shot for shot in nested["composites"] if len(clips(shot, "Video")) == 2]
    assert video(inner) == [(1, 0, 40), (1, 8, 48)]
    key("c")
    time.sleep(.2)
    pointer(1136, 109)
    click(1195, 191, "Edit refused: Shot has no audio output")
    assert save() == nested
    print("PASS refused a sound switch inside a picture-only shot")
    choose(["e"], b"Export MP4", path.with_name("inside.mp4"), r"Exported /out/inside\.mp4")
    expect("Edited clips=1 .*", "Alt_L", "Up")
    expect("Edited clips=2 .*", "Control_L", "Shift_L", "g")
    expect("Edited clips=1 .*", "Control_L", "z")
    expect("Edited clips=4 .*", "Alt_L", "Up")
    assert save() == nested
    print("PASS nested twice, split, undo and redo, save and export from inside, break apart and return")


def check_export(directory):
    sources = {name: load(directory / f"{name}.mp4", count) for name, count in [("A", 150), ("B", 156)]}
    plan = [("B", i + 6) if 21 <= i < 40 else ("A", i) for i in range(150)]
    for filename in ("inside.mp4", "master.mp4"):
        pictures, sound = load(directory / filename, len(plan))
        check_pictures(pictures, sources, plan)
        for output, original in zip(sound, sources["B"][1], strict=True):
            score = correlation(output[SAMPLES:149*SAMPLES], original[7*SAMPLES:155*SAMPLES])
            assert score > .93, (filename, score)
        print(f"PASS {filename} continuous stereo audio matches camera B at corrected offset")
