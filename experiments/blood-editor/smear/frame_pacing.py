"""Score uninterrupted Blood editor traces without launching a display."""

import argparse
import csv
from itertools import pairwise
import json
from math import ceil
from pathlib import Path
import re
from statistics import mean, median
import sys

from playback import SECOND, SUBMISSION, metrics, p95, reader_activity


def score(log, project, seconds):
    frames = project["duration"]
    rate = project["fps"]
    numerator, denominator = rate["numerator"], rate["denominator"]
    period = SECOND * denominator / numerator
    if not re.search(rf"^Opened .+ \({frames} frames,", log, re.M):
        raise ValueError("timeline length does not match project")
    detected = re.search(r"^Decoder (ffmpeg|smear)$", log, re.M)
    if not detected:
        raise ValueError("missing decoder")
    decoder = detected[1]
    if seconds is None:
        final = frames - 1
        seconds = frames * denominator / numerator
        expected = final
    else:
        if seconds <= 1 or seconds * numerator >= frames * denominator:
            raise ValueError("use a window longer than one second and shorter than the cut")
        final = None
        expected = ceil(seconds * numerator / denominator) - 1
    result = metrics(log, decoder, seconds, False, final)
    start = int(re.search(r"^Play 0 elapsed_us=(\d+)$", log, re.M)[1])
    end = start + round(seconds * SECOND)
    sizes = set()
    pictures = {}
    after_window = set()
    for match in SUBMISSION.finditer(log):
        frame, clock, stamp = map(int, match.groups())
        sizes.add(match[0].split(" size=")[1].split()[0])
        if frame and start <= stamp < end:
            pictures.setdefault(frame, (stamp - start, clock))
        elif stamp >= end and 0 < frame <= expected and frame not in pictures:
            after_window.add(frame)
    if len(sizes) != 1 or max(pictures) > expected:
        raise ValueError("unexpected size change or position outside the window")
    steady = [f for f in pictures if f * denominator >= numerator]
    if len(steady) < 2:
        raise ValueError("too few pictures after the first second")
    gaps = [pictures[b][0] - pictures[a][0] for a, b in pairwise(steady)]
    longest = gaps.index(max(gaps))
    offsets = [pictures[f][0] - f * period for f in steady]
    return {
        "decoder": decoder, "size": sizes.pop(), "seconds": seconds,
        "new": len(pictures), "after_window": len(after_window),
        "missing": expected - len(pictures) - len(after_window),
        "first_ms": result["first_new_ms"], "intervals": len(gaps),
        "error_ms": round(mean(abs(g - period) for g in gaps) / 1000, 3),
        "p95_ms": p95(gaps) / 1000, "max_ms": gaps[longest] / 1000,
        "gap_from": steady[longest], "gap_to": steady[longest + 1],
        "over60": sum(g > 60_000 for g in gaps),
        "median_offset_ms": round(median(offsets) / 1000, 3),
        "audio_ahead": sum(pictures[f][1] > f for f in steady),
        "reader_seeks": reader_activity(log),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("project", type=Path)
    parser.add_argument("logs", type=Path, nargs="+")
    parser.add_argument("--seconds", type=int, help="score a short trial instead of a full cut")
    args = parser.parse_args()
    project = json.loads(args.project.read_text())
    writer = None
    for path in args.logs:
        try:
            row = {"log": path, **score(path.read_text(), project, args.seconds)}
        except ValueError as error:
            parser.error(f"{path}: {error}")
        if writer is None:
            writer = csv.DictWriter(sys.stdout, fieldnames=row, lineterminator="\n")
            writer.writeheader()
        writer.writerow(row)


if __name__ == "__main__":
    main()
