#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Stand-ins for the cluster, the registry and the bucket a person brings to
# tenir onboard, made in Docker by the test, never by Tenir:
#
#   tenir-any-test      a kind cluster, as Agent Substrate v1.0.1's
#                       hack/create-kind-cluster.sh makes it: one node,
#                       Kubernetes 1.37, IPv4, on the Docker network tenir-any
#   tenir-any-registry  a registry that anyone may pull from and that takes a
#                       push only with its credentials: nginx in front of
#                       registry:3 (tenir-any-registry-store). It stands in
#                       for a registry with public images, since Agent
#                       Substrate's atelet pulls without credentials. The
#                       registry's path is localhost:<port>/tenir here, and
#                       the node's containerd reaches it by its name on the
#                       network. With TENIR_ANY_REGISTRY_PRIVATE=1, a read
#                       needs the credentials too, as a private registry's
#                       does, such as an Artifact Registry repository, and
#                       the node's kubelet signs in with them through a
#                       credential provider; atelet does not, since the
#                       charter names no provider, so a run with it goes as
#                       far as the step install
#   tenir-any-s3        an S3-compatible store (RustFS) with one bucket,
#                       which the cluster reaches by its name on the network
#
#   suite/onboard/stand-ins.sh up <dir>     makes them, and writes into <dir>
#                                           the kubeconfig, the registry's
#                                           Docker config with its `auths`,
#                                           the bucket's keys file, and
#                                           stand-ins.env with what
#                                           suite/onboard.sh passes on
#   suite/onboard/stand-ins.sh cluster <dir> [--registry <path>
#     --registry-auth <file> [--image-credential-provider-config <path>
#     --image-credential-provider-bin-dir <path>]]
#                                           makes the kind cluster alone, and
#                                           writes its kubeconfig into <dir>
#   suite/onboard/stand-ins.sh down [dir]   removes them: only what is
#                                           named tenir-any-*
#
# With --registry and --registry-auth, the cluster's nodes sign in to that
# registry: a Docker config with `auths`, or a file of one line
# <user>:<token>, becomes a kubelet credential provider on each node, its
# config at the one path and its plugin in the folder at the other, which
# are GKE's when not given. Agent Substrate's atelet takes credentials from
# such a provider alone. Its image holds no shell, and it mounts the folder
# at a path of its own, so the plugin is the node image's own dash, a copy
# that needs nothing but libc, and its arguments read the script beside it.
# This is for the cluster the test makes: Tenir sets up no node.
#
# It needs Docker and kind from v0.33.0 on (KIND names one that is not on
# the PATH), for `up` also kubectl, curl and openssl, and for a credential
# provider python3. It reads no credential store: every
# Docker call runs with an empty DOCKER_CONFIG of its own, and the
# registry's credentials and the bucket's keys are made here, into files of
# mode 600. In the environment, optionally:
#   TENIR_ANY_REGISTRY_PORT   the registry's port on this machine [5021]
#   TENIR_ANY_S3_PORT         the store's port on this machine [9021]
#   TENIR_ANY_REGISTRY_PRIVATE  1 for a registry that anyone may not read
set -euo pipefail

cluster=tenir-any-test
network=tenir-any
registry=tenir-any-registry
store=tenir-any-registry-store
s3=tenir-any-s3
shell_box=tenir-any-shell
bucket=tenir-any-snapshots
region=us-east-1
# A credential provider's name on the nodes, and where GKE's nodes have it.
provider=tenir-any-registry-sign-in
provider_config=/etc/srv/kubernetes/cri_auth_config.yaml
provider_bins=/home/kubernetes/bin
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
usage() {
  echo "usage: suite/onboard/stand-ins.sh up <dir>, suite/onboard/stand-ins.sh cluster <dir> [--registry <path> --registry-auth <file>
[--image-credential-provider-config <path> --image-credential-provider-bin-dir <path>]], or suite/onboard/stand-ins.sh down [dir]" >&2
  exit 2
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
  for name in "${registry}" "${store}" "${s3}" "${shell_box}"; do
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

# Fails unless Docker, a kind that is new enough, and the tools $@ are there,
# and no cluster or network of the stand-ins' names.
check_tools() {
  local tool version major minor
  for tool in docker "${kind}" "$@"; do
    command -v "${tool}" >/dev/null || die "${tool} is needed, and it is not on the PATH"
  done
  docker info >/dev/null 2>&1 || die "Docker does not answer"
  version=$("${kind}" version 2>/dev/null | sed -n 's/^kind v\([0-9]*\)\.\([0-9]*\)\..*/\1 \2/p')
  read -r major minor <<<"${version:-0 0}"
  ((major > 0 || minor >= 33)) ||
    die "kind $("${kind}" version 2>/dev/null | cut -d' ' -f2) writes a config that Kubernetes 1.37 refuses: name kind v0.33.0 or later with KIND"
  ! "${kind}" get clusters 2>/dev/null | grep -qx "${cluster}" ||
    die "a kind cluster ${cluster} is there already: suite/onboard/stand-ins.sh down removes it"
  free_name network "${network}" || die "a Docker network ${network} is there already: suite/onboard/stand-ins.sh down removes it"
}

