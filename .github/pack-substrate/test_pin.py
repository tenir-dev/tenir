#!/usr/bin/env python3
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
"""pin.py on a copy of packs/agent-substrate/pack.yaml: it moves the
installer's digest and keeps every other line, the images it does not build
among them. Run: python3 .github/pack-substrate/test_pin.py
"""

import os
import pathlib
import re
import subprocess
import sys
import tempfile
import unittest

HERE = pathlib.Path(__file__).resolve().parent
PACK = HERE.parents[1] / "packs" / "agent-substrate" / "pack.yaml"
DIGEST = "sha256:" + "0" * 64


def images(text: str) -> dict[str, str]:
    block = re.search(r"^images:\n((?:(?:  .*)?\n)*)", text, re.MULTILINE)
    assert block, "the pack has an images: block"
    return dict(re.findall(r"^  (\w+): (\S+)$", block.group(1), re.MULTILINE))


class Pin(unittest.TestCase):
    def run_pin(self, copy: pathlib.Path, tag: str) -> subprocess.CompletedProcess:
        env = dict(os.environ, PACK=str(copy), TAG=tag, DIGEST=DIGEST)
        return subprocess.run(
            [sys.executable, str(HERE / "pin.py")], env=env, capture_output=True, text=True
        )

    def test_only_the_installer_moves(self) -> None:
        before = PACK.read_text()
        tag = re.search(r"^  release: (\S+)$", before, re.MULTILINE).group(1)
        with tempfile.TemporaryDirectory() as dir:
            copy = pathlib.Path(dir) / "pack.yaml"
            copy.write_text(before)
            done = self.run_pin(copy, tag)
            self.assertEqual(done.returncode, 0, done.stderr)
            after = copy.read_text()
        old, new = images(before), images(after)
        self.assertEqual(len(old), 12, "the pack pins twelve images")
        self.assertEqual(new.pop("installer"), f"ghcr.io/tenir-dev/tenir-packs/substrate-installer:{tag}@{DIGEST}")
        old.pop("installer")
        self.assertEqual(new, old, "the other eleven images stay")
        lines = before.splitlines(), after.splitlines()
        self.assertEqual(len(lines[0]), len(lines[1]), "no line is added or dropped")
        changed = [(a, b) for a, b in zip(*lines) if a != b]
        self.assertEqual(len(changed), 1, changed)

    def test_another_release_is_refused(self) -> None:
        with tempfile.TemporaryDirectory() as dir:
            copy = pathlib.Path(dir) / "pack.yaml"
            copy.write_text(PACK.read_text())
            done = self.run_pin(copy, "v0.0.1")
            self.assertNotEqual(done.returncode, 0)
            self.assertIn("the pack pins", done.stderr)
            self.assertEqual(copy.read_text(), PACK.read_text())


if __name__ == "__main__":
    unittest.main()
