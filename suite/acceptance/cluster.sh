#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# A fresh kind cluster for one group of the acceptance, with the images of
# the release tried, or of its candidate, in its registry. Tenir's own image
# must arrive there under the digest the release names, or nothing runs.
# suite/acceptance.sh sets what it reads.
set -euo pipefail
suite="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
version="${TENIR_ACCEPTANCE_VERSION:?run suite/acceptance.sh}"
named="${TENIR_ACCEPTANCE_DIGEST:?}"
registry="localhost:${KIND_REGISTRY_PORT:-5001}"

"${suite}/cluster/up.sh" 2>&1
if [[ -n "${TENIR_ACCEPTANCE_CANDIDATE:-}" ]]; then
  "${suite}/cluster/load-images.sh" "${TENIR_ACCEPTANCE_LAYOUTS:?}" "${registry}/tenir"
elif crane digest "ghcr.io/tenir-dev/tenir:${version}" > /dev/null 2>&1; then
  crane copy "ghcr.io/tenir-dev/tenir:${version}" "${registry}/tenir/tenir:${version}"
else
  [[ -d "${TENIR_ACCEPTANCE_IMAGES:-}" ]] \
    || { echo "ghcr.io/tenir-dev cannot be read here: set TENIR_ACCEPTANCE_IMAGES to the pack-export artifact"; exit 1; }
  "${suite}/cluster/load-images.sh" "${TENIR_ACCEPTANCE_IMAGES}" "${registry}/tenir"
fi
loaded="$(crane digest "${registry}/tenir/tenir:${version}")"
[[ "${loaded}" == "${named}" ]] \
  || { echo "the image in the kind registry is ${loaded}, and the release names ${named}"; exit 1; }
echo "the cluster runs ${registry}/tenir/tenir@${loaded}"
