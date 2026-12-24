#!/usr/bin/env python3
"""A run may defer only to another run that tests the same files."""
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import ci_scope

REPO = "owner/project"
EVENT = {"pull_request": {"head": {"sha": "head", "ref": "topic", "repo": {"full_name": REPO}}}}


def github(runs, merge_tree="same"):
    """Serve one page of push runs per lookup and repeat the last page."""
    pages = list(runs)

    def get(path):
        if "/git/commits/" in path:
            return {"tree": {"sha": merge_tree if path.endswith("/merge") else "same"}}
        assert "event=push" in path and "head_sha=head" in path, path
        page = pages.pop(0) if len(pages) > 1 else pages[0]
        return {"workflow_runs": [{"status": s, "conclusion": c, "html_url": "push-run", "run_number": n,
                                   "head_branch": branch[0] if branch else "topic"}
                                  for n, (s, c, *branch) in enumerate(page)]}
    return get


def decide(get, event=EVENT):
    pauses = []
    url, _ = ci_scope.duplicate_of(event, REPO, "merge", get, pauses.append)
    return url, len(pauses)


class Scope(unittest.TestCase):
    def test_defers_to_a_push_run_of_the_same_tree(self):
        for run in (("queued", None), ("in_progress", None), ("completed", "success")):
            self.assertEqual(decide(github([[run]])), ("push-run", 0), run)

    def test_waits_for_a_push_run_that_github_lists_late(self):
        self.assertEqual(decide(github([[], [], [("queued", None)]])), ("push-run", 2))

    def test_tests_here_when_the_merge_changes_files(self):
        self.assertEqual(decide(github([[("completed", "success")]], merge_tree="other")), (None, 0))

    def test_tests_here_when_no_push_run_exists(self):
        self.assertEqual(decide(github([[]]))[0], None)

    def test_tests_here_when_the_latest_push_run_did_not_pass(self):
        for conclusion in ("failure", "timed_out", "cancelled", "startup_failure"):
            runs = [("completed", "success"), ("completed", conclusion)]
            self.assertEqual(decide(github([runs])), (None, 0), conclusion)

    def test_ignores_runs_of_another_branch_at_the_same_commit(self):
        self.assertIsNone(decide(github([[("in_progress", None, "other")]]))[0])

    def test_tests_forks_and_deleted_forks_here(self):
        for repo in ({"full_name": "someone/project"}, None):
            event = {"pull_request": {"head": {"sha": "head", "ref": "topic", "repo": repo}}}
            self.assertEqual(decide(github([[("completed", "success")]]), event), (None, 0))


if __name__ == "__main__":
    unittest.main()
