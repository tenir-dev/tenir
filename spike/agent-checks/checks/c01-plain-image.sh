#!/usr/bin/env bash
# C1: a plain image that serves HTTP on port 80 runs as an actor with nothing
# added. The router resumes it on a request. How long do a first start and a
# resume take? And an image that sleeps 12 s before it listens?
source "$(dirname "${BASH_SOURCE[0]}")/../lib.sh"
AS=c1
step "C1 setup: atespace, template and actor of the sample image, as the spec renders it"
run kate create atespace "${AS}"
template_yaml "${AS}" sample-v1 "${SAMPLE}" yes | tee -a "${CHECK_LOG}" >/dev/null
template_yaml "${AS}" sample-v1 "${SAMPLE}" yes | run kate_in create actor-template -f -
run kate get actor-templates -a "${AS}"
run kate create actor a1 --template=sample-v1 -a "${AS}"
run kate get actor a1 -a "${AS}" -o yaml

step "C1: the first request resumes the new actor through the router (a first start)"
state0=$(actor_state "${AS}" a1)
log "state before: ${state0}"
out=$(via "${AS}/a1" /healthz)
log "the first request alone: ${out}"
first=$(tail -n 1 <<<"${out}")
result "C1 first request through the router: status/total/first-byte = ${first}"
r=$(until_200 "${AS}/a1" /healthz)
log "until 200 (ms, requests, last): ${r}"
result "C1 first start, time from the first request to a 200: ${r}"
run kate get actor a1 -a "${AS}"
log "the sandbox's own view"
run via "${AS}/a1" /whoami
run via "${AS}/a1" /notes
run kate logs actor a1 -a "${AS}"

step "C1: a note is written, the actor is suspended synchronously, a request resumes it"
run via "${AS}/a1" "/note?name=hello" -X PUT --data 'kept across a suspend'
resumes=()
for i in 1 2 3 4 5; do
  t0=$(now_ms)
  run kate suspend actor a1 -a "${AS}" --mode=sync
  t1=$(now_ms)
  state=$(actor_state "${AS}" a1)
  out=$(via "${AS}/a1" /healthz)
  line=$(tail -n 1 <<<"${out}")
  r=$(until_200 "${AS}/a1" /healthz)
  t2=$(now_ms)
  note=$(via "${AS}/a1" "/note?name=hello" | head -n 1)
  who=$(via "${AS}/a1" /whoami | head -n 1)
  log "resume ${i}: suspend ${t0}..${t1} ($(secs "${t0}" "${t1}")s, state ${state}); request ${line}; note=[${note}] whoami=${who}"
  resumes+=("$(awk '{print $1}' <<<"${r}")")
  result "C1 resume ${i}: suspend(sync) $(secs "${t0}" "${t1}")s, state after ${state}; first request ${line}; time to 200 (ms, requests, last) ${r}; note=[${note}]"
done
log "resume times to 200, ms: ${resumes[*]}"
result "C1 resume to 200, ms, sorted: $(printf '%s\n' "${resumes[@]}" | sort -n | tr '\n' ' ')"

step "C1: an image that sleeps 12 s before it listens"
template_yaml "${AS}" slow-v1 "${SAMPLE_SLOW}" yes | run kate_in create actor-template -f -
run kate create actor s1 --template=slow-v1 -a "${AS}"
t0=$(now_ms)
out=$(MAXTIME=90 via "${AS}/s1" /healthz)
t1=$(now_ms)
log "first request to the slow image: ${out} ($(secs "${t0}" "${t1}")s wall)"
result "C1 slow image, first request: $(tail -n 1 <<<"${out}") body=[$(head -n 1 <<<"${out}")]"
# Retries until a 200, the way a caller would after a 503.
tries=0
until [[ "$(tail -n 1 <<<"${out}" | awk '{print $1}')" == 200 || ${tries} -ge 8 ]]; do
  tries=$((tries + 1))
  out=$(MAXTIME=60 via "${AS}/s1" /healthz)
  log "retry ${tries}: ${out}"
  sleep 1
done
t2=$(now_ms)
result "C1 slow image: first 200 after $(secs "${t0}" "${t2}")s of calls, ${tries} retries"
run kate get actor s1 -a "${AS}"
run kate logs actor s1 -a "${AS}"
step "C1: the slow image resumed after a suspend"
run kate suspend actor s1 -a "${AS}" --mode=sync
t0=$(now_ms)
out=$(MAXTIME=90 via "${AS}/s1" /healthz)
t1=$(now_ms)
result "C1 slow image resume: $(tail -n 1 <<<"${out}") wall $(secs "${t0}" "${t1}")s body=[$(head -n 1 <<<"${out}")]"
sleep 15
run kate get actor s1 -a "${AS}"
out=$(via "${AS}/s1" /healthz)
result "C1 slow image after waiting 15 s: $(tail -n 1 <<<"${out}")"

