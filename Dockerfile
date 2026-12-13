# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# The Tenir image: the static tenir binary for one Linux architecture, and
# git, which tenir uses for every repository operation. The release workflow
# builds the binaries first and puts them under dist/linux-<arch>/.
FROM alpine:3.25@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc

RUN apk add --no-cache git ca-certificates \
    && adduser -D -u 10001 -h /home/tenir tenir

ARG TARGETARCH
COPY dist/linux-${TARGETARCH}/tenir /usr/local/bin/tenir
COPY LICENSE NOTICE THIRD-PARTY-NOTICES.md /usr/share/licenses/tenir/

USER 10001
ENTRYPOINT ["/usr/local/bin/tenir"]
