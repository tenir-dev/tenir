#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# A stand-in of suite/onboard/stand-ins.sh, which makes no container: `up`
# writes the files and stand-ins.env as the real one does, `cluster` the
# cluster's alone, and each logs its call.
set -uo pipefail
standin=${standin:?the folder of the case}
echo "argv: $*" >>"${standin}/stand-ins.log"
case "${1:-}" in
up)
  [ ! -e "${standin}/stand-ins-fail" ] || {
    echo "FAIL a container tenir-any-registry is there already" >&2
    exit 1
  }
  mkdir -p "$2"
  echo "a stand-in kubeconfig" >"$2/kubeconfig"
  echo '{"auths": {"localhost:5021": {"auth": "c3RhbmQtaW4="}}}' >"$2/registry-auth.json"
  printf 'AWS_ACCESS_KEY_ID=a\nAWS_SECRET_ACCESS_KEY=b\n' >"$2/snapshot-keys"
  cat >"$2/stand-ins.env" <<END
kubeconfig=$2/kubeconfig
context=kind-tenir-any-test
registry=localhost:5021/tenir
registry_auth=$2/registry-auth.json
registry_endpoint=http://tenir-any-registry:5000
snapshot_endpoint=http://tenir-any-s3:9000
snapshot_bucket=tenir-any-snapshots
snapshot_region=us-east-1
snapshot_keys=$2/snapshot-keys
END
  ;;
cluster)
  mkdir -p "$2"
  echo "a stand-in kubeconfig" >"$2/kubeconfig"
  printf 'kubeconfig=%s\ncontext=kind-tenir-any-test\n' "$2/kubeconfig" >"$2/stand-ins.env"
  ;;
down) ;;
*) exit 2 ;;
esac
