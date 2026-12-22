#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# The onboarding a new person makes, with nobody at the keyboard, on a
# cluster, a registry and a bucket that the person brings: Tenir creates
# none of them. On this machine, made fresh for the run, the install line
# installs a release, then `tenir onboard --yes --approve build,placement`,
# given the cluster, the registry and the bucket, runs until Tenir keeps the
# sample task. The two GitHub apps and the record repository are made
# beforehand, in a seed. The run records how long Tenir took to open its
# first pull request and to keep the task, and the commands the person
# typed. It exits with 0 once the task is kept, 1 when it is not, and 2 when
# it could not start, before it changed anything.
#
#   suite/onboard.sh --reset <owner>/<name> WHERE   one run, from the seed to
#                                                   "kept"
#   suite/onboard.sh seed WHERE                     makes a seed, with you at
#                                                   the keyboard for what tenir
#                                                   onboard asks and GitHub's
#                                                   pages
#
# WHERE is the cluster, the registry and the bucket, as files and names:
#   --kubeconfig <file> --context <name>       the cluster
#   --registry <path> --registry-auth <file>   the registry, and a Docker
#                                              config with `auths` to push,
#                                              or a <user>:<token> file
#   [--registry-read-auth <file>]              read-only credentials, in
#                                              the same forms
#                                              The test does what the person
#                                              does with them: it copies the
#                                              release into the registry with
#                                              tenir copy-images, makes the
#                                              Secrets tenir-registry-push
#                                              and tenir-registry-read in
#                                              tenir-system with kubectl, and
#                                              gives tenir onboard the
#                                              registry as its mirror and the
#                                              Secrets by their names
#   [--registry-endpoint <url>]                where the cluster's pods reach
#                                              the registry, when not at its
#                                              own name
#   --snapshot-endpoint <url> --snapshot-bucket <name>
#   --snapshot-region <region> --snapshot-keys <file>
#                                              the S3 bucket of Agent
#                                              Substrate's snapshots, all
#                                              four or none: the test makes
#                                              the Secret tenir-snapshot-keys
#                                              in ate-system from the keys
#                                              file with kubectl, as the
#                                              person does, and gives tenir
#                                              onboard Agent Substrate's
#                                              settings and that Secret's name
#   [--image-credential-provider-config <path>
#    --image-credential-provider-bin-dir <path>]
#                                              the nodes' image credential
#                                              provider, both paths or none,
#                                              for a registry that asks the
#                                              nodes to sign in; a run gives
#                                              the paths its seed was given
# --stand-in-cluster in place of --kubeconfig and --context has the test make
# the kind cluster tenir-any-test in Docker, by suite/onboard/stand-ins.sh,
# and take it down after the run. Its nodes sign in to the registry with
# --registry-read-auth, or without it --registry-auth, through a kubelet
# credential provider at the two paths, GKE's when they are not given
# (/etc/srv/kubernetes/cri_auth_config.yaml and /home/kubernetes/bin), which
# tenir onboard is then given too. No node of a cluster named by --context is
# touched.
#
# Or --stand-ins, with which the test makes them itself in Docker, by
# suite/onboard/stand-ins.sh: the kind cluster tenir-any-test, the registry
# tenir-any-registry that takes a push only with credentials, and the S3
# store tenir-any-s3, all taken down after the run. With
# TENIR_ANY_REGISTRY_PRIVATE=1, the registry takes a read only with
# credentials too, as a private mirror does, and the nodes' kubelet signs in
# to it: tenir onboard then reads the mirror on the cluster, with the Secret
# the keeper reads it with. Atelet does not sign in, so such a run goes as
# far as the step install.
#
#   --until <step>   ends once tenir onboard has done the step, and gives no
#                    approval: the run passes when the step is done
#   --agent <dir>    goes on, once the task is kept and before anything is
#                    taken down, to an agent kept and called, as
#                    docs/guides/first-agent.md has a team and its ops do it,
#                    with the sample images in <dir>: the OCI layouts that
#                    the workflow sample-images keeps, as
#                    `gh run download <run> -n sample-images -D <dir>` leaves
#                    them. suite/onboard/agent.sh is that part, and says
#                    its steps. The run passes when the task is kept and
#                    every step of the agent part passed
#   --agent-from <step>
#                    with --agent, on the platform a run kept with
#                    TENIR_ONBOARD_KEEP=1, whose folder TENIR_ONBOARD_RUN
#                    names: the agent part again from <step>, with nothing
#                    reset, installed or onboarded first. It keeps the
#                    platform and the run's Tenir folder at its end, as if
#                    TENIR_ONBOARD_KEEP=1 were set: take them down with the
#                    command it prints
#
# The seed is Tenir's folder, a TENIR_HOME, as `tenir onboard --until gate`
# and then `tenir onboard down --yes` leave it: the choices, the two apps
# and their keys, your sign-in, and the record repository with its gate. A
# run reads from its state the cluster's name, the record, and the record's
# first commit, which is the base. The run's own Tenir folder holds a copy
# of that state, in which every step after the gate is to be done again,
# without the cluster, the registry or the runner that the seed's onboarding
# chose or made, and a link to the seed's sign-in. The keys stay in the
# seed's folder, where the copy names them. A run changes the seed in one
# way, besides a lock while it runs: when it renews the sign-in, the seed
# keeps the new one, since GitHub takes each refresh token once.
#
# A run resets the seed's record, and only with --reset naming it. It says
# what it is about to do, then lifts the ruleset tenir-gate, moves main back
# to the base with force, and turns the ruleset on again, as the gate's proof
# puts each case's base on main. It turns the ruleset on again on every way
# out, and says so when it could not. It deletes nothing: pull requests and
# branches of earlier runs stay as they are, for the keeper never opens
# again a pull request that a person closed.
#
# The fresh machine is an install folder, Tenir's folder, and a PATH with gh
# and the system's own folders alone, so that tenir onboard finds none of
# this machine's docker, kind, kubectl, crane, jq or Go. Each command the
# person types runs with a clean environment, which keeps of this one only
# the home, the terminal, gh's settings and TENIR_IMAGE_REPOSITORY. No
# credential store is read: DOCKER_CONFIG, here and for the person, is an
# empty folder of the run's own, and every credential reaches the run as a
# file that tenir onboard reads itself. gh is signed in as it is here.
#
# It needs gh signed in as an administrator of the record, curl, python3,
# kubectl when WHERE names the bucket, and cargo unless TENIR_SUITE_BIN is
# set. With --agent it needs kubectl and crane too, and gh's account must be
# the person tenir onboard put in the charter's ops and team; crane runs with
# a Docker configuration of the run's own, made from --registry-auth, and
# no credential helper on its PATH. It runs no docker, no kind and no crane when WHERE names the cluster,
# the registry and the bucket. Two modes
# need Docker, and kind from v0.33.0 on (KIND names one): --stand-ins, which
# also needs kubectl and openssl, and --stand-in-cluster. In the environment:
#   TENIR_ONBOARD_SEED         the seed: Tenir's folder, as above
# and optionally:
#   TENIR_ONBOARD_CLUSTER      the cluster's name in the seed, when it
#                              onboards more than one; for `seed`, the name
#                              to give [onboard-test]
#   TENIR_ONBOARD_VERSION      the release to install [the newest]
#   TENIR_DOWNLOAD_URL         where the line downloads from [https://dl.tenir.dev]
#   TENIR_ONBOARD_RELEASE_DIR  a release's archives and its SHA256SUMS, as
#                              `gh release download` leaves them, which the
#                              line then downloads from 127.0.0.1
#   TENIR_ONBOARD_IMAGES       OCI layouts of Tenir's images, as `gh run
#                              download` leaves the release workflow's
#                              artifact `image` or pack-export.yml's: given
#                              to tenir copy-images as --from-layouts, which
#                              copies them to the registry, and
#                              TENIR_IMAGE_REPOSITORY names the registry's
#                              tenir
#   TENIR_IMAGE_REPOSITORY     the repository of Tenir's image, for tenir onboard
#   TENIR_ONBOARD_WORK         where each run's folder goes
#                              [~/.cache/tenir-onboard-test]
#   TENIR_ONBOARD_LOGS         the run's logs [logs/ in the run's folder]
#   TENIR_ONBOARD_LIMIT        seconds before a run that is not kept stops [10800]
#   TENIR_ONBOARD_KEEP=1       keep what onboarding installed, and the
#                              stand-ins, after the run
#   TENIR_ONBOARD_STAND_INS    the script that makes the stand-ins
#                              [suite/onboard/stand-ins.sh]
#   TENIR_SUITE_BIN            the suite's binary, whose --check-logs passes the
#                              logs through the secret filter [built by cargo]
#   TENIR_ONBOARD_RUN          with --agent-from, the folder of the kept run
#   TENIR_ONBOARD_AGENT_REPOSITORY
#                              with --agent, where the sample images go
#                              [<registry>/team-<team>]
# and for `seed` alone:
#   TENIR_ONBOARD_RECORD       the record repository to make, as owner/name
set -uo pipefail
suite=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
root=$(cd "${suite}/.." && pwd)
# The agent part, which runs with --agent.
# shellcheck source=/dev/null
source "${suite}/onboard/agent.sh"
usage="usage: suite/onboard.sh --reset <owner>/<name> WHERE [--until <step>], or suite/onboard.sh seed WHERE,
where WHERE is --stand-ins, or (--kubeconfig <file> --context <name> | --stand-in-cluster) --registry <path> --registry-auth <file>
[--registry-read-auth <file>] [--registry-endpoint <url>] [--snapshot-endpoint <url> --snapshot-bucket <name> --snapshot-region <region>
--snapshot-keys <file>] [--image-credential-provider-config <path> --image-credential-provider-bin-dir <path>]
[--agent <dir> [--agent-from <step>]]"
mode="" reset="" until="" stand_ins="" stand_in_cluster=""
kubeconfig="" context="" registry="" registry_auth="" registry_read_auth="" registry_endpoint=""
snapshot_endpoint="" snapshot_bucket="" snapshot_region="" snapshot_keys=""
image_credential_provider_config="" image_credential_provider_bin_dir=""
# The Secret of the bucket's keys that the test makes, as the person makes
# it, and that the charter names.
snapshot_secret=tenir-snapshot-keys
bad() {
  echo "$1" >&2
  echo "${usage}" >&2
  exit 2
}
while (($# > 0)); do
  case "$1" in
  seed) [[ -z ${mode} ]] || bad "seed or --reset, once"; mode=seed; shift; continue ;;
  --stand-ins) stand_ins=1; shift; continue ;;
  --stand-in-cluster) stand_in_cluster=1; shift; continue ;;
  --reset | --until | --kubeconfig | --context | --registry | --registry-auth | --registry-read-auth | --registry-endpoint | \
    --snapshot-endpoint | --snapshot-bucket | --snapshot-region | --snapshot-keys | \
    --image-credential-provider-config | --image-credential-provider-bin-dir | --agent | --agent-from)
    (($# >= 2)) && [[ -n $2 ]] || bad "$1 takes a value"
    ;;
  *) bad "suite/onboard.sh does not take $1" ;;
  esac
  case "$1" in
  --reset) [[ -z ${mode} ]] || bad "seed or --reset, once"; mode=run reset=$2 ;;
  --until) until=$2 ;;
  --kubeconfig) kubeconfig=$2 ;;
  --context) context=$2 ;;
  --registry) registry=$2 ;;
  --registry-auth) registry_auth=$2 ;;
  --registry-read-auth) registry_read_auth=$2 ;;
  --registry-endpoint) registry_endpoint=$2 ;;
  --snapshot-endpoint) snapshot_endpoint=$2 ;;
  --snapshot-bucket) snapshot_bucket=$2 ;;
  --snapshot-region) snapshot_region=$2 ;;
  --snapshot-keys) snapshot_keys=$2 ;;
  --image-credential-provider-config) image_credential_provider_config=$2 ;;
  --image-credential-provider-bin-dir) image_credential_provider_bin_dir=$2 ;;
  --agent) agent_dir=$2 ;;
  --agent-from) agent_from=$2 ;;
  esac
  shift 2
