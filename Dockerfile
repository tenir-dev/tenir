# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# The Tenir image: the static tenir binary for one Linux architecture, and
# git, which tenir uses for every repository operation. The release workflow
# builds the binaries first and puts them under dist/linux-<arch>/.
FROM alpine:3.24@sha256:f59abe656b692d901e184be3445e084786602108599d2a51d229c0f5a48c71bf

RUN apk add --no-cache git ca-certificates \
    && adduser -D -u 10001 -h /home/tenir tenir

ARG TARGETARCH
COPY dist/linux-${TARGETARCH}/tenir /usr/local/bin/tenir
COPY LICENSE NOTICE THIRD-PARTY-NOTICES.md /usr/share/licenses/tenir/

USER 10001
ENTRYPOINT ["/usr/local/bin/tenir"]
