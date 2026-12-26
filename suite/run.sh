#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Brings the suite's cluster up, runs the scenarios named on the command
# line, or all of them, and takes the cluster down again. With
# TENIR_SUITE_REUSE set it uses the cluster that is already up and leaves it;
# with TENIR_SUITE_KEEP set it leaves the cluster it made.
#
# The scenarios whose names start with `model-` have a cluster of their own
# kind, with nothing for agents (suite/cluster/models-up.sh), so a run names
# them alone. A run that names nothing leaves them out: Tenir ships with
# models off, and model-first, model-refused and model-switch ask for a
# checkout that suite/cluster/models-on.sh has changed. Whatever is named with
# them then runs with models on too. Each of them starts on an empty cluster,
# so several in one run get one each, after the other: what was built and the
# registry with its images are used again.
#
# The scenarios whose names start with `service-` run in the same way, alone
# and one after another, on a plain cluster of three nodes
# (suite/cluster/services-up.sh). Tenir ships with services off too.
set -euo pipefail

suite="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
export TENIR_SUITE_WORK="${TENIR_SUITE_WORK:-${suite}/.tmp}"
export TENIR_SUITE_CLUSTER="${TENIR_SUITE_CLUSTER:-tenir-suite}"
export TENIR_SUITE_CONTEXT="kind-${TENIR_SUITE_CLUSTER}"

# The kind of cluster that the names ask for.
of=
for name in "$@"; do
  case "${name}" in
    model-*) asks=models ;;
    service-*) asks=services ;;
    *) asks=all ;;
  esac
  if [[ -n "${of}" && "${of}" != "${asks}" ]]; then
    echo "The scenarios of models, and those of services, run on clusters of their own, without Agent Substrate: name either in a run of their own." >&2
    exit 64
  fi
  of="${asks}"
done
case "${of}" in
  models) up="${suite}/cluster/models-up.sh" ;;
  services) up="${suite}/cluster/services-up.sh" ;;
  *) up="${suite}/cluster/up.sh" ;;
esac
# Neither kind judges how fast or how small Tenir's binary is.
if [[ "${of}" == models || "${of}" == services ]]; then
  export TENIR_SUITE_QUICK_IMAGE=1
fi

if [[ -z "${TENIR_SUITE_REUSE:-}" ]]; then
  "${up}"
fi
# service-cluster asks nothing of Tenir, so on its own it builds none.
tenir=(-p tenir)
if [[ "$*" == service-cluster ]]; then
  tenir=()
else
  TENIR_SUITE_IMAGE="$("${suite}/cluster/image.sh")"
  export TENIR_SUITE_IMAGE
fi
if [[ "${of}" == models ]]; then
  TENIR_SUITE_ENGINE="$("${suite}/cluster/models-engine.sh")"
  export TENIR_SUITE_ENGINE
fi
# The suite runs the keeper in its own process, so both are built with
# optimisations: the suite profile, in the workspace's Cargo.toml.
cargo build --quiet --locked --profile suite ${tenir[@]+"${tenir[@]}"} -p tenir-suite
target="$(cargo metadata --format-version 1 --no-deps --quiet | grep -o '"target_directory":"[^"]*"' | cut -d'"' -f4)"
export TENIR_SUITE_TENIR="${target}/suite/tenir"
status=0
if [[ "${of}" == models || "${of}" == services ]] && (($# > 1)) && [[ -z "${TENIR_SUITE_REUSE:-}" ]]; then
  first=1
  for name in "$@"; do
    if [[ -z "${first}" ]]; then
      "${suite}/cluster/down.sh"
      "${up}"
    fi
    first=
    code=0
    "${target}/suite/tenir-suite" "${name}" || code=$?
    # As the suite does within one run: a scenario that failed is the news,
    # and one that could not run here (3) is only when none failed.
    if ((code != 0 && (status == 0 || status == 3))); then status="${code}"; fi
  done
else
  "${target}/suite/tenir-suite" "$@" || status=$?
fi
if [[ -z "${TENIR_SUITE_REUSE:-}" && -z "${TENIR_SUITE_KEEP:-}" ]]; then
  "${suite}/cluster/down.sh"
fi
exit "${status}"
