#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Docker's own images, which the packs name in Amazon's public registry, for
# every node of a kind cluster. Argo CD's Redis is one, and `tenir install`
# names it there. That registry limits what one address may read, and
# GitHub's runners share theirs, so at times it refuses a node for hours and
# Argo CD never starts.
#
# Each such image goes into the suite's registry, by its digest, from
# whichever public registry gives it. The nodes then look there first, and in
# Amazon's own for what it does not hold.
#
# usage: suite/cluster/library-images.sh <kind cluster>
# env:   KIND_REGISTRY_PORT and KIND_EXPERIMENTAL_DOCKER_NETWORK, as
#        suite/cluster/up.sh reads them.
set -euo pipefail

cluster="${1:?usage: library-images.sh <kind cluster>}"
suite="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
packs="$(cd "${suite}/../.." && pwd)/packs"
here="localhost:${KIND_REGISTRY_PORT:-5001}"
there="$("${suite}/registry-address.sh" "${cluster}")"
library=public.ecr.aws/docker/library

copy() {
  local image="$1" from
  for from in mirror.gcr.io/library "${library}" docker.io/library; do
    if crane copy "${from}/${image}" "${here}/docker/library/${image%@*}" >/dev/null 2>&1; then
      echo "copied ${image%@*} from ${from}, for the nodes"
      return
    fi
  done
  echo "no public registry gives ${image} now: the nodes will ask ${library} themselves"
}

images="$(sed -n "s#^  [a-zA-Z]*: ${library}/\(.*@sha256:[0-9a-f]\{64\}\)\$#\1#p" "${packs}"/*/pack.yaml | sort -u)"
[[ -n "${images}" ]] || exit 0
while read -r image; do copy "${image}"; done <<< "${images}"

for node in $(docker ps --filter "label=io.x-k8s.kind.cluster=${cluster}" --format '{{.Names}}'); do
  dir=/etc/containerd/certs.d/public.ecr.aws
  docker exec "${node}" mkdir -p "${dir}"
  printf 'server = "https://public.ecr.aws"\n\n[host."http://%s"]\n  capabilities = ["pull", "resolve"]\n' "${there}" \
    | docker exec -i "${node}" cp /dev/stdin "${dir}/hosts.toml"
done
