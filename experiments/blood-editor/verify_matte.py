import ctypes as c
from fractions import Fraction
import hashlib
import json
import math
from pathlib import Path
import subprocess

WIDTH = 640
HEIGHT = 360
FRAMES = 80
RATE = 25
STRIDE = WIDTH * 3
FRAME_BYTES = STRIDE * HEIGHT
SOURCE_NAME = "source.mp4"
BLUE_X0, BLUE_X1 = 160, 480
BLUE_Y0, BLUE_Y1 = 54, 306
SEAM = 5
MASK = dict(
    shape_token=2,
    center_x_percent=50,
    center_y_percent=50,
    width_percent=60,
    height_percent=60,
    feather_percent=60,
    invert=0,
)
KEY = dict(
    key_red=0,
    key_green=255,
    key_blue=0,
    threshold_percent=15,
    softness_percent=10,
    spill_percent=50,
)
CENTER_BLUE = (300, 160, 340, 200)
EDGE_SWATCH = (270, 156, 294, 204)
HALF_SPILL_RGB = (188, 91, 0)
FAR_CORNERS = (
    (16, 16, 40, 40),
    (600, 16, 624, 40),
    (16, 320, 40, 344),
    (600, 320, 624, 344),
)
OUT_OF_MASK_BLUE = (
    (304, 58, 336, 66),
    (304, 294, 336, 302),
)
GREEN_IN_MASK = (
    (142, 170, 154, 190),
    (486, 170, 498, 190),
)
ELLIPSE_CORNERS = (
    (172, 94, 180, 102),
    (460, 94, 468, 102),
    (172, 258, 180, 266),
    (460, 258, 468, 266),
)
HORIZ_FEATHER = (
    (166, 170, 172, 190),
    (468, 170, 474, 190),
)
VERT_FEATHER_SIDES = (
    (
        (304, 112, 336, 120),
        (304, 95, 336, 98),
        (304, 87, 336, 90),
        (304, 79, 336, 82),
        (304, 58, 336, 66),
    ),
    (
        (304, 240, 336, 248),
        (304, 262, 336, 265),
        (304, 270, 336, 273),
        (304, 278, 336, 281),
        (304, 294, 336, 302),
    ),
)
REGION_TOL = 18.0
FRAME_RMSE_TOL = 8.0


def encode_bt709(value):
    if value < 0.018:
        return 4.5 * max(0.0, value)
    return 1.099 * (min(1.0, value) ** 0.45) - 0.099


def smoothstep(edge0, edge1, x):
    t = max(0.0, min(1.0, (x - edge0) / (edge1 - edge0)))
    return t * t * (3.0 - 2.0 * t)


def expected_rgb(x, y):
    left, top, right, bottom = EDGE_SWATCH
    if left <= x < right and top <= y < bottom:
        return HALF_SPILL_RGB
    in_blue = BLUE_X0 <= x < BLUE_X1 and BLUE_Y0 <= y < BLUE_Y1
    if not in_blue:
        return (255, 0, 0)
    u = (x + 0.5) / WIDTH
    v = (y + 0.5) / HEIGHT
    nx = abs(u - MASK["center_x_percent"] / 100.0) / (MASK["width_percent"] / 200.0)
    ny = abs(v - MASK["center_y_percent"] / 100.0) / (MASK["height_percent"] / 200.0)
    distance = math.hypot(nx, ny)
    feather = MASK["feather_percent"] / 200.0
    alpha = 1.0 - smoothstep(max(0.0, 1.0 - feather), 1.0, distance)
    return (
        round(255.0 * encode_bt709(1.0 - alpha)),
        0,
        round(255.0 * encode_bt709(alpha)),
    )


def build_expected():
    frame = bytearray(FRAME_BYTES)
    offset = 0
    for y in range(HEIGHT):
        for x in range(WIDTH):
            frame[offset:offset + 3] = expected_rgb(x, y)
            offset += 3
    spans = []
    for y in range(HEIGHT):
        if abs(y - BLUE_Y0) <= SEAM or abs(y - BLUE_Y1) <= SEAM:
            continue
        x0 = 0
        for edge in (BLUE_X0, BLUE_X1):
            stop = max(x0, edge - SEAM)
            if stop > x0:
                spans.append((y * STRIDE + x0 * 3, y * STRIDE + stop * 3))
            x0 = min(WIDTH, edge + SEAM + 1)
        if x0 < WIDTH:
            spans.append((y * STRIDE + x0 * 3, y * STRIDE + WIDTH * 3))
    return bytes(frame), tuple(spans)


