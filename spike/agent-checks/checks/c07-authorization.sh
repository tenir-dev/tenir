#!/usr/bin/env bash
# C7: with service account tokens, can an editor of one atespace do all that
# the session driver needs, and nothing in another? Can the access Job create
# atespaces as the installer's account? Does a grant per atespace keep one
# team's Secret from another team's actor?
source "$(dirname "${BASH_SOURCE[0]}")/../lib.sh"
INSTALLER=ghcr.io/tenir-dev/tenir-packs/substrate-installer:v1.0.1@sha256:56ebbd04f49c81be48e098f723b6acf657e8ce5711acc6095aaa79f5ef25fe96
A=team-a
B=team-b
TABLE="${OUT}/c07-table.txt"
: >"${TABLE}"

# try <token file in the toolbox> <label> <kate args...>: one call, as that account.
try() {
  local tok=$1 label=$2 out rc v
  shift 2
  out=$(tb env ATE_TOKEN_FILE="${tok}" kate "$@" 2>&1)
  rc=$?
  v=ALLOWED
  if ((rc != 0)); then v=REFUSED; fi
  printf '%-34s | %-8s | rc=%s | %s\n' "${label}" "${v}" "${rc}" "$(tr '\n' ' ' <<<"${out}" | cut -c1-230)" | tee -a "${TABLE}" "${CHECK_LOG}" >/dev/null
  echo "${v}"
}
try_in() {
  local tok=$1 label=$2 out rc v
  shift 2
  out=$(kubectl -n spike exec -i toolbox -- env ATE_TOKEN_FILE="${tok}" kate "$@" 2>&1)
  rc=$?
  v=ALLOWED
  if ((rc != 0)); then v=REFUSED; fi
  printf '%-34s | %-8s | rc=%s | %s\n' "${label}" "${v}" "${rc}" "$(tr '\n' ' ' <<<"${out}" | cut -c1-230)" | tee -a "${TABLE}" "${CHECK_LOG}" >/dev/null
  echo "${v}"
}

step "C7: the access Job, as the installer's account, makes two atespaces and their policies"
kubectl apply -f - <<YAML 2>&1 | tee -a "${CHECK_LOG}"
apiVersion: v1
kind: ConfigMap
metadata: { name: c7-policies, namespace: tenir-install }
data:
  team-a.yaml: |
    metadata:
      name: default
    bindings:
    - role: editor
      members:
      - user:system:serviceaccount:spike:driver-a
  team-b.yaml: |
    metadata:
      name: default
    bindings:
    - role: editor
      members:
      - user:system:serviceaccount:spike:driver-b
---
apiVersion: batch/v1
kind: Job
metadata: { name: c7-access, namespace: tenir-install }
spec:
  backoffLimit: 0
  template:
    spec:
      serviceAccountName: agent-substrate-installer
      restartPolicy: Never
      containers:
        - name: access
          image: ${INSTALLER}
          command: [sh, -c]
          args:
            - |
              set -eu
              ate() { kubectl-ate --endpoint api.ate-system.svc:443 --token-file /var/run/secrets/ateapi/token "\$@"; }
              for t in ${A} ${B}; do ate create atespace "\$t"; done
              tenir-access-policy /policy/team-a.yaml -a ${A}
              tenir-access-policy /policy/team-b.yaml -a ${B}
              ate get atespaces
              ate get access-policy -a ${A} -o yaml
              ate get access-policy -a ${B} -o yaml
          volumeMounts:
            - { name: policy, mountPath: /policy, readOnly: true }
            - { name: ateapi-token, mountPath: /var/run/secrets/ateapi, readOnly: true }
      volumes:
        - name: policy
          configMap: { name: c7-policies }
        - name: ateapi-token
          projected:
            sources:
              - serviceAccountToken: { audience: api.ate-system.svc, expirationSeconds: 3600, path: token }
YAML
kubectl -n tenir-install wait --for=condition=complete job/c7-access --timeout=5m 2>&1 | tee -a "${CHECK_LOG}"
jobrc=${PIPESTATUS[0]}
kubectl -n tenir-install logs job/c7-access 2>&1 | tee -a "${CHECK_LOG}"
result "C7 the access Job created atespaces and policies as the installer's account: wait rc=${jobrc}"

step "C7: tokens for the three accounts, and a global viewer"
for who in driver-a driver-b viewer; do
  kubectl -n spike create token "${who}" --audience api.ate-system.svc --duration 3h | tr -d '\n' | put /dev/stdin "/tmp/${who}.token"
done
run tb sh -c 'for f in /tmp/driver-a.token /tmp/driver-b.token /tmp/viewer.token; do cut -d. -f2 $f | tr "_-" "/+" | base64 -d 2>/dev/null | jq -c "{sub,aud}"; done'
# The keeper's rights in the design: viewer of the whole installation.
kate get access-policy --global -o yaml >"${OUT}/global-policy-before.yaml"
yq e '.bindings += [{"role":"viewer","members":["user:system:serviceaccount:spike:viewer"]}]' "${OUT}/global-policy-before.yaml" | run kate_in update access-policy --global -f -
run kate get access-policy --global -o yaml

