#!/usr/bin/env bash
# C4: what does v1.0.1 report when an agent's process exits, when it exceeds
# its memory, and when its sandbox is killed? Does RevertActor bring it back?
source "$(dirname "${BASH_SOURCE[0]}")/../lib.sh"
AS=c4
NODE=tenir-suite-control-plane
run kate create atespace "${AS}"
template_yaml "${AS}" plain "${SAMPLE}" yes 250 268435456 | run kate_in create actor-template -f -
template_yaml "${AS}" small "${SAMPLE}" yes 250 134217728 | run kate_in create actor-template -f -

worker_of() { kate get actor "$1" -a "${AS}" 2>/dev/null | awk 'NR == 2 {print $5}'; }

# observe <actor> <seconds>: the actor's state every 2 seconds, and a request
# through the router every 10 seconds, each with its time since the trigger.
observe() {
  local actor=$1 secs=$2 t0 i st w out
  seen_crash=""
  t0=$(now_ms)
  for ((i = 0; i * 2 < secs; i++)); do
    st=$(actor_state "${AS}" "${actor}")
    w=$(worker_of "${actor}")
    log "t+$(secs "${t0}" "$(now_ms)")s ${actor}: state=${st:-?} worker=${w}"
    if [[ "${st}" == ACTOR_STATE_CRASHED && -z "${seen_crash:-}" ]]; then
      seen_crash=1
      result "C4 ${actor}: first seen ACTOR_STATE_CRASHED $(secs "${t0}" "$(now_ms)") s after the trigger (polled every 2-3 s)"
    fi
    if ((i % 5 == 2)); then
      out=$(MAXTIME=10 via "${AS}/${actor}" /healthz 2>&1 | tr '\n' ' ')
      log "t+$(secs "${t0}" "$(now_ms)")s ${actor}: request via the router: ${out:0:200}"
    fi
    sleep 1
  done
}

# case <name> <how> <template> <trigger>: set up, break it, watch, revert.
run_case() {
  local actor=$1 how=$2 tmpl=$3 t0 st
  step "C4 case: ${how}"
  run kate create actor "${actor}" --template="${tmpl}" -a "${AS}"
  until_200 "${AS}/${actor}" /healthz | tee -a "${CHECK_LOG}"
  via "${AS}/${actor}" "/note?name=saved" -X PUT --data 'saved before the last suspend' >/dev/null
  run kate suspend actor "${actor}" -a "${AS}" --mode=sync
  until_200 "${AS}/${actor}" /healthz | tee -a "${CHECK_LOG}"
  via "${AS}/${actor}" "/note?name=unsaved" -X PUT --data 'written after the last durable snapshot' >/dev/null
  log "worker before: $(worker_of "${actor}")"
  kate get actor "${actor}" -a "${AS}" -o yaml >"${OUT}/c04-${actor}-before.yaml" 2>&1
  t0=$(now_ms)
  case "${how}" in
    "process exits")
      via "${AS}/${actor}" "/die?how=exit&code=3" | tee -a "${CHECK_LOG}" ;;
    "memory over the limit")
      via "${AS}/${actor}" "/die?how=oom" | tee -a "${CHECK_LOG}" ;;
    "sandbox killed")
      docker exec "${NODE}" sh -c 'ps -eo pid,ppid,etime,args | grep -i "runsc\|gvisor" | grep -v grep' 2>&1 | tee -a "${CHECK_LOG}" | cut -c1-260
      docker exec "${NODE}" sh -c 'pkill -9 -f "runsc.*(boot|run)" ; echo "killed: $?"' 2>&1 | tee -a "${CHECK_LOG}"
      docker exec "${NODE}" sh -c 'ps -eo pid,args | grep -i "runsc" | grep -v grep | wc -l' 2>&1 | tee -a "${CHECK_LOG}" ;;
  esac
  log "triggered at ${t0}"
  observe "${actor}" 90
  kate get actor "${actor}" -a "${AS}" -o yaml >"${OUT}/c04-${actor}-after.yaml" 2>&1
  jq -n --rawfile y "${OUT}/c04-${actor}-after.yaml" '$y' >/dev/null 2>&1
  grep -i -A8 'crash\|state' "${OUT}/c04-${actor}-after.yaml" | head -n 30 | tee -a "${CHECK_LOG}"
  st=$(actor_state "${AS}" "${actor}")
  result "C4 ${how}: state 90 s later ${st}"
  step "C4 ${how}: RevertActor"
  t0=$(now_ms)
  run kate revert actor "${actor}" -a "${AS}"
  result "C4 ${how}: revert took $(secs "${t0}" "$(now_ms)")s, state now $(actor_state "${AS}" "${actor}")"
  out=$(until_200 "${AS}/${actor}" /healthz)
  result "C4 ${how}: after revert, time to 200 (ms, requests, last): ${out}"
  saved=$(via "${AS}/${actor}" "/note?name=saved" | head -n 1)
  unsaved=$(via "${AS}/${actor}" "/note?name=unsaved" | head -n 1)
  result "C4 ${how}: after revert saved=[${saved}] unsaved=[${unsaved}]"
}

run_case e1 "process exits" plain
run_case m1 "memory over the limit" small
run_case k1 "sandbox killed" plain
step "C4: what the workers logged about the three actors"
for pod in $(kubectl -n tenir-workers get pods -o name); do
  kubectl -n tenir-workers logs "${pod}" --tail=3000 2>&1 | grep -i 'e1\|m1\|k1\|exit\|crash\|oom\|killed\|died\|memory' | tail -n 40 | cut -c1-300 | tee -a "${CHECK_LOG}"
done
snapshot_cluster c04
