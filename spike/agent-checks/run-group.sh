#!/usr/bin/env bash
# run-group.sh <group>: the checks of one group, each with its own log and
# exit status. A check that fails does not stop the next one.
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "${here}/lib.sh"
group="${1:?group}"
list=$(jq -r --arg g "${group}" '.[$g][]' "${here}/groups.json" | tr '\n' ' ')
only="${SPIKE_ONLY:-}"
for c in ${list}; do
  if [[ -n "${only}" && " ${only} " != *" ${c} "* ]]; then
    echo "skipping ${c}: not in ONLY"
    continue
  fi
  script=$(ls "${here}/checks/${c}"-*.sh 2>/dev/null | head -n 1)
  [[ -n "${script}" ]] || { echo "no script for ${c}"; continue; }
  export CHECK_LOG="${OUT}/${c}.log"
  : >"${CHECK_LOG}"
  start=$(date +%s)
  timeout "${CHECK_TIMEOUT:-3000}" bash "${script}"
  status=$?
  printf '%s %s exit=%s seconds=%s\n' "$(date -u +%H:%M:%S)" "${c}" "${status}" "$(($(date +%s) - start))" | tee -a "${OUT}/checks-status.txt"
  # What a check leaves running takes room from the next: its actors go.
  kate get actors -A 2>/dev/null | awk 'NR > 1 && $1 ~ /^(c[0-9]+|team-[a-z]|growth|support)$/ {print $1, $2}' | while read -r as name; do
    kate delete actor "${name}" -a "${as}" >/dev/null 2>&1
  done
  sleep 3
done
