#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Runs suite/onboard.sh against stand-ins of tenir, gh, Docker and the
# suite's secret filter, which standins/ holds, in one case after another.
# Each case has a folder of its own: the stand-ins on its PATH, a seed, the
# record as the stand-in gh holds it, and a release of the stand-in tenir,
# which the test's install line installs from 127.0.0.1. Each check reports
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
    printf 'standin=%q\nversion=%q\n' "${c}" "${version}"
    for setting in "$@"; do printf '%s\n' "${setting}"; done
    tail -n +2 "${from}"
  } >"${to}"
  chmod +x "${to}"
}

# What the seed holds, file by file, to tell later whether it changed.
fingerprint() {
  (cd "$1" && find . -type f ! -path './.lock*' | sort | while IFS= read -r f; do sums "${f}"; done)
}

# A case's folder, for the case $1, where the stand-in tenir does $2: the
# stand-ins, a seed as `tenir onboard --until gate` and `down` leave one,
# made in $3 [the seed's own folder], the record on the stand-in gh, and the
# release.
setup() {
  c=${work}/$1
  local made=${3:-${work}/$1/seed/home} keys s file
  mkdir -p "${c}/bin" "${c}/gh/pulls" "${c}/release" "${c}/home"
  for s in gh docker tenir-suite; do bake "${here}/standins/${s}.sh" "${c}/bin/${s}"; done
  bake "${here}/standins/tenir.sh" "${c}/tenir" "behaviour=$2"
  tar -C "${c}" -czf "${c}/release/tenir-${version}-$(platform).tar.gz" tenir
  (cd "${c}/release" && sums "tenir-${version}-$(platform).tar.gz" >SHA256SUMS)

  keys=${c}/seed/home/onboard/onboard-test
  mkdir -p "${keys}/runner"
  chmod 700 "${c}/seed" "${c}/seed/home" "${c}/seed/home/onboard" "${keys}"
  for file in verify.pem tenir.pem tenir.client-secret tenir.webhook-secret runner/.credentials; do
    echo "a stand-in, not a key" >"${keys}/${file}"
    chmod 600 "${keys}/${file}"
  done
  printf '{"login": "alice", "token": "stand-in"}\n' >"${c}/seed/home/login.json"
  chmod 600 "${c}/seed/home/login.json"
  made=${made}/onboard/onboard-test
  cat >"${c}/seed/home/onboard/onboard-test.json" <<EOF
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
  "record": {"repository": "alice/onboard-test", "defaultBranch": "main", "commit": "${base}", "runnerLabel": "tenir-onboard-test"},
  "gate": {"ruleset": 7},
  "agreed": {"github": "2026-11-01T00:00:00Z"}
}
EOF
  chmod 600 "${c}/seed/home/onboard/onboard-test.json"
  printf 'made=2026-11-01T00:00:00Z\nhome=%s\nrecord=alice/onboard-test\ncluster=onboard-test\nbase=%s\nversion=%s\n' \
    "${3:-${c}/seed/home}" "${base}" "${version}" >"${c}/seed/seed.txt"

  echo alice/onboard-test >"${c}/gh/repository"
  echo 7 >"${c}/gh/ruleset"
  echo active >"${c}/gh/enforcement"
  echo "${later}" >"${c}/gh/main"
  echo ahead >"${c}/gh/compare"
  echo '{"full_name": "alice/onboard-test", "default_branch": "main", "permissions": {"admin": true}}' >"${c}/gh/repo.json"
  # An earlier run's first pull request, which this run must not count.
  echo '{"number": 1, "title": "Build the platform on onboard-test", "user": {"login": "tenir-alice[bot]", "type": "Bot"}, "created_at": "2026-01-01T00:00:00Z", "state": "closed"}' \
    >"${c}/gh/pulls/1.json"
  fingerprint "${c}/seed" >"${c}/seed.before"
}

