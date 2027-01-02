import ctypes as c
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time


def prepare(directory, mode):
    ffmpeg = Path(__file__).resolve().parents[2] / "third_party/ffmpeg-testgen/bin/ffmpeg-testgen"
    if not ffmpeg.is_file():
        raise SystemExit("Run python3 scripts/build-ffmpeg.py --profile testgen first")
    for name, vf, left, right in [("A", "null", 317, 541), ("B", "hflip,hue=h=120", 811, 953)]:
        level = "0.08*(1+0.55*sin(PI*t/2)*clip((1.75-abs(t-2))*4\\,0\\,1))" if mode == "prepare-tempo" else "0.08"
        stereo = f"aevalsrc={level}*sin(2*PI*{left}*t)|{level}*sin(2*PI*{right}*t):s=48000:d=4"
        duration = 4
        if mode == "prepare-refine":
            from verify_refine import recording
            duration, stereo = recording(name)
        subprocess.run([
            ffmpeg, "-nostdin", "-v", "error", "-filter_threads", "1",
            "-f", "lavfi", "-i", f"testsrc2=s=640x360:r=25:d={duration}",
            "-f", "lavfi", "-i", stereo, "-vf", vf,
            "-color_primaries", "bt709", "-color_trc", "bt709", "-colorspace", "bt709",
            "-c:v", "libx264", "-pix_fmt", "yuv420p", "-threads:v", "2", "-preset", "veryfast",
            "-g", "25", "-c:a", "aac", "-ac", "2", directory / f"{name}.mp4",
        ], check=True)


def check(path):
    if set(path.parent.glob("*.kinewright")) != {path}:
        raise SystemExit(f"Expected a single saved project at {path}")
    doc = json.loads(path.read_bytes())
    assert doc["format_version"] == 4 and doc["duration"] == 155
    fps = dict(numerator=25, denominator=1)
    assert doc["fps"] == fps and doc["resolution"] == [640, 360]
    pool = {}
    for asset, name in zip(doc["media_pool"], ["A.mp4", "B.mp4"], strict=True):
        movie = path.with_name(name)
        assert asset["path"] == str(movie)
        assert asset["kind"] == "AudioVideo" and asset["duration"] == 100
        assert asset["fps"] == fps and asset["resolution"] == [640, 360]
        data = movie.read_bytes()
        assert asset["source_fingerprint"] == dict(content_sha256=hashlib.sha256(data).hexdigest(), byte_len=len(data))
        pool[asset["id"]] = name
    lanes = [track for track in doc["tracks"] if track["clips"]]
    assert sorted(t["kind"] for t in lanes) == ["Audio", "Video"]
    expected = [(0, "A.mp4", 10, 55), (45, "B.mp4", 5, 80), (120, "A.mp4", 65, 100)]
    links = []
    ids = set()
    for lane in lanes:
        clips = sorted(lane["clips"], key=lambda c: c["timeline_start"])
        actual = [(c["timeline_start"], pool[c["asset"]], c["source_range"]["start"], c["source_range"]["end"])
                  for c in clips]
        assert actual == expected, (lane["kind"], actual)
        links.append([c["link"] for c in clips])
        for clip in clips:
            assert clip.get("picture_only", False) == (lane["kind"] == "Video")
            ids.add(clip["id"])
    assert len(ids) == 6 and links[0] == links[1] and len(set(links[0])) == 3 and all(links[0]), links


class XErrorEvent(c.Structure):
    _fields_ = [
        ("type", c.c_int), ("display", c.c_void_p), ("resourceid", c.c_ulong), ("serial", c.c_ulong),
        ("error_code", c.c_ubyte), ("request_code", c.c_ubyte), ("minor_code", c.c_ubyte),
    ]


class WindowAttributes(c.Structure):
    _fields_ = [
        ("geometry", c.c_int * 6), ("visual", c.c_void_p), ("root", c.c_ulong),
        ("class_gravity_backing", c.c_int * 4), ("planes_pixel", c.c_ulong * 2),
        ("save_under", c.c_int), ("colormap", c.c_ulong), ("map_installed", c.c_int),
        ("map_state", c.c_int), ("masks", c.c_long * 3), ("override_redirect", c.c_int),
        ("screen", c.c_void_p),
    ]


class ClientMessage(c.Structure):
    _fields_ = [
        ("type", c.c_int), ("serial", c.c_ulong), ("send_event", c.c_int),
        ("display", c.c_void_p), ("window", c.c_ulong), ("message_type", c.c_ulong),
        ("format", c.c_int), ("data", c.c_long * 5), ("padding", c.c_long * 24),
    ]


