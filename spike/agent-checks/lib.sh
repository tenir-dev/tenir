#!/usr/bin/env bash
# Helpers for the cluster checks. Sourced, never run. Nothing here exits the
# shell: a check that fails keeps its log and says so.
SPIKE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SPIKE}/../.." && pwd)"
export TENIR_SUITE_WORK="${TENIR_SUITE_WORK:-${ROOT}/suite/.tmp}"
export KUBECONFIG="${KUBECONFIG:-${TENIR_SUITE_WORK}/kubeconfig}"
OUT="${SPIKE_OUT:-${SPIKE}/out}"
mkdir -p "${OUT}"
# Image references the workflow's build step wrote.
# shellcheck disable=SC1091
[[ -f "${OUT}/images.env" ]] && source "${OUT}/images.env"

# The log of the check that is running.
CHECK_LOG="${CHECK_LOG:-${OUT}/spike.log}"

stamp() { date -u +%H:%M:%S.%3N; }
now_ms() { date +%s%3N; }
log() { printf '%s %s\n' "$(stamp)" "$*" | tee -a "${CHECK_LOG}"; }
# A heading for a step of a check.
step() { printf '\n%s ==== %s\n' "$(stamp)" "$*" | tee -a "${CHECK_LOG}"; }
# The measured numbers of a check, one per line, in a form the note can quote.
result() { printf '%s RESULT %s\n' "$(stamp)" "$*" | tee -a "${CHECK_LOG}" >>"${OUT}/results.txt"; }
# Runs a command, logs it and its output, and returns its status.
run() {
  printf '%s $ %s\n' "$(stamp)" "$*" | tee -a "${CHECK_LOG}"
  local status
  "$@" 2>&1 | tee -a "${CHECK_LOG}"
  status=${PIPESTATUS[0]}
  [[ "${status}" == 0 ]] || printf '%s (exit %s)\n' "$(stamp)" "${status}" | tee -a "${CHECK_LOG}"
  return "${status}"
}
# The same, with the output on stdout too and no echo of it in the log.
quiet() { "$@" 2>>"${CHECK_LOG}"; }

# What a check found, in a word: verdict C1 yes|no|partly "what it means".
verdict() { printf '%s VERDICT %s\n' "$(stamp)" "$*" | tee -a "${CHECK_LOG}" >>"${OUT}/results.txt"; }

# In the toolbox pod.
tb() { kubectl -n spike exec toolbox -- "$@"; }
kate() { tb kate "$@"; }
# kate with standard input passed on (for -f -).
kate_in() { kubectl -n spike exec -i toolbox -- kate "$@"; }
# Milliseconds a command takes inside the toolbox, and its exit code: "<ms> <rc>".
# The command is one string, run by sh.
ms_in_pod() { tb sh -c "s=\$(date +%s%3N); $1 >/tmp/last.out 2>&1; rc=\$?; e=\$(date +%s%3N); echo \$((e-s)) \$rc"; }
# A request through the router: viarouter <atespace/actor> <path> [curl args].
# The last line of its output is "<status> <total seconds> <first byte seconds>".
via() { tb viarouter "$@"; }

# until_200 <atespace/actor> [path]: "<ms until 200> <requests> <last status line>", in the toolbox.
until_200() { tb until200 "$@"; }

# The seconds between two millisecond stamps, to the millisecond.
secs() { awk -v a="$1" -v b="$2" 'BEGIN { printf "%.3f", (b - a) / 1000 }'; }

# Waits for a command to succeed: wait_for <seconds> <description> <command...>
wait_for() {
  local limit=$1 what=$2 start now
  shift 2
  start=$(date +%s)
  now=${start}
  while ! "$@" >/dev/null 2>&1; do
    now=$(date +%s)
    if ((now - start >= limit)); then
      log "gave up waiting for ${what} after ${limit}s"
      return 1
    fi
    sleep 1
  done
  log "${what} after $((now - start))s"
}

# The state of an actor: "ACTOR_STATE_RUNNING" and so on.
actor_state() { # atespace actor
  kate get actor "$2" -a "$1" -o json 2>/dev/null | jq -r '.status.state // empty'
}

