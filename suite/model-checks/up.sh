#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# A plain kind cluster with KServe v0.21.0's LLMInferenceService controller,
# cert-manager for its webhooks and nothing else: no Gateway API, no gateway,
# no LeaderWorkerSet, no KEDA, no Prometheus.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
out="${OUT:?}"
source="${PRIVATE:?}/kserve"
kserve=v0.21.0

cat > "${out}/kind.yaml" <<YAML
kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
nodes:
  - role: control-plane
    image: kindest/node:v1.34.0@sha256:7416a61b42b1662ca6ca89f02028ac133a309a2a30ba309614e8ec94d976dc5a
YAML
kind create cluster --name model-checks --config "${out}/kind.yaml" --wait 180s
kubectl apply -f https://github.com/cert-manager/cert-manager/releases/download/v1.17.0/cert-manager.yaml >/dev/null
kubectl -n cert-manager wait --for=condition=Available deployment --all --timeout=300s

git clone -q --depth 1 -b "${kserve}" https://github.com/kserve/kserve.git "${source}"
kubectl create namespace kserve
helm template kserve-llmisvc-crd "${source}/charts/kserve-llmisvc-crd" -n kserve > "${out}/kserve-crd.yaml"
helm template kserve-llmisvc "${source}/charts/kserve-llmisvc-resources" -n kserve \
  --set kserve.version="${kserve}" --set kserve.llmisvc.controller.tag="${kserve}" > "${out}/kserve-resources.yaml"
helm template kserve-presets "${source}/charts/kserve-runtime-configs" -n kserve \
  --set kserve.version="${kserve}" --set kserve.llmisvcConfigs.enabled=true >> "${out}/kserve-resources.yaml"
kubectl apply --server-side -f "${out}/kserve-crd.yaml"
# Presets and storage containers go through the webhook, which is not up on
# the first pass.
kubectl apply --server-side --force-conflicts -f "${out}/kserve-resources.yaml" || true
kubectl -n kserve rollout status deployment/llmisvc-controller-manager --timeout=300s
for _ in $(seq 1 24); do
  kubectl apply --server-side --force-conflicts -f "${out}/kserve-resources.yaml" > "${out}/apply.log" 2>&1 && break
  sleep 5
done
tail -5 "${out}/apply.log"
echo "FACT installed CRDs:"; kubectl get crd -o name | grep -v cert-manager
echo "FACT presets:"; kubectl get llminferenceserviceconfig -A 2>&1 || true
