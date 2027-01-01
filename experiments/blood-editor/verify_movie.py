import array
from fractions import Fraction
import json
import math
from pathlib import Path
import subprocess
import sys

SHOTS = (("A", 10, 55), ("B", 5, 80), ("A", 65, 100))
PLAN = [(name, i) for name, first, end in SHOTS for i in range(first, end)]
RATE = 25
SAMPLES = 48000 // RATE
AAC_PADDING = 2048
PIXELS = 640 * 360


def check_streams(path, count):
    raw = subprocess.check_output([
        "ffprobe", "-v", "error", "-threads", "2", "-show_entries",
        "format_tags=major_brand:stream=codec_type,codec_name,width,height,pix_fmt,avg_frame_rate,"
        "color_range,color_space,color_primaries,color_transfer,sample_rate,channels,start_pts,"
        "duration_ts,time_base:frame=media_type,pts,duration,nb_samples",
        "-of", "json", path,
    ])
    info = json.loads(raw)
    brand = info["format"].get("tags", {}).get("major_brand")
    assert brand in ("isom", "mp41", "mp42", "iso2", "avc1"), (path, brand)
    assert len(info["streams"]) == 2, (path, info["streams"])
    audio, video = sorted(info["streams"], key=lambda s: s["codec_type"])
    assert (video["codec_name"], video["width"], video["height"], video["pix_fmt"]) == ("h264", 640, 360, "yuv420p")
    assert (audio["codec_name"], audio["sample_rate"], audio["channels"]) == ("aac", "48000", 2)
    assert video["avg_frame_rate"] == "25/1" and video["start_pts"] == audio["start_pts"] == 0
    for tag in ("color_range", "color_space", "color_primaries", "color_transfer"):
        if path.name == "master.mp4" or tag in video:
            expected = "tv" if tag == "color_range" else "bt709"
            assert video.get(tag) == expected, (path, tag, video.get(tag))
    v_unit = Fraction(video["time_base"])
    a_unit = Fraction(audio["time_base"])
    assert video["duration_ts"] * v_unit == Fraction(count, RATE), path
    length = audio["duration_ts"] * a_unit * 48000
    assert 0 <= length - count * SAMPLES <= AAC_PADDING, (path, length)
    pictures = samples = 0
    for frame in info["frames"]:
        if frame["media_type"] == "video":
            assert frame["pts"] * v_unit == Fraction(pictures, RATE), (path, pictures, frame)
            assert frame["duration"] * v_unit == Fraction(1, RATE), (path, pictures, frame)
            pictures += 1
        else:
            assert frame["pts"] * a_unit == Fraction(samples, 48000), (path, samples, frame)
            assert frame["duration"] * a_unit == Fraction(frame["nb_samples"], 48000), (path, samples, frame)
            samples += frame["nb_samples"]
    assert pictures == count and count * SAMPLES <= samples <= count * SAMPLES + AAC_PADDING, (path, pictures, samples)
    return samples


def decode(path, *args):
    return subprocess.check_output([
        "ffmpeg", "-nostdin", "-v", "error", "-xerror", "-threads", "2", "-filter_threads", "1",
        "-hwaccel", "none", "-i", path, "-threads", "1", *args, "-",
    ])


def load(path, count):
    samples = check_streams(path, count)
    raw = decode(path, "-map", "0:v:0", "-fps_mode", "passthrough", "-f", "rawvideo")
    stride = PIXELS * 3 // 2
    assert len(raw) == stride * count, path
    data = memoryview(raw)
    frames = [data[i:i + stride] for i in range(0, len(raw), stride)]
    pcm = array.array("f", decode(path, "-map", "0:a:0", "-f", "f32le"))
    assert len(pcm) == 2 * samples and all(map(math.isfinite, pcm)), path
    return frames, [pcm[::2], pcm[1::2]]


def rmse(x, y):
    return math.sqrt((math.sumprod(x, x) + math.sumprod(y, y) - 2 * math.sumprod(x, y)) / len(x))


def check_pictures(pictures, sources, plan=PLAN):
    assert len(pictures) == len(plan)
    edges = (0, PIXELS, PIXELS * 5 // 4, PIXELS * 3 // 2)
    worst = 0
    for i, (name, index) in enumerate(plan):
        got, want = pictures[i], sources[name][0][index]
        errors = [rmse(got[a:b], want[a:b]) for a, b in zip(edges, edges[1:])]
        assert max(errors) < 5, (i, name, index, errors)
        worst = max(worst, *errors)
    print(f"PASS H.264, {len(pictures)} pictures matched their source frames, worst plane RMSE {worst:.3f}")


def correlation(x, y):
    energy = math.sqrt(math.sumprod(x, x) * math.sumprod(y, y))
    return math.sumprod(x, y) / energy if energy else 0


def check_sound(channels, sources):
    lowest = 1
    for channel, got in enumerate(channels):
        want = array.array("f")
        for name, first, end in SHOTS:
            want.extend(sources[name][1][channel][first * SAMPLES:end * SAMPLES])
        for i in range(len(PLAN)):
            span = slice(i * SAMPLES, (i + 1) * SAMPLES)
            x, y = got[span], want[span]
            score = correlation(x, y)
            minimum = 0.98 if i == 0 else 0.99
            assert score > minimum, (channel, i, score)
            assert abs(10 * math.log10(math.sumprod(x, x) / math.sumprod(y, y))) < 1, (channel, i)
            lowest = min(lowest, score)
        cut = 0
        for _, first, end in SHOTS[:-1]:
            cut += end - first
            a, b = cut * SAMPLES - 1024, cut * SAMPLES + 1024
            peak = max(range(-80, 81), key=lambda lag: correlation(got[a:b], want[a + lag:b + lag]))
            assert peak == 0, (channel, cut, peak)
        tail = got[len(want):]
        assert not tail or math.sumprod(tail, tail) / len(tail) < 10 ** -4.5, channel
    print(f"PASS stereo AAC, {len(PLAN) * SAMPLES} samples per channel, minimum correlation {lowest:.5f}")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("usage: verify_movie.py DIRECTORY")
    if not __debug__:
        raise SystemExit("Run without -O to check the decoded movie")
    directory = Path(sys.argv[1])
    sources = {name: load(directory / f"{name}.mp4", 100) for name in ("A", "B")}
    frames, sound = load(directory / "master.mp4", len(PLAN))
    check_pictures(frames, sources)
    check_sound(sound, sources)