def box_mean(frame, box):
    x0, y0, x1, y1 = box
    rs = gs = bs = 0
    for y in range(y0, y1):
        row = y * STRIDE
        data = frame[row + x0 * 3:row + x1 * 3]
        rs += sum(data[0::3])
        gs += sum(data[1::3])
        bs += sum(data[2::3])
    count = (x1 - x0) * (y1 - y0)
    return (rs / count, gs / count, bs / count)


def assert_close(label, got, want, index, tol=REGION_TOL):
    delta = max(abs(a - b) for a, b in zip(got, want, strict=True))
    assert delta <= tol, f"frame {index} {label}: got {tuple(round(v, 1) for v in got)}, want {tuple(round(v, 1) for v in want)}"


def prepare(path):
    path = Path(path)
    source = path.with_name(SOURCE_NAME)
    left, top, right, bottom = EDGE_SWATCH
    vf = (
        "format=rgb24,"
        f"drawbox=x={BLUE_X0}:y={BLUE_Y0}:w={BLUE_X1 - BLUE_X0}:h={BLUE_Y1 - BLUE_Y0}"
        f":color=0x0000ff:t=fill,"
        f"drawbox=x={left}:y={top}:w={right - left}:h={bottom - top}:color=0x00bf00:t=fill,"
        f"scale=out_color_matrix=bt709:out_range=tv,format=yuv420p"
    )
    subprocess.run([
        "ffmpeg", "-nostdin", "-v", "error", "-filter_threads", "1",
        "-f", "lavfi", "-i", f"color=c=0x00ff00:s={WIDTH}x{HEIGHT}:r={RATE}",
        "-vf", vf, "-frames:v", str(FRAMES),
        "-color_primaries", "bt709", "-color_trc", "bt709",
        "-colorspace", "bt709", "-color_range", "tv",
        "-c:v", "libx264",
        "-x264-params", "colorprim=bt709:transfer=bt709:colormatrix=bt709:fullrange=off",
        "-pix_fmt", "yuv420p", "-threads:v", "2", "-preset", "veryfast",
        "-crf", "10", "-g", "25", "-an", str(source),
    ], check=True)
    write_project(path, source)


def write_project(path, source):
    data = source.read_bytes()
    fps = dict(numerator=RATE, denominator=1)
    monitor = dict(
        primaries="bt709", transfer="bt709", matrix="rgb", range="full",
        white_point="d65", bit_depth="float16", confidence_basis_points=10000,
        provenance="application_default",
    )
    colors = dict(
        pipeline_state="managed_sdr_v1",
        monitoring=monitor,
        working=dict(monitor, transfer="linear"),
        delivery=dict(monitor, matrix="bt709", range="limited", bit_depth=8),
    )
    asset = dict(
        id=1,
        path=str(source.resolve()),
        name=source.name,
        duration=FRAMES,
        fps=fps,
        kind="Video",
        resolution=[WIDTH, HEIGHT],
        source_fingerprint=dict(
            content_sha256=hashlib.sha256(data).hexdigest(),
            byte_len=len(data),
        ),
        color_description=dict(
            primaries="bt709", transfer="bt709", matrix="bt709", range="limited",
            white_point="d65", bit_depth=8, confidence_basis_points=10000,
            provenance="stream_metadata",
        ),
    )
    tracks = [
        dict(
            id=1, kind="Video",
            clips=[dict(
                id=1, asset=0, content=dict(solid=dict(r=255, g=0, b=0)),
                timeline_start=0, source_range=dict(start=0, end=FRAMES),
                effects=[], transition_in=None,
            )],
        ),
        dict(
            id=2, kind="Video",
            clips=[dict(
                id=2, asset=1,
                timeline_start=0, source_range=dict(start=0, end=FRAMES),
                effects=[], transition_in=None,
            )],
        ),
    ]
    doc = dict(
        format_version=4,
        tracks=tracks,
        media_pool=[asset],
        color_context=colors,
        fps=fps,
        resolution=[WIDTH, HEIGHT],
        duration=FRAMES,
    )
    with path.open("x") as file:
        json.dump(doc, file)


