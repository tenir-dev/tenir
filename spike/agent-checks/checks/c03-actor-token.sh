#!/usr/bin/env bash
# C3: ate-idp-server runs in Tenir's install. Egress puts an actor token into
# a call, from an agent (the AX half is in c12).
source "$(dirname "${BASH_SOURCE[0]}")/../lib.sh"
AS=support
CAFILE=/var/run/ate/ca.crt

step "C3: the issuer runs in Tenir's install"
run kubectl -n ate-system get deployment ate-idp-server -o wide
run kubectl -n ate-system get svc idp
result "C3 ate-idp-server: $(kubectl -n ate-system get deployment ate-idp-server -o jsonpath='{.status.readyReplicas}/{.spec.replicas} ready, image {.spec.template.spec.containers[0].image}')"
run tb curl -sS --cacert "${CAFILE}" https://idp.ate-system.svc/.well-known/openid-configuration
run tb sh -c "curl -sS --cacert ${CAFILE} https://idp.ate-system.svc/openid/v1/jwks | jq -c '{keys: [.keys[] | {kid, alg, kty, use}]}'"

step "C3: an agent whose egress policy injects its actor token into calls to the in-cluster echo server and the door"
kate create atespace "${AS}" >/dev/null 2>&1
template_yaml "${AS}" sample "${SAMPLE}" yes | run kate_in create actor-template -f -
policy() { # <audience> <seconds> <hosts...>
  local aud=$1 secs=$2; shift 2
  printf 'rules:\n- https:\n    hostnames: [%s]\n    effects:\n      replaceHeaders:\n      - header: Authorization\n        prefix: "Bearer "\n        actorJwt:\n          audiences: ["%s"]\n          expirationSeconds: %s\n' "$(IFS=,; echo "$*")" "${aud}" "${secs}"
}
run kate create actor nightly-triage--c1 --template=sample -a "${AS}"
policy https://agents.tenir-door.svc 900 echo.spike.svc echo.spike.svc.cluster.local agents.tenir-door.svc agents.tenir-door.svc.cluster.local httpbin.org postman-echo.com | tee -a "${CHECK_LOG}" | kate_in create egress-policy nightly-triage--c1 -a "${AS}" -f -
run kate get egress-policy nightly-triage--c1 -a "${AS}" -o yaml