done
# Without --reset, a run says what it would do to the record, and stops.
[[ -n ${mode} ]] || mode=run
[[ -z ${until} || ${mode} == run ]] || bad "--until is for a run"
[[ -z ${until} || ${until} =~ ^[a-z-]+$ ]] || bad "--until names a step of tenir onboard, not ${until}"
if [[ -n ${agent_dir}${agent_from} ]]; then
  [[ ${mode} == run ]] || bad "--agent is for a run"
  [[ -n ${agent_dir} ]] || bad "--agent-from goes with --agent <dir>"
  [[ -z ${until} ]] || bad "--agent goes on once the task is kept, and --until stops before: name one of them"
  [[ -z ${stand_ins} ]] || bad "--agent needs a registry that the cluster pulls from by its own name: not with --stand-ins"
  # shellcheck disable=SC2154 # agent_steps is suite/onboard/agent.sh's
  [[ -z ${agent_from} ]] || agent_step_number "${agent_from}" >/dev/null ||
    bad "--agent-from names a step of the agent part, one of: ${agent_steps[*]}"
  [[ -z ${agent_from} || -z ${stand_in_cluster} ]] ||
    bad "--agent-from goes on on the cluster the kept run used: name it with --kubeconfig and --context"
fi
given="${kubeconfig}${context}${registry}${registry_auth}${registry_read_auth}${registry_endpoint}${snapshot_endpoint}${snapshot_bucket}${snapshot_region}${snapshot_keys}${image_credential_provider_config}${image_credential_provider_bin_dir}"
if [[ -n ${stand_ins} ]]; then
  [[ -z ${given}${stand_in_cluster} ]] || bad "--stand-ins makes the cluster, the registry and the bucket: name none of them with it"
