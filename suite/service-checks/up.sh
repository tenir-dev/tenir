#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# A plain kind cluster of three nodes with Argo CD as Tenir's pack pins it, a
# Git server that it reads, and the image of the shop. Kind's own network
# plugin enforces network policies.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "${here}/../.." && pwd)"
source "${here}/lib.sh"

cat > "${OUT}/kind.yaml" <<YAML
kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
nodes:
  - { role: control-plane, image: "${NODE_IMAGE:?}" }
  - { role: worker, image: "${NODE_IMAGE}" }
  - { role: worker, image: "${NODE_IMAGE}" }
YAML
kind create cluster --name checks --config "${OUT}/kind.yaml" --wait 180s
kubectl version -o json | jq -c '{server: .serverVersion.gitVersion}' | tee -a "${OUT}/facts.txt"

(cd "${here}/shop" && CGO_ENABLED=0 go build -trimpath -ldflags '-s -w' -o shop . && docker build -q -t "${image}" .)
kind load docker-image --name checks "${image}"

kubectl create namespace argocd
kubectl apply --server-side -n argocd -f "${root}/packs/argo-cd/upstream/install.yaml" > /dev/null
kubectl -n argocd patch configmap argocd-cm --type merge -p '{"data":{"timeout.reconciliation":"30s","timeout.reconciliation.jitter":"5s"}}'
kubectl -n argocd rollout restart statefulset/argocd-application-controller deployment/argocd-repo-server > /dev/null

ssh-keygen -q -t ed25519 -N '' -C checks -f "${PRIVATE}/git-admin"
kubectl create namespace tenir-suite
kubectl -n tenir-suite create secret generic git-server-admin --from-file=authorized_key="${PRIVATE}/git-admin.pub"
kubectl apply -f "${root}/suite/cluster/git-server.yaml"
# On the node that no check drains.
kubectl -n tenir-suite patch deployment git-server --type merge -p '{"spec":{"template":{"spec":{"nodeName":"checks-control-plane"}}}}'
kubectl -n tenir-suite rollout status deployment/git-server --timeout=5m
kubectl -n argocd rollout status statefulset/argocd-application-controller --timeout=5m
kubectl -n argocd rollout status deployment/argocd-repo-server --timeout=5m
