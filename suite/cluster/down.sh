#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Deletes the suite's kind cluster and its S3 store, tenir-any-s3, with the
# store's keys file. The local registry stays: other kind clusters share it.
# With KIND_EXPERIMENTAL_DOCKER_NETWORK, the suite's own registry and network
# stay too, for its next cluster.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "${here}/../.." && pwd)"
work="${TENIR_SUITE_WORK:-${root}/suite/.tmp}"
cluster="${TENIR_SUITE_CLUSTER:-tenir-suite}"
export KUBECONFIG="${work}/kubeconfig"

release="$(sed -n 's/^  release: //p' "${root}/packs/agent-substrate/pack.yaml" | head -n 1)"
substrate="${work}/substrate-${release}"
if [[ -x "${substrate}/hack/kind.sh" ]]; then
  (cd "${substrate}" && hack/kind.sh delete cluster --name "${cluster}")
else
  kind delete cluster --name "${cluster}"
fi
"${here}/s3.sh" down "${work}"
