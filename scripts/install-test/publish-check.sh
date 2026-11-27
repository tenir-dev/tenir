#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Checks scripts/publish-downloads.sh against a server that speaks the S3
# API, as Cloudflare R2 does, then installs from what it wrote, as the line
# does:
#
#     scripts/install-test/publish-check.sh NEWEST PREVIOUS
#
# NEWEST and PREVIOUS are directories that each hold a release's three
# archives and SHA256SUMS, as `gh release download` leaves them.
# AWS_ENDPOINT_URL names the server, which must serve a bucket's objects to
# anyone once the bucket's policy allows it, as a public bucket on R2 does;
# AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY may create a bucket. All of it
# is written under the prefix test/ of a new bucket, removed at the end.
# Each check reports PASS or FAIL, and the script exits 1 when any failed.
set -uo pipefail

if (($# != 2)); then
  echo "usage: $0 NEWEST PREVIOUS" >&2
  exit 2
fi
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
publish="${here}/../publish-downloads.sh"
endpoint="${AWS_ENDPOINT_URL:?AWS_ENDPOINT_URL names the S3 server}"
endpoint="${endpoint%/}"
export AWS_DEFAULT_REGION="${AWS_DEFAULT_REGION:-us-east-1}"
export AWS_REQUEST_CHECKSUM_CALCULATION=when_required AWS_RESPONSE_CHECKSUM_VALIDATION=when_required
export DL_S3_BUCKET="tenir-dl-test-$$"
export DL_S3_PREFIX=test
bucket="${DL_S3_BUCKET}"
unset TENIR_VERSION TENIR_INSTALL_OS TENIR_INSTALL_ARCH TENIR_DOWNLOAD_URL
work="$(mktemp -d)"
failed=0

pass() { echo "PASS: $*"; }
fail() {
  echo "FAIL: $*"
  failed=1
}

version_of() {
  sed -n 's/^[0-9a-f]\{64\}  tenir-\(.*\)-linux-amd64\.tar\.gz$/\1/p' "$1/SHA256SUMS"
}
newest="$(version_of "$1")"
previous="$(version_of "$2")"
[[ -n "${newest}" && -n "${previous}" ]] || {
  echo "no release's SHA256SUMS in $1 or $2" >&2
  exit 2
}

# A release as the release workflow hands it over: its files, and the
# install.sh of its commit, marked so that the root's script tells which
# release wrote it.
stage() {
  local from="$1" name="$2"
  mkdir -p "${work}/${name}"
  cp "${from}/SHA256SUMS" "${from}"/tenir-*.tar.gz "${work}/${name}/"
  cp "${here}/../install.sh" "${work}/${name}/install.sh"
  echo "# staged as ${name}" >>"${work}/${name}/install.sh"
  echo "${work}/${name}"
}

# Flips byte 4 of an archive, as tree.sh does.
flip() {
  python3 -c '
import sys
data = bytearray(open(sys.argv[1], "rb").read())
data[4] ^= 0x01
open(sys.argv[1], "wb").write(data)
' "$1"
}

# Publishes VERSION from DIR, with any VAR=value arguments after them added
# to its environment. DIR is passed relative, as the release workflow passes
# it.
run_publish() {
  local names="" relative="${2#"${work}/"}"
  for assignment in "${@:3}"; do names+="${assignment%%=*}=… "; done
  echo "+ ${names}publish-downloads.sh $1 ${relative}"
  (cd "${work}" && env "${@:3}" "${publish}" "$1" "${relative}") >"${work}/out" 2>&1
  local status=$?
  sed 's/^/  | /' "${work}/out"
  return "${status}"
}

# The store's keys under test/, one per line.
keys() {
  aws s3api list-objects-v2 --bucket "${bucket}" --prefix test/ --query 'Contents[].Key' --output text 2>/dev/null |
    tr '\t' '\n' | grep -v '^None$' | sort
}

object() {
  aws s3 cp --only-show-errors "s3://${bucket}/test/$1" - 2>/dev/null
}

# The store's answers until it is up: a service container may start after
# the job's first step.
for _ in $(seq 60); do
  aws s3 ls >/dev/null 2>&1 && break
  sleep 1
done
aws s3 mb "s3://${bucket}" >/dev/null || {
  echo "could not create the bucket ${bucket} at ${endpoint}" >&2
  exit 1
}
trap 'aws s3 rb --force "s3://${bucket}" >/dev/null 2>&1; rm -rf "${work}"' EXIT

echo "== A release that is not whole writes nothing"
missing="$(stage "$1" missing)"
rm "${missing}/tenir-${newest}-darwin-arm64.tar.gz"
if run_publish "${newest}" "${missing}"; then
  fail "a release without its macOS archive was published"
elif [[ -n "$(keys)" ]]; then
  fail "a release without its macOS archive wrote $(keys | tr '\n' ' ')"
else
  pass "a release without its macOS archive wrote nothing"
fi
changed="$(stage "$1" changed)"
flip "${changed}/tenir-${newest}-linux-amd64.tar.gz"
if run_publish "${newest}" "${changed}"; then
  fail "a release whose archive does not match SHA256SUMS was published"
elif [[ -n "$(keys)" ]]; then
  fail "a release whose archive does not match SHA256SUMS wrote $(keys | tr '\n' ' ')"
else
  pass "a release whose archive does not match SHA256SUMS wrote nothing"
fi

echo "== Each release goes under v<version>/, and the newest names the root"
older="$(stage "$2" "v${previous}")"
expected="$(printf '%s\n' "test/v${previous}/SHA256SUMS" "test/v${previous}/install.sh" \
  "test/v${previous}/tenir-${previous}-darwin-arm64.tar.gz" "test/v${previous}/tenir-${previous}-linux-amd64.tar.gz" \
  "test/v${previous}/tenir-${previous}-linux-arm64.tar.gz" test/install.sh test/latest | sort)"
if ! run_publish "${previous}" "${older}"; then
  fail "${previous} was not published"
elif [[ "$(keys)" != "${expected}" ]]; then
  fail "${previous} wrote $(keys | tr '\n' ' ')"
elif [[ "$(object latest)" != "${previous}" ]] || [[ "$(object install.sh | tail -n 1)" != "# staged as v${previous}" ]]; then
  fail "after ${previous}, the root names $(object latest)"
else
  pass "${previous} is under v${previous}/, and the root names it"
fi
newer="$(stage "$1" "v${newest}")"
if ! run_publish "${newest}" "${newer}"; then
  fail "${newest} was not published"
elif [[ "$(object latest)" != "${newest}" ]] || [[ "$(object install.sh | tail -n 1)" != "# staged as v${newest}" ]]; then
  fail "after ${newest}, the root names $(object latest)"
elif [[ "$(keys | grep -c "^test/v${previous}/")" != 5 ]]; then
  fail "after ${newest}, v${previous}/ holds $(keys | grep "^test/v${previous}/" | tr '\n' ' ')"
else
  pass "${newest} moved the root, and v${previous}/ is still whole"
fi

echo "== Only a newer release moves the root"
again="$(stage "$2" "v${previous}-again")"
if ! run_publish "${previous}" "${again}"; then
  fail "${previous}, published again with the same files, was refused"
elif [[ "$(object latest)" != "${newest}" ]] || [[ "$(object install.sh | tail -n 1)" != "# staged as v${newest}" ]]; then
  fail "${previous}, published again, moved the root to $(object latest)"
else
  pass "${previous}, published again, left the root at ${newest}"
fi
rc="${newest}-rc.1"
pre="$(stage "$1" "v${rc}")"
for archive in "${pre}"/tenir-"${newest}"-*.tar.gz; do
  mv "${archive}" "${archive/tenir-${newest}-/tenir-${rc}-}"
done
(cd "${pre}" && sha256sum tenir-*.tar.gz >SHA256SUMS)
if ! run_publish "${rc}" "${pre}"; then
  fail "the pre-release ${rc} was not published"
elif [[ "$(keys | grep -c "^test/v${rc}/")" != 5 ]]; then
  fail "the pre-release ${rc} wrote $(keys | grep "^test/v${rc}/" | tr '\n' ' ')"
elif [[ "$(object latest)" != "${newest}" ]] || [[ "$(object install.sh | tail -n 1)" != "# staged as v${newest}" ]]; then
  fail "the pre-release ${rc} moved the root to $(object latest)"
else
  pass "the pre-release ${rc} is under v${rc}/, and the root still names ${newest}"
fi

echo "== A write that fails on the way leaves the root as it was"
# An aws that fails to write one key, as a store that goes away would.
mkdir "${work}/shim"
cat >"${work}/shim/aws" <<'SHIM'
#!/usr/bin/env bash
for arg in "$@"; do
  if [[ "${arg}" == "${FAIL_TO_WRITE}" ]]; then
    echo "the store did not take ${arg}" >&2
    exit 1
  fi
done
exec "${REAL_AWS}" "$@"
SHIM
chmod +x "${work}/shim/aws"
next="${newest%.*}.$((${newest##*.} + 1))"
cut="$(stage "$1" "v${next}")"
for archive in "${cut}"/tenir-"${newest}"-*.tar.gz; do
  mv "${archive}" "${archive/tenir-${newest}-/tenir-${next}-}"
done
(cd "${cut}" && sha256sum tenir-*.tar.gz >SHA256SUMS)
if run_publish "${next}" "${cut}" PATH="${work}/shim:${PATH}" REAL_AWS="$(command -v aws)" \
  FAIL_TO_WRITE="s3://${bucket}/test/v${next}/SHA256SUMS"; then
  fail "${next} was published though its SHA256SUMS was not written"
elif [[ "$(object latest)" != "${newest}" ]] || [[ "$(object install.sh | tail -n 1)" != "# staged as v${newest}" ]]; then
  fail "${next}, cut short, moved the root to $(object latest)"
elif keys | grep -qx "test/v${next}/SHA256SUMS"; then
  fail "${next}, cut short, has a SHA256SUMS"
else
  pass "${next}, cut short before its SHA256SUMS, left the root at ${newest}"
fi

echo "== A published version does not change"
sums="$(object "v${newest}/SHA256SUMS")"
other="$(stage "$1" "v${newest}-other")"
flip "${other}/tenir-${newest}-linux-amd64.tar.gz"
(cd "${other}" && sha256sum tenir-*.tar.gz >SHA256SUMS)
if run_publish "${newest}" "${other}"; then
  fail "${newest} was published again with other archives"
elif [[ "$(object "v${newest}/SHA256SUMS")" != "${sums}" ]]; then
  fail "${newest}'s SHA256SUMS changed"
else
  pass "${newest}, with other archives, was refused, and v${newest}/ is as it was"
fi

echo "== The line installs the newest release from the store"
policy="{\"Version\":\"2012-10-17\",\"Statement\":[{\"Effect\":\"Allow\",\"Principal\":\"*\",\"Action\":[\"s3:GetObject\"],\"Resource\":[\"arn:aws:s3:::${bucket}/*\"]}]}"
aws s3api put-bucket-policy --bucket "${bucket}" --policy "${policy}"
url="${endpoint}/${bucket}/test"
echo "+ curl -fsSL ${url}/install.sh | TENIR_DOWNLOAD_URL=${url} bash"
if curl -fsSL "${url}/install.sh" | env TENIR_DOWNLOAD_URL="${url}" TENIR_INSTALL_DIR="${work}/bin" bash >"${work}/out" 2>&1 &&
  [[ "$("${work}/bin/tenir" --version 2>&1)" == "tenir ${newest}" ]]; then
  sed 's/^/  | /' "${work}/out"
  pass "the line installed tenir ${newest} from ${url}"
else
  sed 's/^/  | /' "${work}/out"
  fail "the line did not install tenir ${newest} from ${url}"
fi
headers="$(curl -fsSI "${url}/install.sh" | tr -d '\r' | tr '[:upper:]' '[:lower:]')"
archive_headers="$(curl -fsSI "${url}/v${newest}/tenir-${newest}-linux-amd64.tar.gz" | tr -d '\r' | tr '[:upper:]' '[:lower:]')"
if [[ "${headers}" == *"content-type: text/plain"* && "${headers}" == *"cache-control: public, max-age=300"* &&
  "${archive_headers}" == *"content-type: application/gzip"* && "${archive_headers}" == *"immutable"* ]]; then
  pass "the root's script is served as text for five minutes, and an archive as gzip for good"
else
  fail "the store serves other headers: ${headers} ${archive_headers}"
fi

if ((failed)); then
  echo "== Some checks failed."
  exit 1
fi
echo "== Every check passed."
