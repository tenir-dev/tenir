#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# The onboarding a new person makes, with nobody at the keyboard. On this
# machine, made fresh for the run, the install line installs a release, then
# `tenir onboard --yes --approve build,placement` runs until Tenir keeps the
# sample task. The two GitHub apps and the record repository are made
# beforehand, in a seed. The run records how long Tenir took to open its
# first pull request and to keep the task, and the commands the person typed.
# It exits with 0 once the task is kept, 1 when it is not, and 2 when it
# could not start, before it changed anything.
#
#   suite/onboard.sh         one run, from the seed to "kept"
#   suite/onboard.sh seed    makes the seed, once, with you at the keyboard
#                            for what tenir onboard asks and GitHub's pages
#
# The seed is Tenir's folder as `tenir onboard --until gate` and then
# `tenir onboard down --yes` leave it: the choices, the two apps and their
# keys, your sign-in, and the record repository with its gate, but no
# cluster. Its seed.txt names the record and the record's main at that
# moment, the base. A run starts from a copy of the seed and changes the seed
# in one way: when the run renews your sign-in, the seed keeps the new one,
# since GitHub takes each renewal once.
#
# A run deletes nothing. It puts the record's main back at the base, as the
# gate's proof does with its cases: the ruleset tenir-gate is lifted, main
# is moved, and the ruleset is on again. Pull requests and branches of
# earlier runs stay as they are: the keeper never opens again a pull request
# that a person closed, so the script closes none.
#
# The fresh machine is an install folder, Tenir's folder (TENIR_HOME) and a
# kubeconfig of the run's own, and a PATH with docker, gh and the system's
# own folders alone, so that tenir onboard finds none of this machine's kind,
# kubectl, crane, jq or Go. Each command the person types runs with a clean
# environment, which keeps of this one only the home, the terminal, Docker's
# and gh's settings, and TENIR_IMAGE_REPOSITORY. Docker and gh are signed in
# as they are here.
#
# It needs Docker, gh signed in as an administrator of the record, curl,
# python3, and cargo unless TENIR_SUITE_BIN is set. In the environment, all
# optional:
#   TENIR_ONBOARD_SEED         the seed's folder [~/.config/tenir-onboard-test]
#   TENIR_ONBOARD_VERSION      the release to install [the newest]
#   TENIR_DOWNLOAD_URL         where the line downloads from [https://dl.tenir.dev]
#   TENIR_ONBOARD_RELEASE_DIR  a release's archives and its SHA256SUMS, as
#                              `gh release download` leaves them, which the
#                              line then downloads from 127.0.0.1
#   TENIR_IMAGE_REPOSITORY     the repository of Tenir's image, for tenir onboard
#   TENIR_ONBOARD_WORK         where each run's folder goes
#                              [~/.cache/tenir-onboard-test]; on a Mac it must be
#                              under your home, which Docker's VM can mount for
#                              the gate's runner
#   TENIR_ONBOARD_LOGS         the run's logs [logs/ in the run's folder]
#   TENIR_ONBOARD_LIMIT        seconds before a run that is not kept stops [10800]
#   TENIR_ONBOARD_KEEP=1       keep the cluster after the run
#   TENIR_SUITE_BIN            the suite's binary, whose --check-logs passes the
#                              logs through the secret filter [built by cargo]
# and for `seed` alone:
#   TENIR_ONBOARD_RECORD       the record repository to make, as owner/name
#   TENIR_ONBOARD_CLUSTER      the kind cluster's name [onboard-test]
set -uo pipefail
suite=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
root=$(cd "${suite}/.." && pwd)
case "$*" in
"") mode=run ;;
seed) mode=seed ;;
*)
  echo "usage: suite/onboard.sh [seed]" >&2
  exit 2
  ;;
