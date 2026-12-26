#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# What the suite's clusters without Agent Substrate have in common, for
# models-up.sh and services-up.sh, which source it: where the suite keeps its
# files, the local registry kind-registry, and the Git server that Argo CD
# reads. KIND_REGISTRY_PORT, KIND_EXPERIMENTAL_DOCKER_NETWORK, TENIR_SUITE_WORK
# and TENIR_SUITE_CLUSTER are read as suite/cluster/up.sh reads them.

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "${here}/../.." && pwd)"
work="${TENIR_SUITE_WORK:-${root}/suite/.tmp}"
cluster="${TENIR_SUITE_CLUSTER:-tenir-suite}"
network="${KIND_EXPERIMENTAL_DOCKER_NETWORK:-kind}"
registry=kind-registry
[[ "${network}" == kind ]] || registry="${network}-registry"
port="${KIND_REGISTRY_PORT:-5001}"
registry_image=registry:3@sha256:82f6ff4a7f982960c8aa51617fea3aabc485df6e55cce80d22deb1de36f1bc3c
if [[ -n "${TENIR_SUITE_ISSUER:-}" ]]; then
  echo "A cluster without Agent Substrate keeps Kubernetes' own issuer: unset TENIR_SUITE_ISSUER" >&2
  exit 1
fi
mkdir -p "${work}"
export KUBECONFIG="${work}/kubeconfig"

# The registry, unless this Docker has it already.
start_registry() {
  if docker inspect "${registry}" >/dev/null 2>&1; then
    if ! docker port "${registry}" 5000/tcp 2>/dev/null | grep -q ":${port}\$"; then
      echo "This Docker's ${registry} is not on port ${port}, so it is another cluster's." >&2
      exit 1
    fi
  else
    docker run -d --restart=always -p "127.0.0.1:${port}:5000" --name "${registry}" "${registry_image}" >/dev/null
  fi
}

# The registry for every node of the cluster, under both its names: localhost,
# by which this machine pushes, and its address on the cluster's network, by
# which the charter names it.
registry_for_nodes() {
  local node nodes certs="/etc/containerd/certs.d/localhost:${port}"
  if [[ "$(docker inspect -f "{{json (index .NetworkSettings.Networks \"${network}\")}}" "${registry}")" == null ]]; then
    docker network connect "${network}" "${registry}"
  fi
  nodes="$(kind get nodes --name "${cluster}")"
  if [[ -z "${nodes}" ]]; then
    echo "kind knows no node of ${cluster}" >&2
    exit 1
  fi
  for node in ${nodes}; do
    docker exec "${node}" mkdir -p "${certs}"
    printf '[host."http://%s:5000"]\n' "${registry}" | docker exec -i "${node}" cp /dev/stdin "${certs}/hosts.toml"
  done
  "${here}/registry-address.sh" "${cluster}" >/dev/null
  "${here}/library-images.sh" "${cluster}"
}

start_git_server() {
  if [[ ! -f "${work}/git-admin" ]]; then
    ssh-keygen -q -t ed25519 -N '' -C tenir-suite -f "${work}/git-admin"
  fi
  kubectl create namespace tenir-suite --dry-run=client -o yaml | kubectl apply -f - >/dev/null
  kubectl -n tenir-suite create secret generic git-server-admin \
    --from-file=authorized_key="${work}/git-admin.pub" \
    --dry-run=client -o yaml | kubectl apply -f - >/dev/null
  kubectl apply -f "${here}/git-server.yaml"
  kubectl -n tenir-suite rollout status deployment/git-server --timeout=5m
}
