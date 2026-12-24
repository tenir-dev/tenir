#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Runs suite/onboard.sh against stand-ins of tenir, gh, Docker, the
# stand-ins' script and the suite's secret filter, which standins/ holds, in
# one case after another; and suite/onboard/stand-ins.sh cluster against
# stand-ins of Docker and kind.
# Each case has a folder of its own: the stand-ins on its PATH, a seed, the
# record as the stand-in gh holds it, a release of the stand-in tenir, which
# the test's install line installs from 127.0.0.1, and the files of a
# cluster, a registry and a bucket, which WHERE names to suite/onboard.sh. Each check reports
# PASS or FAIL. When a case fails, its output follows, and the script exits
# with 1 once every case has run.
#
#   suite/onboard/check.sh [case ...]   every case, or the ones named
#
# BASH_UNDER_TEST runs suite/onboard.sh with another bash, such as macOS's
# own /bin/bash 3.2, and KEEP_CASES=1 keeps the cases' folders. It needs
# python3, curl, and shasum or sha256sum.
set -uo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
root=$(cd "${here}/../.." && pwd)
shell=${BASH_UNDER_TEST:-$(command -v bash)}
work=$(mktemp -d)
server=""
# shellcheck disable=SC2329 # the EXIT trap runs it
finish() {
  [ -z "${server}" ] || kill "${server}" 2>/dev/null
  if [ -n "${KEEP_CASES:-}" ]; then
    echo "the cases' folders: ${work}"
  else
    rm -rf "${work}"
  fi
}
trap 'finish' EXIT
failed=0
version=9.9.9
base=1111111111111111111111111111111111111111
later=2222222222222222222222222222222222222222
system=/usr/bin:/bin:/usr/sbin:/sbin
record_reset="--reset alice/onboard-test"
export COPYFILE_DISABLE=1

platform() {
  case "$(uname -s)/$(uname -m)" in
  Linux/x86_64 | Linux/amd64) echo linux-amd64 ;;
  Linux/aarch64 | Linux/arm64) echo linux-arm64 ;;
  Darwin/arm64 | Darwin/aarch64) echo darwin-arm64 ;;
  esac
}

# A file's permission bits, as 600.
mode() { stat -c %a "$1" 2>/dev/null || stat -f %Lp "$1"; }

sums() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$@"; else shasum -a 256 "$@"; fi
}

# Writes the stand-in $1 to $2, with the case's settings, and any of $3...,
# after its first line.
bake() {
  local from=$1 to=$2 setting
  shift 2
  {
    head -n 1 "${from}"
    printf 'standin=%q\nversion=%q\nbase=%q\n' "${c}" "${version}" "${base}"
    for setting in "$@"; do printf '%s\n' "${setting}"; done
    tail -n +2 "${from}"
  } >"${to}"
  chmod +x "${to}"
}

# What tenir onboard is given for the words of WHERE, $1: the bucket's
# four flags become Agent Substrate's settings, its plugin's environment and
# the Secret that the test makes, as suite/onboard.sh gives them.
as_typed() {
  local -a words out=()
  local i=0 endpoint="" bucket="" region=""
  read -r -a words <<<"$1"
  while ((i < ${#words[@]})); do
    case "${words[i]}" in
    --registry) out+=(--registry "${words[i + 1]}" --mirror "${words[i + 1]}") ;;
    --registry-auth) ;;
    --registry-read-auth) out+=(--read-secret tenir-registry-read) ;;
    --snapshot-endpoint) endpoint=${words[i + 1]} ;;
    --snapshot-bucket) bucket=${words[i + 1]} ;;
    --snapshot-region) region=${words[i + 1]} ;;
    --snapshot-keys)
      out+=(--snapshot-setting "storage.snapshotLocation=s3://${bucket}/" --snapshot-setting "storage.bucketName=${bucket}"
        --snapshot-plugin-env ATE_STORAGE_BACKEND=s3 --snapshot-plugin-env "AWS_ENDPOINT_URL=${endpoint}"
        --snapshot-plugin-env "AWS_REGION=${region}" --snapshot-plugin-env AWS_S3_USE_PATH_STYLE=true
        --snapshot-secret tenir-snapshot-keys)
      ;;
    *)
      out+=("${words[i]}")
      i=$((i + 1))
      continue
      ;;
    esac
    i=$((i + 2))
  done
  printf '%s' "${out[*]}"
}

# What the seed holds, file by file, to tell later whether it changed.
fingerprint() {
  (cd "$1" && find . -type f ! -path './onboard-test.lock*' | sort | while IFS= read -r f; do sums "${f}"; done)
}

# A case's folder, for the case $1, where the stand-in tenir does $2: the
# stand-ins; a seed, Tenir's folder as `tenir onboard --until gate` and
# `down` leave it, made in $3 [where it is]; the record on the stand-in gh;
# and the release.
setup() {
  c=${work}/$1
  local made=${3:-${work}/$1/seed} keys s file
  mkdir -p "${c}/bin" "${c}/gh/pulls" "${c}/release" "${c}/home"
  for s in gh docker kind kubectl tenir-suite stand-ins; do bake "${here}/standins/${s}.sh" "${c}/bin/${s}"; done
  bake "${here}/standins/tenir.sh" "${c}/tenir" "behaviour=$2"
  tar -C "${c}" -czf "${c}/release/tenir-${version}-$(platform).tar.gz" tenir
  (cd "${c}/release" && sums "tenir-${version}-$(platform).tar.gz" >SHA256SUMS)

  keys=${c}/seed/onboard/onboard-test
  mkdir -p "${keys}" "${c}/where"
  chmod 700 "${c}/seed" "${c}/seed/onboard" "${keys}"
  echo "a stand-in kubeconfig" >"${c}/where/kubeconfig"
  echo '{"auths": {"registry.test": {"auth": "c3RhbmQtaW4="}}}' >"${c}/where/registry-auth.json"
  printf 'AWS_ACCESS_KEY_ID=a\nAWS_SECRET_ACCESS_KEY=b\n' >"${c}/where/snapshot-keys"
  WHERE="--kubeconfig ${c}/where/kubeconfig --context lab --registry registry.test/agents --registry-auth ${c}/where/registry-auth.json"
  WHERE="${WHERE} --snapshot-endpoint https://s3.test --snapshot-bucket snapshots --snapshot-region auto --snapshot-keys ${c}/where/snapshot-keys"
  for file in verify.pem tenir.pem tenir.client-secret tenir.webhook-secret; do
    echo "a stand-in, not a key" >"${keys}/${file}"
    chmod 600 "${keys}/${file}"
  done
  printf '{"login": "alice", "token": "stand-in"}\n' >"${c}/seed/login.json"
  chmod 600 "${c}/seed/login.json"
  made=${made}/onboard/onboard-test
  cat >"${c}/seed/onboard/onboard-test.json" <<EOF
{
  "version": 1,
  "cluster": "onboard-test",
  "chosen": {"owner": "alice", "repository": "onboard-test", "team": "growth", "docker": "rancher-desktop"},
  "done": {
    "docker": {"at": "2026-11-01T00:00:00Z"}, "owner": {"at": "2026-11-01T00:00:00Z"},
    "repository": {"at": "2026-11-01T00:00:00Z"}, "cluster": {"at": "2026-11-01T00:00:00Z"},
    "team": {"at": "2026-11-01T00:00:00Z"}, "record": {"at": "2026-11-01T00:00:00Z"},
    "ruleset-check": {"at": "2026-11-01T00:00:00Z"}, "verify-app": {"at": "2026-11-01T00:00:00Z"},
    "verify-install": {"at": "2026-11-01T00:00:00Z"}, "tenir-app": {"at": "2026-11-01T00:00:00Z"},
    "tenir-install": {"at": "2026-11-01T00:00:00Z"}, "gate": {"at": "2026-11-01T00:00:00Z"}
  },
  "apps": {
    "verify": {"id": 1, "slug": "tenir-verify-alice", "clientId": "Iv1.verify", "installationId": 11, "keyFile": "${made}/verify.pem"},
    "tenir": {"id": 2, "slug": "tenir-alice", "clientId": "Iv1.tenir", "installationId": 22, "keyFile": "${made}/tenir.pem",
      "clientSecretFile": "${made}/tenir.client-secret", "webhookSecretFile": "${made}/tenir.webhook-secret"}
  },
  "record": {"repository": "alice/onboard-test", "defaultBranch": "main", "commit": "${base}"},
  "gate": {"ruleset": 7},
  "agreed": {"github": "2026-11-01T00:00:00Z"}
}
EOF
  chmod 600 "${c}/seed/onboard/onboard-test.json"

  echo alice/onboard-test >"${c}/gh/repository"
  echo 7 >"${c}/gh/ruleset"
  echo active >"${c}/gh/enforcement"
  echo "${later}" >"${c}/gh/main"
  echo ahead >"${c}/gh/compare"
  echo '{"full_name": "alice/onboard-test", "default_branch": "main", "permissions": {"admin": true}}' >"${c}/gh/repo.json"
  # An earlier run's first pull request, which this run must not count.
  echo '{"number": 1, "title": "Build the platform on onboard-test", "user": {"login": "tenir-alice[bot]", "type": "Bot"}, "created_at": "2026-01-01T00:00:00Z", "state": "closed"}' \
    >"${c}/gh/pulls/1.json"
}

# Changes the seed's state with the Python $1, which edits `state`.
edit_state() {
  python3 -I - "${c}/seed/onboard/onboard-test.json" "$1" <<'EOF'
import json, sys
path, code = sys.argv[1], sys.argv[2]
state = json.load(open(path))
exec(code)
with open(path, "w") as f:
    json.dump(state, f, indent=2)
EOF
}

# Runs suite/onboard.sh in the case's folder with the arguments ARGS and
# WHERE, and with the variables $@ added; in the background with
# BACKGROUND=1, which sets pid.
run() {
  local -a call
  [[ ! -d ${c}/seed ]] || fingerprint "${c}/seed" >"${c}/seed.before"
  call=(env -i HOME="${c}/home" PATH="${c}/bin:${system}" TMPDIR="${TMPDIR:-/tmp}"
    TENIR_ONBOARD_SEED="${c}/seed" TENIR_ONBOARD_WORK="${c}/work" TENIR_ONBOARD_RELEASE_DIR="${c}/release"
    TENIR_SUITE_BIN="${c}/bin/tenir-suite" TENIR_IMAGE_REPOSITORY=registry.test/tenir TENIR_GITHUB_TOKEN=leaked
    TENIR_ONBOARD_STAND_INS="${c}/bin/stand-ins" DOCKER_CONFIG="${c}/home/.docker" DOCKER_CONTEXT=desktop-linux
    "$@" "${shell}" "${root}/suite/onboard.sh")
  if [[ -n ${BACKGROUND:-} ]]; then
    # shellcheck disable=SC2086 # ARGS and WHERE are the script's words, split on purpose
    "${call[@]}" ${ARGS} ${WHERE} >"${c}/out" 2>&1 &
    pid=$!
  else
    # shellcheck disable=SC2086 # ARGS and WHERE are the script's words, split on purpose
    "${call[@]}" ${ARGS} ${WHERE} >"${c}/out" 2>&1
    echo $? >"${c}/status"
  fi
}

# Runs suite/onboard/stand-ins.sh cluster in the case's folder with the
# arguments $@, into where/made.
make_cluster() {
  env -i HOME="${c}/home" PATH="${c}/bin:${system}" TMPDIR="${TMPDIR:-/tmp}" "${shell}" \
    "${here}/stand-ins.sh" cluster "${c}/where/made" "$@" >"${c}/out" 2>&1
  echo $? >"${c}/status"
}

# What the plugin prints for a kubelet's request, run as a kubelet runs it
# from the folder $1, with the arguments that the config $2 gives it and no
# PATH, is the response that gives the registry $3 the username $4 and the
# password $5. The shell is this machine's dash under the plugin's name, since
# macOS kills a copy of its own.
answers() {
  local script dash=/bin/dash
  [[ -x ${dash} ]] || dash=/bin/sh
  script=$(sed -n "s/^  - '\(.*\)'\$/\1/p" "$2")
  printf '{"kind":"CredentialProviderRequest","apiVersion":"credentialprovider.kubelet.k8s.io/v1","image":"%s/agents/echo:1"}' "$3" |
    (
      # shellcheck disable=SC2123 # the plugin has no PATH to use
      PATH=/nowhere
      exec -a "$1/tenir-any-registry-sign-in" "${dash}" -c "${script}"
    ) >"${c}/response.json" || return 1
  python3 -I - "${c}/response.json" "$3" "$4" "$5" <<'EOF'
import json, sys
path, host, user, password = sys.argv[1:5]
sys.exit(json.load(open(path)) != {
    "kind": "CredentialProviderResponse", "apiVersion": "credentialprovider.kubelet.k8s.io/v1",
    "cacheKeyType": "Registry", "auth": {host: {"username": user, "password": password}}})
EOF
}

