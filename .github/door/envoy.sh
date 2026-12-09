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

# A stand-in for the key relay: the API server's keys, on the pod's loopback
# address, as `tenir key-relay` serves them. The key is made here, and so are
# the tokens below.
issuer=$(yq '.resources[] | select(.name == "door") | .filter_chains[0].filters[0].typed_config.http_filters[] |
  select(.name == "envoy.filters.http.jwt_authn") | .typed_config.providers.kubernetes.issuer' "${cm}/lds.yaml")
echo "the API server's issuer: ${issuer}"
openssl genrsa -out "${work}/pod-key.pem" 2048 2>/dev/null
openssl genrsa -out "${work}/other-key.pem" 2048 2>/dev/null
mkdir -p "${work}/relay/k8s"
python3 - "${work}/pod-key.pem" >"${work}/relay/k8s/jwks" <<'PY'
import base64, json, subprocess, sys
modulus = subprocess.run(["openssl", "rsa", "-in", sys.argv[1], "-noout", "-modulus"],
                         capture_output=True, text=True, check=True).stdout.strip().split("=", 1)[1]
b64 = lambda b: base64.urlsafe_b64encode(b).rstrip(b"=").decode()
print(json.dumps({"keys": [{"kty": "RSA", "alg": "RS256", "use": "sig", "kid": "door-test",
                            "n": b64(bytes.fromhex(modulus)), "e": "AQAB"}]}))
PY
python3 -m http.server 9002 --bind 127.0.0.1 --directory "${work}/relay" >"${out}/relay.log" 2>&1 &
relay=$!
trap 'kill "${relay}" 2>/dev/null' EXIT
# A token signed with `key`, for `audience`, from the API server's issuer.
token() {
  python3 - "$1" "$2" "${issuer}" <<'PY'
import base64, json, subprocess, sys, time
key, audience, issuer = sys.argv[1:4]
b64 = lambda b: base64.urlsafe_b64encode(b).rstrip(b"=").decode()
now = int(time.time())
head = b64(json.dumps({"alg": "RS256", "typ": "JWT", "kid": "door-test"}).encode())
body = b64(json.dumps({"iss": issuer, "aud": [audience], "sub": "system:serviceaccount:helpdesk:portal",
                       "iat": now, "nbf": now, "exp": now + 600}).encode())
signature = subprocess.run(["openssl", "dgst", "-sha256", "-sign", key], input=f"{head}.{body}".encode(),
                           capture_output=True, check=True).stdout
print(f"{head}.{body}.{b64(signature)}")
PY
}
pod=$(token "${work}/pod-key.pem" https://agents.tenir-door.svc)
other_audience=$(token "${work}/pod-key.pem" api.ate-system.svc)
other_key=$(token "${work}/other-key.pem" https://agents.tenir-door.svc)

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
grep -q '^ready::' "${out}/listeners.txt" || fail "no listener ready"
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
expect 401 "a token that the API server's keys did not sign" -H "Authorization: Bearer ${other_key}" \
  https://127.0.0.1:8443/growth/release-helper/whoami
expect 403 "a token for another audience" -H "Authorization: Bearer ${other_audience}" \
  https://127.0.0.1:8443/growth/release-helper/whoami
# A pod's token passes with the keys the relay serves, and the request then
# waits for a driver that does not answer: refused, never passed on.
expect 503 "a pod's token, the keys from the relay, no driver" -H "Authorization: Bearer ${pod}" \
  https://127.0.0.1:8443/growth/release-helper/whoami
expect 503 "the candidate route, no driver" -H "Authorization: Bearer ${pod}" \
  https://127.0.0.1:8443/growth/release-helper/_candidate/v1a2b3c4d/whoami
expect 503 "a driver's own call, no driver" -H "Authorization: Bearer ${pod}" -X DELETE \
  https://127.0.0.1:8443/growth/release-helper/_tenir/session
expect 404 "a path with no route" -H "Authorization: Bearer ${pod}" https://127.0.0.1:8443/nowhere/
expect 404 "a candidate path that names no version" -H "Authorization: Bearer ${pod}" \
  https://127.0.0.1:8443/growth/release-helper/_candidate/V1/whoami
expect 400 "an escaped slash" -H "Authorization: Bearer ${pod}" \
  https://127.0.0.1:8443/growth/release-helper/a%2F_tenir/session
# A caller's own target, mark and x-envoy-* headers are dropped before the
# token is looked at; the answer stays the driver's.
expect 503 "a caller's own target and mark" -H "Authorization: Bearer ${pod}" \
  -H "ate-target-actor: growth/decoy" -H "tenir-door-route: claims/triage-helper" \
  -H "x-envoy-upstream-rq-timeout-ms: 1" -H "x-envoy-original-path: /claims/triage-helper/" \
  https://127.0.0.1:8443/growth/release-helper/whoami
echo "== readiness"
expect 200 "the API server's keys, from the relay" http://127.0.0.1:8081/ready/pod-keys
expect 503 "Agent Substrate's keys, whose issuer is not here" http://127.0.0.1:8081/ready/actor-keys
expect 404 "anything else on the readiness listener" http://127.0.0.1:8081/growth/release-helper/whoami
grep -q 'GET /k8s/jwks' "${out}/relay.log" || fail "Envoy never asked the relay for the API server's keys"

echo "== envoy's log"
docker logs door-envoy >"${out}/envoy-container.log" 2>&1
grep -iE 'error|warn|reject|deprecat' "${out}/envoy-container.log" | head -n 60
docker rm -f door-envoy >/dev/null

if [[ "${failed}" -ne 0 ]]; then
  echo "the door's files or answers are not what Tenir expects"
  exit 1
fi
echo "Envoy accepts the door's files and answers as expected"
