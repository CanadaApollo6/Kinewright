import ctypes as c
import json
import math
from pathlib import Path
import re
import time

from verify_finishing import make_pointer
from verify_movie import PIXELS, SAMPLES, check_pictures, correlation, load, rmse


def live_cut(ui, key, expect, pointer, save, choose, path, cut):
    log = Path("player.log")
    pointer(954, 109)
    expect("Seek 20", "Home", steps=20)
    key("m")
    offset = log.stat().st_size
    expect("Play 20 .*", "space")
    shots = []

    def sample(rect):
        left, top, width, height = rect
        x = ui.x
        x.XGetImage.restype = c.c_void_p
        image = c.c_void_p(x.XGetImage(ui.d, ui.root, left, top, width, height, c.c_ulong(-1), 2))
        assert image.value
        try:
            return [x.XGetPixel(image, width * i // 36, height * j // 18) & 0xffffff
                    for i in range(1, 36) for j in range(1, 18)]
        finally:
            x.XDestroyImage(image)

    def matches(on_air):
        program = sample((13, 45, 888, 500))
        cameras = [sample((left, 135, 140, 79)) for left in (928, 1078)]

        def distance(a, b):
            return sum(abs(((p >> shift) & 255) - ((q >> shift) & 255))
                       for p, q in zip(a, b) for shift in (0, 8, 16)) / (3 * len(a))

        near, far = [distance(program, cameras[i]) for i in (on_air, 1 - on_air)]
        if near > 36 or far < near + 40:
            return False
        shots.append(cameras)
        return True

    def wait_for(angle):
        deadline = time.monotonic() + 1.2
        while not matches(angle - 1):
            assert time.monotonic() < deadline, f"Program failed to show Camera {angle}"
            time.sleep(.04)

    time.sleep(.35)
    wait_for(2)
    expect("Live cut angle=1 .*", "1")
    wait_for(1)
    time.sleep(.28)
    pointer(1140, 170)
    wait_for(2)
    time.sleep(.22)
    expect("Seek [0-9]+", "space")
    key("m")
    for frames in zip(*shots, strict=True):
        assert len(set(map(tuple, frames))) > 1, "Camera preview did not advance"
    lines = log.read_bytes()[offset:].decode()
    assert len(re.findall(r"^Play ", lines, re.M)) == len(re.findall(r"^Seek ", lines, re.M)) == 1
    changes = re.findall(r"^Live cut angle=(\d+) at=(\d+) epoch=(\d+)", lines, re.M)
    assert [angle for angle, *_ in changes] == ["1", "2"], lines
    start, end = (int(at) for _, at, _ in changes)
    assert 20 < start < end < 100
    for (_, at, epoch), until in zip(changes, (end, 100)):
        assert any(int(at) <= int(pos) < until for pos in re.findall(rf"^Submitted (\d+) clock=\d+ epoch={epoch} ", lines, re.M))
    switched = save()

    def track(doc, kind):
        return next(t for t in doc["tracks"] if t["kind"] == kind and t["clips"])

    assert track(switched, "Audio") == track(cut, "Audio")
    video = track(switched, "Video")["clips"]
    assert [(clip["timeline_start"], clip["asset"]) for clip in video] == [(0, 1), (15, 2), (start, 1), (end, 2)]
    choose(["e"], b"Export MP4", path.with_name("live.mp4"), r"Exported /out/live\.mp4")
    key("Control_L", "z")
    key("Control_L", "z")
    assert save() == cut
    print(f"PASS moving camera previews, two live cuts at {start} and {end}, continuous Play and two Undos")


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
    live_cut(ui, key, expect, pointer, save, choose, path, cut)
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
    choose(["e"], b"Export MP4", path.with_name("fast.mp4"), r"Exported /out/fast\.mp4")
    pointer(1070, 134)
    assert save()["duration"] == 300
    choose(["e"], b"Export MP4", path.with_name("slow.mp4"), r"Exported /out/slow\.mp4")
    key("Control_L", "z")
    time.sleep(.15)
    assert save() == final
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


def rms(samples):
    return math.sqrt(math.sumprod(samples, samples) / len(samples))


def check_tones(sound, start, end):
    for channel, hz in zip(sound, (317, 541), strict=True):
        data = channel[start * SAMPLES:end * SAMPLES]
        assert rms(data) > .012, (start, end, hz, rms(data))
        period = 48000 / hz
        best = max(range(round(.88 * period), round(1.12 * period)),
                   key=lambda k: correlation(data[:-k], data[k:]))
        assert abs(48000 / best - hz) < .02 * hz, (start, end, hz, best)
        for scale, sign in [(1, 1), (.5, -1)]:
            k = round(period * scale)
            score = correlation(data[:-k], data[k:])
            assert sign * score > .8, (start, end, hz, score)


def check_stretch(directory, name, duration):
    _, sound = load(directory / f"{name}.mp4", 100 + duration)
    check_tones(sound, 103, 100 + duration - 3)
    for channel in sound:
        def level(fraction):
            at = int((100 + fraction * duration) * SAMPLES)
            return rms(channel[at - 2 * SAMPLES:at + 2 * SAMPLES])

        assert level(.25) > 2.5 * level(.75), name
    print(f"PASS {name} stereo pitch and timing across {duration} frames")


def check_camera_audio(sound, sources, cuts):
    for got, want in zip(sound, sources["A"][1], strict=True):
        for i in range(100):
            span = slice(i * SAMPLES, (i + 1) * SAMPLES)
            x, y = got[span], want[span]
            score = correlation(x, y)
            assert score > 0.98, (i, score)
            assert abs(10 * math.log10(math.sumprod(x, x) / math.sumprod(y, y))) < 1, i
        for at in cuts:
            cut = at * SAMPLES
            span = got[cut - 1024:cut + 1024]
            peak = max(range(-80, 81), key=lambda k: correlation(span, want[cut - 1024 + k:cut + 1024 + k]))
            assert peak == 0, (at, peak)


def check_live(directory, sources):
    shots = re.findall(r"^Live cut angle=([12]) at=(\d+)", Path("player.log").read_text(), re.M)
    (_, a), (_, b) = shots
    plan = [("A", i) if i < 15 or int(a) <= i < int(b) else ("B", i - 5) for i in range(100)]
    pictures, sound = load(directory / "live.mp4", 100)
    check_pictures(pictures, sources, plan)
    check_camera_audio(sound, sources, [15, int(a), int(b)])
    print("PASS live cuts matched the playing clock and kept camera A stereo")


def check_export(directory):
    sources = {name: load(directory / f"{name}.mp4", 100) for name in ("A", "B")}
    plan = [("A", i) for i in range(15)] + [("B", i - 5) for i in range(15, 100)]
    check_live(directory, sources)
    check_stretch(directory, "slow", 200)
    check_stretch(directory, "fast", 50)
    ramp, audio = load(directory / "ramp.mp4", 207)
    check_tones(audio, 130, 167)
    check_tones(audio, 197, 205)
    for channel in audio:
        assert max(map(abs, channel[172 * SAMPLES:193 * SAMPLES])) < .001
    check_pictures(ramp[:100], sources, plan)
    check_ramp(ramp[100:], sources["A"][0])
    reverse = list(range(98, -1, -2))
    reverse[20:20] = [reverse[20]] * 25
    plan.extend(("A", i) for i in reverse)
    pictures, sound = load(directory / "master.mp4", len(plan))
    check_pictures(pictures, sources, plan)
    check_camera_audio(sound, sources, [15])
    for got in sound:
        assert max(map(abs, got[122 * SAMPLES:143 * SAMPLES])) < .001
        assert rms(got[155 * SAMPLES:168 * SAMPLES]) > 2 * rms(got[105 * SAMPLES:118 * SAMPLES])
    check_tones(sound, 102, 118)
    check_tones(sound, 147, 172)
    print("PASS stereo pitch through ramp and reverse, silent holds and continuous camera A across cut")
