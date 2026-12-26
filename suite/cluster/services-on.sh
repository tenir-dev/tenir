#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Turns services on in this checkout, for the scenarios that take a service
# through the gate. This lifts the one refusal of every service, and no more:
# the gate has no rules yet for the list `services` of a platform file, so a
# service cannot be placed. Tenir ships with services off, and whether it runs
# them is one line of its code, which no setting, feature or variable
# reaches. So this changes that line before anything is built, and fails when
# the line is not the one it knows. Nobody commits the result:
# `git checkout crates/tenir-charter/src/services.rs` takes it back.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
file=crates/tenir-charter/src/services.rs
off='pub const SERVED: bool = false;'
on='pub const SERVED: bool = true;'
cd "${root}"

lines="$(grep -c 'const SERVED' "${file}" || true)"
if [[ "${lines}" == 1 ]] && grep -qxF "${on}" "${file}"; then
  echo "SERVICES ARE ON in this checkout already: ${file} says \"${on}\""
  exit 0
fi
if [[ "${lines}" != 1 ]] || ! grep -qxF "${off}" "${file}"; then
  echo "${file} does not have the one line \"${off}\", so services are not turned on. What it has:" >&2
  grep -n 'SERVED' "${file}" >&2 || true
  exit 1
fi
sed "s/^${off}\$/${on}/" "${file}" >"${file}.on"
cat "${file}.on" >"${file}"
rm "${file}.on"
grep -qxF "${on}" "${file}"
echo "SERVICES ARE ON in this checkout alone, and not in what Tenir ships: ${file} now says \"${on}\""
