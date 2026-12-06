#!/usr/bin/env bash
# C2: Substrate's pinned Envoy as the door: a serving certificate from the
# servicedns signer, both issuers' tokens checked, the Kubernetes signing keys
# handed over by the driver, one external authorisation filter per team with
# the actor header set from its answer, the gRPC access log, its own pod
# certificate towards the router from projected files, a streamed answer
# passed on, routes reloaded without a restart.
source "$(dirname "${BASH_SOURCE[0]}")/../lib.sh"
D="${SPIKE}/door"
DOOR=https://agents.tenir-door.svc
stub() { kubectl -n tenir-door exec deploy/door -c stub -- "$@"; }

# door_curl <extra curl args...>: from the toolbox, verified against the cluster's trust bundle.
door_curl() { tb curl -sS --max-time 40 --cacert /var/run/ate/ca.crt -w '\n%{http_code} verify=%{ssl_verify_result} total=%{time_total}s\n' "$@"; }
# with the toolbox's own token for the door's audience
as_toolbox() { door_curl -H "Authorization: Bearer $(tb cat /var/run/ate/door-token)" "$@"; }
hash_of() { printf '%s' "$1|$2" | sha256sum | cut -c1-8; }

step "C2: Envoy's version and the door's deployment"
kubectl create namespace tenir-door --dry-run=client -o yaml | kubectl apply -f - 2>&1 | tee -a "${CHECK_LOG}"
kubectl -n tenir-door create configmap door-config \
  --from-file="${D}/envoy/bootstrap.yaml" --from-file="${D}/envoy/lds.yaml" --from-file="${D}/envoy/cds.yaml" \
  --from-file="${D}/envoy/rds.yaml" --from-file="${D}/envoy/sds-serving.yaml" --from-file="${D}/envoy/sds-client.yaml" \
  --dry-run=client -o yaml | kubectl apply -f - 2>&1 | tee -a "${CHECK_LOG}"
sed "s|@TOOLBOX@|${TOOLBOX}|" "${D}/deploy.yaml" | kubectl apply -f - 2>&1 | tee -a "${CHECK_LOG}"
kubectl -n tenir-door rollout status deployment/door --timeout=5m 2>&1 | tee -a "${CHECK_LOG}"
rc=${PIPESTATUS[0]}
result "C2 the door's pod ready: rollout rc=${rc}"
kubectl -n tenir-door get pods -o wide 2>&1 | tee -a "${CHECK_LOG}"
kubectl -n tenir-door logs deploy/door -c envoy --tail=120 2>&1 | tee -a "${CHECK_LOG}" | tail -n 60
run kubectl -n tenir-door exec deploy/door -c envoy -- /usr/local/bin/envoy --version
step "C2: what Envoy accepted"
stub curl -s localhost:9901/listeners 2>&1 | tee -a "${CHECK_LOG}"
stub curl -s localhost:9901/stats 2>&1 | grep -E 'lds\.update_(success|rejected|failure)|cds\.update_(success|rejected|failure)|rds.*update_(success|rejected|failure)|sds.*update_(success|rejected|failure)|ssl\.|server\.live|jwt_authn|ext_authz' | head -n 40 | tee -a "${CHECK_LOG}"
stub curl -s localhost:9901/clusters 2>&1 | grep -E '::(cx_active|health_flags)' | head -n 30 | tee -a "${CHECK_LOG}"

step "C2: the teams' actors, made beforehand under the names the driver stub answers with"
for t in growth support; do kate create atespace "${t}" >/dev/null 2>&1; template_yaml "${t}" sample "${SAMPLE}" yes | kate_in create actor-template -f - 2>&1 | tail -n 1; done
pre() { # <team> <agent> <caller> <session> <note>
  local name; name="$2--$(hash_of "$3" "$4")"
  kate create actor "${name}" --template=sample -a "$1" >/dev/null 2>&1
  until_200 "$1/${name}" /healthz >>"${CHECK_LOG}" 2>&1
  via "$1/${name}" "/note?name=who" -X PUT --data "$5" 2>&1 | tail -n 1 >>"${CHECK_LOG}"
  echo "${name}"
}
mine=$(pre growth release-helper pod:spike/toolbox s1 intended)
decoy=$(pre growth other deadbeef-caller s1 decoy)
log "intended actor growth/${mine}; a decoy actor growth/${decoy}"

