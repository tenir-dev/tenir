#!/usr/bin/env bash
# C5: how long does a synchronous suspend take with 100 MB of kept files, and
# what does a request see that arrives during it?
source "$(dirname "${BASH_SOURCE[0]}")/../lib.sh"
AS=c5
run kate create atespace "${AS}"
template_yaml "${AS}" keep "${SAMPLE}" yes 500 536870912 | run kate_in create actor-template -f -
run kate create actor big --template=keep -a "${AS}"
out=$(until_200 "${AS}/big" /healthz); result "C5 first start, time to 200: ${out}"

step "C5: no kept files, a synchronous suspend (the floor)"
r=$(ms_in_pod "kate suspend actor big -a ${AS} --mode=sync"); result "C5 suspend(sync) of an actor with no files: ms rc = ${r}"
out=$(until_200 "${AS}/big" /healthz); result "C5 resume after an empty suspend, time to 200: ${out}"

step "C5: 100 MB of kept files, then a synchronous suspend"
fill=$(via "${AS}/big" "/fill?mb=100&name=blob" -X POST | head -n 1); log "fill: ${fill}"
sha=$(jq -r .sha256 <<<"${fill}")
r=$(ms_in_pod "kate suspend actor big -a ${AS} --mode=sync"); result "C5 suspend(sync) with 100 MB of kept files: ms rc = ${r}"
kate get actor big -a "${AS}" -o json | jq '{state: .status.state, snapshots: .status.snapshots}' | tee -a "${CHECK_LOG}"
r=$(until_200 "${AS}/big" /healthz)
result "C5 resume after the 100 MB synchronous suspend, time to 200: ${r}"
out=$(via "${AS}/big" "/sum?name=blob"); log "after resume: ${out}"
result "C5 after the suspend the file reads back: $(head -n 1 <<<"${out}") expected sha ${sha}"

step "C5: 100 MB, an asynchronous suspend, and when its snapshot is durable"
until_200 "${AS}/big" /healthz >/dev/null
fill=$(via "${AS}/big" "/fill?mb=100&name=blob2" -X POST | head -n 1); log "fill: ${fill}"
t0=$(now_ms)
run kate suspend actor big -a "${AS}"
t1=$(now_ms)
result "C5 suspend(async) of 100 MB returned after $(secs "${t0}" "${t1}")s"
for _ in $(seq 1 75); do
  st=$(kate get actor big -a "${AS}" -o json | jq -c '[.status.snapshots[]? | {gen: .generation, state: .durableSnapshot.state}]')
  last=$(jq -r '.[-1].state // empty' <<<"${st}")
  log "t+$(secs "${t0}" "$(now_ms)")s snapshots: ${st}"
  [[ "${last}" == SNAPSHOT_STORAGE_STATE_COMPLETED ]] && break
  sleep 5
done
result "C5 async snapshot durable state after $(secs "${t0}" "$(now_ms)")s: ${st}"
until_200 "${AS}/big" /healthz

step "C5: a request that arrives during a synchronous suspend of 100 MB"
until_200 "${AS}/big" /healthz >/dev/null
via "${AS}/big" "/fill?mb=100&name=blob3" -X POST | head -n 1 | tee -a "${CHECK_LOG}"
tb sh -c '
s=$(date +%s%3N)
( a=$(date +%s%3N); kate suspend actor big -a c5 --mode=sync >/tmp/sus.out 2>&1; echo "suspend rc=$? ms=$(( $(date +%s%3N) - a ))" ) &
sleep 0.4
for i in 1 2 3; do
  a=$(date +%s%3N)
  r=$(viarouter c5/big /healthz | tr "\n" " ")
  echo "request $i at +$((a - s))ms took $(( $(date +%s%3N) - a ))ms: $r"
done
wait
echo "state after: $(kate get actor big -a c5 -o json | jq -r .status.state)"' 2>&1 | tee -a "${CHECK_LOG}"

step "C5: an answer in flight when the suspend arrives (a 20 s request)"
until_200 "${AS}/big" /healthz
tb sh -c '
s=$(date +%s%3N)
( a=$(date +%s%3N); MAXTIME=60 viarouter c5/big "/sleep?s=20" >/tmp/long.out 2>&1; echo "long request rc=$? took $(( $(date +%s%3N) - a ))ms: $(tr "\n" " " </tmp/long.out)" ) &
sleep 3
a=$(date +%s%3N)
kate suspend actor big -a c5 --mode=sync >/tmp/sus2.out 2>&1; echo "suspend during the request rc=$? took $(( $(date +%s%3N) - a ))ms: $(tr "\n" " " </tmp/sus2.out | cut -c1-300)"
wait
echo "state after: $(kate get actor big -a c5 -o json | jq -r .status.state)"' 2>&1 | tee -a "${CHECK_LOG}"
snapshot_cluster c05
