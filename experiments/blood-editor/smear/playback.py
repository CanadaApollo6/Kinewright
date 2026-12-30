#!/usr/bin/env python3
"""Compare Smear and FFmpeg during native Blood playback on the private display."""

import argparse
import csv
from itertools import pairwise
import json
from math import ceil
import os
from pathlib import Path
import re
from statistics import median
import subprocess
import tempfile

EDITOR = Path(__file__).resolve().parents[1]
TARGET = EDITOR.parents[1] / "target"
PROJECT = TARGET / "title-shots/moving/captioned.kinewright"
DECODERS = ("ffmpeg", "smear")
WINDOW = 12
SECOND = 1_000_000
SUBMISSION = re.compile(
    r"^Submitted (\d+) clock=(\d+) epoch=\d+ size=\d+x\d+ slot=Some\(\d+\) "
    r"readbacks=0 uploads=0 elapsed_us=(\d+)$", re.M
)


def p95(values):
    return sorted(values)[ceil(0.95 * len(values)) - 1]


def metrics(log, decoder, seconds, check_cut, final=None, gap_at=None):
    if re.search(
        r"^(Playback error:|Cannot open project:|Audio output stream failed|Smear:|Smear I/O:|thread .*panicked)",
        log, re.M,
    ):
        raise ValueError("playback error")
    seeks = list(re.finditer(r"^Seek (.+)$", log, re.M))
    if [seek[1] for seek in seeks] != ([] if final is None else [str(final)]):
        raise ValueError("unexpected seek or missing end-of-cut seek")
    if re.findall(r"^Decoder (.+)$", log, re.M) != [decoder]:
        raise ValueError("unexpected decoder")
    streams = len(re.findall(r"^Smear stream ", log, re.M))
    decoded = len(re.findall(r"^Smear frame ", log, re.M))
    if decoder == "smear" and not (streams and decoded):
        raise ValueError("missing Smear stream or decoded frame")
    if decoder == "ffmpeg" and (streams or decoded):
        raise ValueError("unexpected Smear activity")
    plays = re.findall(r"^Play (.+)$", log, re.M)
    if len(plays) != 1 or not (play := re.fullmatch(r"0 elapsed_us=(\d+)", plays[0])):
        raise ValueError("expected one timed Play from frame zero")
    start = int(play[1])
    end = start + round(seconds * SECOND)
    parked_index = len(SUBMISSION.findall(log, 0, seeks[0].start())) if seeks else None
    rows = [tuple(map(int, row)) for row in SUBMISSION.findall(log)]
    summary = f"Submitted {len(rows)} frames, readbacks=0 uploads=0"
    if summary not in log.splitlines() or len(re.findall(r"^Submitted ", log, re.M)) != len(rows) + 1:
        raise ValueError("incomplete trace or full-frame copy")
    for i, ((frame, clock, stamp), (f, c, t)) in enumerate(pairwise(rows), 1):
        parked_at_end = i == parked_index and stamp >= end and f == c == final and clock == final + 1
        if f < frame or (c < clock and not parked_at_end) or t < stamp:
            raise ValueError("timeline or clock went backwards")

    if final is not None and (not rows or rows[-1][0] != final):
        raise ValueError("missing final picture")
    window = [(f, c, t) for f, c, t in rows if start <= t < end]
    if len(window) < 2 or rows[-1][2] < end:
        raise ValueError("playback ended early")
    progress = {}
    for frame, _, stamp in window:
        progress.setdefault(frame, stamp)
    progress.pop(0, None)
    if len(progress) < 2:
        raise ValueError("too few new pictures to measure playback")
    if check_cut and not (window[0][0] < 151 <= window[-1][0]):
        raise ValueError("playback did not cross the cut at frame 151")
    if check_cut and decoder == "smear":
        timed = log.split(f"Play {plays[0]}\n", 1)[1].split(f"elapsed_us={window[-1][2]}\n", 1)[0]
        if not re.search(r"^Smear frame ", timed, re.M):
            raise ValueError("no Smear keyframe response during the timed cut")
    frames = list(progress)
    gaps = [(progress[b] - progress[a]) / 1000 for a, b in pairwise(frames)]
    longest = gaps.index(max(gaps))
    stats = {
        "submissions": len(window), "unique": len(frames), "unique_fps": len(frames) / seconds,
        "max_gap_ms": gaps[longest], "end_gap_ms": (end - progress[frames[-1]]) / 1000,
        "p95_gap_ms": p95(gaps), "p95_lag_frames": p95([c - f for f, c, _ in window]),
        "first_new_ms": (progress[frames[0]] - start) / 1000, "last_frame": window[-1][0],
        "trace_smear_streams": streams, "trace_smear_key_frames": decoded,
        "before_gap": frames[longest], "after_gap": frames[longest + 1],
    }
    if gap_at is not None:
        for (a, b), gap in zip(pairwise(frames), gaps, strict=True):
            if a < gap_at <= b:
                stats["target_gap_ms"] = gap
                break
        else:
            raise ValueError(f"no timed submissions spanning frame {gap_at}")
    return stats


