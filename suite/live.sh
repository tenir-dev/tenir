#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# The live tests: every test under crates/*/tests that is ignored as live,
# run against the suite's cluster with its variables set, one log each. The
# cluster must hold a platform, as it does after the suite's scenarios;
# suite/acceptance.sh calls this after them. A test that is not given a
# variable it needs fails, and so does this script.
#
# usage: suite/live.sh [<test> ...]      every live test, or those named
# env:   TENIR_SUITE_WORK and TENIR_SUITE_CLUSTER, as suite/run.sh sets them;
#        TENIR_SUITE_IMAGE, the Tenir image the cluster's Jobs run (built
#        from this checkout by suite/cluster/image.sh when not set);
#        TENIR_SUITE_TENIR, the tenir CLI (this checkout's when not set);
#        TENIR_LIVE_LOGS, where the logs go (default: the work directory);
#        TENIR_LIVE_AX_PORT, the local port of AX's port-forward (default
#        18080), when another process holds that one;
#        TENIR_CONTRACT_REPOSITORY, TENIR_CONTRACT_APP_ID,
#        TENIR_CONTRACT_INSTALLATION, TENIR_CONTRACT_KEY_FILE and
#        TENIR_CONTRACT_VERIFY_APP_ID, for the GitHub host's contract test.
#
# The contract test runs against a record repository on GitHub with the
# gate's apps (`docs/guides/gate-setup.md`), and only when all five
# TENIR_CONTRACT_* variables are set; without them it is reported not run.
# It closes the pull request it opens and deletes its branch, one of its
# own each run (crates/tenir-githost/tests/contract.rs says how).
# `suite/live.sh contract` runs it alone, with no cluster.
set -euo pipefail

suite="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "${suite}/.." && pwd)"
work="${TENIR_SUITE_WORK:-${suite}/.tmp}"
cluster="${TENIR_SUITE_CLUSTER:-tenir-suite}"
context="kind-${cluster}"
registry=localhost:5001
logs="${TENIR_LIVE_LOGS:-${work}/live}"
ax_port="${TENIR_LIVE_AX_PORT:-18080}"
export KUBECONFIG="${work}/kubeconfig"
mkdir -p "${logs}"
cd "${root}"

# A Python image, pinned: the workload the run, scenario and engine tests
# place runs python3. It is python:3.12-slim.
python_upstream="docker.io/library/python:3.12-slim@sha256:5e2bdb1b0d542d5039cffb8181c65930093949194a65c365dfb1b0fe13a4fa5b"

pids=()
# shellcheck disable=SC2329 # the trap below calls it
cleanup() {
  # macOS's bash 3.2 takes an empty array as unset under set -u.
  for pid in ${pids[@]+"${pids[@]}"}; do kill "${pid}" 2>/dev/null || true; done
  if [[ -n "${record:-}" ]]; then rm -rf "${record}"; fi
}
trap cleanup EXIT

# Forwards a local port to a service in the cluster, in the background, and
# waits until it answers.
forward() {
  local namespace=$1 service=$2 local=$3 remote=$4
  kubectl --context "${context}" -n "${namespace}" port-forward "svc/${service}" "${local}:${remote}" \
    > "${logs}/.forward-${service}.log" 2>&1 &
  pids+=("$!")
  for _ in $(seq 1 50); do
    if grep -q 'Forwarding from' "${logs}/.forward-${service}.log"; then return 0; fi
    sleep 0.2
  done
  echo "the port-forward to ${namespace}/${service} did not start" >&2
  cat "${logs}/.forward-${service}.log" >&2
  return 1
}

# The contract test reaches GitHub with the gate's app and needs no
# cluster: named alone, it runs without one.
if [[ "$*" == contract ]]; then
  tests=()