step "C1: the control: the same image's busybox httpd, a static server, as the template's command"
template_yaml "${AS}" httpd-ctl "${SAMPLE}" yes \
  | jq '.containers[0].command = ["/bin/sh", "-c", "mkdir -p /www && echo ok > /www/healthz && exec busybox httpd -f -vv -p 80 -h /www"]' \
  | run kate_in create actor-template -f -
run kate create actor h1 --template=httpd-ctl -a "${AS}"
# (its log says why, when it does not come up)
result "C1 control httpd, first start, time to 200 (ms, requests, last): $(until_200 "${AS}/h1" /healthz)"
kate logs actor h1 -a "${AS}" 2>&1 | grep -a -v 'I1206\|gVisor' | tail -n 8 | cut -c1-300 | tee -a "${CHECK_LOG}"
kate get actor h1 -a "${AS}" | tee -a "${CHECK_LOG}"
for i in 1 2 3; do
  kate suspend actor h1 -a "${AS}" --mode=sync >/dev/null 2>&1
  result "C1 control httpd, resume ${i}, time to 200: $(until_200 "${AS}/h1" /healthz)"
done

suspend_all() { kate get actors -a "${AS}" | awk 'NR > 1 && $4 == "ACTOR_STATE_RUNNING" {print $2}' | while read -r a; do kate suspend actor "${a}" -a "${AS}" >/dev/null 2>&1; done; }
suspend_all
step "C1: resume time against the session's CPU limit (the sample, 250 m to 2 CPUs)"
for cpu in 250 500 1000 2000; do
  template_yaml "${AS}" "cpu-${cpu}" "${SAMPLE}" yes "${cpu}" 536870912 | run kate_in create actor-template -f -
  run kate create actor "cpu${cpu}" --template="cpu-${cpu}" -a "${AS}"
  result "C1 ${cpu} m: first start, time to 200: $(until_200 "${AS}/cpu${cpu}" /healthz)"
  for i in 1 2; do
    kate suspend actor "cpu${cpu}" -a "${AS}" --mode=sync >/dev/null 2>&1
    result "C1 ${cpu} m: resume ${i}, time to 200: $(until_200 "${AS}/cpu${cpu}" /healthz)"
  done
  kate suspend actor "cpu${cpu}" -a "${AS}" --mode=sync >/dev/null 2>&1
done

step "C1: resume time at 250 m for the other snapshot fidelities (root filesystem; memory), with a kept directory"
for fid in ROOTFS MEMORY; do
  template_yaml "${AS}" "fid-${fid,,}" "${SAMPLE}" yes 250 536870912 \
    | jq --arg f "SNAPSHOT_FIDELITY_${fid}" '.snapshotConfig.preferredFidelity = $f' | run kate_in create actor-template -f -
  run kate create actor "fid-${fid,,}" --template="fid-${fid,,}" -a "${AS}"
  result "C1 ${fid}: first start, time to 200: $(until_200 "${AS}/fid-${fid,,}" /healthz)"
  for i in 1 2 3 4; do
    ms=$(ms_in_pod "kate suspend actor fid-${fid,,} -a ${AS} --mode=sync")
    result "C1 ${fid}: resume ${i} (suspend ${ms} ms rc), time to 200: $(until_200 "${AS}/fid-${fid,,}" /healthz); whoami $(via "${AS}/fid-${fid,,}" /whoami | head -n 1 | cut -c1-120)"
  done
  kate suspend actor "fid-${fid,,}" -a "${AS}" --mode=sync >/dev/null 2>&1
done

step "C1: an agent that keeps no files: a template with the trust bundle volume only, at VOLUMES and at ROOTFS fidelity, and the same with an empty durable directory"
for variant in volumes-only rootfs-only volumes-empty-dir; do
  case "${variant}" in
    volumes-only) tpl=$(template_yaml "${AS}" "nk-${variant}" "${SAMPLE}" no) ;;
    rootfs-only) tpl=$(template_yaml "${AS}" "nk-${variant}" "${SAMPLE}" no | jq '.snapshotConfig.preferredFidelity = "SNAPSHOT_FIDELITY_ROOTFS"') ;;
    volumes-empty-dir) tpl=$(template_yaml "${AS}" "nk-${variant}" "${SAMPLE}" yes) ;;
  esac
  printf '%s' "${tpl}" | run kate_in create actor-template -f -
  run kate create actor "nk-${variant}" --template="nk-${variant}" -a "${AS}"
  out=$(until_200 "${AS}/nk-${variant}" /healthz)
  sus=$(kate suspend actor "nk-${variant}" -a "${AS}" --mode=sync 2>&1 | tr '\n' ' ' | cut -c1-300)
  state=$(actor_state "${AS}" "nk-${variant}")
  out2=$(until_200 "${AS}/nk-${variant}" /healthz)
  result "C1 ${variant}: first start (ms, requests, last) ${out}; sync suspend: [${sus}]; state ${state}; after: ${out2}"
done
snapshot_cluster c01
