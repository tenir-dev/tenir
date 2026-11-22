#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Builds the two sample agents and the model stand-in, and runs them as
# plain containers: the echo agent with a goal, and the chat agent against
# the stand-in, once with the key the stand-in expects and once with
# another. CI runs it; so can anyone with Docker.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
fixtures="$(cd "${here}/.." && pwd)"
tag="tenir-sample-$$"
network="${tag}-net"

cleanup() {
  docker rm -f "${tag}-standin" >/dev/null 2>&1 || true
  docker network rm "${network}" >/dev/null 2>&1 || true
  docker rmi "${tag}-echo" "${tag}-chat" "${tag}-standin" >/dev/null 2>&1 || true
}
trap cleanup EXIT

docker build --quiet -t "${tag}-echo" "${fixtures}/agents/echo" >/dev/null
docker build --quiet -t "${tag}-chat" "${fixtures}/agents/chat" >/dev/null
docker build --quiet -t "${tag}-standin" "${fixtures}/model-standin" >/dev/null

echo "echo agent:"
out="$(docker run --rm -e TENIR_GOAL="Write the release notes" "${tag}-echo")"
echo "${out}"
grep -qx 'The goal was: Write the release notes' <<<"${out}"

docker network create "${network}" >/dev/null
docker run -d --name "${tag}-standin" --network "${network}" \
  -e STANDIN_PORT=8080 -e STANDIN_KEY=sk-dummy-tenir "${tag}-standin" >/dev/null
# Each log is read whole before grep looks at it: with pipefail, grep -q
# leaving a pipe early would end `docker logs` with SIGPIPE and fail the
# script whenever the log has more lines after the match.
for _ in $(seq 1 50); do
  if grep -q 'serves http' <<<"$(docker logs "${tag}-standin" 2>&1)"; then
    break
  fi
  sleep 0.2
done

echo "chat agent, with the key the stand-in expects:"
out="$(docker run --rm --network "${network}" \
  -e OPENAI_BASE_URL="http://${tag}-standin:8080/v1" -e OPENAI_API_KEY=sk-dummy-tenir \
  -e TENIR_GOAL="Summarise the changes" "${tag}-chat")"
echo "${out}"
grep -qx 'Stand-in answer to: Summarise the changes' <<<"${out}"

echo "chat agent, with another key:"
if docker run --rm --network "${network}" \
  -e OPENAI_BASE_URL="http://${tag}-standin:8080/v1" -e OPENAI_API_KEY=placeholder \
  "${tag}-chat"; then
  echo "the chat agent succeeded with a key the stand-in refuses" >&2
  exit 1
fi

echo "the stand-in's log:"
log="$(docker logs "${tag}-standin" 2>&1)"
echo "${log}"
grep -q 'POST /v1/chat/completions 200 key=expected' <<<"${log}"
grep -q 'POST /v1/chat/completions 401 key=unexpected' <<<"${log}"
echo "all three run as plain containers"
