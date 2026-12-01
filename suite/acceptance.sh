#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# The full acceptance run of a release: the gate's two proofs first, then a
# fresh kind cluster with the release's artifacts only, every scenario of a
# full run in one go, each into its own log, the live tests (suite/live.sh)
# on the platform the scenarios left, then the console scenario, which a
# full run leaves out because it drives Chrome, and last the onboarding test
# (suite/onboard.sh): the release's install line and tenir onboard on a kind
# cluster of their own, to the sample task kept. The release's CLI, checked
# against its SHA256SUMS, is the one the scenarios run, the console's
# included; the release's image, copied by digest into the kind registry, is
# the one the cluster's Jobs run. The suite itself is built from the
# release's commit. Any failed proof fails the run. The logs are checked
# with Tenir's secret filter before the run ends, so that they can be kept.
#
# A release is tried before its tag as a candidate: a manual run of the
# release workflow with candidate set, on the commit the tag will name, keeps
# the files the release would publish and its image as artifacts.
# --candidate names that run, and its files and image stand for the
# release's.
#
# The run has four parts, which can run on two machines, and at different
# times. The cluster part needs a kernel that counts memory pressure (PSI),
# for two scenarios, and no key: the suite workflow runs it on GitHub's
# runner. The contract and onboarding parts need the keys and the onboarding
# test's seed, so they run where those are.
#
# usage: suite/acceptance.sh v0.7.0 [--candidate <run>] [--only <part>]... [--except cluster]
#   --candidate <run>  the ID of a manual run of the release workflow, with
#                      candidate set, on the commit checked out here.
#   --only <part>      the part named, or the parts, given more than once:
#     gate             the gate's two proofs: no cluster, no release;
#     cluster          every scenario of a full run, the live tests but the
#                      contract test, and the console scenario. It stops
#                      before the scenarios when a node's kernel has no
#                      memory pressure counters;
#     contract         the live contract test, which reaches GitHub with the
#                      gate's app and needs no cluster;
#     onboarding       the onboarding test.
#   --except cluster   every part but the cluster.
#   Without either, every part, in that order.
# env:   TENIR_ACCEPTANCE_LOGS    where the logs go (default: the work
#                                 directory's logs-<version>).
#        TENIR_ACCEPTANCE_SCENARIOS  the scenarios to run instead of every
#                                 one, separated by spaces, to rehearse: a
#                                 run with it is no acceptance, and ends with
#                                 3 when nothing failed.
#        TENIR_ACCEPTANCE_IMAGES  OCI layouts from the pack-export workflow,
#                                 run with release=<version>, for a machine
#                                 that cannot read ghcr.io/tenir-dev:
#                                 gh run download <run> -n pack-images -D <dir>
#        TENIR_SUITE_CHROME       the Chrome binary the console scenario
#                                 drives (default: macOS's Google Chrome).
#        TENIR_ONBOARD_SEED       the onboarding test's seed, and
#        TENIR_ONBOARD_RESET      its record, owner/name, which the test
#                                 resets: suite/onboard.sh says how.
#        TENIR_ONBOARD_WHERE      the cluster, the registry and the bucket
#                                 of the onboarding test, as the words
#                                 suite/onboard.sh takes for them, such as
#                                 --stand-ins --until install
#        TENIR_IMAGE_REPOSITORY   with --candidate, for the onboarding test:
#                                 a repository that the gate's runner can
#                                 pull and this machine can push to. The
#                                 candidate's image goes there under its
#                                 version, by its digest.
#        TENIR_CONTRACT_*         the live contract test's, as suite/live.sh
#                                 says; without them it is not run.
# needs: what suite/cluster/up.sh needs, gh signed in to read the release
#        or the candidate's run, either crane signed in to ghcr.io or
#        TENIR_ACCEPTANCE_IMAGES, Chrome, and the onboarding test's seed and
#        record, whose opening comment in suite/onboard.sh says what else it
#        reads.
set -euo pipefail
tag="${1:?the release tag, such as v0.7.0}"
shift
candidate="" only="" except=""
while (($#)); do
  case "$1:${2:-}" in
  --candidate:?*) candidate="$2" ;;
  --only:gate | --only:cluster | --only:contract | --only:onboarding) only+=" $2" ;;
  --except:cluster) except=cluster ;;
  *)
    echo "unknown option: $*"
    exit 2
    ;;
  esac
  shift 2
