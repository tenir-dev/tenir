#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Two versions of one model, each with its own picker, behind a plain Envoy
# that asks the pickers itself: callers' tokens, classes, bodies the size of
# a document, the switch by weight, and a picker that is down.
set -uo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
. "${here}/lib.sh"

kubectl create namespace "${ns}"; kubectl create namespace tenir-door; kubectl create namespace growth
kubectl -n growth create serviceaccount assistant; kubectl -n growth create serviceaccount stranger
{ version sa-a; echo ---; version sa-b; } > "${OUT}/versions.yaml"
for _ in 1 2 3 4 5 6; do kubectl apply -f "${OUT}/versions.yaml" && break; sleep 10; done
{ objectives sa-a; objectives sa-b; } | kubectl apply -f -
for v in sa-a sa-b; do
  kubectl -n "${ns}" wait llmisvc/$v --for=condition=Ready --timeout=300s && fact "$v: Ready" || fact "$v: NOT ready in 300 s"
  kubectl -n "${ns}" rollout status deployment/$v-router --timeout=180s && fact "$v: router ready" || { kubectl -n "${ns}" logs deployment/$v-router --tail=30; fact "$v: router NOT ready"; }
  kubectl -n "${ns}" get llmisvc/$v -o json | jq -r '.status.conditions[] | "FACT '$v' condition \(.type)=\(.status) \(.reason // "") \(.message // "")"' | tee -a "${OUT}/facts.txt"
done
kubectl -n "${ns}" get all,sa,role,rolebinding,secret,inferencepools.inference.networking.k8s.io,inferenceobjectives.llm-d.ai -o name | sort | sed 's/^/FACT object /' | tee -a "${OUT}/facts.txt"
kubectl get clusterrolebinding -o name | grep sa- | sed 's/^/FACT cluster object /' | tee -a "${OUT}/facts.txt"
kubectl -n "${ns}" get llmisvc sa-a -o yaml > "${OUT}/sa-a.yaml"
kubectl -n "${ns}" get deploy -o yaml > "${OUT}/deployments.yaml"

kubectl get --raw /openid/v1/jwks > "${PRIVATE}/jwks.json"
issuer="$(kubectl get --raw /.well-known/openid-configuration | jq -r .issuer)"
weights() { python3 "${here}/door.py" "${PRIVATE}/jwks.json" "${issuer}" "$@" | kubectl apply -f - >/dev/null; }
weights sa-a=100 sa-b=0
kubectl apply -f "${here}/door.yaml"
kubectl -n tenir-door rollout status deployment/door --timeout=120s || { kubectl -n tenir-door logs deployment/door --tail=40; fact "the door did not start"; exit 1; }
node="$(kubectl get nodes -o jsonpath='{.items[0].status.addresses[?(@.type=="InternalIP")].address}')"
url="http://${node}:30080"
for who in assistant stranger; do kubectl -n growth create token $who --audience models.tenir-door.svc --duration 2h > "${PRIVATE}/$who.token"; done
kubectl -n growth create token assistant --duration 1h > "${PRIVATE}/wrong-audience.token"
sleep 8

ask() { # token class words -> code
  python3 - "$3" > "${OUT}/body.json" <<'PY'
import json, sys
print(json.dumps({"model": "support-assistant", "max_tokens": 5, "messages": [{"role": "user", "content": "x" * int(sys.argv[1])}]}))
PY
  local with=()
  [[ -z "$1" ]] || with+=(-H "Authorization: Bearer $(cat "$1")")
  [[ -z "$2" ]] || with+=(-H "Tenir-Class: $2")
  curl -s -m 60 -o "${OUT}/answer" -w '%{http_code}' "${with[@]}" -H 'Content-Type: application/json' \
    --data-binary @"${OUT}/body.json" "${url}/v1/chat/completions"
}
fact "named caller: $(ask "${PRIVATE}/assistant.token" chat 100) $(head -c 200 "${OUT}/answer")"
fact "caller not named: $(ask "${PRIVATE}/stranger.token" chat 100) $(head -c 100 "${OUT}/answer")"
fact "token for another audience: $(ask "${PRIVATE}/wrong-audience.token" chat 100) $(head -c 100 "${OUT}/answer")"
fact "no token: $(ask "" chat 100) $(head -c 100 "${OUT}/answer")"
for size in 1000 40000 400000 1000000 3000000; do
  fact "body of ${size} characters: $(ask "${PRIVATE}/assistant.token" documents "${size}") $(head -c 160 "${OUT}/answer")"
done

fact "each class: $(python3 "${here}/load.py" "${url}" "${PRIVATE}/assistant.token" 20 6 "${OUT}/classes.jsonl" chat,documents,batch,none)"
epp() { # version
  local pod; pod="$(kubectl -n "${ns}" get pods -o name | grep "$1-router" | head -1)"
  kubectl -n "${ns}" port-forward "${pod}" 19090:9090 >/dev/null 2>&1 & local pf=$!
  sleep 3
  curl -s -m 10 http://localhost:19090/metrics > "${OUT}/metrics-$1.txt"
  kill $pf
}
epp sa-a
grep -E '^llm_d_epp_(request_ttft_seconds|request_streaming_tpot_seconds|request_input_tokens|request_output_tokens|request_cached_tokens)_count' "${OUT}/metrics-sa-a.txt" | sed 's/^/FACT metric /' | tee -a "${OUT}/facts.txt"