else
  [[ -z ${stand_in_cluster} || -z ${kubeconfig}${context} ]] ||
    bad "--stand-in-cluster makes the cluster: name no --kubeconfig and no --context with it"
  [[ -n ${stand_in_cluster} ]] || [[ -n ${kubeconfig} && -n ${context} ]] || bad "the cluster: --kubeconfig <file> and --context <name>, or --stand-ins"
  [[ -n ${registry} && -n ${registry_auth} ]] || bad "the registry: --registry <path> and --registry-auth <file>, or --stand-ins"
  snapshot="${snapshot_endpoint:+e}${snapshot_bucket:+b}${snapshot_region:+r}${snapshot_keys:+k}"
  [[ -z ${snapshot} || ${snapshot} == ebrk ]] ||
    bad "the bucket: --snapshot-endpoint, --snapshot-bucket, --snapshot-region and --snapshot-keys, all four or none"
  provider="${image_credential_provider_config:+c}${image_credential_provider_bin_dir:+b}"
  [[ -z ${provider} || ${provider} == cb ]] ||
    bad "the nodes' image credential provider: --image-credential-provider-config and --image-credential-provider-bin-dir, both or neither"
  if [[ -n ${stand_in_cluster} && -z ${provider} ]]; then
    image_credential_provider_config=/etc/srv/kubernetes/cri_auth_config.yaml
    image_credential_provider_bin_dir=/home/kubernetes/bin
  fi
fi
seed=${TENIR_ONBOARD_SEED:-}
seed=${seed%/}
work=${TENIR_ONBOARD_WORK:-${HOME}/.cache/tenir-onboard-test}
limit=${TENIR_ONBOARD_LIMIT:-10800}
keep=${TENIR_ONBOARD_KEEP:-}
# Going on from a step keeps the platform and the run's Tenir folder, as the
# run that kept them did, whatever TENIR_ONBOARD_KEEP says.
[[ -z ${agent_from} ]] || keep=1
stand_ins_script=${TENIR_ONBOARD_STAND_INS:-${suite}/onboard/stand-ins.sh}
[[ ${limit} =~ ^[1-9][0-9]*$ ]] || {
  echo "TENIR_ONBOARD_LIMIT is a number of seconds, not ${limit}" >&2
  exit 2
}
run=${work%/}/$(date -u +%Y%m%dT%H%M%SZ)
if [[ -n ${agent_from} ]]; then
  # The kept run's own folder, and a folder of logs of its own.
  run=${TENIR_ONBOARD_RUN:-}
  run=${run%/}
  [[ -n ${run} && -d ${run} ]] || {
    echo "NOT STARTED: --agent-from goes on in the folder of a kept run, which TENIR_ONBOARD_RUN names" >&2
    exit 2
  }
  logs=${TENIR_ONBOARD_LOGS:-${run}/logs-again-$(date -u +%Y%m%dT%H%M%SZ)}
