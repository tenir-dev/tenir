#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Installs metrics-server on the suite's cluster, from the file beside this
# one, and waits until the API metrics.k8s.io has numbers of a node, as an
# autoscaler needs them. TENIR_SUITE_WORK and TENIR_SUITE_CLUSTER are read as
# suite/cluster/up.sh reads them.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
work="${TENIR_SUITE_WORK:-$(cd "${here}/../.." && pwd)/suite/.tmp}"
context="kind-${TENIR_SUITE_CLUSTER:-tenir-suite}"
k() { kubectl --kubeconfig "${work}/kubeconfig" --context "${context}" "$@"; }

k apply -f "${here}/metrics-server.yaml" >/dev/null
k -n kube-system rollout status deployment/metrics-server --timeout=5m
for _ in $(seq 1 60); do
  if [[ "$(k get --raw /apis/metrics.k8s.io/v1beta1/nodes 2>/dev/null)" == *'"usage"'* ]]; then
    echo "metrics.k8s.io has the nodes' numbers"
    exit 0
  fi
  sleep 2
done
echo "metrics.k8s.io has no numbers of a node two minutes after metrics-server was ready" >&2
exit 1