# The switch by weight, under load: 0 -> 50 -> 100, then what a version at
# weight 0 still gets.
python3 "${here}/load.py" "${url}" "${PRIVATE}/assistant.token" 220 5 "${OUT}/switch.jsonl" chat > "${OUT}/switch.txt" & load=$!
sleep 20; weights sa-a=50 sa-b=50; date +%s.%N > "${OUT}/at50"; sleep 100; weights sa-a=0 sa-b=100; date +%s.%N > "${OUT}/at100"; wait $load
fact "switch under load: $(cat "${OUT}/switch.txt")"
python3 - "${OUT}" <<'PY' | tee -a "${OUT}/facts.txt"
import json, sys
o = sys.argv[1]; rows = [json.loads(l) for l in open(o + "/switch.jsonl")]
a, b = float(open(o + "/at50").read()), float(open(o + "/at100").read())
first = next((r["at"] for r in rows if r.get("version") == "sa-b"), None)
last = max((r["at"] for r in rows if r.get("version") == "sa-a"), default=None)
mid = [r for r in rows if first and first <= r["at"] < b]
print(f"FACT first request on the new version {first and round(first - a, 1)} s after the weights were applied; last on the old one {last and round(last - b, 1)} s after they went to 0")
print(f"FACT between: {sum(r.get('version') == 'sa-b' for r in mid)} of {len(mid)} on the new version")
PY
weights sa-a=100 sa-b=0; sleep 100
fact "back, and the version at weight 0: $(python3 "${here}/load.py" "${url}" "${PRIVATE}/assistant.token" 20 10 "${OUT}/back.jsonl" chat)"

# The picker down, drained and then killed, under load.
picker="$(kubectl -n "${ns}" get deploy -o name | grep 'sa-a-router')"
# Too much for two pods of 8 at once: batch is refused, chat is not.
fact "more than the model can take: $(python3 "${here}/load.py" "${url}" "${PRIVATE}/assistant.token" 25 14 "${OUT}/full.jsonl" chat,batch 100)"
python3 - "${OUT}/full.jsonl" <<'PY' | tee -a "${OUT}/facts.txt"
import collections, json, sys
rows = [json.loads(l) for l in open(sys.argv[1])]
print("FACT refused by class:", dict(collections.Counter((r["class"], r.get("code")) for r in rows)), next((r.get("body") for r in rows if r.get("code") == 429), None))
PY
sleep 15

for how in frozen drained killed; do
  python3 "${here}/load.py" "${url}" "${PRIVATE}/assistant.token" 150 5 "${OUT}/picker-${how}.jsonl" chat,documents 100 > "${OUT}/picker-${how}.txt" & load=$!
  sleep 15; down=$(date +%s)
  [[ "${how}" == frozen ]] && docker exec model-checks-control-plane pkill -STOP -x epp && sleep 60
  kubectl -n "${ns}" scale "${picker}" --replicas=0 >/dev/null
  if [[ "${how}" == killed ]]; then
    kubectl -n "${ns}" get pods -o name | grep 'sa-a-router' | xargs -r kubectl -n "${ns}" delete --grace-period=0 --force >/dev/null 2>&1
  fi
  [[ "${how}" == frozen ]] || sleep 80; kubectl -n "${ns}" scale "${picker}" --replicas=1 >/dev/null; wait $load
  fact "picker ${how}: $(cat "${OUT}/picker-${how}.txt")"
  python3 - "${OUT}/picker-${how}.jsonl" "${down}" <<'PY' | tee -a "${OUT}/facts.txt"
import json, sys
rows = [json.loads(l) for l in open(sys.argv[1])]; down = float(sys.argv[2])
bad = [r for r in rows if not (r.get("code") == 200 and r.get("done"))]
slow = [r for r in rows if r.get("ttft", 0) > 1]
print("FACT not answered:", [(round(r["at"] - down, 1), r.get("code"), r.get("error"), r.get("body"), r["took"]) for r in bad][:12], "in all", len(bad))
print("FACT slower than 1 s to the first token:", [(round(r["at"] - down, 1), r["ttft"]) for r in slow][:12], "in all", len(slow))
PY
  kubectl -n "${ns}" rollout status "${picker}" --timeout=180s
done
# A pod of the model leaves while it streams, as on a node that is drained,
# then one is killed with no grace at all.
for how in drained killed; do
  python3 "${here}/load.py" "${url}" "${PRIVATE}/assistant.token" 60 5 "${OUT}/pod-${how}.jsonl" chat 100 > "${OUT}/pod-${how}.txt" & load=$!
  sleep 15; pod="$(kubectl -n "${ns}" get pods -o name | grep 'sa-a-kserve' | head -1)"
  if [[ "${how}" == killed ]]; then kubectl -n "${ns}" delete "${pod}" --grace-period=0 --force >/dev/null 2>&1; else kubectl -n "${ns}" delete "${pod}" --wait=false >/dev/null; fi
  wait $load
  fact "one of two model pods ${how}: $(cat "${OUT}/pod-${how}.txt")"
  kubectl -n "${ns}" rollout status deployment/sa-a-kserve --timeout=180s
done
kubectl -n tenir-door logs deployment/door --tail=-1 > "${OUT}/door.log"
python3 - "${OUT}/door.log" <<'PY' | tee -a "${OUT}/facts.txt"
import collections, json, sys
c = collections.Counter()
for l in open(sys.argv[1]):
    if l.startswith("{"):
        r = json.loads(l); p = r.get("picked")
        c["no pick" if not p else "as picked" if p == r.get("host") else "elsewhere"] += 1
print("FACT where requests went against the router's pick:", dict(c))
PY
curl -s "http://${node}:30190/stats" | grep -E 'ext_proc|membership|override' > "${OUT}/door-stats.txt"
grep -E 'failure_mode_allowed|streams_failed|streams_started' "${OUT}/door-stats.txt" | sed 's/^/FACT door /' | tee -a "${OUT}/facts.txt"
fact "the whole cluster asks for: $(kubectl describe node | grep -A6 'Allocated resources' | grep -E 'cpu|memory' | tr -s ' ' | tr '\n' ';')"
