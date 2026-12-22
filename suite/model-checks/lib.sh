# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
ns=tenir-models-support
sim=ghcr.io/llm-d/llm-d-inference-sim:v1.1.0@sha256:d7d53cae99338eee030d79dd511ad1874916e0700d14b9860c39c7dfe7c7f617
fact() { printf 'FACT %s\n' "$*" | tee -a "${OUT}/facts.txt"; }

# version NAME PROFILE [extra yaml under spec]
version() {
  local name=$1 profile=$2
  cat <<YAML
apiVersion: serving.kserve.io/v1alpha2
kind: LLMInferenceService
metadata: { name: ${name}, namespace: ${ns} }
spec:
  model: { uri: "hf://facebook/opt-125m:27dcfa74d334bc871f3234de431e71c6eeba5dd6", name: support-assistant }
  storageInitializer: { enabled: false }
  replicas: 2
  router:
    scheduler:
      template:
        containers:
          - name: main
            resources: { requests: { cpu: 100m, memory: 128Mi }, limits: { cpu: "1", memory: 1Gi } }
      config:
        inline:
          apiVersion: llm-d.ai/v1alpha1
          kind: EndpointPickerConfig
${profile}
  template:
    containers:
      - name: main
        image: ${sim}
        command: ["/app/llm-d-inference-sim"]
        args: ["--port", "8000", "--model", "support-assistant", "--mode", "random", "--max-model-len", "131072",
               "--time-to-first-token", "200ms", "--inter-token-latency", "20ms", "--max-num-seqs", "8",
               "--enable-request-id-headers", "--max-request-body-size-mb", "32"]
        env:
          - { name: POD_NAME, valueFrom: { fieldRef: { fieldPath: metadata.name } } }
        resources: { requests: { cpu: 50m, memory: 128Mi }, limits: { cpu: "1", memory: 512Mi } }
        securityContext: { runAsNonRoot: true, runAsUser: 65532, runAsGroup: 65532 }
YAML
}

blind='          plugins:
            - type: random-picker
          schedulingProfiles:
            - name: default
              plugins:
                - pluginRef: random-picker'

# The classes of one version: an objective belongs to one pool, so each
# version has its own.
objectives() {
  local name=$1 class priority
  while read -r class priority; do
    cat <<YAML
---
apiVersion: llm-d.ai/v1alpha2
kind: InferenceObjective
metadata: { name: ${name}-${class}, namespace: ${ns} }
spec: { priority: ${priority}, poolRef: { name: ${name}-inference-pool } }
YAML
  done <<< $'chat 100\ndocuments 90\nbatch -10'
  cat <<YAML
---
apiVersion: v1
kind: Service
metadata: { name: ${name}-pods, namespace: ${ns} }
spec:
  clusterIP: None
  selector: { app.kubernetes.io/name: ${name}, kserve.io/component: workload }
  ports: [ { name: http, port: 8000, targetPort: 8000 } ]
YAML
}
