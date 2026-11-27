#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Lays out releases as dl.tenir.dev serves them, for scripts/install.sh to
# install from a server on the test's own machine:
#
#     scripts/install-test/tree.sh OUT NEWEST [OLDER...]
#
# Each of NEWEST and OLDER is a directory with one release's SHA256SUMS and
# any of its archives, as `gh release download` leaves them. OUT gets, as the
# store has them:
#
#     install.sh, latest               the newest release's script and version
#     v<version>/                      each release's archives, SHA256SUMS
#                                      and install.sh
#
# and, for the check that a changed archive is refused, tampered/ with the
# same files, in which each archive of the newest release has one byte
# changed and SHA256SUMS is the release's own.
set -euo pipefail

if (($# < 2)); then
  echo "usage: $0 OUT NEWEST [OLDER...]" >&2
  exit 2
fi
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
script="${here}/../install.sh"
out="$1"
shift

newest=""
for release in "$@"; do
  version=$(sed -n 's/^[0-9a-f]\{64\}  tenir-\(.*\)-linux-amd64\.tar\.gz$/\1/p' "${release}/SHA256SUMS")
  if [[ -z "${version}" ]]; then
    echo "${release}/SHA256SUMS names no tenir-<version>-linux-amd64.tar.gz" >&2
    exit 1
  fi
  mkdir -p "${out}/v${version}"
  cp "${release}/SHA256SUMS" "${release}"/tenir-"${version}"-*.tar.gz "${out}/v${version}/"
  cp "${script}" "${out}/v${version}/install.sh"
  newest="${newest:-${version}}"
done
cp "${script}" "${out}/install.sh"
echo "${newest}" >"${out}/latest"

# Byte 4 starts the gzip header's modification time, which nothing checks
# when the archive is unpacked: the changed archive still unpacks to the
# same tenir, so only its SHA-256 can tell, and a script that skips the sum
# would install it.
mkdir -p "${out}/tampered/v${newest}"
cp "${out}/install.sh" "${out}/latest" "${out}/tampered/"
cp "${out}/v${newest}"/* "${out}/tampered/v${newest}/"
for archive in "${out}/tampered/v${newest}"/tenir-*.tar.gz; do
  python3 -c '
import sys
path = sys.argv[1]
data = bytearray(open(path, "rb").read())
assert data[:2] == b"\x1f\x8b", "not a gzip file"
data[4] ^= 0x01
open(path, "wb").write(data)
' "${archive}"
  echo "changed byte 4 of ${archive#"${out}/"}"
done
echo "laid out ${out}: latest is ${newest}"
