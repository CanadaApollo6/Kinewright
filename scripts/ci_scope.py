#!/usr/bin/env python3
"""Decide whether this CI run must test its commit, or another run already does.

A push to a branch with an open pull request starts two CI runs. When the branch
contains its base, GitHub's merge commit has the same tree as the branch head, so
both runs test the same files. The pull request run then defers to the push run.
Every other case, and every doubt, tests the commit.
"""
from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import time

WORKFLOW = "ci.yml"


def api(path):
    return json.loads(subprocess.check_output(["gh", "api", path], text=True))


def tree(get, repository, sha):
    return get(f"repos/{repository}/git/commits/{sha}")["tree"]["sha"]


def testing(run):
    """A queued, running or passed run. After a failure or cancellation, the pull request run tests again."""
    return run["status"] != "completed" or run["conclusion"] == "success"


def duplicate_of(event, repository, merge_sha, get=api, pause=time.sleep, attempts=6):
    """Return the push run that tests this pull request's exact tree, or a reason to test it here."""
    head = event["pull_request"]["head"]
    if (head["repo"] or {}).get("full_name") != repository:
        return None, "the branch lives in a fork, which starts no push run here"
    if tree(get, repository, merge_sha) != tree(get, repository, head["sha"]):
        return None, "merging into the base changes the tested files"
    # GitHub creates both runs at once. A documentation-only push never creates one.
    for attempt in range(attempts):
        if attempt:
            pause(5)
        runs = get(f"repos/{repository}/actions/workflows/{WORKFLOW}/runs"
                   f"?event=push&head_sha={head['sha']}")["workflow_runs"]
        # Another branch at this commit has its own run, which a later push there can cancel.
        latest = max((run for run in runs if run["head_branch"] == head["ref"]),
                     key=lambda run: run["run_number"], default=None)
        if latest and testing(latest):
            return latest["html_url"], "the push run tests the same tree"
        if latest:
            return None, f"the push run ended as {latest['conclusion']}"
    return None, "no push run tests this commit"


def main():
    event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text(encoding="utf-8"))
    try:
        url, reason = duplicate_of(event, os.environ["GITHUB_REPOSITORY"], os.environ["GITHUB_SHA"])
    except (subprocess.CalledProcessError, KeyError, TypeError, ValueError) as error:
        url, reason = None, f"the GitHub lookup failed ({error!r})"
    summary = f"Skipped here: {reason}. See {url}" if url else f"Tested here: {reason}."
    print(summary)
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as output:
        output.write(summary + "\n")
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
        output.write(f"run={'false' if url else 'true'}\nsummary={summary}\n")


if __name__ == "__main__":
    main()
