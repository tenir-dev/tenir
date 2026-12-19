#!/bin/bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# A stand-in of crane, for suite/onboard/check.sh: it notes what it was given
# in crane.log, with what its environment would let a real crane read (its
# PATH, its home, its Docker configuration and any credential helper on its
# PATH), and refuses to push, since the case has no registry. Its PATH holds
# crane alone, so it uses no other command. The check writes `standin`, the
# case's folder, in above this text.
set -uo pipefail
standin=${standin:?the folder of the case}
config=${DOCKER_CONFIG:-${HOME:-}/.docker}/config.json
text=""
[ ! -r "${config}" ] || text=$(<"${config}")
helpers=""
IFS=: read -r -a dirs <<<"${PATH:-}"
for dir in "${dirs[@]}"; do
  for helper in "${dir}"/docker-credential-*; do
    [ ! -e "${helper}" ] || helpers="${helpers} ${helper}"
  done
done
{
  echo "argv: $*"
  echo "PATH=${PATH:-}"
  echo "HOME=${HOME:-}"
  echo "DOCKER_CONFIG=${DOCKER_CONFIG:-}"
  if [[ ${text} =~ \"auths\":\ *\{\ *\" ]]; then echo "config: auths"; else echo "config: no auths"; fi
  if [[ ${text} == *'"credsStore"'* || ${text} == *'"credHelpers"'* ]]; then
    echo "config: a credential store"
  else
    echo "config: no credential store"
  fi
  echo "helpers:${helpers:- none}"
} >>"${standin}/crane.log"
echo "stand-in crane: there is no registry here" >&2
exit 1