# kind's config of the cluster. With the folder $1, which node_credentials
# made, its kubelet has the credential provider in it.
kind_config() {
  cat <<'EOF'
# The cluster that Agent Substrate v1.0.1's hack/create-kind-cluster.sh
# makes, with its defaults: one node, IPv4, and no /dev/kvm.
kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
nodes:
- role: control-plane
EOF
  [[ -z ${1:-} ]] || cat <<EOF
  extraMounts:
  - hostPath: "$1/config.yaml"
    containerPath: "${provider_config}"
    readOnly: true
  - hostPath: "$1/bin"
    containerPath: "${provider_bins}"
    readOnly: true
EOF
  cat <<'EOF'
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
  # kind adds these to the kubelet's arguments of its own. A node that
  # joins has a configuration of its own kind.
  local node
  for node in ${1:+InitConfiguration JoinConfiguration}; do
    cat <<EOF
- |
  kind: ${node}
  nodeRegistration:
    kubeletExtraArgs:
    - name: image-credential-provider-config
      value: "${provider_config}"
    - name: image-credential-provider-bin-dir
      value: "${provider_bins}"
EOF
  done
}

# The kubelet credential provider for the registry $2, with the credentials
# in the file $3, in the folder $1 that this makes: config.yaml, and in bin/
# the plugin, its script and the response it prints. Prints no credentials.
node_credentials() {
  local dir=$1 host=${2%%/*}
  [[ ${host} =~ ^[A-Za-z0-9.-]+(:[0-9]+)?$ ]] || die "--registry $2 does not start with a registry's host"
  mkdir -m 700 "${dir}" "${dir}/bin"
  (
    umask 077
    python3 -I - "$2" "$3" "${dir}/bin/response.json" <<'EOF'
import base64, json, sys
registry, auths, to = sys.argv[1:4]
host = registry.split("/")[0]
def fail(text):
    sys.exit("%s: %s" % (auths, text))
try:
    text = open(auths, encoding="utf-8").read().strip()
except (OSError, UnicodeDecodeError):
    fail("does not read")
try:
    config = json.loads(text)
except ValueError:
    config = None
if config is None:
    pair = text
    if "\n" in text:
        fail("is neither a Docker config nor one line <user>:<token>")
else:
    # The entry that names the most of the registry's path.
    best, entry = "", None
    for key, value in ((config.get("auths") or {}) if isinstance(config, dict) else {}).items():
        bare = key.split("://")[-1].rstrip("/")
        for version in ("/v1", "/v2"):
            if bare == host + version:
                bare = host
        if (registry + "/").startswith(bare + "/") and len(bare) > len(best):
            best, entry = bare, value
    if not isinstance(entry, dict):
        fail("has no entry for %s under auths" % host)
    try:
        pair = base64.b64decode(entry["auth"]).decode() if entry.get("auth") else entry["username"] + ":" + entry["password"]
    except (KeyError, TypeError, ValueError):
        fail("has an entry for %s with no username and password" % host)
user, colon, password = pair.partition(":")
if not (user and colon and password):
    fail("has no username and password for %s" % host)
with open(to, "w") as f:
    f.write(json.dumps({"kind": "CredentialProviderResponse", "apiVersion": "credentialprovider.kubelet.k8s.io/v1",
                        "cacheKeyType": "Registry", "auth": {host: {"username": user, "password": password}}}) + "\n")
EOF
  ) || die "the nodes' credentials for ${host}"
  (
    umask 077
    cat >"${dir}/config.yaml" <<EOF
apiVersion: kubelet.config.k8s.io/v1
kind: CredentialProviderConfig
providers:
- name: ${provider}
  apiVersion: credentialprovider.kubelet.k8s.io/v1
  matchImages:
  - "${host}"
  defaultCacheDuration: 1h
  args:
  - "-c"
  - '. "\${0%/*}/${provider}.sh"'
EOF
    # Its own words alone: where atelet runs it there is no cat.
    cat >"${dir}/bin/${provider}.sh" <<'EOF'
# A kubelet credential provider: reads the request, and prints the response
# kept beside it, the same for each image of the registry.
while IFS= read -r line || [ -n "${line}" ]; do :; done
while IFS= read -r line || [ -n "${line}" ]; do
  printf '%s\n' "${line}"
done <"${0%/*}/response.json"
EOF
  )
  docker rm -f "${shell_box}" >/dev/null 2>&1 || true
  docker create --name "${shell_box}" "${node_image}" >/dev/null || die "a container of ${node_image}, for its dash"
  docker cp "${shell_box}:/usr/bin/dash" "${dir}/bin/${provider}" >/dev/null || die "the dash of ${node_image}"
  docker rm -f "${shell_box}" >/dev/null
  chmod 700 "${dir}/bin/${provider}"
}

# The kind cluster, by the config $2, with its kubeconfig in the folder $1.
make_cluster() {
  local node
  say "the kind cluster ${cluster}, on the network ${network}"
  KIND_EXPERIMENTAL_DOCKER_NETWORK=${network} "${kind}" create cluster --name "${cluster}" \
    --image "${node_image}" --config "$2" --kubeconfig "$1/kubeconfig" --wait 4m >&2
  for node in $("${kind}" get nodes --name "${cluster}"); do
    # Proxy ARP for gVisor, as Agent Substrate's script sets it.
    docker exec "${node}" sysctl -q -w net.ipv4.conf.all.proxy_arp=1
    docker exec "${node}" sh -c 'sysctl -q -w net.ipv6.conf.all.proxy_ndp=1 2>/dev/null || true'
  done
}

# The kind cluster alone, in the folder $1, with the options after it.
cluster_up() {
  local dir=$1 path="" auth="" config="" bins="" made="" files
  shift
  while (($# > 0)); do
    (($# >= 2)) && [[ -n $2 ]] || usage
    case "$1" in
    --registry) path=$2 ;;
    --registry-auth) auth=$2 ;;
    --image-credential-provider-config) config=$2 ;;
    --image-credential-provider-bin-dir) bins=$2 ;;
    *) usage ;;
    esac
    shift 2
  done
  [[ -n ${path} || -z ${auth} ]] || die "--registry-auth goes with the --registry it signs in to"
  [[ -n ${auth} || -z ${config}${bins} ]] || die "the nodes' image credential provider needs --registry and --registry-auth"
  [[ -z ${config} && -z ${bins} ]] || [[ -n ${config} && -n ${bins} ]] ||
    die "the nodes' image credential provider: both paths or neither"
  provider_config=${config:-${provider_config}}
  provider_bins=${bins:-${provider_bins}}
  for config in "${provider_config}" "${provider_bins}"; do
    [[ ${config} =~ ^/[A-Za-z0-9._/-]+$ ]] || die "${config} is not an absolute path on a node"
  done
  if [[ -n ${auth} ]]; then check_tools python3; else check_tools; fi
  mkdir -p "${dir}" && chmod 700 "${dir}"
  dir=$(cd "${dir}" && pwd)
  files=${dir}/stand-ins
  rm -rf "${files}" && mkdir "${files}"
  if [[ -n ${auth} ]]; then
    made=${files}/node-credentials
    node_credentials "${made}" "${path}" "${auth}"
    say "each node signs in to ${path%%/*}: ${provider_config}, and ${provider} in ${provider_bins}"
  fi
  kind_config "${made}" >"${files}/kind.yaml"
  docker network create "${network}" >/dev/null
  make_cluster "${dir}" "${files}/kind.yaml"
  printf 'kubeconfig=%s\ncontext=kind-%s\n' "${dir}/kubeconfig" "${cluster}" >"${dir}/stand-ins.env"
  say "the cluster is up: ${dir}/stand-ins.env"
}

# A random secret of 32 hexadecimal characters.
secret() { openssl rand -hex 16; }

up() {
  local dir=$1 node private=${TENIR_ANY_REGISTRY_PRIVATE:-} reads
  [[ -z ${private} || ${private} == 1 ]] || die "TENIR_ANY_REGISTRY_PRIVATE is 1 or empty, not ${private}"
  mkdir -p "${dir}" && chmod 700 "${dir}"
  dir=$(cd "${dir}" && pwd)
  if [[ -n ${private} ]]; then check_tools kubectl curl openssl python3; else check_tools kubectl curl openssl; fi
  for name in "${registry}" "${store}" "${s3}"; do
    free_name container "${name}" || die "a container ${name} is there already: suite/onboard/stand-ins.sh down removes it"
  done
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
  # In a private registry every call needs them.
  if [[ -n ${private} ]]; then
    reads="auth_basic \"${registry}\";
    auth_basic_user_file /etc/nginx/htpasswd;"
  else
    reads="limit_except GET HEAD {
      auth_basic \"${registry}\";
      auth_basic_user_file /etc/nginx/htpasswd;
    }"
  fi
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
    ${reads}
    proxy_pass http://${store}:5000;
  }
}
EOF
  if [[ -n ${private} ]]; then
    rm -rf "${files}/node-credentials"
    node_credentials "${files}/node-credentials" "localhost:${registry_port}/tenir" "${dir}/registry-auth.json"
    say "each node's kubelet signs in to localhost:${registry_port}: ${provider_config}, and ${provider} in ${provider_bins}"
    kind_config "${files}/node-credentials" >"${files}/kind.yaml"
  else
    kind_config >"${files}/kind.yaml"
  fi

  say "the Docker network ${network}"
  docker network create "${network}" >/dev/null
  say "the registry ${registry} on localhost:${registry_port}, with credentials to push${private:+ and to read}"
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

  make_cluster "${dir}" "${files}/kind.yaml"
  for node in $("${kind}" get nodes --name "${cluster}"); do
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
cluster:1) usage ;;
cluster:*) shift && cluster_up "$@" ;;
down:1) down ;;
down:2) down "$2" ;;
*) usage ;;
esac
