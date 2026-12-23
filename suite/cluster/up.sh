#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Creates the suite's kind cluster with Agent Substrate's own script, at the
# release that the agent-substrate pack pins, and runs the Git server that
# Argo CD reads. kind writes the cluster's credentials to whatever file
# KUBECONFIG names, so this script sets its own before anything else.
#
# Beside other kind clusters on one Docker, such as a lab in Rancher Desktop,
# KIND_EXPERIMENTAL_DOCKER_NETWORK names a Docker network of the suite's own,
# such as tenir-suite. kind puts the nodes there, and the registry is that
# network's own, <network>-registry, on the port the suite uses, 5001. Pods
# reach it as kind-registry, as everywhere else. Set it in the environment of
# the whole run, not of this script alone: rebuild-from-record makes its
# second cluster with the same script. Beside another cluster whose registry
# holds 5001 on this machine, KIND_REGISTRY_PORT names another port, which
# Agent Substrate's script and the suite then use.
#
# It also starts the S3-compatible store that Agent Substrate keeps
# snapshots in, as a person brings their own bucket: RustFS in the container
# tenir-any-s3, on the cluster's network, which pods reach by that name, as
# the build record's charter names it in snapshotStorage. Its keys go to
# <work>/snapshot-keys, which the scenarios make the bucket's Secret from
# with kubectl, as ops do (suite/cluster/s3.sh).
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "${here}/../.." && pwd)"
work="${TENIR_SUITE_WORK:-${root}/suite/.tmp}"
cluster="${TENIR_SUITE_CLUSTER:-tenir-suite}"
network="${KIND_EXPERIMENTAL_DOCKER_NETWORK:-kind}"
registry=kind-registry
[[ "${network}" == kind ]] || registry="${network}-registry"
port="${KIND_REGISTRY_PORT:-5001}"
mkdir -p "${work}"
export KUBECONFIG="${work}/kubeconfig"

# Agent Substrate's script deletes a kind-registry that is not on its port.
# On the kind network, such a registry is another cluster's.
if [[ "${network}" == kind ]] && docker inspect kind-registry >/dev/null 2>&1 \
  && ! docker port kind-registry 5000/tcp 2>/dev/null | grep -q ":${port}\$"; then
  echo "This Docker's kind-registry is not on port ${port}, so it is another cluster's." >&2
  echo "Set KIND_EXPERIMENTAL_DOCKER_NETWORK, such as tenir-suite, for a network and registry of the suite's own." >&2
  exit 1
fi

release="$(sed -n 's/^  release: //p' "${root}/packs/agent-substrate/pack.yaml" | head -n 1)"
substrate="${work}/substrate-${release}"
if [[ ! -d "${substrate}/.git" ]]; then
  git clone --quiet --depth 1 --branch "${release}" \
    https://github.com/agent-substrate/substrate.git "${substrate}"
