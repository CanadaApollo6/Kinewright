#!/usr/bin/env python3
"""Build a deterministic libtest partition from nextest's compiled inventory.

Nextest archives avoid compilation on test runners. Run libtest batches directly
because mcp_server has crashed with per-test filtering and the app has order-sensitive
fixtures. The app's fast tests run as a few batches, each a contiguous slice of that
order. Media and agent library tests, plus slow Project tests, get separate processes,
at most four per runner. A test that starts four threads runs alone.
All result logs retain the existing slow_tests.py ignored-reason proof.
"""
from __future__ import annotations

import argparse
from bisect import bisect
from concurrent.futures import ThreadPoolExecutor, as_completed
from collections import Counter
import hashlib
from itertools import groupby
import json
import math
import os
from pathlib import Path
import re
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import slow_tests as st
import ci_display_inputs


DISPLAY_PARITY_PREFIX = "display::tests::i5_production_workload_"
COMPILER_PROBE = "writer_host::hooks_tests::tests::s4b_c5_fix2_public_writes_cannot_spend_terminal_reserve"
# Each of these tests starts four threads of its own, enough to fill a runner.
FOUR_THREAD_PREFIX = "operation_history::stored::session_model::long_generated_sessions_"
CONTROL_PREFIX = "writer_host::hooks_tests::tests::te14_fix1_"
# The sorted App tests are cut before each of these names, so related tests stay together
# in libtest's order. Move a cut when a refreshed table shows one part far above the rest.
APP_CUTS = ("ja1_attachment::tests", "retirement", "studio_voice")


def load(path):
    return json.loads(Path(path).read_text(encoding="utf-8"))


def save(path, value):
    Path(path).write_text(json.dumps(value, indent=2) + "\n", encoding="utf-8")


def inventory(listing, tier, os_name=None):
    expected = {(b, p) for b, p, _, scope in st.read_manifest()
                if not scope.endswith("-only") or scope == (os_name or st.host_os()) + "-only"}
    suites = []
    total = sum(len(s["testcases"]) for s in listing["rust-suites"].values())
    if "test-count" in listing and listing["test-count"] != total:
        raise ValueError("compiled listing count differs from its suites")
    for suite in listing["rust-suites"].values():
        if suite.get("status", "listed") != "listed":
            raise ValueError("compiled listing contains an unlisted test binary")
        label = st.binary_label(suite["binary-path"])
        tests = sorted(suite["testcases"])
        if tier == "slow":
            tests = [p for p in tests if (label, p) in expected]
        if tests:
            suites.append({"label": label, "path": suite["binary-path"], "cwd": suite["cwd"],
                           "tests": tests, "ignored": [p for p in tests if suite["testcases"][p]["ignored"]]})
    keys = [(s["label"], p) for s in suites for p in s["tests"]]
    if len(keys) != len(set(keys)) or not keys:
        raise ValueError("empty or ambiguous compiled inventory")
    if tier == "slow" and set(keys) != expected:
        raise ValueError(f"compiled slow inventory differs from manifest: {set(keys) ^ expected}")
    if tier == "slow" and any(s["ignored"] for s in suites):
        raise ValueError("slow feature did not enable every manifest test")
    return suites


def weights(tier="slow"):
    result = {}
    for line in st.MANIFEST.read_text(encoding="utf-8").splitlines():
        match = re.search(r"#\s*(\d+)/(\d+)", line)
        if match:
            b, p, *_ = line.split()
            result[b, p] = int(match.group(1 if st.host_os() == "linux" else 2))
            if p.startswith(FOUR_THREAD_PREFIX):
                result[b, p] /= 4  # The manifest timed four of these tests sharing one runner.
    try:
        measured = load(st.ROOT / "ci" / "test-timings.json")
    except (OSError, ValueError):
        measured = {}
    os_name = st.host_os()
    for binary, tests in measured.get("unit_seconds", {}).get(os_name, {}).get(tier, {}).items():
        result.update({(binary, name): seconds for name, seconds in tests.items()
                       if isinstance(seconds, (int, float)) and math.isfinite(seconds) and seconds >= 0})
    if tier == "fast":
        # A display runner builds its fixture first unless main cached that exact source tree.
        for name, seconds in measured.get("preparation_seconds", {}).get(os_name, {}).items():
            result["kinewright_media", name] = result.get(("kinewright_media", name), 0) + seconds
    batches = measured.get("batch_seconds", {}).get(os_name, {}).get(tier, {})
    return result, {binary: seconds for binary, seconds in batches.items()
                    if isinstance(seconds, (int, float)) and math.isfinite(seconds) and seconds >= 0}


