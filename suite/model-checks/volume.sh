#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# A model fetched once onto a volume and served from it: only the files that
# matter, real vLLM on a CPU, no way out of the namespace for the server, and
# what the fetcher says when a fetch cannot work.
set -uo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
. "${here}/lib.sh"
repo=HuggingFaceTB/SmolLM2-135M-Instruct
sha=12fd25f77366fa6b3b4b768ec3050bf629380bac
cpu=docker.io/vllm/vllm-openai-cpu:v0.23.0@sha256:89e1fbe829038b1a560601990c8ec89625c622a969fcbc8f10ce48b6139795be

kubectl create namespace "${ns}"
kubectl apply -f - <<YAML
apiVersion: v1
kind: PersistentVolumeClaim
metadata: { name: models, namespace: ${ns} }
spec: { accessModes: [ReadWriteOnce], resources: { requests: { storage: 2Gi } } }
---
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata: { name: servers-stay-inside, namespace: ${ns} }
spec:
  podSelector: { matchLabels: { app.kubernetes.io/part-of: llminferenceservice } }
  policyTypes: [Egress]
  egress: []
YAML
fetch() { # name uri [deadline]
  kubectl apply -f - <<YAML
apiVersion: batch/v1
kind: Job
metadata: { name: $1, namespace: ${ns} }
spec:
  backoffLimit: 0
  template:
    spec:
      restartPolicy: Never
      automountServiceAccountToken: false
      securityContext: { runAsNonRoot: true, runAsUser: 1000, fsGroup: 1000, seccompProfile: { type: RuntimeDefault } }
      containers:
        - name: fetch
          image: kserve/storage-initializer:v0.21.0
          args: ["$2", "/models/$1"]
          env:
            - { name: STORAGE_ALLOW_PATTERNS, value: '["*.safetensors","*.json","*.txt","*.jinja","*.model"]' }
            - { name: STORAGE_IGNORE_PATTERNS, value: '["onnx/*","runs/*"]' }
            - { name: HF_HOME, value: /tmp/hf }
          terminationMessagePolicy: FallbackToLogsOnError
          securityContext: { allowPrivilegeEscalation: false, readOnlyRootFilesystem: true, capabilities: { drop: [ALL] } }
          resources: { requests: { cpu: 100m, memory: 256Mi }, limits: { memory: 2Gi } }
          volumeMounts: [ { name: models, mountPath: /models }, { name: tmp, mountPath: /tmp } ]
      volumes:
        - { name: models, persistentVolumeClaim: { claimName: models } }
        - { name: tmp, emptyDir: {} }
YAML
}
ended() { # name seconds
  local s
  for _ in $(seq 1 $(($2 / 3))); do
    s="$(kubectl -n "${ns}" get job "$1" -o json | jq -r '.status.conditions[]? | select(.status=="True") | .type' | tail -1)"
    [[ "${s}" == Complete || "${s}" == Failed ]] && { echo "${s}"; return; }
    sleep 3
  done
  echo "still running after $2 s"
}
fetch good "hf://${repo}:${sha}"
fact "fetch of a pinned commit: $(ended good 300)"
kubectl -n "${ns}" logs job/good --tail=20 | tee "${OUT}/fetch-good.txt"
for bad in "no-revision hf://${repo}:0000000000000000000000000000000000000000" "no-repo hf://HuggingFaceTB/there-is-no-such-model" "gated hf://meta-llama/Llama-3.2-1B"; do
  read -r name uri <<< "${bad}"
  fetch "${name}" "${uri}"
  fact "fetch ${name}: $(ended "${name}" 120)"
  kubectl -n "${ns}" logs "job/${name}" > "${OUT}/fetch-${name}.txt"
  fact "  its last lines: $(tail -3 "${OUT}/fetch-${name}.txt" | tr '\n' '|')"
  fact "  exit code: $(kubectl -n "${ns}" get pods -l job-name="${name}" -o jsonpath='{.items[0].status.containerStatuses[0].state.terminated.exitCode}')"
done
kubectl -n "${ns}" run look --image=busybox:1.37 --restart=Never --overrides='{"spec":{"containers":[{"name":"look","image":"busybox:1.37","command":["sh","-c","cd /models; find . -type f | sort; du -sk *"],"volumeMounts":[{"name":"m","mountPath":"/models"}]}],"volumes":[{"name":"m","persistentVolumeClaim":{"claimName":"models"}}]}}'
kubectl -n "${ns}" wait pod/look --for=jsonpath='{.status.phase}'=Succeeded --timeout=90s
kubectl -n "${ns}" logs look | grep -v '\.cache' | sed 's/^/FACT on the volume: /' | tee -a "${OUT}/facts.txt"