elif [[ ${mode} == seed ]]; then
  logs=${run}/logs
else
  logs=${TENIR_ONBOARD_LOGS:-${run}/logs}
fi
mkdir -p "${run}" "${logs}" || exit 2
# No credential store is read, here or for the person: Docker's config is an
# empty folder of the run's own.
mkdir -p "${run}/docker" && chmod 700 "${run}/docker" || exit 2
export DOCKER_CONFIG=${run}/docker
unset DOCKER_CONTEXT
status=0
first_failure=""
typed=0
server=""
lifted=""
locked=""
sign_in_left=""
made_stand_ins=""
# What take_facts sets from the seed.
cluster="" record="" base="" ruleset="" slug="" made="" images=""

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

# The fresh machine's PATH: the install folder $1, and in $2 gh, before the
# system's own folders. Sets fresh.
fresh_path() {
  local found
  mkdir -p "$1" "$2" || return 1
  found=$(command -v gh) || stop "gh is needed, and it is not on the PATH"
  ln -sf "${found}" "$2/gh"
  fresh="$1:$2:/usr/bin:/bin:/usr/sbin:/sbin"
}

# The environment of what the person types, with Tenir's folder $1 and the
# kubeconfig $2. Sets person.
person_env() {
  local name
  person=(env -i "HOME=${HOME}" "PATH=${fresh}" "TENIR_HOME=$1" "KUBECONFIG=$2" "DOCKER_CONFIG=${DOCKER_CONFIG}")
  for name in USER LOGNAME SHELL TERM LANG LC_ALL TMPDIR \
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
kept = {"owner", "repository", "cluster", "team", "record", "ruleset-check",
        "verify-app", "verify-install", "tenir-app", "tenir-install", "gate"}
state = json.load(open(os.path.join(now, "onboard", cluster + ".json")))
done = state.get("done", {})
# The Docker that an onboarding chose, when Tenir still built the sample in it.
done.pop("docker", None)
undone = sorted(step for step in done if step not in kept)
state["done"] = {step: when for step, when in done.items() if step in kept}
# What the seed's onboarding chose or made of a cluster, a registry and a
# runner: the run brings its own, and an onboarding from before Tenir took
# the person's cluster made kind and the runner here.
for slot in ("kind", "runner", "keeper", "images"):
    state.pop(slot, None)
if isinstance(state.get("agreed"), dict):
    state["agreed"].pop("cluster", None)
if isinstance(state.get("chosen"), dict):
    for choice in ("context", "kubeconfig", "registry", "registryPort", "docker"):
        state["chosen"].pop(choice, None)
if isinstance(state.get("record"), dict):
    state["record"].pop("runnerLabel", None)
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

# What tenir onboard is given of the cluster, the registry and the bucket,
# as words of its command line. Sets where_args.
where_args() {
  where=(--kubeconfig "${kubeconfig}" --context "${context}" --registry "${registry}" --mirror "${registry}")
  [[ -z ${registry_read_auth} ]] || where+=(--read-secret tenir-registry-read)
  [[ -z ${registry_endpoint} ]] || where+=(--registry-endpoint "${registry_endpoint}")
  [[ -z ${snapshot_endpoint} ]] || where+=(--snapshot-setting "storage.snapshotLocation=s3://${snapshot_bucket}/" \
    --snapshot-setting "storage.bucketName=${snapshot_bucket}" --snapshot-plugin-env ATE_STORAGE_BACKEND=s3 \
    --snapshot-plugin-env "AWS_ENDPOINT_URL=${snapshot_endpoint}" --snapshot-plugin-env "AWS_REGION=${snapshot_region}" \
    --snapshot-plugin-env AWS_S3_USE_PATH_STYLE=true --snapshot-secret "${snapshot_secret}")
  [[ -z ${image_credential_provider_config} ]] || where+=(--image-credential-provider-config "${image_credential_provider_config}" \
    --image-credential-provider-bin-dir "${image_credential_provider_bin_dir}")
}

# The bucket's keys, in the Secret that the settings name, made in
# ate-system with kubectl before tenir onboard, as the person makes it: Tenir
# reads no key file. Applied, so that a run again finds it as it left it.
snapshot_secret_up() {
  [[ -n ${snapshot_keys} ]] || return 0
  local -a k=(kubectl --kubeconfig "${kubeconfig}" --context "${context}")
  local made
  if made=$("${k[@]}" create namespace ate-system --dry-run=client -o yaml) &&
    "${k[@]}" apply -f - <<<"${made}" >/dev/null &&
    made=$("${k[@]}" -n ate-system create secret generic "${snapshot_secret}" --from-env-file="${snapshot_keys}" --dry-run=client -o yaml) &&
    "${k[@]}" apply -f - <<<"${made}" >/dev/null; then
    pass "the bucket's keys are in the Secret ${snapshot_secret} in ate-system, made with kubectl"
  else
    fail "making the Secret ${snapshot_secret} in ate-system with kubectl"
    return 1
  fi
}

# A Docker configuration of the credentials' file $1, for kubectl and tenir
# copy-images: the file as it is, or one written from a <user>:<token> line,
# as $2 in the run's folder.
docker_config() {
  if python3 -c 'import json, sys; json.load(open(sys.argv[1]))' "$1" 2>/dev/null; then
    echo "$1"
    return
  fi
  local out=${run}/registry-$2.json
  (umask 077 && printf '{"auths":{"%s":{"auth":"%s"}}}' "${registry%%/*}" \
    "$(head -n 1 "$1" | tr -d '\r\n' | base64 | tr -d '\n')" >"${out}")
  echo "${out}"
}

# The registry's Secrets in tenir-system, made with kubectl from the
# credentials' files before tenir onboard, as the person makes them: Tenir
# reads no credential file and writes no Secret. Applied, so that a run
# again finds them as it left them.
registry_secrets_up() {
  local -a k=(kubectl --kubeconfig "${kubeconfig}" --context "${context}")
  local made name file
  if ! { made=$("${k[@]}" create namespace tenir-system --dry-run=client -o yaml) &&
    "${k[@]}" apply -f - <<<"${made}" >/dev/null; }; then
    fail "making the namespace tenir-system with kubectl"
    return 1
  fi
  for name in tenir-registry-push ${registry_read_auth:+tenir-registry-read}; do
    if [[ ${name} == tenir-registry-push ]]; then
      file=$(docker_config "${registry_auth}" push)
    else
      file=$(docker_config "${registry_read_auth}" read)
    fi
    if made=$("${k[@]}" -n tenir-system create secret generic "${name}" --type=kubernetes.io/dockerconfigjson \
      --from-file=.dockerconfigjson="${file}" --dry-run=client -o yaml) &&
      "${k[@]}" apply -f - <<<"${made}" >/dev/null; then
      pass "the registry's credentials are in the Secret ${name} in tenir-system, made with kubectl"
    else
      fail "making the Secret ${name} in tenir-system with kubectl"
      return 1
    fi
  done
}

# The release's images, copied into the registry with tenir copy-images
# before tenir onboard, as the person copies them: onboarding copies none,
# and the charter names the registry as the mirror the cluster pulls from.
images_up() {
  local -a copy=(copy-images --to "${registry}" --registry-config "$(docker_config "${registry_auth}" push)")
  [[ -z ${images} ]] || copy+=(--from-layouts "${images}")
  if "${person[@]}" "${run}/bin/tenir" "${copy[@]}" </dev/null >"${run}/copy-images.log" 2>&1; then
    pass "the release's images are in ${registry}, copied with tenir copy-images"
  else
    fail "tenir copy-images did not copy the release into ${registry}: ${run}/copy-images.log says why"
    return 1
  fi
}

# What the person makes before tenir onboard: the bucket's Secret, the
# registry's Secrets, and the release's images in the registry.
before_onboard() {
  snapshot_secret_up && registry_secrets_up && images_up
}

# tenir onboard as the person types it, until it ends or the limit is up.
# It prints into a file, which is read once a second, so that what it
# starts and leaves running holds nothing open here. Sets onboarded to its
# status.
onboard() {
  local raw=${run}/onboard.out timed_out="" shown=0 pid end
  local -a how
  if [[ -n ${until} ]]; then
    how=(--yes --until "${until}")
  else
    how=(--yes --approve "build,placement")
  fi
  where_args
  typed_onboard="tenir onboard ${how[*]} ${where[*]}"
  typed=$((typed + 1))
  say "the person types: ${typed_onboard}"
  : >"${raw}"
  : >"${logs}/onboard.log"
  "${person[@]}" "${run}/bin/tenir" onboard "${how[@]}" "${where[@]}" </dev/null >"${raw}" 2>&1 &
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
  local last goal=${until:-kept}
  last=$(tail -n 1 "${logs}/onboard.log" | cut -d' ' -f2-)
  if [[ -n ${timed_out} ]]; then
    fail "tenir onboard did not ${until:+do the step }${until:-keep the task} within $(took "${limit}"), and was stopped"
  elif [[ ${onboarded} == 2 ]]; then
    fail "tenir onboard ended with 2: it waits on a person: ${last}"
  elif [[ ${onboarded} == 64 ]]; then
    fail "tenir onboard ended with 64: it refused its command line: ${last}"
  elif [[ ${onboarded} != 0 ]]; then
    fail "tenir onboard ended with ${onboarded}: ${last}"
  elif [[ -z "$(field "${run}/home/onboard/${cluster}.json" "done.${goal}.at")" ]]; then
    fail "tenir onboard ended with 0, without the step ${goal} done: ${last}"
  elif [[ -n ${until} ]]; then
    pass "tenir onboard did the step ${until}, and was given no approval"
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
    elif [[ -z ${until} ]]; then
      fail "Tenir's app, ${bot}, opened no pull request on ${record} during the run"
    fi
  else
    fail "reading the pull requests of ${record}: $(tail -n 1 "${run}/gh.err")"
  fi
  kept=$(field "${run}/home/onboard/${cluster}.json" done.kept.at)
  [[ -z ${kept} ]] || kept_after="$(took $(($(epoch "${kept}") - start))) after the start"
}

# What onboarding installed on the cluster, taken off by tenir onboard
# itself. The cluster, the registry and the bucket stay: they are the
# person's, or the stand-ins, which the test takes down itself.
down() {
  if [[ -n ${agent_from} ]]; then
    say "what onboarding installed stays, as --agent-from keeps the platform it goes on on. To take it off:"
    say "  TENIR_HOME=${run}/home ${run}/bin/tenir onboard down --yes --kubeconfig ${kubeconfig} --context ${context}"
    return 0
  fi
  if [[ ${keep} == 1 ]]; then
    say "what onboarding installed stays, with TENIR_ONBOARD_KEEP=1. To take it off:"
    say "  TENIR_HOME=${run}/home ${run}/bin/tenir onboard down --yes --kubeconfig ${kubeconfig} --context ${context}"
    return 0
  fi
  if "${person[@]}" "${run}/bin/tenir" onboard down --yes --kubeconfig "${kubeconfig}" --context "${context}" \
    </dev/null >"${logs}/down.log" 2>&1; then
    pass "tenir onboard down took Tenir off the cluster: $(grep -m 1 '^Tenir ' "${logs}/down.log")"
  else
    fail "tenir onboard down did not take Tenir off the cluster: $(tail -n 1 "${logs}/down.log")"
  fi
}

# The stand-ins, made by suite/onboard/stand-ins.sh into the run's folder
# where/, and what they are as WHERE.
stand_ins_up() {
  say "the test makes the stand-ins: the kind cluster tenir-any-test, the registry tenir-any-registry and the S3 store tenir-any-s3"
  made_stand_ins=1
  if ! "${stand_ins_script}" up "${run}/where" >"${logs}/stand-ins.log" 2>&1; then
    fail "making the stand-ins: $(tail -n 1 "${logs}/stand-ins.log")"
    return 1
  fi
  local key value
  while IFS='=' read -r key value; do
    case "${key}" in
    kubeconfig | context | registry | registry_auth | registry_endpoint | snapshot_endpoint | snapshot_bucket | snapshot_region | snapshot_keys)
      printf -v "${key}" '%s' "${value}"
      ;;
    esac
  done <"${run}/where/stand-ins.env"
  pass "the stand-ins are up: ${context} in ${kubeconfig}, the registry ${registry}, the bucket ${snapshot_bucket} at ${snapshot_endpoint}"
}