step "C2: serving certificate and both issuers' tokens"
log "no token:"; r=$(door_curl "${DOOR}/growth/release-helper/whoami"); log "${r}"
result "C2 serving cert verified by the cluster trust bundle, no token: $(tail -n 1 <<<"${r}")"
log "garbage token:"; r=$(door_curl -H 'Authorization: Bearer abc.def.ghi' "${DOOR}/growth/release-helper/whoami"); result "C2 garbage token: $(tail -n 1 <<<"${r}")"
log "a token for the API's audience (wrong audience):"
r=$(door_curl -H "Authorization: Bearer $(tb cat /var/run/ate/token)" -H 'Tenir-Session: s1' "${DOOR}/growth/release-helper/whoami"); result "C2 wrong audience: $(tail -n 1 <<<"${r}") body=$(head -n 1 <<<"${r}" | cut -c1-100)"
r=$(as_toolbox "${DOOR}/growth/release-helper/whoami"); result "C2 right token, no session header: $(tail -n 1 <<<"${r}") body=$(head -n 1 <<<"${r}" | cut -c1-100)"
r=$(as_toolbox -H 'Tenir-Session: s1' "${DOOR}/growth/release-helper/whoami"); result "C2 Kubernetes token, session s1, resumes the actor: $(tail -n 1 <<<"${r}") body=$(head -n 1 <<<"${r}" | cut -c1-160)"
r=$(as_toolbox -H 'Tenir-Session: s1' "${DOOR}/growth/release-helper/note?name=who"); result "C2 which actor answered (the stub's choice): $(head -n 1 <<<"${r}")"
step "C2: a caller not in the agent's list (the viewer account, with a token for the door)"
vt=$(kubectl -n spike create token viewer --audience https://agents.tenir-door.svc --duration 1h)
r=$(door_curl -H "Authorization: Bearer ${vt}" -H 'Tenir-Session: s1' "${DOOR}/growth/release-helper/whoami"); result "C2 caller not in the list: $(tail -n 1 <<<"${r}") body=$(head -n 1 <<<"${r}" | cut -c1-100)"

step "C2: the caller names another actor in ate-target-actor"
r=$(as_toolbox -H 'Tenir-Session: s1' -H "ate-target-actor: growth/${decoy}" "${DOOR}/growth/release-helper/note?name=who"); result "C2 client-sent ate-target-actor naming the decoy: answered by [$(head -n 1 <<<"${r}")] (intended is 'intended', decoy is 'decoy'): $(tail -n 1 <<<"${r}")"
r=$(door_curl -H "Authorization: Bearer ${vt}" -H 'Tenir-Session: s1' -H "ate-target-actor: growth/${decoy}" "${DOOR}/growth/release-helper/note?name=who"); result "C2 same, by a caller the driver refuses: $(tail -n 1 <<<"${r}")"

step "C2: one external authorisation filter per team, enabled per route"
pre support helpdesk-agent pod:spike/toolbox s1 intended-support >/dev/null
r=$(as_toolbox -H 'Tenir-Session: s1' "${DOOR}/support/helpdesk-agent/note?name=who"); result "C2 support route: $(head -n 1 <<<"${r}") $(tail -n 1 <<<"${r}")"
stub curl -s localhost:9003/state | jq -c . | tee -a "${CHECK_LOG}"
kubectl -n tenir-door logs deploy/door -c stub 2>&1 | grep '"kind":"authz"' | tail -n 12 | tee -a "${CHECK_LOG}"
r=$(as_toolbox -H 'Tenir-Session: s1' "${DOOR}/nowhere/x/"); result "C2 a path with no route: $(tail -n 1 <<<"${r}") $(head -n 1 <<<"${r}")"

step "C2: the streamed answer: 6 chunks, one a second"
tb sh -c "s=\$(date +%s%3N); curl -sN --cacert /var/run/ate/ca.crt -H \"Authorization: Bearer \$(cat /var/run/ate/door-token)\" -H 'Tenir-Session: s1' '${DOOR}/growth/release-helper/stream?n=6&delay=1' | while IFS= read -r l; do echo \"+\$((\$(date +%s%3N) - s))ms \$l\"; done" 2>&1 | tee -a "${CHECK_LOG}"
result "C2 streamed answer: see the arrival times of the six chunks in c02.log"

step "C2: the gRPC access log"
sleep 2
stub curl -s localhost:9003/state | jq -c '.counters' | tee -a "${CHECK_LOG}"
kubectl -n tenir-door logs deploy/door -c stub 2>&1 | grep '"kind":"access"' | tail -n 8 | tee -a "${CHECK_LOG}"
result "C2 access log: $(stub curl -s localhost:9003/state | jq -c '.counters | {access_log_entries, jwks_fetches, authz}')"

step "C2: the signing keys the driver relays, and what Envoy cannot do alone"
log "the API server's keys without a token, as Envoy would fetch them:"
tb curl -sS -o /dev/null -w 'status %{http_code}\n' --cacert /var/run/secrets/kubernetes.io/serviceaccount/ca.crt https://kubernetes.default.svc/openid/v1/jwks 2>&1 | tee -a "${CHECK_LOG}" || true
tb curl -sk -o /dev/null -w 'status %{http_code}\n' https://kubernetes.default.svc/openid/v1/jwks 2>&1 | tee -a "${CHECK_LOG}"
stub curl -s localhost:9003/k8s/jwks | jq -c '.keys | length' | tee -a "${CHECK_LOG}"

step "C2: a route is added to the files, with a request streaming meanwhile"
before=$(stub curl -s localhost:9901/stats | grep -E 'rds.*update_success|lds.update_success' | tr '\n' ' ')
log "before: ${before}"
pre growth second-agent pod:spike/toolbox s1 second >/dev/null
tb sh -c "curl -sN --cacert /var/run/ate/ca.crt -H \"Authorization: Bearer \$(cat /var/run/ate/door-token)\" -H 'Tenir-Session: s1' '${DOOR}/growth/release-helper/stream?n=14&delay=1' | wc -l > /tmp/long-stream.out" &
bg=$!
sleep 3
r0=$(as_toolbox -H 'Tenir-Session: s1' "${DOOR}/growth/second-agent/whoami"); log "before the change: $(tail -n 1 <<<"${r0}")"
pid0=$(kubectl -n tenir-door get pod -l app=door -o jsonpath='{.items[0].status.containerStatuses[?(@.name=="envoy")].restartCount}')
t0=$(now_ms)
kubectl -n tenir-door create configmap door-config \
  --from-file="${D}/envoy/bootstrap.yaml" --from-file="${D}/envoy/lds.yaml" --from-file="${D}/envoy/cds.yaml" \
  --from-file=rds.yaml="${D}/envoy/rds-more.yaml" --from-file="${D}/envoy/sds-serving.yaml" --from-file="${D}/envoy/sds-client.yaml" \
  --dry-run=client -o yaml | kubectl apply -f - 2>&1 | tee -a "${CHECK_LOG}"
for i in $(seq 1 90); do
  r1=$(as_toolbox -H 'Tenir-Session: s1' "${DOOR}/growth/second-agent/note?name=who")
  code=$(tail -n 1 <<<"${r1}" | awk '{print $1}')
  [[ "$(head -n 1 <<<"${r1}")" != "no such agent" ]] && break
  sleep 2
done
result "C2 the new route answered ${code} after $(secs "${t0}" "$(now_ms)")s (a ConfigMap volume reaches the pod after up to a minute): $(head -n 1 <<<"${r1}")"
wait "${bg}"
result "C2 a 14-chunk stream running across the reload delivered $(tb cat /tmp/long-stream.out) lines"
after=$(stub curl -s localhost:9901/stats | grep -E 'rds.*update_success|lds.update_success' | tr '\n' ' ')
log "after: ${after}"
result "C2 reload: stats before [${before}] after [${after}]; envoy restarts ${pid0} -> $(kubectl -n tenir-door get pod -l app=door -o jsonpath='{.items[0].status.containerStatuses[?(@.name=="envoy")].restartCount}'); $(stub curl -s localhost:9901/server_info | jq -c '{state, uptime_all_epochs}')"
kubectl -n tenir-door logs deploy/door -c envoy --tail=200 2>&1 | tail -n 60 >>"${CHECK_LOG}"
snapshot_cluster c02
