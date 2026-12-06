#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# The S3-compatible store that Agent Substrate keeps snapshots in, as a
# person brings their own bucket: RustFS in the container tenir-any-s3, made
# by the test, never by Tenir. Pods reach it by that name on the cluster's
# Docker network, at http://tenir-any-s3:9000.
#
#   suite/cluster/s3.sh up <network> <dir>   starts it on <network>, with the
#                                            bucket tenir-suite-snapshots,
#                                            and writes its keys to
#                                            <dir>/snapshot-keys, of mode
#                                            600, NAME=VALUE lines that
#                                            kubectl makes the bucket's
#                                            Secret from
#   suite/cluster/s3.sh down <dir>           removes it, when <dir> holds the
#                                            keys of the one it made
#
# TENIR_SUITE_S3_PORT names its port on this machine [9022]. The onboarding
# test's stand-ins use the same name: run one of the two at once.
set -euo pipefail

s3=tenir-any-s3
port="${TENIR_SUITE_S3_PORT:-9022}"
image=rustfs/rustfs:1.0.7@sha256:69bd3c4d8d79b74723bfd68c9fbd9085155d4d4b44a5a136d87502f3075cc68c
bucket=tenir-suite-snapshots

up() {
  local network=$1 dir=$2
  mkdir -p "${dir}"
  if docker inspect "${s3}" >/dev/null 2>&1; then
    if [[ -s "${dir}/snapshot-keys" ]]; then
      return 0
    fi
    echo "A container ${s3} is there already, and ${dir}/snapshot-keys is not: it is another run's, such as the onboarding test's." >&2
    exit 1
  fi
  (
    umask 077
    key="$(openssl rand -hex 16)"
    value="$(openssl rand -hex 24)"
    printf 'AWS_ACCESS_KEY_ID=%s\nAWS_SECRET_ACCESS_KEY=%s\n' "${key}" "${value}" >"${dir}/snapshot-keys"
    printf 'RUSTFS_ACCESS_KEY=%s\nRUSTFS_SECRET_KEY=%s\n' "${key}" "${value}" >"${dir}/s3.env"
    printf 'user = "%s:%s"\n' "${key}" "${value}" >"${dir}/s3-curl.conf"
  )
  docker run -d --name "${s3}" --network "${network}" --restart unless-stopped \
    -p "127.0.0.1:${port}:9000" --env-file "${dir}/s3.env" "${image}" >/dev/null
  rm -f "${dir}/s3.env"
  local made=""
  for _ in $(seq 1 30); do
    if curl -fsS -K "${dir}/s3-curl.conf" --aws-sigv4 "aws:amz:us-east-1:s3" -X PUT \
      "http://127.0.0.1:${port}/${bucket}" -o /dev/null 2>/dev/null; then
      made=yes
      break
    fi
    sleep 1
  done
  rm -f "${dir}/s3-curl.conf"
  if [[ -z "${made}" ]]; then
    echo "The S3 store ${s3} did not make the bucket ${bucket} on localhost:${port}." >&2
    exit 1
  fi
}

down() {
  local dir=$1
  if [[ -s "${dir}/snapshot-keys" ]]; then
    docker rm -f "${s3}" >/dev/null 2>&1 || true
    rm -f "${dir}/snapshot-keys"
  fi
}

case "${1:-}:$#" in
  up:3) up "$2" "$3" ;;
  down:2) down "$2" ;;
  *)
    echo "usage: suite/cluster/s3.sh up <network> <dir> | down <dir>" >&2
    exit 64
    ;;
esac