done
if [[ -n "${only}" && -n "${except}" ]]; then
  echo "--only and --except do not go together"
  exit 2
fi
parts="${only:- gate cluster contract onboarding}"
[[ -z "${except}" ]] || parts=" gate contract onboarding"
# Whether this run takes a part.
has() { [[ "${parts} " == *" $1 "* ]]; }
version="${tag#v}"
suite="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "${suite}/.." && pwd)"
repository=tenir-dev/tenir
registry="localhost:${KIND_REGISTRY_PORT:-5001}"
# A rehearsal's scenarios, as one string: macOS's bash 3.2 takes an empty
# array as unset under set -u.
read -r -a rehearsed <<<"${TENIR_ACCEPTANCE_SCENARIOS:-}"
rehearsal="${rehearsed[*]-}"
export TENIR_SUITE_WORK="${TENIR_SUITE_WORK:-${suite}/.tmp-acceptance}"
export TENIR_SUITE_CLUSTER="${TENIR_SUITE_CLUSTER:-tenir-acceptance}"
export TENIR_SUITE_CONTEXT="kind-${TENIR_SUITE_CLUSTER}"
logs="${TENIR_ACCEPTANCE_LOGS:-${TENIR_SUITE_WORK}/logs-${version}}"
release="${TENIR_SUITE_WORK}/release"
images="${TENIR_SUITE_WORK}/images"
mkdir -p "${logs}"
status=0

# The commit the suite is built from: the release's tag, or the candidate's.
head="$(git -C "${root}" rev-parse HEAD)"
if [[ -n "${candidate}" ]]; then
  read -r sha workflow event conclusion < <(gh run view "${candidate}" --repo "${repository}" \
    --json headSha,workflowName,event,conclusion -q '"\(.headSha) \(.workflowName) \(.event) \(.conclusion)"') || true
  [[ "${workflow:-} ${event:-}" == "release workflow_dispatch" ]] \
    || { echo "run ${candidate} is no manual run of the release workflow"; exit 2; }
  [[ "${conclusion:-}" == success ]] || { echo "run ${candidate} ended with ${conclusion:-no conclusion}"; exit 2; }
  [[ "${sha:-}" == "${head}" ]] || { echo "check out ${sha:-its commit} first: the suite is built from the candidate's commit"; exit 2; }
  crate="$(sed -n 's/^version = "\(.*\)"$/\1/p' "${root}/Cargo.toml" | head -n 1)"
  [[ "${crate}" == "${version}" ]] || { echo "the candidate's commit is version ${crate}, not ${version}"; exit 2; }
  echo "the candidate: run ${candidate} of the release workflow, on ${sha}"
else
  [[ "${head}" == "$(git -C "${root}" rev-parse "${tag}^{commit}")" ]] \
    || { echo "check out ${tag} first: the suite is built from the release's tag"; exit 2; }
fi