def predicted_seconds(units):
    """Match the runner's exclusive batches followed by four isolated processes."""
    exclusive = sum(u["estimate"] for u in units if not u["isolated"])
    lanes = [0.0] * 4
    for unit in units:
        if unit["isolated"]:
            lane = min(range(4), key=lambda i: lanes[i])
            lanes[lane] += unit["estimate"]
    return exclusive + max(lanes)


def app_part(name):
    """Name the App batch that holds this test, as the timing table keys it."""
    return "kinewright_app::" + ("start", *APP_CUTS)[bisect(APP_CUTS, name)]


def ms2_client(suite):
    return Path(suite["cwd"]).name == "kinewright-media-client"


def plan(listing, tier, count):
    suites = inventory(listing, tier)
    estimates, measured_batches = weights(tier)
    units = []
    for suite_index, suite in enumerate(suites):
        split = (suite["label"] in ("kinewright_media", "kinewright_agent") or
                 (tier == "slow" and suite["label"] == "kinewright_project"))
        controls = [p for p in suite["tests"] if tier == "fast" and suite["label"] == "kinewright_agent" and p.startswith(CONTROL_PREFIX)]
        display_names = [p for p in suite["tests"] if tier == "fast" and suite["label"] == "kinewright_media" and p.startswith("display::tests::") and not p.startswith(DISPLAY_PARITY_PREFIX)]
        rest = [p for p in suite["tests"] if p not in controls and p not in display_names]
        # Windows cannot pass this many test names to one process, so the batch stays whole there.
        app_parts = tier == "fast" and st.host_os() == "linux" and suite["label"] == "kinewright_app"
        if app_parts:
            groups = [list(names) for _, names in groupby(rest, app_part)]
        else:
            groups = [[p] for p in rest if p not in suite["ignored"]] if split else [rest]
        if split and any(p in suite["ignored"] for p in rest):
            groups.append([p for p in rest if p in suite["ignored"]])
        if controls:
            groups.append(controls)
        if display_names:
            groups.append(display_names)
        for names in groups:
            if not names:
                continue
            control_batch = names == controls
            display_batch = names == display_names
            whole_runner = any(p.startswith((DISPLAY_PARITY_PREFIX, FOUR_THREAD_PREFIX)) for p in names)
            isolated = split and not control_batch and not display_batch and not whole_runner
            cost = sum(estimates.get((suite["label"], p), 60 if p.startswith("pf1_s2c_witness::") else 2) for p in names if p not in suite["ignored"])
            if not split:
                cost = {"kinewright_app": 90 if tier == "fast" else 28, "mcp_server": 182,
                        "ja_s1_storage": 188, "kinewright_project": 86,
                        "lpac_native": 16}.get(suite["label"], max(1, len(names) * 0.02))
                if len(names) == 1:
                    cost = estimates.get((suite["label"], names[0]), cost)
                cost = measured_batches.get(app_part(names[0]) if app_parts else suite["label"], cost)
            display = suite["label"] == "kinewright_media" and any(p.startswith(DISPLAY_PARITY_PREFIX) for p in names)
            if control_batch:
                cost = measured_batches.get("kinewright_agent::te14_fix1", cost)
            if display_batch:
                cost = measured_batches.get("kinewright_media::display", 30)
            compiler = suite["label"] == "kinewright_agent" and COMPILER_PROBE in names
            if display:
                cost = estimates.get((suite["label"], names[0]), 150 if st.host_os() == "windows" else 80)
            units.append({"suite": suite_index, "tests": names, "full": not split and not app_parts and tier == "fast",
                          "isolated": isolated, "estimate": cost, "compiler_inputs": compiler, "display": display,
                          "preserved": control_batch or compiler,
                          "dedicated": display or control_batch or compiler or (not isolated and cost > 180 and suite["label"] != "kinewright_app"),
                          "threads": 1 if control_batch else (1 if suite["label"] == "kinewright_media" else 4),
                          "timeout_seconds": 1800 if display else 600})
    shards = [[] for _ in range(count)]
    ordered = sorted(units, key=lambda u: (-u["estimate"], suites[u["suite"]]["label"], u["tests"]))
    # The Linux slow client witnesses share one runner. They launch real
    # helper/supervisor pairs, including cases that disconnect the user bus.
    client = [u for u in ordered if tier == "slow" and st.host_os() == "linux"
              and count > 2 and ms2_client(suites[u["suite"]])]
    if client:
        shards[-1].extend(client)
        ordered = [u for u in ordered if u not in client]
    slots = count - bool(client)
    # Display workloads get separate runners and finish before the parallel tail.
    # Control/compiler fixtures and other long units retain exclusive runners.
    mandatory = [u for u in ordered if u.get("display", False) or u.get("preserved", False)]
    if len(mandatory) > max(0, slots - 2):
        raise ValueError("too few shards for mandatory display and preserved runners")
    opportunistic = [u for u in ordered if u not in mandatory and
                     (u.get("dedicated", False) or (u["isolated"] and u["estimate"] > 240))]
    long_tests = mandatory + opportunistic[:max(0, slots - 2 - len(mandatory))]
    for slot, unit in enumerate(long_tests, 1):
        shards[slot].append(unit)
    available = ([i for i, shard in enumerate(shards) if any(u.get("display", False) for u in shard)] +
                 list(range(1 + len(long_tests), slots))) if slots > 1 else [0]
    for unit in ordered:
        if unit in long_tests:
            continue
        label = suites[unit["suite"]]["label"]
        if tier == "slow" and label == "kinewright_app":
            slot = 0
        else:
            # Batches complete before isolated processes start. Slow Project
            # cases may use the App batch's otherwise lightly loaded runner.
            eligible = sorted({0, *available}) if tier == "fast" or label == "kinewright_project" else available
            slot = min(eligible, key=lambda i: (predicted_seconds([*shards[i], unit]),
                                                 sum(u["estimate"] for u in shards[i]), i))
        shards[slot].append(unit)
    loads = [round(predicted_seconds(shard), 3) for shard in shards]
    return {"os": st.host_os(), "tier": tier, "suites": suites, "shards": shards, "estimated_seconds": loads}


