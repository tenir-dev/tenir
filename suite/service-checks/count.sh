#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Who writes the count of copies: with and without a metrics API, with the
# count left out of the record and with one that Argo CD is told to ignore.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
source "${here}/lib.sh"
git_up; ground
said() { fact "$1: wanted $(wanted "$2"), ready $(ready "$2"), Argo CD says $(app_health)"; }

fact "--- no metrics API"
kubectl get --raw /apis/metrics.k8s.io/v1beta1 > /dev/null 2>&1 && fact "a metrics API is served" || fact "no metrics API is served"
echo '{"live":"a1","versions":{"a1":{"min":2,"max":6,"replicas":null,"open":true}}}' > "${state}"
put "a1: no count in the record, an autoscaler from 2 to 6"
until_true 120 "a1 has its floor of 2 copies ready" has_ready a1 2
for _ in 1 2 3 4 5 6; do sleep 15; said "a1 with an autoscaler and no metrics" a1; done
kubectl -n "${ns}" get hpa checkout-a1 -o json | jq -c '.status.conditions[] | {type, status, reason, message}' | sed 's/^/FACT condition /' | tee -a "${OUT}/facts.txt"
kubectl -n "${ns}" get events --field-selector involvedObject.kind=HorizontalPodAutoscaler -o json \
  | jq -r '.items[] | "FACT event \(.type) \(.reason) x\(.count // 1): \(.message)"' | tee -a "${OUT}/facts.txt"
change '.versions.a1.min = 3'; put "a1: the floor goes to 3, still no metrics"
until_true 60 "a1 has 3 copies, moved by its bounds alone" has_ready a1 3
change '.versions.a1.min = 2 | .versions.a1.max = 2'; put "a1: both bounds go to 2"
until_true 60 "a1 has 2 copies, moved by its bounds alone" has_ready a1 2

change '.versions.b1 = {"min":2,"max":2,"replicas":2,"autoscaler":false,"open":true}'
put "b1: a count of 2 that Argo CD ignores once it is there, and no autoscaler"
until_true 60 "b1 has 2 copies ready" has_ready b1 2
change 'del(.versions.a1) | .live = "b1"'; put "b1 alone"
sleep 20; said "b1 without an autoscaler" b1

fact "--- a metrics API"
metrics_up
change '.versions.b1.max = 6 | .versions.b1.autoscaler = true | .versions.b1.env = {"WORK_MS":"40"}'
put "b1: gets an autoscaler from 2 to 6"
for _ in 1 2 3 4 5 6 7 8; do sleep 10; said "b1 with its first autoscaler" b1; done
caller busy -url "http://checkout.${ns}/work" -rate 25 -fresh
above() { [[ "$(ready b1)" -gt 3 ]]; }
until_true 240 "b1 has more than 3 copies under load" above
said "b1 under load" b1
before="$(wanted b1)"
change '.versions.b1.memory = "40Mi"'; put "b1: more memory, while the autoscaler holds more than the record's 2"
said "b1 just after a commit that changes its Deployment" b1
until_true 180 "b1 has rolled" rolled b1
after="$(wanted b1)"
fact "the count was ${before} before that commit and is ${after} after it; the record says 2"
sleep 60; said "b1 a minute later" b1
kubectl -n web delete pod busy --wait=false
change '.versions.b1.autoscaler = false'; put "b1: its autoscaler is taken away"
sleep 20; said "b1 once its autoscaler is gone" b1

fact "--- a count that leaves the record"
echo '{"live":"b1","versions":{"b1":{"min":2,"max":6,"replicas":2,"open":true},"c1":{"min":3,"max":6,"replicas":3,"autoscaler":false}}}' > "${state}"
kubectl -n argocd patch application tenir-services --type json -p '[{"op":"remove","path":"/spec/ignoreDifferences"}]'
put "c1: a count of 3 that Argo CD does hold"
until_true 60 "c1 has 3 copies" has_ready c1 3
kubectl -n "${ns}" get deployment checkout-c1 -w -o json 2>/dev/null | jq -c --unbuffered '{at: (now*1000|floor), wanted: .spec.replicas, ready: .status.readyReplicas}' > "${OUT}/c1.jsonl" &
change '.versions.c1.replicas = null | .versions.c1.autoscaler = true'
put "c1: the count leaves the record and an autoscaler comes, in one commit"
sleep 45; said "c1 after its count left the record" c1
jq -r '"FACT c1 went to \(.wanted) wanted, \(.ready) ready"' "${OUT}/c1.jsonl" | uniq | tee -a "${OUT}/facts.txt"
