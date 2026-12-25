#!/usr/bin/env python3
"""Decide whether this CI run must test its commit, or another run already does.

A push to a branch with an open pull request starts two CI runs. When the branch
contains its base, GitHub's merge commit has the same tree as the branch head, so
both runs test the same files. The pull request run then defers to the push run.

Merging an up-to-date branch gives `main` the tree that the branch already tested.
The `main` run then defers to the branch run, provided that run passed every job of
both tiers. Every other case, and every doubt, tests the commit.
"""
from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import time

WORKFLOW = "ci.yml"
# Only `main` saves the caches that every branch restores, so a merge that can change
# their keys must run there.
CACHE_INPUTS = (".cargo/", ".github/", "ci/", "scripts/",
                "crates/kinewright-core/", "crates/kinewright-hash/", "crates/kinewright-media/")
CACHE_INPUT_NAMES = ("Cargo.lock", "Cargo.toml", "build.rs")
# Together these jobs prove that every scheduled job of both tiers ran and passed.
PROOF_JOBS = {"CI result", "Linux fast / Exact test coverage", "Linux slow / Exact test coverage",
              "ubuntu-24.04 real EN recognition"}
COMPARE_FILE_LIMIT = 300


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


def cached_for(get, repository, image):
    """Whether `main` holds the native SDK cache of this runner image."""
    caches = get(f"repos/{repository}/actions/caches?ref=refs/heads/main&key=cohere-v2-Linux-&per_page=100")
    return any(f"-{image}-" in cache["key"] for cache in caches["actions_caches"])


def proven_on_branch(event, repository, sha, image, get=api):
    """Return the merged branch's complete, green run of this exact tree, or a reason to test it here."""
    commit = get(f"repos/{repository}/git/commits/{sha}")
    merged = [parent["sha"] for parent in commit["parents"]][1:]
    same = [parent for parent in merged if tree(get, repository, parent) == commit["tree"]["sha"]]
    if not same:
        return None, "no merged branch has this tree"
    changes = get(f"repos/{repository}/compare/{event['before']}...{sha}")["files"]
    files = [name for file in changes for name in (file["filename"], file.get("previous_filename")) if name]
    if len(changes) >= COMPARE_FILE_LIMIT or any(
            name.startswith(CACHE_INPUTS) or name.rsplit("/", 1)[-1] in CACHE_INPUT_NAMES for name in files):
        return None, "the merge can change the caches that main saves"
    if not cached_for(get, repository, image):
        return None, f"main has no caches for runner image {image} yet"
    for parent in same:
        runs = get(f"repos/{repository}/actions/workflows/{WORKFLOW}/runs"
                   f"?event=push&status=success&head_sha={parent}")["workflow_runs"]
        for run in runs:
            page = get(f"repos/{repository}/actions/runs/{run['id']}/jobs?per_page=100")
            jobs = page["jobs"]
            # A run without the slow tier succeeds with its slow jobs skipped.
            if (len(jobs) == page["total_count"] and all(job["conclusion"] == "success" for job in jobs)
                    and PROOF_JOBS <= {job["name"] for job in jobs}):
                return run["html_url"], "the merged branch passed every job on the same tree"
    return None, "the merged branch has no green run of both tiers"


def main():
    event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text(encoding="utf-8"))
    repository, sha = os.environ["GITHUB_REPOSITORY"], os.environ["GITHUB_SHA"]
    try:
        if "pull_request" in event:
            url, reason = duplicate_of(event, repository, sha)
        else:
            url, reason = proven_on_branch(event, repository, sha, f"{os.environ['ImageOS']}-{os.environ['ImageVersion']}")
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