# The gate's two proofs. They need no cluster.
gate() {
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
}
if has gate; then gate; fi
# The suite runs the keeper in its own process, so it is built with
# optimisations: the suite profile, in the workspace's Cargo.toml.
cargo build --quiet --locked --profile suite -p tenir-suite
target="$(cargo metadata --format-version 1 --no-deps --quiet | grep -o '"target_directory":"[^"]*"' | cut -d'"' -f4)"
tenir_suite="${target}/suite/tenir-suite"
finish() {
  "${tenir_suite}" --check-logs "${logs}" || status=1
  echo "the logs: ${logs}"
  if [[ -n "${rehearsal}" ]] && ((status == 0)); then
    echo "NOT AN ACCEPTANCE: a rehearsal of ${rehearsal}, not every scenario"
    status=3
  fi
  exit "${status}"
}
# The gate's proofs and the contract test need no release; the cluster and
# the onboarding test run the release's CLI and image.
if has cluster || has onboarding; then
  # The release's files: its archives and SHA256SUMS, or the candidate's.
  rm -rf "${release}" "${images}"
  mkdir -p "${release}"
  os="$(uname -s | tr '[:upper:]' '[:lower:]')"
  arch="$(uname -m)"
  case "${arch}" in x86_64) arch=amd64 ;; aarch64) arch=arm64 ;; esac
  asset="tenir-${version}-${os}-${arch}.tar.gz"
  if [[ -n "${candidate}" ]]; then
    gh run download "${candidate}" --repo "${repository}" -n candidate -D "${release}"
    gh run download "${candidate}" --repo "${repository}" -n image -D "${images}"
  else
    (cd "${release}" && gh release download "${tag}" --repo "${repository}" --pattern "${asset}" --pattern SHA256SUMS)
  fi
  (
    cd "${release}"
    grep " ${asset}\$" SHA256SUMS | shasum -a 256 -c -
    mkdir cli
    tar -xzf "${asset}" -C cli
  )
  export TENIR_SUITE_TENIR="${release}/cli/tenir"
  "${TENIR_SUITE_TENIR}" --version | grep -qx "tenir ${version}"
  echo "the release's CLI: $("${TENIR_SUITE_TENIR}" --version)"

  # The image's digest: the one the release's notes name, or the candidate's.
  if [[ -n "${candidate}" ]]; then
    layout="${images}/tenir-${version}"
    named="$(sed -n 's/.*@\(sha256:[0-9a-f]\{64\}\)$/\1/p' "${layout}/REFERENCE")"
  else
    named="$(gh release view "${tag}" --repo "${repository}" --json body -q .body | grep -o 'sha256:[0-9a-f]\{64\}' | head -1)"
  fi
  [[ -n "${named}" ]] || { echo "no digest is named for the release's image"; exit 1; }
fi

# One scenario, into its own log. Each line of the log starts with the time
# it was printed, and the result says how long the scenario took, so that
# the run shows where its time goes.
stamp() {
  while IFS= read -r line || [[ -n "${line}" ]]; do
    printf '%s %s\n' "$(date -u +%H:%M:%S)" "${line}"
  done
}
took() {
  local seconds=$(($(date +%s) - $1))
  printf '%dm%02ds' $((seconds / 60)) $((seconds % 60))
}
# A scenario the suite does not run on this machine, its status 3, fails the
# acceptance too: a release needs every scenario run.
scenario() {
  local began code=0
  began="$(date +%s)"
  "${tenir_suite}" "$1" 2>&1 | stamp > "${logs}/$1.log" || code=$?
  case "${code}" in
  0) echo "PASS $1 in $(took "${began}")" ;;
  3)
    echo "NOT RUN $1: $(tail -1 "${logs}/$1.log")"
    status=1
    ;;
  *)
    echo "FAIL $1 in $(took "${began}"): $(tail -1 "${logs}/$1.log")"
    status=1
    ;;
  esac
}

# The cluster half: a fresh cluster, the release's image in its registry
# under the digest named above, every scenario of a full run, the live tests
# on the platform they left, then the console, which builds a platform of
# its own. The contract test needs a key and no cluster, so it is a part of
# its own.
cluster() {
  "${suite}/cluster/up.sh"
  # Two scenarios need every node's kernel to count memory pressure (PSI),
  # and a release needs every scenario run, so a cluster without it stops
  # here rather than after the others.
  local node nodes lacking=""
  if [[ -z "${rehearsal}" ]]; then
    nodes="$(docker ps --filter "label=io.x-k8s.kind.cluster=${TENIR_SUITE_CLUSTER}" --format '{{.Names}}')"
    if [[ -z "${nodes}" ]]; then
      echo "FAIL the scenarios: Docker runs no node of the kind cluster ${TENIR_SUITE_CLUSTER}, so no kernel could be read"
      status=1
      return
    fi
    for node in ${nodes}; do
      docker exec "${node}" test -r /proc/pressure/memory || lacking+=" ${node}"
    done
    if [[ -n "${lacking}" ]]; then
      echo "FAIL the scenarios: the kernel of${lacking} has no memory pressure counters (PSI), which conflict-allocation and engine-eval need"
      status=1
      return
    fi
  fi
  if [[ -n "${candidate}" ]]; then
    "${suite}/cluster/load-images.sh" "${images}" "${registry}/tenir"
  elif crane digest "ghcr.io/tenir-dev/tenir:${version}" > /dev/null 2>&1; then
    crane copy "ghcr.io/tenir-dev/tenir:${version}" "${registry}/tenir/tenir:${version}"
  else
    [[ -d "${TENIR_ACCEPTANCE_IMAGES:-}" ]] \
      || { echo "ghcr.io/tenir-dev cannot be read here: set TENIR_ACCEPTANCE_IMAGES to the pack-export artifact"; exit 2; }
    "${suite}/cluster/load-images.sh" "${TENIR_ACCEPTANCE_IMAGES}" "${registry}/tenir"
  fi
  local loaded
  loaded="$(crane digest "${registry}/tenir/tenir:${version}")"
  [[ "${loaded}" == "${named}" ]] \
    || { echo "the image in the kind registry is ${loaded}, the release names ${named}"; exit 1; }
  export TENIR_SUITE_IMAGE="${registry}/tenir/tenir@${loaded}"
  echo "the release's image: ${TENIR_SUITE_IMAGE}"

  local name chosen="${rehearsal}"
  [[ -n "${chosen}" ]] || chosen="$("${tenir_suite}" --list | tr '\n' ' ')"
  # shellcheck disable=SC2086 # chosen is a list of scenario names
  for name in ${chosen}; do
    scenario "${name}"
  done
  TENIR_LIVE_LOGS="${logs}/live" env -u TENIR_CONTRACT_REPOSITORY "${suite}/live.sh" || status=1
  scenario console
}

