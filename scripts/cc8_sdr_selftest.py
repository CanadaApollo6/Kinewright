#!/usr/bin/env python3
"""A candidate cannot become its own pre-HDR control."""

import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

import cc8_sdr as sdr


CONTROL = "8b06add827d0f2c6e751e0f742676063bda4c057"


class Provenance(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        (root / "disk").mkdir()
        (root / "target").symlink_to(root / "disk", target_is_directory=True)
        self.work = root / "disk/w3"
        self.work.mkdir()
        self.baseline = self.work / "control"

    def attempt(self, action, revision=CONTROL, changes=""):
        def checkout(*cmd):
            return revision if cmd[1] == "rev-parse" else changes

        with patch.object(sdr, "WORK", self.work), patch.object(sdr, "output", checkout), \
                patch.object(sdr, "environment", return_value={}), \
                patch.object(sdr, "render", side_effect=SystemExit("render started")), \
                patch.object(sys, "argv", ["cc8_sdr.py", action, str(self.baseline)]):
            sdr.main()

    def reference(self, **updates):
        self.baseline.mkdir(exist_ok=True)
        data = dict(action="capture", base=sdr.BASE, revision=CONTROL, changes="")
        (self.baseline / "manifest.json").write_text(json.dumps(data | updates))

    def test_capture_clean_control_through_target_symlink(self):
        self.work = self.work.parents[1] / "target/w3"
        self.baseline = self.work / "control"
        with self.assertRaisesRegex(SystemExit, "render started"):
            self.attempt("capture")

    def test_reject_other_revision_and_local_edits_before_capture(self):
        for rev, changes in [(sdr.BASE, ""), (CONTROL, "M crates/renderer.rs")]:
            with self.subTest(rev=rev), self.assertRaisesRegex(SystemExit, "clean SDR control"):
                self.attempt("capture", rev, changes)
            self.assertFalse(self.baseline.exists())

    def test_reject_changed_or_unverifiable_baseline_before_compare(self):
        for bad in (dict(revision=sdr.BASE), dict(changes="M Cargo.toml"),
                    dict(revision="HEAD"), dict(revision="0" * 40), dict(changes=None)):
            self.reference(**bad)
            with self.subTest(bad=bad), self.assertRaisesRegex(SystemExit, "clean SDR control"):
                self.attempt("compare")

    def test_modified_candidate_can_compare_against_clean_control(self):
        self.reference()
        with self.assertRaisesRegex(SystemExit, "render started"):
            self.attempt("compare", sdr.BASE, "M crates/renderer.rs")


if __name__ == "__main__":
    unittest.main()
