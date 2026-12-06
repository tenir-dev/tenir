#!/usr/bin/env bash
# AX at Tenir's pin (28c414720e32), from the manifests Tenir's ax pack renders
# (fixtures/gate/a-build-needs-ops/head/platform/lab/system/ax/), with the
# pack's public images in place of the fixture's mirror and the database's
# password made here instead of by Tenir's one-time Job. Not AX's network
# policy: these checks are not about it.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "${here}/../../.." && pwd)"
f="${root}/fixtures/gate/a-build-needs-ops/head/platform/lab/system/ax"
fix() { sed -e 's|ghcr.io/acme/agents/ax-server:|ghcr.io/tenir-dev/tenir-packs/ax-server:|' \
  -e 's|ghcr.io/acme/agents/ax-task-runner:|ghcr.io/tenir-dev/tenir-packs/ax-task-runner:|' \
  -e 's|ghcr.io/acme/agents/postgres:|postgres:|'; }
kubectl apply -f "${f}/namespace.yaml"
kubectl -n ax-system create secret generic ax-postgres --from-literal=password="$(openssl rand -hex 12)" \
  --dry-run=client -o yaml | kubectl apply -f -
yq eval-all 'select(.kind != "Job" and .metadata.name != "ax-postgres-password")' "${f}/postgres.yaml" | fix | kubectl apply -f -
kubectl apply -f "${f}/rbac.yaml"
fix <"${f}/server.yaml" | kubectl apply -f -
kubectl -n ax-system get all
kubectl -n ax-system rollout status statefulset/ax-postgres --timeout=5m
kubectl -n ax-system rollout status deployment/ax-server --timeout=5m
kubectl -n ax-system get pods -o wide
kubectl -n ax-system exec -i deploy/ax-server -- true 2>/dev/null || true
