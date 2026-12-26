# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
ns=tenir-services-shop
image=shop:checks
checks="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
record="${PRIVATE:?}/record"
state="${OUT:?}/state.json"

fact() { printf 'FACT %s\n' "$*" | tee -a "${OUT}/facts.txt"; }
now() { date +%s%3N; }
mark() { printf '{"at": %s, "mark": "%s"}\n' "$(now)" "$1" >> "${OUT}/marks.jsonl"; echo "== $(date -u +%T) $1"; }

# Waits for a command to succeed, and says how long it took.
until_true() { # seconds, words, command...
  local limit=$1 words=$2 began; shift 2; began=$(now)
  until "$@" > /dev/null 2>&1; do
    if (( $(now) - began > limit * 1000 )); then fact "NOT within ${limit} s: ${words}"; return 1; fi
    sleep 0.3
  done
  fact "${words}: after $(( $(now) - began )) ms"
}

git_up() {
  kubectl -n tenir-suite port-forward service/git-server 23231:23231 > "${OUT}/port-forward.log" 2>&1 &
  sleep 3
  export GIT_SSH_COMMAND="ssh -i ${PRIVATE}/git-admin -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR"
  git init -q -b main "${record}"
  git -C "${record}" config user.name checks
  git -C "${record}" config user.email checks@example.com
  mkdir -p "${record}/platform/lab" && echo lab > "${record}/platform/lab/README"
  git -C "${record}" add -A && git -C "${record}" commit -q -m "the record"
  git -C "${record}" remote add origin ssh://localhost:23231/record
  git -C "${record}" push -q -u origin main
}

# The namespaces, what is denied by default, and an application of its own
# whose project admits a service's kinds and no other.
ground() {
  kubectl apply -f "${checks}/ground.yaml"
  kubectl apply -f "${checks}/application.yaml"
}

# Renders the state into the record, commits, and waits until Argo CD has
# applied that commit.
put() { # words
  local head
  python3 "${checks}/render.py" "${state}" "${image}" "${record}/platform/lab/services/${ns}"
  git -C "${record}" add -A
  git -C "${record}" commit -q --allow-empty -m "$1"
  git -C "${record}" push -q
  head="$(git -C "${record}" rev-parse HEAD)"
  kubectl -n argocd annotate application tenir-services argocd.argoproj.io/refresh=normal --overwrite > /dev/null
  until_true 180 "applied: $1" synced "${head}"
}
synced() {
  [[ "$(kubectl -n argocd get application tenir-services -o jsonpath='{.status.sync.revision} {.status.sync.status} {.status.operationState.phase}')" == "$1 Synced Succeeded" ]]
}
app_health() { kubectl -n argocd get application tenir-services -o jsonpath='{.status.health.status}'; }

change() { # jq filter
  jq "$1" "${state}" > "${state}.new" && mv "${state}.new" "${state}"
}
ready() { kubectl -n "${ns}" get deployment "checkout-$1" -o jsonpath='{.status.readyReplicas}'; }
wanted() { kubectl -n "${ns}" get deployment "checkout-$1" -o jsonpath='{.spec.replicas}'; }
has_ready() { [[ "$(ready "$1")" == "$2" ]]; }
rolled() { kubectl -n "${ns}" rollout status "deployment/checkout-$1" --timeout=1s; }
gone() { [[ -z "$(kubectl -n "${ns}" get pods -l "tenir.dev/version=$1" -o name)" ]]; }

metrics_up() {
  kubectl apply -f https://github.com/kubernetes-sigs/metrics-server/releases/download/v0.8.0/components.yaml > /dev/null
  kubectl -n kube-system patch deployment metrics-server --type json \
    -p '[{"op":"add","path":"/spec/template/spec/containers/0/args/-","value":"--kubelet-insecure-tls"}]'
  kubectl -n kube-system rollout status deployment/metrics-server --timeout=5m
  until_true 180 "the metrics API answers for nodes" kubectl get --raw /apis/metrics.k8s.io/v1beta1/nodes
}

caller() { # name, arguments of load
  local name=$1; shift
  kubectl -n web run "${name}" --image="${image}" --image-pull-policy=Never --restart=Never \
    --overrides='{"spec":{"nodeName":"checks-control-plane","terminationGracePeriodSeconds":20,"tolerations":[{"operator":"Exists"}]}}' \
    -- load "$@"
  kubectl -n web wait --for=condition=Ready "pod/${name}" --timeout=60s
  kubectl -n web logs -f "${name}" > "${OUT}/${name}.jsonl" 2>/dev/null &
}

# One look from a pod: with a namespace, its labels as JSON, and what it
# tries to open. LOOK_POD is a jq filter for whatever else the pod needs.
look() { # namespace, labels, targets...
  local where=$1 labels=$2 name; shift 2
  name="look-${RANDOM}${RANDOM}"
  jq -n --arg name "${name}" --arg image "${image}" --argjson labels "${labels}" '{
      apiVersion: "v1", kind: "Pod", metadata: { name: $name, labels: $labels },
      spec: {
        restartPolicy: "Never", automountServiceAccountToken: false, enableServiceLinks: false,
        securityContext: { runAsNonRoot: true, seccompProfile: { type: "RuntimeDefault" } },
        containers: [{ name: "look", image: $image, imagePullPolicy: "Never", args: (["reach"] + $ARGS.positional),
          securityContext: { allowPrivilegeEscalation: false, capabilities: { drop: ["ALL"] } } }] } }' --args -- "$@" \
    | jq "${LOOK_POD:-.}" | kubectl -n "${where}" create -f - > /dev/null
  kubectl -n "${where}" wait --for=jsonpath='{.status.phase}'=Succeeded "pod/${name}" --timeout=90s > /dev/null || true
  kubectl -n "${where}" logs "${name}" | sed "s|^|FACT from ${where} ${labels}${LOOK_NOTE:+ ${LOOK_NOTE}}: |" | tee -a "${OUT}/facts.txt"
  kubectl -n "${where}" delete pod "${name}" --wait=false > /dev/null
}
