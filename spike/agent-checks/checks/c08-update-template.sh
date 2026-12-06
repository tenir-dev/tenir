#!/usr/bin/env bash
# C8: does an actor keep its files when it is pointed at a new template?
source "$(dirname "${BASH_SOURCE[0]}")/../lib.sh"
AS=c8
run kate create atespace "${AS}"
env1='[{"name":"VERSION","value":"1"}]'
env2='[{"name":"VERSION","value":"2"}]'
template_yaml "${AS}" v1 "${SAMPLE}" yes 250 268435456 "${env1}" | run kate_in create actor-template -f -
template_yaml "${AS}" v2 "${SAMPLE}" yes 250 268435456 "${env2}" | run kate_in create actor-template -f -
# a new image (a different digest), the same volumes
template_yaml "${AS}" v3 "${SAMPLE_SLOW}" yes 250 268435456 '[{"name":"VERSION","value":"3"}]' | run kate_in create actor-template -f -
# new limits only
template_yaml "${AS}" v4 "${SAMPLE}" yes 500 536870912 "${env2}" | run kate_in create actor-template -f -
# different volumes: no kept directory
template_yaml "${AS}" nokeep "${SAMPLE}" no 250 268435456 "${env2}" | run kate_in create actor-template -f -
# the same volumes, a different mount path
template_yaml "${AS}" v5 "${SAMPLE}" yes 250 268435456 "${env2}" | jq '.metadata.name="v5" | (.containers[0].volumeMounts[] | select(.name=="keep-0") | .mountPath) = "/data2"' | run kate_in create actor-template -f -

run kate create actor m1 --template=v1 -a "${AS}"
until_200 "${AS}/m1" /healthz >/dev/null; out=$(via "${AS}/m1" /whoami | head -n 1); log "v1 first start: ${out}"
run via "${AS}/m1" "/note?name=kept" -X PUT --data 'written under v1'
fill=$(via "${AS}/m1" "/fill?mb=20&name=blob" -X POST | head -n 1); sha=$(jq -r .sha256 <<<"${fill}"); log "fill: ${fill}"

step "C8: UpdateActor while the actor is running (expected to be refused)"
run kate update actor m1 --template=v2 -a "${AS}"
result "C8 update of a running actor: refused? see log above"

step "C8: suspend, point at v2 (same volumes, other env), resume"
run kate suspend actor m1 -a "${AS}" --mode=sync
run kate update actor m1 --template=v2 -a "${AS}"
run kate get actor m1 -a "${AS}"
r=$(until_200 "${AS}/m1" /healthz); log "v2 resume: ${r}"; out=$(via "${AS}/m1" /whoami); log "v2: ${out}"
result "C8 after pointing at v2: whoami=$(head -n 1 <<<"${out}")"
note=$(via "${AS}/m1" "/note?name=kept" | head -n 1)
sum=$(via "${AS}/m1" "/sum?name=blob" | head -n 1)
result "C8 v2 sees the note [${note}] and the 20 MB file ${sum} (expected sha ${sha})"

step "C8: a new image (v3, other digest) and new limits (v4)"
for v in v3 v4; do
  run kate suspend actor m1 -a "${AS}" --mode=sync
  run kate update actor m1 --template="${v}" -a "${AS}"
  r=$(until_200 "${AS}/m1" /healthz); log "${v} resume: ${r}"; out=$(via "${AS}/m1" /whoami); log "${v}: ${out}"
  note=$(via "${AS}/m1" "/note?name=kept" | head -n 1)
  sum=$(via "${AS}/m1" "/sum?name=blob" | head -n 1)
  result "C8 ${v}: whoami=$(head -n 1 <<<"${out}") note=[${note}] file=${sum}"
done

step "C8: templates the update must refuse (other volumes, other mount path)"
run kate suspend actor m1 -a "${AS}" --mode=sync
run kate update actor m1 --template=nokeep -a "${AS}"
result "C8 update to a template with no kept directory: see the error above"
run kate update actor m1 --template=v5 -a "${AS}"
result "C8 update to a template that mounts the directory elsewhere: see the error above"
run kate get actor m1 -a "${AS}" -o yaml

step "C8: a revert (to the last durable snapshot), then back to v1"
run kate update actor m1 --template=v1 -a "${AS}"
until_200 "${AS}/m1" /healthz >/dev/null; out=$(via "${AS}/m1" /whoami); result "C8 back on v1: $(head -n 1 <<<"${out}")"
note=$(via "${AS}/m1" "/note?name=kept" | head -n 1)
result "C8 back on v1 the note reads [${note}]"
snapshot_cluster c08
