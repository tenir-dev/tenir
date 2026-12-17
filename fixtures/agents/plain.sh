#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Builds the sample agents and the model stand-in, and runs them as plain
# containers: the echo agent with a goal, the chat agent against the
# stand-in, once with the key the stand-in expects and once with another,
# and the notes agent, which must keep its notes across a restart. CI runs
# it; so can anyone with Docker.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
fixtures="$(cd "${here}/.." && pwd)"
tag="tenir-sample-$$"
network="${tag}-net"

cleanup() {
  docker rm -f "${tag}-standin" "${tag}-notes" >/dev/null 2>&1 || true
  docker volume rm "${tag}-data" >/dev/null 2>&1 || true
  docker network rm "${network}" >/dev/null 2>&1 || true
  docker rmi "${tag}-echo" "${tag}-chat" "${tag}-standin" "${tag}-notes" "${tag}-caller" >/dev/null 2>&1 || true
}
trap cleanup EXIT

docker build --quiet -t "${tag}-echo" "${fixtures}/agents/echo" >/dev/null
docker build --quiet -t "${tag}-chat" "${fixtures}/agents/chat" >/dev/null
docker build --quiet -t "${tag}-standin" "${fixtures}/model-standin" >/dev/null
docker build --quiet -t "${tag}-notes" "${fixtures}/agents/notes" >/dev/null
docker build --quiet -t "${tag}-caller" "${fixtures}/agents/caller" >/dev/null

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
# The notes agent runs as the image says: non-root, a read-only root file
# system, and its notes in a volume, which a second container reuses. The
# script checks that the process is not root, becomes healthy by its own
# health check, and ends on SIGTERM by itself.
notes_up() {
  docker run -d --name "${tag}-notes" --read-only -v "${tag}-data:/data" \
    -p 127.0.0.1::80 "${tag}-notes" >/dev/null
  local ports
  ports="$(docker port "${tag}-notes" 80/tcp)"
  notes_url="http://${ports%%$'\n'*}"
  for _ in $(seq 1 50); do
    if curl -fsS "${notes_url}/healthz" >/dev/null 2>&1; then
      return 0
    fi
    sleep 0.2
  done
  echo "the notes agent did not answer on /healthz" >&2
  docker logs "${tag}-notes" >&2
  return 1
}

echo "notes agent, first start:"
notes_up
[[ "$(curl -fsS -X POST --data 'first note' "${notes_url}/notes")" == '{"n":1}' ]]
who="$(curl -fsS "${notes_url}/whoami")"
id1="$(sed -n 's/.*"id":"\([0-9a-f]*\)".*/\1/p' <<<"${who}")"
test -n "${id1}"
[[ "${who}" == *'"starts":1'* ]]
test "$(docker inspect -f '{{.Config.User}}' "${tag}-notes")" = "10001:10001"
test "$(curl -s -o /dev/null -w '%{http_code}' "${notes_url}/nothing-here")" = 404

# The caller task asks an agent once and prints the status, then the body:
# here the notes agent itself, in place of the door, from inside its
# container's network. It exits 0 on 2xx and 1 otherwise.
echo "caller task, against the notes agent:"
out="$(docker run --rm --network "container:${tag}-notes" \
  -e CALL_DOOR=http://127.0.0.1:80 -e CALL_PATH=whoami "${tag}-caller")"
echo "${out}"
[[ "$(head -n 1 <<<"${out}")" == 'status 200' ]]
grep -q "\"id\":\"${id1}\"" <<<"${out}"
if docker run --rm --network "container:${tag}-notes" \
  -e CALL_DOOR=http://127.0.0.1:80 -e CALL_PATH=nothing-here "${tag}-caller"; then
  echo "the caller task succeeded on a 404" >&2
  exit 1
fi

# The process inside runs as the user the image names: the real uid of every
# process in the container, as the host lists them, not the image's label.
uids="$(docker top "${tag}-notes" -eo pid,uid | awk 'NR > 1 { print $2 }' | sort -u)"
[[ "${uids}" == '10001' ]] || { echo "the notes agent runs as uid(s): ${uids}" >&2; exit 1; }
# And as the process itself says: its uid and gid, and its kept directory,
# owned by it and writable, on /process.
self="$(curl -fsS "${notes_url}/process")"
echo "the notes agent says of itself: ${self}"
jq -e '.uid == 10001 and .gid == 10001 and .dir.path == "/data" and .dir.uid == 10001 and .dir.writable == true and (.process | length) == 32' \
  <<<"${self}" >/dev/null || { echo "the notes agent's own answer on /process: ${self}" >&2; exit 1; }

# The container becomes healthy by its own health check, which asks the ready
# path (the image's interval is 10 s).
healthy=
for _ in $(seq 1 60); do
  if [[ "$(docker inspect -f '{{.State.Health.Status}}' "${tag}-notes")" == healthy ]]; then
    healthy=yes
    break
  fi
  sleep 1
done
[[ -n "${healthy}" ]] || { echo "the notes agent never became healthy" >&2; docker inspect -f '{{json .State.Health}}' "${tag}-notes" >&2; exit 1; }
test "$(docker inspect -f '{{json .Config.Healthcheck.Test}}' "${tag}-notes")" = '["CMD","/notes","healthcheck","http://localhost/healthz"]'

# On a stop it ends by itself and promptly: it traps no SIGTERM, and the
# platform relies on that. Go's runtime ends a process that took SIGTERM with
# no handler of its own with exit code 2 (a shell would show 143, 128 and
# SIGTERM). A process that had to be killed after the timeout shows 137 and
# takes the whole 30 s.
began="$(date +%s)"
docker stop -t 30 "${tag}-notes" >/dev/null
took=$(( $(date +%s) - began ))
code="$(docker inspect -f '{{.State.ExitCode}}' "${tag}-notes")"
[[ "${code}" == 2 || "${code}" == 143 ]] || { echo "the notes agent exited with ${code} on a stop, not on SIGTERM (2 or 143)" >&2; exit 1; }
(( took < 10 )) || { echo "the notes agent took ${took} s to end on a stop" >&2; exit 1; }
docker rm "${tag}-notes" >/dev/null

echo "notes agent, restarted on the same volume:"
notes_up
[[ "$(curl -fsS "${notes_url}/notes")" == '["first note"]' ]]
who="$(curl -fsS "${notes_url}/whoami")"
[[ "${who}" == *"\"id\":\"${id1}\""* ]]
[[ "${who}" == *'"starts":2'* ]]
echo "all four run as plain containers"