esac
seed=${TENIR_ONBOARD_SEED:-${HOME}/.config/tenir-onboard-test}
seed=${seed%/}
work=${TENIR_ONBOARD_WORK:-${HOME}/.cache/tenir-onboard-test}
limit=${TENIR_ONBOARD_LIMIT:-10800}
keep=${TENIR_ONBOARD_KEEP:-}
[[ ${limit} =~ ^[1-9][0-9]*$ ]] || {
  echo "TENIR_ONBOARD_LIMIT is a number of seconds, not ${limit}" >&2
  exit 2
}
run=${work%/}/$(date -u +%Y%m%dT%H%M%SZ)
if [[ ${mode} == seed ]]; then
  logs=${seed}/logs
else
  logs=${TENIR_ONBOARD_LOGS:-${run}/logs}
fi
mkdir -p "${run}" "${logs}" || exit 2
status=0
first_failure=""
typed=0
server=""
lifted=""
locked=""

say() { printf '[%s] %s\n' "$(date -u +%H:%M:%SZ)" "$*"; }
pass() { say "PASS $*"; }
fail() {
  say "FAIL $*"
  status=1
  [[ -n ${first_failure} ]] || first_failure=$*
}
# Before anything has changed: the run could not start.
stop() {
  say "NOT STARTED: $*"
  exit 2
}

# A number of seconds, as 1h21m40s, 14m02s or 6s.
took() {
  local s=$1
  if ((s >= 3600)); then
    printf '%dh%02dm%02ds' $((s / 3600)) $((s % 3600 / 60)) $((s % 60))
  elif ((s >= 60)); then
    printf '%dm%02ds' $((s / 60)) $((s % 60))
  else
    printf '%ds' "${s}"
  fi
}

# The value at a dotted path in a JSON file: a string as it is, anything else
# as JSON, and nothing when the path or the file is not there.
field() {
  python3 -I - "$1" "$2" <<'EOF'
import json, sys
try:
    value = json.load(open(sys.argv[1]))
except (OSError, ValueError):
    sys.exit(0)
for key in sys.argv[2].split("."):
    if isinstance(value, dict) and key in value:
        value = value[key]
    else:
        sys.exit(0)
print(value if isinstance(value, str) else json.dumps(value))
EOF
}

# Seconds since the epoch of a UTC time such as 2026-11-29T13:21:40.5Z.
epoch() {
  python3 -I -c 'import calendar, sys, time
print(calendar.timegm(time.strptime(sys.argv[1][:19], "%Y-%m-%dT%H:%M:%S")))' "$1"
}

# What seed.txt says of $1.
seeded() { sed -n "s/^$1=//p" "${seed}/seed.txt" 2>/dev/null | head -n 1; }

# This machine's name in a release's archives.
platform() {
  case "$(uname -s)/$(uname -m)" in
  Linux/x86_64 | Linux/amd64) echo linux-amd64 ;;
  Linux/aarch64 | Linux/arm64) echo linux-arm64 ;;
  Darwin/arm64 | Darwin/aarch64) echo darwin-arm64 ;;
  *) return 1 ;;
  esac
}