# Every file of the folder $1 is its owner's alone.
all_private() { [[ -n "$(find "$1" -type f)" && -z "$(find "$1" \( -perm -0040 -o -perm -0020 -o -perm -0010 -o -perm -0004 -o -perm -0002 -o -perm -0001 \) -print)" ]]; }
# None of the case's output, logs and kind's config holds $1.
nowhere_said() { ! grep -qF -- "$1" "${c}/out" "${c}"/*.log "${c}"/kind.yaml "${c}/where/made/stand-ins.env" 2>/dev/null; }

check() {
  local what=$1
  shift
  if "$@"; then
    echo "PASS ${name}: ${what}"
  else
    echo "FAIL ${name}: ${what}"
    case_failed=1
  fi
}
status_is() { [[ "$(cat "${c}/status")" == "$1" ]]; }
says() { grep -qF -- "$2" "$1" 2>/dev/null; }
says_line() { grep -qxF -- "$2" "$1" 2>/dev/null; }
says_match() { grep -qE -- "$2" "$1" 2>/dev/null; }
silent() { ! grep -qF -- "$2" "$1" 2>/dev/null; }
# The calls that change the record, in order.
writes() { grep -E '^(PUT|PATCH|POST|DELETE) ' "${c}/gh/calls.log" 2>/dev/null; }
reset_only() {
  [[ "$(writes)" == "PUT repos/alice/onboard-test/rulesets/7 enforcement=disabled
PATCH repos/alice/onboard-test/git/refs/heads/main sha=${base} force=true
PUT repos/alice/onboard-test/rulesets/7 enforcement=active" ]]
}
no_writes() { [[ -z "$(writes)" ]]; }
at_base() { [[ "$(cat "${c}/gh/main")" == "${base}" && "$(cat "${c}/gh/enforcement")" == active ]]; }
untouched() { [[ "$(cat "${c}/gh/main")" == "${later}" && "$(cat "${c}/gh/enforcement")" == active ]]; }
ruleset_on() { [[ "$(cat "${c}/gh/enforcement")" == active ]]; }
seed_unchanged() { fingerprint "${c}/seed" | cmp -s - "${c}/seed.before"; }
unlocked() { [[ ! -e "${c}/seed/onboard-test.lock" ]]; }
copy_gone() { ! compgen -G "${c}/work/*/home" >/dev/null; }
copy_kept() { compgen -G "${c}/work/*/home" >/dev/null; }
summary() { cat "${c}"/work/*/logs/summary.txt 2>/dev/null; }
summary_says() { summary | grep -qF -- "$1"; }
summary_says_match() { summary | grep -qE -- "$1"; }
never_onboarded() { silent "${c}/tenir.log" "argv: onboard --yes"; }
down_ran() { says_line "${c}/tenir.log" "argv: onboard down --yes --kubeconfig ${c}/where/kubeconfig --context lab"; }
not_down() { silent "${c}/tenir.log" "argv: onboard down"; }
# The four files the state names are the seed's own, and there.
keys_in_seed() {
  [[ "$(grep -c "^key: ${c}/seed/onboard/onboard-test/" "${c}/tenir.log")" == 4 ]] && silent "${c}/tenir.log" "key missing"
}
github_side="done: cluster gate owner record repository ruleset-check team tenir-app tenir-install verify-app verify-install"
# The tools of the list that the system's own folders hold, as the summary
# names them.
others() {
  local tool dir found=""
  for tool in docker kind kubectl crane jq go cargo; do
    for dir in /usr/bin /bin /usr/sbin /sbin; do
      if [[ -x "${dir}/${tool}" ]]; then
        found="${found} ${tool}"
        break
      fi
    done
  done
  echo "the fresh PATH holds, besides gh:${found:- none of docker, kind, kubectl, crane, jq, go and cargo}"
}

case_kept() {
  setup kept kept
  run
  local run_dir="${c}/work/[0-9TZ]*"
  check "it ends with 0" status_is 0
  check "it says what it is about to do to the record" says "${c}/out" "resetting alice/onboard-test, as --reset agrees: its ruleset tenir-gate (7) is lifted, main moves from 2222222 to the seed's base 1111111, which takes 3 commits of earlier runs off it"
  check "the record's main is put back at the base, the ruleset lifted meanwhile" reset_only
  check "the record ends at the base, its ruleset active" at_base
  check "the install line installs the release" says "${c}/out" "PASS the install line installed tenir ${version}"
  check "tenir onboard is typed as the person types it, given the cluster, the registry and the bucket" says_line "${c}/tenir.log" "argv: onboard --yes --approve build,placement $(as_typed "${WHERE}")"
  check "the test copies the release into the registry first, as the person does" says_line "${c}/tenir.log" "argv: copy-images --to registry.test/agents --registry-config ${c}/where/registry-auth.json"
  check "and makes the registry's push Secret with kubectl" says "${c}/kubectl.log" "-n tenir-system create secret generic tenir-registry-push --type=kubernetes.io/dockerconfigjson --from-file=.dockerconfigjson=${c}/where/registry-auth.json"
  check "it runs in Tenir's folder of the run" says_match "${c}/tenir.log" "^TENIR_HOME=${run_dir}/home\$"
  check "it runs with the fresh PATH" says_match "${c}/tenir.log" "^PATH=${run_dir}/bin:${run_dir}/tools:${system}\$"
  check "it runs with the kubeconfig given" says_line "${c}/tenir.log" "KUBECONFIG=${c}/where/kubeconfig"
  check "Docker's config is an empty folder of the run's, not this machine's" says_match "${c}/tenir.log" "^DOCKER_CONFIG=${run_dir}/docker\$"
  check "it reads no credential store" says_line "${c}/tenir.log" "DOCKER_CONFIG: an empty folder"
  check "it is given TENIR_IMAGE_REPOSITORY" says_line "${c}/tenir.log" "TENIR_IMAGE_REPOSITORY=registry.test/tenir"
  check "it is given nothing else of this environment" says_line "${c}/tenir.log" "TENIR_GITHUB_TOKEN="
  check "it has no terminal to ask at" says_line "${c}/tenir.log" "stdin: not a terminal"
  check "the keys stay in the seed's folder, where its state names them" keys_in_seed
  check "Tenir's folder of the run holds the state alone, no key" says_line "${c}/tenir.log" "files in TENIR_HOME: ./onboard/onboard-test.json"
  check "its sign-in is a link to the seed's" says_line "${c}/tenir.log" "login: a link to ${c}/seed/login.json"
  check "its state starts after the gate" says_line "${c}/tenir.log" "${github_side}"
  check "the record's ruleset is on while tenir onboard runs" says_line "${c}/tenir.log" "ruleset: active"
  check "Tenir's first pull request is the run's, not an earlier run's" summary_says "Tenir's first pull request: #7 \"Build the platform on onboard-test: 9 steps of 4 components\","
  check "two commands are typed" summary_says "commands typed: 2"
  check "the line is counted as typed" summary_says "| TENIR_DOWNLOAD_URL=http://127.0.0.1:"
  check "tenir onboard is counted as typed" summary_says "  tenir onboard --yes --approve build,placement $(as_typed "${WHERE}")"
  check "the summary names the cluster, the registry and the bucket" summary_says "the cluster, the registry and the bucket: lab in ${c}/where/kubeconfig, registry.test/agents, snapshots at https://s3.test"
  check "the test makes the namespace of the bucket's Secret with kubectl" says_line "${c}/kubectl.log" "argv: --kubeconfig ${c}/where/kubeconfig --context lab create namespace ate-system --dry-run=client -o yaml"
  check "and the Secret, from the keys file, before tenir onboard" says_line "${c}/kubectl.log" "argv: --kubeconfig ${c}/where/kubeconfig --context lab -n ate-system create secret generic tenir-snapshot-keys --from-env-file=${c}/where/snapshot-keys --dry-run=client -o yaml"
  check "it applies both" says_line "${c}/kubectl.log" "argv: --kubeconfig ${c}/where/kubeconfig --context lab apply -f -"
  check "kept is timed" summary_says_match "^kept: [0-9]+s after the start\$"
  check "the summary names the tools of this machine that the fresh PATH holds" summary_says "$(others)"
  check "the result is kept" summary_says "result: kept"
  check "tenir onboard down takes Tenir off the cluster given" down_ran
  check "it makes no stand-ins" [ ! -e "${c}/stand-ins.log" ]
  check "the logs pass the secret filter" says_match "${c}/checker.log" "^argv: --check-logs ${run_dir}/logs\$"
  check "the run's copy goes" copy_gone
  check "the seed is as it was" seed_unchanged
  check "the lock is released" unlocked
}

case_renewed() {
  setup renewed renewed
  run
  check "it ends with 0" status_is 0
  check "the seed keeps the renewed sign-in" says_line "${c}/seed/login.json" '{"login": "alice", "token": "renewed"}'
  check "it says so" says "${c}/out" "the run renewed the seed's sign-in: the seed keeps the new one"
  check "the renewed sign-in is yours alone" [ "$(mode "${c}/seed/login.json")" = 600 ]
}

case_moved() {
  setup moved kept /nowhere/made-elsewhere
  run
  check "it ends with 0" status_is 0
  check "the paths of a seed made elsewhere are moved to where it is" keys_in_seed
}

case_pastgate() {
  setup pastgate kept
  edit_state 'for step in ["kind-cluster", "runner", "images", "install", "context", "sample", "build", "placement", "kept"]:
    state["done"][step] = {"at": "2026-11-02T00:00:00Z"}
state["kind"] = {"kind": "/nowhere/kind", "kindVersion": "v0.33.0", "nodeImage": "kindest/node", "context": "kind-onboard-test", "network": "kind", "registryPath": "localhost:5001/tenir"}
state["runner"] = {"name": "tenir-onboard-test-runner", "label": "tenir-onboard-test", "work": "/nowhere/runner"}
state["keeper"] = "http://127.0.0.1:18080"
state["images"] = {"tenir": "localhost:5001/tenir/tenir@sha256:00"}
state["chosen"].update({"context": "kind-onboard-test", "registry": "localhost:5001/tenir", "registryPort": 5001})
state["record"]["runnerLabel"] = "tenir-onboard-test"
state["agreed"]["cluster"] = "2026-11-02T00:00:00Z"'
  run
  check "it ends with 0" status_is 0
  check "it says which steps it does again" says "${c}/out" "the seed's steps after the gate are done again: build context images install kept kind-cluster placement runner sample"
  check "its state starts after the gate" says_line "${c}/tenir.log" "${github_side}"
  check "its state has no cluster, runner, keeper or images of the seed's" says_line "${c}/tenir.log" "slots: agreed apps chosen cluster done gate record version"
  check "its choices name no context or registry of the seed's" says_line "${c}/tenir.log" "chosen: owner repository team"
  check "its record names no runner" says_line "${c}/tenir.log" "record: commit defaultBranch repository"
  check "its state has the GitHub side agreed, not the cluster" says_line "${c}/tenir.log" "agreed: github"
  check "the seed is as it was" seed_unchanged
}

case_leftopen() {
  setup leftopen kept
  echo '{"number": 5, "title": "Build the platform on onboard-test", "user": {"login": "tenir-alice[bot]", "type": "Bot"}, "created_at": "2026-01-02T00:00:00Z", "state": "open"}' \
    >"${c}/gh/pulls/5.json"
  run
  check "it ends with 0" status_is 0
  check "it names what earlier runs left open" says "${c}/out" "the record holds pull requests that earlier runs left open, as they are: #5"
  check "it closes nothing" reset_only
}

case_lifted() {
  setup lifted kept
  echo disabled >"${c}/gh/enforcement"
  run
  check "it ends with 0" status_is 0
  check "it says it found the ruleset lifted" says "${c}/out" "the ruleset tenir-gate of alice/onboard-test is disabled now"
  check "the ruleset ends on" at_base
}

case_failed() {
  setup failed failed
  run
  check "it ends with 1" status_is 1
  check "it says how tenir onboard ended" says "${c}/out" "FAIL tenir onboard ended with 1: tenir: the step build failed"
  check "the result says why" summary_says "result: not kept: tenir onboard ended with 1"
  check "it still takes Tenir off the cluster" down_ran
  check "the record ends at the base, its ruleset active" at_base
  check "the run's copy goes" copy_gone
}

case_waits() {
  setup waits waits
  run
  check "it ends with 1" status_is 1
  check "it says that tenir onboard waits on a person" says "${c}/out" "FAIL tenir onboard ended with 2: it waits on a person"
  check "it still takes Tenir off the cluster" down_ran
}

case_nokept() {
  setup nokept nokept
  run
  check "it ends with 1" status_is 1
  check "a 0 without the step kept is no pass" says "${c}/out" "FAIL tenir onboard ended with 0, without the step kept done"
}

case_nopull() {
  setup nopull nopull
  run
  check "it ends with 1" status_is 1
  check "a run without a pull request of Tenir's is no pass" says "${c}/out" "FAIL Tenir's app, tenir-alice[bot], opened no pull request on alice/onboard-test during the run"
}

case_tampered() {
  setup tampered kept
  python3 -I -c 'import sys
p = sys.argv[1]
d = bytearray(open(p, "rb").read())
d[4] ^= 1
open(p, "wb").write(d)' "${c}/release/tenir-${version}-$(platform).tar.gz"
  run
  check "it ends with 1" status_is 1
  check "the line refuses the changed archive" says "${c}/out" "does not match SHA256SUMS"
  check "it says the line failed" says "${c}/out" "FAIL the install line ended with 1"
  check "tenir onboard never runs" never_onboarded
  check "nothing is taken down" not_down
  check "the record's ruleset is active" at_base
}

case_secret() {
  setup secret secret
  run
  check "it ends with 1" status_is 1
  check "a secret in the logs fails the run" says "${c}/out" "FAIL the logs did not pass the secret filter: found a GitHub token"
}

case_slow() {
  setup slow slow
  local began=${SECONDS}
  run TENIR_ONBOARD_LIMIT=2
  check "it ends with 1" status_is 1
  # What the stand-in started holds its output for 30 seconds more.
  check "it does not wait on what tenir onboard started" [ $((SECONDS - began)) -lt 25 ]
  check "it stops tenir onboard at the limit" says "${c}/out" "FAIL tenir onboard did not keep the task within 2s, and was stopped"
  check "it still takes Tenir off the cluster" down_ran
}

case_keep() {
  setup keep kept
  run TENIR_ONBOARD_KEEP=1
  check "it ends with 0" status_is 0
  check "the cluster stays" not_down
  check "it says how to take it down" says_match "${c}/out" "TENIR_HOME=${c}/work/[0-9TZ]*/home .*/tenir onboard down --yes --kubeconfig ${c}/where/kubeconfig --context lab"
  check "the run's copy stays, for that" copy_kept
}

case_downfails() {
  setup downfails downfails
  run
  check "it ends with 1" status_is 1
  check "it says Tenir is not taken off the cluster" says "${c}/out" "FAIL tenir onboard down did not take Tenir off the cluster"
}

case_nomove() {
  setup nomove kept
  : >"${c}/gh/ignore-move"
  run
  check "it ends with 1" status_is 1
  check "it reads main back" says "${c}/out" "FAIL main of alice/onboard-test is not at 1111111 after the reset"
  check "the ruleset is on again" untouched
  check "tenir onboard never runs" never_onboarded
}

case_norestore() {
  setup norestore kept
  : >"${c}/gh/ignore-restore"
  run
  check "it ends with 1" status_is 1
  check "it reads the ruleset back" says "${c}/out" "FAIL the ruleset 7 of alice/onboard-test is not active again"
  check "it says where to turn the ruleset on" says "${c}/out" "FAIL the ruleset tenir-gate of alice/onboard-test may still be lifted: turn it on at https://github.com/alice/onboard-test/settings/rules/7"
  check "tenir onboard never runs" never_onboarded
}

case_stopped() {
  setup stopped kept
  : >"${c}/gh/slow-move"
  local _
  BACKGROUND=1 run
  for _ in $(seq 1 100); do
    grep -q '^PATCH ' "${c}/gh/calls.log" 2>/dev/null && break
    sleep 0.1
  done
  kill -TERM "${pid}"
  wait "${pid}"
  echo $? >"${c}/status"
  check "it ends with 143" status_is 143
  check "the ruleset is on again after a stop while it was lifted" ruleset_on
  check "it says so" says "${c}/out" "the ruleset tenir-gate of alice/onboard-test is on again"
  check "tenir onboard never runs" never_onboarded
  check "the lock is released" unlocked
}

case_liftlost() {
  setup liftlost kept
  : >"${c}/gh/lift-lost"
  run
  check "it ends with 1" status_is 1
  check "it says the lift failed" says "${c}/out" "FAIL lifting the ruleset 7 of alice/onboard-test"
  check "the ruleset is on again, though GitHub's answer was lost" ruleset_on
  check "main is not moved" untouched
}

case_noonboard() {
  setup noonboard old
  run
  check "it ends with 1" status_is 1
  check "it says the release has no tenir onboard" says "${c}/out" "FAIL the install line left no tenir with tenir onboard at "
  check "tenir onboard never runs" never_onboarded
}

case_liftrefused() {
  setup liftrefused kept
  : >"${c}/gh/refuse-lift"
  run
  check "it ends with 1" status_is 1
  check "it says the ruleset could not be lifted" says "${c}/out" "FAIL lifting the ruleset 7 of alice/onboard-test"
  check "main is not moved" untouched
  check "tenir onboard never runs" never_onboarded
}

# Serves the case's folder served/ on 127.0.0.1, and sets port, as
# suite/onboard.sh serves a release: without a lookup of the address's name.
serve() {
  local _
  python3 -I -u - "${c}/served" >"${c}/server.log" 2>&1 <<'EOF' &
import functools, http.server, socketserver, sys
class Server(http.server.ThreadingHTTPServer):
    def server_bind(self):
        socketserver.TCPServer.server_bind(self)
        self.server_name, self.server_port = "127.0.0.1", self.server_address[1]
handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=sys.argv[1])
with Server(("127.0.0.1", 0), handler) as server:
    print("port %d" % server.server_address[1])
    server.serve_forever()
EOF
  server=$!
  port=""
  for _ in $(seq 1 150); do
    port=$(sed -n 's/^port \([0-9][0-9]*\)$/\1/p' "${c}/server.log" | head -n 1)
    [[ -z ${port} ]] || break
    sleep 0.2
  done
}
unserve() {
  kill "${server}" 2>/dev/null
  wait "${server}" 2>/dev/null
  server=""
}

