#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# The suite's registry under its address on the cluster's Docker network,
# for every node of a kind cluster: each node's container runtime is told to
# reach <address>:5000 over plain HTTP, as Agent Substrate's script tells it
# to reach localhost:5001. Prints <address>:5000.
#
# The suite's charters name the registry by that address, not by
# localhost:5001: a worker of Agent Substrate fetches an actor's image
# itself, from its own pod, where localhost is the pod and the nodes'
# mapping of localhost:5001 does not apply, so an image named so cannot be
# fetched there. The address is one that this machine, the nodes' runtime
# and a worker's fetch all reach.
#
# usage: suite/cluster/registry-address.sh <kind cluster>
# env:   KIND_EXPERIMENTAL_DOCKER_NETWORK, as suite/cluster/up.sh reads it.
set -euo pipefail

cluster="${1:?usage: registry-address.sh <kind cluster>}"
network="${KIND_EXPERIMENTAL_DOCKER_NETWORK:-kind}"
registry=kind-registry
[[ "${network}" == kind ]] || registry="${network}-registry"
address="$(docker inspect -f "{{(index .NetworkSettings.Networks \"${network}\").IPAddress}}" "${registry}")"
if [[ ! "${address}" =~ ^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "${registry} has no IPv4 address on ${network}: '${address}'" >&2
  exit 1
fi
nodes="$(docker ps --filter "label=io.x-k8s.kind.cluster=${cluster}" --format '{{.Names}}')"
if [[ -z "${nodes}" ]]; then
  echo "no node of the kind cluster ${cluster}" >&2
  exit 1
fi
for node in ${nodes}; do
  dir="/etc/containerd/certs.d/${address}:5000"
  docker exec "${node}" mkdir -p "${dir}"
  printf '[host."http://%s:5000"]\n' "${address}" | docker exec -i "${node}" cp /dev/stdin "${dir}/hosts.toml"
done
echo "${address}:5000"
