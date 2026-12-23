#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# The acceptance's onboarding: suite/onboard.sh on the release, or on its
# candidate, whose files are served from this machine and whose image goes to
# TENIR_IMAGE_REPOSITORY, where the gate's runner pulls it. With the sample
# images in TENIR_ACCEPTANCE_SAMPLES it goes on to an agent.
# suite/acceptance.sh sets the rest of what it reads. It ends as
# suite/onboard.sh does: 0 kept, 1 not kept, 2 not started.
set -euo pipefail
suite="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
version="${TENIR_ACCEPTANCE_VERSION:?run suite/acceptance.sh}"

missing=()
[[ -n "${TENIR_ONBOARD_SEED:-}" ]] || missing+=("TENIR_ONBOARD_SEED, the seed")
[[ -n "${TENIR_ONBOARD_RESET:-}" ]] || missing+=("TENIR_ONBOARD_RESET, its record")
[[ -z "${TENIR_ACCEPTANCE_CANDIDATE:-}" || -n "${TENIR_IMAGE_REPOSITORY:-}" ]] \
  || missing+=("TENIR_IMAGE_REPOSITORY, a repository the gate's runner can pull the candidate's image from")
if ((${#missing[@]} > 0)); then
  printf -v list '%s; ' "${missing[@]}"
  echo "NOT STARTED: not set: ${list%; }"
  exit 2
fi

if [[ -n "${TENIR_ACCEPTANCE_CANDIDATE:-}" ]]; then
  crane push "${TENIR_ACCEPTANCE_LAYOUTS:?}/tenir-${version}" "${TENIR_IMAGE_REPOSITORY}:${version}"
  pushed="$(crane digest "${TENIR_IMAGE_REPOSITORY}:${version}")"
  if [[ "${pushed}" != "${TENIR_ACCEPTANCE_DIGEST:?}" ]]; then
    echo "result: not kept: the candidate's image arrived in ${TENIR_IMAGE_REPOSITORY} as ${pushed}, not ${TENIR_ACCEPTANCE_DIGEST}"
    exit 1
  fi
  export TENIR_ONBOARD_RELEASE_DIR="${TENIR_ACCEPTANCE_RELEASE:?}"
fi
# TENIR_ONBOARD_WHERE is the test's own words, split on purpose. macOS's bash
# 3.2 takes an empty array as unset under set -u.
read -r -a where <<< "${TENIR_ONBOARD_WHERE:-}"
if [[ -n "${TENIR_ACCEPTANCE_SAMPLES:-}" ]]; then where+=(--agent "${TENIR_ACCEPTANCE_SAMPLES}"); fi
TENIR_ONBOARD_VERSION="${version}" exec "${suite}/onboard.sh" --reset "${TENIR_ONBOARD_RESET}" ${where[@]+"${where[@]}"}