# The kind cluster alone, made by the same script into the run's folder
# where/, with nodes that sign in to the registry.
stand_in_cluster_up() {
  say "the test makes the kind cluster tenir-any-test, whose nodes sign in to ${registry%%/*}"
  made_stand_ins=1
  if ! "${stand_ins_script}" cluster "${run}/where" --registry "${registry}" --registry-auth "${registry_read_auth:-${registry_auth}}" \
    --image-credential-provider-config "${image_credential_provider_config}" \
    --image-credential-provider-bin-dir "${image_credential_provider_bin_dir}" >"${logs}/stand-ins.log" 2>&1; then
    fail "making the cluster: $(tail -n 1 "${logs}/stand-ins.log")"
    return 1
  fi
  kubeconfig=$(sed -n 's/^kubeconfig=//p' "${run}/where/stand-ins.env")
  context=$(sed -n 's/^context=//p' "${run}/where/stand-ins.env")
  pass "the cluster is up: ${context} in ${kubeconfig}"
}

# shellcheck disable=SC2329 # cleanup runs it
stand_ins_down() {
  [[ -n ${made_stand_ins} ]] || return 0
  if [[ ${keep} == 1 ]]; then
    say "the stand-ins stay, with TENIR_ONBOARD_KEEP=1. To take them down: ${stand_ins_script} down ${run}/where"
    return 0
  fi
  if "${stand_ins_script}" down "${run}/where" >>"${logs}/stand-ins.log" 2>&1; then
    say "the stand-ins are down"
  else
    say "FAIL taking the stand-ins down: $(tail -n 1 "${logs}/stand-ins.log"); ${stand_ins_script} down removes them"
  fi
  made_stand_ins=""
}

