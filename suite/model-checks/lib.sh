# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
ns=tenir-models-support
sim=ghcr.io/llm-d/llm-d-inference-sim:v1.1.0@sha256:d7d53cae99338eee030d79dd511ad1874916e0700d14b9860c39c7dfe7c7f617
fact() { printf 'FACT %s\n' "$*" | tee -a "${OUT}/facts.txt"; }

router=ghcr.io/llm-d/llm-d-router-endpoint-picker:v0.10.0

# A version is an LLMInferenceService with no router of KServe's: that one is
# never ready without a gateway. Its router, pool and accounts are ours.
version() { # name
  local name=$1
  cat <<YAML
apiVersion: serving.kserve.io/v1alpha2
kind: LLMInferenceService
metadata: { name: ${name}, namespace: ${ns} }
spec:
  model: { uri: "hf://facebook/opt-125m:27dcfa74d334bc871f3234de431e71c6eeba5dd6", name: support-assistant }
  storageInitializer: { enabled: false }
  replicas: 2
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
---
apiVersion: inference.networking.k8s.io/v1
kind: InferencePool
metadata: { name: ${name}, namespace: ${ns} }
spec:
  targetPorts: [ { number: 8000 } ]
  selector: { matchLabels: { app.kubernetes.io/name: ${name}, app.kubernetes.io/part-of: llminferenceservice, kserve.io/component: workload } }
  endpointPickerRef: { kind: Service, name: ${name}-router, port: { number: 9002 }, failureMode: FailOpen }
---
apiVersion: v1
kind: ServiceAccount
metadata: { name: ${name}-router, namespace: ${ns} }
---
apiVersion: rbac.authorization.k8s.io/v1
kind: Role
metadata: { name: ${name}-router, namespace: ${ns} }
rules:
  - { apiGroups: [""], resources: [pods], verbs: [get, list, watch] }
  - { apiGroups: [inference.networking.k8s.io], resources: [inferencepools], verbs: [get, list, watch] }
  - { apiGroups: [llm-d.ai], resources: [inferenceobjectives, inferencemodelrewrites], verbs: [get, list, watch] }
---
apiVersion: rbac.authorization.k8s.io/v1
kind: RoleBinding
metadata: { name: ${name}-router, namespace: ${ns} }
roleRef: { apiGroup: rbac.authorization.k8s.io, kind: Role, name: ${name}-router }
subjects: [ { kind: ServiceAccount, name: ${name}-router, namespace: ${ns} } ]
---
apiVersion: v1
kind: Service
metadata: { name: ${name}-router, namespace: ${ns} }
spec:
  clusterIP: None
  selector: { app: ${name}-router }
  ports: [ { name: grpc, port: 9002 }, { name: health, port: 9003 }, { name: metrics, port: 9090 } ]
---
apiVersion: v1
kind: Service
metadata: { name: ${name}-pods, namespace: ${ns} }
spec:
  clusterIP: None
  selector: { app.kubernetes.io/name: ${name}, kserve.io/component: workload }
  ports: [ { name: http, port: 8000, targetPort: 8000 } ]
---
apiVersion: apps/v1
kind: Deployment
metadata: { name: ${name}-router, namespace: ${ns} }
spec:
  replicas: 1
  strategy: { rollingUpdate: { maxSurge: 1, maxUnavailable: 0 } }
  selector: { matchLabels: { app: ${name}-router } }
  template:
    metadata: { labels: { app: ${name}-router } }
    spec:
      serviceAccountName: ${name}-router
      terminationGracePeriodSeconds: 60
      securityContext: { runAsNonRoot: true, runAsUser: 65532, seccompProfile: { type: RuntimeDefault } }
      containers:
        - name: router
          image: ${router}
          args:
            - --pool-name=${name}
            - --pool-namespace=${ns}
            - --grpc-port=9002
            - --grpc-health-port=9003
            - --metrics-endpoint-auth=false
            - |
              --config-text=apiVersion: llm-d.ai/v1alpha1
              kind: EndpointPickerConfig
              plugins:
                - type: random-picker
              schedulingProfiles:
                - name: default
                  plugins:
                    - pluginRef: random-picker
          readinessProbe: { grpc: { port: 9003, service: readiness }, periodSeconds: 2 }
          livenessProbe: { grpc: { port: 9003, service: liveness }, initialDelaySeconds: 5, periodSeconds: 10 }
          securityContext: { allowPrivilegeEscalation: false, readOnlyRootFilesystem: true, capabilities: { drop: [ALL] } }
          resources: { requests: { cpu: 100m, memory: 128Mi }, limits: { cpu: "1", memory: 1Gi } }
YAML
}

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
spec: { priority: ${priority}, poolRef: { name: ${name} } }
YAML
  done <<< $'chat 100\ndocuments 90\nbatch -10'
}
