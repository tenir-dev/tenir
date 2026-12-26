#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Who reaches a service, and whom it reaches: a named service of its team and
# one of another team, every pod of a named namespace, and everyone else.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
source "${here}/lib.sh"
git_up; ground
kubectl apply -f "${here}/callers.yaml"
cat > "${state}" <<'JSON'
{ "live": "v1",
  "versions": { "v1": { "min": 2, "max": 2, "replicas": 2, "autoscaler": false, "open": true } },
  "callers": [
    { "podSelector": { "matchLabels": { "tenir.dev/service": "cart" } } },
    { "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": "tenir-services-desk" } },
      "podSelector": { "matchLabels": { "tenir.dev/service": "mail" } } },
    { "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": "web" } } } ] }
JSON
put "checkout, called by shop/cart, desk/mail and the namespace web"
until_true 120 "checkout has 2 copies ready" has_ready v1 2
sleep 5
address="checkout.${ns}:80"
pod_ip="$(kubectl -n "${ns}" get pods -l tenir.dev/version=v1 -o jsonpath='{.items[0].status.podIP}')"
pod_node="$(kubectl -n "${ns}" get pods -l tenir.dev/version=v1 -o jsonpath='{.items[0].spec.nodeName}')"

fact "--- into checkout"
LOOK_NOTE="(listed)" look "${ns}" '{"tenir.dev/service":"cart"}' "${address}" "${pod_ip}:8080"
LOOK_NOTE="(listed)" look tenir-services-desk '{"tenir.dev/service":"mail"}' "${address}"
LOOK_NOTE="(listed)" look web '{}' "${address}" "${pod_ip}:8080"
LOOK_NOTE="(same team, not listed)" look "${ns}" '{"tenir.dev/service":"stock"}' "${address}" "${pod_ip}:8080"
LOOK_NOTE="(same team, no label)" look "${ns}" '{}' "${address}" "${pod_ip}:8080"
LOOK_NOTE="(other team, not listed)" look tenir-services-desk '{"tenir.dev/service":"news"}' "${address}" "${pod_ip}:8080"
LOOK_NOTE="(other namespace)" look other '{}' "${address}" "${pod_ip}:8080"
LOOK_NOTE="(other namespace, with cart's label)" look other '{"tenir.dev/service":"cart"}' "${address}" "${pod_ip}:8080"
LOOK_NOTE="(other namespace, on the node's network, same node)" \
  LOOK_POD=".spec.hostNetwork = true | .spec.nodeName = \"${pod_node}\"" look other '{}' "${pod_ip}:8080"
LOOK_NOTE="(other namespace, on the node's network, another node)" \
  LOOK_POD='.spec.hostNetwork = true | .spec.nodeName = "checks-control-plane" | .spec.tolerations = [{operator: "Exists"}]' \
  look other '{}' "${pod_ip}:8080"

fact "--- out of checkout, by the policy of its own version"
api="$(kubectl get service kubernetes -o jsonpath='{.spec.clusterIP}')"
other_ip="$(kubectl -n other get pod plain -o jsonpath='{.status.podIP}')"
node_ip="$(kubectl get node checks-worker2 -o jsonpath='{.status.addresses[0].address}')"
LOOK_NOTE="(as a copy of checkout)" look "${ns}" '{"tenir.dev/service":"checkout","tenir.dev/version":"v1"}' \
  "example.com:443" "example.com:80" "1.1.1.1:443" "${api}:443" "${other_ip}:8080" "${node_ip}:10250" "169.254.169.254:80" "169.254.169.254:443"

fact "--- when a caller is taken out, and a connection that it holds"
caller kept -url "http://${address}/pay" -rate 20
sleep 5
change '.callers |= map(select(.namespaceSelector.matchLabels["kubernetes.io/metadata.name"] != "web"))'
mark "web leaves the callers"
put "web is no caller any more"
sleep 20
LOOK_NOTE="(no longer listed)" look web '{}' "${address}"
mark "web leaves the callers, 20 s later"
sleep 15; mark end
python3 "${here}/analyze.py" "${OUT}" kept | tee -a "${OUT}/facts.txt"