def check_streams(path):
    raw = subprocess.check_output([
        "ffprobe", "-v", "error", "-threads", "1", "-show_entries",
        "format_tags=major_brand:stream=codec_type,codec_name,width,height,pix_fmt,"
        "avg_frame_rate,color_range,color_space,color_primaries,color_transfer,"
        "start_pts,duration_ts,time_base:frame=media_type,pts,duration",
        "-of", "json", str(path),
    ])
    info = json.loads(raw)
    brand = info["format"].get("tags", {}).get("major_brand")
    assert brand in ("isom", "mp41", "mp42", "iso2", "avc1"), (path, brand)
    videos = [s for s in info["streams"] if s["codec_type"] == "video"]
    assert len(videos) == 1, (path, info["streams"])
    video = videos[0]
    assert (video["codec_name"], video["width"], video["height"], video["pix_fmt"]) == (
        "h264", WIDTH, HEIGHT, "yuv420p"
    ), (path, video)
    assert video["avg_frame_rate"] == f"{RATE}/1" and video["start_pts"] == 0, (path, video)
    for tag in ("color_range", "color_space", "color_primaries", "color_transfer"):
        want = "tv" if tag == "color_range" else "bt709"
        assert video.get(tag) == want, (path, tag, video.get(tag))
    unit = Fraction(video["time_base"])
    assert video["duration_ts"] * unit == Fraction(FRAMES, RATE), (path, video)
    pictures = 0
    for frame in info["frames"]:
        if frame["media_type"] != "video":
            continue
        assert frame["pts"] * unit == Fraction(pictures, RATE), (path, pictures, frame)
        assert frame["duration"] * unit == Fraction(1, RATE), (path, pictures, frame)
        pictures += 1
    assert pictures == FRAMES, (path, pictures)


def check_frame(index, frame, expected, spans, wants):
    assert_close("center blue", box_mean(frame, CENTER_BLUE), (0.0, 0.0, 255.0), index)
    assert_close("partial key with spill suppression", box_mean(frame, (276, 164, 288, 196)), HALF_SPILL_RGB, index)
    for i, box in enumerate(FAR_CORNERS):
        assert_close(f"far corner {i}", box_mean(frame, box), (255.0, 0.0, 0.0), index)
    for i, box in enumerate(OUT_OF_MASK_BLUE):
        assert_close(f"outside mask {i}", box_mean(frame, box), (255.0, 0.0, 0.0), index)
    for i, box in enumerate(GREEN_IN_MASK):
        got = box_mean(frame, box)
        assert_close(f"keyed green {i}", got, (255.0, 0.0, 0.0), index)
        assert got[1] <= 20.0, f"frame {index} green not removed at {box}: {got}"
    for i, box in enumerate(ELLIPSE_CORNERS):
        got = box_mean(frame, box)
        assert_close(f"ellipse corner {i}", got, (255.0, 0.0, 0.0), index)
        assert got[2] <= 20.0, f"frame {index} rectangle leak at {box}: {got}"
    for i, (box, want) in enumerate(zip(HORIZ_FEATHER, wants["horiz"], strict=True)):
        assert_close(f"horizontal feather {i}", box_mean(frame, box), want, index)
    for side, boxes, side_wants in zip(("top", "bottom"), VERT_FEATHER_SIDES, wants["vert"], strict=True):
        means = [box_mean(frame, box) for box in boxes]
        for label, got, want in zip(("core", "inner", "mid", "outer", "outside"), means, side_wants, strict=True):
            assert_close(f"{side} feather {label}", got, want, index)
        reds = [m[0] for m in means]
        blues = [m[2] for m in means]
        assert reds[0] + 40 < reds[1] and reds[1] + 40 < reds[2] and reds[2] + 30 < reds[3] and reds[3] + 10 < reds[4], (
            f"frame {index} {side} feather red profile wrong: {reds}"
        )
        assert blues[0] > blues[1] + 8 and blues[1] > blues[2] + 30 and blues[2] > blues[3] + 50 and blues[3] > blues[4] + 50, (
            f"frame {index} {side} feather blue profile wrong: {blues}"
        )
    view = memoryview(frame)
    exp_view = memoryview(expected)
    error_sq = 0
    total = 0
    for a, b in spans:
        x = view[a:b]
        y = exp_view[a:b]
        error_sq += math.sumprod(x, x) + math.sumprod(y, y) - 2 * math.sumprod(x, y)
        total += b - a
    rmse = math.sqrt(error_sq / total)
    assert rmse <= FRAME_RMSE_TOL, f"frame {index} full-frame RMSE {rmse:.3f} > {FRAME_RMSE_TOL}"
    return rmse


def check_movie(path):
    path = Path(path)
    assert path.name != SOURCE_NAME, path
    check_streams(path)
    expected, spans = build_expected()
    wants = dict(
        horiz=[box_mean(expected, box) for box in HORIZ_FEATHER],
        vert=[[box_mean(expected, box) for box in side] for side in VERT_FEATHER_SIDES],
    )
    worst = 0.0
    last_ok = None
    with subprocess.Popen([
        "ffmpeg", "-nostdin", "-v", "error", "-xerror", "-threads", "1",
        "-filter_threads", "1", "-hwaccel", "none", "-i", str(path),
        "-map", "0:v:0", "-fps_mode", "passthrough",
        "-vf", "scale=in_color_matrix=bt709:in_range=tv:out_range=pc,format=rgb24",
        "-f", "rawvideo", "-",
    ], stdout=subprocess.PIPE) as decoder:
        for i in range(FRAMES):
            frame = decoder.stdout.read(FRAME_BYTES)
            assert len(frame) == FRAME_BYTES, f"short decode at frame {i}"
            if frame != last_ok:
                worst = max(worst, check_frame(i, frame, expected, spans, wants))
                last_ok = frame
        assert not decoder.stdout.read(1) and decoder.wait() == 0, path
    print(f"PASS {FRAMES} frames, keyed green, retained blue, red exterior, feathered ellipse, worst RMSE {worst:.3f}")