case_url() {
  setup url kept
  mkdir -p "${c}/served/v${version}"
  cp "${c}/release/"* "${root}/scripts/install.sh" "${c}/served/v${version}/"
  cp "${root}/scripts/install.sh" "${c}/served/install.sh"
  echo "${version}" >"${c}/served/latest"
  serve
  run TENIR_ONBOARD_RELEASE_DIR= TENIR_DOWNLOAD_URL="http://127.0.0.1:${port}/"
  unserve
  check "it ends with 0" status_is 0
  check "the line downloads from TENIR_DOWNLOAD_URL" summary_says "curl -fsSL http://127.0.0.1:${port}/install.sh | TENIR_DOWNLOAD_URL=http://127.0.0.1:${port} bash"
}

case_urlwrongpin() {
  setup urlwrongpin kept
  mkdir -p "${c}/served"
  serve
  run TENIR_ONBOARD_RELEASE_DIR= TENIR_DOWNLOAD_URL="http://127.0.0.1:${port}" TENIR_ONBOARD_VERSION=9.9.8
  unserve
  check "it ends with 2" status_is 2
  check "it says the server holds no such release" says "${c}/out" "NOT STARTED: http://127.0.0.1:${port} holds no release 9.9.8"
  check "it changes nothing on the record" no_writes
}

case_pinned() {
  setup pinned kept
  run TENIR_ONBOARD_VERSION=v${version}
  check "it ends with 0" status_is 0
  check "the line is asked for the version" summary_says "TENIR_VERSION=${version} bash"
}

case_wrongpin() {
  setup wrongpin kept
  run TENIR_ONBOARD_VERSION=9.9.8
  check "it ends with 2" status_is 2
  check "it says the release is another" says "${c}/out" "NOT STARTED: TENIR_ONBOARD_VERSION is 9.9.8, and ${c}/release holds ${version}"
  check "it changes nothing on the record" no_writes
}

case_usage() {
  setup usage kept
  ARGS="--reset"
  run
  check "it ends with 2" status_is 2
  check "it says how it is run" says "${c}/out" "usage: suite/onboard.sh --reset <owner>/<name> WHERE [--until <step>], or suite/onboard.sh seed WHERE,"
  check "it changes nothing on the record" no_writes
}

case_noreset() {
  setup noreset kept
  ARGS=""
  run
  check "it ends with 2" status_is 2
  check "it says what a run does to the record, and how to agree" says "${c}/out" "NOT STARTED: a run moves main of alice/onboard-test, the seed's record, back to its first commit 1111111, with its ruleset lifted meanwhile: run suite/onboard.sh --reset alice/onboard-test to agree"
  check "it changes nothing on the record" no_writes
}

case_wrongreset() {
  setup wrongreset kept
  ARGS="--reset bob/other"
  run
  check "it ends with 2" status_is 2
  check "it resets the seed's record alone" says "${c}/out" "NOT STARTED: --reset bob/other: the seed's record is alice/onboard-test, and a run resets that one alone"
  check "it changes nothing on the record" no_writes
}

case_noseed() {
  setup noseed kept
  run TENIR_ONBOARD_SEED=
  check "it ends with 2" status_is 2
  check "it says what the seed is" says "${c}/out" "NOT STARTED: TENIR_ONBOARD_SEED names the seed: Tenir's folder as tenir onboard --until gate"
  check "it changes nothing on the record" no_writes
  check "tenir onboard never runs" never_onboarded
}

case_notseed() {
  setup notseed kept
  rm -rf "${c}/seed/onboard"
  run
  check "it ends with 2" status_is 2
  check "it says the folder is no onboarding's" says "${c}/out" "NOT STARTED: ${c}/seed holds no sign-in or no onboarding"
  check "it changes nothing on the record" no_writes
}

case_nogate() {
  setup nogate kept
  edit_state 'del state["done"]["gate"]'
  run
  check "it ends with 2" status_is 2
  check "it refuses a seed before the gate" says "${c}/out" "NOT STARTED: the seed's onboarding of onboard-test has not set up the gate"
  check "it changes nothing on the record" no_writes
}

case_version() {
  setup version kept
  edit_state 'state["version"] = 2'
  run
  check "it ends with 2" status_is 2
  check "it refuses a state it does not know" says "${c}/out" "NOT STARTED: the seed's state is of version 2, and this test reads version 1"
  check "it changes nothing on the record" no_writes
}

case_twoclusters() {
  setup twoclusters kept
  cp "${c}/seed/onboard/onboard-test.json" "${c}/seed/onboard/other.json"
  run
  check "it ends with 2" status_is 2
  check "it asks which cluster" says "${c}/out" "NOT STARTED: the seed onboards onboard-test, other: name one with TENIR_ONBOARD_CLUSTER"
}

case_signedout() {
  setup signedout kept
  : >"${c}/gh/signed-out"
  run
  check "it ends with 2" status_is 2
  check "it says gh is not signed in" says "${c}/out" "NOT STARTED: gh is not signed in"
}

case_notadmin() {
  setup notadmin kept
  echo '{"full_name": "alice/onboard-test", "default_branch": "main", "permissions": {"admin": false}}' >"${c}/gh/repo.json"
  run
  check "it ends with 2" status_is 2
  check "it says why" says "${c}/out" "NOT STARTED: gh's account is not an administrator of alice/onboard-test"
  check "it changes nothing on the record" no_writes
}

case_diverged() {
  setup diverged kept
  echo diverged >"${c}/gh/compare"
  run
  check "it ends with 2" status_is 2
  check "it refuses a main that does not come from the base" says "${c}/out" "NOT STARTED: main of alice/onboard-test holds commits that do not come from the seed's base"
  check "it changes nothing on the record" no_writes
  check "the seed is unlocked" unlocked
}

case_nodocker() {
  setup nodocker kept
  : >"${c}/docker-down"
  run
  check "a cluster, a registry and a bucket given need no Docker: it ends with 0" status_is 0
  check "it runs no docker" [ ! -e "${c}/docker.log" ]
  check "it runs no kind" [ ! -e "${c}/kind.log" ]
  check "the person's PATH has no docker of this machine's" silent "${c}/tenir.log" "docker: ${c}"
}

