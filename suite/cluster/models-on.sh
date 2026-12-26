#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Turns models on in this checkout, for the scenarios of models that go
# through the gate and the keeper. Tenir ships with models off, and whether it
# serves them is one line of its code, which no setting, feature or variable
# reaches. So this changes that line before anything is built, and fails when
# the line is not the one it knows. Nobody commits the result:
# `git checkout crates/tenir-charter/src/models.rs` takes it back.
# TENIR_TEST_MODELS is no way around it: in a debug build of the command line
# alone, it opens `tenir onboard` and `tenir init` with `--for models` to this
# repository's tests, and neither the gate nor the keeper reads it.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
file=crates/tenir-charter/src/models.rs
off='pub const SERVED: bool = false;'
on='pub const SERVED: bool = true;'
cd "${root}"

lines="$(grep -c 'const SERVED' "${file}" || true)"
if [[ "${lines}" == 1 ]] && grep -qxF "${on}" "${file}"; then
  echo "MODELS ARE ON in this checkout already: ${file} says \"${on}\""
  exit 0
fi
if [[ "${lines}" != 1 ]] || ! grep -qxF "${off}" "${file}"; then
  echo "${file} does not have the one line \"${off}\", so models are not turned on. What it has:" >&2
  grep -n 'SERVED' "${file}" >&2 || true
  exit 1
fi
sed "s/^${off}\$/${on}/" "${file}" >"${file}.on"
cat "${file}.on" >"${file}"
rm "${file}.on"
grep -qxF "${on}" "${file}"
echo "MODELS ARE ON in this checkout alone, and not in what Tenir ships: ${file} now says \"${on}\""
