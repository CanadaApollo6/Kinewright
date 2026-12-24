#!/usr/bin/env python3
"""Refresh this host's entries in ci/test-timings.json from finished CI runs.

    python3 scripts/ci_timings.py RUN_ID...

The planner balances shards with these numbers, so a stale table leaves some runners
idle while others hold the whole run open. Each entry is the median over the given
runs. Pass several recent green runs, most of them with the slow tier; needs `gh`.
"""
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import re
from statistics import median
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
import ci_shards as cs
import slow_tests as st


def batch_key(label, tests):
    """Name a batch as ci_shards.plan() looks it up."""
    if label == "kinewright_agent" and tests[0].startswith(cs.CONTROL_PREFIX):
        return "kinewright_agent::te14_fix1"
    if label == "kinewright_media" and tests[0].startswith("display::tests::"):
        return "kinewright_media::display"
    return label


def collect(directory, tier, seconds):
    """Add one tier of one downloaded run to seconds[table][key]."""
    plan = cs.load(directory / f"metadata-ubuntu-24.04-{tier}" / "ci-plan.json")
    for index, units in enumerate(plan["shards"]):
        results = directory / f"results-ubuntu-24.04-{tier}-{index}"
        for unit, run in zip(units, cs.load(results / f"shard-{index}.json")["runs"], strict=True):
            suite, tests = plan["suites"][unit["suite"]], unit["tests"]
            if set(tests) <= set(suite["ignored"]):
                continue
            four_threads = tests[0].startswith(cs.FOUR_THREAD_PREFIX)
            if four_threads and unit["isolated"]:
                continue  # An older plan ran it beside three others, which takes four times as long.
            split = unit["isolated"] or four_threads or unit.get("display", False)
            if split and len(tests) == 1:
                seconds["unit"][tier, suite["label"], tests[0]].append(run["seconds"])
            else:
                seconds["batch"][tier, batch_key(suite["label"], tests)].append(run["seconds"])
            # A cache hit prepares nothing and leaves no log. Plan for the miss.
            log = results / "display-prepare.log"
            if unit.get("display", False) and log.is_file():
                took = re.search(r"finished in ([\d.]+)s", log.read_text(encoding="utf-8", errors="replace"))
                seconds["preparation"][tests[0]].append(float(took[1]))


def main(runs):
    seconds = {"unit": defaultdict(list), "batch": defaultdict(list), "preparation": defaultdict(list)}
    with tempfile.TemporaryDirectory(prefix="kinewright-timings-") as temp:
        with ThreadPoolExecutor(max_workers=8) as pool:
            list(pool.map(lambda run: subprocess.run(
                ["gh", "run", "download", run, "--dir", str(Path(temp) / run),
                 "--pattern", "metadata-*", "--pattern", "results-*"], cwd=st.ROOT, check=True), runs))
        for run in runs:
            for tier in ("fast", "slow"):
                if (Path(temp) / run / f"metadata-ubuntu-24.04-{tier}").is_dir():
                    collect(Path(temp) / run, tier, seconds)
    path = st.ROOT / "ci" / "test-timings.json"
    table = cs.load(path)
    units, batches = {"fast": {}, "slow": {}}, {"fast": {}, "slow": {}}
    for (tier, label, test), values in sorted(seconds["unit"].items()):
        units[tier].setdefault(label, {})[test] = round(median(values), 3)
    for (tier, label), values in sorted(seconds["batch"].items()):
        batches[tier][label] = round(median(values), 3)
    table["unit_seconds"]["linux"], table["batch_seconds"]["linux"] = units, batches
    table["preparation_seconds"] = {"linux": {test: round(median(values), 3)
                                              for test, values in sorted(seconds["preparation"].items())}}
    table["source_run_ids"] = [int(run) for run in runs]
    path.write_text(json.dumps(table, indent=2, sort_keys=True) + "\n", encoding="utf-8")


if __name__ == "__main__":
    if len(sys.argv) < 2:
        raise SystemExit(__doc__)
    main(sys.argv[1:])
