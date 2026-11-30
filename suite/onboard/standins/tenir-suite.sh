#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# A stand-in of the suite's binary, for suite/onboard/check.sh: --check-logs
# alone, which fails on a GitHub token's shape in the logs, as Tenir's
# secret filter does, and notes each call in checker.log. The check writes
# `standin`, the case's folder, in above this text.
set -uo pipefail
standin=${standin:?the folder of the case}
echo "argv: $*" >>"${standin}/checker.log"
if [ "${1:-}" != --check-logs ] || [ ! -d "${2:-}" ]; then
  echo "usage: tenir-suite --check-logs <dir>" >&2
  exit 2
fi
if found=$(grep -rlE 'gh[opsu]_[A-Za-z0-9]{36}' "$2"); then
  echo "found a GitHub token in ${found}"
  exit 1
fi
echo "no secret in the logs under $2"
