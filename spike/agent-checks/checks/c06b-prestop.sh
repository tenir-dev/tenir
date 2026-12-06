#!/usr/bin/env bash
# C6b: can Tenir hold SIGTERM back from a worker pod, with a preStop hook, long
# enough for the session driver to suspend the worker's actors synchronously, so
# that a plain image keeps its files when its worker pod is deleted gracefully?
#   1. which fields of the WorkerPool reach the Deployment's pod;
#   2. a preStop on the worker container, put on the Deployment beside the
#      controller's own fields, and C6 again with the plain image;
#   3. does the hook survive the controller's reconciliation (2 minutes, a
#      change of the pool, a roll).
source "$(dirname "${BASH_SOURCE[0]}")/../lib.sh"
AS=c6b
NS=tenir-workers
DEP=tenir-workers
HOOK_SECONDS=20
run kate create atespace "${AS}"
template_yaml "${AS}" plain "${SAMPLE}" yes 250 268435456 | run kate_in create actor-template -f -

# The runner's clock is stepped now and then (a negative duration was measured in run 12), so the times
# of this check come from the uptime, to 10 ms.
mono_ms() { awk '{printf "%d", $1 * 1000}' /proc/uptime; }
worker_of() { kate get actor "$1" -a "${AS}" 2>/dev/null | awk 'NR == 2 {print $5}'; }
wait_two_workers() { wait_for 300 "two active workers" bash -c '[[ $(kubectl -n spike exec toolbox -- kate get workers 2>/dev/null | grep -c WORKER_STATE_ACTIVE) -ge 2 ]]'; }

step "C6b 1: what the WorkerPool's schema holds for the pod, and what the Deployment holds"
kubectl get crd workerpools.ate.dev -o json \
  | jq -c '.spec.versions[] | {version: .name, template_fields: (.schema.openAPIV3Schema.properties.spec.properties.template.properties | keys)}' | tee -a "${CHECK_LOG}"
result "C6b the WorkerPool's template fields: $(kubectl get crd workerpools.ate.dev -o json | jq -c '[.spec.versions[0].schema.openAPIV3Schema.properties.spec.properties.template.properties | keys[]]')"
kubectl -n "${NS}" get deployment "${DEP}" -o json --show-managed-fields \
  | jq '{terminationGracePeriodSeconds: .spec.template.spec.terminationGracePeriodSeconds, containers: [.spec.template.spec.containers[] | {name, lifecycle}], managers: [.metadata.managedFields[] | {manager, operation}]}' \
  | tee -a "${CHECK_LOG}"
log "a pool that asks for lifecycle and terminationGracePeriodSeconds in its template"
kubectl apply --dry-run=server -f - <<'YAML' 2>&1 | tee -a "${CHECK_LOG}"
apiVersion: ate.dev/v1
kind: WorkerPool
metadata: { name: hook-ask, namespace: tenir-workers }
spec:
  replicas: 0
  sandboxClasses: [{ name: gvisor, configRef: { name: gvisor-default } }]
  workerImage: ghcr.io/agent-substrate/substrate/ateworker-gvisor:v1.0.1@sha256:fd0c6a46d6c69d485856171e632906e774594bea9d00011a4d7038be3e084a2a
  template:
    terminationGracePeriodSeconds: 120
    lifecycle: { preStop: { sleep: { seconds: 20 } } }
YAML
kubectl apply --dry-run=server --validate=false -o json -f - <<'YAML' 2>/dev/null | jq -c '{template: .spec.template}' | tee -a "${CHECK_LOG}"
apiVersion: ate.dev/v1
kind: WorkerPool
metadata: { name: hook-ask, namespace: tenir-workers }
spec:
  replicas: 0
  sandboxClasses: [{ name: gvisor, configRef: { name: gvisor-default } }]
  workerImage: ghcr.io/agent-substrate/substrate/ateworker-gvisor:v1.0.1@sha256:fd0c6a46d6c69d485856171e632906e774594bea9d00011a4d7038be3e084a2a
  template:
    terminationGracePeriodSeconds: 120
    lifecycle: { preStop: { sleep: { seconds: 20 } } }
YAML
wait_two_workers
pod0=$(kubectl -n "${NS}" get pods -l ate.dev/worker-pool="${DEP}" -o name 2>/dev/null | head -n 1 | sed 's|pod/||')
log "what the worker's image holds, for an exec hook: ${pod0}"
kubectl -n "${NS}" exec "${pod0}" -c worker -- sh -c 'echo has a shell' 2>&1 | head -n 2 | tee -a "${CHECK_LOG}"
kubectl -n "${NS}" exec "${pod0}" -c worker -- /bin/ls / 2>&1 | head -n 2 | tee -a "${CHECK_LOG}"

