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


def batch_key(tier, label, tests):
    """Name a batch as ci_shards.plan() looks it up."""
    if label == "kinewright_agent" and tests[0].startswith(cs.CONTROL_PREFIX):
        return "kinewright_agent::te14_fix1"
    if label == "kinewright_media" and tests[0].startswith("display::tests::"):
        return "kinewright_media::display"
    if label == "kinewright_app" and tier == "fast":
        return cs.app_part(tests[0])
    return label


def collect(directory, tier, seconds):
    """Add one tier of one downloaded run to seconds[table][key]."""
    plan = cs.load(directory / f"metadata-ubuntu-24.04-{tier}" / "ci-plan.json")
    for index, units in enumerate(plan["shards"]):
        results = directory / f"results-ubuntu-24.04-{tier}-{index}"
        shard = cs.load(results / f"shard-{index}.json")
        if not shard["completed"] or any(run["code"] for run in shard["runs"]):
            raise ValueError(f"{results.name} of {directory.name} did not pass")
        for unit, run in zip(units, shard["runs"], strict=True):
            suite, tests = plan["suites"][unit["suite"]], unit["tests"]
            if set(tests) <= set(suite["ignored"]):
                continue
            if tier == "fast" and suite["label"] == "kinewright_app" and tests != [
                    test for test in suite["tests"] if cs.app_part(test) == cs.app_part(tests[0])]:
                continue  # An older plan cut the App tests elsewhere, or not at all.
            four_threads = tests[0].startswith(cs.FOUR_THREAD_PREFIX)
            if four_threads and unit["isolated"]:
                continue  # An older plan ran it beside three others, which takes four times as long.
            split = unit["isolated"] or four_threads or unit.get("display", False)
            if split and len(tests) == 1:
                seconds["unit"][tier, suite["label"], tests[0]].append(run["seconds"])
            else:
                seconds["batch"][tier, batch_key(tier, suite["label"], tests)].append(run["seconds"])
            log = results / "display-prepare.log"
            if unit.get("display", False) and log.is_file():
                took = re.findall(r"^test result: ok\..*; finished in ([\d.]+)s", log.read_text(encoding="utf-8", errors="replace"), re.M)
                seconds["preparation"][tests[0]].append(float(took[-1]))


def refresh(table, directories):
    """Replace this host's entries in the table with medians over the downloaded runs."""
    seconds = {"unit": defaultdict(list), "batch": defaultdict(list), "preparation": defaultdict(list)}
    for directory in directories:
        for tier in ("fast", "slow"):
            if (directory / f"metadata-ubuntu-24.04-{tier}").is_dir():
                collect(directory, tier, seconds)
    units, batches = {"fast": {}, "slow": {}}, {"fast": {}, "slow": {}}
    for (tier, label, test), values in sorted(seconds["unit"].items()):
        units[tier].setdefault(label, {})[test] = round(median(values), 3)
    for (tier, label), values in sorted(seconds["batch"].items()):
        batches[tier][label] = round(median(values), 3)
    # An empty part would erase good entries, so stop before the table changes.
    if not (batches["fast"] and batches["slow"]):
        raise ValueError("pass at least one run that includes the slow tier")
    if len([key for key in batches["fast"] if key.startswith("kinewright_app::")]) <= len(cs.APP_CUTS):
        raise ValueError("pass at least one run whose plan cut the App tests at APP_CUTS")
    if not any(test.startswith(cs.FOUR_THREAD_PREFIX) for tests in units["slow"].values() for test in tests):
        raise ValueError("pass at least one run whose plan gave the long session tests a whole runner")
    table["unit_seconds"]["linux"], table["batch_seconds"]["linux"] = units, batches
    # A cache hit prepares nothing and leaves no log, so keep the last time a miss took.
    table["preparation_seconds"]["linux"].update(
        {test: round(median(values), 3) for test, values in seconds["preparation"].items()})


def main(runs):
    path = st.ROOT / "ci" / "test-timings.json"
    table = cs.load(path)
    with tempfile.TemporaryDirectory(prefix="kinewright-timings-") as temp:
        directories = [Path(temp) / run for run in runs]
        with ThreadPoolExecutor(max_workers=8) as pool:
            list(pool.map(lambda directory: subprocess.run(
                ["gh", "run", "download", directory.name, "--dir", str(directory),
                 "--pattern", "metadata-*", "--pattern", "results-*"], cwd=st.ROOT, check=True), directories))
        refresh(table, directories)
    table["source_run_ids"] = [int(run) for run in runs]
    path.write_text(json.dumps(table, indent=2, sort_keys=True) + "\n", encoding="utf-8")


if __name__ == "__main__":
    if len(sys.argv) < 2:
        raise SystemExit(__doc__)
    main(sys.argv[1:])