case_nodockerstandins() {
  setup nodockerstandins kept
  local rest=${WHERE#*--context lab }
  : >"${c}/docker-down"
  for WHERE in --stand-ins "--stand-in-cluster ${rest}"; do
    run
    check "${WHERE%% *} ends with 2" status_is 2
    check "it says Docker does not answer" says "${c}/out" "NOT STARTED: Docker does not answer: Cannot connect to the Docker daemon"
    check "it changes nothing on the record" no_writes
  done
}

case_images() {
  setup images kept
  mkdir -p "${c}/layouts/tenir-${version}"
  printf 'robot:a-token\n' >"${c}/where/token"
  WHERE="${WHERE/registry-auth.json/token}"
  run TENIR_ONBOARD_IMAGES="${c}/layouts/" TENIR_IMAGE_REPOSITORY=
  check "it ends with 0" status_is 0
  check "tenir copy-images is given the layouts" says_match "${c}/tenir.log" "^argv: copy-images --to registry.test/agents --registry-config [^ ]*/registry-push.json --from-layouts ${c}/layouts\$"
  check "tenir onboard is given the registry as its mirror" says_line "${c}/tenir.log" "argv: onboard --yes --approve build,placement $(as_typed "${WHERE}")"
  check "Tenir's own image comes from the registry" says_line "${c}/tenir.log" "TENIR_IMAGE_REPOSITORY=registry.test/agents/tenir"
  check "it pushes nothing itself" [ ! -e "${c}/docker.log" ]
}

case_noimages() {
  setup noimages kept
  run TENIR_ONBOARD_IMAGES="${c}/nowhere"
  check "it ends with 2" status_is 2
  check "it says there is no folder" says "${c}/out" "NOT STARTED: TENIR_ONBOARD_IMAGES names no folder: ${c}/nowhere"
  check "it changes nothing on the record" no_writes
}

case_locked() {
  setup locked kept
  mkdir "${c}/seed/onboard-test.lock"
  run
  check "it ends with 2" status_is 2
  check "it says another run uses the seed" says "${c}/out" "NOT STARTED: another run uses the seed"
  check "it leaves the other run's lock" [ -d "${c}/seed/onboard-test.lock" ]
  check "it changes nothing on the record" no_writes
}

case_seed() {
  setup seed kept
  ARGS=seed
  run TENIR_ONBOARD_SEED="${c}/made" TENIR_ONBOARD_RECORD=alice/onboard-test
  check "it ends with 0" status_is 0
  check "tenir onboard runs until the gate, for the record and cluster asked" says_line "${c}/tenir.log" "argv: onboard --cluster onboard-test --owner alice --repository onboard-test --until gate $(as_typed "${WHERE}")"
  check "in the seed's folder, as Tenir's" says_line "${c}/tenir.log" "TENIR_HOME=${c}/made"
  check "then takes Tenir off the cluster" down_ran
  check "it says what the seed holds" says "${c}/out" "PASS the seed is in ${c}/made: alice/onboard-test with its gate, from its first commit 1111111, and Tenir taken off the cluster"
  check "the seed is yours alone" [ "$(mode "${c}/made")" = 700 ]
  check "it changes nothing on the record" no_writes
}

case_seedthere() {
  setup seedthere kept
  ARGS=seed
  run TENIR_ONBOARD_RECORD=alice/onboard-test
  check "it ends with 2" status_is 2
  check "it keeps the seed that is there" says "${c}/out" "NOT STARTED: ${c}/seed holds an onboarding already"
  check "tenir onboard never runs" silent "${c}/tenir.log" "argv: onboard"
}

case_until() {
  setup until kept
  ARGS="${record_reset} --until context"
  run
  check "it ends with 0" status_is 0
  check "tenir onboard runs until the step, with no approval" says_line "${c}/tenir.log" "argv: onboard --yes --until context $(as_typed "${WHERE}")"
  check "it passes once the step is done" says "${c}/out" "PASS tenir onboard did the step context, and was given no approval"
  check "the result is the step" summary_says "result: context done"
  check "it takes Tenir off the cluster after" down_ran
}

case_untilnot() {
  setup untilnot nokept
  ARGS="${record_reset} --until context"
  run
  check "it ends with 1" status_is 1
  check "it fails when the step is not done" says "${c}/out" "FAIL tenir onboard ended with 0, without the step context done"
  check "the result says so" summary_says "result: context not done: tenir onboard ended with 0, without the step context done"
}

case_standins() {
  setup standins kept
  WHERE="--stand-ins"
  ARGS="${record_reset} --until install"
  run
  local where_dir="${c}/work/[0-9TZ]*/where"
  check "it ends with 0" status_is 0
  check "the test makes the stand-ins, into the run's folder" says_match "${c}/stand-ins.log" "^argv: up ${where_dir}\$"
  check "tenir onboard is given the stand-ins" says_match "${c}/tenir.log" "^argv: onboard --yes --until install --kubeconfig ${where_dir}/kubeconfig --context kind-tenir-any-test --registry localhost:5021/tenir --mirror localhost:5021/tenir --registry-endpoint http://tenir-any-registry:5000 --snapshot-setting storage.snapshotLocation=s3://tenir-any-snapshots/ --snapshot-setting storage.bucketName=tenir-any-snapshots --snapshot-plugin-env ATE_STORAGE_BACKEND=s3 --snapshot-plugin-env AWS_ENDPOINT_URL=http://tenir-any-s3:9000 --snapshot-plugin-env AWS_REGION=us-east-1 --snapshot-plugin-env AWS_S3_USE_PATH_STYLE=true --snapshot-secret tenir-snapshot-keys\$"
  check "the test makes the bucket's Secret with kubectl, from the stand-ins' keys" says_match "${c}/kubectl.log" "^argv: --kubeconfig ${where_dir}/kubeconfig --context kind-tenir-any-test -n ate-system create secret generic tenir-snapshot-keys --from-env-file=${where_dir}/snapshot-keys --dry-run=client -o yaml\$"
  check "it takes Tenir off the stand-in cluster" says_match "${c}/tenir.log" "^argv: onboard down --yes --kubeconfig ${where_dir}/kubeconfig --context kind-tenir-any-test\$"
  check "then takes the stand-ins down" says_match "${c}/stand-ins.log" "^argv: down ${where_dir}\$"
  check "the summary says the run was on stand-ins" summary_says "the cluster, the registry and the bucket: the stand-ins, kind-tenir-any-test"
}

case_standinskept() {
  setup standinskept kept
  WHERE="--stand-ins"
  ARGS="${record_reset} --until install"
  run TENIR_ONBOARD_KEEP=1
  check "it ends with 0" status_is 0
  check "the stand-ins stay" silent "${c}/stand-ins.log" "argv: down"
  check "it says how to take them down" says "${c}/out" "the stand-ins stay, with TENIR_ONBOARD_KEEP=1. To take them down: ${c}/bin/stand-ins down"
}

case_standinsfail() {
  setup standinsfail kept
  WHERE="--stand-ins"
  : >"${c}/stand-ins-fail"
  run
  check "it ends with 1" status_is 1
  check "it says why" says "${c}/out" "FAIL making the stand-ins: FAIL a container tenir-any-registry is there already"
  check "tenir onboard never runs" never_onboarded
  check "it does not touch the record" no_writes
  check "it takes down what it made" says "${c}/stand-ins.log" "argv: down"
}

case_standinsandwhere() {
  setup standinsandwhere kept
  WHERE="--stand-ins ${WHERE}"
  run
  check "it ends with 2" status_is 2
  check "it says the stand-ins are the cluster, the registry and the bucket" says "${c}/out" "--stand-ins makes the cluster, the registry and the bucket: name none of them with it"
  check "it makes no stand-ins" [ ! -e "${c}/stand-ins.log" ]
}

case_nowhere() {
  setup nowhere kept
  WHERE=""
  run
  check "it ends with 2" status_is 2
  check "it asks for the cluster" says "${c}/out" "the cluster: --kubeconfig <file> and --context <name>, or --stand-ins"
  check "it changes nothing on the record" no_writes
}

case_noregistry() {
  setup noregistry kept
  WHERE="--kubeconfig ${c}/where/kubeconfig --context lab"
  run
  check "it ends with 2" status_is 2
  check "it asks for the registry" says "${c}/out" "the registry: --registry <path> and --registry-auth <file>, or --stand-ins"
}

case_halfbucket() {
  setup halfbucket kept
  WHERE="${WHERE% --snapshot-keys *}"
  run
  check "it ends with 2" status_is 2
  check "it asks for all four of the bucket" says "${c}/out" "the bucket: --snapshot-endpoint, --snapshot-bucket, --snapshot-region and --snapshot-keys, all four or none"
}

case_provider() {
  setup provider kept
  WHERE="${WHERE} --image-credential-provider-config /etc/providers.yaml --image-credential-provider-bin-dir /opt/bin"
  run
  check "it ends with 0" status_is 0
  check "tenir onboard is given both paths" says_line "${c}/tenir.log" "argv: onboard --yes --approve build,placement $(as_typed "${WHERE}")"
  check "it makes no cluster" [ ! -e "${c}/stand-ins.log" ]
  check "it touches no node" silent "${c}/docker.log" "argv: exec"
}

case_incluster() {
  setup incluster kept
  local rest=${WHERE#*--context lab } made
  WHERE="--stand-in-cluster ${rest}"
  run
  made=$(sed -n 's/^argv: cluster \([^ ]*\) .*/\1/p' "${c}/stand-ins.log")
  check "it ends with 0" status_is 0
  check "the nodes sign in with the push credentials, at GKE's paths" says_line "${c}/stand-ins.log" \
    "argv: cluster ${made} --registry registry.test/agents --registry-auth ${c}/where/registry-auth.json --image-credential-provider-config /etc/srv/kubernetes/cri_auth_config.yaml --image-credential-provider-bin-dir /home/kubernetes/bin"
  check "tenir onboard is given the cluster and the paths" says_line "${c}/tenir.log" \
    "argv: onboard --yes --approve build,placement --kubeconfig ${made}/kubeconfig --context kind-tenir-any-test $(as_typed "${rest}") --image-credential-provider-config /etc/srv/kubernetes/cri_auth_config.yaml --image-credential-provider-bin-dir /home/kubernetes/bin"
  check "it takes the cluster down" says_line "${c}/stand-ins.log" "argv: down ${made}"
}

case_inclusterread() {
  setup inclusterread kept
  echo '{"auths": {"registry.test": {"auth": "cmVhZDpvbmx5"}}}' >"${c}/where/read-auth.json"
  WHERE="--stand-in-cluster ${WHERE#*--context lab } --registry-read-auth ${c}/where/read-auth.json"
  WHERE="${WHERE} --image-credential-provider-config /etc/providers.yaml --image-credential-provider-bin-dir /opt/bin"
  run
  check "it ends with 0" status_is 0
  check "the nodes sign in with the read credentials, at the paths given" says "${c}/stand-ins.log" \
    "--registry-auth ${c}/where/read-auth.json --image-credential-provider-config /etc/providers.yaml --image-credential-provider-bin-dir /opt/bin"
  check "tenir onboard is given the paths" says "${c}/tenir.log" "--image-credential-provider-config /etc/providers.yaml --image-credential-provider-bin-dir /opt/bin"
}

case_inclusterandcontext() {
  setup inclusterandcontext kept
  WHERE="--stand-in-cluster ${WHERE}"
  run
  check "it ends with 2" status_is 2
  check "it says the test makes the cluster" says "${c}/out" "--stand-in-cluster makes the cluster: name no --kubeconfig and no --context with it"
  check "it makes no cluster" [ ! -e "${c}/stand-ins.log" ]
}

case_nodes() {
  setup nodes kept
  local made=${c}/where/made/stand-ins/node-credentials
  # A password as a key file is: long, with quotes, a colon and a backslash.
  local user=_json_key password='{"key": "not:a\\nkey"}'
  printf '{"auths": {"other.test": {"auth": "eDp5"}, "https://registry.test": {"auth": "%s"}}}\n' \
    "$(printf '%s:%s' "${user}" "${password}" | base64 | tr -d '\n')" >"${c}/where/registry-auth.json"
  make_cluster --registry registry.test/agents --registry-auth "${c}/where/registry-auth.json"
  check "it ends with 0" status_is 0
  check "kind is given the mounts and the kubelet's two flags" diff - "${c}/kind.yaml" <<EOF
# The cluster that Agent Substrate v1.0.1's hack/create-kind-cluster.sh
# makes, with its defaults: one node, IPv4, and no /dev/kvm.
kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
nodes:
- role: control-plane
  extraMounts:
  - hostPath: "${made}/config.yaml"
    containerPath: "/etc/srv/kubernetes/cri_auth_config.yaml"
    readOnly: true
  - hostPath: "${made}/bin"
    containerPath: "/home/kubernetes/bin"
    readOnly: true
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
- |
  kind: InitConfiguration
  nodeRegistration:
    kubeletExtraArgs:
    - name: image-credential-provider-config
      value: "/etc/srv/kubernetes/cri_auth_config.yaml"
    - name: image-credential-provider-bin-dir
      value: "/home/kubernetes/bin"
- |
  kind: JoinConfiguration
  nodeRegistration:
    kubeletExtraArgs:
    - name: image-credential-provider-config
      value: "/etc/srv/kubernetes/cri_auth_config.yaml"
    - name: image-credential-provider-bin-dir
      value: "/home/kubernetes/bin"
EOF
  check "the provider's config matches the registry's host" diff - "${made}/config.yaml" <<'EOF'
apiVersion: kubelet.config.k8s.io/v1
kind: CredentialProviderConfig
providers:
- name: tenir-any-registry-sign-in
  apiVersion: credentialprovider.kubelet.k8s.io/v1
  matchImages:
  - "registry.test"
  defaultCacheDuration: 1h
  args:
  - "-c"
  - '. "${0%/*}/tenir-any-registry-sign-in.sh"'
EOF
  check "the plugin is the node image's dash" says "${made}/bin/tenir-any-registry-sign-in" "/usr/bin/dash of tenir-any-shell"
  check "the plugin may run" [ -x "${made}/bin/tenir-any-registry-sign-in" ]
  check "the plugin answers the kubelet with the credentials" answers "${made}/bin" "${made}/config.yaml" registry.test "${user}" "${password}"
  # As atelet has it, mounted at a path of its own.
  mv "${made}/bin" "${c}/elsewhere"
  check "the plugin answers from another folder" answers "${c}/elsewhere" "${made}/config.yaml" registry.test "${user}" "${password}"
  mv "${c}/elsewhere" "${made}/bin"
  check "the folder is private" [ "$(mode "${made}")$(mode "${made}/bin")$(mode "${c}/where/made")" = 700700700 ]
  check "each file is private" all_private "${made}"
  check "the response is of mode 600" [ "$(mode "${made}/bin/response.json")" = 600 ]
  check "nothing printed holds the password" nowhere_said "not:a"
  check "nothing printed holds it encoded" nowhere_said "$(printf '%s:%s' "${user}" "${password}" | base64 | cut -c1-20)"
  check "the cluster's kubeconfig and context are written" says_line "${c}/where/made/stand-ins.env" "context=kind-tenir-any-test"
  env -i HOME="${c}/home" PATH="${c}/bin:${system}" "${shell}" "${here}/stand-ins.sh" down "${c}/where/made" >>"${c}/out" 2>&1
  check "taking the cluster down removes the credentials" [ ! -e "${made}" ]
}

case_nodestoken() {
  setup nodestoken kept
  local made=${c}/where/made/stand-ins/node-credentials
  echo 'reader:a-stand-in:token' >"${c}/where/token"
  make_cluster --registry localhost:5021/agents --registry-auth "${c}/where/token" \
    --image-credential-provider-config /etc/providers.yaml --image-credential-provider-bin-dir /opt/bin
  check "it ends with 0" status_is 0
  check "the plugin answers with the token" answers "${made}/bin" "${made}/config.yaml" localhost:5021 reader a-stand-in:token
  check "the config goes to the path given" says "${c}/kind.yaml" 'containerPath: "/etc/providers.yaml"'
  check "the plugin goes to the folder given" says "${c}/kind.yaml" 'containerPath: "/opt/bin"'
  check "nothing is at GKE's paths" silent "${c}/kind.yaml" /kubernetes
  check "nothing printed holds the token" nowhere_said a-stand-in
}

case_nodesplain() {
  setup nodesplain kept
  make_cluster
  check "it ends with 0" status_is 0
  check "kind is given no mount" silent "${c}/kind.yaml" extraMounts
  check "the kubelet is given no provider" silent "${c}/kind.yaml" credential
  check "no credentials are written" [ ! -e "${c}/where/made/stand-ins/node-credentials" ]
}

case_nodesnone() {
  setup nodesnone kept
  echo '{"auths": {"other.test": {"auth": "c2VjcmV0OndvcmRz"}}}' >"${c}/where/registry-auth.json"
  make_cluster --registry registry.test/agents --registry-auth "${c}/where/registry-auth.json"
  check "it ends with 1" status_is 1
  check "it says the registry has no entry" says "${c}/out" "${c}/where/registry-auth.json: has no entry for registry.test under auths"
  check "it makes no cluster" silent "${c}/kind.log" "create cluster"
  check "nothing printed holds the credentials" nowhere_said c2VjcmV0OndvcmRz
}

case_nodeshalf() {
  setup nodeshalf kept
  make_cluster --registry registry.test/agents --registry-auth "${c}/where/registry-auth.json" --image-credential-provider-config /etc/providers.yaml
  check "it ends with 1" status_is 1
  check "it asks for both paths" says "${c}/out" "both paths or neither"
  check "it makes no cluster" silent "${c}/kind.log" "create cluster"
}

case_halfprovider() {
  setup halfprovider kept
  WHERE="${WHERE} --image-credential-provider-config /etc/providers.yaml"
  run
  check "it ends with 2" status_is 2
  check "it asks for both paths" says "${c}/out" "the nodes' image credential provider: --image-credential-provider-config and --image-credential-provider-bin-dir, both or neither"
}

case_nobucket() {
  setup nobucket kept
  WHERE="${WHERE% --snapshot-endpoint *}"
  run
  check "it ends with 0" status_is 0
  check "tenir onboard is given no bucket" says_line "${c}/tenir.log" "argv: onboard --yes --approve build,placement $(as_typed "${WHERE}")"
  check "and the test makes no Secret for a bucket" silent "${c}/kubectl.log" "ate-system"
}

case_nosecret() {
  setup nosecret kept
  : >"${c}/kubectl-down"
  run
  check "it ends with 1" status_is 1
  check "it says the Secret could not be made" says "${c}/out" "FAIL making the Secret tenir-snapshot-keys in ate-system with kubectl"
  check "tenir onboard is not typed" silent "${c}/tenir.log" "argv: onboard --yes --approve build,placement"
}

case_readauth() {
  setup readauth kept
  echo "a stand-in token" >"${c}/where/read-token"
  WHERE="${WHERE/ --snapshot-endpoint/ --registry-read-auth ${c}/where/read-token --snapshot-endpoint}"
  run
  check "it ends with 0" status_is 0
  check "tenir onboard is given the read Secret's name" says "${c}/tenir.log" "--read-secret tenir-registry-read --snapshot-setting"
  check "which the test makes with kubectl from the token" says_match "${c}/kubectl.log" "create secret generic tenir-registry-read --type=kubernetes.io/dockerconfigjson --from-file=.dockerconfigjson=[^ ]*/registry-read.json"
}

case_nokubeconfig() {
  setup nokubeconfig kept
  rm "${c}/where/kubeconfig"
  run
  check "it ends with 2" status_is 2
  check "it says the file is not there" says "${c}/out" "NOT STARTED: --kubeconfig ${c}/where/kubeconfig: there is no file there that this user may read"
  check "it changes nothing on the record" no_writes
}

case_credstore() {
  setup credstore kept
  echo '{"auths": {"registry.test": {}}, "credsStore": "osxkeychain"}' >"${c}/where/registry-auth.json"
  run
  check "it ends with 2" status_is 2
  check "it refuses a Docker config that reads a credential store" says "${c}/out" "NOT STARTED: --registry-auth ${c}/where/registry-auth.json: a Docker config there needs \"auths\", and no credsStore or credHelpers"
  check "it changes nothing on the record" no_writes
  check "tenir onboard never runs" never_onboarded
}

# Three sample layouts in the folder $1, as the workflow sample-images keeps
# them, with the caller's CALL_PATH; with $2, one of them, notes-2.0, is not
# a layout.
layouts() {
  local name digest
  for name in notes-1.0 notes-2.0 caller-1.0; do
    mkdir -p "$1/${name}/blobs/sha256"
    [[ ${2:-} == "${name}" ]] && continue
    digest=$(printf '%s' "${name}" | sums | cut -c1-64)
    echo '{"imageLayoutVersion": "1.0.0"}' >"$1/${name}/oci-layout"
    echo "{\"schemaVersion\": 2, \"manifests\": [{\"digest\": \"sha256:${digest}\"}]}" >"$1/${name}/index.json"
    echo "tenir-samples/${name%-*}:${name##*-}@sha256:${digest}" >"$1/${name}/REFERENCE"
  done
  echo growth/notes/whoami >"$1/caller-1.0/CALL_PATH"
}

# An --agent that is refused before anything changes: it ends with 2, says
# $1, writes nothing on the record and never onboards.
refused_agent() {
  run "$@"
  check "it ends with 2" status_is 2
  check "it says why" says "${c}/out" "${said}"
  check "it changes nothing on the record" no_writes
  check "tenir onboard never runs" never_onboarded
}

case_agentnovalue() {
  setup agentnovalue kept
  WHERE="${WHERE} --agent"
  said="--agent takes a value"
  refused_agent
}

case_agentnodir() {
  setup agentnodir kept
  ARGS="${record_reset} --agent ${c}/nowhere"
  said="NOT STARTED: --agent ${c}/nowhere: there is no folder there"
  refused_agent
}

case_agentnolayout() {
  setup agentnolayout kept
  layouts "${c}/samples" notes-2.0
  ARGS="${record_reset} --agent ${c}/samples"
  said="NOT STARTED: --agent ${c}/samples: notes-2.0 is not an OCI layout there: the workflow sample-images keeps the three"
  refused_agent
}

case_agentempty() {
  setup agentempty kept
  mkdir -p "${c}/samples"
  ARGS="${record_reset} --agent ${c}/samples"
  said="notes-1.0 is not an OCI layout there; notes-2.0 is not an OCI layout there; caller-1.0 is not an OCI layout there; caller-1.0 has no CALL_PATH"
  refused_agent
}

case_agentuntil() {
  setup agentuntil kept
  layouts "${c}/samples"
  ARGS="${record_reset} --agent ${c}/samples --until context"
  said="--agent goes on once the task is kept, and --until stops before: name one of them"
  refused_agent
}

case_agentseed() {
  setup agentseed kept
  layouts "${c}/samples"
  ARGS="seed --agent ${c}/samples"
  said="--agent is for a run"
  refused_agent TENIR_ONBOARD_RECORD=alice/onboard-test
}

case_agentstandins() {
  setup agentstandins kept
  layouts "${c}/samples"
  WHERE="--stand-ins"
  ARGS="${record_reset} --agent ${c}/samples"
  said="--agent needs a registry that the cluster pulls from by its own name: not with --stand-ins"
  refused_agent
}

case_agentnocrane() {
  setup agentnocrane kept
  layouts "${c}/samples"
  ARGS="${record_reset} --agent ${c}/samples"
  said="NOT STARTED: crane is needed with --agent, and it is not on the PATH"
  refused_agent
}

case_agentfromalone() {
  setup agentfromalone kept
  ARGS="${record_reset} --agent-from charter"
  said="--agent-from goes with --agent <dir>"
  refused_agent
}

case_agentfromunknown() {
  setup agentfromunknown kept
  layouts "${c}/samples"
  ARGS="${record_reset} --agent ${c}/samples --agent-from nowhere"
  said="--agent-from names a step of the agent part, one of: images charter declare approve served proven call resume task version worker end"
  refused_agent
}

case_agentfromnorun() {
  setup agentfromnorun kept
  layouts "${c}/samples"
  ARGS="${record_reset} --agent ${c}/samples --agent-from charter"
  said="NOT STARTED: --agent-from goes on in the folder of a kept run, which TENIR_ONBOARD_RUN names"
  refused_agent
}

case_agentfromnotkept() {
  setup agentfromnotkept kept
  layouts "${c}/samples"
  bake "${here}/standins/crane.sh" "${c}/bin/crane"
  mkdir -p "${c}/kept-run/bin"
  ARGS="${record_reset} --agent ${c}/samples --agent-from charter"
  said="NOT STARTED: TENIR_ONBOARD_RUN ${c}/kept-run: no run that kept the task on onboard-test is there"
  refused_agent TENIR_ONBOARD_RUN="${c}/kept-run"
  check "it makes no Tenir folder in it" [ ! -e "${c}/kept-run/home" ]
}

# With --agent, a run whose task is not kept runs no step of the agent part.
case_agentnokept() {
  setup agentnokept nokept
  layouts "${c}/samples"
  bake "${here}/standins/crane.sh" "${c}/bin/crane"
  ARGS="${record_reset} --agent ${c}/samples"
  run
  check "it ends with 1" status_is 1
  check "tenir onboard is typed as without --agent" says_line "${c}/tenir.log" "argv: onboard --yes --approve build,placement $(as_typed "${WHERE}")"
  check "no image is pushed" [ ! -e "${c}/crane.log" ]
  check "the summary lists the agent part, not run" summary_says "the agent part: the sample images in none"
  check "its steps did not run" summary_says_match "^ +1 images +NOT RUN "
  check "the result is the task's" summary_says "result: not kept: tenir onboard ended with 0, without the step kept done"
  check "it takes Tenir off the cluster" down_ran
}

kept_for_a_person() { compgen -G "${c}/work/*/logs/agent/01-images.failed.txt" >/dev/null; }

# With --agent and the task kept, the agent part runs before Tenir is taken
# off: here crane has no registry to push to, so its first step fails, the
# chain stops, and the last step still says what tenir status says.
case_agentkept() {
  setup agentkept kept
  layouts "${c}/samples"
  bake "${here}/standins/crane.sh" "${c}/bin/crane"
  ARGS="${record_reset} --agent ${c}/samples"
  run
  local run_dir="${c}/work/[0-9TZ]*"
  check "it ends with 1" status_is 1
  check "tenir onboard is typed as without --agent" says_line "${c}/tenir.log" "argv: onboard --yes --approve build,placement $(as_typed "${WHERE}")"
  check "it says the agent part starts, as gh's account in ops and in growth" says "${c}/out" "the agent part, from step 1: team growth, the sample images in registry.test/agents/team-growth, as alice in ops and in growth"
  check "the test pushes the first layout to the team's path with crane" says_match "${c}/crane.log" "^argv: push ${c}/samples/notes-1.0 registry.test/agents/team-growth/notes:1.0\$"
  check "crane runs with a Docker configuration of the run's own" says_match "${c}/crane.log" "^DOCKER_CONFIG=${run_dir}/agent/crane-docker\$"
  check "which has auths" says_line "${c}/crane.log" "config: auths"
  check "and names no credential store" says_line "${c}/crane.log" "config: no credential store"
  check "crane's PATH holds no credential helper" says_line "${c}/crane.log" "helpers: none"
  check "crane's PATH is a folder that holds crane alone" says_match "${c}/crane.log" "^PATH=${run_dir}/agent/crane-bin\$"
  check "the step fails, and says why" says "${c}/out" "FAIL agent step 1, images,"
  check "what a person would look at is kept" kept_for_a_person
  check "the chain stops" summary_says_match "^ +2 charter +NOT RUN .*steps 1 to 6 are a chain, and it stopped at images"
  check "a step that needs one that did not pass does not run" summary_says_match "^ +7 call +NOT RUN .*it needs served"
  check "the last step runs, and says the agent is not kept" summary_says_match "^ +12 end +FAIL "
  check "the result says the task was kept, and where the agent part failed" summary_says "result: kept, and the agent part failed at step 1, images: crane did not push notes-1.0 to registry.test/agents/team-growth/notes:1.0"
  check "the step's log keeps the command and its time" says_match "$(echo "${c}"/work/*/logs/agent/01-images.log)" "^  \\(ended with 1 after [0-9]+s\\)\$"
  check "the logs, the agent part's among them, pass the secret filter" says_match "${c}/checker.log" "^argv: --check-logs ${run_dir}/logs\$"
  check "then Tenir is taken off the cluster" down_ran
  check "the copy of the push credentials is gone" [ -z "$(find "${c}/work" -path '*/agent/crane-docker*' -print)" ]
}

# --agent-from goes on in a kept run's folder, and keeps the platform and
# the run's Tenir folder at its end without TENIR_ONBOARD_KEEP=1.
case_agentfromkeeps() {
  setup agentfromkeeps kept
  layouts "${c}/samples"
  bake "${here}/standins/crane.sh" "${c}/bin/crane"
  ARGS="${record_reset} --agent ${c}/samples"
  run TENIR_ONBOARD_KEEP=1
  local kept_run
  kept_run=$(echo "${c}"/work/[0-9]*)
  check "the first run keeps its Tenir folder" [ -d "${kept_run}/home" ]
  : >"${c}/gh/calls.log"
  : >"${c}/tenir.log"
  ARGS="--agent ${c}/samples --agent-from end"
  run TENIR_ONBOARD_RUN="${kept_run}"
  check "it ends with 1, its last step failing on the stand-ins" status_is 1
  check "it says it goes on from the step, on the platform kept" says "${c}/out" "then the agent part again from the step end, on the platform kept, in ${kept_run}"
  check "it resets nothing" no_writes
  check "it installs and onboards nothing" never_onboarded
  check "it runs the step asked alone" says_match "$(echo "${kept_run}"/logs-again-*/summary.txt)" "^ +11 worker +EARLIER "
  check "it takes nothing down" not_down
  check "it says the platform stays, and why" says "${c}/out" "what onboarding installed stays, as --agent-from keeps the platform it goes on on. To take it off:"
  check "and how to take it down" says "${c}/out" "onboard down --yes --kubeconfig ${c}/where/kubeconfig --context lab"
  check "the run's Tenir folder stays" [ -d "${kept_run}/home" ]
  check "its logs go to a folder of their own" [ -f "$(echo "${kept_run}"/logs-again-*/agent/12-end.log)" ]
}

# The resume's GET, timed in the pod, run as kubectl exec runs it: the
# script the part writes goes to sh with a stand-in curl, which answers
# from a list and moves a stand-in clock on, for each kind of answer Tenir's
# own resume check tells apart, in Agent Substrate's own words
# (crates/tenir-keeper/src/agent_trial/table.rs).
case_agentresume() {
  c=${work}/agentresume
  mkdir -p "${c}/bin"
  local resuming no_room
  resuming=$(sed -n 's/^ *const RESUMING: &str = "\(.*\)";$/\1/p' "${root}/crates/tenir-keeper/src/agent_trial/table.rs")
  no_room=$(sed -n 's/^ *const NO_ROOM: &str = "\(.*\)";$/\1/p' "${root}/crates/tenir-keeper/src/agent_trial/table.rs")
  # kubectl exec: the sh -c text, run here, with the pod's token at a file
  # of the case's.
  cat >"${c}/bin/kubectl" <<'EOF'
#!/bin/sh
while [ $# -gt 0 ] && [ "$1" != -c ] || [ "$2" = caller ]; do shift; done
shift
echo "a stand-in token" >"${CASE}/token"
script=$(printf '%s' "$1" | sed "s#/run/door/token#${CASE}/token#g")
PATH="${CASE}/curl:/usr/bin:/bin" exec sh -c "${script}"
EOF
  mkdir -p "${c}/curl"
  # curl: the next answer of the list, each line "status|seconds|retry-after|body|exit|error".
  cat >"${c}/curl/curl" <<'EOF'
#!/bin/sh
n=$(($(cat "${CASE}/count" 2>/dev/null || echo 0) + 1))
echo "${n}" >"${CASE}/count"
while [ $# -gt 0 ]; do
  case "$1" in -o) body=$2; shift ;; -D) head=$2; shift ;; esac
  shift
done
IFS='|' read -r status seconds after said rc error <<LINE
$(sed -n "${n}p" "${CASE}/answers")
LINE
awk -v s="${seconds:-0}" '{ printf "%.2f 0\n", $1 + s }' "${CASE}/uptime" >"${CASE}/uptime.new" && mv "${CASE}/uptime.new" "${CASE}/uptime"
if [ "${rc:-0}" != 0 ]; then
  echo "${error}" >&2
  printf 000
  exit "${rc}"
fi
{ printf 'HTTP/1.1 %s\r\n' "${status}"; [ -z "${after}" ] || printf 'Retry-After: %s\r\n' "${after}"; printf '\r\n'; } >"${head}"
printf '%s\n' "${said}" >"${body}"
printf '%s' "${status}"
EOF
  chmod +x "${c}/bin/kubectl" "${c}/curl/curl"
  # One run of door_resume for the answers $1..., its readings into the file
  # named by the last word's case.
  resume_case() {
    local name=$1
    shift
    printf '%s\n' "$@" >"${c}/answers"
    rm -f "${c}/count"
    echo "100.00 5" >"${c}/uptime"
    # shellcheck disable=SC2016 # the script is run by the shell under test
    CASE=${c} "${shell}" -c '
      set -u
      source "$1/suite/onboard/agent.sh"
      say() { :; }; took() { echo "$1s"; }
      c=$2 ad=$2 agent_log=$2/log agent_out=$2/out agent_callers=agent-callers agent_clock=$2/uptime
      kube=("$2/bin/kubectl")
      door_resume r-x /growth/notes/notes || echo "failed: ${agent_why}"
      echo "rc ${resume_rc}"; echo "status ${resume_status}"; echo "tries ${resume_tries}"
      echo "seconds ${resume_seconds}"; echo "before ${resume_before# }"; echo "error ${resume_error}"
      echo "body ${resume_body}"
      echo "measured $(resume_measured "${resume_rc}" "${resume_status}" "${resume_before}")"
    ' resume "${root}" "${c}" >"${c}/${name}" 2>&1
  }
  resume_case resuming "503|9||${resuming}|0|" '200|2.25||["kept across a suspend"]|0|'
  resume_case retry '503|0|1|growth'"'"'s session driver has not read this agent'"'"'s file: try again later|0|' '200|1||["kept"]|0|'
  resume_case noroom "503|5||${no_room}|0|" '200|1||["kept"]|0|'
  resume_case error '000|3|||7|curl: (7) Failed to connect to agents.tenir-door.svc port 443'
  local -a ten=()
  for _ in 1 2 3 4 5 6 7 8 9 10; do ten+=('503|1||upstream connect error|0|'); done
  resume_case ten "${ten[@]}"
  name=agentresume
  check "the product's words are found" [ -n "${resuming}" ] && [ -n "${no_room}" ]
  check "still resuming, then the agent: two requests" says_line "${c}/resuming" "tries 2"
  check "timed from the first request sent to the answer" says_line "${c}/resuming" "seconds 11.25"
  check "with what came before" says_line "${c}/resuming" "before still-resuming"
  check "and the agent's answer" says_line "${c}/resuming" 'body ["kept across a suspend"]'
  check "which is measured" says_line "${c}/resuming" "measured yes"
  check "a Retry-After is waited for, and said" says_line "${c}/retry" "before retry-after:1"
  check "and makes the time not measured" says_line "${c}/retry" "measured no"
  check "the router's no room is sent again at once, and said" says_line "${c}/noroom" "before no-room"
  check "and not measured" says_line "${c}/noroom" "measured no"
  check "a curl error is kept, in curl's words" says_line "${c}/error" "error curl: (7) Failed to connect to agents.tenir-door.svc port 443 "
  check "with its exit" says_line "${c}/error" "rc 7"
  check "and is not measured" says_line "${c}/error" "measured no"
  check "ten 503s end it, the last one the answer" says_line "${c}/ten" "tries 10"
  check "its status 503" says_line "${c}/ten" "status 503"
  check "nine said before it" says_line "${c}/ten" "before other-503 other-503 other-503 other-503 other-503 other-503 other-503 other-503 other-503"
  check "not measured" says_line "${c}/ten" "measured no"
}

# With no ready worker in the pool, step 11 fails and says so, and the run
# goes on: under the system's bash, whose 3.2 on macOS takes an empty
# array for an unset one.
case_agentnoworker() {
  c=${work}/agentnoworker
  mkdir -p "${c}"
  printf '#!/bin/sh\necho "worker-a 2026-12-18T10:00:00Z True"\necho "worker-b  False"\n' >"${c}/kubectl"
  chmod +x "${c}/kubectl"
  # shellcheck disable=SC2016 # the script is run by the shell under test
  /bin/bash -c '
    set -uo pipefail
    source "$1/suite/onboard/agent.sh"
    say() { :; }
    c=$2 ad=$2 agent_log=$2/log agent_out=$2/out rid=x team=growth
    kube=("$2/kubectl")
    door_call_patiently() { call_status=201 call_body=""; call_tries=1; }
    starts_of() { agent_starts=1 agent_host=x; }
    agent_worker
    echo "ended with $?"
    echo "why: ${agent_why}"
    echo "the run goes on"
  ' noworker "${root}" "${c}" >"${c}/out" 2>&1
  name=agentnoworker
  check "the step ends with 1" says_line "${c}/out" "ended with 1"
  check "and says why" says_line "${c}/out" "why: the pool has 0 ready worker pod(s), none: deleting the session's worker leaves it nowhere to resume, so the step needs two or more"
  check "and the run goes on" says_line "${c}/out" "the run goes on"
}

# A pull request in the person's name, made against a stand-in of GitHub that
# answers its creation as GitHub does, in one line whose body names an image
# by its digest, then a note and a card of the same shape: the step's logs
# keep them as they are, and the secret filter's rule for a password in a
# URL, taken from the filter's own rules, reads no line of them.
case_agentlogs() {
  c=${work}/agentlogs
  mkdir -p "${c}/bin" "${c}/logs"
  cat >"${c}/bin/gh" <<'EOF'
#!/bin/sh
image="registry.test/team-growth/notes:2.0@sha256:2222222222222222222222222222222222222222222222222222222222222222"
sha=3333333333333333333333333333333333333333
case "$*" in
"api repos/alice/record/pulls?state=all&head=alice:"*) echo '[]' ;;
"api repos/alice/record/git/ref/heads/main") echo '{"object": {"sha": "1111111111111111111111111111111111111111"}}' ;;
"api -X POST repos/alice/record/git/refs "*) ;;
"api repos/alice/record/contents/"*)
  echo '{"message": "Not Found"}'
  exit 1
  ;;
