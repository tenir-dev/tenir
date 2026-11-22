#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# The workspace's tests with the clock moved to a later moment, so that a test
# whose result depends on the day it runs fails before that day comes.
#
#   suite/clock.sh 2027-06-01        the tests' clock starts there and runs on
#   suite/clock.sh "1 year"          a year from now, as GNU date reads it
#
# Linux with libfaketime and jq only. libfaketime moves the clock of the tests
# and of every program they start, git among them. The tests are built on the
# real clock, and cargo never runs under the moved one: each test binary runs
# on its own, from its package's directory as cargo runs it, with a time
# limit, so that a test that hangs names itself. Monotonic clocks are left
# alone, so timers and time limits behave as they do on any day.
set -euo pipefail

at=${1:?usage: suite/clock.sh <moment, as GNU date -d reads it>}
start=$(TZ=UTC date -d "${at}" '+%Y-%m-%d %H:%M:%S')
limit=${TENIR_CLOCK_LIMIT:-600}
lib=""
for candidate in /usr/lib/*/faketime/libfaketime.so.1 /usr/lib/faketime/libfaketime.so.1; do
  if [[ -f "${candidate}" ]]; then
    lib=${candidate}
    break
  fi
done
if [[ -z "${lib}" ]]; then
  echo "libfaketime is not installed: apt-get install libfaketime" >&2
  exit 1
fi

# Every test binary of the workspace, with the directory of its package.
binaries=$(cargo test --workspace --no-run --message-format=json \
  | jq -r 'select(.reason == "compiler-artifact" and .profile.test == true and .executable != null)
           | "\(.manifest_path | sub("/Cargo.toml$"; ""))\t\(.target.name)\t\(.executable)"')

moved() {
  TZ=UTC LD_PRELOAD="${lib}" FAKETIME="@${start}" FAKETIME_DONT_FAKE_MONOTONIC=1 "$@"
}

# The moved clock has to be the one the tests and git read: a run whose clock
# did not move proves nothing.
seen=$(moved date -u '+%Y-%m-%d')
if [[ "${seen}" != "${start%% *}" ]]; then
  echo "the clock did not move: date reads ${seen}, not ${start%% *}" >&2
  exit 1
fi
echo "the tests' clock starts at ${start} UTC"

failed=0
run() {
  local dir=$1 name=$2 binary=$3
  shift 3
  echo "== ${name} (${dir##*/})"
  if (cd "${dir}" && CARGO_MANIFEST_DIR="${dir}" moved timeout "${limit}" "${binary}" "$@"); then
    return 0
  fi
  echo "FAILED ${name} (${dir##*/})" >&2
  failed=1
}

# The clock check first, then every test binary.
while IFS=$'\t' read -r dir name binary; do
  if [[ "${name}" == clock && "${dir}" == */tenir-record ]]; then
    TENIR_TEST_CLOCK_FROM="${start/ /T}Z" run "${dir}" "${name}" "${binary}" --ignored
  fi
done <<<"${binaries}"
while IFS=$'\t' read -r dir name binary; do
  run "${dir}" "${name}" "${binary}"
  # The registry's tests too, when there is one, as ci.yml runs them.
  if [[ -n "${TENIR_TEST_REGISTRY:-}" && "${dir}" == */tenir-oci ]]; then
    run "${dir}" "${name}" "${binary}" --ignored
  fi
done <<<"${binaries}"
exit "${failed}"
