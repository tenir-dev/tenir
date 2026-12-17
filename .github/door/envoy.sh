#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
#
# Agent Substrate's pinned Envoy, the image of packs/door/pack.yaml, on the
# door's files as Tenir renders them for the packs fixture with two agents
# (teams claims and growth), in a container without a cluster, with
# stand-ins for what the door talks to:
#
# - a session driver for each team (.github/door/standin, `driver`): Envoy's
#   external authorisation, its access log service and gRPC's health
#   protocol on one port, over TLS, answering each check as the request's
#   header `x-test-answer` says. Team claims has four replicas behind its
#   one name, as a headless Service has: two that change places as the
#   leader, one that appears later, and one with a certificate for another
#   name;
# - Agent Substrate's router (`router`), which echoes what reached it;
# - Agent Substrate's issuer of actor tokens (`issuer`);
# - the API server's discovery document and key set (`apiserver`), which the
#   real key relay, `tenir key-relay` as the door renders it, fetches with a
#   test token and serves to Envoy on the loopback address, as in the pod.
#
# The relay is the binary at $TENIR (default: target/debug/tenir), built by
# the job before this script runs.
#
# Last, team growth's stand-in driver gives way to the session driver's real
# server, the binary at $DOOR_DRIVER (default:
# target/debug/examples/door-driver, tenir-sessions' example, built by the
# job too), with the stand-in Agent Substrate and a lease in memory: the
# real Envoy checks its health, asks it and sends it its access log, and the
# cases named `real driver:` say what it answered.
#
# Each stand-in has the name the door's files call it by (the container's
# /etc/hosts, a file of the job's that it changes while Envoy runs), its own
# loopback address, and a certificate of a CA made here, which stands for the
# `servicedns` signer's trust bundle. The tokens are minted here with keys
# made here.
#
# Each request below states the answer it must get, and what must or must not
# reach the router and the drivers. Writes everything it saw to $OUT
# (default: $RUNNER_TEMP/door-envoy), and exits non-zero when Envoy rejects a
# file or anything is other than stated.
set -uo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
snapshot="${root}/crates/tenir-packs/tests/snapshots/packs__the_door_with_two_agents.snap"
out="${OUT:-${RUNNER_TEMP:-/tmp}/door-envoy}"
mkdir -p "${out}"
exec > >(tee "${out}/envoy.log") 2>&1

image=$(awk '/^images:/ { inside = 1; next } inside && /^[^ #]/ { inside = 0 } inside && $1 == "envoy:" { print $2 }' \
  "${root}/packs/door/pack.yaml")
[[ -n "${image}" ]] || { echo "no envoy image in packs/door/pack.yaml"; exit 1; }
echo "image ${image}"

work="$(mktemp -d)"
failed=0
fail() {
  echo "FAILED: $*"
  failed=1
}
pids=()
cleanup() {
  for pid in "${pids[@]}"; do kill "${pid}" 2>/dev/null; done
  docker rm -f door-envoy >/dev/null 2>&1
}
trap cleanup EXIT

# The door's ConfigMap, from the snapshot, one file per key.
awk '$0 == "=== platform/lab/system/door/config.yaml" { on = 1; next } /^=== / { on = 0 } on' \
  "${snapshot}" >"${work}/config.yaml"
