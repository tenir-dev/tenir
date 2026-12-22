#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# The packs for models as Tenir renders them, applied by a real Argo CD in one
# sync, on the newest Kubernetes that KServe and Agent Substrate have in common.
# Then a model starts under KServe with the rights the pack leaves it, and the
# packs leave in order.
set -uo pipefail
here="$(cd "$(dirname "$0")" && pwd)"; root="$(cd "${here}/../.." && pwd)"
. "${here}/lib.sh"
record=/tmp/record; mkdir -p "${record}"
"${root}/target/debug/tenir" render --repo "${root}/fixtures/packs/models" --cluster lab --out "${record}" || { fact "the packs do not render"; exit 1; }
find "${record}" -type f | sed "s|${record}/||" | sort | tee "${OUT}/rendered.txt"
git -C "${record}" init -q -b main
commit() { sudo chown -R "$(id -u)" "${record}"; git -C "${record}" add -A; git -C "${record}" -c user.name=c -c user.email=c@example.com commit -qm "$1"; sudo chown -R 999:999 "${record}"; }
# Something else of the platform, which stays when both packs have left.
mkdir -p "${record}/platform/lab/system/rest"
printf 'apiVersion: v1\nkind: ConfigMap\nmetadata: { name: rest, namespace: argocd }\ndata: { is: here }\n' > "${record}/platform/lab/system/rest/rest.yaml"
commit first

cat > "${OUT}/kind.yaml" <<YAML
kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
nodes:
  - role: control-plane
    image: kindest/node:v1.36.4@sha256:099e049362a1526b2db71494e1947aae99bd16290d7c895f2b7ea312e3cbfaed
    extraMounts: [ { hostPath: ${record}, containerPath: /record } ]
YAML
kind create cluster --name model-checks --config "${OUT}/kind.yaml" --wait 180s || exit 1
kubectl create namespace argocd
kubectl -n argocd apply --server-side -f "${root}/packs/argo-cd/upstream/install.yaml" >/dev/null
kubectl -n argocd patch deployment argocd-repo-server --type json -p '[
  {"op":"add","path":"/spec/template/spec/volumes/-","value":{"name":"record","hostPath":{"path":"/record"}}},
  {"op":"add","path":"/spec/template/spec/containers/0/volumeMounts/-","value":{"name":"record","mountPath":"/record"}}]'
