#!/usr/bin/env bash
# C11: how long do CreateActor and the first resume take for a new session,
# without a golden snapshot? (And, for comparison, with one.)
source "$(dirname "${BASH_SOURCE[0]}")/../lib.sh"
AS=c11
run kate create atespace "${AS}"
template_yaml "${AS}" plain "${SAMPLE}" yes | run kate_in create actor-template -f -
step "C11: five new sessions, one after another, no golden snapshot"
for i in 1 2 3 4 5; do
  c=$(ms_in_pod "kate create actor n${i} --template=plain -a ${AS}")
  r=$(tb sh -c "s=\$(date +%s%3N); viarouter ${AS}/n${i} /healthz | tail -n 1; e=\$(date +%s%3N); echo wall_ms=\$((e-s))" | tr '\n' ' ')
  log "session ${i}: CreateActor(ms rc)=${c}; first request: ${r}"
  result "C11 new session ${i}: create ${c}; first request ${r}"
done
step "C11: five at once"
tb sh -c "for i in 1 2 3 4 5; do kate create actor p\$i --template=plain -a ${AS} >/dev/null 2>&1; done"
t0=$(now_ms)
tb sh -c "for i in 1 2 3 4 5; do ( s=\$(date +%s%3N); viarouter ${AS}/p\$i /healthz | tail -n 1 | tr '\n' ' '; e=\$(date +%s%3N); echo wall_ms=\$((e-s)) ) & done; wait" 2>&1 | tee -a "${CHECK_LOG}" | sed 's/^/  /'
result "C11 five first requests at once took $(secs "${t0}" "$(now_ms)")s in all"
run kate get actors -a "${AS}"
step "C11: for comparison, a template with the golden snapshot left on"
jq 'del(.snapshotConfig.goldenSnapshotConfig) | .metadata.name="golden"' <(template_yaml "${AS}" x "${SAMPLE}" yes) >"${OUT}/golden-template.json"
t0=$(now_ms)
run kate_in create actor-template -f - <"${OUT}/golden-template.json"
for _ in $(seq 1 90); do
  tag=$(kate get actor-templates -a "${AS}" 2>/dev/null | awk '$2 == "golden" {print $3}')
  [[ -n "${tag}" ]] && break
  sleep 2
done
t1=$(now_ms)
log "golden template: golden tag column = [${tag}] after $(secs "${t0}" "${t1}")s"
result "C11 golden snapshot of the template ready after $(secs "${t0}" "${t1}")s (tag column [${tag}])"
for i in 1 2 3; do
  c=$(ms_in_pod "kate create actor g${i} --template=golden -a ${AS}")
  r=$(tb sh -c "s=\$(date +%s%3N); viarouter ${AS}/g${i} /healthz | tail -n 1; e=\$(date +%s%3N); echo wall_ms=\$((e-s))" | tr '\n' ' ')
  result "C11 golden session ${i}: create ${c}; first request ${r}"
done
snapshot_cluster c11