# The onboarding a new person makes, as suite/onboard.sh runs it: the
# release's install line, then tenir onboard to the sample task kept. It
# resets the record that TENIR_ONBOARD_RESET names, and without it does not
# start. A run that could not start fails the acceptance too. A candidate's
# files are served from this machine, and its image goes to
# TENIR_IMAGE_REPOSITORY, where the gate's runner pulls it.
onboarding() {
  local began code=0 served=()
  began="$(date +%s)"
  if [[ -n "${candidate}" ]]; then
    if [[ -z "${TENIR_IMAGE_REPOSITORY:-}" ]]; then
      echo "NOT RUN onboarding: a candidate's image needs TENIR_IMAGE_REPOSITORY, a repository that the gate's runner can pull"
      status=1
      return
    fi
    crane push "${images}/tenir-${version}" "${TENIR_IMAGE_REPOSITORY}:${version}" > "${logs}/candidate-image.log" 2>&1
    local pushed
    pushed="$(crane digest "${TENIR_IMAGE_REPOSITORY}:${version}")"
    if [[ "${pushed}" != "${named}" ]]; then
      echo "FAIL onboarding: the candidate's image arrived in ${TENIR_IMAGE_REPOSITORY} as ${pushed}, not ${named}"
      status=1
      return
    fi
    echo "the candidate's image: ${TENIR_IMAGE_REPOSITORY}:${version}@${pushed}"
    served=(TENIR_ONBOARD_RELEASE_DIR="${release}")
  fi
  # shellcheck disable=SC2086 # TENIR_ONBOARD_WHERE is the test's words, split on purpose
  env ${served[@]+"${served[@]}"} TENIR_ONBOARD_VERSION="${version}" TENIR_ONBOARD_LOGS="${logs}/onboard" \
    TENIR_SUITE_BIN="${tenir_suite}" \
    "${suite}/onboard.sh" ${TENIR_ONBOARD_RESET:+--reset "${TENIR_ONBOARD_RESET}"} ${TENIR_ONBOARD_WHERE:-} \
    > "${logs}/onboard.log" 2>&1 || code=$?
  case "${code}" in
  0) echo "PASS onboarding in $(took "${began}")" ;;
  2)
    echo "NOT RUN onboarding: $(grep -m 1 'NOT STARTED: ' "${logs}/onboard.log" | sed 's/.*NOT STARTED: //')"
    status=1
    ;;
  *)
    echo "FAIL onboarding in $(took "${began}"): $(grep -m 1 '] FAIL ' "${logs}/onboard.log" | sed 's/.*] FAIL //')"
    status=1
    ;;
  esac
}

if has cluster; then cluster; fi
# The live contract test reaches GitHub with the gate's app, and needs no
# cluster.
if has contract; then
  TENIR_LIVE_LOGS="${logs}/live" "${suite}/live.sh" contract || status=1
fi
if has onboarding; then onboarding; fi
finish