BadWindow, BadMatch, IsViewable = 3, 8, 2
ErrorHandler = c.CFUNCTYPE(c.c_int, c.c_void_p, c.POINTER(XErrorEvent))


class Display:
    def __init__(self):
        x = self.x = c.CDLL("libX11.so.6")
        x.XOpenDisplay.restype = c.c_void_p
        x.XDefaultRootWindow.restype = x.XInternAtom.restype = x.XStringToKeysym.restype = c.c_ulong
        x.XKeysymToKeycode.restype = c.c_ubyte
        x.XSetErrorHandler.argtypes = [ErrorHandler]
        x.XSetErrorHandler.restype = ErrorHandler
        x.XFree.argtypes = [c.c_void_p]
        x.XSetInputFocus.argtypes = [c.c_void_p, c.c_ulong, c.c_int, c.c_ulong]
        x.XSendEvent.argtypes = [c.c_void_p, c.c_ulong, c.c_int, c.c_long, c.POINTER(ClientMessage)]
        self.d = c.c_void_p(x.XOpenDisplay(None))
        if not self.d:
            raise SystemExit("Cannot open private display")
        self.root = c.c_ulong(x.XDefaultRootWindow(self.d))
        self.errors = []
        self.handler = ErrorHandler(self.on_error)
        self.previous = x.XSetErrorHandler(self.handler)

    def on_error(self, display, event):
        e = event.contents
        self.errors.append((e.error_code, e.request_code, e.resourceid))
        return 0

    def disconnect(self):
        self.x.XSetErrorHandler(self.previous)
        self.x.XCloseDisplay(self.d)

    def sync(self, allowed=()):
        self.x.XSync(self.d, 0)
        errors, self.errors = self.errors, []
        if any(code not in allowed for code, _, _ in errors):
            raise SystemExit(f"X11 errors (code, request, window) {errors}")
        return not errors

    def visible(self):
        x, d = self.x, self.d
        tree, parent, count = c.c_ulong(), c.c_ulong(), c.c_uint()
        children = c.POINTER(c.c_ulong)()
        if not x.XQueryTree(d, self.root, c.byref(tree), c.byref(parent), c.byref(children), c.byref(count)):
            raise SystemExit("Cannot list private windows")
        windows = {}
        for i in range(count.value):
            window = c.c_ulong(children[i])
            attrs = WindowAttributes()
            if not x.XGetWindowAttributes(d, window, c.byref(attrs)) or attrs.map_state != IsViewable:
                continue
            title = c.c_char_p()
            hints = (c.c_void_p * 2)()
            x.XFetchName(d, window, c.byref(title))
            x.XGetClassHint(d, window, hints)
            windows[window.value] = (title.value or b"", [c.string_at(h) for h in hints if h])
            for ptr in (c.cast(title, c.c_void_p), *hints):
                if ptr:
                    x.XFree(ptr)
        if children:
            x.XFree(children)
        return windows if self.sync((BadWindow,)) else None

    def wait(self, action, failure):
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            windows = self.visible()
            if windows is not None and (result := action(windows)):
                return result
            time.sleep(.05)
        raise SystemExit(f"{failure}. Visible windows {windows}")

    def save_dialogs(self, windows, title):
        return [wid for wid, (name, hints) in windows.items()
                if name == title and b"xdg-desktop-portal-gtk" in hints]

    def focus_save(self, windows, title):
        ids = self.save_dialogs(windows, title)
        if len(ids) == 1:
            window = c.c_ulong(ids[0])
            self.x.XRaiseWindow(self.d, window)
            self.x.XSetInputFocus(self.d, window, 2, 0)
            if self.sync((BadWindow, BadMatch)):
                return ids[0]

    def close_editor(self, windows):
        ids = [wid for wid, (title, _) in windows.items() if title.startswith(b"Kinewright")]
        if len(ids) != 1:
            return False
        x, d = self.x, self.d
        msg = ClientMessage(type=33, display=d, window=ids[0], format=32,
                            message_type=x.XInternAtom(d, b"WM_PROTOCOLS", 0))
        msg.data[0] = x.XInternAtom(d, b"WM_DELETE_WINDOW", 0)
        if not x.XSendEvent(d, c.c_ulong(ids[0]), 0, 0, c.byref(msg)):
            raise SystemExit("Cannot close editor")
        return self.sync((BadWindow,))