step "C3: the first call: the actor sends a placeholder, the echo server receives a token"
t0=$(now_ms)
out=$(fetch_any "${AS}/nightly-triage--c1" /who "" echo.spike.svc)
t1=$(now_ms)
log "answer: ${out}"
result "C3 first call through egress to the echo server (includes the actor's first start): $(secs "${t0}" "${t1}")s, status $(jq -r '.status // .error' <<<"${out}")"
auth=$(jq -r '.body | fromjson | .headers.Authorization // .headers.authorization // empty' <<<"${out}" 2>/dev/null)
token=${auth#Bearer }
log "the echo server saw: ${auth:0:60}..."
if [[ "${token}" == "placeholder" || -z "${token}" ]]; then
  result "C3 the echo server saw no actor token: [${auth:0:60}]"
else
  result "C3 the echo server saw a token of ${#token} characters, not the placeholder"
  printf '%s' "${token}" | put /dev/stdin /tmp/actor.jwt
  run tb python3 /opt/spike/jwtcheck.py "$(tb cat /tmp/actor.jwt)" https://idp.ate-system.svc https://agents.tenir-door.svc "${CAFILE}"
  result "C3 token claims: $(tb sh -c "cut -d. -f2 /tmp/actor.jwt | tr '_-' '/+' | base64 -d 2>/dev/null | jq -c '{iss,sub,aud,actor: .[\"actor.ate.dev\"], life: (.exp - .iat)}'")"
fi

step "C3: the in-cluster echo server and the door are refused by the egress gateway's upstream TLS check (the log of the egress gateway names the reason); a public echo shows what the gateway injects"
kubectl -n ate-system logs deployment/atenet-egress --all-containers --tail=300 2>&1 | grep -a 'CERTIFICATE_VERIFY_FAILED' | tail -n 2 | cut -c1-700 | tee -a "${CHECK_LOG}"
pub=$(fetch_any "${AS}/nightly-triage--c1" /headers "" httpbin.org postman-echo.com)
log "public echo: ${pub:0:300}"
pauth=$(jq -r '.body | fromjson | .headers | (.Authorization // .authorization // empty)' <<<"${pub}" 2>/dev/null)
ptoken=${pauth#Bearer }
if [[ -n "${ptoken}" && "${ptoken}" != placeholder ]]; then
  result "C3 a public echo server received a token of ${#ptoken} characters in place of the placeholder (the gateway re-originated TLS to a host with a public certificate)"
  printf '%s' "${ptoken}" | put /dev/stdin /tmp/actor-public.jwt
  run tb python3 /opt/spike/jwtcheck.py "$(tb cat /tmp/actor-public.jwt)" https://idp.ate-system.svc https://agents.tenir-door.svc "${CAFILE}"
  result "C3 token claims: $(tb sh -c "cut -d. -f2 /tmp/actor-public.jwt | tr '_-' '/+' | base64 -d 2>/dev/null | jq -c '{iss,sub,aud,actor: .[\"actor.ate.dev\"], life: (.exp - .iat)}'")"
  pub2=$(fetch_any "${AS}/nightly-triage--c1" /headers "" httpbin.org postman-echo.com)
  pauth2=$(jq -r '.body | fromjson | .headers | (.Authorization // .authorization // empty)' <<<"${pub2}" 2>/dev/null)
  [[ "${pauth2}" == "${pauth}" ]] && result "C3 second call: the same token (cached by the gateway)" || result "C3 second call: another token"
else
  result "C3 the public echo server saw [${pauth:0:50}] (answer: ${pub:0:200})"
fi

step "C3: the second call, a cached token?"
out2=$(fetch_any "${AS}/nightly-triage--c1" /who "" echo.spike.svc)
auth2=$(jq -r '.body | fromjson | .headers.Authorization // empty' <<<"${out2}" 2>/dev/null)
[[ "${auth2}" == "${auth}" ]] && result "C3 second call: the same token (cached by the gateway)" || result "C3 second call: another token"

step "C3: without the effect the placeholder passes through"
run kate create actor plain--c2 --template=sample -a "${AS}"
printf 'rules:\n- https:\n    hostnames: [echo.spike.svc, echo.spike.svc.cluster.local]\n' | run kate_in create egress-policy plain--c2 -a "${AS}" -f -
out=$(fetch_any "${AS}/plain--c2" /who "" echo.spike.svc)
result "C3 no actorJwt effect: the echo server saw [$(jq -r '.body | fromjson | .headers.Authorization // empty' <<<"${out}" 2>/dev/null)]"

step "C3: the same actor calls the door: its token is accepted, and the stub maps it to a caller"
sess=s9
target="release-helper--$(printf '%s' "support/nightly-triage|${sess}" | sha256sum | cut -c1-8)"
kate create actor "${target}" --template=sample -a growth >/dev/null 2>&1
until_200 "growth/${target}" /healthz | tee -a "${CHECK_LOG}"
via "growth/${target}" "/note?name=who" -X PUT --data "answered for the actor token" | tail -n 1 | tee -a "${CHECK_LOG}"
out=$(fetch_any "${AS}/nightly-triage--c1" "/growth/release-helper/healthz" "&h=Tenir-Session:${sess}" agents.tenir-door.svc)
log "answer: ${out}"
result "C3 actor token at the door: $(jq -c '{status, body: (.body | .[0:120]), error}' <<<"${out}")"
kubectl -n tenir-door logs deploy/door -c stub 2>&1 | grep '"kind":"authz"' | tail -n 4 | tee -a "${CHECK_LOG}"
step "C3: a token for an audience the door does not accept"
run kate create actor wrongaud--c3 --template=sample -a "${AS}"
policy https://other.example.com 900 agents.tenir-door.svc agents.tenir-door.svc.cluster.local | kate_in create egress-policy wrongaud--c3 -a "${AS}" -f - | tail -n 1
out=$(fetch_any "${AS}/wrongaud--c3" "/growth/release-helper/healthz" "&h=Tenir-Session:${sess}" agents.tenir-door.svc)
result "C3 actor token with another audience at the door: $(jq -c '{status, body: (.body | .[0:120]), error}' <<<"${out}")"

step "C3: a mitigation: the egress gateway's upstream trust gets the servicedns CA beside the system roots (an init container merges the files; nothing else changes)"
kubectl -n ate-system get deployment atenet-egress -o json >"${OUT}/egress-before.json"
jq 'del(.status)
 | (.spec.template.spec.containers[] | select(.image | contains("envoy-dataplane"))) as $env
 | .spec.template.spec.volumes += [{"name":"upstream-ca","emptyDir":{}}]
 | .spec.template.spec.initContainers = ((.spec.template.spec.initContainers // []) + [{
     "name":"merge-ca","image":$env.image,
     "command":["/bin/sh","-c","cat /etc/ssl/certs/ca-certificates.crt /run/servicedns.podcert.ate.dev/trust-bundle.pem > /merged/ca-certificates.crt"],
     "volumeMounts":[{"name":"upstream-ca","mountPath":"/merged"},{"name":"servicedns","mountPath":"/run/servicedns.podcert.ate.dev","readOnly":true}]}])
 | (.spec.template.spec.containers[] | select(.image | contains("envoy-dataplane")) | .volumeMounts) += [{"name":"upstream-ca","mountPath":"/etc/ssl/certs/ca-certificates.crt","subPath":"ca-certificates.crt","readOnly":true}]' \
  "${OUT}/egress-before.json" >"${OUT}/egress-after.json"
kubectl replace -f "${OUT}/egress-after.json" 2>&1 | tee -a "${CHECK_LOG}"
kubectl -n ate-system rollout status deployment/atenet-egress --timeout=5m 2>&1 | tee -a "${CHECK_LOG}"
# The old pod serves the connections it has until it ends (run 10: its log took the calls); new actors use the new pod.
for _ in $(seq 1 60); do
  [[ "$(kubectl -n ate-system get pods -l app=atenet-egress --no-headers 2>/dev/null | wc -l)" == 1 ]] && break
  sleep 3
done
kubectl -n ate-system get pods -l app=atenet-egress 2>&1 | tee -a "${CHECK_LOG}"
sleep 5
run kate create actor nightly-triage--c4 --template=sample -a "${AS}"
policy https://agents.tenir-door.svc 900 echo.spike.svc echo.spike.svc.cluster.local agents.tenir-door.svc agents.tenir-door.svc.cluster.local | kate_in create egress-policy nightly-triage--c4 -a "${AS}" -f - | tail -n 1
run kate create actor wrongaud--c5 --template=sample -a "${AS}"
policy https://other.example.com 900 agents.tenir-door.svc agents.tenir-door.svc.cluster.local | kate_in create egress-policy wrongaud--c5 -a "${AS}" -f - | tail -n 1
out=$(fetch_any "${AS}/nightly-triage--c4" /who "" echo.spike.svc)
result "C3 patched egress, in-cluster echo server: $(jq -c '{status, body: (.body | .[0:200])}' <<<"${out}")"
out=$(fetch_any "${AS}/nightly-triage--c4" "/growth/release-helper/healthz" "&h=Tenir-Session:${sess}" agents.tenir-door.svc)
result "C3 patched egress, actor token at the door: $(jq -c '{status, body: (.body | .[0:160]), error}' <<<"${out}")"
kubectl -n tenir-door logs deploy/door -c stub 2>&1 | grep '"kind":"authz"' | tail -n 3 | tee -a "${CHECK_LOG}"
out=$(fetch_any "${AS}/wrongaud--c5" "/growth/release-helper/healthz" "&h=Tenir-Session:${sess}" agents.tenir-door.svc)
result "C3 patched egress, a token with another audience at the door: $(jq -c '{status, body: (.body | .[0:120])}' <<<"${out}")"

step "C3: which names the egress policy must list for an actor to resolve a Service (the in-cluster echo server; the answer 503 means the name resolved and the gateway then failed, an error means the name did not resolve)"
for case in short-only fqdn-only both; do
  case "${case}" in
    short-only) hosts="echo.spike.svc" ;;
    fqdn-only) hosts="echo.spike.svc.cluster.local" ;;
    both) hosts="echo.spike.svc echo.spike.svc.cluster.local" ;;
  esac
  kate create actor "dns-${case}" --template=sample -a "${AS}" >/dev/null 2>&1
  # shellcheck disable=SC2086
  policy https://agents.tenir-door.svc 900 ${hosts} | kate_in create egress-policy "dns-${case}" -a "${AS}" -f - | tail -n 1 >/dev/null
  until_200 "${AS}/dns-${case}" /healthz >/dev/null
  for name in echo.spike.svc echo.spike.svc.cluster.local; do
    o=$(MAXTIME=60 via "${AS}/dns-${case}" "/fetch?url=https://${name}/who&header=Authorization&value=x" | head -n 1)
    result "C3 egress policy lists [${hosts}], the actor calls ${name}: $(jq -c '{status, error}' <<<"${o}" 2>/dev/null || echo "${o:0:120}")"
  done
done
snapshot_cluster c03
