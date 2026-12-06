#!/usr/bin/env bash
# The kind cluster as the suite makes it (suite/cluster/up.sh): Agent
# Substrate's own script at the release the pack pins, then the S3 store its
# snapshots go to. Not the suite's Git server, which these checks do not need.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "${here}/../../.." && pwd)"
work="${TENIR_SUITE_WORK:-${root}/suite/.tmp}"
cluster="${TENIR_SUITE_CLUSTER:-tenir-suite}"
mkdir -p "${work}"
export KUBECONFIG="${work}/kubeconfig"
release="$(sed -n 's/^  release: //p' "${root}/packs/agent-substrate/pack.yaml" | head -n 1)"
substrate="${work}/substrate-${release}"
if [[ ! -d "${substrate}/.git" ]]; then
  git clone --quiet --depth 1 --branch "${release}" https://github.com/agent-substrate/substrate.git "${substrate}"
fi
git -C "${substrate}" log -1 --format='Agent Substrate %H (%D)'
(cd "${substrate}" && KIND_CLUSTER_NAME="${cluster}" hack/create-kind-cluster.sh)
kubectl config use-context "kind-${cluster}" >/dev/null
"${root}/suite/cluster/s3.sh" up kind "${work}"
kubectl version
kubectl get nodes -o wide