def edit(ui, path, mode):
    x, d = ui.x, ui.d
    xt = c.CDLL("libXtst.so.6")
    xt.XTestFakeKeyEvent.argtypes = [c.c_void_p, c.c_uint, c.c_int, c.c_ulong]

    def key(*names):
        codes = [x.XKeysymToKeycode(d, c.c_ulong(x.XStringToKeysym(n.encode()))) for n in names]
        if not all(codes):
            raise SystemExit(f"Unknown key in {names}")
        for down, order in [(1, codes), (0, reversed(codes))]:
            for code in order:
                if not xt.XTestFakeKeyEvent(d, code, down, 0):
                    raise SystemExit(f"Cannot send {names}")
        ui.sync()

    log = Path("/out/recovery.log" if mode == "recover" else "/out/reopen.log" if mode == "finish-export" else "player.log")

    def expect(pattern, *names, steps=0, timeout=12):
        offset = log.stat().st_size
        key(*names)
        for _ in range(steps):
            key("Right")
            time.sleep(.004)
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            text = log.read_bytes()[offset:].decode(errors="replace")
            if re.search(f"^{pattern}$", text, re.MULTILINE):
                return
            time.sleep(.04)
        raise SystemExit(f"Expected {pattern!r} after {names} + {steps} steps. Last output\n{text[-800:]}")

    def choose(shortcut, title, filename, result):
        key("Control_L", *shortcut)
        chooser = ui.wait(lambda ws: ui.focus_save(ws, title), f"Cannot focus {title!r}")
        time.sleep(.12)
        if title in (b"Open project", b"Relink media"):
            key("Control_L", "l")
            time.sleep(.18)
        key("Control_L", "a")
        time.sleep(.12)
        for char in str(filename):
            key({"/": "slash", ".": "period"}.get(char, char))
            time.sleep(.012)
        time.sleep(.3)
        expect(result, "Return", timeout=60)
        ui.wait(lambda ws: chooser not in ws and not ui.save_dialogs(ws, title), "Dialog remained open")

    if mode == "pins":
        from verify_pins import edit_pins
        edit_pins(ui, key, expect, path)
        return
    if mode == "motion":
        from verify_motion import track
        track(ui, key, expect, path)
        return
    if mode == "paths":
        from verify_paths import edit_paths
        edit_paths(ui, key, expect, path)
        return
    if mode == "matte":
        from verify_matte import matte
        matte(ui, key, expect, path)
        return
    if mode == "refine":
        from verify_refine import refine
        refine(ui, key, expect, choose, path)
        return
    if mode == "tempo":
        from verify_tempo import tempo
        tempo(ui, key, expect, choose, path)
        return
    if mode == "finish":
        from verify_finishing import finish
        finish(ui, key, expect, path)
        return
    if mode == "finish-export":
        choose(["e"], b"Export MP4", path.with_name("master.mp4"), r"Exported /out/master\.mp4")
        return

    after = path.with_name("after.kinewright")

    def drafts():
        return list(Path("/out/state").rglob("*.recovery"))

    def expect_peaks(count):
        marker = f"Timeline clips with peaks={count}"
        ui.wait(lambda ws: marker in log.read_text().rsplit("Opened ", 1)[-1].splitlines(), marker)

    if mode == "recover":
        assert len(drafts()) == 2
        damaged = next(f for f in drafts() if f.name == "damaged.recovery")
        damaged_bytes = damaged.read_bytes()
        expect("Recovery failed: .*", "Return")
        expect("Opened after .*155 frames, 4 tracks, 6 clips.*", "Return")
        expect_peaks(3)
        assert path.read_bytes() != after.read_bytes()
        expect(f"Saved {re.escape(str(after))}", "Control_L", "s")
        assert drafts() == [damaged] and damaged.read_bytes() == damaged_bytes
        return

    def mark(source, first, last):
        expect(f"Source {source}", "Return")
        expect(f"Seek {first}", "Home", steps=first)
        expect(f"Seek {last}", "i", steps=last - first)
        key("o")

    def placed(count, duration, *keys):
        expect(f"Edited clips={count} selected=[0-9]+ duration={duration} dirty=true", *keys)

    mark(1, 10, 54)
    placed(2, 45, "a")
    expect("Seek 44", "space")
    mark(1, 65, 99)
    placed(4, 80, "period")
    placed(2, 45, "Control_L", "z")
    key("Right")
    key("Down")
    expect("Source 1", "Return")
    placed(4, 80, "period")
    expect("Seek 45", "Home", steps=45)
    key("bracketright")
    mark(2, 5, 79)
    placed(6, 155, "comma")
    placed(4, 80, "Control_L", "z")
    placed(6, 155, "Control_L", "y")

    if mode == "projects":
        choose(["s"], b"Save project", path, f"Saved {re.escape(str(path))}")
        check(path)
        expect("Opened Untitled .*", "Control_L", "n")
        moved = path.with_name("moved.mp4")
        path.with_name("B.mp4").rename(moved)
        choose(["o"], b"Open project", path, "Opened rough .*")
        expect_peaks(2)
        choose(["r"], b"Relink media", moved, "Relinked asset [0-9]+")
        expect_peaks(3)
        expect(f"Saved {re.escape(str(path))}", "Control_L", "s")
        before = path.read_bytes()
        assert json.loads(before)["media_pool"][1]["path"] == str(moved)
        key("Control_L", "a")
        placed(6, 156, "Alt_L", "Right")
        choose(["Shift_L", "s"], b"Save project", after, f"Saved {re.escape(str(after))}")
        assert path.read_bytes() == before
        edited = json.loads(after.read_bytes())
        assert sorted(c["timeline_start"] for t in edited["tracks"] for c in t["clips"]) == [1, 1, 46, 46, 121, 121]
        placed(6, 155, "Control_L", "z")
        ui.wait(lambda ws: any(f.read_bytes().endswith(before) for f in drafts()), "Undo was not autosaved")
        good, = drafts()
        damaged = good.with_name("damaged.recovery")
        damaged.write_bytes(good.read_bytes()[:-20])
        newer = good.stat().st_mtime_ns + 1_000_000_000
        os.utime(damaged, ns=(newer, newer))
        return

    expect("Source 2", "Return")
    choose(["e"], b"Export MP4", path.with_name("master.mp4"), r"Exported /out/master\.mp4")
    choose(["s"], b"Save project", path, f"Saved {re.escape(str(path))}")


