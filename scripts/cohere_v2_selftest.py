#!/usr/bin/env python3
"""Offline unit tests for scripts/cohere_v2.py caching, cleanup, and pins."""
import contextlib
import importlib.util
import io
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location('cohere_v2', SCRIPTS / 'cohere_v2.py')
cohere = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cohere)


class CohereV2ProvisionTest(unittest.TestCase):
    def setUp(self):
        (SCRIPTS.parent / 'target').mkdir(exist_ok=True)
        self.directory = tempfile.TemporaryDirectory(
            prefix='kinewright-cohere-v2-', dir=SCRIPTS.parent / 'target'
        )
        self.root = Path(self.directory.name)
        for path in (
            'lib/libcohere_v2_c.so',
            'lib/cohere_v2_c.lib',
            'bin/cohere_v2_c.dll',
            'include/kinewright_cohere_v2/kinewright_cohere_v2_c.h',
            'share/licenses/cohere-v2/CrispASR-MIT.txt',
            'share/licenses/cohere-v2/ggml-MIT.txt',
        ):
            target = self.root / path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text('ok')
        (self.root / '.build-key').write_text('key\n')

    def tearDown(self):
        self.directory.cleanup()

    def test_complete_sdk_is_reused_and_leftover_build_trees_are_removed(self):
        for directory in cohere.BUILD_TREES:
            (self.root / directory / 'nested').mkdir(parents=True)
            (self.root / directory / 'nested' / 'file').write_text('x')
        self.assertTrue(cohere.sdk_complete(self.root, 'key'))
        cohere.provision(self.root, 'key')
        self.assertTrue(cohere.sdk_complete(self.root, 'key'))
        self.assertFalse(any((self.root / directory).exists() for directory in cohere.BUILD_TREES))
        cohere.provision(self.root, 'key')

    def test_busy_build_tree_warns_without_failing_reuse(self):
        (self.root / 'build').mkdir()
        output = io.StringIO()
        with patch.object(cohere, 'remove_tree', side_effect=PermissionError('busy')), \
                contextlib.redirect_stderr(output):
            cohere.provision(self.root, 'key')
        self.assertTrue(cohere.sdk_complete(self.root, 'key'))
        self.assertIn('Warning:', output.getvalue())

    def test_missing_required_artifact_invalidates_sdk(self):
        missing = 'bin/cohere_v2_c.dll' if cohere.WINDOWS else 'lib/libcohere_v2_c.so'
        (self.root / missing).unlink()
        self.assertFalse(cohere.sdk_complete(self.root, 'key'))

    def test_missing_cmake_or_ninja_fails_before_compiler(self):
        for tool in ('cmake', 'ninja'):
            with self.subTest(tool=tool), \
                    patch.object(cohere.shutil, 'which', side_effect=lambda name, t=tool: None if name == t else '/usr/bin/' + name), \
                    patch.object(cohere.subprocess, 'run', side_effect=AssertionError('compiler must not run')):
                with self.assertRaises(RuntimeError):
                    cohere.build_key()

    def test_fetch_refuses_pin_mismatch(self):
        def fake_run(args):
            return None

        with patch.object(cohere, 'run', side_effect=fake_run), \
                patch.object(cohere.subprocess, 'check_output', return_value='deadbeef\n'):
            with self.assertRaises(RuntimeError):
                cohere.fetch(self.root / 'pin-check', {'url': 'official', 'commit': 'expected'})

    def test_fetch_refuses_dirty_checkout(self):
        def fake_run(args):
            if 'diff-files' in args:
                raise subprocess.CalledProcessError(1, args)

        with patch.object(cohere, 'run', side_effect=fake_run), \
                patch.object(cohere.subprocess, 'check_output', return_value='pin\n'):
            with self.assertRaises(subprocess.CalledProcessError):
                cohere.fetch(self.root / 'dirty', {'url': 'official', 'commit': 'pin'})


if __name__ == '__main__':
    unittest.main()