step "C7: what the owner puts in each atespace first"
template_yaml "${A}" t1 "${SAMPLE}" no | run kate_in create actor-template -f -
template_yaml "${B}" t1 "${SAMPLE}" no | run kate_in create actor-template -f -
run kate create actor bx --template=t1 -a "${B}"
printf 'rules:\n- https:\n    hostnames: [echo.spike.svc]\n' >"${OUT}/policy-basic.yaml"
run kate_in create egress-policy bx -a "${B}" -f - <"${OUT}/policy-basic.yaml"

DA=/tmp/driver-a.token
DB=/tmp/driver-b.token
VW=/tmp/viewer.token
step "C7: team-a's editor (the session driver) in its own atespace"
mine=()
mine+=("$(template_yaml "${A}" t2 "${SAMPLE}" no | try_in "${DA}" "a: create template" create actor-template -f -)")
mine+=("$(try "${DA}" "a: create actor" create actor s1 --template=t1 -a "${A}")")
mine+=("$(try "${DA}" "a: create actor, 2nd template" create actor s2 --template=t2 -a "${A}")")
mine+=("$(try "${DA}" "a: get actor" get actor s1 -a "${A}")")
mine+=("$(try "${DA}" "a: list actors" get actors -a "${A}")")
mine+=("$(try "${DA}" "a: get template" get actor-template t1 -a "${A}")")
mine+=("$(try "${DA}" "a: list templates" get actor-templates -a "${A}")")
mine+=("$(try_in "${DA}" "a: create egress policy" create egress-policy s1 -a "${A}" -f - <"${OUT}/policy-basic.yaml")")
mine+=("$(try "${DA}" "a: get egress policy" get egress-policy s1 -a "${A}" -o yaml)")
mine+=("$(try "${DA}" "a: update actor's template" update actor s2 --template=t1 -a "${A}")")
mine+=("$(try "${DA}" "a: resume actor" resume actor s1 -a "${A}")")
mine+=("$(try "${DA}" "a: suspend actor (sync)" suspend actor s1 -a "${A}" --mode=sync)")
mine+=("$(try "${DA}" "a: resume again" resume actor s1 -a "${A}")")
mine+=("$(try "${DA}" "a: revert running actor" revert actor s1 -a "${A}")")
mine+=("$(try "${DA}" "a: delete egress policy" delete egress-policy s1 -a "${A}")")
mine+=("$(try "${DA}" "a: get its own access policy" get access-policy -a "${A}" -o yaml)")
mine+=("$(try "${DA}" "a: delete actor" delete actor s1 -a "${A}")")
mine+=("$(try "${DA}" "a: delete template t2 (unused)" delete actor-template t2 -a "${A}")")
allowed=$(printf '%s\n' "${mine[@]}" | grep -c ALLOWED)
result "C7 team-a's editor in team-a: ${allowed} of ${#mine[@]} calls allowed (refusals in the table; a refusal may be a precondition, not a permission)"

step "C7: team-a's editor outside its atespace"
out=()
out+=("$(try "${DA}" "a->b: list actors" get actors -a "${B}")")
out+=("$(try "${DA}" "a->b: get actor" get actor bx -a "${B}")")
out+=("$(try "${DA}" "a->b: get template" get actor-template t1 -a "${B}")")
out+=("$(template_yaml "${B}" t9 "${SAMPLE}" no | try_in "${DA}" "a->b: create template" create actor-template -f -)")
out+=("$(try "${DA}" "a->b: create actor" create actor x1 --template=t1 -a "${B}")")
out+=("$(try "${DA}" "a->b: resume actor" resume actor bx -a "${B}")")
out+=("$(try "${DA}" "a->b: suspend actor" suspend actor bx -a "${B}")")
out+=("$(try "${DA}" "a->b: delete actor" delete actor bx -a "${B}")")
out+=("$(try "${DA}" "a->b: get egress policy" get egress-policy bx -a "${B}")")
out+=("$(try_in "${DA}" "a->b: update egress policy" update egress-policy bx -a "${B}" -f - <"${OUT}/policy-basic.yaml")")
out+=("$(try "${DA}" "a->b: delete egress policy" delete egress-policy bx -a "${B}")")
out+=("$(try "${DA}" "a->b: get access policy" get access-policy -a "${B}" -o yaml)")
refused=$(printf '%s\n' "${out[@]}" | grep -c REFUSED)
result "C7 team-a's editor in team-b: ${refused} of ${#out[@]} calls refused"
glob=()
glob+=("$(try "${DA}" "a: list atespaces" get atespaces)")
glob+=("$(try "${DA}" "a: get atespace team-b" get atespace "${B}")")
glob+=("$(try "${DA}" "a: create an atespace" create atespace team-c)")
glob+=("$(try "${DA}" "a: list all actors (-A)" get actors -A)")
glob+=("$(try "${DA}" "a: list workers" get workers)")
glob+=("$(try "${DA}" "a: get global access policy" get access-policy --global -o yaml)")
glob+=("$(try_in "${DA}" "a: update own access policy" update access-policy -a "${A}" -f - <"${OUT}/policy-basic.yaml")")
glob+=("$(try "${DA}" "a: delete atespace team-a" delete atespace "${A}")")
result "C7 team-a's editor, global and policy calls: $(printf '%s\n' "${glob[@]}" | grep -c REFUSED) of ${#glob[@]} refused"
step "C7: team-b's editor in team-a, and the global viewer (the keeper's role)"
try "${DB}" "b->a: list actors" get actors -a "${A}" >/dev/null
try "${DB}" "b->a: create actor" create actor z1 --template=t1 -a "${A}" >/dev/null
try "${VW}" "viewer: list all actors" get actors -A >/dev/null
try "${VW}" "viewer: list workers" get workers >/dev/null
try "${VW}" "viewer: list atespaces" get atespaces >/dev/null
try "${VW}" "viewer: get egress policy (bx)" get egress-policy bx -a "${B}" >/dev/null
try "${VW}" "viewer: get templates (team-b)" get actor-templates -a "${B}" >/dev/null
try "${VW}" "viewer: suspend an actor" suspend actor bx -a "${B}" >/dev/null
try "${VW}" "viewer: create an atespace" create atespace team-v >/dev/null
try "${VW}" "viewer: delete egress policy" delete egress-policy bx -a "${B}" >/dev/null
echo; cat "${TABLE}" | tee -a "${CHECK_LOG}" >/dev/null

step "C7: a grant per atespace and one team's Secret"
for n in a b; do
  kubectl create namespace "creds-${n}" --dry-run=client -o yaml | kubectl apply -f - 2>&1 | tee -a "${CHECK_LOG}"
  kubectl -n "creds-${n}" create secret generic "cred-${n}" --from-literal=token="SECRET-OF-${n^^}" --dry-run=client -o yaml | kubectl apply -f - 2>&1 | tee -a "${CHECK_LOG}"
done
kubectl -n ate-system get configmap k8s-credential-provider-namespace-policy -o yaml 2>&1 | tee -a "${CHECK_LOG}"
cat >"${OUT}/namespace-policy.yaml" <<YAML
policies:
- atespace: ${A}
  allowedNamespaces: [creds-a]
- atespace: ${B}
  allowedNamespaces: [creds-b]
YAML
kubectl -n ate-system create configmap k8s-credential-provider-namespace-policy --from-file=namespace-policy.yaml="${OUT}/namespace-policy.yaml" \
  --dry-run=client -o yaml | kubectl apply -f - 2>&1 | tee -a "${CHECK_LOG}"
kubectl -n ate-system rollout restart deployment/k8s-credential-provider 2>&1 | tee -a "${CHECK_LOG}"
kubectl -n ate-system rollout status deployment/k8s-credential-provider --timeout=3m 2>&1 | tee -a "${CHECK_LOG}"
sleep 5
# An actor of each team, an egress policy by its team's driver, and a fetch of
# the echo server through the egress gateway.
template_yaml "${A}" fetch "${SAMPLE}" no | run kate_in create actor-template -f -
template_yaml "${B}" fetch "${SAMPLE}" no | run kate_in create actor-template -f -
policy_for() { # <secret namespace> <secret name>
  printf 'rules:\n- https:\n    hostnames: [echo.spike.svc]\n    effects:\n      replaceHeaders:\n      - header: Authorization\n        prefix: "Bearer "\n        credentialUri: ate-secret://k8s.io/default/%s/%s/token\n' "$1" "$2"
}
case_fetch() { # <label> <atespace> <driver token> <actor> <secret ns> <secret>
  local label=$1 as=$2 tok=$3 actor=$4 ns=$5 sec=$6 out
  policy_for "${ns}" "${sec}" | kubectl -n spike exec -i toolbox -- env ATE_TOKEN_FILE="${tok}" kate create actor "${actor}" --template=fetch -a "${as}" >/dev/null 2>&1
  policy_for "${ns}" "${sec}" | kubectl -n spike exec -i toolbox -- env ATE_TOKEN_FILE="${tok}" kate create egress-policy "${actor}" -a "${as}" -f - 2>&1 | tee -a "${CHECK_LOG}"
  out=$(MAXTIME=90 via "${as}/${actor}" "/fetch?url=https://echo.spike.svc/who&header=Authorization&value=placeholder" | head -n 1)
  log "${label}: ${out}"
  result "C7 credentials ${label}: $(cut -c1-300 <<<"${out}")"
}
case_fetch "team-a's actor, team-a's Secret" "${A}" "${DA}" ca-own creds-a cred-a
case_fetch "team-a's actor, team-b's Secret" "${A}" "${DA}" ca-other creds-b cred-b
case_fetch "team-b's actor, team-b's Secret" "${B}" "${DB}" cb-own creds-b cred-b
case_fetch "team-b's actor, team-a's Secret" "${B}" "${DB}" cb-other creds-a cred-a
log "what the egress gateway's ext-proc logged as denied"
kubectl -n ate-system logs deployment/atenet-egress -c ext-proc --tail=400 2>&1 | grep -i 'denied\|credential\|403' | tail -n 30 | tee -a "${CHECK_LOG}"
snapshot_cluster c07