def execute_unit(data, unit, number, index, directory):
    suite = data["suites"][unit["suite"]]
    binary = Path(suite["path"])
    # Embedded Cargo paths require the same checkout/target paths on each OS.
    if not binary.is_file():
        raise ValueError(f"missing archived executable {binary}")
    args = [str(binary), "--color", "never"]
    if not unit["full"]:
        args += ["--exact", *unit["tests"]]
    if data["tier"] == "slow" or unit.get("display", False):
        args += ["--show-output"]
    threads = str(unit.get("threads", 1 if suite["label"] == "kinewright_media" else 4))
    args += ["--test-threads", threads]
    log_name = f"shard-{index}-{number}.log"
    log_path = directory / log_name
    stderr_path = log_path.with_suffix(".stderr")
    started = time.monotonic()
    env = {**os.environ, "CARGO_MANIFEST_DIR": suite["cwd"],
           "CARGO_TERM_COLOR": "never", "RUST_TEST_THREADS": threads}
    env.update(ci_display_inputs.environment(unit))
    with log_path.open("w", encoding="utf-8") as log, stderr_path.open("w", encoding="utf-8") as stderr:
        log.write(f"Running tests/{suite['label']}.rs ({binary})\n")
        log.flush()
        try:
            process = subprocess.run(args, cwd=suite["cwd"], env=env, stdout=log,
                                     stderr=stderr, timeout=unit.get("timeout_seconds", 600))
            code = process.returncode
        except subprocess.TimeoutExpired:
            code = 124
    elapsed = time.monotonic() - started
    print(f"{suite['label']} {len(unit['tests'])} tests: {elapsed:.2f}s, exit {code}", flush=True)
    text = log_path.read_text(encoding="utf-8", errors="replace")

    def diagnose(reason):
        diagnostics = stderr_path.read_text(encoding="utf-8", errors="replace")
        names = "\n".join(f"  {suite['label']}::{name}" for name in unit["tests"])
        tail = "\n".join(text.splitlines()[-40:])
        failed = set(re.findall(r"(?m)^test (.+?) \.\.\. FAILED$", text))
        failed.intersection_update(unit["tests"])
        panic = re.compile(r"(?m)^thread '([^'\n]+)'(?: \(\d+\))? panicked at [^\n]*:\n([^\n]+)")
        summary = "".join(f"\n  {suite['label']}::{name}: {message}"
                          for stream in (text, diagnostics)
                          for name, message in panic.findall(stream) if name in failed)
        if summary:
            summary = f"\nFirst panic lines:{summary}"
        if diagnostics:
            stderr_tail = "\n".join(diagnostics.splitlines()[-40:])
            summary += f"\nLast 40 stderr lines ({stderr_path.name}):\n{stderr_tail}"
        print(f"Test process {number} {reason}:\n{names}{summary}\nLast 40 output lines ({log_name}):\n{tail}", flush=True)

    if code:
        diagnose(f"failed or timed out (exit {code})")
    else:
        try:
            st.verify_exact_rows([(suite["label"], p) for p in unit["tests"]], st.parse(text))
        except (ValueError, st.UnparsableLog) as error:
            diagnose(f"has invalid results ({error})")
            raise ValueError(f"{suite['label']}::{', '.join(unit['tests'])}: {error}") from error
    return {"log": log_name, "code": code, "seconds": elapsed,
            "binary": suite["label"], "tests": unit["tests"]}


