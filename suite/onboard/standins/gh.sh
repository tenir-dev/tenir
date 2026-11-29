#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# A stand-in of gh, for suite/onboard/check.sh: `gh api` alone, against a
# record that the case's folder holds under gh/, answered as GitHub answers
# it. The check writes `standin`, the case's folder, in above this text.
# Each call is noted in gh/calls.log, and a call it does not know fails.
# As on GitHub, main moves to another commit only with force and with the
# ruleset lifted.
set -uo pipefail
standin=${standin:?the folder of the case}
dir=${standin}/gh
if [ -e "${dir}/signed-out" ]; then
  echo "To get started with GitHub CLI, please run:  gh auth login" >&2
  exit 4
fi
if [ "${1:-}" != api ]; then
  echo "stand-in gh: gh api alone" >&2
  exit 1
fi
shift
method=GET path="" fields="" silent=""
while [ $# -gt 0 ]; do
  case "$1" in
  -X | --method)
    method=$2
    shift 2
    ;;
  -f | -F | --field | --raw-field)
    fields="${fields} $2"
    shift 2
    ;;
  --silent)
    silent=1
    shift
    ;;
  -*)
    echo "stand-in gh: no option $1" >&2
    exit 1
    ;;
  *)
    path=${1#/}
    shift
    ;;
  esac
done
echo "${method} ${path}${fields}" >>"${dir}/calls.log"

# The value given for the field $1.
given() {
  local f
  for f in ${fields}; do
    case "${f}" in "$1="*) echo "${f#*=}" ;; esac
  done
}
answer() { [ -n "${silent}" ] || printf '%s\n' "$1"; }
refuse() {
  printf '{"message": "%s"}\n' "$1"
  echo "gh: $1 (HTTP $2)" >&2
  exit 1
}
ref() { printf '{"ref": "refs/heads/main", "object": {"sha": "%s"}}' "$(cat "${dir}/main")"; }

repo=$(cat "${dir}/repository")
ruleset=$(cat "${dir}/ruleset")
case "${method} ${path}" in
"GET user") answer '{"login": "alice"}' ;;
"GET repos/${repo}") answer "$(cat "${dir}/repo.json")" ;;
"GET repos/${repo}/compare/"*)
  [ -s "${dir}/compare" ] || refuse "Not Found" 404
  answer "{\"status\": \"$(cat "${dir}/compare")\", \"ahead_by\": 3}"
  ;;
"PUT repos/${repo}/rulesets/${ruleset}")
  if [ -e "${dir}/refuse-lift" ] && [ "$(given enforcement)" = disabled ]; then
    refuse "Must have admin rights to Repository." 403
  fi
  # lift-lost: GitHub lifts the ruleset, and its answer is lost.
  if [ -e "${dir}/lift-lost" ] && [ "$(given enforcement)" = disabled ]; then
    echo disabled >"${dir}/enforcement"
    refuse "Bad Gateway" 502
  fi
  # ignore-restore: GitHub says yes, and the ruleset stays lifted.
  if [ ! -e "${dir}/ignore-restore" ] || [ "$(given enforcement)" != active ]; then
    given enforcement >"${dir}/enforcement"
  fi
  answer "{\"id\": ${ruleset}, \"enforcement\": \"$(given enforcement)\"}"
  ;;
"GET repos/${repo}/rulesets/${ruleset}")
  answer "{\"id\": ${ruleset}, \"name\": \"tenir-gate\", \"enforcement\": \"$(cat "${dir}/enforcement")\"}"
  ;;
"PATCH repos/${repo}/git/refs/heads/main")
  [ "$(cat "${dir}/enforcement")" = disabled ] || refuse "Repository rule violations found: Cannot force-push to this branch" 422
  [ "$(given force)" = true ] || refuse "Update is not a fast forward" 422
  # slow-move: GitHub takes five seconds to answer.
  [ ! -e "${dir}/slow-move" ] || sleep 5
  # ignore-move: GitHub says yes, and main stays where it was.
  [ -e "${dir}/ignore-move" ] || given sha >"${dir}/main"
  answer "$(ref)"
  ;;
"GET repos/${repo}/git/ref/heads/main") answer "$(ref)" ;;
"GET repos/${repo}/pulls?"*)
  sep=""
  printf '['
  for pull in "${dir}"/pulls/*.json; do
    [ -e "${pull}" ] || continue
    printf '%s' "${sep}"
    cat "${pull}"
    sep=","
  done
  printf ']\n'
  ;;
*) refuse "stand-in gh: no answer for ${method} ${path}" 404 ;;
esac
