import json
import math
from pathlib import Path

from verify_finishing import make_pointer
from verify_matte import WIDTH, HEIGHT, FRAMES, box_mean, assert_close, sample_program
from verify_paths import frames


ANCHOR = 40
RED, BLUE = (255, 0, 0), (0, 0, 255)


def pose(i):
    t = (i - ANCHOR) / 40
    angle = t * .16
    zoom = 1 + .08 * t
    return (320 + 23 * t, 180 - 4 * t, zoom * math.cos(angle), zoom * math.sin(angle),
            max(t, 0) * .00058, max(t, 0) * -.00042)


def target(i, u, v):
    x, y, a, b, p, q = pose(i)
    z = 1 + p * u + q * v
    return x + (a * u - b * v) / z, y + (b * u + a * v) / z


def moving_plane(i, tiles):
    x, y, a, b, p, q = pose(i)
    field = bytearray(bytes(BLUE) * (WIDTH * HEIGHT))
    for row in range(HEIGHT):
        dy = row + .5 - y
        for col in range(110, 530):
            dx = col + .5 - x
            u, v = a * dx + b * dy, a * dy - b * dx
            z = a * a + b * b - p * u - q * v
            if abs(u) < 140 * z and abs(v) < 78 * z:
                tile = tiles[int((v/z + 78)/13) % 12][int((u/z + 140)/20) % 14]
                j = (row * WIDTH + col) * 3
                field[j:j+3] = tile[:3]
    return field


def check_keys(mask):
    curves = mask["keyframes"]

    def read(name, at):
        keys = curves["mask_" + name]["keyframes"]
        if at < keys[0]["at"]:
            assert name in ("px", "py") and keys[0]["at"] == ANCHOR and keys[0]["value"] == 0
            return 0
        last = next(k for k in reversed(keys) if k["at"] <= at)
        if last["at"] != at:
            after = next(k for k in keys if k["at"] > at)
            assert after["value"] == last["value"]
        return last["value"] / (1_000_000 if name in ("tx", "ty") else 62_500)

    worst = 0
    for i in range(FRAMES):
        tx, ty, a, b, c, d, p, q = [read(k, i) for k in ("tx", "ty", "xx", "xy", "yx", "yy", "px", "py")]
        if i <= ANCHOR:
            assert p == q == 0
        for u, v in [(-192, -108), (192, -108), (-192, 108), (192, 108), (0, 0)]:
            x, y = u/WIDTH, v/HEIGHT
            z = 1 + p*x + q*y
            actual = (WIDTH*(.5 + tx + (a*x+b*y)/z), HEIGHT*(.5 + ty + (c*x+d*y)/z))
            error = math.dist(actual, target(i, u, v))
            worst = max(error, worst)
            assert error < 5, (i, u, v, error, actual, target(i, u, v))
    print(f"PASS saved motion, worst center or corner error {worst:.2f} px")


def track(ui, key, expect, path):
    pointer = make_pointer(ui, key)
    program = sample_program(ui)

    def run(x, length):
        log = Path("player.log")
        start = log.stat().st_size
        pointer(x, 468)
        ui.wait(lambda _: f"Tracked mask across {length} frames" in log.read_text()[start:], "Tracking failed")
        expect(r"Saved /out/rough\.kinewright", "Control_L", "s")
        effect, = json.loads(path.read_bytes())["tracks"][1]["clips"][0]["effects"]
        return effect

    pointer(250, 758)
    expect("Seek 40", "Home", steps=ANCHOR)
    key("f")
    pointer(1160, 64)
    pointer(963, 175)
    program((80, 330, RED), (212, 330, BLUE))
    pointer(1050, 430)
    before = run(959, ANCHOR + 1)
    assert all(name not in before["keyframes"] for name in ("mask_px", "mask_py"))
    pointer(1142, 430)
    after = run(1030, FRAMES - ANCHOR)
    check_keys(after)
    expect("Seek 60", "Home", steps=60)
    check_keys(run(1030, FRAMES - 60))
    expect("Seek 79", "End")
    program((80, 330, RED), (735, 330, BLUE))
    print("PASS tracked turn and zoom backward, then perspective forward and again from frame 60")


def check_movie(path):
    for i, frame in frames(path):
        for u, v in [(192, -55), (192, 55), (90, 108), (-90, 108)]:
            for sign in (-1, 1):
                for inset, want in [(-11, BLUE), (11, RED)]:
                    x, y = target(i, sign*(u + (inset if u == 192 else 0)),
                                  sign*(v + (inset if v == 108 else 0)))
                    x, y = round(x), round(y)
                    assert 2 <= x < WIDTH-2 and 2 <= y < HEIGHT-2, (i, x, y)
                    rgb = box_mean(frame, (x-2, y-2, x+2, y+2))
                    assert_close(f"plane at {x},{y}", rgb, want, i)
    print(f"PASS all four mask edges after reopen and export on {FRAMES} decoded frames")
