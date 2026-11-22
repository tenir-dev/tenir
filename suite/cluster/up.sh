#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Creates the suite's kind cluster with Agent Substrate's own script, at the
# release that the agent-substrate pack pins, and runs the Git server that
# Argo CD reads. kind writes the cluster's credentials to whatever file
# KUBECONFIG names, so this script sets its own before anything else.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "${here}/../.." && pwd)"
work="${TENIR_SUITE_WORK:-${root}/suite/.tmp}"
cluster="${TENIR_SUITE_CLUSTER:-tenir-suite}"
mkdir -p "${work}"
export KUBECONFIG="${work}/kubeconfig"

release="$(sed -n 's/^  release: //p' "${root}/packs/agent-substrate/pack.yaml" | head -n 1)"
substrate="${work}/substrate-${release}"
if [[ ! -d "${substrate}/.git" ]]; then
  git clone --quiet --depth 1 --branch "${release}" \
    https://github.com/agent-substrate/substrate.git "${substrate}"
fi
# The script's kind wrapper finds its tools from the working directory.
(cd "${substrate}" && KIND_CLUSTER_NAME="${cluster}" hack/create-kind-cluster.sh)
kubectl config use-context "kind-${cluster}" >/dev/null

if [[ ! -f "${work}/git-admin" ]]; then
  ssh-keygen -q -t ed25519 -N '' -C tenir-suite -f "${work}/git-admin"
fi
kubectl create namespace tenir-suite --dry-run=client -o yaml | kubectl apply -f - >/dev/null
kubectl -n tenir-suite create secret generic git-server-admin \
  --from-file=authorized_key="${work}/git-admin.pub" \
  --dry-run=client -o yaml | kubectl apply -f - >/dev/null
kubectl apply -f "${here}/git-server.yaml"
kubectl -n tenir-suite rollout status deployment/git-server --timeout=5m

echo "The suite's cluster is up: KUBECONFIG=${KUBECONFIG}, context kind-${cluster}"
