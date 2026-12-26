#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# A new version beside the one that serves, a switch, a return, the end of
# the version before, a resize, a restart, a drained node and a killed copy,
# while three callers send at a steady rate. Then the same without what
# protects the requests in flight, to see that the callers would notice.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
source "${here}/lib.sh"
git_up; ground; metrics_up

version() { # floor, stop
  printf '{"min":%s,"max":6,"replicas":%s,"env":{"WAIT_MS":"50","STOP":"%s"}}' "$1" "$1" "$2"
}
echo "{\"live\":\"v1\",\"versions\":{\"v1\":$(version 2 exit)}}" | jq '.versions.v1.open = true' > "${state}"
put "v1 serves"
until_true 120 "v1 has 2 copies ready" has_ready v1 2
sleep 5
caller fresh -url "http://checkout.${ns}/pay" -rate 50 -fresh
caller kept -url "http://checkout.${ns}/pay" -rate 50
caller kept-post -url "http://checkout.${ns}/pay" -rate 50 -method POST
kubectl -n "${ns}" get endpointslices -l kubernetes.io/service-name=checkout -w -o json \
  | jq -c --unbuffered '{at: (now*1000|floor), slice: .metadata.name, ready: [.endpoints[]? | select(.conditions.ready) | .targetRef.name]}' \
  > "${OUT}/endpoints.jsonl" 2>/dev/null &
mark steady; sleep 20

mark "v1 at four copies"
change '.versions.v1.min = 4'; put "v1: four copies, as load would have made"
until_true 90 "v1 has 4 copies ready" has_ready v1 4
sleep 10

mark "v2 placed beside, closed to callers"
change ".versions.v2 = $(version 2 exit) | .candidate = \"v2\""; put "v2 beside v1"
until_true 120 "v2 has 2 copies ready" has_ready v2 2
LOOK_NOTE="(candidate, before its proof)" look web "" "checkout-candidate.${ns}:80" "checkout.${ns}:80"
LOOK_NOTE="(candidate, before its proof)" LOOK_OVERRIDES='{"spec":{"securityContext":{"runAsNonRoot":true,"runAsUser":65532,"seccompProfile":{"type":"RuntimeDefault"}}}}' \
  look other "tenir.dev/scenario-of=checkout" "checkout-candidate.${ns}:80"

mark "v2 raised and opened"
change '.versions.v2.min = 4 | .versions.v2.open = true'; put "v2: four copies, open to the callers"
until_true 120 "v2 has 4 copies ready" has_ready v2 4
sleep 5
mark "switched to v2"
change '.live = "v2" | del(.candidate)'; put "the address goes to v2"; sleep 30
mark "back to v1"
change '.live = "v1"'; put "the address goes back to v1"; sleep 30
mark "to v2 again"
change '.live = "v2"'; put "the address goes to v2 again"; sleep 30
mark "v1 taken away (it stops at once on SIGTERM)"
change 'del(.versions.v1)'; put "v1 goes"
until_true 120 "v1 has no pod left" gone v1; sleep 10

mark "v3 comes, which finishes its answers on SIGTERM"
change ".versions.v3 = $(version 4 finish) | .versions.v3.open = true"; put "v3 beside v2, open"
until_true 120 "v3 has 4 copies ready" has_ready v3 4; sleep 5
change '.live = "v3"'; put "the address goes to v3"; sleep 15
mark "v2 taken away (it stops at once on SIGTERM)"
change 'del(.versions.v2)'; put "v2 goes"
until_true 120 "v2 has no pod left" gone v2; sleep 10

mark "v3 gets more memory"
change '.versions.v3.memory = "40Mi"'; put "v3: more memory"
until_true 240 "v3 has rolled" rolled v3; sleep 10
mark "v3 restarted by a mark"
change '.versions.v3.restarted = "1"'; put "v3: restarted"
until_true 240 "v3 has rolled" rolled v3; sleep 10

mark "v4 comes, which finishes too, and v3 is taken away"
change ".versions.v4 = $(version 4 finish) | .versions.v4.open = true"; put "v4 beside v3, open"
until_true 120 "v4 has 4 copies ready" has_ready v4 4; sleep 5
change '.live = "v4"'; put "the address goes to v4"; sleep 15
mark "v3 taken away (it finishes its answers on SIGTERM)"
change 'del(.versions.v3)'; put "v3 goes"
until_true 120 "v3 has no pod left" gone v3; sleep 10

mark "a node drained"
kubectl -n "${ns}" get pods -o wide | tee "${OUT}/before-drain.txt"
kubectl drain checks-worker --ignore-daemonsets --delete-emptydir-data --timeout=240s > "${OUT}/drain.log" 2>&1 || fact "the drain did not end"
tail -3 "${OUT}/drain.log"; until_true 120 "v4 has 4 copies after the drain" has_ready v4 4; sleep 10
kubectl uncordon checks-worker

mark "one copy killed"
pod="$(kubectl -n "${ns}" get pods -l tenir.dev/version=v4 -o name | head -1)"
node="$(kubectl -n "${ns}" get "${pod}" -o jsonpath='{.spec.nodeName}')"
id="$(kubectl -n "${ns}" get "${pod}" -o jsonpath='{.status.containerStatuses[0].containerID}')"
docker exec "${node}" crictl stop --timeout 0 "${id#containerd://}" || true
sleep 20

mark "control: no pause before the end, stops at once"
change '.versions.v4.sleep = 0 | .versions.v4.env.STOP = "exit"'; put "v4: without the pause"
until_true 240 "v4 has rolled" rolled v4; sleep 5
mark "control: the same, restarted"
change '.versions.v4.restarted = "2"'; put "v4: restarted without the pause"
until_true 240 "v4 has rolled" rolled v4; sleep 10
mark end
kubectl -n web delete pod fresh kept kept-post --grace-period=20; sleep 3
python3 "${here}/analyze.py" "${OUT}" fresh kept kept-post | tee -a "${OUT}/facts.txt"
