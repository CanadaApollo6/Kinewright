import json
import math
import time

from verify_finishing import make_pointer
from verify_movie import PIXELS, SAMPLES, check_pictures, correlation, load, rmse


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
    expect("Seek 35", "Home", steps=35)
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
    pointer(1148, 285, -14, cancel=True, dy=-24)
    assert save() == plain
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
    assert audio["time_remap"].get("sampling", "nearest") == "nearest"
    for clip in (video, audio):
        keys = clip["time_remap"]["curve"]["keyframes"]
        assert [(k["at"], k["value"]) for k in keys[2:4]] == [(70, 82500), (95, 82500)]
    choose(["e"], b"Export MP4", path.with_name("ramp.mp4"), r"Exported /out/ramp\.mp4")
    pointer(1122, 168)
    for clip in last_pair(save()):
        keys = clip["time_remap"]["curve"]["keyframes"]
        assert [(k["at"], k["value"]) for k in keys[1:4]] == [(11, 82500), (36, 82500), (86, 20000)]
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


def check_ramp(pictures, source):
    worst = 0
    for t, frame in enumerate(pictures):
        if t < 70:
            position = t + max(0, t - 20) ** 2 / 200
        else:
            position = 82.5 + 1.5 * max(0, t - 95)
        first = int(position)
        mix = position - first
        luma = source[first][:PIXELS]
        if mix:
            other = source[first + 1][:PIXELS]
            luma = bytes(round(a + mix * (b - a)) for a, b in zip(luma, other, strict=True))
        error = rmse(frame[:PIXELS], luma)
        assert error < 6.5, (t, position, error)
        worst = max(error, worst)
    print(f"PASS blended ramp and freeze, {len(pictures)} pictures, worst luma RMSE {worst:.3f}")


def check_export(directory):
    sources = {name: load(directory / f"{name}.mp4", 100) for name in ("A", "B")}
    plan = [("A", i) for i in range(15)] + [("B", i - 5) for i in range(15, 100)]
    ramp, _ = load(directory / "ramp.mp4", 207)
    check_pictures(ramp[:100], sources, plan)
    check_ramp(ramp[100:], sources["A"][0])
    reverse = list(range(98, -1, -2))
    reverse[20:20] = [reverse[20]] * 25
    plan.extend(("A", i) for i in reverse)
    pictures, sound = load(directory / "master.mp4", len(plan))
    check_pictures(pictures, sources, plan)
    for got, want in zip(sound, sources["A"][1], strict=True):
        for i in range(100):
            span = slice(i * SAMPLES, (i + 1) * SAMPLES)
            x, y = got[span], want[span]
            score = correlation(x, y)
            assert score > 0.98, (i, score)
            assert abs(10 * math.log10(math.sumprod(x, x) / math.sumprod(y, y))) < 1, i
        cut = 15 * SAMPLES
        span = got[cut - 1024:cut + 1024]
        peak = max(range(-80, 81), key=lambda k: correlation(span, want[cut - 1024 + k:cut + 1024 + k]))
        assert peak == 0, peak
        assert max(map(abs, got[100 * SAMPLES:])) < .001
    print("PASS continuous camera A stereo across cut, silence during double-speed shot")