def sample_program(ui):
    def program(*checks):
        x = ui.x
        x.XGetImage.restype = c.c_void_p

        def matches(_):
            image = c.c_void_p(x.XGetImage(ui.d, ui.root, 0, 0, 914, 600, c.c_ulong(-1), 2))
            assert image.value
            try:
                for col, row, rgb in checks:
                    pixel = x.XGetPixel(image, col, row)
                    actual = [(pixel >> shift) & 255 for shift in (16, 8, 0)]
                    if max(abs(a - b) for a, b in zip(actual, rgb, strict=True)) > 28:
                        return False
                return True
            finally:
                x.XDestroyImage(image)

        ui.wait(matches, f"Expected Program samples {checks}")

    return program


def matte(ui, key, expect, path):
    from verify_finishing import make_pointer
    pointer = make_pointer(ui, key)

    program = sample_program(ui)
    red, green, blue_pixel = (255, 0, 0), (0, 255, 0), (0, 0, 255)

    def saved():
        expect(r"Saved /out/rough\.kinewright", "Control_L", "s")
        lower, upper = json.loads(path.read_bytes())["tracks"]
        assert not lower["clips"][0]["effects"], lower
        effects = upper["clips"][0]["effects"]
        assert len({e["name"] for e in effects}) == len(effects)
        return {e["name"]: e["parameters"] for e in effects}

    expect("Seek 0", "Home")
    pointer(250, 758)
    key("f")
    pointer(1160, 64)
    pointer(963, 175)
    program((80, 330, red), (203, 197, green))
    pointer(1040, 175)
    program((203, 197, red), (203, 330, green))
    pointer(1130, 355, 60)
    pointer(457, 330, 91, dy=-51)
    program((242, 330, red), (365, 323, blue_pixel))
    moved = saved()
    assert moved == {"mask": dict(MASK, center_x_percent=60, center_y_percent=40)}, moved
    key("Control_L", "z")
    assert saved() == {"mask": MASK}
    pointer(731, 484, -46, dy=26)
    resized = saved()
    assert resized == {"mask": dict(MASK, width_percent=50, height_percent=70)}, resized
    key("Control_L", "z")
    pointer(457, 330, -91, cancel=True)
    pointer(1130, 355, -35, cancel=True)
    pointer(1108, 175)
    program((80, 330, green), (440, 320, red))
    assert saved() == {"mask": dict(MASK, invert=1)}
    key("Control_L", "z")
    pointer(1023, 134)
    pointer(1010, 175)
    program((440, 320, red))
    blue = saved()
    assert blue == {"mask": MASK, "chroma_key": dict(KEY, key_green=0, key_blue=255)}, blue
    pointer(1130, 319, 5)
    pointer(1104, 175)
    log = Path("player.log")
    offset = log.stat().st_size
    pointer(90, 320)
    ui.wait(lambda _: b"Sampled key " in log.read_bytes()[offset:], "Expected a sample behind the mask")
    program((440, 320, blue_pixel), (219, 330, red))
    sampled = saved()
    values = sampled["chroma_key"]
    assert values["key_green"] >= 245 and max(values["key_red"], values["key_blue"]) < 10, sampled
    assert values["threshold_percent"] == 20 and sampled["mask"] == MASK, sampled
    key("Control_L", "z")
    assert saved()["chroma_key"] == dict(blue["chroma_key"], threshold_percent=20)
    key("Control_L", "y")
    assert saved() == sampled
    pointer(1130, 319, -5)
    program((403, 330, HALF_SPILL_RGB))
    pointer(1130, 355, -10)
    program((403, 330, red))
    key("Control_L", "z")
    pointer(1130, 391, -50)
    program((403, 330, (188, 128, 0)))
    pointer(1130, 391, 100)
    program((403, 330, (188, 54, 0)))
    key("Control_L", "z")
    key("Control_L", "z")
    pointer(1194, 134)
    assert saved() == {"mask": MASK}
    key("Control_L", "z")
    final = saved()
    assert final == {"mask": MASK, "chroma_key": dict(values, threshold_percent=15)}, final
    print("PASS Program preview, mask handles, feather, invert, cancel, sample, softness, spill, key removal, Undo and Redo")
