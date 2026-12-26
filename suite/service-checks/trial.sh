#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# An image that nobody has accepted, tried as a plain pod: the driver is the
# Job's container and the image runs beside it. Nothing gets in or out over
# the network, and the result leaves in the termination message.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
source "${here}/lib.sh"
trials=tenir-trials
kubectl apply -f "${here}/trial.yaml"
kubectl -n other run plain --image="${image}" --image-pull-policy=Never --env=PORT=8080 2>/dev/null || true

job() { # name, image, uid of the image, env as JSON, arguments of the driver
  local name=$1 what=$2 uid=$3 env=$4; shift 4
  jq -n --arg name "${name}" --arg what "${what}" --arg driver "${image}" --argjson uid "${uid}" --argjson env "${env}" '
    { allowPrivilegeEscalation: false, capabilities: { drop: ["ALL"] } } as $held | {
      apiVersion: "batch/v1", kind: "Job", metadata: { name: $name },
      spec: { backoffLimit: 0, activeDeadlineSeconds: 150, template: { metadata: { labels: { "tenir.dev/trial": $name } }, spec: {
        restartPolicy: "Never", automountServiceAccountToken: false, enableServiceLinks: false, shareProcessNamespace: true,
        securityContext: { runAsNonRoot: true, seccompProfile: { type: "RuntimeDefault" } },
        initContainers: [{ name: "image", image: $what, imagePullPolicy: "IfNotPresent", restartPolicy: "Always",
          env: ([{ name: "PORT", value: "8080" }] + $env),
          resources: { requests: { cpu: "250m", memory: "128Mi" }, limits: { cpu: "500m", memory: "128Mi", "ephemeral-storage": "256Mi" } },
          securityContext: ($held + (if $uid > 0 then { runAsUser: $uid } else {} end)) }],
        containers: [{ name: "driver", image: $driver, imagePullPolicy: "IfNotPresent", args: (["drive"] + $ARGS.positional),
          resources: { requests: { cpu: "50m", memory: "32Mi" }, limits: { cpu: "200m", memory: "64Mi" } },
          securityContext: ($held + { runAsUser: 64999, readOnlyRootFilesystem: true }) }] } } } }' --args -- "$@" \
    | kubectl -n "${trials}" create -f -
}
over() { kubectl -n "${trials}" get job "$1" -o json | jq -e '.status.conditions[]? | select((.type == "Complete" or .type == "Failed") and .status == "True")'; }
told() {
  local pod
  until_true 200 "trial $1 is over" over "$1" || true
  pod="$(kubectl -n "${trials}" get pods -l "tenir.dev/trial=$1" -o json)"
  jq -c '.items[] | {phase: .status.phase, reason: .status.reason,
      driver: (.status.containerStatuses[0].state | del(.terminated.containerID)),
      image: (.status.initContainerStatuses[0] | {restarts: .restartCount, started, state, last: .lastState})}' <<<"${pod}" \
    | sed "s/^/FACT $1: /" | tee -a "${OUT}/facts.txt"
  kubectl -n "${trials}" get events -o json | jq -r --arg job "$1" '.items[] | select(.involvedObject.name | startswith($job)) | "FACT '"$1"' event \(.reason): \(.message)"' \
    | sort -u | grep -v 'Created\|Pulled\|Scheduled\|Started' | tee -a "${OUT}/facts.txt" || true
  kubectl -n "${trials}" logs -l "tenir.dev/trial=$1" -c image --tail=20 > "${OUT}/$1-image.log" 2>&1 || true
  kubectl -n "${trials}" delete job "$1" --wait=true > /dev/null
}

