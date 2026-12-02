#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# A stand-in of docker, for suite/onboard/check.sh: `docker info`,
# which fails while the case's folder holds docker-down, and the calls that
# make a kind cluster, where nothing is there yet and a file copied from a
# container holds its name alone. The check writes `standin`, the case's folder, in above
# this text.
set -uo pipefail
standin=${standin:?the folder of the case}
echo "argv: $*" >>"${standin}/docker.log"
if [ -e "${standin}/docker-down" ]; then
  echo "Cannot connect to the Docker daemon at unix:///nowhere/docker.sock. Is the docker daemon running?" >&2
  exit 1
fi
case "${1:-}" in
info) echo "Server Version: 29.9.2" ;;
create | rm | exec) ;;
network) [ "${2:-}" = create ] ;;
cp) echo "${2#*:} of ${2%%:*}" >"$3" ;;
*)
  echo "stand-in docker: no $*" >&2
  exit 1
  ;;
esac