"api -X PUT repos/alice/record/contents/"*) ;;
"api -X POST repos/alice/record/pulls "*)
  case "$*" in
  *"--jq "*) echo "7 ${sha}" ;;
  *) echo "{\"url\":\"https://api.github.com/repos/alice/record/pulls/7\",\"html_url\":\"https://github.com/alice/record/pull/7\",\"number\":7,\"title\":\"growth/notes: its version 2.0\",\"body\":\"${image}\",\"head\":{\"ref\":\"b\",\"sha\":\"${sha}\"}}" ;;
  esac
  ;;
"api repos/alice/record/pulls/7") echo "{\"head\": {\"sha\": \"${sha}\"}}" ;;
"api repos/alice/record/commits/${sha}/check-runs?"*)
  echo '{"check_runs": [{"name": "tenir/verify", "app": {"id": 1}, "status": "completed", "conclusion": "success"}]}'
  ;;
"pr merge 7 --repo alice/record --merge --match-head-commit ${sha}") echo "Merged pull request #7" ;;
*)
  echo "stand-in gh: no $*" >&2
  exit 1
  ;;
esac
EOF
  chmod +x "${c}/bin/gh"
  printf 'image: registry.test/agents/team-growth/notes@sha256:2222\n' >"${c}/notes.new"
  printf 'notes · proposed\nServes: https://registry.test/agents/tenir/notes:stage-2222@sha256:2222222222222222222222222222222222222222222222222222222222222222\n' >"${c}/card-notes.md"
  # shellcheck disable=SC2016,SC2031 # the script is run by the shell under test, with the stand-in gh first
  env PATH="${c}/bin:${system}:$(dirname "$(command -v python3)")" "${shell}" -c '
    set -u
    source "$1/suite/onboard/agent.sh"
    say() { :; }
    took() { echo "$1s"; }
    field() { python3 -I -c "import json, sys
v = json.load(open(sys.argv[1]))
for k in sys.argv[2].split(\".\"):
    v = v[k]
print(v)" "$1" "$2" 2>/dev/null; }
    ad=$2 agent_logs=$2/logs agent_log=$2/logs/10-version.log agent_out=$2/out
    record=alice/record owner=alice branch=main verify_app=1 agent_every=1
    person_change onboard-test/x/notes-2.0 "growth/notes: its version 2.0" "growth gives notes a new image" \
      workloads/growth/notes/workload.yaml "$2/notes.new"
    echo "person_change ended with $? as #${agent_pr:-none}"
    note_log "pushed to https://registry.test/v2/agents/notes:stage-2222@sha256:2222222222222222222222222222222222222222222222222222222222222222"
    keep_card notes
  ' agentlogs "${root}" "${c}" >"${c}/out" 2>&1
  # The rule, as the filter holds it.
  python3 -I - "${root}/crates/tenir-secrets/src/additional_rules.toml" "${c}/logs" >"${c}/found" <<'EOF'
import os, re, sys
rules = open(sys.argv[1]).read()
block = rules[rules.index('id = "url-embedded-passwords"'):].split("\n[[rules]]")[0]
quote = "'" * 3
# The rule's pattern, then what its allowlist lets through.
pattern, allowed = [re.compile(p) for p in re.findall(r"^regex(?:es)? = \[?" + quote + "(.*?)" + quote, block, re.S | re.M)]
def found(line):
    return any(not allowed.search(m.group(0)) for m in pattern.finditer(line))
if not found("https://alice:hunter2@registry.test/notes@sha256:" + "2" * 64):
    print("a password in a URL is not found")
for name in sorted(os.listdir(sys.argv[2])):
    for n, line in enumerate(open(os.path.join(sys.argv[2], name)), 1):
        if found(line):
            print("%s:%d" % (name, n))
EOF
  name=agentlogs
  check "the pull request is made and merged against the stand-in" says_line "${c}/out" "person_change ended with 0 as #7"
  check "the step's log keeps what the test reads of GitHub's answer" says "${c}/logs/10-version.log" "  | 7 3333333333333333333333333333333333333333"
  check "and not GitHub's whole answer" silent "${c}/logs/10-version.log" '"html_url"'
  check "a note naming an image by its digest after a URL is kept" says "${c}/logs/10-version.log" "pushed to https://registry.test/v2/agents/notes:stage-2222@sha256:2222"
  check "and the card" says "${c}/logs/card-notes.md" "Serves: https://registry.test/agents/tenir/notes:stage-2222@sha256:2222"
  check "the filter's rule for a password in a URL reads no line of the logs" [ ! -s "${c}/found" ]
}

# Step 12 after the task's step did not pass: it says the agent's state, and
# of the task only that its step did not pass.
case_agentendtask() {
  c=${work}/agentendtask
  mkdir -p "${c}"
  # shellcheck disable=SC2016 # the script is run by the shell under test
  "${shell}" -c '
    set -u
    source "$1/suite/onboard/agent.sh"
    say() { :; }
    ad=$2 agent_log=$2/log agent_out=$2/tenir.out team=growth
    p_tenir() {
      shift
      echo "tenir $*" >>"${ad}/asked"
      case "$*" in
      *caller*) echo "growth/caller is kept: its scenarios passed" ;;
      *) echo "growth/notes is kept: accepted; placed on lab" ;;
      esac >"${agent_out}"
    }
    agent_result[8]=FAIL
    agent_end
    echo "failed: $? ${agent_why}"
    agent_result[8]=PASS
    agent_end
    echo "passed: $? ${agent_note[11]}"
  ' agentendtask "${root}" "${c}" >"${c}/out" 2>&1
  name=agentendtask
  check "with the task's step failed, it fails for that alone, in plain words" says_line "${c}/out" "failed: 1 the task's step, task, did not pass, so growth/caller is not there to be kept"
  check "and asks after the task only once its step passed" [ "$(grep -c caller "${c}/asked")" = 1 ]
  check "with the task's step passed, both are kept" says_line "${c}/out" "passed: 0 growth/notes and growth/caller are kept"
}

