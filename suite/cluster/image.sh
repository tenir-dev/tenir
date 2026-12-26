#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Builds Tenir's image from this checkout as the release does, the static
# binary and then the Dockerfile, for the node's architecture, and pushes it
# to the kind registry. Jobs in the suite's cluster run it, such as AX's
# password Job, which needs this checkout's `tenir ensure-secret`. Prints the
# image's reference, pinned by digest.
#
# With TENIR_SUITE_QUICK_IMAGE set, the build leaves out what the release
# profile does to make the binary small and fast at the price of a longer
# build: optimising across crates, and each crate in one piece. On a hosted
# runner the build takes half an hour with them. What the binary does is the
# same.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "${here}/../.." && pwd)"
work="${TENIR_SUITE_WORK:-${root}/suite/.tmp}"
image="localhost:${KIND_REGISTRY_PORT:-5001}/tenir/tenir:suite"
builder="rust:1.100-alpine3.22@sha256:8e71319e2fb470aa2d6335a8376a104ceea1957f86ec91b7efcbb9b4732973ae"
arch="$(docker version --format '{{.Server.Arch}}')"
mkdir -p "${work}"

# Named volumes keep the toolchain, the crates and the build between runs;
# only the binary comes out.
mkdir -p "${work}/bin"
quick=()
if [[ -n "${TENIR_SUITE_QUICK_IMAGE:-}" ]]; then
  quick=(-e CARGO_PROFILE_RELEASE_LTO=off -e CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16)
fi
docker run --rm ${quick[@]+"${quick[@]}"} \
  -v "${root}:/src" -w /src \
  -v tenir-suite-rustup:/usr/local/rustup \
  -v tenir-suite-cargo:/usr/local/cargo/registry \
  -v tenir-suite-target:/target -e CARGO_TARGET_DIR=/target \
  -v "${work}/bin:/out" \
  "${builder}" \
  sh -c 'apk add --no-cache musl-dev >/dev/null && cargo build --quiet --release --locked -p tenir && cp /target/release/tenir /out/tenir' >&2

context="${work}/image"
rm -rf "${context}"
mkdir -p "${context}/dist/linux-${arch}"
cp "${work}/bin/tenir" "${context}/dist/linux-${arch}/tenir"
cp "${root}/Dockerfile" "${context}/Dockerfile"
cp "${root}/LICENSE" "${root}/NOTICE" "${root}/THIRD-PARTY-NOTICES.md" "${context}/"
if docker buildx version >/dev/null 2>&1; then
  docker buildx build --quiet --load --platform "linux/${arch}" -t "${image}" "${context}" >&2
else
  DOCKER_BUILDKIT=0 docker build --quiet --build-arg "TARGETARCH=${arch}" -t "${image}" "${context}" >&2
fi
docker push --quiet "${image}" >&2
echo "${image%:*}@$(crane digest "${image}")"
