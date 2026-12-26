#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Whether an image that nobody has accepted finds the network closed from its
# first moment: a step before it waits until nothing can be reached, and does
# not let it start where no network policy holds the pod.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
source "${here}/lib.sh"
trials=tenir-trials
kubectl apply -f "${here}/trial.yaml"
api="$(kubectl get service kubernetes -o jsonpath='{.spec.clusterIP}')"
dns="$(kubectl -n kube-system get service kube-dns -o jsonpath='{.spec.clusterIP}')"

job() { # name, with the step or without
  jq -n --arg name "$1" --argjson gate "$2" --arg image "${image}" --arg api "${api}:443" --arg dns "${dns}:53" '
    { allowPrivilegeEscalation: false, capabilities: { drop: ["ALL"] } } as $held | {
      apiVersion: "batch/v1", kind: "Job", metadata: { name: $name },
      spec: { backoffLimit: 0, activeDeadlineSeconds: 90, template: { metadata: { labels: { "tenir.dev/trial": $name } }, spec: {
        restartPolicy: "Never", automountServiceAccountToken: false, enableServiceLinks: false, shareProcessNamespace: true,
        securityContext: { runAsNonRoot: true, seccompProfile: { type: "RuntimeDefault" } },
        initContainers: ((if $gate then [{ name: "closed", image: $image, imagePullPolicy: "Never",
            args: ["closed", $api, $dns], securityContext: ($held + { runAsUser: 64999 }) }] else [] end)
          + [{ name: "image", image: $image, imagePullPolicy: "Never", restartPolicy: "Always",
            args: ["eager", "example.com:", "kubernetes.default.svc:", $api, $dns, "169.254.169.254:80"],
            env: [{ name: "PORT", value: "8080" }], securityContext: ($held + { runAsUser: 65532 }) }]),
        containers: [{ name: "driver", image: $image, imagePullPolicy: "Never", args: ["drive", "-within", "45s", "-idle", "1s"],
          securityContext: ($held + { runAsUser: 64999, readOnlyRootFilesystem: true }) }] } } } }' | kubectl -n "${trials}" create -f -
}
over() { kubectl -n "${trials}" get job "$1" -o json | jq -e '.status.conditions[]? | select((.type == "Complete" or .type == "Failed") and .status == "True")'; }
told() {
  until_true 100 "$1 is over" over "$1" || true
  for of in closed image; do
    kubectl -n "${trials}" logs -l "tenir.dev/trial=$1" -c "${of}" --tail=20 2>&1 | grep -v listens | sed "s/^/FACT $1, ${of}: /" | tee -a "${OUT}/facts.txt" || true
  done
  kubectl -n "${trials}" get pods -l "tenir.dev/trial=$1" -o json | jq -c '.items[] | {phase: .status.phase, closed: .status.initContainerStatuses[0].state,
    image: .status.initContainerStatuses[-1].state, driver: .status.containerStatuses[0].state.terminated.message}' | cut -c1-400 | sed "s/^/FACT $1: /" | tee -a "${OUT}/facts.txt"
  kubectl -n "${trials}" delete job "$1" > /dev/null
}
fact "--- the image starts at once"
for n in 1 2 3; do job "bare-${n}" false; told "bare-${n}"; done
fact "--- the image starts once the step has seen the network closed"
for n in 1 2 3 4 5; do job "gated-${n}" true; told "gated-${n}"; done
fact "--- no network policy holds the pod"
kubectl -n "${trials}" delete networkpolicy nothing-in-or-out; sleep 5
job unheld true; told unheld
