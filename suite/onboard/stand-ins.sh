#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Stand-ins for the cluster, the registry and the bucket a person brings to
# tenir onboard, made in Docker by the test, never by Tenir:
#
#   tenir-any-test      a kind cluster, as Agent Substrate v1.0.0's
#                       hack/create-kind-cluster.sh makes it: one node,
#                       Kubernetes 1.37, IPv4, on the Docker network tenir-any
#   tenir-any-registry  a registry that anyone may pull from and that takes a
#                       push only with its credentials: nginx in front of
#                       registry:3 (tenir-any-registry-store). It stands in
#                       for a registry with public images, since Agent
#                       Substrate's atelet pulls without credentials. The
#                       registry's path is localhost:<port>/tenir here, and
#                       the node's containerd reaches it by its name on the
#                       network
#   tenir-any-s3        an S3-compatible store (RustFS) with one bucket,
#                       which the cluster reaches by its name on the network
#
#   suite/onboard/stand-ins.sh up <dir>     makes them, and writes into <dir>
#                                           the kubeconfig, the registry's
#                                           Docker config with its `auths`,
#                                           the bucket's keys file, and
#                                           stand-ins.env with what
#                                           suite/onboard.sh passes on
#   suite/onboard/stand-ins.sh down [dir]   removes them: only what is
#                                           named tenir-any-*
#
# It needs Docker, kind from v0.33.0 on (KIND names one that is not on the
# PATH), kubectl, curl and openssl. It reads no credential store: every
# Docker call runs with an empty DOCKER_CONFIG of its own, and the
# registry's credentials and the bucket's keys are made here, into files of
# mode 600. In the environment, optionally:
#   TENIR_ANY_REGISTRY_PORT   the registry's port on this machine [5021]
#   TENIR_ANY_S3_PORT         the store's port on this machine [9021]
set -euo pipefail

cluster=tenir-any-test
network=tenir-any
registry=tenir-any-registry
store=tenir-any-registry-store
s3=tenir-any-s3
bucket=tenir-any-snapshots
region=us-east-1
registry_port=${TENIR_ANY_REGISTRY_PORT:-5021}
s3_port=${TENIR_ANY_S3_PORT:-9021}
# As kind v0.33.0's release names its node for Kubernetes 1.37, and the
# images the suite pins elsewhere.
node_image=kindest/node:v1.37.0@sha256:a1ed56cfb0e7b93589bdf97c8cd566405a265939e3620fc4f5de89adff580ae5
registry_image=registry:3@sha256:82f6ff4a7f982960c8aa51617fea3aabc485df6e55cce80d22deb1de36f1bc3c
nginx_image=nginx:1.29-alpine@sha256:5616878291a2eed594aee8db4dade5878cf7edcb475e59193904b198d9b830de
s3_image=rustfs/rustfs:1.0.7@sha256:69bd3c4d8d79b74723bfd68c9fbd9085155d4d4b44a5a136d87502f3075cc68c
kind=${KIND:-kind}

say() { printf '[%s] %s\n' "$(date -u +%H:%M:%SZ)" "$*" >&2; }
die() {
  say "FAIL $*"
  exit 1
}

DOCKER_CONFIG=$(mktemp -d)
export DOCKER_CONFIG
unset DOCKER_CONTEXT
trap 'rm -rf "${DOCKER_CONFIG}"' EXIT

down() {
  say "removing the stand-ins named tenir-any-*"
  if "${kind}" get clusters 2>/dev/null | grep -qx "${cluster}"; then
    "${kind}" delete cluster --name "${cluster}" >&2
  fi
  local name
  for name in "${registry}" "${store}" "${s3}"; do
    docker rm -f "${name}" >/dev/null 2>&1 || true
  done
  docker network rm "${network}" >/dev/null 2>&1 || true
  if [[ -n ${1:-} ]]; then
    rm -f "$1/kubeconfig" "$1/registry-auth.json" "$1/snapshot-keys" "$1/stand-ins.env"
    rm -rf "$1/stand-ins"
  fi
}

# Fails unless nothing of the name $2, of the kind $1, is there yet.
free_name() {
  case "$1" in
  container) ! docker container inspect "$2" >/dev/null 2>&1 ;;
  network) ! docker network inspect "$2" >/dev/null 2>&1 ;;
  esac
}

