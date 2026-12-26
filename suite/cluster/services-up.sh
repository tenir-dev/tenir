#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Creates the cluster of the scenarios of services: three kind nodes and
# nothing for agents or models on them, as a plain cluster of a user's would
# be. It has the local registry kind-registry and the Git server that Argo CD
# reads. Pods may go on all three nodes, the control plane's too, so that
# copies have two nodes left when one is drained. kind's own network plugin
# enforces NetworkPolicies.
#
# TENIR_SUITE_KUBERNETES is the version of Kubernetes: 1.37 without it, or
# 1.34, the oldest that Tenir is to support for services.
#
# There is no metrics server, so `metrics.k8s.io` is not there. With
# TENIR_SUITE_METRICS_SERVER=1 there is one; a scenario that wants it only
# later calls suite/cluster/metrics-server.sh itself.
#
# KIND_REGISTRY_PORT, KIND_EXPERIMENTAL_DOCKER_NETWORK, TENIR_SUITE_WORK and
# TENIR_SUITE_CLUSTER are read as suite/cluster/up.sh reads them.
set -euo pipefail

# The images of kind v0.33.0.
kubernetes="${TENIR_SUITE_KUBERNETES:-1.37}"
case "${kubernetes}" in
  1.37) node_image=kindest/node:v1.37.0@sha256:a1ed56cfb0e7b93589bdf97c8cd566405a265939e3620fc4f5de89adff580ae5 ;;
  1.34) node_image=kindest/node:v1.34.11@sha256:44e222ee2132dab25ff87301682f89eb82c7880ea3a1bf543bfe9708fd08d67d ;;
  *)
    echo "TENIR_SUITE_KUBERNETES is ${kubernetes}: the suite has node images for 1.34 and 1.37" >&2
    exit 64
    ;;
esac
# shellcheck source=suite/cluster/plain.sh
source "$(dirname "${BASH_SOURCE[0]}")/plain.sh"

start_registry
kind version
kind create cluster --name "${cluster}" --wait 3m --config - <<YAML
kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
nodes:
  - { role: control-plane, image: "${node_image}" }
  - { role: worker, image: "${node_image}" }
  - { role: worker, image: "${node_image}" }
YAML
kubectl config use-context "kind-${cluster}" >/dev/null
kubectl taint nodes -l node-role.kubernetes.io/control-plane node-role.kubernetes.io/control-plane- >/dev/null
# --wait looks at the control plane alone.
kubectl wait --for=condition=Ready nodes --all --timeout=3m
registry_for_nodes
start_git_server
if [[ -n "${TENIR_SUITE_METRICS_SERVER:-}" ]]; then "${here}/metrics-server.sh"; fi

echo "The cluster for services is up, with Kubernetes ${kubernetes}: KUBECONFIG=${KUBECONFIG}, context kind-${cluster}, registry ${registry} on network ${network}"
