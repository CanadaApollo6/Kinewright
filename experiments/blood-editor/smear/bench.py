#!/usr/bin/env python3
"""Compare complete Smear and FFmpeg CLI jobs on one H.264 MP4."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import resource
import signal
import statistics
import subprocess
import tempfile
import time

TOOLS = ("smear", "ffmpeg")
FFMPEG = ["ffmpeg", "-nostdin", "-y", "-v", "error"]
RAW = ["-pix_fmt", "yuv420p", "-threads:v", "1", "-f", "rawvideo"]


def output(*args):
    return subprocess.check_output(args, text=True, timeout=30).strip()


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def cpu_limit():
    root = Path("/sys/fs/cgroup")
    for line in Path("/proc/self/cgroup").read_text().splitlines():
        if line.startswith("0::"):
            folder = root / line[3:].lstrip("/")
            while folder.is_relative_to(root):
                limit = folder / "cpu.max"
                if limit.is_file() and not limit.read_text().startswith("max "):
                    return limit.read_text().strip()
                folder = folder.parent
    return None


def commands(args, threads, dest, thumbs):
    count = str(threads or 0)
    flag = ["--threads", count] if threads else []
    decode = ["-hwaccel", "none", "-threads", count]
    if not thumbs:
        return {
            "smear": [args.out / "bin/bbh264", "decode", args.clip, *flag, "-o", dest],
            "ffmpeg": [*FFMPEG, *decode, "-i", args.clip, "-map", "0:v:0",
                       "-filter_threads", "1", "-fps_mode", "passthrough", *RAW, dest],
        }

    ff = [*FFMPEG, "-filter_threads", "1"]
    for stamp in args.times:
        ff += [*decode, "-ss", stamp, "-i", args.clip]
    for i in range(len(args.times)):
        ff += ["-map", f"{i}:v:0", "-frames:v", "1", *RAW, dest / f"{i+1:03d}.yuv"]
    return {
        "smear": [args.out / "bin/bbthumbs", args.clip, "--at", ",".join(args.times),
                  "--exact", "--plain", "--width", "0", *flag, "-o", dest / "%03d.yuv"],
        "ffmpeg": ff,
    }


def timeout(*_):
    raise TimeoutError("decoder timed out")


def execute(tool, command, diagnostic, verify_stream):
    env = {"PATH": "", "LANG": "C.UTF-8"} if tool == "smear" else None
    stdout = subprocess.PIPE if verify_stream else subprocess.DEVNULL
    sha = hashlib.sha256()
    size = 0
    peak = 0
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    start = time.perf_counter()
    with subprocess.Popen(command, stdout=stdout, env=env, stdin=subprocess.DEVNULL) as child:
        signal.alarm(180)
        try:
            if diagnostic:
                while child.poll() is None:
                    try:
                        threads = os.listdir(f"/proc/{child.pid}/task")
                    except (FileNotFoundError, ProcessLookupError):
                        break
                    peak = max(peak, len(threads))
                    time.sleep(0.001)
            if verify_stream:
                while chunk := child.stdout.read(1024 * 1024):
                    size += len(chunk)
                    sha.update(chunk)
            if child.wait():
                raise subprocess.CalledProcessError(child.returncode, command)
        finally:
            signal.alarm(0)
            if child.returncode is None:
                child.kill()
                child.wait()
    wall = time.perf_counter() - start
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    cpu = after.ru_utime + after.ru_stime - usage.ru_utime - usage.ru_stime
    return {"wall": wall, "cpu": cpu}, (size, sha.hexdigest()), peak


def measure(args, budget, thumbs, stream, reference):
    label = ("thumbs" if thumbs else "decode") + f"_{budget or 'default'}"
    pixels = int(stream["width"]) * int(stream["height"]) * 3 // 2
    frames = int(stream["nb_frames"])
    cpus = args.cpus[:budget] if budget else args.available
    os.sched_setaffinity(0, cpus)
    print(label, "CPUs", cpus, flush=True)
    case = {"cpus": cpus, "load": os.getloadavg(), "runs": [], "peak_threads": {}}

    def invoke(tool, diagnostic=False, verify=False):
        with tempfile.TemporaryDirectory(dir=args.out) as scratch:
            dest = Path(scratch) if thumbs else ("-" if verify else "/dev/null")
            cmd = commands(args, budget, dest, thumbs)[tool]
            run, result, peak = execute(tool, cmd, diagnostic, verify and not thumbs)
            if diagnostic:
                case["peak_threads"][tool] = peak
            if thumbs:
                files = sorted(dest.glob("*.yuv"))
                if len(files) != len(args.times) or any(p.stat().st_size != pixels for p in files):
                    raise ValueError(f"{tool} returned incomplete thumbnails")
                result = [digest(p) for p in files]
            elif verify and result[0] != frames * pixels:
                raise ValueError(f"{tool} returned an incomplete video")
            if thumbs or verify:
                if result != reference.setdefault("thumbs" if thumbs else "video", result):
                    raise ValueError(f"{tool} returned different pixels in {label}")
            if not diagnostic and not verify:
                case["runs"].append({"tool": tool, **run})

    for tool in reversed(TOOLS):
        if not thumbs:
            invoke(tool, verify=True)
        invoke(tool, diagnostic=True)
    for i in range(args.runs):
        for tool in (TOOLS if i % 2 == 0 else reversed(TOOLS)):
            invoke(tool)
    for tool in TOOLS:
        times = [r["wall"] for r in case["runs"] if r["tool"] == tool]
        wall = statistics.median(times)
        rate = f"{wall * 1000:.2f} ms/batch" if thumbs else f"{frames / wall:.1f} fps"
        print(f"  {tool:<7} {rate}    {min(times):.4f}..{max(times):.4f} s", flush=True)
    return label, case


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--out", type=Path, required=True)
    p.add_argument("--clip", type=Path, required=True)
    p.add_argument("--runs", type=int, default=7)
    p.add_argument("--cpus", help="Ordered CPU IDs to use for the 1, 4 and 8 CPU tests")
    p.add_argument("--times", default="0,0.04,1.76,10.4,60.6,112.2")
    p.add_argument("--no-thumbs", action="store_true")
    args = p.parse_args()
    args.clip = args.clip.resolve(strict=True)
    args.out = args.out.resolve(strict=True)
    args.available = sorted(os.sched_getaffinity(0))
    args.cpus = [int(x) for x in args.cpus.split(",")] if args.cpus else args.available
    if len(set(args.cpus)) != len(args.cpus) or not set(args.cpus) <= set(args.available):
        p.error("Specify unique available CPU IDs")
    args.times = args.times.split(",")
    if args.runs < 1:
        p.error("At least one timed pair is required")
    if (args.out / "results.json").exists():
        p.error("Use a fresh output directory")
    binaries = ["bbh264"] if args.no_thumbs else ["bbh264", "bbthumbs"]
    probe = json.loads(output("ffprobe", "-v", "error", "-select_streams", "v:0",
                              "-show_streams", "-of", "json", args.clip))
    stream = next(iter(probe["streams"]), {})
    if (stream.get("codec_name") != "h264" or stream.get("pix_fmt") != "yuv420p"
            or int(stream.get("nb_frames", 0)) < 1
            or any(not stream.get(k) or stream[k] % 2 for k in ("width", "height"))):
        p.error("Use an even-sized H.264 yuv420p MP4 with a frame count")
    signal.signal(signal.SIGALRM, timeout)
    results = {
        "stream": stream, "sha256": digest(args.clip), "times": args.times,
        "ffmpeg": output("ffmpeg", "-version").splitlines()[0],
        "binaries": {b: digest(args.out / "bin" / b) for b in binaries},
        "cpu_max": cpu_limit(), "available": args.available,
        "model": next((line.split(":", 1)[1].strip() for line in
                       Path("/proc/cpuinfo").read_text().splitlines() if "model name" in line), ""),
        "verification": {}, "cases": {},
    }
    for n in (1, 4, 8, None):
        if n and n > len(args.cpus):
            continue
        for thumbs in (False, True):
            if thumbs and (args.no_thumbs or n not in (1, 4)):
                continue
            label, result = measure(args, n, thumbs, stream, results["verification"])
            results["cases"][label] = result
            (args.out / "results.json").write_text(json.dumps(results, indent=2) + "\n")


if __name__ == "__main__":
    main()
