#!/usr/bin/env bash
# C10: do a worker's limits bound what is placed on it, and does a full pool
# hold a request for 5 seconds and then answer 503?
source "$(dirname "${BASH_SOURCE[0]}")/../lib.sh"
AS=c10
step "C10: room for a third worker on the runner: the default pool goes down to one"
kubectl -n tenir-workers patch workerpool tenir-workers --type merge -p '{"spec":{"replicas":1}}' 2>&1 | tee -a "${CHECK_LOG}"
sleep 15
step "C10: a pool of its own: one worker of 1 CPU and 1 GiB, labelled workload=cap"
kubectl apply -f - <<'YAML' 2>&1 | tee -a "${CHECK_LOG}"
apiVersion: ate.dev/v1
kind: WorkerPool
metadata:
  name: cap
  namespace: tenir-workers
  labels: { workload: cap }
spec:
  replicas: 1
  sandboxClasses:
    - name: gvisor
      configRef: { name: gvisor-default }
  template:
    resources:
      requests: { cpu: "1", memory: 1Gi }
      limits: { cpu: "1", memory: 1Gi }
  workerImage: ghcr.io/agent-substrate/substrate/ateworker-gvisor:v1.0.1@sha256:fd0c6a46d6c69d485856171e632906e774594bea9d00011a4d7038be3e084a2a
YAML
wait_for 300 "the cap pool's Deployment" kubectl -n tenir-workers get deployment cap
kubectl -n tenir-workers rollout status deployment/cap --timeout=5m 2>&1 | tee -a "${CHECK_LOG}"
sleep 10
run kate get workers
kate get workers -o json | jq '.' >"${OUT}/c10-workers-empty.json" 2>&1
jq -c '.. | objects | select(has("capacity")) | {name: .metadata.name?, capacity, allocated}' "${OUT}/c10-workers-empty.json" | head | tee -a "${CHECK_LOG}"

run kate create atespace "${AS}"
# Each session: 400 millicores and 200 MiB, only on the cap pool.
template_yaml "${AS}" s400 "${SAMPLE}" no 400 209715200 '[]' cap | run kate_in create actor-template -f -
for i in 1 2 3 4 5 6; do kate create actor "k${i}" --template=s400 -a "${AS}" >/dev/null 2>&1; done

step "C10: start the sessions one after another and see which fit"
for i in 1 2 3 4 5 6; do
  t0=$(now_ms)
  out=$(MAXTIME=60 via "${AS}/k${i}" /healthz)
  t1=$(now_ms)
  line=$(tail -n 1 <<<"${out}")
  log "session ${i}: ${line} (wall $(secs "${t0}" "${t1}")s) body=[$(head -n 1 <<<"${out}" | cut -c1-150)]"
  result "C10 session ${i} (400m, 200Mi) on a 1 CPU / 1 GiB worker: ${line}, body=[$(head -n 1 <<<"${out}" | cut -c1-100)]"
  kate get workers 2>&1 | tail -n +2 | grep -i cap | tee -a "${CHECK_LOG}"
done
run kate get actors -a "${AS}"
kate get workers -o json >"${OUT}/c10-workers-full.json" 2>&1
jq -c '.. | objects | select(has("capacity")) | {capacity, allocated}' "${OUT}/c10-workers-full.json" | tee -a "${CHECK_LOG}"
running=$(kate get actors -a "${AS}" | grep -c RUNNING)
result "C10 sessions running at once on the worker: ${running} of 6 requested"

step "C10: a request for a session that does not fit while the pool is full"
for i in 1 2 3; do
  t0=$(now_ms)
  out=$(MAXTIME=60 via "${AS}/k6" /healthz)
  line=$(tail -n 1 <<<"${out}")
  result "C10 request ${i} for a session with no room: ${line} wall $(secs "${t0}" "$(now_ms)")s body=[$(head -n 1 <<<"${out}" | cut -c1-120)]"
done

step "C10: a parked request is served when room appears (a suspend frees it)"
victim=$(kate get actors -a "${AS}" | awk '$4 == "ACTOR_STATE_RUNNING" {print $2; exit}')
waiting=$(kate get actors -a "${AS}" | awk '$4 != "ACTOR_STATE_RUNNING" {print $2; exit}')
log "will suspend ${victim} while a request for ${waiting} is parked"
tb sh -c "
s=\$(date +%s%3N)
( a=\$(date +%s%3N); MAXTIME=60 viarouter ${AS}/${waiting} /healthz | tr '\n' ' ' >/tmp/parked.out; echo \"parked request done after \$(( \$(date +%s%3N) - a ))ms: \$(cat /tmp/parked.out)\" ) &
sleep 2
a=\$(date +%s%3N)
kate suspend actor ${victim} -a ${AS} >/dev/null 2>&1
echo \"suspend of ${victim} returned after \$(( \$(date +%s%3N) - a ))ms at +\$(( \$(date +%s%3N) - s ))ms\"
wait" 2>&1 | tee -a "${CHECK_LOG}"
run kate get actors -a "${AS}"

step "C10: with the default pool, templates without a selector: what 'full' looks like there"
kate get workers 2>&1 | tee -a "${CHECK_LOG}"
snapshot_cluster c10
step "C10: clean up the pool"
for i in 1 2 3 4 5 6; do kate delete actor "k${i}" -a "${AS}" >/dev/null 2>&1; done
kubectl -n tenir-workers delete workerpool cap 2>&1 | tee -a "${CHECK_LOG}"
