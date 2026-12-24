#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Creates the cluster of the scenarios of models: one kind node with nothing
# for agents on it. No Agent Substrate, no store for snapshots and no change
# to Kubernetes, since models need none of them. What it has:
#
# - the local registry kind-registry and the Git server that Argo CD reads,
#   as suite/cluster/up.sh gives them to the other scenarios;
# - GPUs that do not exist: the node counts four of the resource
#   nvidia.com/gpu, as a device plugin would, and has the label by which the
#   scenarios' charter finds the nodes of that type. Whatever asks for one is
#   scheduled, and no device is behind it;
# - the class of volumes suite-models, whose one volume is a folder of the
#   node and is mounted ReadWriteMany, as a network file system would be. It
#   holds the files of a model in the folder support-assistant: they have the
#   names and the form of a checkpoint's and no weights;
# - the class suite-checkpoints, whose one volume is an empty folder of the
#   node that is root's, as a new volume often is. Tenir fetches the files of
#   a model into it. Its volume is of the kind `local`, since Kubernetes gives
#   such a one to the group that a pod names, and a hostPath not.
#
# KIND_REGISTRY_PORT, KIND_EXPERIMENTAL_DOCKER_NETWORK, TENIR_SUITE_WORK and
# TENIR_SUITE_CLUSTER are read as suite/cluster/up.sh reads them.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "${here}/../.." && pwd)"
work="${TENIR_SUITE_WORK:-${root}/suite/.tmp}"
cluster="${TENIR_SUITE_CLUSTER:-tenir-suite}"
network="${KIND_EXPERIMENTAL_DOCKER_NETWORK:-kind}"
registry=kind-registry
[[ "${network}" == kind ]] || registry="${network}-registry"
port="${KIND_REGISTRY_PORT:-5001}"
# The newest Kubernetes that KServe's pack allows (packs/kserve/pack.yaml).
node_image=kindest/node:v1.36.4@sha256:099e049362a1526b2db71494e1947aae99bd16290d7c895f2b7ea312e3cbfaed
registry_image=registry:3@sha256:82f6ff4a7f982960c8aa51617fea3aabc485df6e55cce80d22deb1de36f1bc3c
gpus=4
if [[ -n "${TENIR_SUITE_ISSUER:-}" ]]; then
  echo "The cluster of the scenarios of models keeps Kubernetes' own issuer: unset TENIR_SUITE_ISSUER" >&2
  exit 1
fi
mkdir -p "${work}"
export KUBECONFIG="${work}/kubeconfig"

if docker inspect "${registry}" >/dev/null 2>&1; then
  if ! docker port "${registry}" 5000/tcp 2>/dev/null | grep -q ":${port}\$"; then
    echo "This Docker's ${registry} is not on port ${port}, so it is another cluster's." >&2
    exit 1
  fi
else
  docker run -d --restart=always -p "127.0.0.1:${port}:5000" --name "${registry}" "${registry_image}" >/dev/null
fi

kind version
kind create cluster --name "${cluster}" --wait 3m --config - <<YAML
kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
nodes:
  - role: control-plane
    image: ${node_image}
    labels: { suite.tenir.dev/gpu: simulated }
YAML
kubectl config use-context "kind-${cluster}" >/dev/null
node="${cluster}-control-plane"

# The registry under both its names: localhost, by which this machine pushes,
# and its address on the cluster's network, by which the charter names it.
if [[ "$(docker inspect -f "{{json (index .NetworkSettings.Networks \"${network}\")}}" "${registry}")" == null ]]; then
  docker network connect "${network}" "${registry}"
fi
certs="/etc/containerd/certs.d/localhost:${port}"
docker exec "${node}" mkdir -p "${certs}"
printf '[host."http://%s:5000"]\n' "${registry}" | docker exec -i "${node}" cp /dev/stdin "${certs}/hosts.toml"
"${here}/registry-address.sh" "${cluster}" >/dev/null
"${here}/library-images.sh" "${cluster}"

# Kubernetes' own way to give a node a resource that no device plugin counts.
kubectl patch node "${node}" --subresource=status --type=json -p "[
  {\"op\": \"add\", \"path\": \"/status/capacity/nvidia.com~1gpu\", \"value\": \"${gpus}\"},
  {\"op\": \"add\", \"path\": \"/status/allocatable/nvidia.com~1gpu\", \"value\": \"${gpus}\"}]" >/dev/null
echo "the node counts $(kubectl get node "${node}" -o "jsonpath={.status.allocatable.nvidia\.com/gpu}") GPUs that do not exist"

# The model's files: a configuration, and weights as safetensors that hold no
# tensor, which are the length of their header, 2, and the header.
files=/var/lib/tenir-suite/models
docker exec -i "${node}" bash -euc "
  mkdir -p '${files}/support-assistant'
  cat > '${files}/support-assistant/config.json'
  printf '\\002\\000\\000\\000\\000\\000\\000\\000{}' > '${files}/support-assistant/model.safetensors'
  chmod -R a+rX /var/lib/tenir-suite" <<'JSON'
{ "architectures": ["Qwen3ForCausalLM"], "model_type": "qwen3", "max_position_embeddings": 40960 }
JSON
checkpoints=/var/lib/tenir-suite/checkpoints
docker exec "${node}" install -d -o root -g root -m 0755 "${checkpoints}"
kubectl apply -f - <<YAML
apiVersion: storage.k8s.io/v1
kind: StorageClass
metadata: { name: suite-models }
provisioner: kubernetes.io/no-provisioner
volumeBindingMode: Immediate
---
apiVersion: v1
kind: PersistentVolume
metadata: { name: suite-models }
spec:
  storageClassName: suite-models
  capacity: { storage: 1Gi }
  accessModes: [ReadWriteMany]
  persistentVolumeReclaimPolicy: Retain
  hostPath: { path: ${files}, type: Directory }
---
apiVersion: storage.k8s.io/v1
kind: StorageClass
metadata: { name: suite-checkpoints }
provisioner: kubernetes.io/no-provisioner
volumeBindingMode: Immediate
---
apiVersion: v1
kind: PersistentVolume
metadata: { name: suite-checkpoints }
spec:
  storageClassName: suite-checkpoints
  # What a claim may ask for, not what the folder has: Tenir asks for the
  # room of the largest models that the GPUs could hold.
  capacity: { storage: 200Gi }
  accessModes: [ReadWriteMany]
  persistentVolumeReclaimPolicy: Retain
  local: { path: ${checkpoints} }
  nodeAffinity:
    required:
      nodeSelectorTerms:
        - matchExpressions:
            - { key: kubernetes.io/hostname, operator: In, values: ["${node}"] }
YAML

if [[ ! -f "${work}/git-admin" ]]; then
  ssh-keygen -q -t ed25519 -N '' -C tenir-suite -f "${work}/git-admin"
fi
kubectl create namespace tenir-suite --dry-run=client -o yaml | kubectl apply -f - >/dev/null
kubectl -n tenir-suite create secret generic git-server-admin \
  --from-file=authorized_key="${work}/git-admin.pub" \
  --dry-run=client -o yaml | kubectl apply -f - >/dev/null
kubectl apply -f "${here}/git-server.yaml"
kubectl -n tenir-suite rollout status deployment/git-server --timeout=5m

echo "The cluster for models is up: KUBECONFIG=${KUBECONFIG}, context kind-${cluster}, registry ${registry} on network ${network}"