# Where the line downloads from, and the release it installs: a release's
# folder served here, or TENIR_DOWNLOAD_URL. Sets url, version and pinned,
# the version the line is asked for, if any.
release() {
  pinned=${TENIR_ONBOARD_VERSION:-}
  pinned=${pinned#v}
  version=${pinned}
  if [[ -n ${TENIR_ONBOARD_RELEASE_DIR:-} ]]; then
    local dir=${TENIR_ONBOARD_RELEASE_DIR%/} here found port="" _
    here=$(platform) || stop "this machine is $(uname -s) on $(uname -m), which has no release"
    [[ -f "${dir}/SHA256SUMS" ]] || stop "${dir} holds no SHA256SUMS"
    found=$(sed -n "s/^[0-9a-f]\{64\}  tenir-\(.*\)-${here}\.tar\.gz\$/\1/p" "${dir}/SHA256SUMS" | head -n 1)
    [[ -n ${found} ]] || stop "${dir}/SHA256SUMS names no tenir-<version>-${here}.tar.gz"
    [[ -z ${version} || ${version} == "${found}" ]] || stop "TENIR_ONBOARD_VERSION is ${version}, and ${dir} holds ${found}"
    version=${found}
    [[ -f "${dir}/tenir-${version}-${here}.tar.gz" ]] || stop "${dir} holds no tenir-${version}-${here}.tar.gz"
    # Laid out as dl.tenir.dev holds a release, with this checkout's script.
    mkdir -p "${run}/served/v${version}"
    cp "${dir}/SHA256SUMS" "${dir}/tenir-${version}-"*.tar.gz "${run}/served/v${version}/"
    cp "${root}/scripts/install.sh" "${run}/served/install.sh"
    cp "${root}/scripts/install.sh" "${run}/served/v${version}/install.sh"
    echo "${version}" >"${run}/served/latest"
    python3 -u -m http.server 0 --bind 127.0.0.1 --directory "${run}/served" >"${run}/server.log" 2>&1 &
    server=$!
    for _ in $(seq 1 50); do
      port=$(sed -n 's/.* port \([0-9][0-9]*\) .*/\1/p' "${run}/server.log" | head -n 1)
      [[ -z ${port} ]] || break
      sleep 0.2
    done
    [[ -n ${port} ]] || stop "the release's server did not start: $(tail -n 1 "${run}/server.log")"
    url=http://127.0.0.1:${port}
  else
    url=${TENIR_DOWNLOAD_URL:-https://dl.tenir.dev}
    url=${url%/}
    if [[ -z ${version} ]]; then
      version=$(curl -fsSL "${url}/latest" 2>/dev/null | sed -n '1{s/[[:space:]]*$//;s/^v//;p;}')
      [[ -n ${version} ]] || stop "could not read the newest release from ${url}/latest"
    fi
    curl -fsSL -o /dev/null "${url}/v${version}/SHA256SUMS" 2>/dev/null ||
      stop "${url} holds no release ${version}: ${url}/v${version}/SHA256SUMS does not answer"
  fi
}

# The fresh machine's PATH: the install folder $1, and in $2 docker, gh and
# the credential helpers Docker finds on the PATH, before the system's own
# folders. Sets fresh.
fresh_path() {
  local name found dir helper
  local -a dirs
  mkdir -p "$1" "$2" || return 1
  for name in docker gh; do
    found=$(command -v "${name}") || stop "${name} is needed, and it is not on the PATH"
    ln -sf "${found}" "$2/${name}"
  done
  IFS=: read -r -a dirs <<<"${PATH}"
  for dir in "${dirs[@]}"; do
    for helper in "${dir}"/docker-credential-*; do
      [[ -x ${helper} ]] || continue
      name=${helper##*/}
      [[ -e "$2/${name}" ]] || ln -s "${helper}" "$2/${name}"
    done
  done
  fresh="$1:$2:/usr/bin:/bin:/usr/sbin:/sbin"
}

# The environment of what the person types, with Tenir's folder $1 and the
# kubeconfig $2. Sets person.
person_env() {
  local name
  person=(env -i "HOME=${HOME}" "PATH=${fresh}" "TENIR_HOME=$1" "KUBECONFIG=$2")
  for name in USER LOGNAME SHELL TERM LANG LC_ALL TMPDIR DOCKER_CONTEXT DOCKER_HOST DOCKER_CONFIG \
    GH_TOKEN GH_HOST GH_CONFIG_DIR TENIR_IMAGE_REPOSITORY; do
    if [[ -n ${!name:-} ]]; then person+=("${name}=${!name}"); fi
  done
}

# The install line, as the person pastes it, into the folder $1, then the
# release it installed. Sets typed_line, and version to what tenir says.
line() {
  local said line_vars="" code
  [[ ${url} == https://dl.tenir.dev ]] || line_vars="TENIR_DOWNLOAD_URL=${url} "
  [[ -z ${pinned} ]] || line_vars="${line_vars}TENIR_VERSION=${pinned} "
  typed_line="curl -fsSL ${url}/install.sh | ${line_vars}bash"
  typed=$((typed + 1))
  say "the person types: ${typed_line}"
  # shellcheck disable=SC2086 # line_vars is VAR=value words, split on purpose
  curl -fsSL "${url}/install.sh" | "${person[@]}" ${line_vars} TENIR_INSTALL_DIR="$1" bash >"${logs}/line.log" 2>&1
  code=$?
  sed 's/^/  | /' "${logs}/line.log"
  if ((code != 0)); then
    fail "the install line ended with ${code}: $(tail -n 1 "${logs}/line.log")"
    return 1
  fi
  # The line checks the version it installs; the release can still be one
  # from before tenir onboard.
  said=$("$1/tenir" --version 2>&1)
  if ! "$1/tenir" onboard --help >/dev/null 2>&1; then
    fail "the install line left no tenir with tenir onboard at $1/tenir: it says \"${said}\""
    return 1
  fi
  version=${said#tenir }
  pass "the install line installed ${said} at $1/tenir"
}

# Copies the seed's sign-in and onboarding into Tenir's folder of the run,
# all but the gate's runner's folder, and moves the paths that the states
# name in the seed's folder as it was made, $1, to the run's, $3. $2 is the
# seed's folder as it is now. Prints each file a state names that is not
# there, and fails then.
copy_seed() {
  python3 -I - "$@" <<'EOF'
import glob, json, os, shutil, sys
made, now, to = (p.rstrip("/") for p in sys.argv[1:4])
os.makedirs(to, mode=0o700)
shutil.copy2(os.path.join(now, "login.json"), os.path.join(to, "login.json"))
runner = lambda d, names: ["runner"] if os.path.basename(os.path.dirname(d)) == "onboard" and "runner" in names else []
shutil.copytree(os.path.join(now, "onboard"), os.path.join(to, "onboard"), symlinks=True, ignore=runner)
missing = []
def move(key, value):
    if isinstance(value, dict):
        return {k: move(k, v) for k, v in value.items()}
    if isinstance(value, list):
        return [move(key, v) for v in value]
    if isinstance(value, str) and value.startswith(made + "/"):
        value = to + value[len(made):]
    if isinstance(value, str) and key.endswith("File") and not os.path.isfile(value):
        missing.append(value)
    return value
for path in glob.glob(os.path.join(to, "onboard", "*.json")):
    state = move("", json.load(open(path)))
    fd = os.open(path + ".moved", os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "w") as f:
        json.dump(state, f, indent=2)
        f.write("\n")
    os.replace(path + ".moved", path)
for path in missing:
    print(path)
sys.exit(1 if missing else 0)
EOF
}

# The ruleset of the record on again, read back.
restore() {
  [[ -n ${lifted} ]] || return 0
  if ! gh api -X PUT "repos/${record}/rulesets/${ruleset}" -f enforcement=active --silent 2>"${run}/gh.err"; then
    fail "turning the ruleset ${ruleset} of ${record} on again: $(tail -n 1 "${run}/gh.err")"
    return 1
  fi
  lifted=""
  gh api "repos/${record}/rulesets/${ruleset}" >"${run}/ruleset.json" 2>"${run}/gh.err"
  if [[ "$(field "${run}/ruleset.json" enforcement)" != active ]]; then
    fail "the ruleset ${ruleset} of ${record} is not active again: $(tail -n 1 "${run}/gh.err")"
    return 1
  fi
}

# The record's main back at the seed's base, outside the gate, as the
# gate's proof puts each case's base on main.
reset_record() {
  say "the record ${record}: main back at the seed's base ${base:0:7}, with its ruleset lifted meanwhile"
  if ! gh api -X PUT "repos/${record}/rulesets/${ruleset}" -f enforcement=disabled --silent 2>"${run}/gh.err"; then
    fail "lifting the ruleset ${ruleset} of ${record}: $(tail -n 1 "${run}/gh.err")"
    return 1
  fi
  lifted=1
  if ! gh api -X PATCH "repos/${record}/git/refs/heads/${branch}" -f sha="${base}" -F force=true --silent 2>"${run}/gh.err"; then
    fail "moving ${branch} of ${record} to ${base:0:7}: $(tail -n 1 "${run}/gh.err")"
    restore
    return 1
  fi
  restore || return 1
  gh api "repos/${record}/git/ref/heads/${branch}" >"${run}/main.json" 2>"${run}/gh.err"
  if [[ "$(field "${run}/main.json" object.sha)" != "${base}" ]]; then
    fail "${branch} of ${record} is not at ${base:0:7} after the reset"
    return 1
  fi
  pass "${branch} of ${record} is at ${base:0:7}, and its ruleset is active again"
  # What earlier runs left open stays open, for the keeper never opens
  # again a pull request that a person closed.
  if gh api "repos/${record}/pulls?state=open&per_page=100" >"${run}/open.json" 2>"${run}/gh.err"; then
    left=$(open_pulls "${run}/open.json")
    [[ -z ${left} ]] || say "the record holds pull requests that earlier runs left open, as they are: ${left}"
  fi
}

# The numbers of the open pull requests in a list of them.
open_pulls() {
  python3 -I - "$1" <<'EOF'
import json, sys
try:
    pulls = json.load(open(sys.argv[1]))
except (OSError, ValueError):
    pulls = []
print(" ".join("#%s" % p["number"] for p in pulls if p.get("state") == "open"))
EOF
}

# Each line with the time it was shown.
stamp() {
  local text
  while IFS= read -r text || [[ -n ${text} ]]; do
    printf '%s %s\n' "$(date -u +%H:%M:%S)" "${text}"
  done
}

# The lines tenir onboard printed since the last call, up to the last whole
# one, or to the end with $1 = all: timed, kept in the log and shown.
show() {
  local upto
  if [[ ${1:-} == all ]]; then
    upto='$'
  else
    upto=$(wc -l <"${raw}" | tr -d ' ')
    ((upto > shown)) || return 0
  fi
  sed -n "$((shown + 1)),${upto}p" "${raw}" | stamp | tee -a "${logs}/onboard.log" | sed 's/^/  | /'
  shown=${upto}
}

# tenir onboard as the person types it, until it ends or the limit is up.
# It prints into a file, which is read once a second, so that what it
# starts and leaves running holds nothing open here. Sets onboarded to its
# status.
onboard() {
  local raw=${run}/onboard.out timed_out="" shown=0 pid end
  typed_onboard="tenir onboard --yes --approve build,placement"
  typed=$((typed + 1))
  say "the person types: ${typed_onboard}"
  : >"${raw}"
  : >"${logs}/onboard.log"
  "${person[@]}" "${run}/bin/tenir" onboard --yes --approve build,placement </dev/null >"${raw}" 2>&1 &
  pid=$!
  echo "${pid}" >"${run}/onboard.pid"
  end=$(($(date +%s) + limit))
  while kill -0 "${pid}" 2>/dev/null; do
    show
    if [[ -z ${timed_out} ]] && (($(date +%s) >= end)); then
      timed_out=1
      kill -TERM "${pid}" 2>/dev/null
    fi
    sleep 1
  done
  wait "${pid}" 2>/dev/null
  onboarded=$?
  : >"${run}/onboard.ended"
  show all
  # The log holds it now, where the secret filter reads it.
  rm -f "${raw}"
  local last
  last=$(tail -n 1 "${logs}/onboard.log" | cut -d' ' -f2-)
  if [[ -n ${timed_out} ]]; then
    fail "tenir onboard did not keep the task within $(took "${limit}"), and was stopped"
  elif [[ ${onboarded} == 2 ]]; then
    fail "tenir onboard ended with 2: it waits on a person, or its command line was refused: ${last}"
  elif [[ ${onboarded} != 0 ]]; then
    fail "tenir onboard ended with ${onboarded}: ${last}"
  elif [[ -z "$(field "${run}/home/onboard/${cluster}.json" done.kept.at)" ]]; then
    fail "tenir onboard ended with 0, without the step kept done: ${last}"
  else
    pass "tenir onboard kept the sample task"
  fi
}

# The first pull request that Tenir's app opened on the record at the start
# or later, as its number, its time and its title, separated by tabs.
first_pull() {
  python3 -I - "$1" "$2" "$3" <<'EOF'
import json, sys
pulls, since, bot = json.load(open(sys.argv[1])), sys.argv[2], sys.argv[3]
ours = [p for p in pulls if p.get("user", {}).get("login") == bot and p.get("created_at", "") >= since]
if ours:
    p = min(ours, key=lambda p: p["created_at"])
    print("%s\t%s\t%s" % (p["number"], p["created_at"], p.get("title", "")))
EOF
}

# How long Tenir took to its first pull request and to "kept".
measure() {
  local first number at title kept
  if gh api "repos/${record}/pulls?state=all&sort=created&direction=desc&per_page=100" >"${run}/pulls.json" 2>"${run}/gh.err"; then
    first=$(first_pull "${run}/pulls.json" "${start_iso}" "${bot}")
    if [[ -n ${first} ]]; then
      IFS=$'\t' read -r number at title <<<"${first}"
      first_pr="#${number} \"${title}\", $(took $(($(epoch "${at}") - start))) after the start"
    else
      fail "Tenir's app, ${bot}, opened no pull request on ${record} during the run"
    fi
  else
    fail "reading the pull requests of ${record}: $(tail -n 1 "${run}/gh.err")"
  fi
  kept=$(field "${run}/home/onboard/${cluster}.json" done.kept.at)
  [[ -z ${kept} ]] || kept_after="$(took $(($(epoch "${kept}") - start))) after the start"
}

# The cluster, its registry and the gate's runner, taken down by tenir
# onboard itself.
down() {
  if [[ ${keep} == 1 ]]; then
    say "the cluster stays, with TENIR_ONBOARD_KEEP=1. To take it down:"
    say "  TENIR_HOME=${run}/home KUBECONFIG=${run}/kubeconfig ${run}/bin/tenir onboard down --yes"
    return 0
  fi
  if "${person[@]}" "${run}/bin/tenir" onboard down --yes </dev/null >"${logs}/down.log" 2>&1; then
    pass "tenir onboard down took the cluster down: $(tail -n 1 "${logs}/down.log")"
  else
    fail "tenir onboard down did not take the cluster down: $(tail -n 1 "${logs}/down.log")"
  fi
}

# Keeps the sign-in that the run renewed, so that the next run starts from
# it: GitHub takes each renewal once.
# shellcheck disable=SC2329 # cleanup runs it
keep_sign_in() {
  local renewed=${run}/home/login.json
  [[ -f ${renewed} ]] || return 0
  cmp -s "${renewed}" "${seed}/home/login.json" && return 0
  if (umask 077 && cp "${renewed}" "${seed}/home/login.json.renewed") &&
    mv -f "${seed}/home/login.json.renewed" "${seed}/home/login.json"; then
    say "the run renewed your sign-in: the seed keeps the new one"
  else
    say "the run renewed your sign-in, and the seed could not keep it: copy ${renewed} to ${seed}/home/login.json"
  fi
}

# shellcheck disable=SC2329 # the EXIT trap runs it
cleanup() {
  [[ -z ${server} ]] || kill "${server}" 2>/dev/null
  if [[ -s ${run}/onboard.pid && ! -e ${run}/onboard.ended ]]; then
    kill -TERM "$(cat "${run}/onboard.pid")" 2>/dev/null
  fi
  restore
  if [[ ${mode} == run && -d ${run}/home ]]; then
    keep_sign_in
    # The copy of the seed, with its keys, goes, unless the cluster stays.
    [[ ${keep} == 1 ]] || rm -rf "${run:?}/home"
  fi
  [[ -z ${locked} ]] || rmdir "${seed}/.lock" 2>/dev/null
}
trap 'cleanup' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

for tool in curl python3 gh docker; do
  command -v "${tool}" >/dev/null || stop "${tool} is needed, and it is not on the PATH"
done
docker info >/dev/null 2>"${run}/docker.err" || stop "Docker does not answer: $(tail -n 1 "${run}/docker.err")"
gh api user >"${run}/user.json" 2>"${run}/gh.err" || stop "gh is not signed in: $(tail -n 1 "${run}/gh.err")"

if [[ ${mode} == seed ]]; then
  record=${TENIR_ONBOARD_RECORD:-}
  cluster=${TENIR_ONBOARD_CLUSTER:-onboard-test}
  [[ ${record} =~ ^[A-Za-z0-9-]+/[A-Za-z0-9._-]+$ ]] || stop "TENIR_ONBOARD_RECORD names the record repository to make, as owner/name"
  [[ ! -e "${seed}/seed.txt" ]] || stop "${seed} holds a seed already: set TENIR_ONBOARD_SEED to another folder"
  release
  if ! { mkdir -p "${seed}/home" && chmod 700 "${seed}" "${seed}/home"; }; then stop "making ${seed}"; fi
  fresh_path "${seed}/bin" "${seed}/tools"
  person_env "${seed}/home" "${seed}/kubeconfig"
  line "${seed}/bin" || exit 1
  say "tenir onboard, until the gate is set up: answer what it asks, and click through GitHub's pages"
  "${person[@]}" "${seed}/bin/tenir" onboard --cluster "${cluster}" --owner "${record%%/*}" \
    --repository "${record#*/}" --until gate || {
    fail "tenir onboard --until gate did not end with 0"
    exit 1
  }
  "${person[@]}" "${seed}/bin/tenir" onboard down --yes </dev/null || {
    fail "tenir onboard down did not take the cluster down"
    exit 1
  }
  gh api "repos/${record}" >"${run}/repo.json" 2>"${run}/gh.err" || {
    fail "reading ${record}: $(tail -n 1 "${run}/gh.err")"
    exit 1
  }
  branch=$(field "${run}/repo.json" default_branch)
  gh api "repos/${record}/git/ref/heads/${branch}" >"${run}/main.json" 2>"${run}/gh.err"
  base=$(field "${run}/main.json" object.sha)
  [[ ${base} =~ ^[0-9a-f]{40}$ ]] || {
    fail "reading ${branch} of ${record}: $(tail -n 1 "${run}/gh.err")"
    exit 1
  }
  (
    umask 077
    printf 'made=%s\nhome=%s\nrecord=%s\ncluster=%s\nbase=%s\nversion=%s\n' \
      "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "${seed}/home" "${record}" "${cluster}" "${base}" "${version}" \
      >"${seed}/seed.txt"
  ) || {
    fail "writing ${seed}/seed.txt"
    exit 1
  }
  pass "the seed is in ${seed}: ${record}, its main at ${base:0:7}, and the cluster ${cluster} taken down"
  exit 0
fi

# A run. First what it starts from, before anything changes.
[[ -f "${seed}/seed.txt" ]] || stop "no seed in ${seed}: make one with suite/onboard.sh seed"
record=$(seeded record)
cluster=$(seeded cluster)
base=$(seeded base)
made=$(seeded home)
[[ ${record} =~ ^[A-Za-z0-9-]+/[A-Za-z0-9._-]+$ && ${cluster} =~ ^[a-z0-9-]+$ && ${base} =~ ^[0-9a-f]{40}$ && -n ${made} ]] ||
  stop "${seed}/seed.txt does not name a record, a cluster, a base and a home"
state=${seed}/home/onboard/${cluster}.json
[[ -f ${state} && -f "${seed}/home/login.json" ]] || stop "the seed holds no onboarding of ${cluster}, or no sign-in"
[[ "$(field "${state}" record.repository)" == "${record}" ]] || stop "the seed's onboarding of ${cluster} is not of ${record}"
ruleset=$(field "${state}" gate.ruleset)
slug=$(field "${state}" apps.tenir.slug)
[[ ${ruleset} =~ ^[0-9]+$ && -n ${slug} ]] || stop "the seed's onboarding has no gate or no Tenir app: make it with suite/onboard.sh seed"
bot="${slug}[bot]"
gh api "repos/${record}" >"${run}/repo.json" 2>"${run}/gh.err" || stop "reading ${record}: $(tail -n 1 "${run}/gh.err")"
[[ "$(field "${run}/repo.json" permissions.admin)" == true ]] ||
  stop "gh's account is not an administrator of ${record}, so it cannot lift the record's ruleset"
branch=$(field "${run}/repo.json" default_branch)
gh api "repos/${record}/compare/${base}...${branch}" >"${run}/compare.json" 2>"${run}/gh.err" ||
  stop "${record} does not hold the seed's base ${base:0:7}: $(tail -n 1 "${run}/gh.err")"
case "$(field "${run}/compare.json" status)" in
identical | ahead | behind) ;;
*) stop "${branch} of ${record} holds commits that do not come from the seed's base ${base:0:7}: make a new seed" ;;
esac
if [[ -n ${TENIR_SUITE_BIN:-} ]]; then
  checker=${TENIR_SUITE_BIN}
else
  command -v cargo >/dev/null || stop "cargo builds the suite's secret filter: install Rust, or set TENIR_SUITE_BIN"
  say "building the suite, for its secret filter"
  (cd "${root}" && cargo build --quiet --locked --profile suite -p tenir-suite) || stop "building the suite"
  target=$(cd "${root}" && cargo metadata --format-version 1 --no-deps --quiet | grep -o '"target_directory":"[^"]*"' | cut -d'"' -f4)
  checker=${target}/suite/tenir-suite
fi
[[ -x ${checker} ]] || stop "the suite's binary ${checker} is not there"
mkdir "${seed}/.lock" 2>/dev/null || stop "another run uses the seed: if none does, remove ${seed}/.lock"
locked=1
release
fresh_path "${run}/bin" "${run}/tools"
missing=$(copy_seed "${made}" "${seed}/home" "${run}/home") ||
  stop "the seed's onboarding names files that are not there: ${missing:-see above}"
: >"${run}/kubeconfig"
person_env "${run}/home" "${run}/kubeconfig"
others=""
IFS=: read -r -a fresh_dirs <<<"${fresh}"
for tool in kind kubectl crane jq go cargo; do
  for dir in "${fresh_dirs[@]}"; do
    if [[ -x "${dir}/${tool}" ]]; then
      others="${others} ${tool}"
      break
    fi
  done
done

say "the onboarding test of tenir ${version}, on ${record} and the kind cluster ${cluster}, in ${run}"
reset_record
if ((status == 0)); then
  read -r start start_iso < <(date -u '+%s %Y-%m-%dT%H:%M:%SZ')
  if line "${run}/bin"; then
    onboard
    measure
    down
  fi
fi

{
  echo "the onboarding test of tenir ${version} on ${record}, started ${start_iso:-never}"
  echo "commands typed: ${typed}"
  [[ -z ${typed_line:-} ]] || echo "  ${typed_line}"
  [[ -z ${typed_onboard:-} ]] || echo "  ${typed_onboard}"
  echo "set by the test: TENIR_INSTALL_DIR=${run}/bin, TENIR_HOME=${run}/home, KUBECONFIG=${run}/kubeconfig"
  echo "Tenir's image repository: ${TENIR_IMAGE_REPOSITORY:-as the release names it}"
  echo "the fresh PATH holds, besides docker and gh:${others:- none of kind, kubectl, crane, jq, go and cargo}"
  echo "Tenir's first pull request: ${first_pr:-none}"
  echo "kept: ${kept_after:-no}"
  if ((status == 0)); then echo "result: kept"; else echo "result: not kept: ${first_failure}"; fi
} >"${logs}/summary.txt"
sed 's/^/  /' "${logs}/summary.txt"
if "${checker}" --check-logs "${logs}" >"${run}/check-logs.txt" 2>&1; then
  pass "the logs passed the secret filter: ${logs}"
else
  fail "the logs did not pass the secret filter: $(tail -n 1 "${run}/check-logs.txt")"
fi
exit "${status}"
