#!/usr/bin/env python3
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
"""Writes the installer image's digest into packs/agent-substrate/pack.yaml.

The image must come from the release the pack pins. Only the installer's line
changes: the images this workflow does not build, which the installer runs,
stay as they are. Environment: TAG (the release tag, such as v1.0.0) and
DIGEST (sha256:...), IMAGE (default:
ghcr.io/tenir-dev/tenir-packs/substrate-installer), PACK (default: the
repository's packs/agent-substrate/pack.yaml).
"""

import os
import pathlib
import re
import sys

REPOSITORY_PACK = pathlib.Path(__file__).resolve().parents[2] / "packs" / "agent-substrate" / "pack.yaml"


def main() -> None:
    tag, digest = os.environ["TAG"], os.environ["DIGEST"]
    image = os.environ.get("IMAGE", "ghcr.io/tenir-dev/tenir-packs/substrate-installer")
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
        sys.exit(f"DIGEST={digest} is not a sha256 digest")
    pack = pathlib.Path(os.environ.get("PACK", REPOSITORY_PACK))
    text = pack.read_text()
    release = re.search(r"^  release: (\S+)$", text, re.MULTILINE)
    if not release or release.group(1) != tag:
        pinned = release.group(1) if release else "nothing"
        sys.exit(f"the pack pins {pinned}; build that tag, or move the pin in the same change")
    out: list[str] = []
    in_images = False
    replaced = 0
    for line in text.splitlines():
        top_level = bool(line) and not line[0].isspace()
        if top_level:
            in_images = line == "images:"
        elif in_images and re.fullmatch(r"  installer: \S+", line):
            line = f"  installer: {image}:{tag}@{digest}"
            replaced += 1
        out.append(line)
    if replaced != 1:
        sys.exit(f"{pack} has {replaced} images.installer lines, not one")
    pack.write_text("\n".join(out) + "\n")


if __name__ == "__main__":
    main()
