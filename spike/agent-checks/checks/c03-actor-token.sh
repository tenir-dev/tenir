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
policy https://agents.tenir-door.svc 900 echo.spike.svc agents.tenir-door.svc | tee -a "${CHECK_LOG}" | kate_in create egress-policy nightly-triage--c1 -a "${AS}" -f -
run kate get egress-policy nightly-triage--c1 -a "${AS}" -o yaml

step "C3: the first call: the actor sends a placeholder, the echo server receives a token"
t0=$(now_ms)
out=$(MAXTIME=90 via "${AS}/nightly-triage--c1" "/fetch?url=https://echo.spike.svc/who&header=Authorization&value=Bearer%20placeholder" | head -n 1)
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

step "C3: the second call, a cached token?"
out2=$(via "${AS}/nightly-triage--c1" "/fetch?url=https://echo.spike.svc/who&header=Authorization&value=Bearer%20placeholder" | head -n 1)
auth2=$(jq -r '.body | fromjson | .headers.Authorization // empty' <<<"${out2}" 2>/dev/null)
[[ "${auth2}" == "${auth}" ]] && result "C3 second call: the same token (cached by the gateway)" || result "C3 second call: another token"

step "C3: without the effect the placeholder passes through"
run kate create actor plain--c2 --template=sample -a "${AS}"
printf 'rules:\n- https:\n    hostnames: [echo.spike.svc]\n' | run kate_in create egress-policy plain--c2 -a "${AS}" -f -
out=$(MAXTIME=90 via "${AS}/plain--c2" "/fetch?url=https://echo.spike.svc/who&header=Authorization&value=Bearer%20placeholder" | head -n 1)
result "C3 no actorJwt effect: the echo server saw [$(jq -r '.body | fromjson | .headers.Authorization // empty' <<<"${out}" 2>/dev/null)]"

step "C3: the same actor calls the door: its token is accepted, and the stub maps it to a caller"
sess=s9
target="release-helper--$(printf '%s' "support/nightly-triage|${sess}" | sha256sum | cut -c1-8)"
kate create actor "${target}" --template=sample -a growth >/dev/null 2>&1
via "growth/${target}" "/note?name=who" -X PUT --data "answered for the actor token" | tail -n 1 | tee -a "${CHECK_LOG}"
out=$(MAXTIME=90 via "${AS}/nightly-triage--c1" "/fetch?url=https://agents.tenir-door.svc/growth/release-helper/note%3Fname%3Dwho&h=Tenir-Session:${sess}&header=Authorization&value=Bearer%20placeholder" | head -n 1)
log "answer: ${out}"
result "C3 actor token at the door: $(jq -c '{status, body: (.body | .[0:120]), error}' <<<"${out}")"
kubectl -n tenir-door logs deploy/door -c stub 2>&1 | grep '"kind":"authz"' | tail -n 4 | tee -a "${CHECK_LOG}"
step "C3: a token for an audience the door does not accept"
run kate create actor wrongaud--c3 --template=sample -a "${AS}"
policy https://other.example.com 900 agents.tenir-door.svc | kate_in create egress-policy wrongaud--c3 -a "${AS}" -f - | tail -n 1
out=$(MAXTIME=90 via "${AS}/wrongaud--c3" "/fetch?url=https://agents.tenir-door.svc/growth/release-helper/whoami&h=Tenir-Session:${sess}&header=Authorization&value=Bearer%20placeholder" | head -n 1)
result "C3 actor token with another audience at the door: $(jq -c '{status, body: (.body | .[0:120]), error}' <<<"${out}")"
snapshot_cluster c03
