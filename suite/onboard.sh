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
#   suite/onboard.sh --reset <owner>/<name>   one run, from the seed to "kept"
#   suite/onboard.sh seed                     makes a seed, with you at the
#                                             keyboard for what tenir onboard
#                                             asks and GitHub's pages
#
# The seed is Tenir's folder, a TENIR_HOME, as `tenir onboard --until gate`
# and then `tenir onboard down --yes` leave it: the choices, the two apps
# and their keys, your sign-in, and the record repository with its gate. A
# run reads from its state the cluster, the record, and the record's first
# commit, which is the base. The run's own Tenir folder holds a copy of that
# state, in which every step after the gate is to be done again, and a link
# to the seed's sign-in. The keys stay in the seed's folder, where the copy
# names them. A run changes the seed in one way, besides a lock while it
# runs: when it renews the sign-in, the seed keeps the new one, since GitHub
# takes each refresh token once.
#
# A run resets the seed's record, and only with --reset naming it. It says
# what it is about to do, then lifts the ruleset tenir-gate, moves main back
# to the base with force, and turns the ruleset on again, as the gate's proof
# puts each case's base on main. It turns the ruleset on again on every way
# out, and says so when it could not. It deletes nothing: pull requests and
# branches of earlier runs stay as they are, for the keeper never opens
# again a pull request that a person closed.
#
# The fresh machine is an install folder, Tenir's folder and a kubeconfig of
# the run's own, and a PATH with docker, gh and the system's own folders
# alone, so that tenir onboard finds none of this machine's kind, kubectl,
# crane, jq or Go. Each command the person types runs with a clean
# environment, which keeps of this one only the home, the terminal, Docker's
# and gh's settings, and TENIR_IMAGE_REPOSITORY. Docker and gh are signed in
# as they are here.
#
# It needs Docker, gh signed in as an administrator of the record, curl,
# python3, and cargo unless TENIR_SUITE_BIN is set. In the environment:
#   TENIR_ONBOARD_SEED         the seed: Tenir's folder, as above
# and optionally:
#   TENIR_ONBOARD_CLUSTER      the cluster, when the seed onboards more than one;
#                              for `seed`, the one to make [onboard-test]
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
set -uo pipefail
suite=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
root=$(cd "${suite}/.." && pwd)
mode="" reset=""
case "$#:${1:-}" in
0:) mode=run ;;
2:--reset) mode=run reset=$2 ;;
1:seed) mode=seed ;;
esac
if [[ -z ${mode} ]]; then
  echo "usage: suite/onboard.sh --reset <owner>/<name>, or suite/onboard.sh seed" >&2
  exit 2
fi
seed=${TENIR_ONBOARD_SEED:-}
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
  logs=${run}/logs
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
sign_in_left=""
# What take_facts sets from the seed.
cluster="" record="" base="" ruleset="" slug="" made=""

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

# What a run needs from the seed's state, as key=value lines: the cluster,
# the record, its first commit, the ruleset, Tenir's app's slug, and the
# folder the seed was made in. Or one line on what is missing, and status 1.
seed_facts() {
  python3 -I - "$1" "$2" <<'EOF'
import glob, json, os, sys
seed, cluster = sys.argv[1].rstrip("/"), sys.argv[2]
def fail(text):
    print(text)
    sys.exit(1)
names = sorted(os.path.basename(p)[:-len(".json")] for p in glob.glob(os.path.join(seed, "onboard", "*.json")))
if not cluster:
    if len(names) != 1:
        fail("the seed onboards %s: name one with TENIR_ONBOARD_CLUSTER" % (", ".join(names) or "no cluster"))
    cluster = names[0]
elif cluster not in names:
    fail("the seed does not onboard the cluster %s" % cluster)
try:
    state = json.load(open(os.path.join(seed, "onboard", cluster + ".json")))
except (OSError, ValueError) as e:
    fail("the seed's state of %s does not read: %s" % (cluster, e))
if state.get("version") != 1:
    fail("the seed's state is of version %s, and this test reads version 1" % state.get("version"))
record = state.get("record") or {}
gate = state.get("gate") or {}
apps = state.get("apps") or {}
tenir, verify = apps.get("tenir") or {}, apps.get("verify") or {}
if "gate" not in state.get("done", {}) or not gate.get("ruleset"):
    fail("the seed's onboarding of %s has not set up the gate: make it with tenir onboard --until gate" % cluster)
if not record.get("repository") or not record.get("commit"):
    fail("the seed's onboarding of %s names no record, or not its first commit" % cluster)
if not tenir.get("slug") or not verify.get("keyFile"):
    fail("the seed's onboarding of %s names no Tenir app, or no key of the tenir-verify app" % cluster)
marker = "/onboard/%s/" % cluster
if marker not in verify["keyFile"]:
    fail("the seed's state names its keys outside its onboarding's folder")
print("cluster=%s\nrecord=%s\nbase=%s\nruleset=%s\nslug=%s\nmade=%s" % (
    cluster, record["repository"], record["commit"], gate["ruleset"], tenir["slug"],
    verify["keyFile"].rsplit(marker, 1)[0]))
EOF
}

