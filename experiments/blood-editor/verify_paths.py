import ctypes as c
import json
from pathlib import Path
import random
import subprocess

from verify_finishing import make_pointer
from verify_matte import (
    FRAME_BYTES, FRAMES, HEIGHT, RATE, SOURCE_NAME, WIDTH,
    assert_close, box_mean, check_streams, sample_program, write_project,
)


def prepare(path, render=None):
    source = path.with_name(SOURCE_NAME)
    rng = random.Random(72)
    tiles = [[rng.choice([b"\xff\xff\xff", b"\x12\x12\x12", b"\xff\xb0\x00"]) * 8
              for _ in range(14)] for _ in range(12)]
    encode(source, tiles, render)
    write_project(path, source)


def encode(source, tiles, render):
    with subprocess.Popen([
        "ffmpeg", "-nostdin", "-v", "error", "-filter_threads", "1",
        "-f", "rawvideo", "-pixel_format", "rgb24", "-video_size", f"{WIDTH}x{HEIGHT}",
        "-framerate", str(RATE), "-i", "-",
        "-vf", "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p",
        "-color_primaries", "bt709", "-color_trc", "bt709", "-colorspace", "bt709",
        "-color_range", "tv", "-c:v", "libx264", "-threads", "2", "-crf", "10",
        "-x264-params", "colorprim=bt709:transfer=bt709:colormatrix=bt709:fullrange=off",
        "-preset", "veryfast", "-g", "25", "-an", str(source),
    ], stdin=subprocess.PIPE) as encoder:
        for i in range(FRAMES):
            if render:
                encoder.stdin.write(render(i, tiles))
                continue
            frame = bytearray(b"\0\0\xff" * (WIDTH * HEIGHT))
            for y in range(96):
                start = ((132 + y) * WIDTH + 264 + 2 * i) * 3
                frame[start:start + 112 * 3] = b"".join(tiles[y // 8])
            encoder.stdin.write(frame)
    assert encoder.returncode == 0


def edit_paths(ui, key, expect, path):
    pointer = make_pointer(ui, key)
    program = sample_program(ui)
    red, blue = (255, 0, 0), (0, 0, 255)

    def shift_click(x, y):
        xt = c.CDLL("libXtst.so.6")
        xt.XTestFakeKeyEvent.argtypes = [c.c_void_p, c.c_uint, c.c_int, c.c_ulong]
        shift = ui.x.XKeysymToKeycode(ui.d, c.c_ulong(ui.x.XStringToKeysym(b"Shift_L")))
        assert shift and xt.XTestFakeKeyEvent(ui.d, shift, 1, 0)
        ui.sync()
        try:
            pointer(x, y)
        finally:
            assert xt.XTestFakeKeyEvent(ui.d, shift, 0, 0)
            ui.sync()

    def saved():
        expect(r"Saved /out/rough\.kinewright", "Control_L", "s")
        mask, = json.loads(path.read_bytes())["tracks"][1]["clips"][0]["effects"]
        assert mask["name"] == "mask"
        return mask

    pointer(250, 758)
    expect("Seek 0", "Home")
    key("f")
    pointer(1160, 64)
    pointer(1040, 175)
    pointer(1180, 175)
    program((80, 330, red), (425, 225, blue))
    path_mask = saved()
    assert path_mask["parameters"]["shape_token"] == 3, path_mask
    shift_click(651, 221)
    assert saved()["parameters"]["path_count"] == 5
    shift_click(651, 221)
    deleted = saved()
    assert deleted["parameters"].get("path_count", 4) == 4
    key("Control_L", "z")
    key("Control_L", "z")
    assert saved() == path_mask
    pointer(457, 175, dy=50, cancel=True)
    pointer(609, 175, dy=60)
    bent = saved()
    assert -6500 < bent["parameters"]["path0_out_y"] < -5500, bent
    key("Control_L", "z")
    assert saved() == path_mask
    pointer(1020, 392)
    first = saved()
    assert first["keyframes"]["path0_y"]["keyframes"][0]["at"] == 0, first
    expect("Seek 79", "End")
    program((80, 330, red), (425, 225, blue))
    pointer(457, 175, dy=77)
    program((425, 225, red))
    shaped = saved()
    keys = shaped["keyframes"]["path0_y"]["keyframes"]
    assert [k["at"] for k in keys] == [0, 79] and -5300 < keys[1]["value"] < -4700, keys
    pointer(1020, 392)
    removed = saved()
    assert [k["at"] for k in removed["keyframes"]["path0_y"]["keyframes"]] == [0], removed
    key("Control_L", "z")
    assert saved() == shaped
    pointer(950, 392)
    program((425, 225, blue))
    pointer(1030, 468)
    ui.wait(lambda _: "Tracked mask across " in Path("player.log").read_text(), "Mask did not track")
    tracked = saved()
    offsets = tracked["keyframes"]["mask_tx"]["keyframes"]
    assert offsets[0]["at"] == 0 and offsets[0]["value"] == 0
    assert offsets[-1]["at"] == 79 and abs(offsets[-1]["value"] - 246875) < 5000, offsets
    assert any(k["value"] % 10000 != 0 for k in offsets)
    assert all(tracked["keyframes"][name] == curve for name, curve in shaped["keyframes"].items())
    expect("Seek 20", "Home", steps=20)
    pointer(1020, 392)
    pose = saved()["keyframes"]
    assert [k["at"] for k in pose["path0_y"]["keyframes"]] == [0, 20, 79]
    assert pose["mask_tx"] == tracked["keyframes"]["mask_tx"]
    key("Control_L", "z")
    assert saved() == tracked
    pointer(1185, 468)
    assert saved() == shaped
    key("Control_L", "z")
    assert saved() == tracked
    key("Control_L", "z")
    assert saved() == shaped
    key("Control_L", "y")
    assert saved() == tracked
    expect("Seek 79", "End")
    program((295, 330, red), (870, 330, blue), (650, 225, red))
    print("PASS cubic handle, animated anchor, previous key, tracked translation, independent shape pose, Undo and Redo")


def frames(path):
    check_streams(path)
    with subprocess.Popen([
        "ffmpeg", "-nostdin", "-v", "error", "-xerror", "-threads", "1",
        "-filter_threads", "1", "-hwaccel", "none", "-i", str(path),
        "-map", "0:v:0", "-fps_mode", "passthrough",
        "-vf", "scale=in_color_matrix=bt709:in_range=tv:out_range=pc,format=rgb24",
        "-f", "rawvideo", "-",
    ], stdout=subprocess.PIPE) as decoder:
        for i in range(FRAMES):
            frame = decoder.stdout.read(FRAME_BYTES)
            assert len(frame) == FRAME_BYTES
            yield i, frame
        assert not decoder.stdout.read(1) and decoder.wait() == 0


def check_movie(path):
    for i, frame in frames(path):
        x = 320 + 2 * i
        red, blue = (255, 0, 0), (0, 0, 255)
        for offset, want in [(-210, red), (-170, blue), (130, blue)]:
            rgb = box_mean(frame, (x + offset, 174, x + offset + 8, 186))
            assert_close("tracked edge", rgb, want, i)
        top = round(72 + 54 * i / (FRAMES - 1))
        for dy, want in [(-14, red), (8, blue)]:
            if top + dy + 4 < 132:
                rgb = box_mean(frame, (x - 4, top + dy, x + 4, top + dy + 4))
                assert_close("animated knot", rgb, want, i)
    print(f"PASS {FRAMES} H.264 frames after reopen, translated edge and animated cubic contour")