# Runs suite/onboard.sh in the case's folder, with the variables $@ added;
# ARG, when set, is its argument.
run() {
  env -i HOME="${c}/home" PATH="${c}/bin:${system}" TMPDIR="${TMPDIR:-/tmp}" \
    TENIR_ONBOARD_SEED="${c}/seed" TENIR_ONBOARD_WORK="${c}/work" TENIR_ONBOARD_RELEASE_DIR="${c}/release" \
    TENIR_SUITE_BIN="${c}/bin/tenir-suite" TENIR_IMAGE_REPOSITORY=registry.test/tenir TENIR_GITHUB_TOKEN=leaked \
    "$@" "${shell}" "${root}/suite/onboard.sh" ${ARG:+"${ARG}"} >"${c}/out" 2>&1
  echo $? >"${c}/status"
}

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
seed_unchanged() { fingerprint "${c}/seed" | cmp -s - "${c}/seed.before"; }
unlocked() { [[ ! -e "${c}/seed/.lock" ]]; }
copy_gone() { ! compgen -G "${c}/work/*/home" >/dev/null; }
copy_kept() { compgen -G "${c}/work/*/home" >/dev/null; }
summary() { cat "${c}"/work/*/logs/summary.txt 2>/dev/null; }
summary_says() { summary | grep -qF -- "$1"; }
never_onboarded() { silent "${c}/tenir.log" "argv: onboard --yes"; }
down_ran() { says_line "${c}/tenir.log" "argv: onboard down --yes"; }
not_down() { silent "${c}/tenir.log" "argv: onboard down"; }
# The tools of the list that the system's own folders hold, as the summary
# names them.
others() {
  local tool dir found=""
  for tool in kind kubectl crane jq go cargo; do
    for dir in /usr/bin /bin /usr/sbin /sbin; do
      if [[ -x "${dir}/${tool}" ]]; then
        found="${found} ${tool}"
        break
      fi
    done
  done
  echo "the fresh PATH holds, besides docker and gh:${found:- none of kind, kubectl, crane, jq, go and cargo}"
}

case_kept() {
  setup kept kept
  run
  local run_dir="${c}/work/[0-9TZ]*"
  check "it ends with 0" status_is 0
  check "the install line installs the release" says "${c}/out" "PASS the install line installed tenir ${version}"
  check "tenir onboard is typed as the person types it" says_line "${c}/tenir.log" "argv: onboard --yes --approve build,placement"
  check "it runs in Tenir's folder of the run" says_match "${c}/tenir.log" "^TENIR_HOME=${run_dir}/home\$"
  check "it runs with the fresh PATH" says_match "${c}/tenir.log" "^PATH=${run_dir}/bin:${run_dir}/tools:${system}\$"
  check "it runs with a kubeconfig of the run's" says_match "${c}/tenir.log" "^KUBECONFIG=${run_dir}/kubeconfig\$"
  check "it is given TENIR_IMAGE_REPOSITORY" says_line "${c}/tenir.log" "TENIR_IMAGE_REPOSITORY=registry.test/tenir"
  check "it is given nothing else of this environment" says_line "${c}/tenir.log" "TENIR_GITHUB_TOKEN="
  check "it has no terminal to ask at" says_line "${c}/tenir.log" "stdin: not a terminal"
  check "the files its state names are the run's copies" says_line "${c}/tenir.log" "keys: in TENIR_HOME"
  check "the seed's runner folder is not copied" says_line "${c}/tenir.log" "runner folder: absent"
  check "the record's ruleset is on while tenir onboard runs" says_line "${c}/tenir.log" "ruleset: active"
  check "the record's main is put back at the base, the ruleset lifted meanwhile" reset_only
  check "the record ends at the base, its ruleset active" at_base
  check "Tenir's first pull request is the run's, not an earlier run's" summary_says "Tenir's first pull request: #7 \"Build the platform on onboard-test: 9 steps of 4 components\","
  check "two commands are typed" summary_says "commands typed: 2"
  check "the line is counted as typed" summary_says "| TENIR_DOWNLOAD_URL=http://127.0.0.1:"
  check "tenir onboard is counted as typed" summary_says "  tenir onboard --yes --approve build,placement"
  check "kept is timed" summary_says_match "^kept: [0-9]+s after the start\$"
  check "the summary names the tools of this machine that the fresh PATH holds" summary_says "$(others)"
  check "the result is kept" summary_says "result: kept"
  check "tenir onboard down takes the cluster down" down_ran
  check "the logs pass the secret filter" says_match "${c}/checker.log" "^argv: --check-logs ${run_dir}/logs\$"
  check "the run's copy of the seed goes" copy_gone
  check "the seed is as it was" seed_unchanged
  check "the lock is released" unlocked
}
summary_says_match() { summary | grep -qE -- "$1"; }

case_renewed() {
  setup renewed renewed
  run
  check "it ends with 0" status_is 0
  check "the seed keeps the renewed sign-in" says_line "${c}/seed/home/login.json" '{"login": "alice", "token": "renewed"}'
  check "it says so" says "${c}/out" "the run renewed your sign-in: the seed keeps the new one"
  check "the renewed sign-in is yours alone" [ "$(mode "${c}/seed/home/login.json")" = 600 ]
}

case_moved() {
  setup moved kept /nowhere/made-elsewhere/home
  run
  check "it ends with 0" status_is 0
  check "the paths of a seed made elsewhere are moved to the run's copy" says_line "${c}/tenir.log" "keys: in TENIR_HOME"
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

case_failed() {
  setup failed failed
  run
  check "it ends with 1" status_is 1
  check "it says how tenir onboard ended" says "${c}/out" "FAIL tenir onboard ended with 1: tenir: the step build failed"
  check "the result says why" summary_says "result: not kept: tenir onboard ended with 1"
  check "it still takes the cluster down" down_ran
  check "the record ends at the base, its ruleset active" at_base
  check "the run's copy of the seed goes" copy_gone
}

case_waits() {
  setup waits waits
  run
  check "it ends with 1" status_is 1
  check "it says that tenir onboard waits on a person" says "${c}/out" "FAIL tenir onboard ended with 2: it waits on a person"
  check "it still takes the cluster down" down_ran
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
  check "it still takes the cluster down" down_ran
}

case_keep() {
  setup keep kept
  run TENIR_ONBOARD_KEEP=1
  check "it ends with 0" status_is 0
  check "the cluster stays" not_down
  check "it says how to take it down" says_match "${c}/out" "TENIR_HOME=${c}/work/[0-9TZ]*/home KUBECONFIG=.* onboard down --yes"
  check "the run's copy of the seed stays, for that" copy_kept
}

