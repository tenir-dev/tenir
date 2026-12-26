#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Builds the sample service, the shop, and runs it as plain containers: a
# checkout, a cart that calls it, and copies with the faults that need a real
# process, which are to hang, to be killed at a memory limit, and to end on
# SIGTERM in both ways. CI runs it; so can anyone with Docker.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
tag="tenir-shop-$$"
network="${tag}-net"

cleanup() {
  docker rm -f "${tag}-checkout" "${tag}-cart" "${tag}-hangs" "${tag}-eats" "${tag}-finishes" "${tag}-stops" >/dev/null 2>&1 || true
  docker network rm "${network}" >/dev/null 2>&1 || true
  docker rmi "${tag}" >/dev/null 2>&1 || true
}
trap cleanup EXIT

fail() {
  echo "$*" >&2
  exit 1
}

# shop <name> <docker's arguments>: starts a copy, waits until it is ready,
# and gives its address on this machine in $url.
shop() {
  local name="${tag}-$1" ports
  shift
  docker run -d --name "${name}" --read-only --network "${network}" -p 127.0.0.1::8080 "$@" "${tag}" >/dev/null
  ports="$(docker port "${name}" 8080/tcp)"
  url="http://${ports%%$'\n'*}"
  for _ in $(seq 1 50); do
    if curl -fsS -m 2 "${url}/healthz" >/dev/null 2>&1; then return 0; fi
    sleep 0.2
  done
  docker logs "${name}" >&2
  fail "${name} did not answer on /healthz"
}

# until_state <name> <state>: waits until the container has this state.
until_state() {
  for _ in $(seq 1 60); do
    if [[ "$(docker inspect -f '{{.State.Status}}' "${tag}-$1")" == "$2" ]]; then return 0; fi
    sleep 0.5
  done
  fail "${tag}-$1 is not $2 after 30 s"
}

docker build --quiet --build-arg VERSION=2.0 -t "${tag}" "${here}/shop" >/dev/null
docker network create "${network}" >/dev/null

echo "what the image says of itself:"
docker inspect -f '{{json .Config}}' "${tag}" | jq -e '
  .User == "10001:10001"
  and (.ExposedPorts | keys) == ["8080/tcp"]
  and .Healthcheck.Test == ["CMD", "/shop", "healthcheck", "http://localhost:8080/healthz"]
  and .Labels["org.opencontainers.image.version"] == "2.0"
  and .Labels["dev.tenir.pass"] == "4 of 5"' >/dev/null || fail "its configuration is not as the Dockerfile means it"
# The labels are YAML, as Tenir reads them.
docker inspect -f '{{index .Config.Labels "dev.tenir.scenario.pay"}}' "${tag}" | python3 -c '
import json, sys, yaml
pay = yaml.safe_load(sys.stdin)
print(pay)
assert pay["request"]["path"] == "/pay" and pay["during"] == "proof"
assert json.loads(pay["request"]["body"]) == {"order": "test-0001"}'
docker inspect -f '{{index .Config.Labels "dev.tenir.scenario.browse"}}' "${tag}" | python3 -c '
import sys, yaml
browse = yaml.safe_load(sys.stdin)
print(browse)
assert browse["request"] == {"path": "/browse"}'

echo "the checkout:"
shop checkout
answer="$(curl -fsS -i "${url}/browse")"
echo "${answer}"
grep -qi '^Shop-Version: 2.0' <<<"${answer}"
grep -q '"version":"2.0"' <<<"${answer}"
pay() { curl -s -o /dev/null -w '%{http_code}' -X POST -H "Content-Type: $1" --data '{"order": "test-0001"}' "${url}/pay"; }
[[ "$(pay text/plain)" == 415 ]] || fail "it takes an order that is not JSON"
[[ "$(pay application/json)" == 503 ]] || fail "it is paid without a key"

echo "a cart that calls it:"
shop cart -e ROLE=cart -e CHECKOUT="http://${tag}-checkout:8080"
answer="$(curl -fsS "${url}/order")"
echo "${answer}"
grep -q '"goods"' <<<"${answer}"

echo "healthy by the image's own check, on another port:"
docker run -d --name "${tag}-finishes" -e PORT=9090 -e ANSWER_AFTER=2s -p 127.0.0.1::9090 "${tag}" >/dev/null
for _ in $(seq 1 60); do
  health="$(docker inspect -f '{{.State.Health.Status}}' "${tag}-finishes")"
  [[ "${health}" != healthy ]] || break
  sleep 0.5
done
[[ "${health}" == healthy ]] || fail "it is ${health} after 30 s"

# stopped <name>: asks for an answer that takes two seconds, stops the copy
# in the middle of it, and gives curl's status and the copy's.
stopped() {
  local name="${tag}-$1" asked=0
  curl -fsS -m 10 -o /dev/null "${url}/browse" &
  local caller=$!
  sleep 1
  docker stop -t 30 "${name}" >/dev/null || fail "${name} could not be stopped"
  wait "${caller}" || asked=$?
  echo "${asked} $(docker inspect -f '{{.State.ExitCode}}' "${name}")"
}

echo "told to end, it finishes the answer it has begun:"
ports="$(docker port "${tag}-finishes" 9090/tcp)"
url="http://${ports%%$'\n'*}"
ended="$(stopped finishes)"
[[ "${ended}" == "0 0" ]] || fail "the caller and the copy ended with ${ended}, not 0 0"

echo "or stops at once:"
shop stops -e ON_SIGTERM=stop -e ANSWER_AFTER=2s
ended="$(stopped stops)"
[[ "${ended}" != 0\ * && "${ended}" != *\ 137 ]] || fail "the caller and the copy ended with ${ended}: its answer was to be cut, by SIGTERM"

echo "a copy that hangs answers nothing more until it is started again:"
shop hangs -e HANG_PATH=/fault/hang
curl -fsS -X POST "${url}/fault/hang"
# 28 is curl's own time limit: the copy takes the connection and says nothing.
asked=0
curl -s -m 2 "${url}/healthz" || asked=$?
((asked == 28)) || fail "curl ended with ${asked}, not with its time limit"
docker restart -t 0 "${tag}-hangs" >/dev/null
ports="$(docker port "${tag}-hangs" 8080/tcp)"
url="http://${ports%%$'\n'*}"
curl -fsS --retry 20 --retry-delay 1 --retry-all-errors "${url}/healthz"

echo "a copy that eats memory is killed at its limit:"
shop eats --memory 64m --memory-swap 64m -e MEMORY_PATH=/fault/memory
curl -fsS -X POST "${url}/fault/memory"
until_state eats exited
[[ "$(docker inspect -f '{{.State.ExitCode}}' "${tag}-eats")" == 137 ]] || fail "it was not killed"

echo "the shop runs as plain containers"