# The files WHERE names, made absolute and checked: each there and
# readable, and a registry's credentials either a token or a Docker config
# with `auths` that names no credential store, which would read the
# keychain. None of them is printed.
check_where() {
  local name file
  for name in kubeconfig registry_auth registry_read_auth snapshot_keys; do
    file=${!name}
    [[ -n ${file} ]] || continue
    [[ -f ${file} && -r ${file} ]] || stop "--${name//_/-} ${file}: there is no file there that this user may read"
    file=$(cd "$(dirname "${file}")" && printf '%s/%s' "$(pwd)" "$(basename "${file}")")
    printf -v "${name}" '%s' "${file}"
  done
  for name in registry_auth registry_read_auth; do
    file=${!name}
    [[ -n ${file} ]] || continue
    python3 -I - "${file}" <<'EOF' || stop "--${name//_/-} ${file}: a Docker config there needs \"auths\", and no credsStore or credHelpers"
import json, sys
try:
    config = json.load(open(sys.argv[1]))
except ValueError:
    sys.exit(0)  # a token
ok = isinstance(config, dict) and isinstance(config.get("auths"), dict) and config["auths"]
sys.exit(0 if ok and not config.get("credsStore") and not config.get("credHelpers") else 1)
EOF
  done
}

# The OCI layouts in TENIR_ONBOARD_IMAGES, as tenir copy-images reads them
# with --from-layouts. Tenir's own image then comes from the registry it
# goes to, which is where the record's gate pulls it. Sets images.
take_images() {
  local dir=${TENIR_ONBOARD_IMAGES%/}
  [[ -d ${dir} ]] || stop "TENIR_ONBOARD_IMAGES names no folder: ${dir}"
  images=$(cd "${dir}" && pwd)
}

