#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# The full acceptance run of a release: the gate's two proofs first, then a
# fresh kind cluster with the release's artifacts only, every scenario in one
# go, each into its own log, and the live tests (suite/live.sh) on the
# platform the scenarios left. The release's CLI, checked against its
# SHA256SUMS, is the one the scenarios run; the release's image, copied by
# digest into the kind registry, is the one the cluster's Jobs run. The suite
# itself is built from the release's tag. Any failed proof fails the run.
# The logs are checked with Tenir's secret filter before the run ends, so
# that they can be kept.
#
# usage: suite/acceptance.sh v0.4.1 [--only gate]
#   --only gate   run the gate's two proofs and stop: no cluster, no release.
# env:   TENIR_ACCEPTANCE_LOGS    where the logs go (default: the work
#                                 directory's logs-<version>).
#        TENIR_ACCEPTANCE_IMAGES  OCI layouts from the pack-export workflow,
#                                 run with release=<version>, for a machine
#                                 that cannot read ghcr.io/tenir-dev:
#                                 gh run download <run> -n pack-images -D <dir>
# needs: what suite/cluster/up.sh needs, gh signed in to read the release,
#        and either crane signed in to ghcr.io or TENIR_ACCEPTANCE_IMAGES.
set -euo pipefail
tag="${1:?the release tag, such as v0.4.1}"
only="${3:-}"
[[ "${2:-}" == "--only" || -z "${2:-}" ]] || { echo "unknown option ${2}"; exit 2; }
version="${tag#v}"
suite="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "${suite}/.." && pwd)"
[[ "$(git -C "${root}" rev-parse HEAD)" == "$(git -C "${root}" rev-parse "${tag}^{commit}")" ]] \
  || { echo "check out ${tag} first: the suite is built from the release's tag"; exit 2; }
export TENIR_SUITE_WORK="${TENIR_SUITE_WORK:-${suite}/.tmp-acceptance}"
export TENIR_SUITE_CLUSTER="${TENIR_SUITE_CLUSTER:-tenir-acceptance}"
export TENIR_SUITE_CONTEXT="kind-${TENIR_SUITE_CLUSTER}"
logs="${TENIR_ACCEPTANCE_LOGS:-${TENIR_SUITE_WORK}/logs-${version}}"
mkdir -p "${logs}" "${TENIR_SUITE_WORK}/release"
status=0

# The gate's two proofs. They need no cluster, so they come first.
if cargo test --locked -p tenir-charter --test gate > "${logs}/gate-matrix.log" 2>&1; then
  echo "PASS the gate's matrix"
else
  echo "FAIL the gate's matrix"
  status=1
fi
if cargo test --locked -p tenir --test verify > "${logs}/gate-command.log" 2>&1; then
  echo "PASS the gate through tenir verify"
else
  echo "FAIL the gate through tenir verify"
  status=1
fi
cargo build --quiet --locked -p tenir-suite
target="$(cargo metadata --format-version 1 --no-deps --quiet | grep -o '"target_directory":"[^"]*"' | cut -d'"' -f4)"
check_logs() {
  "${target}/debug/tenir-suite" --check-logs "${logs}" || status=1
  echo "the logs: ${logs}"
}
if [[ "${only}" == "gate" ]]; then
  check_logs
  exit "${status}"
fi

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

# The fresh cluster, and the release's image in its registry, under the
# digest the release's notes name.
"${suite}/cluster/up.sh"
named="$(gh release view "${tag}" --repo tenir-dev/tenir --json body -q .body | grep -o 'sha256:[0-9a-f]\{64\}' | head -1)"
[[ -n "${named}" ]] || { echo "the release's notes name no image digest"; exit 1; }
if crane digest "ghcr.io/tenir-dev/tenir:${version}" > /dev/null 2>&1; then
  crane copy "ghcr.io/tenir-dev/tenir:${version}" "localhost:5001/tenir/tenir:${version}"
else
  [[ -d "${TENIR_ACCEPTANCE_IMAGES:-}" ]] \
    || { echo "ghcr.io/tenir-dev cannot be read here: set TENIR_ACCEPTANCE_IMAGES to the pack-export artifact"; exit 2; }
  "${suite}/cluster/load-images.sh" "${TENIR_ACCEPTANCE_IMAGES}" localhost:5001/tenir
fi
loaded="$(crane digest "localhost:5001/tenir/tenir:${version}")"
[[ "${loaded}" == "${named}" ]] \
  || { echo "the image in the kind registry is ${loaded}, the release names ${named}"; exit 1; }
export TENIR_SUITE_IMAGE="localhost:5001/tenir/tenir@${loaded}"
echo "the release's image: ${TENIR_SUITE_IMAGE}"

# Every scenario, each into its own log.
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
check_logs
exit "${status}"
