#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# A stand-in of tenir, for suite/onboard/check.sh, which releases it as the
# install line installs it. The check writes the case's settings in above
# this text: `standin`, the case's folder, `version`, `base`, the record's
# first commit, and `behaviour`, what `tenir onboard` does in the case. It
# answers --version, `onboard --help`, `copy-images --to`, `onboard` as the
# test types it,
# `onboard --until gate` as the seed's, and `onboard down --yes`, and notes
# each of the last three, with what it was given, in tenir.log.
set -uo pipefail
standin=${standin:?the folder of the case}
version=${version:?the release}
base=${base:?the first commit of the record}
behaviour=${behaviour:-kept}
log=${standin}/tenir.log
gh=${standin}/gh
state=${TENIR_HOME:-}/onboard/onboard-test.json

now() { date -u +%Y-%m-%dT%H:%M:%SZ; }

note() {
  {
    echo "argv: $*"
    echo "TENIR_HOME=${TENIR_HOME:-}"
    echo "KUBECONFIG=${KUBECONFIG:-}"
    echo "PATH=${PATH:-}"
    echo "docker: $(command -v docker || echo none)"
    echo "TENIR_IMAGE_REPOSITORY=${TENIR_IMAGE_REPOSITORY:-}"
    echo "TENIR_GITHUB_TOKEN=${TENIR_GITHUB_TOKEN:-}"
    echo "DOCKER_CONFIG=${DOCKER_CONFIG:-}"
    if [ -n "${DOCKER_CONFIG:-}" ] && [ -z "$(ls -A "${DOCKER_CONFIG}" 2>/dev/null)" ]; then
      echo "DOCKER_CONFIG: an empty folder"
    else
      echo "DOCKER_CONFIG: not an empty folder"
    fi
    if [ -t 0 ]; then echo "stdin: a terminal"; else echo "stdin: not a terminal"; fi
  } >>"${log}"
}

# Where the files the state names are, what Tenir's folder holds, the
# sign-in, and the steps the state has done.
keys() {
  local path
  while IFS= read -r path; do
    if [ -f "${path}" ]; then echo "key: ${path}"; else echo "key missing: ${path}"; fi
  done < <(sed -n 's/.*"[A-Za-z]*File": *"\([^"]*\)".*/\1/p' "${state}") >>"${log}"
  echo "files in TENIR_HOME: $(cd "${TENIR_HOME}" && find . -type f | sort | tr '\n' ' ' | sed 's/ $//')" >>"${log}"
  if [ -L "${TENIR_HOME}/login.json" ]; then
    echo "login: a link to $(readlink "${TENIR_HOME}/login.json")" >>"${log}"
  else
    echo "login: a file" >>"${log}"
  fi
  python3 -I -c 'import json, sys
state = json.load(open(sys.argv[1]))
print("done: " + " ".join(sorted(state["done"])))
print("slots: " + " ".join(sorted(state)))
print("agreed: " + " ".join(sorted(state.get("agreed", {}))))
print("chosen: " + " ".join(sorted(state.get("chosen", {}))))
print("record: " + " ".join(sorted(state.get("record", {}))))' "${state}" >>"${log}"
}

# A pull request on the stand-in record: its number, author and title.
pull() {
  local type=Bot
  [ "$2" != alice ] || type=User
  printf '{"number": %s, "title": "%s", "user": {"login": "%s", "type": "%s"}, "created_at": "%s", "state": "open"}\n' \
    "$1" "$3" "$2" "${type}" "$(now)" >"${gh}/pulls/$1.json"
}

# The step kept done in the state, as tenir onboard marks it.
# The step $1 [kept] done now.
mark() {
  python3 -I - "${state}" "$(now)" "${1:-kept}" <<'EOF'
import json, sys
path, at, step = sys.argv[1], sys.argv[2], sys.argv[3]
state = json.load(open(path))
state["done"][step] = {"at": at[:-1] + ".123456789Z"}
with open(path, "w") as f:
    json.dump(state, f, indent=2)
EOF
}

kept() {
  mark kept
  echo "Tenir keeps growth/echo on onboard-test."
}