fi
# The script names its registry kind-registry and puts it on the kind
# network whatever kind was told; the patch takes both from
# KIND_EXPERIMENTAL_DOCKER_NETWORK, and changes nothing without it.
git -C "${substrate}" checkout --quiet -- hack/create-kind-cluster.sh
git -C "${substrate}" apply "${here}/substrate-registry.patch"
# TENIR_SUITE_NODES kind nodes in all, one when unset (substrate-nodes.patch).
git -C "${substrate}" apply "${here}/substrate-nodes.patch"
# TENIR_SUITE_ISSUER, when set, is the issuer the API server names for
# service account tokens, as a managed cluster's names its own; Kubernetes'
# own, https://kubernetes.default.svc.cluster.local, when unset
# (substrate-issuer.patch). The keeper reads it from the API server and
# gives it to the door it installs. It must be an https address the
# cluster's pods reach and that serves the discovery document, as a managed
# cluster's issuer is, such as https://kubernetes.default.svc: Agent
# Substrate's API server fetches the issuer's keys there, and with a
# made-up host it refuses every pod's token, so its own install fails
# (docs/reference/upstream.md).
if [[ -n "${TENIR_SUITE_ISSUER:-}" && ! "${TENIR_SUITE_ISSUER}" =~ ^https://[A-Za-z0-9.-]+(:[0-9]+)?(/[A-Za-z0-9._~%/-]*)?$ ]]; then
  echo "TENIR_SUITE_ISSUER must be an https URL that the cluster's pods reach, such as https://kubernetes.default.svc" >&2
  exit 1
fi
git -C "${substrate}" apply "${here}/substrate-issuer.patch"
# The script's kind wrapper finds its tools from the working directory.
(cd "${substrate}" && KIND_CLUSTER_NAME="${cluster}" hack/create-kind-cluster.sh)
kubectl config use-context "kind-${cluster}" >/dev/null
# kind keeps its control plane's taint once the cluster has workers; the
# suite's pods may go on every node, as on the one node of a single-node
# cluster.
if [[ "${TENIR_SUITE_NODES:-1}" -gt 1 ]] && kubectl get nodes -l node-role.kubernetes.io/control-plane \
    -o jsonpath='{.items[*].spec.taints[*].key}' | grep -q node-role.kubernetes.io/control-plane; then
  kubectl taint nodes -l node-role.kubernetes.io/control-plane node-role.kubernetes.io/control-plane- >/dev/null
fi

# The registry under its address on the cluster's network, which every
# node's runtime reaches over plain HTTP: the suite's charters name it so,
# since a worker's own image fetch cannot reach localhost:5001
# (registry-address.sh says why).
"${here}/registry-address.sh" "${cluster}" >/dev/null

# Each kind node watches files for its kubelet and kube-proxy, and on one
# Docker VM they share its inotify instances. Beside another cluster, kind's
# known issues ask for 512, and at Rancher Desktop's 128 the second cluster's
# kube-proxy stops at "too many open files".
instances="$(docker exec "${cluster}-control-plane" cat /proc/sys/fs/inotify/max_user_instances)"
if [[ "${network}" != kind && "${instances}" -lt 512 ]]; then
  echo "warning: fs.inotify.max_user_instances is ${instances} in Docker's VM; beside another cluster, raise it to 512" >&2
fi

# This machine must reach the suite's registry at localhost:${port}. Another
# Docker on it, such as Docker Desktop beside Rancher Desktop, can hold the
# port, and the suite's images would go there. A blob only this run knows,
# pushed to localhost:${port}, must arrive in the suite's registry.
sha256() { if command -v sha256sum >/dev/null; then sha256sum; else shasum -a 256; fi; }
nonce="tenir-suite ${cluster} $(date +%s) $$"
digest="sha256:$(printf '%s' "${nonce}" | sha256 | cut -d' ' -f1)"
upload="$(curl -fsS -X POST -D - -o /dev/null "http://localhost:${port}/v2/tenir-suite/probe/blobs/uploads/" \
  | tr -d '\r' | awk 'tolower($1) == "location:" { print $2 }')"
case "${upload}" in *\?*) joint='&' ;; *) joint='?' ;; esac
curl -fsS -X PUT -H 'Content-Type: application/octet-stream' --data-binary "${nonce}" -o /dev/null \
  "${upload}${joint}digest=${digest}"
if ! docker exec "${registry}" wget -q --spider "http://localhost:5000/v2/tenir-suite/probe/blobs/${digest}"; then
  echo "localhost:${port} on this machine is not the suite's registry, ${registry}: another Docker holds the port." >&2
  exit 1
fi

# Docker's own images for the nodes, by way of that registry.
"${here}/library-images.sh" "${cluster}"

"${here}/s3.sh" up "${network}" "${work}"

if [[ ! -f "${work}/git-admin" ]]; then
  ssh-keygen -q -t ed25519 -N '' -C tenir-suite -f "${work}/git-admin"
fi
kubectl create namespace tenir-suite --dry-run=client -o yaml | kubectl apply -f - >/dev/null
kubectl -n tenir-suite create secret generic git-server-admin \
  --from-file=authorized_key="${work}/git-admin.pub" \
  --dry-run=client -o yaml | kubectl apply -f - >/dev/null
kubectl apply -f "${here}/git-server.yaml"
kubectl -n tenir-suite rollout status deployment/git-server --timeout=5m

# The issuer the API server names, as the keeper will read it.
if [[ -n "${TENIR_SUITE_ISSUER:-}" ]]; then
  named="$(kubectl get --raw /.well-known/openid-configuration | sed -n 's/.*"issuer":"\([^"]*\)".*/\1/p')"
  if [[ "${named}" != "${TENIR_SUITE_ISSUER}" ]]; then
    echo "The API server names the issuer ${named:-(none)}, not TENIR_SUITE_ISSUER=${TENIR_SUITE_ISSUER}" >&2
    exit 1
  fi
  echo "The API server names the issuer ${named} for service account tokens"
fi

echo "The suite's cluster is up: KUBECONFIG=${KUBECONFIG}, context kind-${cluster}, registry ${registry} and S3 store tenir-any-s3 on network ${network}"
