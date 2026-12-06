#!/usr/bin/env bash
# install.sh <group>: Agent Substrate on a kind cluster the way Tenir's pack
# installs it, an access policy, a worker pool, the images and the toolbox.
# Group "e" adds AX at Tenir's pin.
set -uo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=../lib.sh
source "${here}/../lib.sh"
group="${1:-a}"
CHECK_LOG="${OUT}/platform.log"
export CHECK_LOG

fail() { log "FAILED: $*"; snapshot_cluster platform-failed 2>/dev/null; exit 1; }

step "kind cluster"
t0=$(now_ms)
"${here}/cluster.sh" 2>&1 | tee -a "${CHECK_LOG}"
[[ ${PIPESTATUS[0]} == 0 ]] || fail "cluster"
result "platform: kind cluster up in $(secs "${t0}" "$(now_ms)")s"

step "snapshot keys"
kubectl create namespace ate-system --dry-run=client -o yaml | kubectl apply -f - | tee -a "${CHECK_LOG}"
kubectl -n ate-system create secret generic ate-snapshot-store-keys \
  --from-env-file="${TENIR_SUITE_WORK}/snapshot-keys" --dry-run=client -o yaml | kubectl apply -f - | tee -a "${CHECK_LOG}"

step "images, in the background, while Substrate installs"
if [[ "${group}" == e ]]; then
  git clone --quiet https://github.com/google/ax.git "${TENIR_SUITE_WORK}/ax" 2>&1 | tee -a "${CHECK_LOG}"
  git -C "${TENIR_SUITE_WORK}/ax" checkout --quiet 28c414720e32 2>&1 | tee -a "${CHECK_LOG}"
  export AX_CLI_SOURCE="${TENIR_SUITE_WORK}/ax"
fi
"${here}/build-images.sh" >"${OUT}/build-images.log" 2>&1 &
images_pid=$!

step "Agent Substrate v1.0.1, through the pack's installer Job"
router_ids="spiffe://cluster.local/ns/spike/sa/toolbox,spiffe://cluster.local/ns/tenir-door/sa/door,spiffe://cluster.local/ns/ax-system/sa/ax-server"
t1=$(now_ms)
sed "s|@ROUTER_IDS@|${router_ids}|" "${here}/10-substrate.yaml" | kubectl apply -f - 2>&1 | tee -a "${CHECK_LOG}"
for _ in $(seq 1 270); do
  ok=$(kubectl -n tenir-install get job agent-substrate-install -o jsonpath='{.status.succeeded}' 2>/dev/null)
  bad=$(kubectl -n tenir-install get job agent-substrate-install -o jsonpath='{.status.failed}' 2>/dev/null)
  [[ "${ok:-0}" -ge 1 ]] && break
  [[ "${bad:-0}" -ge 3 ]] && { kubectl -n tenir-install logs job/agent-substrate-install --tail=80 2>&1 | tee -a "${CHECK_LOG}"; fail "the installer Job failed"; }
  sleep 10
done
[[ "${ok:-0}" -ge 1 ]] || fail "the installer Job did not finish in 45 minutes"
kubectl -n tenir-install logs job/agent-substrate-install --tail=40 2>&1 | tee -a "${CHECK_LOG}"
result "platform: Agent Substrate installed in $(secs "${t1}" "$(now_ms)")s"
kubectl -n ate-system get pods -o wide 2>&1 | tee -a "${CHECK_LOG}"

step "access policy"
kubectl apply -f "${here}/20-access-policy.yaml" 2>&1 | tee -a "${CHECK_LOG}"
kubectl -n tenir-install wait --for=condition=complete job/agent-substrate-access-policy --timeout=10m 2>&1 | tee -a "${CHECK_LOG}"
[[ ${PIPESTATUS[0]} == 0 ]] || { kubectl -n tenir-install logs job/agent-substrate-access-policy 2>&1 | tee -a "${CHECK_LOG}"; fail "access policy"; }

step "worker pool"
kubectl apply -f "${here}/30-workers.yaml" 2>&1 | tee -a "${CHECK_LOG}"
wait_for 600 "the worker deployment" kubectl -n tenir-workers get deployment tenir-workers || fail "no worker deployment"
kubectl -n tenir-workers rollout status deployment/tenir-workers --timeout=10m 2>&1 | tee -a "${CHECK_LOG}"
[[ ${PIPESTATUS[0]} == 0 ]] || fail "workers"

step "atelet reads the kind registry"
# Tenir's install has no kind overlay (the kind profile went in #158), so atelet
# has no --localhost-registry-replacement: an image named localhost:5001/... is
# looked for in atelet's own pod (run 3: "dial tcp [::1]:5001: connection refused").
# Upstream's kind overlay passes this very flag; the spike adds it the same way.
kubectl -n ate-system patch daemonset atelet --type json \
  -p '[{"op":"add","path":"/spec/template/spec/containers/0/args/-","value":"--localhost-registry-replacement=kind-registry:5000"}]' 2>&1 | tee -a "${CHECK_LOG}"
kubectl -n ate-system rollout status daemonset/atelet --timeout=5m 2>&1 | tee -a "${CHECK_LOG}"
kubectl -n ate-system get daemonset atelet -o jsonpath='{.spec.template.spec.containers[0].args}' 2>&1 | tee -a "${CHECK_LOG}"; echo

step "the images"
wait "${images_pid}"
images_status=$?
cat "${OUT}/build-images.log" | tee -a "${CHECK_LOG}"
[[ "${images_status}" == 0 ]] || fail "the images"
# shellcheck disable=SC1091
source "${OUT}/images.env"

step "the toolbox"
sed "s|@TOOLBOX@|${TOOLBOX}|" "${here}/40-toolbox.yaml" | kubectl apply -f - 2>&1 | tee -a "${CHECK_LOG}"
kubectl -n spike wait --for=condition=Ready pod/toolbox --timeout=5m 2>&1 | tee -a "${CHECK_LOG}"
[[ ${PIPESTATUS[0]} == 0 ]] || { kubectl -n spike describe pod toolbox 2>&1 | tee -a "${CHECK_LOG}"; fail "toolbox"; }
sed "s|@TOOLBOX@|${TOOLBOX}|" "${here}/50-echo.yaml" | kubectl apply -f - 2>&1 | tee -a "${CHECK_LOG}"
kubectl -n spike wait --for=condition=Ready pod/echo --timeout=5m 2>&1 | tee -a "${CHECK_LOG}"
run tb ls -l /var/run/ate/
run kate --version
run kate get atespaces || fail "kate cannot read the API"
run kate get workers

if [[ "${group}" == e ]]; then
  step "AX at Tenir's pin"
  "${here}/ax.sh" 2>&1 | tee -a "${CHECK_LOG}"
  [[ ${PIPESTATUS[0]} == 0 ]] || fail "AX"
fi
snapshot_cluster platform-up
log "platform is up"