free_port() {
  ! (exec 3<>"/dev/tcp/127.0.0.1/$1") 2>/dev/null
}

# A random secret of 32 hexadecimal characters.
secret() { openssl rand -hex 16; }

up() {
  local dir=$1 version
  mkdir -p "${dir}" && chmod 700 "${dir}"
  dir=$(cd "${dir}" && pwd)
  for tool in docker "${kind}" kubectl curl openssl; do
    command -v "${tool}" >/dev/null || die "${tool} is needed, and it is not on the PATH"
  done
  docker info >/dev/null 2>&1 || die "Docker does not answer"
  version=$("${kind}" version 2>/dev/null | sed -n 's/^kind v\([0-9]*\)\.\([0-9]*\)\..*/\1 \2/p')
  read -r major minor <<<"${version:-0 0}"
  ((major > 0 || minor >= 33)) ||
    die "kind $("${kind}" version 2>/dev/null | cut -d' ' -f2) writes a config that Kubernetes 1.37 refuses: name kind v0.33.0 or later with KIND"
  ! "${kind}" get clusters 2>/dev/null | grep -qx "${cluster}" ||
    die "a kind cluster ${cluster} is there already: suite/onboard/stand-ins.sh down removes it"
  for name in "${registry}" "${store}" "${s3}"; do
    free_name container "${name}" || die "a container ${name} is there already: suite/onboard/stand-ins.sh down removes it"
  done
  free_name network "${network}" || die "a Docker network ${network} is there already: suite/onboard/stand-ins.sh down removes it"
  free_port "${registry_port}" || die "port ${registry_port} is taken: set TENIR_ANY_REGISTRY_PORT"
  free_port "${s3_port}" || die "port ${s3_port} is taken: set TENIR_ANY_S3_PORT"

  local files=${dir}/stand-ins
  mkdir -p "${files}"
  (
    umask 077
    user=tenir-any push=$(secret)
    printf '%s:%s\n' "${user}" "$(printf '%s' "${push}" | openssl passwd -apr1 -stdin)" >"${files}/htpasswd"
    printf '{"auths": {"localhost:%s": {"auth": "%s"}}}\n' "${registry_port}" \
      "$(printf '%s:%s' "${user}" "${push}" | base64 | tr -d '\n')" >"${dir}/registry-auth.json"
    key=$(secret) value=$(secret)
    printf 'AWS_ACCESS_KEY_ID=%s\nAWS_SECRET_ACCESS_KEY=%s\n' "${key}" "${value}" >"${dir}/snapshot-keys"
    printf 'RUSTFS_ACCESS_KEY=%s\nRUSTFS_SECRET_KEY=%s\n' "${key}" "${value}" >"${files}/s3.env"
    printf 'user = "%s:%s"\n' "${key}" "${value}" >"${files}/curl.conf"
  )
  # Pulls of /v2/'s manifests and blobs need no credentials; a write does,
  # and so does /v2/ itself, so that a client with credentials learns from
  # its first call to send them, and one without them goes on unsigned.
  cat >"${files}/nginx.conf" <<EOF
server {
  listen 5000;
  client_max_body_size 0;
  chunked_transfer_encoding on;
  proxy_read_timeout 900;
  proxy_request_buffering off;
  proxy_set_header Host \$http_host;
  proxy_set_header X-Forwarded-Proto http;
  location = /v2/ {
    auth_basic "${registry}";
    auth_basic_user_file /etc/nginx/htpasswd;
    proxy_pass http://${store}:5000;
  }
  location /v2/ {
    limit_except GET HEAD {
      auth_basic "${registry}";
      auth_basic_user_file /etc/nginx/htpasswd;
    }
    proxy_pass http://${store}:5000;
  }
}
EOF
  cat >"${files}/kind.yaml" <<'EOF'
# The cluster that Agent Substrate v1.0.0's hack/create-kind-cluster.sh
# makes, with its defaults: one node, IPv4, and no /dev/kvm.
kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
nodes:
- role: control-plane
featureGates:
  ClusterTrustBundle: true
  ClusterTrustBundleProjection: true
  PodCertificateRequest: true
runtimeConfig:
  "certificates.k8s.io/v1beta1": "true"
networking:
  ipFamily: ipv4
kubeadmConfigPatches:
- |
  kind: KubeletConfiguration
  serializeImagePulls: false
  maxParallelImagePulls: 4
EOF

  say "the Docker network ${network}"
  docker network create "${network}" >/dev/null
  say "the registry ${registry} on localhost:${registry_port}, with credentials to push"
  docker run -d --name "${store}" --network "${network}" --restart unless-stopped "${registry_image}" >/dev/null
  docker create --name "${registry}" --network "${network}" --restart unless-stopped \
    -p "127.0.0.1:${registry_port}:5000" "${nginx_image}" >/dev/null
  docker cp "${files}/nginx.conf" "${registry}:/etc/nginx/conf.d/default.conf" >/dev/null
  docker cp "${files}/htpasswd" "${registry}:/etc/nginx/htpasswd" >/dev/null
  docker start "${registry}" >/dev/null
  # nginx's workers, not root, read the file on each request.
  docker exec "${registry}" sh -c 'chown root:nginx /etc/nginx/htpasswd && chmod 640 /etc/nginx/htpasswd'
  say "the S3 store ${s3} on localhost:${s3_port}, with the bucket ${bucket}"
  docker run -d --name "${s3}" --network "${network}" --restart unless-stopped \
    -p "127.0.0.1:${s3_port}:9000" --env-file "${files}/s3.env" "${s3_image}" >/dev/null
  rm -f "${files}/s3.env"

  say "the kind cluster ${cluster}, on the network ${network}"
  KIND_EXPERIMENTAL_DOCKER_NETWORK=${network} "${kind}" create cluster --name "${cluster}" \
    --image "${node_image}" --config "${files}/kind.yaml" --kubeconfig "${dir}/kubeconfig" --wait 4m >&2
  local node
  for node in $("${kind}" get nodes --name "${cluster}"); do
    # Proxy ARP for gVisor, as Agent Substrate's script sets it.
    docker exec "${node}" sysctl -q -w net.ipv4.conf.all.proxy_arp=1
    docker exec "${node}" sh -c 'sysctl -q -w net.ipv6.conf.all.proxy_ndp=1 2>/dev/null || true'
    # Pulls from localhost:<port> go to the registry by its name.
    docker exec "${node}" mkdir -p "/etc/containerd/certs.d/localhost:${registry_port}"
    printf '[host."http://%s:5000"]\n' "${registry}" |
      docker exec -i "${node}" cp /dev/stdin "/etc/containerd/certs.d/localhost:${registry_port}/hosts.toml"
  done
  kubectl --kubeconfig "${dir}/kubeconfig" apply -f - >/dev/null <<EOF
apiVersion: v1
kind: ConfigMap
metadata:
  name: local-registry-hosting
  namespace: kube-public
data:
  localRegistryHosting.v1: |
    host: "localhost:${registry_port}"
    hostFromClusterNetwork: "${registry}:5000"
EOF

  for _ in $(seq 1 60); do
    curl -fsS -o /dev/null "http://127.0.0.1:${s3_port}/health" 2>/dev/null && break
    curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:${s3_port}/" 2>/dev/null | grep -q '^[1-4]' && break
    sleep 1
  done
  curl -fsS -K "${files}/curl.conf" --aws-sigv4 "aws:amz:${region}:s3" -X PUT \
    "http://127.0.0.1:${s3_port}/${bucket}" -o /dev/null || die "making the bucket ${bucket}"
  rm -f "${files}/curl.conf"
  for _ in $(seq 1 30); do
    [[ "$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:${registry_port}/v2/")" == 401 ]] && break
    sleep 1
  done

  cat >"${dir}/stand-ins.env" <<EOF
kubeconfig=${dir}/kubeconfig
context=kind-${cluster}
registry=localhost:${registry_port}/tenir
registry_auth=${dir}/registry-auth.json
registry_endpoint=http://${registry}:5000
snapshot_endpoint=http://${s3}:9000
snapshot_bucket=${bucket}
snapshot_region=${region}
snapshot_keys=${dir}/snapshot-keys
EOF
  say "the stand-ins are up: ${dir}/stand-ins.env"
}

case "${1:-}:$#" in
up:2) up "$2" ;;
down:1) down ;;
down:2) down "$2" ;;
*)
  echo "usage: suite/onboard/stand-ins.sh up <dir>, or suite/onboard/stand-ins.sh down [dir]" >&2
  exit 2
  ;;
esac
