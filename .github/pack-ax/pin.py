#!/usr/bin/env python3
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
"""Pins the AX pack to one commit.

Writes the commit and the image digests into packs/ax/pack.yaml, and copies
from AX's checkout at that commit its manifests (packs/ax/upstream/), its
licence and its protos (packs/ax/proto/), with the protos they import:
Agent Substrate's API at the release in AX's go.mod, and google.rpc.Status.

Environment: SHORT (the commit's first 12 hex digits), SERVER, RUNNER,
LAYER and CLI (digests), AX_CHECKOUT (default: ax), REPO (default:
ghcr.io/tenir-dev/tenir-packs).
"""

import os
import pathlib
import re
import shutil
import sys
import urllib.request

GOOGLEAPIS_COMMIT = "522718bbfa021898d68b0def02253df9cd6a86c1"

ROOT = pathlib.Path(__file__).resolve().parents[2]
PACK = ROOT / "packs" / "ax"


def fetch(url: str) -> bytes:
    with urllib.request.urlopen(url, timeout=60) as response:
        return response.read()


def images(short: str) -> dict[str, str]:
    repo = os.environ.get("REPO", "ghcr.io/tenir-dev/tenir-packs")
    refs = {
        "server": f"{repo}/ax-server:{short}@{os.environ['SERVER']}",
        "runner": f"{repo}/ax-task-runner:{short}@{os.environ['RUNNER']}",
        "runnerLayer": f"{repo}/ax-runner-layer:{short}@{os.environ['LAYER']}",
        "cli": f"{repo}/ax-cli:{short}@{os.environ['CLI']}",
    }
    for name, ref in refs.items():
        if not re.fullmatch(r"[^@\s]+@sha256:[0-9a-f]{64}", ref):
            sys.exit(f"{name}: {ref} is not pinned by digest")
    return refs


def write_pack(short: str, refs: dict[str, str]) -> None:
    """Replaces pin.commit and the images block, and moves the requirements'
    sources to the new commit; keeps everything else. Whoever reviews the
    pull request checks that the sources still say what they cite."""
    path = PACK / "pack.yaml"
    text = path.read_text()
    old = re.search(r"^  commit: ([0-9a-f]+)$", text, re.MULTILINE)
    if not old:
        sys.exit("packs/ax/pack.yaml has no pin.commit")
    lines = text.replace(f"AX {old.group(1)}", f"AX {short}").splitlines()
    out: list[str] = []
    kept: list[str] = []
    skipping = False
    for line in lines:
        top_level = bool(line) and not line[0].isspace()
        if skipping and top_level:
            skipping = False
        if line == "images:":
            skipping = True
            continue
        if skipping:
            # Images this workflow does not build, such as PostgreSQL's, stay.
            name = line.strip().split(":", 1)[0]
            if line.startswith("  ") and name not in refs:
                kept.append(line)
            continue
        if re.fullmatch(r"  commit: [0-9a-f]+", line):
            line = f"  commit: {short}"
        if line == "requires:":
            out.append("images:")
            out.extend(f"  {name}: {ref}" for name, ref in refs.items())
            out.extend(kept)
        out.append(line)
    if "images:" not in out:
        sys.exit("packs/ax/pack.yaml has no requires: block to put the images before")
    path.write_text("\n".join(out) + "\n")


def vendor(ax: pathlib.Path) -> None:
    upstream = PACK / "upstream"
    shutil.rmtree(upstream, ignore_errors=True)
    upstream.mkdir(parents=True)
    for manifest in sorted((ax / "deploy").glob("*.yaml")):
        shutil.copy2(manifest, upstream / manifest.name)
    shutil.copy2(ax / "LICENSE", PACK / "LICENSE")

    proto = PACK / "proto"
    shutil.rmtree(proto, ignore_errors=True)
    apis = proto / "pkg" / "apis" / "v1alpha1"
    apis.mkdir(parents=True)
    for file in sorted((ax / "pkg" / "apis" / "v1alpha1").glob("*.proto")):
        shutil.copy2(file, apis / file.name)

    go_mod = (ax / "go.mod").read_text()
    found = re.search(r"^\s*go\.ate\.dev/substrate (v\S+)", go_mod, re.MULTILINE)
    if not found:
        sys.exit("AX's go.mod names no go.ate.dev/substrate release")
    substrate = found.group(1)
    base = f"https://raw.githubusercontent.com/agent-substrate/substrate/{substrate}"
    ateapi = proto / "api" / "ateapi" / "v1"
    ateapi.mkdir(parents=True)
    (ateapi / "ateapi.proto").write_bytes(fetch(f"{base}/api/ateapi/v1/ateapi.proto"))
    (proto / "api" / "LICENSE").write_bytes(fetch(f"{base}/LICENSE"))

    google = f"https://raw.githubusercontent.com/googleapis/googleapis/{GOOGLEAPIS_COMMIT}"
    rpc = proto / "google" / "rpc"
    rpc.mkdir(parents=True)
    (rpc / "status.proto").write_bytes(fetch(f"{google}/google/rpc/status.proto"))
    (proto / "google" / "LICENSE").write_bytes(fetch(f"{google}/LICENSE"))

    (proto / "SOURCES").write_text(
        "pkg/apis/v1alpha1/  github.com/google/ax at the pack's commit (../LICENSE)\n"
        f"api/ateapi/v1/      github.com/agent-substrate/substrate at {substrate} (api/LICENSE)\n"
        f"google/rpc/         github.com/googleapis/googleapis at {GOOGLEAPIS_COMMIT} (google/LICENSE)\n"
    )


def main() -> None:
    short = os.environ["SHORT"]
    if not re.fullmatch(r"[0-9a-f]{12}", short):
        sys.exit(f"SHORT={short} is not 12 hex digits")
    write_pack(short, images(short))
    vendor(pathlib.Path(os.environ.get("AX_CHECKOUT", "ax")))


if __name__ == "__main__":
    main()