def warm_graphics_driver(manifests="/usr/share/vulkan/icd.d"):
    """Read the Vulkan drivers into memory, so no test's time limit pays for a cold disk.

    The first test process to open a GPU otherwise loads them, which has taken up to
    5 s on a hosted runner while other tests in that process were on 2 s limits.
    """
    started = time.monotonic()
    names = [json.loads(p.read_text(encoding="utf-8"))["ICD"]["library_path"]
             for p in sorted(Path(manifests).glob("*.json"))]
    folders = [Path("/usr/lib"), *Path("/usr/lib").glob("*-linux-gnu")]
    # Joining an absolute library path to a folder keeps the absolute path.
    drivers = sorted({str(folder / name) for name in names for folder in folders if (folder / name).is_file()})
    linked = subprocess.run(["ldd", *drivers], capture_output=True, text=True).stdout if drivers else ""
    files = sorted({os.path.realpath(p) for p in [*drivers, *re.findall(r"=> (/\S+)", linked)]})
    size = 0
    for path in files:
        with open(path, "rb") as file:
            while block := file.read(1 << 22):
                size += len(block)
    print(f"Read {len(files)} graphics driver files, {size >> 20} MiB, "
          f"in {time.monotonic() - started:.2f}s", flush=True)
    return files


def run_shard(plan_path, index, output):
    data = load(plan_path)
    directory = Path(output)
    directory.mkdir(parents=True, exist_ok=True)
    units = data["shards"][index]
    result = {"plan_sha256": hashlib.sha256(Path(plan_path).read_bytes()).hexdigest(),
              "index": index, "completed": False, "runs": [None] * len(units)}
    result_path = directory / f"shard-{index}.json"
    save(result_path, result)
    errors = []

    def record(number, run):
        result["runs"][number] = run
        save(result_path, result)
        if run["code"]:
            errors.append(f"test process {number} failed or timed out ({run['code']})")

    # Full binaries retain libtest's scheduling and never share their runner's GPU.
    for number, unit in enumerate(units):
        if not unit["isolated"]:
            try:
                record(number, execute_unit(data, unit, number, index, directory))
            except (OSError, ValueError) as error:
                errors.append(f"test process {number}: {error}")
    with ThreadPoolExecutor(max_workers=4) as executor:
        pending = {executor.submit(execute_unit, data, u, n, index, directory): n
                   for n, u in enumerate(units) if u["isolated"]}
        for future in as_completed(pending):
            number = pending[future]
            try:
                record(number, future.result())
            except Exception as error:
                errors.append(f"test process {number}: {error}")
    if errors:
        raise ValueError("; ".join(errors))
    result["completed"] = True
    save(result_path, result)


def verify(plan_path, output, doc_log=None, doc_list=None):
    data = load(plan_path)
    directory = Path(output)
    compiled = inventory(load(Path(plan_path).with_name("compiled-list.json")), data["tier"], data["os"])
    if compiled != data["suites"]:
        raise ValueError("plan differs from the independent compiled listing")
    expected = [(s["label"], p) for s in compiled for p in s["tests"]]
    planned = [(compiled[u["suite"]]["label"], p) for shard in data["shards"] for u in shard for p in u["tests"]]
    if Counter(planned) != Counter(expected):
        raise ValueError("partition dropped or duplicated a compiled test")
    digest = hashlib.sha256(Path(plan_path).read_bytes()).hexdigest()
    logs = []
    timings = []
    for index, units in enumerate(data["shards"]):
        result = load(directory / f"shard-{index}.json")
        if result["plan_sha256"] != digest or result["index"] != index or not result["completed"]:
            raise ValueError(f"shard {index} missing, incomplete or from another plan")
        if len(result["runs"]) != len(units):
            raise ValueError(f"shard {index} missing a test process")
        for number, (run, unit) in enumerate(zip(result["runs"], units)):
            if run["code"] != 0 or run["log"] != f"shard-{index}-{number}.log":
                raise ValueError(f"shard {index} failed or reused a log")
            log = (directory / run["log"]).read_text(encoding="utf-8", errors="replace")
            rows = st.parse(log)
            st.verify_exact_rows([(compiled[unit["suite"]]["label"], p) for p in unit["tests"]], rows)
            logs.append(log)
            timings.append(run)
    rows = st.parse("\n".join(logs))
    st.verify_exact_rows(expected, rows)
    if data["tier"] == "fast":
        if doc_log is None or doc_list is None:
            raise ValueError("fast coverage requires the doctest inventory and results")
        doc_text = Path(doc_log).read_text(encoding="utf-8")
        st.verify_exact_rows(load(doc_list), st.parse(doc_text))
        logs.append(doc_text)
        rows.extend(st.parse(doc_text))
        code = st.verify_fast("\n".join(logs), data["os"])
    else:
        code = st.verify_slow("\n".join(logs), data["os"])
    if code:
        raise ValueError("tier accounting failed")
    passed = sum(o == "ok" for _, _, o in rows)
    ignored = sum(o.startswith("ignored") for _, _, o in rows)
    print(f"{data['os']} {data['tier']}: {len(data['shards'])} shards, {passed} passed, {ignored} ignored; every compiled test exactly once")
    print("20 slowest timed invocations (individual where one test, batches otherwise):")
    for run in sorted(timings, key=lambda r: -r["seconds"])[:20]:
        label = run["tests"][0] if len(run["tests"]) == 1 else f"[batch of {len(run['tests'])} tests]"
        print(f"{run['seconds']:.3f}s {run['binary']} {label}")