for d in argocd-repo-server argocd-redis argocd-server; do kubectl -n argocd rollout status deployment/$d --timeout=300s; done
kubectl -n argocd rollout status statefulset/argocd-application-controller --timeout=300s
cat > "${OUT}/application.yaml" <<YAML
apiVersion: argoproj.io/v1alpha1
kind: Application
metadata: { name: tenir-system, namespace: argocd }
spec:
  project: default
  source: { repoURL: "file:///record", targetRevision: main, path: platform/lab/system, directory: { recurse: true } }
  destination: { server: https://kubernetes.default.svc, namespace: argocd }
  syncPolicy:
    automated: { prune: true, selfHeal: true }
    retry: { limit: 0 }
    syncOptions: [ ApplyOutOfSyncOnly=true, RespectIgnoreDifferences=true ]
YAML
app() { kubectl -n argocd get application tenir-system -o jsonpath="$1"; }
settled() { # seconds
  local end=$((SECONDS + $1)) began=$SECONDS
  while (( SECONDS < end )); do
    [[ "$(app '{.status.sync.status} {.status.health.status} {.status.operationState.phase} {.status.sync.revision}')" == "Synced Healthy Succeeded $(sudo git -c safe.directory='*' -C "${record}" rev-parse HEAD)" ]] && { echo "$((SECONDS - began))"; return 0; }
    [[ "$(app '{.status.operationState.phase}')" == Failed ]] && return 1
    sleep 5
  done; return 1
}
kubectl apply -f "${OUT}/application.yaml"
if took=$(settled 900); then fact "one sync, everything in sync and healthy after ${took} s"; else fact "NOT settled: $(app '{.status.sync.status} {.status.health.status} {.status.operationState.phase} {.status.operationState.message}' | head -c 1500)"; fi
kubectl -n argocd get application tenir-system -o json > "${OUT}/application-after.json"
jq -r '.status.resources[] | select(.status != "Synced" or (.health.status // "Healthy") != "Healthy") | "FACT not settled: \(.kind) \(.namespace // "")/\(.name) \(.status) \(.health.status // "") \(.health.message // "")"' "${OUT}/application-after.json" | tee -a "${OUT}/facts.txt"
kubectl get jobs -A | tee "${OUT}/jobs.txt"
for job in cert-manager/cert-manager-webhook-check kserve/kserve-webhook-check; do
  fact "log of ${job}: $(kubectl -n "${job%/*}" logs "job/${job#*/}" --tail=5 2>&1 | tail -3 | tr '\n' ' ' | cut -c1-400)"
done
sleep 60; fact "a minute later: $(app '{.status.sync.status} {.status.health.status}'), and synced $(app '{.status.history[*].id}' | wc -w) time(s)"
fact "restarts: $(kubectl get pods -n kserve -o jsonpath='{range .items[*]}{.metadata.name}={.status.containerStatuses[0].restartCount} {end}')"

kubectl create namespace "${ns}"
# What the first model of a team brings: KServe may write here, and nowhere else.
kubectl -n "${ns}" create rolebinding kserve --clusterrole=tenir-kserve-models --serviceaccount=kserve:llmisvc-controller-manager
for where in default kserve "${ns}"; do for what in secrets deployments.apps roles.rbac.authorization.k8s.io; do
  fact "KServe may create ${what%%.*} in ${where}: $(kubectl auth can-i create "${what}" -n "${where}" --as=system:serviceaccount:kserve:llmisvc-controller-manager 2>/dev/null)"
done; done
version sa-a | awk '/^---$/ { exit } { print }' > "${OUT}/model.yaml"
kubectl apply -f "${OUT}/model.yaml"
kubectl -n "${ns}" wait llmisvc/sa-a --for=condition=Ready --timeout=300s && fact "a model is Ready with the rights the pack leaves" || fact "the model is NOT ready"
kubectl -n "${ns}" get llmisvc/sa-a -o json | jq -r '.status.conditions[] | "FACT condition \(.type)=\(.status) \(.reason // "") \(.message // "")"' | tee -a "${OUT}/facts.txt"
kubectl -n "${ns}" scale deployment/sa-a-kserve --replicas=2 >/dev/null; kubectl -n "${ns}" patch llmisvc/sa-a --type merge -p '{"spec":{"replicas":1}}'; sleep 30
fact "after one replica fewer: $(kubectl -n "${ns}" get deployment/sa-a-kserve -o jsonpath='{.spec.replicas}')"
kubectl -n "${ns}" get all,secret,sa,role,rolebinding -o name | sed 's/^/FACT object /' | tee -a "${OUT}/facts.txt"
kubectl -n kserve logs deployment/llmisvc-controller-manager --tail=-1 > "${OUT}/controller-all.log"
fact "refused to the controller: $(grep -ciE 'forbidden|cannot (list|watch|get|create|update|patch|delete)' "${OUT}/controller-all.log")"
grep -iE 'forbidden|"level":"error"' "${OUT}/controller-all.log" | head -8 | cut -c1-500 | sed 's/^/FACT log /' | tee -a "${OUT}/facts.txt"
kubectl -n "${ns}" delete llmisvc/sa-a --timeout=120s && fact "the model leaves" || fact "the model does NOT leave"

# Another user's authority: its key is a Secret beside cert-manager.
kubectl -n cert-manager create secret generic a-users-authority --from-literal=key=x
for part in kserve cert-manager; do
  sudo rm -rf "${record}/platform/lab/system/${part}"; commit "without ${part}"
  kubectl -n argocd annotate application tenir-system argocd.argoproj.io/refresh=hard --overwrite >/dev/null; sleep 10
  if took=$(settled 420); then fact "${part} removed after ${took} s"; else fact "${part} NOT removed: $(app '{.status.sync.status} {.status.health.status} {.status.operationState.phase} {.status.operationState.message}' | head -c 1500)"; fi
  kubectl -n argocd get application tenir-system -o json > "${OUT}/after-${part}.yaml"
  jq -r '.status.operationState.syncResult.resources[]? | "FACT pruned: \(.kind) \(.name) \(.status) \(.message)"' "${OUT}/after-${part}.yaml" | grep -i "definition\|namespace" | tee -a "${OUT}/facts.txt"
  fact "namespaces after ${part}: $(kubectl get namespace -o name | sed 's|.*/||' | tr '\n' ' ')"
  fact "application after ${part}: $(kubectl -n argocd get application tenir-system -o jsonpath='{.status.sync.status} {.status.health.status}')"
  for wait in 0 60; do
    sleep "${wait}"
    fact "left of ${part} after ${wait} s more: $(kubectl get crd,clusterrole,clusterrolebinding,validatingwebhookconfiguration,mutatingwebhookconfiguration,namespace -o name | grep -E "kserve|llm-d|inference|$([[ ${part} == kserve ]] && echo none || echo cert-manager)" | sed 's|.*/||' | tr '\n' ' ' | head -c 900)"
  done
  kubectl get crd -o json | jq -r '.items[] | select(.metadata.name | test("kserve|llm-d|inference|cert-manager")) | "FACT kind \(.metadata.name) deleted=\(.metadata.deletionTimestamp // "no") finalizers=\(.metadata.finalizers // []) keep=\(.metadata.annotations["helm.sh/resource-policy"] // "") tracked=\(.metadata.annotations["argocd.argoproj.io/tracking-id"] // "no") \([.status.conditions[]? | select(.type == "Terminating") | .message] | join(" "))"' | cut -c1-600 | tee -a "${OUT}/facts.txt"
done
fact "the other user's key: $(kubectl -n cert-manager get secret a-users-authority -o name 2>&1 | head -c 200)"
! grep -q "NOT" "${OUT}/facts.txt"