cm="${work}/etc-door"
mkdir -p "${cm}/..v1"
mapfile -t names < <(yq 'select(.kind == "ConfigMap") | .data | keys | .[]' "${work}/config.yaml")
[[ ${#names[@]} -gt 0 ]] || { echo "no files in the snapshot's ConfigMap"; exit 1; }
for name in "${names[@]}"; do
  yq "select(.kind == \"ConfigMap\") | .data[\"${name}\"]" "${work}/config.yaml" >"${cm}/..v1/${name}"
  echo "== ${name}"
  cat "${cm}/..v1/${name}"
done
ln -s ..v1 "${cm}/..data"
for name in "${names[@]}"; do ln -s "..data/${name}" "${cm}/${name}"; done
cp -r "${cm}/..v1" "${out}/files"
version=$(tr -d '[:space:]' <"${cm}/routes-version")
echo "the routes' version: ${version}"

# A CA for the `servicedns` and pod identity signers, and the certificates
# it signs: the door's serving and client certificates, each driver's, the
# router's and the issuer's.
pki="${work}/pki"
mkdir -p "${pki}"
openssl ecparam -name prime256v1 -genkey -noout -out "${pki}/ca.key"
openssl req -x509 -new -sha256 -key "${pki}/ca.key" -days 1 -out "${pki}/ca.pem" -subj /CN=door-test-ca \
  -addext basicConstraints=critical,CA:TRUE -addext keyUsage=critical,keyCertSign,cRLSign 2>/dev/null
leaf() {
  local name="$1" san="$2"
  openssl ecparam -name prime256v1 -genkey -noout -out "${pki}/${name}.key"
  openssl req -new -sha256 -key "${pki}/${name}.key" -out "${pki}/${name}.csr" -subj "/CN=${name}" 2>/dev/null
  printf 'subjectAltName=%s\nextendedKeyUsage=serverAuth,clientAuth\n' "${san}" >"${pki}/${name}.ext"
  openssl x509 -req -sha256 -in "${pki}/${name}.csr" -CA "${pki}/ca.pem" -CAkey "${pki}/ca.key" -CAcreateserial \
    -days 1 -extfile "${pki}/${name}.ext" -out "${pki}/${name}.pem" 2>/dev/null
}
leaf serving DNS:agents.tenir-door.svc
leaf client URI:spiffe://cluster.local/ns/tenir-door/sa/door
# The same signer's certificate for another identity: what another
# namespace's pod would hold.
leaf other-identity URI:spiffe://cluster.local/ns/other/sa/door
leaf driver-claims DNS:session-driver.tenir-runs-claims.svc
leaf driver-growth DNS:session-driver.tenir-runs-growth.svc
# A replica that answers at claims' address with a certificate for another
# team's driver.
leaf driver-wrong DNS:session-driver.tenir-runs-growth.svc
leaf router DNS:atenet-router.ate-system.svc
leaf issuer DNS:idp.ate-system.svc
for part in serving client; do
  mkdir -p "${work}/${part}"
  cat "${pki}/${part}.key" "${pki}/${part}.pem" >"${work}/${part}/credential-bundle.pem"
done
mkdir -p "${work}/servicedns-ca" "${work}/admin"
cp "${pki}/ca.pem" "${work}/servicedns-ca/trust-bundle.pem"
chmod -R a+rX "${work}"
chmod 0777 "${work}/admin"

mounts=(-v "${cm}:/etc/door:ro" -v "${work}/serving:/run/door/serving:ro" -v "${work}/client:/run/door/client:ro"
  -v "${work}/servicedns-ca:/run/door/servicedns-ca:ro" -v "${work}/admin:/run/door/admin")
# The names Envoy resolves. Team claims' driver is a headless Service with
# three ready replicas: 127.0.0.2 and 127.0.0.7 change places as the leader,
# and 127.0.0.9 shows a certificate for another name. A fourth, 127.0.0.8,
# is added later. The file is written in place, never replaced, so that the
# container's mount of it sees each change.
cat >"${work}/hosts" <<'HOSTS'
127.0.0.1 localhost
127.0.0.2 session-driver.tenir-runs-claims.svc
127.0.0.7 session-driver.tenir-runs-claims.svc
127.0.0.9 session-driver.tenir-runs-claims.svc
127.0.0.3 session-driver.tenir-runs-growth.svc
127.0.0.4 atenet-router.ate-system.svc
127.0.0.5 idp.ate-system.svc
HOSTS
chmod a+r "${work}/hosts"
hosts=(-v "${work}/hosts:/etc/hosts:ro")

echo "== envoy --version"
docker run --rm --entrypoint /usr/local/bin/envoy "${image}" --version

echo "== validate mode"
if ! docker run --rm "${mounts[@]}" --entrypoint /usr/local/bin/envoy "${image}" \
  --mode validate -c /etc/door/bootstrap.yaml --log-level info; then
  fail "envoy --mode validate refused the bootstrap"
fi

# The keys and tokens: the API server's (the key relay serves its keys) and
# Agent Substrate's issuer's (the stand-in issuer serves its keys).
issuer=$(yq '.resources[] | select(.name == "door") | .filter_chains[0].filters[0].typed_config.http_filters[] |
  select(.name == "envoy.filters.http.jwt_authn") | .typed_config.providers.kubernetes.issuer' "${cm}/lds.yaml")
echo "the API server's issuer: ${issuer}"
for key in pod other actor; do openssl genrsa -out "${work}/${key}-key.pem" 2048 2>/dev/null; done
jwks() {
  python3 - "$1" <<'PY'
import base64, json, subprocess, sys
modulus = subprocess.run(["openssl", "rsa", "-in", sys.argv[1], "-noout", "-modulus"],
                         capture_output=True, text=True, check=True).stdout.strip().split("=", 1)[1]
b64 = lambda b: base64.urlsafe_b64encode(b).rstrip(b"=").decode()
print(json.dumps({"keys": [{"kty": "RSA", "alg": "RS256", "use": "sig", "kid": "door-test",
                            "n": b64(bytes.fromhex(modulus)), "e": "AQAB"}]}))
PY
}
mkdir -p "${work}/apiserver" "${work}/sa"
jwks "${work}/pod-key.pem" >"${work}/apiserver/jwks.json"
jwks "${work}/actor-key.pem" >"${work}/actor-jwks.json"
# A token signed with `key`, for `audience`, from `iss`, naming `sub`, that
# lives $5 seconds (600 by default). A subject `system:serviceaccount:…` is
# bound to a pod, as a projected token is (its `kubernetes.io` claim names
# the namespace, the node, the pod and the account), unless $6 is `unbound`:
# the session driver takes a pod's token only when it is.
token() {
  python3 - "$1" "$2" "$3" "$4" "${5:-600}" "${6:-bound}" <<'PY'
import base64, json, subprocess, sys, time
key, audience, issuer, subject, life, binding = sys.argv[1:7]
b64 = lambda b: base64.urlsafe_b64encode(b).rstrip(b"=").decode()
now = int(time.time())
head = b64(json.dumps({"alg": "RS256", "typ": "JWT", "kid": "door-test"}).encode())
claims = {"iss": issuer, "aud": [audience], "sub": subject, "iat": now, "nbf": now, "exp": now + int(life)}
if subject.startswith("system:serviceaccount:") and binding == "bound":
    namespace, account = subject.split(":")[2:4]
    claims["kubernetes.io"] = {
        "namespace": namespace,
        "node": {"name": "node-1", "uid": "646e7c5e-32d6-4d42-9dbd-e504e6cbe6b1"},
        "pod": {"name": f"{account}-7d9f", "uid": "5e0bd49b-f040-43b0-99b7-22765a53f7f3"},
        "serviceaccount": {"name": account, "uid": "14ee3fa4-a7e2-420f-9f9a-dbc4507c3798"},
    }
body = b64(json.dumps(claims).encode())
signature = subprocess.run(["openssl", "dgst", "-sha256", "-sign", key], input=f"{head}.{body}".encode(),
                           capture_output=True, check=True).stdout
print(f"{head}.{body}.{b64(signature)}")
PY
}
pod=$(token "${work}/pod-key.pem" https://agents.tenir-door.svc "${issuer}" system:serviceaccount:helpdesk:portal)
second=$(token "${work}/pod-key.pem" https://agents.tenir-door.svc "${issuer}" system:serviceaccount:helpdesk:other)
other_audience=$(token "${work}/pod-key.pem" api.ate-system.svc "${issuer}" system:serviceaccount:helpdesk:portal)
other_key=$(token "${work}/other-key.pem" https://agents.tenir-door.svc "${issuer}" system:serviceaccount:helpdesk:portal)
actor=$(token "${work}/actor-key.pem" https://agents.tenir-door.svc https://idp.ate-system.svc \
  actor/growth/release-notes--1a2b3c)

echo "== the stand-ins"
(cd "${root}/.github/door/standin" && go build -o "${work}/standin" .) || { echo "the stand-ins do not build"; exit 1; }
# The router and the issuer listen on 443, as their Services do.
sudo sysctl -q net.ipv4.ip_unprivileged_port_start=0

# The API server's stand-in, at the name the relay's rendered arguments call
# it by, with a certificate of the cluster's own CA (another CA than the
# servicedns one); and the pod's projected token and CA, as the relay reads
# them.
echo "127.0.0.6 kubernetes.default.svc" | sudo tee -a /etc/hosts >/dev/null
openssl ecparam -name prime256v1 -genkey -noout -out "${pki}/cluster-ca.key"
openssl req -x509 -new -sha256 -key "${pki}/cluster-ca.key" -days 1 -out "${work}/sa/ca.crt" -subj /CN=cluster-ca \
  -addext basicConstraints=critical,CA:TRUE -addext keyUsage=critical,keyCertSign,cRLSign 2>/dev/null
openssl ecparam -name prime256v1 -genkey -noout -out "${pki}/apiserver.key"
openssl req -new -sha256 -key "${pki}/apiserver.key" -out "${pki}/apiserver.csr" -subj /CN=kube-apiserver 2>/dev/null
printf 'subjectAltName=DNS:kubernetes.default.svc\nextendedKeyUsage=serverAuth\n' >"${pki}/apiserver.ext"
openssl x509 -req -sha256 -in "${pki}/apiserver.csr" -CA "${work}/sa/ca.crt" -CAkey "${pki}/cluster-ca.key" \
  -CAcreateserial -days 1 -extfile "${pki}/apiserver.ext" -out "${pki}/apiserver.pem" 2>/dev/null
discovery() {
  jq -cn --arg issuer "$1" '{issuer: $issuer, jwks_uri: "https://kubernetes.default.svc/openid/v1/jwks"}' \
    >"${work}/apiserver/discovery.json"
}
discovery "${issuer}"
sa_token="door-projected-token-one"
printf '%s' "${sa_token}" >"${work}/sa/token"
mkdir -p "${out}/apiserver"
touch "${out}/apiserver/apiserver.jsonl"
apiserver() {
  "${work}/standin" apiserver --listen 127.0.0.6:443 --cert "${pki}/apiserver.pem" --key "${pki}/apiserver.key" \
    --jwks "${work}/apiserver/jwks.json" --discovery "${work}/apiserver/discovery.json" --out "${out}/apiserver" \
    >>"${out}/apiserver/standin.log" 2>&1 &
  apiserver_pid=$!
  pids+=("${apiserver_pid}")
}
apiserver

# The key relay, with the arguments the door's Deployment gives it in the
# snapshot, but for --every, 2s rather than 60s so that the job sees its
# fetches, and the token's and CA's files, which the pod mounts where the
# defaults point.
tenir="${TENIR:-${root}/target/debug/tenir}"
[[ -x "${tenir}" ]] || { echo "no tenir binary at ${tenir}"; exit 1; }
awk '$0 == "=== platform/lab/system/door/door.yaml" { on = 1; next } /^=== / { on = 0 } on' \
  "${snapshot}" >"${work}/door.yaml"
# The relay is a sidecar of the pod, among its init containers.
mapfile -t rendered < <(yq 'select(.kind == "Deployment") | (.spec.template.spec.containers + (.spec.template.spec.initContainers // []))[] |
  select(.name == "key-relay") | .args[]' "${work}/door.yaml")
echo "the relay's rendered arguments: ${rendered[*]}"
[[ "${rendered[0]:-}" == key-relay ]] || { echo "no key relay in the snapshot's door"; exit 1; }
relay_args=()
for ((i = 0; i < ${#rendered[@]}; i++)); do
  relay_args+=("${rendered[i]}")
  if [[ "${rendered[i]}" == --every ]]; then
    relay_args+=(2s)
    i=$((i + 1))
  fi
done
[[ " ${relay_args[*]} " == *" --issuer ${issuer} "* ]] ||
  { echo "the relay's --issuer is not the issuer the door's token filter checks, ${issuer}"; exit 1; }
relay_args+=(--token-file "${work}/sa/token" --ca-file "${work}/sa/ca.crt")
echo "== tenir key-relay"
"${tenir}" "${relay_args[@]}" >"${out}/relay.log" 2>&1 &
relay_pid=$!
pids+=("${relay_pid}")
for _ in $(seq 1 30); do
  [[ "$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:9002/k8s/jwks)" == 200 ]] && break
  sleep 1
done
cat "${out}/relay.log"
# The service the door asks each replica about, as the door's files name it.
health_service=$(yq '.resources[] | select(.name == "driver_claims") | .health_checks[0].grpc_health_check.service_name' \
  "${cm}/cds.yaml")
echo "the drivers' health service: ${health_service}"
[[ -n "${health_service}" && "${health_service}" != null ]] || { echo "no health check on driver_claims"; exit 1; }
# One replica of a driver: its directory under ${out}, its address, its
# team, its certificate, and the file that holds its health answer.
declare -A replica_pid
replica() {
  local dir="$1" address="$2" team="$3" cert="$4" answer="$5"
  mkdir -p "${out}/${dir}"
  printf '%s\n' "${answer}" >"${work}/health-${dir}"
  touch "${out}/${dir}/checks.jsonl" "${out}/${dir}/access.jsonl" "${out}/${dir}/health.jsonl"
  "${work}/standin" driver --listen "${address}:9001" --team "${team}" --cert "${pki}/${cert}.pem" \
    --key "${pki}/${cert}.key" --ca "${pki}/ca.pem" --out "${out}/${dir}" \
    --health-service "${health_service}" --health-file "${work}/health-${dir}" \
    >"${out}/${dir}/standin.log" 2>&1 &
  replica_pid[${dir}]=$!
  pids+=($!)
}
# Claims' leader, the replica every case before the leader's own reaches.
replica driver-claims 127.0.0.2 claims driver-claims SERVING
# Claims' standby: it never serves until the leader's cases.
replica driver-claims-b 127.0.0.7 claims driver-claims NOT_SERVING
# A replica that says it serves, with another team's driver's certificate.
replica driver-claims-wrong 127.0.0.9 claims driver-wrong SERVING
# A replica that DNS adds later, and that does not serve.
replica driver-claims-late 127.0.0.8 claims driver-claims NOT_SERVING
replica driver-growth 127.0.0.3 growth driver-growth SERVING
mkdir -p "${out}/router"
start_router() {
  "${work}/standin" router --listen 127.0.0.4:443 --cert "${pki}/router.pem" --key "${pki}/router.key" \
    --ca "${pki}/ca.pem" --out "${out}/router" >>"${out}/router/standin.log" 2>&1 &
  router_pid=$!
  pids+=("${router_pid}")
}
start_router
"${work}/standin" issuer --listen 127.0.0.5:443 --cert "${pki}/issuer.pem" --key "${pki}/issuer.key" \
  --jwks "${work}/actor-jwks.json" >"${out}/issuer.log" 2>&1 &
pids+=($!)
touch "${out}/router/router.jsonl"

echo "== run"
# Envoy runs under the memory limit of the pod's own container, which the
# door's memory monitor reads from the container's cgroup.
limit=$(yq 'select(.kind == "Deployment") | .spec.template.spec.containers[] | select(.name == "envoy") |
  .resources.limits.memory' "${work}/door.yaml")
[[ "${limit}" =~ ^[0-9]+Mi$ ]] || { echo "the envoy container's memory limit is ${limit}, not in Mi"; exit 1; }
echo "the envoy container's memory limit: ${limit}"
# And with the pod's own number of worker threads, whatever the runner's
# cores: each worker has its own connections to the router.
# shellcheck disable=SC2016 # yq's own variables
workers=$(yq 'select(.kind == "Deployment") | .spec.template.spec.containers[] | select(.name == "envoy") |
  .command as $c | ($c | to_entries | .[] | select(.value == "--concurrency") | .key) as $i | $c[$i + 1]' \
  "${work}/door.yaml")
[[ "${workers}" =~ ^[0-9]+$ ]] || { echo "the envoy container's --concurrency is '${workers}', not a number"; exit 1; }
echo "the envoy container's worker threads: ${workers} (the runner has $(nproc) cores)"
# And with the pod's own drain strategy, when it names one: the pod's stop
# (case "the door's stop") drains with it.
# shellcheck disable=SC2016 # yq's own variables
drain_strategy=$(yq 'select(.kind == "Deployment") | .spec.template.spec.containers[] | select(.name == "envoy") |
  .command as $c | ($c | to_entries | .[] | select(.value == "--drain-strategy") | .key) as $i | $c[$i + 1]' \
  "${work}/door.yaml")
drain_args=()
[[ -n "${drain_strategy}" && "${drain_strategy}" != null ]] && drain_args=(--drain-strategy "${drain_strategy}")
echo "the envoy container's drain strategy: ${drain_strategy:-none, so Envoy default}"
docker run -d --name door-envoy --network host --user 65532 --memory "${limit%Mi}m" --memory-swap "${limit%Mi}m" \
  "${hosts[@]}" "${mounts[@]}" \
  --entrypoint /usr/local/bin/envoy "${image}" \
  -c /etc/door/bootstrap.yaml --log-level info --concurrency "${workers}" "${drain_args[@]}" \
  --component-log-level config:debug,jwt:debug,ext_authz:debug,rbac:debug,hc:debug \
  >/dev/null
admin() { sudo curl -s --unix-socket "${work}/admin/admin.sock" "http://localhost$1"; }
# One of Envoy's statistics, by its full name, or nothing.
stat_of() { admin /stats | awk -F': ' -v k="$1" '$1 == k { print $2 }'; }
for _ in $(seq 1 30); do
  [[ "$(admin /ready)" == "LIVE" ]] && break
  sleep 1
done
echo "server: $(admin /ready)"
[[ "$(admin /ready)" == "LIVE" ]] || fail "Envoy is not live"
running=$(admin /server_info | jq -r '.command_line_options.concurrency')
echo "Envoy runs ${running} worker thread(s)"
[[ "${running}" == "${workers}" ]] || fail "Envoy runs ${running} workers, not the pod's ${workers}"

echo "== what Envoy loaded"
admin /stats | grep -E '^(listener_manager\.lds|cluster_manager\.cds|http\.[a-z_]+\.rds\.[a-z_]+)\.update_(success|rejected|failure)' |
  tee "${out}/updates.txt"
# The status listener shares the door's subscription to the routes file: one
# update counter, http.door.rds.door_routes. That it holds them is what its
# answer for the routes' version shows below.
for source in listener_manager.lds cluster_manager.cds http.door.rds.door_routes; do
  success=$(awk -F': ' -v k="${source}.update_success" '$1 == k { print $2 }' "${out}/updates.txt")
  rejected=$(awk -F': ' -v k="${source}.update_rejected" '$1 == k { print $2 }' "${out}/updates.txt")
  [[ "${success:-0}" -ge 1 ]] || fail "${source}: no update accepted"
  [[ "${rejected:-0}" -eq 0 ]] || fail "${source}: ${rejected} update(s) rejected"
done
# Each file's version_info, which the readouts take once Envoy applied the
# whole file.
for readout in listener_manager.lds.version_text cluster_manager.cds.version_text; do
  applied=$(admin /stats | awk -F': ' -v k="${readout}" '$1 == k { gsub(/"/, "", $2); print $2 }')
  echo "${readout}: ${applied}"
  [[ "${applied}" == "${version}" ]] || fail "${readout} is ${applied}, not the files' version ${version}"
done
echo "== listeners"
admin /listeners | tee "${out}/listeners.txt"
for listener in door ready status; do
  grep -q "^${listener}::" "${out}/listeners.txt" || fail "no listener ${listener}"
done
admin /config_dump >"${out}/config_dump.json"
# Wait for the drivers' clusters: their names resolve to the stand-ins, and
# the leader of each team passed its health check.
for _ in $(seq 1 20); do
  healthy=$(admin /clusters | grep -cE '^driver_(claims|growth)::127\.0\.0\.[23]:9001::health_flags::healthy')
  [[ "${healthy}" -eq 2 ]] && break
  sleep 1
done
admin /clusters | grep -E '::(health_flags|cx_active)::' >"${out}/clusters.txt"
cat "${out}/clusters.txt"
# Every ready replica of claims is a host of its cluster, and only the one
# that serves is healthy.
for host in 127.0.0.2 127.0.0.7 127.0.0.9; do
  grep -q "^driver_claims::${host}:9001::health_flags::" "${out}/clusters.txt" ||
    fail "driver_claims holds no host ${host}: the door does not hold every replica of the headless Service"
done
grep -q '^driver_claims::127\.0\.0\.2:9001::health_flags::healthy$' "${out}/clusters.txt" ||
  fail "claims' leader, 127.0.0.2, is not healthy"
for host in 127.0.0.7 127.0.0.9; do
  if grep -q "^driver_claims::${host}:9001::health_flags::healthy$" "${out}/clusters.txt"; then
    fail "claims' replica ${host} is healthy, and it does not serve"
  fi
done

door=https://127.0.0.1:8443
lines() { wc -l <"$1" | tr -d ' '; }
routed() { lines "${out}/router/router.jsonl"; }
logged() { lines "${out}/driver-$1/access.jsonl"; }
# Milliseconds since the epoch, from bash's own clock: the runner's `date`
# gave times out of step with the stand-ins' within each second (run
# 48444103819).
now_ms() { echo $((${EPOCHREALTIME/./} / 1000)); }

echo "== a team's driver that nobody has called yet is checked every second"
# No request has been sent yet: neither team's cluster has had traffic,
# where Envoy would check once a minute unless told otherwise
# (no_traffic_interval).
quiet_start=$(now_ms)
sleep 5
quiet_end=$(now_ms)
for dir in driver-growth driver-claims driver-claims-b; do
  count=$(jq -s --argjson s "${quiet_start}" --argjson e "${quiet_end}" '[.[] | select(.ms >= $s and .ms <= $e)] | length' \
    "${out}/${dir}/health.jsonl")
  echo "no traffic: ${dir} was asked ${count} time(s) whether it leads in $((quiet_end - quiet_start)) ms; its record holds $(lines "${out}/${dir}/checks.jsonl") question(s) and $(lines "${out}/${dir}/access.jsonl") access log line(s)"
  [[ ! -s "${out}/${dir}/checks.jsonl" && ! -s "${out}/${dir}/access.jsonl" ]] ||
    fail "no traffic: ${dir} got a question or a log line before the job sent any request"
  [[ "${count}" -ge 4 ]] || fail "no traffic: ${dir} was asked ${count} time(s) in 5 s, not every second"
done
admin /stats | grep -E '^cluster\.driver_(claims|growth)\.(upstream_cx_total|upstream_rq_total|health_check\.(attempt|success|failure)):'

# One request, the status it must get, and its body in ${work}/body; its
# response headers in ${work}/head, which must hold no header of Envoy's:
# the stand-in router sets x-envoy-upstream-service-time on
# every answer, as Agent Substrate's router does, and each stand-in driver
# sets x-envoy-from-the-driver on every answer, an allow and a refusal alike,
# each with a marker beside it that the door does not remove.
envoy_checked=0
envoy_from_agent=0
envoy_from_driver=0
door_refusal_expected=""
expect() {
  local want="$1" what="$2"
  shift 2
  local got
  got=$(curl -sk -o "${work}/body" -D "${work}/head" -w '%{http_code}' "$@")
  echo "${what}: ${got} $(head -c 300 "${work}/body" | tr '\n' ' ')"
  [[ "${got}" == "${want}" ]] || fail "${what}: wanted ${want}, got ${got}"
  no_envoy_header "${what}"
  # The door's mark of an agent's own answer is on a candidate route alone:
  # what a caller of an agent reads elsewhere is as it was.
  if [[ "$*" != *"/_candidate/"* ]] && grep -qi '^tenir-door-agent:' "${work}/head"; then
    fail "${what}: an answer off a candidate route carried tenir-door-agent: $(got_header tenir-door-agent)"
  fi
}
# The last answer carried no header of Envoy's; count the markers it carried.
no_envoy_header() {
  local found
  found=$(grep -i '^x-envoy-' "${work}/head" | tr -d '\r' | tr '\n' ' ')
  envoy_checked=$((envoy_checked + 1))
  [[ -z "${found}" ]] || fail "$1: the caller got ${found}"
  # The door's refusal for a full budget is the only answer with its
  # header: no driver's answer, the redirect it turns into a 403 among
  # them, and no agent's, even one that sets it. A driver's own retry-after
  # reaches the caller (its "Substrate is busy" sends one), so only the
  # header is the door's. The door's mark of the answers that are not its
  # refusal reaches no caller either.
  found=$(grep -iE '^tenir-door-(refusal|foreign):' "${work}/head" | tr -d '\r' | tr '\n' ' ')
  # The door's own 503 when the driver does not answer carries the header
  # too, with its own value: a case that expects it says so.
  if [[ -n "${door_refusal_expected}" && "${found}" == "tenir-door-refusal: ${door_refusal_expected} " ]]; then
    found=""
  fi
  [[ -z "${found}" ]] || fail "$1: an answer that is no full budget's refusal carried ${found}"
  if grep -qi '^x-test-envoy-sent-by-agent:' "${work}/head"; then envoy_from_agent=$((envoy_from_agent + 1)); fi
  if grep -qi '^x-test-envoy-sent-by-driver:' "${work}/head"; then envoy_from_driver=$((envoy_from_driver + 1)); fi
}
# What the router echoed, by a jq expression, from ${work}/body.
echoed() { jq -c "$1" "${work}/body" 2>/dev/null; }
# A request that must reach no router: the router saw nothing more.
nothing_routed() {
  local before="$1" what="$2"
  [[ "$(routed)" -eq "${before}" ]] || fail "${what}: the request reached the router"
}
# The driver's checks of the request the router echoed last, found by the
# door's own request id, which the driver got too: one line, or none.
checked() {
  local id
  id=$(jq -r '.headers["x-request-id"][0] // empty' "${work}/body" 2>/dev/null)
  [[ -n "${id}" ]] || return 0
  jq -c --arg id "${id}" 'select(.headers["x-request-id"] == $id)' "${out}/driver-$1/checks.jsonl"
}
# A response header of the last request, kept by `expect ... -D`: its
# values on one line, or nothing.
got_header() { grep -i "^$1:" "${work}/head" | cut -d: -f2- | tr -d '\r' | sed 's/^ *//' | tr '\n' ' ' | sed 's/ $//'; }
# The door's own answer when it could not get the driver's, as
# `expect` checks one: 503, tenir-door-refusal: no-driver, retry-after: 2,
# and the fixed sentence with the door's own request id, which the router
# never saw.
no_driver_sentence="this agent's session driver did not answer the door: try again later; this request's id is "
expect_no_driver() {
  local what="$1" id
  shift
  door_refusal_expected=no-driver
  expect 503 "${what}" "$@"
  door_refusal_expected=""
  id=$(sed -n "s/^${no_driver_sentence}\([0-9a-f-]*\)\$/\1/p" "${work}/body")
  echo "${what}: tenir-door-refusal '$(got_header tenir-door-refusal)', retry-after '$(got_header retry-after)'," \
    "content-type '$(got_header content-type)', request id '${id}'"
  [[ "$(got_header tenir-door-refusal)" == no-driver ]] || fail "${what}: no tenir-door-refusal: no-driver"
  [[ "$(got_header retry-after)" == 2 ]] || fail "${what}: retry-after is '$(got_header retry-after)', not 2"
  [[ "$(got_header content-type)" == "text/plain; charset=utf-8" ]] || fail "${what}: content-type '$(got_header content-type)'"
  [[ "$(wc -l <"${work}/body" | tr -d ' ')" == 1 && "${id}" =~ ^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$ ]] ||
    fail "${what}: the body is not the door's sentence with a request id: $(head -c 300 "${work}/body")"
}
# The answer that `what` names carried no set-cookie, and each marker named
# after it arrived: the stand-in that sent the marker sent a set-cookie
# beside it, and the door removed the one and not the other.
no_set_cookie() {
  local what="$1" got marker
  shift
  got=$(got_header set-cookie)
  echo "${what}: set-cookie the caller got: ${got:-none}"
  [[ -z "${got}" ]] || fail "${what}: the caller got ${got}"
  for marker in "$@"; do
    echo "${what}: ${marker} the caller got: $(got_header "${marker}")"
    [[ -n "$(got_header "${marker}")" ]] ||
      fail "${what}: no ${marker}: no set-cookie was sent with this answer, so the case shows nothing"
  done
}
# The request the router echoed has exactly this target, the door's own
# name as its host, the door's view of the caller's address alone, and
# nothing of the caller's steering or credentials for the door; and the
# driver of the route's team was told the route, `mark`, in the check's
# context, which no header carries.
clean() {
  local what="$1" target="$2" mark="$3"
  [[ "$(echoed '.headers["ate-target-actor"]')" == "[\"${target}\"]" ]] ||
    fail "${what}: the router got ate-target-actor $(echoed '.headers["ate-target-actor"]'), not ${target}"
  [[ "$(echoed '.headers.host')" == '["agents.tenir-door.svc"]' ]] ||
    fail "${what}: the router got host $(echoed '.headers.host')"
  local steering
  steering=$(echoed '[.headers | keys[] | select(startswith("x-envoy-")
    or (startswith("ate-") and . != "ate-target-actor") or startswith("tenir-door-")
    or . == "authorization" or . == "proxy-authorization" or . == "forwarded" or . == "x-real-ip"
    or . == "cookie" or . == "x-forwarded-host" or . == "x-forwarded-port")]')
  [[ "${steering}" == "[]" ]] || fail "${what}: the router got ${steering}"
  # One address, the one the door saw the caller connect from: nothing the
  # caller wrote (203.0.113.7, 10.0.0.1) and no list.
  echoed '.headers["x-forwarded-for"]' | jq -e 'length == 1 and (.[0] | test("^[0-9a-f.:]+$"))
    and .[0] != "203.0.113.7" and .[0] != "10.0.0.1"' >/dev/null ||
    fail "${what}: the router got x-forwarded-for $(echoed '.headers["x-forwarded-for"]'), not the door's view alone"
  # The driver's check of this request, by its request id: one, told the
  # route.
  local asked
  asked=$(checked "${target%%/*}" | jq -sc 'map(.context)')
  [[ "${asked}" == "[{\"route\":\"${mark}\"}]" ]] ||
    fail "${what}: the driver's checks of this request were told ${asked}, not one with the route ${mark}"
}
auth=(-H "Authorization: Bearer ${pod}")

echo "== tokens"
expect 401 "an agent's path without a token" "${door}/growth/release-helper/whoami"
expect 401 "a path with no route, without a token (the token comes first)" "${door}/nowhere/"
expect 401 "a token that the API server's keys did not sign" -H "Authorization: Bearer ${other_key}" \
  "${door}/growth/release-helper/whoami"
expect 403 "a token for another audience" -H "Authorization: Bearer ${other_audience}" \
  "${door}/growth/release-helper/whoami"
expect 200 "an actor's token, Agent Substrate's issuer" -H "Authorization: Bearer ${actor}" \
  "${door}/growth/release-helper/whoami"
expect 404 "a path with no route" "${auth[@]}" "${door}/nowhere/"
from_relay=$(admin /stats | awk -F': ' '$1 == "cluster.key_relay.upstream_rq_200" { print $2 }')
echo "Envoy's answers of 200 from the key relay: ${from_relay:-none}"
[[ "${from_relay:-0}" -ge 1 ]] || fail "Envoy never got the API server's keys from the key relay"

echo "== the team check: the driver's answer is held to the route's team"
expect 200 "growth's route, growth's driver names one of growth's actors" "${auth[@]}" -H "x-test-answer: own" \
  "${door}/growth/release-helper/whoami"
clean "growth's own actor" growth/release-helper--s1 growth/release-helper
[[ "$(echoed .path)" == '"/whoami"' ]] || fail "the door did not strip the prefix: $(echoed .path)"
expect 200 "claims' route, claims' driver names one of claims' actors" "${auth[@]}" -H "x-test-answer: own" \
  "${door}/claims/triage-helper/whoami"
clean "claims' own actor" claims/triage-helper--s1 claims/triage-helper
grep -q '"pod_claims"' "${out}/driver-growth/checks.jsonl" ||
  fail "the driver did not get the pod's claims under pod_claims"
grep -q '"actor_claims"' "${out}/driver-growth/checks.jsonl" ||
  fail "the driver did not get the actor's claims under actor_claims"
for answer in other prefix two none empty upper space slash dot; do
  before=$(routed)
  expect 403 "growth's route, growth's driver answers '${answer}'" "${auth[@]}" -H "x-test-answer: ${answer}" \
    "${door}/growth/release-helper/whoami"
  grep -q 'RBAC: access denied' "${work}/body" || fail "${answer}: not refused by the team check"
  nothing_routed "${before}" "${answer}"
done
before=$(routed)
expect 403 "the driver refuses" "${auth[@]}" -H "x-test-answer: deny" "${door}/growth/release-helper/whoami"
grep -q 'denied by the driver' "${work}/body" || fail "deny: not the driver's refusal"
nothing_routed "${before}" "deny"

echo "== a caller cannot steer the door"
steer=(-H "ate-target-actor: claims/triage-helper--x" -H "ate-other: 1" -H "tenir-door-route: claims/triage-helper"
  -H "tenir-door-status: ${version}" -H "x-envoy-original-path: /claims/triage-helper/whoami"
  -H "x-envoy-upstream-rq-timeout-ms: 1" -H "x-envoy-internal: true" -H "x-request-id: chosen-by-the-caller"
  -H "Host: atenet-router.ate-system.svc" -H "X-Forwarded-For: 203.0.113.7, 10.0.0.1"
  -H "Forwarded: for=203.0.113.7" -H "X-Real-IP: 203.0.113.7" -H "X-Forwarded-Host: evil.example"
  -H "X-Forwarded-Port: 1")
expect 200 "a caller's own target, mark, ate-*, x-envoy-*, request id, host and address" "${auth[@]}" "${steer[@]}" \
  -H "x-test-answer: own" "${door}/growth/release-helper/whoami"
clean "the caller's headers" growth/release-helper--s1 growth/release-helper
[[ "$(echoed '.headers["x-request-id"]')" != '["chosen-by-the-caller"]' ]] ||
  fail "the caller's request id reached the router"
[[ "$(echoed '.headers["x-request-id"] | length')" == 1 ]] || fail "the door made no request id"
last_check=$(checked growth)
jq -e '.context.route == "growth/release-helper" and (.headers["tenir-door-route"] == null)
  and (.headers["ate-target-actor"] == null) and (.headers["ate-other"] == null)
  and (.headers["x-envoy-original-path"] == null) and (.headers["x-forwarded-for"] | test("^[0-9a-f.:]+$"))
  and (.headers["x-forwarded-for"] != "203.0.113.7") and (.headers["x-forwarded-host"] == null)
  and (.headers["x-forwarded-port"] == null)' \
  <<<"${last_check}" >/dev/null || fail "the driver saw the caller's headers: ${last_check}"
before=$(routed)
expect 403 "a caller's own target, with a driver that sets none" "${auth[@]}" \
  -H "ate-target-actor: growth/release-helper--s1" -H "x-test-answer: none" "${door}/growth/release-helper/whoami"
nothing_routed "${before}" "the caller's own target"
expect 400 "a header name with an underscore" "${auth[@]}" -H "x_test: 1" "${door}/growth/release-helper/whoami"

echo "== a driver's answer may set ate-target-actor and nothing else"
for answer in extra:x-envoy-original-path extra:tenir-door-route extra:x-other extra::authority extra:host \
  remove:x-test-answer remove:authorization; do
  before=$(routed)
  expect 500 "the driver answers '${answer}'" "${auth[@]}" -H "x-test-answer: ${answer}" \
    "${door}/growth/release-helper/whoami"
  nothing_routed "${before}" "${answer}"
done

echo "== a caller's token goes no further than the door"
# What the door renders for it: one place a token is read, the verified
# token removed, no credential to a driver, none to the router or the agent.
yq -o=json '.' "${cm}/lds.yaml" >"${work}/lds.json"
yq -o=json '.' "${cm}/rds.yaml" >"${work}/rds.json"
for provider in kubernetes actor; do
  jq -e --arg p "${provider}" '.resources[] | select(.name == "door") | .filter_chains[0].filters[0].typed_config.http_filters[]
    | select(.name == "envoy.filters.http.jwt_authn") | .typed_config.providers[$p]
    | .forward == false and .from_headers == [{"name": "Authorization", "value_prefix": "Bearer "}]
      and .from_params == null and .from_cookies == null' "${work}/lds.json" >/dev/null ||
    fail "the ${provider} token provider reads a token elsewhere than Authorization, or passes it on"
done
for team in claims growth; do
  jq -e --arg f "ext_authz_${team}" '.resources[] | select(.name == "door") | .filter_chains[0].filters[0].typed_config.http_filters[]
    | select(.name == $f) | .typed_config.disallowed_headers.patterns
    | map(.exact) == ["authorization", "proxy-authorization", "cookie"]' "${work}/lds.json" >/dev/null ||
    fail "${team}'s driver is not kept from the caller's credentials"
done
jq -e '.resources[0].request_headers_to_remove == ["authorization", "proxy-authorization", "cookie"]' "${work}/rds.json" >/dev/null ||
  fail "the routes do not keep the caller's credentials and cookies from the router"
# And what Envoy does with it.
expect 200 "a valid token" "${auth[@]}" -H "x-test-answer: own" "${door}/growth/release-helper/whoami"
clean "a valid token" growth/release-helper--s1 growth/release-helper
expect 200 "a valid token, and a second in the query" "${auth[@]}" -H "x-test-answer: own" \
  "${door}/growth/release-helper/whoami?x=1&access_token=${second}"
clean "a second token in the query" growth/release-helper--s1 growth/release-helper
[[ "$(echoed .path)" == '"/whoami?x=1"' ]] || fail "the query's token reached the router: $(echoed .path)"
checked growth | jq -e '(.path | contains("access_token") | not)
  and (.query | contains("access_token") | not)' >/dev/null || fail "the query's token reached the driver"
before=$(routed)
expect 401 "a token in the query alone" -H "x-test-answer: own" \
  "${door}/growth/release-helper/whoami?access_token=${pod}"
nothing_routed "${before}" "a token in the query alone"
expect 200 "a valid token, and proxy-authorization" "${auth[@]}" -H "Proxy-Authorization: Bearer ${second}" \
  -H "x-test-answer: own" "${door}/claims/triage-helper/whoami"
clean "proxy-authorization" claims/triage-helper--s1 claims/triage-helper
checked claims | jq -e '.headers.authorization == null
  and .headers["proxy-authorization"] == null' >/dev/null || fail "the driver got the caller's credentials"
expect 200 "an actor's token" -H "Authorization: Bearer ${actor}" -H "x-test-answer: own" \
  "${door}/growth/release-helper/whoami"
clean "an actor's token" growth/release-helper--s1 growth/release-helper
before=$(routed)
expect 401 "a lower-case bearer" -H "Authorization: bearer ${pod}" -H "x-test-answer: own" \
  "${door}/growth/release-helper/whoami"
nothing_routed "${before}" "a lower-case bearer"
# Two Authorization headers: one token is read, or none; either way neither
# reaches a driver or the router.
before=$(routed)
got=$(curl -sk -o "${work}/body" -w '%{http_code}' -H "Authorization: Bearer ${pod}" \
  -H "Authorization: Bearer ${second}" -H "x-test-answer: own" "${door}/growth/release-helper/whoami")
echo "two Authorization headers: ${got} $(head -c 300 "${work}/body" | tr '\n' ' ')"
case "${got}" in
  200)
    clean "two Authorization headers" growth/release-helper--s1 growth/release-helper
    checked growth | jq -e '.headers.authorization == null' >/dev/null ||
      fail "two Authorization headers: the driver got one"
    ;;
  401) nothing_routed "${before}" "two Authorization headers" ;;
  *) fail "two Authorization headers: wanted 200 or 401, got ${got}" ;;
esac

echo "== no cookie passes the door, in either direction"
expect 200 "a valid token, and a cookie" "${auth[@]}" -H "Cookie: notes=for-the-agent" -H "Cookie: more=1" \
  -H "x-test-answer: own" "${door}/growth/release-helper/whoami"
clean "a cookie" growth/release-helper--s1 growth/release-helper
[[ "$(echoed '.headers.cookie')" == null ]] || fail "the caller's cookie reached the agent: $(echoed '.headers.cookie')"
checked growth | jq -e '.headers.cookie == null' >/dev/null || fail "the driver got the caller's cookie"
# An agent's answer, the headers a driver adds on an allowed request, a
# driver's refusal, and the door's own refusals after a driver's answer
# that set one: the caller gets no set-cookie from any of them. Each
# stand-in sends a marker beside each set-cookie, which the door does not
# remove: a marker that arrived shows the answer was sent with a cookie.
cookie=(-H "x-test-set-cookie: 1" -D "${work}/head")
expect 200 "the agent sets a cookie, and the driver adds one to its allow" "${auth[@]}" "${cookie[@]}" \
  -H "x-test-answer: own" "${door}/growth/release-helper/whoami"
[[ "$(echoed '."set-cookie"')" == '"from-the-agent=1"' ]] || fail "the router stand-in set no cookie"
no_set_cookie "the agent's answer and the driver's allow" x-test-cookie-sent-by-agent x-test-cookie-sent-by-driver
expect 200 "the driver adds set-cookie to its answer" "${auth[@]}" -H "x-test-answer: respond:set-cookie" \
  -D "${work}/head" "${door}/growth/release-helper/whoami"
no_set_cookie "the driver's allow, respond:set-cookie" x-test-cookie-sent-by-driver
expect 403 "the driver refuses, and sets a cookie" "${auth[@]}" "${cookie[@]}" -H "x-test-answer: deny" \
  "${door}/growth/release-helper/whoami"
grep -q 'denied by the driver' "${work}/body" || fail "deny with a cookie: not the driver's refusal"
no_set_cookie "the driver's refusal" x-test-cookie-sent-by-driver
expect 403 "the team check refuses an answer that set a cookie" "${auth[@]}" "${cookie[@]}" \
  -H "x-test-answer: other" "${door}/growth/release-helper/whoami"
grep -q 'RBAC: access denied' "${work}/body" || fail "other with a cookie: not refused by the team check"
no_set_cookie "the team check's refusal" x-test-cookie-sent-by-driver
expect 502 "a path under _tenir, the driver allows it and sets a cookie" "${auth[@]}" "${cookie[@]}" \
  -H "x-test-answer: own" -X POST "${door}/growth/release-helper/_tenir/session"
no_set_cookie "the _tenir lock's refusal" x-test-cookie-sent-by-driver
# The door's 500 for a driver's answer that sets another request header is
# sent before the driver's response headers are taken, so no set-cookie case
# can fail there. What it asserts instead: nothing of the driver's answer
# reaches the caller, neither the marker nor a set-cookie.
expect 500 "the door refuses an answer that set another request header, and a cookie" "${auth[@]}" "${cookie[@]}" \
  -H "x-test-answer: extra:x-other" "${door}/growth/release-helper/whoami"
echo "the refusal of a driver's answer: set-cookie '$(got_header set-cookie)'," \
  "x-test-cookie-sent-by-driver '$(got_header x-test-cookie-sent-by-driver)'"
[[ -z "$(got_header set-cookie)" && -z "$(got_header x-test-cookie-sent-by-driver)" ]] ||
  fail "the refusal of a driver's answer carries the driver's response headers"

echo "== a driver's redirect is a refusal, and an agent's is its own"
# The connection manager maps the authorisation filter's refusal (response
# flag UAEX) with a status from 300 to 399 to a 403, and a filter removes its
# location. An agent's redirect comes from upstream, is no local reply, and
# reaches the caller as the agent set it.
before=$(routed)
expect 403 "the driver refuses with a 307 to another host" "${auth[@]}" -H "x-test-answer: redirect" \
  -D "${work}/head" "${door}/growth/release-helper/whoami"
grep -q 'redirected by the driver' "${work}/body" || fail "redirect: not the driver's refusal"
nothing_routed "${before}" "the driver's redirect"
echo "the driver's 307, at the caller: status 403, location '$(got_header location)', mark '$(got_header tenir-door-driver-redirect)'"
[[ -z "$(got_header location)" ]] || fail "the driver's redirect: the caller got location '$(got_header location)'"
[[ -z "$(got_header tenir-door-driver-redirect)" ]] || fail "the driver's redirect: the caller got the door's mark"
expect 403 "the driver refuses with a 403 of its own" "${auth[@]}" -H "x-test-answer: deny" \
  -D "${work}/head" "${door}/growth/release-helper/whoami"
grep -q 'denied by the driver' "${work}/body" || fail "deny: not the driver's refusal"
expect 302 "the agent answers with a redirect to another host" "${auth[@]}" -H "x-test-answer: own" \
  -H "x-test-redirect: 1" -D "${work}/head" "${door}/growth/release-helper/whoami"
clean "the agent's redirect" growth/release-helper--s1 growth/release-helper
echo "the agent's 302: location '$(got_header location)'"
[[ "$(got_header location)" == "https://elsewhere.example/from-the-agent" ]] ||
  fail "the agent's 302: location '$(got_header location)', not the one it set"

echo "== no agent and no driver can forge the door's refusal for a full budget"
# The stand-in agent answers 503 with tenir-door-refusal: team-full and
# retry-after: 1, as the door's refusal does; the stand-in driver adds
# tenir-door-refusal: team-full to its allow and to its refusals. Each sends
# a marker beside the header, which the door does not remove. The caller
# gets the marker and not the header: `expect` fails on the header on any
# answer. The door's own refusal still carries it: the budget's cases below
# count only refusals that do.
forged_sent=0
forged() {
  local what="$1" marker="$2"
  echo "${what}: tenir-door-refusal the caller got '$(got_header tenir-door-refusal)'," \
    "${marker} '$(got_header "${marker}")'"
  [[ -n "$(got_header "${marker}")" ]] || fail "${what}: no ${marker}: the header was not sent, so the case shows nothing"
  forged_sent=$((forged_sent + 1))
}
before=$(routed)
expect 503 "the agent answers with the door's refusal header" "${auth[@]}" -H "x-test-answer: own" \
  -H "x-test-forge-refusal: agent" "${door}/growth/release-helper/whoami"
[[ "$(routed)" -eq "$((before + 1))" ]] || fail "the agent's forged refusal: the request did not reach the router"
forged "the agent's 503" x-test-refusal-sent-by-agent
expect 200 "the driver adds the door's refusal header to its allow" "${auth[@]}" -H "x-test-answer: own" \
  -H "x-test-forge-refusal: driver" "${door}/growth/release-helper/whoami"
forged "the driver's allow" x-test-refusal-sent-by-driver
expect 403 "the driver refuses with the door's refusal header" "${auth[@]}" -H "x-test-answer: deny" \
  -H "x-test-forge-refusal: driver" "${door}/growth/release-helper/whoami"
grep -q 'denied by the driver' "${work}/body" || fail "the driver's forged refusal: not the driver's refusal"
forged "the driver's refusal" x-test-refusal-sent-by-driver
expect 403 "the driver redirects with the door's refusal header" "${auth[@]}" -H "x-test-answer: redirect" \
  -H "x-test-forge-refusal: driver" "${door}/growth/release-helper/whoami"
grep -q 'redirected by the driver' "${work}/body" || fail "the driver's forged redirect: not the driver's refusal"
[[ -z "$(got_header location)" ]] || fail "the driver's forged redirect: the caller got location '$(got_header location)'"
forged "the driver's redirect" x-test-refusal-sent-by-driver
# A driver that allows the request, forges the header and names an actor of
# another team: the team check refuses it, and its 403 is the case the
# door's mark exists for, a local reply of the door's own that the driver's
# headers reach after the mark.
before=$(routed)
expect 403 "the driver allows with the door's refusal header and names claims' actor" "${auth[@]}" \
  -H "x-test-answer: other" -H "x-test-forge-refusal: driver" "${door}/growth/release-helper/whoami"
grep -q 'RBAC: access denied' "${work}/body" || fail "the driver's forged allow for claims: not refused by the team check"
nothing_routed "${before}" "the driver's forged allow for claims"
forged "the team check's refusal of the driver's allow" x-test-refusal-sent-by-driver
echo "forged: ${forged_sent} answers were sent with tenir-door-refusal: team-full, 1 by the agent and" \
  "$((forged_sent - 1)) by the driver; none reached the caller"

echo "== no caller, agent or driver can forge the door's refusal without the driver"
# The same cases with the door's other value, no-driver: the stand-ins set
# tenir-door-refusal: no-driver (x-test-forge-value), the agent with the
# door's retry-after: 2, beside their markers. `expect` fails on the header
# on any answer here, since no case expects the door's own refusal: the
# caller gets the marker and not the header. A caller's request with the
# header reaches neither the driver nor the agent with it.
forged_sent=0
nd=(-H "x-test-forge-value: no-driver")
before=$(routed)
expect 503 "no-driver: the agent answers with the door's refusal header" "${auth[@]}" "${nd[@]}" \
  -H "x-test-answer: own" -H "x-test-forge-refusal: agent" "${door}/growth/release-helper/whoami"
[[ "$(routed)" -eq "$((before + 1))" ]] || fail "no-driver: the agent's forged refusal did not reach the router"
forged "no-driver: the agent's 503" x-test-refusal-sent-by-agent
grep -qF "${no_driver_sentence}" "${work}/body" && fail "no-driver: the agent's 503 carries the door's sentence"
expect 200 "no-driver: the driver adds the door's refusal header to its allow" "${auth[@]}" "${nd[@]}" \
  -H "x-test-answer: own" -H "x-test-forge-refusal: driver" "${door}/growth/release-helper/whoami"
forged "no-driver: the driver's allow" x-test-refusal-sent-by-driver
expect 403 "no-driver: the driver refuses with the door's refusal header" "${auth[@]}" "${nd[@]}" \
  -H "x-test-answer: deny" -H "x-test-forge-refusal: driver" "${door}/growth/release-helper/whoami"
grep -q 'denied by the driver' "${work}/body" || fail "no-driver: the driver's forged refusal: not the driver's refusal"
forged "no-driver: the driver's refusal" x-test-refusal-sent-by-driver
expect 403 "no-driver: the driver redirects with the door's refusal header" "${auth[@]}" "${nd[@]}" \
  -H "x-test-answer: redirect" -H "x-test-forge-refusal: driver" "${door}/growth/release-helper/whoami"
grep -q 'redirected by the driver' "${work}/body" || fail "no-driver: the driver's forged redirect: not the driver's refusal"
forged "no-driver: the driver's redirect" x-test-refusal-sent-by-driver
before=$(routed)
expect 403 "no-driver: the driver allows with the door's refusal header and names claims' actor" "${auth[@]}" \
  "${nd[@]}" -H "x-test-answer: other" -H "x-test-forge-refusal: driver" "${door}/growth/release-helper/whoami"
grep -q 'RBAC: access denied' "${work}/body" || fail "no-driver: the driver's forged allow for claims: not refused by the team check"
nothing_routed "${before}" "no-driver: the driver's forged allow for claims"
forged "no-driver: the team check's refusal of the driver's allow" x-test-refusal-sent-by-driver
expect 200 "no-driver: a caller sends the door's refusal header" "${auth[@]}" -H "tenir-door-refusal: no-driver" \
  -H "x-test-answer: own" "${door}/growth/release-helper/whoami"
clean "no-driver: the caller's header" growth/release-helper--s1 growth/release-helper
[[ "$(echoed '.headers["tenir-door-refusal"]')" == null ]] ||
  fail "no-driver: the caller's tenir-door-refusal reached the router: $(echoed '.headers["tenir-door-refusal"]')"
last_check=$(checked growth)
jq -e '.headers["tenir-door-refusal"] == null' <<<"${last_check}" >/dev/null ||
  fail "no-driver: the driver saw the caller's tenir-door-refusal: ${last_check}"
echo "forged no-driver: ${forged_sent} answers were sent with tenir-door-refusal: no-driver, 1 by the agent and" \
  "$((forged_sent - 1)) by the driver, and 1 request by a caller; none reached the caller or the agent as the door's"

echo "== the candidate route"
expect 200 "a session on a version" "${auth[@]}" -H "x-test-answer: own" \
  "${door}/growth/release-helper/_candidate/v1a2b3c4d/whoami"
clean "the candidate route" growth/release-helper--s1 growth/release-helper/_candidate
[[ "$(echoed .path)" == '"/whoami"' ]] || fail "the candidate route did not strip its prefix: $(echoed .path)"
expect 404 "a candidate path that names no version" "${auth[@]}" \
  "${door}/growth/release-helper/_candidate/V1/whoami"

echo "== the door marks an agent's own answer, on a candidate route alone"
# On a candidate route the door adds tenir-door-agent, with the router's
# time, to an answer that carried the router's
# x-envoy-upstream-service-time, which the router adds to every answer an
# actor sends and to none of its own replies: a trial's Job reads an answer
# as the agent's own by that mark alone. The door drops a mark that the
# agent or a driver set, and on a serving route sets none (`expect` fails
# on one there). `marked what own` wants the door's mark, the stand-in
# router's time (7, or 4 on its own 503s), and `marked what ""` none.
candidate="${door}/growth/release-helper/_candidate/v1a2b3c4d/healthz"
marked() {
  local what="$1" want="$2" got
  got=$(got_header tenir-door-agent)
  echo "${what}: tenir-door-agent '${got}'"
  if [[ "${want}" == own ]]; then
    [[ "${got}" =~ ^[0-9]+$ ]] || fail "${what}: tenir-door-agent is '${got}', not the router's time"
  else
    [[ -z "${got}" ]] || fail "${what}: tenir-door-agent is '${got}', and the answer is not the agent's"
  fi
}
expect 200 "mark: the agent's own 200" "${auth[@]}" -H "x-test-answer: own" "${candidate}"
marked "mark: the agent's own 200" own
expect 503 "mark: the agent's own 503" "${auth[@]}" -H "x-test-answer: own" -H "x-test-router-refuses: agent" \
  "${candidate}"
marked "mark: the agent's own 503" own
expect 503 "mark: the agent's own 503 in the router's words for a dead process" "${auth[@]}" \
  -H "x-test-answer: own" -H "x-test-dead-process: agent" "${candidate}"
marked "mark: the agent's own 503 in the router's words for a dead process" own
for says in resuming no-room; do
  expect 503 "mark: the router's own ${says}" "${auth[@]}" -H "x-test-answer: own" \
    -H "x-test-router-says: ${says}" "${candidate}"
  marked "mark: the router's own ${says}" ""
done
expect 500 "mark: the router's own failed resume" "${auth[@]}" -H "x-test-answer: own" \
  -H "x-test-router-says: failed" "${candidate}"
grep -q '^error resuming actor ' "${work}/body" || fail "mark: the router's failed resume: $(head -c 200 "${work}/body")"
marked "mark: the router's own failed resume" ""
expect 503 "mark: the router's own 503 for a crashed session" "${auth[@]}" -H "x-test-answer: own" \
  -H "x-test-router-refuses: 1" "${candidate}"
marked "mark: the router's own 503 for a crashed session" ""
expect 503 "mark: the router's own 503 for a connection terminated" "${auth[@]}" -H "x-test-answer: own" \
  -H "x-test-dead-process: 1" "${candidate}"
marked "mark: the router's own 503 for a connection terminated" ""
expect 403 "mark: the driver's refusal" "${auth[@]}" -H "x-test-answer: deny" "${candidate}"
marked "mark: the driver's refusal" ""
# The door's own answers on a candidate route carry no mark: `expect` does
# not look for one under _candidate/, so each is looked at here.
expect 401 "mark: the door's 401 for no token" -H "x-test-answer: own" "${candidate}"
marked "mark: the door's 401 for no token" ""
expect 403 "mark: the team check's 403 for another team's actor" "${auth[@]}" -H "x-test-answer: other" \
  "${candidate}"
marked "mark: the team check's 403 for another team's actor" ""
# A driver cannot write the mark, but it can cause it: the door works the
# mark out after a driver's headers are on the answer, so a driver that puts
# the router's x-envoy-upstream-service-time on its refusal, or on the
# router's own reply through its allow, has that answer marked. A team's
# driver already names the actor that answers, so this gives it nothing new,
# and Tenir's driver sets no such header.
expect 403 "mark: the driver's refusal with the router's time on it" "${auth[@]}" -H "x-test-answer: deny" \
  -H "x-test-driver-service-time: 1" "${candidate}"
[[ -n "$(got_header x-test-service-time-sent-by-driver)" ]] ||
  fail "mark: the driver's refusal with the router's time: the driver did not send it"
marked "mark: the driver's refusal with the router's time on it" own
expect 503 "mark: the router's still resuming through a driver's allow with the router's time on it" "${auth[@]}" \
  -H "x-test-answer: own" -H "x-test-router-says: resuming" -H "x-test-driver-service-time: 1" "${candidate}"
[[ -n "$(got_header x-test-service-time-sent-by-driver)" ]] ||
  fail "mark: the driver's allow with the router's time: the driver did not send it"
marked "mark: the router's still resuming through a driver's allow with the router's time on it" own
expect 200 "mark: the agent writes the mark itself, on the candidate route" "${auth[@]}" -H "x-test-answer: own" \
  -H "x-test-forge-mark: 1" "${candidate}"
[[ -n "$(got_header x-test-mark-sent-by-agent)" ]] || fail "mark: the agent's forged mark was not sent"
marked "mark: the agent writes the mark itself, on the candidate route" own
expect 200 "mark: the agent writes the mark itself, on a serving route" "${auth[@]}" -H "x-test-answer: own" \
  -H "x-test-forge-mark: 1" "${door}/growth/release-helper/healthz"
[[ -n "$(got_header x-test-mark-sent-by-agent)" ]] || fail "mark: the agent's forged mark was not sent"
marked "mark: the agent writes the mark itself, on a serving route" ""
expect 200 "mark: the agent's own 200 on a serving route" "${auth[@]}" -H "x-test-answer: own" \
  "${door}/growth/release-helper/healthz"
marked "mark: the agent's own 200 on a serving route" ""
# The door's own reply when it reaches no router: Envoy's words, with no
# mark. The stand-in router stops, and starts again after.
kill "${router_pid}" 2>/dev/null
wait "${router_pid}" 2>/dev/null
expect 503 "mark: the door reaches no router" "${auth[@]}" -H "x-test-answer: own" "${candidate}"
grep -q '^upstream connect error\|^no healthy upstream' "${work}/body" ||
  fail "mark: the door reaches no router: not Envoy's own reply: $(head -c 200 "${work}/body")"
marked "mark: the door reaches no router" ""
start_router
for _ in $(seq 1 50); do
  (exec 3<>/dev/tcp/127.0.0.4/443) 2>/dev/null && break
  sleep 0.1
done
expect 200 "mark: the router is back" "${auth[@]}" -H "x-test-answer: own" "${candidate}"
marked "mark: the router is back" own

echo "== paths under _tenir never reach the agent, whatever the driver answers"
for spelled in "_tenir/session" "_tenir" "%5Ftenir/session" "%5ftenir/session" "_%74enir/session" \
  "_%74%65%6e%69%72/session" "_TENIR/session" "x/%2e%2e/_tenir/session" "x/%2E%2E/_tenir/session" \
  "x/../_tenir/session" "/_tenir/session" "_candidate/v1/_tenir/suspend" "_candidate/v1/%5Ftenir/suspend" \
  "_candidate/v1//_tenir/suspend" "_candidate/v1/x/%2e%2e/_TENIR/suspend"; do
  before=$(routed)
  expect 502 "growth/release-helper/${spelled}, the driver allows it" "${auth[@]}" -H "x-test-answer: own" \
    --path-as-is -X POST "${door}/growth/release-helper/${spelled}"
  nothing_routed "${before}" "${spelled}"
done
expect 200 "_tenirx is the agent's" "${auth[@]}" -H "x-test-answer: own" "${door}/growth/release-helper/_tenirx"
[[ "$(echoed .path)" == '"/_tenirx"' ]] || fail "_tenirx: $(echoed .path)"
expect 400 "an escaped slash" "${auth[@]}" --path-as-is "${door}/growth/release-helper/a%2F_tenir/session"

echo "== the access log goes to the route's team, by the route"
sleep 3
claims=$(logged claims)
growth=$(logged growth)
expect 400 "refused before a route: an escaped slash, with claims' mark and target" "${auth[@]}" \
  -H "tenir-door-route: claims/triage-helper" -H "ate-target-actor: claims/triage-helper--s1" \
  --path-as-is "${door}/claims/triage-helper/a%2Fb"
expect 400 "refused before a route: an underscore, with growth's mark" "${auth[@]}" \
  -H "tenir-door-route: growth/release-helper" -H "x_y: 1" "${door}/growth/release-helper/whoami"
sleep 3
[[ "$(logged claims)" -eq "${claims}" ]] || fail "claims' driver got the log of a request that had no route"
[[ "$(logged growth)" -eq "${growth}" ]] || fail "growth's driver got the log of a request that had no route"
expect 200 "growth's route" "${auth[@]}" -H "x-test-answer: own" "${door}/growth/release-helper/logged"
expect 403 "growth's route, growth's driver names claims' actor" "${auth[@]}" -H "x-test-answer: other" \
  -H "tenir-door-route: claims/triage-helper" "${door}/growth/release-helper/logged-other"
sleep 3
[[ "$(logged claims)" -eq "${claims}" ]] || fail "claims' driver got the log of a request on growth's route"
[[ "$(logged growth)" -eq $((growth + 2)) ]] ||
  fail "growth's driver got $(($(logged growth) - growth)) line(s) for its two requests, not 2"
tail -n 2 "${out}/driver-growth/access.jsonl"
expect 200 "claims' route" "${auth[@]}" -H "x-test-answer: own" "${door}/claims/triage-helper/logged"
sleep 3
[[ "$(logged claims)" -eq $((claims + 1)) ]] || fail "claims' driver did not get its route's log"
[[ "$(logged growth)" -eq $((growth + 2)) ]] || fail "growth's driver got claims' log"

echo "== the status listener, for the keeper"
# The keeper's check `routes`, for this one pod: it passes only when the pod
# answers 200 on /routes/<version>, and its answer on /loaded names the
# version for both readouts, the listeners and the clusters Envoy applied
# whole (crates/tenir-keeper/src/checks/platform.rs, `held`).
readout() { awk -F': ' -v k="$1" '$1 == k { gsub(/"/, "", $2); print $2 }' "$2"; }
routes_check() {
  local want="$1" code loaded lds cds
  code=$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:8090/routes/${want}")
  loaded=$(curl -s -o "${work}/loaded" -w '%{http_code}' http://127.0.0.1:8090/loaded)
  lds=$(readout listener_manager.lds.version_text "${work}/loaded")
  cds=$(readout cluster_manager.cds.version_text "${work}/loaded")
  echo "the routes check, for ${want:0:12}…: /routes answered ${code}; /loaded answered ${loaded}," \
    "the listeners applied whole ${lds:0:12}…, the clusters ${cds:0:12}…"
  [[ "${code}" == 200 && "${loaded}" == 200 && "${lds}" == "${want}" && "${cds}" == "${want}" ]]
}
expect 200 "the listeners, clusters and routes Envoy holds" "http://127.0.0.1:8090/routes/${version}"
expect 200 "a caller's own mark, which the status listener overwrites with its own" -H "tenir-door-status: 0000" \
  "http://127.0.0.1:8090/routes/${version}"
expect 404 "another version" "http://127.0.0.1:8090/routes/0000000000000000"
# The versions of the listeners and clusters Envoy applied whole: the two
# readouts, each this version, and nothing else of Envoy's statistics.
expect 200 "the versions Envoy applied whole" http://127.0.0.1:8090/loaded
cp "${work}/body" "${out}/loaded.txt"
[[ "$(readout listener_manager.lds.version_text "${work}/body")" == "${version}" ]] ||
  fail "/loaded: the listeners applied whole are not ${version}"
[[ "$(readout cluster_manager.cds.version_text "${work}/body")" == "${version}" ]] ||
  fail "/loaded: the clusters applied whole are not ${version}"
[[ "$(grep -c . "${work}/body")" -eq 2 ]] || fail "/loaded answers more than the two readouts"
routes_check "${version}" || fail "the files as rendered: the routes check fails"
# Nothing else of Envoy's admin interface is readable on the status port:
# one exact path, a GET with no query.
# An empty query is no query: Envoy reads `/loaded?` as `/loaded`, and
# answers the same two readouts.
expect 200 "the status port, /loaded? with an empty query" --path-as-is "http://127.0.0.1:8090/loaded?"
[[ "$(grep -c . "${work}/body")" -eq 2 ]] || fail "/loaded? answers more than the two readouts"
for path in /loaded?filter=. "/loaded?x" /loaded/ /Loaded //loaded /loaded%3Ffilter=. /stats "/stats?filter=." \
  /config_dump /clusters /listeners /server_info /ready /admin/config_dump \
  /x/../loaded /loaded/../loaded /routes/../loaded /%2e%2e/loaded /x/%2E%2E/loaded /%6Coaded /loade%64 /%2Floaded \
  /%2fstats /x/../stats /%73tats /stats%3Ffilter=. /x/%2e%2e/config_dump /config%5Fdump /loaded/../stats \
  /quitquitquit /logging /runtime_modify; do
  expect 404 "the status port, ${path}" --path-as-is "http://127.0.0.1:8090${path}"
  grep -q 'version_text\|config_dump\|"@type"' "${work}/body" && fail "${path}: the status port answered Envoy's admin"
done
expect 404 "the status port, a POST to /loaded" -X POST http://127.0.0.1:8090/loaded
expect 404 "the status port, a HEAD of /loaded" -I http://127.0.0.1:8090/loaded
for method in PUT DELETE OPTIONS; do
  expect 404 "the status port, ${method} /loaded" -X "${method}" http://127.0.0.1:8090/loaded
  grep -q 'version_text' "${work}/body" && fail "${method} /loaded: the status port answered Envoy's admin"
done
for path in /quitquitquit /logging /runtime_modify /x/../quitquitquit; do
  expect 404 "the status port, a POST to ${path}" --path-as-is -X POST "http://127.0.0.1:8090${path}"
done
[[ "$(admin /ready)" == "LIVE" ]] || fail "Envoy is no longer live after the status port's refused paths"
expect 404 "/loaded, through the door's own listener" "${auth[@]}" "${door}/loaded"
expect 200 "the API server's keys, through the relay" http://127.0.0.1:8090/keys/pod
expect 200 "Agent Substrate's keys, from its issuer" http://127.0.0.1:8090/keys/actor
before=$(routed)
expect 404 "an agent, through the status listener" -H "x-test-answer: own" \
  http://127.0.0.1:8090/growth/release-helper/whoami
nothing_routed "${before}" "an agent through the status listener"
expect 404 "the status routes, through the door's own listener" "${auth[@]}" -H "tenir-door-status: on" \
  "${door}/routes/${version}"

echo "== readiness and the admin interface"
expect 200 "ready: Envoy serves" http://127.0.0.1:8081/ready
expect 404 "anything else on the readiness listener" http://127.0.0.1:8081/growth/release-helper/whoami
code=$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:9901/ready)
[[ "${code}" == "000" ]] || fail "Envoy's admin answers on the loopback port 9901: ${code}"
echo "no admin on 127.0.0.1:9901 (${code}); admin socket: $(admin /ready)"

echo "== a pod that did not load the door's files answers as stale"
# A new version of the door's files, as the kubelet writes a ConfigMap: a
# directory of its own, then ..data moved onto it in one step. The files
# are the rendered ones with the new version for the old; `file` names the
# one that `change`, a yq expression, makes Envoy refuse, whole or in part.
counters() {
  admin /stats | awk -F': ' '/^(listener_manager\.lds|cluster_manager\.cds|http\.door\.rds\.door_routes)\.update_(success|rejected|failure): / { n += $2 } END { print n + 0 }'
}
# How many updates of a source Envoy refused so far: rejected or failed.
refusals() {
  admin /stats | awk -F': ' -v r="$1.update_rejected" -v f="$1.update_failure" \
    '$1 == r { a = $2 } $1 == f { b = $2 } END { print a + b }'
}
release() {
  local next="$1" file="$2" change="$3" dir="${cm}/..${1:0:12}" before
  before=$(counters)
  mkdir -p "${dir}"
  for name in "${names[@]}"; do sed "s/${version}/${next}/g" "${cm}/..v1/${name}" >"${dir}/${name}"; done
  [[ -z "${file}" ]] || yq -i "${change}" "${dir}/${file}"
  chmod -R a+rX "${dir}"
  ln -sfn "$(basename "${dir}")" "${cm}/..data_tmp" && mv -Tf "${cm}/..data_tmp" "${cm}/..data"
  # Each of the three sources takes the new files or refuses them.
  for _ in $(seq 1 30); do
    [[ "$(counters)" -ge $((before + 3)) ]] && break
    sleep 1
  done
  # A listener that changed is replaced once its routes are in.
  sleep 2
  echo "-- ${next:0:12}…, ${file:-nothing} changed by ${change:-nothing}:"
  admin /stats | grep -E '^(listener_manager\.lds|cluster_manager\.cds|http\.door\.rds\.door_routes)\.update_(success|rejected|failure)' |
    tee -a "${out}/updates-stale.txt"
}
# A file Envoy cannot parse: its first resource's name is a map, which no
# resource reads. (A field Envoy does not know would not do: it takes a
# dynamic file with one, and warns.)
unparsable='.resources[0].name = {"not": "a name"}'
next=$(printf '%s cds' "${version}" | sha256sum | cut -c1-64)
release "${next}" cds.yaml "${unparsable}"
expect 503 "listeners and routes of the new version, its clusters refused" "http://127.0.0.1:8090/routes/${next}"
expect 404 "the version before, whose listeners and routes went" "http://127.0.0.1:8090/routes/${version}"
good=$(printf '%s good' "${version}" | sha256sum | cut -c1-64)
release "${good}" "" ""
expect 200 "every file of a new version loaded" "http://127.0.0.1:8090/routes/${good}"
routes_check "${good}" || fail "every file of ${good:0:12}… loaded: the routes check fails"

echo "== one listener or one cluster that Envoy refuses alone"
# Envoy applies listeners and clusters one at a time: it refuses the one it
# cannot apply and keeps the rest of the file. The routes check must fail
# for the readout alone: /routes/<version> answers 200, /loaded answers 200,
# the other file's readout is the new version, and the refused file's is the
# version before.
refused_alone() {
  local what="$1" want="$2" refused="$3" before="$4" code loaded lds cds
  code=$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:8090/routes/${want}")
  loaded=$(curl -s -o "${work}/loaded" -w '%{http_code}' http://127.0.0.1:8090/loaded)
  lds=$(readout listener_manager.lds.version_text "${work}/loaded")
  cds=$(readout cluster_manager.cds.version_text "${work}/loaded")
  echo "${what}: /routes/${want:0:12}… answered ${code}; /loaded answered ${loaded}; the listeners applied whole" \
    "${lds:0:12}…, the clusters ${cds:0:12}…; the version before ${before:0:12}…"
  [[ "${code}" == 200 ]] || fail "${what}: /routes/${want:0:12}… answered ${code}, not 200"
  [[ "${loaded}" == 200 ]] || fail "${what}: /loaded answered ${loaded}, not 200"
  if [[ "${refused}" == listeners ]]; then
    [[ "${lds}" == "${before}" ]] || fail "${what}: the listeners applied whole are ${lds}, not the version before"
    [[ "${cds}" == "${want}" ]] || fail "${what}: the clusters applied whole are ${cds}, not the new version"
  else
    [[ "${cds}" == "${before}" ]] || fail "${what}: the clusters applied whole are ${cds}, not the version before"
    [[ "${lds}" == "${want}" ]] || fail "${what}: the listeners applied whole are ${lds}, not the new version"
  fi
  if routes_check "${want}"; then
    fail "${what}: the routes check passes for ${want:0:12}…, while the door holds the ${refused} before"
  fi
}
# The door's listener on the readiness listener's port is one Envoy parses
# and cannot apply. The version before is ${good}, applied whole above.
lds_refused=$(refusals listener_manager.lds)
next=$(printf '%s door listener' "${version}" | sha256sum | cut -c1-64)
release "${next}" lds.yaml '(.resources[] | select(.name == "door") | .address.socket_address.port_value) = 8081'
[[ "$(refusals listener_manager.lds)" -gt "${lds_refused}" ]] ||
  fail "the door's listener on port 8081: Envoy did not refuse it"
admin /listeners | grep -E '^door::' | tee -a "${out}/updates-stale.txt"
refused_alone "the door's listener refused alone" "${next}" listeners "${good}"
# One driver's cluster whose trust bundle is a file that is not there: Envoy
# parses it, and cannot build it. The version before is the release just
# above, whose clusters Envoy applied whole.
before_cds="${next}"
cds_refused=$(refusals cluster_manager.cds)
next=$(printf '%s driver cluster' "${version}" | sha256sum | cut -c1-64)
release "${next}" cds.yaml '(.resources[] | select(.name == "driver_claims") | .transport_socket.typed_config.common_tls_context.validation_context.trusted_ca.filename) = "/run/door/servicedns-ca/no-such-file.pem"'
[[ "$(refusals cluster_manager.cds)" -gt "${cds_refused}" ]] ||
  fail "claims' driver's cluster with no trust bundle: Envoy did not refuse it"
refused_alone "claims' driver's cluster refused alone" "${next}" clusters "${before_cds}"

echo "== a whole file that Envoy refuses"
next=$(printf '%s lds' "${version}" | sha256sum | cut -c1-64)
release "${next}" lds.yaml "${unparsable}"
expect 404 "clusters and routes of the new version, its listeners refused" "http://127.0.0.1:8090/routes/${next}"
next=$(printf '%s rds' "${version}" | sha256sum | cut -c1-64)
release "${next}" rds.yaml "${unparsable}"
expect 404 "listeners and clusters of the new version, its routes refused" "http://127.0.0.1:8090/routes/${next}"
# Envoy counts a file it cannot parse as a failed update, and one it parses
# but will not apply as a rejected one: either way, it refused it.
for source in listener_manager.lds cluster_manager.cds http.door.rds.door_routes; do
  refused=$(awk -F': ' -v r="${source}.update_rejected" -v f="${source}.update_failure" \
    '$1 == r { a = $2 } $1 == f { b = $2 } END { print a + b }' "${out}/updates-stale.txt")
  [[ "${refused}" -ge 1 ]] || fail "${source}: Envoy did not refuse the broken file"
done

echo "== no token went past the door"
# Every file each stand-in wrote, named one by one: a file that is not there
# fails the search rather than passing it.
sleep 3
for name in pod second actor other_audience other_key; do
  value="${!name}"
  for file in driver-claims/checks.jsonl driver-claims/access.jsonl driver-growth/checks.jsonl \
    driver-growth/access.jsonl router/router.jsonl; do
    if [[ ! -s "${out}/${file}" ]]; then
      fail "${file} is missing or empty: the search for the token ${name} proves nothing"
      continue
    fi
    grep -qF -e "${value}" -e "${value##*.}" "${out}/${file}"
    case $? in
      0) fail "the token ${name}, or its signature, is in ${file}" ;;
      1) ;;
      *) fail "${file} could not be searched for the token ${name}" ;;
    esac
  done
done
echo "searched ${out} for the five tokens and their signatures"

echo "== the door bounds what one caller and one team can take from the others"
# Every number as the door's files hold it.
bounds="${out}/bounds"
mkdir -p "${bounds}"
yq -o=json '.' "${cm}/cds.yaml" >"${work}/cds.json"
yq -o=json '.' "${cm}/bootstrap.yaml" >"${work}/bootstrap.json"
threshold() {
  jq -r --arg c "router_$1" --arg k "$2" '.resources[] | select(.name == $c) | .circuit_breakers.thresholds[0][$k]' \
    "${work}/cds.json"
}
door_manager() {
  jq -r ".resources[] | select(.name == \"door\") | .filter_chains[0].filters[0].typed_config | $1" "${work}/lds.json"
}
claims_budget=$(threshold claims max_requests)
claims_waiting=$(threshold claims max_pending_requests)
growth_budget=$(threshold growth max_requests)
growth_waiting=$(threshold growth max_pending_requests)
claims_cx=$(threshold claims max_connections)
growth_cx=$(threshold growth max_connections)
router_idle=$(jq -r '.resources[] | select(.name == "router_claims") | .typed_extension_protocol_options[]
  | .common_http_protocol_options.idle_timeout' "${work}/cds.json")
cap_streams=$(door_manager .http2_protocol_options.max_concurrent_streams)
headers_within=$(door_manager .request_headers_timeout)
idle_within=$(door_manager .common_http_protocol_options.idle_timeout)
handshake_within=$(jq -r '.resources[] | select(.name == "door") | .filter_chains[0].transport_socket_connect_timeout' \
  "${work}/lds.json")
cap_connections=$(jq -r '.overload_manager.resource_monitors[]
  | select(.name == "envoy.resource_monitors.global_downstream_max_connections")
  | .typed_config.max_active_downstream_connections' "${work}/bootstrap.json")
echo "rendered: claims' budget ${claims_budget} in flight and ${claims_waiting} waiting, growth's ${growth_budget} and" \
  "${growth_waiting}; connections to the router at most ${claims_cx} and ${growth_cx}, idle for ${router_idle};" \
  "${cap_streams} streams on a connection; headers within ${headers_within}, a handshake within" \
  "${handshake_within}, idle for ${idle_within}; ${cap_connections} connections"
for number in "${claims_budget}" "${claims_waiting}" "${growth_budget}" "${growth_waiting}" "${cap_streams}" \
  "${cap_connections}" "${claims_cx}" "${growth_cx}"; do
  [[ "${number}" =~ ^[0-9]+$ ]] || fail "a bound is not rendered as a number: ${number}"
done
# The connections never bind: each worker may hold a team's requests in
# flight and its requests waiting for a connection, 2 x the budget.
[[ "${claims_cx}" -eq "$((2 * workers * claims_budget))" && "${growth_cx}" -eq "$((2 * workers * growth_budget))" ]] ||
  fail "the connections to the router are not 2 x ${workers} worker(s) x the budget"
[[ "${claims_waiting}" -eq "${claims_budget}" && "${growth_waiting}" -eq "${growth_budget}" ]] ||
  fail "a team's waiting room is not its budget"
for duration in "${headers_within}" "${idle_within}" "${handshake_within}" "${router_idle}"; do
  [[ "${duration}" =~ ^[0-9]+s$ ]] || fail "a time bound is not rendered in whole seconds: ${duration}"
done
ms_of() { echo $((${1%s} * 1000)); }
# Three connections that stall, in the background while the other cases run:
# one that sends half a request's headers, one that finishes its TLS
# handshake and sends nothing, and one that never starts its handshake.
"${work}/standin" hold --addr 127.0.0.1:8443 --tls --ca "${pki}/ca.pem" \
  --send 'GET /growth/release-helper/whoami HTTP/1.1\r\nHost: agents.tenir-door.svc\r\nAuthorization: Bearer ' \
  --limit 60s --out "${bounds}/half-headers.json" 2>"${bounds}/half-headers.log" &
half_pid=$!
"${work}/standin" hold --addr 127.0.0.1:8443 --tls --ca "${pki}/ca.pem" --limit 180s \
  --out "${bounds}/idle.json" 2>"${bounds}/idle.log" &
idle_pid=$!
"${work}/standin" hold --addr 127.0.0.1:8443 --limit 60s --out "${bounds}/no-handshake.json" \
  2>"${bounds}/no-handshake.log" &
bare_pid=$!
pids+=("${half_pid}" "${idle_pid}" "${bare_pid}")
stalled_at=$(now_ms)

echo "-- 1. a team's budget: claims' agent answers slowly and is filled past its budget, and growth's go on"
# More of claims' requests at once than its budget and its waiting room
# together, each on a connection of its own, to an agent that answers after
# four seconds; growth's requests in the same seconds.
flood=$((claims_budget + claims_waiting + 16))
"${work}/standin" load --url "${door}/claims/triage-helper/whoami" --token "${pod}" --ca "${pki}/ca.pem" \
  --count "${flood}" --header "x-test-answer: own" --header "x-test-slow: 4000" \
  --out "${bounds}/claims-flood.json" 2>"${bounds}/claims-flood.log" &
flood_pid=$!
sleep 1.5
"${work}/standin" load --url "${door}/growth/release-helper/whoami" --token "${pod}" --ca "${pki}/ca.pem" \
  --count 20 --header "x-test-answer: own" --out "${bounds}/growth-meanwhile.json" 2>"${bounds}/growth-meanwhile.log"
growth_done=$(now_ms)
wait "${flood_pid}" || fail "budget: the claims client failed: $(cat "${bounds}/claims-flood.log")"
admin /stats | grep -E '^cluster\.router_(claims|growth)\.(upstream_rq_(pending|active)_overflow|upstream_rq_total|upstream_cx_total|circuit_breakers\.default\.)' |
  tee "${bounds}/budget-stats.txt"
summary() {
  jq -c '{answers: length, by_status: (group_by(.status) | map({key: (.[0].status | tostring), value: length}) | from_entries),
    errors: [.[] | select(.error) | .error] | unique, slowest_ms: ([.[].ms] | max),
    with_envoy_headers: [.[] | select(.envoy)] | length}' "$1"
}
echo "budget: claims' ${flood} requests: $(summary "${bounds}/claims-flood.json")"
echo "budget: growth's 20 requests meanwhile: $(summary "${bounds}/growth-meanwhile.json")"
# The door's refusal for a full budget, as a caller sees it: Envoy's 503,
# the door's sentence, its header and retry-after, and no location (the
# driver's redirect mapper, which turns a driver's 3xx into a 403 and marks
# it, did not touch it). An answer of the agent carries none of them.
team_full='select(.status == 503 and (.body | startswith("this team'"'"'s agents hold as many requests"))
  and .refusal == "team-full" and .retry_after == "1" and ((.location // "") == ""))'
plain_answer='select(.status == 200 and ((.refusal // "") == "") and ((.retry_after // "") == ""))'
served=$(jq "[.[] | ${plain_answer}] | length" "${bounds}/claims-flood.json")
full=$(jq "[.[] | ${team_full}] | length" "${bounds}/claims-flood.json")
full_slowest=$(jq '[.[] | select(.status == 503) | .ms] | max // 0' "${bounds}/claims-flood.json")
held_most=$(jq -s '[.[] | select(.team == "claims") | .inflight] | max' "${out}/router/router.jsonl")
echo "budget: claims got ${served} answers and ${full} refusals for a full budget, each refusal within ${full_slowest} ms;" \
  "the router held at most ${held_most} of claims' requests at once (budget ${claims_budget})"
echo "budget: a refusal as the caller got it: $(jq -c "[.[] | select(.status == 503)][0] | {status, body, refusal, retry_after}" \
  "${bounds}/claims-flood.json")"
[[ "$((served + full))" -eq "${flood}" ]] ||
  fail "budget: claims got answers other than 200 and the full budget's 503 with its header and retry-after"
# Up to the budget a request goes to the router; past it, it is refused at
# once and waits for no other to finish: the agent answers after four
# seconds, and every request arrived within the first. Each request is on a
# connection of its own, so on either worker: Envoy counts the budget across
# its workers, and a race between them may let one request for each other
# worker past it (door.rs, WORKERS).
race=$((workers - 1))
echo "budget: ${workers} worker(s), so up to ${race} request(s) past the budget by a race between them"
[[ "${served}" -ge "${claims_budget}" && "${served}" -le "$((claims_budget + race))" && "${full}" -eq "$((flood - served))" ]] ||
  fail "budget: ${served} served and ${full} refused of ${flood}, not ${claims_budget} (up to ${race} more) and the rest"
[[ "${full_slowest}" -le 1000 ]] || fail "budget: a refusal took ${full_slowest} ms, not at once"
[[ "${held_most}" -ge "${claims_budget}" && "${held_most}" -le "$((claims_budget + race))" ]] ||
  fail "budget: the router held ${held_most} of claims' requests at once"
growth_ok=$(jq '[.[] | select(.status == 200 and .ms <= 2000)] | length' "${bounds}/growth-meanwhile.json")
held_until=$(jq '[.[] | select(.status == 200) | .started + .ms] | max' "${bounds}/claims-flood.json")
echo "budget: growth's requests: ${growth_ok} of 20 answered 200 within 2 s, the last at $((growth_done - stalled_at)) ms;" \
  "claims' last answer came $((held_until - growth_done)) ms after it"
[[ "${growth_ok}" -eq 20 ]] || fail "budget: growth's requests were refused or slowed while claims' budget was full"
[[ "${held_until}" -gt "${growth_done}" ]] || fail "budget: claims' budget was no longer full when growth asked"
overflow_growth=$(awk -F': ' '$1 ~ /^cluster\.router_growth\.upstream_rq_(pending|active)_overflow$/ { s += $2 } END { print s + 0 }' \
  "${bounds}/budget-stats.txt")
overflow_claims=$(awk -F': ' '$1 ~ /^cluster\.router_claims\.upstream_rq_(pending|active)_overflow$/ { s += $2 } END { print s + 0 }' \
  "${bounds}/budget-stats.txt")
echo "budget: Envoy counted ${overflow_claims} overflows on router_claims and ${overflow_growth} on router_growth"
[[ "${overflow_claims}" -ge "${full}" ]] || fail "budget: Envoy counted fewer overflows than refusals"
[[ "${overflow_growth}" -eq 0 ]] || fail "budget: growth's budget overflowed"
for file in claims-flood growth-meanwhile; do
  [[ "$(jq '[.[] | select(.envoy)] | length' "${bounds}/${file}.json")" -eq 0 ]] ||
    fail "budget: an answer of ${file} carried a header of Envoy's"
done
# A team's cluster towards the router, as Envoy reads it: its connections
# open, its requests in flight and waiting, and what is left of each bound.
readouts() {
  admin /stats | grep -E "^cluster\.router_$1\.(upstream_cx_active|upstream_cx_total|upstream_cx_overflow|upstream_cx_idle_timeout|upstream_rq_active|upstream_rq_pending_active|circuit_breakers\.default\.remaining_(cx|rq|pending)):"
}
readout() { awk -F': ' -v k="cluster.router_$1.$2" '$1 == k { print $2 }' "$3"; }
# Once a case's requests are answered, the team holds none in flight and
# none waiting, and its whole budget is left. Its connections stay open,
# idle, for the next burst: a request that finds one takes it, and the
# door makes one only for a request that waits. The limit on connections
# never bound (upstream_cx_overflow stays 0): it is what the requests in
# flight and waiting can open on each worker. Envoy counts the limit and
# what is left of it for the cluster, across its workers: the connections
# open and remaining_cx add up to the limit.
drained() {
  local team="$1" budget="$2" limit="$3" name="$4" file="${bounds}/readouts-$5.txt"
  sleep 0.5
  readouts "${team}" >"${file}"
  local cx rq pending left_cx left_rq left_pending overflow
  cx=$(readout "${team}" upstream_cx_active "${file}")
  overflow=$(readout "${team}" upstream_cx_overflow "${file}")
  rq=$(readout "${team}" upstream_rq_active "${file}")
  pending=$(readout "${team}" upstream_rq_pending_active "${file}")
  left_cx=$(readout "${team}" circuit_breakers.default.remaining_cx "${file}")
  left_rq=$(readout "${team}" circuit_breakers.default.remaining_rq "${file}")
  left_pending=$(readout "${team}" circuit_breakers.default.remaining_pending "${file}")
  echo "${name}: router_${team} holds ${cx} connection(s) open, ${rq} request(s) in flight and ${pending} waiting;" \
    "left: remaining_rq ${left_rq} and remaining_pending ${left_pending} of ${budget}, remaining_cx ${left_cx} of ${limit};" \
    "the limit on connections bound ${overflow} time(s)"
  [[ "${rq}" -eq 0 && "${pending}" -eq 0 ]] || fail "${name}: router_${team} still holds requests"
  [[ "${left_rq}" -eq "${budget}" && "${left_pending}" -eq "${budget}" ]] ||
    fail "${name}: router_${team} has less than its budget left"
  [[ "${overflow}" -eq 0 ]] || fail "${name}: router_${team}'s limit on connections bound ${overflow} time(s)"
  [[ "$((cx + left_cx))" -eq "${limit}" ]] ||
    fail "${name}: router_${team}'s ${cx} connection(s) open and remaining_cx ${left_cx} do not add up to its limit ${limit}"
}
drained claims "${claims_budget}" "${claims_cx}" "budget, after the flood" after-flood

echo "-- 1b. a second burst of claims' whole budget, on one HTTP/2 connection, all held by the router at once"
# Right after the first: claims' connections to the router from the flood
# are still open, idle, within ${router_idle}.
made_before=$(readout claims upstream_cx_total "${bounds}/readouts-after-flood.txt")
open_before=$(readout claims upstream_cx_active "${bounds}/readouts-after-flood.txt")
burst_from=$(now_ms)
"${work}/standin" streams --addr 127.0.0.1:8443 --ca "${pki}/ca.pem" --path /claims/triage-helper/whoami \
  --token "${pod}" --streams "${claims_budget}" --header "x-test-answer: own" --header "x-test-slow: 2000" \
  --out "${bounds}/second-burst.json" 2>"${bounds}/second-burst.log" ||
  fail "second burst: the client failed: $(cat "${bounds}/second-burst.log")"
echo "second burst: $(jq -c 'del(.answers)' "${bounds}/second-burst.json")"
ok=$(jq "[.answers[] | ${plain_answer}] | length" "${bounds}/second-burst.json")
refused=$(jq '[.answers[] | select(.status != 200)] | length' "${bounds}/second-burst.json")
held=$(jq -s --argjson from "${burst_from}" '[.[] | select(.team == "claims" and .ms >= $from) | .inflight] | max // 0' \
  "${out}/router/router.jsonl")
drained claims "${claims_budget}" "${claims_cx}" "second burst, after it" after-second-burst
made=$(($(readout claims upstream_cx_total "${bounds}/readouts-after-second-burst.txt") - made_before))
echo "second burst: ${ok} of ${claims_budget} streams answered 200 and ${refused} otherwise; the router held ${held} of" \
  "claims' requests at once; the door made ${made} new connection(s) to the router for it, with ${open_before}" \
  "of the flood's open before it, on both workers"
[[ "${ok}" -eq "${claims_budget}" && "${refused}" -eq 0 ]] ||
  fail "second burst: ${ok} of ${claims_budget} served, ${refused} refused, after the first burst had drained"
[[ "${held}" -eq "${claims_budget}" ]] || fail "second burst: the router held ${held} of claims' requests at once, not ${claims_budget}"
# The burst's one connection is on one worker, whose pool holds the idle
# connections that worker made in the flood, and no other worker's: a stream
# takes one of them, and the door makes a connection only for a stream that
# finds none. With one worker that is none; with more, fewer than the
# budget, since the worker made connections in the flood.
if [[ "${workers}" -eq 1 ]]; then
  [[ "${made}" -eq 0 ]] || fail "second burst: the door made ${made} new connection(s) to the router with one worker"
else
  [[ "${made}" -lt "${claims_budget}" ]] ||
    fail "second burst: the door made ${made} new connection(s) to the router, so no idle one of the flood served"
fi

echo "-- 1c. a driver that forges on the requests it allows, during a flood that fills claims' budget"
# The one limit on the refusal's header (door.rs, REFUSAL_HEADER): on the
# door's refusal of a request that the team's own driver allowed, what the
# driver added to its allow reaches the caller, and no filter of the door's
# drops it. Claims' stand-in driver allows every request of a second flood
# and adds tenir-door-refusal: forged-by-the-driver, tenir-door-from-the-driver:
# 1 and its marker to each. The job records what the door's refusals then
# carry of the door's headers; nothing else of them changes: Envoy's 503,
# the door's sentence, retry-after: 1, no location, no header of Envoy's.
# The agent's answers carry the marker and no header of the door's.
"${work}/standin" load --url "${door}/claims/triage-helper/whoami" --token "${pod}" --ca "${pki}/ca.pem" \
  --count "${flood}" --header "x-test-answer: own" --header "x-test-slow: 4000" \
  --header "x-test-forge-refusal: driver:forged-by-the-driver" \
  --out "${bounds}/forged-flood.json" 2>"${bounds}/forged-flood.log" ||
  fail "forged flood: the claims client failed: $(cat "${bounds}/forged-flood.log")"
echo "forged flood: claims' ${flood} requests: $(summary "${bounds}/forged-flood.json")"
door_refusal='select(.status == 503 and (.body | startswith("this team'"'"'s agents hold as many requests"))
  and .retry_after == "1" and ((.location // "") == "") and ((.envoy // []) | length) == 0)'
agent_forged='select(.status == 200 and ((.retry_after // "") == "") and ((.envoy // []) | length) == 0
  and ((.door // {}) | keys | map(select(startswith("tenir-door-"))) | length) == 0
  and ((.door // {})["x-test-refusal-sent-by-driver"] // [] | length) > 0)'
forged_served=$(jq "[.[] | ${agent_forged}] | length" "${bounds}/forged-flood.json")
forged_full=$(jq "[.[] | ${door_refusal}] | length" "${bounds}/forged-flood.json")
echo "forged flood: ${forged_served} answers of the agent with the driver's marker and no header of the door's," \
  "${forged_full} refusals for a full budget"
echo "forged flood: the door's refusals carried, of the door's headers and the driver's marker:" \
  "$(jq -c "[.[] | ${door_refusal} | (.door // {})] | group_by(.) | map({headers: .[0], refusals: length})" \
    "${bounds}/forged-flood.json")"
[[ "$((forged_served + forged_full))" -eq "${flood}" ]] ||
  fail "forged flood: answers other than the agent's 200 with the marker alone and the door's 503 for a full budget"
[[ "${forged_served}" -ge "${claims_budget}" && "${forged_served}" -le "$((claims_budget + race))" ]] ||
  fail "forged flood: ${forged_served} served of ${flood}, not ${claims_budget} (up to ${race} more)"
[[ "${forged_full}" -ge 1 ]] || fail "forged flood: no refusal for a full budget, so the case shows nothing"
drained claims "${claims_budget}" "${claims_cx}" "forged flood, after it" after-forged-flood

echo "-- 2. a caller's HTTP/2 connection carries at most ${cap_streams} requests at once"
# The door offers no ALPN: a caller speaks HTTP/2 to it by prior knowledge,
# and Envoy's codec tells it by the preface. The client opens every stream at
# once, without waiting for an answer.
codec_stats() {
  admin /stats | grep -E '^(http\.door\.downstream_cx_protocol_error|http\.door\.downstream_cx_http2_total|http2\.[a-z_]+):' |
    grep -vE '^http2\.(dynamic_table|pending_send_bytes|streams_active|deferred_stream_close)'
}
streams_case() {
  local name="$1" count="$2" slow="$3"
  codec_stats >"${bounds}/${name}-codec-before.txt"
  "${work}/standin" streams --addr 127.0.0.1:8443 --ca "${pki}/ca.pem" --path /growth/release-helper/whoami \
    --token "${pod}" --streams "${count}" --header "x-test-answer: own" --header "x-test-slow: ${slow}" \
    --out "${bounds}/${name}.json" 2>"${bounds}/${name}.log" &
  local pid=$!
  sleep 0.5
  expect 200 "${name}: another connection meanwhile" "${auth[@]}" -H "x-test-answer: own" \
    "${door}/claims/triage-helper/whoami"
  wait "${pid}" || fail "${name}: the client failed: $(cat "${bounds}/${name}.log")"
  codec_stats >"${bounds}/${name}-codec-after.txt"
  echo "${name}: $(jq -c 'del(.answers)' "${bounds}/${name}.json")"
  echo "${name}: Envoy's codec readings that moved: $(diff "${bounds}/${name}-codec-before.txt" \
    "${bounds}/${name}-codec-after.txt" | grep '^>' | cut -c3- | tr '\n' ' ')"
}
# The agent answers after two seconds, so that every stream reaches the
# team's pool before the first answer frees a place.
streams_case streams-at-the-cap "${cap_streams}" 2000
advertised=$(jq '.max_concurrent_streams' "${bounds}/streams-at-the-cap.json")
answered=$(jq '[.statuses[]] | add // 0' "${bounds}/streams-at-the-cap.json")
served=$(jq "[.answers[] | ${plain_answer}] | length" "${bounds}/streams-at-the-cap.json")
full=$(jq "[.answers[] | ${team_full}] | length" "${bounds}/streams-at-the-cap.json")
echo "streams: the door advertised ${advertised}, and answered ${answered} of ${cap_streams} streams opened at once" \
  "on one connection ($(jq -c .statuses "${bounds}/streams-at-the-cap.json")): ${served} served, ${full} refused for" \
  "growth's full budget of ${growth_budget}"
[[ "${advertised}" -eq "${cap_streams}" ]] || fail "streams: the door advertised ${advertised}, not ${cap_streams}"
[[ "${answered}" -eq "${cap_streams}" ]] || fail "streams: ${answered} of ${cap_streams} streams at the cap were answered"
# Growth's budget is less than the cap: of one caller's burst on a cold or
# a warm cluster, its budget is served, each stream past it gets the door's
# refusal, and nothing else.
want=$((growth_budget < cap_streams ? growth_budget : cap_streams))
[[ "${served}" -eq "${want}" && "${full}" -eq "$((cap_streams - want))" ]] ||
  fail "streams: ${served} served and ${full} refused for a full budget, not ${want} and $((cap_streams - want))"
drained growth "${growth_budget}" "${growth_cx}" "streams, after the cap" after-streams
[[ "$(jq '.with_envoy_headers' "${bounds}/streams-at-the-cap.json")" -eq 0 ]] ||
  fail "streams: an answer carried a header of Envoy's"
opened=$((cap_streams + 20))
streams_case streams-past-the-cap "${opened}" 3000
answered=$(jq '[.statuses[]] | add // 0' "${bounds}/streams-past-the-cap.json")
reset=$(jq '[.resets[]] | add // 0' "${bounds}/streams-past-the-cap.json")
ended=$(jq -r '.read_error' "${bounds}/streams-past-the-cap.json")
protocol_errors=$(($(awk -F': ' '$1 == "http.door.downstream_cx_protocol_error" { print $2 }' "${bounds}/streams-past-the-cap-codec-after.txt") - $(awk -F': ' '$1 == "http.door.downstream_cx_protocol_error" { print $2 }' "${bounds}/streams-past-the-cap-codec-before.txt")))
echo "streams: of ${opened} streams opened at once, ${answered} were answered and ${reset} reset" \
  "($(jq -c .resets "${bounds}/streams-past-the-cap.json")); the connection ended '${ended}'," \
  "GOAWAY '$(jq -r .goaway "${bounds}/streams-past-the-cap.json")'; Envoy counted ${protocol_errors} protocol error(s)"
[[ "${answered}" -le "${cap_streams}" ]] || fail "streams: ${answered} streams answered on one connection, past the cap"
# RFC 9113, 5.1.2, allows a stream error for each stream past the cap; Envoy
# 1.39.5 ends the whole connection instead.
[[ "${reset}" -ge "$((opened - cap_streams))" || ("${ended}" != "" && "${protocol_errors}" -ge 1) ]] ||
  fail "streams: the door neither reset the streams past its cap nor ended the connection"

echo "-- the door closes a team's idle connections to the router after ${router_idle}"
# Since the second burst, claims was asked once on another connection in
# each streams case, which ended seconds ago.
closed_idle=""
idle_from=$(now_ms)
for _ in $(seq 1 $((${router_idle%s} * 2 + 10))); do
  readouts claims >"${bounds}/readouts-idle.txt"
  if [[ "$(readout claims upstream_cx_active "${bounds}/readouts-idle.txt")" -eq 0 ]]; then
    closed_idle="all closed $(($(now_ms) - idle_from)) ms after this check began"
    break
  fi
  sleep 0.5
done
echo "idle: router_claims holds $(readout claims upstream_cx_active "${bounds}/readouts-idle.txt") connection(s);" \
  "$(readout claims upstream_cx_idle_timeout "${bounds}/readouts-idle.txt") closed for their idle time; ${closed_idle:-not closed}"
[[ -n "${closed_idle}" && "$(readout claims upstream_cx_idle_timeout "${bounds}/readouts-idle.txt")" -ge 1 ]] ||
  fail "idle: claims' connections to the router were not closed for their idle time"

echo "-- 4. the door takes at most ${cap_connections} connections, and its readiness and status go on answering"
memory() { admin /memory | jq -c '{allocated: (.allocated | tonumber), heap_size: (.heap_size | tonumber)}'; }
cgroup() { docker stats --no-stream --format '{{.MemUsage}}' door-envoy; }
overload() { admin /stats | grep -E '^overload\.'; }
before_memory=$(memory)
echo "connections: before, Envoy's memory ${before_memory}, the container's $(cgroup)"
overload | tee "${bounds}/overload-before.txt"
rm -f "${work}/release"
asked=$((cap_connections + 100))
"${work}/standin" conns --addr 127.0.0.1:8443 --ca "${pki}/ca.pem" --count "${asked}" \
  --path /growth/release-helper/whoami --token "${pod}" --status-url http://127.0.0.1:8090/loaded \
  --ready-url http://127.0.0.1:8081/ready --out "${bounds}/connections.json" --release "${work}/release" --hold 40s \
  2>"${bounds}/connections.log" &
conns_pid=$!
for _ in $(seq 1 120); do
  [[ -s "${bounds}/connections.json" ]] && break
  sleep 0.5
done
held_memory=$(memory)
echo "connections: while held, Envoy's memory ${held_memory}, the container's $(cgroup)"
overload | tee "${bounds}/overload-held.txt"
admin /stats | grep -E '^listener\.0\.0\.0\.0_(8443|8090|8081)\.downstream_(cx_active|cx_total|global_cx_overflow|cx_overload_reject)' |
  tee "${bounds}/listeners-held.txt"
# The cases above left Envoy on a later version of the files than
# ${version}: the status listener's /loaded answers whatever it holds.
expect 200 "connections: the keeper's check of what Envoy loaded, at the cap" http://127.0.0.1:8090/loaded
expect 200 "connections: the kubelet's probe, at the cap" http://127.0.0.1:8081/ready
touch "${work}/release"
wait "${conns_pid}" || fail "connections: the client failed: $(cat "${bounds}/connections.log")"
echo "connections: $(jq -c . "${bounds}/connections.json")"
echo "connections: at release, $(jq -c . "${bounds}/connections-at-release.json")"
held=$(jq '.held' "${bounds}/connections.json")
pressure=$(awk -F': ' '$1 == "overload.envoy.resource_monitors.cgroup_memory.pressure" { print $2 }' "${bounds}/overload-held.txt")
failed_reads=$(awk -F': ' '$1 == "overload.envoy.resource_monitors.cgroup_memory.failed_updates" { print $2 }' \
  "${bounds}/overload-held.txt")
overflowed=$(awk -F': ' '$1 == "listener.0.0.0.0_8443.downstream_global_cx_overflow" { print $2 }' "${bounds}/listeners-held.txt")
each=$((($(jq '.allocated' <<<"${held_memory}") - $(jq '.allocated' <<<"${before_memory}")) / (held > 0 ? held : 1)))
echo "connections: the door held ${held} of ${asked} and refused ${overflowed:-none} at its cap of ${cap_connections};" \
  "Envoy's heap grew by about ${each} bytes a connection; the memory monitor read ${pressure:-nothing} % of the limit" \
  "(failed reads: ${failed_reads:-none})"
[[ "${held}" -le "${cap_connections}" ]] || fail "connections: the door held ${held}, past its cap"
# The stalled connections above, if still open, count too.
[[ "${held}" -ge "$((cap_connections - 8))" ]] || fail "connections: the door held ${held}, well short of its cap"
still=$(jq '.held' "${bounds}/connections-at-release.json")
[[ "${still}" -ge "$((cap_connections - 8))" ]] || fail "connections: the door held ${still} at release, well short of its cap"
[[ "${overflowed:-0}" -ge "$((asked - cap_connections))" ]] || fail "connections: Envoy refused ${overflowed:-0} at its cap"
[[ "$(jq -r '.held_request' "${bounds}/connections.json")" == "answered 200" ]] ||
  fail "connections: a request on a connection the door held got $(jq '.held_request' "${bounds}/connections.json")"
jq -e '.new_connection | test("^(refused|closed)")' "${bounds}/connections.json" >/dev/null ||
  fail "connections: a new connection at the cap was $(jq '.new_connection' "${bounds}/connections.json")"
[[ "$(jq '.status' "${bounds}/connections.json")" == 200 ]] || fail "connections: the status listener did not answer at the cap"
[[ "$(jq '.ready' "${bounds}/connections.json")" == 200 ]] || fail "connections: the readiness listener did not answer at the cap"
[[ "${failed_reads:-1}" -eq 0 && "${pressure:-0}" -gt 0 ]] ||
  fail "connections: the memory monitor read nothing of the container's memory"
[[ "${pressure:-100}" -lt 95 ]] || fail "connections: at the cap the door was at ${pressure} % of its memory limit, where it sheds"
sleep 1
expect 200 "connections: a new connection once the others closed" "${auth[@]}" -H "x-test-answer: own" \
  "${door}/growth/release-helper/whoami"

echo "-- 3. a request's headers arrive in time, a handshake ends, and an idle connection ends"
wait "${half_pid}" "${idle_pid}" "${bare_pid}"
for name in half-headers no-handshake idle; do
  echo "${name}: $(jq -c . "${bounds}/${name}.json" 2>/dev/null || cat "${bounds}/${name}.log")"
done
# A stalled connection ends at its bound. When the door answers first (the
# half-headers' 408), the answer comes at the bound and the connection ends
# up to one second later: Envoy waits that long for the caller to close
# after an answer that closes the connection (the connection manager's
# delayed_close_timeout, 1000 ms by default in 1.39.5), and this client
# does not close. The margin is for the runner's scheduling.
within() {
  local name="$1" bound="$2" closed by answered
  closed=$(jq '.closed_after_ms' "${bounds}/${name}.json")
  by=$(jq '.closed_by_the_door' "${bounds}/${name}.json")
  answered=$(jq '.answered_after_ms // empty' "${bounds}/${name}.json")
  echo "${name}: closed by the door ${by}, ${closed} ms after it stalled (bound ${bound} ms)" \
    "${answered:+, answered ${answered} ms after it stalled}"
  [[ "${by}" == true ]] || fail "${name}: the door did not close the connection"
  local at="${answered:-${closed}}" delayed=0
  [[ -n "${answered}" ]] && delayed=1000
  [[ "${at}" -ge "$((bound - 500))" && "${at}" -le "$((bound + 1000))" ]] ||
    fail "${name}: ended ${at} ms after it stalled, not at the bound of ${bound} ms"
  [[ "${closed}" -ge "${at}" && "${closed}" -le "$((at + delayed + 500))" ]] ||
    fail "${name}: closed ${closed} ms after it stalled, ${at} ms after its answer"
}
within half-headers "$(ms_of "${headers_within}")"
within no-handshake "$(ms_of "${handshake_within}")"
within idle "$(ms_of "${idle_within}")"
if jq -r '.received' "${bounds}/half-headers.json" | grep -qi '^x-envoy-'; then
  fail "half-headers: the door's answer carried a header of Envoy's"
fi
echo "half-headers: the door answered $(jq -r '.received' "${bounds}/half-headers.json" | head -n 1)"

echo "-- 5. no answer carries a header of Envoy's"
echo "${envoy_checked} answers checked so far: ${envoy_from_agent} carried the agent's marker and" \
  "${envoy_from_driver} the driver's, so each was sent with a header of Envoy's; none reached the caller"
[[ "${envoy_from_agent}" -ge 1 && "${envoy_from_driver}" -ge 1 ]] ||
  fail "no answer was sent with a header of Envoy's: the case shows nothing"

echo "== the door finds the leader among a team's driver replicas"
# Claims' driver has replicas at 127.0.0.2 (driver-claims) and 127.0.0.7
# (driver-claims-b), which change places as the leader; one at 127.0.0.9
# with another team's certificate (driver-claims-wrong), which says it
# serves; and one at 127.0.0.8 (driver-claims-late), which DNS gives the door
# only in the case of a replica that appears later. The job changes a
# replica's health answer by its file, stops a replica's process, and adds a
# line to the hosts file. Each case sends claims' requests, and reads which
# replica got each question from the replicas' own records. The door's
# settings, read from its files: a check every second, one answer to change
# a replica's state, a timeout of half a second.
cat >"${work}/leader.py" <<'PY'
import json, sys
from collections import Counter
from pathlib import Path

out, work, case, args = Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3], sys.argv[4:]
REPLICAS = ["driver-claims", "driver-claims-b", "driver-claims-late", "driver-claims-wrong"]
# How long after a replica's answer was sent the door may still act on the
# answer before: the time Envoy takes to read it and tell its workers. A
# question may reach a replica this long after it said NOT_SERVING, and a
# request may be refused this long after the new leader said SERVING.
GRACE_MS = 100
failed = False


def fail(message):
    global failed
    print(f"FAILED: {message}")
    failed = True


def run(tag):
    """The run's requests: (sent, status, name); and each one's time, in ms."""
    rows, took = [], {}
    for line in (work / f"run-{tag}").read_text().splitlines():
        fields = line.split()
        name = fields[2].rsplit("/", 1)[-1]
        rows.append((int(fields[0]), fields[1], name))
        if len(fields) > 3:
            took[name] = round(float(fields[3]) * 1000)
    return sorted(rows), took


def records(replica, name):
    text = (out / replica / name).read_text()
    return [json.loads(line) for line in text.splitlines() if line.strip()]


def sent(check):
    return check.get("sent", check["ms"])


def reached(rows):
    """Each replica's questions of this run: request -> when it got it."""
    names = {name for _, _, name in rows}
    got = {}
    for replica in REPLICAS:
        got[replica] = {}
        for check in records(replica, "checks.jsonl"):
            name = check["path"].rsplit("/", 1)[-1]
            if name in names:
                got[replica][name] = check["ms"]
    return got


def logged(replica, names):
    return {e["path"].rsplit("/", 1)[-1] for e in records(replica, "access.jsonl")} & names


def statuses(rows):
    return ", ".join(f"{n} x {c}" for c, n in sorted(Counter(code for _, code, _ in rows).items())) or "none"


def summary(tag, rows, got):
    print(f"{tag}: {len(rows)} request(s), {statuses(rows)}; questions reached "
          + ", ".join(f"{r} {len(got[r])}" for r in REPLICAS))


def first_answer(replica, since, serving):
    """When `replica` first sent SERVING (or anything else) after `since`."""
    return next((sent(h) for h in records(replica, "health.jsonl")
                 if h["ms"] >= since and (h["answer"] == "SERVING") == serving), None)


def only_these(tag, got, allowed):
    for replica in REPLICAS:
        if replica not in allowed and got[replica]:
            fail(f"{tag}: {replica} got {len(got[replica])} question(s)")


if case == "only":
    # Every request of the run was answered and asked at `serving` alone.
    tag, serving = args
    rows, _ = run(tag)
    got = reached(rows)
    summary(tag, rows, got)
    if not rows:
        fail(f"{tag}: no request was sent")
    for ms, code, name in rows:
        if code != "200" or name not in got[serving]:
            fail(f"{tag}: {name} got {code}, asked at {serving}: {name in got[serving]}")
    only_these(tag, got, [serving])

elif case == "bound":
    # `replica` worked out SERVING for the last time and stopped serving at
    # that moment, s; it sent that answer just within the door's `timeout`,
    # and answers nothing after it, so the next check, which comes an
    # `interval` after the answer arrived, runs into its timeout. The door's
    # health checker takes the replica as serving for at most `bound` ms
    # after s; the door can use it a little longer, while Envoy tells its
    # workers and a question already on its way arrives: `allowance` ms.
    tag, replica = args[0], args[1]
    bound, timeout, interval, allowance, planned = (int(a) for a in args[2:7])
    rows, _ = run(tag)
    got = reached(rows)
    summary(tag, rows, got)
    health = records(replica, "health.jsonl")
    last = next((h for h in health if h.get("stopped")), None)
    if last is None:
        fail(f"{tag}: {replica} never worked out its last SERVING")
    else:
        stopped = last["ms"]
        took = sent(last) - stopped
        print(f"{tag}: {replica} worked out its last SERVING and stopped serving at s; it sent that answer {took} ms later, "
              f"{timeout - took} ms before the door's {timeout} ms timeout ran out, and answers nothing after it")
        print(f"{tag}: the stand-in was told to send it {planned} ms after it was asked, {timeout - planned} ms inside the "
              f"timeout, and sent it {took - planned:+d} ms from then: {timeout - took} ms of the margin were left")
        if took >= timeout or last.get("given_up"):
            fail(f"{tag}: the door gave the last SERVING up before it was sent ({took} ms): "
                 "the case does not show the slowest answer the door takes")
        later = [h for h in health if h["ms"] > stopped]
        if not later:
            fail(f"{tag}: the door did not ask {replica} again after its last SERVING")
        else:
            nxt = later[0]
            after_answer = nxt["ms"] - sent(last)
            print(f"{tag}: Envoy's next check reached it at s+{nxt['ms'] - stopped} ms, {after_answer} ms after the last answer "
                  f"was sent ({after_answer - interval:+d} ms from the {interval} ms interval); it got {nxt['answer']}, "
                  f"and the door gave it up at s+{sent(nxt) - stopped} ms")
            if abs(after_answer - interval) > GRACE_MS:
                fail(f"{tag}: the next check came {after_answer} ms after the answer was sent, not an interval after it: "
                     "the rhythm the bound relies on is not the one seen")
            if nxt["answer"] != "NONE":
                fail(f"{tag}: the next check got {nxt['answer']}: it did not run into the door's timeout")
            after = sorted(ms - stopped for ms in got[replica].values() if ms > stopped)
            if not after:
                fail(f"{tag}: {replica} got no question after it stopped serving: the case shows nothing")
            else:
                gave_up = sent(nxt) - stopped
                print(f"{tag}: {replica} got {len(after)} question(s) after it stopped serving, the last at s+{after[-1]} ms: "
                      f"{after[-1] - bound:+d} ms from the bound the door renders, an interval and two timeouts, {bound} ms, "
                      f"and {after[-1] - gave_up:+d} ms from when the door gave up the next check; "
                      f"allowed {allowance} ms past the bound")
                if after[-1] < nxt["ms"] - stopped:
                    fail(f"{tag}: the door stopped using {replica} at s+{after[-1]} ms, before its next check: "
                         "Envoy timed the slow SERVING out itself, and the case shows nothing")
                if after[-1] > bound + allowance:
                    fail(f"{tag}: {replica} got a question {after[-1]} ms after it stopped serving, "
                         f"past the {bound} ms the door renders and the {allowance} ms allowed")
    only_these(tag, got, [replica])

elif case == "switch":
    # At t0 `old` began to answer NOT_SERVING and `new` SERVING.
    tag, t0, old, new = args[0], int(args[1]), args[2], args[3]
    rows, _ = run(tag)
    got = reached(rows)
    summary(tag, rows, got)
    cut = first_answer(old, t0, False)
    began = first_answer(new, t0, True)
    if cut is None or began is None:
        fail(f"{tag}: the door did not ask {old} or {new} after the change")
    else:
        print(f"{tag}: {old} first said NOT_SERVING at t0+{cut - t0} ms, {new} first said SERVING at t0+{began - t0} ms")
        last_old = max(got[old].values(), default=None)
        first_new = min(got[new].values(), default=None)
        print(f"{tag}: {old}'s last question at "
              + ("none" if last_old is None else f"t0+{last_old - t0} ms")
              + f"; {new}'s first question at "
              + ("none" if first_new is None else f"t0+{first_new - t0} ms"))
        late = sorted(ms - cut for ms in got[old].values() if ms > cut + GRACE_MS)
        if late:
            fail(f"{tag}: {old} got {len(late)} question(s) after it said NOT_SERVING, at +{late} ms")
        refused = [row for row in rows if row[1] != "200"]
        print(f"{tag}: the door refused {len(refused)} request(s) while the places changed: "
              + (", ".join(f"{code} at t0+{ms - t0} ms" for ms, code, _ in refused) or "none"))
        late_refused = [row for row in refused if row[0] > began + GRACE_MS]
        print(f"{tag}: {len(late_refused)} refused after {new}'s first SERVING and {GRACE_MS} ms")
        if late_refused:
            fail(f"{tag}: the door refused {len(late_refused)} request(s) sent more than {GRACE_MS} ms after {new} said SERVING: "
                 + ", ".join(f"{code} at SERVING+{ms - began} ms" for ms, code, _ in late_refused[:20]))
    after = [row for row in rows if row[0] >= t0 + 3000]
    print(f"{tag}: {len(after)} request(s) sent 3 s or more after the change, {statuses(after)}")
    if not after:
        fail(f"{tag}: no request was sent 3 s after the change")
    for ms, code, name in after:
        if code != "200" or name not in got[new]:
            fail(f"{tag}: {name}, sent at t0+{ms - t0} ms, got {code}, asked at {new}: {name in got[new]}")
    only_these(tag, got, [old, new])
    # The access log moves with the leader.
    names = {name for _, _, name in after}
    logged_new, logged_old = logged(new, names), logged(old, names)
    print(f"{tag}: of those {len(names)}, {len(logged_new)} logged at {new} and {len(logged_old)} at {old}")
    if logged_old:
        fail(f"{tag}: {old} got the access log of {len(logged_old)} request(s) after it stopped leading")
    if logged_new != names:
        fail(f"{tag}: {new} did not get the access log of {len(names - logged_new)} request(s)")

elif case == "gap":
    # At t0 `old` began to answer NOT_SERVING; at t1, three seconds later,
    # `new` began to answer SERVING. Between them no replica serves.
    tag, t0, t1, old, new = args[0], int(args[1]), int(args[2]), args[3], args[4]
    rows, _ = run(tag)
    got = reached(rows)
    summary(tag, rows, got)
    cut = first_answer(old, t0, False)
    began = first_answer(new, t1, True)
    if cut is None or began is None:
        fail(f"{tag}: the door did not ask {old} after t0 or {new} after t1")
    else:
        print(f"{tag}: {old} first said NOT_SERVING at t0+{cut - t0} ms, {new} first said SERVING at t0+{began - t0} ms: "
              f"no replica served for {began - cut} ms")
        if began - cut < 2000:
            fail(f"{tag}: the gap lasted {began - cut} ms, not the three seconds the case makes")
        # A request is asked about a few ms after it is sent (TLS, the
        # token): one sent in the gap's last GRACE_MS may be asked after it.
        gap = [row for row in rows if cut + GRACE_MS <= row[0] < began - GRACE_MS]
        print(f"{tag}: {len(gap)} request(s) sent in the gap, but for {GRACE_MS} ms at either end, {statuses(gap)}")
        if not gap:
            fail(f"{tag}: no request was sent in the gap")
        for ms, code, name in gap:
            if code != "503":
                fail(f"{tag}: {name}, sent in the gap at +{ms - cut} ms, got {code}, not the refusal of none serves (503)")
        for replica in (old, new):
            inside = [ms for ms in got[replica].values() if cut + GRACE_MS < ms < began]
            if inside:
                fail(f"{tag}: {replica} got {len(inside)} question(s) in the gap")
        late = [ms for ms in got[old].values() if ms > cut + GRACE_MS]
        if late:
            fail(f"{tag}: {old} got {len(late)} question(s) after it said NOT_SERVING")
        early = [ms for ms in got[new].values() if ms < began]
        if early:
            fail(f"{tag}: {new} got {len(early)} question(s) before it said SERVING")
        firsts = sorted((ms, replica) for replica in REPLICAS for ms in got[replica].values() if ms >= began)
        if not firsts:
            fail(f"{tag}: no question reached any replica after the gap")
        else:
            ms, replica = firsts[0]
            print(f"{tag}: the first question after the gap reached {replica}, {ms - began} ms after its SERVING")
            if replica != new:
                fail(f"{tag}: the first question after the gap reached {replica}, not {new}")
        after = [row for row in rows if row[0] >= began + GRACE_MS]
        print(f"{tag}: {len(after)} request(s) sent after the gap, {statuses(after)}")
        if not after:
            fail(f"{tag}: no request was sent after the gap")
        for ms, code, name in after:
            if code != "200" or name not in got[new]:
                fail(f"{tag}: {name}, sent after the gap, got {code}, asked at {new}: {name in got[new]}")
    only_these(tag, got, [old, new])

elif case == "refused":
    # No replica serves: every request is refused and no replica is asked.
    (tag,) = args
    rows, _ = run(tag)
    got = reached(rows)
    summary(tag, rows, got)
    if not rows or any(code != "503" for _, code, _ in rows):
        fail(f"{tag}: not every request was refused with 503: {statuses(rows)}")
    only_these(tag, got, [])

elif case == "stopped":
    # `replica`, the only one that served, stopped at `stopped` (SIGSTOP);
    # the job saw the door drop it at `dropped`. A question sent to it before
    # that waits until the authorisation filter's own timeout, `timeout` ms,
    # or until the door's PINGs close the dead connection it went on, at the
    # latest `ka_bound` ms after the stop, whichever comes first.
    tag, replica, stopped, dropped, timeout, ka_bound = args[0], args[1], int(args[2]), int(args[3]), int(args[4]), int(args[5])
    rows, took = run(tag)
    got = reached(rows)
    summary(tag, rows, got)
    print(f"{tag}: each request, from when {replica} stopped: "
          + ", ".join(f"+{ms - stopped} ms {code} in {took[name]} ms" for ms, code, name in rows))
    if not rows:
        fail(f"{tag}: no request was sent")
    waited = [row for row in rows if took[row[2]] >= 500]
    fast = [row for row in rows if row[0] > dropped]
    print(f"{tag}: {len(waited)} request(s) waited on {replica}; {len(fast)} sent after the job saw it dropped at +{dropped - stopped} ms")
    if not [row for row in rows if row[0] < stopped + 300] or not fast:
        fail(f"{tag}: the run sent no request in the first 300 ms, or none after the drop")
    for ms, code, name in rows:
        if code != "503":
            fail(f"{tag}: {name}, sent at +{ms - stopped} ms, got {code}, not 503: a request was let through or refused otherwise")
    for ms, code, name in rows:
        if ms < stopped + 300 and took[name] < 500:
            fail(f"{tag}: {name}, sent at +{ms - stopped} ms, before the door could drop {replica}, was refused at once")
    for ms, code, name in fast:
        if took[name] >= 500:
            fail(f"{tag}: {name}, sent after the drop, took {took[name]} ms: the door still asked {replica}")
    by_timeout = [row for row in waited if timeout - 50 <= took[row[2]] <= timeout + 1000]
    by_close = [row for row in waited if took[row[2]] < timeout - 50]
    print(f"{tag}: of those that waited, {len(by_timeout)} were refused at the filter's {timeout} ms timeout and "
          f"{len(by_close)} when the door closed the dead connection, at "
          + (", ".join(sorted({f"+{ms + took[name] - stopped} ms" for ms, _, name in by_close})) or "no time")
          + f" after the stop (its keepalive's bound: {ka_bound} ms)")
    for ms, code, name in waited:
        end = ms + took[name] - stopped
        if took[name] > timeout + 1000:
            fail(f"{tag}: {name} waited {took[name]} ms, past the filter's {timeout} ms timeout")
        elif took[name] < timeout - 50 and end > ka_bound + GRACE_MS:
            fail(f"{tag}: {name} was refused at +{end} ms, before its timeout and after the keepalive's bound")

elif case == "keepalive":
    # `old` held the access log's stream when its process stopped at
    # `stopped`, and `new` began to serve. The door's HTTP/2 PINGs close
    # `old`'s connections at the latest `bound` ms after that, and the access
    # log's next flush, a second later, opens its stream on `new`.
    tag, stopped, new, old, bound = args[0], int(args[1]), args[2], args[3], int(args[4])
    rows, _ = run(tag)
    got = reached(rows)
    summary(tag, rows, got)
    for ms, code, name in rows:
        if code != "200" or name not in got[new]:
            fail(f"{tag}: {name}, sent at +{ms - stopped} ms, got {code}, asked at {new}: {name in got[new]}")
    names = {name for _, _, name in rows}
    at_new = logged(new, names)
    sent_at = {name: ms for ms, _, name in rows}
    moved = min((sent_at[name] for name in at_new), default=None)
    lost = [name for name in names if name not in at_new and name not in logged(old, names)]
    print(f"{tag}: {len(rows)} request(s) from +{rows[0][0] - stopped} ms after {old} stopped; the first logged at {new} was sent at "
          + ("never" if moved is None else f"+{moved - stopped} ms")
          + f"; {len(lost)} request(s) are logged nowhere, their lines lost with {old}'s stream")
    due_at = stopped + bound + 1000 + GRACE_MS
    due = {name for ms, _, name in rows if ms >= due_at}
    print(f"{tag}: {len(due)} request(s) sent {bound} ms (the keepalive's bound) and a flush after {old} stopped; "
          f"{len(due & at_new)} logged at {new}, {len(logged(old, due))} at {old}")
    if not due:
        fail(f"{tag}: no request was sent after the keepalive's bound")
    if due - at_new:
        fail(f"{tag}: {len(due - at_new)} request(s) sent after the keepalive's bound are not logged at {new}: "
             f"{old}'s dead stream still holds the access log")
    if logged(old, due):
        fail(f"{tag}: {old} got the access log of {len(logged(old, due))} request(s) after its process stopped")

elif case == "late":
    # `late` appeared in the door's cluster at `appeared`, stopped, and went
    # on at `resumed`.
    tag, late, appeared, resumed, serving = args[0], args[1], int(args[2]), int(args[3]), args[4]
    rows, _ = run(tag)
    got = reached(rows)
    summary(tag, rows, got)
    held = [row for row in rows if appeared <= row[0] < resumed]
    after = [row for row in rows if row[0] >= resumed]
    print(f"{tag}: {len(held)} request(s) while {late} was in the door's cluster and stopped "
          f"({resumed - appeared} ms), {len(after)} after it went on")
    if not held or not after:
        fail(f"{tag}: no request was sent while {late} was held, or none after")
    for ms, code, name in rows:
        if code != "200" or name not in got[serving]:
            fail(f"{tag}: {name} got {code}, asked at {serving}: {name in got[serving]}")
    checks = records(late, "checks.jsonl")
    if checks:
        fail(f"{tag}: {late} got {len(checks)} question(s), the first at +{checks[0]['ms'] - appeared} ms")
    answers = records(late, "health.jsonl")
    print(f"{tag}: {late}'s record holds {len(checks)} question(s) and {len(answers)} health check(s), the first at "
          + (f"+{answers[0]['ms'] - appeared} ms" if answers else "never")
          + f", answers {dict(Counter(a['answer'] for a in answers))}")
    if not answers:
        fail(f"{tag}: the door never asked {late}")

elif case == "rhythm":
    # The door's health checks of each replica between two times.
    start, end, replicas = int(args[0]), int(args[1]), args[2:]
    seconds = (end - start) / 1000
    for replica in replicas:
        count = sum(1 for h in records(replica, "health.jsonl") if start <= h["ms"] <= end)
        print(f"rhythm: {replica} was asked {count} time(s) in {seconds:.1f} s without a request")
        if count < int(seconds) - 2:
            fail(f"rhythm: {replica} was asked {count} time(s) in {seconds:.1f} s, not every second")

sys.exit(1 if failed else 0)
PY
leader() { python3 "${work}/leader.py" "${out}" "${work}" "$@" || failed=1; }
# A replica's health answer, written in one step: the stand-in reads the
# file on every check, and must never see it half written.
answer() {
  printf '%s\n' "$2" >"${work}/.health-$1.next"
  mv -f "${work}/.health-$1.next" "${work}/health-$1"
}
flags_of() {
  admin /clusters | awk -F'::' -v h="$1:9001" '$1 == "driver_claims" && $2 == h && $3 == "health_flags" { print $4 }'
}
# Waits at most $3 seconds until claims' host $1 is healthy, or unhealthy.
wait_flags() {
  local host="$1" want="$2" end flags
  end=$(($(now_ms) + $3 * 1000))
  while [[ "$(now_ms)" -lt "${end}" ]]; do
    flags=$(flags_of "${host}")
    [[ "${want}" == healthy && "${flags}" == healthy ]] && return 0
    [[ "${want}" == unhealthy && -n "${flags}" && "${flags}" != healthy ]] && return 0
    sleep 0.1
  done
  return 1
}
# Run $1: claims' requests one after another for $2 seconds, or until the
# file ${work}/stop-$1 exists. Each line of ${work}/run-$1 is when it was
# sent (ms), its status and its path.
burst() {
  local tag="$1" seconds="$2" i=0 end start code
  : >"${work}/run-${tag}"
  end=$(($(now_ms) + seconds * 1000))
  while [[ "$(now_ms)" -lt "${end}" && ! -e "${work}/stop-${tag}" ]]; do
    i=$((i + 1))
    start=$(now_ms)
    code=$(curl -sk -m 5 -o /dev/null -w '%{http_code}' "${auth[@]}" -H "x-test-answer: own" \
      "${door}/claims/triage-helper/${tag}-${i}")
    echo "${start} ${code} /claims/triage-helper/${tag}-${i}" >>"${work}/run-${tag}"
  done
}
# Run $1: a request every tenth of a second for $2 seconds, each without
# waiting for the one before. Each line of ${work}/run-$1 is when it was sent
# (ms), its status, its path and how long it took (s).
volley() {
  local tag="$1" end i=0 started=()
  : >"${work}/run-${tag}"
  end=$(($(now_ms) + $2 * 1000))
  while [[ "$(now_ms)" -lt "${end}" ]]; do
    i=$((i + 1))
    (
      start=$(now_ms)
      result=$(curl -sk -m 8 -o /dev/null -D "${work}/head-${tag}-${i}" -w '%{http_code} %{time_total}' "${auth[@]}" \
        -H "x-test-answer: own" "${door}/claims/triage-helper/${tag}-${i}")
      echo "${start} ${result% *} /claims/triage-helper/${tag}-${i} ${result#* }" >>"${work}/run-${tag}"
    ) &
    started+=($!)
    sleep 0.1
  done
  wait "${started[@]}"
}
claims_hosts() { admin /clusters | grep -E '^driver_claims::[0-9.:]+::health_flags::' | tr '\n' ' '; }
# The door's settings for a driver, as its files render them, in ms.
setting_ms() {
  python3 -c 'import sys; v = sys.argv[1]; print("" if v == "null" else round(float(v.rstrip("s")) * 1000))' \
    "$(yq ".resources[] | select(.name == \"driver_claims\") | $1" "${cm}/cds.yaml")"
}
hc_interval=$(setting_ms '.health_checks[0].interval')
hc_timeout=$(setting_ms '.health_checks[0].timeout')
ka_interval=$(setting_ms '.typed_extension_protocol_options["envoy.extensions.upstreams.http.v3.HttpProtocolOptions"].explicit_http_config.http2_protocol_options.connection_keepalive.interval')
ka_timeout=$(setting_ms '.typed_extension_protocol_options["envoy.extensions.upstreams.http.v3.HttpProtocolOptions"].explicit_http_config.http2_protocol_options.connection_keepalive.timeout')
answer_timeout=$(python3 -c 'import sys; print(round(float(sys.argv[1].rstrip("s")) * 1000))' \
  "$(yq '.resources[] | select(.name == "door") | .filter_chains[].filters[].typed_config.http_filters[] | select(.name == "ext_authz_claims") | .typed_config.grpc_service.timeout' "${cm}/lds.yaml")")
# A door whose drivers' clusters have no HTTP/2 keepalive fails here, and
# the cases go on with the render's own values, so that the keepalive's
# cases show what its absence costs.
if [[ -z "${ka_interval}" || -z "${ka_timeout}" ]]; then
  fail "the drivers' clusters set no HTTP/2 keepalive; the cases below take the 3000 ms and 2000 ms the render holds"
  ka_interval=3000
  ka_timeout=2000
fi
# How long the door can go on using a replica after it last worked out
# SERVING (an interval and two timeouts), how soon it drops a replica that
# answers nothing (an interval and a timeout), and how soon its PINGs close
# a dead peer's connections (an interval, 15 % of jitter, and a timeout).
bound=$((hc_interval + 2 * hc_timeout))
drop_bound=$((hc_interval + hc_timeout))
ka_bound=$((ka_interval * 115 / 100 + ka_timeout))
echo "the door's settings: a health check every ${hc_interval} ms, its timeout ${hc_timeout} ms, so a replica is used at most ${bound} ms after it last worked out SERVING, and one that answers nothing is dropped within ${drop_bound} ms; a PING every ${ka_interval} ms, its timeout ${ka_timeout} ms, so a dead peer's connections close within ${ka_bound} ms; a driver's answer waited for ${answer_timeout} ms"

echo "-- one replica serves and the other does not"
echo "claims' hosts: $(claims_hosts)"
burst one 3
leader only one driver-claims
echo "the standby answered NOT_SERVING $(grep -c NOT_SERVING "${out}/driver-claims-b/health.jsonl") time(s); its record of questions holds $(lines "${out}/driver-claims-b/checks.jsonl")"
[[ ! -s "${out}/driver-claims-b/checks.jsonl" ]] ||
  fail "one serves: the standby's record holds $(lines "${out}/driver-claims-b/checks.jsonl") question(s)"

echo "-- a leader that stops while its answer is slow"
# The worst case of the door's bound: claims' leader works out SERVING for
# the last time and stops serving at that moment, and sends that answer
# ${slow_margin} ms before the door's ${hc_timeout} ms timeout runs out, as
# late as the door still takes it here: the case prints how far from an
# interval Envoy's next check came, which is the time the answer takes to
# reach Envoy and the check to come back, and fails when Envoy gave the
# answer up. After it the replica answers nothing, so the next check runs
# into its timeout. Requests run all the while; nobody else serves. The
# door may use the replica past the bound while Envoy tells its workers and
# a question already on its way arrives: the case allows ${slow_allowance} ms.
# What the case must show is that the door stops using the replica within
# the bound it renders, an interval and two timeouts after the replica
# stopped, even when the last SERVING comes late in the timeout. How late
# is the stand-in's to choose, not the door's: it sends its answer a fifth
# of the timeout before the timeout runs out, 100 ms with the rendered
# 500 ms, so that a runner that wakes it a few tens of ms late still lands
# the answer inside the timeout (a margin of 10 ms once missed by 32 ms). The
# bound the case checks is the rendered one, and a late answer only brings
# the replica's last use closer to it.
slow_margin=$((hc_timeout / 5))
slow_allowance=100
burst slow 5 &
slow=$!
sleep 0.5
answer driver-claims "LAST $((hc_timeout - slow_margin))"
wait "${slow}"
leader bound slow driver-claims "${bound}" "${hc_timeout}" "${hc_interval}" "${slow_allowance}" \
  "$((hc_timeout - slow_margin))"
answer driver-claims SERVING
wait_flags 127.0.0.2 healthy 5 || fail "slow: 127.0.0.2 is not healthy 5 s after it serves again"

echo "-- they change places"
t0=$(now_ms)
answer driver-claims NOT_SERVING
answer driver-claims-b SERVING
burst switch 6
sleep 2 # the access log's buffer is flushed every second
leader switch switch "${t0}" driver-claims driver-claims-b
echo "claims' hosts: $(claims_hosts)"

echo "-- a gap with no leader"
# Claims' leader stops serving, nobody serves for three seconds, and then
# the other replica does.
burst gap 8 &
gap=$!
sleep 1
t0=$(now_ms)
answer driver-claims-b NOT_SERVING
sleep 3
t1=$(now_ms)
answer driver-claims SERVING
wait "${gap}"
leader gap gap "${t0}" "${t1}" driver-claims-b driver-claims
echo "claims' hosts: $(claims_hosts)"

echo "-- a handover: the leader stops first, and the other serves once the door has its NOT_SERVING"
# The order a change of lease takes: the old leader stops serving, and the
# new one serves only later. Here the new one says SERVING as soon as the
# old one has answered the door NOT_SERVING, so the two answers come less
# than a check interval apart. With Envoy's default merge window of 1 s the
# second would wait behind the first, and the door would refuse the
# callers of a team whose new leader already said SERVING.
burst handover 6 &
handover=$!
sleep 1
t0=$(now_ms)
answer driver-claims NOT_SERVING
until jq -se --argjson t "${t0}" 'any(.[]; .ms >= $t and .answer != "SERVING")' \
  "${out}/driver-claims/health.jsonl" >/dev/null; do
  [[ $(($(now_ms) - t0)) -lt 3000 ]] || break
  sleep 0.02
done
echo "handover: driver-claims answered the door NOT_SERVING; driver-claims-b serves from t0+$(($(now_ms) - t0)) ms"
answer driver-claims-b SERVING
wait "${handover}"
sleep 2 # the access log's buffer is flushed every second
leader switch handover "${t0}" driver-claims driver-claims-b
echo "claims' hosts: $(claims_hosts)"

echo "-- none serves"
answer driver-claims NOT_SERVING
answer driver-claims-b NOT_SERVING
wait_flags 127.0.0.2 unhealthy 5 || fail "none serves: 127.0.0.2 is still healthy 5 s after it stopped serving"
wait_flags 127.0.0.7 unhealthy 5 || fail "none serves: 127.0.0.7 is still healthy 5 s after it stopped serving"
echo "claims' hosts: $(claims_hosts)"
before=$(routed)
errors=$(admin /stats | awk -F': ' '$1 == "http.door.ext_authz.error" { print $2 }')
burst none 2
leader refused none
# The refusal when no driver answers: the authorisation filter cannot ask,
# and refuses with its status on error; the door's mapping of its own
# replies gives it what the driver gives a passing condition: a
# sentence with the request's id, retry-after and the door's refusal
# header. Before that, it was Envoy's 503 with no body and no header.
expect_no_driver "door's answer without the driver: no replica serves" "${auth[@]}" -H "x-test-answer: own" \
  "${door}/claims/triage-helper/none"
echo "none serves: the headers: $(tr -d '\r' <"${work}/head" | tail -n +2 | tr '\n' ' ')"
nothing_routed "${before}" "none serves"
errors_after=$(admin /stats | awk -F': ' '$1 == "http.door.ext_authz.error" { print $2 }')
sent=$(($(lines "${work}/run-none") + 1))
echo "none serves: the authorisation filter's errors, http.door.ext_authz.error, went from ${errors:-0} to ${errors_after:-0} for ${sent} request(s)"
[[ $((${errors_after:-0} - ${errors:-0})) -eq "${sent}" ]] ||
  fail "none serves: the refusals are not the authorisation filter's error, the refusal when no driver answers"
expect_no_driver "door's answer without the driver, on a candidate route: no mark" "${auth[@]}" \
  -H "x-test-answer: own" "${door}/claims/triage-helper/_candidate/v1a2b3c4d/none"
[[ -z "$(got_header tenir-door-agent)" ]] ||
  fail "none serves: the door's own 503 on a candidate route carried tenir-door-agent"
nothing_routed "${before}" "none serves, on a candidate route"
# A candidate session's suspend asks its team's driver with a service of
# its own route (the same driver, a longer timeout): with no driver to
# ask, it fails closed as every route does.
expect_no_driver "door's answer without the driver, on a candidate session's suspend" "${auth[@]}" \
  -H "x-test-answer: own" -X POST "${door}/claims/triage-helper/_candidate/v1a2b3c4d/_tenir/suspend"
nothing_routed "${before}" "none serves, on a candidate session's suspend"

echo "-- the one that serves stops answering at all"
answer driver-claims-b SERVING
wait_flags 127.0.0.7 healthy 5 || fail "stopped: 127.0.0.7 is not healthy 5 s after it serves again"
burst serving 1
leader only serving driver-claims-b
# Requests every tenth of a second from the moment its process stops, each
# without waiting for the one before, through the window before the door
# drops it and after.
before=$(routed)
kill -STOP "${replica_pid[driver-claims-b]}"
t_stop=$(now_ms)
volley stopped 3 &
stopped=$!
if wait_flags 127.0.0.7 unhealthy 6; then
  dropped=$(now_ms)
  echo "stopped: the door dropped 127.0.0.7 $((dropped - t_stop)) ms after its process stopped; its settings promise at most ${drop_bound} ms (an interval and a timeout), read here every 100 ms or so"
  [[ $((dropped - t_stop)) -le $((drop_bound + 300)) ]] ||
    fail "stopped: dropped after $((dropped - t_stop)) ms, not within the ${drop_bound} ms the settings promise"
else
  dropped=$(now_ms)
  fail "stopped: 127.0.0.7 is still healthy 6 s after its process stopped"
fi
wait "${stopped}"
echo "claims' hosts: $(claims_hosts)"
nothing_routed "${before}" "stopped"
leader stopped stopped driver-claims-b "${t_stop}" "${dropped}" "${answer_timeout}" "${ka_bound}"
# Every 503 of the volley is the door's own answer without the driver:
# those sent while the door still took the stopped replica as serving,
# whose questions it could not get answered, and those after it dropped it,
# when no replica served.
unreached=0
unreached_bare=0
for head in "${work}"/head-stopped-*; do
  grep -q '^HTTP/[0-9.]* 503' "${head}" || continue
  unreached=$((unreached + 1))
  if ! grep -qi '^tenir-door-refusal: no-driver' "${head}" || ! grep -qi '^retry-after: 2' "${head}"; then
    unreached_bare=$((unreached_bare + 1))
  fi
done
echo "door's answer without the driver: a replica that cannot answer: ${unreached} 503(s) in the volley, ${unreached_bare} without tenir-door-refusal: no-driver and retry-after: 2"
[[ "${unreached}" -ge 1 ]] || fail "door's answer without the driver: the volley got no 503 to look at"
[[ "${unreached_bare}" -eq 0 ]] || fail "door's answer without the driver: ${unreached_bare} 503(s) of a stopped replica were Envoy's bare answer"
kill -CONT "${replica_pid[driver-claims-b]}"
wait_flags 127.0.0.7 healthy 5 || fail "stopped: 127.0.0.7 is not healthy again 5 s after its process went on"

echo "-- door's answer without the driver: the driver answers later than the door's deadline"
# The serving replica answers 3.5 s after the question came, past the
# filter's 3 s: the door gives the question up and answers itself.
before=$(routed)
t0=$(now_ms)
expect_no_driver "door's answer without the driver: the driver answers after 3.5 s" "${auth[@]}" \
  -H "x-test-answer: slow:3500" "${door}/claims/triage-helper/slow-driver"
took=$(($(now_ms) - t0))
echo "door's answer without the driver: answered after ${took} ms"
[[ "${took}" -ge 2900 && "${took}" -lt 3500 ]] || fail "door's answer without the driver: answered after ${took} ms, not at the door's 3 s"
nothing_routed "${before}" "door's answer without the driver: slow"

echo "-- door's answer without the driver: what the driver, the agent and the router answer stays theirs"
# A driver's own 503 for a passing condition: its body and retry-after, and
# not the door's sentence or header.
expect 503 "a driver's own 503 with retry-after" "${auth[@]}" -H "x-test-answer: later" \
  "${door}/claims/triage-helper/driver-later"
grep -qx 'the driver says try later' "${work}/body" || fail "a driver's own 503: the body is not the driver's: $(head -c 200 "${work}/body")"
[[ "$(got_header retry-after)" == 2 && -z "$(got_header tenir-door-refusal)" ]] ||
  fail "a driver's own 503: retry-after '$(got_header retry-after)', tenir-door-refusal '$(got_header tenir-door-refusal)'"
# An agent's own 503 comes from upstream: its body, the echo.
expect 503 "an agent's own 503" "${auth[@]}" -H "x-test-answer: own" -H "x-test-forge-refusal: agent" \
  "${door}/claims/triage-helper/agent-503"
[[ "$(echoed .path)" == '"/agent-503"' ]] || fail "an agent's own 503: the body is not the agent's echo: $(head -c 200 "${work}/body")"
if grep -qF "${no_driver_sentence}" "${work}/body"; then fail "an agent's own 503 carries the door's sentence"; fi

echo "-- a leader whose node is gone: HTTP/2 keepalive ends its log stream"
# Claims' leader holds the access log's stream, and its process stops, as
# when its node dies: nothing on its side ends the stream. The other replica
# serves from that moment. Requests run once the door uses the other alone.
burst hold 2
sleep 2 # the access log's buffer is flushed every second
held=$(jq -s '[.[] | select(.path | test("/hold-"))] | length' "${out}/driver-claims-b/access.jsonl")
echo "keepalive: 127.0.0.7 leads, and holds the access log's stream: its record holds ${held} line(s) of the last requests"
[[ "${held}" -ge 1 ]] || fail "keepalive: 127.0.0.7 got no access log line: it holds no stream"
keepalive_closed=cluster.driver_claims.http2.keepalive_timeout
closed_before=$(stat_of "${keepalive_closed}")
kill -STOP "${replica_pid[driver-claims-b]}"
t_stop=$(now_ms)
answer driver-claims SERVING
wait_flags 127.0.0.7 unhealthy 5 || fail "keepalive: 127.0.0.7 is still healthy 5 s after its process stopped"
wait_flags 127.0.0.2 healthy 5 || fail "keepalive: 127.0.0.2 is not healthy 5 s after it serves"
echo "keepalive: the door uses 127.0.0.2 alone $(($(now_ms) - t_stop)) ms after 127.0.0.7 stopped; the keepalive's bound is ${ka_bound} ms"
burst keepalive 10
closed_after=$(stat_of "${keepalive_closed}")
echo "keepalive: Envoy's count of connections it closed for a PING not answered, ${keepalive_closed}, went from ${closed_before:-none} to ${closed_after:-none} while 127.0.0.7 was stopped ($(($(now_ms) - t_stop)) ms)"
[[ -n "${closed_after}" && "${closed_after}" -gt "${closed_before:-0}" ]] ||
  fail "keepalive: Envoy closed no connection to driver_claims for a PING not answered while 127.0.0.7 was stopped"
answer driver-claims-b NOT_SERVING
kill -CONT "${replica_pid[driver-claims-b]}"
sleep 2
leader keepalive keepalive "${t_stop}" driver-claims driver-claims-b "${ka_bound}"
echo "claims' hosts: $(claims_hosts)"

echo "-- a replica that appears later, held stopped while requests run"
# 127.0.0.8 is stopped before it is added to the hosts file, and stays so
# until requests have run three seconds after the door's cluster holds it: a
# question sent to it before its first health check would wait, and show,
# once it goes on. The hosts file is read again by Envoy's resolver on its
# own time, which here took from 9.5 s (run 48453478396) to about 31 s (run
# 48463547775), much longer than the 2 s refresh: a cluster's DNS answers at
# once. Envoy's count of its resolutions of claims' name shows the refresh.
resolved() { admin /stats | awk -F': ' '$1 == "cluster.driver_claims.update_attempt" { print $2 }'; }
kill -STOP "${replica_pid[driver-claims-late]}"
(
  deadline=$(($(now_ms) + 60000))
  while [[ "$(now_ms)" -lt "${deadline}" ]]; do
    clusters=$(admin /clusters)
    if grep -q '^driver_claims::127\.0\.0\.8:9001::' <<<"${clusters}"; then
      now_ms >"${work}/appeared"
      awk -F'::' '$1 == "driver_claims" && $2 == "127.0.0.8:9001" && $3 == "health_flags" { print $4 }' \
        <<<"${clusters}" >"${work}/late-flags-first"
      sleep 3
      flags_of 127.0.0.8 >"${work}/late-flags"
      kill -CONT "${replica_pid[driver-claims-late]}"
      now_ms >"${work}/resumed"
      sleep 3
      break
    fi
    sleep 0.05
  done
  touch "${work}/stop-late"
) &
watcher=$!
sleep 1
# Appended in place, so that the container's mount of the file sees it.
resolved_before=$(resolved)
added=$(now_ms)
echo "127.0.0.8 session-driver.tenir-runs-claims.svc" >>"${work}/hosts"
burst late 75
wait "${watcher}"
kill -CONT "${replica_pid[driver-claims-late]}"
resolved_after=$(resolved)
waited=$(($(now_ms) - added))
echo "late: Envoy resolved claims' name $((${resolved_after:-0} - ${resolved_before:-0})) time(s) in ${waited} ms, cluster.driver_claims.update_attempt from ${resolved_before:-none} to ${resolved_after:-none}; its DNS refresh is every 2000 ms"
[[ $((${resolved_after:-0} - ${resolved_before:-0})) -ge $((waited / 2000 - 2)) ]] ||
  fail "late: Envoy resolved claims' name less often than every 2 s"
if [[ ! -s "${work}/appeared" ]]; then
  fail "late: 127.0.0.8 is not in claims' cluster 60 s after it was added to the hosts file"
else
  appeared=$(cat "${work}/appeared")
  first_flags=$(cat "${work}/late-flags-first")
  echo "late: 127.0.0.8 appeared in claims' cluster $((appeared - added)) ms after it was added to the hosts file; its flags as it appeared: '${first_flags}'; 3 s later, while it was held: '$(cat "${work}/late-flags")'"
  # Envoy 1.39.5 sets pending_active_hc on a host DNS adds only when the
  # cluster sets ignore_new_hosts_until_first_hc, and leaves a host with it
  # out of load balancing until its first check ends
  # (source/common/upstream/upstream_impl.cc, `warm_hosts_`,
  # `excludeBasedOnHealthFlag`); by default a new host has
  # failed_active_hc alone. The flag goes with that first check, which a
  # stopped replica answers with nothing within the timeout.
  [[ "${first_flags}" == */pending_active_hc* ]] ||
    fail "late: 127.0.0.8 appeared without pending_active_hc ('${first_flags}'): nothing shows that it waits for its first check"
  leader late late driver-claims-late "${appeared}" "$(cat "${work}/resumed")" driver-claims
fi
echo "claims' hosts: $(claims_hosts)"

echo "-- twenty seconds without a request, then they change places"
# Every replica is up and the door sends no request: the connections to the
# drivers carry the door's PINGs every 3 s, the health checks, and the
# access log's streams, with nothing written on them. No driver may close
# one: grpc-go's server, by default, closes a connection pinged more often
# than every 5 minutes, at the third PING that comes without anything
# written since (google.golang.org/grpc v1.85.1, keepalive.EnforcementPolicy
# and internal/transport/http2_server.go, handlePing), about 9 to 12 s after
# the last write. Run 48560033865, with that default, failed here: 4
# connections closed by GOAWAY in twenty idle seconds. The stand-in now
# allows a PING every second, with a stream or none. Envoy counts a
# connection the other side closed, and one that ended by the other side's
# GOAWAY.
# Each driver cluster's count of connections the driver's side closed, and
# of those that ended by its GOAWAY, one `name: value` a line.
drivers_closed() {
  admin /stats | grep -E '^cluster\.driver_[a-z0-9_]+\.(upstream_cx_destroy_remote|upstream_cx_close_notify): ' | sort
}
idle_before=$(drivers_closed)
quiet=$(now_ms)
sleep 20
idle_after=$(drivers_closed)
echo "quiet: before twenty idle seconds: $(tr '\n' ' ' <<<"${idle_before}")"
echo "quiet: after them: $(tr '\n' ' ' <<<"${idle_after}")"
[[ -n "${idle_after}" && "${idle_after}" == "${idle_before}" ]] ||
  fail "quiet: a driver closed a connection of the door's, or sent it GOAWAY, while the door was idle and every replica up"
leader rhythm "${quiet}" "$(now_ms)" driver-claims driver-claims-b driver-claims-late
t0=$(now_ms)
answer driver-claims NOT_SERVING
answer driver-claims-b SERVING
burst quiet 5
sleep 2
leader switch quiet "${t0}" driver-claims driver-claims-b

echo "-- a replica whose certificate is for another name"
# 127.0.0.9 has said SERVING since the start, behind claims' name, with the
# certificate of growth's driver. Now it is the only replica that says so.
answer driver-claims-b NOT_SERVING
wait_flags 127.0.0.7 unhealthy 5 || fail "wrong name: 127.0.0.7 is still healthy 5 s after it stopped serving"
echo "claims' hosts: $(claims_hosts)"
before=$(routed)
burst wrong 2
leader refused wrong
nothing_routed "${before}" "wrong name"
# And not serving, beside a leader.
answer driver-claims-wrong NOT_SERVING
answer driver-claims SERVING
wait_flags 127.0.0.2 healthy 5 || fail "wrong name: 127.0.0.2 is not healthy 5 s after it serves again"
burst wrong-beside 2
leader only wrong-beside driver-claims
flags=$(flags_of 127.0.0.9)
san=$(admin /stats | awk -F': ' '$1 == "cluster.driver_claims.ssl.fail_verify_san" { print $2 }')
echo "wrong name: 127.0.0.9's flags '${flags}', its record holds $(lines "${out}/driver-claims-wrong/checks.jsonl") question(s) and $(lines "${out}/driver-claims-wrong/health.jsonl") health check(s); cluster.driver_claims.ssl.fail_verify_san: ${san:-none}"
[[ ! -s "${out}/driver-claims-wrong/checks.jsonl" ]] || fail "wrong name: 127.0.0.9 got a question"
[[ ! -s "${out}/driver-claims-wrong/health.jsonl" ]] || fail "wrong name: a health check reached 127.0.0.9"
[[ -n "${flags}" && "${flags}" != healthy ]] || fail "wrong name: 127.0.0.9 is healthy"
[[ "${san:-0}" -ge 1 ]] || fail "wrong name: the door counted no certificate refused for its name"
answer driver-claims-wrong SERVING

echo "== the key relay"
# What the stand-in API server got: the relay's requests, with the pod's
# token, to the two URLs and nothing else.
fetched_with() { jq -r --arg t "Bearer $1" 'select(.authorization == $t) | .path' "${out}/apiserver/apiserver.jsonl" | sort -u | tr '\n' ' '; }
echo "the API server got, with the pod's token: $(fetched_with "${sa_token}")"
[[ "$(fetched_with "${sa_token}")" == "/.well-known/openid-configuration /openid/v1/jwks " ]] ||
  fail "the relay did not fetch the discovery document and the key set with the pod's token"
jq -e -s 'all(.[]; .method == "GET" and (.path == "/.well-known/openid-configuration" or .path == "/openid/v1/jwks"))' \
  "${out}/apiserver/apiserver.jsonl" >/dev/null || fail "the relay sent the API server something else"
# The stand-in answers 406, as the real API server does, to a key set asked
# for as anything but its type: the relay must ask for it as that type.
jq -e -s '[.[] | select(.path == "/openid/v1/jwks")] | length > 0 and all(.[]; .accept | test("application/jwk-set\\+json"))' \
  "${out}/apiserver/apiserver.jsonl" >/dev/null || fail "the relay asked for the key set as another type than application/jwk-set+json"
expect 200 "the relay, GET /k8s/jwks" http://127.0.0.1:9002/k8s/jwks
cmp -s "${work}/body" "${work}/apiserver/jwks.json" || fail "the relay did not serve the bytes the API server sent"
expect 404 "the relay, GET /k8s/jwks with a query" "http://127.0.0.1:9002/k8s/jwks?x=1"
expect 404 "the relay, another path" http://127.0.0.1:9002/openid/v1/jwks
expect 404 "the relay, a POST" -X POST http://127.0.0.1:9002/k8s/jwks
refused=$("${tenir}" key-relay --issuer "${issuer}" --listen 0.0.0.0:9003 2>&1)
code=$?
echo "the relay on 0.0.0.0: exit ${code}, ${refused}"
[[ "${code}" -ne 0 && "${refused}" == *"not a loopback address"* ]] || fail "the relay started on 0.0.0.0"
# The kubelet rotates the token: the next fetch sends the new one.
sa_token_two="door-projected-token-two"
printf '%s' "${sa_token_two}" >"${work}/sa/token"
for _ in $(seq 1 15); do
  [[ -n "$(fetched_with "${sa_token_two}")" ]] && break
  sleep 1
done
echo "the API server got, with the rotated token: $(fetched_with "${sa_token_two}")"
[[ -n "$(fetched_with "${sa_token_two}")" ]] || fail "the relay did not read the rotated token"
# Waits until the relay's log says `$1`, for 20 seconds at most.
relay_says() {
  for _ in $(seq 1 20); do
    grep -qF -- "$1" "${out}/relay.log" && return 0
    sleep 1
  done
  return 1
}

echo "-- the stand-in API server goes away"
kill "${apiserver_pid}"
wait "${apiserver_pid}" 2>/dev/null
relay_says "serving the last good key set" || fail "the relay did not say it serves the last good set"
grep -F "serving the last good key set" "${out}/relay.log"
expect 200 "the API server's keys through the relay, the API server gone" http://127.0.0.1:8090/keys/pod
cmp -s "${work}/body" "${work}/apiserver/jwks.json" || fail "the relay did not serve the last good set"
expect 200 "a pod's token, the API server gone" "${auth[@]}" -H "x-test-answer: own" \
  "${door}/growth/release-helper/whoami"

echo "-- the discovery document names another issuer"
discovery https://issuer.elsewhere.example
apiserver
relay_says "names the issuer https://issuer.elsewhere.example" || fail "the relay did not see the other issuer"
grep -F "names the issuer https://issuer.elsewhere.example" "${out}/relay.log"
expect 503 "/keys/pod, the discovery document names another issuer" http://127.0.0.1:8090/keys/pod
expect 503 "the relay, the discovery document names another issuer" http://127.0.0.1:9002/k8s/jwks

echo "-- the issuer returns"
serving_lines=$(grep -cF "serving the API server's key set" "${out}/relay.log")
discovery "${issuer}"
for _ in $(seq 1 20); do
  [[ "$(grep -cF "serving the API server's key set" "${out}/relay.log")" -gt "${serving_lines}" ]] && break
  sleep 1
done
expect 200 "/keys/pod, the issuer back" http://127.0.0.1:8090/keys/pod

echo "== the real session driver, for growth"
# Growth's stand-in steps aside, and the driver's real server takes its
# address and its certificate: tenir-sessions' example door-driver, the
# server of `tenir session-driver` with the stand-in Agent Substrate
# (tenir-substrate's fake) and a lease kept in memory, serving the fixture
# fixtures/agents/files/release-helper.yaml, whose callers are
# support/nightly-triage and pod:support/helpdesk, and here the agent
# claims/triage-helper too, with its atOnce set to 3
# here, so that a case can fill it, and its answerWithin to 5 s, so
# that the driver, which suspends nothing for its answer limit after it
# starts to lead, may make room within the job. Claims keeps its
# stand-ins. The server writes its counts to state.json every 100 ms, and
# stops, as on SIGTERM, once its switch file says `stop`.
real="${out}/real-driver-growth"
mkdir -p "${real}"
door_driver="${DOOR_DRIVER:-${root}/target/debug/examples/door-driver}"
growth_flags() {
  admin /clusters | awk -F'::' '$1 == "driver_growth" && $2 == "127.0.0.3:9001" && $3 == "health_flags" { print $4 }'
}
# Envoy's counts of the connections to growth's driver (the health checks'
# own connections are not among them): made, open, closed by the remote
# side, and of those, closed with a stream on them; and the streams on them:
# open, and begun. A question is a stream, and so is each worker's
# access-log stream, which stays open while the driver takes it.
growth_cx() {
  echo "made $(stat_of cluster.driver_growth.upstream_cx_total), open $(stat_of cluster.driver_growth.upstream_cx_active), closed by the remote side $(stat_of cluster.driver_growth.upstream_cx_destroy_remote), of which with a stream on them $(stat_of cluster.driver_growth.upstream_cx_destroy_remote_with_active_rq); streams open $(stat_of cluster.driver_growth.upstream_rq_active), begun $(stat_of cluster.driver_growth.upstream_rq_total)"
}
# A number from the real server's state, by a jq expression.
real_state() { jq -r "$1" "${real}/state.json" 2>/dev/null; }
# Waits for `growth_flags` to be healthy, or not, for $2 seconds.
wait_growth() {
  local want="$1" end flags
  end=$(($(now_ms) + $2 * 1000))
  while [[ "$(now_ms)" -lt "${end}" ]]; do
    flags=$(growth_flags)
    [[ "${want}" == healthy && "${flags}" == healthy ]] && return 0
    [[ "${want}" == unhealthy && -n "${flags}" && "${flags}" != healthy ]] && return 0
    sleep 0.1
  done
  return 1
}
# Waits until the jq expression $1 on the real server's state is true, for
# $2 seconds.
wait_state() {
  local end
  end=$(($(now_ms) + $2 * 1000))
  while [[ "$(now_ms)" -lt "${end}" ]]; do
    [[ "$(real_state "$1")" == true ]] && return 0
    sleep 0.1
  done
  return 1
}
# Waits until the real server has written a state whose look began after
# now (its `looked`): what that state says counts every act answered
# before this call, and what the switch said by then. The server writes
# one about every 100 ms; past 3 s the case $1 fails by name.
fresh_state() {
  local from
  from=$(now_ms)
  wait_state ".looked > ${from}" 3 || fail "$1: the real server wrote no state for 3 s"
}
if [[ ! -x "${door_driver}" ]]; then
  fail "real driver: no door-driver example at ${door_driver}"
else
  # The stand-in's connections that carry a stream (the access-log stream,
  # and a question in flight if any) are counted as closed by the remote
  # side when it stops: the counts before and after say how many.
  echo "real driver: growth's connections before its stand-in stops: $(growth_cx)"
  kill "${replica_pid[driver-growth]}" 2>/dev/null
  wait "${replica_pid[driver-growth]}" 2>/dev/null
  sleep 1
  echo "real driver: growth's connections after its stand-in stopped: $(growth_cx)"
  cat "${pki}/driver-growth.key" "${pki}/driver-growth.pem" >"${work}/driver-growth-bundle.pem"
  yq '.settings.atOnce = 3 | .settings.answerWithin = "5s" | .settings.callers += ["claims/triage-helper"]' \
    "${root}/fixtures/agents/files/release-helper.yaml" >"${work}/release-helper.yaml"
  "${door_driver}" --listen 127.0.0.3:9001 --team growth \
    --agent "${work}/release-helper.yaml" \
    --bundle "${work}/driver-growth-bundle.pem" --client-ca "${pki}/ca.pem" \
    --state "${real}/state.json" --switch "${work}/switch-growth" --routed "${out}/router/router.jsonl" \
    >"${real}/driver.log" 2>&1 &
  pids+=($!)
  listed_pod=$(token "${work}/pod-key.pem" https://agents.tenir-door.svc "${issuer}" system:serviceaccount:support:helpdesk)
  listed_actor=$(token "${work}/actor-key.pem" https://agents.tenir-door.svc https://idp.ate-system.svc \
    actor/support/nightly-triage--20261210t101500-1a2b)

  echo "-- real driver: Envoy's health check finds the real server and uses it while it serves"
  # The host may still be healthy from growth's stand-in, so the case waits
  # for the real server's own SERVING answer, then for the host.
  wait_state '.health_serving >= 1' 15 || fail "real driver: no health check reached the real server in 15 s"
  wait_growth healthy 15 || fail "real driver: 127.0.0.3 is not healthy 15 s after the real server started"
  echo "growth's host: $(growth_flags); the server's health answers: $(real_state '.health_serving') SERVING, $(real_state '.health_not_serving') NOT_SERVING"

  echo "-- real driver: a connection with no stream on it while the first request's agent answers, and the door's pings close nothing"
  # A worker of Envoy's opens its access-log stream to a driver at its first
  # log line, and logs a request when it completes. So from a worker's first
  # question to the driver until that request's log line, the connection
  # that carried the question carries no stream, and the door pings it every
  # 3 s; so does any connection whose log stream ended, until the next
  # line. A driver must take the door's pings on a connection with no
  # stream: a gRPC server with grpc-go's default
  # enforcement answers them with GOAWAY too_many_pings. Growth's stand-in
  # stopped, and its connections went with it (open 0 above): the real
  # server's first request opens the first connection to it, and its agent
  # answers after ${slow_ms} ms. Envoy's readouts, for the cluster, all its
  # workers: upstream_cx_active, the connections open; upstream_rq_active,
  # the streams open on them (a question is one, a worker's log stream one);
  # upstream_cx_destroy_remote, connections the driver's side closed;
  # upstream_cx_close_notify, those closed on a GOAWAY; http2.keepalive_timeout,
  # those closed for a PING unanswered within 2 s. Envoy counts no PING it
  # sent: that the door pings is the keepalive case's, above. Every half
  # second of the hold, from half a second after the router got the request
  # to half a second before its agent answers, at least one connection is
  # open and no stream is: every open connection has no stream. Over the
  # hold, none is closed by the server, by a GOAWAY or for a PING; the
  # request then answers 200 and its log line reaches the driver.
  remote_closed() { stat_of cluster.driver_growth.upstream_cx_destroy_remote; }
  local_closed() { stat_of cluster.driver_growth.upstream_cx_destroy_local; }
  goaways() { stat_of cluster.driver_growth.upstream_cx_close_notify; }
  ping_timeouts() { stat_of cluster.driver_growth.http2.keepalive_timeout; }
  open_now() { stat_of cluster.driver_growth.upstream_cx_active; }
  streams_now() { stat_of cluster.driver_growth.upstream_rq_active; }
  made_so_far() { stat_of cluster.driver_growth.upstream_cx_total; }
  # Every half second until the file $1 exists: the time, the connections
  # open and the streams open, from one read of Envoy's counts.
  growth_samples() {
    while [[ ! -e "$1" ]]; do
      admin /stats | awk -F': ' -v t="$(now_ms)" '
        $1 == "cluster.driver_growth.upstream_cx_active" { c = $2 }
        $1 == "cluster.driver_growth.upstream_rq_active" { r = $2 }
        END { print t, c + 0, r + 0 }'
      sleep 0.5
    done
  }
  slow_ms=9000
  echo "real driver: before the first request, growth's connections: $(growth_cx)"
  [[ "$(open_now)" -eq 0 ]] ||
    fail "real driver: a connection to growth's driver was open before its first request: the hold may show none fresh"
  closed_before=$(remote_closed)
  goaways_before=$(goaways)
  timeouts_before=$(ping_timeouts)
  logged_before=$(real_state '.log_lines')
  rm -f "${work}/held-answered"
  growth_samples "${work}/held-answered" >"${real}/held-samples.txt" &
  sampler_pid=$!
  expect 200 "real driver: helpdesk, session one, first, its agent answering after ${slow_ms} ms" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: one" -H "x-test-slow: ${slow_ms}" \
    "${door}/growth/release-helper/whoami"
  touch "${work}/held-answered"
  wait "${sampler_pid}"
  first_target=$(echoed '.headers["ate-target-actor"][0]')
  held_from=$(echoed '.ms')
  held=$(awk -v a="$((held_from + 500))" -v b="$((held_from + slow_ms - 500))" '
    $1 >= a && $1 <= b { n++; if (n == 1) { first = $1; open = $2 } last = $1
      if ($2 < open) open = $2; if ($3 > streams) streams = $3 }
    END { printf "%d %d %d %d\n", n, last - first, open, streams }' "${real}/held-samples.txt")
  read -r held_readings held_span held_fewest_open held_most_streams <<<"${held}"
  closed=$(($(remote_closed) - ${closed_before:-0}))
  goaway_closed=$(($(goaways) - ${goaways_before:-0}))
  echo "real driver: during the hold, ${held_readings} reading(s) over ${held_span} ms: at least" \
    "${held_fewest_open} connection(s) open and at most ${held_most_streams} stream(s); over it ${closed} closed by" \
    "the server, ${goaway_closed} on a GOAWAY, ping timeouts ${timeouts_before:-0} -> $(ping_timeouts)"
  [[ "${held_readings}" -ge 10 && "${held_span}" -ge 7000 ]] ||
    fail "real driver: ${held_readings} reading(s) over ${held_span} ms of the hold: too few to cover two pings"
  [[ "${held_fewest_open}" -ge 1 ]] || fail "real driver: no connection to the real driver was open through the hold"
  [[ "${held_most_streams}" -eq 0 ]] ||
    fail "real driver: a stream was open during the hold: the connection did not go without one"
  [[ "${closed}" -eq 0 && "${goaway_closed}" -eq 0 ]] ||
    fail "real driver: the real server closed a connection with no stream that the door pinged"
  [[ "$(ping_timeouts)" == "${timeouts_before}" ]] || fail "real driver: a ping to the real server went unanswered"
  wait_state ".log_lines > ${logged_before:-0}" 5 || fail "real driver: the held request's log line did not reach the driver"
  echo "real driver: its log line arrived; growth's connections after it: $(growth_cx)"

  echo "-- real driver: a listed caller calls twice with one Tenir-Session"
  expect 200 "real driver: helpdesk, session one, again" -H "Authorization: Bearer ${listed_pod}" \
    -H "Tenir-Session: one" "${door}/growth/release-helper/whoami"
  again_target=$(echoed '.headers["ate-target-actor"][0]')
  echo "real driver: the router got ${first_target}, then ${again_target}; actors created: $(real_state '.create_actor')"
  [[ "${first_target}" == '"growth/release-helper--'* ]] || fail "real driver: the target ${first_target} is not one of release-helper's sessions"
  [[ "${first_target}" == "${again_target}" ]] || fail "real driver: one session reached two actors"
  wait_state '.create_actor == 1' 2 || fail "real driver: $(real_state '.create_actor') actors created for one session"
  wait_state '.from_memory >= 1' 2 || fail "real driver: the second request was not answered from memory"

  echo "-- real driver: a second listed caller with the same session name gets its own actor"
  expect 200 "real driver: nightly-triage's run, session one" -H "Authorization: Bearer ${listed_actor}" \
    -H "Tenir-Session: one" "${door}/growth/release-helper/whoami"
  second_target=$(echoed '.headers["ate-target-actor"][0]')
  echo "real driver: the router got ${second_target}"
  [[ "${second_target}" == '"growth/release-helper--'* && "${second_target}" != "${first_target}" ]] ||
    fail "real driver: the second caller's session is ${second_target}"
  wait_state '.create_actor == 2' 2 || fail "real driver: $(real_state '.create_actor') actors created for two callers"

  echo "-- real driver: an unlisted caller gets 403, and no token gets the door's 401"
  # The requests refused from here to the case of the requests in flight,
  # each of which the access log reports and the driver never allowed.
  refused_sent=0
  before=$(routed)
  refused_sent=$((refused_sent + 1))
  expect 403 "real driver: helpdesk/portal, not listed" "${auth[@]}" -H "Tenir-Session: one" \
    "${door}/growth/release-helper/whoami"
  grep -q 'is not among the callers of release-helper' "${work}/body" || fail "real driver: the 403 is not the driver's"
  nothing_routed "${before}" "real driver: not listed"
  # state.json is written every 100 ms: the four questions so far must be
  # counted before the count is taken.
  wait_state '.checks == 4' 2 || fail "real driver: $(real_state '.checks') questions counted, not 4"
  asked=$(real_state '.checks')
  refused_sent=$((refused_sent + 1))
  expect 401 "real driver: no token" -H "Tenir-Session: one" "${door}/growth/release-helper/whoami"
  fresh_state "real driver: no token"
  [[ "$(real_state '.checks')" == "${asked}" ]] || fail "real driver: a request with no token reached the server"
  refused_sent=$((refused_sent + 1))
  expect 400 "real driver: helpdesk, no Tenir-Session" -H "Authorization: Bearer ${listed_pod}" \
    "${door}/growth/release-helper/whoami"
  refused_sent=$((refused_sent + 1))
  expect 501 "real driver: helpdesk, _tenir/suspend on the serving route, not offered" -X POST \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: one" "${door}/growth/release-helper/_tenir/suspend"
  grep -qF 'pod:tenir-runs-growth/tenir-scenario alone' "${work}/body" ||
    fail "real driver: the 501 for a suspend on the serving route does not say who may send it"
  nothing_routed "${before}" "real driver: refused requests"

  echo "-- real driver: the log lines arrive and the requests in flight return to zero"
  # Envoy flushes its gRPC access log every second.
  wait_state '.log_lines >= 7 and .in_flight == 0' 10 ||
    fail "real driver: $(real_state '.log_lines') log lines, $(real_state '.in_flight') in flight"
  echo "real driver: $(real_state '.allowed') allowed, $(real_state '.log_lines') log lines, $(real_state '.unmatched') unmatched of ${refused_sent} refused, $(real_state '.in_flight') in flight, at most $(real_state '.peak_in_flight') at once"
  [[ "$(real_state '.allowed')" -eq 3 ]] || fail "real driver: $(real_state '.allowed') questions allowed, not 3"
  # The requests were counted in flight, so their return to zero says
  # something, and the lines that matched none are the refused ones.
  [[ "$(real_state '.peak_in_flight')" -ge 1 ]] ||
    fail "real driver: no request was ever counted in flight ($(real_state '.peak_in_flight'))"
  [[ "$(real_state '.unmatched')" -eq "${refused_sent}" ]] ||
    fail "real driver: $(real_state '.unmatched') log lines matched no request, not the ${refused_sent} refused"

  echo "-- real driver: the door's pings close nothing on connections that carry the log streams"
  # The door pings each connection to a driver every 3 s. By
  # now each of Envoy's workers that asked the driver has logged a request,
  # so its connection carries its access-log stream; the first case of the
  # real driver showed a connection with no stream. The real server is left
  # 20 s with the door up, about six PINGs on each connection; only the
  # health checks, on their own connection, reach it. Each second Envoy's
  # readouts must show a connection open and at least as many streams open
  # as connections; over the wait none made, none closed by the server, no
  # PING unanswered.
  closed_before=$(remote_closed)
  timeouts_before=$(ping_timeouts)
  made_before=$(made_so_far)
  asked=$(real_state '.checks')
  echo "real driver: before the idle wait, growth's connections: $(growth_cx)"
  fewest_open=$(open_now)
  fewest_spare=$(($(streams_now) - fewest_open))
  for _ in $(seq 1 20); do
    sleep 1
    open=$(open_now)
    spare=$(($(streams_now) - ${open:-0}))
    [[ "${open:-0}" -lt "${fewest_open:-0}" ]] && fewest_open=${open:-0}
    [[ "${spare}" -lt "${fewest_spare}" ]] && fewest_spare=${spare}
  done
  made=$(($(made_so_far) - ${made_before:-0}))
  closed=$(($(remote_closed) - ${closed_before:-0}))
  echo "real driver: after 20 s idle, growth's connections: $(growth_cx)"
  echo "real driver: through the 20 s, at least ${fewest_open:-0} connection(s) open, never fewer streams open than" \
    "connections (fewest streams beyond them: ${fewest_spare}); ${made} made, ${closed} closed by the server," \
    "ping timeouts ${timeouts_before:-0} -> $(ping_timeouts)"
  [[ "$(real_state '.checks')" == "${asked}" ]] || fail "real driver: the idle wait was not idle"
  [[ "${fewest_open:-0}" -ge 1 ]] || fail "real driver: no connection to the real driver was open through the wait"
  [[ "${fewest_spare}" -ge 0 ]] ||
    fail "real driver: fewer streams than connections at a reading: a worker's log stream ended while the driver served"
  [[ "${made}" -eq 0 ]] || fail "real driver: ${made} new connection(s) made during the idle wait"
  [[ "${closed}" -eq 0 ]] || fail "real driver: the real server closed ${closed} connection(s) the door pinged"
  [[ "$(ping_timeouts)" == "${timeouts_before}" ]] || fail "real driver: a ping to the real server went unanswered"

  echo "-- real driver: a refusal of the driver's with Retry-After reaches the caller, in a fixed sentence"
  # Substrate answers UNAVAILABLE to every try of a find: the server's own
  # refusal of a passing condition, 503 with Retry-After (Answer::TryLater).
  echo busy >"${work}/switch-growth"
  fresh_state "real driver: Substrate busy"
  before=$(routed)
  expect 503 "real driver: helpdesk, a new session while Substrate is busy" -D "${work}/head" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: busy" "${door}/growth/release-helper/whoami"
  echo "real driver: retry-after '$(got_header retry-after)'"
  [[ "$(got_header retry-after)" == 2 ]] || fail "real driver: the driver's Retry-After did not reach the caller ($(got_header retry-after))"
  nothing_routed "${before}" "real driver: Substrate busy"
  # The fixed sentence, with the door's request id, and not Agent
  # Substrate's text; the driver's log has the cause under the same id.
  busy_id=$(sed -n 's/.*the driver'"'"'s log has the cause under the request id \([0-9a-f-]*\).*/\1/p' "${work}/body")
  echo "real driver: fixed sentence: request id '${busy_id}'"
  grep -qF "growth's session driver cannot answer now: try again later; the driver's log has the cause under the request id ${busy_id}" "${work}/body" ||
    fail "real driver: fixed sentence: the 503 is not the driver's fixed sentence"
  [[ -n "${busy_id}" ]] || fail "real driver: fixed sentence: the 503 names no request id"
  if grep -qF 'busy, as the switch says' "${work}/body"; then
    fail "real driver: fixed sentence: the 503 carries Agent Substrate's text"
  fi
  for _ in $(seq 1 20); do
    grep -qF "refused request ${busy_id} 503" "${real}/driver.log" && break
    sleep 0.1
  done
  grep -F "refused request ${busy_id} 503" "${real}/driver.log" ||
    fail "real driver: fixed sentence: the driver's log has no cause under the request id ${busy_id}"

  echo "-- real driver: room under atOnce, the quietest idle session is suspended for a new one"
  # release-helper runs with atOnce 3 here, and helpdesk's and
  # nightly-triage's sessions "one" hold two places: helpdesk's session
  # "two" takes the last, and "three" finds every place taken. Each running
  # session is idle, so the driver suspends the one quiet longest and gives
  # its place. The door-driver example resumes, in the stand-in Substrate,
  # the actor each request that reaches the stand-in router names, as Agent
  # Substrate's router does, so the suspend finds the actor running and
  # asks for it; what shows the room is that "three" gets in.
  expect 200 "real driver: atOnce, helpdesk, session two, the last place" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: two" "${door}/growth/release-helper/whoami"
  wait_state '.create_actor == 3' 2 || fail "real driver: atOnce: $(real_state '.create_actor') actors, not 3"
  expect 200 "real driver: room under atOnce, helpdesk, session three, a place made by a suspend" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: three" "${door}/growth/release-helper/whoami"
  wait_state '.create_actor == 4' 2 || fail "real driver: room under atOnce: $(real_state '.create_actor') actors, not 4"
  grep -F 'suspended session release-helper--' "${real}/driver.log" | grep -F '(Room)' ||
    fail "real driver: room under atOnce: the driver's log says no suspend to make room"

  echo "-- real driver: atOnce, with every running session busy, a session past it gets 503 with Retry-After"
  # Three requests whose agent answers after 6 s hold sessions one, two
  # and three in flight; none of the three places can be freed, so a
  # fourth session is refused, and no actor is created for it. The
  # driver's lines from here to the refusal are printed: which session it
  # suspended for which, and what it read of each running one.
  busy_from=$(($(wc -l <"${real}/driver.log") + 1))
  rm -f "${work}/busy-"*
  busy_pids=()
  for name in one two three; do
    curl -sk -o "${work}/busy-${name}.body" -w '%{http_code}' -H "Authorization: Bearer ${listed_pod}" \
      -H "Tenir-Session: ${name}" -H "x-test-slow: 6000" "${door}/growth/release-helper/whoami" \
      >"${work}/busy-${name}.code" &
    busy_pids+=($!)
    sleep 0.3
  done
  wait_state '.in_flight >= 3' 3 || fail "real driver: atOnce, busy: $(real_state '.in_flight') requests in flight, not 3"
  made_before=$(real_state '.create_actor')
  before=$(routed)
  expect 503 "real driver: atOnce, every session busy, helpdesk, session four" -D "${work}/head" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: four" "${door}/growth/release-helper/whoami"
  echo "real driver: atOnce, busy: retry-after '$(got_header retry-after)'"
  tail -n "+${busy_from}" "${real}/driver.log" | grep -F 'tenir session-driver:' | sed 's/^/real driver: atOnce, busy: /'
  grep -qF 'release-helper runs as many sessions as it may at once (3, its atOnce)' "${work}/body" ||
    fail "real driver: atOnce, busy: the 503 does not say the agent runs as many sessions as it may"
  [[ "$(got_header retry-after)" == 5 ]] ||
    fail "real driver: atOnce, busy: Retry-After is '$(got_header retry-after)', not 5"
  nothing_routed "${before}" "real driver: atOnce, busy"
  # Read once a state written after the answer has come, so that an actor
  # opened for "four" is counted.
  fresh_state "real driver: atOnce, busy"
  [[ "$(real_state '.create_actor')" == "${made_before}" ]] ||
    fail "real driver: atOnce, busy: an actor was created for a session refused before its open ($(real_state '.create_actor'))"
  for pid in "${busy_pids[@]}"; do wait "${pid}"; done
  for name in one two three; do
    [[ "$(cat "${work}/busy-${name}.code")" == 200 ]] ||
      fail "real driver: atOnce, busy: the held request of session ${name} got $(cat "${work}/busy-${name}.code")"
  done
  wait_state '.in_flight == 0' 5 || fail "real driver: atOnce, busy: $(real_state '.in_flight') still in flight"

  echo "-- real driver: room whose suspend outlasts the driver's wait: 503 with Retry-After inside the door's 3 s, and the retry finds the place"
  # Sessions one, two and three run, idle now, and take every place. The
  # stand-in's SuspendActor now takes 2.6 s: the driver waits for the
  # suspend that makes room for session four up to 2 s from the question's
  # arrival, then answers 503 with Retry-After itself, before the door's
  # 3 s deadline would answer its bare 503. The suspend goes on, and holds
  # the place it frees for four: the retry gets in with no other suspend.
  echo slow-suspend >"${work}/switch-growth"
  fresh_state "real driver: room past the wait"
  suspends_before=$(real_state '.suspend_actor')
  room_asked=$(date +%s.%N)
  expect 503 "real driver: room past the wait, helpdesk, session four" -D "${work}/head" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: four" "${door}/growth/release-helper/whoami"
  took=$(awk -v from="${room_asked}" -v to="$(date +%s.%N)" 'BEGIN { printf "%.3f", to - from }')
  echo "real driver: room past the wait: answered in ${took} s, retry-after '$(got_header retry-after)'"
  [[ "$(got_header retry-after)" == 2 ]] ||
    fail "real driver: room past the wait: Retry-After is '$(got_header retry-after)', not the driver's 2"
  grep -qF "growth's session driver cannot answer now: try again later" "${work}/body" ||
    fail "real driver: room past the wait: the 503 is not the driver's fixed sentence"
  awk -v took="${took}" 'BEGIN { exit !(took < 2.9) }' || fail "real driver: room past the wait: answered after ${took} s"
  sleep 2
  echo normal >"${work}/switch-growth"
  fresh_state "real driver: room past the wait"
  [[ "$(real_state '.suspend_actor')" == $((suspends_before + 1)) ]] ||
    fail "real driver: room past the wait: $(real_state '.suspend_actor') suspends, not $((suspends_before + 1))"
  expect 200 "real driver: room past the wait, helpdesk, session four again, the place held for it" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: four" "${door}/growth/release-helper/whoami"
  fresh_state "real driver: room past the wait"
  [[ "$(real_state '.suspend_actor')" == $((suspends_before + 1)) ]] ||
    fail "real driver: room past the wait: the retry made room again ($(real_state '.suspend_actor') suspends)"
  echo "-- real driver: a pod's token that lives over an hour, or is bound to no pod, gets 403"
  # The token itself passes the door's filter (signature, issuer, audience,
  # expiry); the driver reads its life and its binding from the claims the
  # door hands over, and refuses with words a caller can act on.
  before=$(routed)
  long_pod=$(token "${work}/pod-key.pem" https://agents.tenir-door.svc "${issuer}" system:serviceaccount:support:helpdesk 7200)
  expect 403 "real driver: token life, helpdesk, a token that lives two hours" \
    -H "Authorization: Bearer ${long_pod}" -H "Tenir-Session: one" "${door}/growth/release-helper/whoami"
  grep -qF "the API server's token lives 7200 s from its issue, and the door takes one that lives at most 3600 s" "${work}/body" ||
    fail "real driver: token life: the 403 for a two-hour token is not the driver's"
  unbound_pod=$(token "${work}/pod-key.pem" https://agents.tenir-door.svc "${issuer}" system:serviceaccount:support:helpdesk 600 unbound)
  expect 403 "real driver: token life, helpdesk, a token bound to no pod" \
    -H "Authorization: Bearer ${unbound_pod}" -H "Tenir-Session: one" "${door}/growth/release-helper/whoami"
  grep -qF "the API server's token is bound to no pod" "${work}/body" ||
    fail "real driver: token life: the 403 for a token bound to no pod is not the driver's"
  nothing_routed "${before}" "real driver: token life"

  expect 200 "real driver: atOnce, helpdesk, session one, its agent full" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: one" "${door}/growth/release-helper/whoami"
  [[ "$(echoed '.headers["ate-target-actor"][0]')" == "${first_target}" ]] ||
    fail "real driver: atOnce: session one reached $(echoed '.headers["ate-target-actor"][0]'), not ${first_target}"

  echo "-- real driver: a caller ends its session, and the name opens a new one"
  expect 200 "real driver: end, helpdesk, session end-me, opened" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: end-me" "${door}/growth/release-helper/whoami"
  end_target=$(echoed '.headers["ate-target-actor"][0]')
  # The counts once end-me's open is in them: a state written before its
  # answer would count one actor fewer.
  fresh_state "real driver: end"
  made_before=$(real_state '.create_actor')
  deleted_before=$(real_state '.delete_actor')
  before=$(routed)
  expect 204 "real driver: end, helpdesk, DELETE _tenir/session of end-me" -X DELETE \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: end-me" "${door}/growth/release-helper/_tenir/session"
  nothing_routed "${before}" "real driver: end"
  [[ ! -s "${work}/body" ]] || fail "real driver: end: the 204 has a body: $(head -c 200 "${work}/body")"
  wait_state ".delete_actor == $((deleted_before + 1))" 2 ||
    fail "real driver: end: $(real_state '.delete_actor') actors deleted, not $((deleted_before + 1))"
  expect 404 "real driver: end, helpdesk, DELETE again, no such session" -X DELETE \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: end-me" "${door}/growth/release-helper/_tenir/session"
  grep -qF 'there is no session of yours under this name to end' "${work}/body" ||
    fail "real driver: end: the 404 is not the driver's fixed sentence"
  expect 405 "real driver: end, helpdesk, GET on _tenir/session" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: end-me" "${door}/growth/release-helper/_tenir/session"
  expect 200 "real driver: end, helpdesk, session end-me again, a new session" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: end-me" "${door}/growth/release-helper/whoami"
  [[ "$(echoed '.headers["ate-target-actor"][0]')" == "${end_target}" ]] ||
    fail "real driver: end: the name reached $(echoed '.headers["ate-target-actor"][0]'), not its actor's name ${end_target}"
  wait_state ".create_actor == $((made_before + 1))" 2 ||
    fail "real driver: end: $(real_state '.create_actor') actors created, not $((made_before + 1)): the name did not open a new session"

  # The session the router got last, by its actor's name.
  last_actor() { jq -r '.headers["ate-target-actor"][0] // empty' "${work}/body" 2>/dev/null | sed 's|^growth/||'; }
  # Opens session $1 for helpdesk and returns once the stand-in reads its
  # actor running (its request resumed it), its actor in `opened`.
  running_session() {
    expect 200 "real driver: $2, helpdesk, session $1, opened" \
      -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: $1" "${door}/growth/release-helper/whoami"
    opened=$(last_actor)
    wait_state ".placed[\"${opened}\"][0] == \"running\"" 5 || fail "real driver: $2: ${opened} does not run"
  }
  # Saves session actor $1, helpdesk's session $2, through the driver, and
  # waits for the save; then sends the session a request, which the router
  # resumes it for, and returns once the stand-in reads it running. Nothing
  # resumes a session without a request.
  saved_session() {
    local saves
    saves=$(real_state '.suspend_actor')
    echo "save $1" >"${work}/switch-growth"
    wait_state ".suspend_actor > ${saves}" 5 || fail "real driver: $3: no save of $1"
    # The harness acts on a new content of the switch alone.
    echo normal >"${work}/switch-growth"
    sleep 2.5
    expect 200 "real driver: $3, helpdesk, session $2, after its save" \
      -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: $2" "${door}/growth/release-helper/whoami"
    wait_state ".placed[\"$1\"][0] == \"running\"" 5 || fail "real driver: $3: $1 does not run after its save"
  }
  # Asks the switch `$1 $2`, once, and returns once the server has read it.
  switch() { echo "$1 $2" >"${work}/switch-growth"; fresh_state "real driver: switch $1 $2"; }

  echo "-- real driver: the scenario account suspends its candidate session, its save outlasting the 3 s of every other route"
  # The team's scenario account opens a candidate session of release-helper
  # and its request resumes it. The stand-in's SuspendActor then takes
  # 4.5 s: the driver answers the scenario's suspend 204 once it is done,
  # and the door waits for that answer on this route alone
  # (SUSPEND_ANSWER_TIMEOUT, 30 s) where every other gives up at 3 s and
  # answers 503 no-driver. The next request resumes the session.
  scenario_pod=$(token "${work}/pod-key.pem" https://agents.tenir-door.svc "${issuer}" \
    system:serviceaccount:tenir-runs-growth:tenir-scenario)
  candidate="${door}/growth/release-helper/_candidate/v7c1d09aa"
  expect 200 "real driver: scenario suspend, the scenario account, candidate session susp, opened" \
    -H "Authorization: Bearer ${scenario_pod}" -H "Tenir-Session: susp" "${candidate}/whoami"
  suspending=$(jq -r '.headers["ate-target-actor"][0] // empty' "${work}/body" 2>/dev/null | sed 's|^growth/||')
  [[ "${suspending}" == release-helper--p* ]] || fail "real driver: scenario suspend: the candidate session is '${suspending}'"
  wait_state ".placed[\"${suspending}\"][0] == \"running\"" 5 || fail "real driver: scenario suspend: ${suspending} does not run"
  before=$(routed)
  expect 501 "real driver: scenario suspend, helpdesk, on the candidate route, not offered" -X POST \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: susp" "${candidate}/_tenir/suspend"
  expect 405 "real driver: scenario suspend, the scenario account, GET" \
    -H "Authorization: Bearer ${scenario_pod}" -H "Tenir-Session: susp" "${candidate}/_tenir/suspend"
  echo slower-suspend >"${work}/switch-growth"
  fresh_state "real driver: scenario suspend"
  suspends_before=$(real_state '.suspend_actor')
  asked=$(date +%s.%N)
  expect 204 "real driver: scenario suspend, the scenario account, POST _tenir/suspend of susp" -X POST \
    -H "Authorization: Bearer ${scenario_pod}" -H "Tenir-Session: susp" "${candidate}/_tenir/suspend"
  took=$(awk -v from="${asked}" -v to="$(date +%s.%N)" 'BEGIN { printf "%.3f", to - from }')
  echo "real driver: scenario suspend: answered 204 in ${took} s"
  echo normal >"${work}/switch-growth"
  [[ ! -s "${work}/body" ]] || fail "real driver: scenario suspend: the 204 has a body: $(head -c 200 "${work}/body")"
  awk -v took="${took}" 'BEGIN { exit !(took >= 4.4 && took < 27) }' ||
    fail "real driver: scenario suspend: answered after ${took} s, not once the 4.5 s save was done"
  nothing_routed "${before}" "real driver: scenario suspend"
  fresh_state "real driver: scenario suspend"
  [[ "$(real_state ".placed[\"${suspending}\"][0]")" == suspended ]] ||
    fail "real driver: scenario suspend: ${suspending} is $(real_state ".placed[\"${suspending}\"][0]") at the 204"
  [[ "$(real_state '.suspend_actor')" == $((suspends_before + 1)) ]] ||
    fail "real driver: scenario suspend: $(real_state '.suspend_actor') suspends, not $((suspends_before + 1))"
  expect 409 "real driver: scenario suspend, the scenario account, susp again, suspended already" -X POST \
    -H "Authorization: Bearer ${scenario_pod}" -H "Tenir-Session: susp" "${candidate}/_tenir/suspend"
  grep -qF 'suspended already' "${work}/body" || fail "real driver: scenario suspend: the 409 does not say why"
  expect 200 "real driver: scenario suspend, the scenario account, susp after its suspend" \
    -H "Authorization: Bearer ${scenario_pod}" -H "Tenir-Session: susp" "${candidate}/whoami"
  [[ "$(jq -r '.headers["ate-target-actor"][0] // empty' "${work}/body" 2>/dev/null)" == "growth/${suspending}" ]] ||
    fail "real driver: scenario suspend: the next request reached $(echoed '.headers["ate-target-actor"][0]')"
  wait_state ".placed[\"${suspending}\"][0] == \"running\"" 5 ||
    fail "real driver: scenario suspend: ${suspending} was not resumed by its next request"
  # Another spelling of the call reaches the driver by the route of the
  # other _tenir calls, whose 3 s the door keeps: with a 4.5 s save the
  # caller reads the door's 503 at 3 s, never a 204, and the suspend goes on.
  echo slower-suspend >"${work}/switch-growth"
  fresh_state "real driver: scenario suspend, another spelling"
  before=$(routed)
  asked=$(date +%s.%N)
  expect_no_driver "real driver: scenario suspend, another spelling of the call, its save past the door's 3 s" -X POST \
    -H "Authorization: Bearer ${scenario_pod}" -H "Tenir-Session: susp" "${candidate}/_tenir/SUSPEND"
  took=$(awk -v from="${asked}" -v to="$(date +%s.%N)" 'BEGIN { printf "%.3f", to - from }')
  echo "real driver: scenario suspend, another spelling: the door's 503 in ${took} s"
  awk -v took="${took}" 'BEGIN { exit !(took >= 2.9 && took < 4.4) }' ||
    fail "real driver: scenario suspend, another spelling: answered after ${took} s, not at the door's 3 s"
  nothing_routed "${before}" "real driver: scenario suspend, another spelling"
  wait_state ".placed[\"${suspending}\"][0] == \"suspended\"" 5 ||
    fail "real driver: scenario suspend, another spelling: the suspend did not go on after the door's 503"
  echo normal >"${work}/switch-growth"
  expect 409 "real driver: scenario suspend, another spelling, then the call again: suspended already" -X POST \
    -H "Authorization: Bearer ${scenario_pod}" -H "Tenir-Session: susp" "${candidate}/_tenir/suspend"
  expect 204 "real driver: scenario suspend, the scenario account, DELETE _tenir/session of susp" -X DELETE \
    -H "Authorization: Bearer ${scenario_pod}" -H "Tenir-Session: susp" "${candidate}/_tenir/session"

  echo "-- real driver: a crash before the first save is refused with a fixed sentence, and can be ended"
  # A session that never was saved has no durable snapshot: the driver
  # reverts nothing (no run on a real Agent Substrate reverted such a session) and leaves it crashed.
  running_session never-saved "crashed, no save"
  crashed=${opened}
  switch kill-sandbox "${crashed}"
  sleep 2.5
  before=$(routed)
  expect 503 "real driver: crashed, no save, helpdesk, session never-saved" -D "${work}/head" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: never-saved" "${door}/growth/release-helper/whoami"
  grep -qF 'this session has crashed before its first save' "${work}/body" ||
    fail "real driver: crashed, no save: the 503 is not the driver's fixed sentence"
  [[ -z "$(got_header retry-after)" ]] || fail "real driver: crashed, no save: the 503 carries Retry-After"
  nothing_routed "${before}" "real driver: crashed, no save"
  fresh_state "real driver: crashed, no save"
  [[ "$(real_state '.revert_actor')" == 0 ]] || fail "real driver: crashed, no save: $(real_state '.revert_actor') reverts"
  expect 204 "real driver: crashed, no save, helpdesk, DELETE _tenir/session of never-saved" -X DELETE \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: never-saved" "${door}/growth/release-helper/_tenir/session"
  expect 200 "real driver: crashed, no save, helpdesk, session never-saved again, a new session" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: never-saved" "${door}/growth/release-helper/whoami"

  echo "-- real driver: a crashed session is reverted to its last save, and its answers say Tenir-Session-Restored"
  # Fails without the revert: the request is refused 503 with the crash's
  # sentence, as before this slice, and nothing is reverted.
  running_session crash-me "crash reverted"
  restored=${opened}
  saved_session "${restored}" crash-me "crash reverted"
  switch kill-sandbox "${restored}"
  wait_state '.revert_actor == 1' 5 || fail "real driver: crash reverted: $(real_state '.revert_actor') reverts, not 1"
  expect 200 "real driver: crash reverted, helpdesk, session crash-me" -D "${work}/head" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: crash-me" "${door}/growth/release-helper/whoami"
  echo "real driver: crash reverted: tenir-session-restored '$(got_header tenir-session-restored)'"
  [[ "$(got_header tenir-session-restored)" =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$ ]] ||
    fail "real driver: crash reverted: no Tenir-Session-Restored with the save's time"
  for _ in $(seq 30); do
    grep -qF "reverted session ${restored}" "${real}/driver.log" && break
    sleep 0.1
  done
  grep -F "reverted session ${restored}" "${real}/driver.log" || fail "real driver: crash reverted: the driver's log says no revert"

  echo "-- real driver: an agent cannot say Tenir-Session-Restored; the header a caller reads is the driver's alone"
  # The router's stand-in sets `tenir-session-restored: 1999-01-01T00:00:00Z`
  # on the agent's answer, with a marker. The door drops the agent's header:
  # a session never reverted reads none, and the reverted one reads the
  # driver's time alone. Fails without the door's removal: the agent's 1999
  # reaches the caller.
  driver_said=$(got_header tenir-session-restored)
  expect 200 "real driver: agent's restored header, helpdesk, session crash-me, the agent says restored" -D "${work}/head" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: crash-me" -H "x-test-restored: 1" \
    "${door}/growth/release-helper/whoami"
  [[ "$(got_header x-test-restored-sent-by-agent)" == 1 ]] || fail "real driver: agent's restored header: the agent's answer did not come"
  echo "real driver: agent's restored header: a reverted session reads '$(got_header tenir-session-restored)'"
  [[ "$(got_header tenir-session-restored)" == "${driver_said}" ]] ||
    fail "real driver: agent's restored header: a reverted session reads '$(got_header tenir-session-restored)', not the driver's '${driver_said}' alone"
  running_session never-reverted "agent's restored header"
  expect 200 "real driver: agent's restored header, helpdesk, session never-reverted, the agent says restored" -D "${work}/head" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: never-reverted" -H "x-test-restored: 1" \
    "${door}/growth/release-helper/whoami"
  [[ "$(got_header x-test-restored-sent-by-agent)" == 1 ]] || fail "real driver: agent's restored header: the agent's answer did not come"
  [[ -z "$(got_header tenir-session-restored)" ]] ||
    fail "real driver: agent's restored header: a session never reverted reads '$(got_header tenir-session-restored)'"

  echo "-- real driver: a process that answers nothing to two requests in a row is put back to its last save; the agent's own 503 twice is not"
  # The router's stand-in answers as Agent Substrate's router does for a
  # process that exited (seen on a real Agent Substrate): 503 with Envoy's
  # words for a connection terminated before any answer, written by the
  # router itself, so with no x-envoy-upstream-service-time. With
  # `x-test-dead-process: agent` the agent's own process sends the very
  # same answer, and the router marks it as an actor's, with that header.
  # Twice the agent's own reverts nothing; twice the router's own, the
  # second request let in more than a second after the first's 503, reverts
  # the session to its last save, and the next request reads
  # Tenir-Session-Restored. Fails when the door's log does not tell the two
  # apart, or when the driver does not act on the router's.
  running_session dead "dead process"
  dead=${opened}
  saved_session "${dead}" dead "dead process"
  reverts=$(real_state '.revert_actor')
  for try in 1 2; do
    expect 503 "real driver: dead process, helpdesk, session dead, the agent's own 503, try ${try}" -D "${work}/head" \
      -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: dead" -H "x-test-dead-process: agent" \
      "${door}/growth/release-helper/whoami"
    grep -qF 'reset reason: connection termination' "${work}/body" || fail "real driver: dead process: the agent's 503 does not carry the router's words"
    sleep 1.5
  done
  # Past the door's batch of log lines and the driver's wait for late ones.
  sleep 4
  [[ "$(real_state '.revert_actor')" == "${reverts}" ]] ||
    fail "real driver: dead process: $(real_state '.revert_actor') reverts, not ${reverts}: the agent's own 503 was taken as a dead process"
  own_lines=$(grep -F "the door answered 503 for session ${dead}," "${real}/driver.log" | grep -cF "an answer of the agent's own process" || true)
  echo "real driver: dead process: the driver's lines for the agent's own 503: ${own_lines}"
  [[ "${own_lines}" -ge 2 ]] || fail "real driver: dead process: the driver's log does not say the agent's own 503s were its own"
  switch kill-process "${dead}"
  first_at=0
  for try in 1 2; do
    [[ "${try}" == 1 ]] && first_at=$(now_ms)
    expect 503 "real driver: dead process, helpdesk, session dead, the router's own 503, try ${try}" -D "${work}/head" \
      -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: dead" -H "x-test-dead-process: 1" \
      "${door}/growth/release-helper/whoami"
    grep -qF 'reset reason: connection termination' "${work}/body" || fail "real driver: dead process: the 503 is not the router's"
    [[ -z "$(got_header tenir-session-restored)" ]] || fail "real driver: dead process: the 503 says Tenir-Session-Restored"
    [[ "${try}" == 1 ]] && sleep 1.5
  done
  wait_state ".revert_actor == $((reverts + 1))" 10 ||
    fail "real driver: dead process: $(real_state '.revert_actor') reverts, not $((reverts + 1)), 10 s after the second request"
  echo "real driver: dead process: reverted $(( $(now_ms) - first_at )) ms after the first request"
  wait_state ".placed[\"${dead}\"][0] == \"suspended\"" 5 ||
    fail "real driver: dead process: ${dead} is $(real_state ".placed[\"${dead}\"][0]") after its revert, not suspended"
  for _ in $(seq 30); do
    grep -qF "reverted session ${dead} for a dead process" "${real}/driver.log" && break
    sleep 0.1
  done
  grep -F "session ${dead}" "${real}/driver.log" | grep -E 'the door answered 503|revert' || true
  grep -qF "reverted session ${dead} for a dead process" "${real}/driver.log" ||
    fail "real driver: dead process: the driver's log says no revert for a dead process"
  grep -F "the door answered 503 for session ${dead}," "${real}/driver.log" | grep -qF 'x-envoy-upstream-service-time none' ||
    fail "real driver: dead process: the driver's line does not say the router's reply had no x-envoy-upstream-service-time"
  expect 200 "real driver: dead process, helpdesk, session dead, after its revert" -D "${work}/head" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: dead" "${door}/growth/release-helper/whoami"
  echo "real driver: dead process: tenir-session-restored '$(got_header tenir-session-restored)'"
  [[ "$(got_header tenir-session-restored)" =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$ ]] ||
    fail "real driver: dead process: no Tenir-Session-Restored with the save's time after the revert"
  expect 204 "real driver: dead process, helpdesk, DELETE _tenir/session of dead" -X DELETE \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: dead" "${door}/growth/release-helper/_tenir/session"

  echo "-- real driver: the router's own 503 in other words makes the driver read the session again; the agent's own does not"
  # Agent Substrate's router refuses a request for a session it reads
  # crashed itself, with its own words and no x-envoy-upstream-service-time.
  # The driver reads such a session again at once, and reverts it for the
  # crash if Agent Substrate reads it crashed (the crate's tests show the
  # revert). Here the session runs: the read changes nothing. The agent's
  # own 503 in the same words, which the router marks as an actor's, reads
  # nothing. Fails when the door's log does not tell the two apart.
  running_session looked "router's refusal"
  looked=${opened}
  expect 503 "real driver: router's refusal, helpdesk, session looked, the agent's own" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: looked" -H "x-test-router-refuses: agent" \
    "${door}/growth/release-helper/whoami"
  sleep 3
  if grep -F "read session ${looked} again" "${real}/driver.log"; then
    fail "real driver: router's refusal: the agent's own 503 made the driver read the session"
  fi
  reverts=$(real_state '.revert_actor')
  expect 503 "real driver: router's refusal, helpdesk, session looked, the router's own" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: looked" -H "x-test-router-refuses: 1" \
    "${door}/growth/release-helper/whoami"
  grep -qF 'ACTOR_STATE_CRASHED' "${work}/body" || fail "real driver: router's refusal: the 503 is not the router's words"
  for _ in $(seq 50); do
    grep -qF "read session ${looked} again after the router's own 503 for it" "${real}/driver.log" && break
    sleep 0.1
  done
  grep -F "read session ${looked} again after the router's own 503 for it" "${real}/driver.log" ||
    fail "real driver: router's refusal: the driver did not read the session again"
  grep -F "read session ${looked} again after the router's own 503 for it" "${real}/driver.log" | grep -qF 'reads it running' ||
    fail "real driver: router's refusal: the read did not find the session running"
  [[ "$(real_state '.revert_actor')" == "${reverts}" ]] ||
    fail "real driver: router's refusal: a session read running was reverted"
  expect 204 "real driver: router's refusal, helpdesk, DELETE _tenir/session of looked" -X DELETE \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: looked" "${door}/growth/release-helper/_tenir/session"

  echo "-- real driver: a draining worker's sessions are suspended, and the next request resumes them on the other worker"
  # Every session so far runs on w1, the stand-in's first worker with room.
  # Marked draining, as a worker pod's deletion marks it, w1's
  # sessions are suspended synchronously at their first moment without a
  # request in flight; the next request resumes the session on w2. Fails
  # without the change: nothing suspends them.
  running_session moving "drain"
  moving=${opened}
  [[ "$(real_state ".placed[\"${moving}\"][1]")" == w1 ]] || fail "real driver: drain: ${moving} is not on w1"
  drained_at=$(now_ms)
  switch drain w1
  wait_state ".placed[\"${moving}\"][0] == \"suspended\"" 10 ||
    fail "real driver: drain: ${moving} is $(real_state ".placed[\"${moving}\"][0]") 10 s after its worker drained"
  echo "real driver: drain: ${moving} suspended $(( $(now_ms) - drained_at )) ms after its worker was marked"
  # The stand-in reads the actor suspended as the call ends; the driver
  # writes its line once the call has returned.
  for _ in $(seq 30); do
    grep -qF "suspended session ${moving} (Draining)" "${real}/driver.log" && break
    sleep 0.1
  done
  grep -F "suspended session ${moving} (Draining)" "${real}/driver.log" || fail "real driver: drain: the driver's log says no drain suspend"
  expect 200 "real driver: drain, helpdesk, session moving, after the drain" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: moving" "${door}/growth/release-helper/whoami"
  wait_state ".placed[\"${moving}\"][1] == \"w2\"" 5 ||
    fail "real driver: drain: ${moving} resumed on '$(real_state ".placed[\"${moving}\"][1]")', not w2"
  # The cases above leave their sessions taking places of atOnce; their
  # callers end them, so that the cases below start with places free.
  for name in never-saved crash-me never-reverted dead moving; do
    code=$(curl -sk -o /dev/null -w '%{http_code}' -X DELETE -H "Authorization: Bearer ${listed_pod}" \
      -H "Tenir-Session: ${name}" "${door}/growth/release-helper/_tenir/session")
    echo "real driver: faults: helpdesk ends session ${name}: ${code}"
    [[ "${code}" == 204 || "${code}" == 404 ]] || fail "real driver: faults: the end of session ${name} got ${code}"
  done

  echo "-- real driver: an agent whose file the driver has not read is try later, and one it knows gone is 404"
  # The switch makes release-helper an agent the driver serves no file of:
  # `unread`, one a ConfigMap names and whose file it has not taken, as
  # after a restart with a file it cannot read or before the pass that reads
  # a new agent's file; `gone`, one that no ConfigMap names.
  echo unread >"${work}/switch-growth"
  fresh_state "real driver: not read yet"
  before=$(routed)
  expect 503 "real driver: not read yet, helpdesk, session one" -D "${work}/head" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: one" "${door}/growth/release-helper/whoami"
  unread_id=$(sed -n 's/.*the driver'"'"'s log has the cause under the request id \([0-9a-f-]*\).*/\1/p' "${work}/body")
  echo "real driver: not read yet: retry-after '$(got_header retry-after)', request id '${unread_id}'"
  grep -qF "growth's session driver has not read this agent's file: try again later; the driver's log has the cause under the request id ${unread_id}" "${work}/body" ||
    fail "real driver: not read yet: the 503 is not the driver's fixed sentence"
  [[ -n "${unread_id}" ]] || fail "real driver: not read yet: the 503 names no request id"
  [[ "$(got_header retry-after)" == 2 ]] || fail "real driver: not read yet: retry-after '$(got_header retry-after)', not 2"
  nothing_routed "${before}" "real driver: not read yet"
  echo gone >"${work}/switch-growth"
  fresh_state "real driver: gone"
  expect 404 "real driver: gone, helpdesk, session one" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: one" "${door}/growth/release-helper/whoami"
  grep -qF "growth's session driver serves no agent release-helper" "${work}/body" ||
    fail "real driver: gone: the 404 is not the driver's"
  : >"${work}/switch-growth"
  fresh_state "real driver: read again"
  expect 200 "real driver: read again, helpdesk, a new session" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: read-again" "${door}/growth/release-helper/whoami"

  echo "-- real driver: with a slow Agent Substrate, a new session's find goes on past the door's deadline and a retry gets in"
  # The switch makes each GetActor of the stand-in Substrate take 3.5 s and
  # each GetActorEgressPolicy 1 s: the find of a session the server does not
  # hold outlasts the door's 3 s alone. The door answers without the driver
  # itself; the find, and the open after it, go on, and the caller's
  # retries, each after the retry-after it was given, get in once they end.
  echo slow-reads >"${work}/switch-growth"
  fresh_state "real driver: slow reads"
  made_before=$(real_state '.create_actor')
  t0=$(now_ms)
  expect_no_driver "real driver: door's answer without the driver: a new session while Substrate is slow" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: slow-reads" "${door}/growth/release-helper/whoami"
  tries=1
  got=503
  while [[ "${got}" != 200 && $(($(now_ms) - t0)) -lt 40000 ]]; do
    retry=$(got_header retry-after)
    sleep "${retry:-2}"
    tries=$((tries + 1))
    got=$(curl -sk -o "${work}/body" -D "${work}/head" -w '%{http_code}' -H "Authorization: Bearer ${listed_pod}" \
      -H "Tenir-Session: slow-reads" "${door}/growth/release-helper/whoami")
    echo "real driver: slow reads: try ${tries} at $(($(now_ms) - t0)) ms: ${got} tenir-door-refusal '$(got_header tenir-door-refusal)'"
    if [[ "${got}" == 503 && "$(got_header tenir-door-refusal)" != no-driver ]]; then
      fail "real driver: slow reads: try ${tries} is a 503 that is not the door's answer without the driver"
    fi
  done
  echo "real driver: slow reads: the session answered ${got} on try ${tries}, $(($(now_ms) - t0)) ms after the first; actors created $(real_state '.create_actor')"
  [[ "${got}" == 200 ]] || fail "real driver: slow reads: no retry got in within 40 s: each try started the find again"
  fresh_state "real driver: slow reads"
  [[ "$(real_state '.create_actor')" -eq $((made_before + 1)) ]] ||
    fail "real driver: slow reads: $(real_state '.create_actor') actors created, not $((made_before + 1))"
  : >"${work}/switch-growth"
  fresh_state "real driver: slow reads"

  echo "-- real driver: an agent's session that the file lists gets a session of its own; one it does not list gets the driver's 403"
  # Agent Substrate names an agent's session <agent>--<20 hex>, and its
  # token says so. The driver reads the workload before the last "--" and
  # admits claims/triage-helper, which the file lists here, as it admits a
  # task's run; claims/other-helper it refuses in its own words.
  made_before=$(real_state '.create_actor')
  listed_session=$(token "${work}/actor-key.pem" https://agents.tenir-door.svc https://idp.ate-system.svc \
    actor/claims/triage-helper--0123456789abcdef0123)
  expect 200 "real driver: triage-helper's session, session one" -H "Authorization: Bearer ${listed_session}" \
    -H "Tenir-Session: one" "${door}/growth/release-helper/whoami"
  session_target=$(echoed '.headers["ate-target-actor"][0]')
  echo "real driver: the router got ${session_target} for triage-helper's session"
  [[ "${session_target}" == '"growth/release-helper--'* && "${session_target}" != "${first_target}" &&
    "${session_target}" != "${second_target}" ]] ||
    fail "real driver: triage-helper's session reached ${session_target}, not a session of its own"
  fresh_state "real driver: triage-helper's session"
  [[ "$(real_state '.create_actor')" -eq $((made_before + 1)) ]] ||
    fail "real driver: triage-helper's session: $(real_state '.create_actor') actors created, not $((made_before + 1))"
  unlisted_session=$(token "${work}/actor-key.pem" https://agents.tenir-door.svc https://idp.ate-system.svc \
    actor/claims/other-helper--0123456789abcdef0123)
  before=$(routed)
  expect 403 "real driver: other-helper's session, not listed" -H "Authorization: Bearer ${unlisted_session}" \
    -H "Tenir-Session: one" "${door}/growth/release-helper/whoami"
  grep -qF 'claims/other-helper is not among the callers of release-helper' "${work}/body" ||
    fail "real driver: other-helper's session: the 403 is not the driver's: $(head -c 200 "${work}/body")"
  nothing_routed "${before}" "real driver: other-helper's session"

  echo "-- real driver: a session saved on one version moves to the version marked to move everyone, and resumes there with what it kept"
  # New sessions get v9e3b2f10, and both versions keep /data and /cache.
  # A session that wrote a note is saved there; then the agent's file
  # gives new sessions v7c1d09aa and marks it "move everyone", as a pass
  # serves a changed ConfigMap. The server's sweep points the suspended
  # session at v7c1d09aa's template, and the next request resumes it there,
  # with the note it kept. Fails without the move: it stays on v9e3b2f10.
  from_template=$(yq -r '.templates[] | select(.version == "v9e3b2f10") | .name' "${work}/release-helper.yaml")
  to_template=$(yq -r '.templates[] | select(.version == "v7c1d09aa") | .name' "${work}/release-helper.yaml")
  running_session move-me "move everyone"
  moved=${opened}
  [[ "$(real_state ".templates_of[\"${moved}\"]")" == "${from_template}" ]] ||
    fail "real driver: move everyone: ${moved} is on $(real_state ".templates_of[\"${moved}\"]"), not ${from_template}"
  switch note "${moved}"
  wait_state ".notes[\"${moved}\"] == \"kept before the move\"" 5 || fail "real driver: move everyone: no note in ${moved}"
  saves=$(real_state '.suspend_actor')
  switch save "${moved}"
  wait_state ".suspend_actor > ${saves} and .placed[\"${moved}\"][0] == \"suspended\"" 5 ||
    fail "real driver: move everyone: ${moved} was not saved"
  [[ "$(real_state ".templates_of[\"${moved}\"]")" == "${from_template}" ]] ||
    fail "real driver: move everyone: ${moved} left ${from_template} before the mark"
  yq '.settings.newSessions = "v7c1d09aa" | .settings.moveEveryone = "v7c1d09aa"' "${work}/release-helper.yaml" \
    >"${work}/release-helper-move.yaml"
  switch file "${work}/release-helper-move.yaml"
  wait_state ".templates_of[\"${moved}\"] == \"${to_template}\"" 5 ||
    fail "real driver: move everyone: ${moved} is on $(real_state ".templates_of[\"${moved}\"]") 5 s after the mark, not ${to_template}"
  [[ "$(real_state ".placed[\"${moved}\"][0]")" == suspended ]] ||
    fail "real driver: move everyone: ${moved} is $(real_state ".placed[\"${moved}\"][0]") after its move, not suspended"
  expect 200 "real driver: move everyone, helpdesk, session move-me, after the move" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: move-me" "${door}/growth/release-helper/whoami"
  [[ "$(last_actor)" == "${moved}" ]] || fail "real driver: move everyone: the request reached $(last_actor), not ${moved}"
  wait_state ".placed[\"${moved}\"][0] == \"running\"" 5 || fail "real driver: move everyone: ${moved} does not run after its move"
  echo "real driver: move everyone: ${moved} runs on $(real_state ".templates_of[\"${moved}\"]"), keeping '$(real_state ".notes[\"${moved}\"]")'; UpdateActor calls: $(real_state '.update_actor')"
  [[ "$(real_state ".templates_of[\"${moved}\"]")" == "${to_template}" ]] || fail "real driver: move everyone: ${moved} resumed off ${to_template}"
  [[ "$(real_state ".notes[\"${moved}\"]")" == "kept before the move" ]] || fail "real driver: move everyone: ${moved} lost its note"
  grep -F "moved session ${moved} from version v9e3b2f10 to version v7c1d09aa" "${real}/driver.log" ||
    fail "real driver: move everyone: the driver's log says no move of ${moved}"

  echo "-- real driver: a retiring agent's sessions end, a running one too, then its templates go"
  # The agent's file now carries the retire mark: the pass ends every
  # session of the agent, then deletes its templates, and says once that
  # nothing is left. A new session is refused 404, as for a retiring agent
  # before. Fails without the retire: the sessions stay.
  [[ "$(real_state ".placed[\"${moved}\"][0]")" == running ]] || fail "real driver: retire: ${moved} does not run before the mark"
  echo "real driver: retire: before the mark, sessions $(real_state '.actors | length'), templates $(real_state '.templates | length')"
  yq '.retire = true' "${work}/release-helper-move.yaml" >"${work}/release-helper-retire.yaml"
  switch file "${work}/release-helper-retire.yaml"
  wait_state '(.actors | length) == 0 and (.templates | length) == 0' 10 ||
    fail "real driver: retire: $(real_state '.actors | length') session(s) and $(real_state '.templates | length') template(s) left 10 s after the mark"
  for _ in $(seq 30); do
    grep -qF "agent release-helper is retired" "${real}/driver.log" && break
    sleep 0.1
  done
  grep -F "agent release-helper is retired" "${real}/driver.log" || fail "real driver: retire: the driver's log does not say the agent retired"
  expect 404 "real driver: retire, helpdesk, a new session of a retiring agent" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: after-retire" "${door}/growth/release-helper/whoami"

  echo "-- real driver: a client without the door's certificate cannot ask"
  grpc_probe() {
    curl -s --http2 -m 5 -o /dev/null -w '%{http_code}' --cacert "${pki}/ca.pem" \
      --resolve session-driver.tenir-runs-growth.svc:9001:127.0.0.3 \
      -H 'content-type: application/grpc' -H 'te: trailers' --data-binary @/dev/null "$@" \
      https://session-driver.tenir-runs-growth.svc:9001/grpc.health.v1.Health/Check
  }
  with_door=$(grpc_probe --cert "${pki}/client.pem" --key "${pki}/client.key")
  without=$(grpc_probe)
  no_uri=$(grpc_probe --cert "${pki}/driver-claims.pem" --key "${pki}/driver-claims.key")
  other=$(grpc_probe --cert "${pki}/other-identity.pem" --key "${pki}/other-identity.key")
  echo "real driver: with the door's certificate ${with_door}, with none ${without}, with one of the same CA and no URI ${no_uri}, with one of the same CA for spiffe://cluster.local/ns/other/sa/door ${other}"
  [[ "${with_door}" == 200 ]] || fail "real driver: the door's certificate was refused"
  [[ "${without}" == 000 ]] || fail "real driver: a client with no certificate got an answer"
  [[ "${no_uri}" == 000 ]] || fail "real driver: a client with no URI name got an answer"
  [[ "${other}" == 000 ]] || fail "real driver: a client with another identity got an answer"

  echo "-- real driver: a switch stops the real server serving, and the door refuses the team"
  # While it serves, the door's connections to it carry the access-log
  # streams: Envoy counts them among the streams open.
  echo "real driver: growth's connections while it serves: $(growth_cx)"
  streams_serving=$(stat_of cluster.driver_growth.upstream_rq_active)
  open_serving=$(open_now)
  local_before=$(local_closed)
  remote_before=$(remote_closed)
  goaways_before=$(goaways)
  [[ "${streams_serving:-0}" -ge 1 ]] ||
    fail "real driver: Envoy counts ${streams_serving:-0} stream(s) open to the serving driver, not its access-log stream"
  stopped_at=$(now_ms)
  echo stop >"${work}/switch-growth"
  wait_growth unhealthy 5 || fail "real driver: 127.0.0.3 is still healthy 5 s after the server stopped serving"
  echo "real driver: unhealthy $(($(now_ms) - stopped_at)) ms after the switch; log streams ended: $(real_state '.streams_ended')"
  # The driver ended its log streams, and Envoy 1.39.5 drains a host's
  # connections when its health check fails (ClusterManagerImpl::
  # onHostHealthFailure, DrainExistingConnections): it closes the idle ones
  # itself, the server closes none and sends no GOAWAY.
  closed_at=""
  for _ in $(seq 1 50); do
    [[ "$(open_now)" -eq 0 ]] && { closed_at=$(($(now_ms) - stopped_at)); break; }
    sleep 0.1
  done
  echo "real driver: after it stepped down, growth's connections: $(growth_cx); the door closed" \
    "$(($(local_closed) - ${local_before:-0})) of the ${open_serving:-0} open ${closed_at:+within ${closed_at} ms of the switch}," \
    "the server $(($(remote_closed) - ${remote_before:-0})), by GOAWAY $(($(goaways) - ${goaways_before:-0}))"
  [[ -n "${closed_at}" ]] || fail "real driver: a connection to the stepped-down driver stayed open after its log streams ended"
  [[ "$(($(local_closed) - ${local_before:-0}))" -eq "${open_serving:-0}" ]] ||
    fail "real driver: the door did not close the connections to the stepped-down driver itself"
  [[ "$(remote_closed)" == "${remote_before}" && "$(goaways)" == "${goaways_before}" ]] ||
    fail "real driver: the stepped-down driver closed a connection the door held"
  wait_state '.serving == false' 2 || fail "real driver: the server still says it serves"
  asked=$(real_state '.checks')
  before=$(routed)
  expect_no_driver "real driver: door's answer without the driver: helpdesk, session one, no replica serves" \
    -H "Authorization: Bearer ${listed_pod}" -H "Tenir-Session: one" "${door}/growth/release-helper/whoami"
  expect_no_driver "real driver: door's answer without the driver: a scenario's suspend, no replica serves" -X POST \
    -H "Authorization: Bearer ${scenario_pod}" -H "Tenir-Session: susp" "${door}/growth/release-helper/_candidate/v7c1d09aa/_tenir/suspend"
  nothing_routed "${before}" "real driver: stopped"
  fresh_state "real driver: stopped"
  [[ "$(real_state '.checks')" == "${asked}" ]] || fail "real driver: a question reached the stopped server"
  [[ "$(real_state '.streams_ended')" -ge 1 ]] || fail "real driver: the access log's stream was not ended at the stop"

  cp "${real}/state.json" "${real}/state-at-the-end.json"
  echo "real driver: its state at the end: $(cat "${real}/state-at-the-end.json")"
fi

echo "-- the door's stop: Envoy drains, and a request in flight longer than the least wait finishes"
# The envoy container's pre-stop, as the snapshot renders it, run in Envoy's
# own container as the kubelet runs it when the pod is deleted; the kubelet
# sends SIGTERM once it ends. A request is under way when the stop begins,
# its agent answering after 14 s, longer than the least wait. It must finish, 200, before the pre-stop ends; a request sent during
# the drain is answered, with connection: close, so its caller moves on; and
# the pre-stop ends once nothing is in flight, not at its bound. A pre-stop
# that is the kubelet's sleep alone, as the door's once was, is followed by SIGTERM
# after its seconds.
stop_long_ms=14000
answer driver-claims SERVING
answer driver-claims-b NOT_SERVING
wait_flags 127.0.0.2 healthy 5 || fail "stop: 127.0.0.2 is not healthy 5 s after it serves"
sleep 1
stop_kind=$(yq 'select(.kind == "Deployment") | .spec.template.spec.containers[] | select(.name == "envoy") |
  .lifecycle.preStop | keys | .[0]' "${work}/door.yaml")
grace=$(yq 'select(.kind == "Deployment") | .spec.template.spec.terminationGracePeriodSeconds' "${work}/door.yaml")
echo "stop: the envoy container's pre-stop is ${stop_kind}; the pod's grace period ${grace} s"
(
  curl -sk -m 60 -o "${work}/stop-long.body" -w '%{http_code}' "${auth[@]}" -H "x-test-answer: own" \
    -H "x-test-slow: ${stop_long_ms}" "${door}/claims/triage-helper/stop-long" >"${work}/stop-long.code"
  now_ms >"${work}/stop-long.done"
) &
stop_long=$!
sleep 1
stop_began=$(now_ms)
case "${stop_kind}" in
  exec)
    [[ "$(yq 'select(.kind == "Deployment") | .spec.template.spec.containers[] | select(.name == "envoy") |
      .lifecycle.preStop.exec.command[0:2] | join(" ")' "${work}/door.yaml")" == "/bin/bash -c" ]] ||
      fail "stop: the pre-stop is not a bash script"
    yq 'select(.kind == "Deployment") | .spec.template.spec.containers[] | select(.name == "envoy") |
      .lifecycle.preStop.exec.command[2]' "${work}/door.yaml" >"${work}/stop.sh"
    echo "stop: the pre-stop's script:"
    cat "${work}/stop.sh"
    (
      docker exec door-envoy /bin/bash -c "$(cat "${work}/stop.sh")" >"${out}/stop.log" 2>&1
      echo $? >"${work}/stop.exit"
      now_ms >"${work}/stop.done"
    ) &
    ;;
  sleep)
    seconds=$(yq 'select(.kind == "Deployment") | .spec.template.spec.containers[] | select(.name == "envoy") |
      .lifecycle.preStop.sleep.seconds' "${work}/door.yaml")
    ( sleep "${seconds}"; echo 0 >"${work}/stop.exit"; now_ms >"${work}/stop.done" ) &
    ;;
  *) fail "stop: a pre-stop of kind '${stop_kind}'" ;;
esac
stop_pid=$!
sleep 2
# A request sent during the drain, on a connection of its own.
door_refusal_expected=""
expect 200 "stop: a request sent during the drain" "${auth[@]}" -H "x-test-answer: own" \
  "${door}/claims/triage-helper/stop-during"
echo "stop: the request sent during the drain got connection '$(got_header connection)'"
[[ "$(got_header connection)" == close ]] || fail "stop: a request sent during the drain did not get connection: close"
wait "${stop_pid}"
stop_done=$(cat "${work}/stop.done")
if [[ "${stop_kind}" == sleep ]]; then
  # The kubelet's SIGTERM, once the pre-stop ended.
  docker kill -s TERM door-envoy >/dev/null 2>&1
fi
wait "${stop_long}"
long_code=$(cat "${work}/stop-long.code" 2>/dev/null)
long_done=$(cat "${work}/stop-long.done" 2>/dev/null)
echo "stop: the pre-stop ran $((stop_done - stop_began)) ms, exit $(cat "${work}/stop.exit");" \
  "the request under way answered ${long_code:-nothing} $((long_done - stop_began)) ms after the stop began"
[[ "${long_code}" == 200 ]] || fail "stop: the request under way was cut: ${long_code:-no answer}"
[[ "${long_done}" -le "${stop_done}" ]] || fail "stop: the pre-stop ended before the request under way was answered"
[[ $((stop_done - stop_began)) -ge 10000 ]] || fail "stop: the pre-stop ended after $((stop_done - stop_began)) ms, before its least wait"
[[ $((stop_done - long_done)) -lt 3000 ]] ||
  fail "stop: the pre-stop ended $((stop_done - long_done)) ms after the last request, not once nothing was in flight"
[[ "$(cat "${work}/stop.exit")" == 0 ]] || fail "stop: the pre-stop exited $(cat "${work}/stop.exit")"
[[ "${grace}" -gt 315 ]] || fail "stop: the grace period ${grace} s does not hold the pre-stop's bound"
echo "stop: Envoy's drain: $(admin /stats | grep -E '^(http\.door\.downstream_cx_drain_close|listener_manager\.total_filter_chains_draining|server\.state):' | tr '\n' ' ')"

echo "-- the door's stop when the stop listener cannot start the drain: it waits 10 s and ends, within its bound"
# The same pre-stop, in Envoy's container, against a stop listener that
# refuses the connection, one that answers 404, and one that takes the
# connection and never answers, as after a roll back to an older listeners
# file or when Envoy refused one. Each is a stand-in on a port of the host's
# loopback address (the container shares the host's network): the script's
# port is the one thing changed. Each must end, exit 0, after the 10 s that
# the pod waited before the drain, and within 10 s and the 5 s a read of
# the stop listener may wait, far under the grace period.
if [[ "${stop_kind}" == exec ]]; then
  python3 - "${work}" <<'PY' &
import socket, sys, threading, time
def stand_in(port, answer):
    s = socket.socket()
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind(("127.0.0.1", port))
    s.listen(16)
    def serve(c):
        c.recv(4096)
        if answer is None:
            time.sleep(600)
            return
        c.sendall(answer)
        c.close()
    while True:
        c, _ = s.accept()
        threading.Thread(target=serve, args=(c,), daemon=True).start()
threading.Thread(target=stand_in, args=(18083, b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"), daemon=True).start()
threading.Thread(target=stand_in, args=(18084, None), daemon=True).start()
open(sys.argv[1] + "/stop-stand-ins.up", "w").close()
time.sleep(600)
PY
  stand_ins=$!
  for _ in $(seq 1 50); do [[ -f "${work}/stop-stand-ins.up" ]] && break; sleep 0.1; done
  [[ -f "${work}/stop-stand-ins.up" ]] || fail "stop: the stand-in stop listeners did not start"
  grep -qF "/dev/tcp/127.0.0.1/8082 " "${work}/stop.sh" || fail "stop: the pre-stop does not speak to 127.0.0.1:8082"
  for case in "refuses:18082" "answers 404:18083" "never answers:18084"; do
    what=${case%:*}
    port=${case##*:}
    sed "s#/dev/tcp/127.0.0.1/8082 #/dev/tcp/127.0.0.1/${port} #" "${work}/stop.sh" >"${work}/stop-${port}.sh"
    began=$(now_ms)
    docker exec door-envoy /bin/bash -c "$(cat "${work}/stop-${port}.sh")" >"${out}/stop-${port}.log" 2>&1
    code=$?
    took=$(($(now_ms) - began))
    echo "stop: a stop listener that ${what}: the pre-stop exited ${code} after ${took} ms"
    [[ "${code}" == 0 ]] || fail "stop: with a stop listener that ${what}, the pre-stop exited ${code}"
    [[ "${took}" -ge 10000 ]] || fail "stop: with a stop listener that ${what}, the pre-stop ended after ${took} ms, before the 10 s the pod waited before the drain"
    [[ "${took}" -lt 17000 ]] || fail "stop: with a stop listener that ${what}, the pre-stop ran ${took} ms, past 10 s and its 5 s read"
  done
  kill "${stand_ins}" 2>/dev/null
  wait "${stand_ins}" 2>/dev/null
fi

echo "-- what the relay said"
cat "${out}/relay.log"
fetches=$(jq -s 'map(select(.path == "/openid/v1/jwks")) | length' "${out}/apiserver/apiserver.jsonl")
echo "the relay fetched the key set ${fetches} times and said $(wc -l <"${out}/relay.log" | tr -d ' ') line(s)"
[[ "$(wc -l <"${out}/relay.log")" -lt "${fetches}" ]] || fail "the relay logs a line a fetch, not a line a change"
for value in "${sa_token}" "${sa_token_two}"; do
  if grep -qF -- "${value}" "${out}/relay.log"; then fail "the relay logged the pod's token"; fi
done

echo "-- SIGTERM"
kill -TERM "${relay_pid}"
for _ in $(seq 1 10); do
  kill -0 "${relay_pid}" 2>/dev/null || break
  sleep 1
done
if kill -0 "${relay_pid}" 2>/dev/null; then
  fail "the relay did not stop on SIGTERM"
else
  wait "${relay_pid}"
  code=$?
  echo "the relay stopped on SIGTERM, exit ${code}: $(tail -n 1 "${out}/relay.log")"
  [[ "${code}" -eq 0 ]] || fail "the relay exited ${code} on SIGTERM"
fi

echo "== what came in"
for file in "${out}"/driver-*/access.jsonl "${out}"/driver-*/checks.jsonl "${out}/router/router.jsonl"; do
  echo "${file#"${out}"/}: $(lines "${file}") line(s)"
done
admin /stats | grep -E '^http\.door\.(ext_authz|rbac)|^http\.door\.downstream_rq_[0-9]xx|ext_authz\.(ok|denied|error|invalid)' |
  tee "${out}/stats.txt"
# Each driver cluster's HTTP/2 statistics, and its connections closed by the
# driver's side, by the door's, and by a GOAWAY.
admin /stats | grep -E '^cluster\.driver_[a-z0-9_]+\.(http2\.|upstream_cx_destroy|upstream_cx_close_notify|health_check\.)' |
  tee "${out}/driver-stats.txt"

echo "== envoy's log"
docker logs door-envoy >"${out}/envoy-container.log" 2>&1
grep -iE 'error|warn|reject|deprecat' "${out}/envoy-container.log" | head -n 60
# The door's files use no option that Envoy says it will remove: the
# drivers' clusters read DNS through the DNS cluster extension, not the
# cluster's deprecated dns_refresh_rate.
deprecated=$(grep -cF 'Using deprecated option' "${out}/envoy-container.log")
echo "Envoy warned of a deprecated option ${deprecated} time(s)"
[[ "${deprecated}" -eq 0 ]] || fail "Envoy warned of a deprecated option in the door's files: $(grep -F 'Using deprecated option' "${out}/envoy-container.log" | head -n 1)"

if [[ "${failed}" -ne 0 ]]; then
  echo "the door's files or answers are not what Tenir expects"
  exit 1
fi
echo "Envoy accepts the door's files and answers as expected"
