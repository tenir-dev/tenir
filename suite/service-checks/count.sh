#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Who writes the count of copies, when Argo CD leaves alone only what the
# autoscaler wrote: a count that a commit may change while there is no
# autoscaler, and that no commit undoes once there is one.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
source "${here}/lib.sh"
git_up; ground
kubectl -n argocd patch application tenir-services --type merge \
  -p '{"spec":{"ignoreDifferences":[{"group":"apps","kind":"Deployment","managedFieldsManagers":["kube-controller-manager"]}]}}'
said() { fact "$1: wanted $(wanted "$2"), ready $(ready "$2"), Argo CD says $(app_health)"; }
owners() { kubectl -n "${ns}" get deployment "checkout-$1" --show-managed-fields -o json \
  | jq -c '[.metadata.managedFields[] | select(.fieldsV1["f:spec"]["f:replicas"]) | .manager + "/" + (.subresource // "")]'; }

echo '{"live":"b1","versions":{"b1":{"min":2,"max":2,"replicas":2,"autoscaler":false,"open":true}}}' > "${state}"
put "b1: a count of 2 and no autoscaler"
until_true 60 "b1 has 2 copies ready" has_ready b1 2
fact "the count of b1 is written by $(owners b1)"
change '.versions.b1.replicas = 3'; put "b1: the count goes to 3 by a commit"
until_true 60 "b1 has 3 copies, by the commit alone" has_ready b1 3
kubectl -n "${ns}" scale deployment/checkout-b1 --replicas=1; sleep 20
said "b1 after someone scaled it by hand" b1

metrics_up
change '.versions.b1.replicas = 2 | .versions.b1.max = 6 | .versions.b1.autoscaler = true | .versions.b1.env = {"WORK_MS":"40"}'
put "b1: gets an autoscaler from 2 to 6, and a count of 2"
until_true 90 "b1 has rolled" rolled b1
said "b1 with its first autoscaler" b1
caller busy -url "http://checkout.${ns}/work" -rate 25 -fresh
above() { [[ "$(ready b1)" -gt 3 ]]; }
until_true 240 "b1 has more than 3 copies under load" above
fact "the count of b1 is written by $(owners b1)"
kubectl -n "${ns}" get deployment checkout-b1 -w -o json 2>/dev/null | jq -c --unbuffered '{wanted: .spec.replicas, ready: .status.readyReplicas}' > "${OUT}/b1.jsonl" &
before="$(wanted b1)"
change '.versions.b1.memory = "40Mi"'; put "b1: more memory, while the autoscaler holds more than the record's 2"
until_true 180 "b1 has rolled" rolled b1
fact "the count was ${before} before that commit and is $(wanted b1) after it; the record says 2"
kubectl -n argocd annotate application tenir-services argocd.argoproj.io/refresh=hard --overwrite > /dev/null; sleep 30
said "b1 after a hard refresh" b1
change '.versions.b1.min = 5'; put "b1: the floor goes to 5 under load"
until_true 90 "b1 has 5 copies or more" sh -c "[ \"\$(kubectl -n ${ns} get deployment checkout-b1 -o jsonpath='{.status.readyReplicas}')\" -ge 5 ]"
jq -r '"FACT b1 went to \(.wanted) wanted, \(.ready) ready"' "${OUT}/b1.jsonl" | uniq | tee -a "${OUT}/facts.txt"
kubectl -n web delete pod busy --wait=false
change '.versions.b1.autoscaler = false'; put "b1: its autoscaler is taken away"
sleep 20; said "b1 once its autoscaler is gone, with 2 in the record" b1
