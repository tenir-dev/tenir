#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Who writes the count of copies, when Argo CD leaves it alone on a Deployment
# that carries a mark, whoever wrote it, and holds it on every other: the
# floor goes up and down under load, a count that somebody sets by hand, and
# an autoscaler that goes.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
source "${here}/lib.sh"
git_up; ground
kubectl -n argocd patch application tenir-services --type merge \
  -p '{"spec":{"ignoreDifferences":[{"group":"apps","kind":"Deployment","jqPathExpressions":["select(.metadata.annotations[\"argocd.argoproj.io/ignore-differences\"] != null) | .spec.replicas"]}]}}'
said() { fact "$1: wanted $(wanted "$2"), ready $(ready "$2"), Argo CD says $(app_health)"; }
owners() { kubectl -n "${ns}" get deployment "checkout-$1" --show-managed-fields -o json \
  | jq -c '[.metadata.managedFields[] | select(.fieldsV1["f:spec"]["f:replicas"]) | .manager + "/" + (.subresource // "")]'; }

metrics_up
echo '{"live":"b1","versions":{"b1":{"min":2,"max":6,"replicas":2,"open":true,"env":{"WORK_MS":"20"}}}}' > "${state}"
put "b1: an autoscaler from 2 to 6, and a count of 2"
until_true 60 "b1 has 2 copies ready" has_ready b1 2
kubectl -n "${ns}" get deployment checkout-b1 -w -o json 2>/dev/null | jq -c --unbuffered '{at: (now*1000|floor), wanted: .spec.replicas, ready: .status.readyReplicas}' > "${OUT}/b1.jsonl" &
change '.versions.b1.min = 5 | .versions.b1.replicas = 5'; put "b1: raised to 5, the floor and the count together"
until_true 60 "b1 has 5 copies ready" has_ready b1 5
fact "the count of b1 is written by $(owners b1)"
# Enough for about four copies at 70% of the 50m that each asks for: 7 answers
# a second of 20 ms CPU.
caller busy -url "http://checkout.${ns}/work" -rate 7 -fresh
sleep 90; said "b1 under load at its floor of 5" b1
fact "the count of b1 is written by $(owners b1)"
mark "the floor goes down under load"
change '.versions.b1.min = 2 | .versions.b1.replicas = 2'; put "b1: the floor goes back to 2 under load"
for _ in 1 2 3 4 5 6 7 8; do sleep 10; said "b1 after its floor went down" b1; done
mark end
change '.versions.b1.memory = "40Mi"'; put "b1: more memory under load"
until_true 180 "b1 has rolled" rolled b1
said "b1 after a commit that changes its Deployment" b1
kubectl -n argocd annotate application tenir-services argocd.argoproj.io/refresh=hard --overwrite > /dev/null; sleep 30
said "b1 after a hard refresh" b1
kubectl -n web delete pod busy --wait=false

fact "--- the autoscaler goes, and the mark with it"
change '.versions.b1.autoscaler = false'; put "b1: no autoscaler, a count of 2"
sleep 20; said "b1 once its autoscaler is gone, with 2 in the record" b1
change '.versions.b1.replicas = 3'; put "b1: the count goes to 3 by a commit"
sleep 15; said "b1 after a commit" b1
kubectl -n "${ns}" scale deployment/checkout-b1 --replicas=1; sleep 20
said "b1 after someone scaled it by hand" b1
jq -r '"FACT b1 went to \(.wanted) wanted, \(.ready) ready"' "${OUT}/b1.jsonl" | uniq | tee -a "${OUT}/facts.txt"
