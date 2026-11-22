#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Preflight acceptance: tenir preflight through a read-only
# role on a cluster built by AX's `make e2e-setup`, and on a kind cluster
# created without the Kubernetes features Agent Substrate needs. Each report
# must equal its expected-*.yaml line by line.
#
# usage: suite/preflight/run.sh <kubeconfig of AX's e2e cluster>
# needs: kubectl, jq, cargo, Docker, AX's kind registry at localhost:5001, and
# kind v0.33 or newer for Kubernetes 1.37 nodes, as Agent Substrate v1.0.0
# pins in hack/tools/kind; KIND names it when it is not on PATH.
# It creates and deletes the kind cluster tenir-plain, and never reads or
# writes the default kubeconfig.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
ax_admin=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
kind=${KIND:-kind}
plain="tenir-plain"
# Kubernetes 1.36, the oldest Agent Substrate v1.0.0 supports, where the
# certificate APIs are off unless turned on. On 1.37 they are on by default.
plain_image=kindest/node:v1.36.4@sha256:099e049362a1526b2db71494e1947aae99bd16290d7c895f2b7ea312e3cbfaed
registry=${REGISTRY:-localhost:5001/tenir}

work=$(mktemp -d)
# shellcheck disable=SC2329 # the EXIT trap calls it
cleanup() {
  "$kind" delete cluster --name "$plain" --kubeconfig "$work/plain-admin" > /dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

cargo build --quiet --package tenir --manifest-path "$root/Cargo.toml"
target=$(cargo metadata --format-version 1 --no-deps --manifest-path "$root/Cargo.toml" | jq -r .target_directory)
tenir=$target/debug/tenir

# A kubeconfig for the read-only service account, made from an admin kubeconfig.
read_only() {
  local admin=$1 out=$2 token
  kubectl --kubeconfig "$admin" apply -f "$here/read-only.yaml" > /dev/null
  token=$(kubectl --kubeconfig "$admin" -n tenir-preflight create token tenir-preflight --duration 1h)
  kubectl --kubeconfig "$admin" config view --raw --minify --flatten -o json \
    | jq --arg token "$token" '
        .users = [{name: "tenir-preflight", user: {token: $token}}]
        | .contexts[0].context.user = "tenir-preflight"' > "$out"
  if [ "$(kubectl --kubeconfig "$out" auth can-i create pods --all-namespaces)" != no ]; then
    echo "the read-only kubeconfig can create pods" >&2
    exit 1
  fi
}

# The parts of a JSON report that the expectations name.
summarize() {
  local report=$1 status=$2
  echo "exit: $status"
  jq -r '
    "requirements:",
    (.findings[] | "  \(.pack)/\(.id): \(.status)"),
    "gitops: \(.gitops.engine)",
    "platform: [\([.platform[].name] | join(", "))]",
    "unread: [\([.observed.collection | .. | objects | select(has("unread")) | .source] | join(", "))]"
  ' "$report"
}

failed=0
check() {
  local name=$1 kubeconfig=$2 status
  shift 2
  set +e
  "$tenir" preflight --kubeconfig "$kubeconfig" --json "$@" > "$work/$name.json"
  status=$?
  set -e
  summarize "$work/$name.json" "$status" > "$work/$name.yaml"
  if grep -v '^#' "$here/expected-$name.yaml" | diff -u - "$work/$name.yaml"; then
    echo "ok    $name"
  else
    echo "FAIL  $name"
    failed=1
  fi
}

read_only "$ax_admin" "$work/ax-e2e"
check ax-e2e "$work/ax-e2e" --registry "$registry"

echo "with $("$kind" version)"
"$kind" create cluster --name "$plain" --image "$plain_image" --kubeconfig "$work/plain-admin" --wait 3m > /dev/null 2>&1
read_only "$work/plain-admin" "$work/plain-kind"
check plain-kind "$work/plain-kind"

exit "$failed"
