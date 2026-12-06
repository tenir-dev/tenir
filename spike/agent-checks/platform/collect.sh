#!/usr/bin/env bash
# Collects what the platform's components logged, whatever happened.
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=../lib.sh
source "${here}/../lib.sh"
d="${OUT}/component-logs"
mkdir -p "${d}"
kubectl get pods -A -o wide >"${d}/pods-all.txt" 2>&1
kubectl get events -A --sort-by=.lastTimestamp >"${d}/events-all.txt" 2>&1
for pod in $(kubectl -n ate-system get pods -o name 2>/dev/null); do
  n=${pod#pod/}
  kubectl -n ate-system logs "${pod}" --all-containers --tail=3000 >"${d}/ate-system-${n}.log" 2>&1
  kubectl -n ate-system logs "${pod}" --all-containers --previous --tail=500 >"${d}/ate-system-${n}.previous.log" 2>&1 || rm -f "${d}/ate-system-${n}.previous.log"
done
for pod in $(kubectl -n tenir-workers get pods -o name 2>/dev/null); do
  n=${pod#pod/}
  kubectl -n tenir-workers logs "${pod}" --all-containers --tail=5000 >"${d}/worker-${n}.log" 2>&1
done
for ns in tenir-door ax-system spike; do
  for pod in $(kubectl -n "${ns}" get pods -o name 2>/dev/null); do
    n=${pod#pod/}
    kubectl -n "${ns}" logs "${pod}" --all-containers --tail=3000 >"${d}/${ns}-${n}.log" 2>&1
  done
done
kate get actors -A >"${d}/actors.txt" 2>&1
kate get workers >"${d}/workers.txt" 2>&1
kubectl get --raw /metrics 2>/dev/null | head -n 0
exit 0
