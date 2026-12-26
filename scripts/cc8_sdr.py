#!/usr/bin/env python3
"""Capture once on the SDR control, or render and compare a later build."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
WORK = ROOT / "target/w3"
BASE = "d33cf274a6d8eb4a6fd03bcccddcba3968cbeaef"
# BASE plus the test-only renderer and project fixtures.
CONTROL = "8b06add827d0f2c6e751e0f742676063bda4c057"
TESTGEN = Path(os.environ.get(
    "KINEWRIGHT_FFMPEG_TESTGEN_DIR", ROOT / "third_party/ffmpeg-testgen"
)) / "bin"


def output(*command):
    return subprocess.check_output(command, cwd=ROOT, text=True).strip()


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def checkout():
    return (output("git", "rev-parse", "HEAD"),
            output("git", "status", "--porcelain", "--untracked-files=normal"))


def require_control(revision, changes):
    # The comparison script and its guide can evolve independently of the
    # source, build inputs and Rust fixtures used to make the reference.
    message = f"Expected a clean SDR control with the build inputs of {CONTROL}."
    if changes != "" or not isinstance(revision, str) or not re.fullmatch("[0-9a-f]{40}", revision):
        raise SystemExit(message)
    inputs = [".cargo", "Cargo.toml", "Cargo.lock", "crates",
              "scripts/build-ffmpeg.py", "scripts/ffmpeg-profile.json"]
    diff = subprocess.run(
        ["git", "diff", "--quiet", "--no-ext-diff", CONTROL, revision, "--", *inputs],
        cwd=ROOT, stderr=subprocess.DEVNULL,
    )
    if diff.returncode:
        raise SystemExit(message)


def environment():
    libs = Path(os.environ["FFMPEG_DIR"]) / "lib"
    dependencies = [
        ROOT / "Cargo.lock",
        ROOT / "crates/kinewright-app/assets/fonts/Inter-Variable.ttf",
        TESTGEN / "ffmpeg-testgen",
        TESTGEN / "ffprobe-testgen",
        *libs.glob("lib*.so"),
    ]
    for line in output("ldd", libs / "libavcodec.so").splitlines():
        if line.strip().startswith("libx264.so"):
            dependencies.append(Path(line.split("=>")[1].split(" (")[0].strip()))
    cpu = Path("/proc/cpuinfo").read_text().split("\n\n")[0]
    return {
        "cpu": {
            key.strip(): value.strip()
            for key, value in (line.split(":", 1) for line in cpu.splitlines())
            if key.strip() in {"model name", "stepping", "microcode", "flags"}
        },
        "os": platform.platform(),
        "rustc": output("rustc", "-vV"),
        "cargo": output("cargo", "--version"),
        "sha256": {path.resolve().name: sha(path) for path in dependencies},
    }


def render(run, adapter):
    host = output("rustc", "-vV").split("host: ")[1].splitlines()[0]
    # Limit only the test processes. The production 8-bit encoder sizes its
    # worker pool from available_parallelism(), which affects rate control.
    env = os.environ.copy()
    runner = f"CARGO_TARGET_{host.upper().replace('-', '_')}_RUNNER"
    env[runner] = f"taskset -c {min(os.sched_getaffinity(0))}"
    env.update(KINEWRIGHT_CC8_OUTPUT=str(run / "files"), KINEWRIGHT_CC8_ADAPTER=adapter,
               WGPU_BACKEND="vulkan", TMPDIR=str(run))
    for name in ("DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET"):
        env.pop(name, None)
    for package, test in [
        ("kinewright-media", ["--lib", "cc8_sdr::render_sdr"]),
        ("kinewright-project", ["--test", "cc8_sdr_projects", "save_sdr"]),
    ]:
        command = ["cargo", "test", "--locked", "-p", package, *test, "--",
                   "--exact", "--ignored", "--test-threads=1"]
        with (run / f"{package}.log").open("x") as log:
            result = subprocess.run(command, env=env, cwd=ROOT, stdout=log, stderr=subprocess.STDOUT)
        if result.returncode:
            raise SystemExit(f"{package} failed. See {log.name}")


def inspect_exports(files):
    streams = {}
    for bits, fmt in [(8, "yuv420p"), (10, "yuv420p10le")]:
        for mode in ("off", "on"):
            name = f"h264-{bits}-{mode}.mp4"
            probe = output(
                TESTGEN / "ffprobe-testgen", "-v", "error", "-count_frames",
                "-show_entries", "stream=codec_name,pix_fmt,nb_read_frames,color_space,"
                "color_primaries,color_transfer,color_range,channels,sample_rate",
                "-of", "json", files / name,
            )
            video, audio = streams[name] = json.loads(probe)["streams"]
            expected = dict(codec_name="h264", pix_fmt=fmt, nb_read_frames="25",
                            color_space="bt709", color_primaries="bt709",
                            color_transfer="bt709", color_range="tv")
            if (video != expected or audio["codec_name"] != "aac" or audio["sample_rate"] != "48000"
                    or audio["channels"] != 2 or int(audio["nb_read_frames"]) == 0):
                raise SystemExit(f"Unexpected delivery streams for {name}: {probe}")
    return streams


def compare(baseline, run, reference, candidate):
    if reference["environment"] != candidate["environment"]:
        raise SystemExit("Different environment. See both manifests.")
    expected, actual = reference["sha256"], candidate["sha256"]
    missing = expected.keys() ^ actual.keys()
    if missing:
        raise SystemExit(f"File set changed: {sorted(missing)}")
    for name in sorted(expected):
        source = baseline / "files" / name
        if not source.is_file():
            raise SystemExit(f"Missing baseline file: {source}")
        a = source.read_bytes()
        b = (run / "files" / name).read_bytes()
        if a != b:
            offset = next((i for i, (x, y) in enumerate(zip(a, b)) if x != y), min(len(a), len(b)))
            raise SystemExit(f"{name} differs at byte {offset} ({len(a)} vs {len(b)} bytes)")
        if expected[name] != actual[name]:
            raise SystemExit(f"Baseline digest disagrees with {name}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("capture", "compare"))
    parser.add_argument("baseline", type=Path)
    parser.add_argument("--adapter", choices=("lavapipe", "hardware"), default="lavapipe")
    args = parser.parse_args()
    baseline = args.baseline.resolve()
    WORK.mkdir(parents=True, exist_ok=True)
    revision, changes = checkout()
    if args.action == "capture":
        require_control(revision, changes)
        if baseline.parent != WORK.resolve() or baseline.exists():
            raise SystemExit("Capture needs a new directory directly under target/w3.")
        run = baseline
        run.mkdir()
    else:
        if not (baseline / "manifest.json").is_file():
            raise SystemExit(f"No complete baseline at {baseline}")
        reference = json.loads((baseline / "manifest.json").read_text())
        if reference.get("action") != "capture" or reference.get("base") != BASE:
            raise SystemExit("Expected a CC8 S0 capture.")
        require_control(reference.get("revision"), reference.get("changes"))
        run = Path(tempfile.mkdtemp(prefix="compare-", dir=WORK))
    print(f"CC8 {args.action} outputs and logs: {run}", flush=True)
    manifest = dict(action=args.action, base=BASE, revision=revision, changes=changes,
                    environment=environment())
    render(run, args.adapter)
    files = run / "files"
    manifest["environment"]["adapter"] = json.loads((files / "adapter.json").read_text())
    manifest["cases"] = json.loads((files / "cases.json").read_text())
    manifest["exports"] = inspect_exports(files)
    encoder = re.search(rb"x264 - core [^\0]+? - H\.264", (files / "h264-8-off.mp4").read_bytes())
    manifest["encoder"] = {
        "profile": "SourceMaster", "threads": 1, "audio": "aac",
        "video": encoder.group().decode() if encoder else "libx264",
    }
    manifest["sha256"] = {str(p.relative_to(files)): sha(p) for p in files.rglob("*") if p.is_file()}
    if not manifest["cases"]:
        raise SystemExit("No SDR cases rendered.")
    for case in manifest["cases"]:
        if not (files / f"{case['project']:02}.kinewright").is_file():
            raise SystemExit("Missing project output.")
    if args.action == "capture" and checkout() != (revision, changes):
        raise SystemExit("The SDR control changed during capture.")
    (run / "manifest.json").write_text(json.dumps(manifest, sort_keys=True, indent=2) + "\n")
    if args.action == "compare":
        compare(baseline, run, reference, manifest)
        print(f"Identical: {len(manifest['sha256'])} files")
    else:
        print(f"Captured {len(manifest['sha256'])} files")


if __name__ == "__main__":
    main()