if __name__ == "__main__":
    if (os.getenv("DISPLAY") != ":186" or os.getenv("WAYLAND_DISPLAY")
            or os.getenv("HOME") != "/tmp/home" or os.getenv("XDG_RUNTIME_DIR") != "/tmp/runtime"
            or not os.getenv("DBUS_SESSION_BUS_ADDRESS", "").startswith("unix:")
            or Path("/dev/dri").exists() or Path("/dev/snd").exists()
            or not Path("/tmp/display").is_file() or Path("/tmp/display").read_text().strip() != "186"):
        raise SystemExit("Use record --verify-rough-cut")
    project = Path("/out/rough.kinewright")
    if sys.argv[1:] in (["prepare"], ["prepare-tempo"], ["prepare-refine"]):
        prepare(project.parent, sys.argv[1])
    elif sys.argv[1:] == ["check"]:
        check(project)
    elif sys.argv[1:] == ["prepare-pins"]:
        from verify_pins import prepare
        prepare(project)
    elif sys.argv[1:] == ["pins-check"]:
        from verify_pins import check_movie
        check_movie(project.with_name("master.mp4"))
    elif sys.argv[1:] == ["prepare-motion"]:
        from verify_motion import moving_plane
        from verify_paths import prepare
        prepare(project, moving_plane)
    elif sys.argv[1:] == ["motion-check"]:
        from verify_motion import check_movie
        check_movie(project.with_name("master.mp4"))
    elif sys.argv[1:] == ["prepare-paths"]:
        from verify_paths import prepare
        prepare(project)
    elif sys.argv[1:] == ["paths-check"]:
        from verify_paths import check_movie
        check_movie(project.with_name("master.mp4"))
    elif sys.argv[1:] == ["prepare-matte"]:
        from verify_matte import prepare
        prepare(project)
    elif sys.argv[1:] == ["matte-check"]:
        from verify_matte import check_movie
        check_movie(project.with_name("master.mp4"))
    elif sys.argv[1:] == ["refine-check"]:
        from verify_refine import check_export
        check_export(project.parent)
    elif sys.argv[1:] == ["tempo-check"]:
        from verify_tempo import check_export
        check_export(project.parent)
    elif sys.argv[1:] == ["finish-check"]:
        from verify_finishing import check_movie
        check_movie(project.with_name("master.mp4"))
    elif sys.argv[1:] in (["pins"], ["motion"], ["paths"], ["matte"], ["refine"], ["tempo"], ["finish"], ["finish-export"], ["edit"], ["projects"], ["recover"], ["close"]):
        ui = Display()
        try:
            if sys.argv[1] != "close":
                edit(ui, project, sys.argv[1])
            else:
                ui.wait(ui.close_editor, "Expected one editor on the private display")
        finally:
            ui.disconnect()
    else:
        raise SystemExit("Use record --verify-rough-cut")