# The seed's onboarding, as `tenir onboard --until gate` leaves it.
seeded() {
  local keys=${TENIR_HOME}/onboard/onboard-test file
  mkdir -p "${keys}"
  chmod 700 "${TENIR_HOME}/onboard" "${keys}"
  for file in verify.pem tenir.pem tenir.client-secret tenir.webhook-secret; do
    echo "a stand-in, not a key" >"${keys}/${file}"
    chmod 600 "${keys}/${file}"
  done
  printf '{"login": "alice", "token": "stand-in"}\n' >"${TENIR_HOME}/login.json"
  chmod 600 "${TENIR_HOME}/login.json"
  cat >"${state}" <<EOF
{
  "version": 1,
  "cluster": "onboard-test",
  "chosen": {"owner": "alice", "repository": "onboard-test", "team": "growth"},
  "done": {"record": {"at": "2026-11-01T00:00:00Z"}, "gate": {"at": "2026-11-01T00:00:00Z"}},
  "apps": {
    "verify": {"id": 1, "slug": "tenir-verify-alice", "clientId": "Iv1.verify", "installationId": 11, "keyFile": "${keys}/verify.pem"},
    "tenir": {"id": 2, "slug": "tenir-alice", "clientId": "Iv1.tenir", "installationId": 22, "keyFile": "${keys}/tenir.pem",
      "clientSecretFile": "${keys}/tenir.client-secret", "webhookSecretFile": "${keys}/tenir.webhook-secret"}
  },
  "record": {"repository": "alice/onboard-test", "defaultBranch": "main", "commit": "${base}"},
  "gate": {"ruleset": 7}
}
EOF
  chmod 600 "${state}"
  echo "the step gate is done: the record alice/onboard-test has its gate"
}

case "$*" in
--version) echo "tenir ${version}" ;;
"onboard --help")
  if [ "${behaviour}" = old ]; then
    echo "error: unrecognized subcommand 'onboard'" >&2
    exit 2
  fi
  echo "Onboards you: from an empty machine to a task that Tenir keeps"
  ;;
"copy-images --to "*)
  # The person's copy of the release into the registry, before onboarding.
  note "$@"
  [ "${behaviour}" != copyfails ] || {
    echo "1 of 9 images could not be copied" >&2
    exit 1
  }
  echo "9 images: 9 copied, 0 there already"
  ;;
"onboard --yes --approve build,placement --kubeconfig "*)
  note "$@"
  keys
  echo "ruleset: $(cat "${gh}/enforcement")" >>"${log}"
  echo "the step preflight: the cluster lab has room for Tenir"
  if [ "${behaviour}" = nopull ]; then
    pull 7 alice "A person's change"
  else
    pull 7 "tenir-alice[bot]" "Build the platform on onboard-test: 9 steps of 4 components"
  fi
  echo "the step build: pull request #7 is approved in your name"
  case "${behaviour}" in
  kept | nopull) kept ;;
  renewed)
    # As tenir writes a sign-in: the old one removed, a file of its own.
    rm -f "${TENIR_HOME}/login.json"
    printf '{"login": "alice", "token": "renewed"}\n' >"${TENIR_HOME}/login.json"
    chmod 600 "${TENIR_HOME}/login.json"
    kept
    ;;
  secret)
    echo "a line that should never be printed: gho_StandInTokenNeverToBePrinted000000000"
    kept
    ;;
  nokept) echo "the step placement is done" ;;
  failed)
    echo "tenir: the step build failed: the platform's build stopped at its third step" >&2
    exit 1
    ;;
  waits)
    echo "The step placement waits on you: approve pull request #8, then run tenir onboard again."
    exit 2
    ;;
  slow) sleep 30 ;;
  esac
  ;;
"onboard --yes --until "*)
  note "$@"
  keys
  if [ "${behaviour}" = nokept ]; then
    echo "the step before $4 is done"
  else
    mark "$4"
    echo "the step $4 is done"
  fi
  ;;
"onboard down --yes --kubeconfig "*)
  note "$@"
  if [ "${behaviour}" = downfails ]; then
    echo "tenir: deleting the namespace tenir-system: the cluster answered 403" >&2
    exit 1
  fi
  echo "Took Tenir off the cluster lab. The cluster, the registry and the record stay."
  ;;
"onboard --cluster onboard-test --owner alice --repository onboard-test --until gate --kubeconfig "*)
  note "$@"
  seeded
  ;;
*)
  echo "tenir: the stand-in does not know: $*" >&2
  exit 64
  ;;
esac