else
  echo "the cluster: ${context}"
  kubectl --context "${context}" get namespace ax-system tenir-system >/dev/null

  # The images.
  tenir="${TENIR_SUITE_TENIR:-}"
  if [[ -z "${tenir}" ]]; then
    cargo build --quiet --locked -p tenir
    tenir="$(cargo metadata --format-version 1 --no-deps --quiet | grep -o '"target_directory":"[^"]*"' | cut -d'"' -f4)/debug/tenir"
  fi
  image="${TENIR_SUITE_IMAGE:-$("${suite}/cluster/image.sh")}"
  docker build --quiet -t "${registry}/tenir/samples/echo:suite" fixtures/agents/echo >/dev/null
  docker push --quiet "${registry}/tenir/samples/echo:suite" >/dev/null
  echo_image="${registry}/tenir/samples/echo@$(crane digest "${registry}/tenir/samples/echo:suite")"
  # The same image, by its digest, from whichever registry gives it: each
  # limits what one address may read.
  copied=""
  for library in docker.io/library public.ecr.aws/docker/library mirror.gcr.io/library; do
    if crane copy "${library}/${python_upstream#docker.io/library/}" "${registry}/tenir/samples/python:3.12-slim" >/dev/null; then
      copied=yes
      break
    fi
  done
  [[ -n "${copied}" ]] || { echo "no registry gives the image ${python_upstream}" >&2; exit 1; }
  python_image="${registry}/tenir/samples/python@${python_upstream#*@}"
  pinned="$(sed -n 's/^  runnerLayer: //p' packs/ax/pack.yaml)"
  tagged="${pinned%@*}"
  runner="${registry}/tenir/ax-runner-layer:${tagged##*:}@${pinned#*@}"
  # The suite copies a pack's image by its digest, and gives it no tag.
  crane digest "${registry}/tenir/ax-runner-layer@${pinned#*@}" >/dev/null 2>&1 \
    || { echo "the runner layer ${pinned} is not in ${registry}/tenir: run the suite's scenarios first" >&2; exit 1; }
  # The wrapped image, and the original it was made from: the Python image
  # for this machine's architecture, pinned, as the record names it.
  made="$("${tenir}" wrap --runner "${runner}" --to "${registry}/tenir" --json "${python_image}")"
  wrapped="$(jq -r .wrapped <<<"${made}")"
  python_image="$(jq -r .original <<<"${made}")"
  # A worker of Agent Substrate fetches a run's image from its own pod, where
  # localhost is the pod: it needs the registry's address on the cluster's
  # network.
  inside="$("${suite}/cluster/registry-address.sh" "${cluster}")"
  wrapped="${inside}/${wrapped#*/}"
  echo "the Tenir image: ${image}"
  echo "the Python image: ${python_image}, wrapped as ${wrapped}"
  echo "the echo image: ${echo_image}"

  # AX, and the record the cluster was built from.
  forward ax-system ax-server "${ax_port}" 8080
  ax="http://127.0.0.1:${ax_port}"
  forward tenir-suite git-server 23231 23231
  record="$(mktemp -d)"
  GIT_SSH_COMMAND="ssh -i ${work}/git-admin -o IdentitiesOnly=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR" \
    git clone --quiet "ssh://git@127.0.0.1:23231/record.git" "${record}/record"
  platforms=("${record}"/record/platform/*/platform.yaml)
  record_cluster="$(basename "$(dirname "${platforms[0]}")")"
  echo "the record: cluster ${record_cluster} at $(git -C "${record}/record" rev-parse --short HEAD)"

  cluster_env=(TENIR_TEST_KUBECONFIG="${KUBECONFIG}" TENIR_TEST_CONTEXT="${context}")
  wrap_env=(TENIR_TEST_REGISTRY_PATH="${registry}/tenir" TENIR_TEST_WRAP_ENDPOINT="${registry}=http://kind-registry:5000")
  # A charter whose tasks run names the registry so too. The trial's Jobs
  # reach it there, and the declared image, named as this machine names it, by
  # the registry's name in the cluster.
  charter_env=(TENIR_TEST_REGISTRY_PATH="${inside}/tenir"
    TENIR_TEST_WRAP_ENDPOINT="${registry}=http://kind-registry:5000,${inside}=http://${inside}"
    TENIR_TEST_HOST_ENDPOINT="${inside}=http://${registry}")
  placed_env=(TENIR_TEST_AX="${ax}" TENIR_TEST_TENIR_IMAGE="${image}"
    TENIR_TEST_WRAPPED_IMAGE="${wrapped}" TENIR_TEST_WORKLOAD_IMAGE="${python_image}")

  # Each live test, the crate and file it is in, and its variables.
  tests=(
    "registry|tenir-oci|registry|TENIR_TEST_REGISTRY=${registry}"
    "inspect|tenir-oci|inspect|TENIR_TEST_REGISTRY=${registry}"
    "wrap|tenir-oci|wrap|TENIR_TEST_REGISTRY=${registry}"
    "writer|tenir-cluster|writer|TENIR_TEST_KUBECONFIG=${KUBECONFIG}"
    "ax|tenir-ax|live|TENIR_TEST_AX=${ax}"
    "substrate|tenir-substrate|live|TENIR_TEST_AX=${ax} TENIR_TEST_KUBECONFIG=${KUBECONFIG}"
    "platform|tenir-keeper|live|${cluster_env[*]} TENIR_TEST_AX=${ax} TENIR_TEST_RECORD=${record}/record TENIR_TEST_CLUSTER=${record_cluster}"
    "ax_sync|tenir-keeper|ax_sync_live|TENIR_TEST_AX=${ax}"
    "run|tenir-keeper|run_live|${cluster_env[*]} TENIR_TEST_AX=${ax}"
    "scenario|tenir-keeper|scenario_live|${cluster_env[*]} ${placed_env[*]}"
    "scenario_command|tenir-keeper|scenario_command_live|${cluster_env[*]} TENIR_TEST_TENIR_IMAGE=${image}"
    "runs|tenir-keeper|runs_live|${cluster_env[*]} ${placed_env[*]}"
    "run_checks|tenir-keeper|run_checks_live|${cluster_env[*]} ${placed_env[*]}"
    "run_room|tenir-keeper|run_room_live|${cluster_env[*]} ${placed_env[*]}"
    "schedule|tenir-keeper|schedule_live|${cluster_env[*]} ${placed_env[*]}"
    "wrap_job|tenir-keeper|wrap_job|${cluster_env[*]} TENIR_TEST_TENIR_IMAGE=${image} TENIR_TEST_WRAP_IMAGE=${python_image} TENIR_TEST_WRAP_RUNNER=${runner} TENIR_TEST_WRAP_TO=${registry}/tenir ${wrap_env[*]}"
    "accept|tenir-keeper|accept_live|${cluster_env[*]} TENIR_TEST_AX=${ax} TENIR_TEST_TENIR_IMAGE=${image} TENIR_TEST_WORKLOAD_IMAGE=${echo_image} ${charter_env[*]}"
    "trial|tenir-keeper|trial_live|${cluster_env[*]} TENIR_TEST_AX=${ax} TENIR_TEST_TENIR_IMAGE=${image} TENIR_TEST_TRIAL_IMAGE=${echo_image} ${charter_env[*]}"
    "engine|tenir-keeper|engine_live|${cluster_env[*]} TENIR_TEST_TENIR_IMAGE=${image} TENIR_TEST_WORKLOAD_IMAGE=${python_image}"
  )
fi

# Several tests make and remove the same namespaces, such as a team's runs
# namespace, so each starts once no namespace is still being removed. A
# namespace being removed has its deletion time at once, and its phase only
# when the namespace controller gets to it.
settled() {
  local removing
  for _ in $(seq 1 90); do
    removing="$(kubectl --context "${context}" get namespaces \
      -o jsonpath='{range .items[?(@.metadata.deletionTimestamp)]}{.metadata.name}{" "}{end}')"
    if [[ -z "${removing}" ]]; then
      return 0
    fi
    sleep 2
  done
  echo "namespaces are still being removed after three minutes" >&2
  return 1
}

# Why a test failed, in one line: what its panic said, which stands under the
# line that says where, or its first error, or its last word.
why() {
  local said
  said="$(grep -m1 -A1 'panicked at' "$1" | tail -n1 || true)"
  [[ -n "${said}" ]] || said="$(grep -m1 error "$1")" || said="$(tail -n1 "$1")"
  echo "${said}"
}

contract=(TENIR_CONTRACT_REPOSITORY TENIR_CONTRACT_APP_ID TENIR_CONTRACT_INSTALLATION
  TENIR_CONTRACT_KEY_FILE TENIR_CONTRACT_VERIFY_APP_ID)
missing=()
for var in "${contract[@]}"; do
  [[ -n "${!var:-}" ]] || missing+=("${var}")
done
# Whether a test is one this run takes: every test, or those named.
chosen() {
  [[ ${#names[@]} -eq 0 ]] || printf '%s\n' "${names[@]}" | grep -qx "$1"
}
names=("$@")

# The test binaries, built before any test runs, a crate at a time: cargo
# builds a crate's binaries side by side, where a test built as its turn
# comes waits for the one before. Each crate is built on its own, as its
# tests run, so that cargo resolves the same features and builds nothing
# again. A binary that does not build fails its test below, as before.
builds=()
for entry in ${tests[@]+"${tests[@]}"}; do
  IFS='|' read -r name crate file _ <<<"${entry}"
  if chosen "${name}"; then builds+=("${crate}|${file}"); fi
done
if chosen contract && [[ ${#missing[@]} -eq 0 ]]; then builds+=("tenir-githost|contract"); fi
crates=()
for build in ${builds[@]+"${builds[@]}"}; do
  [[ " ${crates[*]-} " == *" ${build%%|*} "* ]] || crates+=("${build%%|*}")
done
for crate in ${crates[@]+"${crates[@]}"}; do
  targets=()
  for build in "${builds[@]}"; do
    if [[ "${build%%|*}" == "${crate}" ]]; then targets+=(--test "${build#*|}"); fi
  done
  cargo test --locked --no-run -p "${crate}" "${targets[@]}" > "${logs}/.build-${crate}.log" 2>&1 || true
done

status=0
for entry in ${tests[@]+"${tests[@]}"}; do
  IFS='|' read -r name crate file vars <<<"${entry}"
  if [[ $# -gt 0 ]] && ! printf '%s\n' "$@" | grep -qx "${name}"; then
    continue
  fi
  settled
  # shellcheck disable=SC2086 # vars is a list of NAME=value words without spaces
  if env ${vars} cargo test --locked -p "${crate}" --test "${file}" -- --ignored --nocapture --test-threads 1 \
    > "${logs}/${name}.log" 2>&1; then
    echo "PASS live ${name} (${crate} tests/${file}.rs)"
  else
    echo "FAIL live ${name} (${crate} tests/${file}.rs): $(why "${logs}/${name}.log")"
    status=1
  fi
done
if [[ $# -gt 0 ]] && ! printf '%s\n' "$@" | grep -qx contract; then
  :
elif [[ ${#missing[@]} -gt 0 ]]; then
  echo "NOT RUN live contract (tenir-githost tests/contract.rs): it needs the gate's GitHub app and a record repository (docs/guides/gate-setup.md); not set: ${missing[*]}"
elif cargo test --locked -p tenir-githost --test contract -- --ignored --nocapture --test-threads 1 \
  > "${logs}/contract.log" 2>&1; then
  echo "PASS live contract (tenir-githost tests/contract.rs) on ${TENIR_CONTRACT_REPOSITORY}: $(grep -m1 'closed pull request' "${logs}/contract.log" || true)"
else
  echo "FAIL live contract (tenir-githost tests/contract.rs): $(why "${logs}/contract.log")"
  status=1
fi
echo "the logs: ${logs}"
exit "${status}"
