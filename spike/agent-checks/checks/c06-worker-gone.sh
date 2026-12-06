#!/usr/bin/env bash
# C6: when a worker pod is deleted, does the driver see DRAINING in time to
# suspend, and does the session resume on another worker with its files? What
# happens when the pod is killed without warning?
source "$(dirname "${BASH_SOURCE[0]}")/../lib.sh"
AS=c6
run kate create atespace "${AS}"
for mode in default log exit; do
  template_yaml "${AS}" "term-${mode}" "${SAMPLE}" yes 250 268435456 "[{\"name\":\"TERM_MODE\",\"value\":\"${mode}\"}]" | run kate_in create actor-template -f -
done

# The same image, started through a shell that ignores SIGTERM before it execs the
# image's own command: ignored signals stay ignored across exec. This is a
# template's command, not a change of the image.
template_yaml "${AS}" term-wrapped "${SAMPLE}" yes 250 268435456 "[]" \
  | jq '.containers[0].command = ["/bin/sh", "-c", "trap \"\" TERM; exec python3 -u /srv/server.py"]' \
  | run kate_in create actor-template -f -

worker_of() { kate get actor "$1" -a "${AS}" 2>/dev/null | awk 'NR == 2 {print $5}'; }
active_workers() { kate get workers 2>/dev/null | grep -c WORKER_STATE_ACTIVE; }
wait_two_workers() { wait_for 300 "two active workers" bash -c '[[ $(kubectl -n spike exec toolbox -- kate get workers 2>/dev/null | grep -c WORKER_STATE_ACTIVE) -ge 2 ]]'; }
wait_two_workers
run kate get workers

# A session with a saved file and a later one.
prepare() { # <actor> <template>
  kate create actor "$1" --template="$2" -a "${AS}" >/dev/null 2>&1
  until_200 "${AS}/$1" /healthz | tee -a "${CHECK_LOG}"
  via "${AS}/$1" "/note?name=saved" -X PUT --data 'saved' >/dev/null
  via "${AS}/$1" "/fill?mb=20&name=blob" -X POST | head -n 1 | tee -a "${CHECK_LOG}"
  kate suspend actor "$1" -a "${AS}" --mode=sync >/dev/null 2>&1
  until_200 "${AS}/$1" /healthz | tee -a "${CHECK_LOG}"
  via "${AS}/$1" "/note?name=unsaved" -X PUT --data 'unsaved' >/dev/null
}
verify() { # <actor>
  local actor=$1 out r
  r=$(until_200 "${AS}/${actor}" /healthz)
  result "C6 ${actor}: after the worker's end, time to 200 (ms, requests, last): ${r}"
  out=$(MAXTIME=60 via "${AS}/${actor}" /whoami | tr '\n' ' ')
  log "${actor} after: ${out} worker=$(worker_of "${actor}")"
  log "  saved=[$(via "${AS}/${actor}" "/note?name=saved" | head -n 1)] unsaved=[$(via "${AS}/${actor}" "/note?name=unsaved" | head -n 1)] file=$(via "${AS}/${actor}" "/sum?name=blob" | head -n 1)"
  result "C6 ${actor} after the worker's end: ${out:0:160}; saved=[$(via "${AS}/${actor}" "/note?name=saved" | head -n 1)] unsaved=[$(via "${AS}/${actor}" "/note?name=unsaved" | head -n 1)]"
}

