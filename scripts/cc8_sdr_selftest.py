#!/usr/bin/env python3
"""Check capture and comparison in a throwaway Git repository without a GPU."""

from contextlib import redirect_stdout
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import cc8_sdr as sdr


class Provenance(unittest.TestCase):
    def git(self, *args):
        return subprocess.check_output(
            ["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@localhost", *args],
            cwd=self.root, text=True,
        ).strip()

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        disk = Path(tmp.name) / "disk"
        disk.mkdir()
        self.root = Path(tmp.name) / "repo"
        self.source = self.root / "crates/renderer.rs"
        self.source.parent.mkdir(parents=True)
        self.source.write_text("original")
        (self.root / ".gitignore").write_text("target\n")
        (self.root / "target").symlink_to(disk, target_is_directory=True)
        self.work = self.root / "target/w3"
        self.baseline = self.work / "control"
        self.manifest = self.baseline / "manifest.json"
        env = {"PATH": os.environ["PATH"], "HOME": tmp.name, "GIT_CONFIG_NOSYSTEM": "1"}
        self.enterContext(patch.dict(os.environ, env, clear=True))
        self.git("init", "--quiet", "--template=")
        self.git("add", ".")
        self.git("commit", "-qm", "control")
        self.control = self.git("rev-parse", "HEAD")
        self.renders = 0

    def run_tool(self, action, *, pixel=1, change_source=False):
        def render(run, adapter):
            self.renders += 1
            files = run / "files"
            files.mkdir()
            (files / "adapter.json").write_text(json.dumps({"adapter": adapter}))
            (files / "cases.json").write_text('[{"project": 0}]')
            (files / "00.kinewright").write_bytes(b"{}")
            (files / "h264-8-off.mp4").write_bytes(b"video")
            (files / "monitor.rgba8").write_bytes(bytes([pixel, 0, 0, 255]))
            if change_source:
                self.source.write_text("changed while rendering")

        with (
            patch.multiple(sdr, ROOT=self.root, WORK=self.work, CONTROL=self.control,
                           environment=dict, render=render, inspect_exports=lambda _: {}),
            patch.object(sys, "argv", ["cc8_sdr.py", action, str(self.baseline)]),
            redirect_stdout(io.StringIO()) as output,
        ):
            sdr.main()
        return output.getvalue()

    def test_capture_clean_control_through_target_symlink(self):
        self.run_tool("capture")
        self.assertEqual(json.loads(self.manifest.read_text())["revision"], self.control)
        with self.assertRaisesRegex(SystemExit, "new directory"):
            self.run_tool("capture")
        self.assertEqual(self.renders, 1)

    def test_reject_dirty_or_divergent_source_before_capture(self):
        self.source.write_text("regression")
        with self.assertRaisesRegex(SystemExit, "clean SDR control"):
            self.run_tool("capture")
        self.git("commit", "-qam", "changed renderer")
        with self.assertRaisesRegex(SystemExit, "clean SDR control"):
            self.run_tool("capture")
        self.assertFalse(self.baseline.exists())
        self.assertEqual(self.renders, 0)

    def test_change_during_capture_cannot_publish_reference(self):
        with self.assertRaisesRegex(SystemExit, "changed during capture"):
            self.run_tool("capture", change_source=True)
        self.assertFalse(self.manifest.exists())

    def test_reject_bad_reference_before_rendering_candidate(self):
        self.run_tool("capture")
        data = json.loads(self.manifest.read_text())
        self.source.write_text("changed")
        self.git("commit", "-qam", "changed renderer")
        for bad in (dict(revision=self.git("rev-parse", "HEAD")), dict(changes="M Cargo.toml"),
                    dict(revision="HEAD"), dict(revision="0" * 40), dict(changes=None)):
            self.manifest.write_text(json.dumps(data | bad))
            with self.subTest(bad=bad), self.assertRaisesRegex(SystemExit, "clean SDR control"):
                self.run_tool("compare")
        self.assertEqual(self.renders, 1)

    def test_later_candidate_must_still_match_every_byte(self):
        self.run_tool("capture")
        self.source.write_text("new implementation")
        self.git("commit", "-qam", "candidate")
        self.assertIn("Identical: 5 files", self.run_tool("compare"))
        self.source.write_text("local change")
        with self.assertRaisesRegex(SystemExit, "monitor.rgba8 differs at byte 0"):
            self.run_tool("compare", pixel=2)
        self.assertIn("Identical: 5 files", self.run_tool("compare"))


if __name__ == "__main__":
    unittest.main()