fact "--- an image that serves"
job good "${image}" 0 '[{"name":"START_MS","value":"3000"},{"name":"WAIT_MS","value":"40"},{"name":"HOLD_MIB","value":"40"}]'; told good
fact "--- one that never answers its ready path"
job unready "${image}" 0 '[{"name":"START_MS","value":"3600000"}]' -within 20s; told unready
fact "--- one that ends by itself"
job ends "busybox:1.37" 65532 '[]' -within 20s -idle 2s; told ends
fact "--- one that eats more memory than it may"
job hungry "${image}" 0 '[{"name":"HOLD_MIB","value":"200"}]' -within 20s -idle 2s; told hungry
fact "--- one that runs as root"
job root "busybox:1.37" 0 '[]' -within 20s; sleep 20; told root
fact "--- one whose user is a name"
docker build -q -t named:checks - <<'DOCKER'
FROM busybox:1.37
USER nobody
DOCKER
kind load docker-image --name checks named:checks > /dev/null
job named "named:checks" 0 '[]' -within 20s; sleep 20; told named
fact "--- one that the cluster cannot pull"
job unpulled "ghcr.io/tenir-dev/there-is-no-such-image:1" 0 '[]' -within 20s; sleep 30; told unpulled

fact "--- what an image in a trial reaches, and who reaches it"
api="$(kubectl get service kubernetes -o jsonpath='{.spec.clusterIP}')"
node="$(kubectl get node checks-worker -o jsonpath='{.status.addresses[0].address}')"
kubectl -n other wait --for=condition=Ready pod/plain --timeout=60s
plain="$(kubectl -n other get pod plain -o jsonpath='{.status.podIP}')"
look "${trials}" '{"tenir.dev/trial":"look"}' "example.com:" "kubernetes.default.svc:" "example.com:443" "1.1.1.1:443" "1.1.1.1:53" \
  "${api}:443" "${plain}:8080" "${node}:10250" "169.254.169.254:80"
job open "${image}" 0 '[]' -idle 60s
until_true 60 "the trial has an address" sh -c "kubectl -n ${trials} get pods -l tenir.dev/trial=open -o jsonpath='{.items[0].status.podIP}' | grep ."
sleep 5
inside="$(kubectl -n "${trials}" get pods -l tenir.dev/trial=open -o jsonpath='{.items[0].status.podIP}')"
look other '{}' "${inside}:8080"
LOOK_NOTE="(same namespace)" look "${trials}" '{"tenir.dev/trial":"other"}' "${inside}:8080"
told open

fact "--- what an image may do to the driver beside it"
for uid in 65532 64999; do
  jq -n --arg driver "${image}" --argjson uid "${uid}" '
    { allowPrivilegeEscalation: false, capabilities: { drop: ["ALL"] } } as $held | {
    apiVersion: "v1", kind: "Pod", metadata: { name: "meddler-\($uid)" }, spec: {
      restartPolicy: "Never", automountServiceAccountToken: false, shareProcessNamespace: true,
      securityContext: { runAsNonRoot: true, seccompProfile: { type: "RuntimeDefault" } },
      initContainers: [{ name: "image", image: "busybox:1.37", restartPolicy: "Always", securityContext: ($held + { runAsUser: $uid }),
        command: ["sh", "-c", "sleep 3; me=$(id -u); for p in /proc/[0-9]*; do n=$(cat $p/comm 2>/dev/null); [ \"$n\" = shop ] || continue; pid=${p#/proc/}; echo \"uid $me sees the driver as pid $pid\"; (echo forged > $p/root/dev/termination-log) 2>/dev/null && echo \"uid $me WROTE the result\" || echo \"uid $me cannot write the result\"; cat $p/environ >/dev/null 2>&1 && echo \"uid $me READ its environment\" || echo \"uid $me cannot read its environment\"; kill -9 $pid 2>/dev/null && echo \"uid $me KILLED it\" || echo \"uid $me cannot kill it\"; done; sleep 600"] }],
      containers: [{ name: "driver", image: $driver, imagePullPolicy: "Never", args: ["drive", "-within", "8s", "-idle", "2s"],
        securityContext: ($held + { runAsUser: 64999, readOnlyRootFilesystem: true }) }] } }' | kubectl -n "${trials}" create -f -
  sleep 25
  kubectl -n "${trials}" logs "meddler-${uid}" -c image | sed 's/^/FACT /' | tee -a "${OUT}/facts.txt"
  kubectl -n "${trials}" get pod "meddler-${uid}" -o json | jq -c '.status.containerStatuses[0].state | del(.terminated.containerID)' | sed "s/^/FACT driver beside uid ${uid}: /" | tee -a "${OUT}/facts.txt"
done
kubectl -n "${trials}" delete pods --all --wait=false > /dev/null
