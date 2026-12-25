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


PASSED = {name: "success" for name in (*ci_scope.PROOF_JOBS, "Linux fast / test (0, 15)")}


def merge(files=("crates/app/src/main.rs",), branch_tree="same", jobs=PASSED, unlisted=0, runs=1, renamed_from=None,
          cached="cohere-v2-Linux-X64-ubuntu24-1.2-key", parents=("base", "branch")):
    """Serve GitHub's view of a push to main."""
    def get(path):
        if "/git/commits/" in path:
            sha = path.rsplit("/", 1)[1]
            return {"tree": {"sha": branch_tree if sha == "branch" else "same" if sha == "main" else "old"},
                    "parents": [{"sha": parent} for parent in parents]}
        if "/compare/before...main" in path:
            return {"files": [{"filename": name, "previous_filename": renamed_from} for name in files]}
        if "/actions/caches" in path:
            return {"actions_caches": [{"key": cached}]}
        if path.endswith("/jobs?per_page=100"):
            return {"total_count": len(jobs) + unlisted,
                    "jobs": [{"name": name, "conclusion": conclusion} for name, conclusion in jobs.items()]}
        assert "event=push&status=success&head_sha=branch" in path, path
        return {"workflow_runs": [{"id": 1, "html_url": "branch-run"}] * runs}
    return ci_scope.proven_on_branch({"before": "before"}, REPO, "main", "ubuntu24-1.2", get)[0]


class Main(unittest.TestCase):
    def test_defers_to_a_complete_green_branch_run_of_the_same_tree(self):
        self.assertEqual(merge(), "branch-run")

    def test_tests_here_without_equal_proof(self):
        for name, change in {
            "the merge combined two lines of work": {"branch_tree": "other"},
            "a direct push has no merged branch": {"parents": ("base",)},
            "a root commit has no parent": {"parents": ()},
            "the branch never ran the slow tier": {"jobs": PASSED | {"Linux slow / Exact test coverage": "skipped"}},
            "GitHub listed no jobs": {"jobs": {}},
            "GitHub listed only some jobs": {"unlisted": 1},
            "a proof job is missing": {"jobs": {k: v for k, v in PASSED.items() if "recognition" not in k}},
            "the branch has no green run": {"runs": 0},
        }.items():
            with self.subTest(name):
                self.assertIsNone(merge(**change))

    def test_tests_here_when_main_must_save_caches(self):
        for files in (["Cargo.lock"], ["crates/app/Cargo.toml"], [".github/workflows/ci.yml"],
                      ["scripts/build-ffmpeg.py"], ["crates/app/build.rs"], ["crates/kinewright-media/src/display.rs"], ["docs/a.md"] * ci_scope.COMPARE_FILE_LIMIT):
            with self.subTest(files[0]):
                self.assertIsNone(merge(files=files))
        self.assertIsNone(merge(renamed_from="ci/slow-tests.txt"))
        self.assertIsNone(merge(cached="cohere-v2-Linux-X64-ubuntu24-1.1-key"))


if __name__ == "__main__":
    unittest.main()
