#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# A stand-in of kind, for suite/onboard/check.sh, which makes no cluster:
# `create cluster` writes a kubeconfig and keeps the config it was given. The
# check writes `standin`, the case's folder, in above this text.
set -uo pipefail
standin=${standin:?the folder of the case}
echo "argv: $*" >>"${standin}/kind.log"
case "$*" in
version) echo "kind v0.33.0 go1.26.0 linux/amd64" ;;
"get clusters") ;;
"get nodes --name tenir-any-test") echo tenir-any-test-control-plane ;;
"create cluster "*)
  while (($# > 0)); do
    case "$1" in
    --config) cp "$2" "${standin}/kind.yaml" ;;
    --kubeconfig) echo "a stand-in kubeconfig" >"$2" ;;
    esac
    shift
  done
  ;;
*)
  echo "stand-in kind: no $*" >&2
  exit 1
  ;;
esac
