#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# A stand-in of kubectl, for suite/onboard/check.sh: the calls that make the
# Secret of the bucket's keys, a namespace or a Secret written as YAML, then
# applied, which fail while the case's folder holds kubectl-down. The check
# writes `standin`, the case's folder, in above this text.
set -uo pipefail
standin=${standin:?the folder of the case}
echo "argv: $*" >>"${standin}/kubectl.log"
if [ -e "${standin}/kubectl-down" ]; then
  echo "The connection to the server localhost:8080 was refused" >&2
  exit 1
fi
case " $* " in
*" apply -f - "*) cat >/dev/null ;;
*" create namespace "*) printf 'apiVersion: v1\nkind: Namespace\n' ;;
*" create secret generic "*) printf 'apiVersion: v1\nkind: Secret\n' ;;
*)
  echo "stand-in kubectl: no $*" >&2
  exit 1
  ;;
esac