case_downfails() {
  setup downfails downfails
  run
  check "it ends with 1" status_is 1
  check "it says the cluster is not taken down" says "${c}/out" "FAIL tenir onboard down did not take the cluster down"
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
  check "tenir onboard never runs" never_onboarded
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

case_url() {
  setup url kept
  mkdir -p "${c}/served/v${version}"
  cp "${c}/release/"* "${root}/scripts/install.sh" "${c}/served/v${version}/"
  cp "${root}/scripts/install.sh" "${c}/served/install.sh"
  echo "${version}" >"${c}/served/latest"
  python3 -u -m http.server 0 --bind 127.0.0.1 --directory "${c}/served" >"${c}/server.log" 2>&1 &
  server=$!
  local port="" _
  for _ in $(seq 1 50); do
    port=$(sed -n 's/.* port \([0-9][0-9]*\) .*/\1/p' "${c}/server.log" | head -n 1)
    [[ -z ${port} ]] || break
    sleep 0.2
  done
  run TENIR_ONBOARD_RELEASE_DIR= TENIR_DOWNLOAD_URL="http://127.0.0.1:${port}/"
  kill "${server}" 2>/dev/null
  wait "${server}" 2>/dev/null
  server=""
  check "it ends with 0" status_is 0
  check "the line downloads from TENIR_DOWNLOAD_URL" summary_says "curl -fsSL http://127.0.0.1:${port}/install.sh | TENIR_DOWNLOAD_URL=http://127.0.0.1:${port} bash"
}

case_urlwrongpin() {
  setup urlwrongpin kept
  mkdir -p "${c}/served"
  python3 -u -m http.server 0 --bind 127.0.0.1 --directory "${c}/served" >"${c}/server.log" 2>&1 &
  server=$!
  local port="" _
  for _ in $(seq 1 50); do
    port=$(sed -n 's/.* port \([0-9][0-9]*\) .*/\1/p' "${c}/server.log" | head -n 1)
    [[ -z ${port} ]] || break
    sleep 0.2
  done
  run TENIR_ONBOARD_RELEASE_DIR= TENIR_DOWNLOAD_URL="http://127.0.0.1:${port}" TENIR_ONBOARD_VERSION=9.9.8
  kill "${server}" 2>/dev/null
  wait "${server}" 2>/dev/null
  server=""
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

case_noseed() {
  setup noseed kept
  rm "${c}/seed/seed.txt"
  run
  check "it ends with 2" status_is 2
  check "it names the way to make a seed" says "${c}/out" "NOT STARTED: no seed in ${c}/seed: make one with suite/onboard.sh seed"
  check "it changes nothing on the record" no_writes
  check "tenir onboard never runs" never_onboarded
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
  check "it ends with 2" status_is 2
  check "it says Docker does not answer" says "${c}/out" "NOT STARTED: Docker does not answer: Cannot connect to the Docker daemon"
}

case_locked() {
  setup locked kept
  mkdir "${c}/seed/.lock"
  run
  check "it ends with 2" status_is 2
  check "it says another run uses the seed" says "${c}/out" "NOT STARTED: another run uses the seed"
  check "it leaves the other run's lock" [ -d "${c}/seed/.lock" ]
  check "it changes nothing on the record" no_writes
}

case_seed() {
  setup seed kept
  ARG=seed run TENIR_ONBOARD_SEED="${c}/made" TENIR_ONBOARD_RECORD=alice/onboard-test
  check "it ends with 0" status_is 0
  check "tenir onboard runs until the gate, for the record and cluster asked" says_line "${c}/tenir.log" "argv: onboard --cluster onboard-test --owner alice --repository onboard-test --until gate"
  check "then takes the cluster down" down_ran
  check "seed.txt names the record" says_line "${c}/made/seed.txt" "record=alice/onboard-test"
  check "seed.txt names the cluster" says_line "${c}/made/seed.txt" "cluster=onboard-test"
  check "seed.txt names the record's main as the base" says_line "${c}/made/seed.txt" "base=${later}"
  check "seed.txt names where the seed was made" says_line "${c}/made/seed.txt" "home=${c}/made/home"
  check "the seed is yours alone" [ "$(mode "${c}/made")" = 700 ]
  check "it changes nothing on the record" no_writes
}

case_seedthere() {
  setup seedthere kept
  ARG=seed run TENIR_ONBOARD_RECORD=alice/onboard-test
  check "it ends with 2" status_is 2
  check "it keeps the seed that is there" says "${c}/out" "NOT STARTED: ${c}/seed holds a seed already"
  check "tenir onboard never runs" silent "${c}/tenir.log" "argv: onboard"
}

cases=("$@")
if ((${#cases[@]} == 0)); then
  cases=(kept renewed moved leftopen failed waits nokept nopull tampered secret slow keep downfails nomove norestore
    noonboard liftrefused url urlwrongpin pinned wrongpin noseed signedout notadmin diverged nodocker locked
    seed seedthere)
fi
echo "suite/onboard.sh with ${shell}: $("${shell}" --version | head -n 1)"
for name in "${cases[@]}"; do
  case_failed=0
  ARG=""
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
