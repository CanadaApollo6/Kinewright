import json
import time

from verify_finishing import make_pointer
from verify_movie import SAMPLES, check_pictures, correlation, load


def tempo(ui, key, expect, choose, path):
    pointer = make_pointer(ui, key)

    def save():
        expect(r"Saved /out/rough\.kinewright", "Control_L", "s")
        return json.loads(path.read_bytes())

    def last_pair(doc):
        return [clip for track in doc["tracks"] for clip in track["clips"] if clip.get("link")]

    expect("Source 1", "Return")
    expect("Seek 5", "Home", steps=5)
    key("i")
    key("c")
    time.sleep(.16)
    pointer(1110, 61)
    pointer(960, 145)
    pointer(960, 222)
    pointer(1170, 110)
    expect("Seek 15", "Home", steps=15)
    expect("Edited clips=3 .*duration=100 dirty=true", "2")
    choose(["s"], b"Save project", path, r"Saved /out/rough\.kinewright")
    cut = json.loads(path.read_bytes())
    group, = cut["catalog"]["sync_groups"]
    assert [(m["angle_name"], m["offset"]) for m in group["members"]] == [("A.mp4", 0), ("B.mp4", 5)]
    pointer(1040, 109)
    pointer(967, 149)
    whole = save()
    assert [c["asset"] for t in whole["tracks"] for c in t["clips"]] == [1, 1, 1]
    key("Control_L", "z")
    assert save() == cut
    key("b")
    time.sleep(.16)
    expect("Edited clips=5 .*duration=200 dirty=true", "a")
    key("r")
    time.sleep(.16)
    pointer(992, 279)
    pointer(1189, 364)
    pointer(1148, 279)
    pointer(1189, 364)
    plain = save()
    pointer(1148, 285, -14, dy=-24)
    ramp = save()
    assert ramp["duration"] == 182
    video, audio = last_pair(ramp)
    assert video["time_remap"] == audio["time_remap"]
    keys = video["time_remap"]["curve"]["keyframes"]
    assert [(k["at"], k["value"]) for k in keys[1:-1]] == [(20, 20000), (70, 82500)]
    key("Control_L", "z")
    assert save() == plain
    key("Control_L", "y")
    assert save() == ramp
    pointer(1192, 445)
    pointer(1194, 168)
    held = save()
    assert held["duration"] == 207
    video, audio = last_pair(held)
    assert video["time_remap"]["sampling"] == "blend"
    for clip in (video, audio):
        keys = clip["time_remap"]["curve"]["keyframes"]
        assert [(k["at"], k["value"]) for k in keys[2:4]] == [(70, 82500), (95, 82500)]
    pointer(1122, 168)
    assert save() != held
    key("Control_L", "z")
    assert save() == held
    key("Control_L", "z")
    key("Control_L", "z")
    assert save() == ramp
    key("Control_L", "z")
    key("Control_L", "z")
    key("Control_L", "z")
    time.sleep(.12)
    pointer(1158, 134)
    final = save()
    assert final["duration"] == 150
    video, audio = last_pair(final)
    for clip in (video, audio):
        assert clip["speed_percent"] == 200 and "time_remap" not in clip
    pointer(1122, 168)
    pointer(1050, 293)
    pointer(1192, 168)
    assert save()["duration"] == 175
    print("PASS camera cut and replacement, linked speed points, drag, blend, hold, reverse, Undo and Redo")


def check_export(directory):
    sources = {name: load(directory / f"{name}.mp4", 100) for name in ("A", "B")}
    plan = [("A", i) for i in range(15)] + [("B", i - 5) for i in range(15, 100)]
    reverse = list(range(98, -1, -2))
    reverse[20:20] = [reverse[20]] * 25
    plan.extend(("A", i) for i in reverse)
    pictures, sound = load(directory / "master.mp4", len(plan))
    check_pictures(pictures, sources, plan)
    for got, want in zip(sound, sources["A"][1], strict=True):
        for i in range(100):
            span = slice(i * SAMPLES, (i + 1) * SAMPLES)
            score = correlation(got[span], want[span])
            assert score > 0.98, (i, score)
        assert max(map(abs, got[101 * SAMPLES:])) < .001
    print("PASS continuous camera A stereo across cut, silence during double-speed shot")
