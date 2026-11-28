#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Loads images into the kind registry from OCI layouts, for a machine that
# cannot read Tenir's registry: the pack-export workflow saves them as an
# artifact, `gh run download <run> -n pack-images -D <dir>` fetches it, and
# this script pushes each layout to where the suite and the charter expect
# it, under the registry's path with the image's last path segment and tag.
# A pinned image must arrive under the digest it is pinned by.
#
# usage: suite/cluster/load-images.sh <layouts dir> [registry]
#        registry defaults to localhost:5001/tenir, the suite's charter's, or
#        the port KIND_REGISTRY_PORT names.
# Prints `<reference> <digest>` for each image it loaded.
set -euo pipefail
dir="${1:?the directory of OCI layouts, from the pack-export artifact}"
registry="${2:-localhost:${KIND_REGISTRY_PORT:-5001}/tenir}"
failed=0
for layout in "${dir}"/*/; do
  [[ -f "${layout}REFERENCE" ]] || continue
  ref="$(cat "${layout}REFERENCE")"
  tagged="${ref%@*}"
  name="${tagged##*/}"
  target="${registry}/${name}"
  if ! out="$(crane push "${layout}" "${target}" 2>&1)"; then
    echo "${out}" >&2
    failed=1
    continue
  fi
  got="$(crane digest "${target}")"
  if [[ "${ref}" == *@sha256:* && "${got}" != "${ref#*@}" ]]; then
    echo "${ref} arrived as ${got}" >&2
    failed=1
    continue
  fi
  echo "${tagged} ${got}"
done
exit "${failed}"
