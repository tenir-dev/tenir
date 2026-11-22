#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Brings the suite's cluster up, runs the scenarios named on the command
# line, or all of them, and takes the cluster down again. With
# TENIR_SUITE_REUSE set it uses the cluster that is already up and leaves it;
# with TENIR_SUITE_KEEP set it leaves the cluster it made.
set -euo pipefail

suite="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
export TENIR_SUITE_WORK="${TENIR_SUITE_WORK:-${suite}/.tmp}"
export TENIR_SUITE_CLUSTER="${TENIR_SUITE_CLUSTER:-tenir-suite}"
export TENIR_SUITE_CONTEXT="kind-${TENIR_SUITE_CLUSTER}"

if [[ -z "${TENIR_SUITE_REUSE:-}" ]]; then
  "${suite}/cluster/up.sh"
fi
TENIR_SUITE_IMAGE="$("${suite}/cluster/image.sh")"
export TENIR_SUITE_IMAGE
cargo build --quiet --locked -p tenir -p tenir-suite
target="$(cargo metadata --format-version 1 --no-deps --quiet | grep -o '"target_directory":"[^"]*"' | cut -d'"' -f4)"
export TENIR_SUITE_TENIR="${target}/debug/tenir"
status=0
"${target}/debug/tenir-suite" "$@" || status=$?
if [[ -z "${TENIR_SUITE_REUSE:-}" && -z "${TENIR_SUITE_KEEP:-}" ]]; then
  "${suite}/cluster/down.sh"
fi
exit "${status}"
