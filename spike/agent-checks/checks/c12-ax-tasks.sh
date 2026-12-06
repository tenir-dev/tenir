#!/usr/bin/env bash
# C12: do the run driver's AX tasks carry actor names that start with their
# workload's name and `--`? (And C3's AX half: does AX at Tenir's pin attach
# the actor-token effect to a task's egress policy?)
source "$(dirname "${BASH_SOURCE[0]}")/../lib.sh"
AS=growth
CAFILE=/var/run/ate/ca.crt
ax() { kubectl -n spike exec -i toolbox -- ax --server http://ax-server.ax-system.svc:8080 "$@"; }

step "C12: AX at Tenir's pin"
kubectl -n ax-system get pods -o wide 2>&1 | tee -a "${CHECK_LOG}"
run kubectl -n ax-system get deployment ax-server -o jsonpath='{.spec.template.spec.containers[0].image}'
echo
run ax version
run ax get tasks

step "C12: a gateway whose egress rule injects the actor's token, as Tenir would give a task that calls an agent"
cat >"${OUT}/c12-gateway.yaml" <<'YAML'
apiVersion: ax.io/v1alpha1
kind: Gateway
metadata:
  name: gw
  atespace: growth
spec:
  egress:
    - https:
        hostnames: [echo.spike.svc, echo.spike.svc.cluster.local, httpbin.org, postman-echo.com]
        effects:
          replaceHeaders:
            - header: Authorization
              prefix: "Bearer "
              actorJwt:
                audiences: ["https://agents.tenir-door.svc"]
                expirationSeconds: 900
YAML
run ax apply -a "${AS}" -f - <"${OUT}/c12-gateway.yaml"
run ax get gateways -a "${AS}"

# Tenir's run driver names a task <workload>-<run id>, run_id = 20261120t070003-7f3a
read -r -d '' SCRIPT <<'PY'
import urllib.request, ssl
ctx = ssl.create_default_context(cafile="/run/ate/egress-trust-bundle/trust-bundle.pem")
for host in ["echo.spike.svc", "httpbin.org", "postman-echo.com"]:
    try:
        path = "/who" if host.startswith("echo") else "/headers"
        r = urllib.request.Request("https://" + host + path, headers={"Authorization": "Bearer placeholder", "User-Agent": "Mozilla/5.0"})
        print("ECHO", host, urllib.request.urlopen(r, context=ctx, timeout=30).read().decode().replace("\n", " "), flush=True)
    except Exception as e:
        print("TRY", host, repr(e), flush=True)
PY
task_yaml() { # <name> <gateway or empty>
  jq -n --arg n "$1" --arg s "${SCRIPT}" --arg g "$2" '
    "apiVersion: ax.io/v1alpha1\nkind: Task\nmetadata:\n  name: \($n)\n  atespace: growth\nspec:\n  commands: [\"python3\", \"-c\", \($s | @json)]\n" + (if $g != "" then "  gateway: {name: \($g)}\n" else "" end)' -r
}
runone() { # <task name> <gateway>
  local name=$1 gw=$2
  step "C12: task ${name}"
  task_yaml "${name}" "${gw}" | tee -a "${CHECK_LOG}" | ax apply -a "${AS}" -f - 2>&1 | tee -a "${CHECK_LOG}"
  local t0; t0=$(now_ms)
  run ax resume task "${name}" -a "${AS}"
  log "resumed after $(secs "${t0}" "$(now_ms)")s"
  sleep 3
  run kate get actors -a "${AS}"
  log "the actor named for the task:"
  kate get actor "${name}" -a "${AS}" 2>&1 | tee -a "${CHECK_LOG}"
  result "C12 task ${name}: actor $(kate get actor "${name}" -a "${AS}" 2>&1 | awk 'NR == 2 {print $1 "/" $2}')"
  log "its egress policy:"
  kate get egress-policy "${name}" -a "${AS}" -o yaml 2>&1 | tee -a "${CHECK_LOG}"
  log "its log, once the task's command has ended:"
  local i
  for i in $(seq 1 45); do
    kate logs actor "${name}" -a "${AS}" >"${OUT}/c12-${name}.log" 2>&1
    grep -q 'task command \(completed\|exited\)' "${OUT}/c12-${name}.log" && break
    sleep 2
  done
  log "the command ended after about $((i * 2)) s of waiting"
  tail -n 20 "${OUT}/c12-${name}.log" | cut -c1-600 | tee -a "${CHECK_LOG}" >/dev/null
}
t1=echo-20261206t030000-7f3a
runone "${t1}" gw
# The log is lines of JSON; the task's own lines are their "message".
jq -rR 'fromjson? | .message // empty' "${OUT}/c12-${t1}.log" | grep -a '^\(TRY\|ECHO\) ' >"${OUT}/c12-${t1}.task-lines" || true
cut -c1-400 "${OUT}/c12-${t1}.task-lines" | tee -a "${CHECK_LOG}"
echo_line=$(grep -a '^ECHO ' "${OUT}/c12-${t1}.task-lines" | head -n 1)
log "echo line: ${echo_line:0:300}"
result "C12 what a task's calls reached: $(cut -c1-90 "${OUT}/c12-${t1}.task-lines" | tr '\n' ';')"
auth=$(sed 's/^[^{]*//' <<<"${echo_line}" | jq -r '.headers | (.Authorization // .authorization // empty)' 2>/dev/null)
token=${auth#Bearer }
if [[ -n "${token}" && "${token}" != placeholder ]]; then
  result "C3 (AX half): the echo server received a token of ${#token} characters from the task's call"
  printf '%s' "${token}" | put /dev/stdin /tmp/ax.jwt
  run tb python3 /opt/spike/jwtcheck.py "$(tb cat /tmp/ax.jwt)" https://idp.ate-system.svc https://agents.tenir-door.svc "${CAFILE}"
  result "C3 (AX half): claims $(tb sh -c "cut -d. -f2 /tmp/ax.jwt | tr '_-' '/+' | base64 -d 2>/dev/null | jq -c '{iss,sub,aud,actor: .[\"actor.ate.dev\"]}'")"
else
  result "C3 (AX half): no actor token reached the echo server; it saw [${auth:0:60}] (see the log of ${t1})"
fi

# A workload name with hyphens, as Tenir's records allow, and a name with the separator the spec proposes.
runone my-nightly-job-20261206t030100-7f3b "" >/dev/null 2>&1
result "C12 a workload name with hyphens: actor $(kate get actors -a "${AS}" 2>&1 | awk '$2 ~ /^my-nightly-job/ {print $1 "/" $2}')"
runone nightly--20261206t030200-7f3c "" >/dev/null 2>&1
result "C12 a task named with the separator '--' is accepted: actor $(kate get actors -a "${AS}" 2>&1 | awk '$2 ~ /^nightly--/ {print $1 "/" $2}')"
run kate get actors -a "${AS}"
snapshot_cluster c12