# The sample images that --agent names, checked before anything changes,
# and the tools the agent part needs. Sets agent_dir to the folder's path.
take_agent() {
  local wrong tool
  [[ -d ${agent_dir} ]] || stop "--agent ${agent_dir}: there is no folder there"
  agent_dir=$(cd "${agent_dir}" && pwd)
  wrong=$(agent_check_layouts "${agent_dir}") ||
    stop "--agent ${agent_dir}: ${wrong}: the workflow sample-images keeps the three, and gh run download <run> -n sample-images -D <dir> fetches them"
  for tool in crane kubectl; do
    command -v "${tool}" >/dev/null || stop "${tool} is needed with --agent, and it is not on the PATH"
  done
  # The team the caller image calls is the run's: the seed's, or the kept
  # run's with --agent-from.
  local state=${seed}/onboard/${cluster}.json team
  [[ -z ${agent_from} ]] || state=${TENIR_ONBOARD_RUN%/}/home/onboard/${cluster}.json
  team=$(field "${state}" chosen.team)
  if wrong=$(caller_team_wrong "${agent_dir}" "${team:-growth}"); then
    stop "--agent ${agent_dir}: ${wrong}"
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
  # The agent part's copy of the registry's push credentials, for crane.
  rm -rf "${run}/agent/crane-docker"
  if [[ -s ${run}/onboard.pid && ! -e ${run}/onboard.ended ]]; then
    kill -TERM "$(cat "${run}/onboard.pid")" 2>/dev/null
  fi
  if [[ ${mode} == run && -d ${run}/home ]]; then
    keep_sign_in
    # The run's copy goes, unless the cluster stays or a sign-in is in it.
    [[ ${keep} == 1 || -n ${sign_in_left} ]] || rm -rf "${run:?}/home"
  fi
  [[ -z ${locked} ]] || rmdir "${seed}/onboard-test.lock" 2>/dev/null
  stand_ins_down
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

for tool in curl python3 gh; do
  command -v "${tool}" >/dev/null || stop "${tool} is needed, and it is not on the PATH"
done
if [[ -n ${stand_ins}${stand_in_cluster} ]]; then
  command -v docker >/dev/null || stop "docker makes the stand-ins, and it is not on the PATH"
  docker info >/dev/null 2>"${run}/docker.err" || stop "Docker does not answer: $(tail -n 1 "${run}/docker.err")"
fi
gh api user >"${run}/user.json" 2>"${run}/gh.err" || stop "gh is not signed in: $(tail -n 1 "${run}/gh.err")"

if [[ ${mode} == seed ]]; then
  record=${TENIR_ONBOARD_RECORD:-}
  cluster=${TENIR_ONBOARD_CLUSTER:-onboard-test}
  [[ -n ${seed} ]] || stop "TENIR_ONBOARD_SEED names the folder to make the seed in"
  [[ ${record} =~ ^[A-Za-z0-9-]+/[A-Za-z0-9._-]+$ ]] || stop "TENIR_ONBOARD_RECORD names the record repository to make, as owner/name"
  [[ ! -e "${seed}/onboard" ]] || stop "${seed} holds an onboarding already: set TENIR_ONBOARD_SEED to another folder"
  check_where
  release
  if ! { mkdir -p "${seed}" && chmod 700 "${seed}"; }; then stop "making ${seed}"; fi
  [[ -z ${stand_ins} ]] || stand_ins_up || exit 1
  [[ -z ${stand_in_cluster} ]] || stand_in_cluster_up || exit 1
  fresh_path "${run}/bin" "${run}/tools"
  person_env "${seed}" "${kubeconfig}"
  line "${run}/bin" || exit 1
  before_onboard || exit 1
  where_args
  say "tenir onboard, until the gate is set up: answer what it asks, and click through GitHub's pages"
  "${person[@]}" "${run}/bin/tenir" onboard --cluster "${cluster}" --owner "${record%%/*}" \
    --repository "${record#*/}" --until gate "${where[@]}" || {
    fail "tenir onboard --until gate did not end with 0"
    exit 1
  }
  "${person[@]}" "${run}/bin/tenir" onboard down --yes --kubeconfig "${kubeconfig}" --context "${context}" </dev/null || {
    fail "tenir onboard down did not take Tenir off the cluster"
    exit 1
  }
  facts=$(seed_facts "${seed}" "${cluster}") || {
    fail "the seed is not whole: ${facts}"
    exit 1
  }
  take_facts "${facts}"
  pass "the seed is in ${seed}: ${record} with its gate, from its first commit ${base:0:7}, and Tenir taken off the cluster"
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
check_where
[[ -z ${TENIR_ONBOARD_IMAGES:-} ]] || take_images
[[ -z ${agent_dir} ]] || take_agent
[[ -n ${reset} || -n ${agent_from} ]] ||
  stop "a run moves main of ${record}, the seed's record, back to its first commit ${base:0:7}, with its ruleset lifted meanwhile: run suite/onboard.sh --reset ${record} to agree"
[[ -z ${reset} || ${reset} == "${record}" ]] || stop "--reset ${reset}: the seed's record is ${record}, and a run resets that one alone"
if [[ -n ${agent_from} ]]; then
  [[ -x ${run}/bin/tenir && -n "$(field "${run}/home/onboard/${cluster}.json" done.kept.at)" ]] ||
    stop "TENIR_ONBOARD_RUN ${run}: no run that kept the task on ${cluster} is there, with its tenir and its Tenir folder: --agent-from goes on from one that TENIR_ONBOARD_KEEP=1 kept"
fi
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
undone=""
if [[ -n ${agent_from} ]]; then
  # The kept run's install and Tenir folder, as they are.
  version=$("${run}/bin/tenir" --version 2>/dev/null)
  version=${version#tenir }
  fresh_path "${run}/bin" "${run}/tools"
else
  release
  fresh_path "${run}/bin" "${run}/tools"
  copied=$(copy_seed "${made}" "${seed}" "${run}/home" "${cluster}") ||
    stop "the seed's onboarding names files that are not there: $(sed -n 's/^missing //p' <<<"${copied}" | tr '\n' ' ')"
  undone=$(sed -n 's/^undone //p' <<<"${copied}")
fi
others=""
IFS=: read -r -a fresh_dirs <<<"${fresh}"
for tool in docker kind kubectl crane jq go cargo; do
  for dir in "${fresh_dirs[@]}"; do
    if [[ -x "${dir}/${tool}" ]]; then
      others="${others} ${tool}"
      break
    fi
  done
done

say "the onboarding test of tenir ${version}, on ${record} and the cluster ${cluster}${stand_ins:+ on stand-ins}${stand_in_cluster:+ on a kind cluster that the test makes}${until:+, until the step ${until}}${agent_dir:+, then the agent part}${agent_from:+ again from the step ${agent_from}, on the platform kept}, in ${run}"
[[ -z ${undone} ]] || say "the seed's steps after the gate are done again: ${undone}"
[[ ${enforcement} == active ]] ||
  say "the ruleset tenir-gate of ${record} is ${enforcement:-unknown} now, as a run stopped while it was lifted leaves it: this run turns it on again"
[[ -z ${stand_ins} ]] || stand_ins_up
[[ -z ${stand_in_cluster} ]] || stand_in_cluster_up
[[ -z ${images} ]] || export TENIR_IMAGE_REPOSITORY=${registry}/tenir
person_env "${run}/home" "${kubeconfig}"
task_kept=""
if [[ -n ${agent_from} ]]; then
  # Nothing is reset, installed or onboarded: the kept run's platform goes
  # on from the step asked.
  read -r start start_iso < <(date -u '+%s %Y-%m-%dT%H:%M:%SZ')
  task_kept=1
  kept_after="in the run kept in ${run}"
  agent_part
  down
else
  ((status != 0)) || reset_record
  if ((status == 0)); then
    read -r start start_iso < <(date -u '+%s %Y-%m-%dT%H:%M:%SZ')
    if line "${run}/bin" && before_onboard; then
      onboard
      measure
      if [[ -n ${agent_dir} && -z ${until} ]]; then
        task_kept=$(field "${run}/home/onboard/${cluster}.json" done.kept.at)
        [[ -z ${task_kept} ]] || agent_part
      fi
      down
    fi
  fi
fi

{
  echo "the onboarding test of tenir ${version} on ${record}, started ${start_iso:-never}"
  echo "commands typed: ${typed}"
  [[ -z ${typed_line:-} ]] || echo "  ${typed_line}"
  [[ -z ${typed_onboard:-} ]] || echo "  ${typed_onboard}"
  echo "set by the test: TENIR_INSTALL_DIR=${run}/bin, TENIR_HOME=${run}/home, KUBECONFIG=${kubeconfig:-none}, an empty DOCKER_CONFIG"
  echo "the cluster, the registry and the bucket: ${stand_ins:+the stand-ins, }${stand_in_cluster:+a kind cluster that the test made, }${context:-none} in ${kubeconfig:-none}, ${registry:-none}, ${snapshot_bucket:-no bucket}${snapshot_endpoint:+ at ${snapshot_endpoint}}"
  echo "Tenir's image repository: ${TENIR_IMAGE_REPOSITORY:-as the release names it}"
  echo "the fresh PATH holds, besides gh:${others:- none of docker, kind, kubectl, crane, jq, go and cargo}"
  echo "Tenir's first pull request: ${first_pr:-none}"
  echo "kept: ${kept_after:-no}"
  [[ -z ${agent_dir} ]] || agent_summary | log_safe
  if ((status != 0)) && [[ -n ${until} ]]; then
    echo "result: ${until} not done: ${first_failure}"
  elif [[ -n ${agent_dir} && -n ${task_kept} && -n ${agent_first_failure} ]]; then
    echo "result: kept, and the agent part failed at ${agent_first_failure}"
  elif ((status != 0)); then
    echo "result: not kept: ${first_failure}"
  elif [[ -n ${until} ]]; then
    echo "result: ${until} done"
  elif [[ -n ${agent_dir} ]]; then
    echo "result: kept, and the agent kept and called"
  else
    echo "result: kept"
  fi
} >"${logs}/summary.txt"
sed 's/^/  /' "${logs}/summary.txt"
if "${checker}" --check-logs "${logs}" >"${run}/check-logs.txt" 2>&1; then
  pass "the logs passed the secret filter: ${logs}"
else
  fail "the logs did not pass the secret filter: $(tail -n 1 "${run}/check-logs.txt")"
fi
exit "${status}"