def reader_activity(log):
    reports = re.findall(r"^Preview reader_seeks=(\d+) sync_fallback_frames=(\d+)$", log, re.M)
    if len(reports) != 1 or int(reports[0][1]):
        raise ValueError("synchronous FFmpeg fallback or missing playback counters")
    return int(reports[0][0])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("project", type=Path, nargs="?", default=PROJECT)
    parser.add_argument("--pairs", type=int, default=5)
    parser.add_argument("--release", action="store_true", help="use the release build of the editor")
    parser.add_argument("--gap-at", type=int, metavar="FRAME", help="measure the submission gap spanning this frame")
    parser.add_argument("--full", action="store_true", help="play to the final frame of a standalone cut")
    args = parser.parse_args()
    if args.pairs < 1:
        parser.error("at least one pair is required")
    if args.gap_at is not None and args.gap_at < 1:
        parser.error("the target frame must be positive")
    project = args.project.resolve(strict=True)
    record = [EDITOR / "record"]
    if args.release:
        record.append("--release")
    seconds_to_time, final = WINDOW, None
    if args.full:
        document = json.loads(project.read_text())
        fps = document["fps"]
        final = document["duration"] - 1
        seconds_to_time = (final + 1) * fps["denominator"] / fps["numerator"]
        if seconds_to_time <= 5:
            parser.error("use a project longer than the five-second warm-up launch")
    out = Path(tempfile.mkdtemp(prefix="playback.", dir=TARGET / "blood-editor"))
    print(out / "runs.csv", flush=True)
    results = {decoder: [] for decoder in DECODERS}
    writer = None
    with (out / "runs.csv").open("w", newline="") as file:
        for pair in range(args.pairs + 1):
            seconds = seconds_to_time if pair else 3
            capture = ceil(seconds) + 1 if pair and args.full else seconds + 2
            for decoder in DECODERS if pair % 2 else reversed(DECODERS):
                log = Path(subprocess.check_output(
                    [*record, "--measure", str(capture), project],
                    env={**os.environ, "KINEWRIGHT_DECODER": decoder}, text=True,
                ).strip())
                try:
                    trace = log.read_text()
                    stats = metrics(
                        trace, decoder, seconds, pair > 0 and project == PROJECT, final if pair else None,
                        args.gap_at if pair else None,
                    )
                    if args.gap_at is not None:
                        stats["target_frame"] = args.gap_at
                        stats.setdefault("target_gap_ms", None)
                    stats["trace_reader_seeks"] = reader_activity(trace)
                except ValueError as error:
                    raise SystemExit(f"{log}: {error}") from error
                row = {"pair": pair or "warmup", "decoder": decoder, "seconds": seconds,
                       "profile": "release" if args.release else "dev", **stats, "log": log}
                if writer is None:
                    writer = csv.DictWriter(file, fieldnames=row, lineterminator="\n")
                    writer.writeheader()
                writer.writerow(row)
                file.flush()
                if pair:
                    results[decoder].append(stats)
                print(row["pair"], decoder, f"{stats['unique_fps']:.2f} unique fps", flush=True)

    print("metric                 median       min       max")
    keys = ["unique_fps", "p95_gap_ms", "max_gap_ms", "p95_lag_frames", "first_new_ms"]
    if args.gap_at is not None:
        keys.append("target_gap_ms")
    for decoder, runs in results.items():
        print(decoder)
        for key in keys:
            values = [run[key] for run in runs]
            print(f"  {key:<18} {median(values):9.2f} {min(values):9.2f} {max(values):9.2f}")


if __name__ == "__main__":
    main()
