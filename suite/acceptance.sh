#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# The full acceptance run: a fresh kind cluster and
# Tenir's released artifacts only. The release's CLI, checked against its
# SHA256SUMS, is the one the scenarios run; the release's image, copied by
# digest into the kind registry, is the one the cluster's Jobs run. The
# suite itself is built from the release's tag. The gate's two proofs run
# first, then every scenario in one go, each into its own log, then the live
# tests (suite/live.sh) on the platform the scenarios left.
#
# usage: suite/acceptance.sh v0.4.0
# needs: what suite/cluster/up.sh needs, gh signed in to read the release,
# and crane signed in to read ghcr.io/tenir-dev while its images are private.
set -euo pipefail
tag="${1:?the release tag, such as v0.4.0}"
version="${tag#v}"
suite="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "${suite}/.." && pwd)"
[[ "$(git -C "${root}" rev-parse HEAD)" == "$(git -C "${root}" rev-parse "${tag}^{commit}")" ]] \
  || { echo "check out ${tag} first: the suite is built from the release's tag"; exit 2; }
export TENIR_SUITE_WORK="${TENIR_SUITE_WORK:-${suite}/.tmp-acceptance}"
export TENIR_SUITE_CLUSTER="${TENIR_SUITE_CLUSTER:-tenir-acceptance}"
export TENIR_SUITE_CONTEXT="kind-${TENIR_SUITE_CLUSTER}"
logs="${TENIR_SUITE_WORK}/logs-${version}"
mkdir -p "${logs}" "${TENIR_SUITE_WORK}/release"

# The release's CLI for this machine.
os="$(uname -s | tr '[:upper:]' '[:lower:]')"
arch="$(uname -m)"
case "${arch}" in x86_64) arch=amd64 ;; aarch64) arch=arm64 ;; esac
asset="tenir-${version}-${os}-${arch}.tar.gz"
(
  cd "${TENIR_SUITE_WORK}/release"
  gh release download "${tag}" --repo tenir-dev/tenir --pattern "${asset}" --pattern SHA256SUMS --clobber
  grep " ${asset}\$" SHA256SUMS | shasum -a 256 -c -
  tar -xzf "${asset}"
)
export TENIR_SUITE_TENIR="${TENIR_SUITE_WORK}/release/tenir"
"${TENIR_SUITE_TENIR}" --version | grep -qx "tenir ${version}"
echo "the release's CLI: $("${TENIR_SUITE_TENIR}" --version)"

# The fresh cluster, and the release's image in its registry.
"${suite}/cluster/up.sh"
crane copy "ghcr.io/tenir-dev/tenir:${version}" "localhost:5001/tenir/tenir:${version}"
TENIR_SUITE_IMAGE="localhost:5001/tenir/tenir@$(crane digest "localhost:5001/tenir/tenir:${version}")"
export TENIR_SUITE_IMAGE
echo "the release's image: ${TENIR_SUITE_IMAGE}"

# The gate's two proofs, then every scenario.
cargo test --locked -p tenir-charter --test gate > "${logs}/gate-matrix.log" 2>&1 \
  && echo "PASS the gate's matrix" || echo "FAIL the gate's matrix"
cargo test --locked -p tenir --test verify > "${logs}/gate-command.log" 2>&1 \
  && echo "PASS the gate through tenir verify" || echo "FAIL the gate through tenir verify"
cargo build --quiet --locked -p tenir-suite
target="$(cargo metadata --format-version 1 --no-deps --quiet | grep -o '"target_directory":"[^"]*"' | cut -d'"' -f4)"
status=0
for scenario in $("${target}/debug/tenir-suite" --list); do
  if "${target}/debug/tenir-suite" "${scenario}" > "${logs}/${scenario}.log" 2>&1; then
    echo "PASS ${scenario}"
  else
    echo "FAIL ${scenario}: $(tail -1 "${logs}/${scenario}.log")"
    status=1
  fi
done

# The live tests, on the platform the scenarios left, with the release's CLI
# and image.
TENIR_LIVE_LOGS="${logs}/live" "${suite}/live.sh" || status=1
echo "the logs: ${logs}"
exit "${status}"