cat > "${OUT}/served.yaml" <<YAML
apiVersion: serving.kserve.io/v1alpha2
kind: LLMInferenceService
metadata: { name: served, namespace: ${ns} }
spec:
  model: { uri: "pvc://models/good", name: support-assistant }
  replicas: 1
  template:
    containers:
      - name: main
        image: ${cpu}
        env:
          - { name: VLLM_CPU_KVCACHE_SPACE, value: "1" }
          - { name: HF_HUB_OFFLINE, value: "1" }
          - { name: VLLM_ADDITIONAL_ARGS, value: "--max-model-len 4096 --dtype bfloat16 --enable-force-include-usage --load-format safetensors" }
          - { name: VLLM_NO_USAGE_STATS, value: "1" }
          - { name: USER, value: vllm }
        securityContext: { runAsNonRoot: true, runAsUser: 65532, runAsGroup: 65532 }
        resources: { requests: { cpu: "2", memory: 4Gi }, limits: { cpu: "3", memory: 8Gi } }
YAML
for _ in 1 2 3 4 5 6; do kubectl apply -f "${OUT}/served.yaml" && break; sleep 10; done
began=$(date +%s)
kubectl -n "${ns}" wait llmisvc/served --for=condition=WorkloadsReady --timeout=600s \
  && fact "served from the volume, ready $(( $(date +%s) - began )) s after it was applied" || fact "NOT served in 600 s"
kubectl -n "${ns}" get deploy served-kserve -o yaml > "${OUT}/served-deployment.yaml"
kubectl -n "${ns}" get pods --show-labels; kubectl -n "${ns}" describe pods -l app.kubernetes.io/name=served | tail -25
kubectl -n "${ns}" get deploy served-kserve -o json | jq -c '.spec.template.spec | {init:[.initContainers[]?.name], volumes, mounts:[.containers[0].volumeMounts[]]}' | sed 's/^/FACT pod /' | tee -a "${OUT}/facts.txt"
kubectl -n "${ns}" logs deploy/served-kserve > "${OUT}/engine.log"
grep -iE 'access-log|version|kv-transfer|error|non-default' "${OUT}/engine.log" | head -20
pod="$(kubectl -n "${ns}" get pods -o name | grep served-kserve | head -1)"
fact "a way out of the server: $(kubectl -n "${ns}" exec "${pod}" -- python3 -c 'import urllib.request as u
try: print(u.urlopen("https://huggingface.co", timeout=8).status)
except Exception as e: print("refused:", e)' 2>&1 | tail -1)"
kubectl -n "${ns}" port-forward "${pod}" 18000:8000 >/dev/null 2>&1 & sleep 3
for scheme in http https; do curl -sk -m 5 "${scheme}://localhost:18000/health" -o /dev/null -w '%{http_code}' | grep -q 200 && break; done
fact "the engine answers on ${scheme}: $(curl -sk -m 60 "${scheme}://localhost:18000/v1/chat/completions" -H 'Content-Type: application/json' -d '{"model":"support-assistant","temperature":0,"max_tokens":24,"messages":[{"role":"user","content":"What is the capital of France?"}]}' | jq -c '{model,usage,said:.choices[0].message.content}')"
fact "a stream that did not ask for its token count ends with: $(curl -sk -m 60 "${scheme}://localhost:18000/v1/chat/completions" -H 'Content-Type: application/json' -d '{"model":"support-assistant","stream":true,"max_tokens":8,"messages":[{"role":"user","content":"Hello"}]}' | grep usage | tail -1 | cut -c1-300)"
curl -sk -m 10 "${scheme}://localhost:18000/v1/models" | jq -c '.data[] | {id,root,max_model_len}' | sed 's/^/FACT /' | tee -a "${OUT}/facts.txt"
curl -sk -m 10 "${scheme}://localhost:18000/metrics" > "${OUT}/engine-metrics.txt"
grep -oE '^vllm:[a-z_]+' "${OUT}/engine-metrics.txt" | sort -u | tr '\n' ' '