# The caller image built for another team than the run's: the run does not
# start.
case_agentteam() {
  setup agentteam kept
  layouts "${c}/samples"
  echo other/notes/whoami >"${c}/samples/caller-1.0/CALL_PATH"
  bake "${here}/standins/crane.sh" "${c}/bin/crane"
  ARGS="${record_reset} --agent ${c}/samples"
  said="NOT STARTED: --agent ${c}/samples: the caller image calls other/notes/whoami, not growth's notes: run the workflow sample-images with its input team set to growth"
  refused_agent
}

# The agent part's own pieces, run alone: the edits of the record's files
# in the forms Tenir writes them, and its readings of GitHub's and the
# cluster's answers.
case_agentparts() {
  c=${work}/agentparts
  mkdir -p "${c}"
  # The charter as tenir onboard writes it: tenir init's template with the
  # person as ops and as the team, the shares, and the registry from
  # preflight (crates/tenir/src/cmd/onboard/record.rs, charter_for; init.rs,
  # from_preflight).
  python3 -I - "${root}/crates/tenir/assets/init/charter.yaml" "${c}/charter.yaml" <<'EOF'
import re, sys
text = open(sys.argv[1]).read()
text = text.replace("__CLUSTER__", "lab").replace("__BOT__", "tenir-alice[bot]").replace("__OPS__", "alice")
people = text[text.index("people:\n"):text.index("mayRun:\n")]
text = text.replace(people, "people:\n  ops: [alice]\n  teams:\n    growth: [alice]\n")
shares = text[text.index("allocations:\n"):text.index("# What each team's workloads may reach")]
text = text.replace(shares, 'allocations:\n  growth: { cpu: "1", memory: 1Gi, atOnce: 1 }\n  draft: { cpu: 500m, memory: 512Mi, atOnce: 1, expiresAfter: 72h }\n')
example = "# The registry Tenir pushes wrapped images to, and the Secrets you make for it\n# in tenir-system, for example:\n# registry: { wraps: registry.example.com/acme/agents, pushSecret: tenir-registry-push }\n"
assert example in text
text = text.replace(example, "# The registry Tenir pushes wrapped images to, from preflight.\nregistry: { wraps: registry.test/agents, mirror: registry.test/agents, pushSecret: tenir-registry-push }\n")
open(sys.argv[2], "w").write(text)
EOF
  cat >"${c}/notes-flow.yaml" <<'EOF'
kind: Workload
version: v1alpha1
type: agent
team: growth
image: >-
  registry.test/agents/notes@sha256:1111111111111111111111111111111111111111111111111111111111111111
serve:
  per: session
  ready: /healthz
  callers: ["pod:agent-callers/caller-a"]
  suspendAfter: 45s
EOF
  cat >"${c}/notes-block.yaml" <<'EOF'
kind: Workload
version: v1alpha1
type: agent
team: growth
image: registry.test/agents/notes@sha256:1111111111111111111111111111111111111111111111111111111111111111
serve:
  per: session
  ready: /healthz
  callers:
  - pod:agent-callers/caller-a
  resumeWithin: 3s
keep:
  files:
  - /data
EOF
  printf '# Declared with tenir declare.\nkind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: registry.test/agents/team-growth/caller:1.0\n' >"${c}/caller.yaml"
  python3 -I - "${root}/crates/tenir/src/cmd/onboard/pulls.rs" "${c}" <<'EOF'
import json, os, re, sys
source, out = sys.argv[1], sys.argv[2]
# The report of a build that waits for ops, as the product's own test of
# tenir onboard's reading words it.
text = open(source).read()
block = re.search(r'const NEEDS_OPS: &str = "(.*?)";', text, re.S).group(1)
report = re.sub(r"\\n\\\n\s*", "\n", block).replace("\\n", "\n")
def run(conclusion, summary, app=1, status="completed"):
    return {"check_runs": [{"name": "tenir/verify", "app": {"id": app}, "status": status, "conclusion": conclusion,
                            "output": {"title": "t", "summary": "```\n%s\n```" % summary}}]}
json.dump(run("failure", report), open(os.path.join(out, "ops.json"), "w"))
json.dump(run("success", ""), open(os.path.join(out, "passed.json"), "w"))
json.dump(run("failure", "tenir verify: failed\nchanges:\n  refused  workload growth/notes: no\n"), open(os.path.join(out, "refused.json"), "w"))
json.dump(run(None, "", status="in_progress"), open(os.path.join(out, "pending.json"), "w"))
json.dump(run("success", "", app=9), open(os.path.join(out, "other-app.json"), "w"))
bot = "tenir-alice[bot]"
json.dump([{"user": {"login": "alice"}, "created_at": "2026-12-18T10:00:00Z", "body": "<!-- tenir:declaration drafted --> a forged card"},
           {"user": {"login": bot}, "created_at": "2026-12-18T09:00:00Z", "body": "<!-- tenir:declaration drafted --> an old card"},
           {"user": {"login": bot}, "created_at": "2026-12-18T10:00:00Z", "body": "<!-- tenir:declaration drafted -->\nnotes · proposed"}],
          open(os.path.join(out, "comments.json"), "w"))
json.dump([{"number": 4, "title": "Place growth/notes on lab", "user": {"login": bot}, "created_at": "2026-12-18T10:00:00Z", "merged_at": "2026-12-18T10:05:00Z"},
           {"number": 3, "title": "Place growth/notes on lab", "user": {"login": bot}, "created_at": "2026-12-17T10:00:00Z", "merged_at": "2026-12-17T10:05:00Z"},
           {"number": 5, "title": "Give new sessions of growth/notes its new version v1a2b3c4d on lab", "user": {"login": bot}, "created_at": "2026-12-18T11:00:00Z", "merged_at": "2026-12-18T11:01:00Z"},
           {"number": 6, "title": "Place growth/notes again on lab", "user": {"login": bot}, "created_at": "2026-12-18T12:00:00Z", "merged_at": None}],
          open(os.path.join(out, "closed.json"), "w"))
EOF
  # The texts the part reads, made from the product's own words: each is
  # taken from the source that writes it, so that the check fails when the
  # product's words move.
  python3 -I - "${root}" "${c}" <<'EOF'
import json, os, re, sys
root, out = sys.argv[1], sys.argv[2]
def source(path):
    return open(os.path.join(root, path)).read()
def found(path, pattern):
    m = re.search(pattern, source(path), re.S)
    assert m, "%s no longer holds %s" % (path, pattern)
    return m.group(1)
def write(name, text):
    open(os.path.join(out, name), "w").write(text)
seen = "2026-12-17T00:04:20.484012659Z"
# crates/tenir-keeper/src/served.rs: the door seen to serve an agent.
served = found("crates/tenir-keeper/src/served.rs", r'"(the door was seen to serve it at \{seen\}: [^"]*)"')
served = served.replace("{seen}", seen).replace("{version}", "7f3c2a1b").replace("{}", "60")
# crates/tenir/src/cmd/status.rs: the first line of tenir status <workload>,
# with an agent's reason as crates/tenir-keeper/src/state.rs words it.
line = found("crates/tenir/src/cmd/status.rs", r'"(\{\} is \{\}: \{\})",')
passed = found("crates/tenir-keeper/src/agent_proof.rs", r'pub const PASSED: &str = "([^"]*)";')
because = "accepted; placed on lab; %s; %s 745ae41c0f95: keep-a-note, 3 of 3 runs passed" % (served, passed)
write("status.txt", line.replace("{}", "growth/notes", 1).replace("{}", "kept", 1).replace("{}", because, 1) + "\n\nCard\n")
write("status-other.txt", "tenir: the keeper refused it (404 Not Found): growth/notes is not known\n")
# crates/tenir-sessions/src/driver.rs, saved_said, with Debug's names of
# SuspendFor.
said = found("crates/tenir-sessions/src/driver.rs", r'format!\("(saved session \{actor\} to storage, synchronously \(\{why:\?\}\))"')
events = [{"reason": "Saved", "message": said.replace("{actor}", "notes--ab12").replace("{why:?}", "Scenario"), "lastTimestamp": "2026-12-18T10:09:00Z"},
          {"reason": "Saved", "message": said.replace("{actor}", "notes--cd34").replace("{why:?}", "Idle"), "eventTime": "2026-12-18T10:05:00.123456Z",
           "series": {"lastObservedTime": "2026-12-18T10:07:00.000000Z"}}]
json.dump({"items": events}, open(os.path.join(out, "events.json"), "w"))
# crates/tenir/src/cmd/run.rs: what tenir run prints.
runs_as = found("crates/tenir/src/cmd/run.rs", r'"(\{\} runs as \{\}; see it with tenir runs \{\})\{\}",')
write("run.txt", runs_as.replace("{}", "growth/caller", 1).replace("{}", "caller-manual-x7k2p", 1).replace("{}", "growth/caller", 1) + "\n")
# Tenir's card with its drafted file, as the product's own test of the card
# writes one (crates/tenir-keeper/src/snapshots/tenir_keeper__draft__tests__the_card.snap),
# and the same card for a task that reaches nothing, whose drafted file
# says `reach: {}` (suite/src/scenarios/conflict_reach.rs reads that form).
snap = source("crates/tenir-keeper/src/snapshots/tenir_keeper__draft__tests__the_card.snap")
card = snap.split("---\n", 2)[2]
drafted = re.search(r"<!-- tenir:drafted-file workloads/growth/release-notes/workload.yaml -->\n```yaml\n(.*?)```\n", card, re.S).group(1)
assert drafted.startswith("# Drafted by Tenir from a trial run.") and "\nreach:\n  model: growth-openai\n" in drafted
reach = re.search(r"\nreach:\n(  .*\n)+", drafted).group(0)
empty = drafted.replace(reach, "\nreach: {}\n")
write("card.md", card)
write("card-empty.md", card.replace(drafted, empty))
write("caller-drafted-want.yaml", drafted)
write("caller-empty-want.yaml", empty)
# fixtures/agents/notes/main.go: /whoami, as Go's encoding/json writes a map.
write("whoami.json", json.dumps({"hostname": "notes--cd34", "id": "5f0e", "starts": 3, "uptime_seconds": 0.42}, separators=(",", ":"), sort_keys=True))
# crates/tenir-keeper/src/runs.rs, RunSummary, and run.rs, RunResult, as
# tenir runs --json prints them.
json.dump({"workload": "growth/caller", "runs": [
    {"job": "caller-manual-x7k2p", "started": "2026-12-18T10:00:00Z", "state": "succeeded",
     "result": {"workload": "growth/caller", "run": "x", "outcome": "exited", "exitCode": 0, "logTail": "status 200\n{\"id\":\"5f0e\"}"}},
    {"job": "caller-manual-old", "state": "running", "result": None}], "proof": None},
    open(os.path.join(out, "runs.json"), "w"), indent=2)
# The keeper's titles that wait for ops, made from their sources.
build = found("crates/tenir-keeper/src/build.rs", r'"(\{\}: \{steps\} steps of \{\} components)"')
summary = found("crates/tenir-keeper/src/build.rs", r'summary: format!\("(Build the platform on \{\})"')
verb = found("crates/tenir-keeper/src/changelog.rs", r'summary: format!\(\s*"(\{verb\} \{\} \{\})"')
setting = found("crates/tenir-keeper/src/changelog.rs", r'summary: format!\("(Change \{\}\'s settings)"')
step = found("crates/tenir-keeper/src/lib.rs", r'let title = format!\("(\{\}: the \{\} step)", entry.summary, first.id\)')
settings_on = found("crates/tenir-keeper/src/lib.rs", r'"(Change \{\}\'s settings on \{\})",\s*settings.component.name')
lifted = found("crates/tenir-keeper/src/lib.rs", r'"(\{\}: the pause lifted)"')
failed = found("crates/tenir-keeper/src/lib.rs", r'"(\{\}: the \{\} step failed its checks)", entry.summary, step.id')
pause = found("crates/tenir-keeper/src/plan.rs", r'pub const PAUSE_STEP: &str = "([^"]*)";')
pool = found("crates/tenir-keeper/src/plan.rs", r'"worker-pool" => "([^"]*)"')
place = found("crates/tenir-keeper/src/materialise.rs", r'format!\("(Place \{workload\} on \{cluster\})"\)')
again = found("crates/tenir-keeper/src/materialise.rs", r'format!\("(Place \{workload\} again on \{cluster\})"\)')
beside = found("crates/tenir-keeper/src/materialise.rs", r'format!\("(Place \{workload\}\'s new version beside it on \{cluster\})"\)')
def f(text, *values):
    for v in values:
        text = re.sub(r"\{[a-z.:?]*\}", v.replace("\\", "\\\\"), text, count=1)
    return text
yes = [f(build, f(summary, "lab"), "2", "1"),
       f(step, f(verb, "Install", "door", "0.9.0"), "door"),
       f(settings_on, pool, "lab"), f(settings_on, "agent-substrate", "lab"),
       f(step, f(setting, pool), pause), f(step, f(setting, pool), "pool"),
       f(place, "growth/notes", "lab"), f(again, "growth/notes", "lab"), f(beside, "growth/notes", "lab"),
       f(place, "growth/caller", "lab")]
no = [f(lifted, f(setting, pool)), f(failed, f(verb, "Install", "door", "0.9.0"), "door"),
      f(settings_on, "worker-pool", "lab"), f(settings_on, "ax", "lab"), f(build, f(summary, "lab-2"), "2", "1"),
      "A decision for ops: retry?", f(place, "other/notes", "lab")]
write("titles-yes.txt", "\n".join(yes) + "\n")
write("titles-no.txt", "\n".join(no) + "\n")
EOF
  # shellcheck disable=SC2016 # the script is run by the shell under test
  "${shell}" -c '
    source "$1/suite/onboard/agent.sh"
    c=$2 cluster=lab team=growth
    agent_py charter "${c}/charter.yaml" "${c}/charter.new" growth >"${c}/pull-secret"; echo "charter $?"
    agent_py charter "${c}/charter.new" "${c}/charter.again" growth >/dev/null; echo "again $?"
    cmp -s "${c}/charter.new" "${c}/charter.again" && echo "charter-same"
    agent_py people "${c}/charter.yaml" growth alice >/dev/null && echo "alice-in"
    agent_py people "${c}/charter.yaml" growth bob >/dev/null || echo "bob-out"
    agent_py callers "${c}/notes-flow.yaml" "${c}/flow.new" growth/caller; echo "flow $?"
    agent_py callers "${c}/notes-block.yaml" "${c}/block.new" growth/caller; echo "block $?"
    agent_py callers "${c}/block.new" "${c}/block.again" growth/caller
    cmp -s "${c}/block.new" "${c}/block.again" && echo "callers-same"
    agent_py image "${c}/notes-flow.yaml" "${c}/image.new" registry.test/agents/team-growth/notes@sha256:2222
    echo "image-of $(agent_py image-of "${c}/notes-flow.yaml")"
    echo "image-of-new $(agent_py image-of "${c}/image.new")"
    agent_py pass "${c}/notes-block.yaml" "${c}/pass.new" "3 of 3"
    agent_py pass "${c}/pass.new" "${c}/pass.again" "3 of 3"
    cmp -s "${c}/pass.new" "${c}/pass.again" && echo "pass-same"
    echo "suspend $(agent_py suspend-after "${c}/notes-flow.yaml") $(agent_py suspend-after "${c}/notes-block.yaml")"
    echo "within $(agent_py resume-within "${c}/notes-block.yaml") $(agent_py resume-within "${c}/notes-flow.yaml")"
    agent_py drafted "${c}/card.md" workloads/growth/release-notes/workload.yaml "${c}/caller-drafted.yaml"; echo "drafted $?"
    cmp -s "${c}/caller-drafted.yaml" "${c}/caller-drafted-want.yaml" && echo "drafted-same"
    agent_py drafted "${c}/card-empty.md" workloads/growth/release-notes/workload.yaml "${c}/caller-empty.yaml"
    cmp -s "${c}/caller-empty.yaml" "${c}/caller-empty-want.yaml" && echo "drafted-empty-same"
    agent_py drafted "${c}/card.md" workloads/growth/other/workload.yaml "${c}/none.yaml" >/dev/null || echo "drafted-none"
    agent_py task-reach "${c}/caller-drafted.yaml" "${c}/caller.new" growth/notes 5m; echo "reach $?"
    agent_py task-reach "${c}/caller-empty.yaml" "${c}/caller-empty.new" growth/notes 5m; echo "reach-empty $?"
    agent_py task-reach "${c}/caller.yaml" "${c}/caller-min.new" growth/notes 5m; echo "reach-min $?"
    for v in ops passed refused pending other-app; do echo "verdict-$v $(agent_py verdict "${c}/$v.json" 1)"; done
    echo "card $(agent_py card "${c}/comments.json" "tenir-alice[bot]" "$(agent_py epoch 2026-12-18T09:30:00Z)" | tail -n 1)"
    echo "merged $(agent_py merged "${c}/closed.json" "tenir-alice[bot]" "$(agent_py epoch 2026-12-18T00:00:00Z)" "Place growth/notes on lab" | cut -f1)"
    echo "switch $(agent_py merged "${c}/closed.json" "tenir-alice[bot]" 0 "Give new sessions of growth/notes its new version v[0-9a-f]+ on lab" | cut -f1)"
    echo "again $(agent_py merged "${c}/closed.json" "tenir-alice[bot]" 0 "Place growth/notes again on lab" | cut -f1)"
    echo "idle $(agent_py saved-idle "${c}/events.json") $(agent_py epoch 2026-12-18T10:07:00Z)"
    echo "seen $(agent_py door-seen "${c}/status.txt") $(agent_py epoch 2026-12-17T00:04:20Z)"
    echo "epoch-bad $(agent_py epoch 2026-12-17T00)"
    status_split growth/notes "${c}/status.txt"; echo "state ${agent_state}"; echo "because ${agent_because}"
    status_split growth/notes "${c}/status-other.txt"; echo "state-other [${agent_state}]"
    echo "job $(job_of growth/caller "${c}/run.txt")"
    echo "whoami $(agent_py whoami "${c}/whoami.json" | tr "\t" " ")"
    agent_py run-of "${c}/runs.json" caller-manual-x7k2p >"${c}/run-of.txt"; echo "run-of $?"
    agent_py run-of "${c}/runs.json" caller-manual-old >"${c}/run-old.txt"; echo "run-old $?"
    agent_py run-of "${c}/runs.json" nowhere >/dev/null || echo "run-none"
    while IFS= read -r t; do if approvable "$t"; then echo "approve: $t"; else echo "leave: $t"; fi; done <"${c}/titles-yes.txt"
    while IFS= read -r t; do if approvable "$t"; then echo "approve: $t"; else echo "leave: $t"; fi; done <"${c}/titles-no.txt"
    echo "steps $(agent_step_number images) $(agent_step_number end) $(agent_step_number nowhere || echo none)"
  ' agentparts "${root}" "${c}" >"${c}/out" 2>&1
  check "the charter's edit goes through, and names the pull Secret" says_line "${c}/out" "charter 0"
  check "it adds agents to mayRun, after the task" says "${c}/charter.new" "  - { type: task, sandbox: gvisor }
  - { type: agent, sandbox: gvisor }"
  check "it adds the registry's pullSecret" says_line "${c}/charter.new" "registry: { wraps: registry.test/agents, mirror: registry.test/agents, pushSecret: tenir-registry-push, pullSecret: tenir-registry-pull }"
  check "it names the pull Secret it added" says_line "${c}/pull-secret" "tenir-registry-pull"
  check "it adds the team's callers" says "${c}/charter.new" "callers:
  growth:
    namespaces: [agent-callers]"
  check "it changes nothing the second time" says_line "${c}/out" "charter-same"
  check "it reads alice in ops and in growth" says_line "${c}/out" "alice-in"
  check "and bob in neither" says_line "${c}/out" "bob-out"
  check "a caller goes into a flow list" says_line "${c}/flow.new" '  callers: ["pod:agent-callers/caller-a", "growth/caller"]'
  check "and into a block list" says "${c}/block.new" "  - pod:agent-callers/caller-a
  - growth/caller
  resumeWithin: 3s"
  check "once" says_line "${c}/out" "callers-same"
  check "a folded image is read whole" says_line "${c}/out" "image-of registry.test/agents/notes@sha256:1111111111111111111111111111111111111111111111111111111111111111"
  check "and replaced on one line" says_line "${c}/out" "image-of-new registry.test/agents/team-growth/notes@sha256:2222"
  check "the rest of the file stays" says "${c}/image.new" "type: agent
team: growth
image: registry.test/agents/team-growth/notes@sha256:2222
serve:"
  check "the pass rule is added once" says_line "${c}/out" "pass-same"
  check "it is added at the end" says_line "${c}/pass.new" "pass: 3 of 3"
  check "suspendAfter is read, and 10m without it" says_line "${c}/out" "suspend 45 600"
  check "resumeWithin is read, and 8s without it" says_line "${c}/out" "within 3 8"
  check "the drafted file is read from Tenir's card, after its last mark, as tenir accept reads it" says_line "${c}/out" "drafted-same"
  check "a file the card does not draft is not found" says_line "${c}/out" "drafted-none"
  check "a card that reaches nothing is read too" says_line "${c}/out" "drafted-empty-same"
  check "the drafted task names the agent it reaches, beside what it reached" says "${c}/caller.new" "reach:
  agents: [growth/notes]
  model: growth-openai
  hosts:"
  check "and keeps its own run's limit" silent "${c}/caller.new" "finishWithin: 5m"
  check "and the rest of its file" says "${c}/caller.new" "# Drafted by Tenir from a trial run. Change what you know better; what you write stays.
kind: Workload"
  check "a drafted task that reaches nothing names the agent in place of its empty reach" says "${c}/caller-empty.new" "  finishWithin: 7m
reach:
  agents: [growth/notes]
allocation:"
  check "and no empty reach is left" silent "${c}/caller-empty.new" "reach: {}"
  check "a file without a run gets one" says "${c}/caller-min.new" "run:
  finishWithin: 5m"
  check "the gate waiting for ops is read as tenir onboard reads it" says_line "${c}/out" "verdict-ops ops component lab/ax installed at 28c414720e32 [platform-install, undo revert]; component lab/ax at step server of its install [platform-install, undo revert]"
  check "a pass is read" says_line "${c}/out" "verdict-passed passed"
  check "a refusal is a failure" says_match "${c}/out" "^verdict-refused failed "
  check "a run under way is pending" says_line "${c}/out" "verdict-pending pending"
  check "another app's check is not the gate's" says_line "${c}/out" "verdict-other-app pending"
  check "the card is Tenir's latest, not a person's or an older one" says_line "${c}/out" "card notes · proposed"
  check "a merged pull request opened before the part started is not this run's" says_line "${c}/out" "merged 4"
  check "a version's switch is found by its title" says_line "${c}/out" "switch 5"
  check "a pull request not merged is not found" says_line "${c}/out" "again "
  check "an idle suspend's time is read from the driver's own words, and its series" says_match "${c}/out" "^idle ([0-9]+) \\1\$"
  check "the time the door was seen to serve is read whole, from the keeper's own words" says_match "${c}/out" "^seen ([1-9][0-9]+) \\1\$"
  check "a time that does not read is 0, not a failure" says_line "${c}/out" "epoch-bad 0"
  check "tenir status's first line gives the state" says_line "${c}/out" "state kept"
  check "and the reason, whole" says_match "${c}/out" "^because accepted; placed on lab; the door was seen to serve it at 2026-12-17T00:04:20.484012659Z: every door pod .*; its scenarios passed at 745ae41c0f95: "
  check "an answer that is not a status gives no state" says_line "${c}/out" "state-other []"
  check "tenir run's Job is read" says_line "${c}/out" "job caller-manual-x7k2p"
  check "/whoami's starts and host name are read" says_line "${c}/out" "whoami 3 notes--cd34"
  check "a run's state, exit code and lines are read" says_line "${c}/run-of.txt" "succeeded	0"
  check "with the lines it printed" says_line "${c}/run-of.txt" "status 200"
  check "a line of JSON among them" says_line "${c}/run-of.txt" '{"id":"5f0e"}'
  check "a run with no result has no exit code" says_line "${c}/run-old.txt" "running	"
  check "a run not listed is not found" says_line "${c}/out" "run-none"
  while IFS= read -r t; do
    check "ops approve \"${t}\"" says_line "${c}/out" "approve: ${t}"
  done <"${c}/titles-yes.txt"
  while IFS= read -r t; do
    check "the run stops at \"${t}\"" says_line "${c}/out" "leave: ${t}"
  done <"${c}/titles-no.txt"
  check "the steps are numbered" says_line "${c}/out" "steps 1 12 none"
}

