#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Prints the images that packs pin, one `<pack> <name> <reference>` per line,
# from the images block of packs/<pack>/pack.yaml. With pack names as
# arguments, only those packs.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
packs=("$@")
if [[ $# -eq 0 ]]; then
  for file in "${root}"/packs/*/pack.yaml; do
    packs+=("$(basename "$(dirname "${file}")")")
  done
fi
for pack in "${packs[@]}"; do
  file="${root}/packs/${pack}/pack.yaml"
  [[ -f "${file}" ]] || { echo "no pack ${pack}" >&2; exit 1; }
  awk -v pack="${pack}" '
    /^images:/ { inside = 1; next }
    /^[^ #]/ { inside = 0 }
    inside && /^  [A-Za-z0-9]+: / { name = $1; sub(":", "", name); print pack, name, $2 }
  ' "${file}"
done
