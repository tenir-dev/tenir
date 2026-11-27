#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Copies a release to the store behind dl.tenir.dev, from which the install
# line installs, through the S3 API:
#
#     scripts/publish-downloads.sh VERSION DIR
#
# DIR holds the release's three archives and SHA256SUMS, as the release
# published them, and the install.sh of the release's commit. It writes,
# in this order:
#
#     v<VERSION>/   the three archives and install.sh, then SHA256SUMS
#     install.sh    the root's script
#     latest        the root's version, last
#
# So a failure on the way leaves the root as it was, and a version whose
# SHA256SUMS is there is whole. Before it writes anything, it checks that DIR
# holds all of it and that the archives match SHA256SUMS. A version is
# published once: when v<VERSION>/SHA256SUMS is there already with other
# sums, it writes nothing. The root moves only to a release newer than the
# one it names, and never to a pre-release such as 0.7.0-rc.1.
#
# The store:
#
#     DL_S3_BUCKET            the bucket
#     DL_S3_PREFIX            a folder in it, for tests; the bucket's root when empty
#     AWS_ENDPOINT_URL        the S3 endpoint; for Cloudflare R2,
#                             https://<account ID>.r2.cloudflarestorage.com
#     AWS_ACCESS_KEY_ID       a key that may read and write the bucket
#     AWS_SECRET_ACCESS_KEY
#     AWS_DEFAULT_REGION      auto on R2
set -euo pipefail

if (($# != 2)); then
  echo "usage: $0 VERSION DIR" >&2
  exit 2
fi
version="$1"
dir="$(cd "$2" 2>/dev/null && pwd)" || {
  echo "publish-downloads: $2 is not a directory" >&2
  exit 1
}
bucket="${DL_S3_BUCKET:?DL_S3_BUCKET names the bucket}"
prefix="${DL_S3_PREFIX:-}"
prefix="${prefix#/}"
prefix="${prefix%/}"
prefix="${prefix:+${prefix}/}"
# Stores that speak the S3 API without all of AWS's checksums, R2 among
# them, take an upload that carries none.
export AWS_REQUEST_CHECKSUM_CALCULATION="${AWS_REQUEST_CHECKSUM_CALCULATION:-when_required}"
export AWS_RESPONSE_CHECKSUM_VALIDATION="${AWS_RESPONSE_CHECKSUM_VALIDATION:-when_required}"

fail() {
  echo "publish-downloads: $*" >&2
  exit 1
}

semver='^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$'
[[ "${version}" =~ ${semver} ]] || fail "\"${version}\" is not a version such as 0.6.2"
command -v aws >/dev/null || fail "the AWS command line is needed"

# What the release must hold, checked before anything is written.
archives=()
for platform in linux-amd64 linux-arm64 darwin-arm64; do
  archives+=("tenir-${version}-${platform}.tar.gz")
done
for file in "${archives[@]}" SHA256SUMS install.sh; do
  [[ -s "${dir}/${file}" ]] || fail "${dir}/${file} is missing: nothing was written"
done
listed="$(awk '{ print $2 }' "${dir}/SHA256SUMS" | sed 's/^\*//' | sort | tr '\n' ' ')"
wanted="$(printf '%s\n' "${archives[@]}" | sort | tr '\n' ' ')"
[[ "${listed}" == "${wanted}" ]] ||
  fail "SHA256SUMS lists ${listed}and the release is ${wanted}: nothing was written"
(cd "${dir}" && sha256sum --quiet -c SHA256SUMS) ||
  fail "the archives in ${dir} do not match SHA256SUMS: nothing was written"

store="s3://${bucket}/${prefix}"
work="$(mktemp -d)"
trap 'rm -rf "${work}"' EXIT

# Whether KEY is in the store. Any answer other than "there" or "not
# found" stops the publish.
exists() {
  local answer
  if answer="$(aws s3api head-object --bucket "${bucket}" --key "$1" 2>&1 >/dev/null)"; then
    return 0
  fi
  case "${answer}" in
  *"Not Found"* | *NoSuchKey* | *"(404)"*) return 1 ;;
  *) fail "could not read ${store}${1#"${prefix}"}: ${answer}" ;;
  esac
}

# Copies FILE to KEY with its media type and how long it may be cached.
put() {
  aws s3 cp --only-show-errors --no-progress "$1" "s3://${bucket}/$2" \
    --content-type "$3" --cache-control "$4"
  echo "wrote ${store}${2#"${prefix}"}"
}

text="text/plain; charset=utf-8"
forever="public, max-age=31536000, immutable"
brief="public, max-age=300"
release="${prefix}v${version}"

if exists "${release}/SHA256SUMS"; then
  aws s3 cp --only-show-errors "s3://${bucket}/${release}/SHA256SUMS" "${work}/published"
  cmp -s "${work}/published" "${dir}/SHA256SUMS" ||
    fail "${store}v${version}/ holds other sums: a published version does not change, so nothing was written"
  echo "${store}v${version}/ holds this release already: its files are written again"
fi
for file in "${archives[@]}"; do
  put "${dir}/${file}" "${release}/${file}" application/gzip "${forever}"
done
put "${dir}/install.sh" "${release}/install.sh" "${text}" "${forever}"
put "${dir}/SHA256SUMS" "${release}/SHA256SUMS" "${text}" "${forever}"

# What the store serves now is what the release holds.
mkdir "${work}/back"
aws s3 cp --only-show-errors --recursive "s3://${bucket}/${release}/" "${work}/back/"
(cd "${work}/back" && sha256sum --quiet -c SHA256SUMS && cmp -s install.sh "${dir}/install.sh") ||
  fail "${store}v${version}/ does not serve what the release holds: the root was left as it was"
echo "read back ${store}v${version}/: it matches SHA256SUMS"

# The root names the newest release.
if [[ "${version}" == *-* ]]; then
  echo "${version} is a pre-release: the root was left as it was"
  exit 0
fi
if exists "${prefix}latest"; then
  aws s3 cp --only-show-errors "s3://${bucket}/${prefix}latest" "${work}/latest"
  current="$(head -n 1 "${work}/latest" | tr -d '[:space:]')"
  if [[ "${current}" =~ ${semver} ]] && [[ "${current}" != "${version}" ]] &&
    [[ "$(printf '%s\n%s\n' "${current}" "${version}" | sort -V | tail -n 1)" == "${current}" ]]; then
    echo "the root names ${current}, which is newer than ${version}: the root was left as it was"
    exit 0
  fi
fi
put "${dir}/install.sh" "${prefix}install.sh" "${text}" "${brief}"
printf '%s\n' "${version}" >"${work}/latest"
put "${work}/latest" "${prefix}latest" "${text}" "${brief}"
echo "the root names ${version}"