cases=("$@")
if ((${#cases[@]} == 0)); then
  cases=(kept renewed moved pastgate leftopen lifted failed waits nokept nopull tampered secret slow keep downfails
    nomove norestore stopped liftlost noonboard liftrefused url urlwrongpin pinned wrongpin usage noreset wrongreset noseed
    notseed nogate version twoclusters signedout notadmin diverged nodocker nodockerstandins images noimages locked seed seedthere until untilnot standins
    standinskept standinsfail standinsandwhere nowhere noregistry halfbucket nobucket nosecret provider halfprovider readauth nokubeconfig credstore
    incluster inclusterread inclusterandcontext nodes nodestoken nodesplain nodesnone nodeshalf
    agentnovalue agentnodir agentnolayout agentempty agentuntil agentseed agentstandins agentnocrane agentfromalone
    agentfromunknown agentfromnorun agentfromnotkept agentfromkeeps agentnokept agentkept agentparts agentresume agentnoworker agentlogs agentendtask agentteam)
fi
echo "suite/onboard.sh with ${shell}: $("${shell}" --version | head -n 1)"
for name in "${cases[@]}"; do
  case_failed=0
  ARGS=${record_reset}
  BACKGROUND=""
  "case_${name}"
  if ((case_failed)); then
    failed=1
    sed 's/^/  | /' "${c}/out"
  fi
done
if ((failed)); then
  echo "== Some checks failed."
  exit 1
fi
echo "== Every check passed."