# One graceful deletion, timed, with a driver that reacts to the first sign: the
# worker's DRAINING in Substrate's API, or the pod's deletionTimestamp.
prepare() { # <actor> <mb of blob>
  kate create actor "$1" --template=plain -a "${AS}" >/dev/null 2>&1
  until_200 "${AS}/$1" /healthz >/dev/null
  via "${AS}/$1" "/note?name=saved" -X PUT --data 'saved' >/dev/null
  via "${AS}/$1" "/fill?mb=${2}&name=blob" -X POST | head -n 1 | tee -a "${CHECK_LOG}"
  kate suspend actor "$1" -a "${AS}" --mode=sync >/dev/null 2>&1
  until_200 "${AS}/$1" /healthz >/dev/null
  via "${AS}/$1" "/note?name=unsaved" -X PUT --data 'unsaved' >/dev/null
}
graceful() { # <label> <actor> <mb>
  local label=$1 actor=$2 mb=$3 pod t_del seen_term="" seen_drain="" t_s0="" t_s1="" src="" rc="" gone="" now
  wait_two_workers
  prepare "${actor}" "${mb}"
  pod=$(worker_of "${actor}"); pod=${pod#*/}
  log "${label}: the session is on ${pod}"
  kubectl -n "${NS}" logs -f "${pod}" --timestamps >"${OUT}/c06b-${actor}-oldpod.log" 2>&1 &
  local logpid=$!
  sleep 1
  t_del=$(mono_ms)
  kubectl -n "${NS}" delete pod "${pod}" --wait=false 2>&1 | tee -a "${CHECK_LOG}"
  dts=""
  while :; do
    now=$(mono_ms)
    ((now - t_del > 150000)) && break
    st=$(kate get workers 2>/dev/null | awk -v p="${NS}/${pod}" '$0 ~ p {print $3}')
    ts=$(kubectl -n "${NS}" get pod "${pod}" -o jsonpath='{.metadata.deletionTimestamp}' 2>/dev/null)
    [[ -z "${seen_term}" && -n "${ts}" ]] && { seen_term=$(mono_ms); dts=${ts}; }
    [[ -z "${seen_drain}" && "${st}" == WORKER_STATE_DRAINING ]] && seen_drain=$(mono_ms)
    if [[ -z "${t_s0}" && ( -n "${seen_term}" || -n "${seen_drain}" ) ]]; then
      [[ -n "${seen_drain}" ]] && src=DRAINING || src=deletionTimestamp
      t_s0=$(mono_ms)
      out=$(kate suspend actor "${actor}" -a "${AS}" --mode=sync 2>&1); rc=$?
      t_s1=$(mono_ms)
      log "${label}: sync suspend rc=${rc} in $(secs "${t_s0}" "${t_s1}")s: $(tr '\n' ' ' <<<"${out}" | cut -c1-260)"
    fi
    if [[ -n "${t_s1}" ]] && ! kubectl -n "${NS}" get pod "${pod}" >/dev/null 2>&1; then gone=$(mono_ms); break; fi
    sleep 0.1
  done
  kill "${logpid}" 2>/dev/null
  sig=$(grep -a 'Received signal' "${OUT}/c06b-${actor}-oldpod.log" | head -n 1 | awk '{print $1}')
  [[ -n "${sig}" && -n "${dts}" ]] && log "${label}: the pod's deletionTimestamp ${dts}; the worker received SIGTERM at ${sig} ($(( $(date -d "${sig}" +%s) - $(date -d "${dts}" +%s) )) s after it, to the second)"
  log "the old pod's log, from the signal to the end:"
  grep -a -i 'sigterm\|signal\|shutting\|drain\|terminat\|stopp' "${OUT}/c06b-${actor}-oldpod.log" | cut -c1-240 | tail -n 8 | tee -a "${CHECK_LOG}"
  result "C6b ${label}: pod terminating seen +$(secs "${t_del}" "${seen_term:-${t_del}}")s, DRAINING seen +$([[ -n "${seen_drain}" ]] && secs "${t_del}" "${seen_drain}" || echo never)s (driver reacted to ${src:-nothing}); sync suspend rc=${rc:-none} took $(secs "${t_s0:-0}" "${t_s1:-0}")s; old pod gone +$([[ -n "${gone}" ]] && secs "${t_del}" "${gone}" || echo not-within-150)s"
  log "actor state: $(actor_state "${AS}" "${actor}")"
  local r; r=$(until_200 "${AS}/${actor}" /healthz)
  log "after: ${r}; worker $(worker_of "${actor}")"
  result "C6b ${label}: the session after: state $(actor_state "${AS}" "${actor}"), time to 200 ${r}, worker $(worker_of "${actor}") (was ${pod}); saved=[$(via "${AS}/${actor}" "/note?name=saved" | head -n 1)] unsaved=[$(via "${AS}/${actor}" "/note?name=unsaved" | head -n 1)] file=$(via "${AS}/${actor}" "/sum?name=blob" | head -n 1 | cut -c1-90)"
  if [[ "$(actor_state "${AS}" "${actor}")" == ACTOR_STATE_CRASHED ]]; then run kate revert actor "${actor}" -a "${AS}"; fi
}

step "C6b 2a: the baseline, no hook: the plain image, deleted gracefully (as C6)"
graceful "no hook" w0 20

step "C6b 2b: a preStop of ${HOOK_SECONDS} s on the worker container, put on the Deployment beside the controller's fields (server-side apply, its own field manager)"
kubectl apply --server-side --field-manager=tenir-spike -f - <<YAML 2>&1 | tee -a "${CHECK_LOG}"
apiVersion: apps/v1
kind: Deployment
metadata: { name: ${DEP}, namespace: ${NS} }
spec:
  template:
    spec:
      containers:
        - name: worker
          lifecycle:
            preStop:
              sleep: { seconds: ${HOOK_SECONDS} }
YAML
kubectl -n "${NS}" rollout status deployment/"${DEP}" --timeout=8m 2>&1 | tee -a "${CHECK_LOG}"
kubectl -n "${NS}" get deployment "${DEP}" -o json --show-managed-fields | jq '{terminationGracePeriodSeconds: .spec.template.spec.terminationGracePeriodSeconds, lifecycle: [.spec.template.spec.containers[].lifecycle], managers: [.metadata.managedFields[] | {manager, operation}]}' | tee -a "${CHECK_LOG}"
kubectl -n "${NS}" get pods -l ate.dev/worker-pool="${DEP}" -o json | jq -c '[.items[] | {pod: .metadata.name, lifecycle: .spec.containers[0].lifecycle, grace: .spec.terminationGracePeriodSeconds}]' | tee -a "${CHECK_LOG}"
wait_two_workers

step "C6b 2c: the plain image, deleted gracefully, with the hook"
graceful "preStop ${HOOK_SECONDS} s" w1 20
step "C6b 2d: the same with 100 MB of kept files"
graceful "preStop ${HOOK_SECONDS} s, 100 MB" w2 100

step "C6b 3: does the hook survive the controller's reconciliation? 2 minutes, a change of the pool, a roll"
t0=$(mono_ms)
bumped=""
for i in $(seq 1 12); do
  h=$(kubectl -n "${NS}" get deployment "${DEP}" -o jsonpath='{.spec.template.spec.containers[0].lifecycle}' 2>&1)
  g=$(kubectl -n "${NS}" get deployment "${DEP}" -o jsonpath='{.metadata.generation}/{.metadata.resourceVersion}' 2>&1)
  log "t+$(secs "${t0}" "$(mono_ms)")s hook=${h} generation/rv=${g}"
  if ((i == 4)) && [[ -z "${bumped}" ]]; then
    bumped=1
    log "a change of the WorkerPool's template (an annotation), which the controller applies as a roll"
    kubectl -n "${NS}" patch workerpool "${DEP}" --type=merge -p '{"spec":{"template":{"annotations":{"spike/bump":"1"}}}}' 2>&1 | tee -a "${CHECK_LOG}"
  fi
  sleep 10
done
kubectl -n "${NS}" rollout status deployment/"${DEP}" --timeout=8m 2>&1 | tee -a "${CHECK_LOG}"
result "C6b after 2 minutes, a pool change and a roll: the Deployment's hook $(kubectl -n "${NS}" get deployment "${DEP}" -o jsonpath='{.spec.template.spec.containers[0].lifecycle}'); the pods': $(kubectl -n "${NS}" get pods -l ate.dev/worker-pool="${DEP}" -o json | jq -c '[.items[] | {pod: .metadata.name, preStop: .spec.containers[0].lifecycle.preStop, annotation: .metadata.annotations["spike/bump"]}]')"
kubectl -n "${NS}" get deployment "${DEP}" -o json --show-managed-fields | jq -c '[.metadata.managedFields[] | {manager, operation, hook: (.fieldsV1 | tostring | contains("lifecycle"))}]' | tee -a "${CHECK_LOG}"
step "C6b 3b: the plain image once more, on the pods the roll made"
graceful "preStop ${HOOK_SECONDS} s, after the roll" w3 20
snapshot_cluster c06b