graceful() { # <actor> <term mode>
  local actor=$1 mode=$2 pod t_del
  step "C6 graceful: the pod of a running session is deleted; the driver suspends it once the worker is DRAINING (process on SIGTERM: ${mode})"
  prepare "${actor}" "term-${mode}"
  pod=$(worker_of "${actor}"); pod=${pod#*/}
  log "worker pod: ${pod}"
  # The driver, in the toolbox: watches the worker, suspends the session when it drains.
  kubectl -n spike exec toolbox -- sh -c "
    P=${pod}; A=${actor}
    t0=\$(date +%s%3N)
    while [ \$(( \$(date +%s%3N) - t0 )) -lt 120000 ]; do
      st=\$(kate get workers 2>/dev/null | awk -v p=\"tenir-workers/\$P\" '\$0 ~ p {print \$3}')
      echo \"\$(date +%s%3N) worker=\$st\"
      if [ \"\$st\" = WORKER_STATE_DRAINING ]; then
        s=\$(date +%s%3N)
        kate suspend actor \$A -a ${AS} --mode=sync >/tmp/drain-suspend.out 2>&1
        echo \"\$(date +%s%3N) driver: sync suspend rc=\$? took \$(( \$(date +%s%3N) - s ))ms: \$(tr '\n' ' ' </tmp/drain-suspend.out | cut -c1-300)\"
        break
      fi
      sleep 0.2
    done" >"${OUT}/c06-${actor}-driver.txt" 2>&1 &
  watcher=$!
  sleep 2
  t_del=$(now_ms)
  kubectl -n tenir-workers delete pod "${pod}" --wait=false 2>&1 | tee -a "${CHECK_LOG}"
  # What the actor's process did while the worker was told to stop.
  for _ in 1 2 3; do
    log "t+$(secs "${t_del}" "$(now_ms)")s state=$(actor_state "${AS}" "${actor}") request: $(MAXTIME=5 via "${AS}/${actor}" /whoami 2>&1 | tr '\n' ' ' | cut -c1-160)"
    sleep 1
  done
  wait "${watcher}"
  awk -v d="${t_del}" '$1 ~ /^[0-9]+$/ {printf "t+%.1fs %s\n", ($1 - d) / 1000, substr($0, index($0, " ") + 1)}' "${OUT}/c06-${actor}-driver.txt" | uniq -f1 | tee -a "${CHECK_LOG}"
  first_drain=$(awk -v d="${t_del}" '/WORKER_STATE_DRAINING/ {printf "%.1f", ($1 - d) / 1000; exit}' "${OUT}/c06-${actor}-driver.txt")
  result "C6 graceful (${mode}): the worker showed DRAINING ${first_drain:-never} s after the pod's deletion; $(grep 'driver:' "${OUT}/c06-${actor}-driver.txt" | cut -c1-260)"
  log "the pod: $(kubectl -n tenir-workers get pod "${pod}" -o jsonpath='{.metadata.deletionTimestamp} {.status.phase}' 2>&1)"
  t=0; until ! kubectl -n tenir-workers get pod "${pod}" >/dev/null 2>&1 || ((t > 120)); do sleep 1; t=$((t + 1)); done
  result "C6 graceful (${mode}): the old pod was gone ${t} s after the driver's suspend"
  log "actor state: $(actor_state "${AS}" "${actor}")"
  log "the sample's own log: $(kate logs actor "${actor}" -a "${AS}" 2>&1 | grep -i 'sigterm' | tail -n 3)"
  verify "${actor}"
  wait_two_workers
}
graceful w1 default
graceful w2 log
graceful w3 exit
graceful w5 wrapped

step "C6 killed without warning: the pod is deleted with no grace period"
prepare w4 term-default
pod=$(worker_of w4); pod=${pod#*/}
log "worker pod: ${pod}"
t_del=$(now_ms)
kubectl -n tenir-workers delete pod "${pod}" --grace-period=0 --force 2>&1 | tee -a "${CHECK_LOG}"
for i in $(seq 1 45); do
  st=$(actor_state "${AS}" w4)
  log "t+$(secs "${t_del}" "$(now_ms)")s w4 state=${st:-?} worker=$(worker_of w4)"
  if ((i % 5 == 1)); then
    log "  request: $(MAXTIME=8 via "${AS}/w4" /healthz 2>&1 | tr '\n' ' ' | cut -c1-200)"
  fi
  [[ "${st}" == ACTOR_STATE_CRASHED ]] && { result "C6 killed: the actor was CRASHED $(secs "${t_del}" "$(now_ms)")s after the pod was force-deleted"; break; }
  sleep 2
done
result "C6 killed: state after the loop: $(actor_state "${AS}" w4)"
kate get actor w4 -a "${AS}" -o yaml | tee -a "${CHECK_LOG}" | head -n 60 >/dev/null
t0=$(now_ms)
run kate revert actor w4 -a "${AS}"
result "C6 killed: revert took $(secs "${t0}" "$(now_ms)")s"
verify w4
snapshot_cluster c06
