#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Runs the install line on this machine against a server that holds a tree
# from tree.sh, and checks the three things it must do:
#
#     scripts/install-test/check.sh BASE NEWEST PREVIOUS
#
#   1. It installs the newest release, and `tenir --version` prints it;
#      TENIR_VERSION installs another, and `tenir --version` prints that one.
#   2. With one byte of the archive changed, it stops and installs nothing.
#   3. On a machine it does not support, it says so in one line and installs
#      nothing.
#
# BASE is the server's address, such as http://127.0.0.1:8000. The first
# check installs where install.sh chooses, /usr/local/bin when it may be
# written or ~/.local/bin, unless TENIR_INSTALL_DIR names a place. The line
# pipes into LINE_SHELL, bash by default. Each check reports PASS or FAIL,
# and the script exits 1 when any failed.
set -uo pipefail

if (($# != 3)); then
  echo "usage: $0 BASE NEWEST PREVIOUS" >&2
  exit 2
fi
base="${1%/}"
newest="$2"
previous="$3"
shell="${LINE_SHELL:-bash}"
unset TENIR_VERSION TENIR_INSTALL_OS TENIR_INSTALL_ARCH TENIR_DOWNLOAD_URL
work="$(mktemp -d)"
trap 'rm -rf "${work}"' EXIT
failed=0

pass() { echo "PASS: $*"; }
fail() {
  echo "FAIL: $*"
  failed=1
}

# Runs the line as a person pastes it, with the VAR=value arguments added to
# its environment. Prints what it said, and returns its status.
line() {
  local url="$1" status
  shift
  echo "+ curl -fsSL ${url}/install.sh | ${*:+$* }${shell}"
  curl -fsSL "${url}/install.sh" | env TENIR_DOWNLOAD_URL="${url}" "$@" "${shell}" >"${work}/out" 2>&1
  status=$?
  sed 's/^/  | /' "${work}/out"
  return "${status}"
}

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1"; else shasum -a 256 "$1"; fi | awk '{ print $1 }'
}

# What a directory holds, on one line.
listing() {
  find "$1" -mindepth 1 -maxdepth 1 -exec basename {} \; 2>/dev/null | tr '\n' ' '
}

# Whether a directory is absent or empty.
empty() {
  [[ -z "$(listing "$1")" ]]
}

echo "== 1. The line installs the newest release, and TENIR_VERSION another"
if [[ -n "${TENIR_INSTALL_DIR:-}" ]]; then
  dir="${TENIR_INSTALL_DIR%/}"
elif [[ -d /usr/local/bin && -w /usr/local/bin ]]; then
  dir=/usr/local/bin
else
  dir="${HOME}/.local/bin"
fi
# On the PATH, tenir is run by its name, as the person would.
case ":${PATH}:" in
*":${dir}:"*) run=tenir ;;
*) run="${dir}/tenir" ;;
esac
said=""
if line "${base}" && said="$("${run}" --version 2>&1)" && [[ "${said}" == "tenir ${newest}" ]]; then
  pass "the line installed ${dir}/tenir, and ${run} --version prints \"${said}\""
else
  fail "the line did not install tenir ${newest} at ${dir}/tenir: ${run} --version prints \"${said}\""
fi
next="$(tail -n 1 "${work}/out")"
if [[ "${next}" == "Next: "* ]]; then
  pass "it ends with the line to run next"
else
  fail "it does not end with the line to run next, but with \"${next}\""
fi
installed="$(sha256 "${dir}/tenir" 2>/dev/null)"

pinned="${work}/pinned"
said=""
if line "${base}" TENIR_VERSION="${previous}" TENIR_INSTALL_DIR="${pinned}" &&
  said="$("${pinned}/tenir" --version 2>&1)" && [[ "${said}" == "tenir ${previous}" ]]; then
  pass "TENIR_VERSION=${previous} installed a tenir that prints \"${said}\""
else
  fail "TENIR_VERSION=${previous} did not install tenir ${previous}: it prints \"${said}\""
fi

echo "== 2. With one byte of the archive changed, it stops and installs nothing"
fresh="${work}/tampered"
if line "${base}/tampered" TENIR_INSTALL_DIR="${fresh}"; then
  fail "the line accepted the changed archive"
elif ! grep -q "does not match SHA256SUMS" "${work}/out"; then
  fail "the line stopped, but not because the archive does not match SHA256SUMS"
elif ! empty "${fresh}"; then
  fail "the line stopped, and left $(listing "${fresh}")in ${fresh}"
else
  pass "the line stopped on the changed archive, and ${fresh} is empty"
fi
# Over a tenir installed already, it changes nothing either.
if line "${base}/tampered" TENIR_INSTALL_DIR="${dir}"; then
  fail "the line accepted the changed archive over ${dir}/tenir"
elif [[ "$(sha256 "${dir}/tenir" 2>/dev/null)" != "${installed}" ]]; then
  fail "the line stopped, and changed ${dir}/tenir"
elif [[ -n "$(find "${dir}" -maxdepth 1 -name '.tenir.install.*')" ]]; then
  fail "the line stopped, and left a file being installed in ${dir}"
else
  pass "the line stopped on the changed archive, and left ${dir}/tenir as it was"
fi

echo "== 3. On a machine it does not support, it says so and installs nothing"
n=0
for machine in "FreeBSD amd64" "Darwin x86_64" "Linux riscv64" "Linux armv7l" "MINGW64_NT-10.0-26100 x86_64"; do
  n=$((n + 1))
  os="${machine% *}"
  arch="${machine#* }"
  refused="${work}/refused-${n}"
  if line "${base}" TENIR_INSTALL_OS="${os}" TENIR_INSTALL_ARCH="${arch}" TENIR_INSTALL_DIR="${refused}"; then
    fail "${os} on ${arch}: the line did not refuse it"
  elif [[ "$(wc -l <"${work}/out" | tr -d ' ')" != 1 ]]; then
    fail "${os} on ${arch}: the line said more or less than one line"
  elif ! grep -qF "this machine is ${os} on ${arch}" "${work}/out" ||
    ! grep -qF "Linux on amd64, Linux on arm64 and macOS on arm64" "${work}/out"; then
    fail "${os} on ${arch}: the line did not say what it supports"
  elif ! empty "${refused}"; then
    fail "${os} on ${arch}: the line refused, and left $(listing "${refused}")in ${refused}"
  else
    pass "${os} on ${arch}: refused in one line, and ${refused} is empty"
  fi
done

if ((failed)); then
  echo "== Some checks failed."
  exit 1
fi
echo "== Every check passed."