# A template for the sample agent. template_yaml <atespace> <name> <image> [keep: yes|no] [cpu] [mem bytes] [env json array] [selector label]
template_yaml() {
  local atespace=$1 name=$2 image=$3 keep=${4:-yes} cpu=${5:-250} mem=${6:-268435456} env=${7:-[]} sel=${8:-}
  local volumes='[{"name":"trust","systemInfo":{"dataSources":[{"trustBundle":{"names":["egress-mitm.ate.dev","system-roots.ate.dev"],"path":"bundle.pem"}}]}}]'
  local mounts='[{"name":"trust","mountPath":"/run/ate/trust"}]'
  if [[ "${keep}" == yes ]]; then
    volumes=$(jq -c '. + [{"name":"keep-0","durableDir":{}}]' <<<"${volumes}")
    mounts=$(jq -c '. + [{"name":"keep-0","mountPath":"/data"}]' <<<"${mounts}")
  fi
  jq -n --arg a "${atespace}" --arg n "${name}" --arg i "${image}" --argjson cpu "${cpu}" --argjson mem "${mem}" \
    --argjson env "${env}" --argjson vols "${volumes}" --argjson mounts "${mounts}" --arg sel "${sel}" '
    { metadata: { atespace: $a, name: $n },
      containers: [ { name: "agent", image: $i,
        env: ([ { name: "PORT", value: "80" }, { name: "SSL_CERT_FILE", value: "/run/ate/trust/bundle.pem" } ] + $env),
        wakeupProbe: { httpGet: { path: "/healthz", port: 80 }, timeoutSeconds: 30 },
        volumeMounts: $mounts } ],
      volumes: $vols,
      snapshotConfig: { preferredFidelity: "SNAPSHOT_FIDELITY_VOLUMES",
                        goldenSnapshotConfig: { mode: "GOLDEN_SNAPSHOT_MODE_DISABLED" } },
      resources: { limits: { cpuMillicores: $cpu, memoryBytes: $mem } } }
    + (if $sel != "" then { workerSelector: { matchLabels: { workload: $sel } } } else {} end)'
}

# fetch_any <actor ref> <path after the host, with its query encoded> <extra query> <host...>:
# the sample agent calls https://<host><path> for each host in turn, through the
# egress gateway, until one answers. Logs each try; prints the JSON of the first
# answer with status 200, or of the last try.
fetch_any() {
  local ref=$1 path=$2 extra=$3 host out
  shift 3
  # A new actor's first request outlasts the router's wait (503 "still resuming"): start it first.
  until_200 "${ref}" /healthz >/dev/null 2>&1
  for host in "$@"; do
    out=$(MAXTIME=90 via "${ref}" "/fetch?url=https://${host}${path}&header=Authorization&value=Bearer%20placeholder&h=User-Agent:Mozilla/5.0${extra}" | head -n 1)
    log "  fetch https://${host}${path}: ${out:0:260}" >&2
    if [[ "$(jq -r '.status // empty' <<<"${out}" 2>/dev/null)" == 200 ]]; then printf '%s\n' "${out}"; return 0; fi
  done
  printf '%s\n' "${out}"
}

# Puts a file into the toolbox: put <local file> <path in the toolbox>.
put() { kubectl -n spike exec -i toolbox -- sh -c "cat > $2" <"$1"; }

# Makes a template and an actor of the sample image and waits for nothing.
# make_actor <atespace> <actor> <template>   (the template exists already)
make_actor() { kate create actor "$2" --template="$3" -a "$1"; }

# Dumps what a failed or finished check leaves behind.
snapshot_cluster() { # <label>
  local d="${OUT}/cluster-$1"
  mkdir -p "${d}"
  kubectl get pods -A -o wide >"${d}/pods.txt" 2>&1
  kubectl get events -A --sort-by=.lastTimestamp >"${d}/events.txt" 2>&1
  kubectl -n ate-system get pods -o wide >"${d}/ate-system.txt" 2>&1
  kate get actors -A >"${d}/actors.txt" 2>&1
  kate get workers >"${d}/workers.txt" 2>&1
}
