#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# What this machine is, as one line of JSON: its name, which is $1, its CPUs
# and its memory in GiB. suite/acceptance/groups.yaml says what a group of
# the acceptance needs.
set -euo pipefail
name="${1:?usage: machine.sh <name>}"
if [[ -r /proc/meminfo ]]; then
  cpus="$(nproc)"
  memory="$(awk '$1 == "MemTotal:" { printf "%.1f", $2 / 1048576 }' /proc/meminfo)"
else
  cpus="$(sysctl -n hw.ncpu)"
  memory="$(sysctl -n hw.memsize | awk '{ printf "%.1f", $1 / 1073741824 }')"
fi
jq -cn --arg name "${name}" --argjson cpus "${cpus}" --argjson memory "${memory}" \
  '{name: $name, cpus: $cpus, memoryGiB: $memory}'