# Sets the variables that the key=value lines $1 name, of those a run reads.
take_facts() {
  local key value
  while IFS='=' read -r key value; do
    case "${key}" in cluster | record | base | ruleset | slug | made) printf -v "${key}" '%s' "${value}" ;; esac
  done <<<"$1"
}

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
    # A server of the folder on 127.0.0.1, which prints its free port first.
    # Python's own `python3 -m http.server` looks the address's name up in DNS
    # as it starts, which can take longer than half a minute; this does not.
    python3 -I -u - "${run}/served" >"${run}/server.log" 2>&1 <<'EOF' &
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
    for _ in $(seq 1 150); do
      port=$(sed -n 's/^port \([0-9][0-9]*\)$/\1/p' "${run}/server.log" | head -n 1)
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

# Tenir's folder of the run, $3, from the seed's, $2, made in $1: a copy of
# the onboarding of the cluster $4, in which the steps of the GitHub side stay
# done and every other is to be done again, and a link to the seed's sign-in.
# The paths the state names in the folder it was made in become the seed's,
# so that the keys stay there. Prints the steps to be done again, after
# "undone", and each file the state names that is not there, after
# "missing", and fails then.
copy_seed() {
  python3 -I - "$@" <<'EOF'
import json, os, sys
made, now, to = (p.rstrip("/") for p in sys.argv[1:4])
cluster = sys.argv[4]
# The steps that make the GitHub side and the choices, up to the gate.
kept = {"docker", "owner", "repository", "cluster", "team", "record", "ruleset-check",
        "verify-app", "verify-install", "tenir-app", "tenir-install", "gate"}
state = json.load(open(os.path.join(now, "onboard", cluster + ".json")))
done = state.get("done", {})
undone = sorted(step for step in done if step not in kept)
state["done"] = {step: when for step, when in done.items() if step in kept}
for slot in ("kind", "runner", "keeper"):
    state.pop(slot, None)
if isinstance(state.get("agreed"), dict):
    state["agreed"].pop("cluster", None)
missing = []
def move(key, value):
    if isinstance(value, dict):
        return {k: move(k, v) for k, v in value.items()}
    if isinstance(value, list):
        return [move(key, v) for v in value]
    if isinstance(value, str) and value.startswith(made + "/"):
        value = now + value[len(made):]
    if isinstance(value, str) and key.endswith("File") and not os.path.isfile(value):
        missing.append(value)
    return value
state = move("", state)
os.makedirs(os.path.join(to, "onboard", cluster), mode=0o700)
os.chmod(to, 0o700)
os.chmod(os.path.join(to, "onboard"), 0o700)
os.symlink(os.path.join(now, "login.json"), os.path.join(to, "login.json"))
fd = os.open(os.path.join(to, "onboard", cluster + ".json"), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
with os.fdopen(fd, "w") as f:
    json.dump(state, f, indent=2)
    f.write("\n")
print("undone " + " ".join(undone))
for path in missing:
    print("missing " + path)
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
  gh api "repos/${record}/rulesets/${ruleset}" >"${run}/ruleset.json" 2>"${run}/gh.err"
  if [[ "$(field "${run}/ruleset.json" enforcement)" != active ]]; then
    fail "the ruleset ${ruleset} of ${record} is not active again: $(tail -n 1 "${run}/gh.err")"
    return 1
  fi
  lifted=""
}

# The record's main back at the seed's base, outside the gate, as the
# gate's proof puts each case's base on main.
reset_record() {
  say "resetting ${record}, as --reset agrees: its ruleset tenir-gate (${ruleset}) is lifted, ${branch} moves from ${current:0:7} to the seed's base ${base:0:7}, which takes ${ahead} commits of earlier runs off it (their pull requests keep them), and the ruleset is turned on again"
  # Marked before it is asked, so that the ruleset is turned on again on every
  # way out, even when GitHub lifted it and its answer was lost.
  lifted=1
  if ! gh api -X PUT "repos/${record}/rulesets/${ruleset}" -f enforcement=disabled --silent 2>"${run}/gh.err"; then
    fail "lifting the ruleset ${ruleset} of ${record}: $(tail -n 1 "${run}/gh.err")"
    restore
    return 1
  fi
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
    fail "tenir onboard ended with 2: it waits on a person: ${last}"
  elif [[ ${onboarded} == 64 ]]; then
    fail "tenir onboard ended with 64: it refused its command line: ${last}"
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
# it: GitHub takes each refresh token once. Tenir writes a renewed sign-in
# as a file of its own in place of the link.
# shellcheck disable=SC2329 # cleanup runs it
keep_sign_in() {
  local renewed=${run}/home/login.json
  [[ -f ${renewed} && ! -L ${renewed} ]] || return 0
  cmp -s "${renewed}" "${seed}/login.json" && return 0
  if (umask 077 && cp "${renewed}" "${seed}/login.json.renewed") &&
    mv -f "${seed}/login.json.renewed" "${seed}/login.json"; then
    say "the run renewed the seed's sign-in: the seed keeps the new one"
  else
    sign_in_left=1
    say "the run renewed the seed's sign-in, and the seed could not keep it: copy ${renewed} to ${seed}/login.json"
  fi
}

# shellcheck disable=SC2329 # the EXIT trap runs it
cleanup() {
  [[ -z ${server} ]] || kill "${server}" 2>/dev/null
  if [[ -s ${run}/onboard.pid && ! -e ${run}/onboard.ended ]]; then
    kill -TERM "$(cat "${run}/onboard.pid")" 2>/dev/null
  fi
  if [[ ${mode} == run && -d ${run}/home ]]; then
    keep_sign_in
    # The run's copy goes, unless the cluster stays or a sign-in is in it.
    [[ ${keep} == 1 || -n ${sign_in_left} ]] || rm -rf "${run:?}/home"
  fi
  [[ -z ${locked} ]] || rmdir "${seed}/onboard-test.lock" 2>/dev/null
  if [[ -n ${lifted} ]]; then
    if restore; then
      say "the ruleset tenir-gate of ${record} is on again"
    else
      say "FAIL the ruleset tenir-gate of ${record} may still be lifted: turn it on at https://github.com/${record}/settings/rules/${ruleset}"
      exit 1
    fi
  fi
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
  [[ -n ${seed} ]] || stop "TENIR_ONBOARD_SEED names the folder to make the seed in"
  [[ ${record} =~ ^[A-Za-z0-9-]+/[A-Za-z0-9._-]+$ ]] || stop "TENIR_ONBOARD_RECORD names the record repository to make, as owner/name"
  [[ ! -e "${seed}/onboard" ]] || stop "${seed} holds an onboarding already: set TENIR_ONBOARD_SEED to another folder"
  release
  if ! { mkdir -p "${seed}" && chmod 700 "${seed}"; }; then stop "making ${seed}"; fi
  fresh_path "${run}/bin" "${run}/tools"
  person_env "${seed}" "${run}/kubeconfig"
  line "${run}/bin" || exit 1
  say "tenir onboard, until the gate is set up: answer what it asks, and click through GitHub's pages"
  "${person[@]}" "${run}/bin/tenir" onboard --cluster "${cluster}" --owner "${record%%/*}" \
    --repository "${record#*/}" --until gate || {
    fail "tenir onboard --until gate did not end with 0"
    exit 1
  }
  "${person[@]}" "${run}/bin/tenir" onboard down --yes </dev/null || {
    fail "tenir onboard down did not take the cluster down"
    exit 1
  }
  facts=$(seed_facts "${seed}" "${cluster}") || {
    fail "the seed is not whole: ${facts}"
    exit 1
  }
  take_facts "${facts}"
  pass "the seed is in ${seed}: ${record} with its gate, from its first commit ${base:0:7}, and the cluster ${cluster} taken down"
  exit 0
fi

# A run. First what it starts from, before anything changes.
[[ -n ${seed} ]] || stop "TENIR_ONBOARD_SEED names the seed: Tenir's folder as tenir onboard --until gate and then tenir onboard down --yes leave it"
[[ -f "${seed}/login.json" && -d "${seed}/onboard" ]] || stop "${seed} holds no sign-in or no onboarding: it is not Tenir's folder of an onboarding"
facts=$(seed_facts "${seed}" "${TENIR_ONBOARD_CLUSTER:-}") || stop "${facts}"
take_facts "${facts}"
[[ ${record} =~ ^[A-Za-z0-9-]+/[A-Za-z0-9._-]+$ && ${cluster} =~ ^[a-z0-9-]+$ && ${base} =~ ^[0-9a-f]{40}$ && ${ruleset} =~ ^[0-9]+$ ]] ||
  stop "the seed's state names a record, a cluster, a first commit or a ruleset that is not one"
bot="${slug}[bot]"
[[ -n ${reset} ]] ||
  stop "a run moves main of ${record}, the seed's record, back to its first commit ${base:0:7}, with its ruleset lifted meanwhile: run suite/onboard.sh --reset ${record} to agree"
[[ ${reset} == "${record}" ]] || stop "--reset ${reset}: the seed's record is ${record}, and a run resets that one alone"
gh api "repos/${record}" >"${run}/repo.json" 2>"${run}/gh.err" || stop "reading ${record}: $(tail -n 1 "${run}/gh.err")"
[[ "$(field "${run}/repo.json" permissions.admin)" == true ]] ||
  stop "gh's account is not an administrator of ${record}, so it cannot lift the record's ruleset"
branch=$(field "${run}/repo.json" default_branch)
gh api "repos/${record}/compare/${base}...${branch}" >"${run}/compare.json" 2>"${run}/gh.err" ||
  stop "${record} does not hold the seed's base ${base:0:7}: $(tail -n 1 "${run}/gh.err")"
case "$(field "${run}/compare.json" status)" in
identical | ahead | behind) ;;
*) stop "${branch} of ${record} holds commits that do not come from the seed's base ${base:0:7}: it is not the record the seed made" ;;
esac
ahead=$(field "${run}/compare.json" ahead_by)
gh api "repos/${record}/git/ref/heads/${branch}" >"${run}/main-before.json" 2>"${run}/gh.err" ||
  stop "reading ${branch} of ${record}: $(tail -n 1 "${run}/gh.err")"
current=$(field "${run}/main-before.json" object.sha)
gh api "repos/${record}/rulesets/${ruleset}" >"${run}/ruleset-before.json" 2>"${run}/gh.err" ||
  stop "reading the ruleset ${ruleset} of ${record}: $(tail -n 1 "${run}/gh.err")"
enforcement=$(field "${run}/ruleset-before.json" enforcement)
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
mkdir "${seed}/onboard-test.lock" 2>/dev/null ||
  stop "another run uses the seed: if none does, remove ${seed}/onboard-test.lock"
locked=1
release
fresh_path "${run}/bin" "${run}/tools"
copied=$(copy_seed "${made}" "${seed}" "${run}/home" "${cluster}") ||
  stop "the seed's onboarding names files that are not there: $(sed -n 's/^missing //p' <<<"${copied}" | tr '\n' ' ')"
undone=$(sed -n 's/^undone //p' <<<"${copied}")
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
[[ -z ${undone} ]] || say "the seed's steps after the gate are done again: ${undone}"
[[ ${enforcement} == active ]] ||
  say "the ruleset tenir-gate of ${record} is ${enforcement:-unknown} now, as a run stopped while it was lifted leaves it: this run turns it on again"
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
