#!/usr/bin/env python3
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
"""Checks that every source file starts with Tenir's licence header.

    scripts/licence-headers.py          # list the files without it; exit 1 if any
    scripts/licence-headers.py --fix    # add it where it is missing

The header is two lines, in the file's own comment syntax:

    Copyright The Tenir Authors
    SPDX-License-Identifier: Apache-2.0

A shebang stays the first line. Pack templates take the header as a template
comment, so that what they render does not change. Files copied from other
projects keep their own header and are listed in UPSTREAM below, with the
reason; THIRD-PARTY-NOTICES.md says where each came from.
"""

import fnmatch
import subprocess
import sys
from pathlib import Path

COPYRIGHT = "Copyright The Tenir Authors"
SPDX = "SPDX-License-Identifier: Apache-2.0"

# Copied from other projects: they keep upstream's header.
UPSTREAM = [
    "packs/*/upstream/*",  # upstream's manifests, unchanged
    "packs/*/proto/*",  # upstream's API definitions, unchanged
    "suite/cluster/metrics-server.yaml",  # metrics-server's, with the changes it names
    "suite/packs/previous/*",  # a past release's pack, kept as it shipped
    "crates/tenir-secrets/src/gitleaks.rs",  # Stakpak's, with its own notice of the change
    "crates/tenir-secrets/src/*.toml",  # Stakpak's and gitleaks' rules, unchanged
]

# Not source: data, generated files, and files Tenir writes into a user's
# repository exactly as they are.
NOT_SOURCE = [
    "fixtures/records/*",
    "fixtures/gate/*",
    "fixtures/changes/*",
    "fixtures/packs/*",
    "fixtures/render/*",
    "fixtures/secrets/*",
    "fixtures/console/*",
    "crates/*/tests/fixtures/*",
    "crates/tenir/assets/*",
    "schemas/*",
    "Cargo.lock",
]

# Which files are source, and the comment syntax of each.
HASH = "#"
SLASH = "//"
JINJA = "jinja"
CSS = "css"
KINDS = [
    ("*.rs", SLASH),
    ("*.js", SLASH),
    ("*.css", CSS),
    ("crates/*/templates/*", JINJA),
    ("*.sh", HASH),
    ("*.py", HASH),
    ("*.toml", HASH),
    ("*Dockerfile", HASH),
    ("packs/*/templates/*", JINJA),
    ("*.yml", HASH),
    ("*.yaml", HASH),
]


def matches(path, patterns):
    return any(fnmatch.fnmatch(path, p) for p in patterns)


def is_script(path):
    if path.endswith((".sh", ".py")):
        return True
    if "." in Path(path).name:
        return False
    try:
        with open(path, "rb") as f:
            return f.read(2) == b"#!"
    except OSError:
        return False


def kind(path):
    if matches(path, UPSTREAM):
        return None
    # A script is source wherever it is, with an extension or a shebang.
    if is_script(path):
        return HASH
    if matches(path, NOT_SOURCE):
        return None
    name = Path(path).name
    for pattern, syntax in KINDS:
        if fnmatch.fnmatch(path, pattern) or fnmatch.fnmatch(name, pattern):
            return syntax
    return None


def header(syntax):
    if syntax == JINJA:
        return [f"{{#- {COPYRIGHT}", f"    {SPDX} -#}}"]
    if syntax == CSS:
        return [f"/* {COPYRIGHT}", f"   {SPDX} */"]
    return [f"{syntax} {COPYRIGHT}", f"{syntax} {SPDX}"]


def has_header(lines, syntax):
    body = lines[1:] if lines and lines[0].startswith("#!") else lines
    return [line.rstrip("\n") for line in body[:2]] == header(syntax)


def add_header(lines, syntax):
    shebang = [lines[0]] if lines and lines[0].startswith("#!") else []
    rest = lines[len(shebang):]
    new = [line + "\n" for line in header(syntax)]
    if syntax == SLASH and rest and rest[0].strip():
        new.append("\n")
    return shebang + new + rest


def main():
    fix = "--fix" in sys.argv[1:]
    files = subprocess.run(
        ["git", "ls-files"], capture_output=True, text=True, check=True
    ).stdout.split("\n")
    missing = []
    for path in filter(None, files):
        syntax = kind(path)
        if syntax is None or not Path(path).is_file():
            continue
        lines = Path(path).read_text(encoding="utf-8").splitlines(keepends=True)
        if has_header(lines, syntax):
            continue
        if fix:
            Path(path).write_text("".join(add_header(lines, syntax)), encoding="utf-8")
        else:
            missing.append(path)
    for path in missing:
        print(f"{path}: no licence header")
    if missing:
        print(f"\n{len(missing)} files lack the header; run scripts/licence-headers.py --fix")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
