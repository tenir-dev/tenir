#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
#
# Agent Substrate's pinned Envoy, the image of packs/door/pack.yaml, on the
# door's files as Tenir renders them for the packs fixture with two agents,
# in a container without a cluster. It shows which resources Envoy accepts
# or rejects, and what a few requests get back.
#
# The files come from the snapshot of the packs test `the_door_with_two_agents`,
# which that test keeps equal to what the renderer writes. They are laid out
# as the pod mounts the ConfigMap (a `..data` link), with self-signed
# certificates in place of the signers' and a stand-in for the key relay.
# Nothing here reaches a session driver, Agent Substrate's router or its
# issuer: their names do not resolve, so a request that gets past the token
# meets a driver that does not answer.
#
# Writes everything it saw to $OUT (default: $RUNNER_TEMP/door-envoy), and
# exits non-zero when Envoy rejects a file or a request gets an answer other
# than the one written below.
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

# The pod's certificates, self-signed.
for part in serving client; do
  mkdir -p "${work}/${part}"
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
    -keyout "${work}/${part}/key.pem" -out "${work}/${part}/cert.pem" -subj /CN=door-test -days 1 \
    -addext "subjectAltName=DNS:agents.tenir-door.svc" 2>/dev/null
  cat "${work}/${part}/key.pem" "${work}/${part}/cert.pem" >"${work}/${part}/credential-bundle.pem"
done
mkdir -p "${work}/servicedns-ca"
cp "${work}/serving/cert.pem" "${work}/servicedns-ca/trust-bundle.pem"
chmod -R a+rX "${work}"

mounts=(-v "${cm}:/etc/door:ro" -v "${work}/serving:/run/door/serving:ro" -v "${work}/client:/run/door/client:ro"
  -v "${work}/servicedns-ca:/run/door/servicedns-ca:ro")

echo "== envoy --version"
docker run --rm --entrypoint /usr/local/bin/envoy "${image}" --version

echo "== validate mode"
if ! docker run --rm "${mounts[@]}" --entrypoint /usr/local/bin/envoy "${image}" \
  --mode validate -c /etc/door/bootstrap.yaml --log-level info; then
  fail "envoy --mode validate refused the bootstrap"
fi

echo "== run"
docker run -d --name door-envoy --network host "${mounts[@]}" --entrypoint /usr/local/bin/envoy "${image}" \
  -c /etc/door/bootstrap.yaml --log-level info --component-log-level config:debug,jwt:debug,ext_authz:debug,rbac:debug \
  >/dev/null
admin() { curl -s "http://127.0.0.1:9901$1"; }
for _ in $(seq 1 30); do
  [[ "$(admin /ready)" == "LIVE" ]] && break
  sleep 1
done
echo "server: $(admin /ready)"

echo "== what Envoy loaded"
admin /stats | grep -E '^(listener_manager\.lds|cluster_manager\.cds|http\.[a-z_]+\.rds\.[a-z_]+)\.update_(success|rejected|failure)' |
  tee "${out}/updates.txt"
for source in listener_manager.lds cluster_manager.cds http.door.rds.door_routes; do
  success=$(awk -F': ' -v k="${source}.update_success" '$1 == k { print $2 }' "${out}/updates.txt")
  rejected=$(awk -F': ' -v k="${source}.update_rejected" '$1 == k { print $2 }' "${out}/updates.txt")
  [[ "${success:-0}" -ge 1 ]] || fail "${source}: no update accepted"
  [[ "${rejected:-0}" -eq 0 ]] || fail "${source}: ${rejected} update(s) rejected"
done
echo "== listeners"
admin /listeners | tee "${out}/listeners.txt"
grep -q '^door::' "${out}/listeners.txt" || fail "no listener door"
admin /config_dump >"${out}/config_dump.json"

# One request, and the status it must get.
expect() {
  local want="$1" what="$2"
  shift 2
  local got
  got=$(curl -sk -o "${work}/body" -w '%{http_code}' "$@")
  echo "${what}: ${got} $(head -c 200 "${work}/body" | tr '\n' ' ')"
  [[ "${got}" == "${want}" ]] || fail "${what}: wanted ${want}, got ${got}"
}

echo "== requests"
expect 401 "an agent's path without a token" https://127.0.0.1:8443/growth/release-helper/whoami
expect 401 "a path with no route, without a token (the token comes first)" https://127.0.0.1:8443/nowhere/

echo "== envoy's log"
docker logs door-envoy >"${out}/envoy-container.log" 2>&1
grep -iE 'error|warn|reject|deprecat' "${out}/envoy-container.log" | head -n 60
docker rm -f door-envoy >/dev/null

if [[ "${failed}" -ne 0 ]]; then
  echo "the door's files or answers are not what Tenir expects"
  exit 1
fi
echo "Envoy accepts the door's files and answers as expected"
