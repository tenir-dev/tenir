#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# A release's notes, as the release workflow publishes them: what the
# release carries, with its image's digest, then its entry in CHANGELOG.md,
# whose opening paragraph says how to move to it.
#
#     scripts/release-notes.sh VERSION DIGEST
#
# The digest comes first, before any other in the entry: the acceptance run
# reads the first one in a release's notes as its image's.
set -euo pipefail
version="${1:?the version, such as 0.7.0}"
digest="${2:?the digest of the image, sha256:...}"
image="${IMAGE:-ghcr.io/tenir-dev/tenir}"
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
entry="$(awk -v heading="## [${version}]" '
  index($0, heading) == 1 { inside = 1; next }
  inside && (/^## \[/ || /^\[[^]]*\]: /) { exit }
  inside
' "${root}/CHANGELOG.md" | sed '/./,$!d')"
if ! grep -q '[^[:space:]]' <<<"${entry}"; then
  echo "CHANGELOG.md has no entry for ${version}" >&2
  exit 1
fi
echo "Binaries for linux/amd64, linux/arm64 and macOS arm64, with SHA256SUMS. Image: ${image}:${version} (${digest})."
echo
printf '%s\n' "${entry}"