def doc_inventory(log):
    binary = None
    rows = []
    for line in st.ANSI.sub("", log).splitlines():
        match = st.DOC_TESTS.match(line)
        if match:
            binary = "doc-tests:" + match.group(1)
        elif line.endswith(": test"):
            if binary is None:
                raise ValueError("doctest listed outside a section")
            rows.append((binary, line.removesuffix(": test")))
    if not rows or len(rows) != len(set(rows)):
        raise ValueError("empty or duplicate doctest inventory")
    return rows


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["plan", "run", "verify", "doc-list", "requirements", "matrix"])
    parser.add_argument("--plan", default="ci-plan.json")
    parser.add_argument("--listing")
    parser.add_argument("--tier", choices=["fast", "slow"])
    parser.add_argument("--count", type=int)
    parser.add_argument("--index", type=int)
    parser.add_argument("--output", default="ci-results")
    parser.add_argument("--doc-log")
    parser.add_argument("--doc-list")
    args = parser.parse_args()
    if args.command == "plan":
        if not args.count or args.count < 1:
            raise ValueError("positive shard count required")
        data = plan(load(args.listing), args.tier, args.count)
        save(args.plan, data)
        print(f"{sum(len(s['tests']) for s in data['suites'])} compiled tests; estimated shard seconds {data['estimated_seconds']}")
    elif args.command == "requirements":
        data = load(args.plan)
        units = data["shards"][args.index]
        suites = [data["suites"][unit["suite"]] for unit in units]
        print("ms2_client_slow=" + str(data["tier"] == "slow" and bool(suites)
                                      and all(ms2_client(suite) for suite in suites)).lower())
        apparmor = next((suite["path"] for suite in suites if suite["label"] == "apparmor_native"), "")
        print("ms2_apparmor_binary=" + (apparmor if data["tier"] == "fast" and data["os"] == "linux" else ""))
        print("compiler_inputs=" + str(any(u.get("compiler_inputs", False) for u in units)).lower())
        workloads = [ci_display_inputs.workload(u) for u in units if u.get("display", False)]
        if len(workloads) > 1:
            raise ValueError("display workloads must use separate runners")
        print("display_workload=" + (workloads[0] if workloads else ""))
        if workloads:
            identity = (str(st.ROOT) + subprocess.check_output(["rustc", "-vV"], text=True) +
                        os.environ.get("RUSTFLAGS", "") + os.environ.get("CARGO_ENCODED_RUSTFLAGS", ""))
            print("display_cache_id=" + hashlib.sha256(identity.encode()).hexdigest()[:20])
    elif args.command == "matrix":
        matrix = {"include": [{"shard": i, "timeout": max(15, 5 + max((u.get("timeout_seconds", 600) for u in units), default=600) // 60)}
                              for i, units in enumerate(load(args.plan)["shards"])]}
        print("matrix=" + json.dumps(matrix, separators=(",", ":")))
    elif args.command == "run":
        try:
            warm_graphics_driver()
        except (OSError, ValueError, KeyError) as error:
            print(f"Graphics driver not read ahead: {error}", flush=True)
        run_shard(args.plan, args.index, args.output)
    elif args.command == "doc-list":
        save(args.doc_list, doc_inventory(Path(args.doc_log).read_text(encoding="utf-8")))
    else:
        verify(args.plan, args.output, args.doc_log, args.doc_list)


if __name__ == "__main__":
    main()
