#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# What the machines of an acceptance on GitHub left, for the table: each
# group's results, the machines that were looked at, and the run's jobs with
# their times. Outside that run, it waits until the run has ended.
# usage: suite/acceptance/github.sh <run of the suite workflow> <dir>
set -euo pipefail
run="${1:?the run of the suite workflow}"
dir="${2:?the directory the results go to}"
repository="${GITHUB_REPOSITORY:-tenir-dev/tenir}"
if [[ "${run}" != "${GITHUB_RUN_ID:-}" ]]; then
  until [[ "$(gh run view "${run}" --repo "${repository}" --json status -q .status)" == completed ]]; do
    echo "waiting for the acceptance on GitHub, run ${run}"
    sleep 60
  done
fi
for left in machine results; do
  # A run that stopped early left none: the table says so for each check.
  gh run download "${run}" --repo "${repository}" --pattern "${left}-*" --dir "${dir}/${left}" \
    || echo "run ${run} left no ${left}"
done
gh api --paginate "repos/${repository}/actions/runs/${run}/jobs?filter=all&per_page=100" \
  --jq '.jobs[] | {started_at, completed_at, conclusion}' | jq -s . > "${dir}/jobs.json"
